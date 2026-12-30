//! Accounting primitives and an isolated SQLite store. Amounts are stored in
//! integer hundredths and parsed with decimal arithmetic, never floating point.

use crate::sharing::Cached as _;
use chrono::NaiveDate;
use rusqlite::{params, Connection, OpenFlags};
use rust_decimal::{prelude::ToPrimitive, Decimal};
use std::{collections::HashMap, path::Path, str::FromStr};
use thiserror::Error;
pub mod access;
pub mod actual_cost;
pub mod advances;
pub mod analysis;
pub mod assets;
pub mod attachments;
pub mod auto_backup;
pub mod bank_papers;
pub mod bank_statements;
pub mod banking;
pub mod bill_note_credits;
pub mod bill_note_refunds;
pub mod bill_notes;
pub mod bill_splits;
pub mod bills;
pub mod budgets;
pub mod cancelled_vouchers;
pub mod cash_flow;
pub mod cheques;
pub mod cli;
pub mod company;
pub mod company_delete;
pub mod compliance;
pub mod contacts;
pub mod controls;
pub mod cost_classes;
pub mod costs;
pub mod currencies;
pub mod details;
pub mod documents;
pub mod encryption;
pub mod enquiry;
pub mod entry_reads;
pub mod exchange;
pub mod foreign_tax;
pub mod foreign_trade;
pub mod group_companies;
pub mod grouped_reports;
pub mod gst;
pub mod held;
mod indexes;
pub mod inventory;
pub mod invoice_credit_allocations;
pub mod invoice_credits;
pub mod invoice_extras;
mod invoice_quantities;
pub mod invoice_reads;
pub mod invoice_refunds;
pub mod invoice_register;
pub mod invoice_returns;
pub mod invoice_reversals;
pub mod invoice_stock_links;
pub mod item_labels;
pub mod job_work;
mod kept;
pub mod leave;
pub mod ledgers;
pub mod letters;
pub mod mail;
pub mod manufacturing;
pub mod masters;
pub mod migration;
mod ocr;
pub mod opening;
pub mod opening_bills;
mod order_lots;
pub mod orders;
pub mod party_money;
pub mod payroll;
pub mod payroll_payments;
pub mod payroll_returns;
pub mod pdf;
pub mod periods;
pub mod pricing;
pub mod print_setup;
pub mod printing;
pub mod proposals;
pub mod quotations;
pub mod receipt_reconciliation;
pub mod recurring;
pub mod renumber;
pub mod reorder;
pub mod report_export;
pub mod reports;
pub mod reversals;
pub mod salaries;
pub mod settlement_discounts;
pub mod sharing;
pub mod sheets;
pub mod stock_allocation;
pub mod stock_counts;
pub mod stock_extras;
pub mod stock_journals;
pub mod stock_notes;
pub mod stock_policy;
pub mod stock_reservations;
pub mod stock_returns;
pub mod stock_sales;
pub mod stock_transit;
pub mod stock_units;
pub mod suggestions;
pub mod supplier_dues;
pub mod tables;
pub mod tally_export;
pub mod tally_link;
pub mod tax_profiles;
pub mod taxes;
pub mod tds;
pub mod tds_returns;
pub mod terms;
pub mod to_do;
pub mod trade_reports;
pub mod undo;
pub mod valuation;
pub mod views;
pub mod voucher_classes;
pub mod voucher_delete;
pub mod voucher_print;
pub mod voucher_types;
pub mod work_records;

const SCHEMA_VERSION: i64 = 164;

#[derive(Debug, Error)]
pub enum Error {
    #[error("{0}")]
    Validation(String),
    #[error("database error: {0}")]
    Database(#[source] rusqlite::Error),
}
impl From<rusqlite::Error> for Error {
    fn from(error: rusqlite::Error) -> Self {
        if let rusqlite::Error::SqliteFailure(code, Some(message)) = &error {
            if code.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_TRIGGER
                && message == periods::LOCKED_PERIOD_MESSAGE
            {
                return Self::Validation(periods::LOCKED.into());
            }
        }
        if error.sqlite_error_code() == Some(rusqlite::ErrorCode::AuthorizationForStatementDenied) {
            return Self::Validation(
                "Your role does not allow this, or you are not signed in".into(),
            );
        }
        if matches!(
            error.sqlite_error_code(),
            Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
        ) {
            return Self::Validation(sharing::BUSY_MESSAGE.into());
        }
        Self::Database(error)
    }
}
pub use inventory::{format_quantity, parse_quantity, InvoiceKind};
pub use migration::TallyData;
pub type Result<T> = std::result::Result<T, Error>;

/// A voucher classification. Tax and stock effects are not inferred from it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoucherKind {
    Journal,
    Payment,
    Receipt,
    Transfer,
    Sales,
    Purchase,
    CreditNote,
    DebitNote,
}
impl VoucherKind {
    pub const ALL: [Self; 8] = [
        Self::Journal,
        Self::Payment,
        Self::Receipt,
        Self::Transfer,
        Self::Sales,
        Self::Purchase,
        Self::CreditNote,
        Self::DebitNote,
    ];
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Journal => "Journal",
            Self::Payment => "Payment",
            Self::Receipt => "Receipt",
            Self::Transfer => "Transfer",
            Self::Sales => "Sales",
            Self::Purchase => "Purchase",
            Self::CreditNote => "Credit note",
            Self::DebitNote => "Debit note",
        }
    }
    fn parse(value: &str) -> Result<Self> {
        Self::ALL
            .into_iter()
            .find(|v| v.as_str() == value)
            .ok_or_else(|| Error::Validation("Unknown voucher type".into()))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Category {
    Asset,
    Liability,
    Equity,
    Income,
    Expense,
}
impl Category {
    pub const ALL: [Self; 5] = [
        Self::Asset,
        Self::Liability,
        Self::Equity,
        Self::Income,
        Self::Expense,
    ];
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Asset => "Asset",
            Self::Liability => "Liability",
            Self::Equity => "Equity",
            Self::Income => "Income",
            Self::Expense => "Expense",
        }
    }
    fn parse(value: &str) -> Result<Self> {
        Self::ALL
            .into_iter()
            .find(|v| v.as_str() == value)
            .ok_or_else(|| Error::Validation("Unknown ledger category".into()))
    }
}

#[derive(Debug, Clone)]
pub struct Company {
    pub id: i64,
    pub name: String,
}
#[derive(Debug, Clone)]
pub struct Ledger {
    pub id: i64,
    pub name: String,
    pub category: Category,
    pub group_id: Option<i64>,
}
#[derive(Debug, Clone)]
pub struct AccountGroup {
    pub id: i64,
    pub name: String,
    pub category: Category,
    pub parent_id: Option<i64>,
}
#[derive(Debug, Clone)]
pub struct Posting {
    pub ledger_id: i64,
    /// Positive for debit, negative for credit, in hundredths.
    pub amount: i64,
}
#[derive(Debug, Clone, Copy)]
pub struct VoucherDraft<'a> {
    pub kind: VoucherKind,
    pub reference: &'a str,
    pub date: &'a str,
    pub narration: &'a str,
    pub postings: &'a [Posting],
    /// Zero-based indices of the party postings in this draft.
    pub party_lines: &'a [usize],
}
#[derive(Debug, Clone)]
pub struct Voucher {
    pub id: i64,
    pub kind: VoucherKind,
    pub reference: String,
    pub date: String,
    pub narration: String,
    pub postings: Vec<Posting>,
    /// Zero-based indices of the postings marked as party entries.
    pub party_lines: Vec<usize>,
}
#[derive(Debug, Clone)]
pub struct VoucherRevision {
    /// UTC timestamp at which this historical version was replaced.
    pub changed_at: String,
    pub voucher: Voucher,
}
#[derive(Debug, Clone)]
pub struct DayBookEntry {
    pub voucher: Voucher,
    pub debit_total: i128,
    pub credit_total: i128,
}
#[derive(Debug, Clone)]
pub struct LedgerEntry {
    pub voucher_id: i64,
    pub reference: String,
    pub date: String,
    pub narration: String,
    pub amount: i64,
    /// Debit-minus-credit balance immediately after this posting.
    pub running_balance: i128,
}
#[derive(Debug, Clone)]
pub struct LedgerRegister {
    pub ledger: Ledger,
    pub opening_balance: i128,
    pub entries: Vec<LedgerEntry>,
    pub closing_balance: i128,
}
#[derive(Debug, Clone)]
pub struct Balance {
    pub ledger: Ledger,
    /// Debit minus credit, in hundredths.
    pub amount: i64,
}
/// Financial totals in hundredths. Profit is income less expenses.
#[derive(Debug, Clone)]
pub struct FinancialReport {
    pub trial_balance: Vec<Balance>,
    pub income: i128,
    pub expenses: i128,
    pub profit: i128,
    pub assets: i128,
    pub liabilities: i128,
    /// Includes cumulative net income through the report end date.
    pub equity: i128,
}

/// Parse a non-negative amount to hundredths, rejecting fractions of a hundredth.
pub fn parse_amount(input: &str) -> Result<i64> {
    let d = Decimal::from_str(input.trim())
        .map_err(|_| Error::Validation("Enter a valid decimal amount".into()))?;
    let scaled = d
        .checked_mul(Decimal::from(100))
        .ok_or_else(|| Error::Validation("Amount is too large".into()))?;
    if d < Decimal::ZERO || !scaled.fract().is_zero() {
        return Err(Error::Validation(
            "Amounts must be non-negative with at most two decimal places".into(),
        ));
    }
    scaled
        .to_i64()
        .ok_or_else(|| Error::Validation("Amount is too large".into()))
}
pub fn format_amount(value: i64) -> String {
    let n = value.unsigned_abs();
    format!(
        "{}{}.{:02}",
        if value < 0 { "-" } else { "" },
        n / 100,
        n % 100
    )
}

pub struct Store {
    conn: sharing::Books,
    session: access::Session,
    /// The GST registration work is done under, when one is chosen.
    registration: std::cell::Cell<Option<i64>>,
    kept: kept::Kept,
    undo: undo::Undo,
}
fn snapshot_to(conn: &Connection, destination: &Path) -> Result<()> {
    if !destination.is_absolute() {
        return Err(Error::Validation(
            "Enter an absolute destination file path".into(),
        ));
    }
    let path = destination
        .to_str()
        .ok_or_else(|| Error::Validation("Destination path must be valid Unicode".into()))?;
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(destination)
        .map_err(|e| Error::Validation(format!("Cannot create destination file: {e}")))?;
    drop(file);
    conn.execute("VACUUM main INTO ?1", [path])?;
    Ok(())
}
fn check_database_integrity(conn: &Connection) -> Result<()> {
    let mut check = conn.prepare_cached("PRAGMA quick_check")?;
    let mut ok = false;
    for row in check.query_map([], |r| r.get::<_, String>(0))? {
        if row? != "ok" {
            return Err(Error::Validation("Database integrity check failed".into()));
        }
        ok = true;
    }
    if !ok {
        return Err(Error::Validation(
            "Database integrity check returned no result".into(),
        ));
    }
    let mut foreign_keys = conn.prepare_cached("PRAGMA foreign_key_check")?;
    if foreign_keys.exists([])? {
        return Err(Error::Validation("Database has broken references".into()));
    }
    Ok(())
}
fn check_database_signature(conn: &Connection) -> Result<()> {
    let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if !(1..=SCHEMA_VERSION).contains(&version) {
        return Err(Error::Validation(
            "Database has an unsupported version".into(),
        ));
    }
    conn.prepare_cached("SELECT id, name FROM companies LIMIT 0")?;
    conn.prepare_cached("SELECT id, company_id, name, category FROM ledgers LIMIT 0")?;
    conn.prepare_cached("SELECT id, company_id, date, narration FROM vouchers LIMIT 0")?;
    conn.prepare_cached("SELECT voucher_id, ledger_id, amount FROM postings LIMIT 0")?;
    Ok(())
}
impl Store {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::from_connection(encryption::open(path.as_ref(), OpenFlags::default())?)?
            .lock_for_users()
    }
    pub fn memory() -> Result<Self> {
        Self::from_connection(Connection::open_in_memory()?)
    }
    pub fn open_existing(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if !path.is_absolute() || !path.is_file() {
            return Err(Error::Validation(format!(
                "There are no books at {}. Make them with balance-cli database create --database FILE",
                path.display()
            )));
        }
        let conn = encryption::open(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.execute_batch("PRAGMA trusted_schema = OFF;")?;
        check_database_signature(&conn)?;
        Self::from_connection(conn)?.lock_for_users()
    }
    /// Create a consistent snapshot at a new path. Existing files are never
    /// intentionally overwritten; on failure, an incomplete file may remain.
    pub fn backup_to(&self, destination: impl AsRef<Path>) -> Result<()> {
        self.copying(|conn| snapshot_to(conn, destination.as_ref()))
    }
    /// Restore into a new file; the running database and source are never replaced.
    /// The resulting copy is checked and upgraded to the current schema.
    pub fn restore_backup(source: impl AsRef<Path>, destination: impl AsRef<Path>) -> Result<()> {
        let source = source.as_ref();
        if !source.is_absolute() || !source.is_file() {
            return Err(Error::Validation(
                "Choose an existing absolute backup path".into(),
            ));
        }
        let conn = encryption::open(
            source,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.execute_batch("PRAGMA trusted_schema = OFF;")?;
        // A version number alone does not identify this database. Check core columns
        // before copying; later migration and consistency checks provide further validation.
        check_database_signature(&conn)?;
        snapshot_to(&conn, destination.as_ref())?;
        drop(conn);
        let restored = encryption::open(
            destination.as_ref(),
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        restored.execute_batch("PRAGMA trusted_schema = OFF;")?;
        check_database_integrity(&restored)?;
        let store = Self::from_connection(restored)?;
        check_database_integrity(&store.conn)?;
        for table in [
            "companies",
            "ledgers",
            "vouchers",
            "postings",
            "voucher_revisions",
            "revision_postings",
            "account_groups",
            "stock_items",
            "stock_adjustments",
            "invoices",
            "invoice_lines",
            "invoice_settlements",
            "ledger_profiles",
            "ledger_profile_revisions",
            "company_controls",
            "opening_balances",
            "invoice_revisions",
            "invoice_revision_lines",
            "imported_record_metadata",
            "stock_units",
            "stock_unit_compounds",
            "stock_groups",
            "stock_item_revisions",
            "stock_locations",
            "stock_transfers",
            "stock_transfer_dispatches",
            "stock_transfer_arrivals",
            "negative_stock_policy_changes",
            "bank_clearances",
            "bank_clearance_events",
            "bank_statement_entries",
            "bank_matches",
            "bank_match_events",
            "invoice_adjustments",
            "invoice_revision_adjustments",
            "stock_batches",
            "bank_statement_openings",
            "bank_statement_opening_events",
            "settlement_reversals",
            "invoice_line_allocations",
            "invoice_revision_line_allocations",
            "company_profiles",
            "company_profile_revisions",
            "voucher_reversals",
            "ledger_revisions",
            "opening_balance_clears",
            "price_lists",
            "stock_prices",
            "ledger_terms",
            "ledger_term_revisions",
            "stock_reorder_rules",
            "stock_reorder_revisions",
            "period_lock_events",
            "orders",
            "order_lines",
            "order_line_closures",
            "order_revisions",
            "order_revision_lines",
            "stock_reservations",
            "stock_reservation_releases",
            "stock_reservation_expiries",
            "invoice_order_links",
            "stock_counts",
            "stock_count_lines",
            "stock_journals",
            "stock_journal_entries",
            "stock_journal_allocations",
            "stock_journal_reversals",
            "cancelled_vouchers",
            "optional_vouchers",
            "invoice_reversals",
            "invoice_reversal_stock",
            "cost_centres",
            "cost_allocations",
            "cost_allocation_changes",
            "cost_allocation_change_lines",
            "standard_stock_costs",
            "stock_receipt_costs",
            "advance_vouchers",
            "settlement_discounts",
            "bill_note_allocations",
            "bill_note_credits",
            "bill_note_credit_applications",
            "bill_note_refunds",
            "party_advances",
            "advance_allocations",
            "bills_of_materials",
            "material_revisions",
            "material_components",
            "production_runs",
            "production_movements",
            "financial_budgets",
            "budget_versions",
            "budget_targets",
            "invoice_additional_taxes",
            "invoice_revision_additional_taxes",
            "tax_profiles",
            "tax_profile_versions",
            "tax_profile_rates",
            "invoice_tax_calculations",
            "invoice_revision_tax_calculations",
            "payroll_employees",
            "payroll_heads",
            "payroll_accruals",
            "payroll_lines",
            "payroll_payments",
            "company_currencies",
            "foreign_currencies",
            "foreign_rates",
            "foreign_vouchers",
            "foreign_posting_amounts",
            "cash_flow_ledger_rules",
            "cash_flow_voucher_rules",
            "recurring_journals",
            "recurring_journal_lines",
            "recurring_journal_occurrences",
            "quotations",
            "quotation_lines",
            "quotation_revisions",
            "stock_notes",
            "stock_note_lines",
            "stock_note_invoices",
            "stock_note_invoice_lines",
            "stock_note_invoice_spans",
            "invoice_stock_links",
            "imported_invoice_tracking",
            "imported_stock_note_tracking",
            "order_delivery_lots",
            "imported_order_numbers",
            "order_lot_assignments",
            "order_lot_returns",
            "invoice_order_allocations",
            "stock_note_order_allocations",
            "order_line_trade_defaults",
            "stock_note_trade_defaults",
            "opening_bills",
            "invoice_credit_notes",
            "invoice_credit_lines",
            "stock_returns",
            "imported_stock_returns",
            "imported_stock_return_parts",
            "stock_return_lines",
            "stock_return_spans",
            "invoice_return_lines",
            "invoice_return_spans",
            "invoice_refund_credits",
            "invoice_credit_refunds",
            "invoice_credit_allocations",
        ]
        .iter()
        .chain(details::TABLES)
        .chain(gst::TABLES)
        .chain(gst::IMS_TABLES)
        .chain(migration::TABLES)
        .chain(access::TABLES)
        .chain(controls::TABLES)
        .chain(invoice_extras::TABLES)
        .chain(stock_extras::TABLES)
        .chain(leave::TABLES)
        .chain(salaries::TABLES)
        .chain(held::TABLES)
        .chain(tds::TABLES)
        .chain(auto_backup::TABLES)
        .chain(print_setup::TABLES)
        .chain(payroll_returns::TABLES)
        .chain(pricing::TABLES)
        .chain(foreign_trade::TABLES)
        .chain(attachments::TABLES)
        .chain(item_labels::TABLES)
        .chain(gst::REVERSE_TABLES)
        .chain(gst::PAYMENT_TABLES)
        .chain(gst::ADVANCE_TABLES)
        .chain(assets::TABLES)
        .chain(gst::FILING_TABLES)
        .chain(job_work::TABLES)
        .chain(held::SCENARIO_TABLES)
        .chain(views::TABLES)
        .chain(cost_classes::TABLES)
        .chain(voucher_classes::TABLES)
        .chain(budgets::GROUP_TABLES)
        .chain(group_companies::TABLES)
        .chain(tds_returns::TABLES)
        .chain(foreign_tax::TABLES)
        .chain(work_records::TABLES)
        .chain(tally_export::TABLES)
        .chain(enquiry::TABLES)
        .chain(proposals::TABLES)
        .chain(manufacturing::TABLES)
        .chain(supplier_dues::TABLES)
        .chain(gst::REGISTRATION_TABLES)
        {
            let exists: bool = store.conn.read_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = ?1)",
                [table],
                |r| r.get(0),
            )?;
            if !exists {
                return Err(Error::Validation(format!(
                    "Restored database is missing {table}"
                )));
            }
        }
        store.conn.prepare_cached(
            "SELECT id, fulfilled, preclosed FROM order_line_availability LIMIT 0",
        )?;
        store.conn.prepare_cached(
            "SELECT quantity, closed_on, reopened_on FROM order_line_closures LIMIT 0",
        )?;
        store
            .conn
            .prepare_cached("SELECT company_id, order_id, item_id, remaining FROM stock_reservation_balances LIMIT 0")?;
        store
            .conn
            .prepare_cached("SELECT company_id, item_id, location_id, quantity FROM stock_transfer_location_movements LIMIT 0")?;
        store
            .conn
            .prepare_cached("SELECT item_id, location_id, batch_id, date, quantity FROM warehouse_stock_movements LIMIT 0")?;
        store
            .conn
            .prepare_cached("SELECT credit_id, voucher_id, amount, reversal_date FROM bill_note_refund_history LIMIT 0")?;
        store.conn.prepare_cached("SELECT allocation_id, voucher_id, reversal_voucher_id FROM invoice_stock_return_history LIMIT 0")?;
        Ok(())
    }
    fn from_connection(mut conn: Connection) -> Result<Self> {
        conn.execute_batch("PRAGMA foreign_keys = ON;")?;
        let session = access::Session::default();
        sharing::connect(&mut conn)?;
        indexes::tune(&conn);
        access::connect(&conn, &session)?;
        conn.set_prepared_statement_cache_capacity(512);
        let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
        if version > SCHEMA_VERSION {
            return Err(Error::Validation(
                "This database was created by a newer version of the application".into(),
            ));
        }
        let tx = conn.transaction()?;
        if (1..SCHEMA_VERSION).contains(&version) {
            access::pause_recording(&tx)?;
        }
        if version == 0 {
            tx.execute_batch("
            CREATE TABLE IF NOT EXISTS companies(id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE);
            CREATE TABLE IF NOT EXISTS ledgers(id INTEGER PRIMARY KEY, company_id INTEGER NOT NULL REFERENCES companies(id), name TEXT NOT NULL, category TEXT NOT NULL, UNIQUE(company_id, name));
            CREATE TABLE IF NOT EXISTS vouchers(id INTEGER PRIMARY KEY, company_id INTEGER NOT NULL REFERENCES companies(id), date TEXT NOT NULL, narration TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS postings(id INTEGER PRIMARY KEY, voucher_id INTEGER NOT NULL REFERENCES vouchers(id), ledger_id INTEGER NOT NULL REFERENCES ledgers(id), amount INTEGER NOT NULL CHECK(amount != 0));
            CREATE TABLE voucher_revisions(id INTEGER PRIMARY KEY, voucher_id INTEGER NOT NULL REFERENCES vouchers(id), company_id INTEGER NOT NULL REFERENCES companies(id), changed_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP, date TEXT NOT NULL, narration TEXT NOT NULL);
            CREATE TABLE revision_postings(id INTEGER PRIMARY KEY, revision_id INTEGER NOT NULL REFERENCES voucher_revisions(id), ledger_id INTEGER NOT NULL REFERENCES ledgers(id), amount INTEGER NOT NULL CHECK(amount != 0));
            CREATE INDEX vouchers_company_date ON vouchers(company_id, date);
            CREATE INDEX postings_voucher ON postings(voucher_id);
            CREATE INDEX revisions_voucher ON voucher_revisions(voucher_id, id);
            PRAGMA user_version = 1;")?;
        }
        if version < 2 {
            tx.execute_batch(
                "ALTER TABLE vouchers ADD COLUMN kind TEXT NOT NULL DEFAULT 'Journal';
                ALTER TABLE voucher_revisions ADD COLUMN kind TEXT NOT NULL DEFAULT 'Journal';
                PRAGMA user_version = 2;",
            )?;
        }
        if version < 3 {
            tx.execute_batch("CREATE TABLE account_groups(id INTEGER PRIMARY KEY, company_id INTEGER NOT NULL REFERENCES companies(id), name TEXT NOT NULL, category TEXT NOT NULL, parent_id INTEGER REFERENCES account_groups(id), UNIQUE(company_id, name));
                ALTER TABLE ledgers ADD COLUMN group_id INTEGER REFERENCES account_groups(id);")?;
            let companies = {
                let mut stmt = tx.prepare_cached("SELECT id FROM companies")?;
                let values = stmt
                    .query_map([], |r| r.get::<_, i64>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                values
            };
            for company in companies {
                seed_groups(&tx, company)?;
                tx.change("UPDATE ledgers SET group_id = (SELECT id FROM account_groups WHERE company_id = ?1 AND name = ledgers.category) WHERE company_id = ?1", [company])?;
            }
            tx.execute_batch("PRAGMA user_version = 3;")?;
        }
        if version < 4 {
            tx.execute_batch(
                "ALTER TABLE vouchers ADD COLUMN reference TEXT NOT NULL DEFAULT '';
                ALTER TABLE voucher_revisions ADD COLUMN reference TEXT NOT NULL DEFAULT '';
                PRAGMA user_version = 4;",
            )?;
        }
        if version < 5 {
            tx.execute_batch("CREATE TABLE stock_items(id INTEGER PRIMARY KEY, company_id INTEGER NOT NULL REFERENCES companies(id), name TEXT NOT NULL, unit TEXT NOT NULL, UNIQUE(company_id, name));
                CREATE TABLE stock_adjustments(id INTEGER PRIMARY KEY, company_id INTEGER NOT NULL REFERENCES companies(id), item_id INTEGER NOT NULL REFERENCES stock_items(id), date TEXT NOT NULL, quantity INTEGER NOT NULL CHECK(quantity != 0), reason TEXT NOT NULL);
                CREATE TABLE invoices(id INTEGER PRIMARY KEY, company_id INTEGER NOT NULL REFERENCES companies(id), voucher_id INTEGER NOT NULL UNIQUE REFERENCES vouchers(id), kind TEXT NOT NULL CHECK(kind IN ('Sale', 'Purchase')), party_ledger_id INTEGER NOT NULL REFERENCES ledgers(id), trade_ledger_id INTEGER NOT NULL REFERENCES ledgers(id), tax_ledger_id INTEGER REFERENCES ledgers(id), tax_amount INTEGER NOT NULL CHECK(tax_amount >= 0));
                CREATE TABLE invoice_lines(id INTEGER PRIMARY KEY, invoice_id INTEGER NOT NULL REFERENCES invoices(id), item_id INTEGER NOT NULL REFERENCES stock_items(id), quantity INTEGER NOT NULL CHECK(quantity > 0), unit_price INTEGER NOT NULL CHECK(unit_price >= 0), amount INTEGER NOT NULL CHECK(amount >= 0));
                CREATE INDEX stock_items_company ON stock_items(company_id, name);
                CREATE INDEX stock_adjustments_item ON stock_adjustments(item_id, date);
                CREATE INDEX invoices_company ON invoices(company_id, id);
                CREATE INDEX invoice_lines_invoice ON invoice_lines(invoice_id);
                PRAGMA user_version = 5;")?;
        }
        if version < 6 {
            tx.execute_batch("CREATE TABLE invoice_settlements(id INTEGER PRIMARY KEY, company_id INTEGER NOT NULL REFERENCES companies(id), invoice_id INTEGER NOT NULL REFERENCES invoices(id), voucher_id INTEGER NOT NULL UNIQUE REFERENCES vouchers(id), amount INTEGER NOT NULL CHECK(amount > 0));
                CREATE INDEX settlements_invoice ON invoice_settlements(invoice_id, id);
                PRAGMA user_version = 6;")?;
        }
        if version < 7 {
            tx.execute_batch("CREATE TABLE ledger_profiles(ledger_id INTEGER PRIMARY KEY REFERENCES ledgers(id), company_id INTEGER NOT NULL REFERENCES companies(id), mailing_name TEXT NOT NULL, address TEXT NOT NULL, postal_code TEXT NOT NULL, country TEXT NOT NULL, region TEXT NOT NULL, email TEXT NOT NULL, email_cc TEXT NOT NULL, phone TEXT NOT NULL, mobile TEXT NOT NULL, tax_id TEXT NOT NULL, tax_registration_type TEXT NOT NULL);
                CREATE TABLE ledger_profile_revisions(id INTEGER PRIMARY KEY, ledger_id INTEGER NOT NULL REFERENCES ledgers(id), company_id INTEGER NOT NULL REFERENCES companies(id), changed_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP, mailing_name TEXT NOT NULL, address TEXT NOT NULL, postal_code TEXT NOT NULL, country TEXT NOT NULL, region TEXT NOT NULL, email TEXT NOT NULL, email_cc TEXT NOT NULL, phone TEXT NOT NULL, mobile TEXT NOT NULL, tax_id TEXT NOT NULL, tax_registration_type TEXT NOT NULL);
                CREATE INDEX ledger_profile_revisions_ledger ON ledger_profile_revisions(ledger_id, id);
                PRAGMA user_version = 7;")?;
        }
        if version < 8 {
            tx.execute_batch("CREATE TABLE company_controls(company_id INTEGER PRIMARY KEY REFERENCES companies(id), opening_difference_ledger_id INTEGER NOT NULL UNIQUE REFERENCES ledgers(id));
                CREATE TABLE opening_balances(id INTEGER PRIMARY KEY, company_id INTEGER NOT NULL REFERENCES companies(id), ledger_id INTEGER NOT NULL REFERENCES ledgers(id), voucher_id INTEGER NOT NULL UNIQUE REFERENCES vouchers(id), date TEXT NOT NULL, amount INTEGER NOT NULL CHECK(amount != 0), UNIQUE(company_id, ledger_id));
                PRAGMA user_version = 8;")?;
        }
        if version < 9 {
            tx.execute_batch("CREATE TABLE invoice_revisions(id INTEGER PRIMARY KEY, company_id INTEGER NOT NULL REFERENCES companies(id), invoice_id INTEGER NOT NULL REFERENCES invoices(id), voucher_revision_id INTEGER NOT NULL REFERENCES voucher_revisions(id), changed_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP, kind TEXT NOT NULL, party_ledger_id INTEGER NOT NULL REFERENCES ledgers(id), trade_ledger_id INTEGER NOT NULL REFERENCES ledgers(id), tax_ledger_id INTEGER REFERENCES ledgers(id), tax_amount INTEGER NOT NULL);
                CREATE TABLE invoice_revision_lines(id INTEGER PRIMARY KEY, revision_id INTEGER NOT NULL REFERENCES invoice_revisions(id), item_id INTEGER NOT NULL REFERENCES stock_items(id), quantity INTEGER NOT NULL, unit_price INTEGER NOT NULL, amount INTEGER NOT NULL);
                CREATE INDEX invoice_revisions_invoice ON invoice_revisions(invoice_id, id);
                PRAGMA user_version = 9;")?;
        }
        if version < 10 {
            tx.execute_batch("CREATE TABLE imported_record_metadata(company_id INTEGER NOT NULL REFERENCES companies(id), kind TEXT NOT NULL, local_id INTEGER NOT NULL, guid TEXT NOT NULL, remote_id TEXT NOT NULL, master_id TEXT NOT NULL, alteration_id TEXT NOT NULL, PRIMARY KEY(company_id, kind, local_id));
                CREATE INDEX imported_record_guid ON imported_record_metadata(company_id, kind, guid);
                CREATE INDEX imported_record_remote_id ON imported_record_metadata(company_id, kind, remote_id);
                CREATE INDEX imported_record_master_id ON imported_record_metadata(company_id, kind, master_id);
                PRAGMA user_version = 10;")?;
        }
        if version < 11 {
            tx.execute_batch("CREATE TABLE stock_units(id INTEGER PRIMARY KEY, company_id INTEGER NOT NULL REFERENCES companies(id), symbol TEXT NOT NULL, formal_name TEXT NOT NULL, decimal_places INTEGER NOT NULL CHECK(decimal_places BETWEEN 0 AND 3), UNIQUE(company_id, symbol));
                CREATE TABLE stock_groups(id INTEGER PRIMARY KEY, company_id INTEGER NOT NULL REFERENCES companies(id), name TEXT NOT NULL, parent_id INTEGER REFERENCES stock_groups(id), UNIQUE(company_id, name));
                ALTER TABLE stock_items ADD COLUMN unit_id INTEGER REFERENCES stock_units(id);
                ALTER TABLE stock_items ADD COLUMN group_id INTEGER REFERENCES stock_groups(id);
                ALTER TABLE stock_items ADD COLUMN description TEXT NOT NULL DEFAULT '';
                INSERT INTO stock_groups(company_id, name) SELECT id, 'Primary' FROM companies;
                INSERT INTO stock_units(company_id, symbol, formal_name, decimal_places) SELECT DISTINCT company_id, unit, unit, 3 FROM stock_items;
                UPDATE stock_items SET unit_id = (SELECT id FROM stock_units WHERE company_id = stock_items.company_id AND symbol = stock_items.unit), group_id = (SELECT id FROM stock_groups WHERE company_id = stock_items.company_id AND name = 'Primary');
                PRAGMA user_version = 11;")?;
        }
        if version < 12 {
            tx.execute_batch("CREATE TABLE stock_item_revisions(id INTEGER PRIMARY KEY, company_id INTEGER NOT NULL REFERENCES companies(id), item_id INTEGER NOT NULL REFERENCES stock_items(id), changed_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP, name TEXT NOT NULL, group_id INTEGER NOT NULL REFERENCES stock_groups(id), description TEXT NOT NULL);
                CREATE INDEX stock_item_revisions_item ON stock_item_revisions(item_id, id);
                PRAGMA user_version = 12;")?;
        }
        if version < 13 {
            tx.execute_batch(
                "ALTER TABLE invoices ADD COLUMN due_date TEXT;
                ALTER TABLE invoice_revisions ADD COLUMN due_date TEXT;
                PRAGMA user_version = 13;",
            )?;
        }
        if version < 14 {
            tx.execute_batch("ALTER TABLE invoices ADD COLUMN credit_days INTEGER CHECK(credit_days BETWEEN 0 AND 4294967295);
                ALTER TABLE invoice_revisions ADD COLUMN credit_days INTEGER CHECK(credit_days BETWEEN 0 AND 4294967295);
                PRAGMA user_version = 14;")?;
        }
        if version < 15 {
            tx.execute_batch("CREATE TABLE stock_locations(id INTEGER PRIMARY KEY, company_id INTEGER NOT NULL REFERENCES companies(id), name TEXT NOT NULL, UNIQUE(company_id, name));
                INSERT INTO stock_locations(company_id, name) SELECT id, 'Main' FROM companies;
                ALTER TABLE stock_adjustments ADD COLUMN location_id INTEGER REFERENCES stock_locations(id);
                ALTER TABLE invoice_lines ADD COLUMN location_id INTEGER REFERENCES stock_locations(id);
                ALTER TABLE invoice_revision_lines ADD COLUMN location_id INTEGER REFERENCES stock_locations(id);
                UPDATE stock_adjustments SET location_id = (SELECT id FROM stock_locations WHERE company_id = stock_adjustments.company_id AND name = 'Main');
                UPDATE invoice_lines SET location_id = (SELECT sl.id FROM invoices i JOIN stock_locations sl ON sl.company_id = i.company_id AND sl.name = 'Main' WHERE i.id = invoice_lines.invoice_id);
                UPDATE invoice_revision_lines SET location_id = (SELECT sl.id FROM invoice_revisions r JOIN stock_locations sl ON sl.company_id = r.company_id AND sl.name = 'Main' WHERE r.id = invoice_revision_lines.revision_id);
                CREATE TABLE stock_transfers(id INTEGER PRIMARY KEY, company_id INTEGER NOT NULL REFERENCES companies(id), item_id INTEGER NOT NULL REFERENCES stock_items(id), from_location_id INTEGER NOT NULL REFERENCES stock_locations(id), to_location_id INTEGER NOT NULL REFERENCES stock_locations(id), date TEXT NOT NULL, quantity INTEGER NOT NULL CHECK(quantity > 0), reason TEXT NOT NULL, CHECK(from_location_id != to_location_id));
                CREATE INDEX stock_transfers_item ON stock_transfers(item_id, date);
                PRAGMA user_version = 15;")?;
        }
        if version < 16 {
            let ambiguous: bool = tx.read_row("SELECT EXISTS(SELECT 1 FROM invoice_settlements s LEFT JOIN invoices i ON i.id = s.invoice_id LEFT JOIN vouchers v ON v.id = s.voucher_id WHERE i.id IS NULL OR v.id IS NULL OR i.company_id != s.company_id OR v.company_id != s.company_id OR (SELECT count(*) FROM postings p WHERE p.voucher_id = s.voucher_id AND p.ledger_id != i.party_ledger_id) != 1 OR NOT EXISTS(SELECT 1 FROM postings p JOIN ledgers l ON l.id = p.ledger_id AND l.company_id = s.company_id WHERE p.voucher_id = s.voucher_id AND p.ledger_id != i.party_ledger_id))", [], |r| r.get(0))?;
            if ambiguous {
                return Err(Error::Validation(
                    "Existing settlement bank ledger is ambiguous; database was not upgraded"
                        .into(),
                ));
            }
            tx.execute_batch("CREATE TABLE invoice_settlements_new(id INTEGER PRIMARY KEY, company_id INTEGER NOT NULL REFERENCES companies(id), invoice_id INTEGER NOT NULL REFERENCES invoices(id), voucher_id INTEGER NOT NULL REFERENCES vouchers(id), bank_ledger_id INTEGER NOT NULL REFERENCES ledgers(id), amount INTEGER NOT NULL CHECK(amount > 0), UNIQUE(voucher_id, invoice_id));
                INSERT INTO invoice_settlements_new(id, company_id, invoice_id, voucher_id, bank_ledger_id, amount)
                    SELECT s.id, s.company_id, s.invoice_id, s.voucher_id, (SELECT p.ledger_id FROM postings p WHERE p.voucher_id = s.voucher_id AND p.ledger_id != i.party_ledger_id), s.amount FROM invoice_settlements s JOIN invoices i ON i.id = s.invoice_id;
                DROP TABLE invoice_settlements;
                ALTER TABLE invoice_settlements_new RENAME TO invoice_settlements;
                CREATE INDEX settlements_invoice ON invoice_settlements(invoice_id, id);
                PRAGMA user_version = 16;")?;
        }
        if version < 17 {
            tx.execute_batch("CREATE TABLE bank_clearances(posting_id INTEGER PRIMARY KEY REFERENCES postings(id), company_id INTEGER NOT NULL REFERENCES companies(id), cleared_on TEXT NOT NULL);
                CREATE TABLE bank_clearance_events(id INTEGER PRIMARY KEY, company_id INTEGER NOT NULL REFERENCES companies(id), voucher_id INTEGER NOT NULL REFERENCES vouchers(id), posting_id INTEGER NOT NULL, ledger_id INTEGER NOT NULL REFERENCES ledgers(id), amount INTEGER NOT NULL, voucher_date TEXT NOT NULL, previous_date TEXT, new_date TEXT, reason TEXT NOT NULL, changed_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP);
                CREATE INDEX bank_clearance_events_voucher ON bank_clearance_events(company_id, voucher_id, id);
                PRAGMA user_version = 17;")?;
        }
        if version < 18 {
            tx.execute_batch("CREATE TABLE bank_statement_entries(id INTEGER PRIMARY KEY, company_id INTEGER NOT NULL REFERENCES companies(id), ledger_id INTEGER NOT NULL REFERENCES ledgers(id), external_id TEXT NOT NULL, date TEXT NOT NULL, description TEXT NOT NULL, amount INTEGER NOT NULL CHECK(amount != 0), UNIQUE(company_id, ledger_id, external_id));
                CREATE INDEX bank_statement_ledger ON bank_statement_entries(company_id, ledger_id, date);
                CREATE TABLE bank_matches(posting_id INTEGER PRIMARY KEY REFERENCES postings(id), statement_id INTEGER NOT NULL UNIQUE REFERENCES bank_statement_entries(id), company_id INTEGER NOT NULL REFERENCES companies(id));
                CREATE TABLE bank_match_events(id INTEGER PRIMARY KEY, company_id INTEGER NOT NULL REFERENCES companies(id), statement_id INTEGER NOT NULL REFERENCES bank_statement_entries(id), voucher_id INTEGER NOT NULL REFERENCES vouchers(id), posting_id INTEGER NOT NULL, action TEXT NOT NULL CHECK(action IN ('match', 'unmatch')), reason TEXT NOT NULL, changed_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP);
                PRAGMA user_version = 18;")?;
        }
        if version < 19 {
            tx.execute_batch("CREATE TABLE invoice_adjustments(id INTEGER PRIMARY KEY, invoice_id INTEGER NOT NULL REFERENCES invoices(id), ledger_id INTEGER NOT NULL REFERENCES ledgers(id), amount INTEGER NOT NULL CHECK(amount != 0), description TEXT NOT NULL);
                CREATE INDEX invoice_adjustments_invoice ON invoice_adjustments(invoice_id, id);
                CREATE TABLE invoice_revision_adjustments(id INTEGER PRIMARY KEY, revision_id INTEGER NOT NULL REFERENCES invoice_revisions(id), ledger_id INTEGER NOT NULL REFERENCES ledgers(id), amount INTEGER NOT NULL CHECK(amount != 0), description TEXT NOT NULL);
                CREATE INDEX invoice_revision_adjustments_revision ON invoice_revision_adjustments(revision_id, id);
                PRAGMA user_version = 19;")?;
        }
        if version < 20 {
            tx.execute_batch("CREATE TABLE stock_batches(id INTEGER PRIMARY KEY, company_id INTEGER NOT NULL REFERENCES companies(id), item_id INTEGER NOT NULL REFERENCES stock_items(id), name TEXT NOT NULL, manufactured_on TEXT, expires_on TEXT, UNIQUE(company_id, item_id, name));
                ALTER TABLE stock_adjustments ADD COLUMN batch_id INTEGER REFERENCES stock_batches(id);
                ALTER TABLE invoice_lines ADD COLUMN batch_id INTEGER REFERENCES stock_batches(id);
                ALTER TABLE invoice_revision_lines ADD COLUMN batch_id INTEGER REFERENCES stock_batches(id);
                ALTER TABLE stock_transfers ADD COLUMN batch_id INTEGER REFERENCES stock_batches(id);
                CREATE INDEX stock_batches_item ON stock_batches(company_id, item_id, name);
                PRAGMA user_version = 20;")?;
        }
        if version < 21 {
            tx.execute_batch("CREATE TABLE bank_statement_openings(company_id INTEGER NOT NULL REFERENCES companies(id), ledger_id INTEGER NOT NULL REFERENCES ledgers(id), start_date TEXT NOT NULL, amount INTEGER NOT NULL, PRIMARY KEY(company_id, ledger_id));
                CREATE TABLE bank_statement_opening_events(id INTEGER PRIMARY KEY, company_id INTEGER NOT NULL REFERENCES companies(id), ledger_id INTEGER NOT NULL REFERENCES ledgers(id), previous_date TEXT, previous_amount INTEGER, new_date TEXT, new_amount INTEGER, reason TEXT NOT NULL, changed_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP);
                CREATE INDEX bank_statement_opening_events_ledger ON bank_statement_opening_events(company_id, ledger_id, id);
                PRAGMA user_version = 21;")?;
        }
        if version < 22 {
            tx.execute_batch("CREATE TABLE settlement_reversals(id INTEGER PRIMARY KEY, company_id INTEGER NOT NULL REFERENCES companies(id), settlement_voucher_id INTEGER NOT NULL UNIQUE REFERENCES vouchers(id), reversal_voucher_id INTEGER NOT NULL UNIQUE REFERENCES vouchers(id), reason TEXT NOT NULL, created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP);
                PRAGMA user_version = 22;")?;
        }
        if version < 23 {
            tx.execute_batch("ALTER TABLE invoice_lines ADD COLUMN trade_ledger_id INTEGER REFERENCES ledgers(id);
                ALTER TABLE invoice_revision_lines ADD COLUMN trade_ledger_id INTEGER REFERENCES ledgers(id);
                PRAGMA user_version = 23;")?;
        }
        if version < 24 {
            tx.execute_batch("CREATE TABLE invoice_line_allocations(id INTEGER PRIMARY KEY, line_id INTEGER NOT NULL REFERENCES invoice_lines(id), location_id INTEGER NOT NULL REFERENCES stock_locations(id), batch_id INTEGER REFERENCES stock_batches(id), quantity INTEGER NOT NULL CHECK(quantity > 0));
                INSERT INTO invoice_line_allocations(line_id, location_id, batch_id, quantity) SELECT id, location_id, batch_id, quantity FROM invoice_lines;
                CREATE INDEX invoice_line_allocations_line ON invoice_line_allocations(line_id, id);
                CREATE TABLE invoice_revision_line_allocations(id INTEGER PRIMARY KEY, revision_line_id INTEGER NOT NULL REFERENCES invoice_revision_lines(id), location_id INTEGER NOT NULL REFERENCES stock_locations(id), batch_id INTEGER REFERENCES stock_batches(id), quantity INTEGER NOT NULL CHECK(quantity > 0));
                INSERT INTO invoice_revision_line_allocations(revision_line_id, location_id, batch_id, quantity) SELECT id, location_id, batch_id, quantity FROM invoice_revision_lines;
                CREATE INDEX invoice_revision_line_allocations_line ON invoice_revision_line_allocations(revision_line_id, id);
                PRAGMA user_version = 24;")?;
        }
        if version < 25 {
            tx.execute_batch("ALTER TABLE invoice_lines ADD COLUMN discount_kind TEXT NOT NULL DEFAULT 'None' CHECK(discount_kind IN ('None','Fixed','Percent'));
                ALTER TABLE invoice_lines ADD COLUMN discount_value TEXT NOT NULL DEFAULT '';
                ALTER TABLE invoice_lines ADD COLUMN discount_amount INTEGER NOT NULL DEFAULT 0 CHECK(discount_amount >= 0);
                ALTER TABLE invoice_revision_lines ADD COLUMN discount_kind TEXT NOT NULL DEFAULT 'None' CHECK(discount_kind IN ('None','Fixed','Percent'));
                ALTER TABLE invoice_revision_lines ADD COLUMN discount_value TEXT NOT NULL DEFAULT '';
                ALTER TABLE invoice_revision_lines ADD COLUMN discount_amount INTEGER NOT NULL DEFAULT 0 CHECK(discount_amount >= 0);
                PRAGMA user_version = 25;")?;
        }
        if version < 26 {
            tx.execute_batch("CREATE TABLE company_profiles(company_id INTEGER PRIMARY KEY REFERENCES companies(id), address TEXT NOT NULL, region TEXT NOT NULL, postal_code TEXT NOT NULL, country TEXT NOT NULL, email TEXT NOT NULL, phone TEXT NOT NULL, tax_id TEXT NOT NULL, registration_type TEXT NOT NULL, financial_year_start TEXT NOT NULL, books_start TEXT NOT NULL);
                CREATE TABLE company_profile_revisions(id INTEGER PRIMARY KEY, company_id INTEGER NOT NULL REFERENCES companies(id), changed_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP, address TEXT NOT NULL, region TEXT NOT NULL, postal_code TEXT NOT NULL, country TEXT NOT NULL, email TEXT NOT NULL, phone TEXT NOT NULL, tax_id TEXT NOT NULL, registration_type TEXT NOT NULL, financial_year_start TEXT NOT NULL, books_start TEXT NOT NULL);
                CREATE INDEX company_profile_revisions_company ON company_profile_revisions(company_id, id);
                PRAGMA user_version = 26;")?;
        }
        if version < 27 {
            tx.execute_batch("CREATE TABLE voucher_reversals(id INTEGER PRIMARY KEY, company_id INTEGER NOT NULL REFERENCES companies(id), original_voucher_id INTEGER NOT NULL UNIQUE REFERENCES vouchers(id), reversal_voucher_id INTEGER NOT NULL UNIQUE REFERENCES vouchers(id), reason TEXT NOT NULL, created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP, CHECK(original_voucher_id != reversal_voucher_id));
                PRAGMA user_version = 27;")?;
        }
        if version < 28 {
            tx.execute_batch("CREATE TABLE ledger_revisions(id INTEGER PRIMARY KEY, company_id INTEGER NOT NULL REFERENCES companies(id), ledger_id INTEGER NOT NULL REFERENCES ledgers(id), name TEXT NOT NULL, group_id INTEGER REFERENCES account_groups(id), changed_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP);
                CREATE INDEX ledger_revisions_ledger ON ledger_revisions(company_id, ledger_id, id);
                PRAGMA user_version = 28;")?;
        }
        if version < 29 {
            tx.execute_batch("CREATE TABLE opening_balance_clears(id INTEGER PRIMARY KEY, company_id INTEGER NOT NULL REFERENCES companies(id), ledger_id INTEGER NOT NULL REFERENCES ledgers(id), original_voucher_id INTEGER NOT NULL UNIQUE REFERENCES vouchers(id), clearing_voucher_id INTEGER NOT NULL UNIQUE REFERENCES vouchers(id), reason TEXT NOT NULL, created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP, CHECK(original_voucher_id != clearing_voucher_id));
                CREATE INDEX opening_balance_clears_ledger ON opening_balance_clears(company_id, ledger_id, id);
                PRAGMA user_version = 29;")?;
        }
        if version < 30 {
            tx.execute_batch("CREATE TABLE price_lists(id INTEGER PRIMARY KEY, company_id INTEGER NOT NULL REFERENCES companies(id), name TEXT NOT NULL, UNIQUE(company_id, name));
                CREATE TABLE stock_prices(id INTEGER PRIMARY KEY, company_id INTEGER NOT NULL REFERENCES companies(id), price_list_id INTEGER NOT NULL REFERENCES price_lists(id), item_id INTEGER NOT NULL REFERENCES stock_items(id), effective_date TEXT NOT NULL, unit_price INTEGER NOT NULL CHECK(unit_price >= 0), reason TEXT NOT NULL, created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP);
                CREATE INDEX stock_prices_lookup ON stock_prices(company_id, price_list_id, item_id, effective_date, id);
                PRAGMA user_version = 30;")?;
        }
        if version < 31 {
            tx.execute_batch("CREATE TABLE ledger_terms(ledger_id INTEGER PRIMARY KEY REFERENCES ledgers(id), company_id INTEGER NOT NULL REFERENCES companies(id), credit_days INTEGER CHECK(credit_days BETWEEN 0 AND 4294967295), credit_limit INTEGER CHECK(credit_limit >= 0));
                CREATE TABLE ledger_term_revisions(id INTEGER PRIMARY KEY, company_id INTEGER NOT NULL REFERENCES companies(id), ledger_id INTEGER NOT NULL REFERENCES ledgers(id), credit_days INTEGER, credit_limit INTEGER, changed_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP);
                CREATE INDEX ledger_term_revisions_ledger ON ledger_term_revisions(company_id, ledger_id, id);
                PRAGMA user_version = 31;")?;
        }
        if version < 32 {
            tx.execute_batch("CREATE TABLE stock_reorder_rules(item_id INTEGER PRIMARY KEY REFERENCES stock_items(id), company_id INTEGER NOT NULL REFERENCES companies(id), enabled INTEGER NOT NULL CHECK(enabled IN (0,1)), reorder_level INTEGER NOT NULL CHECK(reorder_level >= 0), reorder_quantity INTEGER NOT NULL CHECK(reorder_quantity > 0));
                CREATE TABLE stock_reorder_revisions(id INTEGER PRIMARY KEY, company_id INTEGER NOT NULL REFERENCES companies(id), item_id INTEGER NOT NULL REFERENCES stock_items(id), enabled INTEGER NOT NULL CHECK(enabled IN (0,1)), reorder_level INTEGER NOT NULL, reorder_quantity INTEGER NOT NULL, changed_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP);
                CREATE INDEX stock_reorder_revisions_item ON stock_reorder_revisions(company_id, item_id, id);
                PRAGMA user_version = 32;")?;
        }
        if version < 33 {
            periods::migrate(&tx)?;
            tx.pragma_update(None, "user_version", 33)?;
        }
        if version < 34 {
            orders::migrate(&tx)?;
            tx.pragma_update(None, "user_version", 34)?;
        }
        if version < 35 {
            stock_counts::migrate(&tx)?;
            tx.pragma_update(None, "user_version", 35)?;
        }
        if version < 36 {
            invoice_reversals::migrate(&tx)?;
            tx.pragma_update(None, "user_version", 36)?;
        }
        if version < 37 {
            periods::normalize_voucher_dates(&tx)?;
            tx.pragma_update(None, "user_version", 37)?;
        }
        if version < 38 {
            costs::migrate(&tx)?;
            tx.pragma_update(None, "user_version", 38)?;
        }
        if version < 39 {
            valuation::migrate(&tx)?;
            tx.pragma_update(None, "user_version", 39)?;
        }
        if version < 40 {
            actual_cost::migrate(&tx)?;
            tx.pragma_update(None, "user_version", 40)?;
        }
        if version < 41 {
            advances::migrate(&tx)?;
            tx.pragma_update(None, "user_version", 41)?;
        }
        if version < 42 {
            advances::migrate_allocations(&tx)?;
            tx.pragma_update(None, "user_version", 42)?;
        }
        if version < 43 {
            advances::migrate_source_bill(&tx)?;
            tx.pragma_update(None, "user_version", 43)?;
        }
        if version < 44 {
            manufacturing::migrate(&tx)?;
            tx.pragma_update(None, "user_version", 44)?;
        }
        if version < 45 {
            budgets::migrate(&tx)?;
            tx.pragma_update(None, "user_version", 45)?;
        }
        if version < 46 {
            taxes::migrate(&tx)?;
            tx.pragma_update(None, "user_version", 46)?;
        }
        if version < 47 {
            tax_profiles::migrate(&tx)?;
            tx.pragma_update(None, "user_version", 47)?;
        }
        if version < 48 {
            payroll::migrate(&tx)?;
            tx.pragma_update(None, "user_version", 48)?;
        }
        if version < 49 {
            payroll_payments::migrate(&tx)?;
            tx.pragma_update(None, "user_version", 49)?;
        }
        if version < 50 {
            payroll::migrate_reversals(&tx)?;
            tx.pragma_update(None, "user_version", 50)?;
        }
        if version < 51 {
            currencies::migrate(&tx)?;
            tx.pragma_update(None, "user_version", 51)?;
        }
        if version < 52 {
            cash_flow::migrate(&tx)?;
            tx.pragma_update(None, "user_version", 52)?;
        }
        if version < 53 {
            tx.execute_batch(
                "ALTER TABLE stock_locations ADD COLUMN parent_id INTEGER REFERENCES stock_locations(id)",
            )?;
            tx.pragma_update(None, "user_version", 53)?;
        }
        if version < 54 {
            recurring::migrate(&tx)?;
            tx.pragma_update(None, "user_version", 54)?;
        }
        if version < 55 {
            quotations::migrate(&tx)?;
            tx.pragma_update(None, "user_version", 55)?;
        }
        if version < 56 {
            stock_notes::migrate(&tx)?;
            tx.pragma_update(None, "user_version", 56)?;
        }
        if version < 57 {
            stock_notes::migrate_partial_invoicing(&tx)?;
            tx.pragma_update(None, "user_version", 57)?;
        }
        if version < 58 {
            opening_bills::migrate(&tx)?;
            tx.pragma_update(None, "user_version", 58)?;
        }
        if version < 59 {
            invoice_credits::migrate(&tx)?;
            tx.pragma_update(None, "user_version", 59)?;
        }
        if version < 60 {
            stock_returns::migrate(&tx)?;
            tx.pragma_update(None, "user_version", 60)?;
        }
        if version < 61 {
            invoice_returns::migrate(&tx)?;
            tx.pragma_update(None, "user_version", 61)?;
        }
        if version < 62 {
            invoice_refunds::migrate(&tx)?;
            tx.pragma_update(None, "user_version", 62)?;
        }
        if version < 63 {
            invoice_credit_allocations::migrate(&tx)?;
            tx.pragma_update(None, "user_version", 63)?;
        }
        if version < 64 {
            stock_notes::migrate_combined_billing(&tx)?;
            tx.pragma_update(None, "user_version", 64)?;
        }
        if version < 65 {
            orders::migrate_line_closures(&tx)?;
            tx.pragma_update(None, "user_version", 65)?;
        }
        if version < 66 {
            stock_reservations::migrate(&tx)?;
            tx.pragma_update(None, "user_version", 66)?;
        }
        if version < 67 {
            orders::migrate_amendments(&tx)?;
            tx.pragma_update(None, "user_version", 67)?;
        }
        if version < 68 {
            stock_transit::migrate(&tx)?;
            tx.pragma_update(None, "user_version", 68)?;
        }
        if version < 69 {
            stock_policy::migrate(&tx)?;
            tx.pragma_update(None, "user_version", 69)?;
        }
        if version < 70 {
            stock_reservations::migrate_expiry(&tx)?;
            tx.pragma_update(None, "user_version", 70)?;
        }
        if version < 71 {
            quotations::migrate_revisions(&tx)?;
            tx.pragma_update(None, "user_version", 71)?;
        }
        if version < 72 {
            tx.execute_batch(
                "ALTER TABLE postings ADD COLUMN is_party INTEGER NOT NULL DEFAULT 0 CHECK(is_party IN (0, 1));
                 ALTER TABLE revision_postings ADD COLUMN is_party INTEGER NOT NULL DEFAULT 0 CHECK(is_party IN (0, 1));
                 ALTER TABLE recurring_journal_lines ADD COLUMN is_party INTEGER NOT NULL DEFAULT 0 CHECK(is_party IN (0, 1));",
            )?;
            tx.pragma_update(None, "user_version", 72)?;
        }
        if version < 73 {
            tx.execute_batch(
                "ALTER TABLE invoices ADD COLUMN bill_reference TEXT
                     CHECK(bill_reference IS NULL OR length(trim(bill_reference)) > 0);
                 ALTER TABLE invoice_revisions ADD COLUMN bill_reference TEXT
                     CHECK(bill_reference IS NULL OR length(trim(bill_reference)) > 0);",
            )?;
            tx.pragma_update(None, "user_version", 73)?;
        }
        if version < 74 {
            tx.execute_batch(
                "ALTER TABLE invoices ADD COLUMN entry_mode TEXT NOT NULL DEFAULT 'Invoice'
                     CHECK(entry_mode IN ('Invoice', 'Voucher'));
                 ALTER TABLE invoice_revisions ADD COLUMN entry_mode TEXT NOT NULL DEFAULT 'Invoice'
                     CHECK(entry_mode IN ('Invoice', 'Voucher'));",
            )?;
            tx.pragma_update(None, "user_version", 74)?;
        }
        if version < 75 {
            bill_splits::migrate(&tx)?;
            tx.pragma_update(None, "user_version", 75)?;
        }
        if version < 76 {
            bill_splits::migrate_advances(&tx)?;
            tx.pragma_update(None, "user_version", 76)?;
        }
        if version < 77 {
            bill_splits::migrate_credits(&tx)?;
            tx.pragma_update(None, "user_version", 77)?;
        }
        if version < 78 {
            advances::migrate_combined_reversal_guard(&tx)?;
            tx.pragma_update(None, "user_version", 78)?;
        }
        if version < 79 {
            advances::migrate_source_bill_terms(&tx)?;
            tx.pragma_update(None, "user_version", 79)?;
        }
        if version < 80 {
            opening::migrate_on_account(&tx)?;
            tx.pragma_update(None, "user_version", 80)?;
        }
        if version < 81 {
            advances::migrate_opening_advances(&tx)?;
            tx.pragma_update(None, "user_version", 81)?;
        }
        if version < 82 {
            advances::migrate_advance_vouchers(&tx)?;
            tx.pragma_update(None, "user_version", 82)?;
        }
        if version < 83 {
            settlement_discounts::migrate(&tx)?;
            tx.pragma_update(None, "user_version", 83)?;
        }
        if version < 84 {
            bill_notes::migrate(&tx)?;
            tx.pragma_update(None, "user_version", 84)?;
        }
        if version < 85 {
            exchange::migrate_voucher_keys(&tx)?;
            tx.pragma_update(None, "user_version", 85)?;
        }
        if version < 86 {
            bill_note_credits::migrate(&tx)?;
            tx.pragma_update(None, "user_version", 86)?;
        }
        if version < 87 {
            bill_note_refunds::migrate(&tx)?;
            tx.pragma_update(None, "user_version", 87)?;
        }
        if version < 88 {
            invoice_returns::migrate_voucher_links(&tx)?;
            tx.pragma_update(None, "user_version", 88)?;
        }
        if version < 89 {
            inventory::migrate_external_invoice_references(&tx)?;
            tx.pragma_update(None, "user_version", 89)?;
        }
        if version < 90 {
            taxes::migrate_source_rates(&tx)?;
            tx.pragma_update(None, "user_version", 90)?;
        }
        if version < 91 {
            stock_units::migrate(&tx)?;
            inventory::migrate_invoice_rate_basis(&tx)?;
            tx.pragma_update(None, "user_version", 91)?;
        }
        if version < 92 {
            inventory::migrate_invoice_billed_quantities(&tx)?;
            tx.pragma_update(None, "user_version", 92)?;
        }
        tx.commit()?;
        if version < 93 {
            invoice_quantities::migrate(&mut conn)?;
        }
        if version < 94 {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let current: i64 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
            if current < 94 {
                invoice_stock_links::migrate(&tx)?;
                tx.pragma_update(None, "user_version", 94)?;
            }
            tx.commit()?;
        }
        if version < 107 {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let current: i64 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
            if current < 95 {
                invoice_returns::migrate_stock_links(&tx)?;
            }
            if current < 96 {
                exchange::migrate_stock_tracking(&tx)?;
            }
            if current < 97 {
                orders::migrate_delivery_lots(&tx)?;
            }
            if current < 98 {
                order_lots::migrate(&tx)?;
                tx.pragma_update(None, "user_version", 98)?;
            }
            if current < 99 {
                orders::migrate_invoice_allocations(&tx)?;
                tx.pragma_update(None, "user_version", 99)?;
            }
            if current < 100 {
                stock_notes::migrate_order_allocations(&tx)?;
                tx.pragma_update(None, "user_version", 100)?;
            }
            if current < 101 {
                exchange::migrate_trade_defaults(&tx)?;
                tx.pragma_update(None, "user_version", 101)?;
            }
            if current < 102 {
                exchange::migrate_stock_rejections(&tx)?;
                tx.pragma_update(None, "user_version", 102)?;
            }
            if current < 103 {
                stock_counts::migrate_locations_and_modes(&tx)?;
                tx.pragma_update(None, "user_version", 103)?;
            }
            if current < 104 {
                stock_journals::migrate(&tx)?;
                tx.pragma_update(None, "user_version", 104)?;
            }
            if current < 105 {
                stock_journals::migrate_reversals(&tx)?;
                tx.pragma_update(None, "user_version", 105)?;
            }
            if current < 106 {
                cancelled_vouchers::migrate(&tx)?;
                tx.pragma_update(None, "user_version", 106)?;
            }
            if current < 107 {
                cancelled_vouchers::migrate_optional(&tx)?;
                tx.pragma_update(None, "user_version", 107)?;
            }
            tx.commit()?;
        }
        if version < SCHEMA_VERSION {
            type Migration = fn(&Connection) -> Result<()>;
            const STEPS: &[(i64, Migration)] = &[
                (108, details::migrate),
                (109, gst::migrate),
                (110, migration::migrate),
                (111, access::migrate),
                (112, salaries::migrate),
                (113, held::migrate),
                (114, tds::migrate),
                (115, indexes::migrate),
                (116, gst::migrate_reverse),
                (117, auto_backup::migrate),
                (118, print_setup::migrate),
                (119, payroll_returns::migrate),
                (120, pricing::migrate),
                (121, foreign_trade::migrate),
                (122, attachments::migrate),
                (123, item_labels::migrate),
                (124, payroll_returns::migrate_earlier),
                (125, gst::migrate_payment),
                (126, gst::migrate_advances),
                (127, costs::migrate_categories),
                (128, assets::migrate),
                (129, salaries::migrate_slabs),
                (130, gst::migrate_filing),
                (131, payroll_returns::migrate_declarations),
                (132, job_work::migrate),
                (133, held::migrate_scenarios),
                (134, budgets::migrate_groups),
                (135, group_companies::migrate),
                (136, tds_returns::migrate),
                (137, supplier_dues::migrate),
                (138, gst::migrate_registrations),
                (139, print_setup::migrate_bank),
                (141, indexes::migrate),
                // More records are written to the audit log.
                (142, |_| Ok(())),
                (143, gst::migrate_ims),
                (144, views::migrate),
                (145, cost_classes::migrate),
                (146, voucher_classes::migrate),
                (147, foreign_tax::migrate),
                (148, work_records::migrate),
                (149, tally_export::migrate),
                (150, enquiry::migrate),
                (151, undo::migrate),
                (152, proposals::migrate),
                (153, manufacturing::add_by_products),
                (154, controls::migrate),
                (155, invoice_extras::migrate),
                (156, stock_extras::migrate),
                (157, gst::migrate_series),
                (158, leave::migrate),
                (159, held::migrate_entries),
                (160, settlement_discounts::allow_gains),
                (161, stock_extras::migrate_transit),
                (162, gst::migrate_note_series),
                (163, leave::migrate_carry),
                (164, leave::migrate_pro_rata),
            ];
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let current: i64 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
            for &(target, step) in STEPS {
                if current < target {
                    step(&tx)?;
                    tx.pragma_update(None, "user_version", target)?;
                }
            }
            access::record_changes(&tx)?;
            tx.commit()?;
        }
        Ok(Self {
            conn: conn.into(),
            session,
            registration: Default::default(),
            kept: Default::default(),
            undo: Default::default(),
        })
    }
    pub fn create_company(&self, name: &str) -> Result<i64> {
        let name = required(name, "Company name")?;
        let tx = self.conn.unchecked_transaction()?;
        tx.change("INSERT INTO companies(name) VALUES (?1)", [name])?;
        let id = tx.last_insert_rowid();
        seed_groups(&tx, id)?;
        inventory::seed_stock_groups(&tx, id)?;
        inventory::seed_stock_locations(&tx, id)?;
        tx.commit()?;
        Ok(id)
    }
    pub fn companies(&self) -> Result<Vec<Company>> {
        let mut s = self
            .conn
            .prepare_cached("SELECT id, name FROM companies ORDER BY name")?;
        let rows = s
            .query_map([], |r| {
                Ok(Company {
                    id: r.get(0)?,
                    name: r.get(1)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }
    pub fn create_ledger(&self, company_id: i64, name: &str, category: Category) -> Result<i64> {
        let group_id: i64 = self.conn.read_row("SELECT id FROM account_groups WHERE company_id = ?1 AND name = ?2 AND parent_id IS NULL", params![company_id, category.as_str()], |r| r.get(0))?;
        self.create_ledger_in_group(company_id, name, group_id)
    }
    pub fn create_ledger_in_group(
        &self,
        company_id: i64,
        name: &str,
        group_id: i64,
    ) -> Result<i64> {
        let name = required(name, "Ledger name")?;
        if opening::is_control_name(name) {
            return Err(Error::Validation(
                "That ledger name is reserved for opening balances".into(),
            ));
        }
        let category: String = self
            .conn
            .read_row(
                "SELECT category FROM account_groups WHERE id = ?1 AND company_id = ?2",
                params![group_id, company_id],
                |r| r.get(0),
            )
            .map_err(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => {
                    Error::Validation("Group not found in the selected company".into())
                }
                other => Error::Database(other),
            })?;
        self.conn.change(
            "INSERT INTO ledgers(company_id, name, category, group_id) VALUES (?1, ?2, ?3, ?4)",
            params![company_id, name, category, group_id],
        )?;
        Ok(self.conn.last_insert_rowid())
    }
    pub fn ledgers(&self, company_id: i64) -> Result<Vec<Ledger>> {
        let mut s = self.conn.prepare_cached(
            "SELECT id, name, category, group_id FROM ledgers WHERE company_id = ?1 ORDER BY name",
        )?;
        let rows = s
            .query_map([company_id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get::<_, String>(2)?, r.get(3)?))
            })?
            .collect::<rusqlite::Result<Vec<(i64, String, String, Option<i64>)>>>()?;
        rows.into_iter()
            .map(|(id, name, category, group_id)| {
                Ok(Ledger {
                    id,
                    name,
                    category: Category::parse(&category)?,
                    group_id,
                })
            })
            .collect()
    }
    pub fn account_groups(&self, company_id: i64) -> Result<Vec<AccountGroup>> {
        let mut stmt = self.conn.prepare_cached("SELECT id, name, category, parent_id FROM account_groups WHERE company_id = ?1 ORDER BY name")?;
        let rows = stmt
            .query_map([company_id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get::<_, String>(2)?, r.get(3)?))
            })?
            .collect::<rusqlite::Result<Vec<(i64, String, String, Option<i64>)>>>()?;
        rows.into_iter()
            .map(|(id, name, category, parent_id)| {
                Ok(AccountGroup {
                    id,
                    name,
                    parent_id,
                    category: Category::parse(&category)?,
                })
            })
            .collect()
    }
    pub fn create_group(
        &self,
        company_id: i64,
        name: &str,
        parent_id: Option<i64>,
        root_category: Category,
    ) -> Result<i64> {
        let name = required(name, "Group name")?;
        let category = if let Some(parent) = parent_id {
            self.conn
                .read_row(
                    "SELECT category FROM account_groups WHERE id = ?1 AND company_id = ?2",
                    params![parent, company_id],
                    |r| r.get::<_, String>(0),
                )
                .map_err(|e| match e {
                    rusqlite::Error::QueryReturnedNoRows => {
                        Error::Validation("Parent group not found in the selected company".into())
                    }
                    other => Error::Database(other),
                })?
        } else {
            root_category.as_str().to_owned()
        };
        self.conn.change("INSERT INTO account_groups(company_id, name, category, parent_id) VALUES (?1, ?2, ?3, ?4)", params![company_id, name, category, parent_id])?;
        Ok(self.conn.last_insert_rowid())
    }
    pub fn post_voucher(
        &mut self,
        company_id: i64,
        date: &str,
        narration: &str,
        postings: &[Posting],
    ) -> Result<i64> {
        self.post_typed_voucher(company_id, VoucherKind::Journal, date, narration, postings)
    }
    pub fn post_typed_voucher(
        &mut self,
        company_id: i64,
        kind: VoucherKind,
        date: &str,
        narration: &str,
        postings: &[Posting],
    ) -> Result<i64> {
        self.post_voucher_with_reference(company_id, kind, "", date, narration, postings)
    }
    pub fn post_voucher_with_reference(
        &mut self,
        company_id: i64,
        kind: VoucherKind,
        reference: &str,
        date: &str,
        narration: &str,
        postings: &[Posting],
    ) -> Result<i64> {
        self.post_voucher_draft(
            company_id,
            VoucherDraft {
                kind,
                reference,
                date,
                narration,
                postings,
                party_lines: &[],
            },
        )
    }
    pub fn post_voucher_draft(&mut self, company_id: i64, draft: VoucherDraft<'_>) -> Result<i64> {
        let tx = self.conn.transaction()?;
        let id = insert_voucher_draft(&tx, company_id, draft)?;
        tx.commit()?;
        Ok(id)
    }
    /// Replace a voucher and its postings in one transaction.
    pub fn update_voucher(
        &mut self,
        company_id: i64,
        voucher_id: i64,
        date: &str,
        narration: &str,
        postings: &[Posting],
    ) -> Result<()> {
        let kind: String = self
            .conn
            .read_row(
                "SELECT kind FROM vouchers WHERE id = ?1 AND company_id = ?2",
                params![voucher_id, company_id],
                |r| r.get(0),
            )
            .map_err(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => {
                    Error::Validation("Voucher not found in the selected company".into())
                }
                other => Error::Database(other),
            })?;
        self.update_typed_voucher(
            company_id,
            voucher_id,
            VoucherKind::parse(&kind)?,
            date,
            narration,
            postings,
        )
    }
    pub fn update_typed_voucher(
        &mut self,
        company_id: i64,
        voucher_id: i64,
        kind: VoucherKind,
        date: &str,
        narration: &str,
        postings: &[Posting],
    ) -> Result<()> {
        let reference: String = self
            .conn
            .read_row(
                "SELECT reference FROM vouchers WHERE id = ?1 AND company_id = ?2",
                params![voucher_id, company_id],
                |r| r.get(0),
            )
            .map_err(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => {
                    Error::Validation("Voucher not found in the selected company".into())
                }
                other => Error::Database(other),
            })?;
        self.update_voucher_with_reference(
            company_id, voucher_id, kind, &reference, date, narration, postings,
        )
    }
    pub fn update_voucher_with_reference(
        &mut self,
        company_id: i64,
        voucher_id: i64,
        kind: VoucherKind,
        reference: &str,
        date: &str,
        narration: &str,
        postings: &[Posting],
    ) -> Result<()> {
        self.save_voucher_revision(
            company_id,
            voucher_id,
            VoucherDraft {
                kind,
                reference,
                date,
                narration,
                postings,
                party_lines: &[],
            },
            false,
        )
    }
    pub fn update_voucher_draft(
        &mut self,
        company_id: i64,
        voucher_id: i64,
        draft: VoucherDraft<'_>,
    ) -> Result<()> {
        self.save_voucher_revision(company_id, voucher_id, draft, true)
    }
    fn save_voucher_revision(
        &mut self,
        company_id: i64,
        voucher_id: i64,
        draft: VoucherDraft<'_>,
        edit_party_lines: bool,
    ) -> Result<()> {
        let date = validate_voucher(draft.date, draft.postings)?;
        let tx = self.conn.transaction()?;
        check_ledgers(&tx, company_id, draft.postings)?;
        opening::check_no_control_postings(&tx, company_id, draft.postings)?;
        let invoice_backed: bool = tx.read_row(
            "SELECT EXISTS(SELECT 1 FROM invoices WHERE voucher_id = ?1 AND company_id = ?2 UNION ALL SELECT 1 FROM invoice_settlements WHERE voucher_id = ?1 AND company_id = ?2 UNION ALL SELECT 1 FROM settlement_reversals WHERE reversal_voucher_id = ?1 AND company_id = ?2 UNION ALL SELECT 1 FROM invoice_reversals WHERE reversal_voucher_id = ?1 AND company_id = ?2 UNION ALL SELECT 1 FROM advance_vouchers WHERE company_id = ?2 AND ?1 IN (voucher_id, reversal_voucher_id) UNION ALL SELECT 1 FROM payroll_accruals WHERE company_id = ?2 AND ?1 IN (voucher_id, reversal_voucher_id) UNION ALL SELECT 1 FROM payroll_payments WHERE company_id = ?2 AND ?1 IN (voucher_id, reversal_voucher_id) UNION ALL SELECT 1 FROM foreign_vouchers WHERE voucher_id = ?1 AND company_id = ?2 UNION ALL SELECT 1 FROM opening_balances WHERE voucher_id = ?1 AND company_id = ?2 UNION ALL SELECT 1 FROM voucher_reversals WHERE company_id = ?2 AND (original_voucher_id = ?1 OR reversal_voucher_id = ?1) UNION ALL SELECT 1 FROM opening_balance_clears WHERE company_id = ?2 AND (original_voucher_id = ?1 OR clearing_voucher_id = ?1))",
            params![voucher_id, company_id],
            |r| r.get(0),
        )?;
        if invoice_backed
            || invoice_credits::is_linked_voucher(&tx, company_id, voucher_id)?
            || bill_notes::is_bill_note(&tx, company_id, voucher_id)?
            || bill_note_refunds::is_linked(&tx, company_id, voucher_id)?
            || recurring::contains_voucher(&tx, company_id, voucher_id)?
        {
            return Err(Error::Validation(
                "This voucher belongs to an invoice, settlement or other record. Change an invoice with invoice update; delete others with voucher delete and enter them again".into(),
            ));
        }
        banking::ensure_no_bank_clearance(&tx, company_id, voucher_id)?;
        if !edit_party_lines
            && tx.read_row(
                "SELECT EXISTS(SELECT 1 FROM postings WHERE voucher_id = ?1 AND is_party = 1)",
                [voucher_id],
                |row| row.get::<_, bool>(0),
            )?
        {
            return Err(Error::Validation(
                "Use a voucher draft with the party lines to edit this voucher".into(),
            ));
        }
        let saved = tx.change("INSERT INTO voucher_revisions(voucher_id, company_id, date, narration, kind, reference) SELECT id, company_id, date, narration, kind, reference FROM vouchers WHERE id = ?1 AND company_id = ?2", params![voucher_id, company_id])?;
        if saved != 1 {
            return Err(Error::Validation(
                "Voucher not found in the selected company".into(),
            ));
        }
        let revision_id = tx.last_insert_rowid();
        tx.change("INSERT INTO revision_postings(revision_id, ledger_id, amount, is_party) SELECT ?1, ledger_id, amount, is_party FROM postings WHERE voucher_id = ?2 ORDER BY id", params![revision_id, voucher_id])?;
        let changed = tx.change(
            "UPDATE vouchers SET date = ?1, narration = ?2, kind = ?5, reference = ?6 WHERE id = ?3 AND company_id = ?4",
            params![
                date.format("%Y-%m-%d").to_string(),
                draft.narration.trim(),
                voucher_id,
                company_id,
                draft.kind.as_str(),
                draft.reference.trim()
            ],
        )?;
        if changed != 1 {
            return Err(Error::Validation(
                "Voucher not found in the selected company".into(),
            ));
        }
        details::fit_bill_references(&tx, voucher_id, draft.postings)?;
        let shared = costs::take_allocations(&tx, company_id, voucher_id)?;
        tx.change("DELETE FROM postings WHERE voucher_id = ?1", [voucher_id])?;
        tx.change("DELETE FROM gst_lines WHERE voucher_id = ?1", [voucher_id])?;
        write_voucher_postings(&tx, voucher_id, draft.postings, draft.party_lines)?;
        costs::give_allocations(&tx, company_id, voucher_id, &shared)?;
        tx.commit()?;
        Ok(())
    }
    /// Read only vouchers belonging to the given company, newest first.
    /// The vouchers entered last, newest first.
    /// How many vouchers there are up to a day, and the latest few by date.
    pub fn latest_in_day_book(
        &self,
        company: i64,
        through: &str,
        limit: u32,
    ) -> Result<(usize, Vec<DayBookEntry>)> {
        let through = parse_date(through)?.to_string();
        let count: i64 = self.conn.read_row(
            "SELECT COUNT(*) FROM vouchers WHERE company_id = ?1 AND date <= ?2",
            params![company, through],
            |r| r.get(0),
        )?;
        let ids = self
            .conn
            .prepare_cached(
                "SELECT id FROM vouchers WHERE company_id = ?1 AND date <= ?2
                 ORDER BY date DESC, id DESC LIMIT ?3",
            )?
            .query_map(params![company, through, limit], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<i64>>>()?;
        let mut entries = Vec::new();
        for id in ids {
            if let Some(voucher) = self.voucher(company, id)? {
                let debit_total = voucher
                    .postings
                    .iter()
                    .map(|p| i128::from(p.amount.max(0)))
                    .sum();
                entries.push(DayBookEntry {
                    credit_total: debit_total,
                    voucher,
                    debit_total,
                });
            }
        }
        Ok((usize::try_from(count).unwrap_or(0), entries))
    }
    pub fn latest_vouchers(&self, company: i64, limit: u32) -> Result<Vec<Voucher>> {
        let ids = self
            .conn
            .prepare_cached(
                "SELECT id FROM vouchers WHERE company_id = ?1 ORDER BY id DESC LIMIT ?2",
            )?
            .query_map(params![company, limit], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<i64>>>()?;
        ids.into_iter()
            .filter_map(|id| self.voucher(company, id).transpose())
            .collect()
    }
    pub fn vouchers(&self, company_id: i64) -> Result<Vec<Voucher>> {
        let mut stmt = self.conn.prepare_cached("SELECT id, date, narration, kind, reference FROM vouchers WHERE company_id = ?1 ORDER BY date DESC, id DESC")?;
        let rows = stmt
            .query_map([company_id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })?
            .collect::<rusqlite::Result<Vec<(i64, String, String, String, String)>>>()?;
        let mut lines = std::collections::HashMap::<i64, (Vec<Posting>, Vec<usize>)>::new();
        let mut postings_stmt = self.conn.prepare_cached(
            "SELECT p.voucher_id, p.ledger_id, p.amount, p.is_party FROM postings p
             JOIN vouchers v ON v.id = p.voucher_id WHERE v.company_id = ?1 ORDER BY p.id",
        )?;
        let mut posted = postings_stmt.query([company_id])?;
        while let Some(row) = posted.next()? {
            let (postings, party_lines) = lines.entry(row.get(0)?).or_default();
            if row.get::<_, bool>(3)? {
                party_lines.push(postings.len());
            }
            postings.push(Posting {
                ledger_id: row.get(1)?,
                amount: row.get(2)?,
            });
        }
        let mut vouchers = Vec::with_capacity(rows.len());
        for (id, date, narration, kind, reference) in rows {
            let (postings, party_lines) = lines.remove(&id).unwrap_or_default();
            vouchers.push(Voucher {
                id,
                kind: VoucherKind::parse(&kind)?,
                reference,
                date,
                narration,
                postings,
                party_lines,
            });
        }
        // Older databases may contain valid dates without zero-padding.
        for voucher in &mut vouchers {
            voucher.date = parse_date(&voucher.date)?.format("%Y-%m-%d").to_string();
        }
        vouchers.sort_by(|a, b| b.date.cmp(&a.date).then_with(|| b.id.cmp(&a.id)));
        Ok(vouchers)
    }
    /// One voucher, if the company has it.
    pub fn voucher(&self, company: i64, id: i64) -> Result<Option<Voucher>> {
        use rusqlite::OptionalExtension;
        let row: Option<(String, String, String, String)> = self
            .conn
            .read_row(
                "SELECT date, narration, kind, reference FROM vouchers
                 WHERE company_id = ?1 AND id = ?2",
                params![company, id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let Some((date, narration, kind, reference)) = row else {
            return Ok(None);
        };
        let mut statement = self.conn.prepare_cached(
            "SELECT ledger_id, amount, is_party FROM postings WHERE voucher_id = ?1 ORDER BY id",
        )?;
        let (postings, party_lines) = read_voucher_postings(&mut statement.query([id])?)?;
        Ok(Some(Voucher {
            id,
            kind: VoucherKind::parse(&kind)?,
            reference,
            date,
            narration,
            postings,
            party_lines,
        }))
    }
    /// Search voucher history in an inclusive date range.
    pub fn day_book(
        &self,
        company_id: i64,
        start: Option<&str>,
        end: Option<&str>,
        kind: Option<VoucherKind>,
        search: &str,
    ) -> Result<Vec<DayBookEntry>> {
        let start = start.map(parse_date).transpose()?;
        let end = end.map(parse_date).transpose()?;
        if matches!((start, end), (Some(a), Some(b)) if a > b) {
            return Err(Error::Validation(
                "The start date must not be after the end date".into(),
            ));
        }
        let search = search.trim().to_lowercase();
        let mut entries = Vec::new();
        for voucher in self.vouchers(company_id)? {
            let date = parse_date(&voucher.date)?;
            if start.is_some_and(|v| date < v)
                || end.is_some_and(|v| date > v)
                || kind.is_some_and(|v| v != voucher.kind)
            {
                continue;
            }
            if !search.is_empty()
                && !voucher.reference.to_lowercase().contains(&search)
                && !voucher.narration.to_lowercase().contains(&search)
                && !voucher.id.to_string().contains(&search)
            {
                continue;
            }
            let debit_total = voucher
                .postings
                .iter()
                .filter(|p| p.amount > 0)
                .map(|p| i128::from(p.amount))
                .sum();
            let credit_total = voucher
                .postings
                .iter()
                .filter(|p| p.amount < 0)
                .map(|p| -i128::from(p.amount))
                .sum();
            entries.push(DayBookEntry {
                voucher,
                debit_total,
                credit_total,
            });
        }
        Ok(entries)
    }
    pub fn voucher_revisions(
        &self,
        company_id: i64,
        voucher_id: i64,
    ) -> Result<Vec<VoucherRevision>> {
        let mut stmt = self.conn.prepare_cached("SELECT id, changed_at, date, narration, kind, reference FROM voucher_revisions WHERE company_id = ?1 AND voucher_id = ?2 ORDER BY id DESC")?;
        let rows = stmt
            .query_map(params![company_id, voucher_id], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<(i64, String, String, String, String, String)>>>()?;
        let mut posting_stmt = self.conn.prepare_cached(
            "SELECT ledger_id, amount, is_party FROM revision_postings WHERE revision_id = ?1 ORDER BY id",
        )?;
        let mut revisions = Vec::with_capacity(rows.len());
        for (revision_id, changed_at, date, narration, kind, reference) in rows {
            let (postings, party_lines) =
                read_voucher_postings(&mut posting_stmt.query([revision_id])?)?;
            revisions.push(VoucherRevision {
                changed_at,
                voucher: Voucher {
                    id: voucher_id,
                    kind: VoucherKind::parse(&kind)?,
                    reference,
                    date,
                    narration,
                    postings,
                    party_lines,
                },
            });
        }
        Ok(revisions)
    }
    pub fn balances(&self, company_id: i64) -> Result<Vec<Balance>> {
        self.balances_in_period(company_id, None, None)
    }
    /// Entries in date and voucher order, including a calculated opening balance.
    pub fn ledger_register(
        &self,
        company_id: i64,
        ledger_id: i64,
        start: Option<&str>,
        end: Option<&str>,
    ) -> Result<LedgerRegister> {
        let start = start.map(parse_date).transpose()?;
        let end = end.map(parse_date).transpose()?;
        if matches!((start, end), (Some(a), Some(b)) if a > b) {
            return Err(Error::Validation(
                "The start date must not be after the end date".into(),
            ));
        }
        let ledger = self
            .ledgers(company_id)?
            .into_iter()
            .find(|l| l.id == ledger_id)
            .ok_or_else(|| Error::Validation("Ledger not found in the selected company".into()))?;
        let mut opening_balance = 0_i128;
        let mut running = 0_i128;
        let mut entries = Vec::new();
        let mut statement = self.conn.prepare_cached(
            "SELECT v.date, v.id, v.reference, v.narration, p.amount FROM postings p
             JOIN vouchers v ON v.id = p.voucher_id
             WHERE p.ledger_id = ?1 AND v.company_id = ?2 ORDER BY p.id",
        )?;
        let mut rows = statement.query([ledger_id, company_id])?;
        let mut posted = Vec::new();
        while let Some(r) = rows.next()? {
            let date = parse_date(&r.get::<_, String>(0)?)?;
            if end.is_none_or(|v| date <= v) {
                let text: (i64, String, String, i64) = (r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?);
                posted.push((date, text));
            }
        }
        // Stable, so the lines of one voucher keep their order.
        posted.sort_by_key(|(date, (voucher, ..))| (*date, *voucher));
        for (date, (voucher_id, reference, narration, amount)) in posted {
            running += i128::from(amount);
            if start.is_some_and(|v| date < v) {
                opening_balance = running;
            } else {
                entries.push(LedgerEntry {
                    voucher_id,
                    reference,
                    date: date.format("%Y-%m-%d").to_string(),
                    narration,
                    amount,
                    running_balance: running,
                });
            }
        }
        Ok(LedgerRegister {
            ledger,
            opening_balance,
            entries,
            closing_balance: running,
        })
    }
    /// Return debit-minus-credit balances for an inclusive date range.
    pub fn balances_in_period(
        &self,
        company_id: i64,
        start: Option<&str>,
        end: Option<&str>,
    ) -> Result<Vec<Balance>> {
        let start = start.map(parse_date).transpose()?;
        let end = end.map(parse_date).transpose()?;
        if matches!((start, end), (Some(a), Some(b)) if a > b) {
            return Err(Error::Validation(
                "The start date must not be after the end date".into(),
            ));
        }
        let ledgers = self.ledgers(company_id)?;
        let mut sums = HashMap::<i64, i128>::new();
        let mut s = self.conn.prepare_cached("SELECT p.ledger_id, p.amount, v.date FROM postings p JOIN vouchers v ON p.voucher_id = v.id WHERE v.company_id = ?1")?;
        let rows = s.query_map([company_id], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        for row in rows {
            let (id, amount, date) = row?;
            let date = parse_date(&date)?;
            if start.is_some_and(|v| date < v) || end.is_some_and(|v| date > v) {
                continue;
            }
            *sums.entry(id).or_default() += i128::from(amount);
        }
        ledgers
            .into_iter()
            .map(|ledger| {
                let amount = i64::try_from(*sums.get(&ledger.id).unwrap_or(&0))
                    .map_err(|_| Error::Validation("Balance exceeds supported range".into()))?;
                Ok(Balance { amount, ledger })
            })
            .collect()
    }
    /// Trial balance and balance sheet are as of `end`; profit and loss is
    /// inclusive from `start` through `end`. None denotes an open boundary.
    pub fn financial_report(
        &self,
        company_id: i64,
        start: Option<&str>,
        end: Option<&str>,
    ) -> Result<FinancialReport> {
        let period = self.balances_in_period(company_id, start, end)?;
        let trial_balance = self.balances_in_period(company_id, None, end)?;
        let category_total = |balances: &[Balance], category: Category| -> i128 {
            balances
                .iter()
                .filter(|b| b.ledger.category == category)
                .map(|b| i128::from(b.amount))
                .sum()
        };
        let income = -category_total(&period, Category::Income);
        let expenses = category_total(&period, Category::Expense);
        let cumulative_profit = -category_total(&trial_balance, Category::Income)
            - category_total(&trial_balance, Category::Expense);
        Ok(FinancialReport {
            assets: category_total(&trial_balance, Category::Asset),
            liabilities: -category_total(&trial_balance, Category::Liability),
            equity: -category_total(&trial_balance, Category::Equity) + cumulative_profit,
            profit: income - expenses,
            income,
            expenses,
            trial_balance,
        })
    }
}
/// The groups every company starts with, each after the one it is under.
const GROUPS: &[(&str, Category, Option<&str>)] = &[
    ("Asset", Category::Asset, None),
    ("Liability", Category::Liability, None),
    ("Equity", Category::Equity, None),
    ("Income", Category::Income, None),
    ("Expense", Category::Expense, None),
    ("Current Assets", Category::Asset, Some("Asset")),
    ("Fixed Assets", Category::Asset, Some("Asset")),
    ("Investments", Category::Asset, Some("Asset")),
    ("Bank Accounts", Category::Asset, Some("Current Assets")),
    ("Cash-in-Hand", Category::Asset, Some("Current Assets")),
    ("Sundry Debtors", Category::Asset, Some("Current Assets")),
    ("Stock-in-Hand", Category::Asset, Some("Current Assets")),
    ("Deposits (Asset)", Category::Asset, Some("Current Assets")),
    (
        "Loans & Advances (Asset)",
        Category::Asset,
        Some("Current Assets"),
    ),
    (
        "Current Liabilities",
        Category::Liability,
        Some("Liability"),
    ),
    (
        "Sundry Creditors",
        Category::Liability,
        Some("Current Liabilities"),
    ),
    (
        "Duties & Taxes",
        Category::Liability,
        Some("Current Liabilities"),
    ),
    (
        "Provisions",
        Category::Liability,
        Some("Current Liabilities"),
    ),
    ("Loans (Liability)", Category::Liability, Some("Liability")),
    (
        "Secured Loans",
        Category::Liability,
        Some("Loans (Liability)"),
    ),
    (
        "Unsecured Loans",
        Category::Liability,
        Some("Loans (Liability)"),
    ),
    (
        "Bank OD A/c",
        Category::Liability,
        Some("Loans (Liability)"),
    ),
    (
        "Bank OCC A/c",
        Category::Liability,
        Some("Loans (Liability)"),
    ),
    ("Branch / Divisions", Category::Liability, Some("Liability")),
    ("Suspense A/c", Category::Liability, Some("Liability")),
    ("Misc. Expenses (ASSET)", Category::Asset, Some("Asset")),
    ("Capital Account", Category::Equity, Some("Equity")),
    ("Reserves & Surplus", Category::Equity, Some("Equity")),
    ("Sales Accounts", Category::Income, Some("Income")),
    ("Direct Incomes", Category::Income, Some("Income")),
    ("Indirect Incomes", Category::Income, Some("Income")),
    ("Purchase Accounts", Category::Expense, Some("Expense")),
    ("Direct Expenses", Category::Expense, Some("Expense")),
    ("Indirect Expenses", Category::Expense, Some("Expense")),
];
fn seed_groups(conn: &Connection, company_id: i64) -> Result<()> {
    let mut ids = HashMap::new();
    for &(name, category, parent) in GROUPS {
        let parent_id = parent.map(|p| ids[p]);
        conn.change("INSERT INTO account_groups(company_id, name, category, parent_id) VALUES (?1, ?2, ?3, ?4)", params![company_id, name, category.as_str(), parent_id])?;
        ids.insert(name, conn.last_insert_rowid());
    }
    Ok(())
}
fn parse_date(date: &str) -> Result<NaiveDate> {
    NaiveDate::parse_from_str(date.trim(), "%Y-%m-%d")
        .map_err(|_| Error::Validation("Date must be a valid YYYY-MM-DD date".into()))
}
fn validate_voucher(date: &str, postings: &[Posting]) -> Result<NaiveDate> {
    let date = parse_date(date)?;
    if postings.len() < 2 || postings.iter().any(|p| p.amount == 0) {
        return Err(Error::Validation(
            "A voucher requires at least two non-zero postings".into(),
        ));
    }
    if !postings
        .iter()
        .any(|p| p.ledger_id != postings[0].ledger_id)
    {
        return Err(Error::Validation(
            "A voucher requires at least two different ledgers".into(),
        ));
    }
    if postings.iter().map(|p| i128::from(p.amount)).sum::<i128>() != 0 {
        return Err(Error::Validation("Debits and credits must balance".into()));
    }
    Ok(date)
}
pub(crate) fn check_new_bill_voucher(
    conn: &Connection,
    company: i64,
    kind: VoucherKind,
    date: &str,
    reference: &str,
) -> Result<()> {
    let mut stmt = conn.prepare_cached(
        "SELECT reference FROM vouchers WHERE company_id = ?1 AND kind = ?2 AND date = ?3",
    )?;
    let key = reference.trim().to_lowercase();
    for old in stmt.query_map(params![company, kind.as_str(), date], |row| {
        row.get::<_, String>(0)
    })? {
        if old?.trim().to_lowercase() == key {
            return Err(Error::Validation(format!(
                "Voucher {reference} already exists"
            )));
        }
    }
    Ok(())
}

fn insert_voucher_draft(
    conn: &Connection,
    company_id: i64,
    draft: VoucherDraft<'_>,
) -> Result<i64> {
    let date = validate_voucher(draft.date, draft.postings)?;
    check_ledgers(conn, company_id, draft.postings)?;
    opening::check_no_control_postings(conn, company_id, draft.postings)?;
    conn.change(
        "INSERT INTO vouchers(company_id, date, narration, kind, reference) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![company_id, date.format("%Y-%m-%d").to_string(), draft.narration.trim(), draft.kind.as_str(), draft.reference.trim()],
    )?;
    let id = conn.last_insert_rowid();
    write_voucher_postings(conn, id, draft.postings, draft.party_lines)?;
    Ok(id)
}
fn party_posting_flags(line_count: usize, party_lines: &[usize]) -> Result<Vec<bool>> {
    let mut flags = vec![false; line_count];
    for &index in party_lines {
        let flag = flags.get_mut(index).ok_or_else(|| {
            Error::Validation("A party line must identify a voucher posting".into())
        })?;
        if std::mem::replace(flag, true) {
            return Err(Error::Validation("A party line was specified twice".into()));
        }
    }
    Ok(flags)
}
fn write_voucher_postings(
    conn: &Connection,
    voucher: i64,
    postings: &[Posting],
    party_lines: &[usize],
) -> Result<()> {
    let flags = party_posting_flags(postings.len(), party_lines)?;
    let mut stmt = conn.prepare_cached(
        "INSERT INTO postings(voucher_id, ledger_id, amount, is_party) VALUES (?1, ?2, ?3, ?4)",
    )?;
    for (posting, is_party) in postings.iter().zip(flags) {
        stmt.execute(params![
            voucher,
            posting.ledger_id,
            posting.amount,
            is_party
        ])?;
    }
    Ok(())
}
fn read_voucher_postings(rows: &mut rusqlite::Rows<'_>) -> Result<(Vec<Posting>, Vec<usize>)> {
    let mut postings = Vec::new();
    let mut party_lines = Vec::new();
    while let Some(row) = rows.next()? {
        if row.get::<_, bool>(2)? {
            party_lines.push(postings.len());
        }
        postings.push(Posting {
            ledger_id: row.get(0)?,
            amount: row.get(1)?,
        });
    }
    Ok((postings, party_lines))
}
fn check_ledgers(conn: &Connection, company_id: i64, postings: &[Posting]) -> Result<()> {
    for p in postings {
        let found: bool = conn.read_row(
            "SELECT EXISTS(SELECT 1 FROM ledgers WHERE id = ?1 AND company_id = ?2)",
            params![p.ledger_id, company_id],
            |r| r.get(0),
        )?;
        if !found {
            return Err(Error::Validation(
                "Every ledger must belong to the selected company".into(),
            ));
        }
    }
    Ok(())
}
fn required<'a>(value: &'a str, label: &str) -> Result<&'a str> {
    let value = value.trim();
    if value.is_empty() {
        Err(Error::Validation(format!("{label} is required")))
    } else {
        Ok(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn account_groups_inherit_categories_and_are_company_scoped() {
        let db = Store::memory().unwrap();
        let a = db.create_company("A").unwrap();
        let b = db.create_company("B").unwrap();
        let groups = db.account_groups(a).unwrap();
        let receivables = groups.iter().find(|g| g.name == "Sundry Debtors").unwrap();
        let regional = db
            .create_group(
                a,
                "Regional accounts",
                Some(receivables.id),
                Category::Expense,
            )
            .unwrap();
        let ledger_id = db.create_ledger_in_group(a, "Customer", regional).unwrap();
        let customer = db
            .ledgers(a)
            .unwrap()
            .into_iter()
            .find(|l| l.id == ledger_id)
            .unwrap();
        assert_eq!(customer.category, Category::Asset);
        assert_eq!(customer.group_id, Some(regional));
        assert!(db
            .create_group(b, "Wrong", Some(receivables.id), Category::Asset)
            .is_err());
        assert!(db.create_ledger_in_group(b, "Wrong", regional).is_err());
    }
    #[test]
    fn voucher_kind_survives_edits_and_is_recorded_in_revisions() {
        let mut db = Store::memory().unwrap();
        let company = db.create_company("Example").unwrap();
        let cash = db.create_ledger(company, "Cash", Category::Asset).unwrap();
        let income = db
            .create_ledger(company, "Income", Category::Income)
            .unwrap();
        let postings = [
            Posting {
                ledger_id: cash,
                amount: 100,
            },
            Posting {
                ledger_id: income,
                amount: -100,
            },
        ];
        let id = db
            .post_typed_voucher(
                company,
                VoucherKind::Sales,
                "2026-01-01",
                "first",
                &postings,
            )
            .unwrap();
        db.update_voucher(company, id, "2026-01-02", "second", &postings)
            .unwrap();
        assert_eq!(db.vouchers(company).unwrap()[0].kind, VoucherKind::Sales);
        db.update_typed_voucher(
            company,
            id,
            VoucherKind::Receipt,
            "2026-01-02",
            "third",
            &postings,
        )
        .unwrap();
        assert_eq!(db.vouchers(company).unwrap()[0].kind, VoucherKind::Receipt);
        assert_eq!(
            db.voucher_revisions(company, id).unwrap()[0].voucher.kind,
            VoucherKind::Sales
        );
    }
    #[test]
    fn ledger_register_tracks_opening_running_and_closing_balances() {
        let mut db = Store::memory().unwrap();
        let company = db.create_company("Example").unwrap();
        let other = db.create_company("Other").unwrap();
        let cash = db.create_ledger(company, "Cash", Category::Asset).unwrap();
        let equity = db
            .create_ledger(company, "Capital", Category::Equity)
            .unwrap();
        for (date, amount) in [
            ("2026-03-01", 50),
            ("2026-01-01", 100),
            ("2026-02-01", -30),
            ("2026-04-01", 25),
        ] {
            db.post_voucher(
                company,
                date,
                date,
                &[
                    Posting {
                        ledger_id: cash,
                        amount,
                    },
                    Posting {
                        ledger_id: equity,
                        amount: -amount,
                    },
                ],
            )
            .unwrap();
        }
        let register = db
            .ledger_register(company, cash, Some("2026-02-01"), Some("2026-03-31"))
            .unwrap();
        assert_eq!(register.opening_balance, 100);
        assert_eq!(register.entries.len(), 2);
        assert_eq!(
            (
                register.entries[0].date.as_str(),
                register.entries[0].running_balance
            ),
            ("2026-02-01", 70)
        );
        assert_eq!(
            (
                register.entries[1].date.as_str(),
                register.entries[1].running_balance
            ),
            ("2026-03-01", 120)
        );
        assert_eq!(register.closing_balance, 120);
        assert!(db.ledger_register(other, cash, None, None).is_err());
        assert!(db
            .ledger_register(company, cash, Some("2026-03-01"), Some("2026-02-01"))
            .is_err());
    }
    #[test]
    fn upgrades_existing_database_and_retains_prior_voucher_versions() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE companies(id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE);
            CREATE TABLE ledgers(id INTEGER PRIMARY KEY, company_id INTEGER NOT NULL REFERENCES companies(id), name TEXT NOT NULL, category TEXT NOT NULL, UNIQUE(company_id, name));
            CREATE TABLE vouchers(id INTEGER PRIMARY KEY, company_id INTEGER NOT NULL REFERENCES companies(id), date TEXT NOT NULL, narration TEXT NOT NULL);
            CREATE TABLE postings(id INTEGER PRIMARY KEY, voucher_id INTEGER NOT NULL REFERENCES vouchers(id), ledger_id INTEGER NOT NULL REFERENCES ledgers(id), amount INTEGER NOT NULL CHECK(amount != 0));
            INSERT INTO companies VALUES (1, 'Example');
            INSERT INTO ledgers VALUES (1, 1, 'Cash', 'Asset'), (2, 1, 'Capital', 'Equity');
            INSERT INTO vouchers VALUES (1, 1, '2026-01-01', 'Original');
            INSERT INTO postings VALUES (1, 1, 1, 100), (2, 1, 2, -100);").unwrap();
        let mut db = Store::from_connection(conn).unwrap();
        assert_eq!(db.vouchers(1).unwrap()[0].narration, "Original");
        db.update_voucher(
            1,
            1,
            "2026-01-02",
            "Corrected",
            &[
                Posting {
                    ledger_id: 1,
                    amount: 200,
                },
                Posting {
                    ledger_id: 2,
                    amount: -200,
                },
            ],
        )
        .unwrap();
        let revisions = db.voucher_revisions(1, 1).unwrap();
        assert_eq!(revisions.len(), 1);
        assert_eq!(revisions[0].voucher.narration, "Original");
        assert_eq!(revisions[0].voucher.postings[0].amount, 100);
        assert!(db.voucher_revisions(2, 1).unwrap().is_empty());
        assert!(db
            .update_voucher(
                1,
                1,
                "2026-01-03",
                "invalid",
                &[
                    Posting {
                        ledger_id: 1,
                        amount: 2
                    },
                    Posting {
                        ledger_id: 2,
                        amount: -1
                    }
                ]
            )
            .is_err());
        assert_eq!(db.voucher_revisions(1, 1).unwrap().len(), 1);
        assert_eq!(db.vouchers(1).unwrap()[0].narration, "Corrected");
        let version: i64 = db
            .conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);
    }
    #[test]
    fn rejects_newer_database_versions_without_modifying_them() {
        let conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "user_version", SCHEMA_VERSION + 1)
            .unwrap();
        assert!(matches!(
            Store::from_connection(conn),
            Err(Error::Validation(_))
        ));
    }
    #[test]
    fn reports_apply_period_to_profit_and_end_date_to_balance_sheet() {
        let mut db = Store::memory().unwrap();
        let company = db.create_company("Example").unwrap();
        let cash = db.create_ledger(company, "Cash", Category::Asset).unwrap();
        let capital = db
            .create_ledger(company, "Capital", Category::Equity)
            .unwrap();
        let income = db
            .create_ledger(company, "Sales", Category::Income)
            .unwrap();
        let expenses = db
            .create_ledger(company, "Rent", Category::Expense)
            .unwrap();
        let post = |db: &mut Store, date: &str, debit: i64, credit: i64, amount: i64| {
            db.post_voucher(
                company,
                date,
                "",
                &[
                    Posting {
                        ledger_id: debit,
                        amount,
                    },
                    Posting {
                        ledger_id: credit,
                        amount: -amount,
                    },
                ],
            )
            .unwrap();
        };
        post(&mut db, "2025-01-01", cash, capital, 10_000);
        post(&mut db, "2025-06-01", cash, income, 2_000);
        post(&mut db, "2026-01-01", expenses, cash, 500);
        post(&mut db, "2027-01-01", cash, income, 4_000);
        let report = db
            .financial_report(company, Some("2026-01-01"), Some("2026-12-31"))
            .unwrap();
        assert_eq!(
            (report.income, report.expenses, report.profit),
            (0, 500, -500)
        );
        assert_eq!(
            (report.assets, report.liabilities, report.equity),
            (11_500, 0, 11_500)
        );
        assert_eq!(
            report
                .trial_balance
                .iter()
                .map(|b| i128::from(b.amount))
                .sum::<i128>(),
            0
        );
        let early = db
            .financial_report(company, None, Some("2025-12-31"))
            .unwrap();
        assert_eq!(
            (early.income, early.profit, early.assets, early.equity),
            (2_000, 2_000, 12_000, 12_000)
        );
        assert!(db
            .financial_report(company, Some("2027-01-01"), Some("2026-12-31"))
            .is_err());
        assert!(db
            .financial_report(company, Some("2026-02-30"), None)
            .is_err());
    }
    #[test]
    fn voucher_history_and_edits_are_scoped_and_atomic() {
        let mut db = Store::memory().unwrap();
        let a = db.create_company("A").unwrap();
        let b = db.create_company("B").unwrap();
        let cash = db.create_ledger(a, "Cash", Category::Asset).unwrap();
        let income = db.create_ledger(a, "Income", Category::Income).unwrap();
        let other = db.create_ledger(b, "Other", Category::Asset).unwrap();
        let original = [
            Posting {
                ledger_id: cash,
                amount: 500,
            },
            Posting {
                ledger_id: income,
                amount: -500,
            },
        ];
        let id = db.post_voucher(a, "2026-1-2", "first", &original).unwrap();
        assert_eq!(db.vouchers(a).unwrap()[0].date, "2026-01-02");
        assert!(db.vouchers(b).unwrap().is_empty());
        assert!(db
            .update_voucher(b, id, "2026-01-03", "wrong company", &original)
            .is_err());
        assert!(db
            .update_voucher(
                a,
                id,
                "2026-01-03",
                "bad",
                &[
                    Posting {
                        ledger_id: cash,
                        amount: 700
                    },
                    Posting {
                        ledger_id: other,
                        amount: -700
                    }
                ]
            )
            .is_err());
        let saved = db.vouchers(a).unwrap();
        assert_eq!(saved[0].narration, "first");
        assert_eq!(saved[0].postings[0].amount, 500);
        db.update_voucher(
            a,
            id,
            "2026-01-03",
            "corrected",
            &[
                Posting {
                    ledger_id: cash,
                    amount: 700,
                },
                Posting {
                    ledger_id: income,
                    amount: -700,
                },
            ],
        )
        .unwrap();
        let saved = db.vouchers(a).unwrap();
        assert_eq!(saved[0].date, "2026-01-03");
        assert_eq!(saved[0].narration, "corrected");
        assert_eq!(saved[0].postings[0].amount, 700);
        assert_eq!(
            db.balances(a)
                .unwrap()
                .iter()
                .find(|b| b.ledger.id == cash)
                .unwrap()
                .amount,
            700
        );
        assert!(db
            .post_voucher(
                a,
                "2026-01-04",
                "",
                &[
                    Posting {
                        ledger_id: cash,
                        amount: 50
                    },
                    Posting {
                        ledger_id: cash,
                        amount: -50
                    }
                ]
            )
            .is_err());
    }
    #[test]
    fn posted_vouchers_survive_reopening_database() {
        let path = std::env::temp_dir().join(format!(
            "balance-test-{}-{}.db",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let company;
        {
            let mut db = Store::open(&path).unwrap();
            company = db.create_company("Example").unwrap();
            let cash = db.create_ledger(company, "Cash", Category::Asset).unwrap();
            let equity = db
                .create_ledger(company, "Capital", Category::Equity)
                .unwrap();
            db.post_voucher(
                company,
                "2026-10-30",
                "",
                &[
                    Posting {
                        ledger_id: cash,
                        amount: 125,
                    },
                    Posting {
                        ledger_id: equity,
                        amount: -125,
                    },
                ],
            )
            .unwrap();
        }
        {
            let db = Store::open(&path).unwrap();
            let balances = db.balances(company).unwrap();
            assert_eq!(balances.iter().map(|b| b.amount).sum::<i64>(), 0);
            assert!(balances
                .iter()
                .any(|b| b.ledger.name == "Cash" && b.amount == 125));
        }
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn amounts_are_exact() {
        assert_eq!(parse_amount("12.30").unwrap(), 1230);
        assert_eq!(parse_amount("0.01").unwrap(), 1);
        assert!(parse_amount("1.001").is_err());
        assert!(parse_amount("-1").is_err());
        assert_eq!(format_amount(-1), "-0.01");
    }
    #[test]
    fn vouchers_are_atomic_balanced_and_company_scoped() {
        let mut db = Store::memory().unwrap();
        let a = db.create_company("A").unwrap();
        let b = db.create_company("B").unwrap();
        let cash = db.create_ledger(a, "Cash", Category::Asset).unwrap();
        let capital = db.create_ledger(a, "Capital", Category::Equity).unwrap();
        let other = db.create_ledger(b, "Other", Category::Asset).unwrap();
        assert!(db
            .post_voucher(
                a,
                "2026-10-30",
                "",
                &[
                    Posting {
                        ledger_id: cash,
                        amount: 100
                    },
                    Posting {
                        ledger_id: capital,
                        amount: -99
                    }
                ]
            )
            .is_err());
        assert!(db
            .post_voucher(
                a,
                "2026-10-30",
                "",
                &[
                    Posting {
                        ledger_id: cash,
                        amount: 100
                    },
                    Posting {
                        ledger_id: other,
                        amount: -100
                    }
                ]
            )
            .is_err());
        assert!(db
            .post_voucher(
                a,
                "2026-02-30",
                "",
                &[
                    Posting {
                        ledger_id: cash,
                        amount: 100
                    },
                    Posting {
                        ledger_id: capital,
                        amount: -100
                    }
                ]
            )
            .is_err());
        assert!(db.balances(a).unwrap().iter().all(|b| b.amount == 0));
        db.post_voucher(
            a,
            "2026-10-30",
            "capital",
            &[
                Posting {
                    ledger_id: cash,
                    amount: 123,
                },
                Posting {
                    ledger_id: capital,
                    amount: -123,
                },
            ],
        )
        .unwrap();
        let balances = db.balances(a).unwrap();
        assert_eq!(
            balances
                .iter()
                .find(|b| b.ledger.id == cash)
                .unwrap()
                .amount,
            123
        );
        assert_eq!(
            balances
                .iter()
                .find(|b| b.ledger.id == capital)
                .unwrap()
                .amount,
            -123
        );
    }
}
