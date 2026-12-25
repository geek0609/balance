//! Reports saved with their options under a name.
use crate::sharing::Cached as _;
use crate::{required, Error, Result, Store};
use rusqlite::{params, Connection};

pub(crate) const TABLES: &[&str] = &["saved_views"];

pub(crate) fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS saved_views(
            id INTEGER PRIMARY KEY,
            company_id INTEGER NOT NULL REFERENCES companies(id),
            name TEXT NOT NULL,
            name_key TEXT NOT NULL,
            line TEXT NOT NULL,
            UNIQUE(company_id, name_key)
        );",
    )?;
    Ok(())
}

#[derive(Debug, Clone)]
pub struct SavedView {
    pub id: i64,
    pub name: String,
    /// The command with its options as typed.
    pub line: String,
}

impl Store {
    /// Save a view. One with the same name is replaced.
    pub fn save_view(&self, company: i64, name: &str, line: &str) -> Result<i64> {
        let name = required(name, "Name of the view")?;
        let line = required(line, "Report of the view")?;
        Ok(self.conn.read_row(
            "INSERT INTO saved_views(company_id, name, name_key, line) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(company_id, name_key) DO UPDATE SET name = excluded.name, line = excluded.line
             RETURNING id",
            params![company, name, name.to_lowercase(), line],
            |r| r.get(0),
        )?)
    }

    pub fn saved_views(&self, company: i64) -> Result<Vec<SavedView>> {
        let mut statement = self.conn.prepare_cached(
            "SELECT id, name, line FROM saved_views WHERE company_id = ?1 ORDER BY name_key",
        )?;
        let rows = statement.query_map([company], |r| {
            Ok(SavedView {
                id: r.get(0)?,
                name: r.get(1)?,
                line: r.get(2)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn delete_view(&self, company: i64, id: i64) -> Result<()> {
        let gone = self.conn.change(
            "DELETE FROM saved_views WHERE company_id = ?1 AND id = ?2",
            [company, id],
        )?;
        if gone == 0 {
            return Err(Error::Validation("There is no such view".into()));
        }
        Ok(())
    }
}
