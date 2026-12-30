//! Entering many records at once from an Excel or CSV file. Each row becomes
//! one command, and the columns are its options.
use super::{arg, commands, play_all, Arg, Command, Context, Kind, Kind::*, Output};
use crate::{
    bank_statements::bank_date,
    sheets,
    tables::{ColumnKind as Column, ReportTable},
    Error, Result,
};
use serde_json::{json, Map, Value};

/// What a sheet can hold, and the command its rows run.
const KINDS: &[(&str, &str)] = &[
    ("ledgers", "ledger create"),
    ("ledger changes", "ledger update"),
    ("groups", "group create"),
    ("items", "item create"),
    ("units", "unit create"),
    ("godowns", "godown create"),
    ("stock groups", "stock-group create"),
    ("prices", "price set"),
    ("vouchers", "voucher post"),
    ("invoices", "invoice create"),
    ("receipts", "party receive"),
    ("payments", "party pay"),
    ("orders", "order create"),
    ("credit terms", "ledger terms"),
    ("employees", "employee create"),
    ("attendance", "attendance set"),
    ("work", "attendance work"),
];

const AS: Arg = arg(
    "as",
    Choice(&[
        "ledgers",
        "ledger changes",
        "groups",
        "items",
        "units",
        "godowns",
        "stock groups",
        "prices",
        "vouchers",
        "invoices",
        "receipts",
        "payments",
        "orders",
        "credit terms",
        "employees",
        "attendance",
        "work",
    ]),
    "What the rows are",
)
.must();

pub(super) const COMMANDS: &[Command] = &[
    Command {
        name: "sheet columns",
        about: "Columns an Excel or CSV file of records can have. Add --output FILE.xlsx for an empty one to fill in",
        writes: false,
        args: &[AS],
        run: |c| {
            let command = target(c)?;
            let columns: Vec<_> = columns(command);
            let names: Vec<(&str, Column)> =
                columns.iter().map(|c| (c.title.as_str(), Column::Text)).collect();
            let mut table = ReportTable::new(&format!("Columns for {}", c.text("as")), "", "", &names);
            table.push(columns.iter().map(|c| c.help.clone().into()).collect());
            Ok(Output::Table(table))
        },
    },
    Command {
        name: "sheet import",
        about: "Enter every row of an Excel or CSV file, or none if one is refused. See sheet columns",
        writes: true,
        args: &[arg("file", File, "Excel or CSV file").must().bare(), AS],
        run: |c| {
            let command = target(c)?;
            let rows = sheets::read_rows(&c.file("file")?)?;
            let entries = entries(command, &rows)?;
            let count = entries.len();
            play_all(c, &entries)?;
            Ok(Output::Value(json!({
                "message": format!("{count} {} entered", c.text("as")),
                "entered": count,
            })))
        },
    },
];

fn target(c: &Context<'_>) -> Result<&'static Command> {
    let wanted = c.text("as");
    KINDS
        .iter()
        .find(|(name, _)| *name == wanted)
        .and_then(|(_, command)| commands().find(|c| c.name == *command))
        .ok_or_else(|| Error::Validation(format!("There are no sheets of {wanted}")))
}

#[derive(Clone, Copy, PartialEq)]
enum Place {
    /// An option of the command.
    Option(&'static Arg),
    /// A part of one line of the document.
    Line(&'static Arg, &'static str),
    /// The ledger, debit and credit of one line of a voucher.
    Posting(&'static str),
}

struct SheetColumn {
    title: String,
    place: Place,
    help: String,
}

impl PartialEq for Arg {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
    }
}

fn columns(command: &'static Command) -> Vec<SheetColumn> {
    let title = |name: &str| {
        let mut text = name.replace('-', " ");
        if let Some(first) = text.get_mut(..1) {
            first.make_ascii_uppercase();
        }
        text
    };
    let mut found = Vec::new();
    let voucher = command.name == "voucher post";
    for option in command.args {
        if voucher && matches!(option.name, "debit" | "credit") {
            continue;
        }
        if matches!(option.kind, Kind::Fields) {
            let mut parts = option.help.split(';');
            let first = parts.next().unwrap_or_default().trim();
            let keys = parts.filter_map(|part| part.split_once('='));
            let keys = std::iter::once((first, "Stock item")).chain(keys);
            for (key, example) in keys {
                let key = key.trim();
                // The ledger of the whole document has the column of that name.
                if command.args.iter().any(|a| a.name == key) {
                    continue;
                }
                found.push(SheetColumn {
                    title: title(key),
                    place: Place::Line(option, key),
                    help: if example == "..." {
                        "Optional".into()
                    } else {
                        example.to_owned()
                    },
                });
            }
            continue;
        }
        found.push(SheetColumn {
            title: title(option.name),
            place: Place::Option(option),
            help: match option.kind {
                Kind::Choice(options) => options.join(" or "),
                Kind::Flag => format!("{}. Yes or no", option.help),
                _ if option.required => format!("{}. Needed", option.help),
                _ => option.help.to_owned(),
            },
        });
    }
    if voucher {
        for (key, help) in [
            (
                "ledger",
                "One ledger on each row. Rows without a type and date belong to the voucher above",
            ),
            ("debit", "Amount"),
            ("credit", "Amount"),
        ] {
            found.push(SheetColumn {
                title: title(key),
                place: Place::Posting(key),
                help: help.into(),
            });
        }
    }
    found
}

fn plain(text: &str) -> String {
    let text: String = text
        .chars()
        .map(|c| {
            if c.is_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                ' '
            }
        })
        .collect();
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn place_of(columns: &[SheetColumn], heading: &str) -> Option<Place> {
    let heading = plain(heading);
    let known = |name: &str| {
        columns
            .iter()
            .find(|column| plain(&column.title) == name)
            .map(|column| column.place)
    };
    known(&heading).or_else(|| {
        let other: &[&str] = match heading.as_str() {
            "quantity" => &["qty", "opening qty"],
            "price" => &["rate"],
            "stock item" | "item name" | "ledger name" | "name of item" => {
                &["item", "name", "ledger"]
            }
            "customer" | "supplier" | "party name" | "ledger" => &["party", "name"],
            "group" | "parent" | "account group" => &["under", "group"],
            "opening balance" => &["opening"],
            "opening quantity" => &["opening qty"],
            "voucher number" | "voucher no" | "invoice number" | "invoice no" | "bill no" => {
                &["number"]
            }
            "voucher type" => &["type"],
            "voucher date" | "invoice date" => &["date"],
            "gst" | "gst rate" | "tax rate" => &["gst rate"],
            "hsn code" | "hsn sac" => &["hsn"],
            "uom" => &["unit"],
            "remarks" => &["narration"],
            "gstin uin" => &["gstin"],
            _ => &[],
        };
        other.iter().find_map(|name| known(name))
    })
}

/// The rows as entries of a batch. Rows that only add lines belong to the
/// entry above them.
fn entries(command: &'static Command, rows: &[Vec<String>]) -> Result<Vec<Value>> {
    let columns = columns(command);
    let filled = |row: &Vec<String>| row.iter().any(|cell| !cell.trim().is_empty());
    let places = |row: &Vec<String>| -> Vec<(usize, Option<Place>)> {
        row.iter()
            .enumerate()
            .filter(|(_, cell)| !cell.trim().is_empty())
            .map(|(at, cell)| (at, place_of(&columns, cell)))
            .collect()
    };
    // Titles may stand above the headings.
    let head = rows
        .iter()
        .position(|row| filled(row) && places(row).iter().all(|(_, place)| place.is_some()))
        .or_else(|| {
            rows.iter().position(|row| {
                places(row)
                    .iter()
                    .filter(|(_, place)| place.is_some())
                    .count()
                    > 1
            })
        })
        .ok_or_else(|| {
            Error::Validation(format!(
                "The file has no row of headings. It can have {}",
                titles(&columns)
            ))
        })?;
    let mut layout = Vec::new();
    for (at, place) in places(&rows[head]) {
        let place = place.ok_or_else(|| {
            Error::Validation(format!(
                "The column \"{}\" is not known. Use {}",
                rows[head][at],
                titles(&columns)
            ))
        })?;
        layout.push((at, place));
    }
    let mut found: Vec<(usize, Map<String, Value>)> = Vec::new();
    for (index, row) in rows.iter().enumerate().skip(head + 1) {
        if !filled(row) {
            continue;
        }
        // The explanations under the headings of an empty sheet.
        let explains = layout.iter().all(|(at, place)| {
            let text = row.get(*at).map_or("", |cell| cell.trim());
            columns
                .iter()
                .any(|column| column.place == *place && column.help == text)
        });
        if explains {
            continue;
        }
        let refuse = |text: String| Error::Validation(format!("Row {}: {text}", index + 1));
        let mut own = Map::new();
        let mut line = Map::new();
        let mut list = None;
        let mut posting = [""; 3];
        let mut many: Vec<(&str, Value)> = Vec::new();
        for (at, place) in &layout {
            let text = row.get(*at).map_or("", |cell| cell.trim());
            if text.is_empty() {
                continue;
            }
            match place {
                Place::Option(option) => {
                    if let Some(value) = option_value(option, text).map_err(refuse)? {
                        if option.many {
                            many.push((option.name, value));
                        } else {
                            own.insert(option.name.into(), value);
                        }
                    }
                }
                Place::Line(option, key) => {
                    list = Some(option.name);
                    line.insert(key.to_lowercase(), json!(text));
                }
                Place::Posting(key) => {
                    let at = ["ledger", "debit", "credit"].iter().position(|k| k == key);
                    posting[at.unwrap_or(0)] = text;
                }
            }
        }
        if let Some(name) = list {
            many.push((name, Value::Object(line)));
        }
        let [ledger, debit, credit] = posting;
        for (name, amount) in [("debit", debit), ("credit", credit)] {
            if !amount.is_empty() && !matches!(amount, "0" | "0.00") {
                if ledger.is_empty() {
                    return Err(refuse("the ledger is missing".into()));
                }
                many.push((name, json!(format!("{ledger}={amount}"))));
            }
        }
        if !ledger.is_empty() && many.is_empty() {
            return Err(refuse(format!("{ledger} has no amount")));
        }
        let same = found.last().is_some_and(|(_, above)| {
            own.iter()
                .all(|(name, value)| above.get(name) == Some(value))
                && (own.is_empty() || own.contains_key("number"))
        });
        if !(same && !many.is_empty()) {
            found.push((index + 1, own));
        }
        if let Some((_, entry)) = found.last_mut() {
            for (name, value) in many {
                if let Value::Array(values) = entry.entry(name).or_insert_with(|| json!([])) {
                    values.push(value);
                }
            }
        }
    }
    if found.is_empty() {
        return Err(Error::Validation("The file has no rows".into()));
    }
    Ok(found
        .into_iter()
        .map(|(row, args)| json!({ "row": row, "command": command.name, "args": args }))
        .collect())
}

fn titles(columns: &[SheetColumn]) -> String {
    columns
        .iter()
        .map(|column| column.title.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

fn option_value(option: &Arg, text: &str) -> std::result::Result<Option<Value>, String> {
    Ok(Some(match option.kind {
        Kind::Flag => match text.to_lowercase().as_str() {
            "yes" | "y" | "true" | "1" => json!(true),
            "no" | "n" | "false" | "0" | "-" => return Ok(None),
            _ => return Err(format!("write yes or no under {}", option.name)),
        },
        Kind::Date => json!(bank_date(text).ok_or_else(|| format!(
            "\"{text}\" is not a date. Write it as 2026-04-01 or 01-04-2026"
        ))?),
        Kind::Choice(options) => {
            let wanted = plain(text);
            json!(options
                .iter()
                .find(|name| plain(name) == wanted)
                .copied()
                .unwrap_or(text))
        }
        Kind::Amount => json!(text.replace(',', "")),
        _ => json!(text),
    }))
}
