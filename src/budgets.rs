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
    /// The last day counted. Planned amounts are in proportion to the days.
    pub through: String,
}

/// The days of a budget counted so far, out of all its days.
#[derive(Debug, Clone, Copy)]
struct Part {
    days: i64,
    whole: i64,
}
impl Part {
    fn new(from: NaiveDate, to: NaiveDate, through: NaiveDate) -> Self {
        Self {
            days: (through - from).num_days() + 1,
            whole: (to - from).num_days() + 1,
        }
    }
    fn of(self, amount: i64) -> i64 {
        let (days, whole) = (i128::from(self.days), i128::from(self.whole));
        // Never more than the amount itself, so it fits.
        ((i128::from(amount) * days * 2 + whole) / (whole * 2)) as i64
    }
}

/// Planned amounts for part of a budget, positive for debit.
pub(crate) struct Planned {
    pub name: String,
    pub ledgers: HashMap<i64, i128>,
    pub groups: HashMap<i64, i128>,
    /// What is allocated to the cost centre of the budget, when it has one.
    pub allocated: Option<HashMap<i64, i128>>,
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
    (from, to): (NaiveDate, NaiveDate),
) -> Result<HashMap<i64, i128>> {
    let whole_company = "SELECT p.ledger_id, v.date, p.amount
        FROM postings p JOIN vouchers v ON v.id = p.voucher_id
        JOIN ledgers l ON l.id = p.ledger_id AND l.company_id = v.company_id
        WHERE v.company_id = ?1 AND l.category IN ('Income','Expense')
          AND NOT (v.date = ?2 AND EXISTS(
                    SELECT 1 FROM postings o JOIN company_controls c ON c.opening_difference_ledger_id = o.ledger_id
                    WHERE o.voucher_id = v.id AND c.company_id = v.company_id))";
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
        stmt.query(params![company, from.to_string()])?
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
    part: Part,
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
                planned: row.get::<_, Option<i64>>(3)?.map(|amount| part.of(amount)),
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

    /// What a budget plans for a period within it.
    pub(crate) fn planned_amounts(
        &self,
        company: i64,
        version: i64,
        period: &crate::reports::Period,
    ) -> Result<Planned> {
        let version = self
            .budget_versions(company)?
            .into_iter()
            .find(|found| found.id == version)
            .ok_or_else(|| Error::Validation("Budget version not found in this company".into()))?;
        let (from, to) = checked_dates(&version.start_date, &version.end_date)?;
        let (first, last) = checked_dates(&period.from, &period.to)?;
        if first < from || last > to {
            return Err(Error::Validation(format!(
                "Budget {} is for {from} to {to}. Choose a period within it",
                version.name
            )));
        }
        let through = Part::new(from, to, last);
        let before = Part {
            days: (first - from).num_days(),
            whole: through.whole,
        };
        let read = |sql: &str| -> Result<HashMap<i64, i128>> {
            let mut stmt = self.conn.prepare_cached(sql)?;
            let mut rows = stmt.query(params![company, version.id])?;
            let mut found = HashMap::new();
            while let Some(row) = rows.next()? {
                let amount: i64 = row.get(1)?;
                let planned = i128::from(through.of(amount) - before.of(amount));
                let income = Category::parse(&row.get::<_, String>(2)?)? == Category::Income;
                found.insert(row.get(0)?, if income { -planned } else { planned });
            }
            Ok(found)
        };
        Ok(Planned {
            ledgers: read(
                "SELECT l.id, t.amount, l.category FROM budget_targets t
                 JOIN ledgers l ON l.id = t.ledger_id
                 WHERE l.company_id = ?1 AND t.version_id = ?2",
            )?,
            groups: read(
                "SELECT g.id, t.amount, g.category FROM budget_group_targets t
                 JOIN account_groups g ON g.id = t.group_id
                 WHERE g.company_id = ?1 AND t.version_id = ?2",
            )?,
            allocated: version
                .centre_id
                .map(|_| actual_amounts(&self.conn, company, &version, (first, last)))
                .transpose()?,
            name: match version.centre_id {
                Some(_) => format!("{} for {}", version.name, version.scope_label()),
                None => version.name,
            },
        })
    }

    pub fn budget_report(&self, company: i64, version: i64) -> Result<BudgetReport> {
        self.budget_report_to(company, version, None)
    }

    /// The same up to a day, with the planned amounts in proportion to the
    /// days passed by then.
    pub fn budget_report_to(
        &self,
        company: i64,
        version: i64,
        through: Option<&str>,
    ) -> Result<BudgetReport> {
        let tx = crate::sharing::snapshot(&self.conn)?;
        let version = tx
            .read_row(
                &format!("{VERSIONS} AND v.id = ?2"),
                params![company, version],
                read_version,
            )
            .optional()?
            .ok_or_else(|| Error::Validation("Budget version not found in this company".into()))?;
        let (from, to) = checked_dates(&version.start_date, &version.end_date)?;
        // A day after the budget has ended counts all of it.
        let through = through.map(parse_date).transpose()?.unwrap_or(to).min(to);
        if through < from {
            return Err(Error::Validation(format!(
                "Budget {} starts on {from}. Choose a later date",
                version.name
            )));
        }
        let part = Part::new(from, to, through);
        let mut actuals = actual_amounts(&tx, company, &version, (from, through))?;
        let mut planned = BudgetTotals::default();
        let mut actual = BudgetTotals::default();
        let mut details = Vec::new();
        let (groups, covered) = group_rows(&tx, company, version.id, &actuals, part)?;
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
                let target = row.get::<_, Option<i64>>(3)?.map(|amount| part.of(amount));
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
            through: through.to_string(),
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};
    use std::path::PathBuf;

    struct Books(PathBuf);
    impl Books {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir()
                .join(format!("balance-budget-{name}-{}.db", std::process::id()));
            let _ = std::fs::remove_file(&path);
            let books = Self(path);
            for line in [
                "database create",
                "company create Planners",
                "company update --year-start 2026-04-01 --books-start 2026-04-01",
                "ledger create Bank --under Bank_Accounts",
                "ledger create Sales --under Sales_Accounts",
                "ledger create Rent --under Indirect_Expenses",
                "ledger create Power --under Indirect_Expenses",
                "ledger create Freight --under Direct_Expenses",
                "voucher post --type receipt --date 2026-04-05 --debit Bank=500 --credit Sales=500",
                "voucher post --type payment --date 2026-04-08 --debit Rent=120 --credit Bank=120",
                "voucher post --type payment --date 2026-04-09 --debit Freight=30 --credit Bank=30",
                "voucher post --type payment --date 2026-04-20 --debit Power=70 --credit Bank=70",
            ] {
                books.ok(line);
            }
            books
        }
        /// Words are split at spaces. An underscore stands for a space.
        fn call(&self, line: &str) -> (i32, String) {
            let mut all = vec![
                "--json".to_owned(),
                "--database".into(),
                self.0.display().to_string(),
            ];
            all.extend(line.split(' ').map(|word| word.replace('_', " ")));
            let outcome = crate::cli::run(&all);
            if outcome.code == 0 {
                (0, String::from_utf8(outcome.stdout).unwrap())
            } else {
                (outcome.code, outcome.stderr)
            }
        }
        fn ok(&self, line: &str) -> Value {
            let (code, text) = self.call(line);
            assert_eq!(code, 0, "{line}: {text}");
            serde_json::from_str(&text).unwrap_or(json!(text))
        }
    }
    impl Drop for Books {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    fn row<'a>(table: &'a Value, column: &str, name: &str) -> &'a Value {
        table["rows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row[column] == name)
            .unwrap_or_else(|| panic!("{name}: {table}"))
    }

    #[test]
    fn a_budget_counts_the_days_passed() {
        let books = Books::new("days");
        books.ok("budget create Plan --from 2026-04-01 --to 2026-04-30 --target Rent=300 --target Sales=1000 --group Direct_Expenses=100");
        let part = books.ok("budget report --to 2026-04-10");
        let rent = row(&part, "ledger", "Rent");
        assert_eq!(rent["planned"], "100.00");
        assert_eq!(rent["better_or_worse"], "-20.00");
        assert_eq!(row(&part, "ledger", "Sales")["planned"], "333.33");
        assert_eq!(row(&part, "ledger", "Direct Expenses")["planned"], "33.33");
        assert!(!part.to_string().contains("Power"), "{part}");
        // The whole budget, also for a day after its end.
        let whole = books.ok("budget report");
        assert_eq!(row(&whole, "ledger", "Rent")["planned"], "300.00");
        assert_eq!(row(&whole, "ledger", "Power")["actual"], "70.00");
        assert_eq!(
            whole["rows"],
            books.ok("budget report --to 2026-06-30")["rows"]
        );
        let (code, text) = books.call("budget report --to 2026-03-31");
        assert!(code != 0 && text.contains("starts on 2026-04-01"), "{text}");
    }

    #[test]
    fn the_trial_balance_compares_with_a_budget() {
        let books = Books::new("trial");
        books.ok("budget create Plan --from 2026-04-01 --to 2026-04-30 --target Rent=300 --target Sales=1000 --group Direct_Expenses=90 --group Indirect_Expenses=600");
        let plain = books.ok("report trial-balance --from 2026-04-01 --to 2026-04-10");
        let table =
            books.ok("report trial-balance --from 2026-04-01 --to 2026-04-10 --budget Plan");
        for (name, budget, better) in [
            ("Rent", "100.00", "-20.00"),
            ("Sales", "-333.33", "166.67"),
            ("Direct Expenses", "30.00", "0.00"),
            // What a group plans already holds its ledgers.
            ("Indirect Expenses", "200.00", "80.00"),
            ("Bank", "", ""),
            ("Total", "-103.33", "246.67"),
        ] {
            let found = row(&table, "particulars", name);
            assert_eq!(found["budget"].as_str().unwrap_or(""), budget, "{name}");
            assert_eq!(
                found["better_or_worse"].as_str().unwrap_or(""),
                better,
                "{name}"
            );
            for column in ["opening", "debit", "credit", "closing"] {
                assert_eq!(found[column], row(&plain, "particulars", name)[column]);
            }
        }
        // The totals are those of the budget report.
        let store = crate::Store::open(&books.0).unwrap();
        let company = store.companies().unwrap()[0].id;
        let version = store.budget_versions(company).unwrap()[0].id;
        let report = store
            .budget_report_to(company, version, Some("2026-04-10"))
            .unwrap();
        assert_eq!(report.planned.net(), 10333);
        assert_eq!(report.actual.net() - report.planned.net(), 24667);
        let (code, text) =
            books.call("report trial-balance --from 2026-04-01 --to 2026-05-31 --budget Plan");
        assert!(
            code != 0 && text.contains("Choose a period within it"),
            "{text}"
        );
    }

    #[test]
    fn cost_centres_have_a_profit_and_loss() {
        let books = Books::new("centres");
        for line in [
            "centre create North",
            "centre create South",
            "centre allocate 1 --ledger Sales --share North=300 --share South=100",
            "centre allocate 2 --ledger Rent --share North=120",
        ] {
            books.ok(line);
        }
        let dates = "--from 2026-04-01 --to 2026-04-30";
        let table = books.ok(&format!("centre report --by profit-loss {dates}"));
        for (name, north, south, rest, total) in [
            ("Income", "300.00", "100.00", "100.00", "500.00"),
            ("Expenses", "120.00", "0.00", "100.00", "220.00"),
            ("Power", "0.00", "0.00", "70.00", "70.00"),
            ("Net", "180.00", "100.00", "0.00", "280.00"),
        ] {
            let found = row(&table, "particulars", name);
            assert_eq!(found["north"], north, "{name}");
            assert_eq!(found["south"], south, "{name}");
            assert_eq!(found["not_allocated"], rest, "{name}");
            assert_eq!(found["total"], total, "{name}");
        }
        let totals = books.ok(&format!("centre report {dates}"));
        let total = row(&totals, "cost_centre", "Total");
        assert_eq!(
            (&total["income"], &total["net"]),
            (&json!("500.00"), &json!("280.00"))
        );
        // Centres of two categories cannot stand in one total.
        books.ok("centre create Bridge --category Projects");
        books.ok("centre allocate 2 --ledger Rent --share North=120 --share Bridge=120");
        let (code, text) = books.call(&format!("centre report --by profit-loss {dates}"));
        assert!(
            code != 0 && text.contains("more than one category"),
            "{text}"
        );
        let usual = books.ok(&format!("report profit-loss {dates}"));
        assert_eq!(row(&usual, "particulars", "Net profit")["amount"], "280.00");
    }

    #[test]
    fn the_balance_sheet_has_the_heads_of_schedule_three() {
        let books = Books::new("schedule");
        for line in [
            "ledger create Shares --under Capital_Account --opening 900_Cr",
            "ledger create Machine --under Fixed_Assets --opening 700",
            "ledger create Overdraft --under Bank_OD_A/c --opening 50_Cr",
            "ledger create Metro --under Sundry_Creditors --opening 40_Cr",
            "ledger create Odd --under Suspense_A/c --opening 10_Cr",
        ] {
            books.ok(line);
        }
        let usual = books.ok("report balance-sheet --as-of 2026-04-30");
        let table = books.ok("report balance-sheet --as-of 2026-04-30 --layout schedule-iii");
        let get = |name: &str| row(&table, "particulars", name)["amount"].clone();
        assert_eq!(get("Assets"), "980.00");
        assert_eq!(get("Equity and liabilities"), "980.00");
        for side in ["Assets", "Liabilities"] {
            assert_eq!(row(&usual, "particulars", side)["amount"], "980.00");
        }
        assert_eq!(get("Share capital"), "900.00");
        assert_eq!(get("Reserves and surplus"), "280.00");
        assert_eq!(get("Short-term borrowings"), "50.00");
        assert_eq!(get("Trade payables"), "40.00");
        // The odd ledger and the difference in opening balances of -300.
        assert_eq!(get("Not under any head"), "-290.00");
        assert_eq!(get("Cash and cash equivalents"), "280.00");
        assert_eq!(get("Non-current assets"), "700.00");
        let heads = books
            .ok("report balance-sheet --as-of 2026-04-30 --layout schedule-iii --detail groups");
        assert!(!heads.to_string().contains("Machine"), "{heads}");
        // Stock without a ledger is shown too, and the year before fits beside.
        for line in [
            "unit create Nos",
            "item create Bolt --unit Nos --opening-qty 10 --opening-value 50",
        ] {
            books.ok(line);
        }
        let both = "report balance-sheet --as-of 2026-04-30 --compare";
        let usual = books.ok(both);
        let table = books.ok(&format!("{both} --layout schedule-iii"));
        let inventories = row(&table, "particulars", "Inventories").to_string();
        assert!(inventories.contains("50.00"), "{inventories}");
        let amounts = |table: &Value, side: &str| -> Vec<String> {
            let row = row(table, "particulars", side).as_object().unwrap();
            let cells = row.iter().filter(|(name, _)| *name != "particulars");
            cells.map(|(_, value)| value.to_string()).collect()
        };
        assert!(amounts(&table, "Assets").len() >= 2, "{table}");
        assert_eq!(amounts(&usual, "Assets"), amounts(&table, "Assets"));
        assert_eq!(
            amounts(&usual, "Liabilities"),
            amounts(&table, "Equity and liabilities")
        );
    }
}
