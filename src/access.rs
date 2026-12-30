//! Users, what their role lets them do, and the record of every change.
//!
//! Roles are enforced where statements reach SQLite, so no screen or command
//! can go around them. Someone with the database file and another program can,
//! which is what the seals on the audit log are for: each entry's seal covers
//! the one before it, so an altered or removed entry breaks the chain.
use crate::sharing::Cached as _;
use crate::{
    format_amount, parse_date, required,
    tables::{ColumnKind as Column, ReportTable, RowStyle},
    Error, Result, Store,
};
use argon2::{password_hash::SaltString, Argon2, PasswordHash, PasswordHasher, PasswordVerifier};
use rusqlite::{
    functions::FunctionFlags,
    hooks::{AuthAction, AuthContext, Authorization},
    params, Connection, OptionalExtension,
};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// Everything, including users and period locks.
    Owner,
    /// All bookkeeping.
    Accountant,
    /// New entries only. Cannot alter, remove or reverse.
    Entry,
    /// Reports only.
    Viewer,
}
impl Role {
    pub const ALL: [Self; 4] = [Self::Owner, Self::Accountant, Self::Entry, Self::Viewer];
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "Owner",
            Self::Accountant => "Accountant",
            Self::Entry => "Entry",
            Self::Viewer => "Viewer",
        }
    }
    pub fn parse(text: &str) -> Result<Self> {
        Self::ALL
            .into_iter()
            .find(|role| role.as_str().eq_ignore_ascii_case(text.trim()))
            .ok_or_else(|| Error::Validation(format!("There is no role \"{text}\"")))
    }
}

#[derive(Debug, Clone)]
pub struct User {
    pub id: i64,
    pub name: String,
    pub role: Role,
    pub active: bool,
}

/// Who is working in this connection, shared with the audit functions.
#[derive(Clone, Default)]
pub(crate) struct Session(Arc<Mutex<Option<User>>>);
impl Session {
    fn get(&self) -> Option<User> {
        self.0.lock().ok().and_then(|user| user.clone())
    }
    fn set(&self, user: Option<User>) {
        if let Ok(mut current) = self.0.lock() {
            *current = user;
        }
    }
}

/// Tables whose changes are recorded, with the name used in the log.
const RECORDED: &[(&str, &str)] = &[
    ("companies", "Company"),
    ("job_orders", "Job work order"),
    ("company_profiles", "Company details"),
    ("gst_registrations", "GST registration"),
    ("account_groups", "Account group"),
    ("ledgers", "Ledger"),
    ("ledger_profiles", "Ledger details"),
    ("ledger_terms", "Payment terms"),
    ("ledger_addresses", "Another address"),
    ("voucher_addresses", "Address on a voucher"),
    ("invoice_line_extras", "Note or cost of a line"),
    ("item_units", "Packing unit"),
    ("stock_transfer_costs", "Cost of a stock transfer"),
    ("stock_dispatch_costs", "Cost of a dispatch"),
    ("stock_arrival_costs", "Cost of an arrival"),
    ("order_line_godowns", "Godown of an order line"),
    ("msme_suppliers", "Micro or small enterprise"),
    ("company_ledgers", "Ledger of another company"),
    ("ledger_details", "Ledger bank and tax details"),
    ("stock_item_details", "Item details"),
    ("stock_groups", "Stock group"),
    ("stock_units", "Unit"),
    ("stock_locations", "Godown"),
    ("cost_centres", "Cost centre"),
    ("price_lists", "Price list"),
    ("payroll_heads", "Pay head"),
    ("tax_rates", "GST rate"),
    ("bills_of_materials", "Recipe"),
    ("financial_budgets", "Budget"),
    ("opening_balances", "Opening balance"),
    ("vouchers", "Voucher"),
    ("postings", "Voucher line"),
    ("voucher_reversals", "Reversal"),
    ("invoices", "Invoice"),
    ("invoice_lines", "Invoice line"),
    ("invoice_settlements", "Settlement"),
    ("orders", "Order"),
    ("order_lines", "Order line"),
    ("stock_items", "Stock item"),
    ("stock_adjustments", "Stock adjustment"),
    ("stock_transfers", "Stock transfer"),
    ("stock_prices", "Price"),
    ("party_price_lists", "Price list of a party"),
    ("currency_revaluations", "Currency revaluation"),
    ("stock_item_categories", "Stock category"),
    ("stock_item_codes", "Barcode"),
    ("bank_clearances", "Bank clearance"),
    ("voucher_types", "Voucher type"),
    ("tds_sections", "Tax section"),
    ("tds_entries", "Tax deduction"),
    ("tds_deposits", "Tax deposit"),
    ("tax_deductors", "Tax deductor"),
    ("reverse_charge_postings", "Reverse-charge tax"),
    ("gst_payments", "GST payment"),
    ("gst_advances", "GST on an advance"),
    ("gst_advance_postings", "GST on advances journal"),
    ("gst_blocked", "Blocked GST credit"),
    ("gst_credit_changes", "GST credit change"),
    ("held_vouchers", "Held voucher"),
    ("held_voucher_lines", "Held voucher line"),
    ("payroll_employees", "Employee"),
    ("employee_details", "Employee details"),
    ("earlier_salaries", "Earlier salary"),
    ("pay_head_uses", "Pay head use"),
    ("payroll_accruals", "Salary"),
    ("fixed_assets", "Fixed asset"),
    ("tax_blocks", "Income-tax block"),
    ("asset_depreciation", "Depreciation"),
    ("asset_sales", "Asset sale"),
    ("salary_lines", "Salary structure"),
    ("attendance", "Attendance"),
    ("work_records", "Work done"),
    ("leave_types", "Type of leave"),
    ("leave_records", "Leave"),
    ("proposals", "Proposal"),
    ("period_lock_events", "Period lock"),
    ("users", "User"),
    ("user_limits", "Limits of a user"),
    ("type_locks", "Lock of a voucher type"),
    ("settings", "Setting"),
    ("print_setups", "Print setup"),
];

/// Not changed by people who only enter new documents.
const SETTLED: &[&str] = &[
    "companies",
    "company_profiles",
    "account_groups",
    "ledgers",
    "opening_balances",
    "vouchers",
    "postings",
    "invoices",
    "invoice_lines",
    "stock_items",
    "stock_groups",
    "stock_units",
    "stock_locations",
    "cost_centres",
    "price_lists",
    "payroll_heads",
    "payroll_employees",
    "settings",
    "print_setups",
    "proposals",
];

pub(crate) const TABLES: &[&str] = &["users", "audit_log"];

pub(crate) fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS users(
            id INTEGER PRIMARY KEY,
            name TEXT NOT NULL UNIQUE COLLATE NOCASE,
            password_hash TEXT NOT NULL,
            role TEXT NOT NULL,
            active INTEGER NOT NULL DEFAULT 1 CHECK(active IN (0, 1)),
            failures INTEGER NOT NULL DEFAULT 0,
            failed_at INTEGER NOT NULL DEFAULT 0
        );
        CREATE TABLE IF NOT EXISTS audit_log(
            id INTEGER PRIMARY KEY,
            at TEXT NOT NULL,
            user TEXT NOT NULL,
            company_id INTEGER,
            action TEXT NOT NULL,
            record TEXT NOT NULL,
            record_id INTEGER,
            before TEXT,
            after TEXT,
            seal TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS audit_log_record ON audit_log(record, record_id);
        CREATE TRIGGER IF NOT EXISTS audit_log_keep BEFORE UPDATE ON audit_log
            BEGIN SELECT RAISE(ABORT, 'The audit log cannot be changed'); END;
        CREATE TRIGGER IF NOT EXISTS audit_log_stay BEFORE DELETE ON audit_log
            BEGIN SELECT RAISE(ABORT, 'The audit log cannot be changed'); END;",
    )?;
    let started: bool =
        conn.read_row("SELECT EXISTS(SELECT 1 FROM audit_log)", [], |r| r.get(0))?;
    if !started {
        conn.execute_batch(&entry(
            "'Started'",
            "'Audit log'",
            "NULL",
            "NULL",
            "NULL",
            "NULL",
        ))?;
    }
    record_changes(conn)
}

/// The statement that adds a sealed entry.
fn entry(action: &str, record: &str, id: &str, company: &str, before: &str, after: &str) -> String {
    format!(
        "INSERT INTO audit_log(at, user, company_id, action, record, record_id, before, after, seal)
         SELECT at, user, company, action, record, id, before, after,
             audit_seal((SELECT seal FROM audit_log ORDER BY id DESC LIMIT 1),
                 at, user, company, action, record, id, before, after)
         FROM (SELECT strftime('%Y-%m-%d %H:%M:%S', 'now') AS at, audit_user() AS user,
             {company} AS company, {action} AS action, {record} AS record, {id} AS id,
             {before} AS before, {after} AS after);"
    )
}

/// Remove the triggers while tables are being altered. Upgrades do this first,
/// and create them again at the end.
pub(crate) fn pause_recording(conn: &Connection) -> Result<()> {
    let names: Vec<String> = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'trigger' AND name GLOB 'audit_*' AND name NOT GLOB 'audit_log_*'")?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for name in names {
        conn.execute_batch(&format!("DROP TRIGGER \"{name}\""))?;
    }
    Ok(())
}

/// Create the triggers again. Run after every upgrade, so that new columns are
/// recorded too.
pub(crate) fn record_changes(conn: &Connection) -> Result<()> {
    for (table, _) in RECORDED {
        let columns: Vec<String> = conn
            .prepare(&format!("SELECT name FROM pragma_table_info('{table}')"))?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        if columns.is_empty() {
            // It comes with a later upgrade step, and the triggers are
            // created again after the last one.
            continue;
        }
        // Signing in is not a change to the books, and hashes stay private.
        let columns: Vec<&String> = columns
            .iter()
            .filter(|name| !matches!(name.as_str(), "failures" | "failed_at"))
            .collect();
        let row = |side: &str| {
            let pairs: Vec<String> = columns
                .iter()
                .filter(|name| name.as_str() != "password_hash")
                .map(|name| format!("'{name}', {side}.\"{name}\""))
                .collect();
            format!("json_object({})", pairs.join(", "))
        };
        let company = |side: &str| {
            if *table == "companies" {
                format!("{side}.id")
            } else if columns.iter().any(|name| *name == "company_id") {
                format!("{side}.company_id")
            } else if columns.iter().any(|name| *name == "voucher_id") {
                format!("(SELECT company_id FROM vouchers WHERE id = {side}.voucher_id)")
            } else if columns.iter().any(|name| *name == "invoice_id") {
                format!("(SELECT company_id FROM invoices WHERE id = {side}.invoice_id)")
            } else if columns.iter().any(|name| *name == "order_id") {
                format!("(SELECT company_id FROM orders WHERE id = {side}.order_id)")
            } else {
                "NULL".into()
            }
        };
        let changed = columns
            .iter()
            .map(|name| format!("OLD.\"{name}\" IS NOT NEW.\"{name}\""))
            .collect::<Vec<_>>()
            .join(" OR ");
        for (action, side, when, before, after) in [
            (
                "INSERT",
                "NEW",
                "1".to_owned(),
                "NULL".to_owned(),
                row("NEW"),
            ),
            ("UPDATE", "NEW", changed, row("OLD"), row("NEW")),
            (
                "DELETE",
                "OLD",
                "1".to_owned(),
                row("OLD"),
                "NULL".to_owned(),
            ),
        ] {
            let word = match action {
                "INSERT" => "'Added'",
                "UPDATE" => "'Changed'",
                _ => "'Removed'",
            };
            conn.execute_batch(&format!(
                "DROP TRIGGER IF EXISTS audit_{table}_{action};
                 CREATE TRIGGER audit_{table}_{action} AFTER {action} ON {table} WHEN {when}
                 BEGIN {} END;",
                entry(
                    word,
                    &format!("'{table}'"),
                    &format!("{side}.rowid"),
                    &company(side),
                    &before,
                    &after,
                )
            ))?;
        }
    }
    Ok(())
}

fn seal(parts: &[rusqlite::types::Value]) -> String {
    use rusqlite::types::Value as Sql;
    let mut hash = Sha256::new();
    for part in parts {
        // The length keeps two neighbouring values from running together.
        let text = match part {
            Sql::Null => None,
            Sql::Integer(number) => Some(number.to_string()),
            Sql::Text(text) => Some(text.clone()),
            Sql::Real(_) | Sql::Blob(_) => Some("?".to_owned()),
        };
        match text {
            None => hash.update(b"-;"),
            Some(text) => {
                hash.update(format!("{}:", text.len()));
                hash.update(text);
            }
        }
    }
    hash.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// The functions the triggers call. Without them no recorded table can be
/// changed.
pub(crate) fn connect(conn: &Connection, session: &Session) -> Result<()> {
    let user = session.clone();
    conn.create_scalar_function(
        "audit_user",
        0,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_INNOCUOUS,
        move |_| Ok(user.get().map_or_else(String::new, |user| user.name)),
    )?;
    conn.create_scalar_function(
        "audit_seal",
        -1,
        FunctionFlags::SQLITE_UTF8
            | FunctionFlags::SQLITE_DETERMINISTIC
            | FunctionFlags::SQLITE_INNOCUOUS,
        |context| {
            let parts = (0..context.len())
                .map(|index| context.get(index))
                .collect::<rusqlite::Result<Vec<rusqlite::types::Value>>>()?;
            Ok(seal(&parts))
        },
    )?;
    Ok(())
}

/// Whether a role may run a statement. No role means nobody has signed in.
fn allowed(role: Option<Role>, context: &AuthContext<'_>) -> bool {
    use AuthAction::*;
    let (table, action) = match context.action {
        Read {
            table_name,
            column_name,
        } => {
            return match role {
                Some(_) => (table_name, column_name) != ("users", "password_hash"),
                None => matches!(table_name, "users" | "sqlite_master" | "sqlite_schema"),
            }
        }
        Insert { table_name } => (table_name, 'i'),
        Update { table_name, .. } => (table_name, 'u'),
        Delete { table_name } => (table_name, 'd'),
        CreateTable { .. }
        | CreateIndex { .. }
        | CreateTrigger { .. }
        | CreateView { .. }
        | DropTable { .. }
        | DropIndex { .. }
        | DropTrigger { .. }
        | DropView { .. }
        | AlterTable { .. }
        | Attach { .. } => return false,
        _ => return true,
    };
    if context.database_name == Some("temp") {
        return true;
    }
    if table == "audit_log" {
        // Only the triggers write here.
        return context.accessor.is_some();
    }
    match role {
        None | Some(Role::Viewer) => false,
        Some(Role::Owner) => true,
        Some(Role::Accountant) => !matches!(
            table,
            "users" | "period_lock_events" | "user_limits" | "type_locks"
        ),
        Some(Role::Entry) => match action {
            'i' => {
                !matches!(
                    table,
                    "users"
                        | "user_limits"
                        | "type_locks"
                        | "period_lock_events"
                        | "companies"
                        | "company_profiles"
                        | "gst_registrations"
                        | "account_groups"
                        | "opening_balances"
                ) && !table.contains("revers")
            }
            _ => {
                !matches!(table, "users" | "user_limits" | "type_locks")
                    && !SETTLED.contains(&table)
            }
        },
    }
}

fn hash_password(password: &str) -> Result<String> {
    if password.chars().count() < 8 {
        return Err(Error::Validation(
            "The password needs at least 8 characters".into(),
        ));
    }
    let mut bytes = [0_u8; 16];
    getrandom::fill(&mut bytes)
        .map_err(|e| Error::Validation(format!("Cannot protect the password: {e}")))?;
    let fail = |e: argon2::password_hash::Error| {
        Error::Validation(format!("Cannot protect the password: {e}"))
    };
    let salt = SaltString::encode_b64(&bytes).map_err(fail)?;
    Ok(Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map_err(fail)?
        .to_string())
}

fn password_fits(password: &str, hash: &str) -> bool {
    PasswordHash::new(hash).is_ok_and(|hash| {
        Argon2::default()
            .verify_password(password.as_bytes(), &hash)
            .is_ok()
    })
}

impl Store {
    /// Ask SQLite to check every statement against the role that signed in.
    fn guard(&self) {
        let role = self.session.get().map(|user| user.role);
        self.conn.authorizer(Some(move |context: AuthContext<'_>| {
            if allowed(role, &context) {
                Authorization::Allow
            } else {
                Authorization::Deny
            }
        }));
    }
    fn unguard(&self) {
        self.conn
            .authorizer(None::<fn(AuthContext<'_>) -> Authorization>);
    }

    /// Copy the database. SQLite attaches the new file for this, which no role
    /// may do on its own.
    pub(crate) fn copying(&self, work: impl FnOnce(&Connection) -> Result<()>) -> Result<()> {
        if self.needs_sign_in()? {
            return Err(Error::Validation("Sign in first".into()));
        }
        let guarded = self.signed_in().is_some();
        self.unguard();
        let result = work(&self.conn);
        if guarded {
            self.guard();
        }
        result
    }

    /// Do work the role may not do itself, on a temporary copy.
    pub(crate) fn unrestricted<T>(
        &mut self,
        work: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        let guarded = self.signed_in().is_some();
        self.unguard();
        let result = work(self);
        if guarded {
            self.guard();
        }
        result
    }

    /// Close the books until someone signs in, if there are any users.
    pub(crate) fn lock_for_users(self) -> Result<Self> {
        if self.has_users()? {
            self.guard();
        }
        Ok(self)
    }

    pub fn has_users(&self) -> Result<bool> {
        Ok(self
            .conn
            .read_row("SELECT EXISTS(SELECT 1 FROM users)", [], |r| r.get(0))?)
    }

    pub fn signed_in(&self) -> Option<User> {
        self.session.get()
    }

    pub fn needs_sign_in(&self) -> Result<bool> {
        Ok(self.signed_in().is_none() && self.has_users()?)
    }

    pub fn sign_in(&mut self, name: &str, password: &str) -> Result<User> {
        const TRIES: i64 = 5;
        const PAUSE: i64 = 300;
        self.session.set(None);
        self.unguard();
        let outcome = (|| {
            let found = self
                .conn
                .read_row(
                    "SELECT id, name, role, active, password_hash, failures,
                            CAST(strftime('%s', 'now') AS INTEGER) - failed_at
                     FROM users WHERE name = ?1",
                    [name.trim()],
                    |r| {
                        Ok((
                            User {
                                id: r.get(0)?,
                                name: r.get(1)?,
                                role: Role::Viewer,
                                active: r.get(3)?,
                            },
                            r.get::<_, String>(2)?,
                            r.get::<_, String>(4)?,
                            r.get::<_, i64>(5)?,
                            r.get::<_, i64>(6)?,
                        ))
                    },
                )
                .optional()?;
            let wrong = || Error::Validation("The name or password is wrong".into());
            let Some((mut user, role, hash, failures, since)) = found else {
                // Take as long as for a user that exists.
                let _ = hash_password("not a real password");
                return Err(wrong());
            };
            if failures >= TRIES && (0..PAUSE).contains(&since) {
                return Err(Error::Validation(
                    "Too many wrong passwords. Try again in five minutes".into(),
                ));
            }
            if !password_fits(password, &hash) || !user.active {
                self.conn.change(
                    "UPDATE users SET failures = failures + 1, failed_at = CAST(strftime('%s', 'now') AS INTEGER) WHERE id = ?1",
                    [user.id],
                )?;
                return Err(wrong());
            }
            if failures > 0 {
                self.conn
                    .change("UPDATE users SET failures = 0 WHERE id = ?1", [user.id])?;
            }
            user.role = Role::parse(&role)?;
            Ok(user)
        })();
        if let Ok(user) = &outcome {
            self.session.set(Some(user.clone()));
        }
        self.guard();
        outcome
    }

    /// Changes when the user's password does. Nobody may be signed in yet.
    pub(crate) fn password_mark(&self, id: i64) -> Result<Option<String>> {
        Ok(self
            .conn
            .read_row(
                "SELECT password_hash FROM users WHERE id = ?1 AND active = 1",
                [id],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            .map(|hash| {
                let mark = Sha256::digest(hash.as_bytes());
                mark.iter().map(|b| format!("{b:02x}")).collect()
            }))
    }

    pub fn sign_out(&mut self) -> Result<()> {
        self.session.set(None);
        if self.has_users()? {
            self.guard();
        }
        Ok(())
    }

    /// Work in another connection, such as a copy, as the same user.
    pub fn resume(&mut self, user: Option<User>) {
        if let Some(user) = user {
            self.session.set(Some(user));
            self.guard();
        }
    }

    /// Go back to an earlier session after the work in this one was undone.
    pub(crate) fn return_to(&mut self, user: Option<User>) {
        if self.signed_in().is_some() && user.is_none() {
            self.unguard();
        }
        self.session.set(user);
    }

    pub fn users(&self) -> Result<Vec<User>> {
        self.conn
            .prepare_cached("SELECT id, name, active, role FROM users ORDER BY name")?
            .query_map([], |r| {
                Ok((
                    User {
                        id: r.get(0)?,
                        name: r.get(1)?,
                        active: r.get(2)?,
                        role: Role::Viewer,
                    },
                    r.get::<_, String>(3)?,
                ))
            })?
            .map(|row| {
                let (mut user, role) = row?;
                user.role = Role::parse(&role)?;
                Ok(user)
            })
            .collect()
    }

    /// Add a user. The first one is an owner and is signed in at once, because
    /// from then on the books only open with a password.
    pub fn create_user(&mut self, name: &str, password: &str, role: Role) -> Result<i64> {
        let name = required(name, "User name")?;
        let first = !self.has_users()?;
        if first && role != Role::Owner {
            return Err(Error::Validation("The first user must be an owner".into()));
        }
        let hash = hash_password(password)?;
        self.conn.change(
            "INSERT INTO users(name, password_hash, role) VALUES (?1, ?2, ?3)",
            params![name, hash, role.as_str()],
        )?;
        let id = self.conn.last_insert_rowid();
        if first {
            self.session.set(Some(User {
                id,
                name: name.to_owned(),
                role,
                active: true,
            }));
            self.guard();
        }
        Ok(id)
    }

    /// Change a user's role or stop them from signing in.
    pub fn update_user(&mut self, id: i64, role: Role, active: bool) -> Result<()> {
        if self.signed_in().map(|user| user.role) != Some(Role::Owner) {
            return Err(Error::Validation("Only an owner can change users".into()));
        }
        // SQLite reads the whole row for this, also the password hash, which
        // is hidden from every role.
        self.unrestricted(|store| store.change_user(id, role, active))
    }

    fn change_user(&mut self, id: i64, role: Role, active: bool) -> Result<()> {
        let tx = self.conn.transaction()?;
        let changed = tx.change(
            "UPDATE users SET role = ?1, active = ?2 WHERE id = ?3",
            params![role.as_str(), active, id],
        )?;
        let owners: i64 = tx.read_row(
            "SELECT COUNT(*) FROM users WHERE role = 'Owner' AND active = 1",
            [],
            |r| r.get(0),
        )?;
        if changed == 0 {
            return Err(Error::Validation("There is no such user".into()));
        }
        if owners == 0 {
            return Err(Error::Validation("There must be an active owner".into()));
        }
        tx.commit()?;
        Ok(())
    }

    /// Owners can set any password. Everyone else can change their own with
    /// the current one.
    pub fn set_password(&mut self, id: i64, current: Option<&str>, password: &str) -> Result<()> {
        let me = self
            .signed_in()
            .ok_or_else(|| Error::Validation("Sign in first".into()))?;
        if me.role != Role::Owner {
            if me.id != id {
                return Err(Error::Validation(
                    "Only an owner can set another user's password".into(),
                ));
            }
            self.sign_in(&me.name, current.unwrap_or_default())?;
        }
        let hash = hash_password(password)?;
        self.unguard();
        let result = self.conn.change(
            "UPDATE users SET password_hash = ?1, failures = 0 WHERE id = ?2",
            params![hash, id],
        );
        self.guard();
        if result? == 0 {
            return Err(Error::Validation("There is no such user".into()));
        }
        Ok(())
    }

    /// Changes in a period, newest first.
    pub fn audit_table(
        &self,
        company: i64,
        from: Option<&str>,
        to: Option<&str>,
        user: Option<&str>,
        voucher: Option<i64>,
        limit: i64,
    ) -> Result<ReportTable> {
        let mut table = ReportTable::new(
            "Audit log",
            &self.company_name(company)?,
            "",
            &[
                ("Entry", Column::Count),
                ("Time (UTC)", Column::Text),
                ("User", Column::Text),
                ("Action", Column::Text),
                ("Record", Column::Text),
                ("Id", Column::Count),
                ("Details", Column::Text),
            ],
        );
        for date in [from, to].into_iter().flatten() {
            parse_date(date)?;
        }
        let mut statement = self.conn.prepare_cached(
            "SELECT id, at, user, action, record, record_id, before, after FROM audit_log
             WHERE (company_id = ?1 OR company_id IS NULL)
               AND (?2 IS NULL OR at >= ?2) AND (?3 IS NULL OR substr(at, 1, 10) <= ?3)
               AND (?4 IS NULL OR user = ?4 COLLATE NOCASE)
               AND (?5 IS NULL OR (record = 'vouchers' AND record_id = ?5)
                    OR (record IN ('postings', 'voucher_reversals', 'invoices')
                        AND ?5 IN (json_extract(COALESCE(after, before), '$.voucher_id'),
                                   json_extract(COALESCE(after, before), '$.original_voucher_id'))))
             ORDER BY id DESC LIMIT ?6",
        )?;
        let mut rows = statement.query(params![company, from, to, user, voucher, limit])?;
        while let Some(r) = rows.next()? {
            let record: String = r.get(4)?;
            let name = RECORDED
                .iter()
                .find(|(table, _)| *table == record)
                .map_or(record.as_str(), |(_, name)| name);
            let who: String = r.get(2)?;
            table.push_styled(
                vec![
                    r.get::<_, i64>(0)?.into(),
                    r.get::<_, String>(1)?.into(),
                    if who.is_empty() {
                        "(no users)".into()
                    } else {
                        who.into()
                    },
                    r.get::<_, String>(3)?.into(),
                    name.into(),
                    r.get::<_, Option<i64>>(5)?.into(),
                    changes(r.get(6)?, r.get(7)?).into(),
                ],
                RowStyle::Normal,
                0,
                None,
            );
        }
        Ok(table)
    }

    /// Check the whole chain. Returns the number of entries and the last seal,
    /// which can be noted elsewhere to show later that nothing was cut off the
    /// end.
    pub fn verify_audit(&self) -> Result<(usize, String)> {
        let mut statement = self.conn.prepare(
            "SELECT at, user, company_id, action, record, record_id, before, after, seal, id
             FROM audit_log ORDER BY id",
        )?;
        let mut rows = statement.query([])?;
        let mut last = rusqlite::types::Value::Null;
        let mut count = 0;
        while let Some(r) = rows.next()? {
            let mut parts = vec![last];
            for index in 0..8 {
                parts.push(r.get(index)?);
            }
            let stored: String = r.get(8)?;
            if seal(&parts) != stored {
                return Err(Error::Validation(format!(
                    "The audit log was altered at or just before entry {}",
                    r.get::<_, i64>(9)?
                )));
            }
            last = stored.into();
            count += 1;
        }
        match last {
            rusqlite::types::Value::Text(seal) => Ok((count, seal)),
            _ => Err(Error::Validation("The audit log is empty".into())),
        }
    }
}

/// What a change did, in words.
fn changes(before: Option<String>, after: Option<String>) -> String {
    let read = |text: Option<String>| -> Map<String, Value> {
        text.and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    };
    let show = |key: &str, value: Option<&Value>| match value {
        None | Some(Value::Null) => "nothing".to_owned(),
        Some(Value::String(text)) if text.is_empty() => "nothing".to_owned(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Number(n))
            if matches!(key, "amount" | "unit_price" | "tax_amount" | "credit_limit") =>
        {
            n.as_i64().map_or_else(|| n.to_string(), format_amount)
        }
        Some(other) => other.to_string(),
    };
    let (removed, before, after) = (after.is_none(), read(before), read(after));
    if !before.is_empty() && !after.is_empty() {
        return after
            .iter()
            .filter(|(key, value)| before.get(*key) != Some(value))
            .map(|(key, value)| {
                format!(
                    "{}: {} to {}",
                    key.replace('_', " "),
                    show(key, before.get(key)),
                    show(key, Some(value))
                )
            })
            .collect::<Vec<_>>()
            .join("; ");
    }
    if removed { &before } else { &after }
        .iter()
        .filter(|(key, value)| {
            !matches!(key.as_str(), "id" | "company_id")
                && !value.is_null()
                && value.as_str() != Some("")
        })
        .map(|(key, value)| format!("{}: {}", key.replace('_', " "), show(key, Some(value))))
        .collect::<Vec<_>>()
        .join("; ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Category, Posting};

    const SECRET: &str = "a long password";

    fn books() -> (Store, i64, i64, i64) {
        let mut store = Store::memory().unwrap();
        let company = store.create_company("Guarded").unwrap();
        let cash = store
            .create_ledger(company, "Cash", Category::Asset)
            .unwrap();
        let sales = store
            .create_ledger(company, "Sales", Category::Income)
            .unwrap();
        store.create_user("Asha", SECRET, Role::Owner).unwrap();
        (store, company, cash, sales)
    }

    fn post(store: &mut Store, company: i64, cash: i64, sales: i64) -> Result<i64> {
        store.post_voucher(
            company,
            "2026-04-01",
            "Sale",
            &[
                Posting {
                    ledger_id: cash,
                    amount: 100,
                },
                Posting {
                    ledger_id: sales,
                    amount: -100,
                },
            ],
        )
    }

    #[test]
    fn roles_limit_what_each_person_can_do() {
        let (mut store, company, cash, sales) = books();
        for (name, role) in [
            ("Ravi", Role::Entry),
            ("Mina", Role::Viewer),
            ("Dev", Role::Accountant),
        ] {
            store.create_user(name, SECRET, role).unwrap();
        }
        store.sign_in("ravi", SECRET).unwrap();
        let voucher = post(&mut store, company, cash, sales).unwrap();
        let lines = [
            Posting {
                ledger_id: cash,
                amount: 900,
            },
            Posting {
                ledger_id: sales,
                amount: -900,
            },
        ];
        let change = |store: &mut Store| {
            store.update_voucher(company, voucher, "2026-04-01", "Changed", &lines)
        };
        let error = change(&mut store).unwrap_err().to_string();
        assert!(error.contains("role"), "{error}");
        assert!(store.create_company("Another").is_err());
        store.sign_in("Mina", SECRET).unwrap();
        assert_eq!(store.ledgers(company).unwrap().len(), 2);
        assert!(post(&mut store, company, cash, sales).is_err());
        store.sign_in("Dev", SECRET).unwrap();
        change(&mut store).unwrap();
        assert!(store.create_user("Eve", SECRET, Role::Owner).is_err());
        assert!(store
            .set_period_lock(company, Some("2026-04-30"), "Filed")
            .is_err());
        assert!(store
            .query_table("SELECT password_hash FROM users")
            .is_err());
        store.sign_out().unwrap();
        assert!(store.companies().is_err());
        assert!(post(&mut store, company, cash, sales).is_err());
        assert!(store.needs_sign_in().unwrap());
    }

    #[test]
    fn passwords_are_checked_and_guessing_is_slowed() {
        let (mut store, ..) = books();
        assert!(store.create_user("Short", "1234567", Role::Viewer).is_err());
        store.create_user("Ravi", SECRET, Role::Entry).unwrap();
        for _ in 0..5 {
            let error = store.sign_in("Ravi", "wrong password").unwrap_err();
            assert!(error.to_string().contains("wrong"));
        }
        assert!(store
            .sign_in("Ravi", SECRET)
            .unwrap_err()
            .to_string()
            .contains("Too many"));
        assert!(store.companies().is_err());
        let owner = store.sign_in("Asha", SECRET).unwrap();
        assert!(store.update_user(owner.id, Role::Viewer, true).is_err());
        assert!(store.update_user(owner.id, Role::Owner, false).is_err());
        let ravi = store
            .users()
            .unwrap()
            .into_iter()
            .find(|u| u.name == "Ravi")
            .unwrap();
        store
            .set_password(ravi.id, None, "another password")
            .unwrap();
        store.sign_in("Ravi", "another password").unwrap();
        assert!(store.set_password(owner.id, None, SECRET).is_err());
        assert!(store.set_password(ravi.id, Some("guess"), SECRET).is_err());
    }

    #[test]
    fn every_change_is_recorded_and_tampering_shows() {
        let (mut store, company, cash, sales) = books();
        let voucher = post(&mut store, company, cash, sales).unwrap();
        store
            .update_voucher(
                company,
                voucher,
                "2026-04-02",
                "Sale",
                &[
                    Posting {
                        ledger_id: cash,
                        amount: 250,
                    },
                    Posting {
                        ledger_id: sales,
                        amount: -250,
                    },
                ],
            )
            .unwrap();
        let log = store
            .audit_table(company, None, None, Some("asha"), Some(voucher), 100)
            .unwrap()
            .to_text();
        assert!(log.contains("date: 2026-04-01 to 2026-04-02"), "{log}");
        assert!(log.contains("amount: 2.50"), "{log}");
        assert!(!store
            .audit_table(company, None, None, None, None, 100)
            .unwrap()
            .to_text()
            .contains("argon2"));
        let (count, _) = store.verify_audit().unwrap();
        assert!(count > 6);
        assert!(store
            .conn
            .change("DELETE FROM audit_log WHERE id = 3", [])
            .is_err());
        // Someone with another program can remove the triggers, but not hide it.
        store.unguard();
        store
            .conn
            .execute_batch("DROP TRIGGER audit_log_stay; DROP TRIGGER audit_log_keep;")
            .unwrap();
        store
            .conn
            .change("UPDATE audit_log SET user = 'Someone' WHERE id = 3", [])
            .unwrap();
        assert!(store
            .verify_audit()
            .unwrap_err()
            .to_string()
            .contains("entry 3"));
    }
}
