//! Pay heads, employees, salaries, budgets and scenarios from Tally.
use super::{
    attempt, key,
    source::{BudgetLine, EmployeeRecord},
    Base, Run,
};
use crate::sharing::Cached as _;
use crate::{
    budgets::{write_version, BudgetDraft, BudgetTarget, GroupTarget},
    held::Scenario,
    payroll::{write_employee, write_pay_head, EmployeeDraft, PayHeadDraft, PayHeadKind},
    payroll_returns::{EmployeeDetails, HeadUse},
    salaries::month_days,
    Category, Error, Result,
};
use chrono::Datelike;
use rusqlite::{params, OptionalExtension};
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Fund {
    Provident,
    Insurance,
    IncomeTax,
}

fn fund(text: &str) -> Option<Fund> {
    let text = text.to_lowercase();
    let word = |wanted: &[&str]| {
        text.split(|c: char| !c.is_alphanumeric())
            .any(|word| wanted.contains(&word))
    };
    if text.contains("national pension") || word(&["nps"]) {
        None
    } else if text.contains("income tax") || word(&["tds"]) {
        Some(Fund::IncomeTax)
    } else if text.contains("state insurance") || word(&["esi", "esic"]) {
        Some(Fund::Insurance)
    } else if text.contains("provident") || text.contains("pension") || word(&["pf", "epf", "eps"])
    {
        Some(Fund::Provident)
    } else {
        None
    }
}

fn kind_of(pay_type: &str) -> PayHeadKind {
    let pay_type = pay_type.to_lowercase();
    if pay_type.contains("employer") || pay_type.contains("gratuity") {
        PayHeadKind::EmployerContribution
    } else if pay_type.contains("deduction") || pay_type.contains("loan") {
        PayHeadKind::Deduction
    } else {
        PayHeadKind::Earning
    }
}

struct Head {
    id: i64,
    kind: PayHeadKind,
    tax: bool,
    monthly: bool,
}

/// The April that starts a date's financial year.
fn april(date: &str) -> i32 {
    let part = |range| {
        date.get(range)
            .and_then(|p: &str| p.parse().ok())
            .unwrap_or(0)
    };
    part(0..4) - i32::from(part(5..7) < 4)
}

impl Run<'_, '_> {
    /// Turn a refusal into an exception. Anything else stops the run.
    fn tried<T>(&mut self, name: String, result: Result<T>) -> Result<Option<T>> {
        match result {
            Ok(value) => Ok(Some(value)),
            Err(Error::Validation(reason)) => {
                self.except("Not imported", name, reason, "");
                Ok(None)
            }
            Err(other) => Err(other),
        }
    }

    pub(super) fn payroll(&mut self) -> Result<()> {
        let heads = self.pay_heads()?;
        if self.data.employees.is_empty() {
            return Ok(());
        }
        self.employees(&heads)?;
        self.attendance()
    }

    /// Days paid by month. Leave without pay is taken off the month, and
    /// otherwise the days present are paid.
    fn attendance(&mut self) -> Result<()> {
        let (store, company, data) = (self.store, self.books.company, self.data);
        let people: HashMap<String, i64> = store
            .employees(company)?
            .into_iter()
            .map(|e| (key(&e.details.name), e.id))
            .collect();
        let unpaid = |kind: &str| {
            let (kind, unit) = data.attendance_types.get(&kind.to_lowercase())?;
            if !unit.is_empty() && !unit.starts_with("day") {
                None
            } else if kind.contains("without pay") {
                Some(true)
            } else if kind.contains("with pay") {
                Some(false)
            } else {
                None
            }
        };
        // Pay can follow either kind when both are recorded.
        let followed: HashSet<bool> = data
            .ledgers
            .iter()
            .filter_map(|ledger| unpaid(&ledger.pay_attendance))
            .collect();
        let basis = data.ledgers.iter().map(|l| l.pay_days).max().unwrap_or(0);
        let mut months: BTreeMap<(String, String), [Option<i64>; 2]> = BTreeMap::new();
        // Hours and pieces, by what Tally calls them.
        let mut work: BTreeMap<(String, String, String), i64> = BTreeMap::new();
        for voucher in &data.vouchers {
            if voucher.cancelled || voucher.optional {
                continue;
            }
            for line in &voucher.attendance {
                match unpaid(&line.kind) {
                    Some(unpaid) => {
                        let month = voucher.date.chars().take(7).collect();
                        let days = months.entry((line.employee.clone(), month)).or_default();
                        *days[usize::from(unpaid)].get_or_insert(0) += line.value;
                    }
                    None => {
                        let month = voucher.date.chars().take(7).collect();
                        *work
                            .entry((line.employee.clone(), month, line.kind.clone()))
                            .or_default() += line.value * 10;
                    }
                }
            }
        }
        let (mut added, mut failed) = (0, 0);
        for ((name, month), [present, away]) in &months {
            let label = format!("Attendance of {name} in {month}");
            let Some(employee) = people.get(&key(name)).copied() else {
                failed += 1;
                self.except("Not imported", label, "There is no such employee", "");
                continue;
            };
            let (_, last) = month_days(month)?;
            let of = if basis > 0 {
                basis
            } else {
                i64::from(last.day()) * 100
            };
            let paid = match (present, away) {
                (Some(present), away) if away.is_none() || followed == HashSet::from([false]) => {
                    *present
                }
                (_, away) => of - away.unwrap_or(0),
            };
            let saved: Option<(i64, i64)> = self
                .books
                .conn
                .read_row(
                    "SELECT paid_days, of_days FROM attendance WHERE employee_id = ?1 AND month = ?2",
                    params![employee, month],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if let Some(saved) = saved {
                if saved != (paid, of) {
                    self.except(
                        "Note",
                        label,
                        "The attendance in these books differs and was kept",
                        "",
                    );
                }
                continue;
            }
            let result = store.set_attendance(company, employee, month, paid, Some(of));
            match self.tried(label, result)? {
                Some(()) => added += 1,
                None => failed += 1,
            }
        }
        if !months.is_empty() {
            self.count("Attendance", months.len(), added, failed);
        }
        let (mut added, mut failed) = (0, 0);
        for ((name, month, kind), quantity) in &work {
            let label = format!("{kind} of {name} in {month}");
            let Some(employee) = people.get(&key(name)).copied() else {
                failed += 1;
                self.except("Not imported", label, "There is no such employee", "");
                continue;
            };
            if store
                .work_done(employee, month)?
                .contains_key(&kind.to_lowercase())
            {
                continue;
            }
            let result = store.set_work(company, employee, month, kind, *quantity);
            match self.tried(label, result)? {
                Some(()) => added += 1,
                None => failed += 1,
            }
        }
        if !work.is_empty() {
            self.count("Hours and pieces", work.len(), added, failed);
        }
        Ok(())
    }

    fn pay_heads(&mut self) -> Result<HashMap<String, Head>> {
        let (store, company, data) = (self.store, self.books.company, self.data);
        let uses = store.head_uses(company)?;
        let mut heads: HashMap<String, Head> = store
            .pay_heads(company)?
            .into_iter()
            .map(|head| {
                let known = Head {
                    id: head.id,
                    kind: head.details.kind,
                    tax: uses.get(&head.id) == Some(&HeadUse::IncomeTax),
                    monthly: true,
                };
                (key(&head.details.name), known)
            })
            .collect();
        // Deductions come first, since the employer's share is owed to the
        // same fund.
        let mut records: Vec<_> = data
            .ledgers
            .iter()
            .filter(|ledger| !ledger.pay_type.is_empty())
            .collect();
        records
            .sort_by_key(|ledger| kind_of(&ledger.pay_type) == PayHeadKind::EmployerContribution);
        let mut owed: Vec<(Fund, i64)> = Vec::new();
        let (mut added, mut failed) = (0, 0);
        for record in &records {
            let kind = kind_of(&record.pay_type);
            let belongs = fund(&format!("{} {}", record.pay_statute, record.name));
            let ledger = self.books.ledger(&record.name).ok().map(|l| l.id);
            if let (PayHeadKind::Deduction, Some(fund), Some(ledger)) = (kind, belongs, ledger) {
                owed.push((fund, ledger));
            }
            let monthly = record.pay_period.is_empty()
                || record.pay_period.to_lowercase().starts_with("month");
            if let Some(known) = heads.get_mut(&key(&record.name)) {
                known.monthly = monthly;
                continue;
            }
            let liability = owed
                .iter()
                .find(|(fund, _)| Some(*fund) == belongs)
                .map(|(_, ledger)| *ledger);
            let made = attempt(self.books.conn, || {
                if kind == PayHeadKind::EmployerContribution && liability.is_none() {
                    return Err(Error::Validation(
                        "Tally does not say which ledger the employer owes this to. Add it with pay-head create".into(),
                    ));
                }
                write_pay_head(
                    self.books.conn,
                    company,
                    &PayHeadDraft {
                        kind,
                        name: record.name.clone(),
                        ledger_id: self.books.ledger(&record.name)?.id,
                        liability_ledger_id: liability
                            .filter(|_| kind == PayHeadKind::EmployerContribution),
                    },
                )
            });
            let Some(id) = self.tried(format!("Pay head {}", record.name), made)? else {
                failed += 1;
                continue;
            };
            added += 1;
            let other_charges = record.pay_type.to_lowercase().contains("other");
            let about = format!("{} {}", record.pay_statute, record.name).to_lowercase();
            let pension = about.contains("eps") || about.contains("pension");
            let used = match (kind, belongs) {
                _ if other_charges => None,
                (PayHeadKind::Deduction, Some(Fund::Provident)) => Some(HeadUse::ProvidentFund),
                (PayHeadKind::Deduction, Some(Fund::Insurance)) => Some(HeadUse::StateInsurance),
                (PayHeadKind::Deduction, Some(Fund::IncomeTax)) => Some(HeadUse::IncomeTax),
                (PayHeadKind::EmployerContribution, Some(Fund::Provident)) if pension => {
                    Some(HeadUse::EmployerPension)
                }
                (PayHeadKind::EmployerContribution, Some(Fund::Provident)) => {
                    Some(HeadUse::EmployerProvidentFund)
                }
                (PayHeadKind::EmployerContribution, Some(Fund::Insurance)) => {
                    Some(HeadUse::EmployerStateInsurance)
                }
                _ => None,
            };
            if used.is_some() {
                store.set_head_use(company, id, used)?;
            }
            heads.insert(
                key(&record.name),
                Head {
                    id,
                    kind,
                    tax: used == Some(HeadUse::IncomeTax),
                    monthly,
                },
            );
        }
        self.count("Pay heads", records.len(), added, failed);
        Ok(heads)
    }

    /// The ledger that salaries are owed to: the one payroll vouchers credit
    /// most often, or one named like it, or a new one.
    fn salaries_owed(&mut self, heads: &HashMap<String, Head>) -> Result<i64> {
        let mut found: BTreeMap<String, usize> = BTreeMap::new();
        for voucher in self
            .data
            .vouchers
            .iter()
            .filter(|v| self.pays(&v.voucher_type))
        {
            for entry in voucher.entries.iter().filter(|e| e.amount < 0) {
                let name = key(&entry.ledger);
                if !heads.contains_key(&name)
                    && self.books.category(&entry.ledger) == Some(Category::Liability)
                {
                    *found.entry(name).or_default() += 1;
                }
            }
        }
        let used = found
            .into_iter()
            .max_by_key(|(_, count)| *count)
            .map(|(name, _)| name);
        let named = || {
            let mut names: Vec<_> = self
                .books
                .ledgers
                .keys()
                .filter(|name| {
                    name.contains("payable")
                        && ["salary", "salaries", "wages"]
                            .iter()
                            .any(|w| name.contains(w))
                        && !heads.contains_key(*name)
                        && self.books.category(name) == Some(Category::Liability)
                })
                .cloned()
                .collect();
            names.sort();
            names.into_iter().next()
        };
        if let Some(name) = used.or_else(named) {
            return Ok(self.books.ledger(&name)?.id);
        }
        let group = ["current liabilities", "liability"]
            .into_iter()
            .find_map(|name| self.books.groups.get(name))
            .ok_or_else(|| Error::Validation("There is no group for liabilities".into()))?
            .0;
        self.store
            .create_ledger_in_group(self.books.company, "Salary Payable", group)
    }

    fn pays(&self, voucher_type: &str) -> bool {
        matches!(
            self.books.types.get(&key(voucher_type)),
            Some((Base::Payroll, _))
        )
    }

    fn employees(&mut self, heads: &HashMap<String, Head>) -> Result<()> {
        let (store, company, data) = (self.store, self.books.company, self.data);
        let existing = store.employees(company)?;
        let mut codes: HashSet<String> = existing.iter().map(|e| key(&e.details.code)).collect();
        let known: HashSet<String> = existing.iter().map(|e| key(&e.details.name)).collect();
        let new: Vec<&EmployeeRecord> = data
            .employees
            .iter()
            .filter(|e| !known.contains(&key(&e.name)))
            .collect();
        if new.is_empty() {
            self.count("Employees", data.employees.len(), 0, 0);
            return Ok(());
        }
        let owed = self.salaries_owed(heads);
        let Some(owed) = self.tried("Employees".into(), owed)? else {
            self.count("Employees", data.employees.len(), 0, new.len());
            return Ok(());
        };
        let paid = self.paid(heads);
        let (mut added, mut failed, mut next) = (0, 0, 1);
        let mut from_vouchers = Vec::new();
        for record in &new {
            let mut code = record.number.clone();
            while code.is_empty() || codes.contains(&key(&code)) {
                code = format!("E{next:03}");
                next += 1;
            }
            let draft = EmployeeDraft {
                code: code.clone(),
                name: record.name.clone(),
                department: record.group.clone(),
                title: record.designation.clone(),
                start_date: record.joined.clone(),
                end_date: record.left.clone(),
                payable_ledger_id: owed,
            };
            let made = attempt(self.books.conn, || {
                write_employee(self.books.conn, company, &draft)
            });
            let label = format!("Employee {}", record.name);
            let Some(id) = self.tried(label.clone(), made)? else {
                failed += 1;
                continue;
            };
            codes.insert(key(&code));
            added += 1;
            let details = EmployeeDetails {
                uan: record.uan.clone(),
                esi_number: record.esi.clone(),
                pan: record.pan.clone(),
                account_number: record.account.clone(),
                ifsc: record.ifsc.clone(),
            };
            match store.save_employee_details(company, id, &details) {
                Err(Error::Validation(reason)) => {
                    let reason =
                        format!("{reason}. Its PAN, UAN, ESI and bank details were left out");
                    self.except("Note", label.clone(), reason, "");
                }
                other => other?,
            }
            let history = paid.get(&key(&record.name));
            if self.salary(record, id, heads, history)? {
                from_vouchers.push(record.name.clone());
            }
            for (year, (salary, tax)) in history.map(|h| &h.years).into_iter().flatten() {
                let saved = store.save_earlier_salary(company, id, *year, *salary, *tax);
                self.tried(format!("Salary paid to {} so far", record.name), saved)?;
            }
        }
        if !from_vouchers.is_empty() {
            self.except(
                "Note",
                "Salaries to check".into(),
                format!(
                    "Tally works out some amounts by formula, so these salaries repeat the last payroll as fixed amounts: {}",
                    from_vouchers.join(", ")
                ),
                "",
            );
        }
        self.count("Employees", data.employees.len(), added, failed);
        Ok(())
    }

    /// Write the salary of an employee. True when it needed amounts of the
    /// last payroll.
    fn salary(
        &mut self,
        record: &EmployeeRecord,
        employee: i64,
        heads: &HashMap<String, Head>,
        history: Option<&Paid>,
    ) -> Result<bool> {
        let mut starts: BTreeMap<String, Vec<(String, i64)>> = BTreeMap::new();
        for (from, lines) in &record.salaries {
            starts.insert(from.clone(), lines.clone());
        }
        let latest = starts.keys().next_back().cloned();
        if let (None, Some(history)) = (&latest, history) {
            let first = format!("{}-01", history.last.get(..7).unwrap_or_default());
            let lines = history.amounts.keys().map(|head| (head.clone(), 0));
            starts.insert(first, lines.collect());
        }
        let mut repeated = false;
        let mut missing = Vec::new();
        for (from, lines) in &starts {
            let mut seen = HashSet::new();
            for (name, stated) in lines {
                let Some(head) = heads.get(&key(name)) else {
                    missing.push(name.clone());
                    continue;
                };
                if !seen.insert(head.id) {
                    continue;
                }
                let amount = if *stated > 0 && head.monthly {
                    *stated
                } else if let Some(amount) = history.and_then(|h| h.amounts.get(&key(name))) {
                    repeated = true;
                    *amount
                } else {
                    missing.push(name.clone());
                    continue;
                };
                self.conn().change(
                    "INSERT INTO salary_lines(company_id, employee_id, from_date, position, head_id, amount, base, rounding)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, '', 'nearest')",
                    params![self.books.company, employee, from, seen.len() as i64, head.id, amount],
                )?;
            }
        }
        if !missing.is_empty() {
            missing.sort();
            missing.dedup();
            self.except(
                "Not imported",
                format!("Salary of {}", record.name),
                format!("No amount was found for {}", missing.join(", ")),
                "",
            );
        }
        Ok(repeated)
    }

    /// What payroll vouchers paid each employee.
    fn paid(&self, heads: &HashMap<String, Head>) -> HashMap<String, Paid> {
        let mut found: HashMap<String, Paid> = HashMap::new();
        for voucher in &self.data.vouchers {
            if voucher.cancelled || voucher.optional || !self.pays(&voucher.voucher_type) {
                continue;
            }
            let mut lines: Vec<(&str, &str, i64)> = voucher
                .pays
                .iter()
                .map(|p| (p.employee.as_str(), p.head.as_str(), p.amount))
                .collect();
            if lines.is_empty() {
                for entry in &voucher.entries {
                    let shares = entry.costs.iter();
                    lines.extend(
                        shares.map(|(who, share)| (who.as_str(), entry.ledger.as_str(), *share)),
                    );
                }
            }
            for (who, name, amount) in lines {
                let Some(head) = heads.get(&key(name)) else {
                    continue;
                };
                let person = found.entry(key(who)).or_default();
                if voucher.date.get(..7) > person.last.get(..7) {
                    person.amounts.clear();
                }
                if voucher.date.get(..7) >= person.last.get(..7) {
                    person.last.clone_from(&voucher.date);
                    *person.amounts.entry(key(name)).or_default() += amount.abs();
                }
                let year = person.years.entry(april(&voucher.date)).or_default();
                if head.kind == PayHeadKind::Earning {
                    year.0 += amount;
                } else if head.tax {
                    year.1 -= amount;
                }
            }
        }
        found
    }

    pub(super) fn budgets(&mut self) -> Result<()> {
        let company = self.books.company;
        let known: HashSet<String> = self
            .store
            .budget_versions(company)?
            .iter()
            .map(|b| key(&b.name))
            .collect();
        let data = self.data;
        let (mut found, mut added, mut failed) = (0, 0, 0);
        for record in data.budgets.iter().filter(|b| !b.scenario) {
            if record.others > 0 {
                self.except(
                    "Not imported",
                    format!("Budget {}", record.name),
                    format!(
                        "{} amounts are for whole cost centres or stock. Budgets here are for ledgers and groups, of a cost centre if you like",
                        record.others
                    ),
                    "",
                );
            }
            // One budget here has one period and one cost centre.
            let mut parts: BTreeMap<(&str, &str, &str), Vec<&BudgetLine>> = BTreeMap::new();
            for line in &record.lines {
                parts
                    .entry((&line.from, &line.to, &line.centre))
                    .or_default()
                    .push(line);
            }
            let periods: HashSet<_> = parts.keys().map(|(from, to, _)| (from, to)).collect();
            for ((from, to, centre), lines) in &parts {
                found += 1;
                let mut name = record.name.clone();
                if periods.len() > 1 {
                    name = format!("{name} {from} to {to}");
                }
                if !centre.is_empty() {
                    name = format!("{name} - {centre}");
                }
                if known.contains(&key(&name)) {
                    continue;
                }
                let (mut targets, mut groups) = (BTreeMap::new(), BTreeMap::new());
                let mut left_out = Vec::new();
                for line in lines {
                    let account = if line.group {
                        self.books.groups.get(&key(&line.account)).copied()
                    } else {
                        let ledger = self.books.ledger(&line.account).ok().map(|l| l.id);
                        ledger.zip(self.books.category(&line.account))
                    };
                    match account {
                        Some((id, Category::Income | Category::Expense)) => {
                            let list = if line.group {
                                &mut groups
                            } else {
                                &mut targets
                            };
                            *list.entry(id).or_insert(0) += line.amount;
                        }
                        _ => left_out.push(line.account.clone()),
                    }
                }
                let label = format!("Budget {name}");
                if !left_out.is_empty() {
                    self.except(
                        "Not imported",
                        label.clone(),
                        format!(
                            "Budgets here cover income and expenses, not {}",
                            left_out.join(", ")
                        ),
                        "",
                    );
                }
                let centre_id = self.books.centres.get(&key(centre)).copied();
                let draft = BudgetDraft {
                    name,
                    start_date: (*from).to_owned(),
                    end_date: (*to).to_owned(),
                    centre_id,
                    include_children: centre_id.is_some(),
                    reason: "From Tally".into(),
                    targets: targets
                        .into_iter()
                        .map(|(ledger_id, amount)| BudgetTarget { ledger_id, amount })
                        .collect(),
                    groups: groups
                        .into_iter()
                        .map(|(group_id, amount)| GroupTarget { group_id, amount })
                        .collect(),
                };
                let saved = attempt(self.books.conn, || {
                    if !centre.is_empty() && centre_id.is_none() {
                        return Err(Error::Validation(format!(
                            "There is no cost centre {centre}"
                        )));
                    }
                    write_version(self.books.conn, company, &draft)
                });
                match self.tried(label, saved)? {
                    Some(_) => added += 1,
                    None => failed += 1,
                }
            }
        }
        self.count("Budgets", found, added, failed);
        Ok(())
    }

    pub(super) fn scenarios(&mut self) -> Result<()> {
        let company = self.books.company;
        let known: HashSet<String> = self
            .store
            .scenarios(company)?
            .iter()
            .map(|s| key(&s.name))
            .collect();
        let data = self.data;
        let (mut found, mut added, mut failed) = (0, 0, 0);
        for record in data.budgets.iter().filter(|b| b.scenario) {
            found += 1;
            if known.contains(&key(&record.name)) {
                continue;
            }
            let types: Vec<String> = record
                .include
                .iter()
                .filter(|name| !record.exclude.iter().any(|other| key(other) == key(name)))
                .cloned()
                .collect();
            let saved = if types.is_empty() {
                Err(Error::Validation(
                    "The scenario includes no voucher types".into(),
                ))
            } else {
                self.store.save_scenario(
                    company,
                    &Scenario {
                        name: record.name.clone(),
                        types,
                        ..Default::default()
                    },
                )
            };
            match self.tried(format!("Scenario {}", record.name), saved)? {
                Some(_) => added += 1,
                None => failed += 1,
            }
        }
        self.count("Scenarios", found, added, failed);
        Ok(())
    }
}

#[derive(Default)]
struct Paid {
    /// Date of the last payroll, whose amounts by pay head follow.
    last: String,
    amounts: HashMap<String, i64>,
    /// Earnings and income tax by financial year.
    years: BTreeMap<i32, (i64, i64)>,
}
