//! Voucher types, held vouchers and cheques.
use super::{arg, done, lookup::*, trade, Command, Context, Kind::*, Output, AS_OF, FROM, TO};
use crate::{
    cheques::Cheque,
    held::{HeldVoucher, Hold, Scenario},
    tables::{ColumnKind as Column, ReportTable, RowStyle},
    voucher_types::{base_name, VoucherType},
    Error, Result, VoucherKind,
};
use serde_json::json;
use std::collections::HashMap;

const HOLDS: &[&str] = &["optional", "memorandum", "post-dated", "reversing"];
const HELD: super::Arg = arg("held", Number, "Id from held list").must().bare();
const VOUCHER: super::Arg = arg("voucher", Number, "Voucher id").must().bare();

pub(super) const COMMANDS: &[Command] = &[
    Command {
        name: "voucher-type list",
        about: "Voucher types and how they are numbered",
        writes: false,
        args: &[],
        run: type_list,
    },
    Command {
        name: "voucher-type save",
        about: "Add a voucher type or change how one is numbered, such as Retail --base sales --prefix \"R/{fy}/\" --digits 3",
        writes: true,
        args: &[
            arg("name", Text, "Name. A standard type such as Sales can be given to change its numbers").must().bare(),
            arg("base", Choice(trade::TYPES), "Standard type it behaves as. Needed for a new type"),
            arg("rename", Text, "New name"),
            arg("prefix", Text, "Text before the number. {FY} gives 2026-27, {fy} 26-27, {YYYY}, {YY} and {MM} the date"),
            arg("suffix", Text, "Text after the number"),
            arg("digits", Number, "Add zeros in front up to this many digits"),
            arg("start", Number, "First number"),
            arg("restart", Choice(&["yearly", "monthly", "never"]), "When numbers start again"),
            arg("numbering", Choice(&["automatic", "manual", "none"]), "Manual asks for each number"),
            arg("active", Choice(&["yes", "no"]), "Whether it can still be used"),
        ],
        run: type_save,
    },
    Command {
        name: "scenario save",
        about: "Name a choice of held vouchers, for reports with --scenario",
        writes: true,
        args: &[
            arg("name", Text, "Scenario name. One that exists is replaced").must().bare(),
            arg("count", Choice(HOLDS), "Kind of held vouchers to count. Defaults to all").many(),
            arg("voucher-type", Name, "Only vouchers of this type").many(),
        ],
        run: |c| {
            let company = c.company()?;
            let texts = |name: &str| -> Vec<String> {
                c.list(name)
                    .iter()
                    .filter_map(|v| v.as_str().map(|v| v.trim().to_owned()))
                    .collect()
            };
            let scenario = Scenario {
                id: 0,
                name: c.text("name").to_owned(),
                holds: texts("count")
                    .iter()
                    .map(|text| Hold::parse(text))
                    .collect::<Result<_>>()?,
                types: texts("voucher-type"),
            };
            let id = c.store.save_scenario(company, &scenario)?;
            done(id, format!("Scenario {} saved", scenario.name))
        },
    },
    Command {
        name: "scenario list",
        about: "Scenarios and the held vouchers they count",
        writes: false,
        args: &[],
        run: |c| {
            let company = c.company()?;
            let mut table = ReportTable::new(
                "Scenarios",
                &c.store.company_name(company)?,
                "",
                &[
                    ("Name", Column::Text),
                    ("Counts", Column::Text),
                    ("Voucher types", Column::Text),
                ],
            );
            for s in c.store.scenarios(company)? {
                let holds: Vec<_> = s.holds.iter().map(|h| h.as_str()).collect();
                let or_all = |text: String| if text.is_empty() { "All".into() } else { text };
                table.push(vec![
                    s.name.into(),
                    or_all(holds.join(", ")).into(),
                    or_all(s.types.join(", ")).into(),
                ]);
            }
            Ok(Output::Table(table))
        },
    },
    Command {
        name: "scenario remove",
        about: "Remove a scenario. The held vouchers stay",
        writes: true,
        args: &[arg("name", Name, "Scenario").must().bare()],
        run: |c| {
            let company = c.company()?;
            let list: Vec<_> = c
                .store
                .scenarios(company)?
                .into_iter()
                .map(|s| (s.id, s.name))
                .collect();
            let id = super::lookup::pick("scenario", c.text("name"), &list)?;
            c.store.remove_scenario(company, id)?;
            done(id, "Scenario removed")
        },
    },
    Command {
        name: "held list",
        about: "Vouchers kept out of the books: optional, memorandum, post-dated and reversing",
        writes: false,
        args: &[
            AS_OF,
            arg("hold", Choice(HOLDS), "One kind only"),
            arg("all", Flag, "Also those posted or dropped"),
        ],
        run: held_list,
    },
    Command {
        name: "held create",
        about: "Keep a voucher out of the books until it is posted",
        writes: true,
        args: &[
            arg("hold", Choice(HOLDS), "Why it is held. Reversing journals only ever count in reports").must(),
            trade::TYPE,
            trade::DATE,
            arg("until", Date, "Last day a reversing journal counts"),
            trade::DEBIT,
            trade::CREDIT,
            trade::NARRATION,
        ],
        run: held_create,
    },
    Command {
        name: "held post",
        about: "Bring a held voucher into the books",
        writes: true,
        args: &[
            HELD,
            arg("date", Date, "Defaults to the date it was held with"),
            trade::NUMBER,
        ],
        run: |c| {
            let company = c.company()?;
            let id = c.number("held")?.unwrap_or(0);
            let date = c.date("date")?;
            let number = c.optional("number").map(str::to_owned);
            let voucher = c
                .store
                .post_held(company, id, date.as_deref(), number.as_deref())?;
            done(voucher, format!("Held voucher {id} posted as voucher {voucher}"))
        },
    },
    Command {
        name: "held post-due",
        about: "Post every post-dated voucher whose day has come",
        writes: true,
        args: &[AS_OF],
        run: |c| {
            let company = c.company()?;
            let day = c.date_or_today("as-of")?;
            let (vouchers, failed) = c.store.post_due_vouchers(company, &day)?;
            let why: Vec<String> = failed
                .iter()
                .map(|(id, error)| format!("Held voucher {id}: {error}"))
                .collect();
            if vouchers.is_empty() && !why.is_empty() {
                return Err(Error::Validation(format!("None was posted. {}", why.join(". "))));
            }
            let mut message = format!("{} post-dated vouchers posted", vouchers.len());
            if !why.is_empty() {
                message += &format!(". {} were not. {}", why.len(), why.join(". "));
            }
            Ok(Output::Value(json!({
                "vouchers": vouchers,
                "failed": failed.iter().map(|(id, error)| json!({"held": id, "error": error})).collect::<Vec<_>>(),
                "message": message,
            })))
        },
    },
    Command {
        name: "held drop",
        about: "Give up a held voucher. It stays in the list with --all",
        writes: true,
        args: &[HELD],
        run: |c| {
            let company = c.company()?;
            let id = c.number("held")?.unwrap_or(0);
            c.store.drop_held(company, id)?;
            done(id, format!("Held voucher {id} dropped"))
        },
    },
    Command {
        name: "cheque list",
        about: "Cheques and transfers with their numbers and clearing dates",
        writes: false,
        args: &[FROM, TO, arg("bank", Name, "One bank ledger")],
        run: |c| {
            let company = c.company()?;
            let period = c.period(company)?;
            let bank = c
                .optional("bank")
                .map(|_| c.ledger(company, "bank"))
                .transpose()?;
            Ok(Output::Table(c.store.cheque_table(
                company,
                bank,
                &period.from,
                &period.to,
            )?))
        },
    },
    Command {
        name: "cheque set",
        about: "Record the cheque or transfer number of a bank voucher",
        writes: true,
        args: &[
            VOUCHER,
            arg("number", Text, "Cheque number, UTR or reference").must(),
            arg("mode", Choice(&["cheque", "neft", "rtgs", "imps", "upi", "card"]), "Defaults to cheque"),
            arg("date", Date, "Date on the cheque. Defaults to the voucher date"),
            arg("payee", Text, "Defaults to the other ledger"),
            arg("drawn-on", Text, "Bank and branch of a cheque received, for the deposit slip"),
        ],
        run: |c| {
            let company = c.company()?;
            let voucher = c.number("voucher")?.unwrap_or(0);
            let mode = match c.optional("mode") {
                None | Some("cheque") => "Cheque".to_owned(),
                Some(mode) => mode.to_uppercase(),
            };
            let cheque = Cheque {
                number: c.text("number").to_owned(),
                date: c.date("date")?,
                payee: c.optional("payee").map(str::to_owned),
                mode,
                drawn_on: c.text("drawn-on").to_owned(),
            };
            c.store.save_cheque(company, voucher, &cheque)?;
            done(voucher, format!("{} {} saved", cheque.mode, cheque.number))
        },
    },
    Command {
        name: "voucher delete",
        about: "Take a mistaken voucher or invoice out of the books. The audit log keeps it",
        writes: true,
        args: &[
            VOUCHER,
            arg("keep-number", Flag, "Cancel it: keep the number used, with no effect"),
        ],
        run: |c| {
            let company = c.company()?;
            let voucher = c.number("voucher")?.unwrap_or(0);
            let keep = c.flag("keep-number");
            let old = c.store.voucher(company, voucher)?;
            c.store.delete_voucher(company, voucher, keep)?;
            let what = old.map_or_else(String::new, |old| {
                let amount: i64 = old.postings.iter().map(|p| p.amount.max(0)).sum();
                format!(": {} {} of {} for {}", crate::voucher_types::base_name(old.kind), old.reference, old.date, crate::format_amount(amount))
            });
            done(
                voucher,
                format!("Voucher {}{what}", if keep { "cancelled" } else { "deleted" }),
            )
        },
    },
    Command {
        name: "voucher renumber",
        about: "Number the vouchers of a type again in date order. Add --dry-run to see the new numbers first",
        writes: true,
        args: &[
            arg("type", Name, "Voucher type, such as Sales").must().bare(),
            arg("from", Date, "First day to number again, up to the end of its financial year. Earlier numbers stay. Defaults to the start of this financial year"),
        ],
        run: renumber,
    },
    Command {
        name: "attachment add",
        about: "Keep a file such as the supplier's bill with a voucher",
        writes: true,
        args: &[VOUCHER, arg("file", File, "File of up to 20 MB").must()],
        run: |c| {
            let company = c.company()?;
            let voucher = c.number("voucher")?.unwrap_or(0);
            let content = c.file("file")?;
            let name = std::path::Path::new(c.text("file"))
                .file_name()
                .map_or_else(|| "File".to_owned(), |name| name.to_string_lossy().into_owned());
            done(
                c.store.attach_file(company, voucher, &name, &content)?,
                format!("{name} attached"),
            )
        },
    },
    Command {
        name: "attachment list",
        about: "Files kept with vouchers",
        writes: false,
        args: &[arg("voucher", Number, "One voucher id").bare()],
        run: |c| {
            let company = c.company()?;
            let voucher = c.number("voucher")?;
            Ok(Output::Table(c.store.attachment_table(company, voucher)?))
        },
    },
    Command {
        name: "attachment save",
        about: "Copy an attached file to a folder",
        writes: false,
        args: &[
            arg("attachment", Number, "Attachment id").must().bare(),
            arg("folder", Text, "Full path of an existing folder").must(),
        ],
        run: |c| {
            let company = c.company()?;
            let id = c.number("attachment")?.unwrap_or(0);
            let (name, content) = c.store.attached_file(company, id)?;
            // The name came from a path once, but it is only a name here.
            let name: String = name
                .chars()
                .map(|c| if "\\/:*?\"<>|".contains(c) || c.is_control() { '_' } else { c })
                .collect();
            let path = std::path::Path::new(c.text("folder")).join(name);
            crate::tables::write_new(&path, &content)?;
            done(id, format!("Saved {}", path.display()))
        },
    },
    Command {
        name: "attachment delete",
        about: "Remove a file from a voucher",
        writes: true,
        args: &[arg("attachment", Number, "Attachment id").must().bare()],
        run: |c| {
            let company = c.company()?;
            let id = c.number("attachment")?.unwrap_or(0);
            c.store.detach_file(company, id)?;
            done(id, "Attachment removed")
        },
    },
    Command {
        name: "voucher print",
        about: "Receipt, payment voucher or other voucher as a page to print",
        writes: false,
        args: &[VOUCHER],
        run: |c| {
            let company = c.company()?;
            let voucher = c.number("voucher")?.unwrap_or(0);
            Ok(Output::Page(c.store.voucher_html(company, voucher)?))
        },
    },
    Command {
        name: "voucher advice",
        about: "Payment advice for a supplier, with the bills a payment is for. A page to print",
        writes: false,
        args: &[VOUCHER],
        run: |c| {
            let company = c.company()?;
            let voucher = c.number("voucher")?.unwrap_or(0);
            Ok(Output::Page(c.store.payment_advice(company, voucher)?.html))
        },
    },
    Command {
        name: "cheque print",
        about: "Print on a cheque leaf of 202 by 92 mm. Try it on plain paper first",
        writes: false,
        args: &[
            VOUCHER,
            arg("bearer", Flag, "Leave out the A/C payee crossing"),
            arg("right", Number, "Move everything right by this many mm. Negative moves left"),
            arg("down", Number, "Move everything down by this many mm. Negative moves up"),
        ],
        run: |c| {
            let company = c.company()?;
            let voucher = c.number("voucher")?.unwrap_or(0);
            let shift = (c.number("right")?.unwrap_or(0), c.number("down")?.unwrap_or(0));
            if shift.0.abs() > 100 || shift.1.abs() > 100 {
                return Err(Error::Validation("Move by at most 100 mm".into()));
            }
            Ok(Output::Page(c.store.cheque_html(
                company,
                voucher,
                !c.flag("bearer"),
                shift,
            )?))
        },
    },
];

/// The ledger effect and voucher type for a standard type or one of the
/// company's own.
pub(super) fn entry_type(
    c: &Context<'_>,
    company: i64,
    name: &str,
) -> Result<(VoucherKind, Option<VoucherType>)> {
    let types = c.store.voucher_types(company)?;
    let own = types.iter().find(|t| t.name.eq_ignore_ascii_case(name));
    if let Some(own) = own {
        if !own.active {
            return Err(Error::Validation(format!("{} is not in use", own.name)));
        }
        if let Some(kind) = own.kind() {
            // A standard type keeps its usual numbers until they are changed.
            let standard = own.name.eq_ignore_ascii_case(base_name(kind));
            return Ok((kind, (!standard).then(|| own.clone())));
        }
        return Err(Error::Validation(format!(
            "{} vouchers do not post to the ledgers. See held create, order create and note create",
            own.name
        )));
    }
    if let Ok(kind) = voucher_kind(name) {
        return Ok((kind, None));
    }
    let names: Vec<(i64, String)> = types
        .into_iter()
        .map(|t| (t.id, t.name))
        .chain(VoucherKind::ALL.map(|kind| (0, base_name(kind).to_owned())))
        .collect();
    pick("voucher type", name, &names).map_err(|e| {
        let e = e.to_string();
        let stop = if e.ends_with('?') { "" } else { "." };
        Error::Validation(format!(
            "{e}{stop} Standard types are {}",
            trade::TYPES.join(", ")
        ))
    })?;
    Err(Error::Validation(format!(
        "Write the voucher type {name} in full"
    )))
}

fn capital(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

fn type_list(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    let mut table = ReportTable::new(
        "Voucher types",
        &c.store.company_name(company)?,
        "",
        &[
            ("Name", Column::Text),
            ("Behaves as", Column::Text),
            ("Numbering", Column::Text),
            ("Next number", Column::Text),
            ("Restarts", Column::Text),
            ("In use", Column::Text),
        ],
    );
    let today = super::today();
    let mut types = c.store.voucher_types(company)?;
    for kind in VoucherKind::ALL {
        if !types
            .iter()
            .any(|t| t.name.eq_ignore_ascii_case(base_name(kind)))
        {
            types.push(VoucherType::new(base_name(kind), kind));
        }
    }
    types.sort_by_key(|t| t.name.to_lowercase());
    for t in types {
        let next = match t.kind() {
            Some(kind) if t.name.eq_ignore_ascii_case(base_name(kind)) => {
                c.store.next_voucher_number(company, kind, &today)?
            }
            Some(_) if t.numbering == "Automatic" => {
                c.store.next_type_number(company, &t, &today)?
            }
            _ => String::new(),
        };
        table.push(vec![
            t.name.into(),
            t.base.into(),
            t.numbering.into(),
            next.into(),
            t.restart.into(),
            if t.active { "Yes" } else { "No" }.into(),
        ]);
    }
    Ok(Output::Table(table))
}

fn renumber(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    let name = c.text("type").to_owned();
    let known = c
        .store
        .voucher_types(company)?
        .into_iter()
        .find(|t| t.name.eq_ignore_ascii_case(&name));
    let voucher_type = match known {
        Some(known) => known,
        None => {
            let kind = voucher_kind(&name)?;
            VoucherType::new(base_name(kind), kind)
        }
    };
    let from = match c.date("from")? {
        Some(from) => from,
        None => c.store.financial_year(company, &super::today())?.from,
    };
    let changes = c.store.renumber_vouchers(company, &voucher_type, &from)?;
    let sent = matches!(
        voucher_type.kind(),
        Some(VoucherKind::Sales | VoucherKind::CreditNote | VoucherKind::DebitNote)
    ) && !changes.is_empty();
    Ok(Output::Value(json!({
        "message": format!("{} {} vouchers get a new number", changes.len(), voucher_type.name),
        "changes": changes
            .iter()
            .map(|v| json!({ "voucher": v.voucher, "date": v.date, "old": v.old, "new": v.new }))
            .collect::<Vec<_>>(),
        "note": sent.then_some("Copies already given to customers still show the old numbers"),
    })))
}

fn type_save(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    let name = c.text("name").to_owned();
    let base = c.optional("base").map(voucher_kind).transpose()?;
    let known = c
        .store
        .voucher_types(company)?
        .into_iter()
        .find(|t| t.name.eq_ignore_ascii_case(&name));
    let standard = VoucherKind::ALL
        .into_iter()
        .find(|kind| base_name(*kind).eq_ignore_ascii_case(&name));
    let mut draft = match (known, base.or(standard)) {
        (Some(known), None) => known,
        (Some(known), Some(kind)) => {
            if known.kind() != Some(kind) {
                return Err(Error::Validation(format!(
                    "{} already behaves as {}",
                    known.name, known.base
                )));
            }
            known
        }
        (None, Some(kind)) => {
            if standard.is_some_and(|s| s != kind) {
                return Err(Error::Validation(format!("{name} is a standard type")));
            }
            VoucherType::new(&name, kind)
        }
        (None, None) => {
            return Err(Error::Validation(format!(
                "{name} is new. Say what it behaves as with --base"
            )))
        }
    };
    if let Some(rename) = c.optional("rename") {
        if standard.is_some() {
            return Err(Error::Validation("Standard types keep their name".into()));
        }
        draft.name = rename.to_owned();
    }
    // Spaces next to the number can be wanted.
    if let Some(prefix) = c.given_exactly("prefix") {
        draft.prefix = prefix.to_owned();
    }
    if let Some(suffix) = c.given_exactly("suffix") {
        draft.suffix = suffix.to_owned();
    }
    let bad = |_| Error::Validation("Give a number that is not negative".into());
    if let Some(digits) = c.number("digits")? {
        draft.width = usize::try_from(digits).map_err(bad)?;
    }
    if let Some(start) = c.number("start")? {
        draft.start = u64::try_from(start).map_err(bad)?;
    }
    if let Some(restart) = c.optional("restart") {
        draft.restart = capital(restart);
    }
    if let Some(numbering) = c.optional("numbering") {
        draft.numbering = capital(numbering);
    }
    if let Some(active) = c.optional("active") {
        draft.active = active == "yes";
    }
    let id = c.store.save_voucher_type(company, &draft)?;
    draft.id = id;
    let next = if draft.numbering == "Automatic" && draft.kind().is_some() {
        c.store.next_type_number(company, &draft, &super::today())?
    } else {
        String::new()
    };
    let long = next.chars().count() > 16
        && matches!(
            draft.kind(),
            Some(VoucherKind::Sales | VoucherKind::CreditNote | VoucherKind::DebitNote)
        );
    Ok(Output::Value(json!({
        "id": id,
        "next_number": next,
        "message": format!("Voucher type {} saved", draft.name),
        "warning": long.then_some("GST allows at most 16 characters in an invoice number"),
    })))
}

fn held_create(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    let (kind, own) = entry_type(c, company, c.text("type"))?;
    let postings = trade::postings(c, company)?;
    if postings.is_empty() {
        return Err(Error::Validation(
            "Give at least one --debit and one --credit".into(),
        ));
    }
    let party_lines = trade::party_lines(c, company, &postings)?;
    let hold = Hold::parse(c.text("hold"))?;
    let draft = HeldVoucher {
        id: 0,
        hold,
        kind,
        voucher_type_id: own.map(|t| t.id),
        date: c.date_or_today("date")?,
        until: c.date("until")?,
        narration: c.text("narration").to_owned(),
        postings,
        party_lines,
        voucher_id: None,
        dropped: false,
        entry: None,
    };
    let id = c.store.hold_voucher(company, &draft)?;
    done(
        id,
        format!(
            "{} voucher held. It does not affect the books",
            hold.as_str()
        ),
    )
}

fn held_list(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    let day = c.date_or_today("as-of")?;
    let only = c.optional("hold").map(Hold::parse).transpose()?;
    let names: HashMap<i64, String> = c
        .store
        .ledgers(company)?
        .into_iter()
        .map(|l| (l.id, l.name))
        .collect();
    let types: HashMap<i64, String> = c
        .store
        .voucher_types(company)?
        .into_iter()
        .map(|t| (t.id, t.name))
        .collect();
    let mut table = ReportTable::new(
        "Held vouchers",
        &c.store.company_name(company)?,
        &format!("As of {day}"),
        &[
            ("Id", Column::Text),
            ("Held as", Column::Text),
            ("Date", Column::Date),
            ("Until", Column::Date),
            ("Type", Column::Text),
            ("Debit", Column::Text),
            ("Credit", Column::Text),
            ("Amount", Column::Money),
            ("Narration", Column::Text),
            ("State", Column::Text),
        ],
    );
    for held in c.store.held_vouchers(company)? {
        if only.is_some_and(|only| only != held.hold) || !(held.open() || c.flag("all")) {
            continue;
        }
        let side = |debit: bool| {
            held.postings
                .iter()
                .filter(|p| (p.amount > 0) == debit)
                .filter_map(|p| names.get(&p.ledger_id).cloned())
                .collect::<Vec<_>>()
                .join(", ")
        };
        let total: i128 = held
            .postings
            .iter()
            .filter(|p| p.amount > 0)
            .map(|p| i128::from(p.amount))
            .sum();
        let state = match held.voucher_id {
            Some(voucher) => format!("Posted as voucher {voucher}"),
            None if held.dropped => "Dropped".into(),
            None if held.hold == Hold::PostDated && held.date <= day => "Due".into(),
            None => "Waiting".into(),
        };
        let kind = held.voucher_type_id.and_then(|id| types.get(&id).cloned());
        table.push_styled(
            vec![
                held.id.to_string().into(),
                held.hold.as_str().into(),
                held.date.as_str().into(),
                held.until.clone().unwrap_or_default().into(),
                kind.unwrap_or_else(|| base_name(held.kind).into()).into(),
                side(true).into(),
                side(false).into(),
                total.into(),
                held.narration.as_str().into(),
                state.into(),
            ],
            RowStyle::Normal,
            0,
            held.voucher_id,
        );
    }
    Ok(Output::Table(table))
}
