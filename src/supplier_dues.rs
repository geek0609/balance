//! Payments to suppliers: what is due to micro and small enterprises within
//! the time the law allows, and lists for paying through the bank's site.
use crate::sharing::Cached as _;
use crate::{
    invoice_reads::InvoiceFilter,
    parse_date,
    reports::Period,
    tables::{
        Cell,
        ColumnKind::{Count, Date, Money, Text},
        ReportTable, RowStyle,
    },
    Error, InvoiceKind, Result, Store,
};
use chrono::{Datelike, Days, Months, NaiveDate};
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::{BTreeMap, HashMap};

pub(crate) const TABLES: &[&str] = &["msme_suppliers"];

/// Days to pay without an agreement, and the most that can be agreed.
const USUAL_DAYS: u32 = 15;
const MOST_DAYS: u32 = 45;

pub(crate) fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS msme_suppliers(
            ledger_id INTEGER PRIMARY KEY REFERENCES ledgers(id),
            company_id INTEGER NOT NULL REFERENCES companies(id),
            size TEXT NOT NULL CHECK(size IN ('Micro', 'Small', 'Medium')),
            activity TEXT NOT NULL CHECK(activity IN ('', 'Manufacturing', 'Services', 'Trading')),
            udyam TEXT NOT NULL,
            agreed_days INTEGER CHECK(agreed_days >= 0));",
    )?;
    Ok(())
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Enterprise {
    /// "Micro", "Small" or "Medium".
    pub size: String,
    /// "Manufacturing", "Services", "Trading" or blank when not known.
    pub activity: String,
    pub udyam: String,
    pub agreed_days: Option<u32>,
}

impl Enterprise {
    /// The rules leave out medium enterprises and traders.
    fn protected(&self) -> bool {
        self.size != "Medium" && self.activity != "Trading"
    }
    fn days(&self) -> u32 {
        self.agreed_days
            .map_or(USUAL_DAYS, |days| days.min(MOST_DAYS))
    }
}

fn valid_udyam(text: &str) -> bool {
    let shape = "UDYAM-AA-00-0000000";
    text.len() == shape.len()
        && text
            .chars()
            .zip(shape.chars())
            .enumerate()
            .all(|(at, (c, s))| {
                if at < 5 || s == '-' {
                    c == s
                } else if s == '0' {
                    c.is_ascii_digit()
                } else {
                    c.is_ascii_uppercase()
                }
            })
}

pub(crate) fn valid_ifsc(text: &str) -> bool {
    let text = text.as_bytes();
    text.len() == 11
        && text[..4].iter().all(u8::is_ascii_uppercase)
        && text[4] == b'0'
        && text[5..].iter().all(u8::is_ascii_alphanumeric)
}

/// Compound interest with monthly rests.
fn interest(amount: i128, percent: f64, late_from: NaiveDate, day: NaiveDate) -> i128 {
    let mut months = 0;
    while late_from + Months::new(months + 1) <= day {
        months += 1;
    }
    let rest = (day - (late_from + Months::new(months))).num_days();
    let owed = amount as f64
        * (1.0 + percent / 1200.0).powi(months as i32)
        * (1.0 + percent / 36_500.0 * rest as f64);
    owed.round() as i128 - amount
}

struct SupplierBill {
    party: i64,
    date: NaiveDate,
    /// When it came into these books.
    entered: NaiveDate,
    amount: i128,
}

type BillKey = (i64, String);

fn key(party: i64, name: &str) -> BillKey {
    (party, name.trim().to_lowercase())
}

impl Store {
    pub fn set_enterprise(
        &mut self,
        company: i64,
        ledger: i64,
        enterprise: Option<&Enterprise>,
    ) -> Result<()> {
        let tx = self.conn.transaction()?;
        let known: bool = tx.read_row(
            "SELECT EXISTS(SELECT 1 FROM ledgers WHERE id = ?1 AND company_id = ?2)",
            [ledger, company],
            |r| r.get(0),
        )?;
        if !known {
            return Err(Error::Validation("There is no such ledger".into()));
        }
        if let Some(e) = enterprise {
            let udyam = e.udyam.trim().to_uppercase();
            if !udyam.is_empty() && !valid_udyam(&udyam) {
                return Err(Error::Validation(
                    "A Udyam number looks like UDYAM-MH-01-0001234".into(),
                ));
            }
            tx.change(
                "INSERT INTO msme_suppliers(ledger_id, company_id, size, activity, udyam, agreed_days)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT(ledger_id) DO UPDATE SET
                 size = excluded.size, activity = excluded.activity, udyam = excluded.udyam, agreed_days = excluded.agreed_days",
                params![ledger, company, e.size, e.activity, udyam, e.agreed_days],
            )?;
        } else {
            tx.change("DELETE FROM msme_suppliers WHERE ledger_id = ?1", [ledger])?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn enterprise(&self, company: i64, ledger: i64) -> Result<Option<Enterprise>> {
        Ok(self
            .conn
            .read_row(
                "SELECT size, activity, udyam, agreed_days FROM msme_suppliers WHERE company_id = ?1 AND ledger_id = ?2",
                [company, ledger],
                |r| {
                    Ok(Enterprise {
                        size: r.get(0)?,
                        activity: r.get(1)?,
                        udyam: r.get(2)?,
                        agreed_days: r.get(3)?,
                    })
                },
            )
            .optional()?)
    }

    fn enterprises(&self, company: i64) -> Result<HashMap<i64, (String, Enterprise)>> {
        let mut found = HashMap::new();
        for ledger in self.ledgers(company)? {
            if let Some(enterprise) = self.enterprise(company, ledger.id)? {
                if enterprise.protected() {
                    found.insert(ledger.id, (ledger.name, enterprise));
                }
            }
        }
        Ok(found)
    }

    /// Unpaid bills of micro and small enterprises with the last day to pay.
    /// The bank rate gives the interest that the law asks for on late ones.
    pub fn msme_table(
        &self,
        company: i64,
        as_of: &str,
        bank_rate: Option<i64>,
        late_only: bool,
    ) -> Result<ReportTable> {
        let day = parse_date(as_of)?;
        let mut table = ReportTable::new(
            "Dues to micro and small enterprises",
            &self.company_name(company)?,
            &format!("As at {day}"),
            &[
                ("Supplier", Text),
                ("Size", Text),
                ("Udyam number", Text),
                ("Bill", Text),
                ("Date", Date),
                ("Pay by", Date),
                ("Days late", Count),
                ("To pay", Money),
                ("Late", Money),
                ("Interest", Money),
            ],
        );
        let suppliers = self.enterprises(company)?;
        let mut total = [0_i128; 3];
        let mut on_account = Vec::new();
        for bill in self.open_bills(company, as_of)? {
            let Some((name, supplier)) = suppliers.get(&bill.party_id) else {
                continue;
            };
            let Some(date) = bill.date.filter(|_| bill.amount < 0 && !bill.on_account) else {
                on_account.push(name.clone());
                continue;
            };
            let pay_by = parse_date(&date)? + Days::new(supplier.days().into());
            let late = (day - pay_by).num_days().max(0);
            if late_only && late == 0 {
                continue;
            }
            let amount = -bill.amount;
            let overdue = if late > 0 { amount } else { 0 };
            // Three times the bank rate, which is in thousandths of a percent.
            let extra = bank_rate
                .filter(|_| late > 0)
                .map(|rate| interest(amount, rate as f64 * 3.0 / 1000.0, pay_by, day));
            total[0] += amount;
            total[1] += overdue;
            total[2] += extra.unwrap_or(0);
            table.push_styled(
                vec![
                    name.as_str().into(),
                    supplier.size.as_str().into(),
                    supplier.udyam.as_str().into(),
                    bill.reference.into(),
                    date.into(),
                    pay_by.to_string().into(),
                    (late > 0).then_some(late).into(),
                    amount.into(),
                    (late > 0).then_some(overdue).into(),
                    extra.into(),
                ],
                RowStyle::Normal,
                0,
                Some(bill.party_id),
            );
        }
        let mut cells: Vec<Cell> = vec!["Total".into()];
        cells.extend((0..6).map(|_| Cell::Empty));
        cells.extend([
            total[0].into(),
            total[1].into(),
            bank_rate.map(|_| total[2]).into(),
        ]);
        table.push_styled(cells, RowStyle::Total, 0, None);
        table.notes.push(format!(
            "A bill is to be paid within {USUAL_DAYS} days, or the days agreed in writing up to {MOST_DAYS}, counted from its date. What is late on the last day of the tax year is an expense only in the year it is paid: section 37(2)(g) of the Income-tax Act, 2025, before that 43B(h)."
        ));
        if bank_rate.is_some() {
            table.notes.push(
                "Interest is at three times the bank rate with monthly rests. It is not an expense for income tax. Nothing is posted.".into(),
            );
        }
        on_account.dedup();
        if !on_account.is_empty() {
            table.notes.push(format!(
                "Advances and amounts on account are left out: {}",
                on_account.join(", ")
            ));
        }
        Ok(table)
    }

    /// Every bill of the suppliers entered up to a day, paid or not.
    fn supplier_bills(
        &self,
        company: i64,
        to: &str,
        suppliers: &HashMap<i64, (String, Enterprise)>,
    ) -> Result<BTreeMap<BillKey, SupplierBill>> {
        let mut bills: BTreeMap<BillKey, SupplierBill> = BTreeMap::new();
        let mut enter = |party: i64, name: &str, date: &str, entered: &str, amount: i128| {
            let bill = SupplierBill {
                party,
                date: parse_date(date)?,
                entered: parse_date(entered)?,
                amount: 0,
            };
            bills.entry(key(party, name)).or_insert(bill).amount += amount;
            Ok::<_, Error>(())
        };
        let filter = InvoiceFilter {
            to: Some(to),
            brief: true,
            ..InvoiceFilter::default()
        };
        for invoice in self.invoices_matching(company, &filter)? {
            let party = invoice.party_ledger_id;
            let undone = invoice.reversal.is_some_and(|r| r.date.as_str() <= to);
            if invoice.kind != InvoiceKind::Purchase || undone || !suppliers.contains_key(&party) {
                continue;
            }
            let date = invoice
                .opening_bill
                .map_or_else(|| invoice.date.clone(), |bill| bill.original_date);
            if invoice.bill_splits.is_empty() {
                enter(
                    party,
                    &invoice.bill_reference,
                    &date,
                    &invoice.date,
                    invoice.total,
                )?;
            }
            for split in invoice.bill_splits {
                enter(
                    party,
                    &split.reference,
                    &date,
                    &invoice.date,
                    split.amount.into(),
                )?;
            }
        }
        let mut statement = self.conn.prepare_cached(
            "SELECT b.ledger_id, b.name, COALESCE(b.bill_date, v.date), v.date, -b.amount
             FROM bill_references b JOIN vouchers v ON v.id = b.voucher_id
             WHERE b.company_id = ?1 AND v.date <= ?2 AND b.kind = 'New Ref' AND b.amount < 0
             ORDER BY v.date, b.id",
        )?;
        let mut rows = statement.query(params![company, to])?;
        while let Some(r) = rows.next()? {
            let party: i64 = r.get(0)?;
            if suppliers.contains_key(&party) {
                enter(
                    party,
                    &r.get::<_, String>(1)?,
                    &r.get::<_, String>(2)?,
                    &r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)?.into(),
                )?;
            }
        }
        Ok(bills)
    }

    /// The figures of the half-yearly MSME Form 1: what was paid to each
    /// micro and small enterprise within 45 days and later, and what is owed.
    pub fn msme_form_table(&self, company: i64, period: &Period) -> Result<ReportTable> {
        let mut table = ReportTable::new(
            "MSME Form 1",
            &self.company_name(company)?,
            &period.label(),
            &[
                ("Supplier", Text),
                ("PAN", Text),
                ("Size", Text),
                ("Udyam number", Text),
                ("Paid within 45 days", Money),
                ("Paid after 45 days", Money),
                ("Owed up to 45 days", Money),
                ("Owed over 45 days", Money),
            ],
        );
        let suppliers = self.enterprises(company)?;
        let before = parse_date(&period.day_before()?)?;
        let end = parse_date(&period.to)?;
        let bills = self.supplier_bills(company, &period.to, &suppliers)?;
        let mut seen: HashMap<NaiveDate, HashMap<BillKey, i128>> = HashMap::new();
        let mut parts: BTreeMap<(String, i64), [i128; 4]> = BTreeMap::new();
        for (key, bill) in &bills {
            // What was still open at the end of a day.
            let mut open = |day: NaiveDate| -> Result<i128> {
                if day < bill.entered {
                    return Ok(bill.amount);
                }
                if !seen.contains_key(&day) {
                    let open = self
                        .open_bills(company, &day.to_string())?
                        .into_iter()
                        .filter(|open| !open.on_account)
                        .map(|open| {
                            let key = self::key(open.party_id, &open.reference);
                            (key, (-open.amount).max(0))
                        })
                        .collect();
                    seen.insert(day, open);
                }
                Ok(seen[&day].get(key).copied().unwrap_or(0))
            };
            let limit = bill.date + Days::new(MOST_DAYS.into());
            let (start, left) = (open(before)?, open(end)?);
            let at_limit = if limit <= before {
                start
            } else if limit >= end {
                left
            } else {
                open(limit)?
            };
            let owed_late = limit < end;
            let row = parts
                .entry((suppliers[&bill.party].0.clone(), bill.party))
                .or_default();
            row[0] += start - at_limit;
            row[1] += at_limit - left;
            row[if owed_late { 3 } else { 2 }] += left;
        }
        let mut total = [0_i128; 4];
        for ((name, party), sums) in parts {
            if sums == [0; 4] {
                continue;
            }
            let supplier = &suppliers[&party].1;
            let mut cells: Vec<Cell> = vec![
                name.into(),
                self.supplier_pan(company, party)?.into(),
                supplier.size.as_str().into(),
                supplier.udyam.as_str().into(),
            ];
            for (total, sum) in total.iter_mut().zip(sums) {
                *total += sum;
                cells.push(sum.into());
            }
            table.push_styled(cells, RowStyle::Normal, 0, Some(party));
        }
        let mut cells: Vec<Cell> = vec!["Total".into(), Cell::Empty, Cell::Empty, Cell::Empty];
        cells.extend(total.map(Cell::from));
        table.push_styled(cells, RowStyle::Total, 0, None);
        table.notes.push(
            "Counted from the date of each bill. Returns and credits count as paid. The form also asks for the reason of every delay.".into(),
        );
        Ok(table)
    }

    fn supplier_pan(&self, company: i64, party: i64) -> Result<String> {
        let pan = self.ledger_details(company, party)?.pan;
        if !pan.is_empty() {
            return Ok(pan);
        }
        // A GSTIN has the PAN inside.
        let gstin = self.ledger_profile(company, party)?.tax_id;
        Ok(gstin.get(2..12).unwrap_or_default().to_owned())
    }

    /// The payments made from a bank account to accounts of others, to upload
    /// on the bank's site. Payments by cheque are left out.
    pub fn payment_file_table(
        &self,
        company: i64,
        bank: i64,
        period: &Period,
    ) -> Result<ReportTable> {
        let mut table = ReportTable::new(
            "Payments to send",
            &self.company_name(company)?,
            &period.label(),
            &[
                ("Beneficiary", Text),
                ("Account number", Text),
                ("IFSC", Text),
                ("Method", Text),
                ("Amount", Money),
                ("Date", Date),
                ("Number", Text),
                ("Voucher", Count),
            ],
        );
        let mut vouchers = self.conn.prepare_cached(
            "SELECT v.id, v.date, v.reference, -SUM(p.amount) FROM vouchers v
             JOIN postings p ON p.voucher_id = v.id AND p.ledger_id = ?2
             WHERE v.company_id = ?1 AND v.kind = 'Payment' AND v.date BETWEEN ?3 AND ?4
               AND NOT EXISTS(SELECT 1 FROM voucher_reversals r WHERE r.original_voucher_id = v.id)
               AND NOT EXISTS(SELECT 1 FROM settlement_reversals r WHERE r.settlement_voucher_id = v.id)
               AND NOT EXISTS(SELECT 1 FROM bank_instruments b WHERE b.voucher_id = v.id
                              AND lower(b.transaction_type) LIKE '%cheque%')
             GROUP BY v.id HAVING SUM(p.amount) < 0 ORDER BY v.date, v.id",
        )?;
        let mut payees = self.conn.prepare_cached(
            "SELECT p.ledger_id, l.name, SUM(p.amount) FROM postings p JOIN ledgers l ON l.id = p.ledger_id
             WHERE p.voucher_id = ?1 GROUP BY p.ledger_id HAVING SUM(p.amount) > 0 ORDER BY MIN(p.id)",
        )?;
        let mut rows = vouchers.query(params![company, bank, period.from, period.to])?;
        let mut total = 0_i128;
        while let Some(r) = rows.next()? {
            let (voucher, date, number, paid): (i64, String, String, i64) =
                (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?);
            let to = payees
                .query_map([voucher], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<rusqlite::Result<Vec<(i64, String, i64)>>>()?;
            // With tax kept back, the bank sends less than the ledger shows.
            let one = to.len() == 1;
            if !one && to.iter().map(|(_, _, amount)| amount).sum::<i64>() != paid {
                table.notes.push(format!(
                    "Payment {number} is left out. Its bank amount cannot be split between {}",
                    to.iter()
                        .map(|(_, name, _)| name.as_str())
                        .collect::<Vec<_>>()
                        .join(" and ")
                ));
                continue;
            }
            for (ledger, name, amount) in to {
                let amount = if one { paid } else { amount };
                let details = self.ledger_details(company, ledger)?;
                if details.account_number.is_empty() || !valid_ifsc(&details.ifsc) {
                    table.notes.push(format!(
                        "Payment {number} to {name} is left out. Set the account number and IFSC with ledger update"
                    ));
                    continue;
                }
                total += i128::from(amount);
                let holder = Some(details.account_holder).filter(|holder| !holder.is_empty());
                table.push_styled(
                    vec![
                        holder.unwrap_or(name).into(),
                        details.account_number.into(),
                        details.ifsc.into(),
                        // RTGS takes two lakh and more.
                        if amount < 200_000_00 { "NEFT" } else { "RTGS" }.into(),
                        amount.into(),
                        date.as_str().into(),
                        number.as_str().into(),
                        voucher.into(),
                    ],
                    RowStyle::Normal,
                    0,
                    Some(voucher),
                );
            }
        }
        let mut cells: Vec<Cell> = vec!["Total".into(), Cell::Empty, Cell::Empty, Cell::Empty];
        cells.push(total.into());
        cells.extend([Cell::Empty, Cell::Empty, Cell::Empty]);
        table.push_styled(cells, RowStyle::Total, 0, None);
        table
            .notes
            .push("Banks differ in the columns they want. Send each payment once.".into());
        Ok(table)
    }
}

/// The last half year of April to September or October to March that is over.
pub fn last_half_year(today: &str) -> Result<Period> {
    let day = parse_date(today)?;
    let (year, from) = match day.month() {
        1..=3 => (day.year() - 1, 4),
        4..=9 => (day.year() - 1, 10),
        _ => (day.year(), 4),
    };
    let start = NaiveDate::from_ymd_opt(year, from, 1)
        .ok_or_else(|| Error::Validation("The date is out of range".into()))?;
    let end = start + Months::new(6) - Days::new(1);
    Period::new(&start.to_string(), &end.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_days_and_interest() {
        assert!(valid_udyam("UDYAM-MH-01-0001234"));
        assert!(!valid_udyam("UDYAM-MH-01-001234"));
        assert!(!valid_udyam("UDYAM-M1-01-0001234"));
        assert!(valid_ifsc("HDFC0001234"));
        assert!(!valid_ifsc("HDFC1001234"));
        let day = |text| parse_date(text).unwrap();
        // One percent a month for two months, then half a month.
        let owed = interest(100_000_00, 12.0, day("2026-04-01"), day("2026-06-16"));
        assert_eq!(owed, 251_306);
        assert_eq!(interest(100, 12.0, day("2026-04-01"), day("2026-04-01")), 0);
        for (today, from, to) in [
            ("2026-12-24", "2026-04-01", "2026-09-30"),
            ("2026-09-30", "2025-10-01", "2026-03-31"),
            ("2026-01-10", "2025-04-01", "2025-09-30"),
        ] {
            assert_eq!(
                last_half_year(today).unwrap(),
                Period::new(from, to).unwrap()
            );
        }
        let mut supplier = Enterprise {
            size: "Micro".into(),
            ..Enterprise::default()
        };
        assert_eq!(supplier.days(), 15);
        supplier.agreed_days = Some(60);
        assert_eq!(supplier.days(), 45);
        supplier.activity = "Trading".into();
        assert!(!supplier.protected());
    }
}
