//! Fixed assets: a register, depreciation for the books and by income-tax block, and sales.
use crate::sharing::Cached as _;
use crate::{
    insert_voucher_draft, parse_date,
    reports::{financial_year, Period},
    required,
    tables::{ColumnKind as Column, ReportTable, RowStyle},
    Error, Posting, Result, Store, VoucherDraft, VoucherKind,
};
use chrono::{Days, NaiveDate};
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::BTreeMap;

pub(crate) const TABLES: &[&str] = &[
    "tax_blocks",
    "fixed_assets",
    "asset_depreciation",
    "asset_sales",
];

pub(crate) fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS tax_blocks(
            id INTEGER PRIMARY KEY,
            company_id INTEGER NOT NULL REFERENCES companies(id),
            name TEXT NOT NULL,
            name_key TEXT NOT NULL,
            rate INTEGER NOT NULL CHECK(rate BETWEEN 0 AND 100000),
            opening INTEGER NOT NULL CHECK(opening >= 0),
            opening_date TEXT NOT NULL,
            UNIQUE(company_id, name_key)
        );
        CREATE TABLE IF NOT EXISTS fixed_assets(
            id INTEGER PRIMARY KEY,
            company_id INTEGER NOT NULL REFERENCES companies(id),
            name TEXT NOT NULL,
            name_key TEXT NOT NULL,
            ledger_id INTEGER NOT NULL REFERENCES ledgers(id),
            expense_id INTEGER NOT NULL REFERENCES ledgers(id),
            accumulated_id INTEGER REFERENCES ledgers(id),
            block_id INTEGER REFERENCES tax_blocks(id),
            in_use_from TEXT NOT NULL,
            cost INTEGER NOT NULL CHECK(cost > 0),
            residual INTEGER NOT NULL CHECK(residual >= 0),
            method TEXT NOT NULL CHECK(method IN ('SLM', 'WDV')),
            rate INTEGER NOT NULL CHECK(rate BETWEEN 0 AND 100000),
            depreciated INTEGER NOT NULL CHECK(depreciated >= 0),
            depreciated_to TEXT NOT NULL,
            place TEXT NOT NULL,
            UNIQUE(company_id, name_key)
        );
        CREATE TABLE IF NOT EXISTS asset_depreciation(
            id INTEGER PRIMARY KEY,
            company_id INTEGER NOT NULL REFERENCES companies(id),
            asset_id INTEGER NOT NULL REFERENCES fixed_assets(id),
            voucher_id INTEGER NOT NULL REFERENCES vouchers(id),
            from_date TEXT NOT NULL,
            to_date TEXT NOT NULL,
            amount INTEGER NOT NULL CHECK(amount > 0)
        );
        CREATE INDEX IF NOT EXISTS asset_depreciation_asset ON asset_depreciation(asset_id, to_date);
        CREATE INDEX IF NOT EXISTS asset_depreciation_voucher ON asset_depreciation(voucher_id);
        CREATE TABLE IF NOT EXISTS asset_sales(
            id INTEGER PRIMARY KEY,
            company_id INTEGER NOT NULL REFERENCES companies(id),
            asset_id INTEGER NOT NULL REFERENCES fixed_assets(id),
            voucher_id INTEGER NOT NULL REFERENCES vouchers(id),
            date TEXT NOT NULL,
            price INTEGER NOT NULL CHECK(price >= 0)
        );
        CREATE INDEX IF NOT EXISTS asset_sales_asset ON asset_sales(asset_id);
        CREATE INDEX IF NOT EXISTS asset_sales_voucher ON asset_sales(voucher_id);",
    )?;
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    /// The same amount every year.
    StraightLine,
    /// A share of what the asset is still worth.
    WrittenDown,
}

#[derive(Debug, Clone)]
pub struct AssetDraft {
    pub name: String,
    pub ledger: i64,
    pub expense: i64,
    /// Without it, depreciation comes off the asset's own ledger.
    pub accumulated: Option<i64>,
    pub block: Option<i64>,
    pub in_use_from: String,
    pub cost: i64,
    pub residual: i64,
    pub method: Method,
    pub rate: i64,
    /// Written off before it came into this register, and the last day that covers.
    pub depreciated: i64,
    pub depreciated_to: Option<String>,
    pub place: String,
}

#[derive(Debug, Clone)]
struct Charge {
    from: NaiveDate,
    to: NaiveDate,
    amount: i64,
}

#[derive(Debug, Clone)]
pub struct Asset {
    pub id: i64,
    pub name: String,
    pub ledger: i64,
    pub ledger_name: String,
    pub expense: i64,
    pub accumulated: Option<i64>,
    pub block: Option<i64>,
    pub in_use_from: NaiveDate,
    pub cost: i64,
    pub residual: i64,
    pub method: Method,
    pub rate: i64,
    pub depreciated: i64,
    pub depreciated_to: NaiveDate,
    pub place: String,
    pub sold: Option<(NaiveDate, i64)>,
    charges: Vec<Charge>,
}

#[derive(Debug, Clone)]
pub struct TaxBlock {
    pub id: i64,
    pub name: String,
    pub rate: i64,
    pub opening: i64,
    pub opening_date: NaiveDate,
}

/// Straight-line rate for a life in years, or the written-down one that reaches the residual value.
pub fn rate_for_life(method: Method, years: i64, cost: i64, residual: i64) -> Result<i64> {
    if !(1..=100).contains(&years) {
        return Err(Error::Validation("A life is 1 to 100 years".into()));
    }
    match method {
        Method::StraightLine => Ok((200_000 / years + 1) / 2),
        Method::WrittenDown if residual > 0 && residual < cost => {
            let left = (residual as f64 / cost as f64).powf(1.0 / years as f64);
            Ok(((1.0 - left) * 100_000.0).round() as i64)
        }
        Method::WrittenDown => Err(Error::Validation(
            "A written-down rate from a life needs a residual value, such as 5% of the cost".into(),
        )),
    }
}

fn day_before(day: NaiveDate) -> NaiveDate {
    day - Days::new(1)
}

impl Asset {
    fn written_off(&self, on: NaiveDate) -> i64 {
        let before = if self.depreciated_to <= on {
            self.depreciated
        } else {
            0
        };
        before
            + self
                .charges
                .iter()
                .filter(|c| c.to <= on)
                .map(|c| c.amount)
                .sum::<i64>()
    }

    pub fn worth(&self, on: NaiveDate) -> i64 {
        self.cost - self.written_off(on)
    }

    pub fn charged_to(&self) -> NaiveDate {
        self.charges
            .iter()
            .map(|c| c.to)
            .max()
            .unwrap_or(self.depreciated_to)
            .max(self.depreciated_to)
    }

    /// What is still to be written off through a date, by financial year. Each year is worked out
    /// from its start, so monthly entries add up to the yearly one.
    fn due(&self, through: NaiveDate, starts: &str) -> Result<Vec<Charge>> {
        let mut charges = Vec::new();
        let mut from = self.charged_to() + Days::new(1);
        let mut total = self.written_off(self.charged_to());
        while from <= through {
            let year = financial_year(&from.to_string(), starts)?;
            let (year_from, year_to) = (parse_date(&year.from)?, parse_date(&year.to)?);
            let first = year_from.max(self.depreciated_to + Days::new(1));
            let to = through.min(year_to);
            let in_year: i64 = self
                .charges
                .iter()
                .filter(|c| c.to >= first && c.to < from)
                .map(|c| c.amount)
                .sum();
            let base = match self.method {
                Method::StraightLine => self.cost - self.residual,
                Method::WrittenDown => self.cost - (total - in_year),
            };
            let days = i128::from((to - first).num_days() + 1);
            let year_days = i128::from((year_to - year_from).num_days() + 1);
            let whole = 100_000 * year_days;
            let target = (i128::from(base) * i128::from(self.rate) * days + whole / 2) / whole;
            let amount = (target as i64 - in_year)
                .min(self.cost - self.residual - total)
                .max(0);
            total += amount;
            charges.push(Charge { from, to, amount });
            from = to + Days::new(1);
        }
        charges.retain(|c| c.amount > 0);
        Ok(charges)
    }
}

fn check_ledger(conn: &Connection, company: i64, ledger: i64) -> Result<()> {
    let known: bool = conn.read_row(
        "SELECT EXISTS(SELECT 1 FROM ledgers WHERE id = ?1 AND company_id = ?2)",
        params![ledger, company],
        |r| r.get(0),
    )?;
    if known {
        Ok(())
    } else {
        Err(Error::Validation("Ledger not found in this company".into()))
    }
}

fn write_charges(
    conn: &Connection,
    company: i64,
    asset: i64,
    voucher: i64,
    charges: &[Charge],
) -> Result<()> {
    for c in charges {
        conn.change(
            "INSERT INTO asset_depreciation(company_id, asset_id, voucher_id, from_date, to_date, amount)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![company, asset, voucher, c.from.to_string(), c.to.to_string(), c.amount],
        )?;
    }
    Ok(())
}

fn postings(sums: BTreeMap<i64, i64>) -> Vec<Posting> {
    sums.into_iter()
        .filter(|(_, amount)| *amount != 0)
        .map(|(ledger_id, amount)| Posting { ledger_id, amount })
        .collect()
}

impl Store {
    pub fn create_tax_block(
        &mut self,
        company: i64,
        name: &str,
        rate: i64,
        opening: i64,
        date: &str,
    ) -> Result<i64> {
        let name = required(name, "Block name")?;
        let year = financial_year(date, "2000-04-01")?;
        if !(0..=100_000).contains(&rate) || opening < 0 {
            return Err(Error::Validation(
                "Give a rate from 0 to 100 and a value that is not negative".into(),
            ));
        }
        let wrote = self.conn.change(
            "INSERT INTO tax_blocks(company_id, name, name_key, rate, opening, opening_date)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT DO NOTHING",
            params![company, name, name.to_lowercase(), rate, opening, year.from],
        )?;
        if wrote == 0 {
            return Err(Error::Validation(format!("Block {name} already exists")));
        }
        Ok(self.conn.last_insert_rowid())
    }

    pub fn tax_blocks(&self, company: i64) -> Result<Vec<TaxBlock>> {
        let mut statement = self.conn.prepare_cached(
            "SELECT id, name, rate, opening, opening_date FROM tax_blocks WHERE company_id = ?1 ORDER BY name",
        )?;
        let mut rows = statement.query([company])?;
        let mut blocks = Vec::new();
        while let Some(r) = rows.next()? {
            blocks.push(TaxBlock {
                id: r.get(0)?,
                name: r.get(1)?,
                rate: r.get(2)?,
                opening: r.get(3)?,
                opening_date: parse_date(&r.get::<_, String>(4)?)?,
            });
        }
        Ok(blocks)
    }

    pub fn create_asset(&mut self, company: i64, draft: &AssetDraft) -> Result<i64> {
        let name = required(&draft.name, "Asset name")?;
        let used = parse_date(&draft.in_use_from)?;
        let depreciated_to = match &draft.depreciated_to {
            Some(day) => parse_date(day)?,
            None if draft.depreciated > 0 => {
                return Err(Error::Validation(
                    "Say up to which day the earlier depreciation was written off".into(),
                ))
            }
            None => day_before(used),
        };
        if depreciated_to < day_before(used) {
            return Err(Error::Validation(
                "Depreciation cannot end before the asset was in use".into(),
            ));
        }
        if draft.cost <= 0
            || draft.residual < 0
            || draft.depreciated < 0
            || draft.residual + draft.depreciated > draft.cost
        {
            return Err(Error::Validation(
                "The residual value and earlier depreciation cannot be more than the cost".into(),
            ));
        }
        if !(0..=100_000).contains(&draft.rate) {
            return Err(Error::Validation("Give a rate from 0 to 100".into()));
        }
        let tx = self.conn.transaction()?;
        for ledger in [Some(draft.ledger), Some(draft.expense), draft.accumulated]
            .into_iter()
            .flatten()
        {
            check_ledger(&tx, company, ledger)?;
        }
        if draft.expense == draft.ledger || draft.accumulated == Some(draft.ledger) {
            return Err(Error::Validation(
                "The asset needs a ledger of its own, apart from the depreciation ledgers".into(),
            ));
        }
        let wrote = tx.change(
            "INSERT INTO fixed_assets(company_id, name, name_key, ledger_id, expense_id, accumulated_id,
                block_id, in_use_from, cost, residual, method, rate, depreciated, depreciated_to, place)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
             ON CONFLICT DO NOTHING",
            params![
                company,
                name,
                name.to_lowercase(),
                draft.ledger,
                draft.expense,
                draft.accumulated,
                draft.block,
                used.to_string(),
                draft.cost,
                draft.residual,
                match draft.method {
                    Method::StraightLine => "SLM",
                    Method::WrittenDown => "WDV",
                },
                draft.rate,
                draft.depreciated,
                depreciated_to.to_string(),
                draft.place.trim(),
            ],
        )?;
        if wrote == 0 {
            return Err(Error::Validation(format!("Asset {name} already exists")));
        }
        let id = tx.last_insert_rowid();
        tx.commit()?;
        Ok(id)
    }

    /// Take an asset out of the register that no voucher uses.
    pub fn remove_asset(&mut self, company: i64, asset: i64) -> Result<()> {
        let used: bool = self.conn.read_row(
            "SELECT EXISTS(SELECT 1 FROM asset_depreciation WHERE asset_id = ?1)
                 OR EXISTS(SELECT 1 FROM asset_sales WHERE asset_id = ?1)",
            [asset],
            |r| r.get(0),
        )?;
        if used {
            return Err(Error::Validation(
                "Delete the asset's depreciation and sale vouchers first".into(),
            ));
        }
        self.conn.change(
            "DELETE FROM fixed_assets WHERE id = ?1 AND company_id = ?2",
            params![asset, company],
        )?;
        Ok(())
    }

    pub fn assets(&self, company: i64) -> Result<Vec<Asset>> {
        let mut charges = BTreeMap::<i64, Vec<Charge>>::new();
        let mut statement = self.conn.prepare_cached(
            "SELECT asset_id, from_date, to_date, amount FROM asset_depreciation d
             WHERE company_id = ?1
               AND NOT EXISTS(SELECT 1 FROM voucher_reversals r WHERE r.original_voucher_id = d.voucher_id)
             ORDER BY to_date, id",
        )?;
        let mut rows = statement.query([company])?;
        while let Some(r) = rows.next()? {
            charges.entry(r.get(0)?).or_default().push(Charge {
                from: parse_date(&r.get::<_, String>(1)?)?,
                to: parse_date(&r.get::<_, String>(2)?)?,
                amount: r.get(3)?,
            });
        }
        let mut statement = self.conn.prepare_cached(
            "SELECT a.id, a.name, a.ledger_id, l.name, a.expense_id, a.accumulated_id, a.block_id,
                    a.in_use_from, a.cost, a.residual, a.method, a.rate, a.depreciated,
                    a.depreciated_to, a.place, s.date, s.price
             FROM fixed_assets a JOIN ledgers l ON l.id = a.ledger_id
             LEFT JOIN asset_sales s ON s.asset_id = a.id
               AND NOT EXISTS(SELECT 1 FROM voucher_reversals r WHERE r.original_voucher_id = s.voucher_id)
             WHERE a.company_id = ?1 ORDER BY l.name, a.name",
        )?;
        let mut rows = statement.query([company])?;
        let mut assets = Vec::new();
        while let Some(r) = rows.next()? {
            let id = r.get(0)?;
            let sold = match r.get::<_, Option<String>>(15)? {
                Some(day) => Some((parse_date(&day)?, r.get(16)?)),
                None => None,
            };
            assets.push(Asset {
                id,
                name: r.get(1)?,
                ledger: r.get(2)?,
                ledger_name: r.get(3)?,
                expense: r.get(4)?,
                accumulated: r.get(5)?,
                block: r.get(6)?,
                in_use_from: parse_date(&r.get::<_, String>(7)?)?,
                cost: r.get(8)?,
                residual: r.get(9)?,
                method: if r.get::<_, String>(10)? == "SLM" {
                    Method::StraightLine
                } else {
                    Method::WrittenDown
                },
                rate: r.get(11)?,
                depreciated: r.get(12)?,
                depreciated_to: parse_date(&r.get::<_, String>(13)?)?,
                place: r.get(14)?,
                sold,
                charges: charges.remove(&id).unwrap_or_default(),
            });
        }
        Ok(assets)
    }

    /// Write off depreciation on every asset through a date with one journal.
    pub fn depreciate_assets(
        &mut self,
        company: i64,
        through: &str,
        number: &str,
    ) -> Result<(i64, i64)> {
        let day = parse_date(through)?;
        let starts = self.company_profile(company)?.financial_year_start;
        let mut sums = BTreeMap::<i64, i64>::new();
        let mut all = Vec::new();
        let mut total = 0;
        for asset in self.assets(company)? {
            if asset.sold.is_some() {
                continue;
            }
            let charges = asset.due(day, &starts)?;
            let amount: i64 = charges.iter().map(|c| c.amount).sum();
            if amount > 0 {
                *sums.entry(asset.expense).or_default() += amount;
                *sums
                    .entry(asset.accumulated.unwrap_or(asset.ledger))
                    .or_default() -= amount;
                total += amount;
                all.push((asset.id, charges));
            }
        }
        if all.is_empty() {
            return Err(Error::Validation(format!(
                "There is no depreciation left to write off through {day}"
            )));
        }
        let postings = postings(sums);
        let tx = self.conn.transaction()?;
        let voucher = insert_voucher_draft(
            &tx,
            company,
            VoucherDraft {
                kind: VoucherKind::Journal,
                reference: number,
                date: &day.to_string(),
                narration: &format!("Depreciation through {day}"),
                postings: &postings,
                party_lines: &[],
            },
        )?;
        for (asset, charges) in &all {
            write_charges(&tx, company, *asset, voucher, charges)?;
        }
        tx.commit()?;
        Ok((voucher, total))
    }

    /// Sell or scrap an asset: write off depreciation to that day, take it off the books and
    /// keep the difference as profit or loss. Returns the voucher and the profit.
    #[allow(clippy::too_many_arguments)]
    pub fn sell_asset(
        &mut self,
        company: i64,
        asset: i64,
        date: &str,
        price: i64,
        to: Option<i64>,
        result: i64,
        number: &str,
    ) -> Result<(i64, i64)> {
        let day = parse_date(date)?;
        let starts = self.company_profile(company)?.financial_year_start;
        let asset = self
            .assets(company)?
            .into_iter()
            .find(|a| a.id == asset)
            .ok_or_else(|| Error::Validation("Asset not found".into()))?;
        if asset.sold.is_some() {
            return Err(Error::Validation(format!("{} is already sold", asset.name)));
        }
        if day < asset.in_use_from || day < asset.charged_to() {
            return Err(Error::Validation(format!(
                "Depreciation on {} is already written off through {}",
                asset.name,
                asset.charged_to()
            )));
        }
        if price < 0 || (price > 0 && to.is_none()) {
            return Err(Error::Validation(
                "Say who bought it, or which bank or cash ledger the money came to".into(),
            ));
        }
        let charges = asset.due(day, &starts)?;
        let charge: i64 = charges.iter().map(|c| c.amount).sum();
        let written_off = asset.written_off(asset.charged_to()) + charge;
        let profit = price - (asset.cost - written_off);
        let mut sums = BTreeMap::<i64, i64>::new();
        let mut add = |ledger: i64, amount: i64| *sums.entry(ledger).or_default() += amount;
        add(asset.expense, charge);
        add(
            asset.accumulated.unwrap_or(asset.ledger),
            written_off - charge,
        );
        add(asset.ledger, -asset.cost);
        if let Some(to) = to {
            add(to, price);
        }
        add(result, -profit);
        let postings = postings(sums);
        let tx = self.conn.transaction()?;
        check_ledger(&tx, company, result)?;
        let voucher = insert_voucher_draft(
            &tx,
            company,
            VoucherDraft {
                kind: VoucherKind::Journal,
                reference: number,
                date: &day.to_string(),
                narration: &format!("Sale of {}", asset.name),
                postings: &postings,
                party_lines: &[],
            },
        )?;
        write_charges(&tx, company, asset.id, voucher, &charges)?;
        tx.change(
            "INSERT INTO asset_sales(company_id, asset_id, voucher_id, date, price) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![company, asset.id, voucher, day.to_string(), price],
        )?;
        tx.commit()?;
        Ok((voucher, profit))
    }

    /// Every asset with its cost, depreciation and value on a date.
    pub fn asset_table(&self, company: i64, as_of: &str) -> Result<ReportTable> {
        let day = parse_date(as_of)?;
        let mut table = ReportTable::new(
            "Fixed assets",
            &self.company_name(company)?,
            &format!("As of {day}"),
            &[
                ("Asset", Column::Text),
                ("Ledger", Column::Text),
                ("In use from", Column::Date),
                ("Method", Column::Text),
                ("Rate", Column::Percent),
                ("Cost", Column::Money),
                ("Written off", Column::Money),
                ("Value", Column::Money),
                ("Written off to", Column::Date),
                ("Place", Column::Text),
                ("Id", Column::Count),
            ],
        );
        let mut ledgers = BTreeMap::<i64, (String, i64)>::new();
        let (mut cost, mut off) = (0_i64, 0_i64);
        for a in self.assets(company)? {
            if a.in_use_from > day || a.sold.is_some_and(|(sold, _)| sold <= day) {
                continue;
            }
            let written = a.written_off(day);
            let carried = if a.accumulated.is_some() {
                a.cost
            } else {
                a.cost - written
            };
            ledgers
                .entry(a.ledger)
                .or_insert((a.ledger_name.clone(), 0))
                .1 += carried;
            cost += a.cost;
            off += written;
            table.push(vec![
                a.name.as_str().into(),
                a.ledger_name.as_str().into(),
                a.in_use_from.to_string().into(),
                match a.method {
                    Method::StraightLine => "Straight line",
                    Method::WrittenDown => "Written down",
                }
                .into(),
                a.rate.into(),
                a.cost.into(),
                written.into(),
                (a.cost - written).into(),
                Some(a.charged_to().min(day))
                    .filter(|to| *to >= a.in_use_from)
                    .map(|to| to.to_string())
                    .into(),
                a.place.as_str().into(),
                a.id.into(),
            ]);
        }
        table.push_styled(
            vec![
                "Total".into(),
                "".into(),
                None::<String>.into(),
                "".into(),
                None::<i64>.into(),
                cost.into(),
                off.into(),
                (cost - off).into(),
                None::<String>.into(),
                "".into(),
                None::<i64>.into(),
            ],
            RowStyle::Total,
            0,
            None,
        );
        for (ledger, (name, carried)) in ledgers {
            let balance: i64 = self.conn.read_row(
                "SELECT COALESCE(SUM(p.amount), 0) FROM postings p JOIN vouchers v ON v.id = p.voucher_id
                 WHERE v.company_id = ?1 AND p.ledger_id = ?2 AND v.date <= ?3",
                params![company, ledger, day.to_string()],
                |r| r.get(0),
            )?;
            if balance != carried {
                table.notes.push(format!(
                    "Ledger {name} has {} but its assets here come to {}.",
                    crate::format_amount(balance),
                    crate::format_amount(carried)
                ));
            }
        }
        Ok(table)
    }

    /// Cost, depreciation and value by asset over a period, as the balance sheet note shows them.
    pub fn depreciation_table(&self, company: i64, period: &Period) -> Result<ReportTable> {
        let (from, to) = (parse_date(&period.from)?, parse_date(&period.to)?);
        let before = day_before(from);
        let mut table = ReportTable::new(
            "Fixed asset schedule",
            &self.company_name(company)?,
            &period.label(),
            &[
                ("Asset", Column::Text),
                ("Opening cost", Column::Money),
                ("Added", Column::Money),
                ("Sold", Column::Money),
                ("Closing cost", Column::Money),
                ("Opening depreciation", Column::Money),
                ("For the period", Column::Money),
                ("On sold assets", Column::Money),
                ("Closing depreciation", Column::Money),
                ("Opening value", Column::Money),
                ("Closing value", Column::Money),
            ],
        );
        let starts = self.company_profile(company)?.financial_year_start;
        let mut groups = BTreeMap::<String, Vec<(String, [i64; 10])>>::new();
        let mut behind = 0;
        for a in self.assets(company)? {
            if a.in_use_from > to || a.sold.is_some_and(|(day, _)| day < from) {
                continue;
            }
            let had = a.in_use_from < from;
            let opening = match (had, a.depreciated_to > before) {
                (false, _) => 0,
                // An asset taken over during the period starts with its earlier depreciation.
                (true, true) => a.depreciated,
                (true, false) => a.written_off(before),
            };
            let sold = a.sold.is_some_and(|(day, _)| day <= to);
            let end = a.written_off(to).max(opening);
            let cost = |yes: bool| if yes { a.cost } else { 0 };
            if !sold && !a.due(to, &starts)?.is_empty() {
                behind += 1;
            }
            groups.entry(a.ledger_name.clone()).or_default().push((
                a.name.clone(),
                [
                    cost(had),
                    cost(!had),
                    cost(sold),
                    cost(!sold),
                    opening,
                    end - opening,
                    if sold { end } else { 0 },
                    if sold { 0 } else { end },
                    cost(had) - opening,
                    if sold { 0 } else { a.cost - end },
                ],
            ));
        }
        let mut total = [0_i64; 10];
        let row = |name: &str, sums: &[i64; 10]| {
            let mut cells = vec![name.into()];
            cells.extend(sums.iter().map(|sum| (*sum).into()));
            cells
        };
        for (ledger, assets) in groups {
            let mut sums = [0_i64; 10];
            for (_, values) in &assets {
                for (sum, value) in sums.iter_mut().zip(values) {
                    *sum += value;
                }
            }
            table.push_styled(row(&ledger, &sums), RowStyle::Group, 0, None);
            for (name, values) in &assets {
                table.push_styled(row(name, values), RowStyle::Normal, 1, None);
            }
            for (all, sum) in total.iter_mut().zip(sums) {
                *all += sum;
            }
        }
        table.push_styled(row("Total", &total), RowStyle::Total, 0, None);
        if behind > 0 {
            table.notes.push(format!(
                "{behind} assets have depreciation that is not written off yet. Run asset depreciate --to {to}."
            ));
        }
        Ok(table)
    }

    /// Income-tax depreciation by block for the tax year a date is in.
    pub fn tax_depreciation_table(&self, company: i64, date: &str) -> Result<ReportTable> {
        const APRIL: &str = "2000-04-01";
        let wanted = financial_year(date, APRIL)?;
        let mut table = ReportTable::new(
            "Income-tax depreciation",
            &self.company_name(company)?,
            &wanted.label(),
            &[
                ("Block", Column::Text),
                ("Rate", Column::Percent),
                ("Opening", Column::Money),
                ("Used 180 days or more", Column::Money),
                ("Used under 180 days", Column::Money),
                ("Sold", Column::Money),
                ("Depreciation", Column::Money),
                ("Closing", Column::Money),
            ],
        );
        let assets = self.assets(company)?;
        let mut total = [0_i64; 6];
        for block in self.tax_blocks(company)? {
            let own: Vec<_> = assets
                .iter()
                .filter(|a| a.block == Some(block.id))
                .collect();
            let mut year = financial_year(&block.opening_date.to_string(), APRIL)?;
            let mut opening = block.opening;
            loop {
                if year.from > wanted.from {
                    break;
                }
                let (from, to) = (parse_date(&year.from)?, parse_date(&year.to)?);
                let (mut long, mut short, mut sold) = (0_i64, 0_i64, 0_i64);
                for a in &own {
                    if a.in_use_from >= from && a.in_use_from <= to {
                        if (to - a.in_use_from).num_days() + 1 >= 180 {
                            long += a.cost;
                        } else {
                            short += a.cost;
                        }
                    }
                    if let Some((_, price)) = a.sold.filter(|(day, _)| *day >= from && *day <= to) {
                        sold += price;
                    }
                }
                let mut full = opening + long - sold;
                let mut half = short;
                if full < 0 {
                    half += full;
                    full = 0;
                }
                let gain = (-half).max(0);
                let half = half.max(0);
                let share = |value: i64, whole: i128| {
                    ((i128::from(value) * i128::from(block.rate) + whole / 2) / whole) as i64
                };
                let depreciation = share(full, 100_000) + share(half, 200_000);
                let closing = full + half - depreciation;
                if year.from == wanted.from {
                    let sums = [opening, long, short, sold, depreciation, closing];
                    let mut cells = vec![block.name.as_str().into(), block.rate.into()];
                    cells.extend(sums.iter().map(|sum| (*sum).into()));
                    table.push(cells);
                    for (all, sum) in total.iter_mut().zip(sums) {
                        *all += sum;
                    }
                    if gain > 0 {
                        table.notes.push(format!(
                            "{}: {} more than the block was worth is a short-term capital gain.",
                            block.name,
                            crate::format_amount(gain)
                        ));
                    }
                    if sold > 0
                        && own
                            .iter()
                            .all(|a| a.in_use_from > to || a.sold.is_some_and(|(day, _)| day <= to))
                    {
                        table.notes.push(format!(
                            "{}: every asset listed here is sold. If nothing is left in the block, what remains is a short-term capital loss and there is no depreciation.",
                            block.name
                        ));
                    }
                }
                opening = closing;
                year = financial_year(&(to + Days::new(1)).to_string(), APRIL)?;
            }
        }
        let mut cells = vec!["Total".into(), None::<i64>.into()];
        cells.extend(total.iter().map(|sum| (*sum).into()));
        table.push_styled(cells, RowStyle::Total, 0, None);
        let loose = assets.iter().filter(|a| a.block.is_none()).count();
        if loose > 0 {
            table
                .notes
                .push(format!("{loose} assets are in no block and are left out."));
        }
        Ok(table)
    }

    pub fn asset_named(&self, company: i64, name: &str) -> Result<i64> {
        self.conn
            .read_row(
                "SELECT id FROM fixed_assets WHERE company_id = ?1 AND (name_key = ?2 OR CAST(id AS TEXT) = ?2)
                 ORDER BY name_key = ?2 DESC LIMIT 1",
                params![company, name.trim().to_lowercase()],
                |r| r.get(0),
            )
            .optional()?
            .ok_or_else(|| Error::Validation(format!("There is no asset named \"{name}\"")))
    }
}
