//! Vouchers, invoices and settlements.
use super::{
    amount, arg, done, field, fields, lookup::*, pair, vouchers::entry_type, Arg, Command, Context,
    Kind::*, Output, FROM, TO,
};
use crate::invoice_extras::PartyAddress;
use crate::invoice_reads::InvoiceFilter;
use crate::{
    cheques::Cheque,
    format_amount, format_quantity,
    gst::GstChoices,
    held::{HeldVoucher, Hold},
    inventory::*,
    parse_quantity,
    tables::{ColumnKind as Column, ReportTable, RowStyle},
    taxes::InvoiceTaxLine,
    voucher_types::VoucherType,
    Category, Error, InvoiceKind, Posting, Result, VoucherDraft,
};
use serde_json::{json, Value};
use std::collections::HashMap;

pub(super) const TYPES: &[&str] = &[
    "journal",
    "payment",
    "receipt",
    "contra",
    "sales",
    "purchase",
    "credit-note",
    "debit-note",
];
const VOUCHER: Arg = arg("voucher", Number, "Voucher id").must().bare();
const INVOICE: Arg = arg("invoice", Name, "Invoice id or number").must().bare();
pub(super) const TYPE: Arg = arg(
    "type",
    Name,
    "Journal, payment, receipt, contra, sales, purchase, credit note, debit note or your own type",
)
.must();
pub(super) const DATE: Arg = arg("date", Date, "Defaults to today");
pub(super) const NARRATION: Arg = arg("narration", Text, "Narration");
pub(super) const DEBIT: Arg = arg(
    "debit",
    Text,
    "Ledger=amount to debit, or a percentage of the other debits such as Freight=2%",
)
.many();
pub(super) const CREDIT: Arg = arg(
    "credit",
    Text,
    "Ledger=amount to credit, or a percentage of the other credits such as Freight=2%",
)
.many();
pub(super) const NUMBER: Arg = arg("number", Text, "Voucher number. Defaults to the next one");
const REASON: Arg = arg("reason", Text, "Why it is reversed").must();

/// Options shared by everything that makes an invoice. The first is a
/// placeholder for the order or note it is made from.
pub(super) const INVOICE_ARGS: [Arg; 24] = [
    arg("source", Name, "Source").must(),
    arg(
        "ledger",
        Name,
        "Sales or purchase ledger. Defaults to the only one",
    ),
    DATE,
    NUMBER,
    arg(
        "line",
        Fields,
        "Item; qty=10; rate=50; discount=5%; ledger=...; godown=...; batch=...; free=1; billed=9; unit=Box; rate-with-tax=59; note=...",
    )
    .many(),
    arg(
        "tax",
        Text,
        "Tax ledger=amount. Replaces the GST worked out from the rates",
    )
    .many(),
    arg("no-gst", Flag, "Do not work out GST"),
    arg("place-of-supply", Text, "State. Defaults to the customer's"),
    arg("reverse-charge", Flag, "The buyer pays the tax"),
    arg(
        "export-with-tax",
        Flag,
        "Charge IGST on an export or a supply to a SEZ",
    ),
    arg(
        "no-credit",
        Flag,
        "The law allows no input credit for this purchase, such as food or a car. Its tax becomes cost",
    ),
    arg(
        "round-off",
        Name,
        "Round the total to a rupee with this ledger",
    ),
    arg(
        "charge",
        Text,
        "Service, charge or rounding ledger=amount, or a percentage of the lines such as Freight=2%. Negative reduces the total",
    )
    .many(),
    arg("due", Date, "Due date"),
    arg("credit-days", Number, "Credit period in days"),
    arg("supplier-number", Text, "The supplier's own invoice number"),
    arg("supplier-date", Date, "The supplier's invoice date"),
    NARRATION,
    arg("voucher-type", Name, "Your own voucher type"),
    arg(
        "over-limit",
        Flag,
        "Allow the customer's credit limit to be exceeded",
    ),
    arg("ship-to", Text, "Where the goods go: another address of the party, or another ledger"),
    arg("bill-to", Text, "Another address of the party to bill, with its own GSTIN"),
    arg("dispatch", Text, "Vehicle, transporter or the like, for the printed invoice"),
    arg("goods-cost", Text, "Like --charge, for costs of a purchase that are part of what the goods cost, such as inward freight: ledger=amount").many(),
];
const INVOICE_CREATE: [Arg; 29] = {
    let mut args = [arg("kind", Choice(&["sale", "purchase"]), "Sale or purchase").must(); 29];
    args[1] = arg("party", Name, "Customer or supplier ledger").must();
    let mut index = 2;
    while index < 25 {
        args[index] = INVOICE_ARGS[index - 1];
        index += 1;
    }
    args[25] = super::currency::CURRENCY;
    args[26] = super::currency::EXCHANGE_RATE;
    args[27] = arg(
        "class",
        Name,
        "Voucher class that fills in what is left out",
    );
    args[28] = arg(
        "hold",
        Choice(&["optional", "memorandum", "post-dated"]),
        "Keep it and its stock out of the books until held post. Reports count it only with --with-held",
    );
    args
};

pub(super) const COMMANDS: &[Command] = &[
    Command {
        name: "voucher list",
        about: "List vouchers",
        writes: false,
        args: &[
            FROM,
            TO,
            arg("type", Text, "Voucher type"),
            arg("search", Text, "Text in the number, narration or first ledger").bare(),
        ],
        run: |c| {
            let company = c.company()?;
            let period = c.period(company)?;
            Ok(Output::Table(c.store.day_book_table(
                company,
                &period,
                c.optional("type"),
                c.text("search"),
            )?))
        },
    },
    Command {
        name: "voucher show",
        about: "Show one voucher with its postings",
        writes: false,
        args: &[VOUCHER],
        run: voucher_show,
    },
    Command {
        name: "voucher post",
        about: "Post a voucher, such as --type payment --debit \"Rent=12000\" --credit \"HDFC Bank=12000\"",
        writes: true,
        args: &[
            TYPE, DATE, DEBIT, CREDIT, NARRATION, NUMBER,
            arg("cheque", Text, "Cheque number, to print it later"),
            arg("payee", Text, "Name on the cheque. Defaults to the other ledger"),
            arg("class", Name, "Voucher class that fills in what is left out"),
            arg("over-limit", Flag, "Allow a note to exceed the customer's credit limit"),
            arg("centre-class", Name, "Share its income and expense out by this cost centre class"),
            arg("bill", Fields, "Party; name=INV-5; amount=500; kind=new; due=2026-05-31. Without a kind it settles an open bill. new starts one and advance is money ahead of one").many(),
        ],
        run: voucher_post,
    },
    Command {
        name: "voucher update",
        about: "Change an ordinary voucher. Give all the postings again to change any of them",
        writes: true,
        args: &[
            VOUCHER,
            arg("type", Choice(TYPES), "Voucher type"),
            arg("date", Date, "New date"),
            DEBIT, CREDIT, NARRATION,
            arg("number", Text, "New voucher number"),
            arg("over-limit", Flag, "Allow a note to exceed the customer's credit limit"),
        ],
        run: voucher_update,
    },
    Command {
        name: "voucher reverse",
        about: "Cancel a voucher's effect with a dated reversing journal",
        writes: true,
        args: &[VOUCHER, REASON, DATE, NUMBER],
        run: |c| {
            let company = c.company()?;
            let id = voucher_id(c)?;
            let date = c.date_or_today("date")?;
            let number = number(c, company, crate::VoucherKind::Journal, &date)?;
            let reason = c.text("reason").to_owned();
            let reversal = c.store.reverse_voucher(company, id, &date, &number, &reason)?;
            done(reversal, format!("Voucher {id} reversed"))
        },
    },
    Command {
        name: "invoice list",
        about: "List invoices",
        writes: false,
        args: &[
            FROM,
            TO,
            arg("kind", Choice(&["sale", "purchase"]), "Sales or purchases only"),
            arg("party", Name, "One party"),
        ],
        run: invoice_list,
    },
    Command {
        name: "invoice show",
        about: "Show an invoice with its lines and taxes",
        writes: false,
        args: &[INVOICE],
        run: invoice_show,
    },
    Command {
        name: "invoice create",
        about: "Create a sales or purchase invoice",
        writes: true,
        args: &INVOICE_CREATE,
        run: invoice_create,
    },
    Command {
        name: "invoice settle",
        about: "Record money received or paid against an invoice",
        writes: true,
        args: &[
            INVOICE,
            arg("bank", Name, "Cash or bank ledger").must(),
            arg("amount", Amount, "Defaults to everything still open"),
            DATE,
            NUMBER,
        ],
        run: invoice_settle,
    },
    Command {
        name: "invoice unsettle",
        about: "Reverse a receipt, payment or tax deduction recorded against an invoice",
        writes: true,
        args: &[VOUCHER, REASON, DATE, NUMBER],
        run: |c| {
            let company = c.company()?;
            let id = voucher_id(c)?;
            let date = c.date_or_today("date")?;
            let number = number(c, company, crate::VoucherKind::Journal, &date)?;
            let reason = c.text("reason").to_owned();
            let reversal = c
                .store
                .reverse_settlement(company, id, &date, &number, &reason)?;
            done(reversal, format!("Voucher {id} reversed. The invoice is open again"))
        },
    },
    Command {
        name: "invoice print",
        about: "Tax invoice, bill of supply or note as a page to print",
        writes: false,
        args: &[arg("invoice", Name, "Invoice or note number, #id of the invoice, or voucher 12 for a voucher id").must().bare()],
        run: |c| {
            let company = c.company()?;
            let voucher = super::gst::document(c, company, c.text("invoice"))?;
            Ok(Output::Page(c.store.tax_document_html(company, voucher)?))
        },
    },
    Command {
        name: "invoice reverse",
        about: "Cancel an invoice with a dated credit or debit note",
        writes: true,
        args: &[INVOICE, REASON, DATE, NUMBER],
        run: |c| {
            let company = c.company()?;
            let invoice = find_invoice(c, company)?;
            let date = c.date_or_today("date")?;
            let kind = if invoice.kind == InvoiceKind::Sale {
                crate::VoucherKind::CreditNote
            } else {
                crate::VoucherKind::DebitNote
            };
            // A note belongs to the GSTIN of its invoice.
            let branch = c.store.voucher_registration(invoice.voucher_id)?;
            let number = c
                .store
                .under_registration(branch, |_| number(c, company, kind, &date))?;
            let reason = c.text("reason").to_owned();
            let voucher = c.store.reverse_invoice(company, invoice.id, &date, &number, &reason)?;
            done(voucher, format!("Invoice {} reversed", invoice.reference))
        },
    },
];

fn voucher_id(c: &Context<'_>) -> Result<i64> {
    c.number("voucher")?
        .ok_or_else(|| Error::Validation("Enter the voucher id".into()))
}

pub(super) fn number(
    c: &Context<'_>,
    company: i64,
    kind: crate::VoucherKind,
    date: &str,
) -> Result<String> {
    let own = c
        .optional("voucher-type")
        .map(|name| own_type(c, company, name, kind))
        .transpose()?;
    typed_number(c, company, kind, own.as_ref(), date)
}

/// The number given, or the next one of the type.
fn typed_number(
    c: &Context<'_>,
    company: i64,
    kind: crate::VoucherKind,
    own: Option<&VoucherType>,
    date: &str,
) -> Result<String> {
    match (c.optional("number"), own) {
        (Some(number), Some(own)) => {
            c.store.check_type_number(company, own, number, date)?;
            Ok(number.to_owned())
        }
        (Some(number), None) => Ok(number.to_owned()),
        (None, Some(own)) => c.store.next_type_number(company, own, date),
        (None, None) => c.store.next_voucher_number(company, kind, date),
    }
}

fn own_type(
    c: &Context<'_>,
    company: i64,
    name: &str,
    kind: crate::VoucherKind,
) -> Result<VoucherType> {
    match entry_type(c, company, name)? {
        (found, Some(own)) if found == kind => Ok(own),
        (found, None) if found == kind => Err(Error::Validation(format!(
            "{name} is the standard type. Leave out --voucher-type"
        ))),
        (found, _) => Err(Error::Validation(format!(
            "{name} behaves as {}, not {}",
            found.as_str(),
            kind.as_str()
        ))),
    }
}

pub(super) fn postings(c: &Context<'_>, company: i64) -> Result<Vec<Posting>> {
    let mut postings = Vec::new();
    for (name, sign) in [("debit", 1), ("credit", -1)] {
        // A percentage is of the plain amounts on its side.
        let mut plain = 0_i128;
        for entry in c.list(name) {
            let (_, value) = pair(entry)?;
            if !value.trim().ends_with('%') {
                plain += i128::from(amount(&value)?);
            }
        }
        for entry in c.list(name) {
            let (ledger, value) = pair(entry)?;
            let value = if value.trim().ends_with('%') {
                charge(&value, plain)?
            } else {
                amount(&value)?
            };
            if value <= 0 {
                return Err(Error::Validation(format!(
                    "The amount for {ledger} must be more than zero"
                )));
            }
            postings.push(Posting {
                ledger_id: c.ledger_named(company, &ledger)?,
                amount: value * sign,
            });
        }
    }
    let difference: i128 = postings.iter().map(|p| i128::from(p.amount)).sum();
    if !postings.is_empty() && difference != 0 {
        return Err(Error::Validation(format!(
            "The debits and credits differ by {}",
            crate::tables::grouped(difference.abs(), 2, true)
        )));
    }
    Ok(postings)
}

/// Customer and supplier lines, which the voucher marks as party entries.
pub(super) fn party_lines(
    c: &Context<'_>,
    company: i64,
    postings: &[Posting],
) -> Result<Vec<usize>> {
    let groups = c.store.account_groups(company)?;
    let parents: HashMap<i64, (Option<i64>, &str)> = groups
        .iter()
        .map(|g| (g.id, (g.parent_id, g.name.as_str())))
        .collect();
    let ledgers: HashMap<i64, Option<i64>> = c
        .store
        .ledgers(company)?
        .into_iter()
        .map(|l| (l.id, l.group_id))
        .collect();
    let is_party = |ledger: i64| {
        let mut group = ledgers.get(&ledger).copied().flatten();
        for _ in 0..64 {
            let Some((parent, name)) = group.and_then(|id| parents.get(&id)) else {
                return false;
            };
            if matches!(*name, "Sundry Debtors" | "Sundry Creditors") {
                return true;
            }
            group = *parent;
        }
        false
    };
    Ok(postings
        .iter()
        .enumerate()
        .filter(|(_, p)| is_party(p.ledger_id))
        .map(|(index, _)| index)
        .collect())
}

fn voucher_post(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    super::classes::fill(c, company, "voucher post")?;
    let (kind, own) = entry_type(c, company, c.text("type"))?;
    let date = c.date_or_today("date")?;
    let postings = postings(c, company)?;
    if postings.is_empty() {
        return Err(Error::Validation(
            "Give at least one --debit and one --credit".into(),
        ));
    }
    let class = c
        .optional("centre-class")
        .map(|name| super::office::cost_class(c, company, name))
        .transpose()?;
    check_kind(c, company, kind, &postings)?;
    check_note_limit(c, company, kind, &postings, &[])?;
    let bills = bill_lines(c, company, &postings, &date)?;
    let number = typed_number(c, company, kind, own.as_ref(), &date)?;
    let narration = c.text("narration").to_owned();
    let party_lines = party_lines(c, company, &postings)?;
    let id = c.store.post_voucher_draft(
        company,
        VoucherDraft {
            kind,
            reference: &number,
            date: &date,
            narration: &narration,
            postings: &postings,
            party_lines: &party_lines,
        },
    )?;
    c.store.add_bill_references(company, id, &bills)?;
    let label = match &own {
        Some(own) => {
            c.store.set_voucher_type(company, id, own.id)?;
            own.name.as_str()
        }
        None => crate::voucher_types::base_name(kind),
    };
    if let Some(class) = class {
        c.store.apply_cost_class(company, id, class)?;
    }
    let mut message = format!("{label} {number} posted");
    if let Some(cheque) = c.optional("cheque") {
        let cheque = Cheque {
            number: cheque.to_owned(),
            date: None,
            payee: c.optional("payee").map(str::to_owned),
            mode: "Cheque".into(),
            drawn_on: String::new(),
        };
        // The voucher is already saved, so say so instead of failing.
        if let Err(e) = c.store.save_cheque(company, id, &cheque) {
            message += &format!(", but the cheque was not recorded: {e}");
        }
    }
    Ok(Output::Value(json!({
        "id": id,
        "number": number,
        "date": date,
        "message": message,
    })))
}

/// A contra moves money between cash and banks, and a payment or receipt needs one of them.
fn check_kind(
    c: &Context<'_>,
    company: i64,
    kind: crate::VoucherKind,
    postings: &[Posting],
) -> Result<()> {
    use crate::VoucherKind::{Payment, Receipt, Transfer};
    if !matches!(kind, Payment | Receipt | Transfer) {
        return Ok(());
    }
    let money = c.store.ledgers_under(company, MONEY)?;
    let other = postings.iter().find(|p| !money.contains(&p.ledger_id));
    let moves = |out: bool| {
        postings
            .iter()
            .any(|p| money.contains(&p.ledger_id) && (p.amount < 0) == out)
    };
    let wrong = match kind {
        Transfer => match other {
            Some(other) => {
                let name = c
                    .store
                    .ledgers(company)?
                    .into_iter()
                    .find(|l| l.id == other.ledger_id)
                    .map(|l| l.name)
                    .unwrap_or_default();
                format!("A contra has only cash and bank ledgers, and {name} is neither. Use a payment, receipt or journal")
            }
            None => return Ok(()),
        },
        Payment if !moves(true) => {
            "A payment needs a cash or bank ledger on the credit side. Use a journal for the rest"
                .into()
        }
        Receipt if !moves(false) => {
            "A receipt needs a cash or bank ledger on the debit side. Use a journal for the rest"
                .into()
        }
        _ => return Ok(()),
    };
    Err(Error::Validation(wrong))
}

const MONEY: &[&str] = &[
    "Bank Accounts",
    "Cash-in-Hand",
    "Bank OD A/c",
    "Bank OCC A/c",
];

/// What a voucher does to the bills of its parties.
fn bill_lines(
    c: &Context<'_>,
    company: i64,
    postings: &[Posting],
    date: &str,
) -> Result<Vec<crate::details::BillReference>> {
    let mut found: Vec<crate::details::BillReference> = Vec::new();
    for line in c.list("bill") {
        let map = fields(line, "ledger", &["name", "amount", "kind", "due"])?;
        let need = |key: &str| {
            field(&map, key).ok_or_else(|| Error::Validation(format!("A bill needs {key}: {line}")))
        };
        let (ledger_name, name) = (need("ledger")?, need("name")?.trim().to_owned());
        let ledger = c.ledger_named(company, ledger_name)?;
        let whole: i64 = postings
            .iter()
            .filter(|p| p.ledger_id == ledger)
            .map(|p| p.amount)
            .sum();
        if whole == 0 {
            return Err(Error::Validation(format!(
                "The voucher has no amount for {ledger_name}"
            )));
        }
        let used: i64 = found
            .iter()
            .filter(|b| b.ledger_id == ledger)
            .map(|b| b.amount.abs())
            .sum();
        let left = whole.abs() - used;
        let value = field(&map, "amount")
            .map(amount)
            .transpose()?
            .unwrap_or(left);
        if value <= 0 || value > left {
            return Err(Error::Validation(format!(
                "The bills of {ledger_name} come to more than its {}",
                format_amount(whole.abs())
            )));
        }
        // What lowers a receivable is a credit, and what lowers a payable a debit.
        let side = if whole < 0 {
            InvoiceKind::Sale
        } else {
            InvoiceKind::Purchase
        };
        let open = c.store.party_bills(company, ledger, side, date)?;
        let bill = open
            .iter()
            .find(|bill| bill.number.trim().eq_ignore_ascii_case(&name));
        let kind = match (field(&map, "kind").map(str::to_lowercase).as_deref(), bill) {
            (Some("new"), _) => "New Ref",
            (Some("advance"), _) => "Advance",
            (None | Some("against"), Some(bill)) => {
                if matches!(bill.source, crate::party_money::BillSource::Invoice(_)) {
                    return Err(Error::Validation(format!(
                        "{name} is an invoice. Settle it with party receive, party pay or party write-off, whose --bank may be any ledger"
                    )));
                }
                let taken: i128 = found
                    .iter()
                    .filter(|b| {
                        b.ledger_id == ledger
                            && b.kind == "Agst Ref"
                            && b.name.eq_ignore_ascii_case(&name)
                    })
                    .map(|b| i128::from(b.amount.abs()))
                    .sum();
                if i128::from(value) + taken > bill.outstanding {
                    return Err(Error::Validation(format!(
                        "Only {} of {name} is open",
                        money(bill.outstanding)
                    )));
                }
                "Agst Ref"
            }
            (None | Some("against"), None) => {
                let names: Vec<&str> = open
                    .iter()
                    .map(|bill| bill.number.as_str())
                    .take(10)
                    .collect();
                return Err(Error::Validation(format!(
                    "{ledger_name} has no open bill {name}. {} For a new one add kind=new",
                    if names.is_empty() {
                        "None is open.".into()
                    } else {
                        format!("Open: {}.", names.join(", "))
                    }
                )));
            }
            _ => {
                return Err(Error::Validation(
                    "A bill is against, new or advance".into(),
                ))
            }
        };
        let due = field(&map, "due")
            .map(|due| crate::parse_date(due).map(|day| day.to_string()))
            .transpose()?;
        found.push(crate::details::BillReference {
            ledger_id: ledger,
            kind: kind.into(),
            name,
            amount: value * whole.signum(),
            bill_date: (kind != "Agst Ref").then(|| date.to_owned()),
            due_date: due,
        });
    }
    Ok(found)
}

fn find_voucher(c: &Context<'_>, company: i64) -> Result<crate::Voucher> {
    let id = voucher_id(c)?;
    c.store
        .voucher(company, id)?
        .ok_or_else(|| Error::Validation(format!("There is no voucher {id}")))
}

fn voucher_update(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    let old = find_voucher(c, company)?;
    let kind = c.optional("type").map_or(Ok(old.kind), voucher_kind)?;
    let date = c.date("date")?.unwrap_or(old.date);
    let mut lines = postings(c, company)?;
    check_note_limit(c, company, kind, &lines, &old.postings)?;
    let mut marks = party_lines(c, company, &lines)?;
    if lines.is_empty() {
        lines = old.postings;
        marks = old.party_lines;
    }
    if c.optional("type").is_some() || !c.list("debit").is_empty() || !c.list("credit").is_empty() {
        check_kind(c, company, kind, &lines)?;
    }
    let reference = c.given("number").unwrap_or(&old.reference).to_owned();
    let narration = c.given("narration").unwrap_or(&old.narration).to_owned();
    c.store.update_voucher_draft(
        company,
        old.id,
        VoucherDraft {
            kind,
            reference: &reference,
            date: &date,
            narration: &narration,
            postings: &lines,
            party_lines: &marks,
        },
    )?;
    done(
        old.id,
        "Voucher saved. The earlier version is kept in its history",
    )
}

fn voucher_show(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    let voucher = find_voucher(c, company)?;
    let names: HashMap<i64, String> = c
        .store
        .ledgers(company)?
        .into_iter()
        .map(|l| (l.id, l.name))
        .collect();
    let reversal = c.store.voucher_reversal(company, voucher.id)?;
    let earlier = c.store.voucher_revisions(company, voucher.id)?.len();
    let d = c.store.voucher_details(company, voucher.id)?;
    Ok(Output::Value(json!({
        "id": voucher.id,
        "type": crate::voucher_types::base_name(voucher.kind),
        "number": voucher.reference,
        "date": voucher.date,
        "narration": voucher.narration,
        "postings": voucher.postings.iter().map(|p| json!({
            "ledger": names.get(&p.ledger_id),
            "debit": (p.amount > 0).then(|| format_amount(p.amount)),
            "credit": (p.amount < 0).then(|| format_amount(-p.amount)),
        })).collect::<Vec<_>>(),
        "place_of_supply": d.place_of_supply,
        "party_gstin": d.party_gstin,
        "previous": c.store.voucher_beside(company, &voucher.date, voucher.id, false)?,
        "next": c.store.voucher_beside(company, &voucher.date, voucher.id, true)?,
        "reversed_by": reversal.map(|r| r.reversal_voucher_id),
        "earlier_versions": earlier,
    })))
}

pub(super) fn find_invoice(c: &Context<'_>, company: i64) -> Result<InvoiceSummary> {
    invoice_named(c, company, c.text("invoice"))
}

/// "sale 5" and "purchase 5" tell apart two invoices with one number.
pub(super) fn of_kind(text: &str) -> (Option<InvoiceKind>, &str) {
    for (word, kind) in [
        ("sale ", InvoiceKind::Sale),
        ("purchase ", InvoiceKind::Purchase),
    ] {
        if text
            .get(..word.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(word))
        {
            return (Some(kind), text[word.len()..].trim());
        }
    }
    (None, text.trim())
}

pub(super) fn invoice_named(c: &Context<'_>, company: i64, text: &str) -> Result<InvoiceSummary> {
    let (kind, wanted) = of_kind(text);
    let filter = InvoiceFilter {
        reference: Some(wanted),
        ..InvoiceFilter::default()
    };
    let mut found = c.store.invoices_matching(company, &filter)?;
    found.retain(|invoice| kind.is_none_or(|kind| kind == invoice.kind));
    if found.is_empty() {
        // The number on the supplier's own bill.
        for id in c.store.invoices_by_supplier_number(company, wanted)? {
            found.extend(c.store.invoice(company, id)?);
        }
    }
    if found.len() > 1 {
        return Err(Error::Validation(format!(
            "Several invoices are numbered {wanted}. Write sale {wanted} or purchase {wanted}, or use one of these ids: {}",
            found
                .iter()
                .map(|i| format!("#{} ({}, {}, {})", i.id, i.kind.as_str().to_lowercase(), i.party, i.date))
                .collect::<Vec<_>>()
                .join(", ")
        )));
    }
    if let Some(invoice) = found.pop() {
        return Ok(invoice);
    }
    let id: Option<i64> = wanted.trim_start_matches('#').parse().ok();
    id.map(|id| c.store.invoice(company, id))
        .transpose()?
        .flatten()
        .ok_or_else(|| Error::Validation(format!("There is no invoice {wanted}. See invoice list")))
}

fn invoice_list(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    let period = c.period(company)?;
    let kind = c.optional("kind").map(invoice_kind);
    let party = c
        .optional("party")
        .map(|_| c.ledger(company, "party"))
        .transpose()?;
    let mut table = ReportTable::new(
        "Invoices",
        &c.store.company_name(company)?,
        &format!("{} to {}", period.from, period.to),
        &[
            ("Date", Column::Date),
            ("Kind", Column::Text),
            ("Number", Column::Text),
            ("Party", Column::Text),
            ("Tax", Column::Money),
            ("Total", Column::Money),
            ("Outstanding", Column::Money),
            ("Status", Column::Text),
        ],
    );
    let filter = InvoiceFilter {
        party,
        from: Some(&period.from),
        to: Some(&period.to),
        ..InvoiceFilter::default()
    };
    for invoice in c.store.invoices_matching(company, &filter)? {
        if kind.is_some_and(|k| k != invoice.kind) {
            continue;
        }
        let tax: i128 = invoice.taxes.iter().map(|t| i128::from(t.amount)).sum();
        let status = if invoice.reversal.is_some() {
            "Reversed"
        } else if invoice.outstanding == 0 {
            "Settled"
        } else {
            "Open"
        };
        table.push_styled(
            vec![
                invoice.date.into(),
                invoice.kind.as_str().into(),
                invoice.reference.into(),
                invoice.party.into(),
                tax.into(),
                invoice.total.into(),
                invoice.outstanding.into(),
                status.into(),
            ],
            RowStyle::Normal,
            0,
            Some(invoice.id),
        );
    }
    Ok(Output::Table(table))
}

fn money(value: i128) -> String {
    i64::try_from(value).map_or_else(|_| crate::tables::grouped(value, 2, false), format_amount)
}

fn invoice_show(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    let i = find_invoice(c, company)?;
    Ok(Output::Value(json!({
        "id": i.id,
        "voucher": i.voucher_id,
        "kind": i.kind.as_str(),
        "number": i.reference,
        "date": i.date,
        "due_date": i.due_date,
        "party": i.party,
        "supplier_number": i.external_reference.number,
        "lines": i.lines.iter().map(|l| json!({
            "item": l.item,
            "quantity": format_quantity(l.rate_basis.as_ref().map_or(l.quantity.into(), |basis| {
                i128::from(l.quantity) * 1000 / i128::from(basis.quantity.max(1))
            })),
            "unit": l.rate_basis.as_ref().map_or(&l.unit, |basis| &basis.unit),
            "in_stock_unit": l.rate_basis.as_ref().map(|_| format!("{} {}", format_quantity(l.quantity.into()), l.unit)),
            "rate": format_amount(l.unit_price),
            "discount": format_amount(l.discount_amount),
            "amount": format_amount(l.amount),
            "godown": l.location,
        })).collect::<Vec<_>>(),
        "charges": i.adjustments.iter().map(|a| json!({
            "ledger": a.ledger,
            "amount": format_amount(a.amount),
        })).collect::<Vec<_>>(),
        "taxes": i.taxes.iter().map(|t| json!({
            "ledger": t.ledger,
            "amount": format_amount(t.amount),
        })).collect::<Vec<_>>(),
        "total": money(i.total),
        "settled": money(i.settled),
        "outstanding": money(i.outstanding),
        "reversed_on": i.reversal.map(|r| r.date),
    })))
}

/// The ledger named with --ledger, or the only one of the right kind.
pub(super) fn trade_ledger(c: &Context<'_>, company: i64, kind: InvoiceKind) -> Result<i64> {
    if c.optional("ledger").is_some() {
        return c.ledger(company, "ledger");
    }
    let (name, category) = match kind {
        InvoiceKind::Sale => ("Sales Accounts", Category::Income),
        InvoiceKind::Purchase => ("Purchase Accounts", Category::Expense),
    };
    let group = c
        .store
        .account_groups(company)?
        .into_iter()
        .find(|g| g.name == name && g.category == category)
        .map(|g| g.id);
    let ledgers: Vec<_> = c
        .store
        .ledgers(company)?
        .into_iter()
        .filter(|l| l.group_id.is_some() && l.group_id == group)
        .collect();
    match ledgers.as_slice() {
        [only] => Ok(only.id),
        [] => Err(Error::Validation(format!(
            "Create a ledger under {name}, or name one with --ledger"
        ))),
        many => Err(Error::Validation(format!(
            "Choose a ledger with --ledger: {}",
            many.iter()
                .map(|l| l.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ))),
    }
}

pub(super) const LINE_FIELDS: &[&str] = &[
    "qty",
    "rate",
    "discount",
    "ledger",
    "godown",
    "batch",
    "free",
    "billed",
    "unit",
    "rate-with-tax",
    "note",
];

/// A unit an item is entered in and how much it holds, or none for its own.
fn packing(c: &Context<'_>, company: i64, item: i64, unit: &str) -> Result<Option<(String, i64)>> {
    let (own, unit_id) = c
        .store
        .stock_items(company)?
        .into_iter()
        .find(|one| one.id == item)
        .map(|one| (one.unit, one.unit_id))
        .unwrap_or_default();
    if unit.eq_ignore_ascii_case(&own) {
        Ok(None)
    } else {
        let mut units = c
            .store
            .item_units(company)?
            .remove(&item)
            .unwrap_or_default();
        // The larger units of a compound unit, such as Box of 12 Nos.
        let compound = c.store.invoice_price_units(company)?.remove(&unit_id);
        units.extend(
            compound
                .into_iter()
                .flatten()
                .map(|basis| (basis.unit, basis.quantity)),
        );
        let known: Vec<String> = units
            .iter()
            .map(|unit| unit.0.clone())
            .chain([own])
            .collect();
        Ok(Some(
            units
                .into_iter()
                .find(|one| one.0.eq_ignore_ascii_case(unit))
                .ok_or_else(|| {
                    Error::Validation(format!(
                        "The item has no unit {unit}, only {}. Add one with item unit",
                        known.join(", ")
                    ))
                })?,
        ))
    }
}

/// "2 Box" in the item's own unit, and how much of that one Box holds.
pub(super) fn packed_quantity(
    c: &Context<'_>,
    company: i64,
    item: i64,
    text: &str,
) -> Result<(i64, i64)> {
    let (count, holds) = match text.trim().split_once(char::is_whitespace) {
        Some((count, unit)) => (
            count,
            packing(c, company, item, unit.trim())?.map_or(1000, |unit| unit.1),
        ),
        None => (text, 1000),
    };
    let quantity = i128::from(parse_quantity(count)?) * i128::from(holds) / 1000;
    let quantity = i64::try_from(quantity)
        .map_err(|_| Error::Validation("The quantity is too large".into()))?;
    Ok((quantity, holds))
}

/// The price of the item's own unit, from that of a Box.
pub(super) fn unit_price(price: i64, holds: i64) -> Result<i64> {
    let whole = i128::from(price) * 1000;
    if whole % i128::from(holds) != 0 {
        return Err(Error::Validation(
            "The rate does not divide evenly. Enter the quantity and rate in the item's own unit"
                .into(),
        ));
    }
    i64::try_from(whole / i128::from(holds))
        .map_err(|_| Error::Validation("The price is too large".into()))
}

fn invoice_line(
    c: &Context<'_>,
    company: i64,
    party: i64,
    date: &str,
    sale: bool,
    value: &Value,
) -> Result<InvoiceLine> {
    let map = fields(value, "item", LINE_FIELDS)?;
    let need = |key: &str| {
        field(&map, key).ok_or_else(|| {
            let item = field(&map, "item").unwrap_or("An invoice line");
            Error::Validation(format!("{item} needs {key}, such as Bolt; qty=10; rate=50"))
        })
    };
    let item = c.item_named(company, need("item")?).map_err(|error| {
        Error::Validation(format!(
            "{error}. For a service or expense use --charge with its ledger"
        ))
    })?;
    // "2 Box" and "qty=2; unit=Box" are the same.
    let (count, said) = match need("qty")?.split_once(char::is_whitespace) {
        Some((count, unit)) if field(&map, "unit").is_none() => (count, Some(unit.trim())),
        _ => (need("qty")?, field(&map, "unit")),
    };
    let packed = match said {
        Some(unit) => packing(c, company, item, unit)?,
        None => None,
    };
    let in_stock = |text: &str| -> Result<i64> {
        let count = parse_quantity(text)?;
        match &packed {
            Some((_, holds)) => i64::try_from(i128::from(count) * i128::from(*holds) / 1000)
                .map_err(|_| Error::Validation("The quantity is too large".into())),
            None => Ok(count),
        }
    };
    let whole = in_stock(count)?;
    let (billed, free) = match (field(&map, "billed"), field(&map, "free")) {
        (Some(_), Some(_)) => {
            return Err(Error::Validation("Give billed or free, not both".into()));
        }
        // The quantity moves, and only a part of it is paid.
        (Some(billed), None) => {
            let billed = in_stock(billed)?;
            if billed > whole {
                return Err(Error::Validation("More is billed than moves".into()));
            }
            (billed, whole - billed)
        }
        (None, free) => (whole, free.map(in_stock).transpose()?.unwrap_or(0)),
    };
    let batch = match field(&map, "batch") {
        Some(name) => {
            let list: Vec<_> = c
                .store
                .stock_batches(company, item)?
                .into_iter()
                .map(|b| (b.id, b.name))
                .collect();
            Some(pick("batch", name, &list)?)
        }
        None => None,
    };
    let with_tax = field(&map, "rate-with-tax")
        .map(|text| -> Result<String> {
            if field(&map, "rate").is_some() {
                return Err(Error::Validation(
                    "Give rate or rate-with-tax, not both".into(),
                ));
            }
            let ledger = field(&map, "ledger")
                .map(|name| c.ledger_named(company, name))
                .transpose()?;
            let known = c
                .store
                .gst_rate(company, Some(item), ledger, date)?
                .unwrap_or_default();
            let price = i128::from(amount(text)?);
            let holds = packed.as_ref().map_or(1000, |unit| i128::from(unit.1));
            let before = |rate: i64| {
                let over = 100_000 + i128::from(rate + known.cess);
                (price * 100_000 + over / 2) / over
            };
            let plain = before(known.rate);
            let higher = known.clone().at_price(plain * 1000 / holds).rate;
            Ok(format_amount(i64::try_from(before(higher)).unwrap_or(0)))
        })
        .transpose()?;
    let given_rate = with_tax.as_deref().or(field(&map, "rate"));
    let (rate, discount) = match (given_rate, field(&map, "discount")) {
        (Some(rate), discount) => (amount(rate)?, discount.map(str::to_owned)),
        (None, discount) => {
            let level = c
                .store
                .sale_price(company, party, item, date, billed, sale)?
                .ok_or_else(|| {
                    Error::Validation(format!(
                        "An invoice line needs rate, as the party has no price list with this item: {value}"
                    ))
                })?;
            let listed = (level.discount > 0)
                .then(|| format!("{}%", format_quantity(level.discount.into())));
            // The list has the price of the item's own unit.
            let holds = packed.as_ref().map_or(1000, |unit| i128::from(unit.1));
            let price = i64::try_from(i128::from(level.unit_price) * holds / 1000)
                .map_err(|_| Error::Validation("The price is too large".into()))?;
            (price, discount.map(str::to_owned).or(listed))
        }
    };
    Ok(InvoiceLine {
        item_id: item,
        location_id: c.godown(company, field(&map, "godown"))?,
        batch_id: batch,
        trade_ledger_id: field(&map, "ledger")
            .map(|name| c.ledger_named(company, name))
            .transpose()?,
        extra_allocations: Vec::new(),
        quantity: billed + free,
        billed_quantity: (free != 0).then_some(billed),
        unit_price: rate,
        rate_basis: packed
            .map(|(unit, quantity)| crate::inventory::InvoiceRateBasis { quantity, unit }),
        discount: match discount.as_deref() {
            None => InvoiceDiscount::None,
            Some(text) => match text.strip_suffix('%') {
                Some(rate) => InvoiceDiscount::Percent(rate.trim().to_owned()),
                None => InvoiceDiscount::Fixed(amount(text)?),
            },
        },
    })
}

/// An amount, or a percentage of the value of the lines.
fn charge(text: &str, of: i128) -> Result<i64> {
    let Some(percent) = text.trim().strip_suffix('%') else {
        return super::signed_amount(text);
    };
    let (sign, percent) = match percent.trim().strip_prefix('-') {
        Some(rest) => (-1, rest),
        None => (1, percent.trim()),
    };
    let share = of * i128::from(crate::gst::parse_percent(percent)?);
    i64::try_from(sign * (share * 2 + 100_000) / 200_000)
        .map_err(|_| Error::Validation("The charge is too large".into()))
}

/// Another address of the party, or the address of another ledger.
fn address(
    c: &Context<'_>,
    company: i64,
    party: i64,
    option: &str,
) -> Result<Option<PartyAddress>> {
    let Some(name) = c.optional(option) else {
        return Ok(None);
    };
    let known = c.store.ledger_addresses(company, party)?;
    if let Some(found) = known.iter().find(|one| one.name.eq_ignore_ascii_case(name)) {
        return Ok(Some(found.clone()));
    }
    let names: Vec<&str> = known.iter().map(|one| one.name.as_str()).collect();
    let missing = || {
        Error::Validation(format!(
            "There is no address {name}. The party has {}. Add one with ledger address",
            if names.is_empty() {
                "no others".to_owned()
            } else {
                names.join(", ")
            }
        ))
    };
    if option == "bill-to" {
        return Err(missing());
    }
    let ledger = c.ledger_named(company, name).map_err(|_| missing())?;
    let profile = c.store.ledger_profile(company, ledger)?;
    Ok(Some(PartyAddress {
        name: if profile.mailing_name.trim().is_empty() {
            c.store
                .ledgers(company)?
                .into_iter()
                .find(|one| one.id == ledger)
                .map(|one| one.name)
                .unwrap_or_default()
        } else {
            profile.mailing_name
        },
        address: profile.address,
        region: profile.region,
        postal_code: profile.postal_code,
        gstin: profile.tax_id,
    }))
}

/// The invoice described by the options in INVOICE_ARGS.
pub(super) fn invoice_draft(
    c: &Context<'_>,
    company: i64,
    kind: InvoiceKind,
    party: i64,
) -> Result<InvoiceDraft> {
    let date = c.date_or_today("date")?;
    let lines = c
        .list("line")
        .iter()
        .enumerate()
        .map(|(at, value)| {
            invoice_line(c, company, party, &date, kind == InvoiceKind::Sale, value).map_err(
                |error| match error {
                    Error::Validation(text) if c.list("line").len() > 1 => {
                        Error::Validation(format!("Line {}: {text}", at + 1))
                    }
                    other => other,
                },
            )
        })
        .collect::<Result<Vec<_>>>()?;
    let mut taxes = Vec::new();
    for entry in c.list("tax") {
        let (ledger, value) = pair(entry)?;
        taxes.push(InvoiceTaxLine {
            ledger_id: c.ledger_named(company, &ledger)?,
            amount: amount(&value)?,
            source_rates: Vec::new(),
        });
    }
    if kind == InvoiceKind::Sale && !c.list("goods-cost").is_empty() {
        return Err(Error::Validation(
            "Only a purchase has goods-cost. Use --charge".into(),
        ));
    }
    let mut value_of_lines = 0_i128;
    for line in &lines {
        value_of_lines += i128::from(line.net_amount()?);
    }
    let adjustments = c
        .list("charge")
        .iter()
        .chain(c.list("goods-cost"))
        .map(|entry| {
            let (ledger, value) = pair(entry)?;
            Ok(InvoiceAdjustment {
                ledger_id: c.ledger_named(company, &ledger)?,
                amount: charge(&value, value_of_lines)?,
                description: ledger,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let due_date = c.date("due")?;
    let credit_days = match c.number("credit-days")? {
        Some(days) => Some(
            u32::try_from(days)
                .map_err(|_| Error::Validation("Credit days must not be negative".into()))?,
        ),
        // The party's usual credit period.
        None if due_date.is_none() => c.store.ledger_terms(company, party)?.credit_days,
        None => None,
    };
    let mut taxes = taxes.into_iter();
    let first_tax = taxes.next();
    Ok(InvoiceDraft {
        kind,
        entry_mode: InvoiceEntryMode::Invoice,
        due_date,
        credit_days,
        reference: number(c, company, kind.voucher_kind(), &date)?,
        date,
        external_reference: InvoiceExternalReference {
            number: c.optional("supplier-number").map(str::to_owned),
            date: c.date("supplier-date")?,
        },
        bill_reference: None,
        bill_splits: Vec::new(),
        narration: c.text("narration").to_owned(),
        party_ledger_id: party,
        trade_ledger_id: trade_ledger(c, company, kind)?,
        tax_ledger_id: first_tax.as_ref().map(|t| t.ledger_id),
        tax_amount: first_tax.map_or(0, |t| t.amount),
        additional_taxes: taxes.collect(),
        tax_calculation: None,
        lines,
        adjustments,
    })
}

pub(super) fn plain_line(item: i64, godown: i64, quantity: i64, rate: i64) -> InvoiceLine {
    InvoiceLine {
        item_id: item,
        location_id: godown,
        batch_id: None,
        trade_ledger_id: None,
        extra_allocations: Vec::new(),
        quantity,
        billed_quantity: None,
        unit_price: rate,
        rate_basis: None,
        discount: InvoiceDiscount::None,
    }
}

/// Write ledgers, items and godowns as their ids, which stay when a name changes.
fn pin_names(
    c: &Context<'_>,
    company: i64,
    values: &mut serde_json::Map<String, Value>,
) -> Result<()> {
    let pin = |values: &mut serde_json::Map<String, Value>, key: &str| -> Result<()> {
        let name = values
            .get(key)
            .and_then(Value::as_str)
            .map(|name| name.trim().to_owned())
            .filter(|name| !name.is_empty());
        if let Some(name) = name {
            let id = match key {
                "item" => c.item_named(company, &name)?,
                "godown" => c.godown(company, Some(&name))?,
                _ => c.ledger_named(company, &name)?,
            };
            values.insert(key.into(), json!(format!("#{id}")));
        }
        Ok(())
    };
    for key in ["party", "ledger", "round-off"] {
        pin(values, key)?;
    }
    for line in values
        .get_mut("line")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
    {
        let mut map = fields(line, "item", LINE_FIELDS)?;
        for key in ["item", "ledger", "godown"] {
            pin(&mut map, key)?;
        }
        *line = Value::Object(map);
    }
    for key in ["charge", "goods-cost", "tax"] {
        for entry in values
            .get_mut(key)
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            let (ledger, amount) = pair(entry)?;
            let id = c.ledger_named(company, &ledger)?;
            *entry = json!(format!("#{id}={amount}"));
        }
    }
    Ok(())
}

/// Write the ledgers of charges by their names of today, as invoices show them.
fn name_charges(
    store: &crate::Store,
    company: i64,
    values: &mut serde_json::Map<String, Value>,
) -> Result<()> {
    let ledgers = store.ledgers(company)?;
    for key in ["charge", "goods-cost", "tax"] {
        for entry in values
            .get_mut(key)
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            let (ledger, amount) = pair(entry)?;
            let id = ledger
                .strip_prefix('#')
                .and_then(|id| id.parse::<i64>().ok());
            if let Some(found) = ledgers.iter().find(|one| Some(one.id) == id) {
                *entry = json!(format!("{}={amount}", found.name));
            }
        }
    }
    Ok(())
}

/// Try an invoice in the books, take it out again and keep it as held.
fn hold_invoice(c: &mut Context<'_>, company: i64) -> Result<Output> {
    let hold = Hold::parse(c.text("hold"))?;
    let mut values = c.values.clone();
    values.remove("hold");
    values.insert("date".into(), json!(c.date_or_today("date")?));
    pin_names(c, company, &mut values)?;
    let entry = Value::Object(values).to_string();
    let date = c.date_or_today("date")?;
    c.store.conn.execute_batch("SAVEPOINT held_invoice")?;
    let tried = post_held_invoice(c.store, company, &entry, &date, None)
        .and_then(|voucher| c.store.voucher(company, voucher));
    c.store
        .conn
        .execute_batch("ROLLBACK TO held_invoice; RELEASE held_invoice")?;
    let voucher =
        tried?.ok_or_else(|| Error::Validation("The invoice could not be tried".into()))?;
    let own = c
        .optional("voucher-type")
        .map(|name| own_type(c, company, name, voucher.kind))
        .transpose()?;
    let id = c.store.hold_voucher(
        company,
        &HeldVoucher {
            id: 0,
            hold,
            kind: voucher.kind,
            voucher_type_id: own.map(|own| own.id),
            date,
            until: None,
            narration: voucher.narration,
            postings: voucher.postings,
            party_lines: Vec::new(),
            voucher_id: None,
            dropped: false,
            entry: Some(entry),
        },
    )?;
    done(
        id,
        format!(
            "{} invoice held. It does not affect the books or the stock",
            hold.as_str()
        ),
    )
}

/// Enter a held invoice as if it were given now. Returns the voucher id.
pub(crate) fn post_held_invoice(
    store: &mut crate::Store,
    company: i64,
    entry: &str,
    date: &str,
    number: Option<&str>,
) -> Result<i64> {
    let bad = || Error::Validation("The held invoice cannot be read".into());
    let Ok(Value::Object(mut values)) = serde_json::from_str(entry) else {
        return Err(bad());
    };
    name_charges(store, company, &mut values)?;
    values.insert("date".into(), json!(date));
    if let Some(number) = number {
        values.insert("number".into(), json!(number));
    }
    let company = Some(format!("#{company}"));
    let mut context = Context::new(store, std::path::Path::new(""), company, values);
    match invoice_create(&mut context)? {
        Output::Value(value) => value["voucher"].as_i64().ok_or_else(bad),
        _ => Err(bad()),
    }
}

fn invoice_create(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    if c.optional("hold").is_some() {
        return hold_invoice(c, company);
    }
    super::classes::fill(c, company, "invoice create")?;
    let kind = invoice_kind(c.text("kind"));
    let party = c.ledger(company, "party")?;
    let mut draft = invoice_draft(c, company, kind, party)?;
    let foreign = match super::currency::chosen(c, company, &draft.date)? {
        Some((currency, rate)) => {
            let totals = super::currency::convert_invoice(&mut draft, rate.rate)?;
            Some((currency, rate, totals))
        }
        None => None,
    };
    let choices = gst_choices(c, company, party)?;
    check_limit(c, company, &draft, choices.as_ref(), 0)?;
    let id = match choices {
        Some(choices) => c.store.create_gst_invoice(company, &draft, &choices)?,
        None => c.store.create_invoice(company, &draft)?,
    };
    if let Some((currency, rate, totals)) = foreign {
        let saved = c
            .store
            .invoice(company, id)?
            .ok_or_else(|| Error::Validation("The invoice was not saved".into()))?;
        let total = i64::try_from(saved.total)
            .map_err(|_| Error::Validation("The invoice is too large".into()))?;
        let total = super::currency::invoice_total(totals, total, &currency, rate.rate)?;
        let sign = if kind == InvoiceKind::Sale { 1 } else { -1 };
        c.store
            .attach_foreign_amount(company, saved.voucher_id, rate.id, party, sign * total)?;
    }
    created(c, company, id)
}

/// Refuse a credit or debit note that takes a customer over the credit limit.
/// `old` is what the voucher posts already.
fn check_note_limit(
    c: &Context<'_>,
    company: i64,
    kind: crate::VoucherKind,
    postings: &[Posting],
    old: &[Posting],
) -> Result<()> {
    if !matches!(
        kind,
        crate::VoucherKind::CreditNote | crate::VoucherKind::DebitNote
    ) || c.flag("over-limit")
    {
        return Ok(());
    }
    let sum = |lines: &[Posting], ledger: i64| -> i128 {
        lines
            .iter()
            .filter(|p| p.ledger_id == ledger)
            .map(|p| i128::from(p.amount))
            .sum()
    };
    // Only assets and liabilities, such as parties, have credit terms.
    let kept: Vec<i64> = c
        .store
        .ledgers(company)?
        .into_iter()
        .filter(|l| {
            matches!(
                l.category,
                crate::Category::Asset | crate::Category::Liability
            )
        })
        .map(|l| l.id)
        .collect();
    for line in postings.iter().filter(|p| kept.contains(&p.ledger_id)) {
        let ledger = line.ledger_id;
        let added = sum(postings, ledger) - sum(old, ledger);
        let Some(limit) = c.store.ledger_terms(company, ledger)?.credit_limit else {
            continue;
        };
        let owed = c.store.ledger_facts(company, ledger, "9999-12-31")?.balance;
        let after = i128::from(owed) + added;
        if added > 0 && after > i128::from(limit) {
            return Err(Error::Validation(format!(
                "The customer would owe {}, over the credit limit of {}. Use --over-limit to allow it",
                money(after),
                format_amount(limit)
            )));
        }
    }
    Ok(())
}

/// Refuse a sale that takes the customer over the credit limit. `before` is
/// what the invoice adds to the balance already.
pub(super) fn check_limit(
    c: &Context<'_>,
    company: i64,
    draft: &InvoiceDraft,
    choices: Option<&GstChoices>,
    before: i128,
) -> Result<()> {
    if draft.kind != InvoiceKind::Sale || c.flag("over-limit") {
        return Ok(());
    }
    let Some(limit) = c
        .store
        .ledger_terms(company, draft.party_ledger_id)?
        .credit_limit
    else {
        return Ok(());
    };
    let total = match choices {
        Some(choices) => c.store.apply_gst(company, draft, choices)?.draft.total()?,
        None => draft.total()?,
    };
    let owed = c
        .store
        .ledger_facts(company, draft.party_ledger_id, "9999-12-31")?
        .balance;
    let after = i128::from(owed) - before + total;
    if total > before && after > i128::from(limit) {
        return Err(Error::Validation(format!(
            "The customer would owe {}, over the credit limit of {}. Use --over-limit to allow it",
            money(after),
            format_amount(limit)
        )));
    }
    Ok(())
}

/// How to work out GST, or nothing when the tax is given by hand.
pub(super) fn gst_choices(c: &Context<'_>, company: i64, party: i64) -> Result<Option<GstChoices>> {
    if !c.list("tax").is_empty() || c.flag("no-gst") {
        return Ok(None);
    }
    let billed = match c.optional("bill-to") {
        Some(_) => address(c, company, party, "bill-to")?,
        None => None,
    };
    Ok(Some(GstChoices {
        billed,
        place_of_supply: c.optional("place-of-supply").map(str::to_owned),
        reverse_charge: c.flag("reverse-charge"),
        export_with_tax: c.flag("export-with-tax"),
        no_credit: c.flag("no-credit"),
        round_off: c
            .optional("round-off")
            .map(|name| c.ledger_named(company, name))
            .transpose()?,
    }))
}

/// Keep what an invoice carries beside its amounts.
fn extras(c: &mut Context<'_>, company: i64, invoice: i64, voucher: i64) -> Result<()> {
    let notes = c
        .list("line")
        .iter()
        .map(|line| {
            Ok(field(&fields(line, "item", LINE_FIELDS)?, "note")
                .unwrap_or_default()
                .to_owned())
        })
        .collect::<Result<Vec<_>>>()?;
    let draft = c.store.invoice_draft(company, invoice)?;
    let mut value = 0_i128;
    for line in &draft.lines {
        value += i128::from(line.net_amount()?);
    }
    let mut landed = None;
    for cost in c.list("goods-cost") {
        *landed.get_or_insert(0) += charge(&pair(cost)?.1, value)?;
    }
    if notes.iter().any(|note| !note.is_empty()) || landed.is_some() {
        c.store.set_invoice_extras(
            company,
            invoice,
            (!notes.is_empty()).then_some(&notes[..]),
            landed,
        )?;
    }
    for (option, role) in [("ship-to", "ship"), ("bill-to", "bill")] {
        if c.given(option).is_some() {
            let found = address(c, company, draft.party_ledger_id, option)?;
            c.store
                .set_voucher_address(company, voucher, role, found.as_ref())?;
        }
    }
    if let Some(text) = c.given("dispatch").map(str::to_owned) {
        let mut details = c.store.voucher_details(company, voucher)?;
        details.dispatch_details = text;
        c.store.save_voucher_details(company, voucher, &details)?;
    }
    Ok(())
}

pub(super) fn created(c: &mut Context<'_>, company: i64, id: i64) -> Result<Output> {
    let saved = c
        .store
        .invoice(company, id)?
        .ok_or_else(|| Error::Validation("The invoice was not saved".into()))?;
    extras(c, company, id, saved.voucher_id)?;
    if let Some(name) = c.optional("voucher-type") {
        let own = own_type(c, company, name, saved.kind.voucher_kind())?;
        c.store
            .set_voucher_type(company, saved.voucher_id, own.id)?;
    }
    Ok(Output::Value(json!({
        "id": id,
        "voucher": saved.voucher_id,
        "number": saved.reference,
        "date": saved.date,
        "taxes": saved.taxes.iter().map(|t| json!({"ledger": t.ledger, "amount": format_amount(t.amount)})).collect::<Vec<_>>(),
        "total": money(saved.total),
        "message": format!("Invoice {} created", saved.reference),
    })))
}

fn invoice_settle(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    let invoice = find_invoice(c, company)?;
    let bank = c.ledger(company, "bank")?;
    let date = c.date_or_today("date")?;
    let value = match c.amount("amount")? {
        Some(value) => value,
        None => i64::try_from(invoice.outstanding)
            .map_err(|_| Error::Validation("The amount is too large".into()))?,
    };
    let kind = if invoice.kind == InvoiceKind::Sale {
        crate::VoucherKind::Receipt
    } else {
        crate::VoucherKind::Payment
    };
    let number = number(c, company, kind, &date)?;
    let id = c
        .store
        .settle_invoice(company, invoice.id, bank, &date, &number, value)?;
    done(
        id,
        format!(
            "{} recorded against invoice {}",
            format_amount(value),
            invoice.reference
        ),
    )
}
