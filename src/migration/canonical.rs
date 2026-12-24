//! Restates a Tally voucher in the exact form the invoice importer accepts.
//! Returns None when the voucher needs the general posting route instead.
use super::{
    source::{BatchRecord, EntryRecord, StockRecord, VoucherRecord},
    Base, Books,
};
use crate::{
    exchange::WHOLE_LINE_RATE,
    inventory::{discounted_line_amount_with_basis, InvoiceDiscount},
    parse_amount,
    tables::escape,
    Category,
};
use rust_decimal::Decimal;
use std::fmt::Write;

fn field(out: &mut String, name: &str, value: &str) {
    if !value.is_empty() {
        write!(out, "<{name}>{}</{name}>", escape(value)).unwrap();
    }
}

/// Tally's sign: a debit is negative.
pub(super) fn tally_amount(amount: i64) -> String {
    let sign = if amount > 0 { "-" } else { "" };
    let amount = amount.unsigned_abs();
    format!("{sign}{}.{:02}", amount / 100, amount % 100)
}

fn side(amount: i64) -> &'static str {
    if amount > 0 {
        "Yes"
    } else {
        "No"
    }
}

fn day(date: &str) -> String {
    date.replace('-', "")
}

pub(super) struct Header<'a> {
    pub base: &'a str,
    pub number: &'a str,
    pub view: &'a str,
}

fn open(v: &VoucherRecord, header: &Header<'_>) -> String {
    let mut out = format!(
        "<VOUCHER GUID=\"{}\" ALTERID=\"{}\">",
        escape(&v.guid),
        escape(&v.alter_id)
    );
    field(&mut out, "DATE", &day(&v.date));
    field(&mut out, "VOUCHERTYPENAME", header.base);
    field(&mut out, "VOUCHERNUMBER", header.number);
    field(&mut out, "NARRATION", &v.narration);
    field(&mut out, "PERSISTEDVIEW", header.view);
    out
}

fn bill_type(kind: &str) -> Option<&'static str> {
    ["New Ref", "Agst Ref", "Advance", "On Account"]
        .into_iter()
        .find(|known| known.eq_ignore_ascii_case(kind))
}

fn ledger_entry(entry: &EntryRecord, party: bool, tax_rates: &[String]) -> Option<String> {
    let mut out = String::from("<LEDGERENTRIES.LIST>");
    field(&mut out, "LEDGERNAME", &entry.ledger);
    field(&mut out, "ISDEEMEDPOSITIVE", side(entry.amount));
    field(&mut out, "ISPARTYLEDGER", if party { "Yes" } else { "No" });
    field(&mut out, "AMOUNT", &tally_amount(entry.amount));
    for rate in tax_rates {
        write!(
            out,
            "<BASICRATEOFINVOICETAX.LIST><BASICRATEOFINVOICETAX>{rate}</BASICRATEOFINVOICETAX></BASICRATEOFINVOICETAX.LIST>"
        )
        .unwrap();
    }
    if party {
        for bill in &entry.bills {
            out.push_str("<BILLALLOCATIONS.LIST>");
            field(&mut out, "NAME", &bill.name);
            field(&mut out, "BILLTYPE", bill_type(&bill.kind)?);
            if bill.kind.eq_ignore_ascii_case("New Ref") {
                field(&mut out, "BILLCREDITPERIOD", &bill.credit);
            }
            field(&mut out, "AMOUNT", &tally_amount(bill.amount));
            out.push_str("</BILLALLOCATIONS.LIST>");
        }
    }
    out.push_str("</LEDGERENTRIES.LIST>");
    Some(out)
}

fn bills_cover(entry: &EntryRecord) -> bool {
    !entry.bills.is_empty()
        && entry
            .bills
            .iter()
            .map(|bill| i128::from(bill.amount))
            .sum::<i128>()
            == i128::from(entry.amount)
}

fn batch(out: &mut String, books: &Books<'_>, row: &BatchRecord) {
    out.push_str("<BATCHALLOCATIONS.LIST>");
    field(out, "GODOWNNAME", books.godown(&row.godown));
    field(out, "BATCHNAME", &row.batch);
    field(out, "ACTUALQTY", &row.actual);
    field(out, "BILLEDQTY", &row.billed);
    field(out, "AMOUNT", &tally_amount(row.amount));
    field(out, "TRACKINGNUMBER", &row.tracking);
    field(out, "ORDERNO", &row.order);
    if !row.order.is_empty() {
        field(
            out,
            "ORDERDUEDATE",
            &day(row.order_due.as_deref().unwrap_or_default()),
        );
    }
    out.push_str("</BATCHALLOCATIONS.LIST>");
}

/// The rate and discount text, or a whole-line price when they do not
/// reproduce Tally's amount to the paisa.
fn pricing(books: &Books<'_>, row: &StockRecord) -> (String, String) {
    let exact = || -> Option<bool> {
        let unit = books.measure(&row.item)?;
        let billed = if row.billed.is_empty() {
            &row.actual
        } else {
            &row.billed
        };
        let billed = unit.quantity(billed).ok()?.checked_abs()?;
        let (price, per) = row.rate.split_once('/')?;
        let price = parse_amount(price.trim()).ok()?;
        let basis = unit.rate_basis(per).ok()?;
        let discount = if row.discount.parse::<Decimal>().is_ok_and(|d| !d.is_zero()) {
            InvoiceDiscount::Percent(row.discount.clone())
        } else {
            InvoiceDiscount::None
        };
        let (amount, _) =
            discounted_line_amount_with_basis(billed, price, &discount, basis.as_ref()).ok()?;
        Some(amount == row.amount.abs())
    };
    if row.amount == 0 {
        (String::new(), String::new())
    } else if exact() == Some(true) {
        (row.rate.clone(), row.discount.clone())
    } else {
        (WHOLE_LINE_RATE.into(), String::new())
    }
}

fn stock_entry(books: &Books<'_>, row: &StockRecord, account: Option<&str>) -> String {
    let mut out = String::from("<ALLINVENTORYENTRIES.LIST>");
    let (rate, discount) = pricing(books, row);
    field(&mut out, "STOCKITEMNAME", &row.item);
    if row.amount != 0 {
        field(&mut out, "ISDEEMEDPOSITIVE", side(row.amount));
    }
    field(&mut out, "RATE", &rate);
    field(&mut out, "DISCOUNT", &discount);
    field(&mut out, "AMOUNT", &tally_amount(row.amount));
    field(&mut out, "ACTUALQTY", &row.actual);
    field(&mut out, "BILLEDQTY", &row.billed);
    if row.batches.is_empty() {
        field(&mut out, "GODOWNNAME", books.godown(""));
    }
    for part in &row.batches {
        batch(&mut out, books, part);
    }
    if let Some(account) = account {
        out.push_str("<ACCOUNTINGALLOCATIONS.LIST>");
        field(&mut out, "LEDGERNAME", account);
        if row.amount != 0 {
            field(&mut out, "ISDEEMEDPOSITIVE", side(row.amount));
        }
        field(&mut out, "AMOUNT", &tally_amount(row.amount));
        out.push_str("</ACCOUNTINGALLOCATIONS.LIST>");
    }
    out.push_str("</ALLINVENTORYENTRIES.LIST>");
    out
}

/// A sale, purchase or note against a party whose bills are tracked.
pub(super) fn invoice(
    books: &Books<'_>,
    v: &VoucherRecord,
    header: &Header<'_>,
    base: Base,
) -> Option<String> {
    let party = books.party_entry(v)?;
    let entry = &v.entries[party];
    if entry.amount == 0 || !bills_cover(entry) || !books.tracks_bills(&entry.ledger) {
        return None;
    }
    let mut out = open(v, header);
    field(&mut out, "REFERENCE", &v.reference);
    if !v.reference.is_empty() {
        if let Some(date) = &v.reference_date {
            field(&mut out, "REFERENCEDATE", &day(date));
        }
    }
    field(&mut out, "PARTYLEDGERNAME", &entry.ledger);
    field(&mut out, "ISINVOICE", "Yes");
    if matches!(base, Base::CreditNote | Base::DebitNote) && !v.original_number.is_empty() {
        field(&mut out, "ORIGINALINVOICENUMBER", &v.original_number);
        field(&mut out, "ORIGINALINVOICEDATE", &day(&v.original_date));
    }
    let taxable = books.taxable_value(v);
    for (index, line) in v.entries.iter().enumerate() {
        if line.amount == 0 {
            continue;
        }
        let nested: i128 = v
            .items
            .iter()
            .filter(|item| item.nested_in == Some(index))
            .map(|item| i128::from(item.amount))
            .sum();
        if v.items.iter().any(|item| item.nested_in == Some(index)) {
            if nested != i128::from(line.amount) {
                return None;
            }
            continue;
        }
        let with_party = (line.amount > 0) == (entry.amount > 0);
        let rates = if index != party && !with_party && books.duty(&line.ledger).is_some() {
            if line.tax_rates.is_empty() {
                vec![super::charged_rate(line.amount, taxable)]
            } else {
                line.tax_rates.clone()
            }
        } else {
            Vec::new()
        };
        out.push_str(&ledger_entry(line, index == party, &rates)?);
    }
    for item in &v.items {
        let account = match (item.nested_in, item.accounts.as_slice()) {
            (Some(index), _) => v.entries[index].ledger.as_str(),
            (None, [(ledger, amount)]) if *amount == item.amount => ledger,
            (None, []) if item.amount == 0 => {
                out.push_str(&stock_entry(books, item, None));
                continue;
            }
            _ => return None,
        };
        out.push_str(&stock_entry(books, item, Some(account)));
    }
    out.push_str("</VOUCHER>");
    Some(out)
}

/// A receipt or payment that settles or advances one party's bills.
pub(super) fn settlement(
    books: &Books<'_>,
    v: &VoucherRecord,
    header: &Header<'_>,
) -> Option<String> {
    let mut parties = v
        .entries
        .iter()
        .enumerate()
        .filter(|(_, e)| !e.bills.is_empty());
    let (party, entry) = parties.next()?;
    if parties.next().is_some()
        || !v.items.is_empty()
        || !bills_cover(entry)
        || !books.tracks_bills(&entry.ledger)
        || v.entries.iter().filter(|e| e.amount != 0).count() != 2
        || !v.entries.iter().enumerate().any(|(i, e)| {
            i != party
                && books.is_money(&e.ledger)
                && books.category(&e.ledger) == Some(Category::Asset)
        })
    {
        return None;
    }
    let mut out = open(v, header);
    for (index, line) in v.entries.iter().enumerate().filter(|(_, e)| e.amount != 0) {
        out.push_str(&ledger_entry(line, index == party, &[])?);
    }
    out.push_str("</VOUCHER>");
    Some(out)
}

/// Orders, delivery notes, receipt notes and rejections.
pub(super) fn stock_document(
    books: &Books<'_>,
    v: &VoucherRecord,
    header: &Header<'_>,
) -> Option<String> {
    if v.items.is_empty() {
        return None;
    }
    let mut out = open(v, header);
    field(&mut out, "PARTYLEDGERNAME", &v.party);
    for item in &v.items {
        let account = item.accounts.first().map(|(ledger, _)| ledger.as_str());
        let mut item = item.clone();
        if item.rate.is_empty() || pricing(books, &item).0 == WHOLE_LINE_RATE {
            item.rate.clear();
        }
        out.push_str(&document_entry(books, &item, account));
    }
    out.push_str("</VOUCHER>");
    Some(out)
}

fn document_entry(books: &Books<'_>, row: &StockRecord, account: Option<&str>) -> String {
    let mut out = String::from("<ALLINVENTORYENTRIES.LIST>");
    field(&mut out, "STOCKITEMNAME", &row.item);
    if row.amount != 0 {
        field(&mut out, "ISDEEMEDPOSITIVE", side(row.amount));
    }
    field(&mut out, "RATE", &row.rate);
    field(&mut out, "AMOUNT", &tally_amount(row.amount));
    field(&mut out, "ACTUALQTY", &row.actual);
    field(&mut out, "BILLEDQTY", &row.billed);
    for part in &row.batches {
        batch(&mut out, books, part);
    }
    if let Some(account) = account {
        out.push_str("<ACCOUNTINGALLOCATIONS.LIST>");
        field(&mut out, "LEDGERNAME", account);
        out.push_str("</ACCOUNTINGALLOCATIONS.LIST>");
    }
    out.push_str("</ALLINVENTORYENTRIES.LIST>");
    out
}
