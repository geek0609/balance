//! Income tax deducted from payments (TDS) or collected with sales (TCS).
//! The rates, limits and codes are the company's own settings.
use crate::sharing::Cached as _;
use crate::{
    foreign_tax::{check_nature, ForeignPayment},
    insert_voucher_draft,
    inventory::{
        insert_settlement_on_connection, ledger_category, BillSettlementAllocation,
        BillSettlementTarget, InvoiceSummary,
    },
    parse_date, required,
    tables::{ColumnKind as Column, ReportTable, RowStyle},
    Category, Error, Posting, Result, Store, VoucherDraft, VoucherKind,
};
use rusqlite::{params, Connection, OptionalExtension};

pub(crate) const TABLES: &[&str] = &["tds_sections", "tds_deposits", "tds_entries"];

pub(crate) fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS tds_sections(
            id INTEGER PRIMARY KEY,
            company_id INTEGER NOT NULL REFERENCES companies(id),
            name TEXT NOT NULL COLLATE NOCASE,
            collected INTEGER NOT NULL CHECK(collected IN (0, 1)),
            code_individual TEXT NOT NULL,
            code_other TEXT NOT NULL,
            rate_individual INTEGER NOT NULL CHECK(rate_individual BETWEEN 0 AND 100000),
            rate_other INTEGER NOT NULL CHECK(rate_other BETWEEN 0 AND 100000),
            rate_no_pan INTEGER NOT NULL CHECK(rate_no_pan BETWEEN 0 AND 100000),
            single_limit INTEGER CHECK(single_limit >= 0),
            month_limit INTEGER CHECK(month_limit >= 0),
            year_limit INTEGER CHECK(year_limit >= 0),
            excess_only INTEGER NOT NULL CHECK(excess_only IN (0, 1)),
            ledger_id INTEGER NOT NULL REFERENCES ledgers(id),
            UNIQUE(company_id, name)
        );
        CREATE TABLE IF NOT EXISTS tds_deposits(
            id INTEGER PRIMARY KEY,
            company_id INTEGER NOT NULL REFERENCES companies(id),
            voucher_id INTEGER NOT NULL UNIQUE REFERENCES vouchers(id),
            challan TEXT NOT NULL,
            branch_code TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS tds_entries(
            id INTEGER PRIMARY KEY,
            company_id INTEGER NOT NULL REFERENCES companies(id),
            section_id INTEGER NOT NULL REFERENCES tds_sections(id),
            party_ledger_id INTEGER NOT NULL REFERENCES ledgers(id),
            invoice_id INTEGER REFERENCES invoices(id),
            voucher_id INTEGER UNIQUE REFERENCES vouchers(id),
            deposit_id INTEGER REFERENCES tds_deposits(id),
            date TEXT NOT NULL,
            base INTEGER NOT NULL CHECK(base > 0),
            taxed_base INTEGER NOT NULL CHECK(taxed_base >= 0),
            rate INTEGER NOT NULL,
            tax INTEGER NOT NULL CHECK(tax >= 0),
            code TEXT NOT NULL,
            pan TEXT NOT NULL,
            CHECK((tax > 0) = (voucher_id IS NOT NULL))
        );
        CREATE INDEX IF NOT EXISTS tds_entries_party ON tds_entries(company_id, party_ledger_id, date);",
    )?;
    Ok(())
}

/// What the quarterly returns need beyond the tax itself.
pub(crate) fn migrate_returns(conn: &Connection) -> Result<()> {
    for (table, column, kind) in [
        ("tds_deposits", "interest", "INTEGER NOT NULL DEFAULT 0"),
        ("tds_deposits", "fee", "INTEGER NOT NULL DEFAULT 0"),
        // The month, such as 2026-04, of a deposit of tax on salaries.
        ("tds_deposits", "salary_month", "TEXT"),
        ("tds_entries", "reason", "TEXT NOT NULL DEFAULT ''"),
        ("tds_entries", "certificate", "TEXT NOT NULL DEFAULT ''"),
    ] {
        let known: bool = conn.read_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?1) WHERE name = ?2)",
            [table, column],
            |r| r.get(0),
        )?;
        if !known {
            conn.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} {kind};"))?;
        }
    }
    Ok(())
}

/// A payment of tax to the government.
#[derive(Debug, Clone, Default)]
pub struct Challan<'a> {
    pub bank: i64,
    pub date: &'a str,
    /// Number of the payment voucher.
    pub number: &'a str,
    pub serial: &'a str,
    pub branch_code: &'a str,
    pub interest: i64,
    pub fee: i64,
    /// Expense ledger for the interest and the fee.
    pub cost_ledger: Option<i64>,
}

/// Post the payment of a challan. The postings hold the tax by ledger.
fn insert_challan(
    conn: &Connection,
    company: i64,
    challan: &Challan<'_>,
    mut postings: Vec<Posting>,
    salary_month: Option<&str>,
) -> Result<(i64, i64)> {
    let serial = required(challan.serial, "Challan number")?;
    if challan.interest < 0 || challan.fee < 0 {
        return Err(Error::Validation(
            "Interest and fee cannot be negative".into(),
        ));
    }
    let costs = challan.interest + challan.fee;
    if costs > 0 {
        let ledger_id = challan.cost_ledger.ok_or_else(|| {
            Error::Validation("Choose the expense ledger for the interest and fee".into())
        })?;
        if ledger_category(conn, company, ledger_id)? != Category::Expense {
            return Err(Error::Validation(
                "Interest and fee need an expense ledger".into(),
            ));
        }
        postings.push(Posting {
            ledger_id,
            amount: costs,
        });
    }
    let total: i64 = postings.iter().map(|p| p.amount).sum();
    postings.push(Posting {
        ledger_id: challan.bank,
        amount: -total,
    });
    let voucher = insert_voucher_draft(
        conn,
        company,
        VoucherDraft {
            kind: VoucherKind::Payment,
            reference: challan.number,
            date: challan.date,
            narration: &format!("Tax deposited, challan {serial}"),
            postings: &postings,
            party_lines: &[],
        },
    )?;
    conn.change(
        "INSERT INTO tds_deposits(company_id, voucher_id, challan, branch_code, interest, fee, salary_month)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![company, voucher, serial, challan.branch_code.trim(), challan.interest, challan.fee, salary_month],
    )?;
    Ok((voucher, total))
}

/// Entries whose deduction, and the invoice behind it, still stand.
pub(crate) const LIVE: &str = "NOT EXISTS(SELECT 1 FROM voucher_reversals r WHERE r.original_voucher_id = e.voucher_id)
    AND NOT EXISTS(SELECT 1 FROM settlement_reversals r WHERE r.settlement_voucher_id = e.voucher_id)
    AND NOT EXISTS(SELECT 1 FROM invoice_reversals r WHERE r.invoice_id = e.invoice_id)";
/// The deposit of an entry, unless its payment was reversed.
pub(crate) const DEPOSIT: &str = "LEFT JOIN tds_deposits d ON d.id = e.deposit_id
        AND NOT EXISTS(SELECT 1 FROM voucher_reversals r WHERE r.original_voucher_id = d.voucher_id)";

#[derive(Debug, Clone)]
pub struct Section {
    pub id: i64,
    pub name: String,
    /// Tax collected from customers instead of deducted from suppliers.
    pub collected: bool,
    pub code_individual: String,
    pub code_other: String,
    /// Thousandths of a percent.
    pub rate_individual: i64,
    pub rate_other: i64,
    pub rate_no_pan: i64,
    /// Nothing is due until one bill, a month or a year goes above these.
    pub single_limit: Option<i64>,
    pub month_limit: Option<i64>,
    pub year_limit: Option<i64>,
    /// Only the part above the yearly limit is taxed.
    pub excess_only: bool,
    pub ledger_id: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Working {
    pub taxed_base: i64,
    pub rate: i64,
    pub tax: i64,
    pub code: String,
    pub pan: String,
}

pub struct Deduction<'a> {
    pub section: &'a Section,
    pub party: i64,
    pub base: i64,
    pub date: &'a str,
    pub invoice: Option<&'a InvoiceSummary>,
    /// Replaces the tax worked out.
    pub tax: Option<i64>,
    /// Letter and certificate of the return for tax at another rate.
    pub reason: &'a str,
    pub certificate: &'a str,
    /// For a payment abroad.
    pub abroad: ForeignPayment,
    pub number: &'a str,
    pub narration: &'a str,
}

/// Common sections as published for payments from 1 April 2026. A starting
/// point to be checked by the user.
pub fn common_sections(ledger_id: i64) -> Vec<Section> {
    const RUPEES: i64 = 100;
    let section = |name: &str, codes: (&str, &str), rates: (i64, i64)| Section {
        id: 0,
        name: name.into(),
        collected: false,
        code_individual: codes.0.into(),
        code_other: codes.1.into(),
        rate_individual: rates.0,
        rate_other: rates.1,
        rate_no_pan: 20_000,
        single_limit: None,
        month_limit: None,
        year_limit: None,
        excess_only: false,
        ledger_id,
    };
    let yearly = |name, code, rate, limit: i64| Section {
        year_limit: Some(limit * RUPEES),
        ..section(name, (code, code), (rate, rate))
    };
    let monthly = |name, code, rate, limit: i64| Section {
        month_limit: Some(limit * RUPEES),
        ..section(name, (code, code), (rate, rate))
    };
    vec![
        Section {
            single_limit: Some(30_000 * RUPEES),
            year_limit: Some(100_000 * RUPEES),
            ..section("Contracts", ("1023", "1024"), (1_000, 2_000))
        },
        yearly("Professional fees", "1027", 10_000, 50_000),
        yearly("Technical fees", "1026", 2_000, 50_000),
        yearly("Commission", "1006", 2_000, 20_000),
        yearly("Interest", "1022", 10_000, 10_000),
        monthly("Rent of machinery", "1008", 2_000, 50_000),
        monthly("Rent of premises", "1009", 10_000, 50_000),
        Section {
            excess_only: true,
            rate_no_pan: 5_000,
            ..yearly("Purchase of goods", "1031", 100, 5_000_000)
        },
    ]
}

/// Common kinds of sales on which the seller collects tax, as published for
/// sales from 1 April 2026.
pub fn common_collections(ledger_id: i64) -> Vec<Section> {
    let section = |name: &str, code: &str, rate, single_limit| Section {
        id: 0,
        name: name.into(),
        collected: true,
        code_individual: code.into(),
        code_other: code.into(),
        rate_individual: rate,
        rate_other: rate,
        rate_no_pan: 5_000,
        single_limit,
        month_limit: None,
        year_limit: None,
        excess_only: false,
        ledger_id,
    };
    let mut all: Vec<Section> = [
        ("Sale of alcoholic liquor", "1068"),
        ("Sale of tendu leaves", "1069"),
        ("Sale of timber under a forest lease", "1070"),
        ("Sale of other timber", "1071"),
        ("Sale of other forest produce", "1072"),
        ("Sale of scrap", "1073"),
        ("Sale of coal, lignite or iron ore", "1074"),
        ("Lease of a parking lot", "1090"),
        ("Lease of a toll plaza", "1091"),
        ("Lease of a mine or quarry", "1092"),
    ]
    .into_iter()
    .map(|(name, code)| section(name, code, 2_000, None))
    .collect();
    all.push(section(
        "Sale of a motor vehicle",
        "1075",
        1_000,
        Some(100_000_000),
    ));
    all
}

pub(crate) fn valid_pan(pan: &str) -> bool {
    pan.len() == 10
        && pan.bytes().enumerate().all(|(index, b)| match index {
            5..=8 => b.is_ascii_digit(),
            _ => b.is_ascii_uppercase(),
        })
}

/// How much of the payments so far, with this one, is taxed now. Earlier
/// amounts are pairs of a base and the part already taxed.
fn newly_taxed(section: &Section, base: i64, month: (i128, i128), year: (i128, i128)) -> i128 {
    let base = i128::from(base);
    let limits = [
        section.single_limit,
        section.month_limit,
        section.year_limit,
    ];
    if limits.iter().all(Option::is_none) {
        return base;
    }
    let over = |total: i128, limit: Option<i64>| limit.is_some_and(|l| total > i128::from(l));
    let mut due = 0;
    if over(base, section.single_limit) {
        due = base;
    }
    if over(month.0 + base, section.month_limit) {
        due = due.max(month.0 + base - month.1);
    }
    if over(year.0 + base, section.year_limit) {
        let floor = if section.excess_only {
            i128::from(section.year_limit.unwrap_or(0))
        } else {
            0
        };
        due = due.max(year.0 + base - floor - year.1);
    }
    due.max(0)
}

impl Store {
    pub fn tds_sections(&self, company: i64) -> Result<Vec<Section>> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT id, name, collected, code_individual, code_other, rate_individual, rate_other, rate_no_pan,
                        single_limit, month_limit, year_limit, excess_only, ledger_id
                 FROM tds_sections WHERE company_id = ?1 ORDER BY name",
            )?
            .query_map([company], |r| {
                Ok(Section {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    collected: r.get(2)?,
                    code_individual: r.get(3)?,
                    code_other: r.get(4)?,
                    rate_individual: r.get(5)?,
                    rate_other: r.get(6)?,
                    rate_no_pan: r.get(7)?,
                    single_limit: r.get(8)?,
                    month_limit: r.get(9)?,
                    year_limit: r.get(10)?,
                    excess_only: r.get(11)?,
                    ledger_id: r.get(12)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Add sections, or replace those with the same name, all together.
    pub fn save_tds_sections(&mut self, company: i64, sections: &[Section]) -> Result<()> {
        let tx = self.conn.transaction()?;
        for s in sections {
            let name = required(&s.name, "Section name")?;
            if ledger_category(&tx, company, s.ledger_id)? != Category::Liability {
                return Err(Error::Validation(
                    "Choose a liability ledger, such as TDS Payable under Duties & Taxes".into(),
                ));
            }
            if s.excess_only && s.year_limit.is_none() {
                return Err(Error::Validation(
                    "Taxing only the excess needs a yearly limit".into(),
                ));
            }
            tx.change(
                "INSERT INTO tds_sections(company_id, name, collected, code_individual, code_other, rate_individual, rate_other, rate_no_pan, single_limit, month_limit, year_limit, excess_only, ledger_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
                 ON CONFLICT(company_id, name) DO UPDATE SET collected = excluded.collected, code_individual = excluded.code_individual, code_other = excluded.code_other,
                    rate_individual = excluded.rate_individual, rate_other = excluded.rate_other, rate_no_pan = excluded.rate_no_pan, single_limit = excluded.single_limit,
                    month_limit = excluded.month_limit, year_limit = excluded.year_limit, excess_only = excluded.excess_only, ledger_id = excluded.ledger_id",
                params![company, name, s.collected, s.code_individual.trim(), s.code_other.trim(), s.rate_individual, s.rate_other, s.rate_no_pan, s.single_limit, s.month_limit, s.year_limit, s.excess_only, s.ledger_id],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Work out the tax on a payment or bill, given everything recorded for
    /// the party before it.
    pub fn work_out_tds(
        &self,
        company: i64,
        section: &Section,
        party: i64,
        base: i64,
        date: &str,
    ) -> Result<Working> {
        let day = parse_date(date)?.to_string();
        if base <= 0 {
            return Err(Error::Validation("The amount must be above zero".into()));
        }
        // The income tax year always starts in April.
        let year = crate::reports::financial_year(&day, "2000-04-01")?;
        let sums = |from: &str, to: &str| -> Result<(i128, i128)> {
            let (all, taxed): (i64, i64) = self.conn.read_row(
                &format!(
                    "SELECT COALESCE(SUM(base), 0), COALESCE(SUM(taxed_base), 0) FROM tds_entries e
                     WHERE company_id = ?1 AND section_id = ?2 AND party_ledger_id = ?3 AND date BETWEEN ?4 AND ?5 AND {LIVE}"
                ),
                params![company, section.id, party, from, to],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            Ok((all.into(), taxed.into()))
        };
        let month = &day[..7];
        let taxed_base = newly_taxed(
            section,
            base,
            sums(&format!("{month}-01"), &format!("{month}-31"))?,
            sums(&year.from, &year.to)?,
        );
        let mut pan = self.ledger_details(company, party)?.pan;
        if pan.is_empty() {
            // Characters 3 to 12 of a GSTIN are the PAN.
            let gstin = self.ledger_profile(company, party)?.tax_id.to_uppercase();
            pan = gstin.get(2..12).unwrap_or_default().to_owned();
        }
        if !valid_pan(&pan) {
            pan.clear();
        }
        let individual = matches!(pan.as_bytes().get(3), Some(b'P' | b'H'));
        let (usual, code) = if individual {
            (section.rate_individual, &section.code_individual)
        } else {
            (section.rate_other, &section.code_other)
        };
        let rate = if pan.is_empty() {
            usual.max(section.rate_no_pan)
        } else {
            usual
        };
        // Hundredths times thousandths of a percent, to the nearest rupee.
        let tax = (taxed_base * i128::from(rate) + 5_000_000) / 10_000_000 * 100;
        let fit = |value: i128| {
            i64::try_from(value).map_err(|_| Error::Validation("The amount is too large".into()))
        };
        Ok(Working {
            taxed_base: fit(taxed_base)?,
            rate,
            tax: fit(tax)?,
            code: code.clone(),
            pan,
        })
    }

    /// Record a payment or bill and post the tax on it, if any is due.
    /// Returns the working and the voucher.
    pub fn deduct_tds(
        &mut self,
        company: i64,
        d: &Deduction<'_>,
    ) -> Result<(Working, Option<i64>)> {
        let mut working = self.work_out_tds(company, d.section, d.party, d.base, d.date)?;
        let date = parse_date(d.date)?.to_string();
        if d.abroad.nature.is_some() || crate::foreign_tax::abroad(&working.code) {
            check_nature(&working.code, d.abroad.nature)?;
        }
        let remittance = d.abroad.remittance.trim().to_uppercase();
        if remittance.len() > 26 || !remittance.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return Err(Error::Validation(
                "The acknowledgement of the remittance form has up to 26 letters and digits".into(),
            ));
        }
        if let Some(rate) = d.abroad.treaty_rate {
            if d.tax.is_some() {
                return Err(Error::Validation(
                    "Give the treaty rate or the tax, not both".into(),
                ));
            }
            if !(0..=100_000).contains(&rate) {
                return Err(Error::Validation(
                    "A rate is between 0 and 100 percent".into(),
                ));
            }
            working.rate = rate;
            let tax = (i128::from(working.taxed_base) * i128::from(rate) + 5_000_000) / 10_000_000;
            working.tax = i64::try_from(tax * 100)
                .map_err(|_| Error::Validation("The amount is too large".into()))?;
        }
        if let Some(tax) = d.tax {
            if tax < 0 || tax > d.base {
                return Err(Error::Validation(
                    "The tax must be between zero and the amount".into(),
                ));
            }
            working.tax = tax;
            if tax > 0 && working.taxed_base == 0 {
                working.taxed_base = d.base;
            }
        }
        if working.tax == 0 {
            working.taxed_base = 0;
        }
        let certificate = d.certificate.trim().to_uppercase();
        let reason = match d.reason.trim() {
            "" if !certificate.is_empty() => "A",
            reason => reason,
        };
        if reason == "A"
            && !(matches!(certificate.len(), 10 | 15)
                && certificate.bytes().all(|b| b.is_ascii_alphanumeric()))
        {
            return Err(Error::Validation(
                "A certificate for a lower rate has 10 or 15 letters and digits".into(),
            ));
        }
        let tx = self.conn.transaction()?;
        if crate::periods::cutoff(&tx, company)?
            .is_some_and(|cutoff| parse_date(&d.date).is_ok_and(|day| day <= cutoff))
        {
            return Err(Error::Validation(
                crate::periods::LOCKED_PERIOD_MESSAGE.into(),
            ));
        }
        if let Some(invoice) = d.invoice {
            let known: bool = tx.read_row(
                &format!("SELECT EXISTS(SELECT 1 FROM tds_entries e WHERE company_id = ?1 AND invoice_id = ?2 AND section_id = ?3 AND {LIVE})"),
                params![company, invoice.id, d.section.id],
                |r| r.get(0),
            )?;
            if known {
                return Err(Error::Validation(format!(
                    "{} was already recorded for invoice {}",
                    d.section.name, invoice.reference
                )));
            }
        }
        let voucher = if working.tax == 0 {
            None
        } else if let Some(invoice) = d.invoice.filter(|_| !d.section.collected) {
            // The tax is paid on the supplier's behalf, so it settles the bill.
            let allocation = BillSettlementAllocation {
                target: BillSettlementTarget {
                    invoice_id: invoice.id,
                    split_id: None,
                },
                amount: working.tax,
            };
            let (voucher, _) = insert_settlement_on_connection(
                &tx,
                company,
                d.section.ledger_id,
                &date,
                d.number,
                &[allocation],
                d.narration,
                None,
                &[],
                0,
            )?;
            Some(voucher)
        } else {
            Some(insert_voucher_draft(
                &tx,
                company,
                VoucherDraft {
                    kind: VoucherKind::Journal,
                    reference: d.number,
                    date: &date,
                    narration: d.narration,
                    postings: &[
                        Posting {
                            ledger_id: d.party,
                            amount: working.tax,
                        },
                        Posting {
                            ledger_id: d.section.ledger_id,
                            amount: -working.tax,
                        },
                    ],
                    party_lines: &[0],
                },
            )?)
        };
        tx.change(
            "INSERT INTO tds_entries(company_id, section_id, party_ledger_id, invoice_id, voucher_id, date, base, taxed_base, rate, tax, code, pan, reason, certificate, nature, treaty, grossed_up, remittance)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)",
            params![company, d.section.id, d.party, d.invoice.map(|i| i.id), voucher, date, d.base, working.taxed_base, working.rate, working.tax, working.code, working.pan, reason, certificate, d.abroad.nature, d.abroad.treaty_rate.is_some(), d.abroad.grossed_up, remittance],
        )?;
        tx.commit()?;
        Ok((working, voucher))
    }

    /// Take out a bill that was recorded without tax. One with tax goes with
    /// its voucher. Returns the amount of the bill.
    pub fn remove_untaxed(
        &mut self,
        company: i64,
        section: i64,
        party: i64,
        date: &str,
        amount: Option<i64>,
    ) -> Result<i64> {
        let date = parse_date(date)?.to_string();
        let tx = self.conn.transaction()?;
        if crate::periods::cutoff(&tx, company)?
            .is_some_and(|cutoff| parse_date(&date).is_ok_and(|day| day <= cutoff))
        {
            return Err(Error::Validation(
                crate::periods::LOCKED_PERIOD_MESSAGE.into(),
            ));
        }
        let found: Vec<(i64, i64)> = tx
            .prepare(
                "SELECT id, base FROM tds_entries
                 WHERE company_id = ?1 AND section_id = ?2 AND party_ledger_id = ?3 AND date = ?4
                   AND voucher_id IS NULL AND (?5 IS NULL OR base = ?5) ORDER BY id DESC",
            )?
            .query_map(params![company, section, party, date, amount], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        let Some((entry, base)) = found.first().copied() else {
            return Err(Error::Validation(format!(
                "No bill without tax is recorded for this on {date}. Delete the voucher of one with tax"
            )));
        };
        if found.iter().any(|(_, other)| *other != base) {
            return Err(Error::Validation(
                "Several bills without tax are recorded for this. Give the --amount too".into(),
            ));
        }
        tx.change("DELETE FROM tds_entries WHERE id = ?1", [entry])?;
        tx.commit()?;
        Ok(base)
    }

    /// Pay the tax recorded up to a day to the government. Returns the voucher
    /// and the amount.
    pub fn deposit_tds(
        &mut self,
        company: i64,
        section: Option<i64>,
        collected: Option<bool>,
        up_to: &str,
        challan: &Challan<'_>,
    ) -> Result<(i64, i64)> {
        let up_to = parse_date(up_to)?.to_string();
        let tx = self.conn.transaction()?;
        let found: Vec<(i64, i64, i64)> = tx
            .prepare(&format!(
                // The tax waits where the deduction put it, also when the section has another ledger since.
                "SELECT e.id, COALESCE((SELECT p.ledger_id FROM postings p
                        WHERE p.voucher_id = e.voucher_id AND p.amount = -e.tax AND p.ledger_id = s.ledger_id LIMIT 1),
                    (SELECT p.ledger_id FROM postings p
                        WHERE p.voucher_id = e.voucher_id AND p.amount = -e.tax AND p.ledger_id <> e.party_ledger_id ORDER BY p.id DESC LIMIT 1), s.ledger_id), e.tax
                 FROM tds_entries e JOIN tds_sections s ON s.id = e.section_id {DEPOSIT}
                 WHERE e.company_id = ?1 AND (?2 IS NULL OR s.id = ?2) AND e.date <= ?3 AND (?4 IS NULL OR s.collected = ?4) AND e.tax > 0 AND d.id IS NULL AND {LIVE}"
            ))?
            .query_map(params![company, section, up_to, collected], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        let mut postings: Vec<Posting> = Vec::new();
        for (_, ledger_id, tax) in &found {
            match postings.iter_mut().find(|p| p.ledger_id == *ledger_id) {
                Some(posting) => posting.amount += tax,
                None => postings.push(Posting {
                    ledger_id: *ledger_id,
                    amount: *tax,
                }),
            }
        }
        if postings.is_empty() {
            return Err(Error::Validation(format!(
                "No tax recorded up to {up_to} is waiting to be deposited"
            )));
        }
        let (voucher, total) = insert_challan(&tx, company, challan, postings, None)?;
        let deposit = tx.last_insert_rowid();
        for (entry, ..) in &found {
            tx.change(
                "UPDATE tds_entries SET deposit_id = ?2 WHERE id = ?1",
                params![entry, deposit],
            )?;
        }
        tx.commit()?;
        Ok((voucher, total))
    }

    /// Pay the income tax deducted from the salaries of a month.
    pub fn deposit_salary_tax(
        &mut self,
        company: i64,
        month: &str,
        challan: &Challan<'_>,
    ) -> Result<(i64, i64)> {
        let (first, last) = crate::salaries::month_days(month)?;
        let month = first.format("%Y-%m").to_string();
        let uses = self.head_uses(company)?;
        let ledgers: std::collections::HashMap<i64, i64> = self
            .pay_heads(company)?
            .into_iter()
            .map(|h| {
                (
                    h.id,
                    h.details.liability_ledger_id.unwrap_or(h.details.ledger_id),
                )
            })
            .collect();
        let mut postings: Vec<Posting> = Vec::new();
        // A salary belongs to the month it is for, whenever it was entered.
        for salary in self.payroll_register(company, None, None, None)? {
            if salary.reversal.is_some()
                || !(first..=last).contains(&parse_date(&salary.period_end)?)
            {
                continue;
            }
            for line in self.payroll_lines(company, salary.id)? {
                if uses.get(&line.head_id) != Some(&crate::payroll_returns::HeadUse::IncomeTax)
                    || line.amount == 0
                {
                    continue;
                }
                let ledger_id = ledgers[&line.head_id];
                match postings.iter_mut().find(|p| p.ledger_id == ledger_id) {
                    Some(posting) => posting.amount += line.amount,
                    None => postings.push(Posting {
                        ledger_id,
                        amount: line.amount,
                    }),
                }
            }
        }
        if postings.is_empty() {
            return Err(Error::Validation(format!(
                "No income tax is deducted from the salaries of {month}"
            )));
        }
        let tx = self.conn.transaction()?;
        let paid: bool = tx.read_row(
            "SELECT EXISTS(SELECT 1 FROM tds_deposits d WHERE company_id = ?1 AND salary_month = ?2
                AND NOT EXISTS(SELECT 1 FROM voucher_reversals r WHERE r.original_voucher_id = d.voucher_id))",
            params![company, month],
            |r| r.get(0),
        )?;
        if paid {
            return Err(Error::Validation(format!(
                "The tax on the salaries of {month} is deposited already"
            )));
        }
        let done = insert_challan(&tx, company, challan, postings, Some(&month))?;
        tx.commit()?;
        Ok(done)
    }

    /// Challans with the tax they paid, by section, for the quarterly statement.
    pub fn tds_challans(&self, company: i64, from: &str, to: &str) -> Result<ReportTable> {
        let mut table = ReportTable::new(
            "TDS and TCS challans",
            &self.company_name(company)?,
            &format!("{from} to {to}"),
            &[
                ("Deposited", Column::Date),
                ("Branch code", Column::Text),
                ("Challan", Column::Text),
                ("Tax", Column::Text),
                ("Section", Column::Text),
                ("Code", Column::Text),
                ("Parties", Column::Count),
                ("Entries", Column::Count),
                ("Amount", Column::Money),
                ("Deposited tax", Column::Money),
            ],
        );
        table.indian_digits = true;
        let mut statement = self.conn.prepare(&format!(
            "SELECT dv.date, d.branch_code, d.challan, s.collected, s.name, e.code,
                    COUNT(DISTINCT e.party_ledger_id), COUNT(*), SUM(e.taxed_base), SUM(e.tax), d.voucher_id
             FROM tds_entries e JOIN tds_sections s ON s.id = e.section_id {DEPOSIT}
             JOIN vouchers dv ON dv.id = d.voucher_id
             WHERE e.company_id = ?1 AND e.date BETWEEN ?2 AND ?3 AND e.tax > 0 AND {LIVE}
             GROUP BY d.id, s.id, e.code ORDER BY dv.date, d.id, s.name"
        ))?;
        let mut rows = statement.query(params![company, from, to])?;
        let mut sum = 0_i64;
        while let Some(r) = rows.next()? {
            let tax: i64 = r.get(9)?;
            sum += tax;
            table.push_styled(
                vec![
                    r.get::<_, String>(0)?.into(),
                    r.get::<_, String>(1)?.into(),
                    r.get::<_, String>(2)?.into(),
                    if r.get(3)? { "TCS" } else { "TDS" }.into(),
                    r.get::<_, String>(4)?.into(),
                    r.get::<_, String>(5)?.into(),
                    r.get::<_, i64>(6)?.into(),
                    r.get::<_, i64>(7)?.into(),
                    r.get::<_, i64>(8)?.into(),
                    tax.into(),
                ],
                RowStyle::Normal,
                0,
                r.get(10)?,
            );
        }
        let mut total = vec!["Total".into()];
        total.extend((0..8).map(|_| "".into()));
        total.push(sum.into());
        table.push_styled(total, RowStyle::Total, 0, None);
        let waiting: i64 = self.conn.read_row(
            &format!(
                "SELECT COALESCE(SUM(e.tax), 0) FROM tds_entries e {DEPOSIT}
                 WHERE e.company_id = ?1 AND e.date BETWEEN ?2 AND ?3 AND e.tax > 0 AND d.id IS NULL AND {LIVE}"
            ),
            params![company, from, to],
            |r| r.get(0),
        )?;
        if waiting > 0 {
            table.notes.push(format!(
                "{} of tax from this period is not deposited yet.",
                crate::format_amount(waiting)
            ));
        }
        Ok(table)
    }

    /// Each deduction with its challan: what the quarterly statement asks for.
    pub fn tds_table(
        &self,
        company: i64,
        from: &str,
        to: &str,
        collected: bool,
        unpaid_only: bool,
        with_untaxed: bool,
    ) -> Result<ReportTable> {
        let mut table = ReportTable::new(
            if collected {
                "Tax collected (TCS)"
            } else {
                "Tax deducted (TDS)"
            },
            &self.company_name(company)?,
            &format!("{from} to {to}"),
            &[
                ("Date", Column::Date),
                ("Party", Column::Text),
                ("PAN", Column::Text),
                ("Section", Column::Text),
                ("Code", Column::Text),
                ("Bill", Column::Text),
                ("Amount", Column::Money),
                ("Taxed amount", Column::Money),
                ("Rate", Column::Percent),
                ("Tax", Column::Money),
                ("Challan", Column::Text),
                ("Branch code", Column::Text),
                ("Deposited", Column::Date),
            ],
        );
        table.indian_digits = true;
        let mut statement = self.conn.prepare(&format!(
            "SELECT e.date, l.name, e.pan, s.name, e.code, COALESCE(iv.reference, ''), e.base, e.taxed_base, e.rate, e.tax,
                    d.challan, d.branch_code, dv.date, e.voucher_id
             FROM tds_entries e JOIN tds_sections s ON s.id = e.section_id JOIN ledgers l ON l.id = e.party_ledger_id
             LEFT JOIN invoices i ON i.id = e.invoice_id LEFT JOIN vouchers iv ON iv.id = i.voucher_id
             {DEPOSIT} LEFT JOIN vouchers dv ON dv.id = d.voucher_id
             WHERE e.company_id = ?1 AND e.date BETWEEN ?2 AND ?3 AND s.collected = ?4 AND (e.tax > 0 OR ?5) AND {LIVE}
             ORDER BY e.date, e.id"
        ))?;
        let mut rows = statement.query(params![company, from, to, collected, with_untaxed])?;
        let mut sums = [0_i128; 3];
        let mut unknown = 0;
        while let Some(r) = rows.next()? {
            let text = |index| {
                r.get::<_, Option<String>>(index)
                    .map(Option::unwrap_or_default)
            };
            if unpaid_only && r.get::<_, Option<String>>(12)?.is_some() {
                continue;
            }
            let pan = text(2)?;
            let tax: i64 = r.get(9)?;
            unknown += usize::from(pan.is_empty() && tax > 0);
            let (base, taxed): (i64, i64) = (r.get(6)?, r.get(7)?);
            for (sum, value) in sums.iter_mut().zip([base, taxed, tax]) {
                *sum += i128::from(value);
            }
            table.push_styled(
                vec![
                    text(0)?.into(),
                    text(1)?.into(),
                    pan.into(),
                    text(3)?.into(),
                    text(4)?.into(),
                    text(5)?.into(),
                    base.into(),
                    taxed.into(),
                    r.get::<_, i64>(8)?.into(),
                    tax.into(),
                    text(10)?.into(),
                    text(11)?.into(),
                    text(12)?.into(),
                ],
                RowStyle::Normal,
                0,
                r.get(13)?,
            );
        }
        let mut total = vec!["Total".into()];
        total.extend((0..5).map(|_| "".into()));
        total.extend([sums[0].into(), sums[1].into(), "".into(), sums[2].into()]);
        total.extend((0..3).map(|_| "".into()));
        table.push_styled(total, RowStyle::Total, 0, None);
        let mut noted = self.conn.prepare_cached(&format!(
            "SELECT DISTINCT v.reference FROM tds_entries e JOIN tds_sections s ON s.id = e.section_id
             JOIN invoices i ON i.id = e.invoice_id JOIN vouchers v ON v.id = i.voucher_id
             JOIN invoice_credit_notes n ON n.invoice_id = i.id AND n.reversal_voucher_id IS NULL
             WHERE e.company_id = ?1 AND e.date BETWEEN ?2 AND ?3 AND s.collected = ?4 AND e.tax > 0 AND {LIVE}
             ORDER BY v.reference"
        ))?;
        let bills = noted
            .query_map(params![company, from, to, collected], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<String>>>()?;
        if !bills.is_empty() {
            table.notes.push(format!(
                "Goods or value were given back after the tax was worked out on: {}",
                bills.join(", ")
            ));
        }
        if unknown > 0 {
            table.notes.push(format!(
                "{unknown} entries have no valid PAN and use the higher rate"
            ));
        }
        Ok(table)
    }
}

/// Keep deductions in step with a bill that changes. Tax that is posted has to
/// be taken back first; a bill below the limits only counts with its new value.
pub(crate) fn follow_invoice(
    conn: &Connection,
    company: i64,
    invoice: i64,
    before: i128,
    after: i128,
) -> Result<()> {
    if before == after {
        return Ok(());
    }
    let posted: Option<String> = conn
        .read_row(
            &format!(
                "SELECT v.reference FROM tds_entries e JOIN vouchers v ON v.id = e.voucher_id
                 WHERE e.company_id = ?1 AND e.invoice_id = ?2 AND {LIVE} LIMIT 1"
            ),
            params![company, invoice],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(number) = posted {
        return Err(Error::Validation(format!(
            "TDS or TCS was worked out on this amount. Delete its voucher {number} first, change the invoice and deduct again"
        )));
    }
    conn.change(
        "UPDATE tds_entries SET base = ?3 WHERE company_id = ?1 AND invoice_id = ?2 AND voucher_id IS NULL AND base = ?4 AND ?3 > 0",
        params![company, invoice, after as i64, before as i64],
    )?;
    Ok(())
}

/// Tax ledgers can settle a supplier's bill, as the tax is paid for them.
pub(crate) fn is_tax_ledger(conn: &Connection, company: i64, ledger: i64) -> Result<bool> {
    Ok(conn
        .read_row(
            "SELECT 1 FROM tds_sections WHERE company_id = ?1 AND ledger_id = ?2 AND collected = 0 LIMIT 1",
            params![company, ledger],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tax_on_a_vehicle_starts_above_ten_lakh() {
        let all = common_collections(1);
        let car = all.iter().find(|s| s.code_other == "1075").unwrap();
        assert_eq!(newly_taxed(car, 100_000_000, (0, 0), (0, 0)), 0);
        assert_eq!(newly_taxed(car, 100_000_100, (0, 0), (0, 0)), 100_000_100);
        let mut codes: Vec<_> = all.iter().map(|s| &s.code_other).collect();
        codes.sort();
        codes.dedup();
        assert_eq!(codes.len(), all.len());
    }

    #[test]
    fn limits_rates_and_deposits() {
        let mut store = Store::memory().unwrap();
        let company = store.create_company("Tax").unwrap();
        let payable = store
            .create_ledger(company, "TDS", Category::Liability)
            .unwrap();
        let bank = store
            .create_ledger(company, "Current", Category::Asset)
            .unwrap();
        let party = store
            .create_ledger(company, "Builder", Category::Liability)
            .unwrap();
        store
            .save_tds_sections(company, &common_sections(payable))
            .unwrap();
        let section = |store: &Store, name: &str| {
            store
                .tds_sections(company)
                .unwrap()
                .into_iter()
                .find(|s| s.name == name)
                .unwrap()
        };
        let deduct = |store: &mut Store, name: &str, rupees: i64, date: &str| {
            let section = section(store, name);
            let (working, _) = store
                .deduct_tds(
                    company,
                    &Deduction {
                        abroad: Default::default(),
                        section: &section,
                        party,
                        base: rupees * 100,
                        date,
                        invoice: None,
                        tax: None,
                        reason: "",
                        certificate: "",
                        number: "J1",
                        narration: "",
                    },
                )
                .unwrap();
            (working.taxed_base / 100, working.tax / 100)
        };
        let mut details = store.ledger_details(company, party).unwrap();
        details.pan = "ABCPK1234F".into();
        store.save_ledger_details(company, party, &details).unwrap();
        // One bill above the limit is taxed by itself.
        assert_eq!(
            deduct(&mut store, "Contracts", 25_000, "2026-04-10"),
            (0, 0)
        );
        assert_eq!(
            deduct(&mut store, "Contracts", 40_000, "2026-05-10"),
            (40_000, 400)
        );
        // Above the yearly limit the earlier bill is caught up.
        assert_eq!(
            deduct(&mut store, "Contracts", 50_000, "2026-06-10"),
            (75_000, 750)
        );
        // A new year starts again in April.
        assert_eq!(
            deduct(&mut store, "Contracts", 25_000, "2027-04-01"),
            (0, 0)
        );
        // Exactly at the limit nothing is due.
        assert_eq!(
            deduct(&mut store, "Rent of premises", 50_000, "2026-05-01"),
            (0, 0)
        );
        assert_eq!(
            deduct(&mut store, "Rent of premises", 50_001, "2026-06-01"),
            (50_001, 5_000)
        );
        // Only the excess for goods.
        assert_eq!(
            deduct(&mut store, "Purchase of goods", 4_900_000, "2026-05-01"),
            (0, 0)
        );
        assert_eq!(
            deduct(&mut store, "Purchase of goods", 300_000, "2026-05-02"),
            (200_000, 200)
        );
        assert_eq!(
            deduct(&mut store, "Purchase of goods", 100_000, "2026-05-03"),
            (100_000, 100)
        );
        // Without a PAN the higher rate applies.
        details.pan = "UNKNOWN".into();
        store.save_ledger_details(company, party, &details).unwrap();
        assert_eq!(
            deduct(&mut store, "Professional fees", 60_000, "2026-05-03"),
            (60_000, 12_000)
        );

        let deposit = |store: &mut Store, number: &str| {
            store.deposit_tds(
                company,
                None,
                None,
                "2026-05-31",
                &Challan {
                    bank,
                    date: "2026-06-07",
                    number,
                    serial: "00012",
                    branch_code: "0510001",
                    ..Challan::default()
                },
            )
        };
        let (voucher, total) = deposit(&mut store, "P1").unwrap();
        assert_eq!(total, (400 + 200 + 100 + 12_000) * 100);
        assert!(deposit(&mut store, "P2").is_err());
        // A reversed payment leaves the tax waiting again.
        store
            .reverse_voucher(company, voucher, "2026-06-08", "R1", "Bounced")
            .unwrap();
        assert_eq!(deposit(&mut store, "P3").unwrap().1, total);
    }
}
