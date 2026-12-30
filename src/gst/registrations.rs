//! More than one GSTIN in a company. A voucher belongs to the company's own
//! registration unless it is marked with another one. Notes and reversals
//! follow the voucher they change.
use super::{state_code, state_name, valid_gstin, TaxTotals};
use crate::sharing::Cached as _;
use crate::{
    company::CompanyProfile,
    required,
    tables::{ColumnKind as Column, ReportTable, RowStyle},
    voucher_types::VoucherType,
    Error, Result, Store, VoucherKind,
};
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::HashMap;

pub(crate) const TABLES: &[&str] = &["gst_registrations", "voucher_registrations"];

/// The company's own registration, kept with its details.
pub const MAIN: i64 = 0;

pub(crate) fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS gst_registrations(
            id INTEGER PRIMARY KEY,
            company_id INTEGER NOT NULL REFERENCES companies(id),
            name TEXT NOT NULL COLLATE NOCASE,
            gstin TEXT NOT NULL,
            region TEXT NOT NULL,
            address TEXT NOT NULL,
            postal_code TEXT NOT NULL,
            registration_type TEXT NOT NULL,
            igst INTEGER NOT NULL DEFAULT 0 CHECK(igst >= 0),
            cgst INTEGER NOT NULL DEFAULT 0 CHECK(cgst >= 0),
            sgst INTEGER NOT NULL DEFAULT 0 CHECK(sgst >= 0),
            cess INTEGER NOT NULL DEFAULT 0 CHECK(cess >= 0),
            UNIQUE(company_id, name),
            UNIQUE(company_id, gstin)
        );
        CREATE TABLE IF NOT EXISTS voucher_registrations(
            voucher_id INTEGER PRIMARY KEY REFERENCES vouchers(id),
            company_id INTEGER NOT NULL REFERENCES companies(id),
            registration_id INTEGER NOT NULL REFERENCES gst_registrations(id)
        );
        CREATE INDEX IF NOT EXISTS voucher_registrations_company
            ON voucher_registrations(company_id, registration_id);",
    )?;
    for (name, event, new, old) in [
        (
            "registration_of_reversal",
            "INSERT ON voucher_reversals",
            "NEW.reversal_voucher_id",
            "NEW.original_voucher_id",
        ),
        (
            "registration_of_invoice_reversal",
            "INSERT ON invoice_reversals",
            "NEW.reversal_voucher_id",
            "(SELECT voucher_id FROM invoices WHERE id = NEW.invoice_id)",
        ),
        (
            "registration_of_note",
            "INSERT ON invoice_credit_notes",
            "NEW.voucher_id",
            "(SELECT voucher_id FROM invoices WHERE id = NEW.invoice_id)",
        ),
        (
            "registration_of_note_reversal",
            "UPDATE OF reversal_voucher_id ON invoice_credit_notes",
            "NEW.reversal_voucher_id",
            "NEW.voucher_id",
        ),
    ] {
        conn.execute_batch(&format!(
            "DROP TRIGGER IF EXISTS {name};
             CREATE TRIGGER {name} AFTER {event} WHEN {new} IS NOT NULL BEGIN
                DELETE FROM voucher_registrations WHERE voucher_id = {new};
                INSERT INTO voucher_registrations(voucher_id, company_id, registration_id)
                SELECT {new}, company_id, registration_id FROM voucher_registrations
                WHERE voucher_id = {old};
             END;"
        ))?;
    }
    for table in ["gst_filings", "cancelled_vouchers"] {
        let there: bool = conn.read_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?1) WHERE name = 'registration_id')",
            [table],
            |r| r.get(0),
        )?;
        if !there {
            conn.execute_batch(&format!(
                "ALTER TABLE {table} ADD COLUMN registration_id INTEGER NOT NULL DEFAULT 0;"
            ))?;
        }
    }
    Ok(())
}

/// Text before the numbers of its invoices, for a series of its own.
pub(crate) fn migrate_series(conn: &Connection) -> Result<()> {
    let there: bool = conn.read_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('gst_registrations') WHERE name = 'invoice_prefix')",
        [],
        |r| r.get(0),
    )?;
    if !there {
        conn.execute_batch(
            "ALTER TABLE gst_registrations ADD COLUMN invoice_prefix TEXT NOT NULL DEFAULT '';",
        )?;
    }
    Ok(())
}

/// The same for its credit and debit notes.
pub(crate) fn migrate_note_series(conn: &Connection) -> Result<()> {
    for column in ["credit_note_prefix", "debit_note_prefix"] {
        let there: bool = conn.read_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('gst_registrations') WHERE name = ?1)",
            [column],
            |r| r.get(0),
        )?;
        if !there {
            conn.execute_batch(&format!(
                "ALTER TABLE gst_registrations ADD COLUMN {column} TEXT NOT NULL DEFAULT '';"
            ))?;
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Registration {
    pub id: i64,
    pub name: String,
    pub gstin: String,
    /// Follows from the GSTIN when it is blank.
    pub state: String,
    pub address: String,
    pub postal_code: String,
    pub kind: String,
    /// Credit it had when the books were opened.
    pub opening: TaxTotals,
    /// Text before its sales invoice numbers. Blank shares the company's series.
    pub invoice_prefix: String,
    /// The same for its credit and debit notes.
    pub credit_note_prefix: String,
    pub debit_note_prefix: String,
}

impl Registration {
    /// Text before the numbers of a kind of voucher, or nothing.
    pub(crate) fn prefix(&self, kind: VoucherKind) -> &str {
        match kind {
            VoucherKind::Sales => self.invoice_prefix.trim(),
            VoucherKind::CreditNote => self.credit_note_prefix.trim(),
            VoucherKind::DebitNote => self.debit_note_prefix.trim(),
            _ => "",
        }
    }
}

pub(crate) fn mark_voucher(
    conn: &Connection,
    company: i64,
    voucher: i64,
    registration: i64,
) -> Result<()> {
    conn.change(
        "DELETE FROM voucher_registrations WHERE voucher_id = ?1",
        [voucher],
    )?;
    if registration != MAIN {
        conn.change(
            "INSERT INTO voucher_registrations(voucher_id, company_id, registration_id) VALUES (?1, ?2, ?3)",
            params![voucher, company, registration],
        )?;
    }
    Ok(())
}

pub(crate) fn registration_of(conn: &Connection, voucher: i64) -> Result<i64> {
    Ok(conn
        .prepare_cached("SELECT registration_id FROM voucher_registrations WHERE voucher_id = ?1")?
        .query_row([voucher], |r| r.get(0))
        .optional()?
        .unwrap_or(MAIN))
}

pub(crate) fn save_registration(conn: &Connection, company: i64, r: &Registration) -> Result<i64> {
    let state = state_code(&r.state).or_else(|| state_code(&r.gstin));
    Ok(conn.read_row(
        "INSERT INTO gst_registrations(company_id, name, gstin, region, address, postal_code, registration_type, igst, cgst, sgst, cess, invoice_prefix, credit_note_prefix, debit_note_prefix)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
         ON CONFLICT(company_id, name) DO UPDATE SET gstin = excluded.gstin, region = excluded.region,
            address = excluded.address, postal_code = excluded.postal_code, registration_type = excluded.registration_type,
            igst = excluded.igst, cgst = excluded.cgst, sgst = excluded.sgst, cess = excluded.cess,
            invoice_prefix = excluded.invoice_prefix,
            credit_note_prefix = excluded.credit_note_prefix, debit_note_prefix = excluded.debit_note_prefix
         RETURNING id",
        params![
            company,
            r.name.trim(),
            r.gstin.trim().to_uppercase(),
            state.map(state_name).unwrap_or(r.state.trim()),
            r.address.trim(),
            r.postal_code.trim(),
            r.kind,
            r.opening.igst,
            r.opening.cgst,
            r.opening.sgst,
            r.opening.cess,
            r.invoice_prefix.trim(),
            r.credit_note_prefix.trim(),
            r.debit_note_prefix.trim()
        ],
        |row| row.get(0),
    )?)
}

impl Store {
    /// Registrations besides the company's own.
    pub fn gst_registrations(&self, company: i64) -> Result<Vec<Registration>> {
        let mut statement = self.conn.prepare_cached(
            "SELECT id, name, gstin, region, address, postal_code, registration_type, igst, cgst, sgst, cess, invoice_prefix, credit_note_prefix, debit_note_prefix
             FROM gst_registrations WHERE company_id = ?1 ORDER BY name",
        )?;
        let rows = statement.query_map([company], |r| {
            Ok(Registration {
                id: r.get(0)?,
                name: r.get(1)?,
                gstin: r.get(2)?,
                state: r.get(3)?,
                address: r.get(4)?,
                postal_code: r.get(5)?,
                kind: r.get(6)?,
                opening: TaxTotals {
                    igst: r.get(7)?,
                    cgst: r.get(8)?,
                    sgst: r.get(9)?,
                    cess: r.get(10)?,
                },
                invoice_prefix: r.get(11)?,
                credit_note_prefix: r.get(12)?,
                debit_note_prefix: r.get(13)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Add a registration, or change the one with this name.
    pub fn set_gst_registration(&mut self, company: i64, r: &Registration) -> Result<i64> {
        let name = required(&r.name, "Name")?;
        if name.eq_ignore_ascii_case("main") {
            return Err(Error::Validation(
                "Main is the company's own registration. Change it with company update".into(),
            ));
        }
        let gstin = r.gstin.trim().to_uppercase();
        if !valid_gstin(&gstin) {
            return Err(Error::Validation(format!("GSTIN {gstin} is not valid")));
        }
        if self
            .company_profile(company)?
            .tax_id
            .trim()
            .eq_ignore_ascii_case(&gstin)
        {
            return Err(Error::Validation(
                "This is the company's own GSTIN already".into(),
            ));
        }
        if !r.state.trim().is_empty() && state_code(&r.state) != state_code(&gstin) {
            return Err(Error::Validation(format!(
                "A GSTIN that starts with {} is of {}",
                &gstin[..2],
                state_code(&gstin).map(state_name).unwrap_or_default()
            )));
        }
        let kinds = [
            VoucherKind::Sales,
            VoucherKind::CreditNote,
            VoucherKind::DebitNote,
        ];
        for (index, kind) in kinds.into_iter().enumerate() {
            self.check_prefix(company, r, kind)?;
            self.check_prefix_unused(company, r, kind)?;
            let prefix = r.prefix(kind);
            if !prefix.is_empty()
                && kinds[..index]
                    .iter()
                    .any(|other| r.prefix(*other).eq_ignore_ascii_case(prefix))
            {
                return Err(Error::Validation(
                    "Invoices, credit notes and debit notes each need a prefix of their own".into(),
                ));
            }
        }
        save_registration(&self.conn, company, r)
    }

    /// A prefix stays once numbers have it. Without it the main series would
    /// take those numbers for its own and go on from them.
    fn check_prefix_unused(&self, company: i64, r: &Registration, kind: VoucherKind) -> Result<()> {
        let Some(before) = self
            .gst_registrations(company)?
            .into_iter()
            .find(|old| old.name.eq_ignore_ascii_case(r.name.trim()))
        else {
            return Ok(());
        };
        let old = before.prefix(kind);
        if old.is_empty() || old.eq_ignore_ascii_case(r.prefix(kind)) {
            return Ok(());
        }
        // Any year will do.
        let like = old
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_")
            .replace("{FY}", "____-__")
            .replace("{fy}", "__-__")
            + "%";
        let used: bool = self.conn.read_row(
            "SELECT EXISTS(SELECT 1 FROM voucher_registrations m JOIN vouchers v ON v.id = m.voucher_id
                    WHERE m.registration_id = ?1 AND v.kind = ?2 AND v.reference LIKE ?3 ESCAPE '\\')
                 OR EXISTS(SELECT 1 FROM cancelled_vouchers
                    WHERE registration_id = ?1 AND type_key = lower(?4) AND reference LIKE ?3 ESCAPE '\\')",
            params![before.id, kind.as_str(), like, crate::voucher_types::base_name(kind)],
            |row| row.get(0),
        )?;
        if used {
            let what = if kind == VoucherKind::Sales {
                "Invoices"
            } else {
                "Notes"
            };
            return Err(Error::Validation(format!(
                "{what} use this prefix already, so it stays"
            )));
        }
        Ok(())
    }

    fn check_prefix(&self, company: i64, r: &Registration, kind: VoucherKind) -> Result<()> {
        let prefix = r.prefix(kind);
        if prefix.is_empty() {
            return Ok(());
        }
        let refuse = |text: &str| Err(Error::Validation(text.into()));
        let filled = prefix.replace("{FY}", "2026-27").replace("{fy}", "26-27");
        if filled.contains(['{', '}']) {
            return refuse("Only {FY} and {fy} can stand for the year in the invoice prefix");
        }
        if filled.ends_with(|c: char| c.is_ascii_digit()) {
            return refuse("End the invoice prefix with a sign such as / or -");
        }
        if filled.chars().count() > 12 {
            return refuse(
                "The invoice prefix is too long. GST allows at most 16 characters in an invoice number",
            );
        }
        let main = self.customised_type(company, kind)?;
        let taken = main.is_some_and(|t| t.prefix.trim().eq_ignore_ascii_case(prefix))
            || self.gst_registrations(company)?.iter().any(|other| {
                !other.name.eq_ignore_ascii_case(r.name.trim())
                    && other.prefix(kind).eq_ignore_ascii_case(prefix)
            });
        if taken {
            return refuse("Another series has this invoice prefix already");
        }
        Ok(())
    }

    /// The series of the chosen registration for a kind of voucher, if it has one.
    pub(crate) fn branch_series(
        &self,
        company: i64,
        kind: VoucherKind,
    ) -> Result<Option<VoucherType>> {
        let id = self.current_registration();
        if id == MAIN {
            return Ok(None);
        }
        Ok(self
            .gst_registrations(company)?
            .into_iter()
            .find(|r| r.id == id && !r.prefix(kind).is_empty())
            .map(|r| {
                let mut series = VoucherType::new(crate::voucher_types::base_name(kind), kind);
                series.prefix = r.prefix(kind).to_owned();
                series
            }))
    }

    pub fn remove_gst_registration(&mut self, company: i64, id: i64) -> Result<()> {
        let used: bool = self.conn.read_row(
            "SELECT EXISTS(SELECT 1 FROM voucher_registrations WHERE registration_id = ?1)
                 OR EXISTS(SELECT 1 FROM gst_filings WHERE registration_id = ?1)
                 OR EXISTS(SELECT 1 FROM cancelled_vouchers WHERE registration_id = ?1)",
            [id],
            |r| r.get(0),
        )?;
        if used {
            return Err(Error::Validation(
                "Vouchers or filed returns use this registration, so it stays".into(),
            ));
        }
        self.conn.change(
            "DELETE FROM gst_registrations WHERE id = ?1 AND company_id = ?2",
            params![id, company],
        )?;
        Ok(())
    }

    /// Find a registration by name, state or GSTIN. "main" is the company's own.
    pub fn find_gst_registration(&self, company: i64, text: &str) -> Result<i64> {
        let text = text.trim();
        let own = self.company_profile(company)?;
        if text.eq_ignore_ascii_case("main") || text.eq_ignore_ascii_case(own.tax_id.trim()) {
            return Ok(MAIN);
        }
        let all = self.gst_registrations(company)?;
        if let Some(r) = all
            .iter()
            .find(|r| r.name.eq_ignore_ascii_case(text) || r.gstin.eq_ignore_ascii_case(text))
        {
            return Ok(r.id);
        }
        let state = state_code(text);
        let mut there: Vec<i64> = all
            .iter()
            .filter(|r| state.is_some() && state_code(&r.state) == state)
            .map(|r| r.id)
            .collect();
        if state.is_some() && self.state_of(&own) == state {
            there.push(MAIN);
        }
        match there[..] {
            [one] => Ok(one),
            _ => Err(Error::Validation(format!(
                "There is no GST registration named {text}. See gst registrations"
            ))),
        }
    }

    /// Work under one registration: new vouchers belong to it and returns are
    /// made for it. Without one it is the company's own.
    pub fn use_gst_registration(&self, choice: Option<(i64, i64)>) -> Result<()> {
        self.conn
            .execute_batch("DROP TRIGGER IF EXISTS temp.mark_new_vouchers;")?;
        self.registration.set(choice.map(|(_, id)| id));
        if let Some((company, id)) = choice.filter(|(_, id)| *id != MAIN) {
            self.conn.execute_batch(&format!(
                "CREATE TEMP TRIGGER mark_new_vouchers AFTER INSERT ON main.vouchers
                 WHEN NEW.company_id = {company} BEGIN
                    INSERT INTO voucher_registrations(voucher_id, company_id, registration_id)
                    VALUES (NEW.id, {company}, {id});
                 END;"
            ))?;
        }
        Ok(())
    }

    /// Work in a copy under the same registration.
    pub(crate) fn follow_registration(&self, other: &Self) -> Result<()> {
        let Some(id) = other.registration.get() else {
            return Ok(());
        };
        let company = self
            .conn
            .read_row(
                "SELECT company_id FROM gst_registrations WHERE id = ?1",
                [id],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or_default();
        self.use_gst_registration(Some((company, id)))
    }

    /// The registration chosen with `use_gst_registration`.
    pub fn chosen_gst_registration(&self) -> Option<i64> {
        self.registration.get()
    }

    /// Read something under another registration.
    pub(crate) fn under_registration<T>(
        &self,
        id: i64,
        work: impl FnOnce(&Self) -> Result<T>,
    ) -> Result<T> {
        let before = self.registration.replace(Some(id));
        let result = work(self);
        self.registration.set(before);
        result
    }

    pub(super) fn current_registration(&self) -> i64 {
        self.registration.get().unwrap_or(MAIN)
    }

    pub fn voucher_registration(&self, voucher: i64) -> Result<i64> {
        registration_of(&self.conn, voucher)
    }

    pub(super) fn voucher_registrations(&self, company: i64) -> Result<HashMap<i64, i64>> {
        let mut statement = self.conn.prepare_cached(
            "SELECT voucher_id, registration_id FROM voucher_registrations WHERE company_id = ?1",
        )?;
        let rows = statement.query_map([company], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Company details with the address and GSTIN of a registration.
    pub fn registered_profile(&self, company: i64, id: i64) -> Result<CompanyProfile> {
        let mut profile = self.company_profile(company)?;
        if id == MAIN {
            return Ok(profile);
        }
        let r = self
            .gst_registrations(company)?
            .into_iter()
            .find(|r| r.id == id)
            .ok_or_else(|| Error::Validation("GST registration not found".into()))?;
        if !r.address.is_empty() {
            profile.address = r.address;
            profile.postal_code = r.postal_code;
        }
        profile.region = r.state;
        profile.tax_id = r.gstin;
        profile.registration_type = r.kind;
        Ok(profile)
    }

    /// Company details as a voucher shows them.
    pub fn voucher_profile(&self, company: i64, voucher: i64) -> Result<CompanyProfile> {
        self.registered_profile(company, self.voucher_registration(voucher)?)
    }

    pub(crate) fn gst_profile(&self, company: i64) -> Result<CompanyProfile> {
        self.registered_profile(company, self.current_registration())
    }

    pub(super) fn state_of(&self, profile: &CompanyProfile) -> Option<&'static str> {
        state_code(&profile.region).or_else(|| state_code(&profile.tax_id))
    }

    /// The company's name, with the GSTIN when it has several.
    pub(crate) fn gst_name(&self, company: i64) -> Result<String> {
        let name = self.company_name(company)?;
        Ok(if self.gst_registrations(company)?.is_empty() {
            name
        } else {
            format!(
                "{name}, GSTIN {}",
                self.gst_profile(company)?.tax_id.trim().to_uppercase()
            )
        })
    }

    pub fn gst_registrations_table(&self, company: i64) -> Result<ReportTable> {
        let mut table = ReportTable::new(
            "GST registrations",
            &self.company_name(company)?,
            "",
            &[
                ("Name", Column::Text),
                ("GSTIN", Column::Text),
                ("State", Column::Text),
                ("Type", Column::Text),
                ("Address", Column::Text),
                ("Vouchers", Column::Count),
            ],
        );
        let marked = self.voucher_registrations(company)?;
        let all: i64 = self.conn.read_row(
            "SELECT COUNT(*) FROM vouchers WHERE company_id = ?1",
            [company],
            |r| r.get(0),
        )?;
        let own = self.company_profile(company)?;
        let mut rows = vec![Registration {
            id: MAIN,
            name: "Main".into(),
            gstin: own.tax_id,
            state: own.region,
            address: own.address,
            kind: own.registration_type,
            ..Registration::default()
        }];
        rows.extend(self.gst_registrations(company)?);
        for r in rows {
            let count = if r.id == MAIN {
                all - marked.len() as i64
            } else {
                marked.values().filter(|id| **id == r.id).count() as i64
            };
            table.push_styled(
                vec![
                    r.name.into(),
                    r.gstin.into(),
                    r.state.into(),
                    r.kind.into(),
                    r.address.replace('\n', ", ").into(),
                    count.into(),
                ],
                RowStyle::Normal,
                0,
                Some(r.id),
            );
        }
        Ok(table)
    }
}
