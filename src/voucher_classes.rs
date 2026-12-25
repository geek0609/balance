//! Voucher classes: usual options of an entry under a name.
use crate::sharing::Cached as _;
use crate::{required, Error, Result, Store};
use rusqlite::{params, Connection};

pub(crate) const TABLES: &[&str] = &["voucher_classes"];

pub(crate) fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS voucher_classes(
            id INTEGER PRIMARY KEY,
            company_id INTEGER NOT NULL REFERENCES companies(id),
            name TEXT NOT NULL,
            name_key TEXT NOT NULL,
            command TEXT NOT NULL,
            options TEXT NOT NULL,
            UNIQUE(company_id, name_key)
        );",
    )?;
    Ok(())
}

#[derive(Debug, Clone)]
pub struct VoucherClass {
    pub id: i64,
    pub name: String,
    /// The command it is for, such as "invoice create".
    pub command: String,
    /// The options as typed.
    pub options: String,
}

impl Store {
    /// Save a class. One with the same name is replaced.
    pub fn save_voucher_class(
        &self,
        company: i64,
        name: &str,
        command: &str,
        options: &str,
    ) -> Result<i64> {
        let name = required(name, "Name of the class")?;
        let options = required(options, "Options of the class")?;
        Ok(self.conn.read_row(
            "INSERT INTO voucher_classes(company_id, name, name_key, command, options)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(company_id, name_key) DO UPDATE SET
                name = excluded.name, command = excluded.command, options = excluded.options
             RETURNING id",
            params![company, name, name.to_lowercase(), command, options],
            |r| r.get(0),
        )?)
    }

    pub fn voucher_classes(&self, company: i64) -> Result<Vec<VoucherClass>> {
        let mut statement = self.conn.prepare_cached(
            "SELECT id, name, command, options FROM voucher_classes
             WHERE company_id = ?1 ORDER BY name_key",
        )?;
        let rows = statement.query_map([company], |r| {
            Ok(VoucherClass {
                id: r.get(0)?,
                name: r.get(1)?,
                command: r.get(2)?,
                options: r.get(3)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn delete_voucher_class(&self, company: i64, id: i64) -> Result<()> {
        let gone = self.conn.change(
            "DELETE FROM voucher_classes WHERE company_id = ?1 AND id = ?2",
            [company, id],
        )?;
        if gone == 0 {
            return Err(Error::Validation("There is no such class".into()));
        }
        Ok(())
    }
}
