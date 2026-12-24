//! What the provident fund, state insurance, the bank and the income tax office
//! need to know about salaries.
use crate::{
    payroll::{PayHeadKind, PayrollAccrual},
    salaries::{month_days, Pay},
    tables::{ColumnKind as Column, ReportTable, RowStyle},
    Error, Result, Store,
};
use chrono::{Datelike, Months};
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::HashMap;
use std::fmt::Write;

pub(crate) const TABLES: &[&str] = &["employee_details", "pay_head_uses"];

pub(crate) fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS employee_details(
            employee_id INTEGER PRIMARY KEY REFERENCES payroll_employees(id),
            company_id INTEGER NOT NULL REFERENCES companies(id),
            uan TEXT NOT NULL,
            esi_number TEXT NOT NULL,
            pan TEXT NOT NULL,
            account_number TEXT NOT NULL,
            ifsc TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS pay_head_uses(
            head_id INTEGER PRIMARY KEY REFERENCES payroll_heads(id),
            company_id INTEGER NOT NULL REFERENCES companies(id),
            use TEXT NOT NULL
        );",
    )?;
    Ok(())
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EmployeeDetails {
    /// Universal account number of the provident fund.
    pub uan: String,
    pub esi_number: String,
    pub pan: String,
    pub account_number: String,
    pub ifsc: String,
}

/// What a pay head means to the law.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HeadUse {
    ProvidentFund,
    EmployerProvidentFund,
    EmployerPension,
    StateInsurance,
    EmployerStateInsurance,
    IncomeTax,
}

impl HeadUse {
    pub const ALL: [(&'static str, Self); 6] = [
        ("pf", Self::ProvidentFund),
        ("employer-pf", Self::EmployerProvidentFund),
        ("employer-pension", Self::EmployerPension),
        ("esi", Self::StateInsurance),
        ("employer-esi", Self::EmployerStateInsurance),
        ("income-tax", Self::IncomeTax),
    ];
    pub fn parse(text: &str) -> Result<Self> {
        Self::ALL
            .into_iter()
            .find(|(name, _)| *name == text)
            .map(|(_, found)| found)
            .ok_or_else(|| Error::Validation(format!("There is no use \"{text}\"")))
    }
    fn name(self) -> &'static str {
        Self::ALL
            .into_iter()
            .find(|(_, found)| *found == self)
            .map_or("", |(name, _)| name)
    }
    fn kind(self) -> PayHeadKind {
        match self {
            Self::ProvidentFund | Self::StateInsurance | Self::IncomeTax => PayHeadKind::Deduction,
            _ => PayHeadKind::EmployerContribution,
        }
    }
}

/// Pension and deposit insurance wages stop here, in hundredths.
const PENSION_CEILING: i128 = 15_000_00;

/// Slabs of the new tax regime for 2025-26 and 2026-27: income above, in
/// rupees, and the rate in percent.
const SLABS: [(i128, i128); 6] = [
    (400_000, 5),
    (800_000, 10),
    (1_200_000, 15),
    (1_600_000, 20),
    (2_000_000, 25),
    (2_400_000, 30),
];
const STANDARD_DEDUCTION: i128 = 75_000;
/// No tax is due up to this taxable income, and only the excess just above it.
const REBATE_LIMIT: i128 = 1_200_000;
const SURCHARGE_FROM: i128 = 5_000_000;

/// Yearly tax with cess on a salary under the new regime. Whole rupees.
fn yearly_tax(salary: i128) -> i128 {
    let income = (salary - STANDARD_DEDUCTION).max(0);
    let mut tax_percent = 0;
    for (index, (above, rate)) in SLABS.iter().enumerate() {
        let to = SLABS.get(index + 1).map_or(i128::MAX, |next| next.0);
        tax_percent += (income.min(to) - above).max(0) * rate;
    }
    if income <= REBATE_LIMIT {
        return 0;
    }
    let tax_percent = tax_percent.min((income - REBATE_LIMIT) * 100);
    // Four percent health and education cess, to the nearest rupee.
    (tax_percent * 104 + 5_000) / 10_000
}

struct MonthPay {
    salary: PayrollAccrual,
    details: EmployeeDetails,
    gross: i128,
    by_use: HashMap<HeadUse, i128>,
    /// What the provident fund percentage applied to.
    fund_wages: i128,
    paid_days: i64,
    of_days: i64,
}

impl Store {
    pub fn employee_details(&self, employee: i64) -> Result<EmployeeDetails> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT uan, esi_number, pan, account_number, ifsc FROM employee_details WHERE employee_id = ?1",
            )?
            .query_row([employee], |r| {
                Ok(EmployeeDetails {
                    uan: r.get(0)?,
                    esi_number: r.get(1)?,
                    pan: r.get(2)?,
                    account_number: r.get(3)?,
                    ifsc: r.get(4)?,
                })
            })
            .optional()?
            .unwrap_or_default())
    }

    pub fn save_employee_details(
        &mut self,
        company: i64,
        employee: i64,
        details: &EmployeeDetails,
    ) -> Result<()> {
        let digits = |text: &str, length: usize, what: &str| {
            if text.is_empty() || (text.len() == length && text.bytes().all(|b| b.is_ascii_digit()))
            {
                Ok(())
            } else {
                Err(Error::Validation(format!("{what} has {length} digits")))
            }
        };
        let clean = |text: &str| text.split_whitespace().collect::<String>().to_uppercase();
        let (uan, esi, pan) = (
            clean(&details.uan),
            clean(&details.esi_number),
            clean(&details.pan),
        );
        digits(&uan, 12, "A UAN")?;
        digits(&esi, 10, "An ESI number")?;
        let shape: String = pan
            .chars()
            .map(|c| {
                if c.is_ascii_digit() {
                    '9'
                } else if c.is_ascii_alphabetic() {
                    'A'
                } else {
                    '?'
                }
            })
            .collect();
        if !pan.is_empty() && shape != "AAAAA9999A" {
            return Err(Error::Validation("A PAN looks like ABCDE1234F".into()));
        }
        let ifsc = clean(&details.ifsc);
        if !ifsc.is_empty() && (ifsc.len() != 11 || ifsc.as_bytes()[4] != b'0') {
            return Err(Error::Validation(
                "An IFSC has 11 characters, the fifth a zero".into(),
            ));
        }
        self.conn.execute(
            "INSERT INTO employee_details(employee_id, company_id, uan, esi_number, pan, account_number, ifsc)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(employee_id) DO UPDATE SET uan = excluded.uan, esi_number = excluded.esi_number,
                 pan = excluded.pan, account_number = excluded.account_number, ifsc = excluded.ifsc",
            params![employee, company, uan, esi, pan, clean(&details.account_number), ifsc],
        )?;
        Ok(())
    }

    /// Say what a pay head is for, so that the returns find it.
    pub fn set_head_use(&mut self, company: i64, head: i64, used: Option<HeadUse>) -> Result<()> {
        let kind = self
            .pay_heads(company)?
            .into_iter()
            .find(|h| h.id == head)
            .map(|h| h.details.kind)
            .ok_or_else(|| Error::Validation("There is no such pay head".into()))?;
        let Some(used) = used else {
            self.conn
                .execute("DELETE FROM pay_head_uses WHERE head_id = ?1", [head])?;
            return Ok(());
        };
        if kind != used.kind() {
            return Err(Error::Validation(format!(
                "Only a pay head of the kind \"{}\" can be used for this",
                used.kind().label()
            )));
        }
        self.conn.execute(
            "INSERT INTO pay_head_uses(head_id, company_id, use) VALUES (?1, ?2, ?3)
             ON CONFLICT(head_id) DO UPDATE SET use = excluded.use",
            params![head, company, used.name()],
        )?;
        Ok(())
    }

    fn head_uses(&self, company: i64) -> Result<HashMap<i64, HeadUse>> {
        let mut statement = self
            .conn
            .prepare_cached("SELECT head_id, use FROM pay_head_uses WHERE company_id = ?1")?;
        let rows = statement
            .query_map([company], |r| Ok((r.get(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<(i64, String)>>>()?;
        rows.into_iter()
            .map(|(id, name)| Ok((id, HeadUse::parse(&name)?)))
            .collect()
    }

    /// The pay head that income tax is deducted under.
    pub fn income_tax_head(&self, company: i64) -> Result<Option<i64>> {
        Ok(self
            .head_uses(company)?
            .into_iter()
            .find(|(_, used)| *used == HeadUse::IncomeTax)
            .map(|(id, _)| id))
    }

    fn month_pay(&self, company: i64, month: &str) -> Result<Vec<MonthPay>> {
        let (first, last) = month_days(month)?;
        let uses = self.head_uses(company)?;
        let mut found: Vec<MonthPay> = Vec::new();
        for salary in self.payroll_register(
            company,
            Some(&first.to_string()),
            Some(&last.to_string()),
            None,
        )? {
            if salary.reversal.is_some() {
                continue;
            }
            let lines = self.payroll_lines(company, salary.id)?;
            let structure = self
                .salary(company, salary.employee_id, &last.to_string())?
                .map(|(_, lines)| lines)
                .unwrap_or_default();
            let gross: i128 = lines
                .iter()
                .filter(|l| l.kind == PayHeadKind::Earning)
                .map(|l| i128::from(l.amount))
                .sum();
            let mut by_use: HashMap<HeadUse, i128> = HashMap::new();
            for line in &lines {
                if let Some(used) = uses.get(&line.head_id) {
                    *by_use.entry(*used).or_default() += i128::from(line.amount);
                }
            }
            let fund_wages = structure
                .iter()
                .find(|l| uses.get(&l.head_id) == Some(&HeadUse::ProvidentFund))
                .filter(|l| matches!(l.pay, Pay::Percent(_)))
                .map_or(gross, |fund| {
                    let base: i128 = lines
                        .iter()
                        .filter(|l| {
                            l.kind == PayHeadKind::Earning
                                && (fund.base.is_empty() || fund.base.contains(&l.head_id))
                        })
                        .map(|l| i128::from(l.amount))
                        .sum();
                    fund.ceiling.map_or(base, |most| base.min(most.into()))
                });
            let days = i64::from(last.day()) * 100;
            let (paid_days, of_days) = self
                .conn
                .query_row(
                    "SELECT paid_days, of_days FROM attendance WHERE employee_id = ?1 AND month = ?2",
                    params![salary.employee_id, month],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?
                .unwrap_or((days, days));
            found.push(MonthPay {
                details: self.employee_details(salary.employee_id)?,
                salary,
                gross,
                by_use,
                fund_wages,
                paid_days,
                of_days,
            });
        }
        if found.is_empty() {
            return Err(Error::Validation(format!(
                "No salaries are posted for {month}"
            )));
        }
        found.sort_by(|a, b| a.salary.employee.cmp(&b.salary.employee));
        Ok(found)
    }

    /// The electronic challan and return (ECR) the provident fund portal takes.
    pub fn provident_fund_file(&self, company: i64, month: &str) -> Result<String> {
        let mut text = String::new();
        let mut missing = Vec::new();
        for pay in self.month_pay(company, month)? {
            let part = |used| pay.by_use.get(&used).copied().unwrap_or(0);
            let own = part(HeadUse::ProvidentFund);
            if own == 0 {
                continue;
            }
            if pay.details.uan.is_empty() {
                missing.push(pay.salary.employee.clone());
                continue;
            }
            let rupees = |value: i128| (value + 50) / 100;
            let pension = part(HeadUse::EmployerPension);
            let capped = pay.fund_wages.min(PENSION_CEILING);
            let absent = (pay.of_days - pay.paid_days + 50) / 100;
            let name: String = pay
                .salary
                .employee
                .to_uppercase()
                .chars()
                .filter(|c| c.is_ascii_alphabetic() || matches!(c, ' ' | '.'))
                .collect();
            let _ = write!(
                text,
                "{}#~#{}#~#{}#~#{}#~#{}#~#{}#~#{}#~#{}#~#{}#~#{}#~#0\r\n",
                pay.details.uan,
                name.trim(),
                rupees(pay.gross),
                rupees(pay.fund_wages),
                // Members who are not in the pension scheme have no wages for it.
                if pension == 0 { 0 } else { rupees(capped) },
                rupees(capped),
                rupees(own),
                rupees(pension),
                rupees(part(HeadUse::EmployerProvidentFund)),
                absent
            );
        }
        if !missing.is_empty() {
            return Err(Error::Validation(format!(
                "Give the UAN of {} with employee details",
                missing.join(", ")
            )));
        }
        if text.is_empty() {
            return Err(Error::Validation(
                "No provident fund was deducted. Say which pay head it is with pay-head use".into(),
            ));
        }
        Ok(text)
    }

    /// The columns of the monthly contribution sheet of the insurance portal.
    pub fn state_insurance_table(&self, company: i64, month: &str) -> Result<ReportTable> {
        let mut table = ReportTable::new(
            "ESI monthly contribution",
            &self.company_name(company)?,
            month,
            &[
                ("IP Number", Column::Text),
                ("IP Name", Column::Text),
                ("No of Days", Column::Count),
                ("Total Monthly Wages", Column::Money),
                ("Employee share", Column::Money),
                ("Employer share", Column::Money),
            ],
        );
        let mut totals = [0_i128; 3];
        for pay in self.month_pay(company, month)? {
            let part = |used| pay.by_use.get(&used).copied().unwrap_or(0);
            let shares = [
                pay.gross,
                part(HeadUse::StateInsurance),
                part(HeadUse::EmployerStateInsurance),
            ];
            if shares[1] == 0 && shares[2] == 0 {
                continue;
            }
            if pay.details.esi_number.is_empty() {
                table
                    .notes
                    .push(format!("{} has no ESI number", pay.salary.employee));
            }
            for (total, share) in totals.iter_mut().zip(shares) {
                *total += share;
            }
            let mut cells = vec![
                pay.details.esi_number.into(),
                pay.salary.employee.into(),
                // The portal counts part of a day as a whole one.
                ((pay.paid_days + 99) / 100).into(),
            ];
            cells.extend(shares.map(Into::into));
            table.push(cells);
        }
        let mut cells = vec!["Total".into(), "".into(), "".into()];
        cells.extend(totals.map(Into::into));
        table.push_styled(cells, RowStyle::Total, 0, None);
        Ok(table)
    }

    /// Accounts and amounts for a bulk transfer.
    pub fn salary_transfer_table(&self, company: i64, month: &str) -> Result<ReportTable> {
        let mut table = ReportTable::new(
            "Salary transfer",
            &self.company_name(company)?,
            month,
            &[
                ("Beneficiary", Column::Text),
                ("Account number", Column::Text),
                ("IFSC", Column::Text),
                ("Amount", Column::Money),
                ("Remarks", Column::Text),
            ],
        );
        let mut total = 0_i128;
        for pay in self.month_pay(company, month)? {
            if pay.details.account_number.is_empty() || pay.details.ifsc.is_empty() {
                table
                    .notes
                    .push(format!("{} has no bank account", pay.salary.employee));
            }
            total += i128::from(pay.salary.net);
            table.push(vec![
                pay.salary.employee.into(),
                pay.details.account_number.into(),
                pay.details.ifsc.into(),
                pay.salary.net.into(),
                format!("Salary {month}").into(),
            ]);
        }
        table.push_styled(
            vec![
                "Total".into(),
                "".into(),
                "".into(),
                total.into(),
                "".into(),
            ],
            RowStyle::Total,
            0,
            None,
        );
        Ok(table)
    }

    /// Income tax to deduct in a month: the year's tax on what was paid and is
    /// expected, less what was deducted, over the months left. Returns the
    /// salary of the year, its tax, the tax deducted, and the month's share.
    pub fn income_tax_due(&self, company: i64, employee: i64, month: &str) -> Result<[i128; 4]> {
        let (first, last) = month_days(month)?;
        let april = if first.month() >= 4 {
            first.year()
        } else {
            first.year() - 1
        };
        let kinds: HashMap<i64, PayHeadKind> = self
            .pay_heads(company)?
            .into_iter()
            .map(|h| (h.id, h.details.kind))
            .collect();
        let uses = self.head_uses(company)?;
        let details = self
            .employees(company)?
            .into_iter()
            .find(|e| e.id == employee)
            .ok_or_else(|| Error::Validation("There is no such employee".into()))?
            .details;
        let start = format!("{april}-04-01");
        let (mut earned, mut deducted) = (0_i128, 0_i128);
        for salary in self.payroll_register(company, Some(&start), Some(&last.to_string()), None)? {
            // The month itself is worked out afresh.
            if salary.employee_id != employee
                || salary.reversal.is_some()
                || salary.period_end >= first.to_string()
            {
                continue;
            }
            for line in self.payroll_lines(company, salary.id)? {
                if line.kind == PayHeadKind::Earning {
                    earned += i128::from(line.amount);
                } else if uses.get(&line.head_id) == Some(&HeadUse::IncomeTax) {
                    deducted += i128::from(line.amount);
                }
            }
        }
        let mut left = 0;
        let mut day = first;
        while day.year() == april || day.month() < 4 {
            let end = day
                .checked_add_months(Months::new(1))
                .and_then(|next| next.pred_opt())
                .ok_or_else(|| Error::Validation("The month is out of range".into()))?;
            if details
                .end_date
                .as_ref()
                .is_some_and(|left_on| *left_on < day.to_string())
            {
                break;
            }
            let plan = self.full_month(company, employee, &end.to_string())?;
            earned += plan
                .iter()
                .filter(|pay| kinds.get(&pay.head_id) == Some(&PayHeadKind::Earning))
                .map(|pay| i128::from(pay.amount))
                .sum::<i128>();
            left += 1;
            day = day
                .checked_add_months(Months::new(1))
                .ok_or_else(|| Error::Validation("The month is out of range".into()))?;
        }
        let tax = yearly_tax(earned / 100) * 100;
        if earned / 100 - STANDARD_DEDUCTION > SURCHARGE_FROM {
            return Err(Error::Validation(format!(
                "{} earns more than 50 lakh a year, where a surcharge applies. Work out this tax by hand",
                details.name
            )));
        }
        let share = if left == 0 {
            0
        } else {
            ((tax - deducted).max(0) / left + 99) / 100 * 100
        };
        Ok([earned, tax, deducted, share])
    }

    pub fn income_tax_table(&self, company: i64, month: &str) -> Result<ReportTable> {
        let mut table = ReportTable::new(
            "Income tax on salaries",
            &self.company_name(company)?,
            month,
            &[
                ("Employee", Column::Text),
                ("PAN", Column::Text),
                ("Salary of the year", Column::Money),
                ("Tax of the year", Column::Money),
                ("Deducted so far", Column::Money),
                ("Deduct this month", Column::Money),
            ],
        );
        for employee in self.employees(company)? {
            if self
                .salary(company, employee.id, &month_days(month)?.1.to_string())?
                .is_none()
            {
                continue;
            }
            let due = self.income_tax_due(company, employee.id, month)?;
            let mut cells = vec![
                employee.details.name.into(),
                self.employee_details(employee.id)?.pan.into(),
            ];
            cells.extend(due.map(Into::into));
            table.push(cells);
        }
        table.notes.push(
            "New tax regime with the slabs of 2026-27 and the standard deduction. Later months count at the present salary".into(),
        );
        Ok(table)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yearly_tax_follows_the_slabs_and_the_rebate() {
        // 12.75 lakh of salary is 12 lakh of income, where the rebate ends.
        assert_eq!(yearly_tax(1_275_000), 0);
        // Just above, no more than the excess is due, and cess on it.
        assert_eq!(yearly_tax(1_285_000), 10_400);
        // 16 lakh of income: 20,000 + 40,000 + 60,000, and cess.
        assert_eq!(yearly_tax(1_675_000), 124_800);
        // 30 lakh of income: 3,00,000 up to 24 lakh, 1,80,000 above, and cess.
        assert_eq!(yearly_tax(3_075_000), 499_200);
    }
}
