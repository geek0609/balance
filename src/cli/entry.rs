//! Day-to-day entry: money from and to parties, and changing invoices.
use super::{
    arg,
    lookup::*,
    pair,
    trade::{self, find_invoice, gst_choices, invoice_draft, number, DATE, INVOICE_ARGS, NUMBER},
    Arg, Command, Context,
    Kind::*,
    Output,
};
use crate::{
    cheques::Cheque,
    format_amount,
    inventory::{InvoiceDraft, InvoiceKind},
    party_money::PartyReceipt,
    settlement_discounts::SettlementDiscount,
    Error, Result, Store, VoucherKind,
};
use serde_json::{json, Map, Value};
use std::path::Path;

const MONEY: [Arg; 11] = [
    arg("party", Name, "Customer or supplier ledger").must(),
    arg("bank", Name, "Cash or bank ledger").must(),
    arg(
        "amount",
        Amount,
        "Money that changed hands. Defaults to what the bills add up to",
    ),
    arg("bill", Text, "Bill number=amount it settles").many(),
    arg(
        "oldest",
        Flag,
        "Settle the oldest bills with what is not given to a bill",
    ),
    arg(
        "discount",
        Text,
        "Discount or bank charge ledger=amount, settled without money",
    )
    .many(),
    DATE,
    NUMBER,
    trade::NARRATION,
    arg("cheque", Text, "Cheque or transfer number"),
    arg(
        "payee",
        Text,
        "Name on the cheque. Defaults to the other ledger",
    ),
];
const INVOICE_UPDATE: [Arg; 19] = {
    let mut args = [arg("invoice", Name, "Invoice id or number").must().bare(); 19];
    args[1] = arg(
        "party",
        Name,
        "Another customer or supplier, while nothing is settled",
    );
    let mut index = 2;
    while index < 19 {
        args[index] = INVOICE_ARGS[index - 1];
        index += 1;
    }
    args
};

pub(super) const COMMANDS: &[Command] = &[
    Command {
        name: "party receive",
        about: "Record money from a party. What no bill takes stays on account",
        writes: true,
        args: &MONEY,
        run: |c| money(c, InvoiceKind::Sale),
    },
    Command {
        name: "party pay",
        about: "Record money paid to a party. What no bill takes stays on account",
        writes: true,
        args: &MONEY,
        run: |c| money(c, InvoiceKind::Purchase),
    },
    Command {
        name: "invoice update",
        about: "Change an invoice. Giving a line, charge or tax replaces all of them and works out GST again",
        writes: true,
        args: &INVOICE_UPDATE,
        run: invoice_update,
    },
];

fn money(c: &mut Context<'_>, kind: InvoiceKind) -> Result<Output> {
    let company = c.company()?;
    let party = c.ledger(company, "party")?;
    let date = c.date_or_today("date")?;
    let mut open = c.store.party_bills(company, party, kind, &date)?;
    let mut bills = Vec::new();
    for entry in c.list("bill") {
        let (name, value) = pair(entry)?;
        let at = open
            .iter()
            .position(|bill| bill.number.eq_ignore_ascii_case(&name))
            .ok_or_else(|| {
                Error::Validation(format!(
                    "{} has no open bill {name} on {date}",
                    c.text("party")
                ))
            })?;
        let bill = open.remove(at);
        let value = super::amount(&value)?;
        if value <= 0 || i128::from(value) > bill.outstanding {
            return Err(Error::Validation(format!(
                "Bill {name} has {} open",
                crate::tables::grouped(bill.outstanding, 2, true)
            )));
        }
        bills.push((bill, value));
    }
    let mut discounts = Vec::new();
    for entry in c.list("discount") {
        let (ledger, value) = pair(entry)?;
        discounts.push(SettlementDiscount {
            ledger_id: c.ledger_named(company, &ledger)?,
            amount: super::amount(&value)?,
        });
    }
    let discount: i64 = discounts.iter().map(|d| d.amount).sum();
    let mut settled: i64 = bills.iter().map(|(_, amount)| amount).sum();
    let cash = match c.amount("amount")? {
        Some(amount) if amount > 0 => amount,
        Some(_) => return Err(Error::Validation("Enter an amount above zero".into())),
        None if bills.is_empty() => {
            return Err(Error::Validation("Give --amount or a --bill".into()))
        }
        None => settled - discount,
    };
    let mut left = cash + discount - settled;
    if c.flag("oldest") {
        for bill in open {
            let take = i64::try_from(bill.outstanding)
                .unwrap_or(i64::MAX)
                .min(left);
            if take <= 0 {
                break;
            }
            left -= take;
            settled += take;
            bills.push((bill, take));
        }
    }
    let voucher_kind = if kind == InvoiceKind::Sale {
        VoucherKind::Receipt
    } else {
        VoucherKind::Payment
    };
    let number = number(c, company, voucher_kind, &date)?;
    let receipt = PartyReceipt {
        kind,
        party_ledger_id: party,
        bank_ledger_id: c.ledger(company, "bank")?,
        date: date.clone(),
        reference: number.clone(),
        narration: c.text("narration").to_owned(),
        bills,
        on_account: left,
        discounts,
    };
    let id = c.store.post_party_money(company, &receipt)?;
    let mut message = format!("{} {number} posted", voucher_kind.as_str());
    if let Some(cheque) = c.optional("cheque") {
        let cheque = Cheque {
            number: cheque.to_owned(),
            date: None,
            payee: c.optional("payee").map(str::to_owned),
            mode: "Cheque".into(),
        };
        if let Err(e) = c.store.save_cheque(company, id, &cheque) {
            message += &format!(", but the cheque was not recorded: {e}");
        }
    }
    Ok(Output::Value(json!({
        "id": id,
        "number": number,
        "date": date,
        "amount": format_amount(cash),
        "against_bills": format_amount(settled),
        "on_account": format_amount(left),
        "message": message,
    })))
}

fn invoice_update(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    let saved = find_invoice(c, company)?;
    let old = c.store.invoice_draft(company, saved.id)?;
    let anew = ["line", "charge", "tax"]
        .iter()
        .any(|name| !c.list(name).is_empty())
        || c.optional("party").is_some()
        || c.flag("no-gst");
    let choices = if anew { gst_choices(c, company)? } else { None };
    let mut draft = if anew {
        let party = match c.optional("party") {
            Some(name) => c.ledger_named(company, name)?,
            None => old.party_ledger_id,
        };
        if c.list("line").is_empty() && c.list("charge").is_empty() {
            return Err(Error::Validation(
                "Give all the lines and charges again".into(),
            ));
        }
        let mut draft = invoice_draft(c, company, old.kind, party)?;
        if c.optional("ledger").is_none() {
            draft.trade_ledger_id = old.trade_ledger_id;
        }
        draft
    } else {
        old.clone()
    };
    keep_unless_given(c, &mut draft, &old)?;
    c.store
        .update_gst_invoice(company, saved.id, &draft, choices.as_ref())?;
    let mut output = trade::created(c, company, saved.id)?;
    if let Output::Value(Value::Object(object)) = &mut output {
        object.insert(
            "message".into(),
            json!(format!("Invoice {} changed", draft.reference)),
        );
    }
    Ok(output)
}

fn keep_unless_given(c: &Context<'_>, draft: &mut InvoiceDraft, old: &InvoiceDraft) -> Result<()> {
    draft.date = c.date("date")?.unwrap_or_else(|| old.date.clone());
    draft.reference = c.optional("number").unwrap_or(&old.reference).to_owned();
    draft.narration = c.given("narration").unwrap_or(&old.narration).to_owned();
    draft.entry_mode = old.entry_mode;
    draft.bill_reference = old.bill_reference.clone();
    draft.due_date = old.due_date.clone();
    draft.credit_days = old.credit_days;
    if c.optional("due").is_some() || c.optional("credit-days").is_some() {
        draft.due_date = c.date("due")?;
        draft.credit_days = c
            .number("credit-days")?
            .map(|days| {
                u32::try_from(days)
                    .map_err(|_| Error::Validation("Credit days must not be negative".into()))
            })
            .transpose()?;
    }
    if let Some(number) = c.optional("supplier-number") {
        draft.external_reference.number = Some(number.to_owned());
    } else {
        draft.external_reference.number = old.external_reference.number.clone();
    }
    draft.external_reference.date = c
        .date("supplier-date")?
        .or_else(|| old.external_reference.date.clone());
    Ok(())
}

/// What an invoice form adds up to, before it is saved.
pub struct InvoicePreview {
    /// Net amount of each line.
    pub lines: Vec<i64>,
    /// Ledger and amount of each tax and of rounding.
    pub additions: Vec<(String, i64)>,
    pub total: i128,
}

/// Work out the taxes and total for the values of "invoice create".
pub fn preview_invoice(
    store: &mut Store,
    company: i64,
    values: &Map<String, Value>,
) -> Result<InvoicePreview> {
    let mut c = Context::new(
        store,
        Path::new(""),
        Some(format!("#{company}")),
        values.clone(),
    );
    let c = &mut c;
    let kind = invoice_kind(c.text("kind"));
    let party = c.ledger(company, "party")?;
    let mut draft = invoice_draft(c, company, kind, party)?;
    let lines = draft
        .lines
        .iter()
        .map(|line| line.net_amount())
        .collect::<Result<_>>()?;
    let given = draft.adjustments.len();
    if let Some(choices) = gst_choices(c, company)? {
        draft = c.store.apply_gst(company, &draft, &choices)?.draft;
    }
    let names: std::collections::HashMap<i64, String> = c
        .store
        .ledgers(company)?
        .into_iter()
        .map(|l| (l.id, l.name))
        .collect();
    let name = |id: i64| names.get(&id).cloned().unwrap_or_default();
    let additions = draft
        .tax_ledger_id
        .map(|id| (name(id), draft.tax_amount))
        .into_iter()
        .chain(
            draft
                .additional_taxes
                .iter()
                .map(|t| (name(t.ledger_id), t.amount)),
        )
        .chain(
            draft
                .adjustments
                .iter()
                .skip(given)
                .map(|a| (a.description.clone(), a.amount)),
        )
        .collect();
    Ok(InvoicePreview {
        lines,
        additions,
        total: draft.total()?,
    })
}
