//! Extra cost of moving goods between godowns, and the godown an order line names.
use crate::sharing::Cached as _;
use crate::{parse_date, Error, Result, Store};
use chrono::NaiveDate;
use rusqlite::{params, Connection};
use std::collections::HashMap;

pub(crate) const TABLES: &[&str] = &[
    "stock_transfer_costs",
    "order_line_godowns",
    "stock_dispatch_costs",
    "stock_arrival_costs",
];

pub(crate) fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS stock_transfer_costs(
            id INTEGER PRIMARY KEY,
            company_id INTEGER NOT NULL REFERENCES companies(id),
            transfer_id INTEGER NOT NULL UNIQUE REFERENCES stock_transfers(id),
            amount INTEGER NOT NULL CHECK(amount > 0)
        );
        CREATE TABLE IF NOT EXISTS order_line_godowns(
            id INTEGER PRIMARY KEY,
            company_id INTEGER NOT NULL REFERENCES companies(id),
            order_line_id INTEGER NOT NULL UNIQUE REFERENCES order_lines(id) ON DELETE CASCADE,
            location_id INTEGER NOT NULL REFERENCES stock_locations(id)
        );",
    )?;
    Ok(())
}

pub(crate) fn migrate_transit(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS stock_dispatch_costs(
            id INTEGER PRIMARY KEY,
            company_id INTEGER NOT NULL REFERENCES companies(id),
            dispatch_id INTEGER NOT NULL UNIQUE REFERENCES stock_transfer_dispatches(id),
            amount INTEGER NOT NULL CHECK(amount > 0)
        );
        CREATE TABLE IF NOT EXISTS stock_arrival_costs(
            id INTEGER PRIMARY KEY,
            company_id INTEGER NOT NULL REFERENCES companies(id),
            arrival_id INTEGER NOT NULL UNIQUE REFERENCES stock_transfer_arrivals(id),
            amount INTEGER NOT NULL CHECK(amount > 0)
        );",
    )?;
    Ok(())
}

/// What was spent on moving each item, by date.
pub(crate) fn transfer_costs(
    conn: &Connection,
    company: i64,
    end: NaiveDate,
) -> Result<HashMap<i64, Vec<(NaiveDate, i128)>>> {
    let mut statement = conn.prepare_cached(
        "SELECT t.item_id, t.date, c.amount FROM stock_transfer_costs c
         JOIN stock_transfers t ON t.id = c.transfer_id
         WHERE t.company_id = ?1
         UNION ALL
         SELECT d.item_id, d.date, c.amount FROM stock_dispatch_costs c
         JOIN stock_transfer_dispatches d ON d.id = c.dispatch_id
         WHERE d.company_id = ?1
         UNION ALL
         SELECT d.item_id, a.date, c.amount FROM stock_arrival_costs c
         JOIN stock_transfer_arrivals a ON a.id = c.arrival_id
         JOIN stock_transfer_dispatches d ON d.id = a.dispatch_id
         WHERE a.company_id = ?1
         ORDER BY 2",
    )?;
    let mut rows = statement.query([company])?;
    let mut found: HashMap<_, Vec<_>> = HashMap::new();
    while let Some(row) = rows.next()? {
        let date = parse_date(&row.get::<_, String>(1)?)?;
        if date <= end {
            found
                .entry(row.get(0)?)
                .or_default()
                .push((date, i128::from(row.get::<_, i64>(2)?)));
        }
    }
    Ok(found)
}

impl Store {
    /// Add freight to the value of goods that are sent on their way.
    pub fn set_stock_dispatch_cost(
        &mut self,
        company: i64,
        dispatch: i64,
        amount: i64,
    ) -> Result<()> {
        self.conn.change(
            "INSERT INTO stock_dispatch_costs(company_id, dispatch_id, amount)
             SELECT company_id, id, ?3 FROM stock_transfer_dispatches WHERE company_id = ?1 AND id = ?2",
            params![company, dispatch, amount],
        )?;
        Ok(())
    }

    /// The same for what is paid when they arrive.
    pub fn set_stock_arrival_cost(
        &mut self,
        company: i64,
        arrival: i64,
        amount: i64,
    ) -> Result<()> {
        self.conn.change(
            "INSERT INTO stock_arrival_costs(company_id, arrival_id, amount)
             SELECT company_id, id, ?3 FROM stock_transfer_arrivals WHERE company_id = ?1 AND id = ?2",
            params![company, arrival, amount],
        )?;
        Ok(())
    }

    /// Add freight and the like to the value of the goods a transfer moved.
    pub fn set_stock_transfer_cost(
        &mut self,
        company: i64,
        transfer: i64,
        amount: i64,
    ) -> Result<()> {
        if amount <= 0 {
            return Err(Error::Validation(
                "The extra cost must be more than zero".into(),
            ));
        }
        let known: bool = self.conn.read_row(
            "SELECT EXISTS(SELECT 1 FROM stock_transfers WHERE company_id = ?1 AND id = ?2)",
            params![company, transfer],
            |r| r.get(0),
        )?;
        if !known {
            return Err(Error::Validation("Stock transfer not found".into()));
        }
        self.conn.change(
            "INSERT INTO stock_transfer_costs(company_id, transfer_id, amount) VALUES (?1, ?2, ?3)
             ON CONFLICT(transfer_id) DO UPDATE SET amount = excluded.amount",
            params![company, transfer, amount],
        )?;
        Ok(())
    }

    /// Remember the godown an item of an order comes from or goes to.
    pub fn set_order_godown(
        &mut self,
        company: i64,
        order: i64,
        item: i64,
        godown: i64,
    ) -> Result<()> {
        crate::inventory::check_stock_location(&self.conn, company, godown)?;
        let saved = self.conn.change(
            "INSERT INTO order_line_godowns(company_id, order_line_id, location_id)
             SELECT o.company_id, l.id, ?4 FROM order_lines l JOIN orders o ON o.id = l.order_id
             WHERE o.company_id = ?1 AND o.id = ?2 AND l.item_id = ?3
             ON CONFLICT(order_line_id) DO UPDATE SET location_id = excluded.location_id",
            params![company, order, item, godown],
        )?;
        if saved == 0 {
            return Err(Error::Validation("The order has no such item".into()));
        }
        Ok(())
    }

    /// Godowns named on an order, by item.
    pub fn order_godowns(&self, company: i64, order: i64) -> Result<HashMap<i64, i64>> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT l.item_id, g.location_id FROM order_line_godowns g
                 JOIN order_lines l ON l.id = g.order_line_id
                 WHERE g.company_id = ?1 AND l.order_id = ?2",
            )?
            .query_map(params![company, order], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?)
    }
}
