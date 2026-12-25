//! Bills, contracts and other files kept with a voucher, inside the books.
use crate::sharing::Cached as _;
use crate::{
    tables::{ColumnKind as Column, ReportTable, RowStyle},
    Error, Result, Store,
};
use rusqlite::{params, Connection, OptionalExtension};

pub(crate) const TABLES: &[&str] = &["attachments"];
const LARGEST: usize = 20 * 1024 * 1024;

pub(crate) fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS attachments(
            id INTEGER PRIMARY KEY,
            company_id INTEGER NOT NULL REFERENCES companies(id),
            voucher_id INTEGER NOT NULL REFERENCES vouchers(id),
            name TEXT NOT NULL,
            added_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
            size INTEGER NOT NULL,
            content BLOB NOT NULL
        );
        CREATE INDEX IF NOT EXISTS attachments_voucher ON attachments(voucher_id);",
    )?;
    Ok(())
}

impl Store {
    pub fn attach_file(
        &mut self,
        company: i64,
        voucher: i64,
        name: &str,
        content: &[u8],
    ) -> Result<i64> {
        let name = crate::required(name, "File name")?;
        if content.is_empty() || content.len() > LARGEST {
            return Err(Error::Validation(
                "Attach a file of up to 20 MB that is not empty".into(),
            ));
        }
        let added = self.conn.change(
            "INSERT INTO attachments(company_id, voucher_id, name, size, content)
             SELECT company_id, id, ?3, ?4, ?5 FROM vouchers WHERE company_id = ?1 AND id = ?2",
            params![company, voucher, name, content.len() as i64, content],
        )?;
        if added == 0 {
            return Err(Error::Validation("There is no such voucher".into()));
        }
        Ok(self.conn.last_insert_rowid())
    }

    /// The name and content of an attached file.
    pub fn attached_file(&self, company: i64, id: i64) -> Result<(String, Vec<u8>)> {
        self.conn
            .read_row(
                "SELECT name, content FROM attachments WHERE company_id = ?1 AND id = ?2",
                params![company, id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
            .ok_or_else(|| Error::Validation("There is no such attachment".into()))
    }

    pub fn detach_file(&mut self, company: i64, id: i64) -> Result<()> {
        self.attached_file(company, id)?;
        self.conn.change(
            "DELETE FROM attachments WHERE company_id = ?1 AND id = ?2",
            params![company, id],
        )?;
        Ok(())
    }

    pub fn attachment_table(&self, company: i64, voucher: Option<i64>) -> Result<ReportTable> {
        let mut table = ReportTable::new(
            "Attachments",
            &self.company_name(company)?,
            "",
            &[
                ("Id", Column::Count),
                ("Date", Column::Date),
                ("Voucher", Column::Text),
                ("File", Column::Text),
                ("Size in KB", Column::Count),
                ("Added", Column::Text),
            ],
        );
        let mut statement = self.conn.prepare(
            "SELECT a.id, v.date, v.kind || ' ' || v.reference, a.name, (a.size + 1023) / 1024, a.added_at, v.id
             FROM attachments a JOIN vouchers v ON v.id = a.voucher_id
             WHERE a.company_id = ?1 AND (?2 IS NULL OR v.id = ?2) ORDER BY v.date, a.id",
        )?;
        let mut rows = statement.query(params![company, voucher])?;
        while let Some(r) = rows.next()? {
            table.push_styled(
                vec![
                    r.get::<_, i64>(0)?.into(),
                    r.get::<_, String>(1)?.into(),
                    r.get::<_, String>(2)?.into(),
                    r.get::<_, String>(3)?.into(),
                    r.get::<_, i64>(4)?.into(),
                    r.get::<_, String>(5)?.into(),
                ],
                RowStyle::Normal,
                0,
                Some(r.get(6)?),
            );
        }
        Ok(table)
    }
}
