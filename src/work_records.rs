//! Hours, pieces and other work that pay depends on, and what is owed to staff
//! when they leave after long service.
use crate::sharing::Cached as _;
use crate::{
    parse_date, required,
    salaries::month_days,
    tables::{ColumnKind as Column, ReportTable, RowStyle},
    Error, Result, Store,
};
use chrono::{Months, NaiveDate};
use rusqlite::{params, Connection};
use std::collections::HashMap;

pub(crate) const TABLES: &[&str] = &["work_records"];

pub(crate) fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS work_records(
            id INTEGER PRIMARY KEY,
            company_id INTEGER NOT NULL REFERENCES companies(id),
            employee_id INTEGER NOT NULL REFERENCES payroll_employees(id),
            month TEXT NOT NULL,
            unit TEXT NOT NULL,
            unit_key TEXT NOT NULL,
            quantity INTEGER NOT NULL CHECK(quantity > 0),
            UNIQUE(employee_id, month, unit_key)
        );",
    )?;
    let known: bool = conn.read_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('salary_lines') WHERE name = 'unit')",
        [],
        |row| row.get(0),
    )?;
    if !known {
        conn.execute_batch(
            "ALTER TABLE salary_lines ADD COLUMN unit TEXT;
             ALTER TABLE salary_lines ADD COLUMN unit_base INTEGER;",
        )?;
    }
    Ok(())
}

/// The most the law makes an employer pay, in hundredths.
const MOST_GRATUITY: i128 = 200_000_000;

/// Years of service for gratuity: more than six months count as a year.
fn service(joined: NaiveDate, until: NaiveDate) -> (u32, bool) {
    let after = |months: u32| joined.checked_add_months(Months::new(months));
    let mut years = 0;
    while after((years + 1) * 12).is_some_and(|day| day <= until) {
        years += 1;
    }
    let more = after(years * 12 + 6).is_some_and(|day| day < until);
    (years + u32::from(more), years >= 5)
}

impl Store {
    /// Record what an employee did in a month, such as 12.5 hours of overtime.
    /// Quantities are in thousandths, and none removes the record.
    pub fn set_work(
        &self,
        company: i64,
        employee: i64,
        month: &str,
        unit: &str,
        quantity: i64,
    ) -> Result<()> {
        month_days(month)?;
        let unit = required(unit, "What the employee did")?;
        if quantity < 0 {
            return Err(Error::Validation(
                "The quantity must not be negative".into(),
            ));
        }
        if !self.employees(company)?.iter().any(|e| e.id == employee) {
            return Err(Error::Validation("There is no such employee".into()));
        }
        let key = unit.to_lowercase();
        if quantity == 0 {
            self.conn.change(
                "DELETE FROM work_records WHERE employee_id = ?1 AND month = ?2 AND unit_key = ?3",
                params![employee, month, key],
            )?;
            return Ok(());
        }
        self.conn.change(
            "INSERT INTO work_records(company_id, employee_id, month, unit, unit_key, quantity) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(employee_id, month, unit_key) DO UPDATE SET quantity = excluded.quantity",
            params![company, employee, month, unit, key, quantity],
        )?;
        Ok(())
    }

    /// Work of an employee in a month, by the name of the work in small letters.
    pub(crate) fn work_done(&self, employee: i64, month: &str) -> Result<HashMap<String, i64>> {
        let mut statement = self.conn.prepare_cached(
            "SELECT unit_key, quantity FROM work_records WHERE employee_id = ?1 AND month = ?2",
        )?;
        let rows = statement.query_map(params![employee, month], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Days paid and other work of everyone in a month.
    pub fn attendance_table(&self, company: i64, month: &str) -> Result<ReportTable> {
        let (first, last) = month_days(month)?;
        let mut units: Vec<(String, String)> = self
            .conn
            .prepare("SELECT unit_key, MIN(unit) FROM work_records WHERE company_id = ?1 AND month = ?2 GROUP BY unit_key ORDER BY unit_key")?
            .query_map(params![company, month], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        units.dedup();
        let mut columns = vec![
            ("Employee", Column::Text),
            ("Days paid", Column::Quantity),
            ("Out of", Column::Quantity),
        ];
        columns.extend(
            units
                .iter()
                .map(|(_, name)| (name.as_str(), Column::Quantity)),
        );
        let mut table = ReportTable::new(
            "Attendance",
            &self.company_name(company)?,
            &first.format("%B %Y").to_string(),
            &columns,
        );
        let mut unsaid = 0;
        for employee in self.employees(company)? {
            let day = |text: &Option<String>| text.as_deref().map(parse_date).transpose();
            if day(&employee.details.start_date)?.is_some_and(|day| day > last)
                || day(&employee.details.end_date)?.is_some_and(|day| day < first)
            {
                continue;
            }
            let recorded: Vec<(i64, i64)> = self
                .conn
                .prepare_cached("SELECT paid_days, of_days FROM attendance WHERE employee_id = ?1 AND month = ?2")?
                .query_map(params![employee.id, month], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            let work = self.work_done(employee.id, month)?;
            let mut cells = vec![employee.details.name.as_str().into()];
            match recorded.first() {
                Some((paid, of)) => cells.extend([(paid * 10).into(), (of * 10).into()]),
                None if self.unpaid_leave(employee.id, month)? > 0 => {
                    let joined =
                        day(&employee.details.start_date)?.map_or(first, |on| on.max(first));
                    let left = day(&employee.details.end_date)?.map_or(last, |on| on.min(last));
                    let (paid, of) = self.days_paid(employee.id, month, (joined, left))?;
                    cells.extend([(paid * 10).into(), (of * 10).into()]);
                }
                None => {
                    unsaid += 1;
                    cells.extend(["".into(), "".into()]);
                }
            }
            cells.extend(units.iter().map(|(key, _)| match work.get(key) {
                Some(quantity) => (*quantity).into(),
                None => "".into(),
            }));
            table.push(cells);
        }
        if unsaid > 0 {
            table.notes.push(
                "Employees without days are paid for the whole month, from the day they joined or until they left.".into(),
            );
        }
        Ok(table)
    }

    /// Gratuity that has built up: 15 days of 26 for each year of service, on
    /// the last monthly pay under the given heads.
    pub fn gratuity_table(&self, company: i64, as_of: &str, heads: &[i64]) -> Result<ReportTable> {
        let as_of = parse_date(as_of)?;
        let mut table = ReportTable::new(
            "Gratuity",
            &self.company_name(company)?,
            &format!("At {as_of}"),
            &[
                ("Employee", Column::Text),
                ("Joined", Column::Date),
                ("Left", Column::Date),
                ("Years", Column::Quantity),
                ("Monthly pay", Column::Money),
                ("Gratuity", Column::Money),
                ("Due on leaving", Column::Text),
            ],
        );
        table.indian_digits = true;
        let (mut all, mut due, mut unknown) = (0_i128, 0_i128, Vec::new());
        for employee in self.employees(company)? {
            let details = &employee.details;
            let Some(joined) = details.start_date.as_deref().map(parse_date).transpose()? else {
                unknown.push(details.name.clone());
                continue;
            };
            let left = details.end_date.as_deref().map(parse_date).transpose()?;
            let until = left.map_or(as_of, |day| day.min(as_of));
            if joined > until {
                continue;
            }
            let pay: i128 = self
                .full_month(company, employee.id, &until.to_string())?
                .iter()
                .filter(|pay| heads.contains(&pay.head_id))
                .map(|pay| i128::from(pay.amount))
                .sum();
            let (years, entitled) = service(joined, until);
            let amount = ((pay * 15 * i128::from(years) * 2 + 26 * 100) / (26 * 200) * 100)
                .min(MOST_GRATUITY);
            all += amount;
            if entitled {
                due += amount;
            }
            table.push(vec![
                details.name.as_str().into(),
                joined.to_string().into(),
                left.map(|day| day.to_string()).unwrap_or_default().into(),
                (i64::from(years) * 1000).into(),
                pay.into(),
                amount.into(),
                if entitled { "Yes" } else { "No" }.into(),
            ]);
        }
        table.push_styled(
            vec![
                "Total".into(),
                "".into(),
                "".into(),
                "".into(),
                "".into(),
                all.into(),
                "".into(),
            ],
            RowStyle::Total,
            0,
            None,
        );
        table.notes.push(format!(
            "{} is due if everyone with five years of service left now. The rest builds up and can be provided for with a journal. Death or disablement needs no five years, and fixed-term staff have their own rule.",
            crate::format_amount(i64::try_from(due).unwrap_or(i64::MAX))
        ));
        if !unknown.is_empty() {
            table.notes.push(format!(
                "Without a joining date and left out: {}",
                unknown.join(", ")
            ));
        }
        Ok(table)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn more_than_six_months_count_as_a_year() {
        let day = |y, m, d| NaiveDate::from_ymd_opt(y, m, d).unwrap();
        assert_eq!(service(day(2020, 4, 1), day(2025, 4, 1)), (5, true));
        assert_eq!(service(day(2020, 4, 1), day(2025, 3, 31)), (5, false));
        assert_eq!(service(day(2020, 4, 1), day(2025, 10, 1)), (5, true));
        assert_eq!(service(day(2020, 4, 1), day(2025, 10, 2)), (6, true));
        assert_eq!(service(day(2026, 4, 1), day(2026, 5, 1)).0, 0);
    }
}
