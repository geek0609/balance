//! Suppliers' bills in PDF files and photos, read into purchase invoices.
use super::{arg, entry::preview_invoice, play_all, Arg, Command, Context, Kind::*, Output};
use crate::sharing::Cached as _;
use crate::{
    bills::{self, Bill},
    format_amount, format_quantity,
    gst::{Head, TaxBook},
    inventory::InvoiceKind,
    parse_date,
    tables::{ColumnKind as Column, ReportTable},
    Error, Result, Store,
};
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Map, Value};

const FILE: Arg = arg(
    "file",
    File,
    "The bill as PDF, or a PNG, JPEG or TIFF picture of it",
)
.must()
.bare();
const PASSWORD: Arg = arg("pdf-password", Secret, "Password of the PDF file");
const PARTY: Arg = arg(
    "party",
    Name,
    "Supplier. Defaults to the ledger with the GSTIN on the bill, or its name",
);
const LEDGER: Arg = arg(
    "ledger",
    Name,
    "Purchase or expense ledger. Defaults to the one used for this supplier last time",
);
const BILL_NUMBER: Arg = arg(
    "supplier-number",
    Text,
    "Number of the bill, when it was read wrong",
);
const BILL_DATE: Arg = arg(
    "supplier-date",
    Date,
    "Date of the bill, when it was read wrong",
);
const DATE: Arg = arg(
    "date",
    Date,
    "Date of the voucher. Defaults to that of the bill",
);

pub(super) const COMMANDS: &[Command] = &[
    Command {
        name: "bill read",
        about: "Read a supplier's bill from a PDF or photo: supplier, number, date, items, tax and total, with the purchase invoice it would make",
        writes: false,
        args: &[
            FILE,
            PASSWORD,
            PARTY,
            LEDGER,
            BILL_NUMBER,
            BILL_DATE,
            DATE,
            arg("no-text", Flag, "Leave out the text of the bill"),
        ],
        run: |c| {
            let (_, mut answer) = study(c)?;
            if c.flag("no-text") {
                answer.remove("text");
            }
            Ok(Output::Value(Value::Object(answer)))
        },
    },
    Command {
        name: "bill enter",
        about: "Read a supplier's bill from a PDF or photo and enter it as a purchase invoice, with the file attached. It is refused when the amounts do not add up",
        writes: true,
        args: &[
            FILE,
            PASSWORD,
            PARTY,
            LEDGER,
            BILL_NUMBER,
            BILL_DATE,
            DATE,
            arg("create-supplier", Flag, "Create the supplier when there is no ledger with the GSTIN"),
            arg("credit-days", Number, "Credit period in days"),
            arg("no-credit", Flag, "The law allows no input credit for this purchase"),
        ],
        run: enter,
    },
    Command {
        name: "bill folder",
        about: "Enter every supplier's bill in a folder that is read without doubt, and list the others with the reason. Bills entered already are left alone, so it can run again",
        writes: true,
        args: &[
            arg("folder", Text, "Folder with PDF files and pictures").must().bare(),
            arg("create-supplier", Flag, "Create suppliers when there is no ledger with the GSTIN"),
            arg("pictures", Flag, "Enter pictures too. Without it they are only listed, as a digit of the number or date may be read wrong"),
        ],
        run: folder,
    },
];

fn enter(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    let (bytes, mut answer) = study(c)?;
    if answer["supplier"]["ledger"].is_null() && c.flag("create-supplier") {
        let create = answer["supplier"]["create"].clone();
        if create.is_null() {
            return Err(Error::Validation(
                "The bill does not show who it is from. Create the supplier and name it with --party".into(),
            ));
        }
        play_all(c, &[create.clone()])?;
        c.values
            .insert("party".into(), create["args"]["name"].clone());
        (_, answer) = study(c)?;
    }
    if let Some(problems) = answer["problems"]
        .as_array()
        .filter(|list| !list.is_empty())
    {
        let list: Vec<&str> = problems.iter().filter_map(Value::as_str).collect();
        return Err(Error::Validation(list.join(". ")));
    }
    let mut entry = answer["entry"].clone();
    for name in ["credit-days", "no-credit"] {
        if let Some(value) = c.values.get(name) {
            entry["args"][name] = value.clone();
        }
    }
    let made = play_all(c, &[entry]).map_err(plain)?;
    let made = made.into_iter().next().unwrap_or_default();
    let voucher = made["voucher"].as_i64().unwrap_or(0);
    let name = std::path::Path::new(c.text("file"))
        .file_name()
        .map_or_else(
            || "Bill".to_owned(),
            |name| name.to_string_lossy().into_owned(),
        );
    c.store.attach_file(company, voucher, &name, &bytes)?;
    let mut done = match made {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    done.insert("supplier".into(), answer["supplier"]["ledger"].clone());
    done.insert("supplier_number".into(), answer["number"].clone());
    done.insert("total".into(), answer["total"].clone());
    done.insert("attached".into(), json!(name));
    if let Some(warnings) = answer.get("check") {
        done.insert("check".into(), warnings.clone());
    }
    Ok(Output::Value(Value::Object(done)))
}

fn folder(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    let folder = c.text("folder").to_owned();
    let failed = |e: std::io::Error| Error::Validation(format!("Cannot read {folder}: {e}"));
    let mut files = Vec::new();
    for entry in std::fs::read_dir(&folder).map_err(failed)? {
        let path = entry.map_err(failed)?.path();
        let kind = path
            .extension()
            .map(|kind| kind.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        if super::menus::reader_of(&kind) == Some("bill enter") {
            files.push((path, kind));
        }
    }
    files.sort();
    let mut table = ReportTable::new(
        "Bills of a folder",
        &c.store.company_name(company)?,
        &folder,
        &[
            ("File", Column::Text),
            ("Supplier", Column::Text),
            ("Bill", Column::Text),
            ("Date", Column::Date),
            ("Total", Column::Money),
            ("Result", Column::Text),
            ("Voucher", Column::Count),
        ],
    );
    table.indian_digits = true;
    let given = c.values.clone();
    let mut entered = 0;
    for (path, kind) in files {
        let mut values = given.clone();
        values.insert("file".into(), json!(path.to_string_lossy()));
        c.values = values;
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        // One bill that fails takes nothing else with it.
        c.store.conn.execute_batch("SAVEPOINT bill")?;
        let known = study(c).map(|(_, answer)| answer);
        let result = if kind != "pdf" && !c.flag("pictures") && known.is_ok() {
            Err(Error::Validation(
                "A picture. Compare it and use bill enter, or --pictures".into(),
            ))
        } else {
            known
                .as_ref()
                .map_err(|e| Error::Validation(e.to_string()))
                .and_then(|_| enter(c))
        };
        let (words, voucher) = match result {
            Ok(Output::Value(done)) => {
                c.store.conn.execute_batch("RELEASE bill")?;
                entered += 1;
                let check = done["check"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str);
                let mut words = vec!["Entered"];
                words.extend(check);
                (words.join(". "), done["voucher"].as_i64())
            }
            Ok(_) => (String::new(), None),
            Err(error) => {
                c.store
                    .conn
                    .execute_batch("ROLLBACK TO bill; RELEASE bill")?;
                (error.to_string(), None)
            }
        };
        let known = known.unwrap_or_default();
        let text =
            |value: Option<&Value>| value.and_then(Value::as_str).unwrap_or_default().to_owned();
        let supplier = known.get("supplier");
        let supplier = match supplier.map(|s| &s["ledger"]).and_then(Value::as_str) {
            Some(ledger) => ledger.to_owned(),
            None => text(supplier.map(|s| &s["name"])),
        };
        table.push(vec![
            name.into(),
            supplier.into(),
            text(known.get("number")).into(),
            text(known.get("date")).into(),
            known
                .get("total")
                .and_then(Value::as_str)
                .and_then(|total| super::amount(total).ok())
                .map(i128::from)
                .into(),
            words.into(),
            voucher.into(),
        ]);
    }
    c.values = given;
    table.notes.push(match table.rows.len() {
        0 => "There is no PDF file or picture in the folder.".into(),
        all => format!("{entered} of {all} bills entered."),
    });
    Ok(Output::Table(table))
}

fn plain(error: Error) -> Error {
    Error::Validation(error.to_string().trim_start_matches("Entry 1: ").to_owned())
}

/// The bill with everything known about it.
fn study(c: &mut Context<'_>) -> Result<(Vec<u8>, Map<String, Value>)> {
    let company = c.company()?;
    let bytes = c.file("file")?;
    let mut own = vec![c.store.gst_profile(company)?.tax_id];
    own.extend(
        c.store
            .gst_registrations(company)?
            .into_iter()
            .map(|r| r.gstin),
    );
    own.retain(|gstin| !gstin.is_empty());
    let password = c
        .given_exactly("pdf-password")
        .unwrap_or_default()
        .to_owned();
    let (mut bill, lines, scanned) = bills::read(&bytes, &password, &own)?;
    if let Some(number) = c.optional("supplier-number") {
        bill.number = number.to_owned();
    }
    if let Some(date) = c.date("supplier-date")? {
        bill.date = date;
    }
    let mut problems: Vec<String> = Vec::new();
    let mut check: Vec<String> = Vec::new();
    let text: Vec<String> = lines.iter().map(bills::TextLine::text).collect();

    let party = match c.optional("party") {
        Some(_) => Some(c.ledger(company, "party")?),
        None => supplier(c.store, company, &bill, &text)?,
    };
    let party_name = match party {
        Some(id) => c
            .store
            .ledgers(company)?
            .into_iter()
            .find(|l| l.id == id)
            .map(|l| l.name),
        None => None,
    };
    let mut from = json!({"ledger": party_name, "name": bill.supplier, "gstin": bill.gstin});
    if party.is_none() {
        problems.push(match bill.gstin.as_str() {
            "" => "The supplier has no ledger. Name it with --party".into(),
            gstin => format!("No ledger has the GSTIN {gstin}. Use --create-supplier, or name the supplier with --party"),
        });
        if !bill.supplier.is_empty() {
            let mut args = json!({"name": bill.supplier, "under": "Sundry Creditors"});
            if !bill.gstin.is_empty() {
                args["gstin"] = json!(bill.gstin);
            }
            from["create"] = json!({"command": "ledger create", "args": args});
        }
    }
    if bill.number.is_empty() {
        problems
            .push("The number of the bill was not found. Give it with --supplier-number".into());
    }
    if bill.date.is_empty() {
        problems.push("The date of the bill was not found. Give it with --supplier-date".into());
    } else if bill.date > super::today() {
        problems.push(format!(
            "The bill is dated {}, which is in the future",
            bill.date
        ));
    }
    if !bill.adds_up {
        problems.push("The taxable value, taxes and total that were read do not add up. Enter this bill with invoice create".into());
    }
    if let (Some(party), false) = (party, bill.number.is_empty()) {
        let known: Option<(i64, String)> = c
            .store
            .conn
            .read_row(
                "SELECT v.id, v.reference FROM invoices i JOIN vouchers v ON v.id = i.voucher_id
                 WHERE i.company_id = ?1 AND i.kind = 'Purchase' AND i.party_ledger_id = ?2 AND i.external_reference = ?3 COLLATE NOCASE
                   AND NOT EXISTS(SELECT 1 FROM invoice_reversals r WHERE r.invoice_id = i.id)",
                params![company, party, bill.number],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((voucher, number)) = known {
            problems.push(format!(
                "This bill is entered already as {number}, voucher {voucher}"
            ));
        }
    }
    if !own.is_empty() && !bill.for_us {
        check.push(
            "The bill does not show this company's GSTIN, so its tax may not be credited".into(),
        );
    }
    if scanned {
        check.push("The bill was read from a picture. Compare the number and date with it".into());
    }

    let mut items = Vec::new();
    let mut all_known = bill.lines_add_up;
    let stock = c.store.stock_items(company)?;
    for line in &bill.lines {
        let item = known_item(c.store, company, &stock, &line.description)?;
        all_known &= item.is_some();
        items.push(json!({
            "description": line.description,
            "hsn": line.hsn,
            "qty": format_quantity(line.quantity.into()),
            "rate": format_amount(line.rate),
            "discount": line.discount,
            "amount": format_amount(line.amount),
            "item": item,
        }));
    }
    let money = |amount: Option<i64>| amount.map(format_amount);
    let mut answer = Map::new();
    let mut put = |name: &str, value: Value| answer.insert(name.into(), value);
    put("supplier", from);
    put("number", json!(bill.number));
    put("date", json!(bill.date));
    put("taxable", json!(money(bill.taxable)));
    for (name, tax) in ["cgst", "sgst", "igst", "cess"].iter().zip(bill.taxes) {
        if tax != 0 {
            put(name, json!(format_amount(tax)));
        }
    }
    if bill.round_off != 0 {
        put("round_off", json!(format_amount(bill.round_off)));
    }
    put("total", json!(money(bill.total)));
    put("adds_up", json!(bill.adds_up));
    put("items", json!(items));
    if let (Some(party), Some(name), Some(taxable), true) =
        (party, &party_name, bill.taxable, bill.adds_up)
    {
        let mut args = Map::new();
        args.insert("kind".into(), json!("purchase"));
        args.insert("party".into(), json!(name));
        args.insert("supplier-number".into(), json!(bill.number));
        args.insert("supplier-date".into(), json!(bill.date));
        let date = c.date("date")?.unwrap_or_else(|| bill.date.clone());
        args.insert("date".into(), json!(date));
        let ledger = match c.optional("ledger") {
            Some(_) => Some(c.ledger(company, "ledger")?),
            None => last_used(c.store, company, party)?,
        };
        let ledger = match ledger {
            Some(id) => Ok(id),
            None => super::trade::trade_ledger(c, company, InvoiceKind::Purchase),
        };
        match ledger.and_then(|ledger| {
            settle(
                c.store, company, &bill, ledger, &items, all_known, taxable, args,
            )
        }) {
            Ok(args) => {
                if !all_known && !items.is_empty() {
                    check.push("Not every item on the bill is a stock item, so only the value is entered and no stock comes in".into());
                }
                put("entry", json!({"command": "invoice create", "args": args}));
            }
            Err(error) => problems.push(error.to_string()),
        }
    }
    if !check.is_empty() {
        put("check", json!(check));
    }
    put("problems", json!(problems));
    put("text", json!(text));
    Ok((bytes, answer))
}

/// The values for an invoice that comes to the total of the bill.
#[allow(clippy::too_many_arguments)]
fn settle(
    store: &mut Store,
    company: i64,
    bill: &Bill,
    ledger: i64,
    items: &[Value],
    all_known: bool,
    taxable: i64,
    mut args: Map<String, Value>,
) -> Result<Map<String, Value>> {
    let ledgers = store.ledgers(company)?;
    let name = |id: i64| {
        ledgers
            .iter()
            .find(|l| l.id == id)
            .map_or("", |l| l.name.as_str())
    };
    args.insert("ledger".into(), json!(name(ledger)));
    let mut charges = Vec::new();
    if all_known {
        let lines: Vec<Value> = items
            .iter()
            .map(|item| {
                let mut line =
                    json!({"item": item["item"], "qty": item["qty"], "rate": item["rate"]});
                if item["discount"] != "" {
                    line["discount"] = item["discount"].clone();
                }
                line
            })
            .collect();
        args.insert("line".into(), json!(lines));
    } else {
        charges.push(format!("{}={}", name(ledger), format_amount(taxable)));
    }
    if bill.round_off != 0 {
        let under = store.ledgers_under(
            company,
            &["Indirect Expenses", "Indirect Incomes", "Direct Expenses"],
        )?;
        let round = ledgers
            .iter()
            .filter(|l| under.contains(&l.id))
            .find(|l| l.name.to_lowercase().contains("round"))
            .ok_or_else(|| {
                Error::Validation(
                    "The bill is rounded. Create a ledger Round Off under Indirect Expenses first"
                        .into(),
                )
            })?;
        charges.push(format!("{}={}", round.name, format_amount(bill.round_off)));
    }
    if !charges.is_empty() {
        args.insert("charge".into(), json!(charges));
    }
    let total = bill.total.map(i128::from);
    // The rates of the books come first. Where they give another tax, that on
    // the bill counts.
    if preview_invoice(store, company, &args).is_ok_and(|shown| Some(shown.total) == total) {
        return Ok(args);
    }
    let book = TaxBook::load(&store.conn, company)?;
    let taxes = [Head::Central, Head::State, Head::Integrated, Head::Cess]
        .into_iter()
        .zip(bill.taxes)
        .filter(|(_, tax)| *tax != 0)
        .map(|(head, tax)| {
            Ok(format!(
                "{}={}",
                name(book.tax_ledger(head, false, 0)?),
                format_amount(tax)
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    if taxes.is_empty() {
        args.insert("no-gst".into(), json!(true));
    } else {
        args.insert("tax".into(), json!(taxes));
    }
    let shown = preview_invoice(store, company, &args)?;
    if Some(shown.total) == total {
        Ok(args)
    } else {
        Err(Error::Validation(format!(
            "The invoice would come to {} and the bill to {}",
            crate::format_amount(i64::try_from(shown.total).unwrap_or(0)),
            bill.total.map(format_amount).unwrap_or_default()
        )))
    }
}

fn supplier(store: &Store, company: i64, bill: &Bill, text: &[String]) -> Result<Option<i64>> {
    if !bill.gstin.is_empty() {
        let found: Vec<i64> = store
            .conn
            .prepare_cached(
                "SELECT l.id FROM ledgers l JOIN ledger_profiles p ON p.ledger_id = l.id
                 WHERE l.company_id = ?1 AND p.tax_id = ?2 COLLATE NOCASE LIMIT 2",
            )?
            .query_map(params![company, bill.gstin], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        if let [only] = found[..] {
            return Ok(Some(only));
        }
        if found.is_empty() {
            // One with the same name and another GSTIN is somebody else, or
            // another state of the same firm.
            return Ok(None);
        }
    }
    // A ledger named near the top of the bill.
    let under = store.ledgers_under(company, &["Sundry Creditors"])?;
    let top = text
        .iter()
        .take(12)
        .map(|line| words(line))
        .collect::<Vec<_>>();
    let mut found: Vec<(usize, i64)> = store
        .ledgers(company)?
        .iter()
        .filter(|ledger| under.contains(&ledger.id))
        .filter_map(|ledger| {
            let name = words(&ledger.name);
            (name.len() > 4 && top.iter().any(|line| line.contains(name.as_str())))
                .then_some((name.len(), ledger.id))
        })
        .collect();
    found.sort_unstable();
    Ok(match found[..] {
        [.., (second, _), (longest, _)] if second == longest => None,
        [.., (_, id)] => Some(id),
        [] => None,
    })
}

fn words(text: &str) -> String {
    let words: Vec<String> = text
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_owned)
        .collect();
    format!(" {} ", words.join(" "))
}

fn known_item(
    store: &Store,
    company: i64,
    stock: &[crate::inventory::StockItem],
    description: &str,
) -> Result<Option<String>> {
    let wanted = words(description);
    if let Some(item) = stock.iter().find(|item| words(&item.name) == wanted) {
        return Ok(Some(item.name.clone()));
    }
    let coded: Option<String> = store
        .conn
        .read_row(
            "SELECT i.name FROM stock_item_codes c JOIN stock_items i ON i.id = c.item_id
             WHERE i.company_id = ?1 AND c.code IN (SELECT value FROM json_each(?2)) LIMIT 1",
            params![
                company,
                json!(description.split_whitespace().collect::<Vec<_>>()).to_string()
            ],
            |r| r.get(0),
        )
        .optional()?;
    if coded.is_some() {
        return Ok(coded);
    }
    // The longest name that is a part of the description, if there is one.
    let mut within: Vec<&crate::inventory::StockItem> = stock
        .iter()
        .filter(|item| wanted.contains(&words(&item.name)))
        .collect();
    within.sort_by_key(|item| item.name.len());
    Ok(match within[..] {
        [.., second, longest] if second.name.len() == longest.name.len() => None,
        [.., longest] => Some(longest.name.clone()),
        [] => None,
    })
}

/// The ledger that the last purchase from a supplier went to.
fn last_used(store: &Store, company: i64, party: i64) -> Result<Option<i64>> {
    let found: Option<(i64, String)> = store
        .conn
        .read_row(
            "SELECT p.ledger_id, v.date FROM postings p JOIN vouchers v ON v.id = p.voucher_id JOIN invoices i ON i.voucher_id = v.id
             JOIN ledgers l ON l.id = p.ledger_id
             WHERE i.company_id = ?1 AND i.party_ledger_id = ?2 AND i.kind = 'Purchase' AND l.category = 'Expense'
             ORDER BY v.date DESC, v.id DESC, p.amount DESC LIMIT 1",
            params![company, party],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(found
        .filter(|(_, date)| parse_date(date).is_ok())
        .map(|(id, _)| id))
}
