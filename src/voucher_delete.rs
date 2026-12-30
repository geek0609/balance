//! Deleting a mistaken voucher, or cancelling it and keeping its number.
//!
//! What belongs to the voucher goes with it. Anything else that refers to it
//! stops the deletion, so a new kind of link is safe until it is listed here.
use crate::sharing::Cached as _;
use crate::{Error, Result, Store, VoucherKind};
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::HashMap;

/// Links, by table and first column, whose rows are part of what they point to.
pub(crate) const OWNED: &[(&str, &str)] = &[
    ("postings", "voucher_id"),
    ("voucher_addresses", "voucher_id"),
    ("invoice_line_extras", "line_id"),
    ("bank_clearance_events", "voucher_id"),
    ("bank_instruments", "voucher_id"),
    ("bank_match_events", "voucher_id"),
    ("bill_references", "voucher_id"),
    ("interest_charges", "voucher_id"),
    ("cash_flow_voucher_rules", "voucher_id"),
    ("cost_allocations", "posting_id"),
    ("cost_allocation_changes", "voucher_id"),
    ("cost_allocation_change_lines", "change_id"),
    ("foreign_vouchers", "voucher_id"),
    ("currency_revaluations", "voucher_id"),
    ("foreign_posting_amounts", "posting_id"),
    ("gst_lines", "voucher_id"),
    ("voucher_details", "voucher_id"),
    ("voucher_revisions", "voucher_id"),
    ("revision_postings", "revision_id"),
    ("reverse_charge_postings", "journal_voucher_id"),
    ("gst_payments", "voucher_id"),
    ("gst_advances", "voucher_id"),
    ("gst_advance_postings", "voucher_id"),
    ("gst_blocked", "voucher_id"),
    ("voucher_registrations", "voucher_id"),
    ("gst_credit_changes", "voucher_id"),
    ("tds_entries", "voucher_id"),
    ("asset_depreciation", "voucher_id"),
    ("asset_sales", "voucher_id"),
    // Receipts and payments.
    ("invoice_settlements", "voucher_id"),
    ("bill_split_settlements", "settlement_id"),
    ("settlement_discounts", "voucher_id"),
    ("advance_vouchers", "voucher_id"),
    ("party_advances", "voucher_id"),
    // Credit and debit notes, with the goods sent back.
    ("invoice_credit_notes", "voucher_id"),
    ("invoice_credit_lines", "note_id"),
    ("invoice_refund_credits", "note_id"),
    ("bill_split_note_credits", "note_id"),
    ("invoice_return_lines", "voucher_id"),
    ("invoice_return_spans", "return_line_id"),
    ("order_lot_returns", "invoice_return_line_id"),
    ("stock_receipt_costs", "adjustment_id"),
    // Payroll.
    ("payroll_accruals", "voucher_id"),
    ("payroll_lines", "accrual_id"),
    ("payroll_payments", "voucher_id"),
    ("attachments", "voucher_id"),
    // Invoices.
    ("invoices", "voucher_id"),
    ("invoice_additional_taxes", "invoice_id"),
    ("invoice_adjustments", "invoice_id"),
    ("invoice_bill_splits", "invoice_id"),
    ("invoice_tax_calculations", "invoice_id"),
    ("invoice_lines", "invoice_id"),
    ("invoice_line_allocations", "line_id"),
    ("imported_invoice_tracking", "allocation_id"),
    ("invoice_order_links", "invoice_id"),
    ("invoice_order_allocations", "allocation_id"),
    ("order_lot_assignments", "invoice_allocation_id"),
    ("stock_note_invoices", "invoice_id"),
    ("stock_note_invoice_lines", "invoice_line_id"),
    ("stock_note_invoice_spans", "invoice_line_id"),
    ("invoice_revisions", "invoice_id"),
    ("invoice_revisions", "voucher_revision_id"),
    ("invoice_bill_split_revisions", "revision_id"),
    ("invoice_revision_additional_taxes", "revision_id"),
    ("invoice_revision_adjustments", "revision_id"),
    ("invoice_revision_lines", "revision_id"),
    ("invoice_revision_line_allocations", "revision_line_id"),
    ("invoice_revision_tax_calculations", "revision_id"),
];

/// Orders and stock papers that can be deleted like a voucher.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Paper {
    Order,
    Quotation,
    Note,
    Job,
    Batch,
    StockJournal,
    Adjustment,
    Transfer,
    Dispatch,
    Count,
    Production,
}

impl Paper {
    fn table(self) -> &'static str {
        match self {
            Self::Order => "orders",
            Self::Quotation => "quotations",
            Self::Note => "stock_notes",
            Self::Job => "job_orders",
            Self::Batch => "stock_batches",
            Self::StockJournal => "stock_journals",
            Self::Adjustment => "stock_adjustments",
            Self::Transfer => "stock_transfers",
            Self::Dispatch => "stock_transfer_dispatches",
            Self::Count => "stock_counts",
            Self::Production => "production_runs",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Order => "Order",
            Self::Quotation => "Quotation",
            Self::Note => "Note",
            Self::Job => "Job work order",
            Self::Batch => "Batch",
            Self::StockJournal => "Stock journal",
            Self::Adjustment => "Stock adjustment",
            Self::Transfer => "Stock transfer",
            Self::Dispatch => "Dispatch",
            Self::Count => "Stock count",
            Self::Production => "Production",
        }
    }
}

/// Links whose rows are part of a paper.
const PARTS: &[(&str, &str)] = &[
    ("order_lines", "order_id"),
    ("order_revisions", "order_id"),
    ("order_revision_lines", "revision_id"),
    ("imported_order_numbers", "order_id"),
    ("order_line_closures", "order_line_id"),
    ("order_delivery_lots", "order_line_id"),
    ("order_line_trade_defaults", "order_line_id"),
    ("stock_reservations", "order_line_id"),
    ("stock_reservation_releases", "reservation_id"),
    ("stock_reservation_expiries", "reservation_id"),
    ("quotation_lines", "quotation_id"),
    ("quotation_revisions", "replacement_id"),
    ("stock_note_lines", "note_id"),
    ("imported_stock_note_tracking", "note_line_id"),
    ("order_lot_assignments", "note_line_id"),
    ("stock_note_order_allocations", "note_line_id"),
    ("stock_note_trade_defaults", "note_line_id"),
    ("job_components", "order_id"),
    ("job_moves", "journal_id"),
    ("migration_stock_links", "journal_id"),
    ("stock_journal_entries", "journal_id"),
    ("stock_journal_allocations", "entry_id"),
    ("stock_count_lines", "stock_count_id"),
    ("production_movements", "run_id"),
    ("stock_receipt_costs", "adjustment_id"),
    ("stock_transfer_costs", "transfer_id"),
    ("stock_dispatch_costs", "dispatch_id"),
    ("order_line_godowns", "order_line_id"),
];

/// The columns of a paper's rows that name its stock movements.
const MOVEMENTS: &[(&str, &[&str])] = &[
    (
        "stock_note_lines",
        &["adjustment_id", "reversal_adjustment_id"],
    ),
    ("stock_journal_allocations", &["adjustment_id"]),
    ("stock_count_lines", &["adjustment_id"]),
    ("production_movements", &["adjustment_id"]),
];

/// Why a link stops the deletion, and what to do about it.
fn obstacle(table: &str, column: &str) -> &'static str {
    match (table, column) {
        ("bank_clearances" | "bank_matches", _) => {
            "It is cleared at the bank. Remove the clearing date or the match first"
        }
        ("invoice_settlements", _) => {
            "Money is recorded against this invoice. Delete the receipt or payment first"
        }
        ("invoice_credit_notes" | "bill_note_allocations", "invoice_id") => {
            "A credit or debit note uses this invoice. Reverse the note first"
        }
        ("advance_allocations", "advance_id") => {
            "The advance is used against an invoice. Release it first"
        }
        ("advance_allocations", _) => "An advance is used against this invoice. Release it first",
        ("tds_entries", _) => "Tax is deducted on it. Delete the deduction first",
        ("tds_deposits", _) => "It deposits deducted tax. Reverse it instead",
        ("reverse_charge_postings", _) => {
            "Its reverse-charge tax is posted. Delete that journal first"
        }
        ("voucher_reversals" | "settlement_reversals" | "invoice_reversals", _) => {
            "It is reversed or reverses another voucher. The pair stays in the books"
        }
        ("payroll_payments", "accrual_id") => "The salary is paid. Delete the payment first",
        ("invoice_credit_refunds" | "invoice_credit_allocations", _) => {
            "The credit is refunded or used on another bill. Undo that first"
        }
        ("invoice_order_links" | "invoice_order_allocations" | "stock_note_invoices", _) => {
            "It is invoiced. Delete the invoice first"
        }
        ("stock_notes" | "stock_note_order_allocations", _) => {
            "Goods are delivered or received against it. Delete the note first"
        }
        ("stock_returns" | "stock_return_lines", _) => {
            "Goods of it were returned. The return stays in the books"
        }
        ("quotation_revisions", _) => "A later quotation replaces it. Delete that one first",
        ("job_moves", _) => {
            "Goods are moved for it. Delete those stock journals first, or close the order"
        }
        ("stock_journal_reversals", _) => {
            "It is reversed or reverses another one. The pair stays in the books"
        }
        ("stock_transfer_arrivals", _) => "Some of it has arrived. Send it back instead",
        ("stock_note_lines", _) => "It belongs to a delivery or receipt note. Delete the note",
        ("stock_count_lines", _) => "It belongs to a stock count. Delete the count",
        ("stock_journal_allocations", _) => "It belongs to a stock journal. Delete the journal",
        ("production_movements", _) => "It belongs to a production. Delete the production",
        ("invoice_return_lines" | "invoice_reversal_stock", _) => {
            "It belongs to a credit or debit note. Delete the note"
        }
        ("opening_balances" | "opening_balance_clears" | "opening_bills", _) => {
            "It holds an opening balance. Change the opening balance instead"
        }
        _ => "Other records depend on it. Reverse it instead",
    }
}

pub(crate) struct Link {
    pub child: String,
    /// Child and parent columns.
    pub columns: Vec<(String, String)>,
}

impl Link {
    /// The rows that point to a row of the parent table.
    pub fn rows(&self, conn: &Connection, table: &str, row: i64) -> Result<Vec<i64>> {
        let on: Vec<String> = self
            .columns
            .iter()
            .map(|(from, to)| format!("c.\"{from}\" = p.\"{to}\""))
            .collect();
        Ok(conn
            .prepare_cached(&format!(
                "SELECT c.rowid FROM \"{table}\" p JOIN \"{}\" c ON {} WHERE p.rowid = ?1",
                self.child,
                on.join(" AND ")
            ))?
            .query_map([row], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }
}

pub(crate) fn delete_rows(conn: &Connection, rows: &[(String, i64)]) -> Result<()> {
    for (table, row) in rows.iter().rev() {
        conn.change(&format!("DELETE FROM \"{table}\" WHERE rowid = ?1"), [row])?;
    }
    Ok(())
}

pub(crate) fn links(conn: &Connection) -> Result<HashMap<String, Vec<Link>>> {
    let mut statement = conn.prepare(
        "SELECT m.name, f.id, f.\"table\", f.\"from\", COALESCE(f.\"to\", 'rowid')
         FROM sqlite_master m JOIN pragma_foreign_key_list(m.name) f
         WHERE m.type = 'table' ORDER BY m.name, f.id, f.seq",
    )?;
    let mut found: HashMap<String, Vec<Link>> = HashMap::new();
    let mut last = None;
    let mut rows = statement.query([])?;
    while let Some(r) = rows.next()? {
        let (child, id, parent): (String, i64, String) = (r.get(0)?, r.get(1)?, r.get(2)?);
        let pair = (r.get(3)?, r.get(4)?);
        let links = found.entry(parent).or_default();
        if last.as_ref() == Some(&(child.clone(), id)) {
            if let Some(link) = links.last_mut() {
                link.columns.push(pair);
            }
        } else {
            links.push(Link {
                child: child.clone(),
                columns: vec![pair],
            });
        }
        last = Some((child, id));
    }
    Ok(found)
}

pub(crate) fn collect(
    conn: &Connection,
    links: &HashMap<String, Vec<Link>>,
    owned: &[(&str, &str)],
    table: &str,
    row: i64,
    found: &mut Vec<(String, i64)>,
) -> Result<()> {
    if found.iter().any(|(name, id)| name == table && *id == row) {
        return Ok(());
    }
    found.push((table.to_owned(), row));
    for link in links.get(table).into_iter().flatten() {
        let rows = link.rows(conn, table, row)?;
        if rows.is_empty() {
            continue;
        }
        let column = link.columns[0].0.as_str();
        if !owned.contains(&(link.child.as_str(), column)) {
            // A row that is going anyway, through another of its links.
            if rows.iter().all(|id| {
                found
                    .iter()
                    .any(|(name, known)| *name == link.child && known == id)
            }) {
                continue;
            }
            return Err(Error::Validation(obstacle(&link.child, column).into()));
        }
        for id in rows {
            collect(conn, links, owned, &link.child, id, found)?;
        }
    }
    Ok(())
}

impl Store {
    /// Take a voucher out of the books. The audit log keeps what it said.
    /// With `keep_number`, the number stays used and is listed as cancelled.
    pub fn delete_voucher(&mut self, company: i64, voucher: i64, keep_number: bool) -> Result<()> {
        let tx = self.conn.transaction()?;
        let head: Option<(String, String, String, String)> = tx
            .read_row(
                "SELECT date, kind, reference, narration FROM vouchers WHERE company_id = ?1 AND id = ?2",
                params![company, voucher],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let Some((date, kind, number, narration)) = head else {
            return Err(Error::Validation("There is no such voucher".into()));
        };
        let irn: String = tx
            .read_row(
                "SELECT irn FROM voucher_details WHERE voucher_id = ?1",
                [voucher],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or_default();
        if !irn.is_empty() {
            return Err(Error::Validation(
                "It has an IRN. Cancel it on the e-invoice portal within 24 hours and clear the IRN here, or give a credit note".into(),
            ));
        }
        let own: Option<String> = tx
            .read_row(
                "SELECT t.name FROM voucher_details d JOIN voucher_types t ON t.id = d.voucher_type_id
                 WHERE d.voucher_id = ?1",
                [voucher],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(own) = &own {
            let locked: bool = tx.read_row(
                "SELECT EXISTS(SELECT 1 FROM type_locks
                 WHERE company_id = ?1 AND voucher_type = ?2 COLLATE NOCASE AND through >= ?3)",
                params![company, own, date],
                |r| r.get(0),
            )?;
            if locked {
                return Err(Error::Validation(format!(
                    "{own} vouchers of {date} are locked"
                )));
            }
        }
        let registration = crate::gst::registration_of(&tx, voucher)?;
        let party: Option<String> = tx
            .read_row(
                "SELECT l.name FROM postings p JOIN ledgers l ON l.id = p.ledger_id
                 WHERE p.voucher_id = ?1 AND p.is_party = 1 LIMIT 1",
                [voucher],
                |r| r.get(0),
            )
            .optional()?;
        let orders = tx
            .prepare(
                "SELECT DISTINCT l.order_id FROM invoice_order_links l JOIN invoices i ON i.id = l.invoice_id
                 WHERE i.voucher_id = ?1 OR i.id IN (SELECT invoice_id FROM invoice_credit_notes WHERE voucher_id = ?1)",
            )?
            .query_map([voucher], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<i64>>>()?;
        let moves_stock: bool = tx.read_row(
            "SELECT EXISTS(SELECT 1 FROM invoices WHERE voucher_id = ?1)",
            [voucher],
            |r| r.get(0),
        )?;
        // A bill below the TDS limits was only counted.
        tx.change(
            "DELETE FROM tds_entries WHERE voucher_id IS NULL
                AND invoice_id IN (SELECT id FROM invoices WHERE voucher_id = ?1)",
            [voucher],
        )?;
        // A held voucher it came from stays listed as dropped, not to be posted again.
        tx.change(
            "UPDATE held_vouchers SET voucher_id = NULL, dropped = 1 WHERE voucher_id = ?1",
            [voucher],
        )?;
        let mut found = Vec::new();
        let links = links(&tx)?;
        collect(&tx, &links, OWNED, "vouchers", voucher, &mut found)?;
        // Goods sent back are stock movements of their own.
        let mut movements = Vec::new();
        for (table, row) in &found {
            let reversed: bool = match table.as_str() {
                "invoice_credit_notes" | "payroll_accruals" | "payroll_payments" => tx.read_row(
                    &format!(
                        "SELECT reversal_voucher_id IS NOT NULL FROM {table} WHERE rowid = ?1"
                    ),
                    [row],
                    |r| r.get(0),
                )?,
                "invoice_return_lines" => {
                    movements.push(tx.read_row(
                        "SELECT adjustment_id FROM invoice_return_lines WHERE id = ?1",
                        [row],
                        |r| r.get(0),
                    )?);
                    false
                }
                _ => false,
            };
            if reversed {
                return Err(Error::Validation(obstacle("voucher_reversals", "").into()));
            }
        }
        for movement in &movements {
            collect(
                &tx,
                &links,
                OWNED,
                "stock_adjustments",
                *movement,
                &mut found,
            )?;
        }
        // The links are checked together at the end, so the order is free.
        tx.execute_batch("PRAGMA defer_foreign_keys = ON;")?;
        delete_rows(&tx, &found)?;
        if moves_stock || !movements.is_empty() {
            crate::stock_policy::check_import(&tx, company)?;
        }
        for order in orders {
            crate::stock_reservations::check_order_coverage(&tx, order)?;
        }
        if keep_number {
            let name = match own {
                Some(name) => name,
                None => crate::voucher_types::base_name(VoucherKind::parse(&kind)?).to_owned(),
            };
            tx.change(
                "INSERT INTO cancelled_vouchers(company_id, date, voucher_type, reference, party, narration, type_key, reference_key, has_source_id, registration_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 1, ?9)",
                params![
                    company,
                    date,
                    name,
                    number,
                    party.unwrap_or_default(),
                    narration,
                    name.to_lowercase(),
                    number.to_lowercase(),
                    registration
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Take a mistaken order or stock paper out of the books, with the stock
    /// it moved. What was built on it has to go first.
    pub fn delete_paper(&mut self, company: i64, paper: Paper, id: i64) -> Result<()> {
        let tx = self.conn.transaction()?;
        let table = paper.table();
        let known: bool = tx.read_row(
            &format!("SELECT EXISTS(SELECT 1 FROM {table} WHERE id = ?1 AND company_id = ?2)"),
            params![id, company],
            |r| r.get(0),
        )?;
        if !known {
            return Err(Error::Validation(format!(
                "{} not found in this company",
                paper.label()
            )));
        }
        let mut orders = Vec::new();
        match paper {
            // The quotation is open again.
            Paper::Order => {
                tx.change(
                    "UPDATE quotations SET order_id = NULL, converted_at = NULL WHERE order_id = ?1",
                    [id],
                )?;
            }
            Paper::Note => {
                orders = tx
                    .prepare_cached(
                        "SELECT order_id FROM stock_notes WHERE id = ?1 AND order_id IS NOT NULL
                         UNION SELECT a.order_id FROM stock_note_order_allocations a
                            JOIN stock_note_lines l ON l.id = a.note_line_id WHERE l.note_id = ?1",
                    )?
                    .query_map([id], |r| r.get(0))?
                    .collect::<rusqlite::Result<Vec<i64>>>()?;
            }
            _ => {}
        }
        let links = links(&tx)?;
        let mut found = Vec::new();
        collect(&tx, &links, PARTS, table, id, &mut found)?;
        let mut movements = Vec::new();
        for (table, row) in &found {
            for (_, columns) in MOVEMENTS.iter().filter(|(name, _)| name == table) {
                for column in *columns {
                    movements.extend(tx.read_row(
                        &format!("SELECT {column} FROM {table} WHERE rowid = ?1"),
                        [row],
                        |r| r.get::<_, Option<i64>>(0),
                    )?);
                }
            }
        }
        // The links are checked together at the end, so the order is free.
        tx.execute_batch("PRAGMA defer_foreign_keys = ON;")?;
        delete_rows(&tx, &found)?;
        let mut moved = Vec::new();
        for movement in &movements {
            collect(
                &tx,
                &links,
                PARTS,
                "stock_adjustments",
                *movement,
                &mut moved,
            )?;
        }
        delete_rows(&tx, &moved)?;
        if !matches!(
            paper,
            Paper::Order | Paper::Quotation | Paper::Job | Paper::Batch
        ) {
            crate::stock_policy::check_import(&tx, company)?;
        }
        for order in orders {
            crate::stock_reservations::check_order_coverage(&tx, order)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Stock entries that have no other list: adjustments, transfers,
    /// dispatches, counts and production, with what names them for deleting.
    pub fn stock_entries_table(
        &self,
        company: i64,
        period: &crate::reports::Period,
    ) -> Result<crate::tables::ReportTable> {
        use crate::tables::{ColumnKind as Column, ReportTable};
        let mut table = ReportTable::new(
            "Stock entries",
            &self.company_name(company)?,
            &period.label(),
            &[
                ("Kind", Column::Text),
                ("Id", Column::Count),
                ("Date", Column::Date),
                ("Number", Column::Text),
                ("Item", Column::Text),
                ("Quantity", Column::Quantity),
                ("Reason", Column::Text),
            ],
        );
        let mut statement = self.conn.prepare_cached(
            "SELECT 'adjustment', a.id, a.date AS day, '', i.name, a.quantity, a.reason
             FROM stock_adjustments a JOIN stock_items i ON i.id = a.item_id
             WHERE a.company_id = ?1 AND a.date BETWEEN ?2 AND ?3
               AND a.id NOT IN (SELECT adjustment_id FROM stock_note_lines WHERE adjustment_id IS NOT NULL)
               AND a.id NOT IN (SELECT reversal_adjustment_id FROM stock_note_lines WHERE reversal_adjustment_id IS NOT NULL)
               AND a.id NOT IN (SELECT adjustment_id FROM stock_journal_allocations WHERE adjustment_id IS NOT NULL)
               AND a.id NOT IN (SELECT adjustment_id FROM stock_count_lines WHERE adjustment_id IS NOT NULL)
               AND a.id NOT IN (SELECT adjustment_id FROM production_movements WHERE adjustment_id IS NOT NULL)
               AND a.id NOT IN (SELECT adjustment_id FROM stock_return_lines WHERE adjustment_id IS NOT NULL)
               AND a.id NOT IN (SELECT reversal_adjustment_id FROM stock_return_lines WHERE reversal_adjustment_id IS NOT NULL)
               AND a.id NOT IN (SELECT adjustment_id FROM invoice_return_lines WHERE adjustment_id IS NOT NULL)
               AND a.id NOT IN (SELECT reversal_adjustment_id FROM invoice_return_lines WHERE reversal_adjustment_id IS NOT NULL)
               AND a.id NOT IN (SELECT adjustment_id FROM invoice_reversal_stock WHERE adjustment_id IS NOT NULL)
             UNION ALL
             SELECT 'transfer', t.id, t.date, '', i.name, t.quantity, t.reason
             FROM stock_transfers t JOIN stock_items i ON i.id = t.item_id
             WHERE t.company_id = ?1 AND t.date BETWEEN ?2 AND ?3
             UNION ALL
             SELECT 'dispatch', t.id, t.date, t.reference, i.name, t.quantity, t.reason
             FROM stock_transfer_dispatches t JOIN stock_items i ON i.id = t.item_id
             WHERE t.company_id = ?1 AND t.date BETWEEN ?2 AND ?3
             UNION ALL
             SELECT 'count', id, date, reference, '', NULL, notes FROM stock_counts
             WHERE company_id = ?1 AND date BETWEEN ?2 AND ?3
             UNION ALL
             SELECT 'production', r.id, r.date, r.reference, i.name, NULL, r.narration
             FROM production_runs r JOIN material_revisions m ON m.id = r.revision_id
             JOIN bills_of_materials b ON b.id = m.bill_id JOIN stock_items i ON i.id = b.item_id
             WHERE r.company_id = ?1 AND r.date BETWEEN ?2 AND ?3
             ORDER BY day, 1, 2",
        )?;
        let mut rows = statement.query(params![company, period.from, period.to])?;
        while let Some(r) = rows.next()? {
            table.push(vec![
                r.get::<_, String>(0)?.into(),
                r.get::<_, i64>(1)?.into(),
                r.get::<_, String>(2)?.into(),
                r.get::<_, String>(3)?.into(),
                r.get::<_, String>(4)?.into(),
                r.get::<_, Option<i64>>(5)?.into(),
                r.get::<_, String>(6)?.into(),
            ]);
        }
        Ok(table)
    }

    /// Numbers used up by cancelled vouchers of a type.
    pub(crate) fn cancelled_numbers(
        &self,
        company: i64,
        voucher_type: &str,
        from: &str,
        to: &str,
    ) -> Result<Vec<String>> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT reference FROM cancelled_vouchers
                 WHERE company_id = ?1 AND type_key = lower(?2) AND date BETWEEN ?3 AND ?4",
            )?
            .query_map(params![company, voucher_type, from, to], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }
}
