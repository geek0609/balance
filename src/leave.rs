//! Leave of employees by type. Unpaid leave takes days off the salary, and paid
//! leave counts against what a type allows in a year.
use crate::sharing::Cached as _;
use crate::{
    parse_date, required,
    salaries::month_days,
    tables::{ColumnKind as Column, ReportTable},
    Error, Result, Store,
};
use chrono::{Datelike, NaiveDate};
use rusqlite::{params, Connection, OptionalExtension};

pub(crate) const TABLES: &[&str] = &["leave_types", "leave_records"];

pub(crate) fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS leave_types(
            id INTEGER PRIMARY KEY,
            company_id INTEGER NOT NULL REFERENCES companies(id),
            name TEXT NOT NULL,
            name_key TEXT NOT NULL,
            paid INTEGER NOT NULL CHECK(paid IN (0, 1)),
            yearly INTEGER CHECK(yearly >= 0),
            UNIQUE(company_id, name_key)
        );
        CREATE TABLE IF NOT EXISTS leave_records(
            id INTEGER PRIMARY KEY,
            company_id INTEGER NOT NULL REFERENCES companies(id),
            employee_id INTEGER NOT NULL REFERENCES payroll_employees(id),
            type_id INTEGER NOT NULL REFERENCES leave_types(id),
            month TEXT NOT NULL,
            days INTEGER NOT NULL CHECK(days > 0),
            UNIQUE(employee_id, type_id, month)
        );",
    )?;
    Ok(())
}

pub(crate) fn migrate_pro_rata(conn: &Connection) -> Result<()> {
    let known: bool = conn.read_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('leave_types') WHERE name = 'pro_rata')",
        [],
        |r| r.get(0),
    )?;
    if !known {
        conn.execute_batch(
            "ALTER TABLE leave_types ADD COLUMN pro_rata INTEGER NOT NULL DEFAULT 0",
        )?;
    }
    Ok(())
}

pub(crate) fn migrate_carry(conn: &Connection) -> Result<()> {
    let known: bool = conn.read_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('leave_types') WHERE name = 'carry')",
        [],
        |r| r.get(0),
    )?;
    if !known {
        conn.execute_batch("ALTER TABLE leave_types ADD COLUMN carry INTEGER NOT NULL DEFAULT 0")?;
    }
    Ok(())
}

/// Days are in hundredths, so that half days fit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeaveType {
    pub id: i64,
    pub name: String,
    pub paid: bool,
    /// Days allowed in a year from April. None for no limit.
    pub yearly: Option<i64>,
    /// The most unused days that go on to the next year.
    pub carry: i64,
    /// Whoever joins during a year is allowed only the part for the months
    /// from joining.
    pub pro_rata: bool,
}

fn days_text(days: i64) -> String {
    let text = crate::format_quantity(i128::from(days) * 10);
    if text.contains('.') {
        text.trim_end_matches('0').trim_end_matches('.').to_owned()
    } else {
        text
    }
}

/// The first and last month of the year from April that a day is in.
fn year_of(day: NaiveDate) -> (String, String) {
    let year = day.year() - i32::from(day.month() < 4);
    (format!("{year}-04"), format!("{}-03", year + 1))
}

impl Store {
    /// Add a type of leave, or change the one of that name.
    pub fn save_leave_type(
        &self,
        company: i64,
        name: &str,
        paid: bool,
        yearly: Option<i64>,
        carry: i64,
        pro_rata: bool,
    ) -> Result<i64> {
        let name = required(name, "Name of the leave")?;
        if yearly.is_some_and(|days| days < 0) {
            return Err(Error::Validation(
                "The days of a year must not be negative".into(),
            ));
        }
        if carry < 0 || (carry > 0 && !(paid && yearly.is_some())) {
            return Err(Error::Validation(
                "Only paid leave with days allowed in a year can be carried forward".into(),
            ));
        }
        if pro_rata && yearly.is_none() {
            return Err(Error::Validation(
                "Give the days allowed in a year, so that a part of them can be worked out".into(),
            ));
        }
        let old = self
            .leave_types(company)?
            .into_iter()
            .find(|t| t.name.to_lowercase() == name.to_lowercase());
        if let Some(old) = old.filter(|old| old.paid != paid) {
            let used: bool = self.conn.read_row(
                "SELECT EXISTS(SELECT 1 FROM leave_records WHERE type_id = ?1)",
                [old.id],
                |r| r.get(0),
            )?;
            if used {
                return Err(Error::Validation(format!(
                    "{} was already taken, so it cannot change between paid and unpaid. Add another type",
                    old.name
                )));
            }
        }
        Ok(self.conn.read_row(
            "INSERT INTO leave_types(company_id, name, name_key, paid, yearly, carry, pro_rata) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(company_id, name_key) DO UPDATE SET paid = excluded.paid, yearly = excluded.yearly, carry = excluded.carry, pro_rata = excluded.pro_rata
             RETURNING id",
            params![company, name, name.to_lowercase(), paid, yearly, carry, pro_rata],
            |r| r.get(0),
        )?)
    }

    pub fn leave_types(&self, company: i64) -> Result<Vec<LeaveType>> {
        let mut statement = self.conn.prepare_cached(
            "SELECT id, name, paid, yearly, carry, pro_rata FROM leave_types WHERE company_id = ?1 ORDER BY name_key",
        )?;
        let rows = statement.query_map([company], |r| {
            Ok(LeaveType {
                id: r.get(0)?,
                name: r.get(1)?,
                paid: r.get(2)?,
                yearly: r.get(3)?,
                carry: r.get(4)?,
                pro_rata: r.get(5)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Days allowed in the year of a day, with what is left of earlier years.
    /// Years before the company recorded any leave are unknown and add nothing.
    fn leave_allowed(
        &self,
        company: i64,
        person: &crate::payroll::Employee,
        kind: &LeaveType,
        day: NaiveDate,
    ) -> Result<Option<i64>> {
        let Some(yearly) = kind.yearly else {
            return Ok(None);
        };
        let joined = person
            .details
            .start_date
            .as_deref()
            .map(parse_date)
            .transpose()?;
        // The part for the month of joining and those after it, to the nearest
        // half day.
        let allowed = |year: &str| match joined {
            Some(on) if kind.pro_rata && year_of(on).0 == year => {
                let months = 12 - i64::from((on.month() + 8) % 12);
                (yearly * months + 300) / 600 * 50
            }
            _ => yearly,
        };
        let first: Option<String> = self.conn.read_row(
            "SELECT MIN(month) FROM leave_records WHERE company_id = ?1",
            [company],
            |r| r.get(0),
        )?;
        let (this, _) = year_of(day);
        let mut carried = 0;
        if let Some(first) = first.filter(|_| kind.carry > 0) {
            let mut at = parse_date(&format!("{first}-01"))?;
            if let Some(joined) = joined {
                at = at.max(joined);
            }
            loop {
                let (from, to) = year_of(at);
                if from >= this {
                    break;
                }
                let taken = self.leave_taken(person.id, kind.id, &from, &to)?;
                carried = (allowed(&from) + carried - taken).clamp(0, kind.carry);
                let next = at.checked_add_months(chrono::Months::new(12));
                at = next.ok_or_else(|| Error::Validation("The date is too late".into()))?;
            }
        }
        Ok(Some(allowed(&this).saturating_add(carried)))
    }

    fn leave_taken(&self, employee: i64, type_id: i64, from: &str, to: &str) -> Result<i64> {
        Ok(self.conn.read_row(
            "SELECT COALESCE(SUM(days), 0) FROM leave_records
             WHERE employee_id = ?1 AND type_id = ?2 AND month BETWEEN ?3 AND ?4",
            params![employee, type_id, from, to],
            |r| r.get(0),
        )?)
    }

    pub(crate) fn unpaid_leave(&self, employee: i64, month: &str) -> Result<i64> {
        Ok(self.conn.read_row(
            "SELECT COALESCE(SUM(r.days), 0) FROM leave_records r JOIN leave_types t ON t.id = r.type_id
             WHERE r.employee_id = ?1 AND r.month = ?2 AND t.paid = 0",
            params![employee, month],
            |r| r.get(0),
        )?)
    }

    /// Days paid and days of the month: those recorded, or else the days
    /// employed less unpaid leave.
    pub(crate) fn days_paid(
        &self,
        employee: i64,
        month: &str,
        (joined, left): (NaiveDate, NaiveDate),
    ) -> Result<(i64, i64)> {
        let recorded = self
            .conn
            .read_row(
                "SELECT paid_days, of_days FROM attendance WHERE employee_id = ?1 AND month = ?2",
                params![employee, month],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some(recorded) = recorded {
            return Ok(recorded);
        }
        let (_, last) = month_days(month)?;
        let employed = ((left - joined).num_days() + 1) * 100;
        let paid = (employed - self.unpaid_leave(employee, month)?).max(0);
        Ok((paid, i64::from(last.day()) * 100))
    }

    /// Whether the salary of a month is posted. A bonus paid apart is not one.
    fn salary_posted(&self, company: i64, employee: i64, month: &str) -> Result<bool> {
        let (first, last) = month_days(month)?;
        let last = last.to_string();
        let heads: Vec<i64> = self
            .salary(company, employee, &last)?
            .map(|(_, lines)| lines.iter().map(|line| line.head_id).collect())
            .unwrap_or_default();
        Ok(self.conn.read_row(
            "SELECT EXISTS(SELECT 1 FROM payroll_accruals a WHERE company_id = ?1 AND employee_id = ?2
                AND reversal_voucher_id IS NULL AND period_start <= ?4 AND period_end >= ?3
                AND EXISTS(SELECT 1 FROM payroll_lines l WHERE l.accrual_id = a.id
                    AND l.head_id IN (SELECT value FROM json_each(?5))))",
            params![
                company,
                employee,
                first.to_string(),
                last,
                serde_json::json!(heads).to_string()
            ],
            |r| r.get(0),
        )?)
    }

    /// Record the days of one type of leave in a month. None removes them.
    pub fn set_leave(
        &self,
        company: i64,
        employee: i64,
        type_id: i64,
        month: &str,
        days: i64,
    ) -> Result<()> {
        let (first, last) = month_days(month)?;
        let kind = self
            .leave_types(company)?
            .into_iter()
            .find(|t| t.id == type_id)
            .ok_or_else(|| Error::Validation("There is no such type of leave".into()))?;
        let person = self
            .employees(company)?
            .into_iter()
            .find(|e| e.id == employee)
            .ok_or_else(|| Error::Validation("There is no such employee".into()))?;
        if days < 0 {
            return Err(Error::Validation(
                "The days of leave must not be negative".into(),
            ));
        }
        if !kind.paid && self.salary_posted(company, employee, month)? {
            return Err(Error::Validation(format!(
                "The salary of {month} is already posted. Reverse it first, then change the leave"
            )));
        }
        if days == 0 {
            self.conn.change(
                "DELETE FROM leave_records WHERE employee_id = ?1 AND type_id = ?2 AND month = ?3",
                params![employee, type_id, month],
            )?;
            return Ok(());
        }
        let day = |text: &Option<String>| text.as_deref().map(parse_date).transpose();
        let joined = day(&person.details.start_date)?.unwrap_or(first).max(first);
        let left = day(&person.details.end_date)?.unwrap_or(last).min(last);
        let employed = ((left - joined).num_days() + 1).max(0) * 100;
        let others: i64 = self.conn.read_row(
            "SELECT COALESCE(SUM(days), 0) FROM leave_records WHERE employee_id = ?1 AND month = ?2 AND type_id != ?3",
            params![employee, month, type_id],
            |r| r.get(0),
        )?;
        if others.saturating_add(days) > employed {
            return Err(Error::Validation(format!(
                "{} has only {} days in {month}, and the leave would be more",
                person.details.name,
                days_text(employed)
            )));
        }
        if !kind.paid {
            let recorded: bool = self.conn.read_row(
                "SELECT EXISTS(SELECT 1 FROM attendance WHERE employee_id = ?1 AND month = ?2)",
                params![employee, month],
                |r| r.get(0),
            )?;
            if recorded {
                return Err(Error::Validation(format!(
                    "The days paid in {month} are already recorded for {}. Change those instead, since they decide the salary",
                    person.details.name
                )));
            }
        }
        if let Some(yearly) = self.leave_allowed(company, &person, &kind, first)? {
            let (from, to) = year_of(first);
            let taken = self.leave_taken(employee, type_id, &from, &to)?
                - self.leave_taken(employee, type_id, month, month)?;
            if taken.saturating_add(days) > yearly {
                return Err(Error::Validation(format!(
                    "{} has {} days of {} left in the year. Record the rest as another leave",
                    person.details.name,
                    days_text((yearly - taken).max(0)),
                    kind.name
                )));
            }
        }
        self.conn.change(
            "INSERT INTO leave_records(company_id, employee_id, type_id, month, days) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(employee_id, type_id, month) DO UPDATE SET days = excluded.days",
            params![company, employee, type_id, month, days],
        )?;
        Ok(())
    }

    /// Leave allowed, taken and left for everyone, in the year from April up
    /// to the month of a day.
    pub fn leave_table(&self, company: i64, as_of: &str) -> Result<ReportTable> {
        let day = parse_date(as_of)?;
        let (from, _) = year_of(day);
        let to = day.format("%Y-%m").to_string();
        let mut table = ReportTable::new(
            "Leave",
            &self.company_name(company)?,
            &format!("{from} to {to}"),
            &[
                ("Employee", Column::Text),
                ("Leave", Column::Text),
                ("Paid", Column::Text),
                ("Allowed", Column::Quantity),
                ("Taken", Column::Quantity),
                ("Left", Column::Quantity),
            ],
        );
        let types = self.leave_types(company)?;
        let began = parse_date(&format!("{from}-01"))?;
        for person in self.employees(company)? {
            let date = |text: &Option<String>| text.as_deref().map(parse_date).transpose();
            if date(&person.details.start_date)?.is_some_and(|on| on > day)
                || date(&person.details.end_date)?.is_some_and(|on| on < began)
            {
                continue;
            }
            for kind in &types {
                let taken = self.leave_taken(person.id, kind.id, &from, &to)?;
                let allowed = self.leave_allowed(company, &person, kind, day)?;
                let mut cells = vec![
                    person.details.name.as_str().into(),
                    kind.name.as_str().into(),
                    if kind.paid { "Yes" } else { "No" }.into(),
                ];
                cells.push(allowed.map_or_else(|| "".into(), |d| (d * 10).into()));
                cells.push((taken * 10).into());
                cells.push(allowed.map_or_else(|| "".into(), |d| ((d - taken) * 10).into()));
                table.push(cells);
            }
        }
        table.notes.push(
            "The year of leave starts in April. Allowed includes days carried forward, for types that allow it."
                .into(),
        );
        Ok(table)
    }
}
