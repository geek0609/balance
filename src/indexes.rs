//! Indexes that keep a large company quick, and the statistics SQLite plans with.
use crate::{sharing::Cached as _, Result, Store};
use rusqlite::{params, Connection, OptionalExtension};

const COLUMNS: &[(&str, &str)] = &[
    ("revision_postings", "revision_id"),
    ("invoice_revisions", "voucher_revision_id"),
    ("invoice_revision_lines", "revision_id"),
    ("invoice_lines", "item_id"),
    ("advance_allocations", "invoice_id"),
    ("advance_allocations", "advance_id"),
    ("advance_vouchers", "party_ledger_id"),
    ("invoice_credit_allocations", "invoice_id"),
    ("invoice_credit_allocations", "note_id"),
    ("bill_split_settlements", "invoice_id"),
    ("bill_split_advances", "invoice_id"),
    ("bill_split_credit_allocations", "invoice_id"),
    ("bill_split_note_credits", "invoice_id"),
    ("bill_note_credits", "party_ledger_id"),
    ("bank_statement_entries", "ledger_id"),
    ("bank_match_events", "voucher_id"),
    ("bank_match_events", "statement_id"),
    ("bank_clearance_events", "voucher_id"),
    ("bank_instruments", "ledger_id"),
    ("bill_references", "ledger_id"),
    ("cost_allocations", "centre_id"),
    ("cost_allocation_changes", "voucher_id"),
    ("ledger_revisions", "ledger_id"),
    ("ledger_term_revisions", "ledger_id"),
    ("opening_balances", "ledger_id"),
    ("order_lines", "item_id"),
    ("orders", "party_ledger_id"),
    ("payroll_accruals", "employee_id"),
    ("stock_batches", "item_id"),
    ("stock_journal_entries", "item_id"),
    ("stock_note_lines", "item_id"),
    ("stock_notes", "party_ledger_id"),
    ("stock_prices", "item_id"),
    ("tds_entries", "party_ledger_id"),
    ("tds_entries", "invoice_id"),
    ("tds_entries", "deposit_id"),
    ("voucher_details", "voucher_type_id"),
    ("held_voucher_lines", "ledger_id"),
];

/// The digits a voucher's number ends with, as a number.
pub(crate) const COUNT: &str =
    "CAST(substr(reference, length(rtrim(reference, '0123456789')) + 1) AS INTEGER)";

pub(crate) fn migrate(conn: &Connection) -> Result<()> {
    for (table, column) in COLUMNS {
        conn.execute_batch(&format!(
            "CREATE INDEX IF NOT EXISTS {table}_by_{column} ON {table}({column});"
        ))?;
    }
    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS vouchers_by_number ON vouchers(company_id, reference COLLATE NOCASE);
         CREATE INDEX IF NOT EXISTS vouchers_by_kind ON vouchers(company_id, kind, date, reference);",
    )?;
    conn.execute_batch(&format!(
        "CREATE INDEX IF NOT EXISTS vouchers_by_count ON vouchers(company_id, kind, {COUNT} DESC, date);"
    ))?;
    Ok(())
}

/// Refresh the statistics when the tables have grown a lot. Losing the race
/// for the file to someone else only means older statistics.
pub(crate) fn tune(conn: &Connection) {
    let _ = conn.execute_batch("PRAGMA optimize = 0x10002;");
}

impl Store {
    /// The record with exactly this name, without reading all of them.
    pub(crate) fn named(&self, table: &str, company: i64, name: &str) -> Result<Option<i64>> {
        Ok(self
            .conn
            .read_row(
                &format!("SELECT id FROM {table} WHERE company_id = ?1 AND name = ?2"),
                params![company, name.trim()],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Call after adding many records at once.
    pub(crate) fn tune(&mut self) {
        let _ = self.unrestricted(|store| {
            tune(&store.conn);
            Ok(())
        });
    }
}
