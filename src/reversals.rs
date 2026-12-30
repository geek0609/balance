//! Dated counter-entries for ordinary accounting vouchers.
use crate::sharing::Cached as _;
use crate::{
    check_ledgers, parse_date, required, validate_voucher, Error, Posting, Result, Store,
    VoucherKind,
};
use rusqlite::{params, Connection, OptionalExtension};

#[derive(Debug, Clone)]
pub struct VoucherReversal {
    pub original_voucher_id: i64,
    pub reversal_voucher_id: i64,
    pub date: String,
    pub reason: String,
}

impl Store {
    pub fn voucher_reversal(&self, company: i64, voucher: i64) -> Result<Option<VoucherReversal>> {
        Ok(self.conn.read_row("SELECT r.original_voucher_id, r.reversal_voucher_id, v.date, r.reason FROM voucher_reversals r JOIN vouchers v ON v.id = r.reversal_voucher_id AND v.company_id = r.company_id WHERE r.company_id = ?1 AND (r.original_voucher_id = ?2 OR r.reversal_voucher_id = ?2)", params![company, voucher], |r| Ok(VoucherReversal { original_voucher_id: r.get(0)?, reversal_voucher_id: r.get(1)?, date: r.get(2)?, reason: r.get(3)? })).optional()?)
    }

    /// Post a separate counter-entry. The original and its counter-entry cannot be edited.
    pub fn reverse_voucher(
        &mut self,
        company: i64,
        original: i64,
        date: &str,
        reference: &str,
        reason: &str,
    ) -> Result<i64> {
        let date = parse_date(date)?;
        let reference = required(reference, "Reversal reference")?;
        let reason = required(reason, "Reversal reason")?;
        let tx = self.conn.transaction()?;
        let original_date: String = tx
            .read_row(
                "SELECT date FROM vouchers WHERE company_id = ?1 AND id = ?2",
                params![company, original],
                |r| r.get(0),
            )
            .map_err(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => {
                    Error::Validation("Voucher not found in the selected company".into())
                }
                other => Error::Database(other),
            })?;
        if date < parse_date(&original_date)? {
            return Err(Error::Validation(
                "Reversal date must not precede the original voucher".into(),
            ));
        }
        let linked: bool = tx.read_row("SELECT EXISTS(SELECT 1 FROM invoices WHERE company_id = ?1 AND voucher_id = ?2 UNION ALL SELECT 1 FROM invoice_settlements WHERE company_id = ?1 AND voucher_id = ?2 UNION ALL SELECT 1 FROM settlement_reversals WHERE company_id = ?1 AND reversal_voucher_id = ?2 UNION ALL SELECT 1 FROM invoice_reversals WHERE company_id = ?1 AND reversal_voucher_id = ?2 UNION ALL SELECT 1 FROM advance_vouchers WHERE company_id = ?1 AND ?2 IN (voucher_id, reversal_voucher_id) UNION ALL SELECT 1 FROM payroll_accruals WHERE company_id = ?1 AND ?2 IN (voucher_id, reversal_voucher_id) UNION ALL SELECT 1 FROM payroll_payments WHERE company_id = ?1 AND ?2 IN (voucher_id, reversal_voucher_id) UNION ALL SELECT 1 FROM opening_balances WHERE company_id = ?1 AND voucher_id = ?2 UNION ALL SELECT 1 FROM voucher_reversals WHERE company_id = ?1 AND (original_voucher_id = ?2 OR reversal_voucher_id = ?2) UNION ALL SELECT 1 FROM opening_balance_clears WHERE company_id = ?1 AND (original_voucher_id = ?2 OR clearing_voucher_id = ?2))", params![company, original], |r| r.get(0))?;
        if linked || crate::invoice_credits::is_linked_voucher(&tx, company, original)? {
            return Err(Error::Validation(
                "Linked or already reversed vouchers cannot be reversed here".into(),
            ));
        }
        crate::bill_note_credits::check_reversal(&tx, company, original, date)?;
        let date_text = date.to_string();
        let reversed = counter_postings(&tx, company, original, &date_text)?;
        tx.change("INSERT INTO vouchers(company_id, kind, reference, date, narration) VALUES (?1, ?2, ?3, ?4, ?5)", params![company, VoucherKind::Journal.as_str(), reference, date_text, format!("Reversal of voucher {original}: {reason}")])?;
        let reversal = tx.last_insert_rowid();
        write_counter_postings(&tx, company, original, reversal, &reversed)?;
        // Bills it settled are open again, and bills it started are closed.
        tx.change(
            "INSERT INTO bill_references(company_id, voucher_id, ledger_id, kind, name, amount)
             SELECT company_id, ?1, ledger_id, CASE kind WHEN 'On Account' THEN kind ELSE 'Agst Ref' END, name, -amount
             FROM bill_references WHERE company_id = ?2 AND voucher_id = ?3",
            params![reversal, company, original],
        )?;
        let orders =
            crate::invoice_returns::reverse_movements(&tx, company, original, date, reason)?;
        tx.change("INSERT INTO voucher_reversals(company_id, original_voucher_id, reversal_voucher_id, reason) VALUES (?1, ?2, ?3, ?4)", params![company, original, reversal, reason])?;
        for order in orders {
            crate::stock_reservations::check_order_coverage(&tx, order)?;
        }
        tx.commit()?;
        Ok(reversal)
    }
}

pub(crate) fn counter_postings(
    conn: &Connection,
    company: i64,
    original: i64,
    date: &str,
) -> Result<Vec<Posting>> {
    let reversed = checked_counter_postings(conn, company, original, date)?;
    crate::opening::check_no_control_postings(conn, company, &reversed)?;
    Ok(reversed)
}

pub(crate) fn checked_counter_postings(
    conn: &Connection,
    company: i64,
    original: i64,
    date: &str,
) -> Result<Vec<Posting>> {
    let mut stmt = conn.prepare_cached(
        "SELECT ledger_id, amount FROM postings WHERE voucher_id = ?1 ORDER BY id",
    )?;
    let postings = stmt
        .query_map([original], |r| {
            Ok(Posting {
                ledger_id: r.get(0)?,
                amount: r.get(1)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(stmt);
    let reversed = postings
        .into_iter()
        .map(|p| {
            Ok(Posting {
                ledger_id: p.ledger_id,
                amount: p
                    .amount
                    .checked_neg()
                    .ok_or_else(|| Error::Validation("Posting amount cannot be reversed".into()))?,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    validate_voucher(date, &reversed)?;
    check_ledgers(conn, company, &reversed)?;
    Ok(reversed)
}

pub(crate) fn write_counter_postings(
    conn: &Connection,
    company: i64,
    original: i64,
    reversal: i64,
    counters: &[Posting],
) -> Result<()> {
    let mut stmt =
        conn.prepare_cached("SELECT id, is_party FROM postings WHERE voucher_id = ?1 ORDER BY id")?;
    let originals = stmt
        .query_map([original], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, bool>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if originals.len() != counters.len() {
        return Err(Error::Validation(
            "Original postings changed during reversal".into(),
        ));
    }
    for ((source_id, is_party), posting) in originals.into_iter().zip(counters) {
        conn.change(
            "INSERT INTO postings(voucher_id, ledger_id, amount, is_party) VALUES (?1, ?2, ?3, ?4)",
            params![reversal, posting.ledger_id, posting.amount, is_party],
        )?;
        crate::costs::copy_reversal_allocation(conn, company, source_id, conn.last_insert_rowid())?;
    }
    crate::currencies::copy_foreign_reversal(conn, company, original, reversal)
}
