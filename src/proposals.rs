//! Changes that wait for a person to approve them, such as those an agent
//! makes. They are tried when they are proposed, but only done on approval.
use crate::sharing::Cached as _;
use crate::{Error, Result, Store};
use rusqlite::{params, Connection, OptionalExtension};

pub(crate) const TABLES: &[&str] = &["proposals"];
const RULE: &str = "agents-propose";

pub(crate) fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS proposals(
            id INTEGER PRIMARY KEY,
            company_id INTEGER NOT NULL REFERENCES companies(id),
            at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
            user TEXT NOT NULL,
            command TEXT NOT NULL,
            args TEXT NOT NULL,
            expected TEXT NOT NULL,
            note TEXT NOT NULL,
            state TEXT NOT NULL DEFAULT 'Waiting' CHECK(state IN ('Waiting', 'Approved', 'Rejected')),
            decided_at TEXT,
            decided_by TEXT NOT NULL DEFAULT '',
            answer TEXT NOT NULL DEFAULT ''
        );
        CREATE INDEX IF NOT EXISTS proposals_state ON proposals(company_id, state, id);",
    )?;
    Ok(())
}

#[derive(Debug, Clone)]
pub struct Proposal {
    pub id: i64,
    pub at: String,
    pub user: String,
    pub command: String,
    /// Its options as a JSON object.
    pub args: String,
    /// What the trial answered.
    pub expected: String,
    pub note: String,
    pub state: String,
    pub decided_by: String,
    pub answer: String,
}

impl Store {
    pub fn propose(
        &self,
        company: i64,
        command: &str,
        args: &str,
        expected: &str,
        note: &str,
    ) -> Result<i64> {
        let user = self.signed_in().map_or_else(String::new, |user| user.name);
        self.conn.change(
            "INSERT INTO proposals(company_id, user, command, args, expected, note) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![company, user, command, args, expected, note],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn proposals(&self, company: i64, all: bool) -> Result<Vec<Proposal>> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT id, at, user, command, args, expected, note, state, decided_by, answer FROM proposals
                 WHERE company_id = ?1 AND (?2 OR state = 'Waiting') ORDER BY id",
            )?
            .query_map(params![company, all], |r| {
                Ok(Proposal {
                    id: r.get(0)?,
                    at: r.get(1)?,
                    user: r.get(2)?,
                    command: r.get(3)?,
                    args: r.get(4)?,
                    expected: r.get(5)?,
                    note: r.get(6)?,
                    state: r.get(7)?,
                    decided_by: r.get(8)?,
                    answer: r.get(9)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn decide_proposal(
        &self,
        company: i64,
        id: i64,
        approve: bool,
        answer: &str,
    ) -> Result<()> {
        let user = self.signed_in().map_or_else(String::new, |user| user.name);
        let state = if approve { "Approved" } else { "Rejected" };
        let changed = self.conn.change(
            "UPDATE proposals SET state = ?3, decided_at = CURRENT_TIMESTAMP, decided_by = ?4, answer = ?5
             WHERE company_id = ?1 AND id = ?2 AND state = 'Waiting'",
            params![company, id, state, user, answer],
        )?;
        if changed == 0 {
            return Err(Error::Validation(format!("Proposal {id} is not waiting")));
        }
        Ok(())
    }

    /// Whether agents may only propose changes.
    pub fn agents_propose(&self) -> Result<bool> {
        let value: Option<String> = self
            .conn
            .read_row("SELECT value FROM settings WHERE name = ?1", [RULE], |r| {
                r.get(0)
            })
            .optional()?;
        Ok(value.as_deref() == Some("yes"))
    }

    pub fn let_agents_only_propose(&self, only: bool) -> Result<()> {
        self.conn.change(
            "INSERT INTO settings(name, value) VALUES (?1, ?2) ON CONFLICT(name) DO UPDATE SET value = excluded.value",
            params![RULE, if only { "yes" } else { "no" }],
        )?;
        Ok(())
    }
}
