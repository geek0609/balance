//! Quarterly statements of tax deducted and collected, as the text files that
//! Protean's file validation utility takes. The layout is version 1.2 for tax
//! years from 2026-27: Form 138 for salaries, 140 for other payments to
//! residents, 144 for payments abroad and 143 for tax collected at source.
use crate::sharing::Cached as _;
use crate::{
    foreign_tax::{self, STATUSES},
    gst::{state_code, valid_gstin},
    parse_date,
    payroll::PayHeadKind,
    payroll_returns::HeadUse,
    tables::{ColumnKind as Column, ReportTable, RowStyle},
    tds::{valid_pan, DEPOSIT, LIVE},
    Error, Result, Store,
};
use chrono::{Datelike, Days, Months, NaiveDate};
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::BTreeMap;

pub(crate) const TABLES: &[&str] = &["tax_deductors"];

pub(crate) fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS tax_deductors(
            company_id INTEGER PRIMARY KEY REFERENCES companies(id),
            tan TEXT NOT NULL,
            pan TEXT NOT NULL,
            kind TEXT NOT NULL,
            person TEXT NOT NULL,
            designation TEXT NOT NULL,
            person_pan TEXT NOT NULL,
            person_address TEXT NOT NULL,
            person_state TEXT NOT NULL,
            person_pincode TEXT NOT NULL,
            person_email TEXT NOT NULL,
            person_phone TEXT NOT NULL
        );",
    )?;
    crate::tds::migrate_returns(conn)
}

/// Kinds of deductors with their letters. Government offices, which also need
/// ministry and accounts office codes, are left out.
pub const KINDS: &[(&str, &str)] = &[
    ("company", "K"),
    ("branch", "M"),
    ("firm", "F"),
    ("individual", "Q"),
    ("association", "P"),
    ("trust", "T"),
    ("body-of-individuals", "B"),
    ("artificial-person", "J"),
];

/// Who deducts the tax and who signs for it. The address, email and phone of
/// the company are used where the person has none.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TaxDeductor {
    pub tan: String,
    pub pan: String,
    pub kind: String,
    pub person: String,
    pub designation: String,
    pub person_pan: String,
    pub person_address: String,
    pub person_state: String,
    pub person_pincode: String,
    pub person_email: String,
    pub person_phone: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Form {
    Salaries,
    Payments,
    Abroad,
    Collections,
}

impl Form {
    pub fn parse(text: &str) -> Result<Self> {
        match text {
            "138" => Ok(Self::Salaries),
            "140" => Ok(Self::Payments),
            "143" => Ok(Self::Collections),
            "144" => Ok(Self::Abroad),
            _ => Err(Error::Validation("Choose form 138, 140, 143 or 144".into())),
        }
    }
    fn number(self) -> &'static str {
        match self {
            Self::Salaries => "138",
            Self::Payments => "140",
            Self::Abroad => "144",
            Self::Collections => "143",
        }
    }
    fn file_type(self) -> &'static str {
        match self {
            Self::Salaries => "SL1",
            Self::Payments | Self::Abroad => "NS1",
            Self::Collections => "TC1",
        }
    }
    /// Section codes the form takes.
    fn takes(self, code: &str) -> bool {
        match (self, code.parse::<u16>()) {
            (Self::Salaries, Ok(code)) => matches!(code, 1001..=1003 | 1032),
            (Self::Payments, Ok(code)) => matches!(
                code,
                1004..=1006 | 1008 | 1009 | 1011..=1024 | 1026..=1031 | 1033..=1035 | 1037 | 1038 | 1058..=1067
            ),
            (Self::Abroad, Ok(code)) => matches!(code, 1004 | 1039..=1057),
            (Self::Collections, Ok(code)) => matches!(code, 1068..=1092),
            (_, Err(_)) => false,
        }
    }
}

/// One quarter's statement, ready to be written or shown.
pub struct Statement {
    form: Form,
    /// The year in which the tax year starts.
    year: i32,
    quarter: u32,
    company: String,
    challans: Vec<PaidChallan>,
    header: Vec<String>,
    /// What stops the file from being accepted.
    pub problems: Vec<String>,
}

struct PaidChallan {
    /// Stands for payments on which no tax was due.
    nil: bool,
    serial: String,
    branch_code: String,
    date: NaiveDate,
    /// All the tax on the challan, also what belongs to other quarters.
    tax: i64,
    interest: i64,
    fee: i64,
    parties: Vec<Party>,
}

struct Party {
    name: String,
    pan: String,
    code: String,
    date: NaiveDate,
    amount: i64,
    tax: i64,
    rate: i64,
    reason: String,
    certificate: String,
    abroad: Option<Abroad>,
}

/// Whether a letter of the layout's annexure 6 explains a payment without tax.
fn explains(form: Form, code: &str, reason: &str) -> bool {
    let Ok(code) = code.parse::<u16>() else {
        return false;
    };
    match reason {
        "A" => true,
        "B" => matches!(
            code,
            1004 | 1005 | 1008 | 1009 | 1013 | 1019..=1022 | 1029 | 1030
        ),
        "D" | "Q" => matches!(code, 1020..=1022),
        "E" => form == Form::Payments,
        "G" => code == 1057,
        "H" => code == 1056,
        "I" => code == 1055,
        "N" => matches!(code, 1064 | 1065),
        "O" => matches!(code, 1015 | 1046),
        "P" => code == 1029,
        "S" => code == 1031,
        "T" => matches!(code, 1023 | 1024),
        "Y" => matches!(
            code,
            1004..=1006 | 1012 | 1013 | 1019..=1024 | 1026 | 1027 | 1029..=1031 | 1033..=1035
                | 1037 | 1038 | 1058 | 1059 | 1062 | 1063 | 1066 | 1067
        ),
        "Z" => matches!(
            code,
            1005 | 1006 | 1008 | 1017 | 1019 | 1023 | 1024 | 1026..=1029 | 1045 | 1046 | 1057
        ),
        _ => false,
    }
}

/// The rest of a payment to someone abroad.
struct Abroad {
    status: String,
    opted_out: bool,
    nature: Option<i64>,
    country: String,
    grossed_up: bool,
    treaty: bool,
    remittance: String,
    address: String,
    email: String,
    phone: String,
    tax_id: String,
}

fn yes(value: bool) -> &'static str {
    if value {
        "Y"
    } else {
        "N"
    }
}

fn valid_tan(text: &str) -> bool {
    text.len() == 10
        && text.bytes().enumerate().all(|(index, b)| match index {
            4..=8 => b.is_ascii_digit(),
            _ => b.is_ascii_uppercase(),
        })
}

/// The income tax department numbers the states differently from the GST portal.
fn tax_state(text: &str) -> Option<&'static str> {
    const CODES: &[(&str, &str)] = &[
        ("01", "14"),
        ("02", "13"),
        ("03", "26"),
        ("04", "06"),
        ("05", "34"),
        ("06", "12"),
        ("07", "09"),
        ("08", "27"),
        ("09", "31"),
        ("10", "05"),
        ("11", "28"),
        ("12", "03"),
        ("13", "23"),
        ("14", "20"),
        ("15", "22"),
        ("16", "30"),
        ("17", "21"),
        ("18", "04"),
        ("19", "32"),
        ("20", "35"),
        ("21", "24"),
        ("22", "33"),
        ("23", "18"),
        ("24", "11"),
        ("26", "07"),
        ("27", "19"),
        ("29", "15"),
        ("30", "10"),
        ("31", "17"),
        ("32", "16"),
        ("33", "29"),
        ("34", "25"),
        ("35", "01"),
        ("36", "36"),
        ("37", "02"),
        ("38", "37"),
    ];
    let code = state_code(text)?;
    CODES
        .iter()
        .find(|(gst, _)| *gst == code)
        .map(|(_, tax)| *tax)
}

/// Text the file can hold: plain characters, without the separator.
fn clean(text: &str, most: usize) -> String {
    let plain: String = text
        .chars()
        .map(|c| match c {
            '^' => ' ',
            c if c.is_ascii_graphic() => c,
            _ => ' ',
        })
        .collect();
    let words = plain.split_whitespace().collect::<Vec<_>>().join(" ");
    words.chars().take(most).collect::<String>().trim().into()
}

/// An address over the five lines of 25 characters that the file has.
fn address_lines(text: &str) -> Option<[String; 5]> {
    let mut lines: [String; 5] = Default::default();
    let mut at = 0;
    for word in clean(&text.replace(['\n', '\r'], " "), usize::MAX).split(' ') {
        // A single word longer than a line is cut.
        let word: String = word.chars().take(25).collect();
        let room = lines[at].len() + usize::from(!lines[at].is_empty()) + word.len();
        if room > 25 {
            at += 1;
            if at == lines.len() {
                return None;
            }
        }
        if !lines[at].is_empty() {
            lines[at].push(' ');
        }
        lines[at].push_str(&word);
    }
    Some(lines)
}

fn phone(text: &str) -> Option<String> {
    let digits: String = text.chars().filter(char::is_ascii_digit).collect();
    (digits.len() >= 10).then(|| digits[digits.len() - 10..].to_owned())
}

fn email(text: &str) -> Option<String> {
    let text = text.trim();
    let (name, host) = text.split_once('@')?;
    let good = !name.is_empty()
        && host
            .rsplit_once('.')
            .is_some_and(|(a, b)| !a.is_empty() && !b.is_empty());
    (good && text.len() <= 75 && text.chars().all(|c| c.is_ascii_graphic() && c != '^'))
        .then(|| text.to_owned())
}

fn pincode(text: &str) -> Option<String> {
    let digits: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    (digits.len() == 6 && digits.bytes().all(|b| b.is_ascii_digit())).then_some(digits)
}

fn money(value: i64) -> String {
    format!("{}.{:02}", value / 100, value % 100)
}

fn day(date: NaiveDate) -> String {
    date.format("%d%m%Y").to_string()
}

/// A record with its fields counted from one, as the layout does.
struct Record(Vec<String>);

impl Record {
    fn new(fields: usize, line: usize, kind: &str) -> Self {
        Self(vec![String::new(); fields])
            .set(1, line.to_string())
            .set(2, kind)
    }
    fn set(mut self, field: usize, value: impl Into<String>) -> Self {
        self.0[field - 1] = value.into();
        self
    }
    fn write(&self, out: &mut String) {
        out.push_str(&self.0.join("^"));
        out.push_str("\r\n");
    }
}

impl Store {
    pub fn tax_deductor(&self, company: i64) -> Result<TaxDeductor> {
        Ok(self
            .conn
            .read_row(
                "SELECT tan, pan, kind, person, designation, person_pan, person_address, person_state, person_pincode, person_email, person_phone
                 FROM tax_deductors WHERE company_id = ?1",
                [company],
                |r| {
                    Ok(TaxDeductor {
                        tan: r.get(0)?,
                        pan: r.get(1)?,
                        kind: r.get(2)?,
                        person: r.get(3)?,
                        designation: r.get(4)?,
                        person_pan: r.get(5)?,
                        person_address: r.get(6)?,
                        person_state: r.get(7)?,
                        person_pincode: r.get(8)?,
                        person_email: r.get(9)?,
                        person_phone: r.get(10)?,
                    })
                },
            )
            .optional()?
            .unwrap_or_default())
    }

    pub fn save_tax_deductor(&mut self, company: i64, deductor: &TaxDeductor) -> Result<()> {
        self.company_name(company)?;
        let mut d = deductor.clone();
        for text in [&mut d.tan, &mut d.pan, &mut d.person_pan] {
            *text = text.trim().to_uppercase();
        }
        if !d.tan.is_empty() && !valid_tan(&d.tan) {
            return Err(Error::Validation(
                "A TAN has four letters, five digits and a letter".into(),
            ));
        }
        for pan in [&d.pan, &d.person_pan] {
            if !pan.is_empty() && !valid_pan(pan) {
                return Err(Error::Validation(
                    "A PAN has five letters, four digits and a letter".into(),
                ));
            }
        }
        if !d.kind.is_empty() && !KINDS.iter().any(|(name, _)| *name == d.kind) {
            return Err(Error::Validation(format!(
                "There is no kind of deductor \"{}\"",
                d.kind
            )));
        }
        self.conn.change(
            "INSERT INTO tax_deductors(company_id, tan, pan, kind, person, designation, person_pan, person_address, person_state, person_pincode, person_email, person_phone)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
             ON CONFLICT(company_id) DO UPDATE SET tan = excluded.tan, pan = excluded.pan, kind = excluded.kind, person = excluded.person,
                designation = excluded.designation, person_pan = excluded.person_pan, person_address = excluded.person_address,
                person_state = excluded.person_state, person_pincode = excluded.person_pincode, person_email = excluded.person_email, person_phone = excluded.person_phone",
            params![company, d.tan, d.pan, d.kind, d.person.trim(), d.designation.trim(), d.person_pan, d.person_address.trim(), d.person_state.trim(), d.person_pincode.trim(), d.person_email.trim(), d.person_phone.trim()],
        )?;
        Ok(())
    }

    /// Collect a quarter's statement and everything that is wrong with it. The
    /// token is that of the last statement filed on the same form, if any.
    pub fn tax_statement(
        &self,
        company: i64,
        form: Form,
        year: i32,
        quarter: u32,
        token: Option<&str>,
    ) -> Result<Statement> {
        if year < 2026 {
            return Err(Error::Validation(
                "These forms are for tax years from 2026-27".into(),
            ));
        }
        if !(1..=4).contains(&quarter) {
            return Err(Error::Validation("Choose a quarter from Q1 to Q4".into()));
        }
        if form == Form::Salaries && quarter == 4 {
            return Err(Error::Validation(
                "The layout of Form 138 for the last quarter, with the year's salary details, is not published yet".into(),
            ));
        }
        let first = NaiveDate::from_ymd_opt(year, 4, 1)
            .and_then(|april| april.checked_add_months(Months::new((quarter - 1) * 3)))
            .ok_or_else(|| Error::Validation("The year is out of range".into()))?;
        let last = first + Months::new(3) - Days::new(1);
        let mut problems = Vec::new();
        let header = self.statement_header(company, form, year, quarter, token, &mut problems)?;
        let challans = if form == Form::Salaries {
            self.salary_challans(company, first, last, &mut problems)?
        } else {
            self.deduction_challans(company, form, first, last, &mut problems)?
        };
        if challans.is_empty() {
            problems.push("No tax of this quarter is deposited with a challan".into());
        }
        for challan in &challans {
            let name = if challan.serial.is_empty() {
                "?"
            } else {
                &challan.serial
            };
            if !challan.nil
                && (challan.serial.len() > 5 || !challan.serial.bytes().all(|b| b.is_ascii_digit()))
            {
                problems.push(format!(
                    "Challan {name}: the serial number has up to five digits"
                ));
            }
            if !challan.nil
                && (challan.branch_code.len() != 7
                    || !challan.branch_code.bytes().all(|b| b.is_ascii_digit()))
            {
                problems.push(format!("Challan {name}: the BSR code has seven digits"));
            }
            if [challan.tax, challan.interest, challan.fee]
                .iter()
                .any(|value| value % 100 != 0)
            {
                problems.push(format!(
                    "Challan {name}: its amounts must be in whole rupees"
                ));
            }
            for party in &challan.parties {
                if !form.takes(&party.code) {
                    problems.push(format!(
                        "{}: Form {} has no section code \"{}\". Correct it with tds section",
                        party.name,
                        form.number(),
                        party.code
                    ));
                }
            }
        }
        problems.dedup();
        Ok(Statement {
            form,
            year,
            quarter,
            company: self.company_name(company)?,
            challans,
            header,
            problems,
        })
    }

    fn statement_header(
        &self,
        company: i64,
        form: Form,
        year: i32,
        quarter: u32,
        token: Option<&str>,
        problems: &mut Vec<String>,
    ) -> Result<Vec<String>> {
        let profile = self.company_profile(company)?;
        let d = self.tax_deductor(company)?;
        let mut need = |value: Option<String>, what: &str| {
            value.filter(|text| !text.is_empty()).unwrap_or_else(|| {
                problems.push(what.to_owned());
                String::new()
            })
        };
        let gstin = profile.tax_id.trim().to_uppercase();
        let gstin = if valid_gstin(&gstin) {
            gstin
        } else {
            String::new()
        };
        let pan = if d.pan.is_empty() {
            gstin.get(2..12).unwrap_or_default().to_owned()
        } else {
            d.pan.clone()
        };
        let either = |own: &str, other: &str| {
            if own.trim().is_empty() {
                other.to_owned()
            } else {
                own.to_owned()
            }
        };
        let kind = KINDS
            .iter()
            .find(|(name, _)| *name == d.kind)
            .map(|(_, letter)| (*letter).to_owned());
        let address = address_lines(&profile.address).unwrap_or_default();
        need(
            address.first().cloned(),
            "Give the company's address, up to five lines of 25 characters, with company update",
        );
        let person_address = either(&d.person_address, &profile.address);
        let person_lines = address_lines(&person_address).unwrap_or_default();
        need(
            person_lines.first().cloned(),
            "Shorten the address of the person responsible, with tds deductor",
        );
        let person_state = either(&d.person_state, &either(&profile.region, &gstin));
        let mut record = Record::new(72, 2, "BH")
            .set(3, "1")
            .set(5, form.number())
            .set(
                13,
                need(Some(d.tan.clone()), "Give the TAN with tds deductor"),
            )
            .set(
                15,
                need(Some(pan), "Give the company's PAN with tds deductor"),
            )
            .set(16, format!("{}{:02}", year + 1, (year + 2) % 100))
            .set(17, format!("{year}{:02}", (year + 1) % 100))
            .set(18, format!("Q{quarter}"))
            .set(19, clean(&self.company_name(company)?, 75))
            .set(20, "INDIA")
            .set(
                26,
                need(
                    tax_state(&either(&profile.region, &gstin)).map(str::to_owned),
                    "Give the company's state with company update",
                ),
            )
            .set(
                27,
                need(
                    pincode(&profile.postal_code),
                    "Give the company's six-digit PIN code with company update",
                ),
            )
            .set(
                28,
                need(
                    email(&profile.email),
                    "Give the company's email address with company update",
                ),
            )
            .set(29, "91")
            .set(
                30,
                need(
                    phone(&profile.phone),
                    "Give the company's ten-digit phone number with company update",
                ),
            )
            .set(
                32,
                need(kind, "Give the kind of deductor with tds deductor"),
            )
            .set(
                33,
                need(
                    Some(clean(&d.person, 75)),
                    "Name the person responsible with tds deductor",
                ),
            )
            .set(
                34,
                need(
                    Some(clean(&d.designation, 20)),
                    "Give the designation of the person responsible with tds deductor",
                ),
            )
            .set(
                40,
                need(
                    tax_state(&person_state).map(str::to_owned),
                    "Give the state of the person responsible with tds deductor",
                ),
            )
            .set(
                41,
                need(
                    pincode(&either(&d.person_pincode, &profile.postal_code)),
                    "Give the PIN code of the person responsible with tds deductor",
                ),
            )
            .set(
                42,
                need(
                    email(&either(&d.person_email, &profile.email)),
                    "Give the email address of the person responsible with tds deductor",
                ),
            )
            .set(43, "INDIA")
            .set(44, "91")
            .set(
                45,
                need(
                    phone(&either(&d.person_phone, &profile.phone)),
                    "Give the phone number of the person responsible with tds deductor",
                ),
            )
            .set(52, if token.is_some() { "Y" } else { "N" })
            .set(
                59,
                need(
                    Some(d.person_pan.clone()),
                    "Give the PAN of the person responsible with tds deductor",
                ),
            )
            .set(69, gstin.clone());
        if form == Form::Salaries {
            // Salary details only come with the last quarter.
            record = record.set(49, "0");
        }
        for (index, line) in address.into_iter().enumerate() {
            record = record.set(21 + index, line);
        }
        for (index, line) in person_lines.into_iter().enumerate() {
            record = record.set(35 + index, line);
        }
        if let Some(token) = token {
            let token = token.trim();
            if token.len() != 15 || !token.bytes().all(|b| b.is_ascii_digit()) {
                problems.push("The token of the last statement has 15 digits".into());
            }
            record = record.set(9, token);
        }
        Ok(record.0)
    }

    fn deduction_challans(
        &self,
        company: i64,
        form: Form,
        first: NaiveDate,
        last: NaiveDate,
        problems: &mut Vec<String>,
    ) -> Result<Vec<PaidChallan>> {
        let mut statement = self.conn.prepare(&format!(
            "SELECT d.id, d.challan, d.branch_code, dv.date, d.interest, d.fee,
                    (SELECT SUM(amount) FROM postings WHERE voucher_id = d.voucher_id AND amount > 0),
                    l.name, e.pan, e.code, e.date, CASE WHEN e.tax > 0 THEN e.taxed_base ELSE e.base END, e.tax, e.rate, e.reason, e.certificate,
                    e.party_ledger_id, e.nature, e.treaty, e.grossed_up, e.remittance
             FROM tds_entries e JOIN tds_sections s ON s.id = e.section_id
             JOIN ledgers l ON l.id = e.party_ledger_id {DEPOSIT}
             LEFT JOIN vouchers dv ON dv.id = d.voucher_id
             WHERE e.company_id = ?1 AND s.collected = ?2 AND e.date BETWEEN ?3 AND ?4 AND (e.tax > 0 OR s.collected = 0) AND {LIVE}
             ORDER BY dv.date, d.id, e.date, e.id"
        ))?;
        let mut rows = statement.query(params![
            company,
            form == Form::Collections,
            first.to_string(),
            last.to_string()
        ])?;
        let mut challans: BTreeMap<(NaiveDate, i64), PaidChallan> = BTreeMap::new();
        let mut untaxed: Vec<Party> = Vec::new();
        while let Some(r) = rows.next()? {
            let name: String = r.get(7)?;
            let code: String = r.get(9)?;
            let ledger: i64 = r.get(16)?;
            let foreign = self.foreign_party(company, ledger)?;
            let is_abroad = foreign.is_some() || foreign_tax::abroad(&code);
            if form != Form::Collections && is_abroad != (form == Form::Abroad) {
                continue;
            }
            let date = parse_date(&r.get::<_, String>(10)?)?;
            let (amount, tax, rate): (i64, i64, i64) = (r.get(11)?, r.get(12)?, r.get(13)?);
            let pan: String = r.get(8)?;
            let mut reason: String = r.get(14)?;
            // Bills below the limits stay out of Form 140 unless a reason is given.
            if tax == 0 && form == Form::Payments && reason.is_empty() {
                continue;
            }
            let deposit = r.get::<_, Option<i64>>(0)?;
            if deposit.is_none() && tax > 0 {
                problems.push(format!(
                    "{name}: tax of {} from {date} is not deposited yet",
                    crate::format_amount(tax)
                ));
                continue;
            }
            if tax > 0 && reason.is_empty() && pan.is_empty() {
                reason = "C".into();
            }
            if tax == 0 && !reason.is_empty() && !explains(form, &code, &reason) {
                problems.push(format!(
                    "{name}: reason {reason} does not explain a payment without tax under section code {code} on {date}. Take it out with tds remove and record it again"
                ));
            }
            if tax == 0 && reason == "T" && pan.is_empty() {
                problems.push(format!("{name}: a transporter without tax needs a PAN"));
            }
            // A tax entered by hand has a rate of its own.
            let usual = (i128::from(amount) * i128::from(rate) + 5_000_000) / 10_000_000 * 100;
            let rate = if tax == 0 {
                0
            } else if usual == i128::from(tax) || amount == 0 {
                i128::from(rate) * 10
            } else {
                (i128::from(tax) * 1_000_000 + i128::from(amount) / 2) / i128::from(amount)
            };
            let abroad = if form == Form::Abroad {
                let details = Abroad {
                    status: String::new(),
                    opted_out: false,
                    nature: r.get(17)?,
                    country: String::new(),
                    treaty: r.get(18)?,
                    grossed_up: r.get(19)?,
                    remittance: r.get(20)?,
                    address: String::new(),
                    email: String::new(),
                    phone: String::new(),
                    tax_id: String::new(),
                };
                Some(self.abroad(
                    company,
                    (ledger, &name),
                    foreign.unwrap_or_default(),
                    details,
                    (&code, &pan, &reason, rate as i64),
                    problems,
                )?)
            } else {
                None
            };
            let party = Party {
                name: clean(&name, 75),
                pan,
                code,
                date,
                amount,
                tax,
                rate: rate as i64,
                reason,
                certificate: r.get(15)?,
                abroad,
            };
            let (Some(deposit), true) = (deposit, tax > 0) else {
                untaxed.push(party);
                continue;
            };
            let paid = parse_date(&r.get::<_, String>(3)?)?;
            let (interest, fee): (i64, i64) = (r.get(4)?, r.get(5)?);
            let entry = PaidChallan {
                nil: false,
                serial: r.get::<_, String>(1)?.trim().to_owned(),
                branch_code: r.get(2)?,
                date: paid,
                tax: r.get::<_, i64>(6)? - interest - fee,
                interest,
                fee,
                parties: Vec::new(),
            };
            challans
                .entry((paid, deposit))
                .or_insert(entry)
                .parties
                .push(party);
        }
        let mut challans: Vec<PaidChallan> = challans.into_values().collect();
        // A nil challan only takes payments with one of these letters. Others,
        // such as those free of tax under a treaty, go with a paid challan.
        let letters = if form == Form::Abroad {
            "ABGHINYZ"
        } else {
            "ABDENOPQSTYZ"
        };
        let (nil, others): (Vec<_>, Vec<_>) = untaxed
            .into_iter()
            .partition(|party| !party.reason.is_empty() && letters.contains(&party.reason));
        if let Some(challan) = challans.first_mut() {
            challan.parties.extend(others);
        } else {
            for party in others {
                problems.push(format!(
                    "{}: the payment of {} without tax needs a --reason, as no challan of this quarter can carry it. Take it out with tds remove and record it again",
                    party.name, party.date
                ));
            }
        }
        if !nil.is_empty() {
            challans.push(PaidChallan {
                nil: true,
                serial: String::new(),
                branch_code: String::new(),
                date: last,
                tax: 0,
                interest: 0,
                fee: 0,
                parties: nil,
            });
        }
        Ok(challans)
    }

    /// Fill in what is known about a party abroad, and note what is missing.
    fn abroad(
        &self,
        company: i64,
        (ledger, name): (i64, &str),
        party: foreign_tax::ForeignParty,
        mut details: Abroad,
        (code, pan, reason, rate): (&str, &str, &str, i64),
        problems: &mut Vec<String>,
    ) -> Result<Abroad> {
        let profile = self.ledger_profile(company, ledger)?;
        details.status = match STATUSES.iter().find(|(known, _)| *known == party.status) {
            Some((_, status)) => (*status).to_owned(),
            None if !pan.is_empty() => buyer_kind(pan).to_owned(),
            None => {
                problems.push(format!("{name}: give its --status with tds foreign-party"));
                String::new()
            }
        };
        details.opted_out = party.opted_out;
        details.tax_id = party.tax_id;
        match foreign_tax::country(&profile.country) {
            Some(country) if country != "113" => details.country = country.to_owned(),
            _ => problems.push(format!(
                "{name}: \"{}\" is not a country abroad that Form 144 knows. Correct it with ledger update --country",
                profile.country
            )),
        }
        if let Err(Error::Validation(problem)) = foreign_tax::check_nature(code, details.nature) {
            problems.push(format!("{name}: {problem}"));
        }
        details.address = clean(&profile.address.replace(['\n', '\r'], " "), 150);
        details.email = email(&profile.email).unwrap_or_default();
        details.phone = [&profile.phone, &profile.mobile]
            .into_iter()
            .map(|text| {
                text.chars()
                    .filter(char::is_ascii_digit)
                    .collect::<String>()
            })
            .find(|digits| (5..=15).contains(&digits.len()))
            .unwrap_or_default();
        // Without a PAN these stand in for it, or the rate is at least 20%.
        if pan.is_empty()
            && reason == "C"
            && rate < 200_000
            && matches!(details.nature, Some(16 | 21 | 27 | 49))
        {
            for (value, what) in [
                (&details.address, "address with ledger update"),
                (&details.email, "email address with ledger update"),
                (&details.phone, "phone number with ledger update"),
                (&details.tax_id, "--tax-id with tds foreign-party"),
            ] {
                if value.is_empty() {
                    problems.push(format!(
                        "{name}: there is no PAN and less than 20% tax, so give its {what}"
                    ));
                }
            }
        }
        Ok(details)
    }

    fn salary_challans(
        &self,
        company: i64,
        first: NaiveDate,
        last: NaiveDate,
        problems: &mut Vec<String>,
    ) -> Result<Vec<PaidChallan>> {
        let uses = self.head_uses(company)?;
        let mut months: BTreeMap<String, BTreeMap<i64, Party>> = BTreeMap::new();
        for salary in self.payroll_register(
            company,
            Some(&first.to_string()),
            Some(&last.to_string()),
            None,
        )? {
            if salary.reversal.is_some() {
                continue;
            }
            let (mut gross, mut tax) = (0, 0);
            for line in self.payroll_lines(company, salary.id)? {
                if line.kind == PayHeadKind::Earning {
                    gross += line.amount;
                } else if uses.get(&line.head_id) == Some(&HeadUse::IncomeTax) {
                    tax += line.amount;
                }
            }
            if tax == 0 {
                continue;
            }
            // Salaries entered after the quarter ended still belong to it.
            let end = parse_date(&salary.period_end)?;
            let date = parse_date(&salary.date)?;
            let date = if (first..=last).contains(&date) {
                date
            } else {
                end
            };
            let pan = self
                .employee_details(salary.employee_id)?
                .pan
                .to_uppercase();
            let known = valid_pan(&pan);
            let party = months
                .entry(end.format("%Y-%m").to_string())
                .or_default()
                .entry(salary.employee_id)
                .or_insert(Party {
                    name: clean(&salary.employee, 75),
                    pan: if known { pan } else { String::new() },
                    code: "1002".into(),
                    date,
                    amount: 0,
                    tax: 0,
                    rate: 0,
                    reason: if known { "" } else { "C" }.into(),
                    certificate: String::new(),
                    abroad: None,
                });
            party.amount += gross;
            party.tax += tax;
        }
        let mut challans = Vec::new();
        for (month, parties) in months {
            let tax: i64 = parties.values().map(|party| party.tax).sum();
            let paid = self
                .conn
                .read_row(
                    "SELECT d.challan, d.branch_code, v.date, d.interest, d.fee,
                            (SELECT SUM(amount) FROM postings WHERE voucher_id = v.id AND amount > 0)
                     FROM tds_deposits d JOIN vouchers v ON v.id = d.voucher_id
                     WHERE d.company_id = ?1 AND d.salary_month = ?2
                       AND NOT EXISTS(SELECT 1 FROM voucher_reversals r WHERE r.original_voucher_id = v.id)",
                    params![company, month],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, i64>(3)?,
                            r.get::<_, i64>(4)?,
                            r.get::<_, i64>(5)?,
                        ))
                    },
                )
                .optional()?;
            let Some((serial, branch_code, date, interest, fee, total)) = paid else {
                problems.push(format!(
                    "The tax of {} on the salaries of {month} is not deposited yet. Use payroll pay-tax",
                    crate::format_amount(tax)
                ));
                continue;
            };
            let deposited = total - interest - fee;
            if deposited < tax {
                problems.push(format!(
                    "The salaries of {month} changed after their tax was deposited. {} is still to be paid",
                    crate::format_amount(tax - deposited)
                ));
            }
            challans.push(PaidChallan {
                nil: false,
                serial,
                branch_code,
                date: parse_date(&date)?,
                tax: deposited,
                interest,
                fee,
                parties: parties.into_values().collect(),
            });
        }
        Ok(challans)
    }
}

impl Statement {
    /// The file, or everything that has to be put right first.
    pub fn file(&self, today: &str) -> Result<String> {
        if !self.problems.is_empty() {
            return Err(Error::Validation(self.problems.join(". ")));
        }
        let today = parse_date(today)?;
        let mut out = String::new();
        Record::new(18, 1, "FH")
            .set(3, self.form.file_type())
            .set(4, "R")
            .set(5, day(today))
            .set(6, "1")
            .set(7, "D")
            .set(8, self.header[12].clone())
            .set(9, "1")
            .set(10, "Balance")
            .write(&mut out);
        let deposited: i64 = self
            .challans
            .iter()
            .map(|c| c.tax + c.interest + c.fee)
            .sum();
        Record(self.header.clone())
            .set(4, self.challans.len().to_string())
            .set(47, money(deposited))
            .write(&mut out);
        let mut line = 2;
        for (index, challan) in self.challans.iter().enumerate() {
            line += 1;
            let tax: i64 = challan.parties.iter().map(|party| party.tax).sum();
            let paid = |value: String| if challan.nil { String::new() } else { value };
            Record::new(30, line, "CD")
                .set(3, "1")
                .set(4, (index + 1).to_string())
                .set(5, challan.parties.len().to_string())
                .set(6, yes(challan.nil))
                .set(8, money(challan.tax))
                .set(9, money(challan.interest))
                .set(10, money(challan.fee))
                .set(11, money(0))
                .set(12, money(challan.tax + challan.interest + challan.fee))
                .set(13, paid("C".into()))
                .set(15, paid(challan.branch_code.clone()))
                .set(17, paid(format!("{:0>5}", challan.serial)))
                .set(19, day(challan.date))
                .set(21, money(tax))
                .set(22, money(tax))
                .set(23, paid("200".into()))
                .set(24, money(challan.interest))
                .set(25, money(0))
                .write(&mut out);
            for (place, party) in challan.parties.iter().enumerate() {
                line += 1;
                self.party(party, challan, line, index + 1, place + 1)
                    .write(&mut out);
            }
        }
        Ok(out)
    }

    fn party(
        &self,
        party: &Party,
        challan: &PaidChallan,
        line: usize,
        number: usize,
        place: usize,
    ) -> Record {
        let pan = if party.pan.is_empty() {
            "PANNOTAVBL"
        } else {
            &party.pan
        };
        let record = Record::new(45, line, "DD")
            .set(3, "1")
            .set(4, place.to_string())
            .set(5, number.to_string())
            .set(6, "O")
            .set(8, pan)
            .set(9, party.name.clone())
            .set(15, party.code.clone())
            .set(18, "Y")
            .set(19, day(party.date))
            .set(20, money(party.amount))
            .set(24, money(party.tax))
            .set(25, money(party.tax))
            .set(
                27,
                if party.tax > 0 {
                    day(party.date)
                } else {
                    String::new()
                },
            )
            .set(32, party.reason.clone())
            .set(33, party.certificate.clone());
        let rate = format!("{}.{:04}", party.rate / 10_000, party.rate % 10_000);
        match self.form {
            Form::Salaries => record.set(29, day(challan.date)),
            Form::Payments => record.set(28, rate),
            Form::Abroad => match &party.abroad {
                None => record.set(28, rate),
                Some(abroad) => record
                    .set(12, abroad.status.clone())
                    .set(14, yes(abroad.opted_out))
                    .set(16, abroad.nature.map(|n| n.to_string()).unwrap_or_default())
                    .set(17, abroad.country.clone())
                    .set(21, yes(abroad.grossed_up))
                    .set(28, rate)
                    .set(30, if abroad.treaty { "B" } else { "A" })
                    .set(31, abroad.remittance.clone())
                    .set(37, abroad.address.clone())
                    .set(38, abroad.email.clone())
                    .set(39, abroad.phone.clone())
                    .set(41, abroad.tax_id.clone()),
            },
            // Buyers are taken to be residents under the usual regime.
            Form::Collections => record
                .set(11, "N")
                .set(12, buyer_kind(&party.pan))
                .set(14, "N")
                .set(28, rate),
        }
    }

    /// What goes into the statement, for a look before it is written.
    pub fn table(&self) -> ReportTable {
        let mut table = ReportTable::new(
            &format!("Form {}", self.form.number()),
            &self.company,
            &format!(
                "Q{} of {}-{:02}",
                self.quarter,
                self.year,
                (self.year + 1) % 100
            ),
            &[
                ("Challan", Column::Text),
                ("Deposited", Column::Date),
                ("Party", Column::Text),
                ("PAN", Column::Text),
                ("Code", Column::Text),
                ("Date", Column::Date),
                ("Amount", Column::Money),
                ("Tax", Column::Money),
                ("Reason", Column::Text),
            ],
        );
        table.indian_digits = true;
        let (mut amount, mut tax) = (0_i128, 0_i128);
        for challan in &self.challans {
            for party in &challan.parties {
                amount += i128::from(party.amount);
                tax += i128::from(party.tax);
                table.push(vec![
                    if party.tax > 0 {
                        challan.serial.as_str()
                    } else {
                        "None"
                    }
                    .into(),
                    if party.tax > 0 {
                        challan.date.to_string()
                    } else {
                        String::new()
                    }
                    .into(),
                    party.name.as_str().into(),
                    party.pan.as_str().into(),
                    party.code.as_str().into(),
                    party.date.to_string().into(),
                    party.amount.into(),
                    party.tax.into(),
                    party.reason.as_str().into(),
                ]);
            }
        }
        let mut total = vec!["Total".into()];
        total.extend((0..5).map(|_| "".into()));
        total.extend([amount.into(), tax.into(), "".into()]);
        table.push_styled(total, RowStyle::Total, 0, None);
        for problem in &self.problems {
            table.notes.push(format!("To put right: {problem}"));
        }
        if self.problems.is_empty() {
            table.notes.push(
                "Ready. Check the file with Protean's file validation utility and the challan file from the tax portal before filing it.".into(),
            );
        }
        table.notes.push(match self.form {
            Form::Salaries => "Employees without tax in the quarter are left out.",
            Form::Payments => "Bills without tax are left out unless a reason was given for them, and payments to people abroad are on Form 144.",
            Form::Abroad => "Payments without tax are included, with the reason if one was given.",
            Form::Collections => "Sales without tax are left out. Buyers are entered as residents who did not opt out of the usual regime.",
        }.into());
        table
    }
}

/// The kind of buyer, from the fourth letter of the PAN.
fn buyer_kind(pan: &str) -> &'static str {
    match pan.as_bytes().get(3) {
        Some(b'C') => "1",
        Some(b'P') => "2",
        Some(b'H') => "3",
        Some(b'A') => "4",
        Some(b'F') => "7",
        Some(b'B') => "8",
        Some(b'J') => "9",
        _ => "10",
    }
}

/// The tax year and quarter of a day, for the one to file by default.
pub fn quarter_before(today: &str) -> Result<(i32, u32)> {
    let day = parse_date(today)? - Months::new(3);
    let month = day.month0();
    Ok(if month < 3 {
        (day.year() - 1, 4)
    } else {
        (day.year(), month / 3)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fields_fit_the_layout() {
        assert!(valid_tan("BLRF02329F"));
        assert!(!valid_tan("BLR002329F"));
        assert_eq!(tax_state("Maharashtra"), Some("19"));
        assert_eq!(tax_state("29AAGCB7383J1Z4"), Some("15"));
        assert_eq!(tax_state("Other Country"), None);
        assert_eq!(clean("Rao^ & Söns\n", 75), "Rao & S ns");
        assert_eq!(phone("+91 98450-12345").as_deref(), Some("9845012345"));
        assert_eq!(email("a@b"), None);
        assert_eq!(
            address_lines("12 Long Bazaar Street, Second Floor\nPune").unwrap()[..3],
            ["12 Long Bazaar Street,", "Second Floor Pune", ""]
        );
        assert_eq!(address_lines(&"abcdefghijklmnop ".repeat(6)), None);
        assert_eq!(quarter_before("2026-07-10").unwrap(), (2026, 1));
        assert_eq!(quarter_before("2027-01-31").unwrap(), (2026, 3));
        assert_eq!(quarter_before("2027-05-01").unwrap(), (2026, 4));
        // Every state of the GST portal has a code, and each only once.
        let mut codes: Vec<_> = crate::gst::STATES
            .iter()
            .filter(|(code, _)| *code < "90")
            .map(|(code, _)| tax_state(code).unwrap())
            .collect();
        codes.sort_unstable();
        codes.dedup();
        assert_eq!(codes.len(), 36);
    }
}
