//! Books that only open with a passphrase. SQLCipher encrypts every page of the
//! file, and copies of it, such as backups, keep the passphrase.
use crate::sharing::Cached as _;
use crate::{access::Role, check_database_integrity, Error, Result, Store};
use rusqlite::{params, Connection, ErrorCode, OpenFlags};
use std::{fs::File, io::Read, path::Path, sync::Mutex};

const SHORTEST: usize = 8;
const LOCKED: &str = "These books are encrypted. Set BALANCE_PASSPHRASE to their passphrase";
const WRONG: &str = "The passphrase does not open these books";

/// Passphrases given since the program started, newest last. Backups may still
/// have an earlier one.
static GIVEN: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Try this passphrase, too, for encrypted books.
pub fn give_passphrase(passphrase: &str) {
    let mut given = GIVEN.lock().unwrap_or_else(|e| e.into_inner());
    given.retain(|one| one != passphrase);
    given.push(passphrase.to_owned());
}

/// Whether the file has contents that do not start like an open database.
pub fn is_encrypted(path: &Path) -> bool {
    let mut start = [0; 16];
    File::open(path)
        .and_then(|mut file| file.read_exact(&mut start))
        .is_ok_and(|()| &start != b"SQLite format 3\0")
}

fn unlock(conn: &Connection, passphrase: &str) -> Result<bool> {
    // Builds without encryption ignore the passphrase, which must not go unnoticed.
    supported(conn)?;
    conn.pragma_update(None, "key", passphrase)?;
    match conn.read_row("SELECT COUNT(*) FROM sqlite_master", [], |r| {
        r.get::<_, i64>(0)
    }) {
        Ok(_) => Ok(true),
        Err(e) if e.sqlite_error_code() == Some(ErrorCode::NotADatabase) => Ok(false),
        Err(e) => Err(e.into()),
    }
}

fn supported(conn: &Connection) -> Result<()> {
    conn.query_row("PRAGMA cipher_version", [], |r| r.get::<_, String>(0))
        .map(|_| ())
        .map_err(|_| Error::Validation("Encrypted books only work on Windows for now".into()))
}

/// Open a database file, with one of the passphrases given when it needs one.
pub(crate) fn open(path: &Path, flags: OpenFlags) -> Result<Connection> {
    if !is_encrypted(path) {
        return Ok(Connection::open_with_flags(path, flags)?);
    }
    let given = GIVEN.lock().unwrap_or_else(|e| e.into_inner()).clone();
    for passphrase in given.iter().rev() {
        let conn = Connection::open_with_flags(path, flags)?;
        if unlock(&conn, passphrase)? {
            return Ok(conn);
        }
    }
    Err(Error::Validation(
        if given.is_empty() { LOCKED } else { WRONG }.into(),
    ))
}

impl Store {
    /// Encrypt the books with a passphrase, change it, or remove it. The file
    /// is replaced once a checked copy is complete.
    pub fn set_passphrase(&mut self, passphrase: Option<&str>) -> Result<()> {
        let fail = |text: &str| Err(Error::Validation(text.into()));
        let user = self.signed_in();
        if self.has_users()? && user.as_ref().is_none_or(|user| user.role != Role::Owner) {
            return fail("Only an owner can change the encryption of the books");
        }
        if passphrase.is_some_and(|text| text.chars().count() < SHORTEST) {
            return fail("Use a passphrase of at least 8 characters");
        }
        supported(&self.conn)?;
        let path = match self.conn.path() {
            Some(path) if !path.is_empty() && self.conn.is_autocommit() => {
                std::path::PathBuf::from(path)
            }
            _ => return fail("These books are not in a file of their own"),
        };
        if passphrase.is_none() && !is_encrypted(&path) {
            return fail("These books are not encrypted");
        }
        // The file can only be replaced while nobody has it open.
        self.forget_saved();
        self.conn = Connection::open_in_memory()?.into();
        let replaced = replace(&path, passphrase);
        if let (Ok(()), Some(passphrase)) = (&replaced, passphrase) {
            give_passphrase(passphrase);
        }
        *self = Self::open(&path)?;
        self.resume(user);
        replaced
    }
}

fn replace(path: &Path, passphrase: Option<&str>) -> Result<()> {
    let mut partial = path.as_os_str().to_owned();
    partial.push(".partial");
    let partial = Path::new(&partial);
    let failed = |e: std::io::Error| {
        Error::Validation(format!(
            "The books were not changed, because their file cannot be replaced. Close them everywhere else first. {e}"
        ))
    };
    if partial.exists() {
        std::fs::remove_file(partial).map_err(failed)?;
    }
    let made = write_copy(path, partial, passphrase)
        .and_then(|()| std::fs::rename(partial, path).map_err(failed));
    if made.is_err() {
        let _ = std::fs::remove_file(partial);
    }
    made
}

fn write_copy(path: &Path, partial: &Path, passphrase: Option<&str>) -> Result<()> {
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = open(path, flags)?;
    // Nobody may save while the copy is made.
    conn.execute_batch("PRAGMA locking_mode = EXCLUSIVE; BEGIN EXCLUSIVE; COMMIT;")?;
    let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    let name = partial
        .to_str()
        .ok_or_else(|| Error::Validation("The path must be valid Unicode".into()))?;
    File::create_new(partial)
        .map_err(|e| Error::Validation(format!("Cannot make a copy beside the books: {e}")))?;
    conn.execute(
        "ATTACH ?1 AS copy KEY ?2",
        params![name, passphrase.unwrap_or_default()],
    )?;
    conn.read_row("SELECT sqlcipher_export('copy')", [], |_| Ok(()))?;
    conn.pragma_update(Some("copy"), "user_version", version)?;
    let rows = count_rows(&conn, "main")?;
    conn.execute_batch("DETACH copy")?;
    let copy = Connection::open_with_flags(partial, flags)?;
    if passphrase.is_some_and(|text| !matches!(unlock(&copy, text), Ok(true)))
        || is_encrypted(partial) != passphrase.is_some()
    {
        return Err(Error::Validation("The copy cannot be opened".into()));
    }
    check_database_integrity(&copy)?;
    if count_rows(&copy, "main")? != rows {
        return Err(Error::Validation("The copy is not complete".into()));
    }
    Ok(())
}

/// Every table with its number of rows.
fn count_rows(conn: &Connection, schema: &str) -> Result<Vec<(String, i64)>> {
    let names: Vec<String> = conn
        .prepare(&format!(
            "SELECT name FROM {schema}.sqlite_master WHERE type = 'table' ORDER BY name"
        ))?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    names
        .into_iter()
        .map(|name| {
            let quoted = name.replace('"', "\"\"");
            let count = conn.read_row(
                &format!("SELECT COUNT(*) FROM {schema}.\"{quoted}\""),
                [],
                |r| r.get(0),
            )?;
            Ok((name, count))
        })
        .collect()
}

#[cfg(all(test, windows, target_env = "msvc"))]
mod tests {
    use super::*;
    use crate::auto_backup::backup_if_due;

    #[test]
    fn encrypted_books_and_their_copies_need_the_passphrase() {
        let folder = std::env::temp_dir().join(format!("balance-key-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("books.db");
        let mut store = Store::open(&path).unwrap();
        store.create_company("Secret Traders").unwrap();
        assert!(store.set_passphrase(Some("short")).is_err());
        assert!(store.set_passphrase(None).is_err());

        // Someone else has the books open.
        let other = Store::open_existing(&path).unwrap();
        assert!(store.set_passphrase(Some("correct horse")).is_err());
        assert!(!is_encrypted(&path));
        assert_eq!(store.companies().unwrap().len(), 1);
        drop(other);

        store.set_passphrase(Some("correct horse")).unwrap();
        assert_eq!(store.companies().unwrap()[0].name, "Secret Traders");
        store.create_company("Second").unwrap();
        let bytes = std::fs::read(&path).unwrap();
        assert!(!bytes.windows(14).any(|part| part == b"Secret Traders"));

        let raw = Connection::open(&path).unwrap();
        assert!(!unlock(&raw, "wrong horse").unwrap());
        // Copies are encrypted as well, and open with the same passphrase.
        let backup = backup_if_due(&path, true).unwrap().unwrap();
        let copy = folder.join("copy.db");
        store.backup_to(&copy).unwrap();
        for file in [&backup, &copy] {
            assert!(is_encrypted(file));
            let raw = Connection::open(file).unwrap();
            assert!(!unlock(&raw, "wrong horse").unwrap());
            let raw = Connection::open(file).unwrap();
            assert!(unlock(&raw, "correct horse").unwrap());
        }

        drop(raw);
        store.set_passphrase(Some("another horse")).unwrap();
        let raw = Connection::open(&path).unwrap();
        assert!(!unlock(&raw, "correct horse").unwrap());
        drop(raw);
        // An earlier backup still has the earlier passphrase.
        let restored = folder.join("restored.db");
        Store::restore_backup(&backup, &restored).unwrap();
        assert!(is_encrypted(&restored));

        store.set_passphrase(None).unwrap();
        assert!(!is_encrypted(&path));
        assert_eq!(store.companies().unwrap().len(), 2);
        drop(store);
        let _ = std::fs::remove_dir_all(folder);
    }
}
