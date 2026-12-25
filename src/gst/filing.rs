//! Returns that were filed. What a filed return said is kept, so that bills changed or added
//! afterwards go into the next return as amendments.
use super::{returns::Gstr1, supplies::Supply, Figures, Gstr3b, TaxTotals};
use crate::sharing::Cached as _;
use crate::{
    parse_date,
    reports::Period,
    required,
    tables::{ColumnKind as Column, ReportTable},
    Error, Result, Store,
};
use chrono::Days;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

pub(crate) const TABLES: &[&str] = &["gst_filings", "gst_filed_rows"];

pub(crate) fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS gst_filings(
            id INTEGER PRIMARY KEY,
            company_id INTEGER NOT NULL REFERENCES companies(id),
            kind TEXT NOT NULL CHECK(kind IN ('gstr1', 'gstr3b')),
            from_date TEXT NOT NULL,
            to_date TEXT NOT NULL,
            filed_on TEXT NOT NULL,
            arn TEXT NOT NULL,
            contents TEXT NOT NULL,
            registration_id INTEGER NOT NULL DEFAULT 0,
            UNIQUE(company_id, registration_id, kind, from_date)
        );
        CREATE TABLE IF NOT EXISTS gst_filed_rows(
            id INTEGER PRIMARY KEY,
            filing_id INTEGER NOT NULL REFERENCES gst_filings(id),
            key TEXT NOT NULL,
            section TEXT NOT NULL,
            party TEXT NOT NULL,
            value TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS gst_filed_rows_filing ON gst_filed_rows(filing_id);",
    )?;
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Return {
    Gstr1,
    Gstr3b,
}

impl Return {
    pub fn name(self) -> &'static str {
        match self {
            Self::Gstr1 => "gstr1",
            Self::Gstr3b => "gstr3b",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Gstr1 => "GSTR-1",
            Self::Gstr3b => "GSTR-3B",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Filing {
    pub id: i64,
    pub kind: String,
    pub from: String,
    pub to: String,
    pub filed_on: String,
    pub arn: String,
}

/// A document as GSTR-1 lists it: its section, the customer, state or export type it is listed
/// under, and its row.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Listed {
    pub section: String,
    pub party: String,
    pub value: Value,
}

/// A row that corrects one of an earlier return.
#[derive(Debug, Clone)]
pub(super) struct Amendment {
    pub key: String,
    pub row: Listed,
    pub change: Figures,
}

#[derive(Debug, Clone, Default)]
pub(super) struct Amendments {
    pub rows: Vec<Amendment>,
    /// Bills of filed months that were entered later.
    pub late: Vec<Supply>,
}

fn paise(value: &Value) -> i64 {
    (value.as_f64().unwrap_or(0.0) * 100.0).round() as i64
}

/// The figures of a row, less for credit notes.
fn figures(value: &Value) -> Figures {
    let mut sum = Figures::default();
    for item in value["itms"].as_array().into_iter().flatten() {
        let part = item.get("itm_det").unwrap_or(item);
        sum.taxable += paise(&part["txval"]);
        sum.tax.igst += paise(&part["iamt"]);
        sum.tax.cgst += paise(&part["camt"]);
        sum.tax.sgst += paise(&part["samt"]);
        sum.tax.cess += paise(&part["csamt"]);
    }
    if value["ntty"] == "C" {
        let zero = Figures::default();
        return minus(zero, sum);
    }
    sum
}

pub(super) fn minus(a: Figures, b: Figures) -> Figures {
    Figures {
        taxable: a.taxable - b.taxable,
        tax: TaxTotals {
            igst: a.tax.igst - b.tax.igst,
            cgst: a.tax.cgst - b.tax.cgst,
            sgst: a.tax.sgst - b.tax.sgst,
            cess: a.tax.cess - b.tax.cess,
        },
    }
}

/// The same row with nothing in it, for a bill that is gone.
fn emptied(value: &Value) -> Value {
    let mut value = value.clone();
    if value.get("val").is_some() {
        value["val"] = json!(0);
    }
    if let Some(items) = value["itms"].as_array_mut() {
        for item in items {
            let part = if item.get("itm_det").is_some() {
                &mut item["itm_det"]
            } else {
                item
            };
            for key in ["txval", "iamt", "camt", "samt", "csamt"] {
                if part.get(key).is_some() {
                    part[key] = json!(0);
                }
            }
        }
    }
    value
}

const ORIGINALS: [(&str, &str); 4] = [
    ("inum", "oinum"),
    ("idt", "oidt"),
    ("nt_num", "ont_num"),
    ("nt_dt", "ont_dt"),
];

/// A row without what it says about the first one.
fn plain(value: &Value) -> Value {
    let mut value = value.clone();
    if let Some(map) = value.as_object_mut() {
        for (_, original) in ORIGINALS {
            map.remove(original);
        }
    }
    value
}

/// Name the document an amendment corrects by the number it was first filed with.
fn pointing_at(mut value: Value, filed: &Value) -> Value {
    for (own, original) in ORIGINALS {
        if let Some(first) = filed.get(original).or_else(|| filed.get(own)) {
            value[original] = first.clone();
        }
    }
    value
}

fn small_rows(supplies: &[Supply]) -> BTreeMap<String, Listed> {
    let mut months = BTreeMap::<String, Vec<&Supply>>::new();
    for s in supplies {
        months.entry(s.date[..7].to_owned()).or_default().push(s);
    }
    let mut rows = BTreeMap::new();
    for (month, supplies) in months {
        let mut places = BTreeMap::<(String, bool), Vec<Value>>::new();
        for ((place, inter, rate), f) in super::returns::small_sales(supplies.into_iter()) {
            places
                .entry((place.to_owned(), inter))
                .or_default()
                .push(super::returns::small_item(inter, rate, f));
        }
        for ((place, inter), items) in places {
            let kind = if inter { "INTER" } else { "INTRA" };
            rows.insert(
                format!("{month}|{kind}|{place}"),
                Listed {
                    section: "b2cs".into(),
                    party: String::new(),
                    value: json!({
                        "omon": format!("{}{}", &month[5..7], &month[..4]),
                        "sply_ty": kind,
                        "typ": "OE",
                        "pos": place,
                        "itms": items,
                    }),
                },
            );
        }
    }
    rows
}

/// Everything GSTR-1 lists by document or, for small sales, by month and state.
fn listed(supplies: &[Supply]) -> BTreeMap<String, Listed> {
    let mut rows = small_rows(supplies);
    for s in supplies {
        if let Some(row) = s.listed() {
            rows.insert(s.voucher.to_string(), row);
        }
    }
    rows
}

impl Store {
    pub fn gst_filings(&self, company: i64) -> Result<Vec<Filing>> {
        let mut statement = self.conn.prepare_cached(
            "SELECT id, kind, from_date, to_date, filed_on, arn FROM gst_filings
             WHERE company_id = ?1 AND registration_id = ?2 ORDER BY kind, from_date",
        )?;
        let rows = statement.query_map([company, self.current_registration()], |r| {
            Ok(Filing {
                id: r.get(0)?,
                kind: r.get(1)?,
                from: r.get(2)?,
                to: r.get(3)?,
                filed_on: r.get(4)?,
                arn: r.get(5)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn gst_filings_table(&self, company: i64) -> Result<ReportTable> {
        let mut table = ReportTable::new(
            "Filed GST returns",
            &self.gst_name(company)?,
            "",
            &[
                ("Return", Column::Text),
                ("From", Column::Date),
                ("To", Column::Date),
                ("Filed", Column::Date),
                ("ARN", Column::Text),
            ],
        );
        for f in self.gst_filings(company)? {
            let kind = if f.kind == "gstr1" {
                "GSTR-1"
            } else {
                "GSTR-3B"
            };
            table.push(vec![
                kind.into(),
                f.from.into(),
                f.to.into(),
                f.filed_on.into(),
                f.arn.into(),
            ]);
        }
        Ok(table)
    }

    /// The last period filed, and whether another one is the next in line.
    fn last_filed(&self, company: i64, kind: Return) -> Result<Option<Filing>> {
        Ok(self
            .gst_filings(company)?
            .into_iter()
            .rfind(|f| f.kind == kind.name()))
    }

    fn follows(last: &Filing, period: &Period) -> Result<bool> {
        Ok((parse_date(&last.to)? + Days::new(1)).to_string() == period.from)
    }

    pub(super) fn filed_contents(
        &self,
        company: i64,
        kind: Return,
        period: &Period,
    ) -> Result<Option<Value>> {
        let text: Option<String> = self
            .conn
            .read_row(
                "SELECT contents FROM gst_filings
                 WHERE company_id = ?1 AND kind = ?2 AND from_date = ?3 AND to_date = ?4
                   AND registration_id = ?5",
                params![
                    company,
                    kind.name(),
                    period.from,
                    period.to,
                    self.current_registration()
                ],
                |r| r.get(0),
            )
            .optional()?;
        Ok(match text {
            Some(text) => Some(
                serde_json::from_str(&text)
                    .map_err(|_| Error::Validation("The filed return cannot be read".into()))?,
            ),
            None => None,
        })
    }

    /// What the filed GSTR-1 returns said last about each document.
    fn filed_rows(&self, company: i64) -> Result<BTreeMap<String, Listed>> {
        let mut statement = self.conn.prepare_cached(
            "SELECT r.key, r.section, r.party, r.value FROM gst_filed_rows r
             JOIN gst_filings f ON f.id = r.filing_id WHERE f.company_id = ?1 AND f.registration_id = ?2
             ORDER BY f.from_date, r.id",
        )?;
        let mut rows = statement.query([company, self.current_registration()])?;
        let mut filed = BTreeMap::new();
        while let Some(r) = rows.next()? {
            let text: String = r.get(3)?;
            filed.insert(
                r.get(0)?,
                Listed {
                    section: r.get(1)?,
                    party: r.get(2)?,
                    value: serde_json::from_str(&text)
                        .map_err(|_| Error::Validation("A filed row cannot be read".into()))?,
                },
            );
        }
        Ok(filed)
    }

    /// Changes to bills of filed months, for the return that comes next.
    pub(super) fn gst_amendments(&self, company: i64, period: &Period) -> Result<Amendments> {
        let mut out = Amendments::default();
        let filings = self.gst_filings(company)?;
        let mut ours = filings.iter().filter(|f| f.kind == "gstr1");
        let (Some(first), Some(last)) = (ours.next(), filings.iter().rfind(|f| f.kind == "gstr1"))
        else {
            return Ok(out);
        };
        if !Self::follows(last, period)? {
            return Ok(out);
        }
        let filed = self.filed_rows(company)?;
        let mut supplies = self.gst_supplies(company, &first.from, &last.to)?;
        supplies.retain(|s| s.outward);
        let now = listed(&supplies);
        let mut add = |key: &str, filed: &Listed, value: Value| {
            out.rows.push(Amendment {
                key: key.to_owned(),
                change: minus(figures(&value), figures(&filed.value)),
                row: Listed {
                    section: filed.section.clone(),
                    party: filed.party.clone(),
                    value: pointing_at(value, &filed.value),
                },
            });
        };
        let mut moved = Vec::new();
        for (key, before) in &filed {
            match now.get(key) {
                Some(after) if after.section == before.section => {
                    if after.party != before.party || after.value != plain(&before.value) {
                        let base = Listed {
                            party: after.party.clone(),
                            ..before.clone()
                        };
                        add(key, &base, after.value.clone());
                    }
                }
                after => {
                    let gone = emptied(&plain(&before.value));
                    if gone != plain(&before.value) {
                        add(key, before, gone);
                    }
                    if after.is_some() {
                        moved.push(key.clone());
                    }
                }
            }
        }
        for (key, row) in &now {
            if filed.contains_key(key) {
                continue;
            }
            // Small sales of a state that month had none of.
            if row.section == "b2cs" {
                add(
                    key,
                    &Listed {
                        value: emptied(&row.value),
                        ..row.clone()
                    },
                    row.value.clone(),
                );
            }
        }
        out.late = supplies
            .into_iter()
            .filter(|s| {
                let key = s.voucher.to_string();
                now.contains_key(&key) && (!filed.contains_key(&key) || moved.contains(&key))
            })
            .collect();
        Ok(out)
    }

    /// Record that a month's return was filed, with what it said.
    pub fn record_filing(
        &mut self,
        company: i64,
        kind: Return,
        period: &Period,
        filed_on: &str,
        arn: &str,
    ) -> Result<i64> {
        let arn = required(arn, "ARN")?;
        let filed_on = parse_date(filed_on)?.to_string();
        if filed_on <= period.to {
            return Err(Error::Validation(
                "A return is filed after its month has ended".into(),
            ));
        }
        if let Some(last) = self.last_filed(company, kind)? {
            if !Self::follows(&last, period)? {
                return Err(Error::Validation(format!(
                    "{} is recorded as filed up to {}. Record the next month first",
                    kind.label(),
                    last.to
                )));
            }
        }
        let mut rows = BTreeMap::new();
        let contents = match kind {
            Return::Gstr1 => {
                let figures: Gstr1 = self.gstr1(company, period)?;
                let mut supplies = self.gst_supplies(company, &period.from, &period.to)?;
                supplies.retain(|s| s.outward);
                rows = listed(&supplies);
                let changes = self.gst_amendments(company, period)?;
                for change in changes.rows {
                    rows.insert(change.key, change.row);
                }
                for s in changes.late {
                    if let Some(row) = s.listed() {
                        rows.insert(s.voucher.to_string(), row);
                    }
                }
                figures.portal_json()?
            }
            Return::Gstr3b => self.gstr3b(company, period)?.saved(),
        };
        let registration = self.current_registration();
        let tx = self.conn.transaction()?;
        tx.change(
            "INSERT INTO gst_filings(company_id, kind, from_date, to_date, filed_on, arn, contents, registration_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                company,
                kind.name(),
                period.from,
                period.to,
                filed_on,
                arn,
                contents.to_string(),
                registration
            ],
        )?;
        let id = tx.last_insert_rowid();
        for (key, row) in rows {
            tx.change(
                "INSERT INTO gst_filed_rows(filing_id, key, section, party, value) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![id, key, row.section, row.party, row.value.to_string()],
            )?;
        }
        tx.commit()?;
        Ok(id)
    }

    /// Take back the last record of a filed return, when it was a mistake.
    pub fn undo_filing(&mut self, company: i64, kind: Return) -> Result<String> {
        let last = self.last_filed(company, kind)?.ok_or_else(|| {
            Error::Validation(format!("No {} is recorded as filed", kind.label()))
        })?;
        let tx = self.conn.transaction()?;
        tx.change("DELETE FROM gst_filed_rows WHERE filing_id = ?1", [last.id])?;
        tx.change("DELETE FROM gst_filings WHERE id = ?1", [last.id])?;
        tx.commit()?;
        Ok(last.from[..7].to_owned())
    }

    /// Filed GSTR-3B figures by the first day of their period.
    pub(super) fn filed_summaries(&self, company: i64) -> Result<Vec<(Period, Gstr3b)>> {
        let mut filed = Vec::new();
        for f in self.gst_filings(company)? {
            if f.kind != "gstr3b" {
                continue;
            }
            let period = Period::new(&f.from, &f.to)?;
            if let Some(value) = self.filed_contents(company, Return::Gstr3b, &period)? {
                filed.push((period, Gstr3b::restored(&value)));
            }
        }
        Ok(filed)
    }

    /// Changes since the GSTR-3B returns were filed, for the one that comes next.
    pub(super) fn summary_changes(
        &self,
        company: i64,
        period: &Period,
        filed: &[(Period, Gstr3b)],
    ) -> Result<Option<Gstr3b>> {
        let Some((last, _)) = filed.last() else {
            return Ok(None);
        };
        if (parse_date(&last.to)? + Days::new(1)).to_string() != period.from {
            return Ok(None);
        }
        let mut sum = Gstr3b::default();
        for (month, said) in filed {
            sum.combine(&self.month_figures(company, month)?, 1);
            sum.combine(said, -1);
        }
        Ok(Some(sum))
    }
}

/// Amended rows in the layout of the portal: by section and customer.
pub(super) fn amended_sections(rows: &[Amendment]) -> Map<String, Value> {
    let mut out = Map::new();
    for (section, name, party, list) in [
        ("b2b", "b2ba", "ctin", "inv"),
        ("b2cl", "b2cla", "pos", "inv"),
        ("exp", "expa", "exp_typ", "inv"),
        ("cdnr", "cdnra", "ctin", "nt"),
        ("cdnur", "cdnura", "", ""),
        ("b2cs", "b2csa", "", ""),
    ] {
        let mut groups = BTreeMap::<&str, Vec<Value>>::new();
        for change in rows.iter().filter(|c| c.row.section == section) {
            groups
                .entry(&change.row.party)
                .or_default()
                .push(change.row.value.clone());
        }
        let value: Vec<Value> = if party.is_empty() {
            groups.into_values().flatten().collect()
        } else {
            groups
                .into_iter()
                .map(|(who, rows)| json!({ party: who, list: rows }))
                .collect()
        };
        if !value.is_empty() {
            out.insert(name.into(), Value::Array(value));
        }
    }
    out
}
