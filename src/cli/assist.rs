//! Work prepared for a person to look over: ledgers suggested for statement
//! lines, and changes that wait for approval.
use super::{
    arg, commands, done, parse_json, play_all, Arg, Command, Context, Kind, Kind::*, Output,
};
use crate::{
    format_amount,
    suggestions::Suggestion,
    tables::{Cell, ColumnKind as Column, ReportTable},
    Error, Result,
};
use serde_json::{json, Value};

const BANK: Arg = arg("bank", Name, "Bank ledger").must().bare();
const PROPOSAL: Arg = arg("proposal", Number, "Proposal id").must().many().bare();

pub(super) const COMMANDS: &[Command] = &[
    Command {
        name: "bank suggest",
        about: "The likely ledger and bills of every statement line without a voucher, learned from earlier lines, names and open bills",
        writes: false,
        args: &[BANK, super::AS_OF],
        run: |c| {
            let company = c.company()?;
            let bank = c.ledger(company, "bank")?;
            let day = c.date("as-of")?.unwrap_or_else(|| "9999-12-31".into());
            let mut table = ReportTable::new(
                "Suggested ledgers",
                &c.store.company_name(company)?,
                c.text("bank"),
                &[
                    ("Line", Column::Count),
                    ("Date", Column::Date),
                    ("Description", Column::Text),
                    ("Amount", Column::Money),
                    ("Ledger", Column::Text),
                    ("Bills", Column::Text),
                    ("Sure", Column::Text),
                    ("Why", Column::Text),
                ],
            );
            let lines = c.store.suggest_ledgers(company, bank, &day)?;
            let sure = lines.iter().filter(|line| line.sure).count();
            for line in &lines {
                table.push(vec![
                    line.statement.into(),
                    line.date.as_str().into(),
                    line.description.as_str().into(),
                    line.amount.into(),
                    line.ledger.as_ref().map_or(Cell::Empty, |(_, name)| name.as_str().into()),
                    line.settles().into(),
                    if line.sure { "Yes" } else { "" }.into(),
                    line.why.as_str().into(),
                ]);
            }
            table.notes.push(format!(
                "{sure} of {} are sure. bank enter-suggested enters those",
                lines.len()
            ));
            Ok(Output::Table(table))
        },
    },
    Command {
        name: "bank enter-suggested",
        about: "Enter the vouchers that bank suggest is sure of and match them, or those of the lines named",
        writes: true,
        args: &[
            BANK,
            arg("line", Number, "Statement line to enter as suggested, sure or not").many(),
            super::AS_OF,
        ],
        run: enter_suggested,
    },
    Command {
        name: "proposal add",
        about: "Propose a change for someone to approve. It is tried now but not done",
        writes: true,
        args: &[
            arg("command", Text, "Name of the command, such as voucher post").must().bare(),
            arg("args", Text, "Its options as JSON, such as {\"type\": \"payment\"}"),
            arg("note", Text, "Why, for the person who decides"),
        ],
        run: propose,
    },
    Command {
        name: "proposal list",
        about: "Changes that wait for approval",
        writes: false,
        args: &[arg("all", Flag, "Also those already decided")],
        run: |c| {
            let company = c.company()?;
            let mut table = ReportTable::new(
                "Proposals",
                &c.store.company_name(company)?,
                "",
                &[
                    ("Proposal", Column::Count),
                    ("Time (UTC)", Column::Text),
                    ("By", Column::Text),
                    ("Change", Column::Text),
                    ("What it does", Column::Text),
                    ("Options", Column::Text),
                    ("Note", Column::Text),
                    ("State", Column::Text),
                ],
            );
            for one in c.store.proposals(company, c.flag("all"))? {
                let state = match one.decided_by.as_str() {
                    "" => one.state,
                    who => format!("{} by {who}", one.state),
                };
                table.push_styled(
                    vec![
                        one.id.into(),
                        one.at.into(),
                        one.user.into(),
                        one.command.into(),
                        if one.answer.is_empty() { one.expected } else { one.answer }.into(),
                        in_words(&one.args).into(),
                        one.note.into(),
                        state.into(),
                    ],
                    crate::tables::RowStyle::Normal,
                    0,
                    Some(one.id),
                );
            }
            Ok(Output::Table(table))
        },
    },
    Command {
        name: "proposal approve",
        about: "Make proposed changes, in the order given. All of them are made or none",
        writes: true,
        args: &[
            arg("proposal", Number, "Proposal id").many().bare(),
            arg("all", Flag, "Every proposal that waits"),
        ],
        run: approve,
    },
    Command {
        name: "proposal reject",
        about: "Turn proposed changes down",
        writes: true,
        args: &[PROPOSAL, arg("reason", Text, "Reason")],
        run: |c| {
            let company = c.company()?;
            let ids = ids(c)?;
            for id in &ids {
                c.store.decide_proposal(company, *id, false, c.text("reason"))?;
            }
            done(ids[0], format!("{} rejected", ids.len()))
        },
    },
    Command {
        name: "proposal rule",
        about: "Whether agents post changes themselves or only propose them",
        writes: false,
        args: &[],
        run: |c| {
            let only = c.store.agents_propose()?;
            Ok(Output::Value(json!({ "agents": if only { "propose" } else { "post" } })))
        },
    },
    Command {
        name: "proposal set-rule",
        about: "Let agents post changes themselves, or only propose them for approval",
        writes: true,
        args: &[arg("agents", Choice(&["propose", "post"]), "What agents may do").must().bare()],
        run: |c| {
            let only = c.text("agents") == "propose";
            c.store.let_agents_only_propose(only)?;
            done(0, if only { "Agents only propose changes now" } else { "Agents post changes themselves now" })
        },
    },
];

fn ids(c: &Context<'_>) -> Result<Vec<i64>> {
    c.list("proposal")
        .iter()
        .map(|value| {
            let text = value
                .as_str()
                .map_or_else(|| value.to_string(), str::to_owned);
            text.trim()
                .parse()
                .map_err(|_| Error::Validation("Proposal ids are whole numbers".into()))
        })
        .collect()
}

/// Money of a customer or supplier goes through their receipts and payments, so
/// that it can settle bills now or later. None for any other ledger.
pub(super) fn enter_for_party(
    c: &mut Context<'_>,
    company: i64,
    bank: i64,
    line: i64,
    ledger: i64,
) -> Result<Option<i64>> {
    let entry = c
        .store
        .bank_statement_entries(company, bank, "9999-12-31")?
        .into_iter()
        .find(|entry| entry.id == line && entry.matched_posting.is_none());
    let bills = !c.list("bill").is_empty() || c.flag("oldest");
    let Some(entry) = entry else {
        return Ok(None);
    };
    let (group, command) = if entry.amount > 0 {
        ("Sundry Debtors", "party receive")
    } else {
        ("Sundry Creditors", "party pay")
    };
    if !c.store.ledgers_under(company, &[group])?.contains(&ledger) {
        if bills {
            return Err(Error::Validation(format!(
                "Bills go with a ledger under {group}"
            )));
        }
        return Ok(None);
    }
    let mut args = json!({
        "party": format!("#{ledger}"),
        "bank": format!("#{bank}"),
        "date": entry.date,
        "amount": format_amount(entry.amount.abs()),
        "bill": c.list("bill"),
        "oldest": c.flag("oldest"),
        "narration": c.optional("narration").unwrap_or(&entry.description),
    });
    if let Some(number) = c.optional("number") {
        args["number"] = json!(number);
    }
    let made = play_all(c, &[json!({ "command": command, "args": args })]).map_err(|error| {
        Error::Validation(error.to_string().trim_start_matches("Entry 1: ").to_owned())
    })?;
    let voucher = made[0]["id"].as_i64().unwrap_or(0);
    c.store.match_voucher(company, bank, line, voucher)?;
    Ok(Some(voucher))
}

fn enter_suggested(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    let bank = c.ledger(company, "bank")?;
    let day = c.date("as-of")?.unwrap_or_else(|| "9999-12-31".into());
    let wanted: Vec<i64> = c
        .list("line")
        .iter()
        .map(|value| {
            let text = value
                .as_str()
                .map_or_else(|| value.to_string(), str::to_owned);
            text.trim()
                .parse()
                .map_err(|_| Error::Validation("Line ids are whole numbers".into()))
        })
        .collect::<Result<_>>()?;
    let lines = c.store.suggest_ledgers(company, bank, &day)?;
    if let Some(unknown) = wanted.iter().find(|id| {
        !lines
            .iter()
            .any(|line| line.statement == **id && line.ledger.is_some())
    }) {
        return Err(Error::Validation(format!(
            "There is no suggestion for line {unknown}. Use bank enter with a ledger"
        )));
    }
    let chosen: Vec<Suggestion> = lines
        .iter()
        .filter(|line| match wanted.is_empty() {
            true => line.sure,
            false => wanted.contains(&line.statement),
        })
        .cloned()
        .collect();
    let left = lines.len() - chosen.len();
    let mut entered = Vec::new();
    for line in &chosen {
        let Some((ledger, name)) = &line.ledger else {
            continue;
        };
        let money_in = line.amount > 0;
        let group = if money_in {
            "Sundry Debtors"
        } else {
            "Sundry Creditors"
        };
        let voucher = if c.store.ledgers_under(company, &[group])?.contains(ledger) {
            let bills: Vec<String> = line
                .bills
                .iter()
                .map(|(number, amount)| format!("{number}={}", format_amount(*amount)))
                .collect();
            let entry = json!({
                "command": if money_in { "party receive" } else { "party pay" },
                "args": {
                    "party": format!("#{ledger}"),
                    "bank": format!("#{bank}"),
                    "date": line.date,
                    "amount": format_amount(line.amount.abs()),
                    "bill": bills,
                    "narration": line.description,
                },
            });
            let made = play_all(c, &[entry]).map_err(|error| {
                let text = error.to_string();
                Error::Validation(format!(
                    "Line {}: {}",
                    line.statement,
                    text.trim_start_matches("Entry 1: ")
                ))
            })?;
            let voucher = made[0]["id"].as_i64().unwrap_or(0);
            c.store
                .match_voucher(company, bank, line.statement, voucher)?;
            voucher
        } else {
            c.store
                .enter_statement_line(company, bank, line.statement, *ledger, None, "")?
        };
        entered.push(json!({
            "voucher": voucher,
            "line": line.statement,
            "ledger": name,
            "amount": format_amount(line.amount),
            "why": line.why,
        }));
    }
    Ok(Output::Value(json!({
        "message": format!("{} entered and matched, {left} left", entered.len()),
        "vouchers": entered,
        "left": left,
    })))
}

/// Commands that decide what others may do, or that work outside the books,
/// are never proposed.
fn may_be_proposed(name: &str, args: &Value) -> Result<&'static Command> {
    let command = commands()
        .find(|command| command.name == name)
        .ok_or_else(|| Error::Validation(format!("There is no command \"{name}\"")))?;
    let group = name.split(' ').next().unwrap_or_default();
    if !command.writes {
        return Err(Error::Validation(format!(
            "\"{name}\" changes nothing, so just run it"
        )));
    }
    if matches!(
        group,
        "user" | "database" | "tally" | "proposal" | "undo" | "redo" | "serve" | "mcp"
    ) {
        return Err(Error::Validation(format!("\"{name}\" cannot be proposed")));
    }
    let given =
        |spec: &Arg| matches!(spec.kind, Kind::File | Kind::Secret) && !args[spec.name].is_null();
    if command.args.iter().any(given) {
        return Err(Error::Validation(
            "A change that needs a file or a password cannot be proposed".into(),
        ));
    }
    if name == "batch" {
        for entry in args["entries"].as_array().into_iter().flatten() {
            let entry = match entry {
                Value::String(text) => serde_json::from_str(text)
                    .map_err(|e| Error::Validation(format!("The batch is not valid JSON: {e}")))?,
                other => other.clone(),
            };
            may_be_proposed(
                entry["command"].as_str().unwrap_or_default(),
                &entry["args"],
            )?;
        }
    }
    Ok(command)
}

fn propose(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    let args: Value = match c.text("args") {
        "" => json!({}),
        text => serde_json::from_str(text)
            .map_err(|e| Error::Validation(format!("The options are not valid JSON: {e}")))?,
    };
    let object = args
        .as_object()
        .ok_or_else(|| Error::Validation("The options must be a JSON object".into()))?;
    let name = c.text("command").to_owned();
    let command = may_be_proposed(&name, &args)?;
    let values =
        parse_json(command, object).map_err(|failure| Error::Validation(failure.message))?;
    // Whoever approves needs the rights, not the one who proposes, and nothing
    // of the trial stays.
    let (database, remote) = (c.database, c.remote);
    c.store.conn.execute_batch("SAVEPOINT trial")?;
    let tried = c.store.unrestricted(|store| {
        let mut trial = Context::new(store, database, Some(format!("#{company}")), values);
        trial.remote = remote;
        (command.run)(&mut trial)
    });
    c.store
        .conn
        .execute_batch("ROLLBACK TO trial; RELEASE trial")?;
    let expected = match tried? {
        Output::Value(value) => value["message"].as_str().unwrap_or_default().to_owned(),
        _ => String::new(),
    };
    let id = c
        .store
        .propose(company, &name, &args.to_string(), &expected, c.text("note"))?;
    Ok(Output::Value(json!({
        "id": id,
        "proposal": id,
        "expected": expected,
        "message": format!("Proposal {id} waits for approval. Nothing was changed yet"),
    })))
}

fn approve(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    let waiting = c.store.proposals(company, false)?;
    let wanted = ids(c)?;
    if wanted.is_empty() != c.flag("all") {
        return Err(Error::Validation(
            "Give the proposals to approve, or --all".into(),
        ));
    }
    let chosen = if c.flag("all") {
        waiting
    } else {
        wanted
            .iter()
            .map(|id| {
                waiting
                    .iter()
                    .find(|one| one.id == *id)
                    .cloned()
                    .ok_or_else(|| Error::Validation(format!("Proposal {id} is not waiting")))
            })
            .collect::<Result<_>>()?
    };
    let mut results = Vec::new();
    for one in chosen {
        let args: Value = serde_json::from_str(&one.args).unwrap_or_default();
        may_be_proposed(&one.command, &args)?;
        let answer = if one.command == "batch" {
            let entries: Vec<Value> = args["entries"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|entry| match entry {
                    Value::String(text) => serde_json::from_str(text).unwrap_or_default(),
                    other => other.clone(),
                })
                .collect();
            let made = play_all(c, &entries);
            made.map(|made| json!({ "message": format!("{} entries done", made.len()), "results": made }))
        } else {
            let entry = json!({
                "command": one.command,
                "args": args,
                "company": format!("#{company}"),
            });
            play_all(c, &[entry]).map(|made| made.into_iter().next().unwrap_or_default())
        }
        .map_err(|error| {
            let text = error.to_string();
            Error::Validation(format!("Proposal {}: {}", one.id, text.trim_start_matches("Entry 1: ")))
        })?;
        let said = answer["message"].as_str().unwrap_or("Done").to_owned();
        c.store.decide_proposal(company, one.id, true, &said)?;
        results.push(json!({ "proposal": one.id, "message": said, "result": answer }));
    }
    Ok(Output::Value(json!({
        "message": match results.as_slice() {
            [] => "Nothing waits for approval".to_owned(),
            [one] => format!("Approved. {}", one["message"].as_str().unwrap_or_default()),
            all => format!("{} approved and done", all.len()),
        },
        "results": results,
    })))
}

/// Options as people write them, such as "debit: Rent=500; credit: Bank=500".
fn in_words(args: &str) -> String {
    fn plain(value: &Value) -> String {
        match value {
            Value::String(text) => text.clone(),
            Value::Array(list) => list.iter().map(plain).collect::<Vec<_>>().join(", "),
            other => other.to_string(),
        }
    }
    match serde_json::from_str::<Value>(args) {
        Ok(Value::Object(map)) => map
            .iter()
            .map(|(name, value)| format!("{}: {}", name.replace('-', " "), plain(value)))
            .collect::<Vec<_>>()
            .join("; "),
        _ => args.to_owned(),
    }
}
