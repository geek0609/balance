//! Vouchers kept out of the books: optional, memorandum, post-dated and
//! reversing ones. They count only when they are posted, or in a report that
//! asks for them.
use crate::sharing::Cached as _;
use crate::{
    check_ledgers, insert_voucher_draft, opening, parse_date, validate_voucher, Error, Posting,
    Result, Store, VoucherDraft, VoucherKind,
};
use rusqlite::{params, Connection, OptionalExtension};

pub(crate) const TABLES: &[&str] = &["held_vouchers", "held_voucher_lines"];
pub(crate) const SCENARIO_TABLES: &[&str] = &["scenarios"];

pub(crate) fn migrate_scenarios(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS scenarios(
            id INTEGER PRIMARY KEY,
            company_id INTEGER NOT NULL REFERENCES companies(id),
            name TEXT NOT NULL,
            name_key TEXT NOT NULL,
            holds TEXT NOT NULL,
            types TEXT NOT NULL,
            UNIQUE(company_id, name_key)
        );",
    )?;
    Ok(())
}

/// Which held vouchers a report counts.
#[derive(Debug, Clone, Default)]
pub struct Scenario {
    pub id: i64,
    pub name: String,
    /// Empty for all kinds.
    pub holds: Vec<Hold>,
    /// Names of voucher types. Empty for all.
    pub types: Vec<String>,
}

pub(crate) fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS held_vouchers(
            id INTEGER PRIMARY KEY,
            company_id INTEGER NOT NULL REFERENCES companies(id),
            hold TEXT NOT NULL CHECK(hold IN ('Optional', 'Memorandum', 'Post-dated', 'Reversing')),
            kind TEXT NOT NULL,
            voucher_type_id INTEGER REFERENCES voucher_types(id),
            date TEXT NOT NULL,
            until TEXT,
            narration TEXT NOT NULL,
            voucher_id INTEGER UNIQUE REFERENCES vouchers(id),
            dropped INTEGER NOT NULL DEFAULT 0 CHECK(dropped IN (0, 1)),
            CHECK((hold = 'Reversing') = (until IS NOT NULL))
        );
        CREATE INDEX IF NOT EXISTS held_vouchers_company ON held_vouchers(company_id, date);
        CREATE TABLE IF NOT EXISTS held_voucher_lines(
            id INTEGER PRIMARY KEY,
            held_id INTEGER NOT NULL REFERENCES held_vouchers(id),
            ledger_id INTEGER NOT NULL REFERENCES ledgers(id),
            amount INTEGER NOT NULL CHECK(amount != 0),
            is_party INTEGER NOT NULL CHECK(is_party IN (0, 1))
        );
        CREATE INDEX IF NOT EXISTS held_voucher_lines_held ON held_voucher_lines(held_id);",
    )?;
    Ok(())
}

/// Held invoices keep how they were entered, so that posting one moves the
/// stock and works out the tax like any other invoice.
pub(crate) fn migrate_entries(conn: &Connection) -> Result<()> {
    let known: bool = conn.read_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('held_vouchers') WHERE name = 'entry')",
        [],
        |r| r.get(0),
    )?;
    if !known {
        conn.execute_batch("ALTER TABLE held_vouchers ADD COLUMN entry TEXT")?;
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hold {
    /// Waiting for a decision.
    Optional,
    /// A note, such as money given out with the bill still to come.
    Memorandum,
    /// Posted once its date comes.
    PostDated,
    /// Only for reports up to a day, such as accruals at a month end.
    Reversing,
}
impl Hold {
    pub const ALL: [Self; 4] = [
        Self::Optional,
        Self::Memorandum,
        Self::PostDated,
        Self::Reversing,
    ];
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Optional => "Optional",
            Self::Memorandum => "Memorandum",
            Self::PostDated => "Post-dated",
            Self::Reversing => "Reversing",
        }
    }
    pub fn parse(text: &str) -> Result<Self> {
        Self::ALL
            .into_iter()
            .find(|hold| hold.as_str().eq_ignore_ascii_case(text))
            .ok_or_else(|| Error::Validation(format!("Unknown kind of held voucher \"{text}\"")))
    }
}

#[derive(Debug, Clone)]
pub struct HeldVoucher {
    pub id: i64,
    pub hold: Hold,
    pub kind: VoucherKind,
    pub voucher_type_id: Option<i64>,
    pub date: String,
    /// Last day a reversing journal counts.
    pub until: Option<String>,
    pub narration: String,
    pub postings: Vec<Posting>,
    pub party_lines: Vec<usize>,
    /// The voucher it became.
    pub voucher_id: Option<i64>,
    pub dropped: bool,
    /// What an invoice with stock was entered with, as JSON.
    pub entry: Option<String>,
}
impl HeldVoucher {
    pub fn open(&self) -> bool {
        self.voucher_id.is_none() && !self.dropped
    }
}

impl Store {
    /// Keep a voucher out of the books. The id and outcome are ignored.
    pub fn hold_voucher(&mut self, company: i64, draft: &HeldVoucher) -> Result<i64> {
        let date = validate_voucher(&draft.date, &draft.postings)?;
        check_ledgers(&self.conn, company, &draft.postings)?;
        // An invoice was already tried in the books.
        if draft.entry.is_none() {
            opening::check_no_control_postings(&self.conn, company, &draft.postings)?;
        }
        let until = draft.until.as_deref().map(parse_date).transpose()?;
        if (draft.hold == Hold::Reversing) != until.is_some() {
            return Err(Error::Validation(
                "A reversing journal needs the last day it counts, and other vouchers have none"
                    .into(),
            ));
        }
        if until.is_some_and(|until| until < date) {
            return Err(Error::Validation(
                "The last day cannot be before the voucher date".into(),
            ));
        }
        let tx = self.conn.transaction()?;
        tx.change(
            "INSERT INTO held_vouchers(company_id, hold, kind, voucher_type_id, date, until, narration, entry) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![company, draft.hold.as_str(), draft.kind.as_str(), draft.voucher_type_id, date.to_string(), until.map(|d| d.to_string()), draft.narration.trim(), draft.entry],
        )?;
        let id = tx.last_insert_rowid();
        for (index, posting) in draft.postings.iter().enumerate() {
            tx.change(
                "INSERT INTO held_voucher_lines(held_id, ledger_id, amount, is_party) VALUES (?1, ?2, ?3, ?4)",
                params![id, posting.ledger_id, posting.amount, draft.party_lines.contains(&index)],
            )?;
        }
        tx.commit()?;
        Ok(id)
    }

    pub fn held_vouchers(&self, company: i64) -> Result<Vec<HeldVoucher>> {
        let mut lines = self.conn.prepare_cached(
            "SELECT ledger_id, amount, is_party FROM held_voucher_lines WHERE held_id = ?1 ORDER BY id",
        )?;
        let mut statement = self.conn.prepare_cached(
            "SELECT id, hold, kind, voucher_type_id, date, until, narration, voucher_id, dropped, entry
             FROM held_vouchers WHERE company_id = ?1 ORDER BY date, id",
        )?;
        let mut rows = statement.query([company])?;
        let mut found = Vec::new();
        while let Some(r) = rows.next()? {
            let id = r.get(0)?;
            let (postings, party_lines) = crate::read_voucher_postings(&mut lines.query([id])?)?;
            found.push(HeldVoucher {
                id,
                hold: Hold::parse(&r.get::<_, String>(1)?)?,
                kind: VoucherKind::parse(&r.get::<_, String>(2)?)?,
                voucher_type_id: r.get(3)?,
                date: r.get(4)?,
                until: r.get(5)?,
                narration: r.get(6)?,
                voucher_id: r.get(7)?,
                dropped: r.get(8)?,
                entry: r.get(9)?,
                postings,
                party_lines,
            });
        }
        Ok(found)
    }

    fn open_held(&self, company: i64, id: i64) -> Result<HeldVoucher> {
        let held = self
            .held_vouchers(company)?
            .into_iter()
            .find(|held| held.id == id)
            .ok_or_else(|| Error::Validation(format!("There is no held voucher {id}")))?;
        if !held.open() {
            return Err(Error::Validation(format!(
                "Held voucher {id} was already {}",
                if held.dropped { "dropped" } else { "posted" }
            )));
        }
        Ok(held)
    }

    /// Bring a held voucher into the books. Returns the voucher id.
    pub fn post_held(
        &mut self,
        company: i64,
        id: i64,
        date: Option<&str>,
        number: Option<&str>,
    ) -> Result<i64> {
        let held = self.open_held(company, id)?;
        if held.hold == Hold::Reversing {
            return Err(Error::Validation(
                "A reversing journal only counts in reports. Post an ordinary journal instead"
                    .into(),
            ));
        }
        self.enter_held(company, &held, date, number)
    }

    fn enter_held(
        &mut self,
        company: i64,
        held: &HeldVoucher,
        date: Option<&str>,
        number: Option<&str>,
    ) -> Result<i64> {
        let date = date.unwrap_or(&held.date);
        if let Some(entry) = &held.entry {
            return self.enter_held_invoice(company, held.id, entry, date, number);
        }
        let entered_as = match held.voucher_type_id {
            Some(id) => self
                .voucher_types(company)?
                .into_iter()
                .find(|t| t.id == id),
            None => None,
        };
        let number = match (number, &entered_as) {
            (Some(number), Some(kind)) => {
                self.check_type_number(company, kind, number, date)?;
                number.to_owned()
            }
            (Some(number), None) => number.to_owned(),
            (None, Some(kind)) => self.next_type_number(company, kind, date)?,
            (None, None) => self.next_voucher_number(company, held.kind, date)?,
        };
        let tx = self.conn.transaction()?;
        let voucher = insert_voucher_draft(
            &tx,
            company,
            VoucherDraft {
                kind: held.kind,
                reference: &number,
                date,
                narration: &held.narration,
                postings: &held.postings,
                party_lines: &held.party_lines,
            },
        )?;
        let updated = tx.change(
            "UPDATE held_vouchers SET voucher_id = ?2 WHERE id = ?1 AND voucher_id IS NULL AND dropped = 0",
            params![held.id, voucher],
        )?;
        if updated == 0 {
            return Err(Error::Validation(
                "It was posted or dropped meanwhile".into(),
            ));
        }
        tx.commit()?;
        if let Some(kind) = entered_as {
            self.set_voucher_type(company, voucher, kind.id)?;
        }
        Ok(voucher)
    }

    fn enter_held_invoice(
        &mut self,
        company: i64,
        id: i64,
        entry: &str,
        date: &str,
        number: Option<&str>,
    ) -> Result<i64> {
        self.as_one(true, |store| {
            let voucher = crate::cli::post_held_invoice(store, company, entry, date, number)?;
            let updated = store.conn.change(
                "UPDATE held_vouchers SET voucher_id = ?2 WHERE id = ?1 AND voucher_id IS NULL AND dropped = 0",
                params![id, voucher],
            )?;
            if updated == 0 {
                return Err(Error::Validation(
                    "It was posted or dropped meanwhile".into(),
                ));
            }
            Ok(voucher)
        })
    }

    /// Post every post-dated voucher whose day has come. Returns the ids of
    /// the new vouchers, and why each of the others was refused.
    pub fn post_due_vouchers(
        &mut self,
        company: i64,
        today: &str,
    ) -> Result<(Vec<i64>, Vec<(i64, String)>)> {
        let today = parse_date(today)?.to_string();
        let due: Vec<_> = self
            .held_vouchers(company)?
            .into_iter()
            .filter(|held| held.open() && held.hold == Hold::PostDated && held.date <= today)
            .collect();
        let mut posted = Vec::new();
        let mut failed = Vec::new();
        for held in due {
            match self.enter_held(company, &held, None, None) {
                Ok(voucher) => posted.push(voucher),
                Err(error) => failed.push((held.id, error.to_string())),
            }
        }
        Ok((posted, failed))
    }

    pub fn drop_held(&mut self, company: i64, id: i64) -> Result<()> {
        self.open_held(company, id)?;
        let updated: Option<i64> = self
            .conn
            .read_row(
                "UPDATE held_vouchers SET dropped = 1 WHERE company_id = ?1 AND id = ?2 AND voucher_id IS NULL RETURNING id",
                params![company, id],
                |r| r.get(0),
            )
            .optional()?;
        updated
            .map(|_| ())
            .ok_or_else(|| Error::Validation("It was posted meanwhile".into()))
    }

    pub fn save_scenario(&self, company: i64, scenario: &Scenario) -> Result<i64> {
        let name = crate::required(&scenario.name, "Scenario name")?;
        let known = self.voucher_types(company)?;
        for wanted in &scenario.types {
            let base = VoucherKind::ALL
                .into_iter()
                .any(|kind| kind.as_str().eq_ignore_ascii_case(wanted));
            if !base && !known.iter().any(|t| t.name.eq_ignore_ascii_case(wanted)) {
                return Err(Error::Validation(format!(
                    "There is no voucher type \"{wanted}\""
                )));
            }
        }
        let holds: Vec<_> = scenario.holds.iter().map(|h| h.as_str()).collect();
        Ok(self.conn.read_row(
            "INSERT INTO scenarios(company_id, name, name_key, holds, types) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(company_id, name_key) DO UPDATE SET holds = excluded.holds, types = excluded.types
             RETURNING id",
            params![company, name, name.to_lowercase(), holds.join("\n"), scenario.types.join("\n")],
            |r| r.get(0),
        )?)
    }

    pub fn scenarios(&self, company: i64) -> Result<Vec<Scenario>> {
        let mut statement = self.conn.prepare_cached(
            "SELECT id, name, holds, types FROM scenarios WHERE company_id = ?1 ORDER BY name",
        )?;
        let mut rows = statement.query([company])?;
        let mut found = Vec::new();
        while let Some(r) = rows.next()? {
            found.push(Scenario {
                id: r.get(0)?,
                name: r.get(1)?,
                holds: r
                    .get::<_, String>(2)?
                    .lines()
                    .map(Hold::parse)
                    .collect::<Result<_>>()?,
                types: r.get::<_, String>(3)?.lines().map(str::to_owned).collect(),
            });
        }
        Ok(found)
    }

    pub fn remove_scenario(&mut self, company: i64, id: i64) -> Result<()> {
        self.conn.change(
            "DELETE FROM scenarios WHERE company_id = ?1 AND id = ?2",
            [company, id],
        )?;
        Ok(())
    }

    /// Enter the held vouchers that count on a day. For a temporary copy of
    /// the books only, to see what a report would show with them.
    pub(crate) fn include_held(
        &mut self,
        company: i64,
        on: &str,
        scenario: Option<&str>,
    ) -> Result<usize> {
        let on = parse_date(on)?.to_string();
        let scenario = match scenario {
            Some(name) => self
                .scenarios(company)?
                .into_iter()
                .find(|s| s.name.eq_ignore_ascii_case(name.trim()))
                .ok_or_else(|| Error::Validation(format!("There is no scenario \"{name}\"")))?,
            None => Scenario::default(),
        };
        let types = self.voucher_types(company)?;
        let type_name = |held: &HeldVoucher| {
            types
                .iter()
                .find(|t| Some(t.id) == held.voucher_type_id)
                .map_or(held.kind.as_str().to_owned(), |t| t.name.clone())
        };
        let counting: Vec<_> = self
            .held_vouchers(company)?
            .into_iter()
            .filter(|held| scenario.holds.is_empty() || scenario.holds.contains(&held.hold))
            .filter(|held| {
                let name = type_name(held);
                scenario.types.is_empty()
                    || scenario.types.iter().any(|t| t.eq_ignore_ascii_case(&name))
            })
            .filter(|held| {
                held.open() && held.date <= on && held.until.as_ref().is_none_or(|u| *u >= on)
            })
            .collect();
        for held in &counting {
            let mut held = held.clone();
            // A report shows what would be owed even over the credit limit.
            if let Some(Ok(mut entry)) = held
                .entry
                .as_deref()
                .map(serde_json::from_str::<serde_json::Value>)
            {
                entry["over-limit"] = true.into();
                held.entry = Some(entry.to_string());
            }
            // The number does not matter here, and a type may ask for one.
            self.enter_held(company, &held, None, Some(&format!("Held {}", held.id)))?;
        }
        Ok(counting.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Category;

    #[test]
    fn held_vouchers_wait_for_their_day_or_a_decision() {
        let mut store = Store::memory().unwrap();
        let company = store.create_company("Held").unwrap();
        let bank = store
            .create_ledger(company, "Current", Category::Asset)
            .unwrap();
        let rent = store
            .create_ledger(company, "Premises", Category::Expense)
            .unwrap();
        let draft = |hold, date: &str, until: Option<&str>| HeldVoucher {
            id: 0,
            hold,
            kind: VoucherKind::Payment,
            voucher_type_id: None,
            date: date.into(),
            until: until.map(str::to_owned),
            narration: "Rent".into(),
            postings: vec![
                Posting {
                    ledger_id: rent,
                    amount: 500,
                },
                Posting {
                    ledger_id: bank,
                    amount: -500,
                },
            ],
            party_lines: Vec::new(),
            voucher_id: None,
            dropped: false,
            entry: None,
        };
        let mut hold = |hold, date, until| store.hold_voucher(company, &draft(hold, date, until));
        let later = hold(Hold::PostDated, "2026-06-10", None).unwrap();
        let maybe = hold(Hold::Optional, "2026-05-01", None).unwrap();
        let accrual = hold(Hold::Reversing, "2026-05-31", Some("2026-05-31")).unwrap();
        assert!(hold(Hold::Reversing, "2026-05-31", None).is_err());
        assert!(hold(Hold::Optional, "2026-05-31", Some("2026-06-01")).is_err());
        assert!(store.vouchers(company).unwrap().is_empty());

        assert!(store
            .post_due_vouchers(company, "2026-06-09")
            .unwrap()
            .0
            .is_empty());
        assert_eq!(
            store
                .post_due_vouchers(company, "2026-06-10")
                .unwrap()
                .0
                .len(),
            1
        );
        assert!(store
            .post_due_vouchers(company, "2026-06-11")
            .unwrap()
            .0
            .is_empty());
        assert!(store.post_held(company, later, None, None).is_err());
        assert!(store.post_held(company, accrual, None, None).is_err());
        let voucher = store
            .post_held(company, maybe, Some("2026-05-02"), None)
            .unwrap();
        assert_eq!(
            store.voucher(company, voucher).unwrap().unwrap().date,
            "2026-05-02"
        );
        // The accrual counts on its last day and not afterwards.
        assert_eq!(store.include_held(company, "2026-06-01", None).unwrap(), 0);
        assert_eq!(store.include_held(company, "2026-05-31", None).unwrap(), 1);
    }
}
