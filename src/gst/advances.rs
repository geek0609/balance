//! GST on money received before a service is billed: tables 11A and 11B.
use super::{rates::*, state_name, Figures, Head, TaxTotals};
use crate::sharing::Cached as _;
use crate::{
    advances::read_party_advances,
    inventory::InvoiceKind,
    parse_date,
    reports::Period,
    tables::{Cell, ColumnKind as Column, ReportTable, RowStyle},
    Error, Posting, Result, Store, VoucherDraft, VoucherKind,
};
use rusqlite::{params, Connection};
use std::collections::{BTreeMap, HashMap};

pub(crate) const TABLES: &[&str] = &["gst_advances", "gst_advance_postings"];

pub(crate) fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS gst_advances(
            voucher_id INTEGER PRIMARY KEY REFERENCES vouchers(id),
            company_id INTEGER NOT NULL REFERENCES companies(id),
            rate INTEGER NOT NULL CHECK(rate > 0),
            place TEXT NOT NULL,
            interstate INTEGER NOT NULL CHECK(interstate IN (0, 1))
        );
        CREATE TABLE IF NOT EXISTS gst_advance_postings(
            voucher_id INTEGER PRIMARY KEY REFERENCES vouchers(id),
            company_id INTEGER NOT NULL REFERENCES companies(id),
            igst INTEGER NOT NULL,
            cgst INTEGER NOT NULL,
            sgst INTEGER NOT NULL
        );",
    )?;
    Ok(())
}

/// Place of supply, whether interstate, and the rate.
pub(super) type Key = (String, bool, i64);

/// Advances a period taxes and those its invoices use up.
#[derive(Debug, Clone, Default)]
pub struct AdvanceTax {
    pub received: BTreeMap<Key, Figures>,
    pub adjusted: BTreeMap<Key, Figures>,
}

impl AdvanceTax {
    pub(super) fn sum(rows: &BTreeMap<Key, Figures>) -> Figures {
        rows.values().fold(Figures::default(), |mut sum, row| {
            sum.taxable += row.taxable;
            sum.tax.igst += row.tax.igst;
            sum.tax.cgst += row.tax.cgst;
            sum.tax.sgst += row.tax.sgst;
            sum
        })
    }
}

/// The value and tax inside an amount that includes the tax.
fn inside(amount: i64, rate: i64, interstate: bool) -> Figures {
    let over = 100_000 + i128::from(rate);
    let taxable = ((i128::from(amount) * 100_000 + over / 2) / over) as i64;
    let tax = amount - taxable;
    Figures {
        taxable,
        tax: if interstate {
            TaxTotals {
                igst: tax,
                ..Default::default()
            }
        } else {
            TaxTotals {
                cgst: tax / 2,
                sgst: tax / 2,
                ..Default::default()
            }
        },
    }
}

struct Marked {
    voucher: i64,
    date: String,
    number: String,
    party: String,
    key: Key,
}

impl Store {
    /// Tax the money a receipt keeps on account, as a service will follow.
    pub fn tax_advance(
        &mut self,
        company: i64,
        voucher: i64,
        rate: i64,
        place: Option<&str>,
    ) -> Result<()> {
        let party = self
            .party_advances(company, None)?
            .into_iter()
            .find(|a| a.voucher_id == voucher && a.kind == InvoiceKind::Sale)
            .ok_or_else(|| Error::Validation("Nothing of this receipt stays on account".into()))?
            .party_ledger_id;
        if rate <= 0 {
            return Err(Error::Validation("Give the GST rate of the service".into()));
        }
        let home = self.state_of(&self.voucher_profile(company, voucher)?);
        let place = match place {
            Some(text) => Some(
                state_code(text)
                    .ok_or_else(|| Error::Validation(format!("There is no state named {text}")))?,
            ),
            None => {
                let profile = self.ledger_profile(company, party)?;
                state_code(&profile.region)
                    .or_else(|| state_code(&profile.tax_id))
                    .or(home)
            }
        };
        self.conn.change(
            "INSERT INTO gst_advances(voucher_id, company_id, rate, place, interstate) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(voucher_id) DO UPDATE SET rate = excluded.rate, place = excluded.place, interstate = excluded.interstate",
            params![voucher, company, rate, place.unwrap_or_default(), place != home],
        )?;
        Ok(())
    }

    fn marked_advances(&self, company: i64) -> Result<Vec<Marked>> {
        let mut statement = self.conn.prepare_cached(
            "SELECT g.voucher_id, v.date, v.reference, l.name, g.place, g.interstate, g.rate
             FROM gst_advances g JOIN vouchers v ON v.id = g.voucher_id
             JOIN advance_vouchers h ON h.voucher_id = v.id JOIN ledgers l ON l.id = h.party_ledger_id
             WHERE g.company_id = ?1
               AND COALESCE((SELECT registration_id FROM voucher_registrations WHERE voucher_id = v.id), 0) = ?2
             ORDER BY v.date, v.id",
        )?;
        let rows = statement.query_map([company, self.current_registration()], |r| {
            Ok(Marked {
                voucher: r.get(0)?,
                date: r.get(1)?,
                number: r.get(2)?,
                party: r.get(3)?,
                key: (r.get(4)?, r.get(5)?, r.get(6)?),
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// What receipts still hold on account at the end of a day.
    fn still_held(&self, company: i64, day: &str) -> Result<HashMap<i64, i64>> {
        let mut held = HashMap::new();
        for advance in read_party_advances(&self.conn, company, Some(parse_date(day)?))? {
            *held.entry(advance.voucher_id).or_default() += advance.available as i64;
        }
        Ok(held)
    }

    pub(super) fn advance_tax(&self, company: i64, period: &Period) -> Result<AdvanceTax> {
        let mut out = AdvanceTax::default();
        let marked = self.marked_advances(company)?;
        if marked.is_empty() {
            return Ok(out);
        }
        let before = self.still_held(company, &period.day_before()?)?;
        let after = self.still_held(company, &period.to)?;
        for m in marked.iter().filter(|m| m.date <= period.to) {
            let (_, interstate, rate) = m.key;
            let now = after.get(&m.voucher).copied().unwrap_or(0);
            let (rows, amount) = if m.date >= period.from {
                (&mut out.received, now)
            } else {
                let then = before.get(&m.voucher).copied().unwrap_or(0);
                (&mut out.adjusted, then - now)
            };
            if amount == 0 {
                continue;
            }
            let f = inside(amount, rate, interstate);
            let row = rows.entry(m.key.clone()).or_default();
            row.taxable += f.taxable;
            row.tax.igst += f.tax.igst;
            row.tax.cgst += f.tax.cgst;
            row.tax.sgst += f.tax.sgst;
        }
        Ok(out)
    }

    /// Tax on what is still on account at the end of a day, less what journals
    /// have posted.
    pub(super) fn advance_tax_to_post(&self, company: i64, day: &str) -> Result<TaxTotals> {
        let mut total = TaxTotals::default();
        let marked = self.marked_advances(company)?;
        if !marked.is_empty() {
            let held = self.still_held(company, day)?;
            for m in marked {
                let f = inside(held.get(&m.voucher).copied().unwrap_or(0), m.key.2, m.key.1);
                total.igst += f.tax.igst;
                total.cgst += f.tax.cgst;
                total.sgst += f.tax.sgst;
            }
        }
        let posted: [i64; 3] = self.conn.read_row(
            "SELECT COALESCE(SUM(p.igst), 0), COALESCE(SUM(p.cgst), 0), COALESCE(SUM(p.sgst), 0)
             FROM gst_advance_postings p JOIN vouchers v ON v.id = p.voucher_id
             WHERE p.company_id = ?1 AND v.date <= ?2
               AND NOT EXISTS(SELECT 1 FROM voucher_reversals r WHERE r.original_voucher_id = v.id)
               AND COALESCE((SELECT registration_id FROM voucher_registrations WHERE voucher_id = v.id), 0) = ?3",
            params![company, day, self.current_registration()],
            |r| Ok([r.get(0)?, r.get(1)?, r.get(2)?]),
        )?;
        total.igst -= posted[0];
        total.cgst -= posted[1];
        total.sgst -= posted[2];
        Ok(total)
    }

    /// Put the tax on advances into the ledgers, and take back what invoices
    /// have used up. Returns the voucher and the tax.
    pub fn post_advance_tax(
        &mut self,
        company: i64,
        ledger: i64,
        date: &str,
        number: &str,
    ) -> Result<(i64, i64)> {
        let date = parse_date(date)?.to_string();
        let tax = self.advance_tax_to_post(company, &date)?;
        if tax == TaxTotals::default() {
            return Err(Error::Validation(
                "The tax on advances is posted up to this day".into(),
            ));
        }
        let book = TaxBook::load(&self.conn, company)?;
        let mut postings = Vec::new();
        for (head, amount) in [
            (Head::Integrated, tax.igst),
            (Head::Central, tax.cgst),
            (Head::State, tax.sgst),
        ] {
            if amount != 0 {
                postings.push(Posting {
                    ledger_id: book.tax_ledger(head, true, 0)?,
                    amount: -amount,
                });
            }
        }
        if tax.total() != 0 {
            postings.push(Posting {
                ledger_id: ledger,
                amount: tax.total(),
            });
        }
        let tx = self.conn.transaction()?;
        let voucher = crate::insert_voucher_draft(
            &tx,
            company,
            VoucherDraft {
                kind: VoucherKind::Journal,
                reference: number,
                date: &date,
                narration: "GST on advances received",
                postings: &postings,
                party_lines: &[],
            },
        )?;
        tx.change(
            "INSERT INTO gst_advance_postings(voucher_id, company_id, igst, cgst, sgst) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![voucher, company, tax.igst, tax.cgst, tax.sgst],
        )?;
        tx.commit()?;
        Ok((voucher, tax.total()))
    }

    pub fn advance_tax_table(&self, company: i64, period: &Period) -> Result<ReportTable> {
        let mut table = ReportTable::new(
            "GST on advances",
            &self.gst_name(company)?,
            &period.label(),
            &[
                ("Table", Column::Text),
                ("Place of supply", Column::Text),
                ("Rate", Column::Percent),
                ("Value", Column::Money),
                ("IGST", Column::Money),
                ("CGST", Column::Money),
                ("SGST", Column::Money),
            ],
        );
        table.indian_digits = true;
        let tax = self.advance_tax(company, period)?;
        for (name, rows) in [
            ("11A  Received", &tax.received),
            ("11B  Adjusted against invoices", &tax.adjusted),
        ] {
            for ((place, _, rate), f) in rows {
                table.push(vec![
                    name.into(),
                    state_name(place).into(),
                    (*rate).into(),
                    f.taxable.into(),
                    f.tax.igst.into(),
                    f.tax.cgst.into(),
                    f.tax.sgst.into(),
                ]);
            }
            let sum = AdvanceTax::sum(rows);
            table.push_styled(
                vec![
                    format!("Total of {}", &name[..3]).into(),
                    Cell::Empty,
                    Cell::Empty,
                    sum.taxable.into(),
                    sum.tax.igst.into(),
                    sum.tax.cgst.into(),
                    sum.tax.sgst.into(),
                ],
                RowStyle::Total,
                0,
                None,
            );
        }
        let held = self.still_held(company, &period.to)?;
        for m in self.marked_advances(company)? {
            let left = held.get(&m.voucher).copied().unwrap_or(0);
            if left != 0 && m.date <= period.to {
                table.notes.push(format!(
                    "{} still holds {} from {}, received on {}",
                    if m.number.is_empty() {
                        "A receipt"
                    } else {
                        &m.number
                    },
                    crate::format_amount(left),
                    m.party,
                    m.date
                ));
            }
        }
        Ok(table)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tax_is_taken_out_of_the_amount() {
        let f = inside(1_180_000, 18_000, true);
        assert_eq!((f.taxable, f.tax.igst), (1_000_000, 180_000));
        let f = inside(1_180_000, 18_000, false);
        assert_eq!((f.tax.cgst, f.tax.sgst), (90_000, 90_000));
    }
}
