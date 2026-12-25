//! Choosing invoices, and reading the rows around them without a query for each.
use crate::{Result, Store};
use rusqlite::{types::Value, Connection};
use std::collections::HashSet;

/// Which invoices to read. The default keeps every invoice of the company.
#[derive(Debug, Clone, Copy, Default)]
pub struct InvoiceFilter<'a> {
    pub id: Option<i64>,
    pub voucher: Option<i64>,
    pub party: Option<i64>,
    /// The number, ignoring letter case.
    pub reference: Option<&'a str>,
    pub from: Option<&'a str>,
    pub to: Option<&'a str>,
    /// Leave the lines out, as when only the totals matter.
    pub brief: bool,
}

impl InvoiceFilter<'_> {
    /// Conditions on invoices `i` and vouchers `v`, with their values.
    pub(crate) fn scope(&self, company: i64) -> (String, Vec<Value>) {
        let mut scope = "i.company_id = ?1".to_owned();
        let mut values = vec![Value::from(company)];
        let mut add = |condition: &str, value: Value| {
            values.push(value);
            scope.push_str(&format!(" AND {condition} ?{}", values.len()));
        };
        if let Some(id) = self.id {
            add("i.id =", id.into());
        }
        if let Some(voucher) = self.voucher {
            add("i.voucher_id =", voucher.into());
        }
        if let Some(party) = self.party {
            add("i.party_ledger_id =", party.into());
        }
        if let Some(reference) = self.reference {
            add("v.reference COLLATE NOCASE =", reference.to_owned().into());
        }
        if let Some(from) = self.from {
            add("v.date >=", from.to_owned().into());
        }
        if let Some(to) = self.to {
            add("v.date <=", to.to_owned().into());
        }
        (scope, values)
    }
    fn is_narrow(&self) -> bool {
        self.id.is_some() || self.voucher.is_some() || self.reference.is_some()
    }
}

impl Store {
    /// Every invoice's id and number, newest first, for choosing one.
    pub fn invoice_numbers(&self, company: i64) -> Result<Vec<(i64, String)>> {
        let mut statement = self.conn.prepare_cached(
            "SELECT i.id, v.reference FROM invoices i JOIN vouchers v ON v.id = i.voucher_id
             WHERE i.company_id = ?1 ORDER BY v.date DESC, i.id DESC",
        )?;
        let rows = statement.query_map([company], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum Link {
    Opening,
    Adjustment,
    Settlement,
    Reversal,
    /// Advances, credit notes and returns applied to the invoice.
    Allocation,
    /// Orders and stock notes.
    Document,
    Split,
    TaxCalculation,
}

const LINKS: [&str; 8] = [
    "SELECT invoice_id FROM opening_bills",
    "SELECT invoice_id FROM invoice_adjustments",
    "SELECT invoice_id FROM invoice_settlements",
    "SELECT invoice_id FROM invoice_reversals",
    "SELECT invoice_id FROM advance_allocations
     UNION ALL SELECT invoice_id FROM invoice_credit_notes
     UNION ALL SELECT invoice_id FROM invoice_credit_allocations
     UNION ALL SELECT invoice_id FROM bill_note_allocations
     UNION ALL SELECT invoice_id FROM bill_note_credit_applications
     UNION ALL SELECT l.invoice_id FROM invoice_return_lines r
        JOIN invoice_line_allocations a ON a.id = r.allocation_id JOIN invoice_lines l ON l.id = a.line_id",
    "SELECT invoice_id FROM invoice_order_links
     UNION ALL SELECT invoice_id FROM invoice_order_sources
     UNION ALL SELECT invoice_id FROM stock_note_invoices
     UNION ALL SELECT l.invoice_id FROM invoice_stock_links s
        JOIN invoice_line_allocations a ON a.id = s.invoice_allocation_id JOIN invoice_lines l ON l.id = a.line_id",
    "SELECT invoice_id FROM invoice_bill_splits",
    "SELECT invoice_id FROM invoice_tax_calculations",
];

/// The invoices that have rows of each kind. Most have none, so reading many
/// invoices need not look them up one at a time.
pub(crate) struct Linked(Option<Vec<HashSet<i64>>>);

impl Linked {
    pub(crate) fn load(conn: &Connection, filter: &InvoiceFilter<'_>) -> Result<Self> {
        if filter.is_narrow() {
            return Ok(Self(None));
        }
        let sets = LINKS
            .iter()
            .map(|sql| {
                // One party has few of the invoices.
                let sql = match filter.party {
                    Some(_) => format!(
                        "SELECT invoice_id FROM ({sql}) WHERE invoice_id IN (
                         SELECT id FROM invoices WHERE party_ledger_id = ?1
                         AND company_id = (SELECT company_id FROM ledgers WHERE id = ?1))"
                    ),
                    None => (*sql).to_owned(),
                };
                conn.prepare_cached(&sql)?
                    .query_map(rusqlite::params_from_iter(filter.party), |r| r.get(0))?
                    .collect::<rusqlite::Result<HashSet<i64>>>()
            })
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(Self(Some(sets)))
    }
    pub(crate) fn has(&self, link: Link, invoice: i64) -> bool {
        self.0
            .as_ref()
            .is_none_or(|sets| sets[link as usize].contains(&invoice))
    }
}
