//! Effective-dated, append-only stock price lists.
use crate::sharing::Cached as _;
use crate::{parse_date, required, Error, Result, Store};
use rusqlite::{params, Connection, OptionalExtension};

pub(crate) const TABLES: &[&str] = &["party_price_lists"];

pub(crate) fn migrate(conn: &Connection) -> Result<()> {
    let levels: bool = conn.read_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('stock_prices') WHERE name = 'discount')",
        [],
        |r| r.get(0),
    )?;
    if !levels {
        conn.execute_batch(
            "ALTER TABLE stock_prices ADD COLUMN from_quantity INTEGER NOT NULL DEFAULT 0 CHECK(from_quantity >= 0);
            ALTER TABLE stock_prices ADD COLUMN discount INTEGER NOT NULL DEFAULT 0 CHECK(discount BETWEEN 0 AND 100000);",
        )?;
    }
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS party_price_lists(
            ledger_id INTEGER PRIMARY KEY REFERENCES ledgers(id),
            company_id INTEGER NOT NULL REFERENCES companies(id),
            price_list_id INTEGER NOT NULL REFERENCES price_lists(id)
        );",
    )?;
    Ok(())
}

/// What an item costs on a price list from a quantity upwards.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PriceLevel {
    pub unit_price: i64,
    pub from_quantity: i64,
    /// Percent in thousandths.
    pub discount: i64,
}

impl PriceLevel {
    /// The price after the discount, to the nearest paisa.
    pub fn net_price(&self) -> i64 {
        let net = i128::from(self.unit_price) * i128::from(100_000 - self.discount);
        ((net + 50_000) / 100_000) as i64
    }
}

#[derive(Debug, Clone)]
pub struct PriceList {
    pub id: i64,
    pub name: String,
}

#[derive(Debug, Clone)]
pub struct StockPrice {
    pub item: String,
    pub unit: String,
    pub effective_date: String,
    pub unit_price: i64,
    pub reason: String,
    pub recorded_at: String,
    pub from_quantity: i64,
    /// Percent in thousandths.
    pub discount: i64,
}

impl Store {
    pub fn price_lists(&self, company: i64) -> Result<Vec<PriceList>> {
        let exists: bool = self.conn.read_row(
            "SELECT EXISTS(SELECT 1 FROM companies WHERE id = ?1)",
            [company],
            |r| r.get(0),
        )?;
        if !exists {
            return Err(Error::Validation("Company not found".into()));
        }
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, name FROM price_lists WHERE company_id = ?1 ORDER BY name, id",
        )?;
        let rows = stmt
            .query_map([company], |r| {
                Ok(PriceList {
                    id: r.get(0)?,
                    name: r.get(1)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn create_price_list(&self, company: i64, name: &str) -> Result<i64> {
        let name = required(name, "Price list name")?;
        let lists = self.price_lists(company)?;
        if lists
            .iter()
            .any(|list| list.name.trim().to_lowercase() == name.to_lowercase())
        {
            return Err(Error::Validation(
                "A price list with this name already exists".into(),
            ));
        }
        self.conn.change(
            "INSERT INTO price_lists(company_id, name) VALUES (?1, ?2)",
            params![company, name],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn record_stock_price(
        &mut self,
        company: i64,
        list: i64,
        item: i64,
        date: &str,
        price: i64,
        reason: &str,
    ) -> Result<i64> {
        let level = PriceLevel {
            unit_price: price,
            ..Default::default()
        };
        self.record_price_level(company, list, item, date, level, reason)
    }

    pub fn record_price_level(
        &mut self,
        company: i64,
        list: i64,
        item: i64,
        date: &str,
        level: PriceLevel,
        reason: &str,
    ) -> Result<i64> {
        let price = level.unit_price;
        if level.from_quantity < 0 {
            return Err(Error::Validation("The quantity cannot be negative".into()));
        }
        if !(0..=100_000).contains(&level.discount) {
            return Err(Error::Validation(
                "The discount must be from 0 to 100 percent".into(),
            ));
        }
        let date = parse_date(date)?.format("%Y-%m-%d").to_string();
        let reason = required(reason, "Price change reason")?;
        if price < 0 {
            return Err(Error::Validation("Price cannot be negative".into()));
        }
        let tx = self.conn.transaction()?;
        let valid: bool = tx.read_row("SELECT EXISTS(SELECT 1 FROM price_lists p JOIN stock_items i ON i.company_id = p.company_id WHERE p.id = ?1 AND i.id = ?2 AND p.company_id = ?3)", params![list, item, company], |r| r.get(0))?;
        if !valid {
            return Err(Error::Validation(
                "Choose a price list and item in the selected company".into(),
            ));
        }
        tx.change("INSERT INTO stock_prices(company_id, price_list_id, item_id, effective_date, unit_price, reason, from_quantity, discount) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)", params![company, list, item, date, price, reason, level.from_quantity, level.discount])?;
        let id = tx.last_insert_rowid();
        tx.commit()?;
        Ok(id)
    }

    pub fn stock_price(
        &self,
        company: i64,
        list: i64,
        item: i64,
        date: &str,
    ) -> Result<Option<i64>> {
        Ok(self
            .price_level(company, list, item, date, 0)?
            .map(|level| level.unit_price))
    }

    /// The price of an item on a date when this quantity is bought.
    pub fn price_level(
        &self,
        company: i64,
        list: i64,
        item: i64,
        date: &str,
        quantity: i64,
    ) -> Result<Option<PriceLevel>> {
        let date = parse_date(date)?.format("%Y-%m-%d").to_string();
        let valid: bool = self.conn.read_row("SELECT EXISTS(SELECT 1 FROM price_lists p JOIN stock_items i ON i.company_id = p.company_id WHERE p.id = ?1 AND i.id = ?2 AND p.company_id = ?3)", params![list, item, company], |r| r.get(0))?;
        if !valid {
            return Err(Error::Validation(
                "Choose a price list and item in the selected company".into(),
            ));
        }
        Ok(self.conn.read_row("SELECT unit_price, from_quantity, discount FROM stock_prices WHERE company_id = ?1 AND price_list_id = ?2 AND item_id = ?3 AND effective_date <= ?4 AND from_quantity <= ?5 ORDER BY from_quantity DESC, effective_date DESC, id DESC LIMIT 1", params![company, list, item, date, quantity], |r| Ok(PriceLevel { unit_price: r.get(0)?, from_quantity: r.get(1)?, discount: r.get(2)? })).optional()?)
    }

    /// The price list a customer or supplier buys or sells on.
    pub fn party_price_list(&self, company: i64, party: i64) -> Result<Option<i64>> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT price_list_id FROM party_price_lists WHERE company_id = ?1 AND ledger_id = ?2",
            )?
            .query_row(params![company, party], |r| r.get(0))
            .optional()?)
    }

    pub fn set_party_price_list(
        &mut self,
        company: i64,
        party: i64,
        list: Option<i64>,
    ) -> Result<()> {
        let Some(list) = list else {
            self.conn.change(
                "DELETE FROM party_price_lists WHERE company_id = ?1 AND ledger_id = ?2",
                params![company, party],
            )?;
            return Ok(());
        };
        let saved = self.conn.change(
            "INSERT INTO party_price_lists(ledger_id, company_id, price_list_id)
             SELECT l.id, l.company_id, p.id FROM ledgers l JOIN price_lists p ON p.company_id = l.company_id
             WHERE l.company_id = ?1 AND l.id = ?2 AND p.id = ?3
             ON CONFLICT(ledger_id) DO UPDATE SET price_list_id = excluded.price_list_id",
            params![company, party, list],
        )?;
        if saved == 0 {
            return Err(Error::Validation(
                "Choose a party and price list in the selected company".into(),
            ));
        }
        Ok(())
    }

    /// The price of an item for a party that has a price list.
    pub fn party_price(
        &self,
        company: i64,
        party: i64,
        item: i64,
        date: &str,
        quantity: i64,
    ) -> Result<Option<PriceLevel>> {
        match self.party_price_list(company, party)? {
            Some(list) => self.price_level(company, list, item, date, quantity),
            None => Ok(None),
        }
    }

    /// What a party pays or is paid for an item: its own price list, or for a
    /// sale the one named Standard.
    pub fn sale_price(
        &self,
        company: i64,
        party: i64,
        item: i64,
        date: &str,
        quantity: i64,
        sale: bool,
    ) -> Result<Option<PriceLevel>> {
        if self.party_price_list(company, party)?.is_some() || !sale {
            return self.party_price(company, party, item, date, quantity);
        }
        let standard = self
            .price_lists(company)?
            .into_iter()
            .find(|list| list.name.eq_ignore_ascii_case("Standard"));
        match standard {
            Some(list) => self.price_level(company, list.id, item, date, quantity),
            None => Ok(None),
        }
    }

    pub fn stock_price_history(&self, company: i64, list: i64) -> Result<Vec<StockPrice>> {
        let valid: bool = self.conn.read_row(
            "SELECT EXISTS(SELECT 1 FROM price_lists WHERE company_id = ?1 AND id = ?2)",
            params![company, list],
            |r| r.get(0),
        )?;
        if !valid {
            return Err(Error::Validation(
                "Price list not found in the selected company".into(),
            ));
        }
        let mut stmt = self.conn.prepare_cached("SELECT i.name, i.unit, p.effective_date, p.unit_price, p.reason, p.created_at, p.from_quantity, p.discount FROM stock_prices p JOIN stock_items i ON i.id = p.item_id AND i.company_id = p.company_id WHERE p.company_id = ?1 AND p.price_list_id = ?2 ORDER BY p.effective_date DESC, p.id DESC")?;
        let rows = stmt
            .query_map(params![company, list], |r| {
                Ok(StockPrice {
                    item: r.get(0)?,
                    unit: r.get(1)?,
                    effective_date: r.get(2)?,
                    unit_price: r.get(3)?,
                    reason: r.get(4)?,
                    recorded_at: r.get(5)?,
                    from_quantity: r.get(6)?,
                    discount: r.get(7)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }
}
