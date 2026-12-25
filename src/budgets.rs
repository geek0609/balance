//! Versioned income and expense budgets with actuals from saved postings.
use crate::inventory::ledger_category;
use crate::sharing::Cached as _;
use crate::{parse_date, required, Category, Error, Result, Store};
use chrono::NaiveDate;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use std::collections::{HashMap, HashSet};

pub(crate) fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE financial_budgets(
            id INTEGER PRIMARY KEY,
            company_id INTEGER NOT NULL REFERENCES companies(id),
            name TEXT NOT NULL,
            name_key TEXT NOT NULL,
            UNIQUE(company_id, name_key)
        );
        CREATE TABLE budget_versions(
            id INTEGER PRIMARY KEY,
            budget_id INTEGER NOT NULL REFERENCES financial_budgets(id),
            start_date TEXT NOT NULL,
            end_date TEXT NOT NULL,
            centre_id INTEGER REFERENCES cost_centres(id),
            include_children INTEGER NOT NULL CHECK(include_children IN (0, 1)),
            reason TEXT NOT NULL,
            recorded_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
            CHECK(centre_id IS NOT NULL OR include_children = 0)
        );
        CREATE INDEX budget_versions_budget ON budget_versions(budget_id, id);
        CREATE TABLE budget_targets(
            version_id INTEGER NOT NULL REFERENCES budget_versions(id),
            ledger_id INTEGER NOT NULL REFERENCES ledgers(id),
            amount INTEGER NOT NULL CHECK(amount >= 0),
            PRIMARY KEY(version_id, ledger_id)
        );",
    )?;
    Ok(())
}

pub(crate) const GROUP_TABLES: &[&str] = &["budget_group_targets"];

pub(crate) fn migrate_groups(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS budget_group_targets(
            version_id INTEGER NOT NULL REFERENCES budget_versions(id),
            group_id INTEGER NOT NULL REFERENCES account_groups(id),
            amount INTEGER NOT NULL CHECK(amount >= 0),
            PRIMARY KEY(version_id, group_id)
        );",
    )?;
    Ok(())
}

/// A planned amount for a group with everything under it.
#[derive(Debug, Clone, Copy)]
pub struct GroupTarget {
    pub group_id: i64,
    pub amount: i64,
}

#[derive(Debug, Clone, Copy)]
pub struct BudgetTarget {
    pub ledger_id: i64,
    pub amount: i64,
}

#[derive(Debug, Clone)]
pub struct BudgetDraft {
    pub name: String,
    pub start_date: String,
    pub end_date: String,
    pub centre_id: Option<i64>,
    pub include_children: bool,
    pub reason: String,
    pub targets: Vec<BudgetTarget>,
    pub groups: Vec<GroupTarget>,
}

#[derive(Debug, Clone)]
pub struct BudgetVersion {
    pub id: i64,
    pub name: String,
    pub start_date: String,
    pub end_date: String,
    pub centre_id: Option<i64>,
    pub centre: Option<String>,
    pub include_children: bool,
    pub reason: String,
    pub recorded_at: String,
    pub latest: bool,
}
impl BudgetVersion {
    pub fn scope_label(&self) -> String {
        match &self.centre {
            Some(name) if self.include_children => format!("{name} and subcentres"),
            Some(name) => name.clone(),
            None => "Company".into(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct BudgetReportRow {
    /// The group's id on the row of a group.
    pub ledger_id: i64,
    pub ledger: String,
    pub group: bool,
    pub category: Category,
    pub planned: Option<i64>,
    pub actual: i128,
}
impl BudgetReportRow {
    pub fn favourable_variance(&self) -> i128 {
        let planned = i128::from(self.planned.unwrap_or(0));
        match self.category {
            Category::Income => self.actual - planned,
            Category::Expense => planned - self.actual,
            _ => 0,
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct BudgetTotals {
    pub income: i128,
    pub expenses: i128,
}
impl BudgetTotals {
    pub fn net(self) -> i128 {
        self.income - self.expenses
    }

    fn add(&mut self, category: Category, amount: i128) {
        if category == Category::Income {
            self.income += amount;
        } else {
            self.expenses += amount;
        }
    }
}

#[derive(Debug, Clone)]
pub struct BudgetReport {
    pub version: BudgetVersion,
    pub rows: Vec<BudgetReportRow>,
    pub planned: BudgetTotals,
    pub actual: BudgetTotals,
}

const VERSIONS: &str =
    "SELECT v.id, b.name, v.start_date, v.end_date, v.centre_id, c.name, v.include_children,
            v.reason, v.recorded_at,
            NOT EXISTS(SELECT 1 FROM budget_versions newer WHERE newer.budget_id = b.id AND newer.id > v.id)
     FROM budget_versions v JOIN financial_budgets b ON b.id = v.budget_id
     LEFT JOIN cost_centres c ON c.id = v.centre_id AND c.company_id = b.company_id
     WHERE b.company_id = ?1";

fn read_version(row: &rusqlite::Row<'_>) -> rusqlite::Result<BudgetVersion> {
    Ok(BudgetVersion {
        id: row.get(0)?,
        name: row.get(1)?,
        start_date: row.get(2)?,
        end_date: row.get(3)?,
        centre_id: row.get(4)?,
        centre: row.get(5)?,
        include_children: row.get(6)?,
        reason: row.get(7)?,
        recorded_at: row.get(8)?,
        latest: row.get(9)?,
    })
}

fn checked_dates(from: &str, to: &str) -> Result<(NaiveDate, NaiveDate)> {
    let from = parse_date(from)?;
    let to = parse_date(to)?;
    if from > to {
        return Err(Error::Validation(
            "Budget start date cannot follow its end date".into(),
        ));
    }
    Ok((from, to))
}

fn actual_amounts(
    conn: &Connection,
    company: i64,
    scope: &BudgetVersion,
) -> Result<HashMap<i64, i128>> {
    let (from, to) = checked_dates(&scope.start_date, &scope.end_date)?;
    let whole_company = "SELECT p.ledger_id, v.date, p.amount
        FROM postings p JOIN vouchers v ON v.id = p.voucher_id
        JOIN ledgers l ON l.id = p.ledger_id AND l.company_id = v.company_id
        WHERE v.company_id = ?1 AND l.category IN ('Income','Expense')";
    let centre_only = "WITH RECURSIVE scoped(id) AS (
            SELECT ?2 AS id
            UNION
            SELECT c.id FROM cost_centres c JOIN scoped s ON s.id = c.parent_id
            WHERE c.company_id = ?1 AND ?3
        )
        SELECT p.ledger_id, v.date, CASE WHEN p.amount < 0 THEN -a.amount ELSE a.amount END
        FROM cost_allocations a JOIN scoped s ON s.id = a.centre_id
        JOIN postings p ON p.id = a.posting_id
        JOIN vouchers v ON v.id = p.voucher_id
        JOIN ledgers l ON l.id = p.ledger_id AND l.company_id = v.company_id
        WHERE v.company_id = ?1 AND l.category IN ('Income','Expense')";
    let mut stmt = conn.prepare_cached(if scope.centre_id.is_some() {
        centre_only
    } else {
        whole_company
    })?;
    let mut rows = if let Some(centre) = scope.centre_id {
        if scope.centre.is_none() {
            return Err(Error::Validation(
                "Budget cost centre is missing or belongs to another company".into(),
            ));
        }
        stmt.query(params![company, centre, scope.include_children])?
    } else {
        stmt.query([company])?
    };
    let mut amounts = HashMap::<i64, i128>::new();
    while let Some(row) = rows.next()? {
        let date = parse_date(&row.get::<_, String>(1)?)?;
        if date >= from && date <= to {
            *amounts.entry(row.get(0)?).or_default() += i128::from(row.get::<_, i64>(2)?);
        }
    }
    Ok(amounts)
}

/// Rows of the budgeted groups, whether each counts in the totals (not when a
/// group above it is budgeted too), and all groups at or under a budgeted one.
fn group_rows(
    conn: &Connection,
    company: i64,
    version: i64,
    actuals: &HashMap<i64, i128>,
) -> Result<(Vec<(BudgetReportRow, bool)>, HashSet<i64>)> {
    let mut stmt = conn.prepare_cached(
        "WITH RECURSIVE under(top, id) AS (
            SELECT group_id, group_id FROM budget_group_targets WHERE version_id = ?2
            UNION
            SELECT u.top, g.id FROM account_groups g JOIN under u ON g.parent_id = u.id
         )
         SELECT u.top, u.id, l.id FROM under u
         LEFT JOIN ledgers l ON l.group_id = u.id AND l.company_id = ?1",
    )?;
    let mut sums = HashMap::<i64, i128>::new();
    let (mut covered, mut nested) = (HashSet::new(), HashSet::new());
    let mut rows = stmt.query(params![company, version])?;
    while let Some(row) = rows.next()? {
        let (top, group): (i64, i64) = (row.get(0)?, row.get(1)?);
        covered.insert(group);
        if top != group {
            nested.insert(group);
        }
        let ledger: Option<i64> = row.get(2)?;
        *sums.entry(top).or_default() += ledger.and_then(|id| actuals.get(&id)).unwrap_or(&0);
    }
    let mut stmt = conn.prepare_cached(
        "SELECT g.id, g.name, g.category, t.amount FROM budget_group_targets t
         JOIN account_groups g ON g.id = t.group_id
         WHERE t.version_id = ?1 AND g.company_id = ?2 ORDER BY g.name, g.id",
    )?;
    let mut rows = stmt.query(params![version, company])?;
    let mut found = Vec::new();
    while let Some(row) = rows.next()? {
        let id: i64 = row.get(0)?;
        let category = Category::parse(&row.get::<_, String>(2)?)?;
        let signed = sums.get(&id).copied().unwrap_or(0);
        found.push((
            BudgetReportRow {
                ledger_id: id,
                ledger: row.get(1)?,
                group: true,
                category,
                planned: row.get(3)?,
                actual: if category == Category::Income {
                    -signed
                } else {
                    signed
                },
            },
            !nested.contains(&id),
        ));
    }
    Ok((found, covered))
}

pub(crate) fn write_version(tx: &Connection, company: i64, draft: &BudgetDraft) -> Result<i64> {
    let name = required(&draft.name, "Budget name")?;
    let reason = required(&draft.reason, "Reason for saving the budget")?;
    let (from, to) = checked_dates(&draft.start_date, &draft.end_date)?;
    if draft.targets.is_empty() && draft.groups.is_empty() {
        return Err(Error::Validation(
            "Enter at least one ledger or group target".into(),
        ));
    }
    if let Some(centre) = draft.centre_id {
        let exists: bool = tx.read_row(
            "SELECT EXISTS(SELECT 1 FROM cost_centres WHERE id = ?1 AND company_id = ?2)",
            params![centre, company],
            |row| row.get(0),
        )?;
        if !exists {
            return Err(Error::Validation(
                "Cost centre not found in this company".into(),
            ));
        }
    }
    let mut ledgers = HashSet::new();
    for target in &draft.targets {
        if target.amount < 0 || !ledgers.insert(target.ledger_id) {
            return Err(Error::Validation(
                "Enter a non-negative amount once per ledger".into(),
            ));
        }
        if !matches!(
            ledger_category(tx, company, target.ledger_id)?,
            Category::Income | Category::Expense
        ) {
            return Err(Error::Validation(
                "Budgets require income or expense ledgers".into(),
            ));
        }
    }
    let mut groups = HashSet::new();
    for target in &draft.groups {
        if target.amount < 0 || !groups.insert(target.group_id) {
            return Err(Error::Validation(
                "Enter a non-negative amount once per group".into(),
            ));
        }
        let fits: Option<bool> = tx
                .read_row(
                    "SELECT category IN ('Income','Expense') FROM account_groups WHERE id = ?1 AND company_id = ?2",
                    params![target.group_id, company],
                    |row| row.get(0),
                )
                .optional()?;
        if fits != Some(true) {
            return Err(Error::Validation(
                "Budgets require income or expense groups".into(),
            ));
        }
    }
    let key = name.to_lowercase();
    tx.change(
        "INSERT INTO financial_budgets(company_id, name, name_key) VALUES (?1, ?2, ?3)
             ON CONFLICT(company_id, name_key) DO NOTHING",
        params![company, name, key],
    )?;
    let budget: i64 = tx.read_row(
        "SELECT id FROM financial_budgets WHERE company_id = ?1 AND name_key = ?2",
        params![company, key],
        |row| row.get(0),
    )?;
    tx.change(
            "INSERT INTO budget_versions(budget_id, start_date, end_date, centre_id, include_children, reason)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![budget, from.format("%Y-%m-%d").to_string(), to.format("%Y-%m-%d").to_string(),
                draft.centre_id, draft.centre_id.is_some() && draft.include_children, reason],
        )?;
    let version = tx.last_insert_rowid();
    for target in &draft.targets {
        tx.change(
            "INSERT INTO budget_targets(version_id, ledger_id, amount) VALUES (?1, ?2, ?3)",
            params![version, target.ledger_id, target.amount],
        )?;
    }
    for target in &draft.groups {
        tx.change(
            "INSERT INTO budget_group_targets(version_id, group_id, amount) VALUES (?1, ?2, ?3)",
            params![version, target.group_id, target.amount],
        )?;
    }
    Ok(version)
}

impl Store {
    /// Saving a name that already exists creates a new version.
    pub fn save_budget_version(&mut self, company: i64, draft: &BudgetDraft) -> Result<i64> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version = write_version(&tx, company, draft)?;
        tx.commit()?;
        Ok(version)
    }

    pub fn budget_versions(&self, company: i64) -> Result<Vec<BudgetVersion>> {
        let mut stmt = self
            .conn
            .prepare_cached(&format!("{VERSIONS} ORDER BY b.name, v.id DESC"))?;
        let rows = stmt.query_map([company], read_version)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn budget_report(&self, company: i64, version: i64) -> Result<BudgetReport> {
        let tx = crate::sharing::snapshot(&self.conn)?;
        let version = tx
            .read_row(
                &format!("{VERSIONS} AND v.id = ?2"),
                params![company, version],
                read_version,
            )
            .optional()?
            .ok_or_else(|| Error::Validation("Budget version not found in this company".into()))?;
        let mut actuals = actual_amounts(&tx, company, &version)?;
        let mut planned = BudgetTotals::default();
        let mut actual = BudgetTotals::default();
        let mut details = Vec::new();
        let (groups, covered) = group_rows(&tx, company, version.id, &actuals)?;
        for (row, counts) in groups {
            if counts {
                planned.add(row.category, row.planned.unwrap_or(0).into());
            }
            details.push(row);
        }
        {
            let mut stmt = tx.prepare_cached(
                "SELECT l.id, l.name, l.category, t.amount, l.group_id FROM ledgers l
                 LEFT JOIN budget_targets t ON t.ledger_id = l.id AND t.version_id = ?2
                 WHERE l.company_id = ?1 AND l.category IN ('Income','Expense')
                 ORDER BY CASE WHEN l.category = 'Income' THEN 0 ELSE 1 END, l.name, l.id",
            )?;
            let mut rows = stmt.query(params![company, version.id])?;
            while let Some(row) = rows.next()? {
                let ledger_id = row.get(0)?;
                let target: Option<i64> = row.get(3)?;
                let signed = actuals.remove(&ledger_id);
                if target.is_none() && signed.is_none() {
                    continue;
                }
                let category = Category::parse(&row.get::<_, String>(2)?)?;
                let value = if category == Category::Income {
                    -signed.unwrap_or(0)
                } else {
                    signed.unwrap_or(0)
                };
                // A group's amount already includes the ledgers under it.
                if !row
                    .get::<_, Option<i64>>(4)?
                    .is_some_and(|group| covered.contains(&group))
                {
                    planned.add(category, i128::from(target.unwrap_or(0)));
                }
                actual.add(category, value);
                details.push(BudgetReportRow {
                    ledger_id,
                    group: false,
                    ledger: row.get(1)?,
                    category,
                    planned: target,
                    actual: value,
                });
            }
        }
        details.sort_by_key(|row| (row.category != Category::Income, !row.group));
        tx.commit()?;
        Ok(BudgetReport {
            version,
            rows: details,
            planned,
            actual,
        })
    }
}
