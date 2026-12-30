//! Reports built as tables, shared by the desktop app and the command line.
//!
//! Money columns that can hold either side are positive for debit and
//! negative for credit.
use crate::sharing::Cached as _;
use crate::{
    actual_cost::{Costing, StockWorth},
    parse_date, required,
    tables::{Cell, ColumnKind::*, ReportTable, RowStyle},
    AccountGroup, Category, Error, InvoiceKind, Result, Store,
};
use chrono::{Datelike, Days, NaiveDate};
use rusqlite::{params, OptionalExtension};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Period {
    pub from: String,
    pub to: String,
}

impl Period {
    pub fn new(from: &str, to: &str) -> Result<Self> {
        let (start, end) = (parse_date(from)?, parse_date(to)?);
        if start > end {
            return Err(Error::Validation(
                "The start date must not be after the end date".into(),
            ));
        }
        Ok(Self {
            from: start.to_string(),
            to: end.to_string(),
        })
    }
    pub fn label(&self) -> String {
        format!("{} to {}", self.from, self.to)
    }
    /// "Apr 2026" for a month, both dates for anything else.
    pub fn short(&self) -> String {
        if let (Ok(from), Ok(to)) = (parse_date(&self.from), parse_date(&self.to)) {
            let next = from.checked_add_months(chrono::Months::new(1));
            if from.day() == 1 && next.and_then(|day| day.pred_opt()) == Some(to) {
                return from.format("%b %Y").to_string();
            }
        }
        self.label()
    }
    /// The period in pieces of so many months, counted from the month in which
    /// the financial year starts.
    pub fn split(&self, months: u32, year_starts: u32) -> Result<Vec<Self>> {
        const MOST: usize = 36;
        let (mut from, to) = (parse_date(&self.from)?, parse_date(&self.to)?);
        let mut pieces = Vec::new();
        while from <= to {
            let into = (from.month() + 12 - year_starts) % 12 % months;
            let next = from
                .with_day(1)
                .and_then(|day| day.checked_add_months(chrono::Months::new(months - into)))
                .ok_or_else(|| Error::Validation("The date is too late".into()))?;
            let end = next.pred_opt().map_or(to, |day| day.min(to));
            pieces.push(Self {
                from: from.to_string(),
                to: end.to_string(),
            });
            if pieces.len() > MOST {
                return Err(Error::Validation(format!(
                    "That makes more than {MOST} columns. Choose a shorter period"
                )));
            }
            from = next;
        }
        Ok(pieces)
    }
    pub(crate) fn day_before(&self) -> Result<String> {
        day_before(&self.from)
    }
}

/// The headline figures of a company.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeyFigures {
    /// First day of the financial year.
    pub from: String,
    pub income: i128,
    /// With what the stock went down by, or less what it went up by.
    pub expenses: i128,
    pub profit: i128,
    pub assets: i128,
    pub liabilities: i128,
}

fn day_before(date: &str) -> Result<String> {
    parse_date(date)?
        .checked_sub_days(Days::new(1))
        .map(|date| date.to_string())
        .ok_or_else(|| Error::Validation("The date is too early".into()))
}

/// The April to March year containing a date, or the year starting on the
/// company's own first day when it has one.
pub fn financial_year(date: &str, starts: &str) -> Result<Period> {
    let day = parse_date(date)?;
    let (month, first) = parse_date(starts).map_or((4, 1), |start| (start.month(), start.day()));
    let begin = |year| {
        NaiveDate::from_ymd_opt(year, month, first)
            .or_else(|| NaiveDate::from_ymd_opt(year, month, 28))
            .ok_or_else(|| Error::Validation("The financial year start is not valid".into()))
    };
    let mut start = begin(day.year())?;
    if start > day {
        start = begin(day.year() - 1)?;
    }
    let end = begin(start.year() + 1)? - Days::new(1);
    Period::new(&start.to_string(), &end.to_string())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Papers {
    Orders,
    Quotations,
    Notes,
}

/// The number after the highest one, with the same letters and zeros in front.
fn following(references: &[String]) -> String {
    let mut best: Option<(u64, &str, usize)> = None;
    for reference in references {
        let prefix = reference.trim_end_matches(|c: char| c.is_ascii_digit());
        let digits = reference.len() - prefix.len();
        if let Ok(number) = reference[prefix.len()..].parse::<u64>() {
            if best.is_none_or(|(top, ..)| number > top) {
                best = Some((number, prefix, digits));
            }
        }
    }
    best.map_or("1".into(), |(number, prefix, digits)| {
        format!("{prefix}{:0digits$}", number.saturating_add(1))
    })
}

/// The financial year of a date in a company. Document numbers start again
/// every year, so the same number may be used once in each.
pub(crate) fn year_of(conn: &rusqlite::Connection, company: i64, date: &str) -> Result<Period> {
    use rusqlite::OptionalExtension;
    let starts: Option<Option<String>> = conn
        .read_row(
            "SELECT financial_year_start FROM company_profiles WHERE company_id = ?1",
            [company],
            |r| r.get(0),
        )
        .optional()?;
    financial_year(date, &starts.flatten().unwrap_or_default())
}

/// Account groups and ledgers arranged for printing.
struct Tree {
    groups: HashMap<i64, AccountGroup>,
    children: HashMap<Option<i64>, Vec<i64>>,
    ledgers: HashMap<Option<i64>, Vec<(i64, String)>>,
    categories: HashMap<i64, Category>,
    /// What a budget plans for a group beyond the amounts under it.
    planned: HashMap<i64, i128>,
}

type Figures = HashMap<i64, Vec<i128>>;

/// Where the planned amount stands in the figures of a trial balance.
const BUDGET: usize = 4;

impl Tree {
    fn load(store: &Store, company: i64) -> Result<Self> {
        let mut tree = Self {
            groups: HashMap::new(),
            children: HashMap::new(),
            ledgers: HashMap::new(),
            categories: HashMap::new(),
            planned: HashMap::new(),
        };
        for group in store.account_groups(company)? {
            tree.children
                .entry(group.parent_id)
                .or_default()
                .push(group.id);
            tree.groups.insert(group.id, group);
        }
        for ledger in store.ledgers(company)? {
            tree.categories.insert(ledger.id, ledger.category);
            tree.ledgers
                .entry(ledger.group_id)
                .or_default()
                .push((ledger.id, ledger.name));
        }
        for ids in tree.children.values_mut() {
            ids.sort_by_key(|id| tree.groups[id].name.to_lowercase());
        }
        for list in tree.ledgers.values_mut() {
            list.sort_by_key(|(_, name)| name.to_lowercase());
        }
        Ok(tree)
    }
    fn named(&self, name: &str) -> Option<i64> {
        self.groups
            .values()
            .find(|group| group.name.eq_ignore_ascii_case(name))
            .map(|group| group.id)
    }
    fn root(&self, category: Category) -> Option<i64> {
        self.groups
            .values()
            .find(|group| group.parent_id.is_none() && group.category == category)
            .map(|group| group.id)
    }
    /// A group and the groups below it.
    fn under(&self, group: i64) -> HashSet<i64> {
        let mut open = vec![group];
        let mut seen = HashSet::new();
        while let Some(id) = open.pop() {
            if seen.insert(id) {
                open.extend(self.children.get(&Some(id)).into_iter().flatten());
            }
        }
        seen
    }
    /// Every ledger in a group and the groups below it.
    fn members(&self, group: i64) -> HashSet<i64> {
        self.under(group)
            .into_iter()
            .filter_map(|id| self.ledgers.get(&Some(id)))
            .flatten()
            .map(|ledger| ledger.0)
            .collect()
    }
    /// Make groups with a planned amount show it instead of what is planned
    /// under them. Returns what is planned for the group.
    fn plan(&mut self, group: i64, planned: &crate::budgets::Planned) -> i128 {
        let ledgers = self.ledgers.get(&Some(group)).into_iter().flatten();
        let mut sum: i128 = ledgers.filter_map(|l| planned.ledgers.get(&l.0)).sum();
        for child in self.children.get(&Some(group)).cloned().unwrap_or_default() {
            sum += self.plan(child, planned);
        }
        if let Some(own) = planned.groups.get(&group) {
            self.planned.insert(group, own - sum);
            sum = *own;
        }
        sum
    }
    /// The Schedule III head of a ledger, from the nearest group that has one.
    fn schedule_head(&self, ledger: i64) -> &'static str {
        self.head_among(HEADS, ledger).unwrap_or(UNPLACED)
    }
    fn head_among(&self, heads: &[(&str, &'static str)], ledger: i64) -> Option<&'static str> {
        let mut next = self
            .ledgers
            .iter()
            .find(|(_, list)| list.iter().any(|(id, _)| *id == ledger))
            .and_then(|(group, _)| *group);
        let mut seen = HashSet::new();
        while let Some(group) = next.filter(|id| seen.insert(*id)) {
            let Some(group) = self.groups.get(&group) else {
                break;
            };
            if let Some((_, head)) = heads
                .iter()
                .find(|(name, _)| group.name.eq_ignore_ascii_case(name))
            {
                return Some(head);
            }
            next = group.parent_id;
        }
        None
    }
    fn total(&self, group: i64, figures: &Figures, width: usize) -> Vec<i128> {
        let mut total = vec![0; width];
        for id in self.members(group) {
            add(&mut total, figures.get(&id));
        }
        if !self.planned.is_empty() {
            for more in self
                .under(group)
                .iter()
                .filter_map(|id| self.planned.get(id))
            {
                total[BUDGET] += more;
                total[BUDGET + 1] += more;
            }
        }
        total
    }
    /// Print a group, the groups below it and, when asked, its ledgers.
    fn print(&self, table: &mut ReportTable, group: i64, view: &View<'_>, depth: u8) {
        if self.members(group).iter().all(|id| {
            view.figures
                .get(id)
                .is_none_or(|v| v.iter().all(|n| *n == 0))
        }) && !self
            .under(group)
            .iter()
            .any(|id| self.planned.contains_key(id))
        {
            return;
        }
        let total = self.total(group, view.figures, view.width);
        view.row(
            table,
            &self.groups[&group].name,
            &total,
            RowStyle::Group,
            depth,
            None,
        );
        if depth >= view.depth {
            return;
        }
        for child in self.children.get(&Some(group)).into_iter().flatten() {
            self.print(table, *child, view, depth + 1);
        }
        if view.ledgers {
            for (id, name) in self.ledgers.get(&Some(group)).into_iter().flatten() {
                if let Some(values) = view.figures.get(id).filter(|v| v.iter().any(|n| *n != 0)) {
                    view.row(table, name, values, RowStyle::Normal, depth + 1, Some(*id));
                }
            }
        }
    }
}

const RESERVES: &str = "Reserves and surplus";
const INVENTORIES: &str = "Inventories";
const UNPLACED: &str = "Not under any head";

const OPERATIONS: &str = "Revenue from operations";
const OTHER_INCOME: &str = "Other income";
const STOCK_CHANGE: &str = "Changes in inventories";
const OTHER_EXPENSES: &str = "Other expenses";
const TAX: &str = "Tax expense";

const INCOME_HEADS: &[(&str, &str)] = &[
    ("Sales Accounts", OPERATIONS),
    ("Direct Incomes", OPERATIONS),
];

/// Expenses in the order of the schedule. The usual groups tell only purchases
/// apart, so the others are for groups the user names after the head.
const EXPENSE_HEADS: &[(&str, &str)] = &[
    ("Cost of materials consumed", "Cost of materials consumed"),
    ("Purchase Accounts", "Purchases of stock-in-trade"),
    (STOCK_CHANGE, STOCK_CHANGE),
    ("Employee benefits expense", "Employee benefits expense"),
    ("Finance costs", "Finance costs"),
    (
        "Depreciation and amortisation expense",
        "Depreciation and amortisation expense",
    ),
    (OTHER_EXPENSES, OTHER_EXPENSES),
    (TAX, TAX),
];

/// The heads the usual account groups belong under.
const HEADS: &[(&str, &str)] = &[
    ("Capital Account", "Share capital"),
    ("Reserves & Surplus", RESERVES),
    ("Loans (Liability)", "Long-term borrowings"),
    ("Bank OD A/c", "Short-term borrowings"),
    ("Bank OCC A/c", "Short-term borrowings"),
    ("Sundry Creditors", "Trade payables"),
    ("Provisions", "Short-term provisions"),
    ("Current Liabilities", "Other current liabilities"),
    (
        "Fixed Assets",
        "Property, plant and equipment and intangible assets",
    ),
    ("Investments", "Non-current investments"),
    ("Stock-in-Hand", INVENTORIES),
    ("Sundry Debtors", "Trade receivables"),
    ("Bank Accounts", "Cash and cash equivalents"),
    ("Cash-in-Hand", "Cash and cash equivalents"),
    ("Loans & Advances (Asset)", "Short-term loans and advances"),
    ("Current Assets", "Other current assets"),
];

type Parts = &'static [(&'static str, &'static [&'static str])];

/// Whether it is the side of the assets, its title, and its parts with their
/// heads in the order of the schedule.
const SCHEDULE_THREE: &[(bool, &str, Parts)] = &[
    (
        false,
        "Equity and liabilities",
        &[
            ("Shareholders' funds", &["Share capital", RESERVES]),
            ("Non-current liabilities", &["Long-term borrowings"]),
            (
                "Current liabilities",
                &[
                    "Short-term borrowings",
                    "Trade payables",
                    "Other current liabilities",
                    "Short-term provisions",
                ],
            ),
            ("Other amounts", &[UNPLACED]),
        ],
    ),
    (
        true,
        "Assets",
        &[
            (
                "Non-current assets",
                &[
                    "Property, plant and equipment and intangible assets",
                    "Non-current investments",
                ],
            ),
            (
                "Current assets",
                &[
                    INVENTORIES,
                    "Trade receivables",
                    "Cash and cash equivalents",
                    "Short-term loans and advances",
                    "Other current assets",
                ],
            ),
            ("Other amounts", &[UNPLACED]),
        ],
    ),
];

struct View<'a> {
    figures: &'a Figures,
    width: usize,
    /// 1 or -1, to show credit balances as positive amounts.
    sign: i128,
    ledgers: bool,
    depth: u8,
}

impl View<'_> {
    fn row(
        &self,
        table: &mut ReportTable,
        name: &str,
        values: &[i128],
        style: RowStyle,
        depth: u8,
        key: Option<i64>,
    ) {
        let mut cells: Vec<Cell> = vec![name.into()];
        cells.extend(values.iter().map(|value| Cell::Number(value * self.sign)));
        table.push_styled(cells, style, depth, key);
    }
}

fn add(total: &mut [i128], values: Option<&Vec<i128>>) {
    if let Some(values) = values {
        for (sum, value) in total.iter_mut().zip(values) {
            *sum += value;
        }
    }
}

fn line(table: &mut ReportTable, name: &str, values: &[i128], style: RowStyle) {
    let mut cells: Vec<Cell> = vec![name.into()];
    cells.extend(values.iter().map(|value| Cell::Number(*value)));
    table.push_styled(cells, style, 0, None);
}

/// Figures behind the statements for one period.
struct Trading {
    opening_stock: i128,
    closing_stock: i128,
    unvalued: usize,
}

/// How much of the detail to print.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Detail {
    /// Main groups only.
    Groups,
    /// Groups at every level.
    Tree,
    #[default]
    Ledgers,
}

impl Detail {
    fn depth(self) -> u8 {
        if self == Self::Groups {
            0
        } else {
            u8::MAX
        }
    }
}

/// One bill still open, or an amount not set against any bill.
#[derive(Debug, Clone)]
pub struct OpenBill {
    pub party_id: i64,
    pub party: String,
    pub reference: String,
    pub date: Option<String>,
    pub due_date: Option<String>,
    /// Receivable is positive, payable is negative.
    pub amount: i128,
    pub on_account: bool,
}

impl Store {
    pub(crate) fn company_name(&self, company: i64) -> Result<String> {
        self.companies()?
            .into_iter()
            .find(|c| c.id == company)
            .map(|c| c.name)
            .ok_or_else(|| Error::Validation("Company not found".into()))
    }

    /// The company's financial year containing a date.
    pub fn financial_year(&self, company: i64, date: &str) -> Result<Period> {
        financial_year(date, &self.company_profile(company)?.financial_year_start)
    }

    fn movements(&self, company: i64, period: &Period) -> Result<Figures> {
        let mut statement = self.conn.prepare_cached(
            "SELECT ledger_id, SUM(CASE WHEN early THEN amount ELSE 0 END),
                    SUM(CASE WHEN NOT early AND amount > 0 THEN amount ELSE 0 END),
                    SUM(CASE WHEN NOT early AND amount < 0 THEN amount ELSE 0 END)
             FROM (SELECT p.ledger_id, p.amount, v.date < ?2 OR (v.date = ?2 AND EXISTS(
                        SELECT 1 FROM postings o JOIN company_controls c
                            ON c.opening_difference_ledger_id = o.ledger_id
                        WHERE o.voucher_id = v.id AND c.company_id = v.company_id)) AS early
                   FROM vouchers v JOIN postings p ON p.voucher_id = v.id
                   WHERE v.company_id = ?1 AND v.date <= ?3)
             GROUP BY ledger_id",
        )?;
        let rows = statement.query_map(params![company, period.from, period.to], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                (
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)?,
                ),
            ))
        })?;
        rows.map(|row| {
            let (id, (opening, debit, credit)) = row?;
            let (opening, debit, credit) = (opening.into(), debit.into(), credit.into());
            Ok((id, vec![opening, debit, credit, opening + debit + credit]))
        })
        .collect()
    }

    /// Balances of income and expense ledgers from before the financial year of
    /// a date.
    fn earlier_income(&self, company: i64, date: &str) -> Result<HashMap<i64, i128>> {
        let year = self.financial_year(company, date)?;
        let mut statement = self.conn.prepare_cached(
            "SELECT p.ledger_id, SUM(p.amount) FROM vouchers v JOIN postings p ON p.voucher_id = v.id
             JOIN ledgers l ON l.id = p.ledger_id
             WHERE v.company_id = ?1 AND v.date < ?2 AND l.category IN ('Income', 'Expense')
             GROUP BY p.ledger_id",
        )?;
        let rows = statement.query_map(params![company, year.from], |r| {
            Ok((r.get(0)?, i128::from(r.get::<_, i64>(1)?)))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    fn opening_control(&self, company: i64) -> Result<Option<i64>> {
        Ok(self
            .conn
            .read_row(
                "SELECT opening_difference_ledger_id FROM company_controls WHERE company_id = ?1",
                [company],
                |r| r.get(0),
            )
            .optional()?
            .flatten())
    }

    /// Vouchers of one day that set opening balances.
    fn opening_vouchers(&self, company: i64, date: &str) -> Result<HashSet<i64>> {
        let mut statement = self.conn.prepare_cached(
            "SELECT v.id FROM vouchers v JOIN postings p ON p.voucher_id = v.id
             JOIN company_controls c ON c.company_id = v.company_id
                AND c.opening_difference_ledger_id = p.ledger_id
             WHERE v.company_id = ?1 AND v.date = ?2",
        )?;
        let ids = statement.query_map(params![company, date], |r| r.get(0))?;
        Ok(ids.collect::<rusqlite::Result<_>>()?)
    }

    /// Opening balance, movement and closing balance for every ledger.
    pub fn trial_balance_table(
        &self,
        company: i64,
        period: &Period,
        detail: Detail,
        group: Option<i64>,
    ) -> Result<ReportTable> {
        self.trial_balance_with_budget(company, period, detail, group, None)
    }

    /// The same, with what a budget plans for the period and the difference.
    pub fn trial_balance_with_budget(
        &self,
        company: i64,
        period: &Period,
        detail: Detail,
        group: Option<i64>,
        budget: Option<i64>,
    ) -> Result<ReportTable> {
        let mut tree = Tree::load(self, company)?;
        let mut figures: Figures = self
            .movements(company, period)?
            .into_iter()
            .map(|(id, mut values)| {
                values[2] = -values[2];
                (id, values)
            })
            .collect();
        // Income and expenses start each year at nothing. What earlier years
        // made is one figure, with the stock they left.
        let earlier = self.earlier_income(company, &period.from)?;
        for (id, amount) in &earlier {
            if let Some(values) = figures.get_mut(id) {
                values[0] -= amount;
                values[3] -= amount;
            }
        }
        let mut table = ReportTable::new(
            group.map_or("Trial balance", |_| "Group summary"),
            &self.company_name(company)?,
            &period.label(),
            &[
                ("Particulars", Text),
                ("Opening", Money),
                ("Debit", Money),
                ("Credit", Money),
                ("Closing", Money),
                ("Budget", Money),
                ("Better or worse", Money),
            ][..if budget.is_some() { 7 } else { 5 }],
        );
        let width = table.columns.len() - 1;
        let mut total = vec![0; width];
        let roots: Vec<i64> = match group {
            Some(group) if !tree.groups.contains_key(&group) => {
                return Err(Error::Validation("Account group not found".into()))
            }
            Some(group) => vec![group],
            None => [
                Category::Equity,
                Category::Liability,
                Category::Asset,
                Category::Income,
                Category::Expense,
            ]
            .into_iter()
            .filter_map(|category| tree.root(category))
            .collect(),
        };
        let mut carried = Vec::new();
        if group.is_none() {
            let year = Period {
                from: self.financial_year(company, &period.from)?.from,
                to: period.to.clone(),
            };
            let stock = self.trading(company, &year)?.opening_stock;
            let entered = self.opening_stock_entered(company, &period.to)?;
            let result = earlier.values().sum::<i128>() + entered - stock;
            for (name, amount) in [("Opening stock", stock), ("Profit & Loss A/c", result)] {
                if amount != 0 {
                    carried.push((name, vec![amount, 0, 0, amount]));
                }
            }
            // Opening stock has no entry in the books, so it shows up as a
            // difference in the opening balances that is none.
            if let Some(control) = self.opening_control(company)? {
                if entered != 0 {
                    let values = figures.entry(control).or_insert_with(|| vec![0; 4]);
                    values[0] -= entered;
                    values[3] -= entered;
                    if values.iter().all(|value| *value == 0) {
                        figures.remove(&control);
                    }
                }
            }
        }
        if let Some(budget) = budget {
            let planned = self.planned_amounts(company, budget, period)?;
            for id in planned.ledgers.keys() {
                figures.entry(*id).or_insert_with(|| vec![0; 4]);
            }
            for (id, values) in &mut figures {
                let plan = planned.ledgers.get(id).copied().unwrap_or(0);
                let moved = match tree.categories[id] {
                    Category::Income | Category::Expense if planned.allocated.is_some() => planned
                        .allocated
                        .as_ref()
                        .and_then(|amounts| amounts.get(id))
                        .copied()
                        .unwrap_or(0),
                    Category::Income | Category::Expense => values[1] - values[2],
                    _ => 0,
                };
                values.extend([plan, plan - moved]);
            }
            for (_, values) in &mut carried {
                values.extend([0, 0]);
            }
            for category in [Category::Income, Category::Expense] {
                if let Some(root) = tree.root(category) {
                    tree.plan(root, &planned);
                }
            }
            table.subtitle = format!("{}, with budget {}", table.subtitle, planned.name);
            if planned.allocated.is_some() {
                table.notes.push(
                    "The last column compares the budget with what is allocated to its cost centre. The other columns are for the whole company."
                        .into(),
                );
            }
        }
        let view = View {
            figures: &figures,
            width,
            sign: 1,
            ledgers: detail == Detail::Ledgers,
            depth: detail.depth().max(u8::from(group.is_none())),
        };
        for root in roots {
            tree.print(&mut table, root, &view, 0);
            add(&mut total, Some(&tree.total(root, &figures, width)));
        }
        if group.is_none() {
            for (id, name) in tree.ledgers.get(&None).into_iter().flatten() {
                if let Some(values) = figures.get(id) {
                    view.row(&mut table, name, values, RowStyle::Normal, 0, Some(*id));
                    add(&mut total, Some(values));
                }
            }
        }
        for (name, values) in &carried {
            view.row(&mut table, name, values, RowStyle::Normal, 0, None);
            add(&mut total, Some(values));
        }
        line(&mut table, "Total", &total, RowStyle::Total);
        if budget.is_some() {
            for row in &mut table.rows {
                if row.style != RowStyle::Total && row.cells[BUDGET + 1] == Cell::Number(0) {
                    row.cells[BUDGET + 1] = Cell::Empty;
                    row.cells[BUDGET + 2] = Cell::Empty;
                }
            }
            table.notes.push(
                "The budget is in proportion to the days of the period. A negative last column means less income or more expense than planned. Income and expenses with no budget count in the totals only."
                    .into(),
            );
        }
        table.notes.push(
            "Opening and closing balances are positive for debit and negative for credit.".into(),
        );
        Ok(table)
    }

    /// What each ledger moved by, or stood at, in several periods side by side.
    pub fn balances_by_period_table(
        &self,
        company: i64,
        whole: &Period,
        periods: &[Period],
        detail: Detail,
        group: Option<i64>,
        closing: bool,
    ) -> Result<ReportTable> {
        let tree = Tree::load(self, company)?;
        if group.is_some_and(|group| !tree.groups.contains_key(&group)) {
            return Err(Error::Validation("Account group not found".into()));
        }
        // Movements add up to something. Balances do not.
        let width = periods.len() + usize::from(!closing);
        let mut figures = Figures::new();
        for (index, period) in periods.iter().enumerate() {
            let earlier = if closing {
                self.earlier_income(company, &period.to)?
            } else {
                HashMap::new()
            };
            for (id, values) in self.movements(company, period)? {
                let amount = if closing {
                    values[3] - earlier.get(&id).copied().unwrap_or(0)
                } else {
                    values[1] + values[2]
                };
                let row = figures.entry(id).or_insert_with(|| vec![0; width]);
                row[index] = amount;
                if !closing {
                    row[width - 1] += amount;
                }
            }
        }
        let labels: Vec<String> = periods
            .iter()
            .map(|period| {
                if closing {
                    period.to.clone()
                } else {
                    period.short()
                }
            })
            .chain((!closing).then(|| "Total".to_owned()))
            .collect();
        let mut columns = vec![("Particulars", Text)];
        columns.extend(labels.iter().map(|label| (label.as_str(), Money)));
        let mut table = ReportTable::new(
            if closing {
                "Balances by period"
            } else {
                "Movement by period"
            },
            &self.company_name(company)?,
            &whole.label(),
            &columns,
        );
        let view = View {
            figures: &figures,
            width,
            sign: 1,
            ledgers: detail == Detail::Ledgers,
            depth: detail.depth().max(u8::from(group.is_none())),
        };
        let roots: Vec<i64> = match group {
            Some(group) => vec![group],
            None => Category::ALL
                .into_iter()
                .filter_map(|category| tree.root(category))
                .collect(),
        };
        for root in roots {
            tree.print(&mut table, root, &view, 0);
        }
        if group.is_none() {
            for (id, name) in tree.ledgers.get(&None).into_iter().flatten() {
                if let Some(values) = figures.get(id) {
                    view.row(&mut table, name, values, RowStyle::Normal, 0, Some(*id));
                }
            }
        }
        table
            .notes
            .push("Amounts are positive for debit and negative for credit.".into());
        Ok(table)
    }

    /// Value of stock entered as opening stock, which has no ledger posting.
    pub(crate) fn opening_stock_entered(&self, company: i64, through: &str) -> Result<i128> {
        let value: i64 = self.conn.read_row(
            "SELECT COALESCE(SUM((SELECT c.amount FROM stock_receipt_costs c
                    WHERE c.adjustment_id = a.id ORDER BY c.id DESC LIMIT 1)), 0)
             FROM stock_adjustments a
             WHERE a.company_id = ?1 AND a.date <= ?2 AND a.reason LIKE 'Opening stock%'",
            params![company, through],
            |r| r.get(0),
        )?;
        Ok(value.into())
    }

    pub(crate) fn stock_worth(
        &self,
        company: i64,
        date: &str,
    ) -> Result<Arc<HashMap<i64, StockWorth>>> {
        self.stock_worth_by(company, date, None)
    }

    /// The same with all items valued one way, whatever is chosen for them.
    pub(crate) fn stock_worth_by(
        &self,
        company: i64,
        date: &str,
        by: Option<Costing>,
    ) -> Result<Arc<HashMap<i64, StockWorth>>> {
        self.keep(&format!("stock worth {company} {date} {by:?}"), || {
            let year = self.financial_year(company, date)?;
            let start = parse_date(&year.from)?;
            let starts = (start.month(), start.day());
            crate::actual_cost::stock_worth(&self.conn, company, date, starts, by)
        })
    }

    /// Total value of stock, and how many items could not be valued.
    fn stock_value(&self, company: i64, date: &str) -> Result<(i128, usize)> {
        let worth = self.stock_worth(company, date)?;
        Ok((
            worth.values().filter_map(|item| item.value).sum(),
            worth.values().filter(|item| item.value.is_none()).count(),
        ))
    }

    fn trading(&self, company: i64, period: &Period) -> Result<Trading> {
        let before = period.day_before()?;
        let opening = self.stock_value(company, &before)?;
        let closing = self.stock_value(company, &period.to)?;
        Ok(Trading {
            opening_stock: opening.0 + self.opening_stock_entered(company, &period.to)?
                - self.opening_stock_entered(company, &before)?,
            closing_stock: closing.0,
            unvalued: closing.1,
        })
    }

    /// The year so far and how things stand, as the statements have them.
    pub fn key_figures(&self, company: i64, date: &str) -> Result<KeyFigures> {
        let _steady = self.steady()?;
        let year = Period::new(&self.financial_year(company, date)?.from, date)?;
        let tree = Tree::load(self, company)?;
        let trading = self.trading(company, &year)?;
        let mut figures = KeyFigures {
            expenses: trading.opening_stock - trading.closing_stock,
            from: year.from.clone(),
            ..KeyFigures::default()
        };
        for (id, values) in self.movements(company, &year)? {
            let moved = values[1] + values[2];
            match tree.categories[&id] {
                Category::Income => figures.income -= moved,
                Category::Expense => figures.expenses += moved,
                Category::Liability => figures.liabilities -= values[3],
                Category::Asset => figures.assets += values[3],
                Category::Equity => {}
            }
        }
        figures.profit = figures.income - figures.expenses;
        figures.assets += trading.closing_stock;
        Ok(figures)
    }

    /// Trading and profit and loss account, with stock valued at average cost.
    pub fn profit_and_loss_table(
        &self,
        company: i64,
        periods: &[Period],
        detail: Detail,
    ) -> Result<ReportTable> {
        let Some(current) = periods.first() else {
            return Err(Error::Validation("Choose a period".into()));
        };
        let tree = Tree::load(self, company)?;
        let width = periods.len();
        let mut figures = Figures::new();
        let mut stock = Vec::new();
        for (index, period) in periods.iter().enumerate() {
            for (id, values) in self.movements(company, period)? {
                figures.entry(id).or_insert_with(|| vec![0; width])[index] = values[1] + values[2];
            }
            stock.push(self.trading(company, period)?);
        }
        let labels: Vec<String> = periods.iter().map(Period::short).collect();
        let mut columns = vec![("Particulars", Text)];
        if width == 1 {
            columns.push(("Amount", Money));
        } else {
            columns.extend(labels.iter().map(|label| (label.as_str(), Money)));
        }
        let table = ReportTable::new(
            "Profit and loss",
            &self.company_name(company)?,
            // Pieces of a period come with the whole at the end.
            &periods
                .last()
                .filter(|last| last.from == current.from)
                .unwrap_or(current)
                .label(),
            &columns,
        );
        Ok(profit_statement(table, &tree, &figures, &stock, detail))
    }

    /// The statement of profit and loss under the heads of Schedule III,
    /// Division I. It is made from the ordinary profit and loss.
    pub fn schedule_three_profit_table(
        &self,
        company: i64,
        periods: &[Period],
        detail: Detail,
    ) -> Result<ReportTable> {
        let _steady = self.steady()?;
        let mut table = self.profit_and_loss_table(company, periods, Detail::Ledgers)?;
        let tree = Tree::load(self, company)?;
        let width = table.columns.len() - 1;
        let mut heads: HashMap<&str, Vec<(String, Vec<i128>, i64)>> = HashMap::new();
        let mut net = vec![0_i128; width];
        // What the ledgers leave of the profit is the change in stock.
        let mut stock = vec![0_i128; width];
        for row in std::mem::take(&mut table.rows) {
            let values: Vec<i128> = row.cells[1..]
                .iter()
                .map(|cell| match cell {
                    Cell::Number(value) => *value,
                    _ => 0,
                })
                .collect();
            let name = match &row.cells[0] {
                Cell::Text(name) => name.clone(),
                _ => String::new(),
            };
            let Some(ledger) = row.key else {
                // The last total is the net profit.
                if row.style == RowStyle::Total {
                    net = values;
                }
                continue;
            };
            let income = tree.categories[&ledger] == Category::Income;
            let head = if income {
                tree.head_among(INCOME_HEADS, ledger)
                    .unwrap_or(OTHER_INCOME)
            } else {
                tree.head_among(EXPENSE_HEADS, ledger)
                    .unwrap_or(OTHER_EXPENSES)
            };
            for (sum, value) in stock.iter_mut().zip(&values) {
                *sum += if income { *value } else { -value };
            }
            heads.entry(head).or_default().push((name, values, ledger));
        }
        for (sum, profit) in stock.iter_mut().zip(&net) {
            *sum -= profit;
        }
        table.title = "Statement of profit and loss, Schedule III".into();
        let print = |table: &mut ReportTable, head: &str| -> Vec<i128> {
            let mut sum = if head == STOCK_CHANGE {
                stock.clone()
            } else {
                vec![0; width]
            };
            let lines = heads.get(head);
            for (_, values, _) in lines.into_iter().flatten() {
                add(&mut sum, Some(values));
            }
            if lines.is_some() || sum.iter().any(|value| *value != 0) {
                line(table, head, &sum, RowStyle::Group);
            }
            if detail == Detail::Ledgers {
                for (name, values, ledger) in lines.into_iter().flatten() {
                    let mut cells: Vec<Cell> = vec![name.as_str().into()];
                    cells.extend(values.iter().map(|value| Cell::Number(*value)));
                    table.push_styled(cells, RowStyle::Normal, 1, Some(*ledger));
                }
            }
            sum
        };
        let mut income = vec![0; width];
        for head in [OPERATIONS, OTHER_INCOME] {
            let sum = print(&mut table, head);
            add(&mut income, Some(&sum));
        }
        line(&mut table, "Total income", &income, RowStyle::Total);
        let mut expenses = vec![0; width];
        for (_, head) in EXPENSE_HEADS.iter().filter(|(_, head)| *head != TAX) {
            let sum = print(&mut table, head);
            add(&mut expenses, Some(&sum));
        }
        line(&mut table, "Total expenses", &expenses, RowStyle::Total);
        let before: Vec<i128> = income.iter().zip(&expenses).map(|(a, b)| a - b).collect();
        line(&mut table, "Profit before tax", &before, RowStyle::Total);
        let tax = print(&mut table, TAX);
        let profit: Vec<i128> = before.iter().zip(&tax).map(|(a, b)| a - b).collect();
        line(
            &mut table,
            "Profit for the period",
            &profit,
            RowStyle::Total,
        );
        table.notes.push(
            "Ledgers are placed by their account group. To show them apart from other expenses, put ledgers in groups named Cost of materials consumed, Employee benefits expense, Finance costs, Depreciation and amortisation expense or Tax expense. Changes in inventories take in all stock, also raw materials. Exceptional items and earnings per share are not shown."
                .into(),
        );
        Ok(table)
    }

    /// Profit and loss with a column for each GSTIN of the company. Stock is
    /// not kept by GSTIN, so its change has a column of its own.
    pub fn profit_by_registration_table(
        &self,
        company: i64,
        period: &Period,
        detail: Detail,
    ) -> Result<ReportTable> {
        let tree = Tree::load(self, company)?;
        let mut ids = vec![crate::gst::MAIN];
        let mut names = vec!["Main".to_owned()];
        for r in self.gst_registrations(company)? {
            ids.push(r.id);
            names.push(r.name);
        }
        names.extend(["Stock".to_owned(), "Total".to_owned()]);
        let width = names.len();
        let mut figures = Figures::new();
        for (id, values) in self.movements(company, period)? {
            let row = figures.entry(id).or_insert_with(|| vec![0; width]);
            row[width - 1] = values[1] + values[2];
        }
        let mut statement = self.conn.prepare_cached(
            "SELECT p.ledger_id, COALESCE(r.registration_id, 0), SUM(p.amount)
             FROM vouchers v JOIN postings p ON p.voucher_id = v.id
             LEFT JOIN voucher_registrations r ON r.voucher_id = v.id
             WHERE v.company_id = ?1 AND v.date BETWEEN ?2 AND ?3
               AND NOT (v.date = ?2 AND EXISTS(
                    SELECT 1 FROM postings o JOIN company_controls c
                        ON c.opening_difference_ledger_id = o.ledger_id
                    WHERE o.voucher_id = v.id AND c.company_id = v.company_id))
             GROUP BY 1, 2",
        )?;
        let rows = statement.query_map(params![company, period.from, period.to], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })?;
        for row in rows {
            let (ledger, registration, amount) = row?;
            let index = ids
                .iter()
                .position(|id| *id == registration)
                .unwrap_or_default();
            figures.entry(ledger).or_insert_with(|| vec![0; width])[index] += i128::from(amount);
        }
        let whole = self.trading(company, period)?;
        let mut stock: Vec<Trading> = ids
            .iter()
            .map(|_| Trading {
                opening_stock: 0,
                closing_stock: 0,
                unvalued: 0,
            })
            .collect();
        stock.push(Trading {
            unvalued: 0,
            ..whole
        });
        stock.push(whole);
        let mut columns = vec![("Particulars", Text)];
        columns.extend(names.iter().map(|name| (name.as_str(), Money)));
        let table = ReportTable::new(
            "Profit and loss by GSTIN",
            &self.company_name(company)?,
            &period.label(),
            &columns,
        );
        let mut table = profit_statement(table, &tree, &figures, &stock, detail);
        table.notes.push(
            "Stock is not kept by GSTIN, so the profit of each is before the change in stock. Vouchers entered without choosing a GSTIN are under Main.".into(),
        );
        Ok(table)
    }

    /// The balance sheet under the heads of Schedule III, Division I, of the
    /// Companies Act. It is made from the ordinary balance sheet.
    pub fn schedule_three_table(
        &self,
        company: i64,
        dates: &[String],
        detail: Detail,
    ) -> Result<ReportTable> {
        let _steady = self.steady()?;
        let mut table = self.balance_sheet_table(company, dates, Detail::Ledgers)?;
        let tree = Tree::load(self, company)?;
        let width = table.columns.len() - 1;
        let rows = std::mem::take(&mut table.rows);
        let amounts = |row: &crate::tables::Row| -> Vec<i128> {
            let numbers = row.cells[1..].iter();
            numbers
                .map(|cell| {
                    if let Cell::Number(value) = cell {
                        *value
                    } else {
                        0
                    }
                })
                .collect()
        };
        type Lines = Vec<(String, Vec<i128>, Option<i64>)>;
        let mut heads: HashMap<(bool, &str), Lines> = HashMap::new();
        // The total of each side, and what is left of it after its ledgers.
        let mut totals = [vec![0; width], vec![0; width]];
        let mut left = totals.clone();
        let mut moved = vec![0_i128; width];
        let banks = tree
            .named("Bank Accounts")
            .map(|group| tree.members(group))
            .unwrap_or_default();
        let mut assets = false;
        for row in &rows {
            let values = amounts(row);
            let name = match &row.cells[0] {
                Cell::Text(name) => name.clone(),
                _ => String::new(),
            };
            if row.style == RowStyle::Total {
                assets = name == "Assets";
                totals[usize::from(assets)].clone_from(&values);
                left[usize::from(assets)] = values;
                continue;
            }
            // Groups are left out, as their ledgers follow.
            if row.style != RowStyle::Normal {
                continue;
            }
            let (head, name) = match row.key {
                Some(ledger) => (tree.schedule_head(ledger), name),
                None => (
                    RESERVES,
                    format!("Profit and loss: {}", name.to_lowercase()),
                ),
            };
            for (rest, value) in left[usize::from(assets)].iter_mut().zip(&values) {
                *rest -= value;
            }
            // Customers paid too much and suppliers owing money belong on the
            // other side, which makes both sides larger by the same amount.
            let other = match (assets, head) {
                (true, _) if row.key.is_some_and(|id| banks.contains(&id)) => {
                    Some((false, "Short-term borrowings"))
                }
                (true, "Trade receivables") => Some((false, "Other current liabilities")),
                (false, "Trade payables") => Some((true, "Short-term loans and advances")),
                _ => None,
            };
            let mut values = values;
            if let Some(other) = other.filter(|_| values.iter().any(|value| *value < 0)) {
                let over: Vec<i128> = values.iter().map(|value| (-value).max(0)).collect();
                for value in &mut values {
                    *value = (*value).max(0);
                }
                for (sum, value) in moved.iter_mut().zip(&over) {
                    *sum += value;
                }
                heads
                    .entry(other)
                    .or_default()
                    .push((name.clone(), over, row.key));
                if values.iter().all(|value| *value == 0) {
                    continue;
                }
            }
            heads
                .entry((assets, head))
                .or_default()
                .push((name, values, row.key));
        }
        for total in &mut totals {
            add(total, Some(&moved));
        }
        let [difference, stock] = left;
        for (key, name, values) in [
            (
                (false, UNPLACED),
                "Difference in opening balances",
                difference,
            ),
            ((true, INVENTORIES), "Closing stock", stock),
        ] {
            if values.iter().any(|value| *value != 0) {
                heads
                    .entry(key)
                    .or_default()
                    .push((name.into(), values, None));
            }
        }
        table.title = "Balance sheet, Schedule III".into();
        for (assets, title, parts) in SCHEDULE_THREE {
            let side = usize::from(*assets);
            line(&mut table, title, &totals[side], RowStyle::Total);
            let mut shown = vec![0; width];
            for (part, names) in *parts {
                let mut sum = vec![0; width];
                for (_, values, _) in names
                    .iter()
                    .filter_map(|n| heads.get(&(*assets, *n)))
                    .flatten()
                {
                    add(&mut sum, Some(values));
                }
                add(&mut shown, Some(&sum));
                if !names
                    .iter()
                    .any(|name| heads.contains_key(&(*assets, *name)))
                {
                    continue;
                }
                line(&mut table, part, &sum, RowStyle::Group);
                for name in *names {
                    let Some(lines) = heads.get(&(*assets, *name)) else {
                        continue;
                    };
                    let mut sum = vec![0; width];
                    for (_, values, _) in lines {
                        add(&mut sum, Some(values));
                    }
                    let mut push = |name: &str, values: &[i128], style, depth, key| {
                        let mut cells: Vec<Cell> = vec![name.into()];
                        cells.extend(values.iter().map(|value| Cell::Number(*value)));
                        table.push_styled(cells, style, depth, key);
                    };
                    push(name, &sum, RowStyle::Group, 1, None);
                    if detail == Detail::Ledgers {
                        for (name, values, key) in lines {
                            push(name, values, RowStyle::Normal, 2, *key);
                        }
                    }
                }
            }
            if shown != totals[side] {
                return Err(Error::Validation(
                    "The heads do not add up to the balance sheet. Check the books before using this report."
                        .into(),
                ));
            }
        }
        table.notes.push(
            "Ledgers are placed by their account group. Look over what is long-term and short-term, other balances on the other side than usual, and dues to small enterprises, which are not shown apart."
                .into(),
        );
        if moved.iter().any(|value| *value != 0) {
            table.notes.push(
                "Customers with a credit balance are under other current liabilities and suppliers with a debit balance under short-term loans and advances. Overdrawn bank accounts are under short-term borrowings. This makes both totals larger than in the usual balance sheet."
                    .into(),
            );
        }
        if heads.keys().any(|(_, head)| *head == UNPLACED) {
            table.notes.push(
                "Amounts without a head are in groups the schedule has no clear place for. Move those ledgers to another group."
                    .into(),
            );
        }
        Ok(table)
    }

    /// Balance sheet with closing stock and the profit to date.
    pub fn balance_sheet_table(
        &self,
        company: i64,
        dates: &[String],
        detail: Detail,
    ) -> Result<ReportTable> {
        if dates.is_empty() {
            return Err(Error::Validation("Choose a date".into()));
        }
        let tree = Tree::load(self, company)?;
        let width = dates.len();
        let mut figures = Figures::new();
        let mut stock = Vec::new();
        let mut earlier = Vec::new();
        for (index, date) in dates.iter().enumerate() {
            let year = self.financial_year(company, date)?;
            let period = Period::new(&year.from, date)?;
            for (id, values) in self.movements(company, &period)? {
                figures.entry(id).or_insert_with(|| vec![0; width])[index] = values[3];
            }
            let closing = self.stock_value(company, &period.to)?;
            stock.push(Trading {
                opening_stock: self.opening_stock_entered(company, &period.to)?,
                closing_stock: closing.0,
                unvalued: closing.1,
            });
            let before = period.day_before()?;
            let mut brought = 0;
            for (id, values) in self.movements(company, &Period::new(&before, &before)?)? {
                if matches!(tree.categories[&id], Category::Income | Category::Expense) {
                    brought -= values[3];
                }
            }
            let trading = self.trading(company, &period)?;
            // Profit of earlier years includes the change in stock until then.
            brought += trading.opening_stock - stock[index].opening_stock;
            earlier.push(brought);
        }
        let mut columns = vec![("Particulars", Text)];
        if width == 1 {
            columns.push(("Amount", Money));
        } else {
            columns.extend(dates.iter().map(|date| (date.as_str(), Money)));
        }
        let mut table = ReportTable::new(
            "Balance sheet",
            &self.company_name(company)?,
            &format!("As at {}", dates.iter().max().unwrap_or(&dates[0])),
            &columns,
        );
        let difference = crate::opening::control_id(&self.conn, company)?;
        let mut shown = figures.clone();
        let mut opening_difference = vec![0; width];
        if let Some(values) = difference.and_then(|id| shown.remove(&id)) {
            opening_difference = values.iter().map(|value| -value).collect();
        }
        for (index, value) in opening_difference.iter_mut().enumerate() {
            *value += stock[index].opening_stock;
        }
        let view = |sign| View {
            figures: &shown,
            width,
            sign,
            ledgers: detail == Detail::Ledgers,
            depth: detail.depth(),
        };
        let mut funds = vec![0; width];
        let section = |table: &mut ReportTable, category, sign: i128, total: &mut Vec<i128>| {
            if let Some(root) = tree.root(category) {
                for child in tree.children.get(&Some(root)).into_iter().flatten() {
                    tree.print(table, *child, &view(sign), 0);
                }
            }
            for (id, values) in &shown {
                if tree.categories[id] == category {
                    for (sum, value) in total.iter_mut().zip(values) {
                        *sum += value * sign;
                    }
                }
            }
            let root = tree.root(category);
            for (id, name) in tree
                .ledgers
                .get(&root)
                .into_iter()
                .chain(root.and_then(|_| tree.ledgers.get(&None)))
                .flatten()
            {
                if let Some(values) = shown.get(id).filter(|_| tree.categories[id] == category) {
                    view(sign).row(table, name, values, RowStyle::Normal, 0, Some(*id));
                }
            }
        };
        line(&mut table, "Liabilities", &vec![0; width], RowStyle::Total);
        let heading = table.rows.len() - 1;
        section(&mut table, Category::Equity, -1, &mut funds);
        section(&mut table, Category::Liability, -1, &mut funds);
        let mut profit = vec![0_i128; width];
        for (id, values) in &shown {
            if matches!(tree.categories[id], Category::Income | Category::Expense) {
                for (sum, value) in profit.iter_mut().zip(values) {
                    *sum -= value;
                }
            }
        }
        for (index, sum) in profit.iter_mut().enumerate() {
            *sum += stock[index].closing_stock - stock[index].opening_stock;
        }
        line(
            &mut table,
            "Profit and loss account",
            &profit,
            RowStyle::Group,
        );
        let this_year: Vec<i128> = profit.iter().zip(&earlier).map(|(a, b)| a - b).collect();
        for (name, values) in [("Earlier years", &earlier), ("Current year", &this_year)] {
            view(1).row(&mut table, name, values, RowStyle::Normal, 1, None);
        }
        if opening_difference.iter().any(|value| *value != 0) {
            line(
                &mut table,
                "Difference in opening balances",
                &opening_difference,
                RowStyle::Group,
            );
        }
        for (index, sum) in funds.iter_mut().enumerate() {
            *sum += profit[index] + opening_difference[index];
        }
        set_amounts(&mut table, heading, &funds);
        line(&mut table, "Assets", &vec![0; width], RowStyle::Total);
        let heading = table.rows.len() - 1;
        let mut assets = vec![0; width];
        section(&mut table, Category::Asset, 1, &mut assets);
        let closing: Vec<i128> = stock.iter().map(|t| t.closing_stock).collect();
        if closing.iter().any(|value| *value != 0) {
            line(&mut table, "Closing stock", &closing, RowStyle::Group);
        }
        for (sum, value) in assets.iter_mut().zip(&closing) {
            *sum += value;
        }
        set_amounts(&mut table, heading, &assets);
        if funds != assets {
            return Err(Error::Validation(
                "The balance sheet does not balance. Check the books before using this report."
                    .into(),
            ));
        }
        unvalued_note(&mut table, &stock);
        Ok(table)
    }

    /// Vouchers in date order.
    pub fn day_book_table(
        &self,
        company: i64,
        period: &Period,
        kind: Option<&str>,
        search: &str,
    ) -> Result<ReportTable> {
        let mut table = ReportTable::new(
            "Day book",
            &self.company_name(company)?,
            &period.label(),
            &[
                ("Date", Date),
                ("Type", Text),
                ("Number", Text),
                ("Particulars", Text),
                ("Amount", Money),
                ("Narration", Text),
                ("Voucher", Count),
            ],
        );
        let mut statement = self.conn.prepare_cached(
            "SELECT v.id, v.date, COALESCE(t.name, CASE v.kind WHEN 'Transfer' THEN 'Contra' ELSE v.kind END), v.reference, v.narration,
                    COALESCE(NULLIF((SELECT ABS(SUM(p.amount)) FROM postings p JOIN invoices i ON i.voucher_id = p.voucher_id AND i.party_ledger_id = p.ledger_id
                        WHERE p.voucher_id = v.id), 0), (SELECT SUM(p.amount) FROM postings p WHERE p.voucher_id = v.id AND p.amount > 0)),
                    (SELECT l.name FROM postings p JOIN ledgers l ON l.id = p.ledger_id
                     WHERE p.voucher_id = v.id ORDER BY p.id LIMIT 1),
                    v.kind
             FROM vouchers v
             LEFT JOIN voucher_details d ON d.voucher_id = v.id
             LEFT JOIN voucher_types t ON t.id = d.voucher_type_id
             WHERE v.company_id = ?1 AND v.date BETWEEN ?2 AND ?3 ORDER BY v.date, v.id",
        )?;
        let wanted = search.trim().to_lowercase();
        let mut rows = statement.query(params![company, period.from, period.to])?;
        let mut total = 0_i128;
        while let Some(r) = rows.next()? {
            let id: i64 = r.get(0)?;
            let (date, name, number, narration): (String, String, String, String) =
                (r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?);
            let amount: i64 = r.get::<_, Option<i64>>(5)?.unwrap_or(0);
            let particulars: String = r.get::<_, Option<String>>(6)?.unwrap_or_default();
            let base: String = r.get(7)?;
            if kind
                .is_some_and(|k| !k.eq_ignore_ascii_case(&name) && !k.eq_ignore_ascii_case(&base))
            {
                continue;
            }
            if !wanted.is_empty()
                && ![&number, &narration, &particulars]
                    .iter()
                    .any(|text| text.to_lowercase().contains(&wanted))
            {
                continue;
            }
            total += i128::from(amount);
            table.push_styled(
                vec![
                    date.into(),
                    name.into(),
                    number.into(),
                    particulars.into(),
                    amount.into(),
                    narration.into(),
                    id.into(),
                ],
                RowStyle::Normal,
                0,
                Some(id),
            );
        }
        table.push_styled(
            vec![
                "Total".into(),
                Cell::Empty,
                Cell::Empty,
                Cell::Empty,
                total.into(),
                Cell::Empty,
                Cell::Empty,
            ],
            RowStyle::Total,
            0,
            None,
        );
        Ok(table)
    }

    /// One ledger's entries with the accounts on the other side.
    pub fn ledger_table(&self, company: i64, ledger: i64, period: &Period) -> Result<ReportTable> {
        let mut register =
            self.ledger_register(company, ledger, Some(&period.from), Some(&period.to))?;
        if let Some(earlier) = self.earlier_income(company, &period.from)?.get(&ledger) {
            register.opening_balance -= earlier;
            register.closing_balance -= earlier;
            for entry in &mut register.entries {
                entry.running_balance -= earlier;
            }
        }
        // Opening entries made on the first day belong to the opening balance.
        let openings = self.opening_vouchers(company, &period.from)?;
        register.entries.retain(|entry| {
            let opening = openings.contains(&entry.voucher_id);
            if opening {
                register.opening_balance += i128::from(entry.amount);
            }
            !opening
        });
        let mut table = ReportTable::new(
            &register.ledger.name,
            &self.company_name(company)?,
            &period.label(),
            &[
                ("Date", Date),
                ("Particulars", Text),
                ("Type", Text),
                ("Number", Text),
                ("Debit", Money),
                ("Credit", Money),
                ("Balance", Money),
                ("Narration", Text),
                ("Voucher", Count),
            ],
        );
        let edge = |name: &str, balance: i128| -> Vec<Cell> {
            vec![
                Cell::Empty,
                name.into(),
                Cell::Empty,
                Cell::Empty,
                Cell::Empty,
                Cell::Empty,
                balance.into(),
                Cell::Empty,
                Cell::Empty,
            ]
        };
        table.push_styled(
            edge("Opening balance", register.opening_balance),
            RowStyle::Group,
            0,
            None,
        );
        let mut other = self.conn.prepare_cached(
            "SELECT l.name FROM postings p JOIN ledgers l ON l.id = p.ledger_id
             WHERE p.voucher_id = ?1 AND p.ledger_id != ?2 AND (p.amount > 0) != ?3
             ORDER BY ABS(p.amount) DESC, p.id LIMIT 2",
        )?;
        let mut kind = self.conn.prepare_cached(
            "SELECT COALESCE(t.name, v.kind) FROM vouchers v
             LEFT JOIN voucher_details d ON d.voucher_id = v.id
             LEFT JOIN voucher_types t ON t.id = d.voucher_type_id WHERE v.id = ?1",
        )?;
        for entry in &register.entries {
            let names = other
                .query_map(params![entry.voucher_id, ledger, entry.amount > 0], |r| {
                    r.get(0)
                })?
                .collect::<rusqlite::Result<Vec<String>>>()?;
            let particulars = match names.as_slice() {
                [] => "(as per details)".to_owned(),
                [one] => one.clone(),
                [first, ..] => format!("{first} and others"),
            };
            let kind: String = kind.query_row([entry.voucher_id], |r| r.get(0))?;
            table.push_styled(
                vec![
                    entry.date.as_str().into(),
                    particulars.into(),
                    kind.into(),
                    entry.reference.as_str().into(),
                    (entry.amount > 0).then_some(entry.amount).into(),
                    (entry.amount < 0)
                        .then_some(-i128::from(entry.amount))
                        .into(),
                    entry.running_balance.into(),
                    entry.narration.as_str().into(),
                    entry.voucher_id.into(),
                ],
                RowStyle::Normal,
                0,
                Some(entry.voucher_id),
            );
        }
        table.push_styled(
            edge("Closing balance", register.closing_balance),
            RowStyle::Total,
            0,
            None,
        );
        table
            .notes
            .push("Balances are positive for debit and negative for credit.".into());
        Ok(table)
    }

    /// Bills open on a date, from invoices and from bill references on
    /// ordinary vouchers. The amounts for each party always add up to the
    /// balance of its ledger.
    pub fn open_bills(&self, company: i64, as_of: &str) -> Result<Vec<OpenBill>> {
        let as_of = parse_date(as_of)?.to_string();
        let tree = Tree::load(self, company)?;
        let names: HashMap<i64, &str> = tree
            .ledgers
            .values()
            .flatten()
            .map(|(id, name)| (*id, name.as_str()))
            .collect();
        let mut bills: BTreeMap<(i64, String), OpenBill> = BTreeMap::new();
        let mut parties: HashSet<i64> = ["Sundry Debtors", "Sundry Creditors"]
            .into_iter()
            .filter_map(|name| tree.named(name))
            .flat_map(|group| tree.members(group))
            .collect();
        let mut enter =
            |party: i64, name: &str, date: Option<String>, due: Option<String>, amount: i128| {
                parties.insert(party);
                let bill = bills
                    .entry((party, name.trim().to_lowercase()))
                    .or_insert_with(|| OpenBill {
                        party_id: party,
                        party: names.get(&party).copied().unwrap_or_default().to_owned(),
                        reference: name.trim().to_owned(),
                        date: None,
                        due_date: None,
                        amount: 0,
                        on_account: false,
                    });
                bill.amount += amount;
                bill.date = bill.date.take().or(date);
                bill.due_date = bill.due_date.take().or(due);
            };
        for invoice in self.outstanding_invoices(company, &as_of)? {
            let sign = if invoice.kind == InvoiceKind::Sale {
                1
            } else {
                -1
            };
            enter(
                invoice.party_ledger_id,
                &invoice.bill_reference,
                Some(invoice.date),
                invoice.due_date,
                invoice.outstanding * sign,
            );
        }
        let mut statement = self.conn.prepare_cached(
            "SELECT b.ledger_id, b.name, COALESCE(b.bill_date, v.date), b.due_date, b.amount, b.kind
             FROM bill_references b JOIN vouchers v ON v.id = b.voucher_id
             WHERE b.company_id = ?1 AND v.date <= ?2 AND b.kind != 'On Account'
             ORDER BY v.date, b.id",
        )?;
        let mut rows = statement.query(params![company, as_of])?;
        while let Some(r) = rows.next()? {
            let kind: String = r.get(5)?;
            let opens = kind != "Agst Ref";
            enter(
                r.get(0)?,
                &r.get::<_, String>(1)?,
                opens.then(|| r.get(2)).transpose()?,
                r.get(3)?,
                r.get::<_, i64>(4)?.into(),
            );
        }
        let balances: HashMap<i64, i128> = self
            .balances_in_period(company, None, Some(&as_of))?
            .into_iter()
            .map(|balance| (balance.ledger.id, balance.amount.into()))
            .collect();
        let mut rest: HashMap<i64, i128> = parties
            .into_iter()
            .map(|party| (party, balances.get(&party).copied().unwrap_or(0)))
            .collect();
        let mut open: Vec<OpenBill> = bills
            .into_values()
            .filter(|bill| bill.amount != 0)
            .inspect(|bill| *rest.entry(bill.party_id).or_default() -= bill.amount)
            .collect();
        open.extend(
            rest.into_iter()
                .filter(|(_, amount)| *amount != 0)
                .map(|(party, amount)| OpenBill {
                    party_id: party,
                    party: names.get(&party).copied().unwrap_or_default().to_owned(),
                    reference: "On account".into(),
                    date: None,
                    due_date: None,
                    amount,
                    on_account: true,
                }),
        );
        open.sort_by(|a, b| {
            (a.party.to_lowercase(), a.on_account, &a.date, &a.reference).cmp(&(
                b.party.to_lowercase(),
                b.on_account,
                &b.date,
                &b.reference,
            ))
        });
        Ok(open)
    }

    /// Open bills, optionally for one party or one side.
    pub fn outstanding_table(
        &self,
        company: i64,
        as_of: &str,
        party: Option<i64>,
        side: Option<InvoiceKind>,
    ) -> Result<ReportTable> {
        let day = parse_date(as_of)?;
        let mut table = ReportTable::new(
            match side {
                Some(InvoiceKind::Sale) => "Bills receivable",
                Some(InvoiceKind::Purchase) => "Bills payable",
                None => "Outstanding bills",
            },
            &self.company_name(company)?,
            &format!("As at {day}"),
            &[
                ("Party", Text),
                ("Bill", Text),
                ("Supplier number", Text),
                ("Date", Date),
                ("Due", Date),
                ("Days overdue", Count),
                ("Receivable", Money),
                ("Payable", Money),
            ],
        );
        let theirs = self.supplier_numbers(company, &day.to_string())?;
        let (mut receivable, mut payable) = (0, 0);
        for bill in self.open_bills(company, as_of)? {
            let kind = if bill.amount > 0 {
                InvoiceKind::Sale
            } else {
                InvoiceKind::Purchase
            };
            if party.is_some_and(|id| id != bill.party_id) || side.is_some_and(|s| s != kind) {
                continue;
            }
            let overdue = overdue_days(&bill, day)?;
            receivable += bill.amount.max(0);
            payable += (-bill.amount).max(0);
            let their = theirs
                .get(&(bill.party_id, bill.reference.to_lowercase()))
                .filter(|_| !bill.on_account)
                .map_or("", String::as_str);
            table.push_styled(
                vec![
                    bill.party.into(),
                    bill.reference.into(),
                    their.into(),
                    bill.date.into(),
                    bill.due_date.into(),
                    overdue.into(),
                    (bill.amount > 0).then_some(bill.amount).into(),
                    (bill.amount < 0).then_some(-bill.amount).into(),
                ],
                RowStyle::Normal,
                0,
                Some(bill.party_id),
            );
        }
        table.push_styled(
            vec![
                "Total".into(),
                Cell::Empty,
                Cell::Empty,
                Cell::Empty,
                Cell::Empty,
                Cell::Empty,
                receivable.into(),
                payable.into(),
            ],
            RowStyle::Total,
            0,
            None,
        );
        table
            .notes
            .push("A bill without a due date counts as due on its own date.".into());
        Ok(table)
    }

    /// The numbers on the suppliers' own bills, by party and our bill name.
    fn supplier_numbers(
        &self,
        company: i64,
        as_of: &str,
    ) -> Result<HashMap<(i64, String), String>> {
        let mut statement = self.conn.prepare_cached(
            "SELECT i.party_ledger_id, COALESCE(b.reference, i.bill_reference, v.reference), i.external_reference
             FROM invoices i JOIN vouchers v ON v.id = i.voucher_id
             LEFT JOIN invoice_bill_splits b ON b.invoice_id = i.id
             WHERE i.company_id = ?1 AND i.kind = 'Purchase' AND v.date <= ?2
               AND COALESCE(i.external_reference, '') <> ''
               AND NOT EXISTS(SELECT 1 FROM invoice_reversals r WHERE r.invoice_id = i.id)",
        )?;
        let numbers = statement
            .query_map(params![company, as_of], |r| {
                let bill: String = r.get(1)?;
                Ok(((r.get(0)?, bill.trim().to_lowercase()), r.get(2)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(numbers)
    }

    /// Receivables or payables by party and days overdue.
    pub fn ageing_table(
        &self,
        company: i64,
        as_of: &str,
        side: InvoiceKind,
        limits: &[i64],
    ) -> Result<ReportTable> {
        let day = parse_date(as_of)?;
        if limits.is_empty() || limits[0] < 1 || limits.windows(2).any(|w| w[0] >= w[1]) {
            return Err(Error::Validation(
                "Enter the ageing limits in days, from the smallest to the largest".into(),
            ));
        }
        let mut names = vec!["Not due".to_owned()];
        let mut start = 1;
        for limit in limits {
            names.push(format!("{start} to {limit} days"));
            start = limit + 1;
        }
        names.push(format!("Over {} days", limits[limits.len() - 1]));
        let mut columns = vec![("Party", Text)];
        columns.extend(names.iter().map(|name| (name.as_str(), Money)));
        columns.extend([("On account", Money), ("Total", Money)]);
        let sign = if side == InvoiceKind::Sale { 1 } else { -1 };
        let mut table = ReportTable::new(
            if sign == 1 {
                "Receivables by age"
            } else {
                "Payables by age"
            },
            &self.company_name(company)?,
            &format!("As at {day}"),
            &columns,
        );
        let width = columns.len() - 1;
        let mut parties: BTreeMap<(String, i64), Vec<i128>> = BTreeMap::new();
        for bill in self.open_bills(company, as_of)? {
            let row = parties
                .entry((bill.party.clone(), bill.party_id))
                .or_insert_with(|| vec![0; width]);
            let column = if bill.on_account {
                width - 2
            } else {
                let days = overdue_days(&bill, day)?.unwrap_or(0);
                if days <= 0 {
                    0
                } else {
                    1 + limits.iter().take_while(|limit| days > **limit).count()
                }
            };
            row[column] += bill.amount * sign;
            row[width - 1] += bill.amount * sign;
        }
        let mut total = vec![0; width];
        for ((name, id), values) in parties.into_iter().filter(|(_, v)| v[width - 1] > 0) {
            add(&mut total, Some(&values));
            let mut cells: Vec<Cell> = vec![name.into()];
            cells.extend(values.into_iter().map(Cell::Number));
            table.push_styled(cells, RowStyle::Normal, 0, Some(id));
        }
        line(&mut table, "Total", &total, RowStyle::Total);
        Ok(table)
    }

    /// Opening, inward, outward and closing stock with their values.
    pub fn stock_summary_table(
        &self,
        company: i64,
        period: &Period,
        by: Option<Costing>,
    ) -> Result<ReportTable> {
        let before = self.stock_worth_by(company, &period.day_before()?, by)?;
        let after = self.stock_worth_by(company, &period.to, by)?;
        let mut table = ReportTable::new(
            "Stock summary",
            &self.company_name(company)?,
            &period.label(),
            &[
                ("Item", Text),
                ("Unit", Text),
                ("Opening", Quantity),
                ("Opening value", Money),
                ("Inward", Quantity),
                ("Outward", Quantity),
                ("Closing", Quantity),
                ("Rate", Money),
                ("Closing value", Money),
            ],
        );
        let mut totals = (0_i128, 0_i128);
        // Opening stock entered on the first day belongs to the opening column.
        let mut statement = self.conn.prepare_cached(
            "SELECT a.item_id, SUM(a.quantity), SUM(COALESCE((SELECT c.amount FROM stock_receipt_costs c
                    WHERE c.adjustment_id = a.id ORDER BY c.id DESC LIMIT 1), 0))
             FROM stock_adjustments a
             WHERE a.company_id = ?1 AND a.date = ?2 AND a.reason LIKE 'Opening stock%'
             GROUP BY a.item_id",
        )?;
        let entered: HashMap<i64, (i128, i128)> = statement
            .query_map(params![company, period.from], |r| {
                Ok((
                    r.get(0)?,
                    (r.get::<_, i64>(1)?.into(), r.get::<_, i64>(2)?.into()),
                ))
            })?
            .collect::<rusqlite::Result<_>>()?;
        let mut statement = self.conn.prepare_cached(
            "SELECT m.item_id, SUM(MAX(m.quantity, 0)), SUM(MAX(-m.quantity, 0))
             FROM warehouse_stock_movements m JOIN stock_items i ON i.id = m.item_id
             WHERE i.company_id = ?1 AND m.date BETWEEN ?2 AND ?3 GROUP BY m.item_id",
        )?;
        let moved: HashMap<i64, (i128, i128)> = statement
            .query_map(params![company, period.from, period.to], |r| {
                Ok((
                    r.get(0)?,
                    (r.get::<_, i64>(1)?.into(), r.get::<_, i64>(2)?.into()),
                ))
            })?
            .collect::<rusqlite::Result<_>>()?;
        for item in self.stock_items(company)? {
            let nothing = StockWorth {
                quantity: 0,
                value: Some(0),
            };
            let mut opening = before.get(&item.id).copied().unwrap_or(nothing);
            let entered = entered.get(&item.id).copied().unwrap_or((0, 0));
            opening.quantity += entered.0;
            opening.value = opening.value.map(|value| value + entered.1);
            let closing = after.get(&item.id).copied().unwrap_or(nothing);
            let (mut inward, outward) = moved.get(&item.id).copied().unwrap_or((0, 0));
            inward -= entered.0;
            let rate = closing
                .value
                .filter(|_| closing.quantity > 0)
                .map(|value| (value * 1000 + closing.quantity / 2) / closing.quantity);
            totals.0 += opening.value.unwrap_or(0);
            totals.1 += closing.value.unwrap_or(0);
            table.push_styled(
                vec![
                    item.name.as_str().into(),
                    item.unit.as_str().into(),
                    opening.quantity.into(),
                    opening.value.into(),
                    inward.into(),
                    outward.into(),
                    closing.quantity.into(),
                    rate.into(),
                    closing.value.into(),
                ],
                RowStyle::Normal,
                0,
                Some(item.id),
            );
        }
        table.push_styled(
            vec![
                "Total".into(),
                Cell::Empty,
                Cell::Empty,
                totals.0.into(),
                Cell::Empty,
                Cell::Empty,
                Cell::Empty,
                Cell::Empty,
                totals.1.into(),
            ],
            RowStyle::Total,
            0,
            None,
        );
        let unvalued = after.values().filter(|item| item.value.is_none()).count();
        if unvalued > 0 {
            table.notes.push(format!(
                "{unvalued} items have no value because none of their receipts has a cost."
            ));
        }
        let others = self.item_costings(company)?;
        let others = others.values().filter(|c| **c != Costing::Average).count();
        match by {
            Some(by) => table.notes.push(format!(
                "Everything is valued by {} here. The accounts use the method of each item.",
                by.name()
            )),
            None if others > 0 => table.notes.push(format!(
                "{others} items are valued by a method of their own and the rest at average cost. See item valuation."
            )),
            None => {}
        }
        Ok(table)
    }

    /// The usual ratios and key figures for a period.
    pub fn ratio_table(&self, company: i64, period: &Period) -> Result<ReportTable> {
        let tree = Tree::load(self, company)?;
        let figures = self.movements(company, period)?;
        let trading = self.trading(company, period)?;
        let sum = |name: &str, column: usize| {
            tree.named(name)
                .map_or(0, |group| tree.total(group, &figures, 4)[column])
        };
        let movement = |name: &str| sum(name, 1) + sum(name, 2);
        let statement =
            self.profit_and_loss_table(company, std::slice::from_ref(period), Detail::Groups)?;
        let profit = |name: &str| {
            statement
                .rows
                .iter()
                .find(|row| row.cells[0] == name.into())
                .map_or(0, |row| match row.cells[1] {
                    Cell::Number(value) => value,
                    _ => 0,
                })
        };
        let sales = -movement("Sales Accounts");
        let current_assets = sum("Current Assets", 3) + trading.closing_stock;
        let current_liabilities = -sum("Current Liabilities", 3);
        let debtors = sum("Sundry Debtors", 3);
        let creditors = -sum("Sundry Creditors", 3);
        let cost = sales - profit("Gross profit");
        let average_stock = (trading.opening_stock + trading.closing_stock) / 2;
        let days = (parse_date(&period.to)? - parse_date(&period.from)?).num_days() + 1;
        let loans = -sum("Loans (Liability)", 3);
        let capital =
            -(sum("Capital Account", 3) + sum("Reserves & Surplus", 3)) + profit("Net profit");
        let mut table = ReportTable::new(
            "Ratios",
            &self.company_name(company)?,
            &period.label(),
            &[("Figure", Text), ("Value", Text)],
        );
        let money = |value: i128| crate::tables::grouped(value, 2, true);
        let ratio = |top: i128, bottom: i128| {
            if bottom == 0 {
                "n/a".to_owned()
            } else {
                format!("{:.2} : 1", top as f64 / bottom as f64)
            }
        };
        let percent = |top: i128, bottom: i128| {
            if bottom == 0 {
                "n/a".to_owned()
            } else {
                format!("{:.2} %", top as f64 * 100.0 / bottom as f64)
            }
        };
        for (name, value) in [
            (
                "Working capital",
                money(current_assets - current_liabilities),
            ),
            ("Cash in hand", money(sum("Cash-in-Hand", 3))),
            ("Bank accounts", money(sum("Bank Accounts", 3))),
            ("Sundry debtors", money(debtors)),
            ("Sundry creditors", money(creditors)),
            ("Sales", money(sales)),
            ("Purchases", money(movement("Purchase Accounts"))),
            ("Closing stock", money(trading.closing_stock)),
            ("Net profit", money(profit("Net profit"))),
            ("Current ratio", ratio(current_assets, current_liabilities)),
            (
                "Quick ratio",
                ratio(
                    current_assets - trading.closing_stock - sum("Stock-in-Hand", 3),
                    current_liabilities,
                ),
            ),
            ("Debt to equity", ratio(loans, capital)),
            (
                "Gross profit on sales",
                percent(profit("Gross profit"), sales),
            ),
            ("Net profit on sales", percent(profit("Net profit"), sales)),
            ("Return on capital", percent(profit("Net profit"), capital)),
            ("Stock turnover", ratio(cost, average_stock)),
            (
                "Debtors turnover in days",
                if sales == 0 {
                    "n/a".into()
                } else {
                    format!("{:.0} days", debtors as f64 / sales as f64 * days as f64)
                },
            ),
        ] {
            table.push(vec![name.into(), value.into()]);
        }
        Ok(table)
    }

    /// Cash and bank movements by month.
    pub fn cash_flow_table(&self, company: i64, period: &Period) -> Result<ReportTable> {
        let report = self.cash_flow_report(company, Some(&period.from), Some(&period.to))?;
        let mut months: BTreeMap<String, (i128, i128)> = BTreeMap::new();
        for entry in &report.entries {
            let month = months.entry(entry.date[..7].to_owned()).or_default();
            if entry.amount > 0 {
                month.0 += entry.amount;
            } else {
                month.1 -= entry.amount;
            }
        }
        let mut table = ReportTable::new(
            "Cash flow",
            &self.company_name(company)?,
            &period.label(),
            &[
                ("Month", Text),
                ("Inflow", Money),
                ("Outflow", Money),
                ("Balance", Money),
            ],
        );
        let mut balance = report.opening;
        table.push_styled(
            vec![
                "Opening balance".into(),
                Cell::Empty,
                Cell::Empty,
                balance.into(),
            ],
            RowStyle::Group,
            0,
            None,
        );
        let mut total = (0, 0);
        for (month, (inflow, outflow)) in months {
            balance += inflow - outflow;
            total.0 += inflow;
            total.1 += outflow;
            table.push(vec![
                month.into(),
                inflow.into(),
                outflow.into(),
                balance.into(),
            ]);
        }
        table.push_styled(
            vec![
                "Total".into(),
                total.0.into(),
                total.1.into(),
                report.closing.into(),
            ],
            RowStyle::Total,
            0,
            None,
        );
        for (class, totals) in &report.totals {
            table.push_styled(
                vec![
                    format!("{} activities", class.label()).into(),
                    totals.inflows.into(),
                    totals.outflows.into(),
                    (totals.inflows - totals.outflows).into(),
                ],
                RowStyle::Normal,
                1,
                None,
            );
        }
        Ok(table)
    }

    /// Vouchers that deserve a second look: negative cash or stock, missing
    /// numbers and repeated references.
    pub fn exception_table(&self, company: i64, period: &Period) -> Result<ReportTable> {
        let mut table = ReportTable::new(
            "Exceptions",
            &self.company_name(company)?,
            &period.label(),
            &[
                ("Check", Text),
                ("Subject", Text),
                ("Date", Date),
                ("Detail", Text),
            ],
        );
        let tree = Tree::load(self, company)?;
        for name in ["Cash-in-Hand", "Bank Accounts"] {
            let Some(group) = tree.named(name) else {
                continue;
            };
            for id in tree.members(group) {
                let register =
                    self.ledger_register(company, id, Some(&period.from), Some(&period.to))?;
                let mut days: BTreeMap<&str, i128> = BTreeMap::new();
                for entry in &register.entries {
                    days.insert(&entry.date, entry.running_balance);
                }
                let first = days.into_iter().find(|(_, balance)| *balance < 0);
                if let Some((date, balance)) = first {
                    table.push(vec![
                        format!(
                            "Negative {}",
                            if name == "Cash-in-Hand" {
                                "cash"
                            } else {
                                "bank balance"
                            }
                        )
                        .into(),
                        register.ledger.name.as_str().into(),
                        date.into(),
                        format!(
                            "Balance falls to {}",
                            crate::tables::grouped(balance, 2, true)
                        )
                        .into(),
                    ]);
                }
            }
        }
        for balance in self.stock_balances(company, Some(&period.to))? {
            if balance.quantity < 0 {
                table.push(vec![
                    "Negative stock".into(),
                    balance.item.name.as_str().into(),
                    period.to.as_str().into(),
                    format!(
                        "{} {}",
                        crate::format_quantity(balance.quantity),
                        balance.item.unit
                    )
                    .into(),
                ]);
            }
        }
        let mut statement = self.conn.prepare_cached(
            "SELECT COALESCE(t.name, v.kind), v.reference, MIN(v.date), COUNT(*)
             FROM vouchers v LEFT JOIN voucher_details d ON d.voucher_id = v.id
             LEFT JOIN voucher_types t ON t.id = d.voucher_type_id
             WHERE v.company_id = ?1 AND v.date BETWEEN ?2 AND ?3
               AND v.kind IN ('Sales', 'Credit note', 'Debit note')
             GROUP BY 1, lower(v.reference) HAVING COUNT(*) > 1 OR v.reference = '' ORDER BY 3",
        )?;
        let mut rows = statement.query(params![company, period.from, period.to])?;
        while let Some(r) = rows.next()? {
            let (kind, reference, date, count): (String, String, String, i64) =
                (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?);
            table.push(vec![
                if reference.is_empty() {
                    "Missing number"
                } else {
                    "Repeated number"
                }
                .into(),
                format!("{kind} {reference}").trim().into(),
                date.into(),
                format!("{count} vouchers").into(),
            ]);
        }
        let supplies = self.all_gst_supplies(company, &period.from, &period.to)?;
        let mut seen: BTreeMap<String, BTreeSet<u64>> = BTreeMap::new();
        let mut note = |number: &str| {
            let prefix = number.trim_end_matches(|c: char| c.is_ascii_digit());
            if let Ok(value) = number[prefix.len()..].parse() {
                seen.entry(prefix.to_owned()).or_default().insert(value);
            }
        };
        for supply in supplies.iter().filter(|s| s.outward && !s.note) {
            note(&supply.number);
        }
        for number in self.cancelled_numbers(company, "Sales", &period.from, &period.to)? {
            note(&number);
        }
        for (prefix, numbers) in seen {
            let (Some(first), Some(last)) = (numbers.first(), numbers.last()) else {
                continue;
            };
            let missing: Vec<u64> = if last - first > 10 * numbers.len() as u64 {
                Vec::new()
            } else {
                (*first..*last).filter(|n| !numbers.contains(n)).collect()
            };
            if !missing.is_empty() {
                let list: Vec<String> = missing
                    .iter()
                    .take(10)
                    .map(|n| format!("{prefix}{n}"))
                    .collect();
                table.push(vec![
                    "Gap in invoice numbers".into(),
                    format!("Sales {prefix}").trim().into(),
                    Cell::Empty,
                    format!("{} missing: {}", missing.len(), list.join(", ")).into(),
                ]);
            }
        }
        Ok(table)
    }

    /// The number after the highest one used for this kind of voucher in the
    /// financial year.
    pub fn next_voucher_number(
        &self,
        company: i64,
        kind: crate::VoucherKind,
        date: &str,
    ) -> Result<String> {
        if let Some(series) = self.branch_series(company, kind)? {
            return self.next_type_number(company, &series, date);
        }
        if let Some(own) = self.customised_type(company, kind)? {
            return self.next_type_number(company, &own, date);
        }
        let year = self.financial_year(company, date)?;
        // Branches with a series of their own do not move this one on.
        let mut branches = Vec::new();
        let day = parse_date(date)?;
        for r in self.gst_registrations(company)? {
            if !r.prefix(kind).is_empty() {
                let prefix = crate::voucher_types::fill(r.prefix(kind), day, &year);
                branches.push(prefix.to_ascii_lowercase());
            }
        }
        // Monthly journals and types with their own prefix are numbered apart.
        // Numbers of twenty digits and more are not counted on.
        let count = crate::indexes::COUNT;
        let mut statement = self.conn.prepare_cached(&format!(
            "SELECT reference FROM vouchers INDEXED BY vouchers_by_count
             WHERE company_id = ?1 AND kind = ?2 AND date BETWEEN ?3 AND ?4
               AND reference GLOB '*[0-9]' AND reference NOT GLOB 'MJ-[0-9]*' AND {count} < 1000000000000000000
               AND NOT EXISTS (SELECT 1 FROM voucher_details d JOIN voucher_types t ON t.id = d.voucher_type_id
                   WHERE d.voucher_id = vouchers.id AND (t.prefix || t.suffix != '' OR t.numbering = 'Manual'))
               AND NOT EXISTS (SELECT 1 FROM json_each(?5) b WHERE lower(substr(reference, 1, length(b.value))) = b.value)
             ORDER BY {count} DESC, date LIMIT 1",
        ))?;
        let mut rows = statement
            .query_map(
                params![
                    company,
                    kind.as_str(),
                    year.from,
                    year.to,
                    serde_json::json!(branches).to_string()
                ],
                |r| r.get::<_, String>(0),
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows.extend(self.cancelled_numbers(
            company,
            crate::voucher_types::base_name(kind),
            &year.from,
            &year.to,
        )?);
        rows.retain(|number| {
            let number = number.to_ascii_lowercase();
            !branches.iter().any(|b| number.starts_with(b.as_str()))
        });
        Ok(following(&rows))
    }

    /// The number after the highest one on orders, quotations or notes.
    pub fn next_document_number(&self, company: i64, papers: Papers) -> Result<String> {
        let table = match papers {
            Papers::Orders => "orders",
            Papers::Quotations => "quotations",
            Papers::Notes => "stock_notes",
        };
        let rows = self
            .conn
            .prepare_cached(&format!(
                "SELECT reference FROM {table} WHERE company_id = ?1"
            ))?
            .query_map([company], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(following(&rows))
    }

    /// Run a read-only SQL query.
    pub fn query_table(&self, sql: &str) -> Result<ReportTable> {
        let sql = required(sql, "The query")?;
        let mut statement = self.conn.prepare(sql)?;
        if !statement.readonly() || statement.column_count() == 0 {
            return Err(Error::Validation(
                "Only queries that read data are allowed".into(),
            ));
        }
        let names: Vec<String> = statement
            .column_names()
            .into_iter()
            .map(str::to_owned)
            .collect();
        let columns: Vec<_> = names.iter().map(|name| (name.as_str(), Text)).collect();
        let mut table = ReportTable::new("Query", "", "", &columns);
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let mut cells = Vec::with_capacity(names.len());
            for index in 0..names.len() {
                use rusqlite::types::ValueRef;
                cells.push(match row.get_ref(index)? {
                    ValueRef::Null => Cell::Empty,
                    ValueRef::Integer(value) => Cell::Text(value.to_string()),
                    ValueRef::Real(value) => Cell::Text(value.to_string()),
                    ValueRef::Text(value) => {
                        Cell::Text(String::from_utf8_lossy(value).into_owned())
                    }
                    ValueRef::Blob(value) => Cell::Text(format!("({} bytes)", value.len())),
                });
            }
            table.push(cells);
        }
        Ok(table)
    }
}

fn overdue_days(bill: &OpenBill, day: NaiveDate) -> Result<Option<i64>> {
    bill.due_date
        .as_ref()
        .or(bill.date.as_ref())
        .map(|date| Ok((day - parse_date(date)?).num_days().max(0)))
        .transpose()
}

fn set_amounts(table: &mut ReportTable, row: usize, values: &[i128]) {
    for (cell, value) in table.rows[row].cells[1..].iter_mut().zip(values) {
        *cell = Cell::Number(*value);
    }
}

/// The lines of a profit and loss account, one column for each trading figure.
fn profit_statement(
    mut table: ReportTable,
    tree: &Tree,
    figures: &Figures,
    stock: &[Trading],
    detail: Detail,
) -> ReportTable {
    let width = stock.len();
    let direct: Vec<i64> = [
        "Sales Accounts",
        "Direct Incomes",
        "Purchase Accounts",
        "Direct Expenses",
    ]
    .into_iter()
    .filter_map(|name| tree.named(name))
    .collect();
    let mut trading_ledgers = HashSet::new();
    let mut gross = vec![0_i128; width];
    let view = |sign| View {
        figures,
        width,
        sign,
        ledgers: detail == Detail::Ledgers,
        depth: detail.depth(),
    };
    let stock_line = |pick: fn(&Trading) -> i128| stock.iter().map(pick).collect::<Vec<_>>();
    let opening = stock_line(|t| t.opening_stock);
    let closing = stock_line(|t| t.closing_stock);
    let shown = opening.iter().chain(&closing).any(|value| *value != 0);
    for id in &direct {
        let income = tree.groups[id].category == Category::Income;
        tree.print(&mut table, *id, &view(if income { -1 } else { 1 }), 0);
        for (sum, value) in gross.iter_mut().zip(tree.total(*id, figures, width)) {
            *sum -= value;
        }
        trading_ledgers.extend(tree.members(*id));
    }
    if shown {
        line(&mut table, "Opening stock", &opening, RowStyle::Group);
        line(&mut table, "Closing stock", &closing, RowStyle::Group);
    }
    for (index, sum) in gross.iter_mut().enumerate() {
        *sum += closing[index] - opening[index];
    }
    line(&mut table, "Gross profit", &gross, RowStyle::Total);
    let mut net = gross;
    // Whatever is not part of trading, including groups made by the user.
    for category in [Category::Income, Category::Expense] {
        let sign = if category == Category::Income { -1 } else { 1 };
        let Some(root) = tree.root(category) else {
            continue;
        };
        for child in tree.children.get(&Some(root)).into_iter().flatten() {
            if !direct.contains(child) {
                tree.print(&mut table, *child, &view(sign), 0);
            }
        }
        let loose = tree
            .ledgers
            .get(&Some(root))
            .into_iter()
            .chain(tree.ledgers.get(&None))
            .flatten();
        for (id, name) in loose {
            if let Some(values) = figures
                .get(id)
                .filter(|_| tree.categories[id] == category && !trading_ledgers.contains(id))
            {
                view(sign).row(&mut table, name, values, RowStyle::Normal, 0, Some(*id));
            }
        }
    }
    for (id, values) in figures {
        if matches!(tree.categories[id], Category::Income | Category::Expense)
            && !trading_ledgers.contains(id)
        {
            for (sum, value) in net.iter_mut().zip(values) {
                *sum -= value;
            }
        }
    }
    line(&mut table, "Net profit", &net, RowStyle::Total);
    unvalued_note(&mut table, stock);
    table
}

fn unvalued_note(table: &mut ReportTable, stock: &[Trading]) {
    if stock[0].unvalued > 0 {
        table.notes.push(format!(
            "Closing stock leaves out {} items because none of their receipts has a cost.",
            stock[0].unvalued
        ));
    }
}
