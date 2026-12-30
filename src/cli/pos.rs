//! Bills over the counter: rates from the price list, paid in one go.
use super::{arg, gst, pair, play_all, trade, Command, Context, Kind::*, Output};
use crate::{
    format_amount,
    inventory::{InvoiceDiscount, InvoiceKind},
    Error, Result,
};
use serde_json::json;

const WALK_IN: &str = "Walk-in customers";

pub(super) const COMMANDS: &[Command] = &[
    Command {
        name: "pos sale",
        about: "Bill a customer at the counter and take the money. Rates come from the Standard price list",
        writes: true,
        args: &[
            arg("line", Fields, "Item name or barcode; qty=1; rate=50; discount=5%; godown=...; batch=...").must().many(),
            arg("party", Name, "Customer ledger. Defaults to Walk-in customers"),
            arg("paid", Text, "Cash, card or bank ledger=amount, when paid in more than one way").many(),
            arg("cash", Name, "Ledger that takes the rest. Defaults to Cash"),
            arg("tendered", Amount, "Cash handed over, to work out the change"),
            arg("tax-included", Flag, "The rates include GST, as an MRP does"),
            arg("ledger", Name, "Sales ledger. Defaults to the only one"),
            arg("round-off", Name, "Round the total to a rupee with this ledger"),
            arg("no-gst", Flag, "Do not work out GST"),
            trade::DATE,
            trade::NUMBER,
            trade::NARRATION,
            arg("voucher-type", Name, "Your own voucher type"),
        ],
        run: sale,
    },
    Command {
        name: "pos receipt",
        about: "The bill on a narrow roll of 80 mm",
        writes: false,
        args: &[arg("invoice", Name, "Invoice number or voucher id").must().bare()],
        run: |c| {
            let company = c.company()?;
            let voucher = gst::document(c, company, c.text("invoice"))?;
            Ok(Output::Page(c.store.receipt_html(company, voucher)?))
        },
    },
];

fn sale(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    let mut entries = Vec::new();
    let known = |c: &Context<'_>, name: &str| -> Result<Option<i64>> {
        Ok(c.store
            .ledgers(company)?
            .into_iter()
            .find(|l| l.name.eq_ignore_ascii_case(name))
            .map(|l| l.id))
    };
    let customer = c.optional("party").unwrap_or(WALK_IN).to_owned();
    let party = match known(c, &customer)? {
        Some(id) => id,
        None if c.optional("party").is_none() => {
            let group = c
                .store
                .account_groups(company)?
                .into_iter()
                .find(|group| group.name == "Sundry Debtors")
                .ok_or_else(|| Error::Validation("Give the customer with --party".into()))?;
            c.store.create_ledger_in_group(company, WALK_IN, group.id)?
        }
        None => c.ledger_named(company, &customer)?,
    };
    let mut draft = trade::invoice_draft(c, company, InvoiceKind::Sale, party)?;
    // Rates hold tax only when the business charges it.
    let charged = match trade::gst_choices(c, company, party)? {
        Some(choices) if c.flag("tax-included") => {
            c.store
                .apply_gst(company, &draft, &choices)?
                .draft
                .tax_amount
                != 0
        }
        _ => false,
    };
    if charged {
        for line in &mut draft.lines {
            let ledger = line.trade_ledger_id.unwrap_or(draft.trade_ledger_id);
            let rate = c
                .store
                .gst_rate(company, Some(line.item_id), Some(ledger), &draft.date)?
                .map_or(0, |rate| rate.rate + rate.cess);
            let before = |value: i64| {
                let over = 100_000 + i128::from(rate);
                ((i128::from(value) * 100_000 + over / 2) / over) as i64
            };
            line.unit_price = before(line.unit_price);
            if let InvoiceDiscount::Fixed(value) = &mut line.discount {
                *value = before(*value);
            }
        }
    }
    let total = match trade::gst_choices(c, company, party)? {
        Some(choices) => c
            .store
            .apply_gst(company, &draft, &choices)?
            .draft
            .total()?,
        None => draft.total()?,
    };
    let total =
        i64::try_from(total).map_err(|_| Error::Validation("The bill is too large".into()))?;
    let mut tenders: Vec<(String, i64)> = Vec::new();
    for entry in c.list("paid") {
        let (ledger, value) = pair(entry)?;
        tenders.push((ledger, super::amount(&value)?));
    }
    let paid: i64 = tenders.iter().map(|(_, value)| value).sum();
    if paid > total || tenders.iter().any(|(_, value)| *value <= 0) {
        return Err(Error::Validation(format!(
            "The bill is {}. The parts paid cannot come to more",
            format_amount(total)
        )));
    }
    let rest = total - paid;
    if rest > 0 {
        tenders.push((c.optional("cash").unwrap_or("Cash").to_owned(), rest));
    }
    let change = match c.amount("tendered")? {
        Some(tendered) if tendered < rest => {
            return Err(Error::Validation(format!(
                "{} is still to be paid",
                format_amount(rest - tendered)
            )))
        }
        Some(tendered) => Some(tendered - rest),
        None => None,
    };
    // Written out in full, so that the bill and the money are saved together.
    let items: std::collections::HashMap<i64, String> = c
        .store
        .stock_items(company)?
        .into_iter()
        .map(|item| (item.id, item.name))
        .collect();
    let mut lines = Vec::new();
    for (line, given) in draft.lines.iter().zip(c.list("line")) {
        let mut written = super::fields(given, "item", trade::LINE_FIELDS)?;
        written.insert("item".into(), json!(items.get(&line.item_id)));
        written.insert("rate".into(), json!(format_amount(line.unit_price)));
        match &line.discount {
            InvoiceDiscount::None => {}
            InvoiceDiscount::Percent(rate) => {
                written.insert("discount".into(), json!(format!("{rate}%")));
            }
            InvoiceDiscount::Fixed(value) => {
                written.insert("discount".into(), json!(format_amount(*value)));
            }
        }
        lines.push(serde_json::Value::Object(written));
    }
    let mut args = json!({
        "kind": "sale",
        "party": customer,
        "date": draft.date,
        "number": draft.reference,
        "line": lines,
        "over-limit": true,
    });
    for name in ["ledger", "round-off", "narration", "voucher-type"] {
        if let Some(value) = c.optional(name) {
            args[name] = json!(value);
        }
    }
    if c.flag("no-gst") {
        args["no-gst"] = json!(true);
    }
    entries.push(json!({ "command": "invoice create", "args": args }));
    for (ledger, value) in &tenders {
        entries.push(json!({
            "command": "party receive",
            "args": {
                "party": customer,
                "bank": ledger,
                "date": draft.date,
                "bill": [format!("{}={}", draft.reference, format_amount(*value))],
            },
        }));
    }
    let results = play_all(c, &entries)?;
    let mut answer = results[0].clone();
    answer["paid"] = tenders
        .iter()
        .map(|(ledger, value)| json!({ "ledger": ledger, "amount": format_amount(*value) }))
        .collect();
    let mut message = format!("Bill {}: {}", draft.reference, format_amount(total));
    if let Some(change) = change {
        answer["change"] = json!(format_amount(change));
        message += &format!(". Give back {}", format_amount(change));
    }
    answer["message"] = json!(message);
    Ok(Output::Value(answer))
}
