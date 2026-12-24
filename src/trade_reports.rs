//! What was bought and sold and what it earned, the vouchers of each month,
//! and what to order.
use crate::{
    actual_cost::ActualCostMethod,
    invoice_reads::InvoiceFilter,
    parse_date,
    reports::Period,
    tables::{
        Cell,
        ColumnKind::{Count, Date, Money, Percent, Quantity, Text},
        ReportTable, RowStyle,
    },
    Result, Store,
};
use chrono::{Datelike, Months, NaiveDate};
use rusqlite::params;
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TradeBy {
    Bill,
    Item,
    StockGroup,
    Category,
    Party,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegisterBy {
    Month,
    Day,
    Type,
}

/// Quantities in different units are not added up.
#[derive(Debug, Default)]
struct Goods {
    units: HashSet<String>,
    quantity: i128,
    value: i128,
}

impl Goods {
    fn add(&mut self, unit: &str, quantity: i128, value: i128) {
        if !self.units.contains(unit) {
            self.units.insert(unit.to_owned());
        }
        self.quantity += quantity;
        self.value += value;
    }
    fn unit(&self) -> Option<&str> {
        self.units
            .iter()
            .next()
            .filter(|_| self.units.len() == 1)
            .map(String::as_str)
    }
    fn cells(&self) -> [Cell; 3] {
        if self.quantity == 0 && self.value == 0 {
            return [Cell::Empty, Cell::Empty, Cell::Empty];
        }
        let known = self.unit().is_some();
        [
            known.then_some(self.quantity).into(),
            (known && self.quantity != 0)
                .then(|| rounded(self.value * 1000, self.quantity))
                .into(),
            self.value.into(),
        ]
    }
}

fn rounded(top: i128, bottom: i128) -> i128 {
    let (top, bottom) = (top * bottom.signum(), bottom.abs());
    (2 * top + bottom * top.signum()) / (2 * bottom)
}

fn share(part: i128, whole: i128) -> Option<i128> {
    (whole != 0).then(|| rounded(part * 100_000, whole))
}

/// The names that items and bills are put together under.
struct Names {
    by: TradeBy,
    items: HashMap<i64, String>,
    parties: HashMap<i64, (i64, String)>,
}

impl Names {
    fn load(store: &Store, company: i64, by: TradeBy) -> Result<Self> {
        let items = match by {
            TradeBy::StockGroup => {
                let groups: HashMap<i64, String> = store
                    .stock_groups(company)?
                    .into_iter()
                    .map(|group| (group.id, group.name))
                    .collect();
                store
                    .stock_items(company)?
                    .into_iter()
                    .filter_map(|item| Some((item.id, groups.get(&item.group_id)?.clone())))
                    .collect()
            }
            TradeBy::Category => store.item_categories(company)?,
            _ => HashMap::new(),
        };
        let parties = store
            .invoices_matching(company, &InvoiceFilter::default())?
            .into_iter()
            .map(|invoice| (invoice.id, (invoice.party_ledger_id, invoice.party)))
            .collect();
        Ok(Self { by, items, parties })
    }
    fn heading(&self) -> &'static str {
        match self.by {
            TradeBy::Bill => "Party",
            TradeBy::Item => "Item",
            TradeBy::StockGroup => "Stock group",
            TradeBy::Category => "Category",
            TradeBy::Party => "Party",
        }
    }
    fn party(&self, invoice: i64) -> &str {
        self.parties
            .get(&invoice)
            .map_or("", |(_, name)| name.as_str())
    }
    /// The name a line falls under, with the item or party it leads to.
    fn of(&self, invoice: i64, item: i64, item_name: &str) -> (String, Option<i64>) {
        match self.by {
            TradeBy::Item => (item_name.to_owned(), Some(item)),
            TradeBy::StockGroup => (self.items.get(&item).cloned().unwrap_or_default(), None),
            TradeBy::Category => (
                self.items
                    .get(&item)
                    .cloned()
                    .unwrap_or_else(|| "No category".into()),
                None,
            ),
            TradeBy::Bill | TradeBy::Party => (
                self.party(invoice).to_owned(),
                self.parties.get(&invoice).map(|(id, _)| *id),
            ),
        }
    }
}

struct Line {
    invoice: i64,
    item: i64,
    item_name: String,
    unit: String,
    quantity: i128,
    value: i128,
}

impl Store {
    /// Sales, their cost at weighted average, and the profit on them. Returns
    /// take away from the bill they belong to in the period they are made.
    pub fn profit_table(
        &self,
        company: i64,
        period: &Period,
        by: TradeBy,
        only: Option<&str>,
    ) -> Result<ReportTable> {
        let names = Names::load(self, company, by)?;
        let bill = by == TradeBy::Bill;
        let mut columns = vec![(names.heading(), Text)];
        if bill {
            columns.extend([("Date", Date), ("Number", Text)]);
        } else {
            columns.extend([("Unit", Text), ("Quantity", Quantity)]);
        }
        columns.extend([
            ("Sales", Money),
            ("Cost", Money),
            ("Profit", Money),
            ("Margin", Percent),
        ]);
        if bill {
            columns.push(("Voucher", Count));
        }
        let mut table = ReportTable::new(
            "Profit on sales",
            &self.company_name(company)?,
            &period.label(),
            &columns,
        );
        #[derive(Default)]
        struct Earned {
            goods: Goods,
            cost: i128,
            unknown: bool,
            key: Option<i64>,
        }
        let report = self.sales_at_actual_cost(
            company,
            Some(&period.from),
            Some(&period.to),
            ActualCostMethod::WeightedAverage,
        )?;
        let mut parts: BTreeMap<(String, String, String, i64), Earned> = BTreeMap::new();
        let mut unknown: BTreeMap<String, usize> = BTreeMap::new();
        for row in &report.rows {
            let sale = &row.sale;
            let (name, key) = names.of(sale.invoice_id, sale.item_id, &sale.item);
            if only.is_some_and(|only| !name.eq_ignore_ascii_case(only.trim())) {
                continue;
            }
            // Bills in the order they were made, everything else by name.
            let place = if bill {
                (
                    sale.date.to_string(),
                    sale.reference.clone(),
                    name,
                    sale.voucher_id,
                )
            } else {
                (name.to_lowercase(), name, String::new(), 0)
            };
            let part = parts.entry(place).or_default();
            part.goods.add(&sale.unit, sale.quantity, sale.net_sales);
            part.key = key;
            match row.cost {
                Some(cost) => part.cost += cost,
                None => {
                    part.unknown = true;
                    *unknown.entry(sale.item.clone()).or_default() += 1;
                }
            }
        }
        let mut total = (0_i128, 0_i128, false);
        for ((first, second, third, voucher), part) in parts {
            let known = !part.unknown;
            let profit = part.goods.value - part.cost;
            total.0 += part.goods.value;
            total.1 += part.cost;
            total.2 |= part.unknown;
            let mut cells: Vec<Cell> = if bill {
                vec![third.into(), first.into(), second.into()]
            } else {
                vec![
                    second.into(),
                    part.goods.unit().unwrap_or("").into(),
                    part.goods.unit().map(|_| part.goods.quantity).into(),
                ]
            };
            cells.extend([
                part.goods.value.into(),
                known.then_some(part.cost).into(),
                known.then_some(profit).into(),
                share(profit, part.goods.value).filter(|_| known).into(),
            ]);
            if bill {
                cells.push(voucher.into());
            }
            let key = if bill { Some(voucher) } else { part.key };
            table.push_styled(cells, RowStyle::Normal, 0, key);
        }
        let known = !total.2;
        let mut cells: Vec<Cell> = vec!["Total".into(), Cell::Empty, Cell::Empty];
        cells.extend([
            total.0.into(),
            known.then_some(total.1).into(),
            known.then_some(total.0 - total.1).into(),
            share(total.0 - total.1, total.0).filter(|_| known).into(),
        ]);
        if bill {
            cells.push(Cell::Empty);
        }
        table.push_styled(cells, RowStyle::Total, 0, None);
        table.notes.push(
            "Goods only, at weighted average cost on the day of each sale. Services, charges and taxes are left out.".into(),
        );
        if !unknown.is_empty() {
            table.notes.push(format!(
                "The cost is not known for {}. Their purchases or opening stock have no value, or came after the sale",
                unknown.into_keys().collect::<Vec<_>>().join(", ")
            ));
        }
        Ok(table)
    }

    /// Goods bought and sold in a period, with their average rates.
    pub fn trade_table(
        &self,
        company: i64,
        period: &Period,
        by: TradeBy,
        party: Option<i64>,
        item: Option<i64>,
    ) -> Result<ReportTable> {
        let names = Names::load(self, company, by)?;
        let mut table = ReportTable::new(
            "Purchases and sales of goods",
            &self.company_name(company)?,
            &period.label(),
            &[
                (names.heading(), Text),
                ("Unit", Text),
                ("Bought", Quantity),
                ("Average rate", Money),
                ("Purchases", Money),
                ("Sold", Quantity),
                ("Average price", Money),
                ("Sales", Money),
            ],
        );
        let (from, to) = (parse_date(&period.from)?, parse_date(&period.to)?);
        let sold = crate::stock_sales::stock_sales(&self.conn, company, Some(from), Some(to))?
            .into_iter()
            .map(|sale| Line {
                invoice: sale.invoice_id,
                item: sale.item_id,
                item_name: sale.item,
                unit: sale.unit,
                quantity: sale.quantity,
                value: sale.net_sales,
            });
        #[derive(Default)]
        struct Both {
            bought: Goods,
            sold: Goods,
            key: Option<i64>,
        }
        let mut parts: BTreeMap<(String, String), Both> = BTreeMap::new();
        let purchases = self.goods_bought(company, period)?;
        let lines = purchases
            .into_iter()
            .map(|line| (true, line))
            .chain(sold.map(|line| (false, line)));
        for (bought, line) in lines {
            let other_party = party.is_some_and(|party| {
                names.parties.get(&line.invoice).map(|(id, _)| *id) != Some(party)
            });
            if other_party || item.is_some_and(|item| item != line.item) {
                continue;
            }
            let (name, key) = names.of(line.invoice, line.item, &line.item_name);
            let part = parts.entry((name.to_lowercase(), name)).or_default();
            part.key = key;
            let goods = if bought {
                &mut part.bought
            } else {
                &mut part.sold
            };
            goods.add(&line.unit, line.quantity, line.value);
        }
        let mut total = (0_i128, 0_i128);
        for ((_, name), part) in parts {
            total.0 += part.bought.value;
            total.1 += part.sold.value;
            let units: HashSet<&String> = part.bought.units.union(&part.sold.units).collect();
            let unit = units.iter().next().filter(|_| units.len() == 1);
            let mut cells: Vec<Cell> = vec![name.into(), unit.map(|u| u.as_str()).into()];
            cells.extend(part.bought.cells());
            cells.extend(part.sold.cells());
            table.push_styled(cells, RowStyle::Normal, 0, part.key);
        }
        table.push_styled(
            vec![
                "Total".into(),
                Cell::Empty,
                Cell::Empty,
                Cell::Empty,
                total.0.into(),
                Cell::Empty,
                Cell::Empty,
                total.1.into(),
            ],
            RowStyle::Total,
            0,
            None,
        );
        table.notes.push(
            "Goods on invoices before tax, less returns. Quantities in different units are not added up.".into(),
        );
        Ok(table)
    }

    fn goods_bought(&self, company: i64, period: &Period) -> Result<Vec<Line>> {
        // A bill for goods that came earlier or come later has its quantity on
        // the allocations.
        let mut statement = self.conn.prepare_cached(
            "WITH lines AS (
                SELECT i.id AS invoice, l.item_id AS item, l.amount AS value,
                       l.quantity + COALESCE((SELECT SUM(a.billed_quantity) FROM invoice_line_allocations a
                                              WHERE a.line_id = l.id AND a.quantity = 0), 0) AS quantity,
                       v.date AS made, rv.date AS undone
                FROM invoices i JOIN invoice_lines l ON l.invoice_id = i.id
                JOIN vouchers v ON v.id = i.voucher_id
                LEFT JOIN invoice_reversals r ON r.invoice_id = i.id AND r.company_id = i.company_id
                LEFT JOIN vouchers rv ON rv.id = r.reversal_voucher_id
                WHERE i.company_id = ?1 AND i.kind = 'Purchase' AND l.item_id IS NOT NULL
                UNION ALL
                SELECT invoice_id, item_id, -net_amount, -quantity, date, reversed_on
                FROM invoice_stock_return_history WHERE company_id = ?1 AND kind = 'Purchase')
             SELECT e.invoice, e.item, s.name, s.unit, e.quantity, e.value FROM (
                SELECT invoice, item, quantity, value, made AS day FROM lines
                UNION ALL
                SELECT invoice, item, -quantity, -value, undone FROM lines WHERE undone IS NOT NULL) e
             JOIN stock_items s ON s.id = e.item
             WHERE e.day BETWEEN ?2 AND ?3",
        )?;
        let lines = statement
            .query_map(params![company, period.from, period.to], |r| {
                Ok(Line {
                    invoice: r.get(0)?,
                    item: r.get(1)?,
                    item_name: r.get(2)?,
                    unit: r.get(3)?,
                    quantity: r.get::<_, i64>(4)?.into(),
                    value: r.get::<_, i64>(5)?.into(),
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(lines)
    }

    /// How many vouchers there are and what they come to, for each month, day
    /// or voucher type.
    pub fn register_table(
        &self,
        company: i64,
        period: &Period,
        kind: Option<&str>,
        by: RegisterBy,
    ) -> Result<ReportTable> {
        let book = self.day_book_table(company, period, kind, "")?;
        let mut table = ReportTable::new(
            &kind.map_or_else(
                || "Voucher register".to_owned(),
                |kind| format!("{} register", kind.trim()),
            ),
            &book.company,
            &book.subtitle,
            &[
                match by {
                    RegisterBy::Month => ("Month", Text),
                    RegisterBy::Day => ("Date", Date),
                    RegisterBy::Type => ("Type", Text),
                },
                ("Vouchers", Count),
                ("Amount", Money),
            ],
        );
        let mut parts: BTreeMap<String, (i128, i128)> = BTreeMap::new();
        if by == RegisterBy::Month {
            for month in months(period)? {
                parts.insert(month, (0, 0));
            }
        }
        for row in book.rows.iter().filter(|row| row.key.is_some()) {
            let (Cell::Text(date), Cell::Text(kind), Cell::Number(amount)) =
                (&row.cells[0], &row.cells[1], &row.cells[4])
            else {
                continue;
            };
            let name = match by {
                RegisterBy::Month => date[..7].to_owned(),
                RegisterBy::Day => date.clone(),
                RegisterBy::Type => kind.clone(),
            };
            let part = parts.entry(name).or_default();
            part.0 += 1;
            part.1 += amount;
        }
        let mut total = (0, 0);
        for (name, (count, amount)) in parts {
            total = (total.0 + count, total.1 + amount);
            table.push(vec![name.into(), count.into(), amount.into()]);
        }
        table.push_styled(
            vec!["Total".into(), total.0.into(), total.1.into()],
            RowStyle::Total,
            0,
            None,
        );
        Ok(table)
    }

    /// The entries and closing balance of a ledger month by month.
    pub fn ledger_months_table(
        &self,
        company: i64,
        ledger: i64,
        period: &Period,
    ) -> Result<ReportTable> {
        let entries = self.ledger_table(company, ledger, period)?;
        let mut table = ReportTable::new(
            &entries.title,
            &entries.company,
            &entries.subtitle,
            &[
                ("Month", Text),
                ("Debit", Money),
                ("Credit", Money),
                ("Balance", Money),
            ],
        );
        let number = |cell: &Cell| match cell {
            Cell::Number(number) => *number,
            _ => 0,
        };
        let mut sums: BTreeMap<String, (i128, i128)> = months(period)?
            .into_iter()
            .map(|month| (month, (0, 0)))
            .collect();
        for row in &entries.rows {
            if let Cell::Text(date) = &row.cells[0] {
                let sum = sums.entry(date[..7].to_owned()).or_default();
                sum.0 += number(&row.cells[4]);
                sum.1 += number(&row.cells[5]);
            }
        }
        let mut balance = entries.rows.first().map_or(0, |row| number(&row.cells[6]));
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
        let some = |sum: i128| (sum != 0).then_some(sum);
        for (month, (debit, credit)) in sums {
            balance += debit - credit;
            total = (total.0 + debit, total.1 + credit);
            table.push(vec![
                month.into(),
                some(debit).into(),
                some(credit).into(),
                balance.into(),
            ]);
        }
        table.push_styled(
            vec![
                "Closing balance".into(),
                total.0.into(),
                total.1.into(),
                balance.into(),
            ],
            RowStyle::Total,
            0,
            None,
        );
        table.notes = entries.notes;
        Ok(table)
    }

    /// Items that fall below their reorder level once open orders are
    /// delivered and received.
    pub fn reorder_table(&self, company: i64) -> Result<ReportTable> {
        let mut table = ReportTable::new(
            "Items to order",
            &self.company_name(company)?,
            "As things stand now",
            &[
                ("Item", Text),
                ("Unit", Text),
                ("In stock", Quantity),
                ("To deliver", Quantity),
                ("On order", Quantity),
                ("Will be left", Quantity),
                ("Reorder level", Quantity),
                ("To order", Quantity),
            ],
        );
        for row in self.replenishment_suggestions(company)? {
            table.push_styled(
                vec![
                    row.stock.item.name.as_str().into(),
                    row.stock.item.unit.as_str().into(),
                    row.stock.on_hand.into(),
                    row.stock.open_sales.into(),
                    row.stock.open_purchases.into(),
                    row.stock.projected().into(),
                    row.rule.level.into(),
                    row.suggested_quantity.into(),
                ],
                RowStyle::Normal,
                0,
                Some(row.stock.item.id),
            );
        }
        if table.rows.is_empty() {
            table.notes.push(
                "Nothing is below its reorder level. Levels are set with item reorder".into(),
            );
        }
        Ok(table)
    }
}

/// Every month that a period touches, as 2026-04.
fn months(period: &Period) -> Result<Vec<String>> {
    let (from, to) = (parse_date(&period.from)?, parse_date(&period.to)?);
    let mut month = from.with_day(1);
    let mut all = Vec::new();
    while let Some(first) = month.filter(|first: &NaiveDate| *first <= to) {
        all.push(first.format("%Y-%m").to_string());
        month = first.checked_add_months(Months::new(1));
    }
    Ok(all)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shares_and_months() {
        assert_eq!(share(25, 100), Some(25_000));
        assert_eq!(share(-1, 3), Some(-33_333));
        assert_eq!(share(5, 0), None);
        assert_eq!(rounded(-7, -2), 4);
        let period = Period::new("2026-11-15", "2027-01-02").unwrap();
        assert_eq!(months(&period).unwrap(), ["2026-11", "2026-12", "2027-01"]);
    }
}
