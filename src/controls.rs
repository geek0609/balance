//! Limits on what a user may enter, locks for one type of voucher, and
//! cautions about entries that are allowed but unusual.
use crate::access::Role;
use crate::sharing::Cached as _;
use crate::{parse_date, required, Error, Result, Store};
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::HashMap;

pub(crate) const TABLES: &[&str] = &["user_limits", "type_locks"];

pub(crate) fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS user_limits(
            user_id INTEGER PRIMARY KEY REFERENCES users(id),
            types TEXT NOT NULL DEFAULT '',
            days_back INTEGER CHECK(days_back >= 0),
            amount INTEGER CHECK(amount > 0)
        );
        CREATE TABLE IF NOT EXISTS type_locks(
            company_id INTEGER NOT NULL REFERENCES companies(id),
            voucher_type TEXT NOT NULL COLLATE NOCASE,
            through TEXT NOT NULL,
            reason TEXT NOT NULL,
            UNIQUE(company_id, voucher_type)
        );
        -- A bonus may be paid apart from the salary of the month.
        DROP INDEX IF EXISTS payroll_active_period;",
    )?;
    Ok(())
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UserLimits {
    /// Types of voucher the user may enter. All of them when empty.
    pub types: Vec<String>,
    /// How many days back a voucher may be dated.
    pub days_back: Option<i64>,
    /// The largest voucher.
    pub amount: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct TypeLock {
    pub voucher_type: String,
    pub through: String,
    pub reason: String,
}

fn money_text(amount: i64) -> String {
    crate::tables::grouped(amount.into(), 2, true)
}

/// A voucher added, changed or removed by the work that is being saved.
struct Touched {
    company: i64,
    /// The dates it had before and has now.
    dates: Vec<String>,
    /// Its type and the standard type under it.
    types: [String; 2],
    /// The same from before the work, for a voucher that was there already.
    first: Option<[String; 2]>,
    /// Every type it had on the way.
    earlier: Vec<String>,
    number: String,
    amount: i64,
    changed: bool,
}

fn last_entry(conn: &Connection) -> Result<i64> {
    Ok(
        conn.read_row("SELECT COALESCE(MAX(id), 0) FROM audit_log", [], |r| {
            r.get(0)
        })?,
    )
}

impl Store {
    pub(crate) fn audit_position(&self) -> Result<i64> {
        last_entry(&self.conn)
    }

    pub fn user_limits(&self, user: i64) -> Result<UserLimits> {
        let found = self
            .conn
            .read_row(
                "SELECT types, days_back, amount FROM user_limits WHERE user_id = ?1",
                [user],
                |r| Ok((r.get::<_, String>(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        Ok(
            found.map_or_else(UserLimits::default, |(types, days_back, amount)| {
                UserLimits {
                    types: types
                        .split('\n')
                        .filter(|name| !name.is_empty())
                        .map(str::to_owned)
                        .collect(),
                    days_back,
                    amount,
                }
            }),
        )
    }

    pub fn set_user_limits(&mut self, user: i64, limits: &UserLimits) -> Result<()> {
        let of = self
            .users()?
            .into_iter()
            .find(|one| one.id == user)
            .ok_or_else(|| Error::Validation("There is no such user".into()))?;
        if self.signed_in().map(|user| user.role) != Some(Role::Owner) {
            return Err(Error::Validation(
                "Only an owner can change what users may do".into(),
            ));
        }
        if of.role == Role::Owner && *limits != UserLimits::default() {
            return Err(Error::Validation(format!(
                "{} is an owner and could lift the limits. Change the role first",
                of.name
            )));
        }
        self.conn
            .change("DELETE FROM user_limits WHERE user_id = ?1", [user])?;
        if *limits != UserLimits::default() {
            self.conn.change(
                "INSERT INTO user_limits(user_id, types, days_back, amount) VALUES (?1, ?2, ?3, ?4)",
                params![user, limits.types.join("\n"), limits.days_back, limits.amount],
            )?;
        }
        Ok(())
    }

    pub fn type_locks(&self, company: i64) -> Result<Vec<TypeLock>> {
        let mut statement = self.conn.prepare_cached(
            "SELECT voucher_type, through, reason FROM type_locks WHERE company_id = ?1 ORDER BY voucher_type",
        )?;
        let rows = statement.query_map([company], |r| {
            Ok(TypeLock {
                voucher_type: r.get(0)?,
                through: r.get(1)?,
                reason: r.get(2)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Lock the vouchers of one type through a day, or lift that lock.
    pub fn set_type_lock(
        &mut self,
        company: i64,
        voucher_type: &str,
        through: Option<&str>,
        reason: &str,
    ) -> Result<()> {
        if matches!(
            self.signed_in().map(|user| user.role),
            Some(Role::Accountant | Role::Entry | Role::Viewer)
        ) {
            return Err(Error::Validation("Only an owner can change locks".into()));
        }
        let reason = required(reason, "Reason")?;
        self.conn.change(
            "DELETE FROM type_locks WHERE company_id = ?1 AND voucher_type = ?2",
            params![company, voucher_type],
        )?;
        if let Some(through) = through {
            self.conn.change(
                "INSERT INTO type_locks(company_id, voucher_type, through, reason) VALUES (?1, ?2, ?3, ?4)",
                params![company, voucher_type, parse_date(through)?.to_string(), reason],
            )?;
        }
        Ok(())
    }

    fn touched(&self, since: i64) -> Result<Vec<Touched>> {
        let ids: Vec<i64> = self
            .conn
            .prepare_cached(
                "SELECT DISTINCT id FROM (
                    SELECT record_id AS id FROM audit_log WHERE id > ?1 AND record = 'vouchers'
                    UNION ALL SELECT json_extract(COALESCE(after, before), '$.voucher_id')
                        FROM audit_log WHERE id > ?1 AND record = 'postings')
                 WHERE id IS NOT NULL ORDER BY id",
            )?
            .query_map([since], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        // What each voucher said before every change, in the order of the work.
        // Nothing stands for a voucher, or its own type, that was not there.
        let mut before: HashMap<i64, Vec<Option<serde_json::Value>>> = HashMap::new();
        let mut statement = self.conn.prepare_cached(
            "SELECT record_id, before FROM audit_log
             WHERE id > ?1 AND record = 'vouchers' AND record_id IS NOT NULL ORDER BY id",
        )?;
        let mut rows = statement.query([since])?;
        while let Some(row) = rows.next()? {
            let text: Option<String> = row.get(1)?;
            before
                .entry(row.get(0)?)
                .or_default()
                .push(text.and_then(|text| serde_json::from_str(&text).ok()));
        }
        let mut own_before: HashMap<i64, Vec<Option<String>>> = HashMap::new();
        let mut statement = self.conn.prepare_cached(
            "SELECT json_extract(COALESCE(before, after), '$.voucher_id'),
                (SELECT name FROM voucher_types WHERE id = json_extract(before, '$.voucher_type_id'))
             FROM audit_log WHERE id > ?1 AND record = 'voucher_details' ORDER BY id",
        )?;
        let mut rows = statement.query([since])?;
        while let Some(row) = rows.next()? {
            if let Some(voucher) = row.get(0)? {
                own_before.entry(voucher).or_default().push(row.get(1)?);
            }
        }
        let base = |kind: &str| -> String {
            crate::VoucherKind::ALL
                .into_iter()
                .find(|one| one.as_str() == kind)
                .map_or_else(
                    || kind.to_owned(),
                    |one| crate::voucher_types::base_name(one).to_owned(),
                )
        };
        let mut touched = Vec::new();
        for id in ids {
            let now: Option<(i64, String, String, String, Option<String>, i64)> = self
                .conn
                .read_row(
                    "SELECT v.company_id, v.date, v.kind, v.reference,
                        (SELECT t.name FROM voucher_details d JOIN voucher_types t ON t.id = d.voucher_type_id WHERE d.voucher_id = v.id),
                        (SELECT COALESCE(SUM(MAX(amount, 0)), 0) FROM postings WHERE voucher_id = v.id)
                     FROM vouchers v WHERE v.id = ?1",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
                )
                .optional()?;
            let changes = before.remove(&id).unwrap_or_default();
            // Entered within this work, so it had nothing to protect before.
            let new = matches!(changes.first(), Some(None));
            let old: Vec<serde_json::Value> = if new {
                Vec::new()
            } else {
                changes.into_iter().flatten().collect()
            };
            let owned = if new {
                Vec::new()
            } else {
                own_before.remove(&id).unwrap_or_default()
            };
            let text = |value: &serde_json::Value, name: &str| {
                value[name].as_str().unwrap_or_default().to_owned()
            };
            let first_kind = old.first().map(|value| base(&text(value, "kind")));
            let mut dates: Vec<String> = old.iter().map(|value| text(value, "date")).collect();
            let mut earlier: Vec<String> =
                old.iter().map(|value| base(&text(value, "kind"))).collect();
            earlier.extend(owned.iter().flatten().cloned());
            touched.push(match now {
                Some((company, date, kind, number, own, amount)) => {
                    let kind = base(&kind);
                    dates.push(date);
                    let types = [own.clone().unwrap_or_else(|| kind.clone()), kind];
                    let first = (!new).then(|| {
                        let base = first_kind.unwrap_or_else(|| types[1].clone());
                        // A type of its own that did not change was there before.
                        let own = owned.first().cloned().unwrap_or(own);
                        [own.unwrap_or_else(|| base.clone()), base]
                    });
                    Touched {
                        company,
                        dates,
                        types,
                        first,
                        earlier,
                        number,
                        amount,
                        changed: true,
                    }
                }
                None => {
                    // Entered and removed again within the same work.
                    let (Some(gone), Some(kind)) = (old.first(), first_kind) else {
                        continue;
                    };
                    let Some(company) = gone["company_id"].as_i64() else {
                        continue;
                    };
                    let own = owned.first().cloned().flatten();
                    let types = [own.unwrap_or_else(|| kind.clone()), kind];
                    Touched {
                        company,
                        dates,
                        first: Some(types.clone()),
                        types,
                        earlier,
                        number: text(gone, "reference"),
                        amount: 0,
                        changed: false,
                    }
                }
            });
        }
        Ok(touched)
    }

    /// Refuse the work when it breaks a lock or a limit of who does it.
    pub(crate) fn enforce(&self, since: i64) -> Result<()> {
        let limits = match self.signed_in() {
            Some(user) => self.user_limits(user.id)?,
            None => UserLimits::default(),
        };
        let locks: bool =
            self.conn
                .read_row("SELECT EXISTS(SELECT 1 FROM type_locks)", [], |r| r.get(0))?;
        if !locks && limits == UserLimits::default() {
            return Ok(());
        }
        let refuse = |text: String| Err(Error::Validation(text));
        let today = parse_date(&crate::cli::today())?;
        let mut company_locks = std::collections::HashMap::new();
        for one in self.touched(since)? {
            let name = format!("{} {}", one.types[0], one.number);
            let is = |wanted: &str| {
                one.types
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case(wanted))
            };
            if let std::collections::hash_map::Entry::Vacant(place) =
                company_locks.entry(one.company)
            {
                place.insert(self.type_locks(one.company)?);
            }
            for lock in &company_locks[&one.company] {
                let was = one
                    .earlier
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case(&lock.voucher_type));
                if (is(&lock.voucher_type) || was)
                    && one.dates.iter().any(|date| *date <= lock.through)
                {
                    return refuse(format!(
                        "{name}: {} vouchers are locked through {}",
                        lock.voucher_type, lock.through
                    ));
                }
            }
            let allowed = |types: &[String; 2]| {
                limits
                    .types
                    .iter()
                    .any(|wanted| types.iter().any(|name| name.eq_ignore_ascii_case(wanted)))
            };
            if !limits.types.is_empty()
                && !(allowed(&one.types) && one.first.as_ref().is_none_or(allowed))
            {
                return refuse(format!(
                    "{name}: you may only enter {}. Someone else can approve it after proposal add",
                    limits.types.join(", ")
                ));
            }
            if let Some(days) = limits.days_back {
                for date in &one.dates {
                    if (today - parse_date(date)?).num_days() > days {
                        return refuse(format!(
                            "{name}: {date} is more than {days} days back, which is your limit. Someone else can approve it after proposal add"
                        ));
                    }
                }
            }
            if let Some(most) = limits
                .amount
                .filter(|most| one.changed && one.amount > *most)
            {
                return refuse(format!(
                    "{name}: {} is over your limit of {}. Someone else can approve it after proposal add",
                    money_text(one.amount),
                    money_text(most)
                ));
            }
        }
        Ok(())
    }

    /// What someone should look at again in the vouchers just entered.
    pub(crate) fn cautions(&self, since: i64) -> Result<Vec<String>> {
        let ids: Vec<(i64, i64)> = self
            .conn
            .prepare_cached(
                "SELECT DISTINCT v.id, v.company_id FROM audit_log a JOIN vouchers v ON v.id = a.record_id
                 WHERE a.id > ?1 AND a.record = 'vouchers' LIMIT 201",
            )?
            .query_map([since], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let mut found = Vec::new();
        // An import is looked at with the exception reports.
        if ids.len() > 200 {
            return Ok(found);
        }
        for (voucher, company) in ids {
            let money = self.ledgers_under(company, &["Bank Accounts", "Cash-in-Hand"])?;
            self.voucher_cautions(company, voucher, &money, &mut found)?;
        }
        let mut seen = std::collections::HashSet::new();
        found.retain(|text| seen.insert(text.clone()));
        Ok(found)
    }

    /// Cash above what income tax accepts.
    fn cash_cautions(&self, company: i64, voucher: i64, found: &mut Vec<String>) -> Result<()> {
        let cash = self.ledgers_under(company, &["Cash-in-Hand"])?;
        let owed = self.ledgers_under(company, &["Sundry Creditors"])?;
        let lines: Vec<(i64, i64, String)> = self
            .conn
            .prepare_cached(
                "SELECT p.ledger_id, p.amount, l.category FROM postings p JOIN ledgers l ON l.id = p.ledger_id WHERE p.voucher_id = ?1",
            )?
            .query_map([voucher], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let moved: i64 = lines
            .iter()
            .filter(|line| cash.contains(&line.0))
            .map(|line| line.1)
            .sum();
        let spent = lines
            .iter()
            .any(|line| line.1 > 0 && (line.2 == "Expense" || owed.contains(&line.0)));
        if moved < -1_000_000 && spent {
            found.push(format!(
                "{} paid in cash. Above 10,000 a day to one person, income tax may not allow the expense",
                money_text(-moved)
            ));
        }
        let earned = self.ledgers_under(company, &["Sundry Debtors", "Sales Accounts"])?;
        if moved >= 20_000_000 && lines.iter().any(|line| earned.contains(&line.0)) {
            found.push(format!(
                "{} received in cash. Income tax forbids 2,00,000 or more from one person in a day or for one sale",
                money_text(moved)
            ));
        }
        Ok(())
    }

    fn voucher_cautions(
        &self,
        company: i64,
        voucher: i64,
        money: &std::collections::HashSet<i64>,
        found: &mut Vec<String>,
    ) -> Result<()> {
        let lines: Vec<(i64, String, i64, String, i64, Option<i64>)> = self
            .conn
            .prepare_cached(
                "SELECT l.id, l.name, SUM(p.amount), v.date,
                    (SELECT COALESCE(SUM(q.amount), 0) FROM postings q JOIN vouchers w ON w.id = q.voucher_id
                        WHERE q.ledger_id = l.id AND w.date <= v.date),
                    (SELECT credit_limit FROM ledger_terms t WHERE t.ledger_id = l.id)
                 FROM postings p JOIN vouchers v ON v.id = p.voucher_id JOIN ledgers l ON l.id = p.ledger_id
                 WHERE v.id = ?1 GROUP BY l.id",
            )?
            .query_map([voucher], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        self.cash_cautions(company, voucher, found)?;
        let begins = self.company_profile(company)?.books_start;
        if let Some((_, _, _, date, ..)) = lines.first().filter(|line| line.3 < begins) {
            found.push(format!("{date} is before the books begin on {begins}"));
        }
        let filed: Option<(String, String)> = self
            .conn
            .prepare_cached(
                "SELECT f.kind, f.from_date FROM invoices i JOIN vouchers v ON v.id = i.voucher_id JOIN gst_filings f ON f.company_id = i.company_id
                 WHERE i.voucher_id = ?1 AND v.date BETWEEN f.from_date AND f.to_date
                       AND (f.kind = 'gstr3b' OR i.kind = 'Sale') ORDER BY f.kind LIMIT 1",
            )?
            .query_row([voucher], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        let mut bare = self.conn.prepare_cached(
            "SELECT DISTINCT g.description FROM gst_lines g JOIN invoices i ON i.voucher_id = g.voucher_id JOIN company_profiles c ON c.company_id = g.company_id
             WHERE g.voucher_id = ?1 AND g.taxability IN ('Taxable', '') AND g.rate = 0 AND g.taxable <> 0 AND trim(c.tax_id) <> '' LIMIT 5",
        )?;
        for item in bare.query_map([voucher], |r| r.get::<_, String>(0))? {
            found.push(format!(
                "{} has no GST rate, so no tax is worked out on it. Set one with gst set-rate, also if it is exempt",
                item?
            ));
        }
        if let Some((kind, from)) = filed {
            let name = if kind == "gstr1" { "GSTR-1" } else { "GSTR-3B" };
            found.push(format!(
                "{name} of {} is already filed, so this goes into a later return",
                from.get(..7).unwrap_or(&from)
            ));
        }
        for (ledger, name, amount, date, balance, limit) in lines {
            if money.contains(&ledger) && amount < 0 && balance < 0 {
                found.push(format!(
                    "{name} is overdrawn by {} on {date}",
                    money_text(-balance)
                ));
            }
            if let Some(limit) = limit.filter(|limit| amount > 0 && balance > *limit) {
                found.push(format!(
                    "{name} owes {}, over the credit limit of {}",
                    money_text(balance),
                    money_text(limit)
                ));
            }
        }
        let mut statement = self.conn.prepare_cached(
            "SELECT s.name, l.item_id, v.date,
                (SELECT COALESCE(SUM(m.quantity), 0) FROM warehouse_stock_movements m
                    WHERE m.item_id = l.item_id AND m.location_only = 0 AND m.date <= v.date),
                b.name, CASE WHEN b.expires_on < v.date THEN b.expires_on END
             FROM invoices i JOIN vouchers v ON v.id = i.voucher_id JOIN invoice_lines l ON l.invoice_id = i.id
             JOIN stock_items s ON s.id = l.item_id LEFT JOIN invoice_line_allocations a ON a.line_id = l.id
             LEFT JOIN stock_batches b ON b.id = a.batch_id
             WHERE i.voucher_id = ?1 AND i.kind = 'Sale'",
        )?;
        let mut rows = statement.query([voucher])?;
        while let Some(row) = rows.next()? {
            let item: String = row.get(0)?;
            let date: String = row.get(2)?;
            let left: i64 = row.get(3)?;
            if left < 0 {
                found.push(format!(
                    "{item} is short by {} on {date}",
                    crate::inventory::format_quantity(-i128::from(left))
                ));
            }
            if let Some(expired) = row.get::<_, Option<String>>(5)? {
                found.push(format!(
                    "Batch {} of {item} expired on {expired}",
                    row.get::<_, String>(4)?
                ));
            }
        }
        // The same paper entered twice.
        let mut same = self.conn.prepare_cached(
            "SELECT o.reference, i.external_reference FROM invoices i JOIN invoices j ON j.party_ledger_id = i.party_ledger_id
                AND j.id <> i.id AND j.kind = i.kind AND lower(trim(j.external_reference)) = lower(trim(i.external_reference))
             JOIN vouchers o ON o.id = j.voucher_id JOIN vouchers v ON v.id = i.voucher_id
             WHERE i.voucher_id = ?1 AND trim(i.external_reference) <> '' AND abs(julianday(o.date) - julianday(v.date)) < 366
               AND NOT EXISTS (SELECT 1 FROM invoice_reversals r WHERE r.invoice_id = j.id)",
        )?;
        let mut rows = same.query([voucher])?;
        while let Some(row) = rows.next()? {
            found.push(format!(
                "Bill {} of this supplier is entered already, as {}",
                row.get::<_, String>(1)?,
                row.get::<_, String>(0)?
            ));
        }
        let mut same = self.conn.prepare_cached(
            "SELECT o.id, l.name, abs(p.amount), v.kind, o.date FROM vouchers v JOIN postings p ON p.voucher_id = v.id
             JOIN ledgers l ON l.id = p.ledger_id
             JOIN vouchers o ON o.company_id = v.company_id AND o.date = v.date AND o.kind = v.kind AND o.id <> v.id
             JOIN postings q ON q.voucher_id = o.id AND q.ledger_id = p.ledger_id AND q.amount = p.amount
             WHERE v.id = ?1 AND v.kind IN ('Payment', 'Receipt') AND p.ledger_id NOT IN (SELECT value FROM json_each(?2)) LIMIT 1",
        )?;
        let accounts = serde_json::json!(money).to_string();
        let mut rows = same.query(params![voucher, accounts])?;
        while let Some(row) = rows.next()? {
            found.push(format!(
                "Voucher {} has the same {} of {} for {} on {}",
                row.get::<_, i64>(0)?,
                row.get::<_, String>(3)?.to_lowercase(),
                money_text(row.get(2)?),
                row.get::<_, String>(1)?,
                row.get::<_, String>(4)?
            ));
        }
        let date: Option<String> = self
            .conn
            .read_row(
                "SELECT date FROM vouchers WHERE id = ?1 AND kind IN ('Payment', 'Receipt', 'Journal')",
                [voucher],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(date) = date {
            if self
                .stray_tax(company, &date, &date)?
                .iter()
                .any(|one| one.0 == voucher)
            {
                found.push(crate::gst::STRAY.into());
            }
        }
        Ok(())
    }
}
