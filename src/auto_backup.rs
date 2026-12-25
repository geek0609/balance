//! Backups made on their own, and how long they are kept.
use crate::sharing::Cached as _;
use crate::{check_database_signature, snapshot_to, Error, Result, Store};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use std::{
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

pub(crate) const TABLES: &[&str] = &["settings"];

pub(crate) fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS settings(
            name TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );",
    )?;
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupPlan {
    /// Empty for a folder named Backups beside the database.
    pub folder: String,
    /// Days between backups. Zero turns them off.
    pub days: u32,
    /// Older backups beyond this many are deleted.
    pub keep: u32,
}

impl Default for BackupPlan {
    fn default() -> Self {
        Self {
            folder: String::new(),
            days: 1,
            keep: 30,
        }
    }
}

impl BackupPlan {
    pub fn folder_for(&self, database: &Path) -> PathBuf {
        if self.folder.trim().is_empty() {
            database.with_file_name("Backups")
        } else {
            self.folder.trim().into()
        }
    }
}

impl Store {
    fn save_setting(&self, name: &str, value: &str) -> Result<()> {
        self.conn.change(
            "INSERT INTO settings(name, value) VALUES (?1, ?2)
             ON CONFLICT(name) DO UPDATE SET value = excluded.value",
            params![name, value],
        )?;
        Ok(())
    }

    pub fn backup_plan(&self) -> Result<BackupPlan> {
        read_plan(&self.conn)
    }

    pub fn set_backup_plan(&mut self, plan: &BackupPlan) -> Result<()> {
        let folder = plan.folder.trim();
        if !folder.is_empty() && !Path::new(folder).is_absolute() {
            return Err(Error::Validation(
                "Give the full path of the backup folder".into(),
            ));
        }
        if plan.keep == 0 {
            return Err(Error::Validation("Keep at least one backup".into()));
        }
        self.save_setting("backup_folder", folder)?;
        self.save_setting("backup_days", &plan.days.to_string())?;
        self.save_setting("backup_keep", &plan.keep.to_string())
    }
}

fn read_plan(conn: &Connection) -> Result<BackupPlan> {
    let setting = |name: &str| {
        conn.read_row("SELECT value FROM settings WHERE name = ?1", [name], |r| {
            r.get::<_, String>(0)
        })
        .optional()
    };
    let number = |name: &str, usual: u32| -> Result<u32> {
        Ok(setting(name)?
            .and_then(|text| text.parse().ok())
            .unwrap_or(usual))
    };
    let usual = BackupPlan::default();
    Ok(BackupPlan {
        folder: setting("backup_folder")?.unwrap_or_default(),
        days: number("backup_days", usual.days)?,
        keep: number("backup_keep", usual.keep)?.max(1),
    })
}

/// Backups of a database in a folder, newest first.
pub fn kept_backups(database: &Path, plan: &BackupPlan) -> Vec<(PathBuf, SystemTime)> {
    let prefix = format!("{}-", stem(database));
    let mut found: Vec<_> = std::fs::read_dir(plan.folder_for(database))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| {
            // Only names this module gives, so that nothing else is deleted.
            entry
                .file_name()
                .to_string_lossy()
                .strip_prefix(&prefix)
                .and_then(|rest| rest.strip_suffix(".db"))
                .is_some_and(|stamp| {
                    stamp.len() == 15
                        && stamp.char_indices().all(|(at, c)| {
                            if at == 8 {
                                c == '-'
                            } else {
                                c.is_ascii_digit()
                            }
                        })
                })
        })
        .filter_map(|entry| Some((entry.path(), entry.metadata().ok()?.modified().ok()?)))
        .collect();
    // The names hold the time, and copying a folder changes file times.
    found.sort_by(|a, b| b.0.file_name().cmp(&a.0.file_name()));
    found
}

fn stem(database: &Path) -> String {
    database
        .file_stem()
        .map_or_else(|| "balance".into(), |s| s.to_string_lossy().into_owned())
}

/// Make a backup when the last one is old enough, or always when `now` is
/// set, and delete the ones beyond the number to keep. It opens the database
/// itself, so it can run beside the work.
pub fn backup_if_due(database: &Path, now: bool) -> Result<Option<PathBuf>> {
    let conn = crate::encryption::open(
        database,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(Duration::from_secs(20))?;
    check_database_signature(&conn)?;
    let plan = &read_plan(&conn)?;
    let before = kept_backups(database, plan);
    let day = Duration::from_secs(24 * 60 * 60);
    let due = plan.days > 0
        && before.first().is_none_or(|(_, made)| {
            // An hour early is fine for books opened every morning.
            made.elapsed()
                .is_ok_and(|age| age + day / 24 >= day * plan.days)
        });
    if !due && !now {
        return Ok(None);
    }
    let failed = |what: &str, e: std::io::Error| Error::Validation(format!("{what}: {e}"));
    let folder = plan.folder_for(database);
    std::fs::create_dir_all(&folder).map_err(|e| failed("Cannot create the backup folder", e))?;
    let stamp: String = conn.read_row(
        "SELECT strftime('%Y%m%d-%H%M%S', 'now', 'localtime')",
        [],
        |r| r.get(0),
    )?;
    let target = folder.join(format!("{}-{stamp}.db", stem(database)));
    let partial = folder.join(format!("{}-{stamp}.partial", stem(database)));
    // A backup cut short must not look like a good one.
    let made = snapshot_to(&conn, &partial).and_then(|()| {
        std::fs::rename(&partial, &target).map_err(|e| failed("Cannot save the backup", e))
    });
    if let Err(error) = made {
        let _ = std::fs::remove_file(&partial);
        return Err(error);
    }
    for (old, _) in kept_backups(database, plan)
        .into_iter()
        .skip(plan.keep as usize)
    {
        let _ = std::fs::remove_file(old);
    }
    Ok(Some(target))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backups_are_made_when_due_and_old_ones_go() {
        let folder = std::env::temp_dir().join(format!("balance-auto-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let database = folder.join("books.db");
        let mut store = Store::open(&database).unwrap();
        store.create_company("Kept").unwrap();
        let mut plan = store.backup_plan().unwrap();
        assert_eq!(plan, BackupPlan::default());
        plan.keep = 2;
        store.set_backup_plan(&plan).unwrap();
        assert_eq!(store.backup_plan().unwrap(), plan);
        let made = backup_if_due(&database, false).unwrap().unwrap();
        assert!(Store::open_existing(&made).unwrap().companies().unwrap()[0].name == "Kept");
        assert_eq!(backup_if_due(&database, false).unwrap(), None);
        let backups = folder.join("Backups");
        for name in [
            "books-20200101-000000.db",
            "books-20200102-000000.db",
            "books-mine.db",
        ] {
            std::fs::write(backups.join(name), "old").unwrap();
        }
        std::thread::sleep(Duration::from_millis(1100));
        backup_if_due(&database, true).unwrap().unwrap();
        assert_eq!(kept_backups(&database, &plan).len(), 2);
        assert!(!backups.join("books-20200102-000000.db").exists());
        assert!(backups.join("books-mine.db").exists());
        drop(store);
        let _ = std::fs::remove_dir_all(folder);
    }
}
