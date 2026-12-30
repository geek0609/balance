//! What the provident fund, state insurance, the bank and the income tax office
//! need to know about salaries.
use crate::sharing::Cached as _;
use crate::{
    parse_date,
    payroll::{PayHeadKind, PayrollAccrual},
    salaries::{capped, legal_fund_wages, month_days, Pay},
    tables::{escape, grouped, ColumnKind as Column, ReportTable, RowStyle},
    Error, Result, Store,
};
use chrono::{Datelike, Months};
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::HashMap;
use std::fmt::Write;

pub(crate) const TABLES: &[&str] = &[
    "employee_details",
    "pay_head_uses",
    "earlier_salaries",
    "tax_declarations",
];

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

pub(crate) fn migrate_declarations(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS tax_declarations(
            id INTEGER PRIMARY KEY,
            company_id INTEGER NOT NULL REFERENCES companies(id),
            employee_id INTEGER NOT NULL REFERENCES payroll_employees(id),
            year INTEGER NOT NULL,
            old_regime INTEGER NOT NULL CHECK(old_regime IN (0, 1)),
            exempt INTEGER NOT NULL CHECK(exempt >= 0),
            deductions INTEGER NOT NULL CHECK(deductions >= 0),
            other_income INTEGER NOT NULL CHECK(other_income >= 0),
            age INTEGER NOT NULL CHECK(age >= 0),
            UNIQUE(employee_id, year)
        );",
    )?;
    Ok(())
}

/// Salary paid before these books started, or by another employer.
pub(crate) fn migrate_earlier(conn: &Connection) -> Result<()> {
    let known: bool = conn.read_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('salary_lines') WHERE name = 'less')",
        [],
        |r| r.get(0),
    )?;
    if !known {
        conn.execute_batch(
            "ALTER TABLE salary_lines ADD COLUMN less INTEGER REFERENCES payroll_heads(id);",
        )?;
    }
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS earlier_salaries(
            id INTEGER PRIMARY KEY,
            company_id INTEGER NOT NULL REFERENCES companies(id),
            employee_id INTEGER NOT NULL REFERENCES payroll_employees(id),
            year INTEGER NOT NULL,
            salary INTEGER NOT NULL CHECK(salary >= 0),
            tax INTEGER NOT NULL CHECK(tax >= 0),
            UNIQUE(employee_id, year)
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
    ProfessionalTax,
}

impl HeadUse {
    pub const ALL: [(&'static str, Self); 7] = [
        ("pf", Self::ProvidentFund),
        ("employer-pf", Self::EmployerProvidentFund),
        ("employer-pension", Self::EmployerPension),
        ("esi", Self::StateInsurance),
        ("employer-esi", Self::EmployerStateInsurance),
        ("income-tax", Self::IncomeTax),
        ("professional-tax", Self::ProfessionalTax),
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
            Self::ProvidentFund
            | Self::StateInsurance
            | Self::IncomeTax
            | Self::ProfessionalTax => PayHeadKind::Deduction,
            _ => PayHeadKind::EmployerContribution,
        }
    }
}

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
/// Surcharge in percent on income above these.
const SURCHARGE: [(i128, i128); 3] = [(5_000_000, 10), (10_000_000, 15), (20_000_000, 25)];

/// What an employee declared for the income tax of a year. Amounts are in hundredths.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TaxDeclaration {
    pub old_regime: bool,
    /// Allowances free of tax, such as for house rent.
    pub exempt: i64,
    /// Deductions for savings, insurance and so on, at their legal limits.
    pub deductions: i64,
    /// Other income to deduct tax on.
    pub other_income: i64,
    /// 60 and 80 have higher limits under the old regime.
    pub age: i64,
}

/// Slabs of the old regime above its first limit.
const OLD_SLABS: [(i128, i128); 3] = [(250_000, 5), (500_000, 20), (1_000_000, 30)];
const OLD_REBATE_LIMIT: i128 = 500_000;

impl TaxDeclaration {
    fn standard_deduction(&self) -> i128 {
        if self.old_regime {
            50_000
        } else {
            STANDARD_DEDUCTION
        }
    }

    /// What the declaration takes off the salary besides the standard deduction, in rupees.
    fn less(&self) -> i128 {
        if self.old_regime {
            (i128::from(self.exempt) + i128::from(self.deductions)) / 100
        } else {
            0
        }
    }

    /// Taxable income in rupees for a salary in rupees.
    fn income(&self, salary: i128) -> i128 {
        (salary - self.standard_deduction()).max(0) + i128::from(self.other_income) / 100
            - self.less().min(
                (salary - self.standard_deduction()).max(0) + i128::from(self.other_income) / 100,
            )
    }

    /// Yearly tax with surcharge and cess on a salary, to the nearest ten rupees.
    fn yearly_tax(&self, salary: i128) -> i128 {
        // Four percent health and education cess.
        (self.with_surcharge(self.income(salary)) * 104 + 5_000_000) / 10_000_000 * 10
    }

    /// Tax before cess in hundredths of a paisa.
    fn with_surcharge(&self, income: i128) -> i128 {
        let rebate = if self.old_regime {
            OLD_REBATE_LIMIT
        } else {
            REBATE_LIMIT
        };
        if income <= rebate {
            return 0;
        }
        let slabs: &[(i128, i128)] = if self.old_regime { &OLD_SLABS } else { &SLABS };
        // Older people pay nothing up to a higher limit under the old regime.
        let free = match (self.old_regime, self.age) {
            (true, 80..) => 500_000,
            (true, 60..) => 300_000,
            _ => 0,
        };
        let mut percent = 0;
        for (index, (above, rate)) in slabs.iter().enumerate() {
            let to = slabs.get(index + 1).map_or(i128::MAX, |next| next.0);
            percent += (income.min(to) - free.max(*above)).max(0) * rate;
        }
        // Just above the rebate the new regime takes no more than the excess.
        let tax = if self.old_regime {
            percent
        } else {
            percent.min((income - rebate) * 100)
        };
        let highest = (self.old_regime && income > 50_000_000).then_some((50_000_000, 37));
        match highest.or(SURCHARGE
            .iter()
            .rev()
            .copied()
            .find(|(above, _)| income > *above))
        {
            None => tax * 100,
            // Going over a limit never costs more than what is earned above it.
            Some((above, rate)) => {
                (tax * (100 + rate)).min(self.with_surcharge(above) + (income - above) * 10_000)
            }
        }
    }
}

struct MonthPay {
    salary: PayrollAccrual,
    details: EmployeeDetails,
    gross: i128,
    by_use: HashMap<HeadUse, i128>,
    /// What the provident fund percentage applied to.
    fund_wages: i128,
    /// The part of it that counts for pension and insurance.
    pension_wages: i128,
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
        &self,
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
        self.conn.change(
            "INSERT INTO employee_details(employee_id, company_id, uan, esi_number, pan, account_number, ifsc)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(employee_id) DO UPDATE SET uan = excluded.uan, esi_number = excluded.esi_number,
                 pan = excluded.pan, account_number = excluded.account_number, ifsc = excluded.ifsc",
            params![employee, company, uan, esi, pan, clean(&details.account_number), ifsc],
        )?;
        Ok(())
    }

    /// Say what a pay head is for, so that the returns find it.
    pub fn set_head_use(&self, company: i64, head: i64, used: Option<HeadUse>) -> Result<()> {
        let kind = self
            .pay_heads(company)?
            .into_iter()
            .find(|h| h.id == head)
            .map(|h| h.details.kind)
            .ok_or_else(|| Error::Validation("There is no such pay head".into()))?;
        let Some(used) = used else {
            self.conn
                .change("DELETE FROM pay_head_uses WHERE head_id = ?1", [head])?;
            return Ok(());
        };
        if kind != used.kind() {
            return Err(Error::Validation(format!(
                "Only a pay head of the kind \"{}\" can be used for this",
                used.kind().label()
            )));
        }
        self.conn.change(
            "INSERT INTO pay_head_uses(head_id, company_id, use) VALUES (?1, ?2, ?3)
             ON CONFLICT(head_id) DO UPDATE SET use = excluded.use",
            params![head, company, used.name()],
        )?;
        Ok(())
    }

    pub(crate) fn head_uses(&self, company: i64) -> Result<HashMap<i64, HeadUse>> {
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

    /// Pays over what salaries up to the end of a month still owe under some
    /// pay heads. Returns the voucher and what was paid for each ledger.
    pub fn deposit_contributions(
        &mut self,
        company: i64,
        month: &str,
        group: &[HeadUse],
        bank: i64,
        date: &str,
        number: &str,
        narration: &str,
    ) -> Result<(i64, i64)> {
        let (_, last) = month_days(month)?;
        parse_date(date)?;
        let uses = self.head_uses(company)?;
        let mut ledgers: Vec<i64> = self
            .pay_heads(company)?
            .iter()
            .filter(|head| uses.get(&head.id).is_some_and(|used| group.contains(used)))
            .map(|head| {
                head.details
                    .liability_ledger_id
                    .unwrap_or(head.details.ledger_id)
            })
            .collect();
        ledgers.sort_unstable();
        ledgers.dedup();
        if ledgers.is_empty() {
            return Err(Error::Validation(
                "No pay head is marked for this. Say what each is for with pay-head use".into(),
            ));
        }
        let mut postings = Vec::new();
        let mut total = 0_i64;
        for ledger in ledgers {
            // Salaries of later months wait; whatever was paid counts.
            let owed: i64 = self.conn.read_row(
                "SELECT -COALESCE(SUM(p.amount), 0) FROM postings p JOIN vouchers v ON v.id = p.voucher_id
                 LEFT JOIN payroll_accruals a ON a.voucher_id = v.id
                 WHERE p.ledger_id = ?1 AND (p.amount > 0 OR COALESCE(a.period_end, v.date) <= ?2)
                 AND NOT EXISTS(SELECT 1 FROM payroll_accruals x WHERE x.reversal_voucher_id = v.id
                                OR (x.voucher_id = v.id AND x.reversal_voucher_id IS NOT NULL))",
                params![ledger, last.to_string()],
                |r| r.get(0),
            )?;
            if owed > 0 {
                postings.push(crate::Posting {
                    ledger_id: ledger,
                    amount: owed,
                });
                total += owed;
            }
        }
        if total == 0 {
            return Err(Error::Validation(format!(
                "Nothing is left to pay for {month}"
            )));
        }
        postings.push(crate::Posting {
            ledger_id: bank,
            amount: -total,
        });
        let voucher = self.post_voucher_with_reference(
            company,
            crate::VoucherKind::Payment,
            number,
            date,
            narration,
            &postings,
        )?;
        Ok((voucher, total))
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
        let people = self.employees(company)?;
        // By the month it is for, as the voucher can be dated later.
        for salary in self.payroll_register(company, None, None, None)? {
            if salary.reversal.is_some() || !salary.period_end.starts_with(&format!("{month}-")) {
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
            let (fund_wages, pension_wages) = structure
                .iter()
                .find(|l| uses.get(&l.head_id) == Some(&HeadUse::ProvidentFund))
                .filter(|l| matches!(l.pay, Pay::Percent(_)))
                .map_or((gross, legal_fund_wages(gross, first)), |fund| {
                    let base: i128 = lines
                        .iter()
                        .filter(|l| {
                            l.kind == PayHeadKind::Earning
                                && (fund.base.is_empty() || fund.base.contains(&l.head_id))
                        })
                        .map(|l| i128::from(l.amount))
                        .sum();
                    let wages = capped(base, fund.ceiling, first);
                    (wages, legal_fund_wages(base, first).min(wages))
                });
            let details = people
                .iter()
                .find(|one| one.id == salary.employee_id)
                .map(|one| &one.details);
            let day = |text: Option<&String>| text.map(|text| crate::parse_date(text)).transpose();
            let joined =
                day(details.and_then(|d| d.start_date.as_ref()))?.map_or(first, |on| on.max(first));
            let left =
                day(details.and_then(|d| d.end_date.as_ref()))?.map_or(last, |on| on.min(last));
            let (paid_days, of_days) = self.days_paid(salary.employee_id, month, (joined, left))?;
            found.push(MonthPay {
                details: self.employee_details(salary.employee_id)?,
                salary,
                gross,
                by_use,
                fund_wages,
                pension_wages,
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
            let insured = pay.pension_wages;
            let expected = (insured * 833 + 5_000) / 10_000;
            if pension != 0 && (pension - expected).abs() > 100 {
                return Err(Error::Validation(format!(
                    "The pension of {} is {}, but 8.33% of the wages of {} is {}. Use ceiling=legal in the salary to follow the law's ceiling, then post the month again",
                    pay.salary.employee,
                    rupees(pension),
                    rupees(insured),
                    rupees(expected)
                )));
            }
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
                if pension == 0 { 0 } else { rupees(insured) },
                rupees(insured),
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
            // Only what is still owed.
            if pay.salary.outstanding <= 0 {
                continue;
            }
            if pay.details.account_number.is_empty() || pay.details.ifsc.is_empty() {
                table
                    .notes
                    .push(format!("{} has no bank account", pay.salary.employee));
            }
            total += pay.salary.outstanding;
            table.push(vec![
                pay.salary.employee.into(),
                pay.details.account_number.into(),
                pay.details.ifsc.into(),
                pay.salary.outstanding.into(),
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
        let earlier: Option<(i64, i64)> = self
            .conn
            .read_row(
                "SELECT salary, tax FROM earlier_salaries WHERE employee_id = ?1 AND year = ?2",
                params![employee, april],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let (mut earned, mut deducted) =
            earlier.map_or((0, 0), |(salary, tax)| (salary.into(), i128::from(tax)));
        let mut posted = 0;
        for salary in self.payroll_register(company, Some(&start), Some(&last.to_string()), None)? {
            // The month itself is worked out afresh.
            if salary.employee_id != employee
                || salary.reversal.is_some()
                || salary.period_end >= first.to_string()
            {
                continue;
            }
            posted += 1;
            for line in self.payroll_lines(company, salary.id)? {
                if line.kind == PayHeadKind::Earning {
                    earned += i128::from(line.amount);
                } else if uses.get(&line.head_id) == Some(&HeadUse::IncomeTax) {
                    deducted += i128::from(line.amount);
                }
            }
        }
        // Without the months before, the year's tax would come out too low.
        let mut expected = 0;
        let mut day = parse_date(&start)?;
        while day < first {
            let next = day + Months::new(1);
            if details
                .start_date
                .as_ref()
                .is_none_or(|joined| *joined < next.to_string())
            {
                expected += 1;
            }
            day = next;
        }
        if earlier.is_none() && posted < expected {
            return Err(Error::Validation(format!(
                "{} has {posted} salaries posted for the {expected} months from April to before {month}. Give what was paid and deducted elsewhere with employee earlier-salary, or the joining date",
                details.name
            )));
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
        let declared = self.tax_declaration(employee, april)?;
        let mut tax = declared.yearly_tax(earned / 100) * 100;
        // Without a PAN at least a fifth of the income is deducted.
        if tax > 0 && self.employee_details(employee)?.pan.is_empty() {
            tax = tax.max(declared.income(earned / 100) / 5 * 100);
        }
        let share = if left == 0 {
            0
        } else {
            ((tax - deducted).max(0) / left + 99) / 100 * 100
        };
        Ok([earned, tax, deducted, share])
    }

    /// A year's salary and tax of one employee, month by month, as a page to
    /// hand over.
    pub fn salary_statement_html(&self, company: i64, employee: i64, year: i32) -> Result<String> {
        let who = self
            .employees(company)?
            .into_iter()
            .find(|e| e.id == employee)
            .ok_or_else(|| Error::Validation("There is no such employee".into()))?
            .details;
        let details = self.employee_details(employee)?;
        let uses = self.head_uses(company)?;
        let earlier: Option<(i64, i64)> = self
            .conn
            .read_row(
                "SELECT salary, tax FROM earlier_salaries WHERE employee_id = ?1 AND year = ?2",
                params![employee, year],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let mut rows: Vec<(String, i128, i128)> = Vec::new();
        let (from, to) = (format!("{year}-04-01"), format!("{}-03-31", year + 1));
        for salary in self.payroll_register(company, Some(&from), Some(&to), None)? {
            if salary.employee_id != employee || salary.reversal.is_some() {
                continue;
            }
            let (mut earned, mut tax) = (0, 0);
            for line in self.payroll_lines(company, salary.id)? {
                if line.kind == PayHeadKind::Earning {
                    earned += i128::from(line.amount);
                } else if uses.get(&line.head_id) == Some(&HeadUse::IncomeTax) {
                    tax += i128::from(line.amount);
                }
            }
            let month = parse_date(&salary.period_end)?.format("%B %Y").to_string();
            rows.push((month, earned, tax));
        }
        if let Some((salary, tax)) = earlier {
            rows.insert(
                0,
                ("Paid before or elsewhere".into(), salary.into(), tax.into()),
            );
        }
        if rows.is_empty() {
            return Err(Error::Validation(format!(
                "No salary of {} is posted for {year}-{}",
                who.name,
                (year + 1) % 100
            )));
        }
        let money = |value: i128| grouped(value, 2, true);
        let earned: i128 = rows.iter().map(|row| row.1).sum();
        let deducted: i128 = rows.iter().map(|row| row.2).sum();
        let declared = self.tax_declaration(employee, year)?;
        let income = declared.income(earned / 100);
        let tax = declared.yearly_tax(earned / 100);
        let standard = declared.standard_deduction().min(earned / 100) * 100;
        let profile = self.company_profile(company)?;
        let mut h = format!(
            "<!doctype html><html><head><meta charset=\"utf-8\"><title>Salary statement</title><style>@page{{size:A4;margin:16mm}}body{{font:13px 'Segoe UI',Arial,sans-serif;color:#182430;max-width:760px;margin:24px auto}}h1{{font-size:20px;margin:0}}h2{{font-size:15px;margin:14px 0 8px}}p{{margin:2px 0;color:#445}}table{{border-collapse:collapse;width:100%;margin-top:10px}}td,th{{padding:6px 8px;border:1px solid #c5d0d8;text-align:left}}.n{{text-align:right;font-variant-numeric:tabular-nums}}.t td{{font-weight:700;background:#f0f4f7}}</style></head><body><h1>{}</h1><p>{}</p><h2>Salary and income tax, 1 April {year} to 31 March {}</h2><table><tr><th>Employee</th><td>{} ({})</td><th>PAN</th><td>{}</td></tr></table><table><tr><th>Month</th><th class=\"n\">Salary</th><th class=\"n\">Tax deducted</th></tr>",
            escape(&self.company_name(company)?),
            escape(&profile.address).replace('\n', ", "),
            year + 1,
            escape(&who.name),
            escape(&who.code),
            escape(if details.pan.is_empty() {
                "Not given"
            } else {
                &details.pan
            }),
        );
        for (month, salary, tax) in &rows {
            let _ = write!(
                h,
                "<tr><td>{}</td><td class=\"n\">{}</td><td class=\"n\">{}</td></tr>",
                escape(month),
                money(*salary),
                money(*tax)
            );
        }
        let _ = write!(
            h,
            "<tr class=\"t\"><td>Total</td><td class=\"n\">{}</td><td class=\"n\">{}</td></tr></table><table>",
            money(earned),
            money(deducted)
        );
        let before_cess = declared.with_surcharge(income);
        let other = i128::from(declared.other_income);
        for (label, value) in [
            ("Salary", earned),
            ("Less standard deduction", -standard),
            ("Other income", other),
            (
                "Less exempt allowances and deductions",
                income * 100 - (earned - standard) - other,
            ),
            ("Taxable income", income * 100),
            ("Tax after rebate, with surcharge", (before_cess + 50) / 100),
            (
                "Health and education cess, rounded",
                tax * 100 - (before_cess + 50) / 100,
            ),
            ("Tax of the year", tax * 100),
            ("Tax deducted", deducted),
            (
                if tax * 100 >= deducted {
                    "Still to pay"
                } else {
                    "Deducted too much"
                },
                (tax * 100 - deducted).abs(),
            ),
        ] {
            if value == 0
                && matches!(
                    label,
                    "Other income" | "Less exempt allowances and deductions"
                )
            {
                continue;
            }
            let _ = write!(
                h,
                "<tr><td>{label}</td><td class=\"n\">{}</td></tr>",
                money(value)
            );
        }
        let _ = write!(h, "</table><p style=\"margin-top:12px\">Worked out under the {} tax regime from the salaries in the books. This page does not replace the certificate in Form 130, which is downloaded from the income tax portal.</p></body></html>", if declared.old_regime { "old" } else { "new" });
        Ok(h)
    }

    pub fn tax_declaration(&self, employee: i64, year: i32) -> Result<TaxDeclaration> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT old_regime, exempt, deductions, other_income, age FROM tax_declarations
                 WHERE employee_id = ?1 AND year = ?2",
            )?
            .query_row(params![employee, year], |r| {
                Ok(TaxDeclaration {
                    old_regime: r.get(0)?,
                    exempt: r.get(1)?,
                    deductions: r.get(2)?,
                    other_income: r.get(3)?,
                    age: r.get(4)?,
                })
            })
            .optional()?
            .unwrap_or_default())
    }

    /// Keep what an employee declared for a year, which is its April's.
    pub fn save_tax_declaration(
        &mut self,
        company: i64,
        employee: i64,
        year: i32,
        d: &TaxDeclaration,
    ) -> Result<()> {
        if [d.exempt, d.deductions, d.other_income, d.age]
            .iter()
            .any(|value| *value < 0)
        {
            return Err(Error::Validation("Amounts must not be negative".into()));
        }
        if !d.old_regime && (d.exempt != 0 || d.deductions != 0) {
            return Err(Error::Validation(
                "Exempt allowances and deductions count only under the old regime".into(),
            ));
        }
        self.conn.change(
            "INSERT INTO tax_declarations(company_id, employee_id, year, old_regime, exempt, deductions, other_income, age)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(employee_id, year) DO UPDATE SET old_regime = excluded.old_regime, exempt = excluded.exempt,
                 deductions = excluded.deductions, other_income = excluded.other_income, age = excluded.age",
            params![company, employee, year, d.old_regime, d.exempt, d.deductions, d.other_income, d.age],
        )?;
        Ok(())
    }

    /// Record salary and tax of a year that these books do not have: from
    /// before they started, or from another employer. The year is its April's.
    pub fn save_earlier_salary(
        &self,
        company: i64,
        employee: i64,
        year: i32,
        salary: i64,
        tax: i64,
    ) -> Result<()> {
        if !self.employees(company)?.iter().any(|e| e.id == employee) {
            return Err(Error::Validation("There is no such employee".into()));
        }
        if salary < 0 || tax < 0 || tax > salary {
            return Err(Error::Validation(
                "Give the salary and the tax deducted from it".into(),
            ));
        }
        self.conn.change(
            "INSERT INTO earlier_salaries(company_id, employee_id, year, salary, tax) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(employee_id, year) DO UPDATE SET salary = excluded.salary, tax = excluded.tax",
            params![company, employee, year, salary, tax],
        )?;
        Ok(())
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
            let due = match self.income_tax_due(company, employee.id, month) {
                Ok(due) => due,
                Err(Error::Validation(reason)) => {
                    table.notes.push(reason);
                    continue;
                }
                Err(error) => return Err(error),
            };
            let mut cells = vec![
                employee.details.name.into(),
                self.employee_details(employee.id)?.pan.into(),
            ];
            cells.extend(due.map(Into::into));
            table.push(cells);
        }
        table.notes.push(
            "New tax regime with the slabs of 2026-27 and the standard deduction, or the old one where the employee chose it. Later months count at the present salary".into(),
        );
        Ok(table)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yearly_tax_follows_the_slabs_and_the_rebate() {
        let yearly_tax = |salary| TaxDeclaration::default().yearly_tax(salary);
        // 12.75 lakh of salary is 12 lakh of income, where the rebate ends.
        assert_eq!(yearly_tax(1_275_000), 0);
        // Just above, no more than the excess is due, and cess on it.
        assert_eq!(yearly_tax(1_285_000), 10_400);
        // 16 lakh of income: 20,000 + 40,000 + 60,000, and cess.
        assert_eq!(yearly_tax(1_675_000), 124_800);
        // 30 lakh of income: 3,00,000 up to 24 lakh, 1,80,000 above, and cess.
        assert_eq!(yearly_tax(3_075_000), 499_200);
        // 50 lakh of income is taxed 10,80,000. Just above it, only the excess
        // is added; well above, a tenth of the tax.
        assert_eq!(yearly_tax(5_075_000), 1_123_200);
        assert_eq!(yearly_tax(5_085_000), 1_133_600);
        assert_eq!(yearly_tax(6_075_000), 1_578_720);
        let old = TaxDeclaration {
            old_regime: true,
            deductions: 15_000_000,
            ..Default::default()
        };
        // 5 lakh of income is free after the rebate; a little more is taxed in full.
        assert_eq!(old.yearly_tax(700_000), 0);
        assert_eq!(old.yearly_tax(710_000), 15_080);
        // 10 lakh of income: 12,500 + 1,00,000, and cess. From 60 the first slab is 2,500 less.
        assert_eq!(old.yearly_tax(1_200_000), 117_000);
        assert_eq!(
            TaxDeclaration { age: 62, ..old }.yearly_tax(1_200_000),
            114_400
        );
        assert_eq!(
            TaxDeclaration { age: 81, ..old }.yearly_tax(1_200_000),
            104_000
        );
    }

    #[test]
    fn the_ceiling_changes_in_the_middle_of_a_month() {
        let wages = |rupees: i128, month: &str| {
            legal_fund_wages(rupees * 100, month_days(month).unwrap().0)
        };
        assert_eq!(wages(20_000, "2026-08"), 1_500_000);
        assert_eq!(wages(20_000, "2026-09"), 1_733_333);
        assert_eq!(wages(30_000, "2026-10"), 2_500_000);
    }
}
