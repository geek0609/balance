//! State codes, GSTINs and the rate that applies to an item or ledger.
use crate::sharing::Cached as _;
use crate::{Category, Error, Result, Store};
use rusqlite::{params, Connection};
use std::collections::HashMap;

/// The GST portal's state codes.
pub const STATES: &[(&str, &str)] = &[
    ("01", "Jammu and Kashmir"),
    ("02", "Himachal Pradesh"),
    ("03", "Punjab"),
    ("04", "Chandigarh"),
    ("05", "Uttarakhand"),
    ("06", "Haryana"),
    ("07", "Delhi"),
    ("08", "Rajasthan"),
    ("09", "Uttar Pradesh"),
    ("10", "Bihar"),
    ("11", "Sikkim"),
    ("12", "Arunachal Pradesh"),
    ("13", "Nagaland"),
    ("14", "Manipur"),
    ("15", "Mizoram"),
    ("16", "Tripura"),
    ("17", "Meghalaya"),
    ("18", "Assam"),
    ("19", "West Bengal"),
    ("20", "Jharkhand"),
    ("21", "Odisha"),
    ("22", "Chhattisgarh"),
    ("23", "Madhya Pradesh"),
    ("24", "Gujarat"),
    ("26", "Dadra and Nagar Haveli and Daman and Diu"),
    ("27", "Maharashtra"),
    ("29", "Karnataka"),
    ("30", "Goa"),
    ("31", "Lakshadweep"),
    ("32", "Kerala"),
    ("33", "Tamil Nadu"),
    ("34", "Puducherry"),
    ("35", "Andaman and Nicobar Islands"),
    ("36", "Telangana"),
    ("37", "Andhra Pradesh"),
    ("38", "Ladakh"),
    ("96", "Other Country"),
    ("97", "Other Territory"),
];

/// Code of a state given by name, code or GSTIN.
pub fn state_code(text: &str) -> Option<&'static str> {
    let plain = |text: &str| {
        text.to_lowercase()
            .replace('&', "and")
            .chars()
            .filter(char::is_ascii_alphabetic)
            .collect::<String>()
    };
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let wanted = match plain(text).as_str() {
        "orissa" => "odisha".to_owned(),
        "pondicherry" => "puducherry".into(),
        "uttaranchal" => "uttarakhand".into(),
        "newdelhi" | "nctofdelhi" => "delhi".into(),
        "damananddiu" | "dadraandnagarhaveli" => "dadraandnagarhavelianddamananddiu".into(),
        other => other.to_owned(),
    };
    STATES
        .iter()
        .find(|(code, name)| {
            *code == text
                || (text.len() == 15 && text.starts_with(code))
                || (!wanted.is_empty() && plain(name) == wanted)
        })
        .map(|(code, _)| *code)
}

pub fn state_name(code: &str) -> &'static str {
    STATES
        .iter()
        .find(|(known, _)| *known == code)
        .map_or("", |(_, name)| *name)
}

/// Check the layout and the check character of a GSTIN.
pub fn valid_gstin(text: &str) -> bool {
    const DIGITS: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";
    let bytes = text.as_bytes();
    let shape = bytes.len() == 15
        && bytes.iter().enumerate().all(|(index, b)| match index {
            0 | 1 | 7..=10 => b.is_ascii_digit(),
            2..=6 | 11 => b.is_ascii_uppercase(),
            _ => b.is_ascii_digit() || b.is_ascii_uppercase(),
        });
    if !shape || state_code(&text[..2]).is_none() {
        return false;
    }
    let value = |b: u8| DIGITS.iter().position(|d| *d == b).unwrap_or(0);
    let sum: usize = bytes[..14]
        .iter()
        .enumerate()
        .map(|(index, b)| {
            let product = value(*b) * (1 + index % 2);
            product / 36 + product % 36
        })
        .sum();
    DIGITS[(36 - sum % 36) % 36] == bytes[14]
}

/// Codes the portal accepts for common units.
pub fn unit_code(unit: &str) -> &'static str {
    let unit: String = unit
        .to_lowercase()
        .chars()
        .filter(char::is_ascii_alphabetic)
        .collect();
    match unit.as_str() {
        "nos" | "no" | "number" | "numbers" | "each" | "ea" => "NOS",
        "pcs" | "pc" | "piece" | "pieces" => "PCS",
        "kg" | "kgs" | "kilogram" | "kilograms" | "kilo" => "KGS",
        "g" | "gm" | "gms" | "gram" | "grams" => "GMS",
        "l" | "lt" | "ltr" | "ltrs" | "litre" | "litres" | "liter" => "LTR",
        "ml" | "mlt" => "MLT",
        "m" | "mtr" | "mtrs" | "meter" | "metre" | "metres" => "MTR",
        "cm" | "cms" => "CMS",
        "sqft" | "sqf" | "sft" => "SQF",
        "sqm" | "sqmtr" => "SQM",
        "cbm" | "cum" => "CBM",
        "box" | "boxes" => "BOX",
        "bag" | "bags" => "BAG",
        "btl" | "bottle" | "bottles" => "BTL",
        "bdl" | "bundle" | "bundles" => "BDL",
        "ctn" | "carton" | "cartons" => "CTN",
        "can" | "cans" => "CAN",
        "doz" | "dozen" | "dozens" => "DOZ",
        "drm" | "drum" | "drums" => "DRM",
        "pac" | "pack" | "packs" | "pkt" | "packet" | "packets" => "PAC",
        "prs" | "pair" | "pairs" => "PRS",
        "qtl" | "quintal" | "quintals" => "QTL",
        "rol" | "roll" | "rolls" => "ROL",
        "set" | "sets" => "SET",
        "mt" | "ton" | "tons" | "tonne" | "tonnes" | "mts" => "MTS",
        "tub" | "tube" | "tubes" => "TUB",
        "unt" | "unit" | "units" => "UNT",
        "yds" | "yard" | "yards" => "YDS",
        _ => "OTH",
    }
}

/// What the tax on a supply is worked out from.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Rate {
    pub from: String,
    pub hsn: String,
    /// "Taxable", "Exempt", "Nil Rated", "Non-GST" or "Unknown".
    pub taxability: String,
    pub rate: i64,
    pub cess: i64,
    pub reverse_charge: bool,
    /// Above this price of one unit another rate holds: the price and the rate.
    pub above: Option<(i64, i64)>,
}

impl Rate {
    /// The rate for goods at a price each.
    pub fn at_price(mut self, price: i128) -> Self {
        if let Some((_, rate)) = self.above.filter(|(value, _)| price > i128::from(*value)) {
            self.rate = rate;
        }
        self
    }

    pub fn check(&self) -> Result<()> {
        let hsn = self.hsn.trim();
        if !hsn.is_empty()
            && !(matches!(hsn.len(), 2 | 4 | 6 | 8) && hsn.bytes().all(|b| b.is_ascii_digit()))
        {
            return Err(Error::Validation(
                "An HSN or SAC code has 2, 4, 6 or 8 digits".into(),
            ));
        }
        if !(0..=100_000).contains(&self.rate) || !(0..=1_000_000).contains(&self.cess) {
            return Err(Error::Validation("The tax rate is out of range".into()));
        }
        if self.taxability != "Taxable" && (self.rate != 0 || self.cess != 0) {
            return Err(Error::Validation(
                "Only taxable supplies can have a rate".into(),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Head {
    Central,
    State,
    Integrated,
    Cess,
}

impl Head {
    pub const ALL: [Self; 4] = [Self::Central, Self::State, Self::Integrated, Self::Cess];
    pub fn label(self) -> &'static str {
        match self {
            Self::Central => "CGST",
            Self::State => "SGST/UTGST",
            Self::Integrated => "IGST",
            Self::Cess => "Cess",
        }
    }
}

pub(crate) struct LedgerFacts {
    pub name: String,
    pub category: Category,
    pub head: Option<Head>,
    group: Option<i64>,
}

pub(crate) struct ItemFacts {
    pub name: String,
    pub unit: String,
    pub unit_code: String,
    pub services: bool,
    group: Option<i64>,
}

/// Ledgers, items and rates of one company, read once.
pub(crate) struct TaxBook {
    rates: HashMap<(&'static str, i64), Vec<Rate>>,
    pub ledgers: HashMap<i64, LedgerFacts>,
    pub items: HashMap<i64, ItemFacts>,
    account_groups: HashMap<i64, Option<i64>>,
    stock_groups: HashMap<i64, Option<i64>>,
    company: i64,
}

/// Read a percentage such as 18 or 0.25 into thousandths of a percent.
pub fn parse_percent(text: &str) -> Result<i64> {
    let text = text.trim().trim_end_matches('%').trim();
    let (whole, part) = text.split_once('.').unwrap_or((text, ""));
    let digits = |text: &str| text.bytes().all(|b| b.is_ascii_digit());
    if whole.is_empty() || whole.len() > 6 || part.len() > 3 || !digits(whole) || !digits(part) {
        return Err(Error::Validation(
            "Enter a percentage with up to three decimals, such as 18 or 0.25".into(),
        ));
    }
    let number = |text: &str| text.parse::<i64>().unwrap_or(0);
    Ok(number(whole) * 1000 + number(&format!("{part:0<3}")))
}

pub fn format_percent(rate: i64) -> String {
    let text = format!("{}.{:03}", rate / 1000, rate % 1000);
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

fn head(name: &str, kind: &str, duty: &str) -> Option<Head> {
    let text = if kind == "GST" && !duty.is_empty() {
        duty.to_uppercase()
    } else if kind.is_empty() || kind == "GST" {
        name.to_uppercase()
    } else {
        return None;
    };
    let word = |wanted: &str| {
        text.split(|c: char| !c.is_ascii_alphabetic())
            .any(|word| word == wanted)
    };
    if word("CGST") {
        Some(Head::Central)
    } else if word("SGST") || word("UTGST") {
        Some(Head::State)
    } else if word("IGST") {
        Some(Head::Integrated)
    } else if (kind == "GST" && word("CESS")) || text == "GST CESS" {
        Some(Head::Cess)
    } else {
        None
    }
}

impl TaxBook {
    pub fn load(conn: &Connection, company: i64) -> Result<Self> {
        let mut rates: HashMap<_, Vec<Rate>> = HashMap::new();
        let mut stmt = conn.prepare_cached(
            "SELECT owner_kind, owner_id, effective_from, hsn, taxability, rate, cess_rate, reverse_charge, above_value, above_rate
             FROM tax_rates WHERE company_id = ?1 ORDER BY effective_from",
        )?;
        let rows = stmt.query_map([company], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                Rate {
                    from: r.get(2)?,
                    hsn: r.get(3)?,
                    taxability: r.get(4)?,
                    rate: r.get(5)?,
                    cess: r.get(6)?,
                    reverse_charge: r.get(7)?,
                    above: r.get::<_, Option<i64>>(8)?.zip(r.get(9)?),
                },
            ))
        })?;
        for row in rows {
            let (kind, id, rate) = row?;
            let kind = OWNERS
                .iter()
                .find(|known| **known == kind)
                .copied()
                .unwrap_or("Company");
            rates.entry((kind, id)).or_default().push(rate);
        }
        let mut ledgers = HashMap::new();
        let mut stmt = conn.prepare_cached(
            "SELECT l.id, l.name, l.category, l.group_id, COALESCE(d.tax_type, ''), COALESCE(d.duty_head, '')
             FROM ledgers l LEFT JOIN ledger_details d ON d.ledger_id = l.id WHERE l.company_id = ?1",
        )?;
        let mut rows = stmt.query([company])?;
        while let Some(r) = rows.next()? {
            let name: String = r.get(1)?;
            let category = Category::parse(&r.get::<_, String>(2)?)?;
            let head = matches!(category, Category::Asset | Category::Liability)
                .then(|| {
                    head(
                        &name,
                        &r.get::<_, String>(4).unwrap_or_default(),
                        &r.get::<_, String>(5).unwrap_or_default(),
                    )
                })
                .flatten();
            ledgers.insert(
                r.get(0)?,
                LedgerFacts {
                    name,
                    category,
                    head,
                    group: r.get(3)?,
                },
            );
        }
        let mut stmt = conn.prepare_cached(
            "SELECT i.id, i.name, i.unit, COALESCE(d.unit_code, ''), COALESCE(d.supply_type, 'Goods') = 'Services', i.group_id
             FROM stock_items i LEFT JOIN stock_item_details d ON d.item_id = i.id WHERE i.company_id = ?1",
        )?;
        let items = stmt
            .query_map([company], |r| {
                Ok((
                    r.get(0)?,
                    ItemFacts {
                        name: r.get(1)?,
                        unit: r.get(2)?,
                        unit_code: r.get(3)?,
                        services: r.get(4)?,
                        group: r.get(5)?,
                    },
                ))
            })?
            .collect::<rusqlite::Result<_>>()?;
        let tree = |table: &str| -> Result<HashMap<i64, Option<i64>>> {
            let mut stmt = conn.prepare_cached(&format!(
                "SELECT id, parent_id FROM {table} WHERE company_id = ?1"
            ))?;
            let rows = stmt.query_map([company], |r| Ok((r.get(0)?, r.get(1)?)))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        };
        Ok(Self {
            rates,
            ledgers,
            items,
            account_groups: tree("account_groups")?,
            stock_groups: tree("stock_groups")?,
            company,
        })
    }

    fn on(&self, kind: &'static str, id: i64, date: &str) -> Option<&Rate> {
        self.rates
            .get(&(kind, id))?
            .iter()
            .rev()
            .find(|rate| rate.from.as_str() <= date)
    }

    /// The rate for an item sold or bought through a ledger. The item comes
    /// first, then its groups, the ledger, its groups and the company.
    pub fn rate(&self, item: Option<i64>, ledger: Option<i64>, date: &str) -> Option<Rate> {
        let mut chain = Vec::new();
        if let Some(item) = item {
            chain.push(self.on("StockItem", item, date));
            let mut group = self.items.get(&item).and_then(|item| item.group);
            for _ in 0..50 {
                let Some(id) = group else { break };
                chain.push(self.on("StockGroup", id, date));
                group = self.stock_groups.get(&id).copied().flatten();
            }
        }
        if let Some(ledger) = ledger {
            chain.push(self.on("Ledger", ledger, date));
            let mut group = self.ledgers.get(&ledger).and_then(|ledger| ledger.group);
            for _ in 0..50 {
                let Some(id) = group else { break };
                chain.push(self.on("AccountGroup", id, date));
                group = self.account_groups.get(&id).copied().flatten();
            }
        }
        if item.is_some() {
            chain.push(self.on("Company", self.company, date));
        }
        let known: Vec<&Rate> = chain.into_iter().flatten().collect();
        let mut found = (*known.iter().find(|rate| rate.taxability != "Unknown")?).clone();
        if found.hsn.is_empty() {
            if let Some(rate) = known.iter().find(|rate| !rate.hsn.is_empty()) {
                found.hsn.clone_from(&rate.hsn);
            }
        }
        Some(found)
    }

    /// The tax ledger for one head. With several, one named after the
    /// direction and then after the rate is preferred.
    /// A discount or rebate ledger, whose amount on a bill lowers its value.
    pub fn is_discount(&self, ledger: i64) -> bool {
        self.ledgers.get(&ledger).is_some_and(|ledger| {
            let name = ledger.name.to_lowercase();
            matches!(ledger.category, Category::Income | Category::Expense)
                && ["discount", "rebate", "scheme"]
                    .iter()
                    .any(|word| name.contains(word))
        })
    }

    /// Cash, or the customers of the counter, who stand in the shop.
    pub fn is_till(&self, ledger: i64) -> bool {
        self.ledgers.get(&ledger).is_some_and(|ledger| {
            let name = ledger.name.to_lowercase();
            name.contains("cash") || name.contains("walk-in")
        })
    }

    /// Ledgers that hold GST, with the tax each is for.
    pub fn tax_ledgers(&self) -> impl Iterator<Item = (i64, Head)> + '_ {
        self.ledgers
            .iter()
            .filter_map(|(id, ledger)| Some((*id, ledger.head?)))
    }

    pub fn tax_ledger(&self, head: Head, sale: bool, rate: i64) -> Result<i64> {
        let (own, other) = if sale {
            ("output", "input")
        } else {
            ("input", "output")
        };
        let percent = format_percent(rate);
        self.ledgers
            .iter()
            .filter(|(_, ledger)| ledger.head == Some(head))
            .min_by_key(|(id, ledger)| {
                let name = ledger.name.to_lowercase();
                let named_rate = name
                    .split(|c: char| !(c.is_ascii_digit() || c == '.'))
                    .find(|part| part.starts_with(|c: char| c.is_ascii_digit()));
                (
                    !name.contains(own),
                    name.contains(other),
                    named_rate.is_some_and(|named| named != percent),
                    named_rate.is_none(),
                    **id,
                )
            })
            .map(|(id, _)| *id)
            .ok_or_else(|| {
                Error::Validation(format!(
                    "There is no {0} ledger. Create one under Duties & Taxes and mark it as {0}",
                    head.label()
                ))
            })
    }
}

const OWNERS: [&str; 5] = [
    "Company",
    "AccountGroup",
    "Ledger",
    "StockGroup",
    "StockItem",
];

/// Who a rate is set for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RateOwner {
    Company,
    AccountGroup(i64),
    Ledger(i64),
    StockGroup(i64),
    StockItem(i64),
}

impl RateOwner {
    fn key(self, company: i64) -> (&'static str, i64) {
        match self {
            Self::Company => ("Company", company),
            Self::AccountGroup(id) => ("AccountGroup", id),
            Self::Ledger(id) => ("Ledger", id),
            Self::StockGroup(id) => ("StockGroup", id),
            Self::StockItem(id) => ("StockItem", id),
        }
    }
}

impl Store {
    /// Set the HSN and rate that apply from a date. Later dates replace
    /// earlier ones, so older invoices keep the rate they were made with.
    pub fn set_gst_rate(&self, company: i64, owner: RateOwner, rate: &Rate) -> Result<()> {
        let (kind, id) = owner.key(company);
        let table = match owner {
            RateOwner::Company => None,
            RateOwner::AccountGroup(_) => Some("account_groups"),
            RateOwner::Ledger(_) => Some("ledgers"),
            RateOwner::StockGroup(_) => Some("stock_groups"),
            RateOwner::StockItem(_) => Some("stock_items"),
        };
        if let Some(table) = table {
            let known: bool = self.conn.read_row(
                &format!("SELECT EXISTS(SELECT 1 FROM {table} WHERE id = ?1 AND company_id = ?2)"),
                params![id, company],
                |r| r.get(0),
            )?;
            if !known {
                return Err(Error::Validation(
                    "The rate is for something outside this company".into(),
                ));
            }
        }
        rate.check()?;
        let from = crate::parse_date(&rate.from)?.to_string();
        self.conn.change(
            "INSERT INTO tax_rates(company_id, owner_kind, owner_id, effective_from, hsn, taxability, rate, cess_rate, reverse_charge, above_value, above_rate)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
             ON CONFLICT(company_id, owner_kind, owner_id, effective_from) DO UPDATE SET hsn = excluded.hsn,
                taxability = excluded.taxability, rate = excluded.rate, cess_rate = excluded.cess_rate,
                reverse_charge = excluded.reverse_charge, above_value = excluded.above_value, above_rate = excluded.above_rate",
            params![company, kind, id, from, rate.hsn.trim(), rate.taxability, rate.rate, rate.cess, rate.reverse_charge,
                rate.above.map(|above| above.0), rate.above.map(|above| above.1)],
        )?;
        Ok(())
    }

    pub fn gst_rate(
        &self,
        company: i64,
        item: Option<i64>,
        ledger: Option<i64>,
        date: &str,
    ) -> Result<Option<Rate>> {
        Ok(TaxBook::load(&self.conn, company)?.rate(item, ledger, date))
    }

    pub fn set_item_supply(&self, company: i64, item: i64, services: bool) -> Result<()> {
        self.conn.change(
            "INSERT INTO stock_item_details(item_id, company_id, supply_type)
             SELECT id, company_id, ?3 FROM stock_items WHERE id = ?1 AND company_id = ?2
             ON CONFLICT(item_id) DO UPDATE SET supply_type = excluded.supply_type",
            params![item, company, if services { "Services" } else { "Goods" }],
        )?;
        Ok(())
    }

    /// Every rate in the company's books.
    pub fn gst_rates_table(&self, company: i64) -> Result<crate::tables::ReportTable> {
        use crate::tables::{ColumnKind::*, ReportTable};
        let mut table = ReportTable::new(
            "GST rates",
            &self.company_name(company)?,
            "",
            &[
                ("For", Text),
                ("Name", Text),
                ("From", Date),
                ("HSN", Text),
                ("Taxability", Text),
                ("Rate", Percent),
                ("Cess", Percent),
                ("Reverse charge", Text),
            ],
        );
        let mut stmt = self.conn.prepare_cached(
            "SELECT owner_kind, CASE owner_kind
                        WHEN 'StockItem' THEN (SELECT name FROM stock_items WHERE id = owner_id)
                        WHEN 'StockGroup' THEN (SELECT name FROM stock_groups WHERE id = owner_id)
                        WHEN 'Ledger' THEN (SELECT name FROM ledgers WHERE id = owner_id)
                        WHEN 'AccountGroup' THEN (SELECT name FROM account_groups WHERE id = owner_id)
                        ELSE '' END,
                    effective_from, hsn, taxability, rate, cess_rate, reverse_charge
             FROM tax_rates WHERE company_id = ?1 ORDER BY 1, 2 COLLATE NOCASE, 3",
        )?;
        let mut rows = stmt.query([company])?;
        while let Some(r) = rows.next()? {
            let kind = match r.get::<_, String>(0)?.as_str() {
                "StockItem" => "Item",
                "StockGroup" => "Stock group",
                "AccountGroup" => "Account group",
                "Ledger" => "Ledger",
                _ => "Company",
            };
            table.push(vec![
                kind.into(),
                r.get::<_, Option<String>>(1)?.into(),
                r.get::<_, String>(2)?.into(),
                r.get::<_, String>(3)?.into(),
                r.get::<_, String>(4)?.into(),
                r.get::<_, i64>(5)?.into(),
                r.get::<_, i64>(6)?.into(),
                if r.get::<_, bool>(7)? { "Yes" } else { "" }.into(),
            ]);
        }
        Ok(table)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gstins_and_states_are_recognised() {
        // Published examples with a correct check character.
        assert!(valid_gstin("27AAPFU0939F1ZV"));
        assert!(valid_gstin("29AAGCB7383J1Z4"));
        assert!(!valid_gstin("27AAPFU0939F1ZW"));
        assert!(!valid_gstin("27aapfu0939f1zv"));
        assert!(!valid_gstin("99AAPFU0939F1ZV"));
        assert_eq!(state_code("Jammu & Kashmir"), Some("01"));
        assert_eq!(state_code("orissa"), Some("21"));
        assert_eq!(state_code("29AAGCB7383J1Z4"), Some("29"));
        assert_eq!(state_code("Atlantis"), None);
        assert_eq!(state_name("33"), "Tamil Nadu");
        assert_eq!(parse_percent("0.25%").unwrap(), 250);
        assert_eq!(parse_percent("18").unwrap(), 18_000);
        assert!(parse_percent("-1").is_err() && parse_percent("1.0005").is_err());
        assert_eq!(
            [format_percent(2_500), format_percent(18_000)],
            ["2.5", "18"]
        );
    }

    #[test]
    fn tax_ledgers_are_found_by_name_only_when_unmarked() {
        assert_eq!(head("Output CGST @9%", "", ""), Some(Head::Central));
        assert_eq!(head("Anything", "GST", "SGST/UTGST"), Some(Head::State));
        assert_eq!(head("CGST interest", "TDS", ""), None);
        assert_eq!(head("Education cess", "", ""), None);
    }
}
