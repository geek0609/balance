//! Several people and programs using the same books at once.
//!
//! SQLite locks the file for the moment of each save, also on a shared folder.
//! Writers wait for each other instead of failing, and a turn is held over a
//! whole command, so that two people do not get the same voucher number.
use crate::{Error, Result, Store};
use rusqlite::{Connection, Transaction, TransactionBehavior};
use std::{
    fs::{File, OpenOptions, TryLockError},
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
pub(crate) fn snapshot(conn: &Connection) -> Result<Transaction<'_>> {
    Ok(Transaction::new_unchecked(
        conn,
        TransactionBehavior::Deferred,
    )?)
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
