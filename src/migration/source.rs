//! Reads Tally's XML exports into plain records. Nothing here touches the
//! database. Unknown fields are ignored, and one damaged message never
//! prevents the rest of a file from being read.
use crate::{Error, Result};
use roxmltree::{Document, Node};
use rust_decimal::{prelude::ToPrimitive, Decimal, RoundingStrategy};
use std::collections::HashSet;

/// Everything read from one or more exports.
#[derive(Debug, Clone, Default)]
pub struct TallyData {
    pub company: CompanyInfo,
    pub groups: Vec<GroupRecord>,
    pub ledgers: Vec<LedgerRecord>,
    pub voucher_types: Vec<VoucherTypeRecord>,
    pub cost_centres: Vec<NamedRecord>,
    pub units: Vec<UnitRecord>,
    pub godowns: Vec<NamedRecord>,
    pub stock_groups: Vec<StockGroupRecord>,
    pub items: Vec<ItemRecord>,
    pub vouchers: Vec<VoucherRecord>,
    pub employees: Vec<EmployeeRecord>,
    /// Attendance types by lower-case name, with their kind and unit.
    pub attendance_types: std::collections::HashMap<String, (String, String)>,
    pub budgets: Vec<BudgetRecord>,
    pub registrations: Vec<RegistrationRecord>,
    /// Closing balances reported by Tally, debit positive, used for checking.
    pub ledger_closings: Vec<(String, i64)>,
    /// Closing quantity text and value reported by Tally.
    pub stock_closings: Vec<(String, String, i64)>,
    /// Messages that could not be read: (what, why, the XML).
    pub unreadable: Vec<(String, String, String)>,
    seen_masters: HashSet<(&'static str, String)>,
    seen_vouchers: HashSet<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CompanyInfo {
    pub name: String,
    pub guid: String,
    pub address: String,
    pub state: String,
    pub country: String,
    pub pincode: String,
    pub gstin: String,
    pub email: String,
    pub phone: String,
    pub books_from: Option<String>,
    pub year_from: Option<String>,
}

/// One of the company's GSTINs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RegistrationRecord {
    pub name: String,
    pub gstin: String,
    pub state: String,
    pub address: String,
    pub pincode: String,
    pub kind: String,
}

/// An amount of a pay head, debit positive.
#[derive(Debug, Clone, Default)]
pub struct AttendanceRecord {
    pub employee: String,
    pub kind: String,
    /// In hundredths.
    pub value: i64,
}

#[derive(Debug, Clone, Default)]
pub struct PayRecord {
    pub employee: String,
    pub head: String,
    pub amount: i64,
}

#[derive(Debug, Clone, Default)]
pub struct EmployeeRecord {
    pub name: String,
    pub number: String,
    pub group: String,
    pub designation: String,
    pub joined: Option<String>,
    pub left: Option<String>,
    pub uan: String,
    pub esi: String,
    pub pan: String,
    pub account: String,
    pub ifsc: String,
    /// Date a salary starts, with each pay head and its amount if Tally has one.
    pub salaries: Vec<(String, Vec<(String, i64)>)>,
}

#[derive(Debug, Clone, Default)]
pub struct BudgetLine {
    pub from: String,
    pub to: String,
    pub centre: String,
    pub account: String,
    pub group: bool,
    /// The movement of the period rather than a balance at its end.
    pub movement: bool,
    pub amount: i64,
}

/// Tally keeps budgets and scenarios as one kind of master.
#[derive(Debug, Clone, Default)]
pub struct BudgetRecord {
    pub name: String,
    pub scenario: bool,
    pub include: Vec<String>,
    pub exclude: Vec<String>,
    pub lines: Vec<BudgetLine>,
    /// Amounts for whole cost centres or stock, which have no place here.
    pub others: usize,
}

#[derive(Debug, Clone, Default)]
pub struct NamedRecord {
    pub name: String,
    /// Only cost centres have one.
    pub category: String,
    pub parent: String,
    pub guid: String,
}

#[derive(Debug, Clone, Default)]
pub struct GroupRecord {
    pub name: String,
    /// The original name when a built-in group was renamed.
    pub reserved: String,
    pub parent: String,
    pub guid: String,
    pub revenue: bool,
    pub debit_nature: bool,
    pub rates: Vec<RateRecord>,
}

#[derive(Debug, Clone, Default)]
pub struct StockGroupRecord {
    pub name: String,
    pub parent: String,
    pub guid: String,
    pub rates: Vec<RateRecord>,
}

#[derive(Debug, Clone, Default)]
pub struct OpeningBill {
    pub name: String,
    pub date: Option<String>,
    pub amount: i64,
    pub credit: String,
    pub advance: bool,
}

#[derive(Debug, Clone, Default)]
pub struct LedgerRecord {
    pub name: String,
    pub alias: String,
    pub parent: String,
    pub guid: String,
    pub opening: i64,
    pub bills: Vec<OpeningBill>,
    pub mailing_name: String,
    pub address: String,
    pub pincode: String,
    pub state: String,
    pub country: String,
    pub email: String,
    pub email_cc: String,
    pub phone: String,
    pub mobile: String,
    pub gstin: String,
    pub registration: String,
    pub pan: String,
    pub tax_type: String,
    pub duty_head: String,
    pub bill_wise: bool,
    pub cost_centres: bool,
    pub credit_period: String,
    pub bank_name: String,
    pub bank_branch: String,
    pub account_holder: String,
    pub account_number: String,
    pub ifsc: String,
    pub interest_rate: Option<i64>,
    pub deductee_type: String,
    pub nature_of_payment: String,
    pub supply_type: String,
    pub rates: Vec<RateRecord>,
    /// Set for pay heads only.
    pub pay_type: String,
    pub pay_statute: String,
    pub pay_period: String,
    /// The attendance the pay follows, and out of how many days in hundredths.
    pub pay_attendance: String,
    pub pay_days: i64,
}

#[derive(Debug, Clone, Default)]
pub struct VoucherTypeRecord {
    pub name: String,
    pub parent: String,
    pub reserved: String,
    pub guid: String,
    pub numbering: String,
    pub abbreviation: String,
    pub active: bool,
}

#[derive(Debug, Clone, Default)]
pub struct UnitRecord {
    pub name: String,
    pub formal_name: String,
    pub guid: String,
    pub decimals: u8,
    pub code: String,
    /// First unit, second unit and how many of the second make one of the first.
    pub compound: Option<(String, String, String)>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RateRecord {
    pub from: String,
    pub hsn: String,
    pub description: String,
    pub taxability: String,
    pub rate: i64,
    pub cess: i64,
    pub reverse_charge: bool,
}

#[derive(Debug, Clone, Default)]
pub struct OpeningStock {
    pub godown: String,
    pub batch: String,
    pub quantity: String,
    pub value: i64,
    pub manufactured: Option<String>,
    pub expires: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct ItemRecord {
    pub name: String,
    pub alias: String,
    pub part_number: String,
    pub parent: String,
    pub category: String,
    pub guid: String,
    pub unit: String,
    pub alternate_unit: String,
    pub description: String,
    pub supply_type: String,
    pub valuation: String,
    pub openings: Vec<OpeningStock>,
    pub rates: Vec<RateRecord>,
}

#[derive(Debug, Clone, Default)]
pub struct BillRecord {
    pub kind: String,
    pub name: String,
    pub amount: i64,
    pub credit: String,
}

#[derive(Debug, Clone, Default)]
pub struct InstrumentRecord {
    pub amount: i64,
    pub transaction_type: String,
    pub number: String,
    pub date: Option<String>,
    pub bank_date: Option<String>,
    pub payee: String,
    pub bank_name: String,
    pub branch: String,
    pub account_number: String,
    pub ifsc: String,
}

#[derive(Debug, Clone, Default)]
pub struct EntryRecord {
    pub ledger: String,
    /// Debit positive.
    pub amount: i64,
    pub party: bool,
    pub bills: Vec<BillRecord>,
    pub costs: Vec<(String, i64)>,
    pub instruments: Vec<InstrumentRecord>,
    pub hsn: String,
    /// GST rate stated on this entry, in thousandths of a percent.
    pub gst_rate: Option<i64>,
    pub taxability: String,
    pub tax_rates: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct BatchRecord {
    pub godown: String,
    pub destination: String,
    pub batch: String,
    pub actual: String,
    pub billed: String,
    pub amount: i64,
    pub tracking: String,
    pub order: String,
    pub order_due: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct StockRecord {
    pub item: String,
    /// Stock moves in when true.
    pub inward: bool,
    pub actual: String,
    pub billed: String,
    pub rate: String,
    pub discount: String,
    pub amount: i64,
    pub accounts: Vec<(String, i64)>,
    /// The ledger entry this item was nested in, for accounting-view vouchers.
    pub nested_in: Option<usize>,
    pub batches: Vec<BatchRecord>,
    pub costs: Vec<(String, i64)>,
    pub hsn: String,
    pub gst_rate: Option<i64>,
    pub cess_rate: Option<i64>,
    pub taxability: String,
    pub description: String,
}

#[derive(Debug, Clone, Default)]
pub struct VoucherRecord {
    pub guid: String,
    pub alter_id: String,
    pub voucher_type: String,
    pub date: String,
    pub number: String,
    pub reference: String,
    pub reference_date: Option<String>,
    pub narration: String,
    pub party: String,
    pub cancelled: bool,
    pub optional: bool,
    /// What a payroll voucher pays each employee.
    pub pays: Vec<PayRecord>,
    /// What an attendance voucher records.
    pub attendance: Vec<AttendanceRecord>,
    pub entries: Vec<EntryRecord>,
    pub items: Vec<StockRecord>,
    pub gstin: String,
    pub registration: String,
    /// The company's own GSTIN on it, and what Tally calls that registration.
    pub own_gstin: String,
    pub own_registration: String,
    pub own_state: String,
    pub place_of_supply: String,
    pub reverse_charge: bool,
    pub consignee: String,
    pub dispatch: String,
    pub irn: String,
    pub irn_ack_number: String,
    pub irn_ack_date: String,
    pub irn_qr: String,
    pub eway_number: String,
    pub eway_date: String,
    pub original_number: String,
    pub original_date: String,
    /// The voucher's own XML without empty fields.
    pub xml: String,
}

/// Read UTF-8 or UTF-16, with or without a byte order mark.
pub fn decode_text(bytes: &[u8]) -> Result<String> {
    let wide = |bytes: &[u8], little: bool| {
        let units = bytes.chunks_exact(2).map(|pair| {
            if little {
                u16::from_le_bytes([pair[0], pair[1]])
            } else {
                u16::from_be_bytes([pair[0], pair[1]])
            }
        });
        char::decode_utf16(units)
            .map(|unit| unit.unwrap_or(char::REPLACEMENT_CHARACTER))
            .collect::<String>()
    };
    Ok(match bytes {
        [0xff, 0xfe, rest @ ..] => wide(rest, true),
        [0xfe, 0xff, rest @ ..] => wide(rest, false),
        [0xef, 0xbb, 0xbf, rest @ ..] => String::from_utf8_lossy(rest).into_owned(),
        [first, 0, ..] if *first != 0 => wide(bytes, true),
        [0, second, ..] if *second != 0 => wide(bytes, false),
        [] => return Err(Error::Validation("The file is empty".into())),
        _ => match std::str::from_utf8(bytes) {
            Ok(text) => text.to_owned(),
            // Older Tally releases export in the Windows code page.
            Err(_) => bytes
                .iter()
                .map(|&byte| match byte {
                    0x91 | 0x92 => '\'',
                    0x93 | 0x94 => '"',
                    0x96 | 0x97 => '-',
                    0x80..=0x9f => ' ',
                    other => char::from(other),
                })
                .collect(),
        },
    })
}

/// Drop characters XML forbids. Tally writes them freely, usually as "&#4;".
fn legal_xml(text: &str) -> String {
    let allowed = |code: u32| matches!(code, 9 | 10 | 13 | 0x20..=0xd7ff | 0xe000..=0xfffd | 0x10000..=0x10ffff);
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.extend(rest[..at].chars().filter(|c| allowed(u32::from(*c))));
        rest = &rest[at..];
        let end = rest.bytes().take(12).position(|b| b == b';');
        let entity = end.map(|end| &rest[1..end]);
        match entity {
            Some(name) if name.starts_with('#') => {
                let digits = &name[1..];
                let code = digits.strip_prefix(['x', 'X']).map_or_else(
                    || digits.parse().ok(),
                    |hex| u32::from_str_radix(hex, 16).ok(),
                );
                if code.is_some_and(allowed) {
                    out.push_str(&rest[..name.len() + 2]);
                }
                rest = &rest[name.len() + 2..];
            }
            Some("amp" | "lt" | "gt" | "quot" | "apos") => {
                let len = entity.map_or(0, str::len) + 2;
                out.push_str(&rest[..len]);
                rest = &rest[len..];
            }
            _ => {
                out.push_str("&amp;");
                rest = &rest[1..];
            }
        }
    }
    out.extend(rest.chars().filter(|c| allowed(u32::from(*c))));
    out
}

fn is(node: Node<'_, '_>, name: &str) -> bool {
    node.is_element() && node.tag_name().name().eq_ignore_ascii_case(name)
}

fn children<'a, 'i>(node: Node<'a, 'i>, name: &'a str) -> impl Iterator<Item = Node<'a, 'i>> + 'a {
    node.children().filter(move |child| is(*child, name))
}

fn text(node: Node<'_, '_>, name: &str) -> String {
    children(node, name)
        .map(|child| child.text().unwrap_or_default().trim().to_owned())
        .find(|value| !value.is_empty())
        .unwrap_or_default()
}

fn first(node: Node<'_, '_>, names: &[&str]) -> String {
    names
        .iter()
        .map(|name| text(node, name))
        .find(|value| !value.is_empty())
        .unwrap_or_default()
}

/// Tally's placeholders for "nothing chosen".
fn chosen(value: String) -> String {
    let plain = value.trim();
    if [
        "not applicable",
        "any",
        "unknown",
        "not found",
        "end of list",
        "primary batch",
    ]
    .iter()
    .any(|word| plain.eq_ignore_ascii_case(word))
    {
        String::new()
    } else {
        plain.to_owned()
    }
}

fn attribute(node: Node<'_, '_>, name: &str) -> String {
    node.attributes()
        .find(|a| a.name().eq_ignore_ascii_case(name))
        .map(|a| a.value().trim().to_owned())
        .unwrap_or_default()
}

fn name_of(node: Node<'_, '_>) -> String {
    let name = attribute(node, "NAME");
    if name.is_empty() {
        text(node, "NAME")
    } else {
        name
    }
}

fn alias_of(node: Node<'_, '_>, name: &str) -> String {
    let lists = children(node, "LANGUAGENAME.LIST").flat_map(|list| children(list, "NAME.LIST"));
    for list in lists.chain(children(node, "NAME.LIST")) {
        for value in children(list, "NAME") {
            let value = value.text().unwrap_or_default().trim();
            if !value.is_empty() && !value.eq_ignore_ascii_case(name) {
                return value.to_owned();
            }
        }
    }
    String::new()
}

fn yes(node: Node<'_, '_>, name: &str) -> bool {
    text(node, name).eq_ignore_ascii_case("yes")
}

pub(crate) fn date(value: &str) -> Option<String> {
    let value = value.trim();
    ["%Y%m%d", "%Y-%m-%d", "%d-%b-%Y", "%d-%b-%y", "%d-%m-%Y"]
        .iter()
        .find_map(|format| chrono::NaiveDate::parse_from_str(value, format).ok())
        .filter(|date| chrono::Datelike::year(date) > 1900)
        .map(|date| date.format("%Y-%m-%d").to_string())
}

/// Hundredths, exactly as signed by Tally. For a foreign currency amount such
/// as "$100 @ 80/$ = 8000.00" this is the value in the books' currency.
pub(crate) fn money(value: &str) -> i64 {
    let value = value.rsplit('=').next().unwrap_or(value);
    let negative = value.contains("(-)") || value.trim_start().starts_with('-');
    let digits: String = value
        .chars()
        .filter(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    let amount = digits.trim_start_matches('.').parse::<Decimal>().ok();
    let amount = if digits.starts_with('.') {
        digits.parse::<Decimal>().ok()
    } else {
        amount
    };
    let cents = amount
        .and_then(|a| a.checked_mul(Decimal::from(100)))
        .and_then(|a| {
            a.round_dp_with_strategy(0, RoundingStrategy::MidpointAwayFromZero)
                .to_i64()
        })
        .unwrap_or(0);
    if negative {
        -cents
    } else {
        cents
    }
}

/// Thousandths of a percent.
fn percent(value: &str) -> Option<i64> {
    let number: String = value
        .chars()
        .filter(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    number
        .parse::<Decimal>()
        .ok()
        .and_then(|rate| (rate * Decimal::from(1000)).round().to_i64())
        .filter(|rate| (0..=1_000_000).contains(rate))
}

fn join_lines(node: Node<'_, '_>, list: &str, field: &str) -> String {
    children(node, list)
        .flat_map(|list| {
            children(list, field)
                .filter_map(|line| line.text())
                .map(|line| line.trim().to_owned())
                .collect::<Vec<_>>()
        })
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Total GST and cess rate from a list of duty heads.
fn duty_rates(node: Node<'_, '_>) -> (Option<i64>, Option<i64>) {
    let (mut integrated, mut halves, mut cess) = (None, None::<i64>, None);
    for rate in children(node, "RATEDETAILS.LIST") {
        let head = text(rate, "GSTRATEDUTYHEAD").to_lowercase();
        let Some(value) =
            percent(&text(rate, "GSTRATE")).filter(|_| !text(rate, "GSTRATE").is_empty())
        else {
            continue;
        };
        if head.contains("cess") {
            cess = Some(value);
        } else if head.contains("igst") || head.contains("integrated") {
            integrated = Some(value);
        } else if !head.is_empty() {
            halves = Some(halves.unwrap_or(0) + value);
        }
    }
    (integrated.or(halves), cess)
}

fn rate_records(node: Node<'_, '_>) -> Vec<RateRecord> {
    let mut rows = Vec::<RateRecord>::new();
    let from = |node| date(&text(node, "APPLICABLEFROM")).unwrap_or_else(|| "2017-07-01".into());
    for detail in children(node, "GSTDETAILS.LIST") {
        let mut row = RateRecord {
            from: from(detail),
            hsn: first(detail, &["HSNCODE", "HSNMASTERNAME"]),
            description: text(detail, "HSN"),
            taxability: chosen(text(detail, "TAXABILITY")),
            reverse_charge: yes(detail, "ISREVERSECHARGEAPPLICABLE"),
            ..Default::default()
        };
        let mut found = duty_rates(detail);
        for state in children(detail, "STATEWISEDETAILS.LIST") {
            let state = duty_rates(state);
            found = (found.0.or(state.0), found.1.or(state.1));
        }
        row.rate = found.0.unwrap_or(0).min(100_000);
        row.cess = found.1.unwrap_or(0);
        if found.0.is_some() || !row.taxability.is_empty() || !row.hsn.is_empty() {
            rows.push(row);
        }
    }
    for detail in children(node, "HSNDETAILS.LIST") {
        let hsn = first(detail, &["HSNCODE"]);
        if hsn.is_empty() {
            continue;
        }
        let start = from(detail);
        let description = text(detail, "HSN");
        let mut matched = false;
        for row in rows
            .iter_mut()
            .filter(|row| row.from >= start || row.hsn.is_empty())
        {
            row.hsn.clone_from(&hsn);
            row.description.clone_from(&description);
            matched = true;
        }
        if !matched {
            rows.push(RateRecord {
                from: start,
                hsn,
                description,
                taxability: "Unknown".into(),
                ..Default::default()
            });
        }
    }
    rows.sort_by(|a, b| a.from.cmp(&b.from));
    rows.dedup_by(|later, kept| later.from == kept.from);
    rows
}

fn state_of(value: String) -> String {
    chosen(value)
}

fn group(node: Node<'_, '_>, name: String) -> GroupRecord {
    GroupRecord {
        reserved: attribute(node, "RESERVEDNAME"),
        parent: chosen(text(node, "PARENT")),
        guid: text(node, "GUID"),
        revenue: yes(node, "ISREVENUE"),
        debit_nature: yes(node, "ISDEEMEDPOSITIVE"),
        rates: rate_records(node),
        name,
    }
}

fn ledger(node: Node<'_, '_>, name: String) -> LedgerRecord {
    let mailing = children(node, "LEDMAILINGDETAILS.LIST").last();
    let registration = children(node, "LEDGSTREGDETAILS.LIST").last();
    let payment = children(node, "PAYMENTDETAILS.LIST").next();
    let from = |detail: Option<Node<'_, '_>>, names: &[&str]| {
        detail.map(|node| first(node, names)).unwrap_or_default()
    };
    let or = |value: String, other: &[&str]| {
        if value.is_empty() {
            first(node, other)
        } else {
            value
        }
    };
    let address = mailing
        .map(|node| join_lines(node, "ADDRESS.LIST", "ADDRESS"))
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| join_lines(node, "ADDRESS.LIST", "ADDRESS"));
    let mailing_names = join_lines(node, "MAILINGNAME.LIST", "MAILINGNAME");
    LedgerRecord {
        alias: alias_of(node, &name),
        parent: chosen(text(node, "PARENT")),
        guid: text(node, "GUID"),
        opening: -money(&text(node, "OPENINGBALANCE")),
        bills: children(node, "BILLALLOCATIONS.LIST")
            .filter(|bill| !text(*bill, "NAME").is_empty())
            .map(|bill| OpeningBill {
                name: text(bill, "NAME"),
                date: date(&text(bill, "BILLDATE")),
                amount: -money(&first(bill, &["OPENINGBALANCE", "AMOUNT"])),
                credit: text(bill, "BILLCREDITPERIOD"),
                advance: yes(bill, "ISADVANCE"),
            })
            .collect(),
        mailing_name: or(
            from(mailing, &["MAILINGNAME"]),
            &["MAILINGNAME", "MAILINGNAMENATIVE"],
        )
        .lines()
        .next()
        .map_or_else(
            || mailing_names.lines().next().unwrap_or_default().to_owned(),
            str::to_owned,
        ),
        address,
        pincode: or(from(mailing, &["PINCODE"]), &["PINCODE"]),
        state: state_of(or(
            from(mailing, &["STATE"]),
            &["LEDSTATENAME", "STATENAME"],
        )),
        country: chosen(or(
            from(mailing, &["COUNTRY"]),
            &["COUNTRYNAME", "COUNTRYOFRESIDENCE"],
        )),
        email: text(node, "EMAIL"),
        email_cc: text(node, "EMAILCC"),
        phone: text(node, "LEDGERPHONE"),
        mobile: text(node, "LEDGERMOBILE"),
        gstin: or(from(registration, &["GSTIN"]), &["PARTYGSTIN", "GSTIN"]),
        registration: chosen(or(
            from(registration, &["GSTREGISTRATIONTYPE"]),
            &["GSTREGISTRATIONTYPE"],
        )),
        pan: text(node, "INCOMETAXNUMBER"),
        tax_type: chosen(text(node, "TAXTYPE")),
        duty_head: chosen(text(node, "GSTDUTYHEAD")),
        bill_wise: yes(node, "ISBILLWISEON"),
        cost_centres: yes(node, "ISCOSTCENTRESON"),
        credit_period: text(node, "BILLCREDITPERIOD"),
        bank_name: {
            let own = first(node, &["BANKINGCONFIGBANK", "BANKNAME"]);
            chosen(if own.is_empty() {
                from(payment, &["BANKNAME"])
            } else {
                own
            })
        },
        bank_branch: first(node, &["BRANCHNAME", "BANKBRANCHNAME"]),
        account_holder: text(node, "BANKACCHOLDERNAME"),
        account_number: {
            let own = first(node, &["BANKDETAILS", "BANKACCOUNTNUMBER"]);
            if own.is_empty() {
                from(payment, &["ACCOUNTNUMBER"])
            } else {
                own
            }
        },
        ifsc: {
            let own = first(node, &["IFSCODE", "IFSC"]);
            if own.is_empty() {
                from(payment, &["IFSCODE", "IFSC"])
            } else {
                own
            }
        },
        interest_rate: children(node, "INTERESTCOLLECTION.LIST")
            .find_map(|list| percent(&text(list, "INTERESTRATE")).filter(|rate| *rate > 0)),
        deductee_type: chosen(first(node, &["TDSDEDUCTEETYPE", "TDSDEDUCTEETYPEMST"])),
        nature_of_payment: chosen(first(node, &["TDSRATENAME", "NATUREOFPAYMENT"])),
        supply_type: chosen(text(node, "GSTTYPEOFSUPPLY")),
        rates: rate_records(node),
        pay_type: if yes(node, "FORPAYROLL") {
            chosen(text(node, "PAYTYPE"))
        } else {
            String::new()
        },
        pay_statute: chosen(text(node, "PAYSTATTYPE")),
        pay_period: chosen(text(node, "CALCULATIONPERIOD")),
        pay_attendance: chosen(text(node, "ATTENDANCETYPE")),
        pay_days: money(&text(node, "CALCULATIONBASIS")),
        name,
    }
}

fn unit(node: Node<'_, '_>, name: String) -> UnitRecord {
    let simple = !text(node, "ISSIMPLEUNIT").eq_ignore_ascii_case("no");
    UnitRecord {
        formal_name: text(node, "ORIGINALNAME"),
        guid: text(node, "GUID"),
        decimals: text(node, "DECIMALPLACES").parse().unwrap_or(0),
        code: children(node, "REPORTINGUQCDETAILS.LIST")
            .last()
            .map(|list| chosen(text(list, "REPORTINGUQCNAME")))
            .unwrap_or_default(),
        compound: (!simple).then(|| {
            (
                text(node, "BASEUNITS"),
                text(node, "ADDITIONALUNITS"),
                text(node, "CONVERSION"),
            )
        }),
        name,
    }
}

fn item(node: Node<'_, '_>, name: String) -> ItemRecord {
    let mut openings: Vec<_> = children(node, "BATCHALLOCATIONS.LIST")
        .map(|batch| OpeningStock {
            godown: chosen(text(batch, "GODOWNNAME")),
            batch: chosen(text(batch, "BATCHNAME")),
            quantity: text(batch, "OPENINGBALANCE"),
            value: -money(&text(batch, "OPENINGVALUE")),
            manufactured: date(&text(batch, "MFDON")),
            expires: date(&text(batch, "EXPIRYPERIOD")),
        })
        .filter(|row| !row.quantity.is_empty())
        .collect();
    if openings.is_empty() && !text(node, "OPENINGBALANCE").is_empty() {
        openings.push(OpeningStock {
            quantity: text(node, "OPENINGBALANCE"),
            value: -money(&text(node, "OPENINGVALUE")),
            ..Default::default()
        });
    }
    ItemRecord {
        alias: alias_of(node, &name),
        part_number: join_lines(node, "MAILINGNAME.LIST", "MAILINGNAME"),
        parent: chosen(text(node, "PARENT")),
        category: chosen(text(node, "CATEGORY")),
        guid: text(node, "GUID"),
        unit: chosen(text(node, "BASEUNITS")),
        alternate_unit: chosen(text(node, "ADDITIONALUNITS")),
        description: text(node, "DESCRIPTION"),
        supply_type: chosen(text(node, "GSTTYPEOFSUPPLY")),
        valuation: chosen(text(node, "VALUATIONMETHOD")),
        openings,
        rates: rate_records(node),
        name,
    }
}

fn employee(node: Node<'_, '_>, name: &str) -> EmployeeRecord {
    let payment = children(node, "PAYMENTDETAILS.LIST").last();
    let bank = |own: &str, listed: &str| {
        let value = text(node, own);
        match payment {
            Some(payment) if value.is_empty() => text(payment, listed),
            _ => value,
        }
    };
    let number = join_lines(node, "MAILINGNAME.LIST", "MAILINGNAME");
    let number = number.lines().next().unwrap_or_default().trim();
    EmployeeRecord {
        name: name.to_owned(),
        number: if number.eq_ignore_ascii_case(name) {
            String::new()
        } else {
            number.to_owned()
        },
        group: chosen(text(node, "PARENT")),
        designation: text(node, "DESIGNATION"),
        joined: date(&text(node, "DATEOFJOIN")),
        left: date(&text(node, "DEACTIVATIONDATE")),
        uan: text(node, "UANNUMBER"),
        esi: text(node, "ESINUMBER"),
        pan: text(node, "PANNUMBER"),
        account: bank("BANKACCOUNTNUMBER", "ACCOUNTNUMBER"),
        ifsc: bank("IFSCODE", "IFSCODE"),
        salaries: children(node, "EMPLOYEEPERIOD.LIST")
            .filter_map(|period| {
                let lines = children(period, "EMPLOYEERATE.LIST")
                    .map(|line| {
                        let rate = text(line, "EMPRATE");
                        let amount = rate.split('/').next().unwrap_or_default();
                        (text(line, "NAME"), money(amount).abs())
                    })
                    .filter(|(head, _)| !head.is_empty())
                    .collect::<Vec<_>>();
                Some((date(&text(period, "PERIODFROM"))?, lines))
            })
            .filter(|(_, lines)| !lines.is_empty())
            .collect(),
    }
}

fn budget(node: Node<'_, '_>, name: String) -> BudgetRecord {
    let names = |list: &str| {
        children(node, list)
            .flat_map(|list| children(list, "NAME"))
            .filter_map(|name| name.text())
            .map(|name| name.trim().to_owned())
            .filter(|name| !name.is_empty())
            .collect()
    };
    let mut record = BudgetRecord {
        name,
        scenario: yes(node, "ISSCENARIO"),
        include: names("INCLUDELIST.LIST"),
        exclude: names("EXCLUDELIST.LIST"),
        ..Default::default()
    };
    for period in children(node, "BUDGETPERIODS.LIST") {
        let (Some(from), Some(to)) = (
            date(&text(period, "STARTINGFROM")),
            date(&text(period, "ENDINGAT")),
        ) else {
            continue;
        };
        for (list, group) in [
            ("GROUPALLOCATIONS.LIST", true),
            ("ACCOUNTINGALLOCATIONS.LIST", false),
        ] {
            for line in children(period, list).filter(|line| !text(*line, "NAME").is_empty()) {
                record.lines.push(BudgetLine {
                    from: from.clone(),
                    to: to.clone(),
                    centre: chosen(text(line, "BUDGETCOSTCENTRE")),
                    account: text(line, "NAME"),
                    group,
                    movement: yes(line, "ISTRANSACTION"),
                    amount: money(&text(line, "AMOUNT")).abs(),
                });
            }
        }
        record.others += ["COSTCENTREALLOCATIONS.LIST", "INVENTORYALLOCATIONS.LIST"]
            .into_iter()
            .flat_map(|list| children(period, list))
            .filter(|line| !text(*line, "NAME").is_empty())
            .count();
    }
    record
}

fn cost_shares(node: Node<'_, '_>) -> Vec<(String, i64)> {
    children(node, "CATEGORYALLOCATIONS.LIST")
        .flat_map(|category| children(category, "COSTCENTREALLOCATIONS.LIST"))
        .map(|share| (text(share, "NAME"), -money(&text(share, "AMOUNT"))))
        .filter(|(name, amount)| !name.is_empty() && *amount != 0)
        .collect()
}

fn entry(node: Node<'_, '_>) -> EntryRecord {
    EntryRecord {
        ledger: text(node, "LEDGERNAME"),
        amount: -money(&text(node, "AMOUNT")),
        party: yes(node, "ISPARTYLEDGER"),
        bills: children(node, "BILLALLOCATIONS.LIST")
            .map(|bill| BillRecord {
                kind: text(bill, "BILLTYPE"),
                name: text(bill, "NAME"),
                amount: -money(&text(bill, "AMOUNT")),
                credit: text(bill, "BILLCREDITPERIOD"),
            })
            .filter(|bill| bill.amount != 0)
            .collect(),
        costs: cost_shares(node),
        instruments: children(node, "BANKALLOCATIONS.LIST")
            .map(|bank| InstrumentRecord {
                amount: -money(&text(bank, "AMOUNT")),
                transaction_type: chosen(text(bank, "TRANSACTIONTYPE")),
                number: first(bank, &["INSTRUMENTNUMBER", "UNIQUEREFERENCENUMBER"]),
                date: date(&first(bank, &["INSTRUMENTDATE", "DATE"])),
                bank_date: date(&text(bank, "BANKERSDATE")),
                payee: first(bank, &["PAYMENTFAVOURING", "BANKPARTYNAME"]),
                bank_name: chosen(text(bank, "BANKNAME")),
                branch: first(bank, &["BANKBRANCHNAME", "BRANCHNAME"]),
                account_number: text(bank, "ACCOUNTNUMBER"),
                ifsc: text(bank, "IFSCODE"),
            })
            .filter(|bank| bank.amount != 0)
            .collect(),
        hsn: first(node, &["GSTHSNNAME", "HSNCODE"]),
        gst_rate: duty_rates(node).0,
        taxability: chosen(text(node, "GSTOVRDNTAXABILITY")),
        tax_rates: join_lines(node, "BASICRATEOFINVOICETAX.LIST", "BASICRATEOFINVOICETAX")
            .lines()
            .map(|line| line.trim().to_owned())
            .collect(),
    }
}

/// Tally states a second measure after "=", for example "10 Nos = 1 Box".
fn quantity_text(value: String) -> String {
    value
        .split('=')
        .next()
        .unwrap_or_default()
        .replace(',', "")
        .trim()
        .to_owned()
}

fn stock(node: Node<'_, '_>, nested_in: Option<usize>, inward: Option<bool>) -> StockRecord {
    let (gst_rate, cess_rate) = duty_rates(node);
    let mut costs = Vec::new();
    let accounts = children(node, "ACCOUNTINGALLOCATIONS.LIST")
        .map(|account| {
            costs.extend(cost_shares(account));
            (
                text(account, "LEDGERNAME"),
                -money(&text(account, "AMOUNT")),
            )
        })
        .filter(|(ledger, _)| !ledger.is_empty())
        .collect();
    StockRecord {
        item: text(node, "STOCKITEMNAME"),
        inward: inward.unwrap_or_else(|| yes(node, "ISDEEMEDPOSITIVE")),
        actual: quantity_text(text(node, "ACTUALQTY")),
        billed: quantity_text(text(node, "BILLEDQTY")),
        rate: text(node, "RATE").replace(',', ""),
        discount: text(node, "DISCOUNT"),
        amount: -money(&text(node, "AMOUNT")),
        accounts,
        nested_in,
        batches: children(node, "BATCHALLOCATIONS.LIST")
            .map(|batch| BatchRecord {
                godown: chosen(text(batch, "GODOWNNAME")),
                destination: chosen(text(batch, "DESTINATIONGODOWNNAME")),
                batch: chosen(text(batch, "BATCHNAME")),
                actual: quantity_text(text(batch, "ACTUALQTY")),
                billed: quantity_text(text(batch, "BILLEDQTY")),
                amount: -money(&text(batch, "AMOUNT")),
                tracking: chosen(text(batch, "TRACKINGNUMBER")),
                order: chosen(text(batch, "ORDERNO")),
                order_due: date(&text(batch, "ORDERDUEDATE")),
            })
            .filter(|batch| {
                !(batch.actual.is_empty() && batch.billed.is_empty() && batch.amount == 0)
            })
            .collect(),
        costs,
        hsn: first(node, &["GSTHSNNAME", "HSNCODE"]),
        gst_rate,
        cess_rate,
        taxability: chosen(text(node, "GSTOVRDNTAXABILITY")),
        description: join_lines(node, "BASICUSERDESCRIPTION.LIST", "BASICUSERDESCRIPTION"),
    }
}

/// Repeat an element without its empty and switched-off fields.
fn compact(node: Node<'_, '_>, out: &mut String) {
    let name = node.tag_name().name();
    let start = out.len();
    out.push('<');
    out.push_str(name);
    for a in node
        .attributes()
        .filter(|a| !a.value().trim().is_empty() && a.name() != "TYPE")
    {
        out.push_str(&format!(
            " {}=\"{}\"",
            a.name(),
            crate::tables::escape(a.value())
        ));
    }
    out.push('>');
    let body = out.len();
    for child in node.children() {
        if child.is_element() {
            compact(child, out);
        } else if let Some(value) = child.text().map(str::trim).filter(|v| !v.is_empty()) {
            out.push_str(&crate::tables::escape(value));
        }
    }
    if out.len() == body || &out[body..] == "No" {
        out.truncate(start);
    } else {
        out.push_str(&format!("</{name}>"));
    }
}

fn voucher(node: Node<'_, '_>) -> Result<VoucherRecord> {
    let mut xml = String::new();
    compact(node, &mut xml);
    let voucher_type = {
        let own = text(node, "VOUCHERTYPENAME");
        if own.is_empty() {
            attribute(node, "VCHTYPE")
        } else {
            own
        }
    };
    let when = [text(node, "DATE"), attribute(node, "DATE")]
        .iter()
        .find_map(|value| date(value))
        .ok_or_else(|| Error::Validation("The voucher has no readable date".into()))?;
    let mut entries = Vec::new();
    let mut items = Vec::new();
    // Tally can state the same entries twice under two list names.
    let list = ["ALLLEDGERENTRIES.LIST", "LEDGERENTRIES.LIST"]
        .into_iter()
        .find(|name| children(node, name).any(|e| !text(e, "LEDGERNAME").is_empty()));
    for source in list.into_iter().flat_map(|name| children(node, name)) {
        let record = entry(source);
        if record.ledger.is_empty() {
            continue;
        }
        let index = entries.len();
        entries.push(record);
        items.extend(
            children(source, "INVENTORYALLOCATIONS.LIST")
                .map(|row| stock(row, Some(index), None))
                .filter(|row| !row.item.is_empty()),
        );
    }
    let pays: Vec<PayRecord> = children(node, "CATEGORYENTRY.LIST")
        .flat_map(|category| children(category, "EMPLOYEEENTRIES.LIST"))
        .flat_map(|person| {
            let employee = text(person, "EMPLOYEENAME");
            children(person, "PAYHEADALLOCATIONS.LIST").map(move |line| PayRecord {
                employee: employee.clone(),
                head: text(line, "PAYHEADNAME"),
                amount: -money(&text(line, "AMOUNT")),
            })
        })
        .filter(|pay| !pay.head.is_empty() && pay.amount != 0)
        .collect();
    // The pay heads can be stated by employee only, beside the ledger that
    // the salary is owed to.
    let owed: i128 = entries.iter().map(|e| i128::from(e.amount)).sum();
    if owed != 0 && owed + pays.iter().map(|p| i128::from(p.amount)).sum::<i128>() == 0 {
        for pay in &pays {
            let share = (pay.employee.clone(), pay.amount);
            match entries.iter_mut().find(|e| e.ledger == pay.head) {
                Some(entry) => {
                    entry.amount += pay.amount;
                    entry.costs.push(share);
                }
                None => entries.push(EntryRecord {
                    ledger: pay.head.clone(),
                    amount: pay.amount,
                    costs: vec![share],
                    ..Default::default()
                }),
            }
        }
    }
    let list = ["ALLINVENTORYENTRIES.LIST", "INVENTORYENTRIES.LIST"]
        .into_iter()
        .find(|name| children(node, name).any(|e| !text(e, "STOCKITEMNAME").is_empty()));
    for (name, inward) in list.into_iter().map(|name| (name, None)).chain([
        ("INVENTORYENTRIESIN.LIST", Some(true)),
        ("INVENTORYENTRIESOUT.LIST", Some(false)),
    ]) {
        items.extend(
            children(node, name)
                .map(|row| stock(row, None, inward))
                .filter(|row| !row.item.is_empty()),
        );
    }
    let guid = {
        let own = text(node, "GUID");
        // Vouchers sent from here keep the identity they were sent with.
        if own.is_empty() || attribute(node, "REMOTEID").starts_with("balance-") {
            attribute(node, "REMOTEID")
        } else {
            own
        }
    };
    let consignee = [
        text(node, "BASICBUYERNAME"),
        join_lines(node, "BASICBUYERADDRESS.LIST", "BASICBUYERADDRESS"),
        first(node, &["CONSIGNEESTATENAME"]),
        first(node, &["CONSIGNEEGSTIN"]),
    ];
    let dispatch = [
        ("Dispatched through", first(node, &["BASICSHIPPEDBY"])),
        ("Destination", first(node, &["BASICFINALDESTINATION"])),
        ("Document", first(node, &["BASICSHIPDOCUMENTNO"])),
        ("Vehicle", first(node, &["BASICSHIPVESSELNO"])),
    ];
    let bill = children(node, "EWAYBILLDETAILS.LIST").next();
    Ok(VoucherRecord {
        guid: if guid.is_empty() {
            use sha2::Digest;
            let digest = sha2::Sha256::digest(xml.as_bytes());
            format!(
                "file-{}",
                digest
                    .iter()
                    .take(16)
                    .map(|b| format!("{b:02x}"))
                    .collect::<String>()
            )
        } else {
            guid
        },
        alter_id: text(node, "ALTERID"),
        voucher_type,
        date: when,
        number: text(node, "VOUCHERNUMBER"),
        reference: text(node, "REFERENCE"),
        reference_date: date(&text(node, "REFERENCEDATE")),
        narration: text(node, "NARRATION"),
        party: first(node, &["PARTYLEDGERNAME", "PARTYNAME"]),
        cancelled: yes(node, "ISCANCELLED"),
        optional: yes(node, "ISOPTIONAL"),
        pays,
        attendance: children(node, "ATTENDANCEENTRIES.LIST")
            .filter(|line| !text(*line, "ATTDTYPETIMEVALUE").is_empty())
            .map(|line| AttendanceRecord {
                employee: text(line, "NAME"),
                kind: text(line, "ATTENDANCETYPE"),
                value: money(&text(line, "ATTDTYPETIMEVALUE")),
            })
            .collect(),
        entries,
        items,
        gstin: text(node, "PARTYGSTIN"),
        registration: chosen(text(node, "GSTREGISTRATIONTYPE")),
        own_gstin: text(node, "CMPGSTIN").to_uppercase(),
        own_registration: text(node, "GSTREGISTRATION"),
        own_state: chosen(text(node, "CMPGSTSTATE")),
        place_of_supply: chosen(first(node, &["PLACEOFSUPPLY", "STATENAME"])),
        reverse_charge: yes(node, "ISREVERSECHARGEAPPLICABLE"),
        consignee: consignee
            .into_iter()
            .filter(|line| !line.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        dispatch: dispatch
            .into_iter()
            .filter(|(_, value)| !value.is_empty())
            .map(|(label, value)| format!("{label}: {value}"))
            .collect::<Vec<_>>()
            .join("\n"),
        irn: text(node, "IRN"),
        irn_ack_number: text(node, "IRNACKNO"),
        irn_ack_date: date(&text(node, "IRNACKDATE")).unwrap_or_default(),
        irn_qr: text(node, "IRNQRCODE"),
        eway_number: bill.map(|b| text(b, "BILLNUMBER")).unwrap_or_default(),
        eway_date: bill
            .and_then(|b| date(&text(b, "BILLDATE")))
            .unwrap_or_default(),
        original_number: first(node, &["ORIGINALINVOICENUMBER", "ORIGINALINVNO"]),
        original_date: date(&first(node, &["ORIGINALINVOICEDATE", "ORIGINALINVDATE"]))
            .unwrap_or_default(),
        xml,
    })
}

impl TallyData {
    /// Add one export. Later copies of a record already read are ignored.
    pub fn read(&mut self, bytes: &[u8]) -> Result<()> {
        let text = decode_text(bytes)?;
        let mut rest = text.as_str();
        let mut messages = 0;
        while let Some(start) = rest.find("<TALLYMESSAGE") {
            rest = &rest[start..];
            let Some(end) = rest.find("</TALLYMESSAGE>") else {
                break;
            };
            let end = end + "</TALLYMESSAGE>".len();
            self.read_message(&rest[..end]);
            messages += 1;
            rest = &rest[end..];
        }
        if messages > 0 {
            if rest.starts_with("<TALLYMESSAGE") {
                self.unreadable.push((
                    "End of file".into(),
                    "The file stops in the middle of a record. Export it again.".into(),
                    rest.chars().take(4000).collect(),
                ));
            }
            return Ok(());
        }
        let clean = legal_xml(&text);
        let document = Document::parse_with_options(
            &clean,
            roxmltree::ParsingOptions {
                allow_dtd: false,
                ..Default::default()
            },
        )
        .map_err(|error| {
            Error::Validation(format!("This is not a readable Tally XML file: {error}"))
        })?;
        let mut found = false;
        for node in document.descendants().filter(|n| n.is_element()) {
            if node
                .ancestors()
                .skip(1)
                .any(|parent| is(parent, "CMPINFO") || is(parent, "VOUCHER"))
            {
                continue;
            }
            found |= self.record(node);
        }
        if let Some(problem) = document.descendants().find(|n| is(*n, "LINEERROR")) {
            return Err(Error::Validation(format!(
                "Tally answered: {}",
                problem.text().unwrap_or_default().trim()
            )));
        }
        if !found
            && document
                .descendants()
                .all(|n| !is(n, "COLLECTION") && !is(n, "REQUESTDATA"))
        {
            return Err(Error::Validation(
                "No Tally masters or vouchers were found in this file".into(),
            ));
        }
        Ok(())
    }

    fn read_message(&mut self, message: &str) {
        let clean = format!("<M xmlns:UDF=\"TallyUDF\">{}</M>", legal_xml(message));
        match Document::parse(&clean) {
            Ok(document) => {
                for message in document.root_element().children() {
                    for node in message.children().filter(|n| n.is_element()) {
                        self.record(node);
                    }
                }
            }
            Err(error) => {
                let name = clean
                    .split_once("NAME=\"")
                    .and_then(|(_, rest)| rest.split_once('"'))
                    .map_or("A record", |(name, _)| name)
                    .to_owned();
                self.unreadable
                    .push((name, format!("Damaged XML: {error}"), clean));
            }
        }
    }

    fn new_master(&mut self, kind: &'static str, name: &str) -> bool {
        !name.is_empty() && self.seen_masters.insert((kind, name.to_lowercase()))
    }

    fn record(&mut self, node: Node<'_, '_>) -> bool {
        let tag = node.tag_name().name().to_ascii_uppercase();
        if tag == "VOUCHER" {
            if !node.has_children() || !node.children().any(|n| n.is_element()) {
                return false;
            }
            match voucher(node) {
                Ok(record) => {
                    if self.seen_vouchers.insert(record.guid.to_lowercase()) {
                        self.vouchers.push(record);
                    }
                }
                Err(error) => {
                    let mut xml = String::new();
                    compact(node, &mut xml);
                    self.unreadable.push((
                        format!("Voucher {}", text(node, "VOUCHERNUMBER")),
                        error.to_string(),
                        xml,
                    ));
                }
            }
            return true;
        }
        let name = name_of(node);
        if name.is_empty() {
            return false;
        }
        let closing = children(node, "CLOSINGBALANCE").next().is_some();
        match tag.as_str() {
            "COMPANY" => {
                let info = &mut self.company;
                info.name = name;
                let keep = |slot: &mut String, value: String| {
                    if !value.is_empty() {
                        *slot = value;
                    }
                };
                keep(&mut info.guid, text(node, "GUID"));
                keep(
                    &mut info.address,
                    join_lines(node, "ADDRESS.LIST", "ADDRESS"),
                );
                keep(&mut info.state, chosen(text(node, "STATENAME")));
                keep(
                    &mut info.country,
                    chosen(first(node, &["COUNTRYNAME", "COUNTRYOFRESIDENCE"])),
                );
                keep(&mut info.pincode, text(node, "PINCODE"));
                keep(
                    &mut info.gstin,
                    first(node, &["GSTREGISTRATIONNUMBER", "GSTIN", "PARTYGSTIN"]),
                );
                keep(&mut info.email, text(node, "EMAIL"));
                keep(
                    &mut info.phone,
                    first(node, &["PHONENUMBER", "MOBILENUMBER"]),
                );
                info.books_from = date(&text(node, "BOOKSFROM")).or(info.books_from.take());
                info.year_from = date(&text(node, "STARTINGFROM")).or(info.year_from.take());
            }
            "GROUP" => {
                if self.new_master("group", &name) {
                    self.groups.push(group(node, name));
                }
            }
            "LEDGER" => {
                if closing {
                    if self.new_master("ledger closing", &name) {
                        let amount = -money(&text(node, "CLOSINGBALANCE"));
                        self.ledger_closings.push((name, amount));
                    }
                } else if self.new_master("ledger", &name) {
                    self.ledgers.push(ledger(node, name));
                }
            }
            "STOCKITEM" => {
                if closing {
                    if self.new_master("stock closing", &name) {
                        self.stock_closings.push((
                            name,
                            quantity_text(text(node, "CLOSINGBALANCE")),
                            money(&text(node, "CLOSINGVALUE")).abs(),
                        ));
                    }
                } else if self.new_master("item", &name) {
                    self.items.push(item(node, name));
                }
            }
            "VOUCHERTYPE" => {
                if self.new_master("voucher type", &name) {
                    self.voucher_types.push(VoucherTypeRecord {
                        parent: text(node, "PARENT"),
                        reserved: attribute(node, "RESERVEDNAME"),
                        guid: text(node, "GUID"),
                        numbering: text(node, "NUMBERINGMETHOD"),
                        abbreviation: text(node, "MAILINGNAME"),
                        active: !text(node, "ISACTIVE").eq_ignore_ascii_case("no"),
                        name,
                    });
                }
            }
            "UNIT" => {
                if self.new_master("unit", &name) {
                    self.units.push(unit(node, name));
                }
            }
            "STOCKGROUP" => {
                if self.new_master("stock group", &name) {
                    self.stock_groups.push(StockGroupRecord {
                        parent: chosen(text(node, "PARENT")),
                        guid: text(node, "GUID"),
                        rates: rate_records(node),
                        name,
                    });
                }
            }
            "TAXUNIT" => {
                let gstin = text(node, "GSTREGNUMBER").to_uppercase();
                if !gstin.is_empty() && self.new_master("registration", &name) {
                    let latest = children(node, "GSTREGISTRATIONDETAILS.LIST").last();
                    let detail = |field| latest.map_or_else(String::new, |n| text(n, field));
                    self.registrations.push(RegistrationRecord {
                        gstin,
                        state: chosen(detail("STATE")),
                        kind: chosen(detail("REGISTRATIONTYPE")),
                        address: join_lines(node, "ADDRESS.LIST", "ADDRESS"),
                        pincode: text(node, "PINCODE"),
                        name,
                    });
                }
            }
            "BUDGET" => {
                if self.new_master("budget", &name) {
                    self.budgets.push(budget(node, name));
                }
            }
            "ATTENDANCETYPE" => {
                self.attendance_types.insert(
                    name.to_lowercase(),
                    (
                        text(node, "ATTENDANCEPRODUCTIONTYPE").to_lowercase(),
                        text(node, "ATTENDANCEPERIOD").to_lowercase(),
                    ),
                );
            }
            "GODOWN" | "COSTCENTRE" => {
                let godown = tag == "GODOWN";
                if !godown
                    && yes(node, "FORPAYROLL")
                    && !yes(node, "ISEMPLOYEEGROUP")
                    && self.new_master("employee", &name)
                {
                    self.employees.push(employee(node, &name));
                }
                if self.new_master(if godown { "godown" } else { "cost centre" }, &name) {
                    let record = NamedRecord {
                        parent: chosen(text(node, "PARENT")),
                        category: chosen(text(node, "CATEGORY")),
                        guid: text(node, "GUID"),
                        name,
                    };
                    if godown {
                        self.godowns.push(record);
                    } else {
                        self.cost_centres.push(record);
                    }
                }
            }
            _ => return false,
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MASTERS: &[u8] = include_bytes!("../../tests/fixtures/tally/all_masters.xml");
    const VOUCHERS: &[u8] = include_bytes!("../../tests/fixtures/tally/voucher_register.xml");

    #[test]
    fn reads_a_real_export() {
        let mut data = TallyData::default();
        data.read(MASTERS).unwrap();
        data.read(VOUCHERS).unwrap();
        assert!(data.unreadable.is_empty(), "{:?}", data.unreadable);
        assert_eq!(data.vouchers.len(), 12);
        assert_eq!(data.items.len(), 2);
        assert!(data.ledgers.iter().any(|l| l.name == "HDFC Bank"));
        let type_ = data
            .voucher_types
            .iter()
            .find(|t| t.name == "Tax Invoice")
            .unwrap();
        assert_eq!(type_.parent, "Sales");
        data.read(VOUCHERS).unwrap();
        assert_eq!(data.vouchers.len(), 12, "a second copy must be ignored");
    }

    #[test]
    fn reads_amounts_and_characters_the_way_tally_writes_them() {
        assert_eq!(money("-5000.00"), -500_000);
        assert_eq!(money("$100 @ \u{20b9} 80.5/$ = \u{20b9} 8050.00"), 805_000);
        assert_eq!(money("-$100 @ 80/$ = -8000.00"), -800_000);
        assert_eq!(
            legal_xml("a&#4; b&#x4;c &amp; d&e &#65;\u{4}"),
            "a bc &amp; d&amp;e &#65;"
        );
        let wide: Vec<u8> = "<A>\u{20b9}</A>"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        assert_eq!(decode_text(&wide).unwrap(), "<A>\u{20b9}</A>");
    }

    #[test]
    fn a_damaged_record_does_not_hide_the_others() {
        let mut data = TallyData::default();
        data.read(b"<ENVELOPE><TALLYMESSAGE><LEDGER NAME=\"Bad\"><X></LEDGER></TALLYMESSAGE><TALLYMESSAGE><LEDGER NAME=\"Good\"><PARENT>&#4; Primary</PARENT></LEDGER></TALLYMESSAGE></ENVELOPE>").unwrap();
        assert_eq!(data.ledgers.len(), 1);
        assert_eq!(data.unreadable[0].0, "Bad");
    }
}
