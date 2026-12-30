//! Taking back the last changes. Every change made in one go leaves a step with
//! the rows as they were before it. A step is only taken back while nothing
//! else has happened since, so the books return to exactly what they were. The
//! audit log keeps both the change and that it was taken back.
use crate::{
    sharing::Cached as _,
    tables::{Cell, ColumnKind as Column, ReportTable, RowStyle},
    Error, Result, Store,
};
use rusqlite::{
    hooks::Action, params, types::Value as Sql, Connection, OpenFlags, OptionalExtension,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    cell::{Cell as Slot, RefCell},
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::{Arc, Mutex},
};

/// Steps kept, and the most one step may hold.
const STEPS: i64 = 200;
const MOST_ROWS: usize = 20_000;
const MOST_TEXT: usize = 8 << 20;

pub(crate) fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS undo_steps(
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
            user TEXT NOT NULL,
            label TEXT NOT NULL,
            undone INTEGER NOT NULL CHECK(undone IN (0, 1)),
            audit_before INTEGER NOT NULL,
            audit_after INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS undo_rows(
            step_id INTEGER NOT NULL REFERENCES undo_steps(id),
            record TEXT NOT NULL,
            record_id INTEGER NOT NULL,
            before TEXT,
            after TEXT
        );
        CREATE INDEX IF NOT EXISTS undo_rows_step ON undo_rows(step_id);",
    )?;
    Ok(())
}

type Rows = BTreeSet<(String, i64)>;

/// What the store needs to notice changes.
#[derive(Default)]
pub(crate) struct Undo {
    /// The books as they were saved, read beside a change that is not yet.
    saved: RefCell<Option<Connection>>,
    label: RefCell<String>,
    /// Set while a step is taken back (true) or done again (false).
    replaying: Slot<Option<(bool, String)>>,
}

/// A change being watched.
pub(crate) struct Watch {
    rows: Arc<Mutex<Rows>>,
    audit: i64,
}

fn last_audit(conn: &Connection) -> rusqlite::Result<i64> {
    conn.query_row("SELECT COALESCE(MAX(id), 0) FROM audit_log", [], |r| {
        r.get(0)
    })
}

fn row(conn: &Connection, table: &str, id: i64) -> Result<Option<Value>> {
    let mut statement =
        conn.prepare_cached(&format!("SELECT * FROM \"{table}\" WHERE rowid = ?1"))?;
    let columns = statement.column_count();
    Ok(statement
        .query_row([id], |r| {
            (0..columns)
                .map(|index| {
                    Ok(match r.get(index)? {
                        Sql::Null => Value::Null,
                        Sql::Integer(number) => json!(number),
                        Sql::Text(text) => json!(text),
                        Sql::Real(number) => json!({ "real": number }),
                        Sql::Blob(bytes) => json!({"bytes": bytes.iter().map(|b| format!("{b:02x}")).collect::<String>()}),
                    })
                })
                .collect::<rusqlite::Result<Vec<_>>>()
        })
        .optional()?
        .map(Value::Array))
}

fn to_sql(value: &Value) -> Result<Sql> {
    Ok(match value {
        Value::Null => Sql::Null,
        Value::String(text) => Sql::Text(text.clone()),
        Value::Number(number) => Sql::Integer(number.as_i64().ok_or_else(damaged)?),
        Value::Object(object) => match (object.get("real"), object.get("bytes")) {
            (Some(number), _) => Sql::Real(number.as_f64().ok_or_else(damaged)?),
            (_, Some(Value::String(text))) => Sql::Blob(
                (0..text.len() / 2)
                    .map(|at| {
                        text.get(at * 2..at * 2 + 2)
                            .and_then(|pair| u8::from_str_radix(pair, 16).ok())
                            .ok_or_else(damaged)
                    })
                    .collect::<Result<_>>()?,
            ),
            _ => return Err(damaged()),
        },
        _ => return Err(damaged()),
    })
}

fn damaged() -> Error {
    Error::Validation("The record of this change cannot be read".into())
}

fn mark(value: Option<&Value>) -> Option<String> {
    value.map(|value| {
        let hash = Sha256::digest(value.to_string());
        hash.iter().map(|b| format!("{b:02x}")).collect()
    })
}

fn put(conn: &Connection, table: &str, id: i64, wanted: Option<&Value>) -> Result<()> {
    let Some(wanted) = wanted else {
        conn.prepare_cached(&format!("DELETE FROM \"{table}\" WHERE rowid = ?1"))?
            .execute([id])?;
        return Ok(());
    };
    let columns: Vec<String> = conn
        .prepare_cached(&format!("SELECT * FROM \"{table}\" LIMIT 0"))?
        .column_names()
        .iter()
        .map(|name| format!("\"{name}\""))
        .collect();
    let cells = wanted.as_array().ok_or_else(damaged)?;
    if cells.len() != columns.len() {
        return Err(Error::Validation(
            "This change is from an earlier version of the application".into(),
        ));
    }
    let mut values = cells.iter().map(to_sql).collect::<Result<Vec<_>>>()?;
    values.push(Sql::Integer(id));
    let set: Vec<String> = columns
        .iter()
        .enumerate()
        .map(|(at, name)| format!("{name} = ?{}", at + 1))
        .collect();
    let changed = conn
        .prepare_cached(&format!(
            "UPDATE \"{table}\" SET {} WHERE rowid = ?{}",
            set.join(", "),
            values.len()
        ))?
        .execute(rusqlite::params_from_iter(&values))?;
    if changed == 0 {
        let marks: Vec<String> = (1..=values.len()).map(|at| format!("?{at}")).collect();
        // Most tables name the row number id, and it can be given only once.
        let own = columns
            .iter()
            .zip(&values)
            .any(|(name, value)| name == "\"id\"" && *value == Sql::Integer(id));
        let (names, marks) = if own {
            values.pop();
            (columns.join(", "), marks[..marks.len() - 1].join(", "))
        } else {
            (format!("{}, rowid", columns.join(", ")), marks.join(", "))
        };
        conn.prepare_cached(&format!(
            "INSERT INTO \"{table}\"({names}) VALUES ({marks})"
        ))?
        .execute(rusqlite::params_from_iter(&values))?;
    }
    Ok(())
}

impl Store {
    /// Say what the change now being made is, for the list of changes.
    pub(crate) fn name_change(&self, label: &str) {
        *self.undo.label.borrow_mut() = label.chars().take(200).collect();
    }

    /// Forget the connection that shows the books as saved, as when their
    /// passphrase changes.
    pub(crate) fn forget_saved(&self) {
        self.undo.saved.borrow_mut().take();
    }

    /// Start noticing changes. Call it before a transaction begins.
    pub(crate) fn watch(&self) -> Option<Watch> {
        self.undo.label.borrow_mut().clear();
        self.undo.replaying.take();
        let path = self.conn.path().filter(|path| !path.is_empty())?.to_owned();
        if self.undo.saved.borrow().is_none() {
            let conn = crate::encryption::open(
                Path::new(&path),
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )
            .ok()?;
            *self.undo.saved.borrow_mut() = Some(conn);
        }
        let rows = Arc::new(Mutex::new(Rows::new()));
        let seen = rows.clone();
        self.conn.update_hook(Some(
            move |_: Action, database: &str, table: &str, id: i64| {
                if database != "main"
                    || matches!(table, "audit_log" | "undo_steps" | "undo_rows")
                    || table.starts_with("sqlite_")
                {
                    return;
                }
                if let Ok(mut rows) = seen.lock() {
                    if rows.len() <= MOST_ROWS {
                        rows.insert((table.to_owned(), id));
                    }
                }
            },
        ));
        Some(Watch {
            rows,
            audit: last_audit(&self.conn).unwrap_or(-1),
        })
    }

    pub(crate) fn stop_watching(&self) {
        self.conn.update_hook(None::<fn(Action, &str, &str, i64)>);
    }

    /// Keep the step just before it is saved.
    pub(crate) fn record_change(&mut self, watch: &Watch) -> Result<()> {
        let rows = std::mem::take(&mut *watch.rows.lock().unwrap_or_else(|e| e.into_inner()));
        if rows.is_empty() {
            return Ok(());
        }
        let replaying = self.undo.replaying.take();
        let label = std::mem::take(&mut *self.undo.label.borrow_mut());
        let user = self.signed_in().map_or_else(String::new, |user| user.name);
        self.unrestricted(|store| {
            let conn = &store.conn;
            let step = store.changed_rows(&rows);
            // Users and what cannot be read back end the list.
            let Some(step) = step.filter(|_| !rows.iter().any(|(table, _)| table == "users"))
            else {
                conn.execute_batch("DELETE FROM undo_rows; DELETE FROM undo_steps;")?;
                return Ok(());
            };
            if step.is_empty() {
                return Ok(());
            }
            if replaying.is_none() {
                conn.execute_batch(
                    "DELETE FROM undo_rows WHERE step_id IN (SELECT id FROM undo_steps WHERE undone = 1);
                     DELETE FROM undo_steps WHERE undone = 1;",
                )?;
            }
            let (undone, label) = match replaying {
                Some((undone, label)) => (undone, label),
                None if label.is_empty() => (false, "Change".into()),
                None => (false, label),
            };
            conn.change(
                "INSERT INTO undo_steps(user, label, undone, audit_before, audit_after) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![user, label, undone, watch.audit, last_audit(conn)?],
            )?;
            let id = conn.last_insert_rowid();
            for ((table, row), before, after) in step {
                conn.change(
                    "INSERT INTO undo_rows(step_id, record, record_id, before, after) VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![id, table, row, before.map(|value| value.to_string()), after],
                )?;
            }
            conn.change("DELETE FROM undo_rows WHERE step_id <= ?1", [id - STEPS])?;
            conn.change("DELETE FROM undo_steps WHERE id <= ?1", [id - STEPS])?;
            Ok(())
        })
    }

    /// The rows that differ from the saved books, unless they are too many.
    #[allow(clippy::type_complexity)]
    fn changed_rows(
        &self,
        rows: &Rows,
    ) -> Option<Vec<((String, i64), Option<Value>, Option<String>)>> {
        if rows.len() > MOST_ROWS {
            return None;
        }
        let saved = self.undo.saved.borrow();
        let saved = saved.as_ref()?;
        let mut size = 0;
        let mut step = Vec::new();
        for (table, id) in rows {
            let before = row(saved, table, *id).ok()?;
            let after = row(&self.conn, table, *id).ok()?;
            if before != after {
                size += before.as_ref().map_or(0, |value| value.to_string().len());
                if size > MOST_TEXT {
                    return None;
                }
                step.push(((table.clone(), *id), before, mark(after.as_ref())));
            }
        }
        Some(step)
    }

    /// Take back the last change, or do the last one taken back again. Returns
    /// what it was.
    pub fn undo(&mut self, again: bool) -> Result<String> {
        let nothing = if again {
            "Nothing was undone that could be done again"
        } else {
            "There is nothing to undo"
        };
        let (id, user, label, before, after) = self
            .conn
            .read_row(
                "SELECT id, user, label, audit_before, audit_after FROM undo_steps WHERE undone = ?1 ORDER BY id DESC LIMIT 1",
                [again],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, i64>(4)?,
                    ))
                },
            )
            .optional()?
            .ok_or_else(|| Error::Validation(nothing.into()))?;
        let mine = self.signed_in();
        if mine.is_some_and(|me| me.name != user) {
            return Err(Error::Validation(format!(
                "The last change was made by {user}: {label}. Only they can take it back this way"
            )));
        }
        let moved = || {
            Error::Validation(format!(
                "The books were changed since \"{label}\", so it cannot be taken back this way. Alter or delete the entry instead"
            ))
        };
        if last_audit(&self.conn)? != after {
            return Err(moved());
        }
        let mut rows: BTreeMap<(String, i64), Option<Value>> = BTreeMap::new();
        for (table, row_id, text, mark_then) in self
            .conn
            .prepare("SELECT record, record_id, before, after FROM undo_rows WHERE step_id = ?1")?
            .query_map([id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
        {
            if mark(row(&self.conn, &table, row_id)?.as_ref()) != mark_then {
                return Err(moved());
            }
            let wanted = text
                .map(|text| serde_json::from_str(&text).map_err(|_| damaged()))
                .transpose()?;
            rows.insert((table, row_id), wanted);
        }
        let label_kept = label.clone();
        let tx = self.conn.transaction()?;
        tx.execute_batch("PRAGMA defer_foreign_keys = ON;")?;
        // Triggers may add rows of their own, so what differs is put right
        // once more.
        for removing in [true, false, true, false] {
            for ((table, row_id), wanted) in &rows {
                if wanted.is_none() == removing && row(&tx, table, *row_id)? != *wanted {
                    put(&tx, table, *row_id, wanted.as_ref())?;
                }
            }
        }
        for ((table, row_id), wanted) in &rows {
            if row(&tx, table, *row_id)? != *wanted {
                return Err(moved());
            }
        }
        tx.commit()?;
        self.undo.replaying.set(Some((!again, label_kept)));
        self.unrestricted(|store| {
            let now = last_audit(&store.conn)?;
            store
                .conn
                .change("DELETE FROM undo_rows WHERE step_id = ?1", [id])?;
            store
                .conn
                .change("DELETE FROM undo_steps WHERE id = ?1", [id])?;
            // The books are now what they were when the step before was done.
            store.conn.change(
                "UPDATE undo_steps SET audit_after = ?2 WHERE audit_after = ?1",
                [before, now],
            )?;
            Ok(())
        })?;
        Ok(label)
    }

    /// The changes that can be taken back, newest first.
    pub fn undo_table(&self) -> Result<ReportTable> {
        let mut table = ReportTable::new(
            "Changes to undo",
            "",
            "",
            &[
                ("Time (UTC)", Column::Text),
                ("User", Column::Text),
                ("Change", Column::Text),
                ("State", Column::Text),
            ],
        );
        let mut statement = self.conn.prepare_cached(
            "SELECT at, user, label, undone FROM undo_steps ORDER BY undone DESC, id DESC",
        )?;
        let mut rows = statement.query([])?;
        while let Some(r) = rows.next()? {
            let undone: bool = r.get(3)?;
            let cells: Vec<Cell> = vec![
                r.get::<_, String>(0)?.into(),
                r.get::<_, String>(1)?.into(),
                r.get::<_, String>(2)?.into(),
                if undone { "Undone" } else { "Done" }.into(),
            ];
            table.push_styled(cells, RowStyle::Normal, 0, None);
        }
        Ok(table)
    }
}
