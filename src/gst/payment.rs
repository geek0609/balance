//! Paying a month's GST: credit set off against tax, the rest from the bank.
//! Credit that may not be claimed, or has to be given back, is kept here too.
use super::{rates::TaxBook, Head, TaxTotals};
use crate::sharing::Cached as _;
use crate::{
    insert_voucher_draft, parse_date, reports::Period, required, Error, Posting, Result, Store,
    VoucherDraft, VoucherKind,
};
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::BTreeMap;

pub(crate) const TABLES: &[&str] = &["gst_payments", "gst_blocked", "gst_credit_changes"];

pub(crate) fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS gst_payments(
            id INTEGER PRIMARY KEY,
            company_id INTEGER NOT NULL REFERENCES companies(id),
            voucher_id INTEGER NOT NULL UNIQUE REFERENCES vouchers(id),
            from_date TEXT NOT NULL,
            to_date TEXT NOT NULL,
            challan TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS gst_blocked(
            voucher_id INTEGER PRIMARY KEY REFERENCES vouchers(id),
            company_id INTEGER NOT NULL REFERENCES companies(id)
        );
        CREATE TABLE IF NOT EXISTS gst_credit_changes(
            id INTEGER PRIMARY KEY,
            company_id INTEGER NOT NULL REFERENCES companies(id),
            voucher_id INTEGER NOT NULL UNIQUE REFERENCES vouchers(id),
            kind TEXT NOT NULL CHECK(kind IN ('rules', 'other', 'reclaimed')),
            igst INTEGER NOT NULL CHECK(igst >= 0),
            cgst INTEGER NOT NULL CHECK(cgst >= 0),
            sgst INTEGER NOT NULL CHECK(sgst >= 0),
            cess INTEGER NOT NULL CHECK(cess >= 0)
        );",
    )?;
    Ok(())
}

const HEADS: [Head; 4] = [Head::Integrated, Head::Central, Head::State, Head::Cess];

fn by_head(t: TaxTotals) -> [i64; 4] {
    [t.igst, t.cgst, t.sgst, t.cess]
}

/// Credit given back or taken again in a period.
#[derive(Debug, Clone, Copy, Default)]
pub struct CreditChanges {
    /// For good, as rules 42 and 43 ask.
    pub rules: TaxTotals,
    /// For now, such as for a supplier not paid within 180 days.
    pub other: TaxTotals,
    pub reclaimed: TaxTotals,
}

pub struct GstPayment<'a> {
    pub period: &'a Period,
    pub bank: i64,
    pub date: &'a str,
    pub number: &'a str,
    pub challan: &'a str,
    /// Interest and late fee, and the ledger they go to.
    pub extra: i64,
    pub extra_ledger: Option<i64>,
    /// Pay whole rupees and keep the difference here.
    pub round_off: Option<i64>,
}

#[derive(Debug, Clone, Copy)]
pub struct Paid {
    pub voucher: i64,
    pub from_credit: i64,
    pub cash: i64,
}

pub(crate) fn mark_blocked(
    conn: &Connection,
    company: i64,
    voucher: i64,
    blocked: bool,
) -> Result<()> {
    if blocked {
        conn.change(
            "INSERT INTO gst_blocked(voucher_id, company_id) VALUES (?1, ?2) ON CONFLICT DO NOTHING",
            params![voucher, company],
        )?;
    } else {
        conn.change("DELETE FROM gst_blocked WHERE voucher_id = ?1", [voucher])?;
    }
    Ok(())
}

impl Store {
    pub(crate) fn is_blocked_credit(&self, voucher: i64) -> Result<bool> {
        Ok(self
            .conn
            .prepare_cached("SELECT 1 FROM gst_blocked WHERE voucher_id = ?1")?
            .exists([voucher])?)
    }

    pub fn credit_changes(&self, company: i64, from: &str, to: &str) -> Result<CreditChanges> {
        let mut statement = self.conn.prepare_cached(
            "SELECT c.kind, SUM(c.igst), SUM(c.cgst), SUM(c.sgst), SUM(c.cess)
             FROM gst_credit_changes c JOIN vouchers v ON v.id = c.voucher_id
             WHERE c.company_id = ?1 AND v.date BETWEEN ?2 AND ?3
               AND NOT EXISTS(SELECT 1 FROM voucher_reversals r WHERE r.original_voucher_id = v.id)
               AND COALESCE((SELECT registration_id FROM voucher_registrations WHERE voucher_id = v.id), 0) = ?4
             GROUP BY c.kind",
        )?;
        let mut changes = CreditChanges::default();
        let mut rows = statement.query(params![company, from, to, self.current_registration()])?;
        while let Some(r) = rows.next()? {
            let slot = match r.get::<_, String>(0)?.as_str() {
                "rules" => &mut changes.rules,
                "other" => &mut changes.other,
                _ => &mut changes.reclaimed,
            };
            *slot = TaxTotals {
                igst: r.get(1)?,
                cgst: r.get(2)?,
                sgst: r.get(3)?,
                cess: r.get(4)?,
            };
        }
        Ok(changes)
    }

    /// Give credit back to the government, or take it again, with a journal
    /// against an expense ledger. Returns the voucher.
    #[allow(clippy::too_many_arguments)]
    pub fn change_credit(
        &mut self,
        company: i64,
        kind: &str,
        tax: TaxTotals,
        ledger: i64,
        date: &str,
        number: &str,
        narration: &str,
    ) -> Result<i64> {
        let date = parse_date(date)?.to_string();
        let amounts = by_head(tax);
        if amounts.iter().any(|amount| *amount < 0) || amounts == [0; 4] {
            return Err(Error::Validation("Give the credit by tax".into()));
        }
        // Taken again, the credit is an asset once more.
        let sign = if kind == "reclaimed" { 1 } else { -1 };
        let book = TaxBook::load(&self.conn, company)?;
        let mut postings = vec![Posting {
            ledger_id: ledger,
            amount: -sign * amounts.iter().sum::<i64>(),
        }];
        for (head, amount) in HEADS.into_iter().zip(amounts) {
            if amount != 0 {
                postings.push(Posting {
                    ledger_id: book.tax_ledger(head, false, 0)?,
                    amount: sign * amount,
                });
            }
        }
        let tx = self.conn.transaction()?;
        let voucher = insert_voucher_draft(
            &tx,
            company,
            VoucherDraft {
                kind: VoucherKind::Journal,
                reference: number,
                date: &date,
                narration,
                postings: &postings,
                party_lines: &[],
            },
        )?;
        tx.change(
            "INSERT INTO gst_credit_changes(company_id, voucher_id, kind, igst, cgst, sgst, cess)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![company, voucher, kind, tax.igst, tax.cgst, tax.sgst, tax.cess],
        )?;
        tx.commit()?;
        Ok(voucher)
    }

    /// The voucher that paid a period's tax.
    pub fn gst_payment(&self, company: i64, period: &Period) -> Result<Option<(i64, String)>> {
        Ok(self
            .conn
            .read_row(
                "SELECT v.id, v.reference FROM gst_payments p JOIN vouchers v ON v.id = p.voucher_id
                 WHERE p.company_id = ?1 AND p.from_date <= ?3 AND p.to_date >= ?2
                   AND NOT EXISTS(SELECT 1 FROM voucher_reversals r WHERE r.original_voucher_id = v.id)
                   AND COALESCE((SELECT registration_id FROM voucher_registrations WHERE voucher_id = v.id), 0) = ?4
                 LIMIT 1",
                params![company, period.from, period.to, self.current_registration()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    /// Set a period's credit off against its tax and pay the rest.
    pub fn pay_gst(&mut self, company: i64, p: &GstPayment<'_>) -> Result<Paid> {
        let date = parse_date(p.date)?.to_string();
        if date < p.period.to {
            return Err(Error::Validation(
                "The tax is paid after the period has ended".into(),
            ));
        }
        if let Some((_, number)) = self.gst_payment(company, p.period)? {
            return Err(Error::Validation(format!(
                "Voucher {number} already pays this period. Delete it to pay again"
            )));
        }
        if !self.reverse_charge_due(company, p.period)?.is_empty() {
            return Err(Error::Validation(
                "Post the reverse-charge tax of this period first, with gst post-reverse-charge"
                    .into(),
            ));
        }
        if self.advance_tax_to_post(company, &p.period.to)? != TaxTotals::default() {
            return Err(Error::Validation(
                "Post the tax on advances up to the end of this period first, with gst post-advances"
                    .into(),
            ));
        }
        let due = self.gstr3b(company, p.period)?;
        let payment = due.payment();
        let (covered, cash, reverse) = (
            by_head(payment.from_credit),
            by_head(payment.cash),
            by_head(due.reverse.tax),
        );
        let used = by_head(payment.credit_used);
        let mut postings: BTreeMap<i64, i64> = BTreeMap::new();
        let book = TaxBook::load(&self.conn, company)?;
        let mut paid = 0;
        for (index, head) in HEADS.into_iter().enumerate() {
            let exact = cash[index] + reverse[index];
            if exact < 0 {
                return Err(Error::Validation(
                    "The reverse charge of this period is below zero. Adjust it in a later return"
                        .into(),
                ));
            }
            let whole = if p.round_off.is_some() {
                (exact + 50) / 100 * 100
            } else {
                exact
            };
            if let (Some(ledger), true) = (p.round_off, whole != exact) {
                *postings.entry(ledger).or_default() += whole - exact;
            }
            paid += whole;
            // A company may keep one ledger for each rate, so go by balances.
            for (mut left, side) in [(covered[index] + exact, 1), (used[index], -1)] {
                for (ledger, _) in book.tax_ledgers().filter(|(_, own)| *own == head) {
                    let balance: i64 = self
                        .conn
                        .prepare_cached(
                            "SELECT COALESCE(SUM(p.amount), 0) FROM postings p JOIN vouchers v ON v.id = p.voucher_id
                             WHERE p.ledger_id = ?1 AND v.date <= ?2
                               AND COALESCE((SELECT registration_id FROM voucher_registrations WHERE voucher_id = v.id), 0) = ?3",
                        )?
                        .query_row(
                            params![ledger, p.period.to, self.current_registration()],
                            |r| r.get(0),
                        )?;
                    let take = (-balance * side).clamp(0, left);
                    *postings.entry(ledger).or_default() += take * side;
                    left -= take;
                }
                if left != 0 {
                    *postings
                        .entry(book.tax_ledger(head, side == 1, 0)?)
                        .or_default() += left * side;
                }
            }
        }
        if p.extra != 0 {
            let ledger = p.extra_ledger.ok_or_else(|| {
                Error::Validation("Give the ledger for interest and late fee".into())
            })?;
            *postings.entry(ledger).or_default() += p.extra;
        }
        let total = paid + p.extra;
        *postings.entry(p.bank).or_default() -= total;
        let postings: Vec<Posting> = postings
            .into_iter()
            .filter(|(_, amount)| *amount != 0)
            .map(|(ledger_id, amount)| Posting { ledger_id, amount })
            .collect();
        if postings.is_empty() {
            return Err(Error::Validation(
                "There is no tax to pay for this period".into(),
            ));
        }
        let challan = if total == 0 {
            p.challan.trim()
        } else {
            required(p.challan, "Challan number")?
        };
        let tx = self.conn.transaction()?;
        let voucher = insert_voucher_draft(
            &tx,
            company,
            VoucherDraft {
                kind: if total == 0 {
                    VoucherKind::Journal
                } else {
                    VoucherKind::Payment
                },
                reference: p.number,
                date: &date,
                narration: format!("GST for {} {challan}", p.period.label()).trim(),
                postings: &postings,
                party_lines: &[],
            },
        )?;
        tx.change(
            "INSERT INTO gst_payments(company_id, voucher_id, from_date, to_date, challan) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![company, voucher, p.period.from, p.period.to, challan],
        )?;
        tx.commit()?;
        Ok(Paid {
            voucher,
            from_credit: covered.iter().sum(),
            cash: total,
        })
    }
}
