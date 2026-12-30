//! Salary structures, attendance and the monthly payroll run.
use crate::sharing::Cached as _;
use crate::{
    parse_date,
    payroll::{PayAmount, PayHead, PayHeadKind, PayrollDraft},
    required,
    tables::{escape, grouped, rupees_in_words, ColumnKind as Column, ReportTable, RowStyle},
    Error, Result, Store, VoucherKind,
};
use chrono::{Datelike, Days, Months, NaiveDate};
use rusqlite::{params, Connection, OptionalExtension};
use std::{
    collections::{HashMap, HashSet},
    fmt::Write as _,
};

pub(crate) const TABLES: &[&str] = &["salary_lines", "attendance", "pay_head_slabs"];

pub(crate) fn migrate_slabs(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS pay_head_slabs(
            id INTEGER PRIMARY KEY,
            company_id INTEGER NOT NULL REFERENCES companies(id),
            head_id INTEGER NOT NULL REFERENCES payroll_heads(id),
            month INTEGER NOT NULL CHECK(month BETWEEN 0 AND 12),
            above INTEGER NOT NULL CHECK(above >= 0),
            amount INTEGER NOT NULL CHECK(amount >= 0),
            UNIQUE(head_id, month, above)
        );",
    )?;
    let known: bool = conn.read_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('salary_lines') WHERE name = 'slab')",
        [],
        |row| row.get(0),
    )?;
    if !known {
        conn.execute_batch("ALTER TABLE salary_lines ADD COLUMN slab INTEGER NOT NULL DEFAULT 0")?;
    }
    Ok(())
}

/// Fixed amounts by the earnings of a month, as for professional tax.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Slab {
    /// 1 to 12 for a month with its own amounts, 0 for all others.
    pub month: u32,
    pub above: i64,
    pub amount: i64,
}

/// Pay heads as the salary needs them.
struct Heads {
    kinds: HashMap<i64, PayHeadKind>,
    slabs: HashMap<i64, Vec<Slab>>,
}

impl Heads {
    fn slab(&self, head: i64, earned: i128, month: u32) -> i128 {
        let all = self.slabs.get(&head).map_or(&[][..], Vec::as_slice);
        let own = all.iter().any(|slab| slab.month == month);
        all.iter()
            .filter(|slab| slab.month == if own { month } else { 0 })
            .filter(|slab| earned > slab.above.into())
            .max_by_key(|slab| slab.above)
            .map_or(0, |slab| slab.amount.into())
    }
}

pub(crate) fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS salary_lines(
            id INTEGER PRIMARY KEY,
            company_id INTEGER NOT NULL REFERENCES companies(id),
            employee_id INTEGER NOT NULL REFERENCES payroll_employees(id),
            from_date TEXT NOT NULL,
            position INTEGER NOT NULL,
            head_id INTEGER NOT NULL REFERENCES payroll_heads(id),
            amount INTEGER CHECK(amount >= 0),
            percent INTEGER CHECK(percent > 0),
            base TEXT NOT NULL,
            ceiling INTEGER CHECK(ceiling > 0),
            only_to INTEGER CHECK(only_to > 0),
            rounding TEXT NOT NULL,
            CHECK((amount IS NULL) != (percent IS NULL)),
            UNIQUE(employee_id, from_date, head_id)
        );
        CREATE TABLE IF NOT EXISTS attendance(
            id INTEGER PRIMARY KEY,
            company_id INTEGER NOT NULL REFERENCES companies(id),
            employee_id INTEGER NOT NULL REFERENCES payroll_employees(id),
            month TEXT NOT NULL,
            paid_days INTEGER NOT NULL CHECK(paid_days >= 0),
            of_days INTEGER NOT NULL CHECK(of_days > 0 AND paid_days <= of_days),
            UNIQUE(employee_id, month)
        );",
    )?;
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rounding {
    /// To the nearest rupee.
    Nearest,
    /// Up to the next rupee.
    Up,
    /// To the paisa.
    Exact,
}
impl Rounding {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Nearest => "nearest",
            Self::Up => "up",
            Self::Exact => "exact",
        }
    }
    pub fn parse(text: &str) -> Result<Self> {
        [Self::Nearest, Self::Up, Self::Exact]
            .into_iter()
            .find(|r| r.as_str() == text)
            .ok_or_else(|| Error::Validation("Round to nearest, up or exact".into()))
    }
    /// Value given as a fraction, in hundredths.
    fn apply(self, top: i128, bottom: i128) -> i128 {
        match self {
            Self::Nearest => (top * 2 + bottom * 100) / (bottom * 200) * 100,
            Self::Up => (top + bottom * 100 - 1) / (bottom * 100) * 100,
            Self::Exact => (top * 2 + bottom) / (bottom * 2),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pay {
    /// A fixed amount for a full month.
    Fixed(i64),
    /// Thousandths of a percent of other heads.
    Percent(i64),
    /// By the slabs of the pay head.
    Slab,
    /// A rate for each hour, piece or other unit of work recorded for a month.
    PerUnit { rate: i64, unit: String },
    /// A percentage of the full month's base for each unit, with so many units
    /// in a month, as for overtime at twice the usual pay for an hour.
    PercentPerUnit {
        percent: i64,
        unit: String,
        month_has: i64,
    },
}

#[derive(Debug, Clone)]
pub struct SalaryLine {
    pub head_id: i64,
    pub pay: Pay,
    /// Heads the percentage applies to. Empty means all earnings.
    pub base: Vec<i64>,
    /// The percentage applies to no more than this, as for provident fund.
    pub ceiling: Option<i64>,
    /// Take this head's amount off, as the pension from the employer's share.
    pub less: Option<i64>,
    /// Leave the head out when a full month's base is above this, as for
    /// employees' state insurance.
    pub only_to: Option<i64>,
    pub rounding: Rounding,
}

/// A salary worked out but not posted.
#[derive(Debug, Clone)]
pub struct SalarySlip {
    pub employee_id: i64,
    pub employee: String,
    pub paid_days: i64,
    pub of_days: i64,
    pub amounts: Vec<PayAmount>,
}

/// Stands for the ceiling the law sets for provident fund wages, which changes.
pub const LEGAL_CEILING: i64 = i64::MAX;

/// Provident fund, pension and deposit insurance wages of a month, in
/// hundredths: up to 15,000 until 16 September 2026 and up to 25,000 since.
/// The days of that September count at their own ceiling.
pub fn legal_fund_wages(wages: i128, month: NaiveDate) -> i128 {
    let (old, new) = (wages.min(1_500_000), wages.min(2_500_000));
    match (month.year(), month.month()) {
        (2026, 9) => (old * 16 + new * 14 + 15) / 30,
        when if when > (2026, 9) => new,
        _ => old,
    }
}

pub(crate) fn capped(wages: i128, ceiling: Option<i64>, month: NaiveDate) -> i128 {
    match ceiling {
        Some(LEGAL_CEILING) => legal_fund_wages(wages, month),
        Some(most) => wages.min(most.into()),
        None => wages,
    }
}

/// First and last day of a month written as 2026-04.
pub fn month_days(month: &str) -> Result<(NaiveDate, NaiveDate)> {
    let bad = || Error::Validation("Give the month as YYYY-MM, such as 2026-04".into());
    if month.len() != 7 {
        return Err(bad());
    }
    let first = parse_date(&format!("{month}-01")).map_err(|_| bad())?;
    let last = first
        .checked_add_months(Months::new(1))
        .and_then(|date| date.checked_sub_days(Days::new(1)))
        .ok_or_else(bad)?;
    Ok((first, last))
}

/// Amounts for one month. Fixed earnings follow the days paid. Percentages
/// follow the heads they are based on.
fn work_out(
    lines: &[SalaryLine],
    heads: &Heads,
    (paid, of): (i64, i64),
    month: NaiveDate,
    // Heads that stay in although the pay is above their limit by now.
    covered: &HashSet<i64>,
    // Units of work done, or one of each to try the lines.
    work: Option<&HashMap<String, i64>>,
) -> Result<Vec<PayAmount>> {
    let kinds = &heads.kinds;
    let earning = |line: &SalaryLine| kinds.get(&line.head_id) == Some(&PayHeadKind::Earning);
    // Amounts for a full month and for the days paid.
    let mut found: HashMap<i64, (i128, i128)> = HashMap::new();
    let mut waiting: Vec<&SalaryLine> = Vec::new();
    let done = |unit: &str| -> i128 {
        work.map_or(1000, |work| {
            work.get(&unit.to_lowercase()).copied().unwrap_or(0)
        })
        .into()
    };
    for line in lines {
        match &line.pay {
            Pay::Fixed(amount) => {
                let full = i128::from(*amount);
                let part = if earning(line) {
                    line.rounding
                        .apply(full * i128::from(paid), i128::from(of))
                        .min(full)
                } else {
                    full
                };
                found.insert(line.head_id, (full, part));
            }
            // Not part of the usual pay, so limits on a full month leave it out.
            Pay::PerUnit { rate, unit } => {
                let part = line.rounding.apply(i128::from(*rate) * done(unit), 1000);
                found.insert(line.head_id, (0, part));
            }
            Pay::Percent(_) | Pay::Slab | Pay::PercentPerUnit { .. } => waiting.push(line),
        }
    }
    // Earnings first, since the rest can depend on all of them.
    waiting.sort_by_key(|line| !earning(line));
    while !waiting.is_empty() {
        let before = waiting.len();
        let earnings_open = waiting.iter().any(|line| earning(line));
        let mut next = Vec::new();
        for line in waiting {
            let ready = if line.base.is_empty() {
                !earnings_open
            } else {
                line.base.iter().all(|head| found.contains_key(head))
            } && line.less.is_none_or(|head| found.contains_key(&head));
            if !ready {
                next.push(line);
                continue;
            }
            let (full, part) = if line.base.is_empty() {
                lines
                    .iter()
                    .filter(|line| earning(line))
                    .filter_map(|line| found.get(&line.head_id))
                    .fold((0, 0), |sum, one| (sum.0 + one.0, sum.1 + one.1))
            } else {
                line.base
                    .iter()
                    .filter_map(|head| found.get(head))
                    .fold((0, 0), |sum, one| (sum.0 + one.0, sum.1 + one.1))
            };
            let share = |base: i128| {
                let percent = match &line.pay {
                    Pay::Percent(percent) => *percent,
                    _ => return heads.slab(line.head_id, base, month.month()),
                };
                let base = capped(base, line.ceiling, month);
                let part = |percent: i64| line.rounding.apply(base * i128::from(percent), 100_000);
                // The employer's 3.67 percent is what the pension leaves of 12.
                if percent == 3_670 {
                    part(12_000) - part(8_330)
                } else {
                    part(percent)
                }
            };
            let less = line
                .less
                .and_then(|head| found.get(&head))
                .copied()
                .unwrap_or_default();
            let left_out = !covered.contains(&line.head_id)
                && line.only_to.is_some_and(|most| full > most.into());
            found.insert(
                line.head_id,
                if left_out {
                    (0, 0)
                } else if let Pay::PercentPerUnit {
                    percent,
                    unit,
                    month_has,
                } = &line.pay
                {
                    let top = full * i128::from(*percent) * done(unit);
                    let bottom = 100_000 * i128::from(*month_has);
                    (0, line.rounding.apply(top, bottom))
                } else {
                    ((share(full) - less.0).max(0), (share(part) - less.1).max(0))
                },
            );
        }
        if next.len() == before {
            return Err(Error::Validation(
                "Pay heads in the salary depend on each other or on a head it does not have".into(),
            ));
        }
        waiting = next;
    }
    lines
        .iter()
        .filter_map(|line| {
            found
                .get(&line.head_id)
                .map(|(_, part)| (line.head_id, *part))
        })
        .filter(|(_, amount)| *amount > 0)
        .map(|(head_id, amount)| {
            Ok(PayAmount {
                head_id,
                amount: i64::try_from(amount)
                    .map_err(|_| Error::Validation("The salary is too large".into()))?,
            })
        })
        .collect()
}

impl Store {
    /// Set what an employee is paid from a date. Earlier months keep the
    /// structure they had.
    pub fn set_salary(
        &mut self,
        company: i64,
        employee: i64,
        from: &str,
        lines: &[SalaryLine],
    ) -> Result<()> {
        let from = parse_date(from)?.to_string();
        if !self.employees(company)?.iter().any(|e| e.id == employee) {
            return Err(Error::Validation("There is no such employee".into()));
        }
        let kinds = self.head_kinds(company)?;
        for line in lines {
            if line.pay == Pay::Slab
                && (!kinds.slabs.contains_key(&line.head_id)
                    || kinds.kinds.get(&line.head_id) == Some(&PayHeadKind::Earning))
            {
                return Err(Error::Validation(
                    "Set the slabs of this deduction first, with pay-head slabs".into(),
                ));
            }
            if !kinds.kinds.contains_key(&line.head_id)
                || line.base.iter().any(|h| !kinds.kinds.contains_key(h))
                || line.less.is_some_and(|h| !kinds.kinds.contains_key(&h))
            {
                return Err(Error::Validation("There is no such pay head".into()));
            }
            if matches!(line.pay, Pay::Percent(p) if p <= 0 || p > 100_000) {
                return Err(Error::Validation(
                    "Percentages must be above 0 and at most 100".into(),
                ));
            }
            if matches!(line.pay, Pay::Fixed(amount) | Pay::PerUnit { rate: amount, .. } if amount < 0)
            {
                return Err(Error::Validation("Amounts must not be negative".into()));
            }
            if matches!(line.pay, Pay::PercentPerUnit { percent, month_has, .. }
                if !(1..=1_000_000).contains(&percent) || month_has <= 0)
            {
                return Err(Error::Validation(
                    "For pay by the hour, give a percent of up to 1000 and how many units a month has, such as month-has=208".into(),
                ));
            }
        }
        let day = parse_date(&from)?;
        if work_out(lines, &kinds, (1, 1), day, &HashSet::new(), None)?.is_empty() {
            return Err(Error::Validation("The salary has no amounts".into()));
        }
        let tx = self.conn.transaction()?;
        tx.change(
            "DELETE FROM salary_lines WHERE company_id = ?1 AND employee_id = ?2 AND from_date = ?3",
            params![company, employee, from],
        )?;
        for (position, line) in lines.iter().enumerate() {
            let (amount, percent, unit, month_has) = match &line.pay {
                Pay::Fixed(amount) => (Some(*amount), None, None, None),
                Pay::Percent(percent) => (None, Some(*percent), None, None),
                Pay::Slab => (Some(0), None, None, None),
                Pay::PerUnit { rate, unit } => (Some(*rate), None, Some(unit), None),
                Pay::PercentPerUnit {
                    percent,
                    unit,
                    month_has,
                } => (None, Some(*percent), Some(unit), Some(*month_has)),
            };
            let base: Vec<String> = line.base.iter().map(i64::to_string).collect();
            tx.change(
                "INSERT INTO salary_lines(company_id, employee_id, from_date, position, head_id, amount, percent, base, ceiling, only_to, rounding, less, slab, unit, unit_base)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
                params![company, employee, from, position as i64, line.head_id, amount, percent, base.join(","), line.ceiling, line.only_to, line.rounding.as_str(), line.less, line.pay == Pay::Slab, unit, month_has],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// The structure in force on a day, with the day it started.
    pub fn salary(
        &self,
        company: i64,
        employee: i64,
        on: &str,
    ) -> Result<Option<(String, Vec<SalaryLine>)>> {
        let from: Option<String> = self.conn.read_row(
            "SELECT MAX(from_date) FROM salary_lines WHERE company_id = ?1 AND employee_id = ?2 AND from_date <= ?3",
            params![company, employee, on],
            |r| r.get(0),
        )?;
        let Some(from) = from else { return Ok(None) };
        let mut statement = self.conn.prepare_cached(
            "SELECT head_id, amount, percent, base, ceiling, only_to, rounding, less, slab, unit, unit_base FROM salary_lines
             WHERE company_id = ?1 AND employee_id = ?2 AND from_date = ?3 ORDER BY position",
        )?;
        let mut rows = statement.query(params![company, employee, from])?;
        let mut lines = Vec::new();
        while let Some(r) = rows.next()? {
            lines.push(SalaryLine {
                head_id: r.get(0)?,
                pay: match (r.get(1)?, r.get(9)?) {
                    _ if r.get(8)? => Pay::Slab,
                    (Some(amount), None) => Pay::Fixed(amount),
                    (Some(rate), Some(unit)) => Pay::PerUnit { rate, unit },
                    (None, None) => Pay::Percent(r.get(2)?),
                    (None, Some(unit)) => Pay::PercentPerUnit {
                        percent: r.get(2)?,
                        unit,
                        month_has: r.get(10)?,
                    },
                },
                base: r
                    .get::<_, String>(3)?
                    .split(',')
                    .filter_map(|id| id.parse().ok())
                    .collect(),
                ceiling: r.get(4)?,
                only_to: r.get(5)?,
                rounding: Rounding::parse(&r.get::<_, String>(6)?)?,
                less: r.get(7)?,
            });
        }
        Ok(Some((from, lines)))
    }

    /// Days paid in a month, in hundredths so that half days fit.
    pub fn set_attendance(
        &self,
        company: i64,
        employee: i64,
        month: &str,
        paid: i64,
        of: Option<i64>,
    ) -> Result<()> {
        let (_, last) = month_days(month)?;
        let of = of.unwrap_or(i64::from(last.day()) * 100);
        if of <= 0 || !(0..=of).contains(&paid) {
            return Err(Error::Validation(
                "Days paid must be between 0 and the days of the month".into(),
            ));
        }
        if !self.employees(company)?.iter().any(|e| e.id == employee) {
            return Err(Error::Validation("There is no such employee".into()));
        }
        self.conn.change(
            "INSERT INTO attendance(company_id, employee_id, month, paid_days, of_days) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(employee_id, month) DO UPDATE SET paid_days = excluded.paid_days, of_days = excluded.of_days",
            params![company, employee, month, paid, of],
        )?;
        Ok(())
    }

    /// What an employee earns in a full month at the salary of a date.
    pub(crate) fn full_month(
        &self,
        company: i64,
        employee: i64,
        on: &str,
    ) -> Result<Vec<PayAmount>> {
        match self.salary(company, employee, on)? {
            Some((_, lines)) => work_out(
                &lines,
                &self.head_kinds(company)?,
                (1, 1),
                parse_date(on)?,
                &HashSet::new(),
                Some(&HashMap::new()),
            ),
            None => Ok(Vec::new()),
        }
    }

    fn head_kinds(&self, company: i64) -> Result<Heads> {
        let mut slabs = HashMap::<i64, Vec<Slab>>::new();
        let mut statement = self.conn.prepare_cached(
            "SELECT head_id, month, above, amount FROM pay_head_slabs WHERE company_id = ?1",
        )?;
        let mut rows = statement.query([company])?;
        while let Some(r) = rows.next()? {
            slabs.entry(r.get(0)?).or_default().push(Slab {
                month: r.get(1)?,
                above: r.get(2)?,
                amount: r.get(3)?,
            });
        }
        Ok(Heads {
            kinds: self
                .pay_heads(company)?
                .into_iter()
                .map(|head| (head.id, head.details.kind))
                .collect(),
            slabs,
        })
    }

    /// Replace a pay head's slabs for one month, or for all months without their own.
    pub fn set_slabs(
        &mut self,
        company: i64,
        head: i64,
        month: u32,
        slabs: &[(i64, i64)],
    ) -> Result<()> {
        if month > 12
            || slabs
                .iter()
                .any(|(above, amount)| *above < 0 || *amount < 0)
        {
            return Err(Error::Validation(
                "Give a month from 1 to 12 and amounts that are not negative".into(),
            ));
        }
        let tx = self.conn.transaction()?;
        tx.change(
            "DELETE FROM pay_head_slabs WHERE company_id = ?1 AND head_id = ?2 AND month = ?3",
            params![company, head, month],
        )?;
        for (above, amount) in slabs {
            tx.change(
                "INSERT INTO pay_head_slabs(company_id, head_id, month, above, amount) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![company, head, month, above, amount],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Work out a month's salaries for everyone who has a structure and has
    /// not been paid for it yet.
    pub fn plan_payroll(
        &self,
        company: i64,
        month: &str,
        only: Option<i64>,
    ) -> Result<Vec<SalarySlip>> {
        let (first, last) = month_days(month)?;
        let kinds = self.head_kinds(company)?;
        let mut slips = Vec::new();
        for employee in self.employees(company)? {
            if only.is_some_and(|only| only != employee.id) {
                continue;
            }
            let Some((_, lines)) = self.salary(company, employee.id, &last.to_string())? else {
                if only.is_some() {
                    return Err(Error::Validation(format!(
                        "{} has no salary set for {month}",
                        employee.details.name
                    )));
                }
                continue;
            };
            let day = |text: &Option<String>| text.as_deref().map(parse_date).transpose();
            let joined = day(&employee.details.start_date)?
                .unwrap_or(first)
                .max(first);
            let left = day(&employee.details.end_date)?.unwrap_or(last).min(last);
            let done: bool = self.conn.read_row(
                "SELECT EXISTS(SELECT 1 FROM payroll_accruals WHERE company_id = ?1 AND employee_id = ?2
                    AND reversal_voucher_id IS NULL AND period_start <= ?4 AND period_end >= ?3
                    AND EXISTS(SELECT 1 FROM payroll_lines l WHERE l.accrual_id = payroll_accruals.id
                        AND l.head_id IN (SELECT value FROM json_each(?5))))",
                params![company, employee.id, first.to_string(), last.to_string(),
                    // A bonus paid apart does not stand for the salary.
                    serde_json::json!(lines.iter().map(|line| line.head_id).collect::<Vec<_>>()).to_string()],
                |r| r.get(0),
            )?;
            if done || joined > left {
                continue;
            }
            let recorded: Option<(i64, i64)> = self
                .conn
                .read_row(
                    "SELECT paid_days, of_days FROM attendance WHERE employee_id = ?1 AND month = ?2",
                    params![employee.id, month],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            // Without attendance, everyone is paid for the days employed.
            let (paid_days, of_days) = recorded.unwrap_or((
                ((left - joined).num_days() + 1) * 100,
                i64::from(last.day()) * 100,
            ));
            if paid_days == 0 {
                continue;
            }
            // State insurance lasts until its half year ends, even when the pay
            // rises above the limit on the way.
            let mut covered = HashSet::new();
            if lines.iter().any(|line| line.only_to.is_some()) {
                let half = match first.month() {
                    4..=9 => NaiveDate::from_ymd_opt(first.year(), 4, 1),
                    10..=12 => NaiveDate::from_ymd_opt(first.year(), 10, 1),
                    _ => NaiveDate::from_ymd_opt(first.year() - 1, 10, 1),
                }
                .unwrap_or(first);
                let since = day(&employee.details.start_date)?.map_or(half, |on| on.max(half));
                let (_, end) = month_days(&since.format("%Y-%m").to_string())?;
                if end < first {
                    if let Some((_, then)) = self.salary(company, employee.id, &end.to_string())? {
                        let paid = work_out(
                            &then,
                            &kinds,
                            (1, 1),
                            since,
                            &covered,
                            Some(&HashMap::new()),
                        )?;
                        covered.extend(paid.iter().map(|pay| pay.head_id));
                    }
                }
            }
            let work = self.work_done(employee.id, month)?;
            let days = (paid_days, of_days);
            let amounts = work_out(&lines, &kinds, days, first, &covered, Some(&work))
                .map_err(|e| Error::Validation(format!("{}: {e}", employee.details.name)))?;
            let total = |kind| -> i128 {
                amounts
                    .iter()
                    .filter(|a| kinds.kinds.get(&a.head_id) == Some(&kind))
                    .map(|a| i128::from(a.amount))
                    .sum()
            };
            if total(PayHeadKind::Deduction) > total(PayHeadKind::Earning) {
                return Err(Error::Validation(format!(
                    "The deductions of {} are more than the earnings",
                    employee.details.name
                )));
            }
            slips.push(SalarySlip {
                employee_id: employee.id,
                employee: employee.details.name,
                paid_days,
                of_days,
                amounts,
            });
        }
        Ok(slips)
    }

    /// Post planned salaries. Returns the salary ids.
    pub fn post_payroll(
        &mut self,
        company: i64,
        month: &str,
        date: Option<&str>,
        slips: &[SalarySlip],
    ) -> Result<Vec<i64>> {
        let (first, last) = month_days(month)?;
        let date = date.map_or_else(|| last.to_string(), str::to_owned);
        let mut ids = Vec::new();
        for slip in slips {
            let reference = self.next_voucher_number(company, VoucherKind::Journal, &date)?;
            let days = crate::format_quantity(i128::from(slip.paid_days) * 10);
            let draft = PayrollDraft {
                employee_id: slip.employee_id,
                date: date.clone(),
                period_start: first.to_string(),
                period_end: last.to_string(),
                reference,
                narration: format!(
                    "Salary of {} for {}, {} days",
                    slip.employee,
                    first.format("%B %Y"),
                    days.trim_end_matches('0').trim_end_matches('.')
                ),
                amounts: slip.amounts.clone(),
            };
            ids.push(self.post_payroll_accrual(company, &draft).map_err(|e| {
                Error::Validation(format!(
                    "{}: {e}. {} salaries before it were posted",
                    slip.employee,
                    ids.len()
                ))
            })?);
        }
        Ok(ids)
    }

    /// Every pay head by employee for a period: what to pay staff, and what to
    /// pay over for provident fund, insurance and tax.
    pub fn pay_sheet(&self, company: i64, from: &str, to: &str) -> Result<ReportTable> {
        let mut heads: Vec<PayHead> = self.pay_heads(company)?;
        heads.sort_by_key(|head| (order(head.details.kind), head.id));
        let salaries: Vec<_> = self
            .payroll_register(company, Some(from), Some(to), None)?
            .into_iter()
            .filter(|salary| salary.reversal.is_none())
            .collect();
        let mut rows: Vec<(i64, String, HashMap<i64, i128>, i128)> = Vec::new();
        for salary in &salaries {
            let at = match rows.iter().position(|row| row.0 == salary.employee_id) {
                Some(at) => at,
                None => {
                    let name = format!("{} ({})", salary.employee, salary.code);
                    rows.push((salary.employee_id, name, HashMap::new(), 0));
                    rows.len() - 1
                }
            };
            rows[at].3 += i128::from(salary.net);
            for line in self.payroll_lines(company, salary.id)? {
                *rows[at].2.entry(line.head_id).or_default() += i128::from(line.amount);
            }
        }
        heads.retain(|head| rows.iter().any(|row| row.2.contains_key(&head.id)));
        let mut names: Vec<(String, Column)> = vec![("Employee".into(), Column::Text)];
        names.extend(
            heads
                .iter()
                .map(|head| (head.details.name.clone(), Column::Money)),
        );
        // Employer contributions come after the net pay they are not part of.
        let employer = heads
            .iter()
            .position(|head| head.details.kind == PayHeadKind::EmployerContribution)
            .unwrap_or(heads.len());
        names.insert(employer + 1, ("Net pay".into(), Column::Money));
        let columns: Vec<(&str, Column)> = names.iter().map(|(n, k)| (n.as_str(), *k)).collect();
        let mut table = ReportTable::new(
            "Pay sheet",
            &self.company_name(company)?,
            &format!("{from} to {to}"),
            &columns,
        );
        table.indian_digits = true;
        let mut totals = vec![0_i128; heads.len() + 1];
        rows.sort_by(|a, b| a.1.cmp(&b.1));
        for (_, name, amounts, net) in rows {
            let mut values: Vec<i128> = heads
                .iter()
                .map(|head| amounts.get(&head.id).copied().unwrap_or(0))
                .collect();
            values.insert(employer, net);
            for (total, value) in totals.iter_mut().zip(&values) {
                *total += value;
            }
            let mut cells = vec![name.into()];
            cells.extend(values.into_iter().map(Into::into));
            table.push(cells);
        }
        let mut cells = vec!["Total".into()];
        cells.extend(totals.into_iter().map(Into::into));
        table.push_styled(cells, RowStyle::Total, 0, None);
        Ok(table)
    }

    /// A payslip to print or save as PDF.
    pub fn payslip_html(&self, company: i64, salary: i64) -> Result<String> {
        let slip = self
            .payroll_register(company, None, None, None)?
            .into_iter()
            .find(|s| s.id == salary)
            .ok_or_else(|| Error::Validation("There is no such salary".into()))?;
        let employee = self
            .employees(company)?
            .into_iter()
            .find(|e| e.id == slip.employee_id)
            .ok_or_else(|| Error::Validation("There is no such employee".into()))?
            .details;
        let lines = self.payroll_lines(company, salary)?;
        let profile = self.company_profile(company)?;
        let money = |value: i64| grouped(value.into(), 2, true);
        let mut h = format!(
            "<!doctype html><html><head><meta charset=\"utf-8\"><title>Payslip {0}</title><style>@page{{size:A4;margin:16mm}}body{{font:13px 'Segoe UI',Arial,sans-serif;color:#182430;max-width:760px;margin:24px auto}}h1{{font-size:20px;margin:0}}h2{{font-size:15px;margin:14px 0 8px}}p{{margin:2px 0;color:#445}}table{{border-collapse:collapse;width:100%;margin-top:10px}}td,th{{padding:6px 8px;border:1px solid #c5d0d8;text-align:left;vertical-align:top}}.n{{text-align:right;font-variant-numeric:tabular-nums}}.t td{{font-weight:700;background:#f0f4f7}}</style></head><body><h1>{1}</h1><p>{2}</p><h2>Payslip for {3} to {4}</h2>",
            escape(&slip.reference),
            escape(&self.company_name(company)?),
            escape(&profile.address).replace('\n', ", "),
            slip.period_start,
            slip.period_end,
        );
        if let Some(reversal) = &slip.reversal {
            let _ = write!(h, "<p><b>Reversed on {}</b></p>", reversal.date);
        }
        h.push_str("<table>");
        for pair in [
            [("Employee", &employee.name), ("Code", &employee.code)],
            [
                ("Title", &employee.title),
                ("Department", &employee.department),
            ],
        ] {
            h.push_str("<tr>");
            for (label, value) in pair {
                let _ = write!(h, "<th>{label}</th><td>{}</td>", escape(value));
            }
            h.push_str("</tr>");
        }
        h.push_str("</table><table><tr><th>Earnings</th><th class=\"n\">Amount</th><th>Deductions</th><th class=\"n\">Amount</th></tr>");
        let of = |kind| {
            lines
                .iter()
                .filter(move |line| line.kind == kind)
                .collect::<Vec<_>>()
        };
        let (earnings, deductions) = (of(PayHeadKind::Earning), of(PayHeadKind::Deduction));
        for index in 0..earnings.len().max(deductions.len()) {
            h.push_str("<tr>");
            for side in [&earnings, &deductions] {
                let (name, amount) = side
                    .get(index)
                    .map_or((String::new(), String::new()), |line| {
                        (escape(&line.head), money(line.amount))
                    });
                let _ = write!(h, "<td>{name}</td><td class=\"n\">{amount}</td>");
            }
            h.push_str("</tr>");
        }
        let _ = write!(
            h,
            "<tr class=\"t\"><td>Total earnings</td><td class=\"n\">{}</td><td>Total deductions</td><td class=\"n\">{}</td></tr><tr class=\"t\"><td colspan=\"3\">Net pay</td><td class=\"n\">{}</td></tr></table><p>{}</p>",
            money(slip.gross),
            money(slip.deductions),
            money(slip.net),
            rupees_in_words(slip.net.into()),
        );
        let employer = of(PayHeadKind::EmployerContribution);
        if !employer.is_empty() {
            h.push_str("<table><tr><th>Paid by the employer in addition</th><th class=\"n\">Amount</th></tr>");
            for line in employer {
                let _ = write!(
                    h,
                    "<tr><td>{}</td><td class=\"n\">{}</td></tr>",
                    escape(&line.head),
                    money(line.amount)
                );
            }
            h.push_str("</table>");
        }
        if !slip.narration.is_empty() {
            let _ = write!(h, "<p>{}</p>", escape(&slip.narration));
        }
        h.push_str("</body></html>");
        Ok(h)
    }
}

fn order(kind: PayHeadKind) -> u8 {
    match kind {
        PayHeadKind::Earning => 0,
        PayHeadKind::Deduction => 1,
        PayHeadKind::EmployerContribution => 2,
    }
}

/// Days such as 28 or 27.5 in hundredths.
pub fn parse_days(text: &str) -> Result<i64> {
    crate::parse_amount(required(text, "Days")?)
        .map_err(|_| Error::Validation("Give days as a number, such as 27.5".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const RUPEE: i64 = 100;

    fn line(head_id: i64, pay: Pay, base: &[i64]) -> SalaryLine {
        SalaryLine {
            head_id,
            pay,
            base: base.to_vec(),
            ceiling: None,
            less: None,
            only_to: None,
            rounding: Rounding::Nearest,
        }
    }

    #[test]
    fn percentages_ceilings_and_days_are_applied() {
        use PayHeadKind::{Deduction, Earning, EmployerContribution};
        // 1 basic, 2 house rent, 3 provident fund, 4 insurance, 5 employer, 6 tax
        let kinds = Heads {
            slabs: HashMap::new(),
            kinds: HashMap::from([
                (1, Earning),
                (2, Earning),
                (3, Deduction),
                (4, Deduction),
                (5, EmployerContribution),
                (6, Deduction),
            ]),
        };
        let salary = |basic: i64| {
            [
                line(2, Pay::Percent(40_000), &[1]),
                SalaryLine {
                    ceiling: Some(15_000 * RUPEE),
                    ..line(3, Pay::Percent(12_000), &[1])
                },
                SalaryLine {
                    only_to: Some(21_000 * RUPEE),
                    rounding: Rounding::Up,
                    ..line(4, Pay::Percent(750), &[])
                },
                line(5, Pay::Percent(12_000), &[3]),
                line(6, Pay::Fixed(200 * RUPEE), &[]),
                line(1, Pay::Fixed(basic * RUPEE), &[]),
            ]
        };
        let get = |basic, paid, of| -> HashMap<i64, i64> {
            let day = NaiveDate::from_ymd_opt(2026, 4, 1).unwrap();
            work_out(
                &salary(basic),
                &kinds,
                (paid, of),
                day,
                &HashSet::new(),
                None,
            )
            .unwrap()
            .into_iter()
            .map(|a| (a.head_id, a.amount / RUPEE))
            .collect()
        };
        // Above both limits: PF on 15,000 and no insurance.
        let high = get(20_000, 30, 30);
        assert_eq!((high[&2], high[&3], high.get(&4)), (8_000, 1_800, None));
        // 14,000 in total: 0.75% is 105.
        let low = get(10_000, 30, 30);
        assert_eq!((low[&3], low[&4]), (1_200, 105));
        // Half a month halves earnings but not a fixed deduction.
        let half = get(10_000, 15, 30);
        assert_eq!(
            (half[&1], half[&2], half[&3], half[&4], half[&6]),
            (5_000, 2_000, 600, 53, 200)
        );
        // A part month above the limit stays without insurance.
        assert_eq!(get(20_000, 3, 30).get(&4), None);
        let circle = [
            line(1, Pay::Percent(10_000), &[2]),
            line(2, Pay::Percent(10_000), &[1]),
        ];
        let day = NaiveDate::from_ymd_opt(2026, 4, 1).unwrap();
        assert!(work_out(&circle, &kinds, (1, 1), day, &HashSet::new(), None).is_err());
        // 10 hours of overtime at twice the pay for an hour of 208, and 40 pieces at 12.50.
        let extra = [
            line(1, Pay::Fixed(20_800 * RUPEE), &[]),
            line(
                2,
                Pay::PercentPerUnit {
                    percent: 200_000,
                    unit: "Overtime".into(),
                    month_has: 208_000,
                },
                &[1],
            ),
            line(
                3,
                Pay::PerUnit {
                    rate: 1_250,
                    unit: "Pieces".into(),
                },
                &[],
            ),
        ];
        let work = HashMap::from([
            ("overtime".to_owned(), 10_000),
            ("pieces".to_owned(), 40_000),
        ]);
        let paid = work_out(&extra, &kinds, (15, 30), day, &HashSet::new(), Some(&work)).unwrap();
        let amounts: Vec<i64> = paid.iter().map(|pay| pay.amount / RUPEE).collect();
        assert_eq!(amounts, [10_400, 2_000, 500]);
    }
}
