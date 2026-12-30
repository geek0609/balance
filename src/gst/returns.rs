//! GSTR-1 and GSTR-3B figures, tables and upload files.
use super::{
    filing::{Listed, Return},
    rates::*,
    supplies::Supply,
    GstLine, TaxTotals,
};
use crate::sharing::Cached as _;
use crate::{
    reports::Period,
    tables::{Cell, ColumnKind::*, ReportTable, RowStyle},
    Error, Result, Store,
};
use rusqlite::OptionalExtension as _;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};

/// Taxable value and tax, signed so that credit notes reduce them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Figures {
    pub taxable: i64,
    pub tax: TaxTotals,
}

impl Figures {
    pub(super) fn add(&mut self, line: &GstLine, sign: i64) {
        self.taxable += line.taxable * sign;
        self.tax.igst += line.igst * sign;
        self.tax.cgst += line.cgst * sign;
        self.tax.sgst += line.sgst * sign;
        self.tax.cess += line.cess * sign;
    }
    fn is_zero(self) -> bool {
        self == Self::default()
    }
    fn cells(self) -> [Cell; 5] {
        [
            self.taxable.into(),
            self.tax.igst.into(),
            self.tax.cgst.into(),
            self.tax.sgst.into(),
            self.tax.cess.into(),
        ]
    }
}

/// Where a document goes in GSTR-1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Section {
    Registered,
    LargeConsumer,
    Export,
    Consumer,
    RegisteredNote,
    ConsumerNote,
}

impl Section {
    pub const ALL: [Self; 6] = [
        Self::Registered,
        Self::LargeConsumer,
        Self::Export,
        Self::Consumer,
        Self::RegisteredNote,
        Self::ConsumerNote,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Self::Registered => "4, 6B  Registered customers (B2B)",
            Self::LargeConsumer => "5  Large interstate, unregistered (B2CL)",
            Self::Export => "6A  Exports",
            Self::Consumer => "7  Other unregistered (B2CS)",
            Self::RegisteredNote => "9B  Notes to registered customers (CDNR)",
            Self::ConsumerNote => "9B  Notes on large and export invoices (CDNUR)",
        }
    }
}

impl Supply {
    pub fn section(&self) -> Section {
        // The limit came down from 2.5 lakh in August 2024.
        let limit = if self.date.as_str() < "2024-08-01" {
            25_000_000
        } else {
            10_000_000
        };
        let large = |total: i64| self.interstate && !self.abroad && total > limit;
        match (self.note, self.gstin.is_empty()) {
            _ if self.abroad && self.note => Section::ConsumerNote,
            _ if self.abroad => Section::Export,
            (false, false) => Section::Registered,
            (true, false) => Section::RegisteredNote,
            (false, true) if large(self.total) => Section::LargeConsumer,
            (true, true) if large(self.original_total) => Section::ConsumerNote,
            _ => Section::Consumer,
        }
    }

    fn taxed(&self) -> impl Iterator<Item = &GstLine> {
        self.lines.iter().filter(|l| l.taxability == "Taxable")
    }

    /// Taxed value of the document by rate.
    fn by_rate(&self, sign: i64) -> BTreeMap<i64, Figures> {
        let mut rates: BTreeMap<i64, Figures> = BTreeMap::new();
        for line in self.taxed() {
            rates.entry(line.rate).or_default().add(line, sign);
        }
        rates
    }
}

fn rupees(hundredths: i64) -> Value {
    json!(hundredths as f64 / 100.0)
}

fn percent(rate: i64) -> Value {
    if rate % 1000 == 0 {
        json!(rate / 1000)
    } else {
        json!(rate as f64 / 1000.0)
    }
}

fn portal_date(date: &str) -> String {
    let mut parts: Vec<&str> = date.split('-').collect();
    parts.reverse();
    parts.join("-")
}

fn items(supply: &Supply) -> Value {
    supply
        .by_rate(1)
        .iter()
        .enumerate()
        .map(|(index, (rate, f))| {
            let mut detail = json!({ "txval": rupees(f.taxable), "rt": percent(*rate) });
            if supply.interstate {
                detail["iamt"] = rupees(f.tax.igst);
            } else {
                detail["camt"] = rupees(f.tax.cgst);
                detail["samt"] = rupees(f.tax.sgst);
            }
            detail["csamt"] = rupees(f.tax.cess);
            json!({ "num": index + 1, "itm_det": detail })
        })
        .collect()
}

type SmallKey<'a> = (&'a str, bool, i64);

/// Small sales to consumers by state, whether interstate, and rate.
pub(super) fn small_sales<'a>(
    supplies: impl Iterator<Item = &'a Supply>,
) -> BTreeMap<SmallKey<'a>, Figures> {
    let mut small: BTreeMap<SmallKey<'a>, Figures> = BTreeMap::new();
    for s in supplies.filter(|s| s.section() == Section::Consumer) {
        for line in s.taxed() {
            small
                .entry((&s.pos, s.interstate, line.rate))
                .or_default()
                .add(line, s.sign);
        }
    }
    small
}

pub(super) fn small_item(inter: bool, rate: i64, f: Figures) -> Value {
    let mut row = json!({ "rt": percent(rate), "txval": rupees(f.taxable) });
    if inter {
        row["iamt"] = rupees(f.tax.igst);
    } else {
        row["camt"] = rupees(f.tax.cgst);
        row["samt"] = rupees(f.tax.sgst);
    }
    row["csamt"] = rupees(f.tax.cess);
    row
}

impl Supply {
    /// The document as the portal lists it. Small sales are only listed by state.
    pub(super) fn listed(&self) -> Option<Listed> {
        self.taxed().next()?;
        let row = |section: &str, party: &str, value: Value| {
            Some(Listed {
                section: section.into(),
                party: party.into(),
                value,
            })
        };
        let invoice = || {
            json!({
                "inum": self.number,
                "idt": portal_date(&self.date),
                "val": rupees(self.total),
                "itms": items(self),
            })
        };
        let note = || {
            json!({
                "ntty": if self.sign < 0 { "C" } else { "D" },
                "nt_num": self.number,
                "nt_dt": portal_date(&self.date),
                "val": rupees(self.total),
                "pos": self.pos,
                "itms": items(self),
            })
        };
        let registered = |mut value: Value| {
            value["pos"] = json!(self.pos);
            value["rchrg"] = json!(if self.reverse_charge { "Y" } else { "N" });
            value["inv_typ"] = json!(invoice_type(self));
            value
        };
        let paid = self.tax().igst != 0;
        match self.section() {
            Section::Consumer => None,
            Section::Registered => row("b2b", &self.gstin, registered(invoice())),
            Section::RegisteredNote => row("cdnr", &self.gstin, registered(note())),
            Section::LargeConsumer => row("b2cl", &self.pos, invoice()),
            Section::Export => {
                let mut value = invoice();
                value["itms"] = self
                    .by_rate(1)
                    .iter()
                    .map(|(rate, f)| {
                        json!({
                            "txval": rupees(f.taxable),
                            "rt": percent(if paid { *rate } else { 0 }),
                            "iamt": rupees(f.tax.igst),
                            "csamt": rupees(f.tax.cess),
                        })
                    })
                    .collect();
                row("exp", if paid { "WPAY" } else { "WOPAY" }, value)
            }
            Section::ConsumerNote => {
                let mut value = note();
                value["typ"] = json!(match (self.abroad, paid) {
                    (true, true) => "EXPWP",
                    (true, false) => "EXPWOP",
                    _ => "B2CL",
                });
                if self.abroad {
                    if let Some(object) = value.as_object_mut() {
                        object.remove("pos");
                    }
                }
                row("cdnur", "", value)
            }
        }
    }
}

fn invoice_type(supply: &Supply) -> &'static str {
    let kind = supply.registration.to_lowercase();
    if supply.sez() {
        if supply.tax().igst == 0 {
            "SEWOP"
        } else {
            "SEWP"
        }
    } else if kind.contains("deemed") {
        "DE"
    } else {
        "R"
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct HsnKey {
    consumer: bool,
    hsn: String,
    unit: String,
    rate: i64,
}

/// Outward supplies of a period, ready to be shown or filed.
pub struct Gstr1 {
    company: String,
    gstin: String,
    period: Period,
    supplies: Vec<Supply>,
    cancelled: Vec<(String, String)>,
    advances: super::AdvanceTax,
    amendments: Vec<super::filing::Amendment>,
    /// The file as it was filed.
    filed: Option<Value>,
}

const TAX_COLUMNS: [(&str, crate::tables::ColumnKind); 5] = [
    ("Taxable value", Money),
    ("IGST", Money),
    ("CGST", Money),
    ("SGST", Money),
    ("Cess", Money),
];

impl Gstr1 {
    fn table(&self, title: &str, columns: &[(&str, crate::tables::ColumnKind)]) -> ReportTable {
        let mut table = ReportTable::new(title, &self.company, &self.period.label(), columns);
        table.indian_digits = true;
        table
    }

    fn total(&self, section: Section) -> Figures {
        let mut total = Figures::default();
        for supply in self.supplies.iter().filter(|s| s.section() == section) {
            for line in supply.taxed() {
                total.add(line, supply.sign);
            }
        }
        total
    }

    /// Nil-rated, exempt and non-GST value by kind of customer.
    fn untaxed(&self) -> BTreeMap<&'static str, [i64; 3]> {
        let mut out = BTreeMap::new();
        for supply in &self.supplies {
            let key = match (supply.interstate, supply.gstin.is_empty()) {
                (true, false) => "INTRB2B",
                (true, true) => "INTRB2C",
                (false, false) => "INTRAB2B",
                (false, true) => "INTRAB2C",
            };
            for line in &supply.lines {
                let slot = match line.taxability.as_str() {
                    "Exempt" => 0,
                    "Nil Rated" => 1,
                    "Non-GST" => 2,
                    _ => continue,
                };
                out.entry(key).or_insert([0; 3])[slot] += line.taxable * supply.sign;
            }
        }
        out
    }

    fn hsn(&self) -> BTreeMap<HsnKey, (i64, Figures, String)> {
        let mut out: BTreeMap<HsnKey, (i64, Figures, String)> = BTreeMap::new();
        for supply in &self.supplies {
            for line in &supply.lines {
                let key = HsnKey {
                    consumer: supply.gstin.is_empty(),
                    hsn: line.hsn.clone(),
                    unit: if line.services {
                        "NA".into()
                    } else {
                        unit_code(&line.unit).into()
                    },
                    rate: line.rate,
                };
                let entry = out.entry(key).or_default();
                if !line.services {
                    entry.0 += line.quantity * supply.sign;
                }
                entry.1.add(line, supply.sign);
                if entry.2.is_empty() {
                    entry.2.clone_from(&line.description);
                }
            }
        }
        out
    }

    /// Number series used in the period: nature, first, last, issued, cancelled.
    fn series(&self) -> Vec<(u8, &'static str, String, String, usize, usize)> {
        type Series = BTreeMap<(u8, String), Vec<(u128, String, bool)>>;
        let mut series: Series = BTreeMap::new();
        let mut add = |nature: u8, number: &str, cancelled: bool| {
            let digits = number.len() - number.trim_end_matches(|c: char| c.is_ascii_digit()).len();
            let (prefix, tail) = number.split_at(number.len() - digits);
            series
                .entry((nature, prefix.to_owned()))
                .or_default()
                .push((tail.parse().unwrap_or(0), number.to_owned(), cancelled));
        };
        // Bills of a filed month were counted there.
        for supply in self.supplies.iter().filter(|s| s.date >= self.period.from) {
            let nature = match (supply.note, supply.sign) {
                (false, _) => 1,
                (true, 1) => 4,
                (true, _) => 5,
            };
            add(nature, &supply.number, false);
        }
        for (kind, number) in &self.cancelled {
            let kind = kind.to_lowercase();
            if kind.contains("credit") {
                add(5, number, true);
            } else if kind.contains("sale") {
                add(1, number, true);
            }
        }
        series
            .into_iter()
            .map(|((nature, _), mut numbers)| {
                numbers.sort();
                let name = match nature {
                    1 => "Invoices for outward supply",
                    4 => "Debit note",
                    _ => "Credit note",
                };
                let live = numbers.iter().filter(|n| !n.2).count();
                // A number left out was used and cancelled, unless the numbers
                // follow no order at all.
                let span = match (numbers.first(), numbers.last()) {
                    (Some(first), Some(last)) => usize::try_from(last.0 - first.0 + 1).ok(),
                    _ => None,
                };
                let total = span
                    .filter(|span| *span > numbers.len() && *span <= 10 * numbers.len())
                    .unwrap_or(numbers.len());
                let cancelled = total - live;
                (
                    nature,
                    name,
                    numbers.first().map(|n| n.1.clone()).unwrap_or_default(),
                    numbers.last().map(|n| n.1.clone()).unwrap_or_default(),
                    total,
                    cancelled,
                )
            })
            .collect()
    }

    pub fn summary_table(&self) -> ReportTable {
        let mut columns = vec![("Section", Text), ("Documents", Count)];
        columns.extend(TAX_COLUMNS);
        let mut table = self.table("GSTR-1", &columns);
        let mut all = Figures::default();
        for section in Section::ALL {
            let count = self
                .supplies
                .iter()
                .filter(|s| s.section() == section && s.taxed().next().is_some())
                .count();
            let f = self.total(section);
            all.taxable += f.taxable;
            all.tax.igst += f.tax.igst;
            all.tax.cgst += f.tax.cgst;
            all.tax.sgst += f.tax.sgst;
            all.tax.cess += f.tax.cess;
            let mut cells = vec![section.label().into(), count.into()];
            cells.extend(f.cells());
            table.push(cells);
        }
        let untaxed: i64 = self.untaxed().values().flatten().sum();
        table.push(vec![
            "8  Nil rated, exempt and non-GST".into(),
            Cell::Empty,
            untaxed.into(),
            Cell::Empty,
            Cell::Empty,
            Cell::Empty,
            Cell::Empty,
        ]);
        all.taxable += untaxed;
        for (label, rows, sign) in [
            ("11A  Advances received", &self.advances.received, 1),
            ("11B  Advances adjusted", &self.advances.adjusted, -1),
        ] {
            if rows.is_empty() {
                continue;
            }
            let f = super::AdvanceTax::sum(rows);
            all.taxable += f.taxable * sign;
            all.tax.igst += f.tax.igst * sign;
            all.tax.cgst += f.tax.cgst * sign;
            all.tax.sgst += f.tax.sgst * sign;
            let mut cells = vec![label.into(), Cell::Empty];
            cells.extend(f.cells());
            table.push(cells);
        }
        if !self.amendments.is_empty() {
            let mut change = Figures::default();
            for a in &self.amendments {
                change.taxable += a.change.taxable;
                change.tax.igst += a.change.tax.igst;
                change.tax.cgst += a.change.tax.cgst;
                change.tax.sgst += a.change.tax.sgst;
                change.tax.cess += a.change.tax.cess;
            }
            all.taxable += change.taxable;
            all.tax.igst += change.tax.igst;
            all.tax.cgst += change.tax.cgst;
            all.tax.sgst += change.tax.sgst;
            all.tax.cess += change.tax.cess;
            let mut cells = vec![
                "9A, 9C, 10  Amendments, by the difference".into(),
                self.amendments.len().into(),
            ];
            cells.extend(change.cells());
            table.push(cells);
        }
        if self.filed.is_some() {
            table.notes.push("This return is recorded as filed. These are today's figures; the file is the one that was filed, and changes since go into the next return.".into());
        }
        let mut cells = vec!["Total".into(), self.supplies.len().into()];
        cells.extend(all.cells());
        table.push_styled(cells, RowStyle::Total, 0, None);
        table
    }

    pub fn documents_table(&self, section: Option<Section>) -> ReportTable {
        let mut columns = vec![
            ("Section", Text),
            ("Date", Date),
            ("Number", Text),
            ("Customer", Text),
            ("GSTIN", Text),
            ("Place of supply", Text),
            ("Rate", Percent),
        ];
        columns.extend(TAX_COLUMNS);
        columns.push(("Document total", Money));
        columns.push(("Voucher", Count));
        let mut table = self.table("GSTR-1 documents", &columns);
        for s in &self.supplies {
            let at = s.section();
            if section.is_some_and(|wanted| wanted != at) {
                continue;
            }
            let mut rates: BTreeMap<i64, Figures> = BTreeMap::new();
            for line in &s.lines {
                rates.entry(line.rate).or_default().add(line, s.sign);
            }
            for (index, (rate, f)) in rates.iter().enumerate() {
                let label = at.label().split("  ").nth(1).unwrap_or_default();
                let mut cells = vec![
                    label.into(),
                    s.date.clone().into(),
                    s.number.clone().into(),
                    s.party.clone().into(),
                    s.gstin.clone().into(),
                    state_name(&s.pos).into(),
                    (*rate).into(),
                ];
                cells.extend(f.cells());
                cells.push(if index == 0 {
                    (s.total * s.sign).into()
                } else {
                    Cell::Empty
                });
                cells.push(s.voucher.into());
                table.push_styled(cells, RowStyle::Normal, 0, Some(s.voucher));
            }
        }
        table
    }

    /// Rows that correct earlier returns.
    pub fn amendments_table(&self) -> ReportTable {
        let mut columns = vec![
            ("Section", Text),
            ("Filed as", Text),
            ("Now", Text),
            ("Customer or state", Text),
        ];
        columns.extend(TAX_COLUMNS);
        let mut table = self.table("GSTR-1 amendments", &columns);
        for a in &self.amendments {
            let value = &a.row.value;
            let text = |names: [&str; 2]| {
                names
                    .iter()
                    .find_map(|name| value[*name].as_str())
                    .unwrap_or_default()
                    .to_owned()
            };
            let mut cells = vec![
                format!("{}a", a.row.section).to_uppercase().into(),
                match value["omon"].as_str() {
                    Some(month) => month.to_owned(),
                    None => text(["oinum", "ont_num"]),
                }
                .into(),
                text(["inum", "nt_num"]).into(),
                if a.row.party.is_empty() {
                    state_name(value["pos"].as_str().unwrap_or_default()).to_owned()
                } else {
                    a.row.party.clone()
                }
                .into(),
            ];
            cells.extend(a.change.cells());
            table.push(cells);
        }
        table
            .notes
            .push("Amounts are the difference from what was filed. The file carries the full new amounts.".into());
        table
    }

    pub fn hsn_table(&self) -> ReportTable {
        let mut columns = vec![
            ("Customers", Text),
            ("HSN", Text),
            ("Description", Text),
            ("Unit", Text),
            ("Quantity", Quantity),
            ("Rate", Percent),
        ];
        columns.extend(TAX_COLUMNS);
        let mut table = self.table("HSN summary", &columns);
        for (key, (quantity, f, description)) in self.hsn() {
            let mut cells = vec![
                if key.consumer {
                    "Unregistered"
                } else {
                    "Registered"
                }
                .into(),
                key.hsn.into(),
                description.into(),
                key.unit.into(),
                quantity.into(),
                key.rate.into(),
            ];
            cells.extend(f.cells());
            table.push(cells);
        }
        table
    }

    pub fn series_table(&self) -> ReportTable {
        let mut table = self.table(
            "Documents issued",
            &[
                ("Document", Text),
                ("From", Text),
                ("To", Text),
                ("Total", Count),
                ("Cancelled", Count),
                ("Net issued", Count),
            ],
        );
        for (_, name, from, to, total, cancelled) in self.series() {
            table.push(vec![
                name.into(),
                from.into(),
                to.into(),
                total.into(),
                cancelled.into(),
                (total - cancelled).into(),
            ]);
        }
        table
    }

    /// The return in the layout the GST portal's offline upload takes.
    pub fn portal_json(&self) -> Result<Value> {
        if let Some(filed) = &self.filed {
            return Ok(filed.clone());
        }
        if !valid_gstin(&self.gstin) {
            return Err(Error::Validation(
                "Enter the company's GSTIN before making this file".into(),
            ));
        }
        let mut out = Map::new();
        out.insert("gstin".into(), json!(self.gstin));
        out.insert("fp".into(), json!(return_period(&self.period)));
        let mut groups: BTreeMap<String, BTreeMap<String, Vec<Value>>> = BTreeMap::new();
        for row in self.supplies.iter().filter_map(Supply::listed) {
            groups
                .entry(row.section)
                .or_default()
                .entry(row.party)
                .or_default()
                .push(row.value);
        }
        let mut take = |section: &str| groups.remove(section).unwrap_or_default();
        let (b2b, large, exports) = (take("b2b"), take("b2cl"), take("exp"));
        let (registered, consumer) = (take("cdnr"), take("cdnur"));
        let small = small_sales(self.supplies.iter().filter(|s| s.date >= self.period.from));
        let grouped = |key: &str, list: &str, map: BTreeMap<String, Vec<Value>>| -> Vec<Value> {
            map.into_iter()
                .map(|(name, rows)| json!({ key: name, list: rows }))
                .collect()
        };
        let mut section = |name: &str, rows: Vec<Value>| {
            if !rows.is_empty() {
                out.insert(name.into(), Value::Array(rows));
            }
        };
        section("b2b", grouped("ctin", "inv", b2b));
        section("b2cl", grouped("pos", "inv", large));
        section(
            "b2cs",
            small
                .into_iter()
                .filter(|(_, f)| !f.is_zero())
                .map(|((pos, inter, rate), f)| {
                    let mut row = small_item(inter, rate, f);
                    row["sply_ty"] = json!(if inter { "INTER" } else { "INTRA" });
                    row["typ"] = json!("OE");
                    row["pos"] = json!(pos);
                    row
                })
                .collect(),
        );
        section("cdnr", grouped("ctin", "nt", registered));
        section("cdnur", consumer.into_values().flatten().collect());
        section("exp", grouped("exp_typ", "inv", exports));
        out.extend(super::filing::amended_sections(&self.amendments));
        let untaxed: Vec<Value> = self
            .untaxed()
            .into_iter()
            .map(|(kind, [exempt, nil, outside])| {
                json!({
                    "sply_ty": kind,
                    "expt_amt": rupees(exempt),
                    "nil_amt": rupees(nil),
                    "ngsup_amt": rupees(outside),
                })
            })
            .collect();
        if !untaxed.is_empty() {
            out.insert("nil".into(), json!({ "inv": untaxed }));
        }
        for (name, rows) in [
            ("at", &self.advances.received),
            ("txpd", &self.advances.adjusted),
        ] {
            let mut places: BTreeMap<(&str, bool), Vec<Value>> = BTreeMap::new();
            for ((place, inter, rate), f) in rows {
                let mut item = json!({
                    "rt": percent(*rate),
                    "ad_amt": rupees(f.taxable),
                    "csamt": 0,
                });
                if *inter {
                    item["iamt"] = rupees(f.tax.igst);
                } else {
                    item["camt"] = rupees(f.tax.cgst);
                    item["samt"] = rupees(f.tax.sgst);
                }
                places.entry((place, *inter)).or_default().push(item);
            }
            let rows: Vec<Value> = places
                .into_iter()
                .map(|((place, inter), items)| {
                    json!({
                        "pos": place,
                        "sply_ty": if inter { "INTER" } else { "INTRA" },
                        "itms": items,
                    })
                })
                .collect();
            if !rows.is_empty() {
                out.insert(name.into(), Value::Array(rows));
            }
        }
        let mut hsn = Map::new();
        for (name, consumer) in [("hsn_b2b", false), ("hsn_b2c", true)] {
            let rows: Vec<Value> = self
                .hsn()
                .into_iter()
                .filter(|(key, (_, f, _))| key.consumer == consumer && !f.is_zero())
                .enumerate()
                .map(|(index, (key, (quantity, f, description)))| {
                    json!({
                        "hsn_sc": key.hsn,
                        "num": index + 1,
                        "desc": description,
                        "uqc": key.unit,
                        "qty": quantity as f64 / 1000.0,
                        "rt": percent(key.rate),
                        "txval": rupees(f.taxable),
                        "iamt": rupees(f.tax.igst),
                        "camt": rupees(f.tax.cgst),
                        "samt": rupees(f.tax.sgst),
                        "csamt": rupees(f.tax.cess),
                    })
                })
                .collect();
            if !rows.is_empty() {
                hsn.insert(name.into(), Value::Array(rows));
            }
        }
        if !hsn.is_empty() {
            out.insert("hsn".into(), Value::Object(hsn));
        }
        let mut issued: BTreeMap<u8, Vec<Value>> = BTreeMap::new();
        for (nature, _, from, to, total, cancelled) in self.series() {
            let rows = issued.entry(nature).or_default();
            rows.push(json!({
                "num": rows.len() + 1,
                "from": from,
                "to": to,
                "totnum": total,
                "cancel": cancelled,
                "net_issue": total - cancelled,
            }));
        }
        if !issued.is_empty() {
            let rows: Vec<Value> = issued
                .into_iter()
                .map(|(nature, docs)| json!({ "doc_num": nature, "docs": docs }))
                .collect();
            out.insert("doc_issue".into(), json!({ "doc_det": rows }));
        }
        Ok(Value::Object(out))
    }
}

fn whole_month(month: &str) -> Result<Period> {
    use chrono::{Days, Months};
    let first = crate::parse_date(&format!("{month}-01"))?;
    let last = first + Months::new(1) - Days::new(1);
    Period::new(&first.to_string(), &last.to_string())
}

/// 30 November after the financial year of an invoice: credit notes after it no
/// longer lower the tax.
fn last_note_day(invoice: &str) -> Option<String> {
    use chrono::Datelike;
    let date = crate::parse_date(invoice).ok()?;
    let year = date.year() + i32::from(date.month() >= 4);
    Some(format!("{year}-11-30"))
}

/// MMYYYY of the last month of the period.
fn return_period(period: &Period) -> String {
    format!("{}{}", &period.to[5..7], &period.to[..4])
}

/// Figures of the monthly summary return.
#[derive(Debug, Clone, Default)]
pub struct Gstr3b {
    company: String,
    gstin: String,
    subtitle: String,
    fp: String,
    pub taxed: Figures,
    pub zero_rated: Figures,
    pub untaxed: i64,
    pub outside: i64,
    pub reverse: Figures,
    /// Interstate supplies to unregistered, composition and UIN holders by state.
    pub interstate: [BTreeMap<String, (i64, i64)>; 3],
    pub import_goods: TaxTotals,
    pub import_services: TaxTotals,
    pub reverse_credit: TaxTotals,
    pub credit: TaxTotals,
    /// Exempt and non-GST purchases, each interstate and within the state.
    pub inward: [[i64; 2]; 2],
    /// Credit left from the months before.
    pub brought: TaxTotals,
    /// Tax of earlier months' notes that no liability has absorbed yet.
    pub excess_notes: TaxTotals,
    /// Credit on purchases marked as blocked, which is also in `credit`.
    pub blocked: TaxTotals,
    pub changes: super::CreditChanges,
    /// The business may not claim credit for its purchases.
    without_credit: bool,
    /// These are the figures recorded as filed.
    pub filed: bool,
    /// Changes to bills of filed months are included.
    pub corrected: bool,
}

fn plus(total: &mut TaxTotals, line: &GstLine, sign: i64) {
    total.igst += line.igst * sign;
    total.cgst += line.cgst * sign;
    total.sgst += line.sgst * sign;
    total.cess += line.cess * sign;
}

/// How much of each tax is met from credit, in the order the law sets:
/// IGST credit first, then CGST and SGST credit against their own head and IGST.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Payment {
    /// Tax met from credit, by the tax.
    pub from_credit: TaxTotals,
    /// The same, by the credit it came from.
    pub credit_used: TaxTotals,
    pub cash: TaxTotals,
    pub carried_forward: TaxTotals,
}

pub fn set_off(due: TaxTotals, credit: TaxTotals) -> Payment {
    let mut left = TaxTotals {
        igst: due.igst.max(0),
        cgst: due.cgst.max(0),
        sgst: due.sgst.max(0),
        cess: due.cess.max(0),
    };
    let start = left;
    let mut credit = TaxTotals {
        igst: credit.igst.max(0),
        cgst: credit.cgst.max(0),
        sgst: credit.sgst.max(0),
        cess: credit.cess.max(0),
    };
    let had = credit;
    let take = |due: &mut i64, credit: &mut i64| {
        let used = (*due).min(*credit);
        *due -= used;
        *credit -= used;
    };
    take(&mut left.igst, &mut credit.igst);
    // Spend IGST credit where the head's own credit falls short first.
    let short = |due: i64, own: i64| (due - own).max(0);
    let mut wanted = short(left.cgst, credit.cgst).min(credit.igst);
    left.cgst -= wanted;
    credit.igst -= wanted;
    wanted = short(left.sgst, credit.sgst).min(credit.igst);
    left.sgst -= wanted;
    credit.igst -= wanted;
    // IGST credit must be used up before the others are touched.
    take(&mut left.cgst, &mut credit.igst);
    take(&mut left.sgst, &mut credit.igst);
    take(&mut left.cgst, &mut credit.cgst);
    take(&mut left.sgst, &mut credit.sgst);
    take(&mut left.igst, &mut credit.cgst);
    take(&mut left.igst, &mut credit.sgst);
    take(&mut left.cess, &mut credit.cess);
    Payment {
        from_credit: TaxTotals {
            igst: start.igst - left.igst,
            cgst: start.cgst - left.cgst,
            sgst: start.sgst - left.sgst,
            cess: start.cess - left.cess,
        },
        cash: left,
        credit_used: TaxTotals {
            igst: had.igst - credit.igst,
            cgst: had.cgst - credit.cgst,
            sgst: had.sgst - credit.sgst,
            cess: had.cess - credit.cess,
        },
        carried_forward: credit,
    }
}

impl Gstr3b {
    /// Every figure that is reported for the month itself.
    fn amounts(&mut self) -> Vec<&mut i64> {
        let mut all = vec![&mut self.untaxed, &mut self.outside];
        for f in [&mut self.taxed, &mut self.zero_rated, &mut self.reverse] {
            all.push(&mut f.taxable);
            all.extend([
                &mut f.tax.igst,
                &mut f.tax.cgst,
                &mut f.tax.sgst,
                &mut f.tax.cess,
            ]);
        }
        for t in [
            &mut self.import_goods,
            &mut self.import_services,
            &mut self.reverse_credit,
            &mut self.credit,
            &mut self.blocked,
            &mut self.changes.rules,
            &mut self.changes.other,
            &mut self.changes.reclaimed,
        ] {
            all.extend([&mut t.igst, &mut t.cgst, &mut t.sgst, &mut t.cess]);
        }
        all.extend(self.inward.iter_mut().flatten());
        all
    }

    pub(super) fn combine(&mut self, other: &Self, sign: i64) {
        let mut other = other.clone();
        for (own, more) in self.amounts().into_iter().zip(other.amounts()) {
            *own += *more * sign;
        }
        for (own, more) in self.interstate.iter_mut().zip(&other.interstate) {
            for (state, (value, tax)) in more {
                let slot = own.entry(state.clone()).or_default();
                slot.0 += value * sign;
                slot.1 += tax * sign;
            }
            own.retain(|_, sums| *sums != (0, 0));
        }
    }

    fn is_empty(&self) -> bool {
        let mut own = self.clone();
        own.amounts().iter().all(|amount| **amount == 0)
            && self.interstate.iter().all(BTreeMap::is_empty)
    }

    /// What to keep of a filed return.
    pub(super) fn saved(&self) -> Value {
        let mut own = self.clone();
        let amounts: Vec<i64> = own.amounts().iter().map(|amount| **amount).collect();
        json!({ "amounts": amounts, "interstate": self.interstate })
    }

    pub(super) fn restored(value: &Value) -> Self {
        let mut own = Self::default();
        let amounts = value["amounts"].as_array().cloned().unwrap_or_default();
        for (slot, amount) in own.amounts().into_iter().zip(&amounts) {
            *slot = amount.as_i64().unwrap_or(0);
        }
        for (states, saved) in own.interstate.iter_mut().zip(
            value["interstate"]
                .as_array()
                .map_or(&[][..], Vec::as_slice),
        ) {
            for (state, sums) in saved.as_object().into_iter().flatten() {
                let sum = |index: usize| sums[index].as_i64().unwrap_or(0);
                states.insert(state.clone(), (sum(0), sum(1)));
            }
        }
        own
    }

    fn add_advances(&mut self, tax: &super::AdvanceTax) {
        for (rows, sign) in [(&tax.received, 1), (&tax.adjusted, -1)] {
            let f = super::AdvanceTax::sum(rows);
            self.taxed.taxable += f.taxable * sign;
            self.taxed.tax.igst += f.tax.igst * sign;
            self.taxed.tax.cgst += f.tax.cgst * sign;
            self.taxed.tax.sgst += f.tax.sgst * sign;
        }
    }

    fn add_supplies(&mut self, supplies: &[Supply]) {
        let r = self;
        for s in supplies {
            let registration = s.registration.to_lowercase();
            for line in &s.lines {
                let value = line.taxable * s.sign;
                let taxed = line.taxability == "Taxable";
                if s.outward {
                    match line.taxability.as_str() {
                        "Non-GST" => r.outside += value,
                        "Taxable" if s.abroad || s.sez() => r.zero_rated.add(line, s.sign),
                        // The customer pays the tax on these.
                        "Taxable" if s.reverse_charge => {}
                        "Taxable" if line.rate != 0 => {
                            r.taxed.add(line, s.sign);
                            let kind = if registration.contains("uin") {
                                2
                            } else if registration.contains("composition") {
                                1
                            } else if s.gstin.is_empty() {
                                0
                            } else {
                                continue;
                            };
                            if s.interstate {
                                let slot = r.interstate[kind].entry(s.pos.clone()).or_default();
                                slot.0 += value;
                                slot.1 += line.igst * s.sign;
                            }
                        }
                        _ => r.untaxed += value,
                    }
                } else if s.reverse_charge && taxed {
                    r.reverse.add(line, s.sign);
                    if r.without_credit {
                        continue;
                    }
                    let total = if s.abroad {
                        &mut r.import_services
                    } else {
                        &mut r.reverse_credit
                    };
                    plus(total, line, s.sign);
                } else if s.abroad && !line.services {
                    plus(&mut r.import_goods, line, s.sign);
                } else if line.taxability == "Non-GST" {
                    r.inward[1][usize::from(!s.interstate)] += value;
                } else if !taxed || line.rate == 0 || registration.contains("composition") {
                    r.inward[0][usize::from(!s.interstate)] += value;
                } else if !r.without_credit {
                    plus(&mut r.credit, line, s.sign);
                    if s.blocked {
                        plus(&mut r.blocked, line, s.sign);
                    }
                }
            }
        }
    }

    fn all_credit(&self) -> TaxTotals {
        let mut total = TaxTotals::default();
        for part in [
            self.import_goods,
            self.import_services,
            self.reverse_credit,
            self.credit,
        ] {
            total.igst += part.igst;
            total.cgst += part.cgst;
            total.sgst += part.sgst;
            total.cess += part.cess;
        }
        total
    }

    /// Credit after what is blocked or given back.
    fn net_credit(&self) -> TaxTotals {
        let (all, back) = (self.all_credit(), self.given_back());
        let (other, again) = (self.changes.other, self.changes.reclaimed);
        TaxTotals {
            igst: all.igst - back.igst - other.igst + again.igst,
            cgst: all.cgst - back.cgst - other.cgst + again.cgst,
            sgst: all.sgst - back.sgst - other.sgst + again.sgst,
            cess: all.cess - back.cess - other.cess + again.cess,
        }
    }

    /// Credit that never comes back: blocked, and under rules 42 and 43.
    fn given_back(&self) -> TaxTotals {
        let (blocked, rules) = (self.blocked, self.changes.rules);
        TaxTotals {
            igst: blocked.igst + rules.igst,
            cgst: blocked.cgst + rules.cgst,
            sgst: blocked.sgst + rules.sgst,
            cess: blocked.cess + rules.cess,
        }
    }

    /// Other credit with what is taken again.
    fn other_credit(&self) -> TaxTotals {
        let (own, again) = (self.credit, self.changes.reclaimed);
        TaxTotals {
            igst: own.igst + again.igst,
            cgst: own.cgst + again.cgst,
            sgst: own.sgst + again.sgst,
            cess: own.cess + again.cess,
        }
    }

    pub fn payment(&self) -> Payment {
        self.settle().0
    }

    /// The payment, and what notes in excess of the sales leave to later months.
    fn settle(&self) -> (Payment, TaxTotals) {
        let mut due = [
            self.taxed.tax.igst + self.zero_rated.tax.igst - self.excess_notes.igst,
            self.taxed.tax.cgst - self.excess_notes.cgst,
            self.taxed.tax.sgst - self.excess_notes.sgst,
            self.taxed.tax.cess + self.zero_rated.tax.cess - self.excess_notes.cess,
        ];
        let (own, brought) = (self.net_credit(), self.brought);
        let mut credit = [
            own.igst + brought.igst,
            own.cgst + brought.cgst,
            own.sgst + brought.sgst,
            own.cess + brought.cess,
        ];
        let mut excess = [0; 4];
        for ((due, credit), excess) in due.iter_mut().zip(&mut credit).zip(&mut excess) {
            // Returned purchases beyond the credit are tax to pay.
            if *credit < 0 {
                *due -= *credit;
                *credit = 0;
            }
            if *due < 0 {
                *excess = -*due;
                *due = 0;
            }
        }
        let totals = |[igst, cgst, sgst, cess]: [i64; 4]| TaxTotals {
            igst,
            cgst,
            sgst,
            cess,
        };
        (set_off(totals(due), totals(credit)), totals(excess))
    }

    pub fn table(&self) -> ReportTable {
        let mut columns = vec![("Particulars", Text)];
        columns.extend(TAX_COLUMNS);
        let mut table = ReportTable::new("GSTR-3B", &self.company, &self.subtitle, &columns);
        table.indian_digits = true;
        let heading = |table: &mut ReportTable, text: &str| {
            let mut cells = vec![text.into()];
            cells.extend([
                Cell::Empty,
                Cell::Empty,
                Cell::Empty,
                Cell::Empty,
                Cell::Empty,
            ]);
            table.push_styled(cells, RowStyle::Group, 0, None);
        };
        let row =
            |table: &mut ReportTable, text: &str, value: Option<i64>, tax: Option<TaxTotals>| {
                let tax = |pick: fn(TaxTotals) -> i64| tax.map(pick).into();
                table.push_styled(
                    vec![
                        text.into(),
                        value.into(),
                        tax(|t| t.igst),
                        tax(|t| t.cgst),
                        tax(|t| t.sgst),
                        tax(|t| t.cess),
                    ],
                    RowStyle::Normal,
                    1,
                    None,
                );
            };
        let full = |f: Figures| (Some(f.taxable), Some(f.tax));
        heading(&mut table, "3.1  Outward supplies and reverse charge");
        for (text, (value, tax)) in [
            (
                "(a) Taxable, other than zero rated and nil rated",
                full(self.taxed),
            ),
            ("(b) Zero rated", full(self.zero_rated)),
            ("(c) Nil rated and exempt", (Some(self.untaxed), None)),
            ("(d) Inward, liable to reverse charge", full(self.reverse)),
            ("(e) Non-GST", (Some(self.outside), None)),
        ] {
            row(&mut table, text, value, tax);
        }
        heading(&mut table, "3.2  Interstate supplies by state");
        for (index, kind) in ["unregistered", "composition dealers", "UIN holders"]
            .iter()
            .enumerate()
        {
            for (state, (value, igst)) in &self.interstate[index] {
                row(
                    &mut table,
                    &format!("{}, {kind}", state_name(state)),
                    Some(*value),
                    Some(TaxTotals {
                        igst: *igst,
                        ..Default::default()
                    }),
                );
            }
        }
        heading(&mut table, "4  Input tax credit");
        for (text, tax) in [
            ("(A)(1) Import of goods", self.import_goods),
            ("(A)(2) Import of services", self.import_services),
            (
                "(A)(3) Inward, liable to reverse charge",
                self.reverse_credit,
            ),
            ("(A)(5) All other credit", self.other_credit()),
            ("(B)(1) Blocked, and reversed for good", self.given_back()),
            ("(B)(2) Reversed for now", self.changes.other),
            ("(C) Net credit", self.net_credit()),
            (
                "(D)(1) Reclaimed, included in (A)(5)",
                self.changes.reclaimed,
            ),
        ] {
            row(&mut table, text, None, Some(tax));
        }
        heading(&mut table, "5  Exempt, nil rated and non-GST purchases");
        for (index, kind) in ["Composition, exempt and nil rated", "Non-GST"]
            .iter()
            .enumerate()
        {
            row(
                &mut table,
                &format!("{kind}, interstate"),
                Some(self.inward[index][0]),
                None,
            );
            row(
                &mut table,
                &format!("{kind}, within the state"),
                Some(self.inward[index][1]),
                None,
            );
        }
        heading(&mut table, "6.1  Payment");
        let payment = self.payment();
        for (text, tax) in [
            ("Credit brought forward", self.brought),
            ("Excess credit notes brought forward", self.excess_notes),
            ("Paid from credit", payment.from_credit),
            ("Paid in cash", payment.cash),
            ("Reverse charge, paid in cash", self.reverse.tax),
            ("Credit carried forward", payment.carried_forward),
        ] {
            row(&mut table, text, None, Some(tax));
        }
        if self.filed {
            table
                .notes
                .push("This return is recorded as filed and shows what was filed.".into());
        }
        if self.corrected {
            table
                .notes
                .push("Changes to bills of filed months are included.".into());
        }
        table.notes.push(
            "Credit brought forward starts with the opening balances of the input tax ledgers and follows every month since. Give credit back with gst reverse-credit. Check the credit against the portal's credit ledger and GSTR-2B.".into(),
        );
        table
    }

    pub fn portal_json(&self) -> Result<Value> {
        if !valid_gstin(&self.gstin) {
            return Err(Error::Validation(
                "Enter the company's GSTIN before making this file".into(),
            ));
        }
        let figures = |f: Figures| {
            json!({
                "txval": rupees(f.taxable),
                "iamt": rupees(f.tax.igst),
                "camt": rupees(f.tax.cgst),
                "samt": rupees(f.tax.sgst),
                "csamt": rupees(f.tax.cess),
            })
        };
        let tax = |kind: Option<&str>, t: TaxTotals| {
            let mut value = json!({
                "iamt": rupees(t.igst),
                "camt": rupees(t.cgst),
                "samt": rupees(t.sgst),
                "csamt": rupees(t.cess),
            });
            if let Some(kind) = kind {
                value["ty"] = json!(kind);
            }
            value
        };
        let nothing = TaxTotals::default();
        let states = |index: usize| -> Vec<Value> {
            self.interstate[index]
                .iter()
                .map(|(pos, (value, igst))| {
                    json!({ "pos": pos, "txval": rupees(*value), "iamt": rupees(*igst) })
                })
                .collect()
        };
        Ok(json!({
            "gstin": self.gstin,
            "ret_period": self.fp,
            "sup_details": {
                "osup_det": figures(self.taxed),
                "osup_zero": {
                    "txval": rupees(self.zero_rated.taxable),
                    "iamt": rupees(self.zero_rated.tax.igst),
                    "csamt": rupees(self.zero_rated.tax.cess),
                },
                "osup_nil_exmp": { "txval": rupees(self.untaxed) },
                "isup_rev": figures(self.reverse),
                "osup_nongst": { "txval": rupees(self.outside) },
            },
            "inter_sup": {
                "unreg_details": states(0),
                "comp_details": states(1),
                "uin_details": states(2),
            },
            "itc_elg": {
                "itc_avl": [
                    tax(Some("IMPG"), self.import_goods),
                    tax(Some("IMPS"), self.import_services),
                    tax(Some("ISRC"), self.reverse_credit),
                    tax(Some("ISD"), nothing),
                    tax(Some("OTH"), self.other_credit()),
                ],
                "itc_rev": [tax(Some("RUL"), self.given_back()), tax(Some("OTH"), self.changes.other)],
                "itc_net": tax(None, self.net_credit()),
                "itc_inelg": [tax(Some("RUL"), self.changes.reclaimed), tax(Some("OTH"), nothing)],
            },
            "inward_sup": {
                "isup_details": [
                    { "ty": "GST", "inter": rupees(self.inward[0][0]), "intra": rupees(self.inward[0][1]) },
                    { "ty": "NONGST", "inter": rupees(self.inward[1][0]), "intra": rupees(self.inward[1][1]) },
                ],
            },
            "intr_ltfee": { "intr_details": tax(None, nothing) },
        }))
    }
}

/// Said of a voucher whose GST no return has.
pub(crate) const STRAY: &str =
    "This GST is in no return. Enter it as an invoice, with --charge for what is no item";

impl Store {
    pub fn gstr1(&self, company: i64, period: &Period) -> Result<Gstr1> {
        let mut supplies = self.gst_supplies(company, &period.from, &period.to)?;
        supplies.retain(|s| s.outward);
        let changes = self.gst_amendments(company, period)?;
        supplies.extend(changes.late);
        let mut stmt = self.conn.prepare_cached(
            "SELECT voucher_type, reference FROM cancelled_vouchers
             WHERE company_id = ?1 AND date BETWEEN ?2 AND ?3 AND reference != '' AND registration_id = ?4",
        )?;
        let cancelled = stmt
            .query_map(
                rusqlite::params![company, period.from, period.to, self.current_registration()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?
            .collect::<rusqlite::Result<_>>()?;
        Ok(Gstr1 {
            company: self.gst_name(company)?,
            gstin: self.gst_profile(company)?.tax_id.trim().to_uppercase(),
            period: period.clone(),
            supplies,
            cancelled,
            advances: self.advance_tax(company, period)?,
            amendments: changes.rows,
            filed: self.filed_contents(company, Return::Gstr1, period)?,
        })
    }

    pub fn gstr3b(&self, company: i64, period: &Period) -> Result<Gstr3b> {
        let mut r = Gstr3b {
            company: self.gst_name(company)?,
            gstin: self.gst_profile(company)?.tax_id.trim().to_uppercase(),
            subtitle: period.label(),
            fp: return_period(period),
            without_credit: self
                .gst_profile(company)?
                .registration_type
                .eq_ignore_ascii_case("composition"),
            ..Default::default()
        };
        let start: Option<String> = self.conn.read_row(
            "SELECT MIN(date) FROM vouchers WHERE company_id = ?1",
            [company],
            |r| r.get(0),
        )?;
        let filed = self.filed_summaries(company)?;
        r.brought = self.opening_tax_credit(company, &period.from)?;
        if let Some(start) = start.filter(|start| *start < period.from) {
            let mut months: BTreeMap<String, Vec<Supply>> = BTreeMap::new();
            // A month without a bill may still change the credit.
            let mut day = crate::parse_date(&start)?;
            while day.to_string() < period.from {
                months.entry(day.format("%Y-%m").to_string()).or_default();
                day = day + chrono::Months::new(1);
            }
            for supply in self.gst_supplies(company, &start, &period.day_before()?)? {
                months
                    .entry(supply.date[..7].to_owned())
                    .or_default()
                    .push(supply);
            }
            for (name, supplies) in &months {
                let mut month = Gstr3b {
                    brought: r.brought,
                    excess_notes: r.excess_notes,
                    without_credit: r.without_credit,
                    ..Default::default()
                };
                let whole = whole_month(name)?;
                // A filed month counts as it was filed.
                if let Some((_, said)) = filed.iter().find(|(p, _)| *p == whole) {
                    month.combine(said, 1);
                    let (payment, excess) = month.settle();
                    r.brought = payment.carried_forward;
                    r.excess_notes = excess;
                    continue;
                }
                if let Some(changes) = self.summary_changes(company, &whole, &filed)? {
                    month.combine(&changes, 1);
                }
                let mut own = Gstr3b {
                    changes: self.credit_changes(company, &whole.from, &whole.to)?,
                    ..Default::default()
                };
                month.combine(&std::mem::take(&mut own), 1);
                month.add_advances(&self.advance_tax(company, &whole)?);
                month.add_supplies(supplies);
                let (payment, excess) = month.settle();
                r.brought = payment.carried_forward;
                r.excess_notes = excess;
            }
        }
        if let Some((_, said)) = filed.iter().find(|(p, _)| p == period) {
            r.combine(said, 1);
            r.filed = true;
            return Ok(r);
        }
        r.combine(&self.month_figures(company, period)?, 1);
        if let Some(changes) = self.summary_changes(company, period, &filed)? {
            r.corrected = !changes.is_empty();
            r.combine(&changes, 1);
        }
        Ok(r)
    }

    /// The figures of a period by today's books, before credit from other months.
    pub(super) fn month_figures(&self, company: i64, period: &Period) -> Result<Gstr3b> {
        let mut month = Gstr3b {
            without_credit: self
                .gst_profile(company)?
                .registration_type
                .eq_ignore_ascii_case("composition"),
            changes: self.credit_changes(company, &period.from, &period.to)?,
            ..Default::default()
        };
        month.add_advances(&self.advance_tax(company, period)?);
        month.add_supplies(&self.gst_supplies(company, &period.from, &period.to)?);
        Ok(month)
    }

    /// Credit in the input tax ledgers when the books were opened.
    fn opening_tax_credit(&self, company: i64, before: &str) -> Result<TaxTotals> {
        let mut others = TaxTotals::default();
        for r in self.gst_registrations(company)? {
            if r.id == self.current_registration() {
                return Ok(r.opening);
            }
            others.igst += r.opening.igst;
            others.cgst += r.opening.cgst;
            others.sgst += r.opening.sgst;
            others.cess += r.opening.cess;
        }
        let mut total = TaxTotals::default();
        let mut opening = self.conn.prepare_cached(
            "SELECT COALESCE(SUM(p.amount), 0) FROM postings p JOIN vouchers v ON v.id = p.voucher_id
             WHERE p.ledger_id = ?1 AND v.company_id = ?2 AND v.date <= ?3
               AND EXISTS(SELECT 1 FROM postings o JOIN company_controls c
                          ON c.opening_difference_ledger_id = o.ledger_id
                          WHERE o.voucher_id = v.id)",
        )?;
        for (ledger, head) in TaxBook::load(&self.conn, company)?.tax_ledgers() {
            // A credit balance is tax of the last period waiting for its challan.
            let amount: i64 =
                opening.query_row(rusqlite::params![ledger, company, before], |r| r.get(0))?;
            let amount = amount.max(0);
            match head {
                super::Head::Integrated => total.igst += amount,
                super::Head::Central => total.cgst += amount,
                super::Head::State => total.sgst += amount,
                super::Head::Cess => total.cess += amount,
            }
        }
        // The ledgers hold the credit of all registrations together.
        total.igst = (total.igst - others.igst).max(0);
        total.cgst = (total.cgst - others.cgst).max(0);
        total.sgst = (total.sgst - others.sgst).max(0);
        total.cess = (total.cess - others.cess).max(0);
        Ok(total)
    }

    /// Vouchers that use a GST ledger but are no invoice, note or journal of a
    /// return: id, date, number and the other ledger.
    pub(crate) fn stray_tax(
        &self,
        company: i64,
        from: &str,
        to: &str,
    ) -> Result<Vec<(i64, String, String, String)>> {
        let ledgers: Vec<i64> = TaxBook::load(&self.conn, company)?
            .tax_ledgers()
            .map(|(id, _)| id)
            .collect();
        let mut statement = self.conn.prepare_cached(
            "SELECT v.id, v.date, v.reference, COALESCE((SELECT l.name FROM postings o JOIN ledgers l ON l.id = o.ledger_id
                    WHERE o.voucher_id = v.id AND o.ledger_id NOT IN (SELECT value FROM json_each(?4)) ORDER BY abs(o.amount), o.id LIMIT 1), '')
             FROM vouchers v WHERE v.company_id = ?1 AND v.date BETWEEN ?2 AND ?3
             AND EXISTS(SELECT 1 FROM postings p WHERE p.voucher_id = v.id AND p.ledger_id IN (SELECT value FROM json_each(?4)))
             AND EXISTS(SELECT 1 FROM postings p JOIN ledgers l ON l.id = p.ledger_id WHERE p.voucher_id = v.id AND l.category IN ('Income', 'Expense'))
             AND v.id NOT IN (SELECT voucher_id FROM invoices WHERE company_id = ?1
                UNION SELECT voucher_id FROM gst_lines WHERE company_id = ?1
                UNION SELECT voucher_id FROM gst_payments WHERE company_id = ?1
                UNION SELECT voucher_id FROM gst_credit_changes WHERE company_id = ?1
                UNION SELECT voucher_id FROM gst_advance_postings WHERE company_id = ?1
                UNION SELECT journal_voucher_id FROM reverse_charge_postings WHERE company_id = ?1
                UNION SELECT voucher_id FROM opening_balances WHERE company_id = ?1
                UNION SELECT original_voucher_id FROM voucher_reversals WHERE company_id = ?1
                UNION SELECT reversal_voucher_id FROM voucher_reversals WHERE company_id = ?1) ORDER BY v.date, v.id",
        )?;
        let rows = statement.query_map(
            rusqlite::params![company, from, to, serde_json::json!(ledgers).to_string()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Documents that need attention before a return is filed.
    /// The state in the address a document is billed to.
    fn party_state(&self, company: i64, voucher: i64) -> Result<Option<&'static str>> {
        let region = match self.voucher_address(voucher, "bill")? {
            Some(billed) => billed.region,
            None => {
                let party: Option<i64> = self
                    .conn
                    .read_row(
                        "SELECT party_ledger_id FROM invoices WHERE voucher_id = ?1",
                        [voucher],
                        |r| r.get(0),
                    )
                    .optional()?;
                match party {
                    Some(party) => self.ledger_profile(company, party)?.region,
                    None => return Ok(None),
                }
            }
        };
        Ok(state_code(&region))
    }

    pub fn gst_problems_table(&self, company: i64, period: &Period) -> Result<ReportTable> {
        let mut table = ReportTable::new(
            "GST checks",
            &self.gst_name(company)?,
            &period.label(),
            &[
                ("Date", Date),
                ("Number", Text),
                ("Party", Text),
                ("Problem", Text),
                ("Voucher", Count),
            ],
        );
        let profile = self.gst_profile(company)?;
        let own = profile.tax_id.trim().to_uppercase();
        let general = |table: &mut ReportTable, text: &str| {
            table.push(vec![
                Cell::Empty,
                Cell::Empty,
                Cell::Empty,
                text.into(),
                Cell::Empty,
            ]);
        };
        if !valid_gstin(&own) {
            general(&mut table, "The company's GSTIN is missing or wrong");
        }
        if state_code(&profile.region).is_none() && state_code(&own).is_none() {
            general(&mut table, "The company's state is missing");
        }
        let mut seen = BTreeSet::new();
        let mut supplies = BTreeSet::new();
        for s in self.gst_supplies(company, &period.from, &period.to)? {
            supplies.insert(s.voucher);
            let mut problems = Vec::new();
            let registration = s.registration.to_lowercase();
            if s.gstin.is_empty() {
                if ["regular", "sez", "composition"]
                    .iter()
                    .any(|kind| registration.contains(kind))
                {
                    problems.push("The party is registered but has no GSTIN".to_owned());
                }
            } else if !valid_gstin(&s.gstin) {
                problems.push(format!("GSTIN {} is not valid", s.gstin));
            }
            if s.stateless && !s.pos.is_empty() {
                problems.push(
                    "The party has no state, so it counts as local. Set the state or the country"
                        .into(),
                );
            }
            if !s.outward && s.abroad && !s.reverse_charge {
                if s.taxed().any(|l| l.services && l.rate != 0) {
                    problems.push(
                        "Services from abroad are taxed under reverse charge. Save the bill again"
                            .into(),
                    );
                } else if s.taxed().any(|l| l.rate != 0) && s.tax().igst == 0 {
                    problems.push(
                        "Goods from abroad: the IGST paid at customs is not in this return".into(),
                    );
                }
            }
            if s.outward && s.note && s.sign < 0 && s.taxed().next().is_some() {
                if let Some(last) = last_note_day(&s.original_date) {
                    if s.date > last {
                        problems.push(format!(
                            "The tax on an invoice of {} could be lowered until {last} only",
                            s.original_date
                        ));
                    }
                }
            }
            // The first two digits of a GSTIN are the state.
            if let Some(state) = self.party_state(company, s.voucher)? {
                if valid_gstin(&s.gstin) && !s.gstin.starts_with(state) && !s.sez() {
                    problems.push(format!(
                        "GSTIN {} is of another state than the party",
                        s.gstin
                    ));
                }
            }
            if s.pos.is_empty() {
                problems.push("The place of supply is unknown. Set the party's state".into());
            }
            if s.outward {
                let allowed = |c: char| c.is_ascii_alphanumeric() || c == '/' || c == '-';
                if s.number.len() > 16 || s.number.is_empty() || !s.number.chars().all(allowed) {
                    problems.push(
                        "The number must be 1 to 16 letters, digits, slashes or hyphens".into(),
                    );
                }
                if !seen.insert((s.note, s.number.to_lowercase())) {
                    problems.push("The number is used more than once".into());
                }
            } else if !s.note && s.supplier_number.is_empty() && !s.gstin.is_empty() {
                problems.push("The supplier's invoice number is missing".into());
            }
            let tax = s.tax();
            if s.interstate && tax.cgst + tax.sgst != 0 {
                problems.push("CGST and SGST are charged on an interstate supply".into());
            } else if !s.interstate && tax.igst != 0 {
                problems.push("IGST is charged on a supply within the state".into());
            }
            if tax.cgst != tax.sgst {
                problems.push("CGST and SGST differ".into());
            }
            let missing: BTreeSet<&str> = s
                .lines
                .iter()
                .filter(|l| l.hsn.is_empty() && s.outward)
                .map(|l| l.description.as_str())
                .collect();
            if !missing.is_empty() {
                let list: Vec<&str> = missing.into_iter().collect();
                problems.push(format!("No HSN or SAC for {}", list.join(", ")));
            }
            let expected: i128 = s
                .taxed()
                .map(|l| i128::from(l.taxable) * i128::from(l.rate))
                .sum::<i128>()
                / 100_000;
            let charged = i128::from(tax.igst + tax.cgst + tax.sgst);
            let without_tax = s.abroad || s.sez() || (!s.outward && s.gstin.is_empty());
            if (expected - charged).abs() > 100 && !(without_tax && charged == 0) {
                problems.push(format!(
                    "Tax is {} but the rates give {}",
                    crate::format_amount(charged as i64),
                    crate::format_amount(expected as i64)
                ));
            }
            for problem in problems {
                table.push_styled(
                    vec![
                        s.date.clone().into(),
                        s.number.clone().into(),
                        s.party.clone().into(),
                        problem.into(),
                        s.voucher.into(),
                    ],
                    RowStyle::Normal,
                    0,
                    Some(s.voucher),
                );
            }
        }
        for (voucher, date, number, name) in self.stray_tax(company, &period.from, &period.to)? {
            if !supplies.contains(&voucher) {
                table.push_styled(
                    vec![
                        date.into(),
                        number.into(),
                        name.into(),
                        STRAY.into(),
                        voucher.into(),
                    ],
                    RowStyle::Normal,
                    0,
                    Some(voucher),
                );
            }
        }
        let figures = self.gstr3b(company, period)?;
        let all = i128::from(figures.taxed.taxable + figures.zero_rated.taxable + figures.untaxed);
        let untaxed = i128::from(figures.untaxed);
        let credit = figures.credit.total() - figures.blocked.total();
        let given = figures.changes.rules.total() != 0;
        if untaxed > 0 && credit > 0 && !given && all > 0 {
            table.notes.push(format!(
                "Exempt sales are {}% of the turnover. Credit on purchases used for both has to be given back in that share under rules 42 and 43: gst reverse-credit --why rules. On all the credit it would be {}.",
                crate::gst::format_percent(i64::try_from(untaxed * 100_000 / all).unwrap_or(0)),
                crate::format_amount(i64::try_from(i128::from(credit) * untaxed / all).unwrap_or(0))
            ));
        }
        table.notes.push(if table.rows.is_empty() {
            "Nothing needs attention.".into()
        } else {
            format!("{} things need attention.", table.rows.len())
        });
        Ok(table)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credit_is_used_in_the_order_the_law_sets() {
        let tax = |igst, cgst, sgst| TaxTotals {
            igst,
            cgst,
            sgst,
            cess: 0,
        };
        // IGST credit covers IGST, then what CGST and SGST cannot cover themselves.
        let paid = set_off(tax(100, 300, 300), tax(250, 300, 200));
        assert_eq!(paid.cash, tax(0, 0, 0));
        assert_eq!(paid.carried_forward, tax(0, 50, 0));
        // CGST credit never pays SGST.
        let paid = set_off(tax(0, 100, 100), tax(0, 500, 0));
        assert_eq!(paid.cash, tax(0, 0, 100));
        assert_eq!(paid.carried_forward, tax(0, 400, 0));
        let paid = set_off(tax(500, 0, 0), tax(100, 200, 300));
        assert_eq!(paid.cash, tax(0, 0, 0));
        assert_eq!(paid.carried_forward, tax(0, 0, 100));
    }
}
