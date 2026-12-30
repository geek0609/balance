//! The portal's Invoice Management System: the documents suppliers have
//! reported, what the books say about them, and the answers to send back.
use super::{portal::plain_number, supplies::Supply};
use crate::sharing::Cached as _;
use crate::{
    reports::Period,
    tables::{Cell, ColumnKind::*, ReportTable, RowStyle},
    Error, Result, Store,
};
use rusqlite::{params, Connection};
use serde_json::{json, Map, Value};
use std::collections::HashMap;

pub(crate) const TABLES: &[&str] = &["ims_records"];

/// The most records the portal takes in one file.
const FILE_LIMIT: usize = 10_000;

pub(crate) fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS ims_records(
            id INTEGER PRIMARY KEY,
            company_id INTEGER NOT NULL REFERENCES companies(id),
            registration INTEGER NOT NULL,
            section TEXT NOT NULL,
            supplier TEXT NOT NULL,
            number TEXT NOT NULL,
            period TEXT NOT NULL,
            source TEXT NOT NULL,
            data TEXT NOT NULL,
            portal_action TEXT NOT NULL CHECK(portal_action IN ('A', 'R', 'P', 'N')),
            action TEXT CHECK(action IN ('A', 'R', 'P', 'N')),
            remark TEXT NOT NULL DEFAULT '',
            reduce INTEGER CHECK(reduce IN (0, 1)),
            igst INTEGER, cgst INTEGER, sgst INTEGER, cess INTEGER,
            UNIQUE(company_id, registration, section, supplier, number, period, source));",
    )?;
    Ok(())
}

/// Sections of the portal's file, with what they are called.
const SECTIONS: &[(&str, &str)] = &[
    ("b2b", "Invoice"),
    ("b2ba", "Changed invoice"),
    ("b2bdn", "Debit note"),
    ("b2bdna", "Changed debit note"),
    ("b2bcn", "Credit note"),
    ("b2bcna", "Changed credit note"),
    ("ecom", "Through an e-commerce site"),
    ("ecoma", "Changed, through an e-commerce site"),
];

/// Sections where the answer says whether credit goes back.
const WITH_CREDIT: &[&str] = &["b2ba", "b2bdna", "b2bcn", "b2bcna", "ecoma"];

/// What a record keeps in the file sent back.
const SENT_BACK: &[&str] = &[
    "stin", "inum", "oinum", "oidt", "nt_num", "ont_num", "ont_dt", "inv_typ", "srcform", "rtnprd",
    "idt", "nt_dt", "val", "pos", "txval", "iamt", "camt", "samt", "cess",
];

pub fn action_name(code: &str) -> &'static str {
    match code {
        "A" => "Accepted",
        "R" => "Rejected",
        "P" => "Pending",
        _ => "No action",
    }
}

/// What to answer for some records.
#[derive(Debug, Clone, Default)]
pub struct ImsAnswer {
    /// "A", "R", "P" or "N".
    pub action: String,
    pub remark: String,
    /// Whether accepting a credit note or a lower amount gives credit back.
    pub reduce: Option<bool>,
    /// IGST, CGST, SGST and cess to give back, when not all of it.
    pub amounts: Option<[i64; 4]>,
}

struct Record {
    id: i64,
    section: String,
    supplier: String,
    number: String,
    data: Value,
    portal: String,
    answer: Option<String>,
    remark: String,
    reduce: Option<bool>,
    amounts: [Option<i64>; 4],
}

impl Record {
    fn money(&self, key: &str) -> i64 {
        (self.data[key].as_f64().unwrap_or(0.0) * 100.0).round() as i64
    }
    fn tax(&self) -> i64 {
        ["iamt", "camt", "samt", "cess"]
            .iter()
            .map(|key| self.money(key))
            .sum()
    }
    fn date(&self) -> String {
        let text = self.data["idt"]
            .as_str()
            .or_else(|| self.data["nt_dt"].as_str())
            .unwrap_or_default();
        let mut parts: Vec<&str> = text.split('-').collect();
        parts.reverse();
        parts.join("-")
    }
    fn held_back(&self) -> bool {
        self.data["ispendactblocked"] == "Y"
    }
    fn label(&self) -> &'static str {
        SECTIONS
            .iter()
            .find(|(key, _)| *key == self.section)
            .map_or("", |(_, name)| name)
    }
    /// The answer differs from what the portal has.
    fn changed(&self) -> bool {
        self.answer
            .as_ref()
            .is_some_and(|answer| *answer != self.portal)
    }
}

/// The part of a portal file that holds the sections, however it is wrapped.
fn sections(value: &Value) -> Option<&Map<String, Value>> {
    let object = value.as_object()?;
    if SECTIONS
        .iter()
        .any(|(key, _)| object.get(*key).is_some_and(Value::is_array))
    {
        return Some(object);
    }
    object.values().find_map(sections)
}

fn receiver(value: &Value) -> Option<String> {
    let object = value.as_object()?;
    ["rtin", "gstin"]
        .iter()
        .find_map(|key| {
            object
                .get(*key)?
                .as_str()
                .map(|text| text.trim().to_uppercase())
        })
        .or_else(|| object.values().find_map(receiver))
}

/// What the books say about a record.
struct Finding {
    result: &'static str,
    remark: String,
    voucher: Option<i64>,
    party: String,
}

impl Store {
    /// Take in the file downloaded from the IMS dashboard. It replaces what
    /// was there unless `add`; answers stay for documents that did not change.
    pub fn load_ims(&mut self, company: i64, file: &[u8], add: bool) -> Result<(usize, usize)> {
        let bad = |why: &str| Error::Validation(format!("This is not an IMS file: {why}"));
        let root: Value =
            serde_json::from_slice(file.strip_prefix(b"\xef\xbb\xbf").unwrap_or(file))
                .map_err(|error| bad(&error.to_string()))?;
        let own = self.gst_profile(company)?.tax_id.trim().to_uppercase();
        if let Some(theirs) = receiver(&root) {
            if !theirs.is_empty() && !own.is_empty() && theirs != own {
                return Err(Error::Validation(format!(
                    "This file is for {theirs}, not for this company"
                )));
            }
        }
        let found = sections(&root).ok_or_else(|| bad("it has no documents"))?;
        let registration = self.current_registration();
        let tx = self.conn.transaction()?;
        let mut old = HashMap::new();
        for record in records(&tx, company, registration)? {
            let key = (
                record.section.clone(),
                record.supplier.clone(),
                record.number.clone(),
                text(&record.data, "rtnprd"),
                text(&record.data, "srcform"),
            );
            old.insert(key, record);
        }
        if !add {
            tx.change(
                "DELETE FROM ims_records WHERE company_id = ?1 AND registration = ?2",
                params![company, registration],
            )?;
        }
        let (mut count, mut dropped) = (0, 0);
        for (section, _) in SECTIONS {
            for data in found
                .get(*section)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let supplier = text(data, "stin").to_uppercase();
                let number = Some(text(data, "inum"))
                    .filter(|number| !number.is_empty())
                    .unwrap_or_else(|| text(data, "nt_num"));
                if supplier.is_empty() || number.is_empty() {
                    return Err(bad("a document has no supplier (stin) or number"));
                }
                let portal = match text(data, "action").as_str() {
                    "" => "N".to_owned(),
                    code @ ("A" | "R" | "P" | "N") => code.to_owned(),
                    other => return Err(bad(&format!("{number} has the action {other}"))),
                };
                let (period, source) = (text(data, "rtnprd"), text(data, "srcform"));
                let key = (
                    (*section).to_owned(),
                    supplier.clone(),
                    number.clone(),
                    period.clone(),
                    source.clone(),
                );
                let same = |old: &&Record| {
                    ["val", "txval", "iamt", "camt", "samt", "cess"]
                        .iter()
                        .all(|key| {
                            old.money(key)
                                == (data[*key].as_f64().unwrap_or(0.0) * 100.0).round() as i64
                        })
                };
                let earlier = old.get(&key).filter(|old| old.answer.is_some());
                let kept = earlier.filter(same);
                dropped += usize::from(earlier.is_some() && kept.is_none());
                tx.change(
                    "DELETE FROM ims_records WHERE company_id = ?1 AND registration = ?2 AND section = ?3
                     AND supplier = ?4 AND number = ?5 AND period = ?6 AND source = ?7",
                    params![company, registration, section, supplier, number, period, source],
                )?;
                tx.change(
                    "INSERT INTO ims_records(company_id, registration, section, supplier,
                        number, period, source, data, portal_action, action, remark, reduce,
                        igst, cgst, sgst, cess)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
                    params![
                        company,
                        registration,
                        section,
                        supplier,
                        number,
                        period,
                        source,
                        data.to_string(),
                        portal,
                        kept.and_then(|old| old.answer.clone()),
                        kept.map_or("", |old| old.remark.as_str()),
                        kept.and_then(|old| old.reduce),
                        kept.and_then(|old| old.amounts[0]),
                        kept.and_then(|old| old.amounts[1]),
                        kept.and_then(|old| old.amounts[2]),
                        kept.and_then(|old| old.amounts[3]),
                    ],
                )?;
                count += 1;
            }
        }
        tx.commit()?;
        Ok((count, dropped))
    }

    /// Look the records up in the books, whatever their date.
    fn ims_findings(&self, company: i64, records: &[Record]) -> Result<Vec<Finding>> {
        let supplies: Vec<Supply> = self
            .gst_supplies(company, "0001-01-01", "9999-12-31")?
            .into_iter()
            .filter(|s| !s.outward && !s.gstin.is_empty())
            .collect();
        let theirs = |s: &Supply| {
            plain_number(if s.supplier_number.is_empty() {
                &s.number
            } else {
                &s.supplier_number
            })
        };
        let mut by_number: HashMap<(&str, String), Vec<&Supply>> = HashMap::new();
        let mut by_party: HashMap<&str, Vec<&Supply>> = HashMap::new();
        for s in &supplies {
            by_number.entry((&s.gstin, theirs(s))).or_default().push(s);
            by_party.entry(&s.gstin).or_default().push(s);
        }
        Ok(records
            .iter()
            .map(|r| {
                let credit = r.section.starts_with("b2bcn");
                let note = credit || r.section.starts_with("b2bdn");
                let date = r.date();
                let fits = |s: &&&Supply| s.note == note && (s.sign < 0) == credit;
                let party = by_party.get(r.supplier.as_str());
                let exact = by_number
                    .get(&(r.supplier.as_str(), plain_number(&r.number)))
                    .into_iter()
                    .flatten()
                    .filter(fits)
                    // Suppliers start their numbers again every year.
                    .min_by_key(|s| s.date.get(..7) != date.get(..7));
                let (taxable, tax) = (r.money("txval"), r.tax());
                let near = |a: i64, b: i64| (a.abs() - b.abs()).abs() <= 100;
                let found = exact.or_else(|| {
                    party.into_iter().flatten().filter(fits).find(|s| {
                        tax != 0
                            && s.date.get(..7) == date.get(..7)
                            && near(s.taxable(), taxable)
                            && near(s.tax().total(), tax)
                    })
                });
                let name = party
                    .and_then(|list| list.first())
                    .map_or_else(String::new, |s| s.party.clone());
                let Some(s) = found else {
                    return Finding {
                        result: "Not in the books",
                        remark: String::new(),
                        voucher: None,
                        party: name,
                    };
                };
                let mut remarks = Vec::new();
                if exact.is_none() {
                    remarks.push(format!(
                        "Number in the books is {}",
                        if s.supplier_number.is_empty() {
                            &s.number
                        } else {
                            &s.supplier_number
                        }
                    ));
                }
                if !near(s.taxable(), taxable) {
                    remarks.push("Taxable value differs".into());
                }
                if !near(s.tax().total(), tax) {
                    remarks.push("Tax differs".into());
                } else if !near(s.tax().igst, r.money("iamt")) {
                    remarks.push("IGST is recorded as CGST and SGST, or the other way".into());
                }
                Finding {
                    result: if remarks.is_empty() {
                        "Matched"
                    } else {
                        "Different"
                    },
                    remark: remarks.join(". "),
                    voucher: Some(s.voucher),
                    party: name,
                }
            })
            .collect())
    }

    /// The loaded documents with what the books say and the answer given.
    /// `only` keeps one result such as "Matched", or "Open" for those without an answer.
    pub fn ims_table(&self, company: i64, only: Option<&str>) -> Result<ReportTable> {
        let records = records(&self.conn, company, self.current_registration())?;
        let findings = self.ims_findings(company, &records)?;
        let mut table = ReportTable::new(
            "Suppliers' documents on the portal (IMS)",
            &self.gst_name(company)?,
            "",
            &[
                ("Id", Count),
                ("Result", Text),
                ("Kind", Text),
                ("Supplier", Text),
                ("GSTIN", Text),
                ("Number", Text),
                ("Date", Date),
                ("Taxable", Money),
                ("Tax", Money),
                ("On the portal", Text),
                ("Answer", Text),
                ("Remarks", Text),
                ("Voucher", Count),
            ],
        );
        table.indian_digits = true;
        let (mut counts, mut waiting) = ([0_usize; 3], 0);
        for (r, f) in records.iter().zip(findings) {
            let at = ["Matched", "Different", "Not in the books"]
                .iter()
                .position(|name| *name == f.result)
                .unwrap_or(0);
            counts[at] += 1;
            waiting += usize::from(r.changed());
            let open = r.answer.is_none() && r.portal == "N";
            if only.is_some_and(|only| {
                if only == "Open" {
                    !open
                } else {
                    only != f.result
                }
            }) {
                continue;
            }
            let mut remarks: Vec<&str> = Vec::new();
            for text in [f.remark.as_str(), r.remark.as_str()] {
                if !text.is_empty() {
                    remarks.push(text);
                }
            }
            if r.held_back() {
                remarks.push("Cannot be kept pending");
            }
            table.push_styled(
                vec![
                    r.id.into(),
                    f.result.into(),
                    r.label().into(),
                    f.party.into(),
                    r.supplier.clone().into(),
                    r.number.clone().into(),
                    r.date().into(),
                    r.money("txval").into(),
                    r.tax().into(),
                    action_name(&r.portal).into(),
                    r.answer
                        .as_deref()
                        .map_or(Cell::Empty, |code| action_name(code).into()),
                    remarks.join(". ").into(),
                    f.voucher.into(),
                ],
                RowStyle::Normal,
                0,
                f.voucher,
            );
        }
        table.notes.push(format!(
            "{} matched, {} different, {} not in the books. {waiting} answers to send. What gets no answer counts as accepted.",
            counts[0], counts[1], counts[2]
        ));
        Ok(table)
    }

    /// Answer some of the loaded documents, or all that match the books.
    pub fn answer_ims(
        &mut self,
        company: i64,
        ids: Option<&[i64]>,
        answer: &ImsAnswer,
    ) -> Result<usize> {
        let all = records(&self.conn, company, self.current_registration())?;
        let chosen: Vec<&Record> = match ids {
            Some(ids) => ids
                .iter()
                .map(|id| {
                    all.iter().find(|r| r.id == *id).ok_or_else(|| {
                        Error::Validation(format!("There is no document {id} in the list"))
                    })
                })
                .collect::<Result<_>>()?,
            None => {
                let findings = self.ims_findings(company, &all)?;
                all.iter()
                    .zip(findings)
                    .filter(|(r, f)| f.result == "Matched" && r.answer.is_none() && r.portal == "N")
                    .map(|(r, _)| r)
                    .collect()
            }
        };
        let remark = answer.remark.trim();
        if matches!(answer.action.as_str(), "R" | "P") && remark.is_empty() {
            return Err(Error::Validation(
                "Say why with --remark. The supplier sees it".into(),
            ));
        }
        if remark.chars().count() > 250 {
            return Err(Error::Validation(
                "The portal takes remarks of up to 250 letters".into(),
            ));
        }
        for r in &chosen {
            if answer.action == "P" && r.held_back() {
                return Err(Error::Validation(format!(
                    "The portal does not let {} be kept pending",
                    r.number
                )));
            }
            let credit = answer.reduce.is_some() || answer.amounts.is_some();
            if credit && (answer.action != "A" || !WITH_CREDIT.contains(&r.section.as_str())) {
                return Err(Error::Validation(format!(
                    "Credit to give back is only for accepted credit notes and changed documents, not for {}",
                    r.number
                )));
            }
            if let Some(amounts) = answer.amounts {
                let limits = ["iamt", "camt", "samt", "cess"].map(|key| r.money(key).abs());
                if amounts
                    .iter()
                    .zip(limits)
                    .any(|(a, limit)| *a < 0 || *a > limit)
                {
                    return Err(Error::Validation(format!(
                        "The credit to give back is more than the tax on {}",
                        r.number
                    )));
                }
            }
        }
        let tx = self.conn.transaction()?;
        for r in &chosen {
            // Credit taken on the invoice goes back with an accepted credit note.
            let reduce = answer
                .reduce
                .or(answer.amounts.map(|_| true))
                .or((answer.action == "A" && r.section.starts_with("b2bcn")).then_some(true));
            let amount = |at: usize| {
                answer
                    .amounts
                    .filter(|_| reduce == Some(true))
                    .map(|amounts| amounts[at])
            };
            tx.change(
                "UPDATE ims_records SET action = ?2, remark = ?3, reduce = ?4,
                    igst = ?5, cgst = ?6, sgst = ?7, cess = ?8 WHERE id = ?1",
                params![
                    r.id,
                    answer.action,
                    remark,
                    reduce,
                    amount(0),
                    amount(1),
                    amount(2),
                    amount(3)
                ],
            )?;
        }
        tx.commit()?;
        Ok(chosen.len())
    }

    /// The file to upload to the IMS dashboard with the answers that are new.
    pub fn ims_file(&self, company: i64, part: usize) -> Result<Value> {
        let own = self.gst_profile(company)?.tax_id.trim().to_uppercase();
        if own.is_empty() {
            return Err(Error::Validation("The company has no GSTIN".into()));
        }
        let all: Vec<Record> = records(&self.conn, company, self.current_registration())?
            .into_iter()
            .filter(Record::changed)
            .collect();
        if all.is_empty() {
            return Err(Error::Validation(
                "There are no answers to send. Give them with gst ims-answer".into(),
            ));
        }
        let parts = all.len().div_ceil(FILE_LIMIT);
        if part == 0 || part > parts {
            return Err(Error::Validation(format!(
                "{} answers need {parts} files of {FILE_LIMIT}. Give --part 1 to {parts}",
                all.len()
            )));
        }
        let mut data = Map::new();
        for r in all.iter().skip((part - 1) * FILE_LIMIT).take(FILE_LIMIT) {
            let mut out = Map::new();
            for key in SENT_BACK {
                if let Some(value) = r.data.get(*key) {
                    out.insert((*key).into(), value.clone());
                }
            }
            out.insert("action".into(), json!(r.answer));
            out.insert("prev_status".into(), json!(r.portal));
            if !r.remark.is_empty() {
                out.insert("remarks".into(), json!(r.remark));
            }
            if let Some(reduce) = r.reduce {
                out.insert("itcRedReq".into(), json!(if reduce { "Y" } else { "N" }));
            }
            for (key, amount) in ["declIgst", "declCgst", "declSgst", "declCess"]
                .iter()
                .zip(r.amounts)
            {
                if let Some(amount) = amount {
                    out.insert((*key).into(), json!(amount as f64 / 100.0));
                }
            }
            data.entry(r.section.clone())
                .or_insert_with(|| json!([]))
                .as_array_mut()
                .expect("a list")
                .push(out.into());
        }
        Ok(json!({"rtin": own, "reqtyp": "SAVE", "invdata": data}))
    }

    /// Bills in the period that no supplier has reported on the portal.
    pub fn ims_missing_table(&self, company: i64, period: &Period) -> Result<ReportTable> {
        let records = records(&self.conn, company, self.current_registration())?;
        let known: std::collections::HashSet<i64> = self
            .ims_findings(company, &records)?
            .into_iter()
            .filter_map(|f| f.voucher)
            .collect();
        let mut table = ReportTable::new(
            "Purchases not on the portal (IMS)",
            &self.gst_name(company)?,
            &period.label(),
            &[
                ("Date", Date),
                ("Supplier", Text),
                ("GSTIN", Text),
                ("Number", Text),
                ("Taxable", Money),
                ("Tax", Money),
                ("Voucher", Count),
            ],
        );
        table.indian_digits = true;
        for s in self.gst_supplies(company, &period.from, &period.to)? {
            if s.outward || s.gstin.is_empty() || known.contains(&s.voucher) {
                continue;
            }
            table.push_styled(
                vec![
                    s.date.clone().into(),
                    s.party.clone().into(),
                    s.gstin.clone().into(),
                    if s.supplier_number.is_empty() {
                        s.number.clone()
                    } else {
                        s.supplier_number.clone()
                    }
                    .into(),
                    (s.taxable() * s.sign).into(),
                    (s.tax().total() * s.sign).into(),
                    s.voucher.into(),
                ],
                RowStyle::Normal,
                0,
                Some(s.voucher),
            );
        }
        table.notes.push("The portal's list leaves out documents of periods that are already filed. Ask these suppliers to report theirs, or the credit is lost.".into());
        Ok(table)
    }
}

fn text(value: &Value, key: &str) -> String {
    match &value[key] {
        Value::String(text) => text.trim().to_owned(),
        Value::Number(number) => number.to_string(),
        _ => String::new(),
    }
}

fn records(conn: &Connection, company: i64, registration: i64) -> Result<Vec<Record>> {
    let mut statement = conn.prepare_cached(
        "SELECT id, section, supplier, number, data, portal_action, action, remark, reduce,
                igst, cgst, sgst, cess
         FROM ims_records WHERE company_id = ?1 AND registration = ?2 ORDER BY id",
    )?;
    let rows = statement.query_map(params![company, registration], |r| {
        Ok(Record {
            id: r.get(0)?,
            section: r.get(1)?,
            supplier: r.get(2)?,
            number: r.get(3)?,
            data: serde_json::from_str(&r.get::<_, String>(4)?).unwrap_or(Value::Null),
            portal: r.get(5)?,
            answer: r.get(6)?,
            remark: r.get(7)?,
            reduce: r.get(8)?,
            amounts: [r.get(9)?, r.get(10)?, r.get(11)?, r.get(12)?],
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}
