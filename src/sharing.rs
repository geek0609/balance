//! Several people and programs using the same books at once.
//!
//! SQLite locks the file for the moment of each save, also on a shared folder.
//! Writers wait for each other instead of failing, and a turn is held over a
//! whole command, so that two people do not get the same voucher number.
use crate::{Error, Result, Store};
use rusqlite::{Connection, Params, Row, TransactionBehavior};
use std::{
    fs::{File, OpenOptions, TryLockError},
    ops::{Deref, DerefMut},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const PATIENCE: Duration = Duration::from_secs(20);
pub(crate) const BUSY_MESSAGE: &str =
    "Someone else is saving in these books. Nothing was changed. Try again in a moment";

pub(crate) fn connect(conn: &mut Connection) -> Result<()> {
    conn.busy_timeout(PATIENCE)?;
    // Keep a long import in memory until it is saved, so others can still read.
    conn.execute_batch("PRAGMA cache_spill = OFF;")?;
    // A transaction that only finds out while writing that someone else got
    // there first cannot wait, so writers queue at the start.
    conn.set_transaction_behavior(TransactionBehavior::Immediate);
    Ok(())
}

/// One consistent view of the books, without keeping writers out.
pub(crate) fn snapshot(conn: &Connection) -> Result<Work<'_>> {
    Ok(Work::begin(conn, "BEGIN DEFERRED")?)
}

/// The connection of a store. Its transactions fit inside each other, so that
/// many changes can be saved, or undone, as one.
pub(crate) struct Books(Connection);

impl From<Connection> for Books {
    fn from(conn: Connection) -> Self {
        Self(conn)
    }
}
#[cfg(test)]
impl From<Books> for Connection {
    fn from(books: Books) -> Self {
        books.0
    }
}
impl Deref for Books {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        &self.0
    }
}
impl DerefMut for Books {
    fn deref_mut(&mut self) -> &mut Connection {
        &mut self.0
    }
}
impl Books {
    pub fn transaction(&mut self) -> rusqlite::Result<Work<'_>> {
        self.unchecked_transaction()
    }
    /// Everything that changes the books waits for its turn at the start.
    pub fn transaction_with_behavior(
        &mut self,
        _: TransactionBehavior,
    ) -> rusqlite::Result<Work<'_>> {
        self.unchecked_transaction()
    }
    pub fn unchecked_transaction(&self) -> rusqlite::Result<Work<'_>> {
        Work::begin(&self.0, "BEGIN IMMEDIATE")
    }
}

/// Statements that are kept ready. Preparing one takes longer than running it,
/// as the views and the audit log are part of it.
pub(crate) trait Cached {
    fn read_row<T>(
        &self,
        sql: &str,
        values: impl Params,
        read: impl FnOnce(&Row<'_>) -> rusqlite::Result<T>,
    ) -> rusqlite::Result<T>;
    fn change(&self, sql: &str, values: impl Params) -> rusqlite::Result<usize>;
}

impl Cached for Connection {
    fn read_row<T>(
        &self,
        sql: &str,
        values: impl Params,
        read: impl FnOnce(&Row<'_>) -> rusqlite::Result<T>,
    ) -> rusqlite::Result<T> {
        self.prepare_cached(sql)?.query_row(values, read)
    }
    fn change(&self, sql: &str, values: impl Params) -> rusqlite::Result<usize> {
        self.prepare_cached(sql)?.execute(values)
    }
}

/// A transaction, or a part of the one that is open already. Dropping it
/// without a commit undoes it.
#[must_use]
pub(crate) struct Work<'a> {
    conn: &'a Connection,
    part: bool,
    open: bool,
}

impl<'a> Work<'a> {
    fn begin(conn: &'a Connection, start: &str) -> rusqlite::Result<Self> {
        let part = !conn.is_autocommit();
        conn.execute_batch(if part { "SAVEPOINT work" } else { start })?;
        Ok(Self {
            conn,
            part,
            open: true,
        })
    }
    pub fn commit(mut self) -> rusqlite::Result<()> {
        self.conn
            .execute_batch(if self.part { "RELEASE work" } else { "COMMIT" })?;
        self.open = false;
        Ok(())
    }
    pub fn rollback(mut self) -> rusqlite::Result<()> {
        self.open = false;
        self.undo()
    }
    fn undo(&self) -> rusqlite::Result<()> {
        if self.conn.is_autocommit() {
            // A full disk and similar failures undo everything themselves.
            return Ok(());
        }
        self.conn.execute_batch(if self.part {
            "ROLLBACK TO work; RELEASE work"
        } else {
            "ROLLBACK"
        })
    }
}
impl Deref for Work<'_> {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        self.conn
    }
}
impl Drop for Work<'_> {
    fn drop(&mut self) {
        if self.open {
            let _ = self.undo();
        }
    }
}

/// The right to change the books. Others wait until it is dropped.
#[must_use]
pub struct Turn(#[allow(dead_code)] File);

fn turn_file(database: &Path) -> PathBuf {
    let mut name = database.as_os_str().to_owned();
    name.push(".lock");
    name.into()
}

pub fn take_turn(database: &Path) -> Result<Turn> {
    wait_for_turn(database, PATIENCE)
}

fn wait_for_turn(database: &Path, patience: Duration) -> Result<Turn> {
    let failed = |e: std::io::Error| Error::Validation(format!("Cannot lock the books: {e}"));
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(turn_file(database))
        .map_err(failed)?;
    let start = Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(Turn(file)),
            Err(TryLockError::Error(e)) => return Err(failed(e)),
            Err(TryLockError::WouldBlock) if start.elapsed() < patience => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(TryLockError::WouldBlock) => {
                return Err(Error::Validation(BUSY_MESSAGE.into()));
            }
        }
    }
}

impl Store {
    /// Do all the work in one transaction. It is undone when it fails, and
    /// also when it is not to be kept.
    pub(crate) fn as_one<T, E: From<Error>>(
        &mut self,
        keep: bool,
        work: impl FnOnce(&mut Self) -> std::result::Result<T, E>,
    ) -> std::result::Result<T, E> {
        let wrap = |e: rusqlite::Error| E::from(e.into());
        if !self.conn.is_autocommit() {
            return work(self);
        }
        let user = self.signed_in();
        // Looking at the saved books must not wait for this transaction.
        let watch = if keep { self.watch() } else { None };
        if let Err(error) = self.conn.execute_batch("BEGIN IMMEDIATE") {
            self.stop_watching();
            return Err(wrap(error));
        }
        let since = self.audit_position();
        let mut result = work(self);
        self.stop_watching();
        if result.is_ok() {
            if let Err(error) = since.and_then(|since| self.enforce(since)) {
                result = Err(E::from(error));
            }
        }
        if let (Ok(_), Some(watch)) = (&result, &watch) {
            if let Err(error) = self.record_change(watch) {
                result = Err(E::from(error));
            }
        }
        let saved = match &result {
            Ok(_) if keep => self.conn.execute_batch("COMMIT").map_err(wrap),
            _ => Ok(()),
        };
        if !self.conn.is_autocommit() {
            self.conn.execute_batch("ROLLBACK").map_err(wrap)?;
            // The first user signs in on being created.
            self.return_to(user);
        }
        saved.and(result)
    }

    /// While this is held, everything is read from one moment. It also saves
    /// a file lock for each small query.
    pub fn steady(&self) -> Result<impl Sized + '_> {
        let free = self.conn.is_autocommit();
        free.then(|| snapshot(&self.conn)).transpose()
    }

    /// Read everything from one moment, however long it takes.
    pub(crate) fn at_once<T, E: From<Error>>(
        &mut self,
        work: impl FnOnce(&mut Self) -> std::result::Result<T, E>,
    ) -> std::result::Result<T, E> {
        let wrap = |e: rusqlite::Error| E::from(e.into());
        if !self.conn.is_autocommit() {
            return work(self);
        }
        self.conn.execute_batch("BEGIN DEFERRED").map_err(wrap)?;
        let result = work(self);
        if !self.conn.is_autocommit() {
            self.conn
                .execute_batch(if result.is_ok() { "COMMIT" } else { "ROLLBACK" })
                .map_err(wrap)?;
        }
        result
    }

    /// Changes when someone else has saved something.
    pub fn data_version(&self) -> Result<i64> {
        Ok(self
            .conn
            .pragma_query_value(None, "data_version", |r| r.get(0))?)
    }

    /// Rows changed through this connection since it was opened.
    pub fn changes_made(&self) -> u64 {
        self.conn.total_changes()
    }

    /// How often a voucher has been altered. An editor compares it before
    /// saving, so that it does not undo what someone else changed meanwhile.
    pub fn alterations(&self, company: i64, voucher: i64) -> Result<i64> {
        Ok(self.conn.query_row(
            "SELECT COUNT(*) FROM voucher_revisions WHERE company_id = ?1 AND voucher_id = ?2",
            [company, voucher],
            |r| r.get(0),
        )?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turns_are_taken_one_at_a_time() {
        let path = std::env::temp_dir().join(format!("balance-turn-{}.db", std::process::id()));
        let first = take_turn(&path).unwrap();
        let refused = wait_for_turn(&path, Duration::from_millis(50));
        assert_eq!(refused.err().unwrap().to_string(), BUSY_MESSAGE);
        drop(first);
        drop(wait_for_turn(&path, Duration::from_millis(50)).unwrap());
        std::fs::remove_file(turn_file(&path)).unwrap();
    }

    #[test]
    fn work_fits_inside_other_work() {
        let mut store = Store::memory().unwrap();
        let names = |store: &Store| -> Vec<String> {
            let companies = store.companies().unwrap();
            companies.into_iter().map(|c| c.name).collect()
        };
        // Tried out and undone, although each part was committed.
        store
            .as_one(false, |store| store.create_company("Tried"))
            .unwrap();
        assert!(names(&store).is_empty());
        // A part that fails takes only itself along.
        store
            .as_one(true, |store| {
                store.create_company("Kept")?;
                assert!(store.create_company("Kept").is_err());
                store.create_company("Also kept")
            })
            .unwrap();
        assert_eq!(names(&store), ["Also kept", "Kept"]);
        let failed: Result<()> = store.as_one(true, |store| {
            store.create_company("Lost")?;
            Err(Error::Validation("Stop".into()))
        });
        assert!(failed.is_err());
        assert_eq!(names(&store).len(), 2);
    }

    #[test]
    fn two_people_can_save_in_the_same_file() {
        let path = std::env::temp_dir().join(format!("balance-shared-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let first = Store::open(&path).unwrap();
        let company = first.create_company("Shared").unwrap();
        let before = first.data_version().unwrap();
        let workers: Vec<_> = (0..4)
            .map(|worker| {
                let path = path.clone();
                std::thread::spawn(move || {
                    let store = Store::open_existing(&path).unwrap();
                    for n in 0..10 {
                        let name = format!("Item {worker}-{n}");
                        store.create_stock_item(company, &name, "Nos").unwrap();
                    }
                })
            })
            .collect();
        for worker in workers {
            worker.join().unwrap();
        }
        assert_eq!(first.stock_items(company).unwrap().len(), 40);
        assert_ne!(first.data_version().unwrap(), before);
        drop(first);
        std::fs::remove_file(&path).unwrap();
    }
}
