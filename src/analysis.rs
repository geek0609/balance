//! Reports worked out from other reports: several companies together, funds
//! flow, interest on late bills and the age of stock.
use crate::{
    parse_date,
    reports::{Detail, Period},
    tables::{Cell, ColumnKind as Column, ReportTable, RowStyle},
    Error, Result, Store,
};
use chrono::Days;
use std::collections::{HashMap, HashSet};

/// Which statement to combine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Statement {
    TrialBalance,
    ProfitAndLoss,
    BalanceSheet,
}

/// What to take out of a combined statement.
#[derive(Debug, Clone, Default)]
pub struct Cancelling {
    /// Profit still in goods bought from each other, at the start and the end.
    pub opening_stock_profit: i64,
    pub closing_stock_profit: i64,
}

/// What is taken off the rows of one company, by ledger.
#[derive(Default)]
struct Cuts {
    rows: HashMap<i64, i128>,
    /// The part of it that changes the profit.
    profit: HashMap<i64, i128>,
}

const DIFFERENCE: &str = "Difference between the companies";

#[derive(Default)]
struct Node {
    name: String,
    style: RowStyle,
    values: Vec<i128>,
    children: Vec<Node>,
    ledger: bool,
}

impl Node {
    /// The child with this name, added after the one matched before it when it
    /// is new. Repeated names in one table stay apart.
    fn child(&mut self, name: &str, width: usize, used: &mut Vec<usize>, style: RowStyle) -> usize {
        let known = self
            .children
            .iter()
            .enumerate()
            .find(|(index, node)| node.name.eq_ignore_ascii_case(name) && !used.contains(index))
            .map(|(index, _)| index);
        let index = known.unwrap_or_else(|| {
            let at = used.last().map_or(0, |last| last + 1);
            self.children.insert(
                at,
                Node {
                    name: name.to_owned(),
                    style,
                    values: vec![0; width],
                    children: Vec::new(),
                    ledger: false,
                },
            );
            for place in used.iter_mut().filter(|place| **place >= at) {
                *place += 1;
            }
            at
        });
        used.push(index);
        index
    }

    /// The main row with this name, with its amount in the last column.
    fn last(&mut self, name: &str) -> Option<&mut i128> {
        self.children
            .iter_mut()
            .find(|node| node.name == name)
            .and_then(|node| node.values.last_mut())
    }

    /// Put what does not cancel out on a row of its own before another row.
    fn difference(&mut self, before: usize, amount: i128) {
        if amount != 0 {
            let mut values = vec![0; self.children[before].values.len()];
            *values.last_mut().expect("there is a column") = amount;
            self.children.insert(
                before,
                Node {
                    name: DIFFERENCE.into(),
                    style: RowStyle::Group,
                    values,
                    ..Node::default()
                },
            );
        }
    }

    /// Leave out the detail that was only needed to work out the groups.
    fn prune(&mut self, depth: u8, limit: u8) {
        self.children.retain(|node| {
            !(depth > 0 && node.ledger || node.style == RowStyle::Group && depth > limit)
        });
        for node in &mut self.children {
            node.prune(depth + 1, limit);
        }
    }

    fn write(&self, table: &mut ReportTable, depth: u8) {
        for node in &self.children {
            let mut cells: Vec<Cell> = vec![node.name.as_str().into()];
            cells.extend(node.values.iter().map(|value| Cell::Number(*value)));
            cells.push(Cell::Number(node.values.iter().sum()));
            table.push_styled(cells, node.style, depth, None);
            node.write(table, depth + 1);
        }
    }
}

/// Lay statements with the same shape side by side. The last column of each is
/// used, and rows are matched by their place and name. With cuts, one more
/// column holds what is taken off.
fn side_by_side(tables: &[ReportTable], cuts: Option<&[Cuts]>) -> Node {
    let width = tables.len() + usize::from(cuts.is_some());
    let mut root = Node::default();
    for (index, table) in tables.iter().enumerate() {
        // The way down to the last row, and the children seen at each level.
        let mut path: Vec<usize> = Vec::new();
        let mut used: Vec<Vec<usize>> = vec![Vec::new()];
        let mut profit = 0;
        for row in &table.rows {
            let depth = usize::from(row.indent).min(path.len());
            path.truncate(depth);
            used.truncate(depth + 1);
            let mut parent = &mut root;
            for step in &path {
                parent = &mut parent.children[*step];
            }
            let name = match row.cells.first() {
                Some(Cell::Text(name)) => name.as_str(),
                _ => "",
            };
            let at = parent.child(name, width, &mut used[depth], row.style);
            if let Some(Cell::Number(value)) = row.cells.last() {
                parent.children[at].values[index] += value;
            }
            path.push(at);
            used.push(Vec::new());
            let Some(cuts) = cuts.map(|cuts| &cuts[index]) else {
                continue;
            };
            // A ledger is taken off its groups too, and profits carry the sum
            // of what came before them.
            let cut = match row.key {
                Some(ledger) => {
                    profit += cuts.profit.get(&ledger).unwrap_or(&0);
                    cuts.rows.get(&ledger).copied().unwrap_or(0)
                }
                None if row.style == RowStyle::Total => profit,
                None => 0,
            };
            let mut node = &mut root;
            for step in &path {
                node = &mut node.children[*step];
                node.values[width - 1] += cut;
            }
            node.ledger = row.key.is_some();
        }
    }
    root
}

fn side(amount: i128) -> String {
    let shown = crate::format_amount(i64::try_from(amount.abs()).unwrap_or(i64::MAX));
    match amount {
        0 => "nothing".into(),
        1.. => format!("{shown} Dr"),
        _ => format!("{shown} Cr"),
    }
}

/// Bring the totals in line with what was taken off the rows, and show what
/// one company has and the other does not.
fn settle(root: &mut Node, statement: Statement, cancelling: &Cancelling) -> Result<()> {
    let opening = i128::from(cancelling.opening_stock_profit);
    let closing = i128::from(cancelling.closing_stock_profit);
    let changes: &[(&str, i128)] = match statement {
        Statement::TrialBalance if opening != 0 || closing != 0 => {
            return Err(Error::Validation(
                "Take the profit in stock out of the balance sheet or the profit and loss account"
                    .into(),
            ))
        }
        Statement::TrialBalance => &[],
        Statement::ProfitAndLoss => &[
            ("Opening stock", -opening),
            ("Closing stock", -closing),
            ("Gross profit", opening - closing),
            ("Net profit", opening - closing),
        ],
        Statement::BalanceSheet => &[
            ("Closing stock", -closing),
            ("Profit and loss account", -closing),
        ],
    };
    let place = |root: &Node, name: &str| root.children.iter().position(|node| node.name == name);
    let cut = |node: &Node| node.values.last().copied().unwrap_or(0);
    // Before the profit in stock, as only the dealings can disagree.
    if let Some(at) = place(root, "Net profit").filter(|_| statement == Statement::ProfitAndLoss) {
        let left = cut(&root.children[at]);
        root.difference(at, -left);
        if let Some(net) = root.last("Net profit") {
            *net = 0;
        }
    }
    for (name, change) in changes.iter().filter(|(_, change)| *change != 0) {
        *root.last(name).ok_or_else(|| {
            Error::Validation(format!(
                "There is no {} to take profit out of",
                name.to_lowercase()
            ))
        })? += change;
    }
    match statement {
        Statement::ProfitAndLoss => {}
        Statement::TrialBalance => {
            if let Some(at) = place(root, "Total") {
                let left: i128 = root.children[..at].iter().map(cut).sum();
                root.difference(at, -left);
            }
        }
        Statement::BalanceSheet => {
            if let Some(profit) = root
                .children
                .iter_mut()
                .find(|node| node.name == "Profit and loss account")
            {
                for (name, change) in [
                    ("Earlier years", -opening),
                    ("Current year", opening - closing),
                ] {
                    if let Some(value) = profit.last(name) {
                        *value += change;
                    }
                }
            }
            let (Some(top), Some(middle)) = (place(root, "Liabilities"), place(root, "Assets"))
            else {
                return Ok(());
            };
            let owed: i128 = root.children[top + 1..middle].iter().map(cut).sum();
            let owned: i128 = root.children[middle + 1..].iter().map(cut).sum();
            root.difference(middle, owned - owed);
            for name in ["Liabilities", "Assets"] {
                if let Some(total) = root.last(name) {
                    *total = owned;
                }
            }
        }
    }
    Ok(())
}

impl Store {
    /// One statement for several companies, with a column for each and their
    /// total.
    pub fn combined_table(
        &self,
        companies: &[i64],
        statement: Statement,
        period: &Period,
        detail: Detail,
        cancelling: Option<&Cancelling>,
    ) -> Result<ReportTable> {
        self.combined_with_layout(companies, statement, period, detail, cancelling, false)
    }

    /// The same, under the heads of Schedule III when asked.
    pub fn combined_with_layout(
        &self,
        companies: &[i64],
        statement: Statement,
        period: &Period,
        detail: Detail,
        cancelling: Option<&Cancelling>,
        schedule: bool,
    ) -> Result<ReportTable> {
        if schedule && (cancelling.is_some() || statement == Statement::TrialBalance) {
            return Err(Error::Validation(
                "--layout schedule-iii is for the balance sheet and the profit and loss, without --cancel".into(),
            ));
        }
        if companies.len() < 2 {
            return Err(Error::Validation("Choose at least two companies".into()));
        }
        let mut tables = Vec::new();
        let mut names = Vec::new();
        let asked = detail;
        // What cancels out is known for each ledger.
        let detail = cancelling.map_or(asked, |_| Detail::Ledgers);
        for (index, company) in companies.iter().enumerate() {
            if companies[..index].contains(company) {
                return Err(Error::Validation("Give each company once".into()));
            }
            tables.push(match statement {
                Statement::TrialBalance => {
                    self.trial_balance_table(*company, period, detail, None)?
                }
                Statement::ProfitAndLoss if schedule => self.schedule_three_profit_table(
                    *company,
                    std::slice::from_ref(period),
                    detail,
                )?,
                Statement::BalanceSheet if schedule => {
                    self.schedule_three_table(*company, std::slice::from_ref(&period.to), detail)?
                }
                Statement::ProfitAndLoss => {
                    self.profit_and_loss_table(*company, std::slice::from_ref(period), detail)?
                }
                Statement::BalanceSheet => {
                    self.balance_sheet_table(*company, std::slice::from_ref(&period.to), detail)?
                }
            });
            names.push(self.company_name(*company)?);
        }
        let mut columns = vec![("Particulars", Column::Text)];
        columns.extend(names.iter().map(|name| (name.as_str(), Column::Money)));
        if cancelling.is_some() {
            columns.push(("Cancelled out", Column::Money));
        }
        columns.push(("Total", Column::Money));
        let subtitle = if statement == Statement::BalanceSheet {
            format!("As at {}", period.to)
        } else {
            period.label()
        };
        let title = format!("Combined {}", tables[0].title.to_lowercase());
        let mut table = ReportTable::new(&title, &names.join(", "), &subtitle, &columns);
        table.indian_digits = tables.iter().any(|t| t.indian_digits);
        let mut notes = Vec::new();
        match cancelling {
            None => side_by_side(&tables, None).write(&mut table, 0),
            Some(cancelling) => {
                let mut cuts = Vec::new();
                for (company, one) in companies.iter().zip(&tables) {
                    cuts.push(self.cuts(*company, companies, statement, period, one)?);
                }
                let mut root = side_by_side(&tables, Some(&cuts));
                settle(&mut root, statement, cancelling)?;
                match asked {
                    Detail::Ledgers => {}
                    Detail::Tree => root.prune(0, u8::MAX),
                    Detail::Groups => {
                        root.prune(0, u8::from(statement == Statement::TrialBalance));
                    }
                }
                root.write(&mut table, 0);
                notes = self.disagreements(companies, &names, &period.to)?;
            }
        }
        for (name, one) in names.iter().zip(&tables) {
            for note in &one.notes {
                let note = format!("{name}: {note}");
                if !table.notes.contains(&note) {
                    table.notes.push(note);
                }
            }
        }
        table.notes.append(&mut notes);
        table.notes.push(
            match cancelling {
                None => "Amounts between these companies are not cancelled out.",
                Some(_) => "Balances of the ledgers linked to these companies are cancelled out, with the income and expenses on their vouchers. Profit in goods still in stock is only taken out when it is given.",
            }
            .into(),
        );
        table
            .notes
            .push("All companies must keep their books in the same currency.".into());
        Ok(table)
    }

    /// What one company's statement holds for the others.
    fn cuts(
        &self,
        company: i64,
        companies: &[i64],
        statement: Statement,
        period: &Period,
        table: &ReportTable,
    ) -> Result<Cuts> {
        let linked: HashSet<i64> = self
            .company_ledgers(company)?
            .into_iter()
            .filter(|link| companies.contains(&link.other_id))
            .map(|link| link.ledger_id)
            .collect();
        let mut cuts = Cuts::default();
        if statement != Statement::ProfitAndLoss {
            for row in &table.rows {
                if let (Some(key), Some(Cell::Number(value))) = (row.key, row.cells.last()) {
                    if linked.contains(&key) {
                        cuts.rows.insert(key, -value);
                    }
                }
            }
        }
        if statement == Statement::BalanceSheet {
            return Ok(cuts);
        }
        // A trial balance shows income and expenses since the year began.
        let from = match statement {
            Statement::TrialBalance => self.financial_year(company, &period.from)?.from,
            _ => period.from.clone(),
        };
        let dealings = self.dealings(company, &linked, &from, &period.to)?;
        if statement == Statement::TrialBalance {
            cuts.rows
                .extend(dealings.into_iter().map(|(id, amount)| (id, -amount)));
            return Ok(cuts);
        }
        let income: HashSet<i64> = self
            .ledgers(company)?
            .into_iter()
            .filter(|ledger| ledger.category == crate::Category::Income)
            .map(|ledger| ledger.id)
            .collect();
        for (id, amount) in dealings {
            let shown = if income.contains(&id) {
                amount
            } else {
                -amount
            };
            cuts.rows.insert(id, shown);
            cuts.profit.insert(id, amount);
        }
        Ok(cuts)
    }

    /// Pairs of companies whose books say different things about each other.
    fn disagreements(
        &self,
        companies: &[i64],
        names: &[String],
        date: &str,
    ) -> Result<Vec<String>> {
        let mut notes = Vec::new();
        let mut linked = false;
        for (first, company) in companies.iter().enumerate() {
            linked |= self
                .company_ledgers(*company)?
                .iter()
                .any(|link| companies.contains(&link.other_id));
            for (second, other) in companies.iter().enumerate().skip(first + 1) {
                let one = self.balance_with(*company, *other, date)?;
                let two = self.balance_with(*other, *company, date)?;
                if one + two != 0 {
                    notes.push(format!(
                        "On {date} {} has {} for {}, and {} has {} for {}",
                        names[first],
                        side(one),
                        names[second],
                        names[second],
                        side(two),
                        names[first],
                    ));
                }
            }
        }
        if linked {
            Ok(notes)
        } else {
            Err(Error::Validation(
                "Say which ledgers stand for the other companies first, with company link".into(),
            ))
        }
    }

    /// Where money came from in a period and what it was used for, from the
    /// change in each main group of the balance sheet.
    pub fn funds_flow_table(&self, company: i64, period: &Period) -> Result<ReportTable> {
        let before = (parse_date(&period.from)? - Days::new(1)).to_string();
        let sheet =
            self.balance_sheet_table(company, &[period.to.clone(), before], Detail::Groups)?;
        let mut table = ReportTable::new(
            "Funds flow",
            &self.company_name(company)?,
            &period.label(),
            &[
                ("Particulars", Column::Text),
                ("Opening", Column::Money),
                ("Closing", Column::Money),
                ("Source", Column::Money),
                ("Use", Column::Money),
            ],
        );
        table.indian_digits = sheet.indian_digits;
        table.notes = sheet.notes;
        // Balances the books were opened with inside the period were there before it.
        let mut brought = std::collections::HashMap::<String, i128>::new();
        let mut statement = self.conn.prepare(
            "WITH RECURSIVE up(ledger, id, parent_id, name) AS (
                SELECT l.id, g.id, g.parent_id, g.name FROM ledgers l JOIN account_groups g ON g.id = l.group_id WHERE l.company_id = ?1
                UNION ALL SELECT up.ledger, g.id, g.parent_id, g.name FROM account_groups g JOIN up ON g.id = up.parent_id)
             SELECT up.name, p.amount, v.id FROM postings p JOIN vouchers v ON v.id = p.voucher_id JOIN up ON up.ledger = p.ledger_id
             WHERE v.company_id = ?1 AND v.date BETWEEN ?2 AND ?3 ",
        )?;
        let openings = self.all_openings(company)?;
        let mut rows = statement.query(rusqlite::params![company, period.from, period.to])?;
        while let Some(row) = rows.next()? {
            if openings.contains(&row.get(2)?) {
                *brought.entry(row.get(0)?).or_default() += i128::from(row.get::<_, i64>(1)?);
            }
        }
        let before = (parse_date(&period.from)? - Days::new(1)).to_string();
        let entered = self.opening_stock_entered(company, &period.to)?
            - self.opening_stock_entered(company, &before)?;
        *brought.entry("Closing stock".into()).or_default() += entered;
        let mut liabilities = true;
        let mut totals = (0_i128, 0_i128);
        for row in &sheet.rows {
            let (Some(Cell::Text(name)), Some(Cell::Number(closing)), Some(Cell::Number(opening))) =
                (row.cells.first(), row.cells.get(1), row.cells.get(2))
            else {
                continue;
            };
            if row.style == RowStyle::Total {
                liabilities = name == "Liabilities";
                continue;
            }
            let brought = brought.get(name).copied().unwrap_or(0);
            let opening = &(opening + if liabilities { -brought } else { brought });
            let change = closing - opening;
            // The details below a main group are already part of it.
            if row.indent > 0 || change == 0 {
                continue;
            }
            // More owed brings money in, and more owned uses it.
            let source = if liabilities { change } else { -change };
            totals.0 += source.max(0);
            totals.1 += (-source).max(0);
            table.push(vec![
                name.as_str().into(),
                (*opening).into(),
                (*closing).into(),
                (source > 0).then_some(source).into(),
                (source < 0).then_some(-source).into(),
            ]);
        }
        table.push_styled(
            vec![
                "Total".into(),
                Cell::Empty,
                Cell::Empty,
                totals.0.into(),
                totals.1.into(),
            ],
            RowStyle::Total,
            0,
            None,
        );
        Ok(table)
    }

    /// Simple interest on bills past their due date. The rate is in
    /// thousandths of a percent a year; without one, each ledger's own is used.
    pub fn interest_table(
        &self,
        company: i64,
        as_of: &str,
        rate: Option<i64>,
        party: Option<i64>,
    ) -> Result<ReportTable> {
        let day = parse_date(as_of)?;
        let mut table = ReportTable::new(
            "Interest on overdue bills",
            &self.company_name(company)?,
            &format!("Up to {day}"),
            &[
                ("Party", Column::Text),
                ("Bill", Column::Text),
                ("Since", Column::Date),
                ("Days", Column::Count),
                ("Outstanding", Column::Money),
                ("Rate", Column::Percent),
                ("To receive", Column::Money),
                ("To pay", Column::Money),
            ],
        );
        table.indian_digits = true;
        let mut totals = (0_i128, 0_i128);
        let (lines, without) = self.bill_interest(company, as_of, rate, party)?;
        for line in lines {
            let receive = line.interest >= 0;
            if receive {
                totals.0 += line.interest;
            } else {
                totals.1 -= line.interest;
            }
            table.push_styled(
                vec![
                    line.party.into(),
                    line.reference.into(),
                    line.since.into(),
                    line.days.into(),
                    line.open.into(),
                    line.rate.into(),
                    receive.then_some(line.interest).into(),
                    (!receive).then_some(-line.interest).into(),
                ],
                RowStyle::Normal,
                0,
                Some(line.party_id),
            );
        }
        let mut total: Vec<Cell> = vec!["Total".into()];
        total.extend((0..5).map(|_| Cell::Empty));
        total.extend([totals.0.into(), totals.1.into()]);
        table.push_styled(total, RowStyle::Total, 0, None);
        table.notes.push(
            "Simple interest on the amount still open, for a year of 365 days, from the due date or the last time it was charged. interest charge posts it."
                .into(),
        );
        if without {
            table
                .notes
                .push("Overdue bills of parties without a rate are left out".into());
        }
        Ok(table)
    }

    /// Stock on hand by how long ago it came in, taking the newest receipts as
    /// what is left. The limits are days in rising order.
    pub fn stock_ageing_table(
        &self,
        company: i64,
        as_of: &str,
        limits: &[i64],
    ) -> Result<ReportTable> {
        if limits.is_empty() || limits[0] <= 0 || limits.windows(2).any(|w| w[0] >= w[1]) {
            return Err(Error::Validation(
                "Give the days in rising order, such as 30,60,90".into(),
            ));
        }
        let day = parse_date(as_of)?;
        let mut names = Vec::new();
        let mut start = 0;
        for limit in limits {
            names.push(format!("{start} to {limit} days"));
            start = limit + 1;
        }
        names.push(format!("Over {} days", start - 1));
        let mut columns = vec![
            ("Item", Column::Text),
            ("Unit", Column::Text),
            ("Quantity", Column::Quantity),
            ("Value", Column::Money),
            ("Last issue", Column::Date),
        ];
        columns.extend(names.iter().map(|name| (name.as_str(), Column::Quantity)));
        let mut table = ReportTable::new(
            "Stock ageing",
            &self.company_name(company)?,
            &format!("As at {day}"),
            &columns,
        );
        let worth = self.stock_worth(company, &day.to_string())?;
        for item in self.stock_items(company)? {
            let register = self.stock_register(company, item.id, None, Some(&day.to_string()))?;
            let mut left = register.closing_quantity;
            if left <= 0 {
                continue;
            }
            // A transfer between godowns goes out and in on one day, so only
            // the net of each day counts.
            let mut daily: Vec<(String, i128)> = Vec::new();
            for movement in register.movements {
                let quantity = i128::from(movement.quantity);
                match daily.last_mut() {
                    Some((date, sum)) if *date == movement.date => *sum += quantity,
                    _ => daily.push((movement.date, quantity)),
                }
            }
            let issued = daily.iter().rev().find(|(_, sum)| *sum < 0);
            let issued = issued.map(|(date, _)| date.clone());
            let mut ages = vec![0_i128; limits.len() + 1];
            for (date, sum) in daily.iter().rev() {
                if left == 0 {
                    break;
                }
                let part = (*sum).clamp(0, left);
                let days = (day - parse_date(date)?).num_days();
                let slot = limits
                    .iter()
                    .position(|limit| days <= *limit)
                    .unwrap_or(limits.len());
                ages[slot] += part;
                left -= part;
            }
            // Whatever has no receipt is as old as can be.
            ages[limits.len()] += left;
            let mut cells: Vec<Cell> = vec![
                item.name.into(),
                item.unit.into(),
                register.closing_quantity.into(),
                worth.get(&item.id).and_then(|w| w.value).into(),
                issued.into(),
            ];
            cells.extend(ages.into_iter().map(Cell::Number));
            table.push_styled(cells, RowStyle::Normal, 0, Some(item.id));
        }
        Ok(table)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Category, Posting};

    fn books(store: &mut Store, name: &str, expense: &str, amount: i64) -> i64 {
        let company = store.create_company(name).unwrap();
        let bank = store
            .create_ledger(company, "Current", Category::Asset)
            .unwrap();
        let owner = store
            .create_ledger(company, "Owner", Category::Equity)
            .unwrap();
        let spent = store
            .create_ledger(company, expense, Category::Expense)
            .unwrap();
        for (debit, credit, amount, date) in [
            (bank, owner, amount * 10, "2026-04-05"),
            (spent, bank, amount, "2026-05-05"),
        ] {
            store
                .post_voucher(
                    company,
                    date,
                    "",
                    &[
                        Posting {
                            ledger_id: debit,
                            amount,
                        },
                        Posting {
                            ledger_id: credit,
                            amount: -amount,
                        },
                    ],
                )
                .unwrap();
        }
        company
    }

    #[test]
    fn statements_of_several_companies_add_up() {
        let mut store = Store::memory().unwrap();
        let north = books(&mut store, "North", "Fuel", 100);
        let south = books(&mut store, "South", "Alpha", 7);
        let period = Period::new("2026-04-01", "2026-06-30").unwrap();
        let get = |table: &ReportTable, name: &str| -> Vec<i128> {
            let row = table
                .rows
                .iter()
                .find(|row| row.cells[0] == name.into())
                .unwrap_or_else(|| panic!("{name}"));
            row.cells[1..]
                .iter()
                .map(|cell| match cell {
                    Cell::Number(value) => *value,
                    _ => 0,
                })
                .collect()
        };
        let both = [north, south];
        for statement in [Statement::BalanceSheet, Statement::TrialBalance] {
            let table = store
                .combined_table(&both, statement, &period, Detail::Ledgers, None)
                .unwrap();
            assert_eq!(get(&table, "Current"), [900, 63, 963]);
            assert_eq!(
                table
                    .rows
                    .iter()
                    .filter(|r| r.cells[0] == "Current".into())
                    .count(),
                1
            );
        }
        let profit = store
            .combined_table(
                &both,
                Statement::ProfitAndLoss,
                &period,
                Detail::Ledgers,
                None,
            )
            .unwrap();
        assert_eq!(get(&profit, "Fuel"), [100, 0, 100]);
        assert_eq!(get(&profit, "Alpha"), [0, 7, 7]);
        assert!(store
            .combined_table(
                &[north, north],
                Statement::BalanceSheet,
                &period,
                Detail::Ledgers,
                None
            )
            .is_err());

        let flow = store
            .funds_flow_table(north, &Period::new("2026-05-01", "2026-05-31").unwrap())
            .unwrap();
        let total = get(&flow, "Total");
        assert_eq!((total[2], total[3]), (100, 100));
    }
}
