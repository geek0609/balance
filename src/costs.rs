//! Optional cost centre allocations for income and expense postings.
use crate::sharing::Cached as _;
use crate::tables::{Cell, ColumnKind, ReportTable, RowStyle};
use crate::{parse_date, required, Category, Error, Result, Store};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use std::collections::{BTreeMap, HashMap, HashSet};

pub(crate) fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE cost_centres(
            id INTEGER PRIMARY KEY,
            company_id INTEGER NOT NULL REFERENCES companies(id),
            name TEXT NOT NULL,
            name_key TEXT NOT NULL,
            parent_id INTEGER REFERENCES cost_centres(id),
            UNIQUE(company_id, name_key)
        );
        CREATE TABLE cost_allocations(
            posting_id INTEGER NOT NULL REFERENCES postings(id),
            centre_id INTEGER NOT NULL REFERENCES cost_centres(id),
            amount INTEGER NOT NULL CHECK(amount > 0),
            PRIMARY KEY(posting_id, centre_id)
        );
        CREATE TABLE cost_allocation_changes(
            id INTEGER PRIMARY KEY,
            company_id INTEGER NOT NULL REFERENCES companies(id),
            voucher_id INTEGER NOT NULL REFERENCES vouchers(id),
            posting_at_change INTEGER NOT NULL,
            ledger_id INTEGER NOT NULL REFERENCES ledgers(id),
            posting_amount INTEGER NOT NULL,
            reason TEXT NOT NULL,
            changed_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
        );
        CREATE INDEX cost_changes_voucher ON cost_allocation_changes(company_id, voucher_id, id);
        CREATE TABLE cost_allocation_change_lines(
            change_id INTEGER NOT NULL REFERENCES cost_allocation_changes(id),
            centre_id INTEGER NOT NULL REFERENCES cost_centres(id),
            amount INTEGER NOT NULL CHECK(amount > 0),
            PRIMARY KEY(change_id, centre_id)
        );",
    )?;
    Ok(())
}

pub(crate) fn migrate_categories(conn: &Connection) -> Result<()> {
    let known: bool = conn.read_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('cost_centres') WHERE name = 'category')",
        [],
        |row| row.get(0),
    )?;
    if !known {
        conn.execute_batch(
            "ALTER TABLE cost_centres ADD COLUMN category TEXT NOT NULL DEFAULT ''",
        )?;
    }
    Ok(())
}

/// The category every centre has until it is put in another. Stored as blank.
pub const PRIMARY_CATEGORY: &str = "Primary Cost Category";

#[derive(Debug, Clone)]
pub struct CostCentre {
    pub id: i64,
    pub name: String,
    pub parent_id: Option<i64>,
    /// Blank for the primary category. Each category shares out an amount on its own.
    pub category: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CostShare {
    pub centre_id: i64,
    pub amount: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CostPosting {
    pub id: i64,
    pub voucher_id: i64,
    pub reference: String,
    pub date: String,
    pub ledger_id: i64,
    pub ledger: String,
    pub amount: i64,
}

#[derive(Debug, Clone)]
pub struct CostChange {
    pub changed_at: String,
    pub reason: String,
    pub posting_id: i64,
    pub ledger: String,
    pub posting_amount: i64,
    pub shares: Vec<CostShare>,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct CostTotals {
    pub income: i128,
    pub expenses: i128,
}
impl CostTotals {
    pub fn net(self) -> i128 {
        self.income - self.expenses
    }

    fn add_signed(&mut self, category: Category, signed: i128) {
        match category {
            Category::Income => self.income -= signed,
            Category::Expense => self.expenses += signed,
            _ => unreachable!("cost report only reads income and expense postings"),
        }
    }

    fn add(&mut self, other: Self) {
        self.income += other.income;
        self.expenses += other.expenses;
    }
}

#[derive(Debug, Clone)]
pub struct CostReportRow {
    pub centre: CostCentre,
    pub path: String,
    pub direct: CostTotals,
    pub including_children: CostTotals,
}
#[derive(Debug, Clone)]
pub struct CostReport {
    pub rows: Vec<CostReportRow>,
    /// What the primary category leaves out.
    pub unallocated: CostTotals,
    /// What each other category leaves out.
    pub others: Vec<(String, CostTotals)>,
    pub total: CostTotals,
}

const COST_POSTINGS: &str =
    "SELECT p.id, v.id, v.reference, v.date, l.id, l.name, p.amount
     FROM postings p JOIN vouchers v ON v.id = p.voucher_id
     JOIN ledgers l ON l.id = p.ledger_id AND l.company_id = v.company_id
     WHERE v.company_id = ?1 AND l.category IN ('Income', 'Expense')
        AND NOT EXISTS(SELECT 1 FROM opening_balances b WHERE b.voucher_id = v.id)
        AND NOT EXISTS(SELECT 1 FROM opening_balance_clears c WHERE v.id IN (c.original_voucher_id, c.clearing_voucher_id))";

/// How a category is saved: blank for the primary one, otherwise as first written.
pub(crate) fn stored_category(conn: &Connection, company: i64, name: &str) -> Result<String> {
    let name = name.trim();
    if name.is_empty() || name.eq_ignore_ascii_case(PRIMARY_CATEGORY) {
        return Ok(String::new());
    }
    Ok(conn
        .read_row(
            "SELECT category FROM cost_centres WHERE company_id = ?1 AND lower(category) = ?2 LIMIT 1",
            params![company, name.to_lowercase()],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or_else(|| name.to_owned()))
}

fn read_posting(row: &rusqlite::Row<'_>) -> rusqlite::Result<CostPosting> {
    Ok(CostPosting {
        id: row.get(0)?,
        voucher_id: row.get(1)?,
        reference: row.get(2)?,
        date: row.get(3)?,
        ledger_id: row.get(4)?,
        ledger: row.get(5)?,
        amount: row.get(6)?,
    })
}

fn posting(conn: &Connection, company: i64, id: i64) -> Result<CostPosting> {
    let sql = format!("{COST_POSTINGS} AND p.id = ?2");
    conn.read_row(&sql, params![company, id], read_posting)
        .optional()?
        .ok_or_else(|| {
            Error::Validation("Income or expense posting not found in this company".into())
        })
}

fn allocation(conn: &Connection, posting: i64) -> Result<Vec<CostShare>> {
    let mut stmt = conn.prepare_cached(
        "SELECT centre_id, amount FROM cost_allocations WHERE posting_id = ?1 ORDER BY centre_id",
    )?;
    let rows = stmt.query_map([posting], |row| {
        Ok(CostShare {
            centre_id: row.get(0)?,
            amount: row.get(1)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

fn write_allocation(
    conn: &Connection,
    company: i64,
    posting: &CostPosting,
    shares: &[CostShare],
    reason: &str,
) -> Result<()> {
    conn.change(
        "DELETE FROM cost_allocations WHERE posting_id = ?1",
        [posting.id],
    )?;
    conn.change(
        "INSERT INTO cost_allocation_changes(company_id, voucher_id, posting_at_change, ledger_id, posting_amount, reason)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![company, posting.voucher_id, posting.id, posting.ledger_id, posting.amount, reason],
    )?;
    let change = conn.last_insert_rowid();
    for share in shares {
        conn.change(
            "INSERT INTO cost_allocations(posting_id, centre_id, amount) VALUES (?1, ?2, ?3)",
            params![posting.id, share.centre_id, share.amount],
        )?;
        conn.change(
            "INSERT INTO cost_allocation_change_lines(change_id, centre_id, amount) VALUES (?1, ?2, ?3)",
            params![change, share.centre_id, share.amount],
        )?;
    }
    Ok(())
}

pub(crate) fn copy_reversal_allocation(
    conn: &Connection,
    company: i64,
    original: i64,
    reversal: i64,
) -> Result<()> {
    let shares = allocation(conn, original)?;
    if !shares.is_empty() {
        let target = posting(conn, company, reversal)?;
        write_allocation(
            conn,
            company,
            &target,
            &shares,
            "Carried forward from the reversed posting",
        )?;
    }
    Ok(())
}

/// The cost shares of a voucher whose lines are about to be written again.
pub(crate) fn take_allocations(
    conn: &Connection,
    company: i64,
    voucher: i64,
) -> Result<Vec<(i64, i64, Vec<CostShare>)>> {
    let mut statement = conn.prepare_cached(
        "SELECT p.id, p.ledger_id, p.amount FROM postings p
         WHERE p.voucher_id = ?1 AND EXISTS(SELECT 1 FROM cost_allocations a WHERE a.posting_id = p.id) ORDER BY p.id",
    )?;
    let lines: Vec<(i64, i64, i64)> = statement
        .query_map([voucher], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut taken = Vec::new();
    for (id, ledger, amount) in lines {
        let shares = allocation(conn, id)?;
        write_allocation(
            conn,
            company,
            &posting(conn, company, id)?,
            &[],
            "Voucher edited",
        )?;
        taken.push((ledger, amount, shares));
    }
    Ok(taken)
}

/// Share the new lines out as the old ones of the same ledger were.
pub(crate) fn give_allocations(
    conn: &Connection,
    company: i64,
    voucher: i64,
    taken: &[(i64, i64, Vec<CostShare>)],
) -> Result<()> {
    let mut used = HashSet::new();
    for (ledger, before, shares) in taken {
        let mut statement = conn.prepare_cached(
            "SELECT id, amount FROM postings WHERE voucher_id = ?1 AND ledger_id = ?2 ORDER BY amount <> ?3, id",
        )?;
        let lines: Vec<(i64, i64)> = statement
            .query_map(params![voucher, ledger, before], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        let Some((id, now)) = lines
            .into_iter()
            .find(|(id, now)| now.signum() == before.signum() && !used.contains(id))
        else {
            continue;
        };
        used.insert(id);
        let mut shares = shares.clone();
        if now != *before {
            // What rounding leaves goes to the largest share of each category.
            let mut categories = BTreeMap::<String, Vec<usize>>::new();
            for (at, share) in shares.iter().enumerate() {
                let category = conn.read_row(
                    "SELECT category FROM cost_centres WHERE id = ?1",
                    [share.centre_id],
                    |row| row.get(0),
                )?;
                categories.entry(category).or_default().push(at);
            }
            for places in categories.values() {
                let scale = |amount: i64| {
                    i64::try_from(i128::from(amount) * i128::from(now) / i128::from(*before))
                        .unwrap_or(0)
                };
                let whole: i64 = places.iter().map(|at| shares[*at].amount).sum();
                let wanted = scale(whole);
                for at in places {
                    shares[*at].amount = scale(shares[*at].amount);
                }
                let left = wanted - places.iter().map(|at| shares[*at].amount).sum::<i64>();
                if let Some(at) = places.iter().max_by_key(|at| shares[**at].amount.abs()) {
                    shares[*at].amount += left;
                }
            }
            shares.retain(|share| share.amount != 0);
        }
        write_allocation(
            conn,
            company,
            &posting(conn, company, id)?,
            &shares,
            "Kept when the voucher was edited",
        )?;
    }
    Ok(())
}

impl Store {
    pub fn create_cost_centre(
        &mut self,
        company: i64,
        name: &str,
        parent: Option<i64>,
    ) -> Result<i64> {
        self.create_cost_centre_in(company, name, parent, None)
    }

    /// Create a centre in a category. Without one it takes its parent's.
    pub fn create_cost_centre_in(
        &mut self,
        company: i64,
        name: &str,
        parent: Option<i64>,
        category: Option<&str>,
    ) -> Result<i64> {
        let name = required(name, "Cost centre name")?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut wanted = category
            .map(|name| stored_category(&tx, company, name))
            .transpose()?;
        if let Some(parent) = parent {
            let above: String = tx
                .read_row(
                    "SELECT category FROM cost_centres WHERE id = ?1 AND company_id = ?2",
                    params![parent, company],
                    |row| row.get(0),
                )
                .optional()?
                .ok_or_else(|| {
                    Error::Validation("Parent cost centre not found in this company".into())
                })?;
            if wanted.as_ref().is_some_and(|name| *name != above) {
                return Err(Error::Validation(
                    "A cost centre must be in the same category as the one it is under".into(),
                ));
            }
            wanted = Some(above);
        }
        let wrote = tx.change(
            "INSERT INTO cost_centres(company_id, name, name_key, parent_id, category) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(company_id, name_key) DO NOTHING",
            params![company, name, name.to_lowercase(), parent, wanted.unwrap_or_default()],
        )?;
        if wrote == 0 {
            return Err(Error::Validation("Cost centre name already exists".into()));
        }
        let id = tx.last_insert_rowid();
        tx.commit()?;
        Ok(id)
    }

    pub fn cost_centres(&self, company: i64) -> Result<Vec<CostCentre>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, name, parent_id, category FROM cost_centres WHERE company_id = ?1 ORDER BY name, id",
        )?;
        let rows = stmt.query_map([company], |row| {
            Ok(CostCentre {
                id: row.get(0)?,
                name: row.get(1)?,
                parent_id: row.get(2)?,
                category: row.get(3)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Find the latest 100 matching income or expense postings.
    pub fn cost_postings(&self, company: i64, search: &str) -> Result<Vec<CostPosting>> {
        let mut stmt = self.conn.prepare_cached(&format!(
            "{COST_POSTINGS}
             AND (v.id = ?3 OR (?3 IS NULL AND (?2 = '' OR instr(lower(v.reference), lower(?2)) > 0
                  OR instr(lower(l.name), lower(?2)) > 0)))
             ORDER BY v.date DESC, v.id DESC, p.id LIMIT 100"
        ))?;
        let search = search.trim();
        let voucher_id = search.parse::<i64>().ok();
        let rows = stmt.query_map(params![company, search, voucher_id], read_posting)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn posting_cost_shares(&self, company: i64, id: i64) -> Result<Vec<CostShare>> {
        posting(&self.conn, company, id)?;
        allocation(&self.conn, id)
    }

    pub fn save_cost_shares(
        &mut self,
        company: i64,
        expected: &CostPosting,
        previous: &[CostShare],
        shares: &[CostShare],
        reason: &str,
    ) -> Result<()> {
        let reason = required(reason, "Reason for changing the allocation")?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current = posting(&tx, company, expected.id)?;
        let saved = allocation(&tx, expected.id)?;
        if &current != expected || saved != previous {
            return Err(Error::Validation(
                "Posting or allocation changed. Reload it before saving.".into(),
            ));
        }
        let date = parse_date(&current.date)?;
        if crate::periods::cutoff(&tx, company)?.is_some_and(|cutoff| date <= cutoff) {
            return Err(Error::Validation(
                crate::periods::LOCKED_PERIOD_MESSAGE.into(),
            ));
        }
        let reversed: bool = tx.read_row(
            "SELECT EXISTS(
                SELECT 1 FROM voucher_reversals r WHERE r.company_id = ?1 AND ?2 IN (r.original_voucher_id, r.reversal_voucher_id)
                UNION ALL
                SELECT 1 FROM invoice_reversals r JOIN invoices i ON i.id = r.invoice_id
                WHERE r.company_id = ?1 AND ?2 IN (i.voucher_id, r.reversal_voucher_id)
                UNION ALL
                SELECT 1 FROM invoice_credit_notes n WHERE n.company_id = ?1
                    AND n.reversal_voucher_id IS NOT NULL AND ?2 IN (n.voucher_id, n.reversal_voucher_id)
                UNION ALL
                SELECT 1 FROM payroll_accruals a WHERE a.company_id = ?1
                    AND a.reversal_voucher_id IS NOT NULL AND ?2 IN (a.voucher_id, a.reversal_voucher_id)
            )",
            params![company, current.voucher_id],
            |row| row.get(0),
        )?;
        if reversed {
            return Err(Error::Validation(
                "Allocations on a reversed voucher or its counter-entry are fixed".into(),
            ));
        }
        let mut used = HashSet::new();
        let mut totals = HashMap::<String, i128>::new();
        for share in shares {
            if share.amount <= 0 || !used.insert(share.centre_id) {
                return Err(Error::Validation(
                    "Use a positive amount once per cost centre".into(),
                ));
            }
            let category: String = tx
                .read_row(
                    "SELECT category FROM cost_centres WHERE id = ?1 AND company_id = ?2",
                    params![share.centre_id, company],
                    |row| row.get(0),
                )
                .optional()?
                .ok_or_else(|| Error::Validation("Cost centre not found in this company".into()))?;
            *totals.entry(category).or_default() += i128::from(share.amount);
        }
        if totals
            .values()
            .any(|total| *total > i128::from(current.amount).abs())
        {
            return Err(Error::Validation(
                "Allocations exceed the posting amount".into(),
            ));
        }
        let mut shares = shares.to_vec();
        shares.sort_by_key(|share| share.centre_id);
        if shares == saved {
            return Err(Error::Validation("The allocations have not changed".into()));
        }
        write_allocation(&tx, company, &current, &shares, reason)?;
        tx.commit()?;
        Ok(())
    }

    pub fn cost_history(&self, company: i64, voucher: i64) -> Result<Vec<CostChange>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT c.id, c.changed_at, c.reason, c.posting_at_change, l.name, c.posting_amount
             FROM cost_allocation_changes c JOIN ledgers l ON l.id = c.ledger_id
             WHERE c.company_id = ?1 AND c.voucher_id = ?2 ORDER BY c.id DESC",
        )?;
        let mut lines = self.conn.prepare_cached(
            "SELECT centre_id, amount FROM cost_allocation_change_lines WHERE change_id = ?1 ORDER BY centre_id",
        )?;
        let mut rows = stmt.query(params![company, voucher])?;
        let mut result = Vec::new();
        while let Some(row) = rows.next()? {
            let id: i64 = row.get(0)?;
            let shares = lines
                .query_map([id], |row| {
                    Ok(CostShare {
                        centre_id: row.get(0)?,
                        amount: row.get(1)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            result.push(CostChange {
                changed_at: row.get(1)?,
                reason: row.get(2)?,
                posting_id: row.get(3)?,
                ledger: row.get(4)?,
                posting_amount: row.get(5)?,
                shares,
            });
        }
        Ok(result)
    }

    /// Profit and loss with a column for each cost centre, what is not
    /// allocated, and the total.
    pub fn centre_profit_table(
        &self,
        company: i64,
        period: &crate::reports::Period,
    ) -> Result<ReportTable> {
        const MOST: usize = 36;
        let _steady = self.steady()?;
        let mut stmt = self.conn.prepare_cached(
            "SELECT c.id, p.ledger_id, SUM(a.amount * SIGN(p.amount))
             FROM cost_allocations a JOIN postings p ON p.id = a.posting_id
             JOIN vouchers v ON v.id = p.voucher_id JOIN ledgers l ON l.id = p.ledger_id
             JOIN cost_centres c ON c.id = a.centre_id
             WHERE v.company_id = ?1 AND v.date BETWEEN ?2 AND ?3
             AND l.category IN ('Income', 'Expense') GROUP BY c.id, p.ledger_id",
        )?;
        let shares = stmt
            .query_map(params![company, period.from, period.to], |r| {
                Ok(((r.get(0)?, r.get(1)?), i128::from(r.get::<_, i64>(2)?)))
            })?
            .collect::<rusqlite::Result<HashMap<(i64, i64), i128>>>()?;
        let centres: Vec<CostCentre> = self
            .cost_centres(company)?
            .into_iter()
            .filter(|centre| shares.keys().any(|(id, _)| *id == centre.id))
            .collect();
        // Each category shares out the whole amount again, so centres of two
        // categories cannot stand in one total.
        if centres
            .windows(2)
            .any(|two| two[0].category != two[1].category)
        {
            return Err(Error::Validation(
                "The cost centres are in more than one category, so they do not add up to one total. Use centre report --by ledger".into(),
            ));
        }
        if centres.len() > MOST {
            return Err(Error::Validation(format!(
                "That makes more than {MOST} cost centres. Use centre report --by ledger"
            )));
        }
        let mut columns = vec![("Particulars", ColumnKind::Text)];
        columns.extend(centres.iter().map(|c| (c.name.as_str(), ColumnKind::Money)));
        columns.push(("Not allocated", ColumnKind::Money));
        columns.push(("Total", ColumnKind::Money));
        let mut table = ReportTable::new(
            "Profit and loss by cost centre",
            &self.company_name(company)?,
            &period.label(),
            &columns,
        );
        let width = columns.len() - 1;
        let mut net = vec![0_i128; width];
        for (category, title, sign) in [("Income", "Income", -1), ("Expense", "Expenses", 1)] {
            let mut stmt = self.conn.prepare_cached(
                "SELECT l.id, l.name, SUM(p.amount) FROM postings p
                 JOIN vouchers v ON v.id = p.voucher_id JOIN ledgers l ON l.id = p.ledger_id
                 WHERE v.company_id = ?1 AND v.date BETWEEN ?2 AND ?3 AND l.category = ?4
                   AND NOT (v.date = ?2 AND EXISTS(
                    SELECT 1 FROM postings o JOIN company_controls c ON c.opening_difference_ledger_id = o.ledger_id
                    WHERE o.voucher_id = v.id AND c.company_id = v.company_id))
                 GROUP BY l.id ORDER BY l.name, l.id",
            )?;
            let mut rows = stmt.query(params![company, period.from, period.to, category])?;
            let mut sum = vec![0_i128; width];
            let mut lines = Vec::new();
            while let Some(row) = rows.next()? {
                let id: i64 = row.get(0)?;
                let total = i128::from(row.get::<_, i64>(2)?) * sign;
                let mut values: Vec<i128> = centres
                    .iter()
                    .map(|c| shares.get(&(c.id, id)).copied().unwrap_or(0) * sign)
                    .collect();
                values.push(total - values.iter().sum::<i128>());
                values.push(total);
                if values.iter().all(|value| *value == 0) {
                    continue;
                }
                for (index, value) in values.iter().enumerate() {
                    sum[index] += value;
                    net[index] -= value * sign;
                }
                lines.push((row.get::<_, String>(1)?, values, id));
            }
            let cells = |name: String, values: Vec<i128>| -> Vec<Cell> {
                std::iter::once(name.into())
                    .chain(values.into_iter().map(Cell::Number))
                    .collect()
            };
            table.push_styled(cells(title.into(), sum), RowStyle::Group, 0, None);
            for (name, values, id) in lines {
                table.push_styled(cells(name, values), RowStyle::Normal, 1, Some(id));
            }
        }
        let mut cells: Vec<Cell> = vec!["Net".into()];
        cells.extend(net.into_iter().map(Cell::Number));
        table.push_styled(cells, RowStyle::Total, 0, None);
        table.notes.push(
            "Opening and closing stock are not shared out, so they are not in this report.".into(),
        );
        Ok(table)
    }

    pub fn cost_report(
        &self,
        company: i64,
        start: Option<&str>,
        end: Option<&str>,
    ) -> Result<CostReport> {
        let start = start.map(parse_date).transpose()?;
        let end = end.map(parse_date).transpose()?;
        if matches!((start, end), (Some(start), Some(end)) if start > end) {
            return Err(Error::Validation(
                "Report start date must not follow the end date".into(),
            ));
        }
        let tx = crate::sharing::snapshot(&self.conn)?;
        let centres = self.cost_centres(company)?;
        let index: HashMap<_, _> = centres.iter().map(|centre| (centre.id, centre)).collect();
        let mut left_out: BTreeMap<&str, CostTotals> =
            BTreeMap::from([("", CostTotals::default())]);
        for centre in &centres {
            left_out.entry(centre.category.as_str()).or_default();
        }
        let mut total = CostTotals::default();
        let mut direct = HashMap::<i64, CostTotals>::new();
        {
            let mut stmt = tx.prepare_cached(
                "SELECT p.id, v.date, l.category, p.amount, a.centre_id, a.amount
                 FROM postings p JOIN vouchers v ON v.id = p.voucher_id
                 JOIN ledgers l ON l.id = p.ledger_id AND l.company_id = v.company_id
                 LEFT JOIN cost_allocations a ON a.posting_id = p.id
                 WHERE v.company_id = ?1 AND l.category IN ('Income', 'Expense')
                 ORDER BY p.id, a.centre_id",
            )?;
            let mut rows = stmt.query([company])?;
            let mut last = None;
            let mut amounts_left = HashMap::<&str, i128>::new();
            while let Some(row) = rows.next()? {
                let date = parse_date(&row.get::<_, String>(1)?)?;
                if start.is_some_and(|start| date < start) || end.is_some_and(|end| date > end) {
                    continue;
                }
                let id: i64 = row.get(0)?;
                let category = Category::parse(&row.get::<_, String>(2)?)?;
                let amount = i128::from(row.get::<_, i64>(3)?);
                if last != Some(id) {
                    last = Some(id);
                    amounts_left.clear();
                    for totals in left_out.values_mut() {
                        totals.add_signed(category, amount);
                    }
                    total.add_signed(category, amount);
                }
                if let Some(centre_id) = row.get::<_, Option<i64>>(4)? {
                    let share = i128::from(row.get::<_, i64>(5)?);
                    let wrong =
                        || Error::Validation("Saved cost allocations are inconsistent".into());
                    let group = index.get(&centre_id).ok_or_else(wrong)?.category.as_str();
                    let amount_left = amounts_left.entry(group).or_insert(amount.abs());
                    if share <= 0 || share > *amount_left {
                        return Err(wrong());
                    }
                    *amount_left -= share;
                    let signed = share * amount.signum();
                    direct
                        .entry(centre_id)
                        .or_default()
                        .add_signed(category, signed);
                    left_out
                        .entry(group)
                        .or_default()
                        .add_signed(category, -signed);
                }
            }
        }
        let mut paths = BTreeMap::new();
        let mut inclusive = HashMap::<i64, CostTotals>::new();
        for centre in &centres {
            let amounts = direct.get(&centre.id).copied().unwrap_or_default();
            let mut chain = Vec::new();
            let mut visited = HashSet::new();
            let mut next = Some(centre.id);
            while let Some(id) = next {
                let current = index
                    .get(&id)
                    .ok_or_else(|| Error::Validation("Cost centre parent is missing".into()))?;
                if !visited.insert(id) {
                    return Err(Error::Validation(
                        "Cost centre hierarchy contains a cycle".into(),
                    ));
                }
                chain.push(current.name.as_str());
                inclusive.entry(id).or_default().add(amounts);
                next = current.parent_id;
            }
            chain.reverse();
            let mut path = chain.join(" / ");
            if !centre.category.is_empty() {
                path = format!("{}: {path}", centre.category);
            }
            paths.insert(centre.id, path);
        }
        let mut rows = centres
            .iter()
            .map(|centre| CostReportRow {
                centre: centre.clone(),
                path: paths.remove(&centre.id).unwrap_or_default(),
                direct: direct.get(&centre.id).copied().unwrap_or_default(),
                including_children: inclusive.get(&centre.id).copied().unwrap_or_default(),
            })
            .collect::<Vec<_>>();
        rows.sort_by(|a, b| {
            a.path
                .cmp(&b.path)
                .then_with(|| a.centre.id.cmp(&b.centre.id))
        });
        let unallocated = left_out.remove("").unwrap_or_default();
        let others = left_out
            .into_iter()
            .map(|(name, totals)| (name.to_owned(), totals))
            .collect();
        tx.commit()?;
        Ok(CostReport {
            rows,
            unallocated,
            others,
            total,
        })
    }
}
