//! Tolerant, reconciled migration from Tally.
//!
//! Everything Tally exported ends up in one of three places: posted in the
//! books, retained without posting (optional, memorandum and cancelled
//! vouchers), or listed as an exception with its XML. Nothing is dropped
//! silently, and a run either completes or leaves the database untouched.
use crate::sharing::Cached as _;
use crate::{
    details::{
        add_bank_instrument, add_bill_reference, write_ledger_details, write_voucher_details,
        BankInstrument, BillReference, LedgerDetails, VoucherDetails,
    },
    exchange::{save_metadata, SourceMetadata},
    gst::{self, GstLine, TaxTotals},
    insert_voucher_draft, inventory,
    opening_bills::OpeningBillDraft,
    parse_date,
    stock_journals::{AllocationInput, EntryInput, JournalInput},
    stock_units::{unit_key, Measures, UnitMeasure},
    Category, Error, Posting, Result, Store, VoucherDraft, VoucherKind,
};
use rusqlite::{params, Connection, OptionalExtension};
use rust_decimal::{prelude::ToPrimitive, Decimal};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

mod canonical;
mod people;
pub mod source;
mod years;
use canonical::Header;
pub use source::TallyData;
use source::{LedgerRecord, RateRecord, VoucherRecord};

/// Tables created by this module; checked when a backup is restored.
pub(crate) const TABLES: &[&str] = &[
    "migration_runs",
    "migration_counts",
    "migration_exceptions",
    "migration_checks",
    "migration_stock_links",
];

pub(crate) fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS migration_runs(
            id INTEGER PRIMARY KEY,
            company_id INTEGER NOT NULL REFERENCES companies(id),
            finished_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
            source TEXT NOT NULL,
            tally_company TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS migration_counts(
            run_id INTEGER NOT NULL REFERENCES migration_runs(id),
            position INTEGER NOT NULL,
            kind TEXT NOT NULL,
            found INTEGER NOT NULL,
            added INTEGER NOT NULL,
            present INTEGER NOT NULL,
            retained INTEGER NOT NULL,
            failed INTEGER NOT NULL,
            PRIMARY KEY(run_id, position));
        CREATE TABLE IF NOT EXISTS migration_exceptions(
            id INTEGER PRIMARY KEY,
            run_id INTEGER NOT NULL REFERENCES migration_runs(id),
            severity TEXT NOT NULL CHECK(severity IN ('Not imported', 'Retained', 'Note')),
            name TEXT NOT NULL,
            date TEXT,
            reason TEXT NOT NULL,
            xml TEXT NOT NULL,
            resolved INTEGER NOT NULL DEFAULT 0 CHECK(resolved IN (0, 1)));
        CREATE INDEX IF NOT EXISTS migration_exceptions_run ON migration_exceptions(run_id);
        CREATE TABLE IF NOT EXISTS migration_checks(
            run_id INTEGER NOT NULL REFERENCES migration_runs(id),
            kind TEXT NOT NULL CHECK(kind IN ('Ledger', 'Stock', 'Stock value')),
            name TEXT NOT NULL,
            tally INTEGER NOT NULL,
            books INTEGER NOT NULL,
            PRIMARY KEY(run_id, kind, name));
        CREATE TABLE IF NOT EXISTS migration_stock_links(
            voucher_id INTEGER PRIMARY KEY REFERENCES vouchers(id),
            journal_id INTEGER NOT NULL REFERENCES stock_journals(id));
        CREATE INDEX IF NOT EXISTS postings_ledger ON postings(ledger_id, voucher_id);
        CREATE INDEX IF NOT EXISTS invoices_party ON invoices(company_id, party_ledger_id);
        CREATE INDEX IF NOT EXISTS invoices_voucher ON invoices(voucher_id);
        CREATE INDEX IF NOT EXISTS imported_record_guid_key ON imported_record_metadata(company_id, lower(guid));
        CREATE INDEX IF NOT EXISTS imported_record_remote_key ON imported_record_metadata(company_id, lower(remote_id));
        CREATE INDEX IF NOT EXISTS imported_record_master_key ON imported_record_metadata(company_id, kind, lower(master_id));
        CREATE INDEX IF NOT EXISTS imported_record_voucher_key ON imported_record_metadata(company_id, lower(voucher_key));",
    )?;
    Ok(())
}

#[derive(Debug, Clone)]
pub enum Target {
    /// Create a company with this name.
    New(String),
    Existing(i64),
}

#[derive(Debug, Clone)]
pub struct MigrationOptions {
    pub target: Target,
    /// The date the books begin. Defaults to Tally's own date, then to the
    /// financial year of the first voucher.
    pub books_from: Option<String>,
    /// Shown in the migration history, for example the file names.
    pub source: String,
}

#[derive(Debug, Clone, Copy)]
pub struct Progress {
    pub stage: &'static str,
    pub done: usize,
    pub total: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationCount {
    pub kind: String,
    pub found: usize,
    pub added: usize,
    /// Already in the books from an earlier run or entered by hand.
    pub present: usize,
    pub retained: usize,
    pub failed: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationException {
    pub id: i64,
    /// "Not imported", "Retained" or "Note".
    pub severity: String,
    pub name: String,
    pub date: Option<String>,
    pub reason: String,
    pub xml: String,
    pub resolved: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationCheck {
    /// "Ledger" (hundredths, debit positive) or "Stock" (thousandths of a unit).
    pub kind: String,
    pub name: String,
    pub tally: i64,
    pub books: i64,
}

#[derive(Debug, Clone)]
pub struct MigrationRun {
    pub id: i64,
    pub company: i64,
    pub finished_at: String,
    pub source: String,
    pub tally_company: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Base {
    Sales,
    Purchase,
    CreditNote,
    DebitNote,
    Receipt,
    Payment,
    Contra,
    Journal,
    Memorandum,
    ReversingJournal,
    SalesOrder,
    PurchaseOrder,
    DeliveryNote,
    ReceiptNote,
    RejectionsIn,
    RejectionsOut,
    StockJournal,
    PhysicalStock,
    MaterialIn,
    MaterialOut,
    Payroll,
    Other,
}

const BASES: &[(&str, Base)] = &[
    ("Sales", Base::Sales),
    ("Purchase", Base::Purchase),
    ("Credit Note", Base::CreditNote),
    ("Debit Note", Base::DebitNote),
    ("Receipt", Base::Receipt),
    ("Payment", Base::Payment),
    ("Contra", Base::Contra),
    ("Journal", Base::Journal),
    ("Memorandum", Base::Memorandum),
    ("Reversing Journal", Base::ReversingJournal),
    ("Sales Order", Base::SalesOrder),
    ("Purchase Order", Base::PurchaseOrder),
    ("Delivery Note", Base::DeliveryNote),
    ("Receipt Note", Base::ReceiptNote),
    ("Rejections In", Base::RejectionsIn),
    ("Rejections Out", Base::RejectionsOut),
    ("Stock Journal", Base::StockJournal),
    ("Physical Stock", Base::PhysicalStock),
    ("Material In", Base::MaterialIn),
    ("Material Out", Base::MaterialOut),
    ("Payroll", Base::Payroll),
    ("Attendance", Base::Other),
    ("Job Work In Order", Base::Other),
    ("Job Work Out Order", Base::Other),
];

impl Base {
    fn named(name: &str) -> Option<Self> {
        BASES
            .iter()
            .find(|(known, _)| known.eq_ignore_ascii_case(name.trim()))
            .map(|(_, base)| *base)
    }
    fn label(self) -> &'static str {
        BASES
            .iter()
            .find(|(_, base)| *base == self)
            .map_or("Journal", |(name, _)| name)
    }
    fn posting_kind(self) -> VoucherKind {
        match self {
            Self::Sales => VoucherKind::Sales,
            Self::Purchase => VoucherKind::Purchase,
            Self::CreditNote => VoucherKind::CreditNote,
            Self::DebitNote => VoucherKind::DebitNote,
            Self::Receipt => VoucherKind::Receipt,
            Self::Payment => VoucherKind::Payment,
            Self::Contra => VoucherKind::Transfer,
            _ => VoucherKind::Journal,
        }
    }
    fn trades(self) -> bool {
        matches!(
            self,
            Self::Sales | Self::Purchase | Self::CreditNote | Self::DebitNote
        )
    }
}

/// Tally's built-in groups, the group they map to here, and their category.
/// Names missing from a new company are created.
const RESERVED_GROUPS: &[(&str, &str, Category)] = &[
    ("Bank OD A/c", "Loans (Liability)", Category::Liability),
    ("Bank OCC A/c", "Loans (Liability)", Category::Liability),
    ("Branch / Divisions", "Liability", Category::Liability),
    ("Suspense A/c", "Liability", Category::Liability),
    ("Misc. Expenses (ASSET)", "Asset", Category::Asset),
];

const RENAMED_GROUPS: &[(&str, &str)] = &[
    ("Income (Direct)", "Direct Incomes"),
    ("Income (Indirect)", "Indirect Incomes"),
    ("Expenses (Direct)", "Direct Expenses"),
    ("Expenses (Indirect)", "Indirect Expenses"),
    ("Retained Earnings", "Reserves & Surplus"),
];

const RESERVED_LEDGER_PARENT: &str = "Capital Account";

fn key(name: &str) -> String {
    name.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// The percentage a tax amount represents, as text without trailing zeros.
fn charged_rate(tax: i64, taxable: i64) -> String {
    if taxable == 0 {
        return "0".into();
    }
    let rate = Decimal::from(tax.unsigned_abs()) * Decimal::from(100)
        / Decimal::from(taxable.unsigned_abs());
    let known = [
        "0.05", "0.1", "0.125", "0.25", "0.5", "0.75", "1.5", "2.5", "3", "5", "6", "9", "12",
        "14", "18", "20", "28", "40",
    ];
    known
        .iter()
        .filter_map(|text| Some((text, text.parse::<Decimal>().ok()?)))
        .find(|(_, known)| {
            (*known - rate).abs() <= Decimal::new(3, 2).max(*known / Decimal::from(200))
        })
        .map_or_else(
            || rate.round_dp(3).normalize().to_string(),
            |(text, _)| (*text).to_owned(),
        )
}

struct LedgerInfo {
    id: i64,
    category: Category,
    duty: Option<Duty>,
    money: bool,
    bill_wise: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Duty {
    Central,
    State,
    Integrated,
    Cess,
}

fn duty_head(tax_type: &str, head: &str) -> Option<(Duty, &'static str)> {
    if !tax_type.eq_ignore_ascii_case("GST") {
        return None;
    }
    let head = head.to_lowercase();
    if head.contains("cess") {
        Some((Duty::Cess, "Cess"))
    } else if head.contains("integrated") || head.contains("igst") {
        Some((Duty::Integrated, "IGST"))
    } else if head.contains("central") || head.contains("cgst") {
        Some((Duty::Central, "CGST"))
    } else if head.contains("state") || head.contains("sgst") || head.contains("utgst") {
        Some((Duty::State, "SGST/UTGST"))
    } else {
        None
    }
}

/// Names already in the books, for resolving Tally's references.
pub(crate) struct Books<'a> {
    conn: &'a Connection,
    company: i64,
    groups: HashMap<String, (i64, Category)>,
    ledgers: HashMap<String, LedgerInfo>,
    items: HashMap<String, (i64, Arc<UnitMeasure>)>,
    units: Measures,
    godowns: HashMap<String, i64>,
    centres: HashMap<String, i64>,
    types: HashMap<String, (Base, Option<i64>)>,
    services: HashSet<String>,
}

impl Books<'_> {
    pub(crate) fn godown<'n>(&self, name: &'n str) -> &'n str {
        if name.is_empty() || name.eq_ignore_ascii_case("Main Location") {
            "Main"
        } else {
            name
        }
    }
    fn measure(&self, item: &str) -> Option<&UnitMeasure> {
        self.items.get(&key(item)).map(|(_, unit)| unit.as_ref())
    }
    fn ledger(&self, name: &str) -> Result<&LedgerInfo> {
        self.ledgers.get(&key(name)).ok_or_else(|| {
            Error::Validation(format!(
                "Ledger {name} is not in the books. Include the masters export."
            ))
        })
    }
    fn duty(&self, name: &str) -> Option<Duty> {
        self.ledgers.get(&key(name)).and_then(|l| l.duty)
    }
    fn is_money(&self, name: &str) -> bool {
        self.ledgers.get(&key(name)).is_some_and(|l| l.money)
    }
    fn category(&self, name: &str) -> Option<Category> {
        self.ledgers.get(&key(name)).map(|l| l.category)
    }
    fn tracks_bills(&self, name: &str) -> bool {
        self.ledgers
            .get(&key(name))
            .is_some_and(|l| l.bill_wise && !l.money)
    }
    /// The customer or supplier line of a voucher.
    fn party_entry(&self, v: &VoucherRecord) -> Option<usize> {
        let named = key(&v.party);
        let balance_sheet = |index: &usize| {
            matches!(
                self.category(&v.entries[*index].ledger),
                Some(Category::Asset | Category::Liability)
            )
        };
        let pick = |test: &dyn Fn(usize) -> bool| {
            let mut found = (0..v.entries.len()).filter(|&i| test(i));
            let first = found.next()?;
            found.next().is_none().then_some(first)
        };
        pick(&|i| !named.is_empty() && key(&v.entries[i].ledger) == named)
            .filter(balance_sheet)
            .or_else(|| pick(&|i| v.entries[i].party).filter(balance_sheet))
            .or_else(|| pick(&|i| !v.entries[i].bills.is_empty()).filter(balance_sheet))
    }
    /// Value of the supplies on a document, before tax.
    fn taxable_value(&self, v: &VoucherRecord) -> i64 {
        self.supply_lines(v).iter().map(|line| line.taxable).sum()
    }
    /// The supplies on a document, without tax.
    fn supply_lines(&self, v: &VoucherRecord) -> Vec<GstLine> {
        let mut lines = Vec::new();
        for item in &v.items {
            let quantity = self
                .measure(&item.item)
                .and_then(|unit| {
                    let text = if item.billed.is_empty() {
                        &item.actual
                    } else {
                        &item.billed
                    };
                    unit.quantity(text).ok()
                })
                .unwrap_or(0)
                .abs();
            lines.push(GstLine {
                description: item.item.clone(),
                hsn: item.hsn.clone(),
                services: self.services.contains(&key(&item.item)),
                quantity,
                unit: self
                    .measure(&item.item)
                    .map(|unit| unit.stock_symbol().to_owned())
                    .unwrap_or_default(),
                taxable: item.amount.abs(),
                taxability: taxability(&item.taxability).into(),
                rate: item.gst_rate.unwrap_or(0),
                cess: item.cess_rate.unwrap_or(0),
                ..Default::default()
            });
        }
        let party = self.party_entry(v);
        for (index, entry) in v.entries.iter().enumerate() {
            let income = matches!(
                self.category(&entry.ledger),
                Some(Category::Income | Category::Expense)
            );
            let stocked = v.items.iter().any(|item| item.nested_in == Some(index));
            // Freight and similar charges carry tax; a round-off does not.
            let charge = entry.gst_rate.is_some() || !entry.hsn.is_empty() || v.items.is_empty();
            if Some(index) == party || stocked || !income || entry.amount == 0 || !charge {
                continue;
            }
            let party_debit = party.is_none_or(|p| v.entries[p].amount > 0);
            let sign = if (entry.amount > 0) == party_debit {
                -1
            } else {
                1
            };
            if sign < 0 {
                continue;
            }
            lines.push(GstLine {
                description: entry.ledger.clone(),
                hsn: entry.hsn.clone(),
                services: true,
                taxable: entry.amount.abs(),
                taxability: taxability(&entry.taxability).into(),
                rate: entry.gst_rate.unwrap_or(0),
                ..Default::default()
            });
        }
        lines
    }
}

fn taxability(value: &str) -> &'static str {
    let value = value.to_lowercase();
    if value.contains("exempt") {
        "Exempt"
    } else if value.contains("nil") {
        "Nil Rated"
    } else if value.contains("non") {
        "Non-GST"
    } else {
        "Taxable"
    }
}

fn metadata(guid: &str, alter_id: &str) -> SourceMetadata {
    SourceMetadata {
        guid: guid.to_owned(),
        alteration_id: alter_id.to_owned(),
        ..Default::default()
    }
}

struct Run<'a, 'p> {
    store: &'a Store,
    data: &'a TallyData,
    books: Books<'a>,
    opening_date: String,
    /// The company's registrations by GSTIN.
    registrations: HashMap<String, i64>,
    counts: Vec<MigrationCount>,
    exceptions: Vec<(&'static str, String, Option<String>, String, String)>,
    progress: &'p mut dyn FnMut(Progress) -> bool,
}

fn load_books<'a>(conn: &'a Connection, store: &'a Store, company: i64) -> Result<Books<'a>> {
    let mut books = Books {
        conn,
        company,
        groups: HashMap::new(),
        ledgers: HashMap::new(),
        items: HashMap::new(),
        units: crate::stock_units::saved_measures(&store.stock_units(company)?)?,
        godowns: HashMap::new(),
        centres: HashMap::new(),
        types: HashMap::new(),
        services: HashSet::new(),
    };
    for group in store.account_groups(company)? {
        books
            .groups
            .insert(key(&group.name), (group.id, group.category));
    }
    let parents: HashMap<i64, (String, Option<i64>)> = store
        .account_groups(company)?
        .into_iter()
        .map(|g| (g.id, (g.name, g.parent_id)))
        .collect();
    for ledger in store.ledgers(company)? {
        let details = store.ledger_details(company, ledger.id)?;
        let mut money = false;
        let mut at = ledger.group_id;
        while let Some((name, parent)) = at.and_then(|id| parents.get(&id)) {
            money |= [
                "Bank Accounts",
                "Cash-in-Hand",
                "Bank OD A/c",
                "Bank OCC A/c",
            ]
            .contains(&name.as_str());
            at = *parent;
        }
        books.ledgers.insert(
            key(&ledger.name),
            LedgerInfo {
                id: ledger.id,
                category: ledger.category,
                duty: duty_head(&details.tax_type, &details.duty_head).map(|(duty, _)| duty),
                money,
                bill_wise: details.bill_wise,
            },
        );
    }
    for item in store.stock_items(company)? {
        if let Some(unit) = books.units.get(&unit_key(&item.unit)) {
            books
                .items
                .insert(key(&item.name), (item.id, Arc::clone(unit)));
        }
    }
    for place in store.stock_locations(company)? {
        books.godowns.insert(key(&place.name), place.id);
    }
    for centre in store.cost_centres(company)? {
        books.centres.insert(key(&centre.name), centre.id);
    }
    let mut stmt =
        conn.prepare_cached("SELECT id, name, base_kind FROM voucher_types WHERE company_id = ?1")?;
    let rows = stmt.query_map([company], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    })?;
    for row in rows {
        let (id, name, base) = row?;
        books.types.insert(
            key(&name),
            (Base::named(&base).unwrap_or(Base::Other), Some(id)),
        );
    }
    let mut stmt = conn.prepare_cached(
        "SELECT i.name FROM stock_item_details d JOIN stock_items i ON i.id = d.item_id
         WHERE d.company_id = ?1 AND d.supply_type = 'Services'",
    )?;
    for name in stmt.query_map([company], |r| r.get::<_, String>(0))? {
        books.services.insert(key(&name?));
    }
    Ok(books)
}

/// Run the closure inside a savepoint so a refused record leaves no trace.
fn attempt<T>(conn: &Connection, work: impl FnOnce() -> Result<T>) -> Result<T> {
    conn.execute_batch("SAVEPOINT migration_record")?;
    match work() {
        Ok(value) => {
            conn.execute_batch("RELEASE migration_record")?;
            Ok(value)
        }
        Err(error) => {
            conn.execute_batch("ROLLBACK TO migration_record; RELEASE migration_record")?;
            Err(error)
        }
    }
}

/// Order records so that every parent comes before its children. Records
/// whose parent never appears are returned separately.
fn parents_first<'a, T>(
    rows: Vec<&'a T>,
    known: impl Fn(&str) -> bool,
    name: impl Fn(&T) -> &str,
    parent: impl Fn(&T) -> &str,
) -> (Vec<&'a T>, Vec<&'a T>) {
    let mut placed = HashSet::new();
    let mut ordered = Vec::with_capacity(rows.len());
    let mut waiting = rows;
    loop {
        let before = waiting.len();
        waiting.retain(|row| {
            let above = key(parent(row));
            if above.is_empty() || above == "primary" || known(&above) || placed.contains(&above) {
                placed.insert(key(name(row)));
                ordered.push(*row);
                false
            } else {
                true
            }
        });
        if waiting.is_empty() || waiting.len() == before {
            return (ordered, waiting);
        }
    }
}

fn registration_kind(tally: &str) -> &'static str {
    if tally.eq_ignore_ascii_case("composition") {
        "Composition"
    } else {
        "Regular"
    }
}

impl Run<'_, '_> {
    fn conn(&self) -> &Connection {
        self.books.conn
    }

    fn step(&mut self, stage: &'static str, done: usize, total: usize) -> Result<()> {
        if (self.progress)(Progress { stage, done, total }) {
            Ok(())
        } else {
            Err(Error::Validation(
                "The migration was cancelled. Nothing was changed.".into(),
            ))
        }
    }

    fn count(&mut self, kind: &str, found: usize, added: usize, failed: usize) {
        self.counts.push(MigrationCount {
            kind: kind.into(),
            found,
            added,
            present: found - added - failed,
            retained: 0,
            failed,
        });
    }

    fn except(&mut self, severity: &'static str, name: String, reason: impl ToString, xml: &str) {
        self.exceptions
            .push((severity, name, None, reason.to_string(), xml.to_owned()));
    }

    fn identify(&self, kind: &str, id: i64, guid: &str) -> Result<()> {
        if guid.is_empty() {
            return Ok(());
        }
        // The same record can already be linked from an earlier run.
        let linked: bool = self.conn().read_row(
            "SELECT EXISTS(SELECT 1 FROM imported_record_metadata WHERE company_id = ?1 AND kind = ?2
                AND (local_id = ?3 OR lower(guid) = ?4))",
            params![self.books.company, kind, id, guid.to_ascii_lowercase()],
            |r| r.get(0),
        )?;
        if linked {
            return Ok(());
        }
        save_metadata(
            self.conn(),
            self.books.company,
            kind,
            id,
            &metadata(guid, ""),
        )
    }

    fn rates(&self, kind: &str, owner: i64, rows: &[RateRecord]) -> Result<()> {
        for row in rows {
            self.conn().change(
                "INSERT INTO tax_rates(company_id, owner_kind, owner_id, effective_from, hsn, description, taxability, rate, cess_rate, reverse_charge)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10) ON CONFLICT DO NOTHING",
                params![
                    self.books.company, kind, owner, row.from, row.hsn, row.description,
                    if row.taxability.eq_ignore_ascii_case("unknown") { "Unknown" } else { taxability(&row.taxability) },
                    row.rate, row.cess, row.reverse_charge
                ],
            )?;
        }
        Ok(())
    }

    fn groups(&mut self) -> Result<()> {
        let company = self.books.company;
        let mut added = 0;
        let mut alias = HashMap::new();
        for (name, parent, category) in RESERVED_GROUPS {
            if self.books.groups.contains_key(&key(name))
                || !self.data.groups.iter().any(|g| {
                    g.reserved.eq_ignore_ascii_case(name) || g.name.eq_ignore_ascii_case(name)
                })
            {
                continue;
            }
            let (above, _) = self.books.groups[&key(parent)];
            self.conn().change(
                "INSERT INTO account_groups(company_id, name, category, parent_id) VALUES (?1, ?2, ?3, ?4)",
                params![company, name, category.as_str(), above],
            )?;
            let id = self.conn().last_insert_rowid();
            self.books.groups.insert(key(name), (id, *category));
        }
        for group in &self.data.groups {
            let original = if group.reserved.is_empty() {
                &group.name
            } else {
                &group.reserved
            };
            let original = RENAMED_GROUPS
                .iter()
                .find(|(old, _)| old.eq_ignore_ascii_case(original))
                .map_or(original.as_str(), |(_, new)| new);
            if let Some(known) = self.books.groups.get(&key(original)).copied() {
                alias.insert(key(&group.name), known);
            }
        }
        self.books.groups.extend(alias);
        let data = self.data;
        let waiting: Vec<_> = data
            .groups
            .iter()
            .filter(|g| !self.books.groups.contains_key(&key(&g.name)))
            .collect();
        let (ordered, orphans) = {
            let known = &self.books.groups;
            parents_first(
                waiting,
                |name| known.contains_key(name),
                |g| &g.name,
                |g| &g.parent,
            )
        };
        for group in orphans.iter().chain(&ordered) {
            let (parent, category) = match self.books.groups.get(&key(&group.parent)) {
                Some(found) => *found,
                None => {
                    let category = match (group.revenue, group.debit_nature) {
                        (true, true) => Category::Expense,
                        (true, false) => Category::Income,
                        (false, true) => Category::Asset,
                        (false, false) => Category::Liability,
                    };
                    (self.books.groups[&key(category.as_str())].0, category)
                }
            };
            self.conn().change(
                "INSERT INTO account_groups(company_id, name, category, parent_id) VALUES (?1, ?2, ?3, ?4)",
                params![company, group.name, category.as_str(), parent],
            )?;
            let id = self.conn().last_insert_rowid();
            self.books.groups.insert(key(&group.name), (id, category));
            self.identify("group", id, &group.guid)?;
            added += 1;
        }
        for group in &data.groups {
            self.rates(
                "AccountGroup",
                self.books.groups[&key(&group.name)].0,
                &group.rates,
            )?;
        }
        self.count("Groups", data.groups.len(), added, 0);
        Ok(())
    }

    fn cost_centres(&mut self) -> Result<()> {
        let data = self.data;
        let new: Vec<_> = data
            .cost_centres
            .iter()
            .filter(|c| !self.books.centres.contains_key(&key(&c.name)))
            .collect();
        let added = new.len();
        let (ordered, orphans) = {
            let known = &self.books.centres;
            parents_first(
                new,
                |name| known.contains_key(name),
                |c| &c.name,
                |c| &c.parent,
            )
        };
        for centre in ordered.iter().chain(&orphans) {
            let parent = self.books.centres.get(&key(&centre.parent)).copied();
            self.conn().change(
                "INSERT INTO cost_centres(company_id, name, name_key, parent_id, category) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    self.books.company,
                    centre.name,
                    centre.name.to_lowercase(),
                    parent,
                    crate::costs::stored_category(self.conn(), self.books.company, &centre.category)?
                ],
            )?;
            let id = self.conn().last_insert_rowid();
            self.books.centres.insert(key(&centre.name), id);
        }
        self.count("Cost centres", data.cost_centres.len(), added, 0);
        Ok(())
    }

    fn voucher_types(&mut self) -> Result<()> {
        let data = self.data;
        let company = self.books.company;
        let parents: HashMap<String, &source::VoucherTypeRecord> = data
            .voucher_types
            .iter()
            .map(|t| (key(&t.name), t))
            .collect();
        let mut added = 0;
        for (name, base) in BASES {
            self.books.types.entry(key(name)).or_insert((*base, None));
        }
        for record in &data.voucher_types {
            let mut base = None;
            let mut at = Some(record);
            for _ in 0..20 {
                let Some(current) = at else { break };
                base = Base::named(&current.reserved).or_else(|| Base::named(&current.name));
                if base.is_none() {
                    base = Base::named(&current.parent);
                }
                if base.is_some() {
                    break;
                }
                at = parents.get(&key(&current.parent)).copied();
            }
            let base = base.unwrap_or(Base::Other);
            let base_name = BASES
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(&record.name))
                .map_or(base.label(), |(name, _)| *name);
            let numbering = if record.numbering.to_lowercase().contains("manual") {
                "Manual"
            } else if record.numbering.eq_ignore_ascii_case("none") {
                "None"
            } else {
                "Automatic"
            };
            added += self.conn().change(
                "INSERT INTO voucher_types(company_id, name, base_kind, abbreviation, numbering, active) VALUES (?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT DO NOTHING",
                params![company, record.name, base_name, record.abbreviation, numbering, record.active],
            )?;
            let id = self.conn().read_row(
                "SELECT id FROM voucher_types WHERE company_id = ?1 AND name = ?2",
                params![company, record.name],
                |r| r.get(0),
            )?;
            self.books.types.insert(key(&record.name), (base, Some(id)));
        }
        self.count("Voucher types", data.voucher_types.len(), added, 0);
        Ok(())
    }

    fn ledgers(&mut self) -> Result<()> {
        let data = self.data;
        let (mut added, mut failed) = (0, 0);
        for (index, record) in data.ledgers.iter().enumerate() {
            if index % 200 == 0 {
                self.step("Ledgers", index, data.ledgers.len())?;
            }
            if let Some(info) = self.books.ledgers.get(&key(&record.name)) {
                let (id, category) = (info.id, info.category);
                self.opening_of_known_ledger(record, id, category)?;
                continue;
            }
            let conn = self.books.conn;
            match attempt(conn, || self.write_ledger(record)) {
                Ok(info) => {
                    self.books.ledgers.insert(key(&record.name), info);
                    added += 1;
                }
                Err(Error::Validation(reason)) => {
                    failed += 1;
                    self.except(
                        "Not imported",
                        format!("Ledger {}", record.name),
                        reason,
                        "",
                    );
                }
                Err(other) => return Err(other),
            }
        }
        self.count("Ledgers", data.ledgers.len(), added, failed);
        Ok(())
    }

    /// A ledger that was here already takes Tally's opening when it has none.
    /// A different one is left for a person to look at.
    fn opening_of_known_ledger(
        &mut self,
        record: &LedgerRecord,
        id: i64,
        category: Category,
    ) -> Result<()> {
        if record.opening == 0 && record.bills.is_empty() {
            return Ok(());
        }
        let company = self.books.company;
        let (entered, here): (i64, i64) = self.conn().read_row(
            "SELECT COUNT(*), COALESCE(SUM(p.amount), 0) FROM postings p JOIN vouchers v ON v.id = p.voucher_id
             WHERE v.company_id = ?1 AND p.ledger_id = ?2 AND EXISTS(
                SELECT 1 FROM postings o JOIN company_controls c ON c.opening_difference_ledger_id = o.ledger_id
                WHERE o.voucher_id = v.id AND c.company_id = v.company_id)",
            params![company, id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let reason = if entered == 0 && !self.linked("ledger", id)? {
            match attempt(self.books.conn, || {
                self.write_openings(record, id, category)
            }) {
                Ok(()) => return Ok(()),
                Err(Error::Validation(reason)) => reason,
                Err(other) => return Err(other),
            }
        } else if here != record.opening {
            format!(
                "The ledger was here already with an opening of {}, and Tally has {}. Set the right one with ledger opening",
                crate::format_amount(here),
                crate::format_amount(record.opening)
            )
        } else {
            return Ok(());
        };
        self.except(
            "Not imported",
            format!("Opening of {}", record.name),
            reason,
            "",
        );
        Ok(())
    }

    /// Whether an earlier copy from Tally made this record.
    fn linked(&self, kind: &str, id: i64) -> Result<bool> {
        Ok(self.conn().read_row(
            "SELECT EXISTS(SELECT 1 FROM imported_record_metadata WHERE company_id = ?1 AND kind = ?2 AND local_id = ?3)",
            params![self.books.company, kind, id],
            |r| r.get(0),
        )?)
    }

    fn write_ledger(&self, record: &LedgerRecord) -> Result<LedgerInfo> {
        let company = self.books.company;
        let conn = self.conn();
        let parent = if self.books.groups.contains_key(&key(&record.parent)) {
            key(&record.parent)
        } else {
            // Only the profit and loss ledger sits outside every group.
            key(RESERVED_LEDGER_PARENT)
        };
        let (group, category) = self.books.groups[&parent];
        let id = self
            .store
            .create_ledger_in_group(company, &record.name, group)?;
        self.identify("ledger", id, &record.guid)?;
        crate::contacts::insert_new_profile(
            conn,
            company,
            id,
            &crate::contacts::LedgerProfile {
                mailing_name: if record.mailing_name == record.name {
                    String::new()
                } else {
                    record.mailing_name.clone()
                },
                address: record.address.clone(),
                postal_code: record.pincode.clone(),
                country: record.country.clone(),
                region: record.state.clone(),
                email: record.email.clone(),
                email_cc: record.email_cc.clone(),
                phone: record.phone.clone(),
                mobile: record.mobile.clone(),
                tax_id: record.gstin.clone(),
                tax_registration_type: record.registration.clone(),
            },
        )?;
        let duty = duty_head(&record.tax_type, &record.duty_head);
        write_ledger_details(
            conn,
            company,
            id,
            &LedgerDetails {
                alias: record.alias.clone(),
                pan: record.pan.clone(),
                tax_type: record.tax_type.clone(),
                duty_head: duty.map_or(record.duty_head.clone(), |(_, name)| name.into()),
                bill_wise: record.bill_wise,
                cost_centres: record.cost_centres,
                bank_name: record.bank_name.clone(),
                branch: record.bank_branch.clone(),
                account_holder: record.account_holder.clone(),
                account_number: record.account_number.clone(),
                ifsc: record.ifsc.clone(),
                interest_rate: record.interest_rate,
                deductee_type: record.deductee_type.clone(),
                nature_of_payment: record.nature_of_payment.clone(),
            },
        )?;
        self.rates("Ledger", id, &record.rates)?;
        let days = record
            .credit_period
            .split_whitespace()
            .next()
            .and_then(|days| days.parse::<u32>().ok());
        if let Some(days) =
            days.filter(|_| matches!(category, Category::Asset | Category::Liability))
        {
            conn.change(
                "INSERT INTO ledger_terms(company_id, ledger_id, credit_days) VALUES (?1, ?2, ?3)",
                params![company, id, days],
            )?;
        }
        self.write_openings(record, id, category)?;
        let mut money = false;
        let mut at = Some(group);
        while let Some(current) = at {
            let (name, parent): (String, Option<i64>) = conn.read_row(
                "SELECT name, parent_id FROM account_groups WHERE id = ?1",
                [current],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            money |= [
                "Bank Accounts",
                "Cash-in-Hand",
                "Bank OD A/c",
                "Bank OCC A/c",
            ]
            .contains(&name.as_str());
            at = parent;
        }
        Ok(LedgerInfo {
            id,
            category,
            duty: duty.map(|(duty, _)| duty),
            money,
            bill_wise: record.bill_wise,
        })
    }

    /// Bills on the ledger's normal side become opening bills. Whatever is
    /// left, including advances, is the opening balance on account.
    fn write_openings(&self, record: &LedgerRecord, id: i64, category: Category) -> Result<()> {
        if record.opening == 0 && record.bills.is_empty() {
            return Ok(());
        }
        let company = self.books.company;
        let mut rest = record.opening;
        let mut any = false;
        if record.bill_wise && matches!(category, Category::Asset | Category::Liability) {
            let sale = category == Category::Asset;
            for bill in &record.bills {
                if bill.advance || bill.amount == 0 || (bill.amount > 0) != sale {
                    continue;
                }
                let original = bill
                    .date
                    .clone()
                    .filter(|date| *date <= self.opening_date)
                    // A bill without a date is no later than the day it was due.
                    .unwrap_or_else(|| {
                        source::date(&bill.credit)
                            .filter(|due| *due < self.opening_date)
                            .unwrap_or_else(|| self.opening_date.clone())
                    });
                let days = bill
                    .credit
                    .split_whitespace()
                    .next()
                    .and_then(|days| days.parse::<u32>().ok())
                    .filter(|_| source::date(&bill.credit).is_none());
                let written = attempt(self.conn(), || {
                    crate::opening_bills::insert_opening_bill(
                        self.conn(),
                        company,
                        &OpeningBillDraft {
                            kind: if sale {
                                inventory::InvoiceKind::Sale
                            } else {
                                inventory::InvoiceKind::Purchase
                            },
                            party_ledger_id: id,
                            reference: bill.name.clone(),
                            original_date: original,
                            opening_date: self.opening_date.clone(),
                            due_date: source::date(&bill.credit),
                            credit_days: days,
                            amount: bill.amount.abs(),
                        },
                    )
                });
                match written {
                    Ok(_) => {
                        rest -= bill.amount;
                        any = true;
                    }
                    Err(Error::Validation(_)) => {}
                    Err(other) => return Err(other),
                }
            }
        }
        if rest != 0 {
            crate::opening::save_opening_in_transaction(
                self.conn(),
                company,
                id,
                &self.opening_date,
                rest,
                any,
            )?;
        }
        Ok(())
    }

    fn units(&mut self) -> Result<()> {
        let data = self.data;
        let company = self.books.company;
        let mut added = 0;
        let mut failed = 0;
        let (simple, compound): (Vec<_>, Vec<_>) =
            data.units.iter().partition(|unit| unit.compound.is_none());
        for unit in simple.into_iter().chain(compound) {
            if self.books.units.contains_key(&unit_key(&unit.name)) {
                continue;
            }
            let written = attempt(self.conn(), || {
                let id = if let Some((primary, tail, factor)) = &unit.compound {
                    let find = |name: &str| -> Result<i64> {
                        self.conn()
                            .read_row(
                                "SELECT id FROM stock_units WHERE company_id = ?1 AND lower(symbol) = lower(?2)",
                                params![company, name],
                                |r| r.get(0),
                            )
                            .optional()?
                            .ok_or_else(|| Error::Validation(format!("Unit {name} is missing")))
                    };
                    crate::stock_units::insert_compound(
                        self.conn(),
                        company,
                        &unit.name,
                        &unit.formal_name,
                        find(primary)?,
                        find(tail)?,
                        crate::stock_units::factor(factor)?,
                    )?
                } else {
                    self.conn().change(
                        "INSERT INTO stock_units(company_id, symbol, formal_name, decimal_places) VALUES (?1, ?2, ?3, ?4)",
                        params![company, unit.name, unit.formal_name, unit.decimals.min(3)],
                    )?;
                    self.conn().last_insert_rowid()
                };
                self.identify("stockunit", id, &unit.guid)
            });
            match written {
                Ok(()) => added += 1,
                Err(Error::Validation(reason)) => {
                    failed += 1;
                    self.except("Not imported", format!("Unit {}", unit.name), reason, "");
                }
                Err(other) => return Err(other),
            }
            if unit.decimals > 3 {
                self.except(
                    "Note",
                    format!("Unit {}", unit.name),
                    "Quantities are kept to three decimal places",
                    "",
                );
            }
        }
        self.books.units = crate::stock_units::saved_measures(&self.store.stock_units(company)?)?;
        self.count("Units", data.units.len(), added, failed);
        Ok(())
    }

    fn stock_masters(&mut self) -> Result<()> {
        let data = self.data;
        let company = self.books.company;
        let new: Vec<_> = data
            .godowns
            .iter()
            .filter(|g| {
                !self
                    .books
                    .godowns
                    .contains_key(&key(self.books.godown(&g.name)))
            })
            .collect();
        let added = new.len();
        let (ordered, orphans) = {
            let known = &self.books.godowns;
            parents_first(
                new,
                |name| known.contains_key(name) || name == "main location",
                |g| &g.name,
                |g| &g.parent,
            )
        };
        for place in ordered.iter().chain(&orphans) {
            let parent = Some(&place.parent)
                .filter(|p| !p.is_empty() && !p.eq_ignore_ascii_case("primary"))
                .and_then(|p| self.books.godowns.get(&key(self.books.godown(p))));
            self.conn().change(
                "INSERT INTO stock_locations(company_id, name, parent_id) VALUES (?1, ?2, ?3)",
                params![company, place.name, parent],
            )?;
            let id = self.conn().last_insert_rowid();
            self.identify("stocklocation", id, &place.guid)?;
            self.books.godowns.insert(key(&place.name), id);
        }
        self.count("Godowns", data.godowns.len(), added, 0);

        let mut groups: HashMap<String, i64> = self
            .store
            .stock_groups(company)?
            .into_iter()
            .map(|g| (key(&g.name), g.id))
            .collect();
        let primary = groups["primary"];
        let new: Vec<_> = data
            .stock_groups
            .iter()
            .filter(|g| !groups.contains_key(&key(&g.name)))
            .collect();
        let added = new.len();
        let (ordered, orphans) = parents_first(
            new,
            |name| groups.contains_key(name),
            |g| &g.name,
            |g| &g.parent,
        );
        for group in ordered.iter().chain(&orphans) {
            let parent = groups.get(&key(&group.parent)).copied().unwrap_or(primary);
            self.conn().change(
                "INSERT INTO stock_groups(company_id, name, parent_id) VALUES (?1, ?2, ?3)",
                params![company, group.name, parent],
            )?;
            let id = self.conn().last_insert_rowid();
            self.identify("stockgroup", id, &group.guid)?;
            self.rates("StockGroup", id, &group.rates)?;
            groups.insert(key(&group.name), id);
        }
        self.count("Stock groups", data.stock_groups.len(), added, 0);

        let (mut added, mut failed) = (0, 0);
        for (index, record) in data.items.iter().enumerate() {
            if index % 200 == 0 {
                self.step("Stock items", index, data.items.len())?;
            }
            if let Some((id, unit)) = self.books.items.get(&key(&record.name)) {
                let (id, unit) = (*id, Arc::clone(unit));
                self.opening_of_known_item(record, id, &unit)?;
                continue;
            }
            let group = groups.get(&key(&record.parent)).copied().unwrap_or(primary);
            let conn = self.books.conn;
            match attempt(conn, || self.write_item(record, group)) {
                Ok((id, unit)) => {
                    self.books.items.insert(key(&record.name), (id, unit));
                    if record.supply_type.eq_ignore_ascii_case("services") {
                        self.books.services.insert(key(&record.name));
                    }
                    added += 1;
                }
                Err(Error::Validation(reason)) => {
                    failed += 1;
                    self.except(
                        "Not imported",
                        format!("Stock item {}", record.name),
                        reason,
                        "",
                    );
                }
                Err(other) => return Err(other),
            }
        }
        self.count("Stock items", data.items.len(), added, failed);
        Ok(())
    }

    fn write_item(
        &self,
        record: &source::ItemRecord,
        group: i64,
    ) -> Result<(i64, Arc<UnitMeasure>)> {
        let company = self.books.company;
        let conn = self.conn();
        let unit = if record.unit.is_empty() {
            conn.change(
                "INSERT INTO stock_units(company_id, symbol, formal_name, decimal_places)
                 SELECT ?1, 'No unit', 'No unit', 3 WHERE NOT EXISTS(SELECT 1 FROM stock_units WHERE company_id = ?1 AND symbol = 'No unit')",
                [company],
            )?;
            Arc::new(UnitMeasure::simple("No unit", 3))
        } else {
            Arc::clone(
                self.books
                    .units
                    .get(&unit_key(&record.unit))
                    .ok_or_else(|| Error::Validation(format!("Unit {} is missing", record.unit)))?,
            )
        };
        let unit_id: i64 = conn.read_row(
            "SELECT id FROM stock_units WHERE company_id = ?1 AND symbol = ?2",
            params![company, unit.symbol],
            |r| r.get(0),
        )?;
        let id = inventory::create_stock_item_on_connection(
            conn,
            company,
            &record.name,
            unit_id,
            group,
            &record.description,
        )?;
        self.identify("stockitem", id, &record.guid)?;
        let code = self
            .data
            .units
            .iter()
            .find(|u| u.name.eq_ignore_ascii_case(&record.unit))
            .map(|u| u.code.clone())
            .unwrap_or_default();
        conn.change(
            "INSERT INTO stock_item_details(item_id, company_id, alias, part_number, category, supply_type, valuation_method, unit_code) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                id, company, record.alias, record.part_number, record.category,
                if record.supply_type.eq_ignore_ascii_case("services") { "Services" } else { "Goods" },
                record.valuation, code
            ],
        )?;
        self.rates("StockItem", id, &record.rates)?;
        self.write_opening_stock(record, id, &unit)?;
        Ok((id, unit))
    }

    /// The same as for a ledger that was here already.
    fn opening_of_known_item(
        &mut self,
        record: &source::ItemRecord,
        id: i64,
        unit: &UnitMeasure,
    ) -> Result<()> {
        if record.openings.is_empty() {
            return Ok(());
        }
        let mut wanted = 0;
        for opening in &record.openings {
            // One that cannot be read is told about when it is written.
            wanted += self.quantity(unit, &opening.quantity).unwrap_or_default();
        }
        let (entered, here): (i64, i64) = self.conn().read_row(
            "SELECT COUNT(*), COALESCE(SUM(quantity), 0) FROM stock_adjustments WHERE company_id = ?1 AND item_id = ?2 AND date <= ?3",
            params![self.books.company, id, self.opening_date],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let reason = if entered == 0 && !self.linked("stockitem", id)? {
            match attempt(self.books.conn, || {
                self.write_opening_stock(record, id, unit)
            }) {
                Ok(()) => return Ok(()),
                Err(Error::Validation(reason)) => reason,
                Err(other) => return Err(other),
            }
        } else if here != wanted {
            format!(
                "The item was here already with an opening stock of {}, and Tally has {}. Correct it with item adjust",
                crate::inventory::format_quantity(here.into()),
                crate::inventory::format_quantity(wanted.into())
            )
        } else {
            return Ok(());
        };
        self.except(
            "Not imported",
            format!("Opening of {}", record.name),
            reason,
            "",
        );
        Ok(())
    }

    fn write_opening_stock(
        &self,
        record: &source::ItemRecord,
        id: i64,
        unit: &UnitMeasure,
    ) -> Result<()> {
        let company = self.books.company;
        let conn = self.conn();
        for opening in &record.openings {
            let quantity = self.quantity(unit, &opening.quantity)?;
            if quantity == 0 {
                continue;
            }
            let place = self.place(&opening.godown)?;
            let batch = self.batch(
                id,
                &opening.batch,
                opening.manufactured.as_deref(),
                opening.expires.as_deref(),
            )?;
            let receipt = inventory::insert_stock_adjustment(
                conn,
                company,
                id,
                place,
                batch,
                &self.opening_date,
                quantity,
                "Opening stock from Tally",
            )?;
            if quantity > 0 && opening.value > 0 {
                crate::actual_cost::insert_receipt_cost(
                    conn,
                    receipt,
                    opening.value,
                    "Opening stock value from Tally",
                )?;
            }
        }
        Ok(())
    }

    /// Quantities finer than the books keep are rounded to a thousandth.
    fn quantity(&self, unit: &UnitMeasure, text: &str) -> Result<i64> {
        if text.trim().is_empty() {
            return Ok(0);
        }
        unit.quantity(text).or_else(|error| {
            let mut parts = text.split_whitespace();
            let number = parts.next().unwrap_or_default().parse::<Decimal>();
            let factor = unit.factor_for(&parts.collect::<Vec<_>>().join(" "));
            match (number, factor) {
                (Ok(number), Ok(factor)) => (number * factor * Decimal::from(1000))
                    .round()
                    .to_i64()
                    .ok_or(error),
                _ => Err(error),
            }
        })
    }

    fn place(&self, name: &str) -> Result<i64> {
        self.books
            .godowns
            .get(&key(self.books.godown(name)))
            .copied()
            .ok_or_else(|| Error::Validation(format!("Godown {name} is missing")))
    }

    fn batch(
        &self,
        item: i64,
        name: &str,
        made: Option<&str>,
        expires: Option<&str>,
    ) -> Result<Option<i64>> {
        if name.is_empty() {
            return Ok(None);
        }
        let company = self.books.company;
        if let Some(id) = inventory::find_stock_batch(self.conn(), company, item, name)? {
            return Ok(Some(id));
        }
        inventory::create_stock_batch_on_connection(self.conn(), company, item, name, made, expires)
            .map(Some)
    }

    fn vouchers(&mut self) -> Result<()> {
        let company = self.books.company;
        let mut known = HashMap::<String, String>::new();
        {
            let mut stmt = self.conn().prepare_cached(
                "SELECT lower(guid), alteration_id FROM imported_record_metadata WHERE company_id = ?1
                 AND kind IN ('voucher', 'stocknote', 'order', 'stockreturn', 'stockcount', 'stockjournal', 'cancelledvoucher', 'optionalvoucher')",
            )?;
            for row in stmt.query_map([company], |r| Ok((r.get(0)?, r.get(1)?)))? {
                let (guid, alteration) = row?;
                known.insert(guid, alteration);
            }
        }
        let ours: Option<String> = self
            .conn()
            .read_row(
                "SELECT identity FROM tally_identities WHERE company_id = ?1",
                [company],
                |r| r.get(0),
            )
            .optional()?;
        let mut numbers = HashSet::<(&'static str, String, String)>::new();
        let mut documents = HashSet::<(bool, String, String, String)>::new();
        {
            let mut stmt = self.conn().prepare_cached(
                "SELECT kind, date, reference FROM vouchers WHERE company_id = ?1",
            )?;
            let kinds = [
                VoucherKind::Journal,
                VoucherKind::Payment,
                VoucherKind::Receipt,
                VoucherKind::Transfer,
                VoucherKind::Sales,
                VoucherKind::Purchase,
                VoucherKind::CreditNote,
                VoucherKind::DebitNote,
            ];
            for row in stmt.query_map([company], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })? {
                let (kind, date, number) = row?;
                if let Some(kind) = kinds.iter().find(|k| k.as_str() == kind) {
                    numbers.insert((kind.as_str(), date, key(&number)));
                }
            }
            let mut stmt = self.conn().prepare_cached(
                "SELECT i.kind, l.name, v.reference, COALESCE(o.original_date, v.date) FROM invoices i JOIN vouchers v ON v.id = i.voucher_id
                 LEFT JOIN opening_bills o ON o.invoice_id = i.id
                 JOIN ledgers l ON l.id = i.party_ledger_id WHERE i.company_id = ?1",
            )?;
            for row in stmt.query_map([company], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })? {
                let (kind, party, number, date) = row?;
                documents.insert((
                    kind == "Sale",
                    key(&party),
                    key(&number),
                    financial_year(&date),
                ));
            }
        }

        let data = self.data;
        let mut order: Vec<usize> = (0..data.vouchers.len()).collect();
        order.sort_by(|a, b| data.vouchers[*a].date.cmp(&data.vouchers[*b].date));
        let (copies, years) = self.mark_years(&order, &known)?;
        let voucher = |index: usize| copies.get(&index).unwrap_or(&data.vouchers[index]);
        let mut plan = Vec::<Planned>::new();
        let mut counts = Vec::<MigrationCount>::new();
        let slot = |counts: &mut Vec<MigrationCount>, base: Base| -> usize {
            let kind = match base {
                Base::Other => "Other vouchers",
                other => other.label(),
            };
            counts
                .iter()
                .position(|c| c.kind == kind)
                .unwrap_or_else(|| {
                    counts.push(MigrationCount {
                        kind: kind.into(),
                        found: 0,
                        added: 0,
                        present: 0,
                        retained: 0,
                        failed: 0,
                    });
                    counts.len() - 1
                })
        };
        let mut tracked = HashSet::new();
        let mut changed = 0;
        for index in order {
            let v = voucher(index);
            // Attendance is copied with the employees.
            if !v.attendance.is_empty() && !v.cancelled && !v.optional {
                continue;
            }
            let (base, type_id) = self
                .books
                .types
                .get(&key(&v.voucher_type))
                .copied()
                .unwrap_or((Base::Other, None));
            let count = slot(&mut counts, base);
            counts[count].found += 1;
            // Also for notes that are here already: a bill for them that comes
            // later must not move the goods again.
            if !v.cancelled
                && !v.optional
                && matches!(
                    base,
                    Base::DeliveryNote
                        | Base::ReceiptNote
                        | Base::RejectionsIn
                        | Base::RejectionsOut
                )
            {
                for part in v.items.iter().flat_map(|item| &item.batches) {
                    if !part.tracking.is_empty() {
                        tracked.insert((
                            base == Base::DeliveryNote || base == Base::RejectionsIn,
                            key(&part.tracking),
                        ));
                    }
                }
            }
            // Entered here first and sent to Tally.
            if crate::tally_export::is_ours(ours.as_deref(), &v.guid) {
                counts[count].present += 1;
                continue;
            }
            if let Some(alteration) = known.get(&v.guid.to_lowercase()) {
                counts[count].present += 1;
                if *alteration != v.alter_id && !alteration.is_empty() && !v.alter_id.is_empty() {
                    changed += 1;
                    self.exceptions.push((
                        "Not imported",
                        format!("{} {}", v.voucher_type, v.number),
                        Some(v.date.clone()),
                        "Changed in Tally after it was first migrated. Correct the copy in these books.".into(),
                        v.xml.clone(),
                    ));
                }
                continue;
            }
            let retained = v.cancelled
                || v.optional
                || matches!(base, Base::Memorandum | Base::ReversingJournal);
            if retained {
                self.retain(v)?;
                counts[count].retained += 1;
                continue;
            }
            // Numbers restart each year and repeat across voucher types.
            let mut number = if v.number.is_empty() {
                format!("{}-{}", base.label(), v.alter_id)
            } else {
                v.number.clone()
            };
            let kind = base.posting_kind().as_str();
            let posted = !matches!(
                base,
                Base::SalesOrder
                    | Base::PurchaseOrder
                    | Base::DeliveryNote
                    | Base::ReceiptNote
                    | Base::RejectionsIn
                    | Base::RejectionsOut
                    | Base::StockJournal
                    | Base::PhysicalStock
            );
            if posted {
                let plain = number.clone();
                let year = financial_year(&v.date);
                let party = key(&v.party);
                let sale = matches!(base, Base::Sales);
                let mut tries = 0;
                loop {
                    let taken = numbers.contains(&(kind, v.date.clone(), key(&number)))
                        || (matches!(base, Base::Sales | Base::Purchase)
                            && documents.contains(&(
                                sale,
                                party.clone(),
                                key(&number),
                                year.clone(),
                            )));
                    if !taken {
                        break;
                    }
                    tries += 1;
                    number = match tries {
                        1 if !v.voucher_type.eq_ignore_ascii_case(base.label()) => {
                            format!("{plain} ({})", v.voucher_type)
                        }
                        1 | 2 => format!("{plain} ({year})"),
                        n => format!("{plain} ({year}-{n})"),
                    };
                }
                numbers.insert((kind, v.date.clone(), key(&number)));
                if matches!(base, Base::Sales | Base::Purchase) {
                    documents.insert((sale, party, key(&number), year));
                }
            }
            plan.push(Planned {
                index,
                base,
                type_id,
                number,
                count,
            });
        }
        if changed > 0 {
            self.except(
                "Note",
                "Vouchers changed in Tally".into(),
                format!("{changed} vouchers were altered in Tally since the last migration"),
                "",
            );
        }

        // Invoices, settlements and stock documents first go through the full
        // importer, which links bills, orders and deliveries.
        let total = plan.len();
        let mut detailed = HashMap::<usize, String>::new();
        for (at, row) in plan.iter().enumerate() {
            let v = voucher(row.index);
            let header = |view| Header {
                base: row.base.label(),
                number: &row.number,
                view,
            };
            let xml = match row.base {
                Base::Sales | Base::Purchase | Base::CreditNote | Base::DebitNote => {
                    canonical::invoice(&self.books, v, &header("Invoice Voucher View"), row.base)
                }
                Base::Receipt | Base::Payment => {
                    canonical::settlement(&self.books, v, &header("Accounting Voucher View"))
                }
                Base::SalesOrder
                | Base::PurchaseOrder
                | Base::DeliveryNote
                | Base::ReceiptNote
                | Base::RejectionsIn
                | Base::RejectionsOut => {
                    canonical::stock_document(&self.books, v, &header("Invoice Voucher View"))
                }
                _ => None,
            };
            if let Some(xml) = xml {
                detailed.insert(at, xml);
            }
        }
        let mut done = HashSet::new();
        let mut reasons = HashMap::<usize, String>::new();
        let mut pending: Vec<usize> = detailed.keys().copied().collect();
        pending.sort_unstable();
        let mut handled = 0;
        for chunk in pending.chunks(2000) {
            self.step("Invoices and settlements", handled, total)?;
            handled += chunk.len();
            self.import_detailed(chunk.to_vec(), &plan, &detailed, &mut done, &mut reasons, 0)?;
        }

        for (at, row) in plan.iter().enumerate() {
            if at % 200 == 0 {
                self.step("Vouchers", at, total)?;
            }
            let v = voucher(row.index);
            if row.base == Base::PhysicalStock {
                continue;
            }
            let conn = self.books.conn;
            let result = if done.contains(&at) {
                self.annotate(v, row)
            } else {
                attempt(conn, || self.post(v, row, &tracked))
            };
            match result {
                Ok(()) => counts[row.count].added += 1,
                Err(Error::Validation(reason)) => {
                    counts[row.count].failed += 1;
                    let reason = match reasons.get(&at) {
                        Some(first)
                            if matches!(row.base, Base::SalesOrder | Base::PurchaseOrder) =>
                        {
                            first.clone()
                        }
                        _ => reason,
                    };
                    self.exceptions.push((
                        "Not imported",
                        format!("{} {}", v.voucher_type, v.number),
                        Some(v.date.clone()),
                        reason,
                        v.xml.clone(),
                    ));
                }
                Err(other) => return Err(other),
            }
        }
        // Counts compare with the book quantity, so they come last, by date.
        for row in plan.iter().filter(|row| row.base == Base::PhysicalStock) {
            let v = voucher(row.index);
            let conn = self.books.conn;
            match attempt(conn, || self.count_stock(v)) {
                Ok(()) => counts[row.count].added += 1,
                Err(Error::Validation(reason)) => {
                    counts[row.count].failed += 1;
                    self.exceptions.push((
                        "Not imported",
                        format!("{} {}", v.voucher_type, v.number),
                        Some(v.date.clone()),
                        reason,
                        v.xml.clone(),
                    ));
                }
                Err(other) => return Err(other),
            }
        }
        self.unmark_years(&years)?;
        self.counts.extend(counts);
        Ok(())
    }

    fn import_detailed(
        &mut self,
        mut rows: Vec<usize>,
        plan: &[Planned],
        xml: &HashMap<usize, String>,
        done: &mut HashSet<usize>,
        reasons: &mut HashMap<usize, String>,
        depth: usize,
    ) -> Result<()> {
        let mut last = String::new();
        for _ in 0..8 {
            if rows.is_empty() {
                return Ok(());
            }
            let mut file = String::from("<ENVELOPE><BODY><DATA><TALLYMESSAGE>");
            for row in &rows {
                file.push_str(&xml[row]);
            }
            file.push_str("</TALLYMESSAGE></DATA></BODY></ENVELOPE>");
            let preview = match self.store.preview_xml_import_batch(
                self.books.company,
                &[file.as_bytes()],
                Some(&self.opening_date),
            ) {
                Ok(preview) => preview,
                Err(Error::Validation(reason)) => {
                    last = reason;
                    break;
                }
                Err(other) => return Err(other),
            };
            if preview.can_apply() {
                match attempt(self.conn(), || self.store.write_previewed_import(&preview)) {
                    Ok(()) => {
                        done.extend(rows);
                        return Ok(());
                    }
                    Err(Error::Validation(reason)) => last = reason,
                    Err(other) => return Err(other),
                }
                break;
            }
            last = preview.issues().first().cloned().unwrap_or_default();
            let mut blamed = HashMap::<&str, &str>::new();
            for issue in preview.issues() {
                if let Some(rest) = issue.strip_prefix("Voucher ") {
                    for row in &rows {
                        let number = plan[*row].number.as_str();
                        if rest
                            .strip_prefix(number)
                            .is_some_and(|r| r.starts_with(':'))
                        {
                            blamed.entry(number).or_insert(issue);
                        }
                    }
                }
            }
            if blamed.is_empty() {
                break;
            }
            let (out, keep): (Vec<usize>, Vec<usize>) = rows
                .iter()
                .copied()
                .partition(|row| blamed.contains_key(plan[*row].number.as_str()));
            // Several voucher types can share a number, so the innocent ones
            // get another chance once the batch without them is in.
            let mut same = HashMap::<&str, usize>::new();
            for row in &out {
                *same.entry(plan[*row].number.as_str()).or_default() += 1;
            }
            for row in &out {
                reasons.insert(*row, blamed[plan[*row].number.as_str()].to_owned());
            }
            let retry: Vec<usize> = out
                .iter()
                .copied()
                .filter(|row| same[plan[*row].number.as_str()] > 1)
                .collect();
            rows = keep;
            if !retry.is_empty() && depth < 12 {
                self.import_detailed(rows, plan, xml, done, reasons, depth + 1)?;
                for row in retry {
                    self.import_detailed(vec![row], plan, xml, done, reasons, 12)?;
                }
                return Ok(());
            }
        }
        if rows.len() == 1 || depth >= 24 {
            for row in rows {
                reasons.insert(row, last.clone());
            }
            return Ok(());
        }
        let later = rows.split_off(rows.len() / 2);
        self.import_detailed(rows, plan, xml, done, reasons, depth + 1)?;
        self.import_detailed(later, plan, xml, done, reasons, depth + 1)
    }

    /// Keep a voucher that Tally itself does not post.
    fn retain(&self, v: &VoucherRecord) -> Result<()> {
        let company = self.books.company;
        let meta = metadata(&v.guid, &v.alter_id);
        if v.cancelled {
            self.conn().change(
                "INSERT INTO cancelled_vouchers(company_id, date, voucher_type, reference, party, narration, type_key, reference_key, has_source_id, registration_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 1, ?9)",
                params![company, v.date, v.voucher_type, v.number, v.party, v.narration, v.voucher_type.to_lowercase(), v.number.to_lowercase(), self.registered_as(v)],
            )?;
            let id = self.conn().last_insert_rowid();
            return save_metadata(self.conn(), company, "cancelledvoucher", id, &meta);
        }
        let payload = format!(
            "<ENVELOPE><BODY><DATA><MESSAGE>{}</MESSAGE></DATA></BODY></ENVELOPE>",
            v.xml
        );
        self.conn().change(
            "INSERT INTO optional_vouchers(company_id, date, voucher_type, reference, party, narration, payload, has_source_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 1)",
            params![company, v.date, v.voucher_type, v.number, v.party, v.narration, payload],
        )?;
        let id = self.conn().last_insert_rowid();
        save_metadata(self.conn(), company, "optionalvoucher", id, &meta)
    }

    /// Every ledger posting of a voucher, debit positive, with its party flag
    /// and the entry it came from.
    fn postings(&self, v: &VoucherRecord) -> Result<Vec<(Posting, bool, Option<usize>)>> {
        let mut rows = Vec::new();
        let party = self.books.party_entry(v);
        for (index, entry) in v.entries.iter().enumerate() {
            if entry.amount != 0 {
                let ledger = self.books.ledger(&entry.ledger)?.id;
                rows.push((
                    Posting {
                        ledger_id: ledger,
                        amount: entry.amount,
                    },
                    Some(index) == party,
                    Some(index),
                ));
            }
        }
        let sum = |rows: &[(Posting, bool, Option<usize>)]| -> i128 {
            rows.iter().map(|(p, _, _)| i128::from(p.amount)).sum()
        };
        if sum(&rows) != 0 {
            for (ledger, amount) in v
                .items
                .iter()
                .filter(|item| item.nested_in.is_none())
                .flat_map(|item| &item.accounts)
                .filter(|(_, amount)| *amount != 0)
            {
                let ledger = self.books.ledger(ledger)?.id;
                rows.push((
                    Posting {
                        ledger_id: ledger,
                        amount: *amount,
                    },
                    false,
                    None,
                ));
            }
        }
        if sum(&rows) != 0 {
            return Err(Error::Validation(format!(
                "Debits and credits differ by {} in the export",
                crate::format_amount(sum(&rows) as i64)
            )));
        }
        Ok(rows)
    }

    fn post(
        &self,
        v: &VoucherRecord,
        row: &Planned,
        tracked: &HashSet<(bool, String)>,
    ) -> Result<()> {
        match row.base {
            Base::SalesOrder | Base::PurchaseOrder => {
                return Err(Error::Validation("The order could not be read".into()))
            }
            Base::Other => {
                return Err(Error::Validation(format!(
                    "{} vouchers do not post accounts or stock. The original is kept here.",
                    v.voucher_type
                )))
            }
            Base::DeliveryNote
            | Base::ReceiptNote
            | Base::RejectionsIn
            | Base::RejectionsOut
            | Base::StockJournal
            | Base::MaterialIn
            | Base::MaterialOut => {
                let inward = match row.base {
                    Base::DeliveryNote | Base::RejectionsOut => Some(false),
                    Base::ReceiptNote | Base::RejectionsIn => Some(true),
                    _ => None,
                };
                let journal = self
                    .move_stock(v, row, inward, |_| true)?
                    .ok_or_else(|| Error::Validation("The voucher moves no stock".into()))?;
                return save_metadata(
                    self.conn(),
                    self.books.company,
                    "stockjournal",
                    journal,
                    &metadata(&v.guid, &v.alter_id),
                );
            }
            _ => {}
        }
        let company = self.books.company;
        let rows = self.postings(v)?;
        let postings: Vec<Posting> = rows.iter().map(|(p, _, _)| p.clone()).collect();
        if postings.is_empty() && !v.items.is_empty() {
            let journal = self
                .move_stock(v, row, None, |_| true)?
                .ok_or_else(|| Error::Validation("The voucher has no value or quantity".into()))?;
            return save_metadata(
                self.conn(),
                company,
                "stockjournal",
                journal,
                &metadata(&v.guid, &v.alter_id),
            );
        }
        let parties: Vec<usize> = rows
            .iter()
            .enumerate()
            .filter(|(_, (_, party, _))| *party)
            .map(|(i, _)| i)
            .collect();
        let id = insert_voucher_draft(
            self.conn(),
            company,
            VoucherDraft {
                kind: row.base.posting_kind(),
                reference: &row.number,
                date: &v.date,
                narration: &v.narration,
                postings: &postings,
                party_lines: &parties,
            },
        )?;
        save_metadata(
            self.conn(),
            company,
            "voucher",
            id,
            &metadata(&v.guid, &v.alter_id),
        )?;
        for entry in &v.entries {
            for bill in &entry.bills {
                let kind = ["New Ref", "Agst Ref", "Advance"]
                    .into_iter()
                    .find(|k| k.eq_ignore_ascii_case(&bill.kind))
                    .unwrap_or("On Account");
                let bill_date = v.reference_date.clone().unwrap_or_else(|| v.date.clone());
                let due = source::date(&bill.credit).or_else(|| {
                    let days = bill.credit.split_whitespace().next()?.parse::<u64>().ok()?;
                    let due = parse_date(&v.date)
                        .ok()?
                        .checked_add_days(chrono::Days::new(days))?;
                    Some(due.to_string())
                });
                add_bill_reference(
                    self.conn(),
                    company,
                    id,
                    &BillReference {
                        ledger_id: self.books.ledger(&entry.ledger)?.id,
                        kind: kind.into(),
                        name: bill.name.clone(),
                        amount: bill.amount,
                        bill_date: Some(bill_date),
                        due_date: due,
                    },
                )?;
            }
        }
        // Goods already moved by a delivery or receipt note move only once.
        let outgoing = matches!(row.base, Base::Sales | Base::CreditNote);
        if let Some(journal) = self.move_stock(v, row, None, |tracking| {
            tracking.is_empty() || !tracked.contains(&(outgoing, key(tracking)))
        })? {
            self.conn().change(
                "INSERT INTO migration_stock_links(voucher_id, journal_id) VALUES (?1, ?2)",
                params![id, journal],
            )?;
        }
        self.describe(v, row, id)
    }

    fn move_stock(
        &self,
        v: &VoucherRecord,
        row: &Planned,
        inward: Option<bool>,
        moves: impl Fn(&str) -> bool,
    ) -> Result<Option<i64>> {
        struct Move {
            item: i64,
            quantity: i64,
            amount: Option<i64>,
            parts: Vec<(i64, Option<i64>, i64, Option<i64>)>,
        }
        // The sale value of goods is not their cost.
        let costed = !matches!(
            row.base,
            Base::Sales | Base::CreditNote | Base::DeliveryNote | Base::RejectionsIn
        );
        let mut lines = Vec::new();
        for item in &v.items {
            let Some((id, unit)) = self.books.items.get(&key(&item.item)) else {
                return Err(Error::Validation(format!(
                    "Stock item {} is not in the books. Include the masters export.",
                    item.item
                )));
            };
            let sign = if inward.unwrap_or(item.inward) { 1 } else { -1 };
            let cost = |amount: i64| (costed && amount != 0).then_some(amount.abs());
            let mut parts = Vec::new();
            for part in &item.batches {
                let quantity = sign * self.quantity(unit, &part.actual)?;
                if quantity == 0 || !moves(&part.tracking) {
                    continue;
                }
                let place = self.place(if part.godown.is_empty() {
                    &part.destination
                } else {
                    &part.godown
                })?;
                parts.push((
                    place,
                    self.batch(*id, &part.batch, None, None)?,
                    quantity,
                    cost(part.amount),
                ));
            }
            if item.batches.is_empty() {
                let quantity = sign * self.quantity(unit, &item.actual)?;
                if quantity != 0 {
                    parts.push((self.place("")?, None, quantity, cost(item.amount)));
                }
            }
            if parts.is_empty() {
                continue;
            }
            let amount = parts.iter().map(|p| p.3).sum::<Option<i64>>();
            lines.push(Move {
                item: *id,
                quantity: parts.iter().map(|p| p.2).sum(),
                amount,
                parts,
            });
        }
        lines.retain(|line| line.quantity != 0);
        if lines.is_empty() {
            return Ok(None);
        }
        let reference = if row.number.is_empty() {
            &v.guid
        } else {
            &row.number
        };
        let reference = self.free_journal_number(&v.voucher_type, &v.date, reference)?;
        let entries = lines
            .iter()
            .map(|line| EntryInput {
                item: line.item,
                quantity: line.quantity,
                rate: None,
                amount: line.amount,
                allocations: line
                    .parts
                    .iter()
                    .map(|&(location, batch, quantity, amount)| AllocationInput {
                        location,
                        batch,
                        quantity,
                        rate: None,
                        amount: line.amount.and(amount),
                    })
                    .collect(),
            })
            .collect();
        crate::stock_journals::write(
            self.conn(),
            self.books.company,
            JournalInput {
                date: &v.date,
                voucher_type: &v.voucher_type,
                reference: &reference,
                narration: &v.narration,
                entries,
                enforce_negative_stock: false,
            },
        )
        .map(Some)
    }

    fn free_journal_number(&self, kind: &str, date: &str, reference: &str) -> Result<String> {
        let mut number = reference.to_owned();
        for n in 2.. {
            let taken: bool = self.conn().read_row(
                "SELECT EXISTS(SELECT 1 FROM stock_journals WHERE company_id = ?1 AND date = ?2 AND type_key = ?3 AND reference_key = ?4)",
                params![self.books.company, date, kind.to_lowercase(), number.to_lowercase()],
                |r| r.get(0),
            )?;
            if !taken {
                break;
            }
            number = format!("{reference} ({n})");
        }
        Ok(number)
    }

    fn count_stock(&self, v: &VoucherRecord) -> Result<()> {
        let company = self.books.company;
        let date = parse_date(&v.date)?;
        let mut last = None;
        for item in &v.items {
            let (id, unit) = self.books.items.get(&key(&item.item)).ok_or_else(|| {
                Error::Validation(format!("Stock item {} is not in the books", item.item))
            })?;
            let whole = source::BatchRecord {
                actual: item.actual.clone(),
                ..Default::default()
            };
            let parts = if item.batches.is_empty() {
                std::slice::from_ref(&whole)
            } else {
                &item.batches
            };
            for part in parts {
                let counted = self.quantity(unit, &part.actual)?;
                let place = self.place(&part.godown)?;
                let batch = self.batch(*id, &part.batch, None, None)?;
                let book = inventory::stock_bucket_quantity(
                    self.conn(),
                    company,
                    *id,
                    batch,
                    Some(place),
                    Some(date),
                )?;
                let change = i64::try_from(i128::from(counted) - book)
                    .map_err(|_| Error::Validation("The stock difference is too large".into()))?;
                if change != 0 {
                    last = Some(inventory::insert_stock_adjustment(
                        self.conn(),
                        company,
                        *id,
                        place,
                        batch,
                        &v.date,
                        change,
                        &format!("Physical stock {}", v.number),
                    )?);
                }
            }
        }
        if let Some(id) = last {
            save_metadata(
                self.conn(),
                company,
                "stockcount",
                id,
                &metadata(&v.guid, &v.alter_id),
            )?;
        }
        Ok(())
    }

    /// Add statutory and banking details to a voucher the full importer wrote.
    fn annotate(&self, v: &VoucherRecord, row: &Planned) -> Result<()> {
        let id = self
            .conn()
            .read_row(
                "SELECT local_id FROM imported_record_metadata WHERE company_id = ?1 AND kind = 'voucher' AND lower(guid) = ?2",
                params![self.books.company, v.guid.to_ascii_lowercase()],
                |r| r.get::<_, i64>(0),
            )
            .optional()?;
        match id {
            Some(id)
                if !matches!(
                    row.base,
                    Base::SalesOrder | Base::PurchaseOrder | Base::DeliveryNote | Base::ReceiptNote
                ) =>
            {
                self.describe(v, row, id)
            }
            _ => Ok(()),
        }
    }

    fn registered_as(&self, v: &VoucherRecord) -> i64 {
        let found = self.registrations.get(&v.own_gstin);
        found.copied().unwrap_or(gst::MAIN)
    }

    /// Tally names the company's GSTIN on every voucher. The company's details
    /// may leave it out, and there may be several.
    fn registrations(&mut self) -> Result<()> {
        let company = self.books.company;
        let mut seen: Vec<(source::RegistrationRecord, usize)> = Vec::new();
        for r in &self.data.registrations {
            if !seen.iter().any(|(s, _)| s.gstin == r.gstin) {
                seen.push((r.clone(), 0));
            }
        }
        for v in &self.data.vouchers {
            if v.own_gstin.is_empty() {
                continue;
            }
            match seen.iter_mut().find(|(s, _)| s.gstin == v.own_gstin) {
                Some((_, count)) => *count += 1,
                None => seen.push((
                    source::RegistrationRecord {
                        name: v.own_registration.clone(),
                        gstin: v.own_gstin.clone(),
                        state: v.own_state.clone(),
                        ..Default::default()
                    },
                    1,
                )),
            }
        }
        let profile = self.store.company_profile(company)?;
        let mut own = profile.tax_id.trim().to_uppercase();
        if own.is_empty() {
            let home = gst::state_code(&profile.region);
            let best = seen.iter().max_by_key(|(r, count)| {
                (home.is_some() && gst::state_code(&r.gstin) == home, *count)
            });
            if let Some((r, _)) = best {
                own = r.gstin.clone();
                self.conn().change(
                    "UPDATE company_profiles SET tax_id = ?2, registration_type = ?3 WHERE company_id = ?1",
                    params![company, own, registration_kind(&r.kind)],
                )?;
            }
        }
        let mut known: HashMap<String, i64> = HashMap::new();
        let mut names = HashSet::new();
        for r in self.store.gst_registrations(company)? {
            names.insert(r.name.to_lowercase());
            known.insert(r.gstin, r.id);
        }
        known.insert(own, gst::MAIN);
        for (r, _) in seen {
            if known.contains_key(&r.gstin) {
                continue;
            }
            let mut name = r.name.trim();
            if name.is_empty() || !names.insert(name.to_lowercase()) {
                name = &r.gstin;
            }
            let id = gst::save_registration(
                self.conn(),
                company,
                &gst::Registration {
                    name: name.to_owned(),
                    gstin: r.gstin.clone(),
                    state: r.state.clone(),
                    address: r.address.clone(),
                    postal_code: r.pincode.clone(),
                    kind: registration_kind(&r.kind).into(),
                    ..Default::default()
                },
            )?;
            known.insert(r.gstin, id);
        }
        self.registrations = known;
        Ok(())
    }

    fn describe(&self, v: &VoucherRecord, row: &Planned, id: i64) -> Result<()> {
        let company = self.books.company;
        let conn = self.conn();
        gst::mark_voucher(conn, company, id, self.registered_as(v))?;
        write_voucher_details(
            conn,
            company,
            id,
            &VoucherDetails {
                voucher_type_id: row.type_id,
                party_name: v.party.clone(),
                party_gstin: v.gstin.clone(),
                party_registration: v.registration.clone(),
                place_of_supply: v.place_of_supply.clone(),
                reverse_charge: v.reverse_charge,
                supply_type: String::new(),
                original_number: v.original_number.clone(),
                original_date: v.original_date.clone(),
                consignee: v.consignee.clone(),
                dispatch_details: v.dispatch.clone(),
                irn: v.irn.clone(),
                irn_ack_number: v.irn_ack_number.clone(),
                irn_ack_date: v.irn_ack_date.clone(),
                irn_qr: v.irn_qr.clone(),
                eway_bill_number: v.eway_number.clone(),
                eway_bill_date: v.eway_date.clone(),
            },
        )?;
        for entry in &v.entries {
            let ledger = self.books.ledger(&entry.ledger)?;
            for bank in entry.instruments.iter().filter(|_| ledger.money) {
                add_bank_instrument(
                    conn,
                    company,
                    id,
                    &BankInstrument {
                        ledger_id: ledger.id,
                        amount: bank.amount,
                        transaction_type: bank.transaction_type.clone(),
                        instrument_number: bank.number.clone(),
                        instrument_date: bank.date.clone(),
                        bank_date: bank.bank_date.clone(),
                        payee: bank.payee.clone(),
                        bank_name: bank.bank_name.clone(),
                        branch: bank.branch.clone(),
                        account_number: bank.account_number.clone(),
                        ifsc: bank.ifsc.clone(),
                    },
                )?;
            }
        }
        if row.base.trades()
            || (row.base == Base::Journal
                && v.entries
                    .iter()
                    .any(|e| self.books.duty(&e.ledger).is_some()))
        {
            let mut lines = self.books.supply_lines(v);
            let mut tax = TaxTotals::default();
            let toward_party = self
                .books
                .party_entry(v)
                .is_none_or(|party| v.entries[party].amount > 0);
            for entry in &v.entries {
                // Reverse-charge vouchers hold the same tax on both sides.
                if (entry.amount > 0) == toward_party {
                    continue;
                }
                let amount = entry.amount.abs();
                match self.books.duty(&entry.ledger) {
                    Some(Duty::Central) => tax.cgst += amount,
                    Some(Duty::State) => tax.sgst += amount,
                    Some(Duty::Integrated) => tax.igst += amount,
                    Some(Duty::Cess) => tax.cess += amount,
                    None => {}
                }
            }
            if row.base.trades() && !lines.is_empty() {
                gst::spread_tax(&mut lines, tax);
                gst::write_lines(conn, company, id, &lines)?;
            }
        }
        let mut costs: Vec<(&str, i64, &[(String, i64)])> = Vec::new();
        for entry in &v.entries {
            costs.push((&entry.ledger, entry.amount, &entry.costs));
        }
        for item in &v.items {
            let account = match item.nested_in {
                Some(index) => v.entries[index].ledger.as_str(),
                None => item.accounts.first().map_or("", |(ledger, _)| ledger),
            };
            costs.push((account, item.amount, &item.costs));
        }
        let mut used = HashSet::new();
        for (ledger, amount, shares) in costs {
            if shares.is_empty()
                || !matches!(
                    self.books.category(ledger),
                    Some(Category::Income | Category::Expense)
                )
            {
                continue;
            }
            let mut stmt = conn.prepare_cached(
                "SELECT id, amount FROM postings WHERE voucher_id = ?1 AND ledger_id = ?2 ORDER BY amount != ?3, id",
            )?;
            let found = stmt
                .query_map(params![id, self.books.ledger(ledger)?.id, amount], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?
                .into_iter()
                .find(|(posting, _)| !used.contains(posting));
            let Some((posting, posted)) = found else {
                continue;
            };
            let mut shared = HashMap::<String, i64>::new();
            for (centre, share) in shares {
                if let Some(centre) = self.books.centres.get(&key(centre)) {
                    let category: String = conn
                        .prepare_cached("SELECT category FROM cost_centres WHERE id = ?1")?
                        .query_row([centre], |r| r.get(0))?;
                    *shared.entry(category).or_default() += share.abs();
                }
            }
            if shared.values().any(|sum| *sum > posted.abs()) {
                continue;
            }
            used.insert(posting);
            for (centre, share) in shares {
                if let Some(centre) = self.books.centres.get(&key(centre)) {
                    conn.change(
                        "INSERT INTO cost_allocations(posting_id, centre_id, amount) VALUES (?1, ?2, ?3)
                         ON CONFLICT(posting_id, centre_id) DO UPDATE SET amount = amount + excluded.amount",
                        params![posting, centre, share.abs()],
                    )?;
                }
            }
        }
        Ok(())
    }

    fn checks(&mut self) -> Result<Vec<MigrationCheck>> {
        let company = self.books.company;
        let mut rows = Vec::new();
        for (name, tally) in &self.data.ledger_closings {
            // Tally's own profit ledger already includes this year's profit.
            if self
                .data
                .ledgers
                .iter()
                .any(|l| l.name == *name && l.parent.eq_ignore_ascii_case("primary"))
                || name.eq_ignore_ascii_case("Profit & Loss A/c")
            {
                continue;
            }
            let books: i64 = match self.books.ledgers.get(&key(name)) {
                Some(ledger) => self.conn().read_row(
                    "SELECT COALESCE(SUM(p.amount), 0) FROM postings p JOIN vouchers v ON v.id = p.voucher_id
                     WHERE v.company_id = ?1 AND p.ledger_id = ?2",
                    params![company, ledger.id],
                    |r| r.get(0),
                )?,
                None => 0,
            };
            rows.push(MigrationCheck {
                kind: "Ledger".into(),
                name: name.clone(),
                tally: *tally,
                books,
            });
        }
        let last = self.data.vouchers.iter().map(|v| v.date.as_str()).max();
        let worth = self
            .store
            .stock_worth(company, last.unwrap_or(&self.opening_date))?;
        for (name, quantity, value) in &self.data.stock_closings {
            let Some((id, unit)) = self.books.items.get(&key(name)) else {
                continue;
            };
            let books: i64 = self.conn().read_row(
                "SELECT COALESCE(SUM(quantity), 0) FROM warehouse_stock_movements
                 WHERE company_id = ?1 AND item_id = ?2 AND location_only = 0",
                params![company, id],
                |r| r.get(0),
            )?;
            rows.push(MigrationCheck {
                kind: "Stock".into(),
                name: name.clone(),
                tally: self.quantity(unit, quantity)?,
                books,
            });
            let known = self
                .data
                .items
                .iter()
                .find(|item| item.name == *name)
                .is_none_or(|item| {
                    item.valuation.is_empty()
                        || crate::actual_cost::Costing::parse(&item.valuation)
                            .is_some_and(|costing| costing != crate::actual_cost::Costing::Standard)
                });
            if known && *value != 0 {
                rows.push(MigrationCheck {
                    kind: "Stock value".into(),
                    name: name.clone(),
                    tally: *value,
                    books: worth
                        .get(id)
                        .and_then(|item| item.value)
                        .and_then(|value| i64::try_from(value).ok())
                        .unwrap_or(0),
                });
            }
        }
        Ok(rows)
    }

    fn finish(&mut self, source: &str) -> Result<i64> {
        let checks = self.checks()?;
        for (name, reason, xml) in &self.data.unreadable {
            self.exceptions.push((
                "Not imported",
                name.clone(),
                None,
                reason.clone(),
                xml.clone(),
            ));
        }
        let conn = self.books.conn;
        conn.change(
            "INSERT INTO migration_runs(company_id, source, tally_company) VALUES (?1, ?2, ?3)",
            params![self.books.company, source, self.data.company.name],
        )?;
        let run = conn.last_insert_rowid();
        for (position, count) in self.counts.iter().filter(|c| c.found > 0).enumerate() {
            conn.change(
                "INSERT INTO migration_counts(run_id, position, kind, found, added, present, retained, failed) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![run, position, count.kind, count.found, count.added, count.present, count.retained, count.failed],
            )?;
        }
        for (severity, name, date, reason, xml) in &self.exceptions {
            conn.change(
                "INSERT INTO migration_exceptions(run_id, severity, name, date, reason, xml) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![run, severity, name, date, reason, xml],
            )?;
        }
        for check in checks {
            conn.change(
                "INSERT INTO migration_checks(run_id, kind, name, tally, books) VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT DO NOTHING",
                params![run, check.kind, check.name, check.tally, check.books],
            )?;
        }
        Ok(run)
    }
}

struct Planned {
    index: usize,
    base: Base,
    type_id: Option<i64>,
    number: String,
    count: usize,
}

/// "2026-27" for a date in the year starting April 2026.
fn financial_year(date: &str) -> String {
    let year: i32 = date.get(..4).and_then(|y| y.parse().ok()).unwrap_or(0);
    let start = if date.get(5..7).is_some_and(|month| month < "04") {
        year - 1
    } else {
        year
    };
    format!("{start}-{:02}", (start + 1).rem_euclid(100))
}

impl TallyData {
    /// The date opening balances apply to.
    pub fn suggested_books_from(&self) -> Option<String> {
        self.company.books_from.clone().or_else(|| {
            let first = self.vouchers.iter().map(|v| v.date.as_str()).min()?;
            Some(format!("{}-04-01", &financial_year(first)[..4]))
        })
    }
}

impl Store {
    /// Bring everything into one company in a single transaction and check the
    /// closing balances Tally reported. The progress callback returns false to
    /// cancel, which leaves the database unchanged.
    pub fn migrate_from_tally(
        &mut self,
        data: &TallyData,
        options: &MigrationOptions,
        progress: &mut dyn FnMut(Progress) -> bool,
    ) -> Result<i64> {
        self.conn.execute_batch("BEGIN IMMEDIATE")?;
        match self.migrate_inside(data, options, progress) {
            Ok(run) => {
                self.conn.execute_batch("COMMIT")?;
                self.tune();
                Ok(run)
            }
            Err(error) => {
                self.conn.execute_batch("ROLLBACK")?;
                Err(error)
            }
        }
    }

    fn migrate_inside(
        &self,
        data: &TallyData,
        options: &MigrationOptions,
        progress: &mut dyn FnMut(Progress) -> bool,
    ) -> Result<i64> {
        let opening_date = options
            .books_from
            .clone()
            .or_else(|| data.suggested_books_from())
            .ok_or_else(|| Error::Validation("Enter the date the books begin".into()))?;
        let opening_date = parse_date(&opening_date)?.to_string();
        if let Some(early) = data
            .vouchers
            .iter()
            .filter(|v| v.date < opening_date)
            .count()
            .checked_sub(1)
        {
            return Err(Error::Validation(format!(
                "{} vouchers are dated before the books begin on {opening_date}. Enter an earlier date.",
                early + 1
            )));
        }
        let company = match &options.target {
            Target::Existing(id) => {
                if !self.companies()?.iter().any(|c| c.id == *id) {
                    return Err(Error::Validation("Select an existing company".into()));
                }
                *id
            }
            Target::New(name) => {
                let name = crate::required(name, "Company name")?;
                if self
                    .companies()?
                    .iter()
                    .any(|c| c.name.eq_ignore_ascii_case(name))
                {
                    return Err(Error::Validation(format!(
                        "A company named {name} already exists"
                    )));
                }
                self.conn
                    .change("INSERT INTO companies(name) VALUES (?1)", [name])?;
                let id = self.conn.last_insert_rowid();
                crate::seed_groups(&self.conn, id)?;
                inventory::seed_stock_groups(&self.conn, id)?;
                inventory::seed_stock_locations(&self.conn, id)?;
                let info = &data.company;
                self.conn.change(
                    "INSERT INTO company_profiles(company_id, address, region, postal_code, country, email, phone, tax_id, registration_type, financial_year_start, books_start)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                    params![
                        id, info.address, info.state, info.pincode, info.country, info.email, info.phone, info.gstin,
                        if info.gstin.is_empty() { "" } else { "Regular" },
                        info.year_from.as_deref().unwrap_or(&opening_date), opening_date
                    ],
                )?;
                id
            }
        };
        let mut run = Run {
            store: self,
            data,
            books: load_books(&self.conn, self, company)?,
            opening_date,
            registrations: HashMap::new(),
            counts: Vec::new(),
            exceptions: Vec::new(),
            progress,
        };
        run.step("Groups and types", 0, 1)?;
        run.groups()?;
        run.cost_centres()?;
        run.voucher_types()?;
        run.ledgers()?;
        run.units()?;
        run.stock_masters()?;
        run.registrations()?;
        run.vouchers()?;
        run.payroll()?;
        run.budgets()?;
        run.scenarios()?;
        run.step("Checking balances", 0, 1)?;
        run.finish(&options.source)
    }

    pub fn migration_runs(&self) -> Result<Vec<MigrationRun>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, company_id, finished_at, source, tally_company FROM migration_runs ORDER BY id DESC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(MigrationRun {
                id: r.get(0)?,
                company: r.get(1)?,
                finished_at: r.get(2)?,
                source: r.get(3)?,
                tally_company: r.get(4)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn migration_counts(&self, run: i64) -> Result<Vec<MigrationCount>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT kind, found, added, present, retained, failed FROM migration_counts WHERE run_id = ?1 ORDER BY position",
        )?;
        let rows = stmt.query_map([run], |r| {
            Ok(MigrationCount {
                kind: r.get(0)?,
                found: r.get(1)?,
                added: r.get(2)?,
                present: r.get(3)?,
                retained: r.get(4)?,
                failed: r.get(5)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn migration_exceptions(&self, run: i64) -> Result<Vec<MigrationException>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, severity, name, date, reason, xml, resolved FROM migration_exceptions WHERE run_id = ?1 ORDER BY severity, id",
        )?;
        let rows = stmt.query_map([run], |r| {
            Ok(MigrationException {
                id: r.get(0)?,
                severity: r.get(1)?,
                name: r.get(2)?,
                date: r.get(3)?,
                reason: r.get(4)?,
                xml: r.get(5)?,
                resolved: r.get(6)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn resolve_migration_exception(&self, id: i64, resolved: bool) -> Result<()> {
        self.conn.change(
            "UPDATE migration_exceptions SET resolved = ?2 WHERE id = ?1",
            params![id, resolved],
        )?;
        Ok(())
    }

    pub fn migration_checks(&self, run: i64) -> Result<Vec<MigrationCheck>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT kind, name, tally, books FROM migration_checks WHERE run_id = ?1 ORDER BY tally = books, kind, name",
        )?;
        let rows = stmt.query_map([run], |r| {
            Ok(MigrationCheck {
                kind: r.get(0)?,
                name: r.get(1)?,
                tally: r.get(2)?,
                books: r.get(3)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn fixture() -> TallyData {
        let mut data = TallyData::default();
        for bytes in [
            &include_bytes!("../tests/fixtures/tally/companies.xml")[..],
            include_bytes!("../tests/fixtures/tally/all_masters.xml"),
            include_bytes!("../tests/fixtures/tally/voucher_register.xml"),
            include_bytes!("../tests/fixtures/tally/ledger_closings.xml"),
            include_bytes!("../tests/fixtures/tally/stock_closings.xml"),
        ] {
            data.read(bytes).unwrap();
        }
        data
    }

    fn run(store: &mut Store, data: &TallyData, target: Target) -> i64 {
        store
            .migrate_from_tally(
                data,
                &MigrationOptions {
                    target,
                    books_from: None,
                    source: "test".into(),
                },
                &mut |_| true,
            )
            .unwrap()
    }

    #[test]
    fn a_real_company_arrives_with_every_balance_matching() {
        let data = fixture();
        let mut store = Store::memory().unwrap();
        let id = run(&mut store, &data, Target::New("Migrated".into()));
        let checks = store.migration_checks(id).unwrap();
        let invoices: i64 = store
            .conn
            .read_row("SELECT COUNT(*) FROM invoices", [], |r| r.get(0))
            .unwrap();
        assert_eq!(invoices, 6, "five trade invoices and one opening bill");
        assert!(checks.len() > 10);
        assert!(checks.iter().all(|c| c.tally == c.books));
        assert!(store
            .migration_exceptions(id)
            .unwrap()
            .iter()
            .all(|e| e.severity != "Not imported"));
    }

    #[test]
    fn payroll_budgets_and_scenarios_arrive() {
        let ledger = |name: &str, parent: &str, extra: &str| {
            format!("<TALLYMESSAGE><LEDGER NAME=\"{name}\"><PARENT>{parent}</PARENT>{extra}</LEDGER></TALLYMESSAGE>")
        };
        let head = |name: &str, parent: &str, kind: &str, statute: &str| {
            ledger(
                name,
                parent,
                &format!("<FORPAYROLL>Yes</FORPAYROLL><PAYTYPE>{kind}</PAYTYPE><PAYSTATTYPE>{statute}</PAYSTATTYPE><CALCULATIONPERIOD>Months</CALCULATIONPERIOD>"),
            )
        };
        let employee = |name: &str, number: &str, extra: &str| {
            format!("<TALLYMESSAGE><COSTCENTRE NAME=\"{name}\"><MAILINGNAME.LIST><MAILINGNAME>{number}</MAILINGNAME></MAILINGNAME.LIST><PARENT>Office Staff</PARENT><FORPAYROLL>Yes</FORPAYROLL><ISEMPLOYEEGROUP>No</ISEMPLOYEEGROUP><DATEOFJOIN>20240601</DATEOFJOIN><DESIGNATION>Accountant</DESIGNATION>{extra}</COSTCENTRE></TALLYMESSAGE>")
        };
        let pay = |name: &str, amount: i64| {
            format!("<PAYHEADALLOCATIONS.LIST><PAYHEADNAME>{name}</PAYHEADNAME><AMOUNT>{amount}</AMOUNT></PAYHEADALLOCATIONS.LIST>")
        };
        let person = |name: &str, lines: String| {
            format!("<EMPLOYEEENTRIES.LIST><EMPLOYEENAME>{name}</EMPLOYEENAME>{lines}</EMPLOYEEENTRIES.LIST>")
        };
        let away = |date: &str, name: &str, kind: &str, days: &str| {
            format!("<TALLYMESSAGE><VOUCHER VCHTYPE=\"Attendance\"><GUID>away-{date}</GUID><DATE>{date}</DATE><VOUCHERTYPENAME>Attendance</VOUCHERTYPENAME><VOUCHERNUMBER>1</VOUCHERNUMBER><ATTENDANCEENTRIES.LIST><NAME>{name}</NAME><ATTENDANCETYPE>{kind}</ATTENDANCETYPE><ATTDTYPETIMEVALUE>{days}</ATTDTYPETIMEVALUE></ATTENDANCEENTRIES.LIST></VOUCHER></TALLYMESSAGE>")
        };
        let line = |name: &str, amount: i64| {
            format!(
                "<NAME>{name}</NAME><ISTRANSACTION>Yes</ISTRANSACTION><AMOUNT>{amount}</AMOUNT>"
            )
        };
        let xml = [
            "<ENVELOPE><BODY><DATA>".to_owned(),
            ledger("Salary Payable", "Current Liabilities", ""),
            ledger("Rent", "Indirect Expenses", ""),
            "<TALLYMESSAGE><VOUCHERTYPE NAME=\"Memorandum\"><PARENT>Memorandum</PARENT></VOUCHERTYPE></TALLYMESSAGE>".to_owned(),
            head("Basic", "Indirect Expenses", "Earnings for Employees", ""),
            head("Employer PF", "Indirect Expenses", "Employer's Statutory Contributions", "PF Account (A/c No. 1)"),
            head("PF", "Current Liabilities", "Employees' Statutory Deductions", "PF Account (A/c No. 1)"),
            head("TDS on Salary", "Current Liabilities", "Employees' Statutory Deductions", "Income Tax"),
            head("Welfare Share", "Indirect Expenses", "Employer's Other Charges", ""),
            "<TALLYMESSAGE><COSTCENTRE NAME=\"Office Staff\"><FORPAYROLL>Yes</FORPAYROLL><ISEMPLOYEEGROUP>Yes</ISEMPLOYEEGROUP></COSTCENTRE></TALLYMESSAGE>".to_owned(),
            employee("Meera", "M7", "<UANNUMBER>100200300400</UANNUMBER><PANNUMBER>ABCPN1234F</PANNUMBER><EMPLOYEEPERIOD.LIST><PERIODFROM>20260401</PERIODFROM><EMPLOYEERATE.LIST><NAME>Basic</NAME><EMPRATE>30000.00/Month</EMPRATE></EMPLOYEERATE.LIST><EMPLOYEERATE.LIST><NAME>PF</NAME><EMPRATE/></EMPLOYEERATE.LIST></EMPLOYEEPERIOD.LIST>"),
            employee("Ravi", "", "<PANNUMBER>wrong</PANNUMBER>"),
            format!(
                "<TALLYMESSAGE><BUDGET NAME=\"Year\"><BUDGETPERIODS.LIST><STARTINGFROM>20260401</STARTINGFROM><ENDINGAT>20270331</ENDINGAT><GROUPALLOCATIONS.LIST>{}</GROUPALLOCATIONS.LIST><ACCOUNTINGALLOCATIONS.LIST>{}</ACCOUNTINGALLOCATIONS.LIST><ACCOUNTINGALLOCATIONS.LIST>{}</ACCOUNTINGALLOCATIONS.LIST></BUDGETPERIODS.LIST></BUDGET></TALLYMESSAGE>",
                line("Indirect Expenses", -500_000), line("Rent", -20_000), line("Salary Payable", -9)
            ),
            "<TALLYMESSAGE><BUDGET NAME=\"Outlook\"><ISSCENARIO>Yes</ISSCENARIO><INCLUDELIST.LIST><NAME>Memorandum</NAME></INCLUDELIST.LIST></BUDGET></TALLYMESSAGE>".to_owned(),
            format!(
                "<TALLYMESSAGE><VOUCHER VCHTYPE=\"Payroll\"><GUID>pay-1</GUID><DATE>20260430</DATE><VOUCHERTYPENAME>Payroll</VOUCHERTYPENAME><VOUCHERNUMBER>1</VOUCHERNUMBER><CATEGORYENTRY.LIST>{}{}</CATEGORYENTRY.LIST><ALLLEDGERENTRIES.LIST><LEDGERNAME>Salary Payable</LEDGERNAME><AMOUNT>47000</AMOUNT></ALLLEDGERENTRIES.LIST></VOUCHER></TALLYMESSAGE>",
                person("Meera", pay("Basic", -30_000) + &pay("PF", 1_800) + &pay("TDS on Salary", 1_200)),
                person("Ravi", pay("Basic", -20_000))
            ),
            "<TALLYMESSAGE><ATTENDANCETYPE NAME=\"Absent\"><ATTENDANCEPRODUCTIONTYPE>Leave without Pay</ATTENDANCEPRODUCTIONTYPE><ATTENDANCEPERIOD>Days</ATTENDANCEPERIOD></ATTENDANCETYPE></TALLYMESSAGE>".to_owned(),
            away("20260505", "Meera", "Absent", "2 Days"),
            away("20260520", "Meera", "Absent", "0.5 Days"),
            away("20260531", "Ravi", "Pieces", "40 Nos"),
            "</DATA></BODY></ENVELOPE>".to_owned(),
        ]
        .concat();
        let mut data = TallyData::default();
        data.read(xml.as_bytes()).unwrap();
        assert!(data.unreadable.is_empty(), "{:?}", data.unreadable);
        let mut store = Store::memory().unwrap();
        let id = run(&mut store, &data, Target::New("People".into()));
        let company = store.companies().unwrap()[0].id;

        let heads = store.pay_heads(company).unwrap();
        assert_eq!(heads.len(), 4, "the welfare share is owed to nobody known");
        let share = heads.iter().find(|h| h.details.name == "Employer PF");
        assert_eq!(share.unwrap().liability_ledger.as_deref(), Some("PF"));

        let people = store.employees(company).unwrap();
        let find = |name: &str| people.iter().find(|e| e.details.name == name).unwrap();
        let (meera, ravi) = (find("Meera"), find("Ravi"));
        assert_eq!(meera.details.code, "M7");
        assert_eq!(meera.details.department, "Office Staff");
        assert_eq!(meera.payable_ledger, "Salary Payable");
        assert_eq!(
            store.employee_details(meera.id).unwrap().uan,
            "100200300400"
        );
        let amounts = |employee: i64| {
            let (from, lines) = store
                .salary(company, employee, "2026-12-01")
                .unwrap()
                .unwrap();
            let mut pays: Vec<_> = lines.into_iter().map(|line| line.pay).collect();
            pays.sort_by_key(|pay| format!("{pay:?}"));
            (from, pays)
        };
        use crate::salaries::Pay;
        assert_eq!(
            amounts(meera.id),
            (
                "2026-04-01".to_owned(),
                vec![Pay::Fixed(180_000), Pay::Fixed(3_000_000)]
            ),
            "PF has no amount of its own and follows the last payroll"
        );
        assert_eq!(amounts(ravi.id).1, [Pay::Fixed(2_000_000)]);
        let earlier: (i64, i64) = store
            .conn
            .read_row(
                "SELECT salary, tax FROM earlier_salaries WHERE employee_id = ?1 AND year = 2026",
                [meera.id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(earlier, (3_000_000, 120_000));

        // The pay heads reach the books although only the employees list them.
        let basic = store
            .ledgers(company)
            .unwrap()
            .into_iter()
            .find(|l| l.name == "Basic")
            .unwrap();
        let version = store.budget_versions(company).unwrap()[0].id;
        let report = store.budget_report(company, version).unwrap();
        assert_eq!(
            report.planned.expenses, 50_000_000,
            "rent is part of its group"
        );
        let row = report
            .rows
            .iter()
            .find(|r| r.ledger_id == basic.id && !r.group);
        assert_eq!(row.unwrap().actual, 5_000_000);
        assert_eq!(report.rows[0].ledger, "Indirect Expenses");
        assert_eq!(report.rows[0].actual, 5_000_000);
        assert_eq!(store.scenarios(company).unwrap()[0].types, ["Memorandum"]);

        let refused: Vec<_> = store
            .migration_exceptions(id)
            .unwrap()
            .into_iter()
            .map(|e| e.name)
            .collect();
        assert_eq!(refused.len(), 4, "{refused:?}");
        let days: Vec<(i64, String, i64, i64)> = store
            .conn
            .prepare("SELECT employee_id, month, paid_days, of_days FROM attendance")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            days,
            [(meera.id, "2026-05".into(), 2850, 3100)],
            "two and a half days of leave without pay"
        );
        let again = run(&mut store, &data, Target::Existing(company));
        assert!(store
            .migration_counts(again)
            .unwrap()
            .iter()
            .all(|c| c.added == 0));
        assert_eq!(store.employees(company).unwrap().len(), 2);
    }

    #[test]
    fn a_second_run_adds_nothing_and_a_cancelled_run_changes_nothing() {
        let data = fixture();
        let mut store = Store::memory().unwrap();
        let options = MigrationOptions {
            target: Target::New("Stopped".into()),
            books_from: None,
            source: "test".into(),
        };
        assert!(store
            .migrate_from_tally(&data, &options, &mut |p| p.stage != "Checking balances")
            .is_err());
        assert!(store.companies().unwrap().is_empty());
        run(&mut store, &data, Target::New("Migrated".into()));
        let company = store.companies().unwrap()[0].id;
        let vouchers = store.vouchers(company).unwrap().len();
        let again = run(&mut store, &data, Target::Existing(company));
        let problems = store.migration_exceptions(again).unwrap();
        assert!(
            problems.iter().all(|e| !e.name.starts_with("Opening of")),
            "{problems:?}"
        );
        assert_eq!(store.vouchers(company).unwrap().len(), vouchers);
        assert!(store
            .migration_counts(again)
            .unwrap()
            .iter()
            .all(|c| c.added == 0 && c.failed == 0));
        assert!(store
            .migration_checks(again)
            .unwrap()
            .iter()
            .all(|c| c.tally == c.books));
    }

    fn masters() -> String {
        let ledger = |name: &str, parent: &str, extra: &str| {
            format!("<LEDGER NAME=\"{name}\"><PARENT>{parent}</PARENT>{extra}</LEDGER>")
        };
        format!(
            "<TALLYMESSAGE>{}{}{}{}{}{}{}<UNIT NAME=\"Nos\"><DECIMALPLACES>0</DECIMALPLACES></UNIT>
             <STOCKITEM NAME=\"Lamp\"><BASEUNITS>Nos</BASEUNITS><OPENINGBALANCE> 100 Nos</OPENINGBALANCE><OPENINGVALUE>-5000.00</OPENINGVALUE></STOCKITEM>
             <VOUCHERTYPE NAME=\"POS\"><PARENT>Sales</PARENT></VOUCHERTYPE></TALLYMESSAGE>",
            ledger("Cash", "Cash-in-Hand", "<OPENINGBALANCE>-1000.00</OPENINGBALANCE>"),
            ledger("Asha", "Sundry Debtors", "<ISBILLWISEON>Yes</ISBILLWISEON>"),
            ledger("Bina", "Sundry Debtors", ""),
            ledger("Counter Sales", "Sales Accounts", ""),
            ledger("Output CGST", "Duties &amp; Taxes", "<TAXTYPE>GST</TAXTYPE><GSTDUTYHEAD>CGST</GSTDUTYHEAD>"),
            ledger("Output SGST", "Duties &amp; Taxes", "<TAXTYPE>GST</TAXTYPE><GSTDUTYHEAD>SGST/UTGST</GSTDUTYHEAD>"),
            ledger("Discount", "Indirect Expenses", ""),
        )
    }

    fn sale(n: usize, party: &str, bill: bool, quantity: usize, rate: &str, value: i64) -> String {
        let tax = value * 9 / 100;
        let total = value + 2 * tax;
        let money = |v: i64| canonical::tally_amount(v);
        let bill = if bill {
            format!("<BILLALLOCATIONS.LIST><NAME>B{n}</NAME><BILLTYPE>New Ref</BILLTYPE><AMOUNT>{}</AMOUNT></BILLALLOCATIONS.LIST>", money(total))
        } else {
            String::new()
        };
        format!(
            "<TALLYMESSAGE><VOUCHER REMOTEID=\"g-{n}\"><DATE>202604{:02}</DATE><VOUCHERTYPENAME>POS</VOUCHERTYPENAME><VOUCHERNUMBER>{n}</VOUCHERNUMBER><PARTYLEDGERNAME>{party}</PARTYLEDGERNAME>
             <LEDGERENTRIES.LIST><LEDGERNAME>{party}</LEDGERNAME><ISPARTYLEDGER>Yes</ISPARTYLEDGER><AMOUNT>{}</AMOUNT>{bill}</LEDGERENTRIES.LIST>
             <LEDGERENTRIES.LIST><LEDGERNAME>Output CGST</LEDGERNAME><AMOUNT>{tax}</AMOUNT></LEDGERENTRIES.LIST>
             <LEDGERENTRIES.LIST><LEDGERNAME>Output SGST</LEDGERNAME><AMOUNT>{tax}</AMOUNT></LEDGERENTRIES.LIST>
             <ALLINVENTORYENTRIES.LIST><STOCKITEMNAME>Lamp</STOCKITEMNAME><ISDEEMEDPOSITIVE>No</ISDEEMEDPOSITIVE><RATE>{rate}/Nos</RATE><AMOUNT>{value}</AMOUNT><ACTUALQTY> {quantity} Nos</ACTUALQTY><BILLEDQTY> {quantity} Nos</BILLEDQTY>
             <ACCOUNTINGALLOCATIONS.LIST><LEDGERNAME>Counter Sales</LEDGERNAME><AMOUNT>{value}</AMOUNT></ACCOUNTINGALLOCATIONS.LIST></ALLINVENTORYENTRIES.LIST></VOUCHER></TALLYMESSAGE>",
            n % 28 + 1,
            money(total),
            tax = money(-tax),
            value = money(-value),
        )
    }

    #[test]
    fn cash_sales_odd_rates_and_repeated_numbers_all_arrive() {
        let mut xml = format!("<ENVELOPE>{}", masters());
        xml += &sale(1, "Cash", false, 2, "50.00", 10_000);
        xml += &sale(2, "Asha", true, 3, "33.3333", 10_000);
        xml += &sale(3, "Bina", false, 1, "100.00", 10_000);
        // The same number and party again next year, and one that is cancelled.
        xml += &sale(2, "Asha", true, 1, "100.00", 10_000)
            .replace("g-2", "g-4")
            .replace("20260403", "20270403")
            .replace("B2", "B4");
        xml += &sale(5, "Asha", true, 1, "100.00", 10_000)
            .replace("<DATE>", "<ISCANCELLED>Yes</ISCANCELLED><DATE>");
        // An unknown ledger must be reported, not guessed.
        xml += &sale(6, "Nobody", false, 1, "100.00", 10_000);
        xml += "</ENVELOPE>";
        let mut data = TallyData::default();
        data.read(xml.as_bytes()).unwrap();
        let mut store = Store::memory().unwrap();
        let id = run(&mut store, &data, Target::New("Shop".into()));
        let company = store.companies().unwrap()[0].id;
        let counts = store.migration_counts(id).unwrap();
        let sales = counts.iter().find(|c| c.kind == "Sales").unwrap();
        assert_eq!(
            (sales.found, sales.added, sales.retained, sales.failed),
            (6, 4, 1, 1)
        );
        let problems = store.migration_exceptions(id).unwrap();
        assert!(problems[0].reason.contains("Nobody"), "{problems:?}");
        assert!(problems[0].xml.contains("Nobody"));
        let invoices = store.invoices(company).unwrap();
        assert_eq!(invoices.len(), 2, "both credit sales keep their invoices");
        let count = |sql: &str| -> i64 { store.conn.read_row(sql, [], |r| r.get(0)).unwrap() };
        assert_eq!(
            count("SELECT SUM(quantity) FROM warehouse_stock_movements WHERE location_only = 0"),
            93_000
        );
        assert_eq!(count("SELECT SUM(taxable) FROM gst_lines"), 40_000);
        assert_eq!(
            count(
                "SELECT COUNT(*) FROM gst_lines WHERE rate = 18000 AND cgst = 900 AND sgst = 900"
            ),
            4
        );
    }

    #[test]
    fn every_gstin_arrives_with_its_vouchers() {
        let under = |n: usize, gstin: &str, name: &str| {
            sale(n, "Asha", true, 1, "100.00", 10_000).replace(
                "<PARTYLEDGERNAME>",
                &format!("<CMPGSTIN>{gstin}</CMPGSTIN><GSTREGISTRATION>{name}</GSTREGISTRATION><PARTYLEDGERNAME>"),
            )
        };
        let (home, west, south) = ("29AAGCB7383J1Z4", "27AAGCB7383J1Z8", "33AAGCB7383J1ZF");
        let xml = format!(
            "<ENVELOPE>{}<TALLYMESSAGE><TAXUNIT NAME=\"Default Tax Unit\"></TAXUNIT><TAXUNIT NAME=\"Mumbai\"><GSTREGNUMBER>{west}</GSTREGNUMBER><PINCODE>400002</PINCODE><ADDRESS.LIST><ADDRESS>5 Marine Drive</ADDRESS></ADDRESS.LIST><GSTREGISTRATIONDETAILS.LIST><STATE>Maharashtra</STATE><REGISTRATIONTYPE>Regular</REGISTRATIONTYPE></GSTREGISTRATIONDETAILS.LIST></TAXUNIT></TALLYMESSAGE>{}{}{}{}</ENVELOPE>",
            masters(),
            under(1, home, "Karnataka Registration"),
            under(2, home, "Karnataka Registration"),
            under(3, west, "Mumbai"),
            under(5, south, "Chennai").replace("<DATE>", "<ISCANCELLED>Yes</ISCANCELLED><DATE>"),
        );
        let mut data = TallyData::default();
        data.read(xml.as_bytes()).unwrap();
        let mut store = Store::memory().unwrap();
        run(&mut store, &data, Target::New("Shop".into()));
        let company = store.companies().unwrap()[0].id;
        assert_eq!(store.company_profile(company).unwrap().tax_id, home);
        // A second import leaves them as they are.
        run(&mut store, &data, Target::Existing(company));
        let all = store.gst_registrations(company).unwrap();
        let found: Vec<_> = all
            .iter()
            .map(|r| (r.name.as_str(), r.gstin.as_str(), r.address.as_str()))
            .collect();
        assert_eq!(
            found,
            [("Chennai", south, ""), ("Mumbai", west, "5 Marine Drive")]
        );
        let marked: String = store
            .conn
            .read_row(
                "SELECT group_concat(v.reference || ' ' || r.name)
                 FROM voucher_registrations m JOIN vouchers v ON v.id = m.voucher_id
                 JOIN gst_registrations r ON r.id = m.registration_id",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(marked, "3 Mumbai");
    }

    #[test]
    fn numbers_and_bills_start_again_every_year() {
        let receipt = |n: usize, date: &str, amount: i64| {
            format!(
                "<TALLYMESSAGE><VOUCHER REMOTEID=\"r-{n}\"><DATE>{date}</DATE><VOUCHERTYPENAME>Receipt</VOUCHERTYPENAME><VOUCHERNUMBER>R{n}</VOUCHERNUMBER><PARTYLEDGERNAME>Asha</PARTYLEDGERNAME>
                 <ALLLEDGERENTRIES.LIST><LEDGERNAME>Asha</LEDGERNAME><ISPARTYLEDGER>Yes</ISPARTYLEDGER><AMOUNT>{credit}</AMOUNT><BILLALLOCATIONS.LIST><NAME>B2</NAME><BILLTYPE>Agst Ref</BILLTYPE><AMOUNT>{credit}</AMOUNT></BILLALLOCATIONS.LIST></ALLLEDGERENTRIES.LIST>
                 <ALLLEDGERENTRIES.LIST><LEDGERNAME>Cash</LEDGERNAME><AMOUNT>{debit}</AMOUNT></ALLLEDGERENTRIES.LIST></VOUCHER></TALLYMESSAGE>",
                credit = canonical::tally_amount(-amount),
                debit = canonical::tally_amount(amount)
            )
        };
        let again = |year: &str, guid: &str| {
            sale(2, "Asha", true, 1, "100.00", 10_000)
                .replace("g-2", guid)
                .replace("20260403", year)
        };
        let read = |parts: &[String]| {
            let mut data = TallyData::default();
            let xml = format!("<ENVELOPE>{}{}</ENVELOPE>", masters(), parts.concat());
            data.read(xml.as_bytes()).unwrap();
            data
        };
        let mut store = Store::memory().unwrap();
        let first = read(&[
            again("20260403", "g-2"),
            receipt(1, "20260501", 11_800),
            again("20270403", "g-4"),
            receipt(2, "20270501", 5_000),
        ]);
        run(&mut store, &first, Target::New("Shop".into()));
        let company = store.companies().unwrap()[0].id;
        let state = |store: &Store| {
            let mut rows: Vec<_> = store
                .invoices(company)
                .unwrap()
                .into_iter()
                .map(|i| (i.date, i.reference, i.bill_reference, i.outstanding))
                .collect();
            rows.sort();
            rows
        };
        let row = |date: &str, left: i128| (date.to_owned(), "2".to_owned(), "B2".to_owned(), left);
        assert_eq!(
            state(&store),
            [row("2026-04-03", 0), row("2027-04-03", 6_800)]
        );
        // A later copy finds the bill that is still open.
        let later = read(&[receipt(3, "20280401", 6_800), again("20280403", "g-5")]);
        run(&mut store, &later, Target::Existing(company));
        assert_eq!(
            state(&store),
            [
                row("2026-04-03", 0),
                row("2027-04-03", 0),
                row("2028-04-03", 11_800)
            ]
        );
        let marks: i64 = store
            .conn
            .read_row(
                "SELECT COUNT(*) FROM vouchers WHERE instr(reference || narration, '\u{27e6}')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(marks, 0);
    }

    #[test]
    #[ignore = "takes about a minute; run it after changing the importer"]
    fn twenty_thousand_vouchers() {
        let size = std::env::var("BALANCE_VOUCHERS").map_or(20_000, |n| n.parse().unwrap());
        let customers: Vec<String> = (0..200).map(|n| format!("Customer {n}")).collect();
        let mut xml = format!("<ENVELOPE>{}", masters());
        for name in &customers {
            xml += &format!("<TALLYMESSAGE><LEDGER NAME=\"{name}\"><PARENT>Sundry Debtors</PARENT><ISBILLWISEON>Yes</ISBILLWISEON></LEDGER></TALLYMESSAGE>");
        }
        for n in 1..=size {
            xml += &sale(
                n,
                if n % 3 == 0 {
                    "Cash"
                } else {
                    &customers[n % 200]
                },
                n % 3 != 0,
                1,
                "100.00",
                10_000,
            );
        }
        xml += "</ENVELOPE>";
        let mut data = TallyData::default();
        data.read(xml.as_bytes()).unwrap();
        let mut store = Store::memory().unwrap();
        let start = std::time::Instant::now();
        let options = MigrationOptions {
            target: Target::New("Large".into()),
            books_from: None,
            source: "test".into(),
        };
        let mut stage = "";
        let id = store
            .migrate_from_tally(&data, &options, &mut |p| {
                if p.stage != stage || p.done % 2000 == 0 {
                    println!("{:?} {} {}/{}", start.elapsed(), p.stage, p.done, p.total);
                    stage = p.stage;
                }
                true
            })
            .unwrap();
        println!("{:?}", start.elapsed());
        let sales = store.migration_counts(id).unwrap().pop().unwrap();
        assert_eq!(sales.added, size);
    }
}
