//! Stock categories and barcodes: other ways to sort and find items.
use crate::sharing::Cached as _;
use crate::{
    reports::Period,
    required,
    tables::{Cell, ReportTable, RowStyle},
    Error, Result, Store,
};
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::{BTreeMap, HashMap};

pub(crate) const TABLES: &[&str] = &["stock_item_categories", "stock_item_codes"];

pub(crate) fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS stock_item_categories(
            item_id INTEGER PRIMARY KEY REFERENCES stock_items(id),
            company_id INTEGER NOT NULL REFERENCES companies(id),
            category TEXT NOT NULL COLLATE NOCASE
        );
        CREATE TABLE IF NOT EXISTS stock_item_codes(
            id INTEGER PRIMARY KEY,
            company_id INTEGER NOT NULL REFERENCES companies(id),
            item_id INTEGER NOT NULL REFERENCES stock_items(id),
            code TEXT NOT NULL COLLATE NOCASE,
            UNIQUE(company_id, code)
        );",
    )?;
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StockSort {
    Items,
    Groups,
    Categories,
}

impl Store {
    pub fn set_item_category(&mut self, company: i64, item: i64, category: &str) -> Result<()> {
        self.has_item(company, item)?;
        if category.trim().is_empty() {
            self.conn.change(
                "DELETE FROM stock_item_categories WHERE item_id = ?1",
                [item],
            )?;
            return Ok(());
        }
        // Keep the spelling a category already has.
        let known: Option<String> = self
            .conn
            .read_row(
                "SELECT category FROM stock_item_categories WHERE company_id = ?1 AND category = ?2 LIMIT 1",
                params![company, category.trim()],
                |r| r.get(0),
            )
            .optional()?;
        self.conn.change(
            "INSERT INTO stock_item_categories(item_id, company_id, category) VALUES (?1, ?2, ?3)
             ON CONFLICT(item_id) DO UPDATE SET category = excluded.category",
            params![item, company, known.as_deref().unwrap_or(category.trim())],
        )?;
        Ok(())
    }

    /// Items that have one, with their category.
    pub fn item_categories(&self, company: i64) -> Result<HashMap<i64, String>> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT item_id, category FROM stock_item_categories WHERE company_id = ?1",
            )?
            .query_map([company], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn add_item_code(&mut self, company: i64, item: i64, code: &str) -> Result<()> {
        self.has_item(company, item)?;
        let code = required(code, "Barcode")?;
        if let Some(other) = self.item_by_code(company, code)? {
            if other == item {
                return Ok(());
            }
            return Err(Error::Validation(format!(
                "The barcode {code} belongs to another item"
            )));
        }
        self.conn.change(
            "INSERT INTO stock_item_codes(company_id, item_id, code) VALUES (?1, ?2, ?3)",
            params![company, item, code],
        )?;
        Ok(())
    }

    pub fn remove_item_code(&mut self, company: i64, code: &str) -> Result<()> {
        let removed = self.conn.change(
            "DELETE FROM stock_item_codes WHERE company_id = ?1 AND code = ?2",
            params![company, code.trim()],
        )?;
        if removed == 0 {
            return Err(Error::Validation(format!(
                "No item has the barcode {}",
                code.trim()
            )));
        }
        Ok(())
    }

    pub fn item_by_code(&self, company: i64, code: &str) -> Result<Option<i64>> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT item_id FROM stock_item_codes WHERE company_id = ?1 AND code = ?2",
            )?
            .query_row(params![company, code.trim()], |r| r.get(0))
            .optional()?)
    }

    fn has_item(&self, company: i64, item: i64) -> Result<()> {
        let known: bool = self.conn.read_row(
            "SELECT EXISTS(SELECT 1 FROM stock_items WHERE company_id = ?1 AND id = ?2)",
            params![company, item],
            |r| r.get(0),
        )?;
        if known {
            Ok(())
        } else {
            Err(Error::Validation("There is no such stock item".into()))
        }
    }

    /// The stock summary with a heading and total for every group or category.
    pub fn stock_summary_by(
        &self,
        company: i64,
        period: &Period,
        by: StockSort,
        only: Option<&str>,
        costing: Option<crate::actual_cost::Costing>,
    ) -> Result<ReportTable> {
        let mut table = self.stock_summary_table(company, period, costing)?;
        if by == StockSort::Items && only.is_none() {
            return Ok(table);
        }
        let categories = self.item_categories(company)?;
        let groups: HashMap<i64, String> = self
            .stock_groups(company)?
            .into_iter()
            .map(|group| (group.id, group.name))
            .collect();
        let group_of: HashMap<i64, i64> = self
            .stock_items(company)?
            .into_iter()
            .map(|item| (item.id, item.group_id))
            .collect();
        let mut parts: BTreeMap<(bool, String), Vec<crate::tables::Row>> = BTreeMap::new();
        for row in table.rows.drain(..) {
            let Some(item) = row.key else { continue };
            let name = if by == StockSort::Groups {
                group_of.get(&item).and_then(|id| groups.get(id))
            } else {
                categories.get(&item)
            };
            let missing = name.is_none();
            let name = name.cloned().unwrap_or_else(|| "No category".into());
            if only.is_none_or(|only| only.trim().eq_ignore_ascii_case(&name)) {
                parts.entry((missing, name)).or_default().push(row);
            }
        }
        if parts.is_empty() {
            return Err(Error::Validation("No items match".into()));
        }
        // Opening, inward, outward and closing quantities are not added up, as
        // the units can differ.
        let mut all = [0_i128; 2];
        for ((_, name), rows) in parts {
            let mut sums = [0_i128; 2];
            for row in &rows {
                for (sum, column) in sums.iter_mut().zip([3, 8]) {
                    if let Some(Cell::Number(value)) = row.cells.get(column) {
                        *sum += value;
                    }
                }
            }
            for (sum, part) in all.iter_mut().zip(sums) {
                *sum += part;
            }
            table.push_styled(totals(&name, sums), RowStyle::Group, 0, None);
            for mut row in rows {
                row.indent = 1;
                table.rows.push(row);
            }
        }
        table.push_styled(totals("Total", all), RowStyle::Total, 0, None);
        Ok(table)
    }
}

fn totals(name: &str, [opening, closing]: [i128; 2]) -> Vec<Cell> {
    let mut cells = vec![Cell::Empty; 9];
    cells[0] = name.into();
    cells[3] = opening.into();
    cells[8] = closing.into();
    cells
}
