//! Taking a whole company out of the books, such as one made to try things.
use crate::{access::Role, Error, Result, Store};
use rusqlite::params;

/// What the audit log and the undo history say stays.
const KEPT: &[&str] = &["audit_log", "undo_steps", "undo_rows", "companies"];

impl Store {
    pub fn company_vouchers(&self, company: i64) -> Result<i64> {
        Ok(self.conn.query_row(
            "SELECT COUNT(*) FROM vouchers WHERE company_id = ?1",
            [company],
            |r| r.get(0),
        )?)
    }

    /// Delete a company with everything in it. Gives how many vouchers went.
    pub fn delete_company(&mut self, company: i64) -> Result<i64> {
        if self.has_users()? && self.signed_in().map(|user| user.role) != Some(Role::Owner) {
            return Err(Error::Validation(
                "Only an owner can delete a company".into(),
            ));
        }
        if self.period_lock(company)?.is_some() {
            return Err(Error::Validation(
                "The company has a locked period. Remove the lock with company lock first".into(),
            ));
        }
        self.as_one(true, |store| store.take_out(company))
    }

    fn take_out(&mut self, company: i64) -> Result<i64> {
        let conn = &self.conn;
        let vouchers = self.company_vouchers(company)?;
        let tables: Vec<String> = conn
            .prepare(
                "SELECT m.name FROM sqlite_master m JOIN pragma_table_info(m.name) c
                 WHERE m.type = 'table' AND c.name = 'company_id' ORDER BY m.name",
            )?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        // The links are checked together at the end, so the order is free.
        conn.execute_batch("PRAGMA defer_foreign_keys = ON;")?;
        for table in tables
            .iter()
            .filter(|table| !KEPT.contains(&table.as_str()))
        {
            conn.execute(
                &format!("DELETE FROM \"{table}\" WHERE company_id = ?1"),
                [company],
            )?;
        }
        conn.execute("DELETE FROM companies WHERE id = ?1", [company])?;
        // Lines and the like that only name a row that is gone.
        loop {
            let mut left: Vec<(String, i64)> = conn
                .prepare("PRAGMA foreign_key_check")?
                .query_map([], |r| {
                    Ok((r.get(0)?, r.get::<_, Option<i64>>(1)?.unwrap_or(-1)))
                })?
                .collect::<rusqlite::Result<_>>()?;
            if left.is_empty() {
                break;
            }
            left.sort();
            left.dedup();
            let mut gone = 0;
            for (table, row) in left {
                gone += conn.execute(
                    &format!("DELETE FROM \"{table}\" WHERE rowid = ?1"),
                    params![row],
                )?;
            }
            if gone == 0 {
                return Err(Error::Validation(
                    "Parts of the company could not be deleted".into(),
                ));
            }
        }
        Ok(vouchers)
    }
}
