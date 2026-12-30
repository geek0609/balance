//! What an entry screen shows beside its fields.
use crate::{inventory::InvoiceKind, parse_date, Error, Result, Store, VoucherKind};
use rusqlite::{params, OptionalExtension};

#[derive(Debug, Clone)]
pub struct RecentEntry {
    pub voucher: i64,
    pub date: String,
    pub number: String,
    pub ledger: String,
    pub amount: i64,
}

/// What a ledger owes on a day, and whose bills it can hold.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LedgerFacts {
    pub balance: i64,
    /// Sale for a customer, purchase for a supplier.
    pub party: Option<InvoiceKind>,
}

impl Store {
    /// The vouchers of a kind entered last, newest first.
    pub fn recent_entries(
        &self,
        company: i64,
        kind: VoucherKind,
        limit: u32,
    ) -> Result<Vec<RecentEntry>> {
        // The ledger that names the voucher is debited by these kinds.
        let sign = match kind {
            VoucherKind::Receipt | VoucherKind::Purchase | VoucherKind::CreditNote => 1,
            _ => -1,
        };
        let mut statement = self.conn.prepare_cached(
            "SELECT v.id, v.date, v.reference,
                    COALESCE((SELECT l.name FROM postings p JOIN ledgers l ON l.id = p.ledger_id
                              WHERE p.voucher_id = v.id ORDER BY p.amount * ?3, p.id LIMIT 1), ''),
                    COALESCE((SELECT SUM(amount) FROM postings
                              WHERE voucher_id = v.id AND amount > 0), 0)
             FROM vouchers v WHERE v.company_id = ?1 AND v.kind = ?2 ORDER BY v.id DESC LIMIT ?4",
        )?;
        let rows = statement.query_map(params![company, kind.as_str(), sign, limit], |r| {
            Ok(RecentEntry {
                voucher: r.get(0)?,
                date: r.get(1)?,
                number: r.get(2)?,
                ledger: r.get(3)?,
                amount: r.get(4)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The voucher after or before one in the order of the day book.
    pub fn voucher_beside(
        &self,
        company: i64,
        date: &str,
        voucher: i64,
        after: bool,
    ) -> Result<Option<i64>> {
        let (sign, order) = if after { (">", "ASC") } else { ("<", "DESC") };
        Ok(self
            .conn
            .prepare_cached(&format!(
                "SELECT id FROM vouchers WHERE company_id = ?1 AND (date, id) {sign} (?2, ?3)
                 AND NOT EXISTS(SELECT 1 FROM opening_balances o WHERE o.voucher_id = vouchers.id) ORDER BY date {order}, id {order} LIMIT 1"
            ))?
            .query_row(params![company, date, voucher], |r| r.get(0))
            .optional()?)
    }

    pub fn ledger_facts(&self, company: i64, ledger: i64, as_of: &str) -> Result<LedgerFacts> {
        let as_of = parse_date(as_of)?.to_string();
        let balance = self
            .conn
            .prepare_cached(
                "SELECT COALESCE(SUM(p.amount), 0) FROM postings p JOIN vouchers v ON v.id = p.voucher_id
                 WHERE p.ledger_id = ?1 AND v.company_id = ?2 AND v.date <= ?3",
            )?
            .query_row(params![ledger, company, as_of], |r| r.get(0))?;
        let group: Option<String> = self
            .conn
            .prepare_cached(
                "WITH RECURSIVE up(id, parent_id, name) AS (
                     SELECT g.id, g.parent_id, g.name FROM account_groups g
                     JOIN ledgers l ON l.group_id = g.id WHERE l.id = ?1 AND l.company_id = ?2
                     UNION SELECT g.id, g.parent_id, g.name FROM account_groups g JOIN up ON g.id = up.parent_id)
                 SELECT name FROM up WHERE name IN ('Sundry Debtors', 'Sundry Creditors')",
            )?
            .query_row(params![ledger, company], |r| r.get(0))
            .optional()?;
        Ok(LedgerFacts {
            balance,
            party: group.map(|name| match name.as_str() {
                "Sundry Debtors" => InvoiceKind::Sale,
                _ => InvoiceKind::Purchase,
            }),
        })
    }

    /// The rate and discount an item was last sold or bought at, by this
    /// party when it has had the item before.
    pub fn last_rate(
        &self,
        company: i64,
        kind: InvoiceKind,
        party: Option<i64>,
        item: i64,
    ) -> Result<Option<i64>> {
        self.conn
            .prepare_cached(
                "SELECT l.unit_price FROM invoice_lines l JOIN invoices i ON i.id = l.invoice_id
                 WHERE l.item_id = ?1 AND i.company_id = ?2 AND i.kind = ?3
                       AND l.rate_basis_quantity IS NULL AND l.unit_price > 0
                 ORDER BY i.party_ledger_id IS ?4 DESC, i.id DESC LIMIT 1",
            )?
            .query_row(params![item, company, kind.as_str(), party], |r| r.get(0))
            .optional()
            .map_err(Error::from)
    }
}
