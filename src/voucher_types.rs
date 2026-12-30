//! Voucher types with their own numbers, such as retail sales numbered R/26-27/001.
use crate::sharing::Cached as _;
use crate::{parse_date, reports::Period, required, Error, Result, Store, VoucherKind};
use chrono::{Datelike, Days, Months, NaiveDate};
use rusqlite::{params, OptionalExtension};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoucherType {
    pub id: i64,
    pub name: String,
    /// The standard type it behaves as, such as "Sales".
    pub base: String,
    /// Automatic, Manual or None.
    pub numbering: String,
    /// Text before the number. {FY}, {fy}, {YYYY}, {YY} and {MM} follow the date.
    pub prefix: String,
    pub suffix: String,
    /// Zeros are added in front up to this many digits.
    pub width: usize,
    pub start: u64,
    /// Never, Yearly or Monthly.
    pub restart: String,
    pub prevent_duplicates: bool,
    pub active: bool,
}

impl VoucherType {
    pub fn new(name: &str, base: VoucherKind) -> Self {
        Self {
            id: 0,
            name: name.to_owned(),
            base: base_name(base).to_owned(),
            numbering: "Automatic".into(),
            prefix: String::new(),
            suffix: String::new(),
            width: 0,
            start: 1,
            restart: "Yearly".into(),
            prevent_duplicates: true,
            active: true,
        }
    }
    /// The ledger effect, or nothing for types that never reach the books by
    /// themselves, such as memorandums and orders.
    pub fn kind(&self) -> Option<VoucherKind> {
        VoucherKind::ALL
            .into_iter()
            .find(|kind| base_name(*kind).eq_ignore_ascii_case(&self.base))
    }
    fn customised(&self) -> bool {
        self.numbering == "Automatic"
            && (!self.prefix.is_empty()
                || !self.suffix.is_empty()
                || self.width > 0
                || self.start > 1
                || self.restart != "Yearly")
    }
}

pub fn base_name(kind: VoucherKind) -> &'static str {
    match kind {
        VoucherKind::Transfer => "Contra",
        VoucherKind::CreditNote => "Credit Note",
        VoucherKind::DebitNote => "Debit Note",
        other => other.as_str(),
    }
}

pub(crate) fn fill(text: &str, day: NaiveDate, year: &Period) -> String {
    let (from, to) = (&year.from[..4], &year.to[..4]);
    let (long, short) = if from == to {
        (from.to_owned(), from[2..].to_owned())
    } else {
        (
            format!("{from}-{}", &to[2..]),
            format!("{}-{}", &from[2..], &to[2..]),
        )
    };
    text.replace("{FY}", &long)
        .replace("{fy}", &short)
        .replace("{YYYY}", &day.format("%Y").to_string())
        .replace("{YY}", &day.format("%y").to_string())
        .replace("{MM}", &day.format("%m").to_string())
}

impl Store {
    pub fn voucher_types(&self, company: i64) -> Result<Vec<VoucherType>> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT id, name, base_kind, numbering, prefix, suffix, width, start_number, restart, prevent_duplicates, active
                 FROM voucher_types WHERE company_id = ?1 ORDER BY name",
            )?
            .query_map([company], |r| {
                Ok(VoucherType {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    base: r.get(2)?,
                    numbering: r.get(3)?,
                    prefix: r.get(4)?,
                    suffix: r.get(5)?,
                    width: r.get(6)?,
                    start: r.get(7)?,
                    restart: r.get(8)?,
                    prevent_duplicates: r.get(9)?,
                    active: r.get(10)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Add a voucher type, or change it when it has an id. Returns the id.
    pub fn save_voucher_type(&mut self, company: i64, draft: &VoucherType) -> Result<i64> {
        let name = required(&draft.name, "Voucher type name")?;
        for text in [&draft.prefix, &draft.suffix] {
            if text.len() > 40 {
                return Err(Error::Validation(
                    "The text around the number is too long".into(),
                ));
            }
        }
        // Digits next to the number would make it impossible to tell them apart.
        if draft
            .prefix
            .ends_with(|c: char| c.is_ascii_digit() || c == '}')
            || draft
                .suffix
                .starts_with(|c: char| c.is_ascii_digit() || c == '{')
        {
            return Err(Error::Validation(
                "Put a sign such as / or - between the number and other digits".into(),
            ));
        }
        if draft.width > 12 || draft.start > 999_999_999_999 {
            return Err(Error::Validation("Numbers can have up to 12 digits".into()));
        }
        let taken: Option<i64> = self
            .conn
            .read_row(
                "SELECT id FROM voucher_types WHERE company_id = ?1 AND name = ?2 AND id != ?3",
                params![company, name, draft.id],
                |r| r.get(0),
            )
            .optional()?;
        if taken.is_some() {
            return Err(Error::Validation(format!(
                "There is already a voucher type named {name}"
            )));
        }
        // Locks are kept by name.
        let locked: bool = self.conn.read_row(
            "SELECT EXISTS(SELECT 1 FROM voucher_types t JOIN type_locks l
                ON l.company_id = t.company_id AND l.voucher_type = t.name COLLATE NOCASE
             WHERE t.id = ?1 AND t.company_id = ?2 AND t.name != ?3 COLLATE NOCASE)",
            params![draft.id, company, name],
            |r| r.get(0),
        )?;
        if locked {
            return Err(Error::Validation(
                "This voucher type is locked. Remove the lock before giving it another name".into(),
            ));
        }
        let values = params![
            company,
            name,
            draft.base,
            draft.numbering,
            draft.prefix.trim_start(),
            draft.suffix.trim_end(),
            draft.width,
            draft.start,
            draft.restart,
            draft.prevent_duplicates,
            draft.active,
            draft.id
        ];
        if draft.id == 0 {
            self.conn.change(
                "INSERT INTO voucher_types(company_id, name, base_kind, numbering, prefix, suffix, width, start_number, restart, prevent_duplicates, active)
                 SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11 WHERE ?12 = 0",
                values,
            )?;
            return Ok(self.conn.last_insert_rowid());
        }
        let changed = self.conn.change(
            "UPDATE voucher_types SET name = ?2, base_kind = ?3, numbering = ?4, prefix = ?5, suffix = ?6, width = ?7,
                    start_number = ?8, restart = ?9, prevent_duplicates = ?10, active = ?11
             WHERE company_id = ?1 AND id = ?12",
            values,
        )?;
        if changed == 0 {
            return Err(Error::Validation("There is no such voucher type".into()));
        }
        Ok(draft.id)
    }

    /// Where the numbers of a type start again.
    pub(crate) fn numbering_period(
        &self,
        company: i64,
        voucher_type: &VoucherType,
        date: &str,
    ) -> Result<Period> {
        let day = parse_date(date)?;
        match voucher_type.restart.as_str() {
            "Never" => Period::new("0001-01-01", "9999-12-31"),
            "Monthly" => {
                let first = day.with_day(1).unwrap_or(day);
                let last = first + Months::new(1) - Days::new(1);
                Period::new(&first.to_string(), &last.to_string())
            }
            _ => self.financial_year(company, date),
        }
    }

    /// The next number of a voucher type on a date.
    pub fn next_type_number(
        &self,
        company: i64,
        voucher_type: &VoucherType,
        date: &str,
    ) -> Result<String> {
        match voucher_type.numbering.as_str() {
            "Manual" => {
                return Err(Error::Validation(format!(
                    "{} vouchers are numbered by hand. Give the number",
                    voucher_type.name
                )))
            }
            "None" => return Ok(String::new()),
            _ => {}
        }
        let kind = voucher_type.kind().ok_or_else(|| {
            Error::Validation(format!(
                "{} vouchers do not post to the ledgers",
                voucher_type.name
            ))
        })?;
        let day = parse_date(date)?;
        let year = self.financial_year(company, date)?;
        let period = self.numbering_period(company, voucher_type, date)?;
        let prefix = fill(&voucher_type.prefix, day, &year);
        let suffix = fill(&voucher_type.suffix, day, &year);
        let (start, end) = (prefix.to_lowercase(), suffix.to_lowercase());
        let mut statement = self.conn.prepare_cached(
            "SELECT reference FROM vouchers WHERE company_id = ?1 AND kind = ?2 AND date BETWEEN ?3 AND ?4",
        )?;
        let mut used = statement
            .query_map(
                params![company, kind.as_str(), period.from, period.to],
                |r| r.get::<_, String>(0),
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        used.extend(self.cancelled_numbers(
            company,
            &voucher_type.name,
            &period.from,
            &period.to,
        )?);
        let mut next = voucher_type.start;
        for reference in used {
            let reference = reference.to_lowercase();
            let number = reference
                .strip_prefix(&start)
                .and_then(|rest| rest.strip_suffix(&end))
                .filter(|digits| digits.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|digits| digits.parse::<u64>().ok());
            if let Some(number) = number {
                next = next.max(number.saturating_add(1));
            }
        }
        let width = voucher_type.width;
        Ok(format!("{prefix}{next:0width$}{suffix}"))
    }

    /// The settings of the standard type itself, once someone has changed them.
    pub(crate) fn customised_type(
        &self,
        company: i64,
        kind: VoucherKind,
    ) -> Result<Option<VoucherType>> {
        Ok(self
            .voucher_types(company)?
            .into_iter()
            .find(|t| t.name.eq_ignore_ascii_case(base_name(kind)) && t.customised()))
    }

    /// Refuse a number that is already used, for types that ask for it.
    pub fn check_type_number(
        &self,
        company: i64,
        voucher_type: &VoucherType,
        number: &str,
        date: &str,
    ) -> Result<()> {
        if !voucher_type.prevent_duplicates || number.trim().is_empty() {
            return Ok(());
        }
        let period = self.numbering_period(company, voucher_type, date)?;
        let used: bool = self.conn.read_row(
            "SELECT EXISTS(SELECT 1 FROM vouchers v JOIN voucher_details d ON d.voucher_id = v.id
             WHERE v.company_id = ?1 AND d.voucher_type_id = ?2 AND lower(v.reference) = lower(?3) AND v.date BETWEEN ?4 AND ?5)",
            params![company, voucher_type.id, number.trim(), period.from, period.to],
            |r| r.get(0),
        )?;
        if used {
            return Err(Error::Validation(format!(
                "{} {number} already exists",
                voucher_type.name
            )));
        }
        Ok(())
    }

    /// Record which type a voucher was entered as.
    pub fn set_voucher_type(&self, company: i64, voucher: i64, voucher_type: i64) -> Result<()> {
        self.conn.change(
            "INSERT INTO voucher_details(voucher_id, company_id, voucher_type_id)
             SELECT v.id, v.company_id, t.id FROM vouchers v JOIN voucher_types t ON t.company_id = v.company_id
             WHERE v.id = ?2 AND v.company_id = ?1 AND t.id = ?3
             ON CONFLICT(voucher_id) DO UPDATE SET voucher_type_id = excluded.voucher_type_id",
            params![company, voucher, voucher_type],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Category, Posting, VoucherDraft};

    #[test]
    fn numbers_follow_the_type_and_the_year() {
        let mut store = Store::memory().unwrap();
        let company = store.create_company("Types").unwrap();
        let cash = store
            .create_ledger(company, "Till", Category::Asset)
            .unwrap();
        let sales = store
            .create_ledger(company, "Takings", Category::Income)
            .unwrap();
        let mut retail = VoucherType::new("Retail", VoucherKind::Sales);
        retail.prefix = "R/{fy}/".into();
        retail.width = 3;
        retail.id = store.save_voucher_type(company, &retail).unwrap();
        let mut post = |date: &str| {
            let number = store.next_type_number(company, &retail, date).unwrap();
            let id = store
                .post_voucher_draft(
                    company,
                    VoucherDraft {
                        kind: VoucherKind::Sales,
                        reference: &number,
                        date,
                        narration: "",
                        postings: &[
                            Posting {
                                ledger_id: cash,
                                amount: 100,
                            },
                            Posting {
                                ledger_id: sales,
                                amount: -100,
                            },
                        ],
                        party_lines: &[],
                    },
                )
                .unwrap();
            store.set_voucher_type(company, id, retail.id).unwrap();
            number
        };
        assert_eq!(post("2026-04-01"), "R/26-27/001");
        assert_eq!(post("2027-03-31"), "R/26-27/002");
        assert_eq!(post("2027-04-01"), "R/27-28/001");
        // Other sales are numbered apart from these.
        let plain = VoucherType::new("Sales", VoucherKind::Sales);
        assert_eq!(
            store
                .next_type_number(company, &plain, "2026-05-01")
                .unwrap(),
            "1"
        );
        assert!(store
            .check_type_number(company, &retail, "r/26-27/001", "2026-06-01")
            .is_err());
        assert!(store
            .check_type_number(company, &retail, "R/26-27/009", "2026-06-01")
            .is_ok());
        retail.numbering = "Manual".into();
        assert!(store
            .next_type_number(company, &retail, "2026-06-01")
            .is_err());
        retail.prefix = "R2026".into();
        assert!(store.save_voucher_type(company, &retail).is_err());
    }
}
