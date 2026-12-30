//! Books written the way TallyPrime writes its own, so that vouchers entered
//! here can go back into Tally while both are in use.
//!
//! Every voucher carries an identity of its own. Tally replaces the voucher
//! with that identity when it is sent again, and a later copy from Tally
//! recognises it as one that is here already.
use crate::sharing::Cached as _;
use crate::{tables::escape, Result, Store};
use rusqlite::{params, Connection, OptionalExtension, Params, Row};
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

pub(crate) const TABLES: &[&str] = &["tally_identities", "tally_sent"];

pub(crate) fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS tally_identities(
            company_id INTEGER PRIMARY KEY REFERENCES companies(id),
            identity TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS tally_sent(
            company_id INTEGER NOT NULL REFERENCES companies(id),
            kind TEXT NOT NULL,
            local_id INTEGER NOT NULL,
            digest TEXT NOT NULL,
            sent_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
            PRIMARY KEY(company_id, kind, local_id)
        );",
    )?;
    Ok(())
}

/// Groups that every company in Tally has.
const TALLY_GROUPS: &[&str] = &[
    "Bank Accounts",
    "Bank OCC A/c",
    "Bank OD A/c",
    "Branch / Divisions",
    "Capital Account",
    "Cash-in-Hand",
    "Current Assets",
    "Current Liabilities",
    "Deposits (Asset)",
    "Direct Expenses",
    "Direct Incomes",
    "Duties & Taxes",
    "Fixed Assets",
    "Indirect Expenses",
    "Indirect Incomes",
    "Investments",
    "Loans & Advances (Asset)",
    "Loans (Liability)",
    "Misc. Expenses (ASSET)",
    "Provisions",
    "Purchase Accounts",
    "Reserves & Surplus",
    "Sales Accounts",
    "Secured Loans",
    "Stock-in-Hand",
    "Sundry Creditors",
    "Sundry Debtors",
    "Suspense A/c",
    "Unsecured Loans",
];

/// One master or voucher in Tally's XML.
#[derive(Debug, Clone)]
pub struct Record {
    /// Tally's name for the kind of master, or our own for a voucher.
    pub kind: &'static str,
    pub id: i64,
    pub name: String,
    pub date: String,
    pub xml: String,
}

#[derive(Debug, Clone, Default)]
pub struct TallyBooks {
    pub masters: Vec<Record>,
    pub vouchers: Vec<Record>,
    /// What Tally will not get, and why.
    pub notes: Vec<String>,
}

fn rows<T>(
    conn: &Connection,
    sql: &str,
    params: impl Params,
    read: impl FnMut(&Row<'_>) -> rusqlite::Result<T>,
) -> Result<Vec<T>> {
    Ok(conn
        .prepare_cached(sql)?
        .query_map(params, read)?
        .collect::<rusqlite::Result<_>>()?)
}

fn tag(out: &mut String, name: &str, value: &str) {
    if !value.is_empty() {
        let _ = write!(out, "<{name}>{}</{name}>", escape(value));
    }
}

/// Tally shows debits as negative amounts.
fn money(amount: i128) -> String {
    let amount = -amount;
    let sign = if amount < 0 { "-" } else { "" };
    let whole = amount.unsigned_abs();
    format!("{sign}{}.{:02}", whole / 100, whole % 100)
}

fn plain(thousandths: i128) -> String {
    let text = crate::format_quantity(thousandths);
    if text.contains('.') {
        text.trim_end_matches('0').trim_end_matches('.').to_owned()
    } else {
        text
    }
}

fn day(date: &str) -> String {
    date.replace('-', "")
}

fn yes(flag: bool) -> &'static str {
    if flag {
        "Yes"
    } else {
        "No"
    }
}

fn named(tag_name: &str, name: &str, alias: &str, inside: &str) -> String {
    let alias = if alias.is_empty() || alias.eq_ignore_ascii_case(name) {
        String::new()
    } else {
        format!("<NAME>{}</NAME>", escape(alias))
    };
    format!(
        "<{tag_name} NAME=\"{0}\" ACTION=\"Create\"><NAME.LIST TYPE=\"String\"><NAME>{0}</NAME>{alias}</NAME.LIST>{inside}</{tag_name}>",
        escape(name)
    )
}

/// An envelope Tally imports, either as a file or over its port.
pub fn import_envelope<'a>(
    report: &str,
    company: &str,
    records: impl IntoIterator<Item = &'a Record>,
) -> String {
    let mut out = format!(
        "<ENVELOPE><HEADER><TALLYREQUEST>Import Data</TALLYREQUEST></HEADER><BODY><IMPORTDATA><REQUESTDESC><REPORTNAME>{report}</REPORTNAME><STATICVARIABLES>"
    );
    tag(&mut out, "SVCURRENTCOMPANY", company);
    out.push_str("</STATICVARIABLES></REQUESTDESC><REQUESTDATA>");
    for record in records {
        out.push_str("<TALLYMESSAGE xmlns:UDF=\"TallyUDF\">");
        out.push_str(&record.xml);
        out.push_str("</TALLYMESSAGE>\r\n");
    }
    out.push_str("</REQUESTDATA></IMPORTDATA></BODY></ENVELOPE>");
    out
}

pub(crate) fn digest(text: &str) -> String {
    use sha2::Digest as _;
    sha2::Sha256::digest(text.as_bytes())
        .iter()
        .take(16)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[derive(Default)]
struct LedgerName {
    name: String,
    billed: bool,
}

/// A bill a party amount belongs to. The amount has no sign.
struct Bill {
    kind: &'static str,
    name: String,
    amount: i128,
    credit_days: Option<i64>,
}

#[derive(Default)]
struct Part {
    location: Option<i64>,
    batch: Option<i64>,
    actual: i128,
    billed: i128,
    amount: i128,
    tracking: String,
    order: String,
    due: String,
}

struct Line {
    item: i64,
    inward: bool,
    rate: String,
    discount: String,
    parts: Vec<Part>,
    /// Ledger, what it takes with debits positive, and its cost centres.
    account: Option<(i64, i128)>,
}

struct Entry {
    ledger: i64,
    amount: i128,
    party: bool,
    costs: Vec<(i64, i128)>,
    cleared: Option<String>,
}

struct Export<'a> {
    conn: &'a Connection,
    company: i64,
    identity: String,
    ledgers: HashMap<i64, LedgerName>,
    items: HashMap<i64, (String, String)>,
    locations: HashMap<i64, String>,
    batches: HashMap<i64, String>,
    centres: HashMap<i64, (String, String)>,
    /// Ledgers of sales and purchases.
    trades: HashSet<i64>,
    /// First day of the books, as Tally writes it.
    starts: String,
}

impl Export<'_> {
    fn list<T>(
        &self,
        sql: &str,
        read: impl FnMut(&Row<'_>) -> rusqlite::Result<T>,
    ) -> Result<Vec<T>> {
        rows(self.conn, sql, [self.company], read)
    }

    fn ledger(&self, id: i64) -> &str {
        self.ledgers.get(&id).map_or("", |ledger| &ledger.name)
    }

    fn from_tally(&self, kind: &str) -> Result<HashSet<i64>> {
        Ok(rows(
            self.conn,
            "SELECT local_id FROM imported_record_metadata WHERE company_id = ?1 AND kind = ?2",
            params![self.company, kind],
            |r| r.get(0),
        )?
        .into_iter()
        .collect())
    }

    fn rates(&self, owner: &str, id: i64) -> Result<String> {
        let list: Vec<(String, String, String, String, i64, i64, bool)> = rows(
            self.conn,
            "SELECT effective_from, hsn, description, taxability, rate, cess_rate, reverse_charge
             FROM tax_rates WHERE company_id = ?1 AND owner_kind = ?2 AND owner_id = ?3 ORDER BY effective_from",
            params![self.company, owner, id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            },
        )?;
        let mut out = String::new();
        if !list.is_empty() {
            out.push_str("<GSTAPPLICABLE>&#4; Applicable</GSTAPPLICABLE>");
        }
        for (from, hsn, description, taxability, rate, cess, reverse) in list {
            if taxability != "Unknown" {
                out.push_str("<GSTDETAILS.LIST>");
                tag(&mut out, "APPLICABLEFROM", &day(&from));
                tag(&mut out, "TAXABILITY", &taxability);
                tag(&mut out, "SRCOFGSTDETAILS", "Specify Details Here");
                tag(&mut out, "ISREVERSECHARGEAPPLICABLE", yes(reverse));
                out.push_str("<STATEWISEDETAILS.LIST><STATENAME>&#4; Any</STATENAME>");
                let half = i128::from(rate) * 10 / 2;
                for (head, rate) in [
                    ("CGST", half),
                    ("SGST/UTGST", half),
                    ("IGST", i128::from(rate) * 10),
                    ("Cess", i128::from(cess) * 10),
                ] {
                    if head == "Cess" && rate == 0 {
                        continue;
                    }
                    let whole = format!("{}.{:04}", rate / 10_000, rate % 10_000);
                    let _ = write!(
                        out,
                        "<RATEDETAILS.LIST><GSTRATEDUTYHEAD>{head}</GSTRATEDUTYHEAD><GSTRATEVALUATIONTYPE>Based on Value</GSTRATEVALUATIONTYPE><GSTRATE>{}</GSTRATE></RATEDETAILS.LIST>",
                        whole.trim_end_matches('0').trim_end_matches('.')
                    );
                }
                out.push_str("</STATEWISEDETAILS.LIST></GSTDETAILS.LIST>");
            }
            if !hsn.is_empty() {
                out.push_str("<HSNDETAILS.LIST>");
                tag(&mut out, "APPLICABLEFROM", &day(&from));
                tag(&mut out, "HSNCODE", &hsn);
                tag(&mut out, "HSN", &description);
                tag(&mut out, "SRCOFHSNDETAILS", "Specify Details Here");
                out.push_str("</HSNDETAILS.LIST>");
            }
        }
        Ok(out)
    }

    fn quantity(&self, item: i64, quantity: i128) -> String {
        let unit = self.items.get(&item).map_or("", |(_, unit)| unit);
        format!("{} {unit}", plain(quantity)).trim().to_owned()
    }

    fn stock_line(
        &self,
        list: &str,
        line: &Line,
        costs: &mut Vec<(i64, Vec<(i64, i128)>)>,
    ) -> String {
        let mut out = format!("<{list}>");
        let name = self.items.get(&line.item).map_or("", |(name, _)| name);
        let unit = self.items.get(&line.item).map_or("", |(_, unit)| unit);
        tag(&mut out, "STOCKITEMNAME", name);
        tag(&mut out, "ISDEEMEDPOSITIVE", yes(line.inward));
        let total = |of: fn(&Part) -> i128| line.parts.iter().map(of).sum::<i128>();
        let (actual, billed) = (total(|part| part.actual), total(|part| part.billed));
        let amount = total(|part| part.amount);
        let signed = |amount: i128| money(if line.inward { amount } else { -amount });
        if !line.rate.is_empty() {
            tag(&mut out, "RATE", &format!("{}/{unit}", line.rate));
        }
        tag(&mut out, "DISCOUNT", &line.discount);
        if amount != 0 {
            tag(&mut out, "AMOUNT", &signed(amount));
        }
        tag(&mut out, "ACTUALQTY", &self.quantity(line.item, actual));
        tag(&mut out, "BILLEDQTY", &self.quantity(line.item, billed));
        for part in &line.parts {
            out.push_str("<BATCHALLOCATIONS.LIST>");
            let place = part.location.and_then(|id| self.locations.get(&id));
            tag(
                &mut out,
                "GODOWNNAME",
                place.map_or("Main Location", |name| name),
            );
            let batch = part.batch.and_then(|id| self.batches.get(&id));
            tag(
                &mut out,
                "BATCHNAME",
                batch.map_or("Primary Batch", |name| name),
            );
            tag(&mut out, "TRACKINGNUMBER", &part.tracking);
            tag(&mut out, "ORDERNO", &part.order);
            tag(&mut out, "ORDERDUEDATE", &day(&part.due));
            if part.amount != 0 {
                tag(&mut out, "AMOUNT", &signed(part.amount));
            }
            tag(
                &mut out,
                "ACTUALQTY",
                &self.quantity(line.item, part.actual),
            );
            tag(
                &mut out,
                "BILLEDQTY",
                &self.quantity(line.item, part.billed),
            );
            out.push_str("</BATCHALLOCATIONS.LIST>");
        }
        if let Some((ledger, amount)) = line.account {
            out.push_str("<ACCOUNTINGALLOCATIONS.LIST>");
            tag(&mut out, "LEDGERNAME", self.ledger(ledger));
            tag(&mut out, "ISDEEMEDPOSITIVE", yes(amount > 0));
            tag(&mut out, "AMOUNT", &money(amount));
            // Cost centres of the ledger are spread over its lines in turn.
            if let Some((_, pool)) = costs.iter_mut().find(|(id, _)| *id == ledger) {
                let mut left = amount.abs();
                let mut share = Vec::new();
                for (centre, available) in pool.iter_mut() {
                    let part = left.min(*available);
                    if part > 0 {
                        share.push((*centre, part));
                        *available -= part;
                        left -= part;
                    }
                }
                self.costs(&mut out, &share, amount < 0);
            }
            out.push_str("</ACCOUNTINGALLOCATIONS.LIST>");
        }
        let _ = write!(out, "</{list}>");
        out
    }

    fn costs(&self, out: &mut String, costs: &[(i64, i128)], credit: bool) {
        let mut categories: Vec<&str> = Vec::new();
        for (centre, _) in costs {
            let category = self
                .centres
                .get(centre)
                .map_or("", |(_, category)| category);
            if !categories.contains(&category) {
                categories.push(category);
            }
        }
        for category in categories {
            out.push_str("<CATEGORYALLOCATIONS.LIST>");
            tag(out, "CATEGORY", category);
            for (centre, amount) in costs {
                let Some((name, _)) = self.centres.get(centre).filter(|(_, own)| own == category)
                else {
                    continue;
                };
                out.push_str("<COSTCENTREALLOCATIONS.LIST>");
                tag(out, "NAME", name);
                tag(
                    out,
                    "AMOUNT",
                    &money(if credit { -amount } else { *amount }),
                );
                out.push_str("</COSTCENTREALLOCATIONS.LIST>");
            }
            out.push_str("</CATEGORYALLOCATIONS.LIST>");
        }
    }

    /// The bills a voucher raises or settles, by ledger.
    fn bills(&self, voucher: i64) -> Result<Vec<(i64, Bill)>> {
        let mut found = Vec::new();
        let mut add = |sql: &str| -> Result<()> {
            found.extend(rows(self.conn, sql, [voucher], |r| {
                let kind: String = r.get(1)?;
                Ok((
                    r.get(0)?,
                    Bill {
                        kind: match kind.as_str() {
                            "New Ref" => "New Ref",
                            "Agst Ref" => "Agst Ref",
                            "Advance" => "Advance",
                            _ => "On Account",
                        },
                        name: r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                        amount: r.get::<_, i64>(3)?.into(),
                        credit_days: r.get(4)?,
                    },
                ))
            })?);
            Ok(())
        };
        add("SELECT ledger_id, kind, name, ABS(amount), CAST(julianday(due_date) - julianday(COALESCE(bill_date, due_date)) AS INTEGER)
             FROM bill_references WHERE voucher_id = ?1 ORDER BY id")?;
        // An invoice in one bill, or in several with their own due dates.
        add("SELECT i.party_ledger_id, 'New Ref', b.reference, b.amount,
                    COALESCE(b.credit_days, CAST(julianday(b.due_date) - julianday(v.date) AS INTEGER))
             FROM invoice_bill_splits b JOIN invoices i ON i.id = b.invoice_id JOIN vouchers v ON v.id = i.voucher_id
             WHERE i.voucher_id = ?1 ORDER BY b.id")?;
        add("SELECT i.party_ledger_id, 'New Ref', COALESCE(i.bill_reference, v.reference),
                    (SELECT ABS(SUM(p.amount)) FROM postings p WHERE p.voucher_id = v.id AND p.ledger_id = i.party_ledger_id),
                    COALESCE(i.credit_days, CAST(julianday(i.due_date) - julianday(v.date) AS INTEGER))
             FROM invoices i JOIN vouchers v ON v.id = i.voucher_id WHERE i.voucher_id = ?1
             AND NOT EXISTS(SELECT 1 FROM invoice_bill_splits b WHERE b.invoice_id = i.id)")?;
        const NAMED: &str = "COALESCE(b.reference, i.bill_reference, v.reference)";
        add(&format!("SELECT i.party_ledger_id, 'Agst Ref', {NAMED}, COALESCE(x.amount, s.amount), NULL
             FROM invoice_settlements s JOIN invoices i ON i.id = s.invoice_id JOIN vouchers v ON v.id = i.voucher_id
             LEFT JOIN bill_split_settlements x ON x.settlement_id = s.id
             LEFT JOIN invoice_bill_splits b ON b.id = x.split_id WHERE s.voucher_id = ?1 ORDER BY s.id"))?;
        add(&format!("SELECT i.party_ledger_id, 'Agst Ref', {NAMED}, a.amount, NULL
             FROM bill_note_allocations a JOIN invoices i ON i.id = a.invoice_id JOIN vouchers v ON v.id = i.voucher_id
             LEFT JOIN invoice_bill_splits b ON b.id = a.split_id WHERE a.voucher_id = ?1 ORDER BY a.id"))?;
        add("SELECT party_ledger_id, 'New Ref', reference, amount, credit_days FROM bill_note_credits WHERE voucher_id = ?1 ORDER BY id")?;
        // A credit note reduces its invoice, and what was paid already is left as a credit.
        add(&format!("SELECT i.party_ledger_id, 'Agst Ref', {NAMED}, COALESCE(x.amount, n.amount - COALESCE(r.amount, 0)), NULL
             FROM invoice_credit_notes n JOIN invoices i ON i.id = n.invoice_id JOIN vouchers v ON v.id = i.voucher_id
             LEFT JOIN invoice_refund_credits r ON r.note_id = n.id LEFT JOIN bill_split_note_credits x ON x.note_id = n.id
             LEFT JOIN invoice_bill_splits b ON b.id = x.split_id WHERE n.voucher_id = ?1 ORDER BY b.id"))?;
        add("SELECT i.party_ledger_id, 'Agst Ref', COALESCE(i.bill_reference, v.reference), a.amount, NULL
             FROM invoice_credit_notes n JOIN invoice_credit_allocations a ON a.note_id = n.id AND a.released_on IS NULL
             JOIN invoices i ON i.id = a.invoice_id JOIN vouchers v ON v.id = i.voucher_id WHERE n.voucher_id = ?1 ORDER BY a.id")?;
        add("SELECT i.party_ledger_id, 'New Ref', n.reference, r.amount - COALESCE((
                    SELECT SUM(a.amount) FROM invoice_credit_allocations a WHERE a.note_id = c.id AND a.released_on IS NULL), 0), NULL
             FROM invoice_credit_notes c JOIN invoice_refund_credits r ON r.note_id = c.id
             JOIN invoices i ON i.id = c.invoice_id JOIN vouchers n ON n.id = c.voucher_id WHERE c.voucher_id = ?1")?;
        // Money in advance, and the bills it has been set against since.
        add("SELECT w.party_ledger_id, 'Agst Ref', COALESCE(i.bill_reference, v.reference), l.amount, NULL
             FROM advance_vouchers w JOIN party_advances a ON a.voucher_id = w.voucher_id
             JOIN advance_allocations l ON l.advance_id = a.id AND l.released_on IS NULL
             JOIN invoices i ON i.id = l.invoice_id JOIN vouchers v ON v.id = i.voucher_id WHERE w.voucher_id = ?1 ORDER BY l.id")?;
        add("SELECT w.party_ledger_id, COALESCE(a.source_bill_type, 'Advance'), COALESCE(NULLIF(a.source_bill_reference, ''), v.reference),
                    a.amount - COALESCE((SELECT SUM(l.amount) FROM advance_allocations l WHERE l.advance_id = a.id AND l.released_on IS NULL), 0), NULL
             FROM advance_vouchers w JOIN party_advances a ON a.voucher_id = w.voucher_id JOIN vouchers v ON v.id = w.voucher_id
             WHERE w.voucher_id = ?1 ORDER BY a.id")?;
        found.retain(|(_, bill)| bill.amount > 0);
        Ok(found)
    }

    fn entry(
        &self,
        list: &str,
        voucher: i64,
        entry: &Entry,
        bills: &[(i64, Bill)],
    ) -> Result<String> {
        let mut out = format!("<{list}>");
        let ledger = self.ledgers.get(&entry.ledger);
        tag(&mut out, "LEDGERNAME", self.ledger(entry.ledger));
        tag(&mut out, "ISDEEMEDPOSITIVE", yes(entry.amount > 0));
        tag(&mut out, "ISPARTYLEDGER", yes(entry.party));
        tag(&mut out, "AMOUNT", &money(entry.amount));
        let mut left = entry.amount.abs();
        for (_, bill) in bills
            .iter()
            .filter(|(id, _)| *id == entry.ledger && ledger.is_some_and(|ledger| ledger.billed))
        {
            let part = bill.amount.min(left);
            if part == 0 {
                continue;
            }
            left -= part;
            out.push_str("<BILLALLOCATIONS.LIST>");
            tag(&mut out, "NAME", &bill.name);
            tag(&mut out, "BILLTYPE", bill.kind);
            if let Some(days) = bill.credit_days.filter(|days| *days > 0) {
                tag(&mut out, "BILLCREDITPERIOD", &format!("{days} Days"));
            }
            tag(&mut out, "AMOUNT", &money(part * entry.amount.signum()));
            out.push_str("</BILLALLOCATIONS.LIST>");
        }
        // Tally wants the bills to add up to the entry.
        if left > 0 && left < entry.amount.abs() {
            out.push_str("<BILLALLOCATIONS.LIST><BILLTYPE>On Account</BILLTYPE>");
            tag(&mut out, "AMOUNT", &money(left * entry.amount.signum()));
            out.push_str("</BILLALLOCATIONS.LIST>");
        }
        self.costs(&mut out, &entry.costs, entry.amount < 0);
        for fields in rows(
            self.conn,
            "SELECT transaction_type, instrument_number, COALESCE(instrument_date, ''), COALESCE(bank_date, ''),
                    payee, bank_name, branch, account_number, ifsc, amount
             FROM bank_instruments WHERE voucher_id = ?1 AND ledger_id = ?2 ORDER BY id",
            params![voucher, entry.ledger],
            |r| {
                let mut fields = Vec::new();
                for index in 0..9 {
                    fields.push(r.get::<_, String>(index)?);
                }
                Ok((fields, r.get::<_, i64>(9)?))
            },
        )? {
            let (fields, amount) = fields;
            let cleared = entry.cleared.clone().unwrap_or_else(|| fields[3].clone());
            out.push_str("<BANKALLOCATIONS.LIST>");
            tag(&mut out, "INSTRUMENTDATE", &day(&fields[2]));
            tag(&mut out, "BANKERSDATE", &day(&cleared));
            for (name, value) in [
                ("TRANSACTIONTYPE", &fields[0]),
                ("INSTRUMENTNUMBER", &fields[1]),
                ("PAYMENTFAVOURING", &fields[4]),
                ("BANKNAME", &fields[5]),
                ("BANKBRANCHNAME", &fields[6]),
                ("ACCOUNTNUMBER", &fields[7]),
                ("IFSCODE", &fields[8]),
            ] {
                tag(&mut out, name, value);
            }
            tag(&mut out, "AMOUNT", &money(i128::from(amount.abs()) * entry.amount.signum()));
            out.push_str("</BANKALLOCATIONS.LIST>");
        }
        let _ = write!(out, "</{list}>");
        Ok(out)
    }

    fn remote(&self, kind: &str, id: i64) -> String {
        format!("balance-{}-{kind}-{id}", self.identity)
    }

    #[allow(clippy::too_many_arguments)]
    fn voucher(
        &self,
        kind: &'static str,
        id: i64,
        voucher_type: &str,
        date: &str,
        number: &str,
        invoice: bool,
        inside: &str,
    ) -> Record {
        let view = if invoice {
            "Invoice Voucher View"
        } else {
            "Accounting Voucher View"
        };
        let mut xml = format!(
            "<VOUCHER REMOTEID=\"{}\" VCHTYPE=\"{}\" ACTION=\"Create\" OBJVIEW=\"{view}\">",
            self.remote(kind, id),
            escape(voucher_type)
        );
        tag(&mut xml, "DATE", &day(date));
        tag(&mut xml, "EFFECTIVEDATE", &day(date));
        tag(&mut xml, "VOUCHERTYPENAME", voucher_type);
        tag(&mut xml, "VOUCHERNUMBER", number);
        tag(&mut xml, "PERSISTEDVIEW", view);
        tag(&mut xml, "ISINVOICE", yes(invoice));
        xml.push_str(inside);
        xml.push_str("</VOUCHER>");
        Record {
            kind,
            id,
            name: format!("{voucher_type} {number}").trim().to_owned(),
            date: date.to_owned(),
            xml,
        }
    }

    fn accounts(&self, from: &str, to: &str, skip: &HashSet<i64>) -> Result<Vec<Record>> {
        let heads: Vec<[String; 12]> = rows(
            self.conn,
            "SELECT v.id, v.date, v.kind, v.reference, v.narration, COALESCE(t.name, ''),
                    COALESCE(d.party_gstin, ''), COALESCE(d.place_of_supply, ''), COALESCE(d.reverse_charge, 0),
                    COALESCE(i.external_reference, ''), COALESCE(i.external_reference_date, ''), COALESCE(d.party_registration, '')
             FROM vouchers v LEFT JOIN voucher_details d ON d.voucher_id = v.id
             LEFT JOIN voucher_types t ON t.id = d.voucher_type_id LEFT JOIN invoices i ON i.voucher_id = v.id
             WHERE v.company_id = ?1 AND v.date BETWEEN ?2 AND ?3 ORDER BY v.date, v.id",
            params![self.company, from, to],
            |r| {
                let mut head: [String; 12] = Default::default();
                for (index, field) in head.iter_mut().enumerate() {
                    *field = match index {
                        0 | 8 => r.get::<_, i64>(index)?.to_string(),
                        _ => r.get(index)?,
                    };
                }
                Ok(head)
            },
        )?;
        let mut out = Vec::new();
        for head in heads {
            let id: i64 = head[0].parse().unwrap_or_default();
            if skip.contains(&id) {
                continue;
            }
            let voucher_type = match (head[5].as_str(), head[2].as_str()) {
                ("", "Transfer") => "Contra",
                ("", "Credit note") => "Credit Note",
                ("", "Debit note") => "Debit Note",
                ("", kind) => kind,
                (name, _) => name,
            };
            let mut entries: Vec<Entry> = Vec::new();
            for (posting, ledger, amount, party, cleared) in rows(
                self.conn,
                "SELECT p.id, p.ledger_id, p.amount, p.is_party, c.cleared_on FROM postings p
                 LEFT JOIN bank_clearances c ON c.posting_id = p.id WHERE p.voucher_id = ?1 ORDER BY p.is_party DESC, p.id",
                [id],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, bool>(3)?,
                        r.get::<_, Option<String>>(4)?,
                    ))
                },
            )? {
                entries.push(Entry {
                    ledger,
                    amount: amount.into(),
                    party,
                    costs: rows(
                        self.conn,
                        "SELECT centre_id, amount FROM cost_allocations WHERE posting_id = ?1 ORDER BY centre_id",
                        [posting],
                        |r| Ok((r.get(0)?, r.get::<_, i64>(1)?.into())),
                    )?,
                    cleared,
                });
            }
            let mut lines = self.invoice_stock(id)?;
            if lines.is_empty() {
                lines = self.linked_stock(id, &entries)?;
            }
            let mut pools = Vec::new();
            for line in &lines {
                let Some((ledger, amount)) = line.account else {
                    continue;
                };
                let mut left = amount;
                for entry in entries
                    .iter_mut()
                    .filter(|e| e.ledger == ledger && e.amount.signum() == amount.signum())
                {
                    if !entry.costs.is_empty() {
                        pools.push((ledger, std::mem::take(&mut entry.costs)));
                    }
                    let part = if left < 0 {
                        left.max(entry.amount)
                    } else {
                        left.min(entry.amount)
                    };
                    entry.amount -= part;
                    left -= part;
                }
                if left != 0 {
                    // The rest of the ledger stands on its own line.
                    entries.push(Entry {
                        ledger,
                        amount: -left,
                        party: false,
                        costs: Vec::new(),
                        cleared: None,
                    });
                }
            }
            entries.retain(|entry| entry.amount != 0);
            let invoice = matches!(head[2].as_str(), "Sales" | "Purchase")
                || !lines.is_empty() && head[2] != "Journal";
            for entry in &mut entries {
                let ledger = self.ledgers.get(&entry.ledger);
                entry.party |= ledger.is_some_and(|ledger| ledger.billed);
            }
            let party = entries
                .iter()
                .find(|e| e.party)
                .map(|e| self.ledger(e.ledger).to_owned());
            let mut inside = String::new();
            for (name, value) in [
                ("NARRATION", head[4].as_str()),
                ("REFERENCE", &head[9]),
                ("REFERENCEDATE", &day(&head[10])),
                ("PARTYNAME", party.as_deref().unwrap_or_default()),
                ("PARTYLEDGERNAME", party.as_deref().unwrap_or_default()),
                ("PARTYGSTIN", &head[6]),
                ("GSTREGISTRATIONTYPE", &head[11]),
                ("PLACEOFSUPPLY", &head[7]),
            ] {
                tag(&mut inside, name, value);
            }
            if head[8] != "0" {
                tag(&mut inside, "ISREVERSECHARGEAPPLICABLE", "Yes");
            }
            let bills = self.bills(id)?;
            for entry in &entries {
                let list = if invoice {
                    "LEDGERENTRIES.LIST"
                } else {
                    "ALLLEDGERENTRIES.LIST"
                };
                inside.push_str(&self.entry(list, id, entry, &bills)?);
            }
            for line in &lines {
                inside.push_str(&self.stock_line("ALLINVENTORYENTRIES.LIST", line, &mut pools));
            }
            out.push(self.voucher(
                "voucher",
                id,
                voucher_type,
                &head[1],
                &head[3],
                invoice,
                &inside,
            ));
        }
        Ok(out)
    }

    /// Goods of a voucher that is no invoice here, as some from Tally are.
    fn linked_stock(&self, voucher: i64, entries: &[Entry]) -> Result<Vec<Line>> {
        let mut lines: Vec<Line> = rows(
            self.conn,
            "SELECT a.item_id, a.location_id, a.batch_id, a.quantity, COALESCE(x.amount, 0)
             FROM migration_stock_links k JOIN stock_journal_entries e ON e.journal_id = k.journal_id
             JOIN stock_journal_allocations x ON x.entry_id = e.id JOIN stock_adjustments a ON a.id = x.adjustment_id
             WHERE k.voucher_id = ?1 ORDER BY x.id",
            [voucher],
            moved,
        )?
        .into_iter()
        .map(|(item, location, batch, quantity, amount)| Line {
            item,
            inward: quantity > 0,
            rate: String::new(),
            discount: String::new(),
            parts: vec![Part {
                location,
                batch,
                actual: quantity.abs(),
                billed: quantity.abs(),
                amount,
                ..Default::default()
            }],
            account: None,
        })
        .collect();
        // One item sold or bought through one ledger is worth what the ledger says.
        let mut trade = entries
            .iter()
            .filter(|entry| self.trades.contains(&entry.ledger));
        if let ([line], Some(entry), None) = (lines.as_mut_slice(), trade.next(), trade.next()) {
            if line.inward == (entry.amount > 0) {
                line.parts[0].amount = entry.amount.abs();
                line.rate = per_unit(entry.amount.abs(), line.parts[0].billed);
                line.account = Some((entry.ledger, entry.amount));
            }
        }
        Ok(lines)
    }

    /// Goods on an invoice, or coming back on a credit or debit note.
    fn invoice_stock(&self, voucher: i64) -> Result<Vec<Line>> {
        let mut lines = Vec::new();
        for (line, item, quantity, billed, price, amount, ledger, sale, kind, discount, basis) in rows(
            self.conn,
            "SELECT l.id, l.item_id, l.quantity, COALESCE(l.billed_quantity, l.quantity), l.unit_price, l.amount,
                    COALESCE(l.trade_ledger_id, i.trade_ledger_id), i.kind = 'Sale', l.discount_kind, l.discount_value,
                    l.rate_basis_quantity
             FROM invoice_lines l JOIN invoices i ON i.id = l.invoice_id WHERE i.voucher_id = ?1 ORDER BY l.id",
            [voucher],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    i128::from(r.get::<_, i64>(2)?),
                    i128::from(r.get::<_, i64>(3)?),
                    r.get::<_, i64>(4)?,
                    i128::from(r.get::<_, i64>(5)?),
                    r.get::<_, i64>(6)?,
                    r.get::<_, bool>(7)?,
                    r.get::<_, String>(8)?,
                    r.get::<_, String>(9)?,
                    r.get::<_, Option<i64>>(10)?,
                ))
            },
        )? {
            let mut parts: Vec<Part> = rows(
                self.conn,
                "SELECT a.location_id, a.batch_id, a.quantity, COALESCE(a.billed_quantity, a.quantity),
                        COALESCE((SELECT n.reference FROM active_invoice_stock_links k JOIN stock_note_lines s ON s.id = k.note_line_id
                                  JOIN stock_notes n ON n.id = s.note_id WHERE k.invoice_allocation_id = a.id LIMIT 1),
                                 (SELECT n.reference FROM stock_note_invoice_lines k JOIN stock_note_lines s ON s.id = k.note_line_id
                                  JOIN stock_notes n ON n.id = s.note_id WHERE k.invoice_line_id = a.line_id LIMIT 1), '')
                 FROM invoice_line_allocations a WHERE a.line_id = ?1 ORDER BY a.id",
                [line],
                |r| {
                    Ok(Part {
                        location: r.get(0)?,
                        batch: r.get(1)?,
                        actual: r.get::<_, i64>(2)?.into(),
                        billed: r.get::<_, i64>(3)?.into(),
                        tracking: r.get(4)?,
                        ..Default::default()
                    })
                },
            )?;
            if parts.is_empty() {
                parts.push(Part {
                    actual: quantity,
                    billed,
                    ..Default::default()
                });
            }
            share(&mut parts, amount);
            let simple = basis.is_none() && kind != "Fixed" && billed != 0;
            lines.push(Line {
                item,
                inward: !sale,
                rate: if simple {
                    format!("{}.{:02}", price / 100, price % 100)
                } else {
                    per_unit(amount, billed)
                },
                discount: if simple && kind == "Percent" {
                    discount
                } else {
                    String::new()
                },
                parts,
                account: Some((ledger, if sale { -amount } else { amount })),
            });
        }
        for (item, location, batch, quantity, amount, ledger, sale) in rows(
            self.conn,
            "SELECT h.item_id, h.location_id, h.batch_id, h.quantity, h.net_amount,
                    COALESCE(l.trade_ledger_id, i.trade_ledger_id), h.kind = 'Sale'
             FROM invoice_stock_return_history h JOIN invoice_lines l ON l.id = h.line_id
             JOIN invoices i ON i.id = l.invoice_id WHERE h.voucher_id = ?1 ORDER BY h.id",
            [voucher],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, Option<i64>>(1)?,
                    r.get::<_, Option<i64>>(2)?,
                    i128::from(r.get::<_, i64>(3)?),
                    i128::from(r.get::<_, i64>(4)?),
                    r.get::<_, i64>(5)?,
                    r.get::<_, bool>(6)?,
                ))
            },
        )? {
            lines.push(Line {
                item,
                inward: sale,
                rate: per_unit(amount, quantity),
                discount: String::new(),
                parts: vec![Part {
                    location,
                    batch,
                    actual: quantity,
                    billed: quantity,
                    amount,
                    ..Default::default()
                }],
                account: Some((ledger, if sale { amount } else { -amount })),
            });
        }
        Ok(lines)
    }

    /// Delivery and receipt notes, goods sent back on them, and open orders.
    fn notes_and_orders(&self, from: &str, to: &str) -> Result<Vec<Record>> {
        let mut out = Vec::new();
        for (kind, sql, lines) in [
            (
                "stocknote",
                "SELECT n.id, CASE n.kind WHEN 'Sale' THEN 'Delivery Note' ELSE 'Receipt Note' END, n.date, n.reference,
                        n.narration, n.party_ledger_id FROM stock_notes n
                 WHERE n.company_id = ?1 AND n.date BETWEEN ?2 AND ?3 AND n.reversed_on IS NULL ORDER BY n.date, n.id",
                "SELECT l.item_id, l.location_id, l.batch_id, l.quantity, COALESCE(l.unit_price, 0), n.reference,
                        COALESCE((SELECT o.reference FROM orders o WHERE o.id = n.order_id), ''), ''
                 FROM stock_note_lines l JOIN stock_notes n ON n.id = l.note_id WHERE l.note_id = ?1 ORDER BY l.id",
            ),
            (
                "stockreturn",
                "SELECT r.id, CASE n.kind WHEN 'Sale' THEN 'Rejections In' ELSE 'Rejections Out' END, r.date, r.reference,
                        r.reason, n.party_ledger_id FROM stock_returns r JOIN stock_notes n ON n.id = r.note_id
                 WHERE r.company_id = ?1 AND r.date BETWEEN ?2 AND ?3 AND r.reversed_on IS NULL ORDER BY r.date, r.id",
                "SELECT l.item_id, l.location_id, l.batch_id, x.quantity, COALESCE(l.unit_price, 0), n.reference, '', ''
                 FROM stock_return_lines x JOIN stock_note_lines l ON l.id = x.note_line_id JOIN stock_notes n ON n.id = l.note_id
                 WHERE x.return_id = ?1 ORDER BY x.id",
            ),
            (
                "order",
                "SELECT o.id, CASE o.kind WHEN 'Sale' THEN 'Sales Order' ELSE 'Purchase Order' END, o.date, o.reference,
                        o.notes, o.party_ledger_id FROM orders o
                 WHERE o.company_id = ?1 AND o.date BETWEEN ?2 AND ?3 AND o.closed_at IS NULL ORDER BY o.date, o.id",
                "SELECT l.item_id, NULL, NULL, l.quantity, l.unit_price, '', o.reference, COALESCE(o.expected_on, o.date)
                 FROM order_lines l JOIN orders o ON o.id = l.order_id WHERE l.order_id = ?1 ORDER BY l.id",
            ),
        ] {
            let come = self.from_tally(kind)?;
            for (id, voucher_type, date, number, narration, party) in
                rows(self.conn, sql, params![self.company, from, to], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, i64>(5)?,
                    ))
                })?
            {
                if come.contains(&id) {
                    continue;
                }
                let inward = matches!(
                    voucher_type.as_str(),
                    "Receipt Note" | "Rejections In" | "Purchase Order"
                );
                let mut inside = String::new();
                tag(&mut inside, "NARRATION", &narration);
                tag(&mut inside, "PARTYNAME", self.ledger(party));
                tag(&mut inside, "PARTYLEDGERNAME", self.ledger(party));
                if kind == "order" {
                    tag(&mut inside, "REFERENCE", &number);
                }
                let mut total = 0;
                let mut stock = String::new();
                for line in rows(self.conn, lines, [id], |r| {
                    let quantity: i128 = r.get::<_, i64>(3)?.into();
                    let price: i128 = r.get::<_, i64>(4)?.into();
                    let amount = (quantity * price + 500) / 1000;
                    Ok(Line {
                        item: r.get(0)?,
                        inward,
                        rate: if price == 0 {
                            String::new()
                        } else {
                            format!("{}.{:02}", price / 100, price % 100)
                        },
                        discount: String::new(),
                        parts: vec![Part {
                            location: r.get(1)?,
                            batch: r.get(2)?,
                            actual: quantity,
                            billed: quantity,
                            amount,
                            tracking: r.get(5)?,
                            order: r.get(6)?,
                            due: r.get(7)?,
                        }],
                        account: None,
                    })
                })? {
                    total += line.parts[0].amount;
                    stock.push_str(&self.stock_line(
                        "ALLINVENTORYENTRIES.LIST",
                        &line,
                        &mut Vec::new(),
                    ));
                }
                if total != 0 {
                    let entry = Entry {
                        ledger: party,
                        amount: if inward { -total } else { total },
                        party: true,
                        costs: Vec::new(),
                        cleared: None,
                    };
                    inside.push_str(&self.entry("LEDGERENTRIES.LIST", 0, &entry, &[])?);
                }
                inside.push_str(&stock);
                out.push(self.voucher(kind, id, &voucher_type, &date, &number, true, &inside));
            }
        }
        Ok(out)
    }

    /// Stock journals, moves between godowns and adjustments.
    fn stock_moves(&self, from: &str, to: &str) -> Result<Vec<Record>> {
        let mut out = Vec::new();
        let come = self.from_tally("stockjournal")?;
        let types: HashSet<String> = self
            .list(
                "SELECT lower(name) FROM voucher_types WHERE company_id = ?1",
                |r| r.get(0),
            )?
            .into_iter()
            .collect();
        for (id, voucher_type, date, number, narration) in rows(
            self.conn,
            "SELECT id, voucher_type, date, reference, narration FROM stock_journals
             WHERE company_id = ?1 AND date BETWEEN ?2 AND ?3
             AND id NOT IN (SELECT journal_id FROM migration_stock_links) ORDER BY date, id",
            params![self.company, from, to],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                ))
            },
        )? {
            if come.contains(&id) {
                continue;
            }
            let lines = rows(
                self.conn,
                "SELECT e.item_id, a.location_id, a.batch_id, a.quantity, COALESCE(x.amount, 0)
                 FROM stock_journal_entries e JOIN stock_journal_allocations x ON x.entry_id = e.id
                 JOIN stock_adjustments a ON a.id = x.adjustment_id WHERE e.journal_id = ?1 ORDER BY e.id, x.id",
                [id],
                moved,
            )?;
            let voucher_type = if types.contains(&voucher_type.to_lowercase()) {
                voucher_type
            } else {
                "Stock Journal".into()
            };
            let inside = self.moves(&narration, &lines);
            out.push(self.voucher(
                "stockjournal",
                id,
                &voucher_type,
                &date,
                &number,
                false,
                &inside,
            ));
        }
        for (id, date, reason, line) in rows(
            self.conn,
            "SELECT a.item_id, a.location_id, a.batch_id, a.quantity,
                    COALESCE((SELECT c.amount FROM stock_receipt_costs c WHERE c.adjustment_id = a.id ORDER BY c.id DESC LIMIT 1), 0),
                    a.id, a.date, a.reason
             FROM stock_adjustments a WHERE a.company_id = ?1 AND a.date BETWEEN ?2 AND ?3 AND a.reason NOT LIKE 'Opening stock%'
             AND NOT EXISTS(SELECT 1 FROM stock_journal_allocations j WHERE j.adjustment_id = a.id)
             AND NOT EXISTS(SELECT 1 FROM stock_note_lines n WHERE a.id IN (n.adjustment_id, n.reversal_adjustment_id))
             AND NOT EXISTS(SELECT 1 FROM stock_return_lines n WHERE a.id IN (n.adjustment_id, n.reversal_adjustment_id))
             AND NOT EXISTS(SELECT 1 FROM invoice_return_lines n WHERE n.adjustment_id = a.id)
             ORDER BY a.date, a.id",
            params![self.company, from, to],
            |r| Ok((r.get::<_, i64>(5)?, r.get::<_, String>(6)?, r.get::<_, String>(7)?, moved(r)?)),
        )? {
            let inside = self.moves(&reason, &[line]);
            out.push(self.voucher("stockchange", id, "Stock Journal", &date, "", false, &inside));
        }
        for (id, date, reason, item, batch, quantity, leaves, arrives) in rows(
            self.conn,
            "SELECT id, date, reason, item_id, batch_id, quantity, from_location_id, to_location_id FROM stock_transfers
             WHERE company_id = ?1 AND date BETWEEN ?2 AND ?3 ORDER BY date, id",
            params![self.company, from, to],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, Option<i64>>(4)?,
                    i128::from(r.get::<_, i64>(5)?),
                    r.get::<_, Option<i64>>(6)?,
                    r.get::<_, Option<i64>>(7)?,
                ))
            },
        )? {
            let part = |location, quantity| (item, location, batch, quantity, 0);
            let inside = self.moves(&reason, &[part(leaves, -quantity), part(arrives, quantity)]);
            out.push(self.voucher("stocktransfer", id, "Stock Journal", &date, "", false, &inside));
        }
        Ok(out)
    }

    fn moves(&self, narration: &str, lines: &[Moved]) -> String {
        let mut inside = String::new();
        tag(&mut inside, "NARRATION", narration);
        for &(item, location, batch, quantity, amount) in lines {
            let list = if quantity > 0 {
                "INVENTORYENTRIESIN.LIST"
            } else {
                "INVENTORYENTRIESOUT.LIST"
            };
            let line = Line {
                item,
                inward: quantity > 0,
                rate: if amount == 0 {
                    String::new()
                } else {
                    per_unit(amount, quantity.abs())
                },
                discount: String::new(),
                parts: vec![Part {
                    location,
                    batch,
                    actual: quantity.abs(),
                    billed: quantity.abs(),
                    amount,
                    ..Default::default()
                }],
                account: None,
            };
            inside.push_str(&self.stock_line(list, &line, &mut Vec::new()));
        }
        inside
    }
}

impl Export<'_> {
    fn master(&self, kind: &'static str, id: i64, name: &str, alias: &str, inside: &str) -> Record {
        Record {
            kind,
            id,
            name: name.to_owned(),
            date: String::new(),
            xml: named(&kind.to_uppercase(), name, alias, inside),
        }
    }

    /// Everything but ledgers and stock items.
    fn lists(&self) -> Result<Vec<Record>> {
        let mut out = Vec::new();
        let groups = self.list(
            "SELECT g.id, g.name, g.category, COALESCE(p.name, ''), p.parent_id IS NULL FROM account_groups g
             LEFT JOIN account_groups p ON p.id = g.parent_id WHERE g.company_id = ?1 ORDER BY g.id",
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, bool>(4)?,
                ))
            },
        )?;
        for (id, name, category, parent, below_top) in groups {
            if parent.is_empty() || in_tally(&name) {
                continue;
            }
            let mut inside = String::new();
            if below_top && !in_tally(&parent) {
                // Tally has no group for all assets or all income.
                tag(
                    &mut inside,
                    "ISREVENUE",
                    yes(category == "Income" || category == "Expense"),
                );
                tag(
                    &mut inside,
                    "ISDEEMEDPOSITIVE",
                    yes(category == "Asset" || category == "Expense"),
                );
            } else {
                tag(&mut inside, "PARENT", &parent);
            }
            out.push(self.master("Group", id, &name, "", &inside));
        }
        let tree = |table: &str| {
            format!("SELECT x.id, x.name, COALESCE(p.name, '') FROM {table} x LEFT JOIN {table} p ON p.id = x.parent_id WHERE x.company_id = ?1 ORDER BY x.id")
        };
        let three = |r: &Row<'_>| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        };
        let mut categories = HashSet::new();
        for (category, _) in self.centres.values().map(|(_, category)| (category, ())) {
            if category != PRIMARY_CATEGORY && categories.insert(category.clone()) {
                let inside = "<ALLOCATEREVENUE>Yes</ALLOCATEREVENUE>";
                out.push(self.master("CostCategory", 0, category, "", inside));
            }
        }
        for (id, name, parent) in self.list(&tree("cost_centres"), three)? {
            let mut inside = String::new();
            tag(&mut inside, "PARENT", &parent);
            let category = self
                .centres
                .get(&id)
                .map_or(PRIMARY_CATEGORY, |(_, category)| category);
            tag(&mut inside, "CATEGORY", category);
            out.push(self.master("CostCentre", id, &name, "", &inside));
        }
        for (id, name, parent) in self.list(&tree("stock_locations"), three)? {
            let known = self.locations.get(&id).unwrap_or(&name);
            if !known.eq_ignore_ascii_case("Main Location") {
                let mut inside = String::new();
                tag(&mut inside, "PARENT", &parent);
                out.push(self.master("Godown", id, known, "", &inside));
            }
        }
        for (id, name, parent) in self.list(&tree("stock_groups"), three)? {
            let mut inside = String::new();
            tag(&mut inside, "PARENT", &parent);
            inside.push_str(&self.rates("StockGroup", id)?);
            out.push(self.master("StockGroup", id, &name, "", &inside));
        }
        for (id, name, formal, places, first, tail, factor) in self.list(
            "SELECT u.id, u.symbol, u.formal_name, u.decimal_places, COALESCE(a.symbol, ''), COALESCE(b.symbol, ''), COALESCE(c.factor, '')
             FROM stock_units u LEFT JOIN stock_unit_compounds c ON c.unit_id = u.id
             LEFT JOIN stock_units a ON a.id = c.primary_unit_id LEFT JOIN stock_units b ON b.id = c.tail_unit_id
             WHERE u.company_id = ?1 ORDER BY c.unit_id IS NOT NULL, u.id",
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?,
                ))
            },
        )? {
            let mut inside = String::new();
            tag(&mut inside, "ISSIMPLEUNIT", yes(first.is_empty()));
            if first.is_empty() {
                tag(&mut inside, "ORIGINALNAME", &formal);
                tag(&mut inside, "DECIMALPLACES", &places.to_string());
            } else {
                tag(&mut inside, "BASEUNITS", &first);
                tag(&mut inside, "ADDITIONALUNITS", &tail);
                tag(&mut inside, "CONVERSION", &factor);
            }
            // Units have no list of names.
            let xml = format!(
                "<UNIT NAME=\"{0}\" ACTION=\"Create\"><NAME>{0}</NAME>{inside}</UNIT>",
                escape(&name)
            );
            out.push(Record {
                kind: "Unit",
                id,
                name,
                date: String::new(),
                xml,
            });
        }
        for (id, name, base) in self.list(
            "SELECT id, name, base_kind FROM voucher_types WHERE company_id = ?1 ORDER BY id",
            three,
        )? {
            let parent = match base.as_str() {
                "Transfer" => "Contra",
                "Credit note" => "Credit Note",
                "Debit note" => "Debit Note",
                other => other,
            };
            if !name.eq_ignore_ascii_case(parent) && !parent.is_empty() && parent != "Other" {
                let mut inside = String::new();
                tag(&mut inside, "PARENT", parent);
                out.push(self.master("VoucherType", id, &name, "", &inside));
            }
        }
        Ok(out)
    }

    fn ledger_masters(&self, opening: &HashSet<i64>) -> Result<Vec<Record>> {
        let control = crate::opening::control_id(self.conn, self.company)?;
        let mut openings: HashMap<i64, i128> = HashMap::new();
        for id in opening {
            for (ledger, amount) in rows(
                self.conn,
                "SELECT ledger_id, amount FROM postings WHERE voucher_id = ?1",
                [id],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
            )? {
                *openings.entry(ledger).or_default() += i128::from(amount);
            }
        }
        let mut bills: HashMap<i64, String> = HashMap::new();
        for (ledger, name, date, amount, days, advance) in self.list(
            "SELECT i.party_ledger_id, COALESCE(i.bill_reference, v.reference), o.original_date, o.amount * CASE i.kind WHEN 'Sale' THEN 1 ELSE -1 END,
                    COALESCE(i.credit_days, CAST(julianday(i.due_date) - julianday(o.original_date) AS INTEGER), 0), 0
             FROM opening_bills o JOIN invoices i ON i.id = o.invoice_id JOIN vouchers v ON v.id = i.voucher_id WHERE i.company_id = ?1
             UNION ALL
             SELECT w.party_ledger_id, COALESCE(NULLIF(a.source_bill_reference, ''), v.reference), w.opening_original_date,
                    a.amount * SIGN(p.amount), 0, 1
             FROM advance_vouchers w JOIN party_advances a ON a.voucher_id = w.voucher_id JOIN vouchers v ON v.id = w.voucher_id
             JOIN postings p ON p.voucher_id = v.id AND p.ledger_id = w.party_ledger_id
             WHERE w.company_id = ?1 AND w.opening_original_date IS NOT NULL",
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, bool>(5)?,
                ))
            },
        )? {
            let out = bills.entry(ledger).or_default();
            out.push_str("<BILLALLOCATIONS.LIST>");
            tag(out, "NAME", &name);
            tag(out, "BILLDATE", &day(&date));
            if days > 0 {
                tag(out, "BILLCREDITPERIOD", &format!("{days} Days"));
            }
            tag(out, "ISADVANCE", yes(advance));
            tag(out, "OPENINGBALANCE", &money(amount.into()));
            out.push_str("</BILLALLOCATIONS.LIST>");
        }
        let mut out = Vec::new();
        for (id, fields) in self.list(
            "SELECT l.id, g.name, l.category, COALESCE(d.alias, ''), COALESCE(d.pan, ''), COALESCE(d.tax_type, ''),
                    COALESCE(d.duty_head, ''), COALESCE(d.bill_wise, 0) || '', COALESCE(d.cost_centres, 0) || '',
                    COALESCE(d.bank_name, ''), COALESCE(d.branch, ''), COALESCE(d.account_holder, ''),
                    COALESCE(d.account_number, ''), COALESCE(d.ifsc, ''), COALESCE(p.mailing_name, ''),
                    COALESCE(p.address, ''), COALESCE(p.postal_code, ''), COALESCE(p.country, ''), COALESCE(p.region, ''),
                    COALESCE(p.email, ''), COALESCE(p.email_cc, ''), COALESCE(p.phone, ''), COALESCE(p.mobile, ''),
                    COALESCE(p.tax_id, ''), COALESCE(p.tax_registration_type, ''), COALESCE(t.credit_days || '', '')
             FROM ledgers l JOIN account_groups g ON g.id = l.group_id LEFT JOIN ledger_details d ON d.ledger_id = l.id
             LEFT JOIN ledger_profiles p ON p.ledger_id = l.id LEFT JOIN ledger_terms t ON t.ledger_id = l.id
             WHERE l.company_id = ?1 ORDER BY l.id",
            |r| {
                let mut fields = Vec::new();
                for index in 1..26 {
                    fields.push(r.get::<_, String>(index)?);
                }
                Ok((r.get::<_, i64>(0)?, fields))
            },
        )? {
            let name = self.ledger(id);
            if Some(id) == control || name.eq_ignore_ascii_case("Profit & Loss A/c") {
                continue;
            }
            let field = |at: usize| fields[at - 1].as_str();
            let parent = match (in_tally(field(1)), field(1), field(2)) {
                (false, own, category) if own == category => match category {
                    "Asset" => "Current Assets",
                    "Liability" => "Current Liabilities",
                    "Equity" => "Capital Account",
                    "Income" => "Indirect Incomes",
                    _ => "Indirect Expenses",
                },
                (_, own, _) => own,
            };
            let mut inside = String::new();
            tag(&mut inside, "PARENT", parent);
            let billed = self.ledgers.get(&id).is_some_and(|ledger| ledger.billed);
            tag(&mut inside, "ISBILLWISEON", yes(billed));
            tag(&mut inside, "ISCOSTCENTRESON", yes(field(8) == "1"));
            if !field(25).is_empty() {
                tag(&mut inside, "BILLCREDITPERIOD", &format!("{} Days", field(25)));
            }
            for (tag_name, at) in [
                ("INCOMETAXNUMBER", 4),
                ("TAXTYPE", 5),
                ("GSTDUTYHEAD", 6),
                ("BANKINGCONFIGBANK", 9),
                ("BRANCHNAME", 10),
                ("BANKACCHOLDERNAME", 11),
                ("BANKDETAILS", 12),
                ("IFSCODE", 13),
                ("EMAIL", 19),
                ("EMAILCC", 20),
                ("LEDGERPHONE", 21),
                ("LEDGERMOBILE", 22),
                ("PARTYGSTIN", 23),
                ("GSTREGISTRATIONTYPE", 24),
                ("LEDSTATENAME", 18),
                ("COUNTRYOFRESIDENCE", 17),
                ("PINCODE", 16),
            ] {
                tag(&mut inside, tag_name, field(at));
            }
            if (14..=18).any(|at| !field(at).is_empty()) {
                inside.push_str("<LEDMAILINGDETAILS.LIST><ADDRESS.LIST TYPE=\"String\">");
                for line in field(15).lines() {
                    tag(&mut inside, "ADDRESS", line);
                }
                inside.push_str("</ADDRESS.LIST>");
                tag(&mut inside, "APPLICABLEFROM", &self.starts);
                tag(&mut inside, "PINCODE", field(16));
                let mailing = if field(14).is_empty() { name } else { field(14) };
                tag(&mut inside, "MAILINGNAME", mailing);
                tag(&mut inside, "STATE", field(18));
                tag(&mut inside, "COUNTRY", field(17));
                inside.push_str("</LEDMAILINGDETAILS.LIST>");
            }
            if !field(24).is_empty() || !field(23).is_empty() {
                inside.push_str("<LEDGSTREGDETAILS.LIST>");
                tag(&mut inside, "APPLICABLEFROM", &self.starts);
                tag(&mut inside, "GSTREGISTRATIONTYPE", field(24));
                tag(&mut inside, "PLACEOFSUPPLY", field(18));
                tag(&mut inside, "GSTIN", field(23));
                inside.push_str("</LEDGSTREGDETAILS.LIST>");
            }
            inside.push_str(&self.rates("Ledger", id)?);
            if let Some(amount) = openings.get(&id).filter(|amount| **amount != 0) {
                tag(&mut inside, "OPENINGBALANCE", &money(*amount));
            }
            if billed {
                inside.push_str(bills.get(&id).map_or("", String::as_str));
            }
            out.push(self.master("Ledger", id, name, field(3), &inside));
        }
        Ok(out)
    }

    fn item_masters(&self) -> Result<Vec<Record>> {
        let mut openings: HashMap<i64, Vec<Moved>> = HashMap::new();
        for line in self.list(
            "SELECT a.item_id, a.location_id, a.batch_id, a.quantity,
                    COALESCE((SELECT c.amount FROM stock_receipt_costs c WHERE c.adjustment_id = a.id ORDER BY c.id DESC LIMIT 1), 0)
             FROM stock_adjustments a WHERE a.company_id = ?1 AND a.reason LIKE 'Opening stock%' ORDER BY a.id",
            moved,
        )? {
            openings.entry(line.0).or_default().push(line);
        }
        let mut out = Vec::new();
        for (id, group, description, alias, supply, costing) in self.list(
            "SELECT i.id, g.name, i.description, COALESCE(d.alias, ''), COALESCE(d.supply_type, 'Goods'), COALESCE(d.valuation_method, '')
             FROM stock_items i JOIN stock_groups g ON g.id = i.group_id LEFT JOIN stock_item_details d ON d.item_id = i.id
             WHERE i.company_id = ?1 ORDER BY i.id",
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                ))
            },
        )? {
            let Some((name, unit)) = self.items.get(&id) else {
                continue;
            };
            let mut inside = String::new();
            for (tag_name, value) in [
                ("PARENT", group.as_str()),
                ("DESCRIPTION", &description),
                ("BASEUNITS", unit),
                ("GSTTYPEOFSUPPLY", &supply),
                ("VALUATIONMETHOD", &costing),
            ] {
                tag(&mut inside, tag_name, value);
            }
            inside.push_str(&self.rates("StockItem", id)?);
            let list = openings.remove(&id).unwrap_or_default();
            let quantity: i128 = list.iter().map(|line| line.3).sum();
            let value: i128 = list.iter().map(|line| line.4).sum();
            let state = |out: &mut String, quantity: i128, value: i128| {
                tag(out, "OPENINGBALANCE", &self.quantity(id, quantity));
                if value != 0 {
                    tag(out, "OPENINGVALUE", &money(value));
                    tag(out, "OPENINGRATE", &format!("{}/{unit}", per_unit(value, quantity)));
                }
            };
            if quantity != 0 {
                state(&mut inside, quantity, value);
            }
            for (_, location, batch, quantity, value) in list {
                inside.push_str("<BATCHALLOCATIONS.LIST>");
                let place = location.and_then(|id| self.locations.get(&id));
                tag(&mut inside, "GODOWNNAME", place.map_or("Main Location", |name| name));
                let batch = batch.and_then(|id| self.batches.get(&id));
                tag(&mut inside, "BATCHNAME", batch.map_or("Primary Batch", |name| name));
                state(&mut inside, quantity, value);
                inside.push_str("</BATCHALLOCATIONS.LIST>");
            }
            out.push(self.master("StockItem", id, name, &alias, &inside));
        }
        Ok(out)
    }
}

fn in_tally(group: &str) -> bool {
    TALLY_GROUPS
        .iter()
        .any(|known| known.eq_ignore_ascii_case(group))
}

const PRIMARY_CATEGORY: &str = "Primary Cost Category";

type Moved = (i64, Option<i64>, Option<i64>, i128, i128);

fn moved(r: &Row<'_>) -> rusqlite::Result<Moved> {
    Ok((
        r.get(0)?,
        r.get(1)?,
        r.get(2)?,
        r.get::<_, i64>(3)?.into(),
        r.get::<_, i64>(4)?.into(),
    ))
}

fn per_unit(amount: i128, quantity: i128) -> String {
    if quantity == 0 {
        return String::new();
    }
    let rate = (amount * 1000 * 100 + quantity / 2) / quantity;
    let text = format!("{}.{:04}", rate / 10_000, rate % 10_000);
    text.strip_suffix("00").map_or(text.clone(), str::to_owned)
}

/// Spread a line's amount over its godowns by quantity.
fn share(parts: &mut [Part], amount: i128) {
    let total: i128 = parts.iter().map(|part| part.billed).sum();
    let mut left = amount;
    let last = parts.len().saturating_sub(1);
    for (index, part) in parts.iter_mut().enumerate() {
        part.amount = if index == last || total == 0 {
            left
        } else {
            amount * part.billed / total
        };
        left -= part.amount;
    }
}

impl Store {
    /// What tells this company's vouchers from those of any other books.
    fn tally_identity(&self, company: i64) -> Result<String> {
        self.conn.change(
            "INSERT OR IGNORE INTO tally_identities(company_id, identity) SELECT id, lower(hex(randomblob(6))) FROM companies WHERE id = ?1",
            [company],
        )?;
        Ok(self.conn.read_row(
            "SELECT identity FROM tally_identities WHERE company_id = ?1",
            [company],
            |r| r.get(0),
        )?)
    }

    /// Masters and vouchers of a period for Tally. What came from Tally is
    /// left out unless everything is wanted.
    pub fn tally_books(&self, company: i64, from: &str, to: &str, all: bool) -> Result<TallyBooks> {
        crate::reports::Period::new(from, to)?;
        let conn = &self.conn;
        let pairs = |sql: &str| -> Result<HashMap<i64, String>> {
            Ok(rows(conn, sql, [company], |r| Ok((r.get(0)?, r.get(1)?)))?
                .into_iter()
                .collect())
        };
        let triples = |sql: &str| -> Result<HashMap<i64, (String, String)>> {
            Ok(rows(conn, sql, [company], |r| {
                Ok((r.get(0)?, (r.get(1)?, r.get(2)?)))
            })?
            .into_iter()
            .collect())
        };
        let billed: HashSet<i64> = rows(
            conn,
            "WITH RECURSIVE parties(id) AS (
                SELECT id FROM account_groups WHERE company_id = ?1 AND name IN ('Sundry Debtors', 'Sundry Creditors')
                UNION SELECT g.id FROM account_groups g JOIN parties p ON g.parent_id = p.id)
             SELECT id FROM ledgers WHERE company_id = ?1 AND group_id IN (SELECT id FROM parties)
             UNION SELECT ledger_id FROM ledger_details WHERE company_id = ?1 AND bill_wise = 1",
            [company],
            |r| r.get(0),
        )?
        .into_iter()
        .collect();
        let starts: Option<String> = conn
            .read_row(
                "SELECT books_start FROM company_profiles WHERE company_id = ?1 AND books_start != ''",
                [company],
                |r| r.get(0),
            )
            .optional()?;
        let export = Export {
            conn,
            company,
            identity: self.tally_identity(company)?,
            ledgers: pairs("SELECT id, name FROM ledgers WHERE company_id = ?1")?
                .into_iter()
                .map(|(id, name)| {
                    let billed = billed.contains(&id);
                    (id, LedgerName { name, billed })
                })
                .collect(),
            items: triples("SELECT id, name, unit FROM stock_items WHERE company_id = ?1")?,
            // The godown every company has goes by another name in Tally.
            locations: pairs(
                "SELECT id, CASE WHEN name = 'Main' AND NOT EXISTS(SELECT 1 FROM stock_locations o
                    WHERE o.company_id = l.company_id AND o.name = 'Main Location' COLLATE NOCASE)
                 THEN 'Main Location' ELSE name END FROM stock_locations l WHERE company_id = ?1",
            )?,
            trades: rows(
                conn,
                "WITH RECURSIVE trades(id) AS (
                    SELECT id FROM account_groups WHERE company_id = ?1 AND name IN ('Sales Accounts', 'Purchase Accounts')
                    UNION SELECT g.id FROM account_groups g JOIN trades p ON g.parent_id = p.id)
                 SELECT id FROM ledgers WHERE company_id = ?1 AND group_id IN (SELECT id FROM trades)",
                [company],
                |r| r.get(0),
            )?
            .into_iter()
            .collect(),
            batches: pairs("SELECT id, name FROM stock_batches WHERE company_id = ?1")?,
            centres: triples(
                "SELECT id, name, COALESCE(NULLIF(category, ''), 'Primary Cost Category') FROM cost_centres WHERE company_id = ?1",
            )?,
            starts: day(starts.as_deref().unwrap_or(from)),
        };
        let opening: HashSet<i64> = rows(
            conn,
            "SELECT voucher_id FROM opening_balances WHERE company_id = ?1
             UNION SELECT i.voucher_id FROM opening_bills o JOIN invoices i ON i.id = o.invoice_id WHERE i.company_id = ?1
             UNION SELECT voucher_id FROM advance_vouchers WHERE company_id = ?1 AND opening_original_date IS NOT NULL",
            [company],
            |r| r.get(0),
        )?
        .into_iter()
        .collect();
        let mut books = TallyBooks::default();
        books.masters = export.lists()?;
        books.masters.extend(export.ledger_masters(&opening)?);
        books.masters.extend(export.item_masters()?);
        let mut skip = opening;
        if !all {
            for kind in ["Ledger", "StockItem", "Group"] {
                let come = export.from_tally(&kind.to_lowercase())?;
                books
                    .masters
                    .retain(|master| master.kind != kind || !come.contains(&master.id));
            }
            let come = export.from_tally("voucher")?;
            if !come.is_empty() {
                books.notes.push(format!(
                    "{} vouchers came from Tally and are left out. Changes made to them here are not sent back.",
                    come.len()
                ));
            }
            skip.extend(come);
        }
        books.vouchers = export.accounts(from, to, &skip)?;
        books.vouchers.extend(export.notes_and_orders(from, to)?);
        books.vouchers.extend(export.stock_moves(from, to)?);
        books.vouchers.sort_by(|a, b| a.date.cmp(&b.date));
        for (sql, what) in [
            (
                "SELECT COUNT(*) FROM foreign_vouchers WHERE company_id = ?1",
                "vouchers in foreign currency are written in the company's currency",
            ),
            (
                "SELECT COUNT(*) FROM held_vouchers WHERE company_id = ?1 AND voucher_id IS NULL AND dropped = 0",
                "held vouchers are not in the accounts yet and are left out",
            ),
            (
                "SELECT COUNT(*) FROM tds_entries WHERE company_id = ?1",
                "entries of tax deducted at source are written as plain ledger amounts, without their nature of payment",
            ),
            (
                "SELECT COUNT(*) FROM payroll_accruals WHERE company_id = ?1",
                "salaries are written as journals, without the pay of each employee",
            ),
        ] {
            let table = sql.split_whitespace().nth(3).unwrap_or_default();
            let known: bool = conn.read_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name = ?1)",
                [table],
                |r| r.get(0),
            )?;
            if known {
                let count: i64 = conn.read_row(sql, [company], |r| r.get(0))?;
                if count > 0 {
                    books.notes.push(format!("{count} {what}."));
                }
            }
        }
        Ok(books)
    }

    /// Vouchers of ours that Tally has already in the same form.
    pub fn sent_to_tally(&self, company: i64, record: &Record) -> Result<bool> {
        let digest = digest(&record.xml);
        Ok(self.conn.read_row(
            "SELECT EXISTS(SELECT 1 FROM tally_sent WHERE company_id = ?1 AND kind = ?2 AND local_id = ?3 AND digest = ?4)",
            params![company, record.kind, record.id, digest],
            |r| r.get(0),
        )?)
    }

    pub fn mark_sent_to_tally(&self, company: i64, record: &Record) -> Result<()> {
        self.conn.change(
            "INSERT INTO tally_sent(company_id, kind, local_id, digest) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(company_id, kind, local_id) DO UPDATE SET digest = excluded.digest, sent_at = CURRENT_TIMESTAMP",
            params![company, record.kind, record.id, digest(&record.xml)],
        )?;
        Ok(())
    }
}

/// Whether a voucher read from Tally was written by this company here.
pub(crate) fn is_ours(identity: Option<&str>, guid: &str) -> bool {
    identity.is_some_and(|identity| guid.starts_with(&format!("balance-{identity}-")))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::migration::{MigrationOptions, Target};
    use crate::TallyData;

    /// Balances, stock and bills that both sets of books must agree on.
    pub(crate) fn standing(store: &Store, company: i64) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for sql in [
            "SELECT 'ledger ' || l.name || ' under ' || g.name || ' ' || COALESCE(SUM(p.amount), 0) FROM ledgers l JOIN account_groups g ON g.id = l.group_id
             LEFT JOIN postings p ON p.ledger_id = l.id WHERE l.company_id = ?1 AND l.name NOT IN ('Opening Balance Difference', 'Profit & Loss A/c')
             GROUP BY l.id",
            "SELECT 'stock ' || i.name || ' in ' || l.name || ' ' || SUM(m.quantity) FROM warehouse_stock_movements m JOIN stock_items i ON i.id = m.item_id
             JOIN stock_locations l ON l.id = m.location_id WHERE m.company_id = ?1 GROUP BY i.id, l.id HAVING SUM(m.quantity) != 0",
            "SELECT 'centre ' || c.name || ' ' || SUM(a.amount * SIGN(p.amount)) FROM cost_allocations a JOIN postings p ON p.id = a.posting_id
             JOIN cost_centres c ON c.id = a.centre_id WHERE c.company_id = ?1 GROUP BY c.id",
            "SELECT 'cheque ' || instrument_number || ' ' || amount FROM bank_instruments WHERE company_id = ?1",
        ] {
            out.extend(rows(&store.conn, sql, [company], |r| r.get::<_, String>(0)).unwrap());
        }
        for worth in store.stock_worth(company, "2027-03-31").unwrap().iter() {
            let name = store.stock_items(company).unwrap();
            let name = name.into_iter().find(|item| item.id == *worth.0).unwrap();
            out.push(format!("worth {} {:?}", name.name, worth.1.value));
        }
        for bill in store.open_bills(company, "2027-03-31").unwrap() {
            out.push(format!(
                "bill {} {} {:?}",
                bill.reference, bill.amount, bill.due_date
            ));
        }
        out.sort();
        out
    }

    pub(crate) fn read_back(books: &TallyBooks) -> (Store, i64) {
        let mut data = TallyData::default();
        for records in [&books.masters, &books.vouchers] {
            data.read(import_envelope("All Masters", "", records).as_bytes())
                .unwrap();
        }
        assert!(data.unreadable.is_empty(), "{:?}", data.unreadable);
        let mut store = Store::memory().unwrap();
        let run = store
            .migrate_from_tally(
                &data,
                &MigrationOptions {
                    target: Target::New("Copy".into()),
                    books_from: Some("2026-04-01".into()),
                    source: "test".into(),
                },
                &mut |_| true,
            )
            .unwrap();
        let refused = store.migration_exceptions(run).unwrap();
        assert!(refused.is_empty(), "{refused:?}");
        let company = store.companies().unwrap()[0].id;
        (store, company)
    }

    #[test]
    fn a_company_from_tally_goes_back_and_returns_the_same() {
        let data = crate::migration::tests::fixture();
        let mut store = Store::memory().unwrap();
        store
            .migrate_from_tally(
                &data,
                &MigrationOptions {
                    target: Target::New("First".into()),
                    books_from: Some("2026-04-01".into()),
                    source: "test".into(),
                },
                &mut |_| true,
            )
            .unwrap();
        let company = store.companies().unwrap()[0].id;
        let books = store
            .tally_books(company, "2026-04-01", "2027-03-31", true)
            .unwrap();
        let (copy, there) = read_back(&books);
        assert_eq!(standing(&store, company), standing(&copy, there));
        // Nothing of Tally's own is sent back to it.
        let books = store
            .tally_books(company, "2026-04-01", "2027-03-31", false)
            .unwrap();
        assert!(books.vouchers.is_empty(), "{:?}", books.vouchers);
    }
}
