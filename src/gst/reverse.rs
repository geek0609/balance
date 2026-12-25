//! The monthly journal for GST the buyer pays under reverse charge.
use super::{rates::TaxBook, Head};
use crate::sharing::Cached as _;
use crate::{
    insert_voucher_draft, parse_date,
    reports::Period,
    tables::{ColumnKind as Column, ReportTable, RowStyle},
    Error, Posting, Result, Store, VoucherDraft, VoucherKind,
};
use rusqlite::{params, Connection};

pub(crate) const TABLES: &[&str] = &["reverse_charge_postings"];

pub(crate) fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS reverse_charge_postings(
            id INTEGER PRIMARY KEY,
            company_id INTEGER NOT NULL REFERENCES companies(id),
            supply_voucher_id INTEGER NOT NULL REFERENCES vouchers(id),
            journal_voucher_id INTEGER NOT NULL REFERENCES vouchers(id),
            cgst INTEGER NOT NULL,
            sgst INTEGER NOT NULL,
            igst INTEGER NOT NULL,
            cess INTEGER NOT NULL,
            UNIQUE(journal_voucher_id, supply_voucher_id)
        );
        CREATE INDEX IF NOT EXISTS reverse_charge_supply
            ON reverse_charge_postings(company_id, supply_voucher_id);",
    )?;
    Ok(())
}

const HEADS: [Head; 4] = [Head::Central, Head::State, Head::Integrated, Head::Cess];

/// Tax on a purchase that is not in the ledgers yet, by CGST, SGST, IGST and
/// cess. It is negative when the purchase was reduced after posting.
#[derive(Debug, Clone)]
pub struct ReverseCharge {
    pub voucher: i64,
    pub date: String,
    pub number: String,
    pub party: String,
    pub taxable: i64,
    pub tax: [i64; 4],
}

impl Store {
    /// Reverse-charge tax of a period that no journal covers.
    pub fn reverse_charge_due(&self, company: i64, period: &Period) -> Result<Vec<ReverseCharge>> {
        let mut posted = self.conn.prepare_cached(
            "SELECT COALESCE(SUM(r.cgst), 0), COALESCE(SUM(r.sgst), 0),
                    COALESCE(SUM(r.igst), 0), COALESCE(SUM(r.cess), 0)
             FROM reverse_charge_postings r
             WHERE r.company_id = ?1 AND r.supply_voucher_id = ?2
                   AND NOT EXISTS(SELECT 1 FROM voucher_reversals v
                                  WHERE v.original_voucher_id = r.journal_voucher_id)",
        )?;
        let mut due = Vec::new();
        let mut seen = Vec::new();
        for supply in self.gst_supplies(company, &period.from, &period.to)? {
            if supply.outward || !supply.reverse_charge {
                continue;
            }
            seen.push(supply.voucher);
            let total = supply.tax();
            let done: [i64; 4] = posted.query_row(params![company, supply.voucher], |r| {
                Ok([r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?])
            })?;
            let now = [total.cgst, total.sgst, total.igst, total.cess];
            let tax = std::array::from_fn(|head| now[head] * supply.sign - done[head]);
            if tax != [0; 4] {
                due.push(ReverseCharge {
                    voucher: supply.voucher,
                    taxable: supply.taxable() * supply.sign,
                    date: supply.date,
                    number: supply.number,
                    party: supply.party,
                    tax,
                });
            }
        }
        // Tax posted for a purchase that was reversed or changed since.
        let mut gone = self.conn.prepare_cached(
            "SELECT DISTINCT v.id, v.date, v.reference FROM reverse_charge_postings r
             JOIN vouchers v ON v.id = r.supply_voucher_id
             WHERE r.company_id = ?1 AND v.date BETWEEN ?2 AND ?3
               AND COALESCE((SELECT registration_id FROM voucher_registrations WHERE voucher_id = v.id), 0) = ?4
             ORDER BY v.date, v.id",
        )?;
        let own = self.current_registration();
        let rows = gone.query_map(params![company, period.from, period.to, own], |r| {
            Ok((r.get::<_, i64>(0)?, r.get(1)?, r.get(2)?))
        })?;
        for row in rows {
            let (voucher, date, number) = row?;
            if seen.contains(&voucher) {
                continue;
            }
            let done: [i64; 4] = posted.query_row(params![company, voucher], |r| {
                Ok([r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?])
            })?;
            if done != [0; 4] {
                due.push(ReverseCharge {
                    voucher,
                    date,
                    number,
                    party: "No longer a reverse-charge purchase".into(),
                    taxable: 0,
                    tax: done.map(|tax| -tax),
                });
            }
        }
        Ok(due)
    }

    pub fn reverse_charge_table(&self, company: i64, period: &Period) -> Result<ReportTable> {
        let mut table = ReportTable::new(
            "Reverse charge to post",
            &self.gst_name(company)?,
            &period.label(),
            &[
                ("Date", Column::Date),
                ("Number", Column::Text),
                ("Party", Column::Text),
                ("Taxable", Column::Money),
                ("CGST", Column::Money),
                ("SGST", Column::Money),
                ("IGST", Column::Money),
                ("Cess", Column::Money),
                ("Voucher", Column::Count),
            ],
        );
        let mut totals = [0_i64; 5];
        for row in self.reverse_charge_due(company, period)? {
            let mut cells = vec![
                row.date.into(),
                row.number.into(),
                row.party.into(),
                row.taxable.into(),
            ];
            totals[0] += row.taxable;
            for (total, tax) in totals[1..].iter_mut().zip(row.tax) {
                *total += tax;
                cells.push(tax.into());
            }
            cells.push(row.voucher.into());
            table.push_styled(cells, RowStyle::Normal, 0, Some(row.voucher));
        }
        if !table.rows.is_empty() {
            let mut cells = vec!["Total".into(), "".into(), "".into()];
            cells.extend(totals.map(Into::into));
            cells.push("".into());
            table.push_styled(cells, RowStyle::Total, 0, None);
        }
        Ok(table)
    }

    /// Debit the tax as input credit and credit it as tax to pay, in one
    /// journal for the period.
    pub fn post_reverse_charge(
        &mut self,
        company: i64,
        period: &Period,
        date: &str,
        number: &str,
    ) -> Result<(i64, i64)> {
        let date = parse_date(date)?.to_string();
        if self
            .gst_profile(company)?
            .registration_type
            .eq_ignore_ascii_case("composition")
        {
            return Err(Error::Validation(
                "Without input credit this tax is a cost. gst pay-composition enters it when it is paid"
                    .into(),
            ));
        }
        let due = self.reverse_charge_due(company, period)?;
        let mut totals = [0_i64; 4];
        for row in &due {
            for (total, tax) in totals.iter_mut().zip(row.tax) {
                *total += tax;
            }
        }
        if due.is_empty() {
            return Err(Error::Validation(
                "All reverse-charge tax of this period is posted".into(),
            ));
        }
        let book = TaxBook::load(&self.conn, company)?;
        let mut postings = Vec::new();
        for (head, amount) in HEADS.into_iter().zip(totals) {
            if amount == 0 {
                continue;
            }
            let input = book.tax_ledger(head, false, 0)?;
            let output = book.tax_ledger(head, true, 0)?;
            if input == output {
                return Err(Error::Validation(format!(
                    "Create separate input and output ledgers for {0}, such as Input {0} and Output {0}",
                    head.label()
                )));
            }
            for (ledger_id, amount) in [(input, amount), (output, -amount)] {
                postings.push(Posting { ledger_id, amount });
            }
        }
        if postings.is_empty() {
            return Err(Error::Validation(
                "The reverse-charge changes of this period cancel out".into(),
            ));
        }
        let tx = self.conn.transaction()?;
        let id = insert_voucher_draft(
            &tx,
            company,
            VoucherDraft {
                kind: VoucherKind::Journal,
                reference: number,
                date: &date,
                narration: &format!("GST under reverse charge, {}", period.label()),
                postings: &postings,
                party_lines: &[],
            },
        )?;
        for row in &due {
            let [cgst, sgst, igst, cess] = row.tax;
            tx.change(
                "INSERT INTO reverse_charge_postings(company_id, supply_voucher_id, journal_voucher_id, cgst, sgst, igst, cess)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![company, row.voucher, id, cgst, sgst, igst, cess],
            )?;
        }
        tx.commit()?;
        Ok((id, totals.iter().sum()))
    }
}
