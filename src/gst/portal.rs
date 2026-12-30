//! Files exchanged with the GST, e-invoice and e-way bill portals.
use super::{rates::*, supplies::Supply};
use crate::sharing::Cached as _;
use crate::{
    details::write_voucher_details,
    reports::Period,
    tables::{Cell, ColumnKind::*, ReportTable, RowStyle},
    Error, Result, Store,
};
use serde_json::{json, Value};
use std::collections::HashMap;

/// How goods travel, for an e-way bill.
#[derive(Debug, Clone, Default)]
pub struct Transport {
    pub distance: u32,
    /// "Road", "Rail", "Air" or "Ship".
    pub mode: String,
    pub vehicle: String,
    pub transporter: String,
    pub transporter_id: String,
    pub document: String,
    pub document_date: String,
}

struct Address {
    name: String,
    gstin: String,
    address: [String; 2],
    place: String,
    pin: i64,
    state: String,
    phone: String,
    email: String,
}

/// Split an address into the two lines and the place the portals ask for.
fn split_address(text: &str) -> ([String; 2], String) {
    let parts: Vec<&str> = text
        .split(['\n', ','])
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect();
    let clip = |text: String| text.chars().take(100).collect::<String>();
    match parts.as_slice() {
        [] => Default::default(),
        [one] => ([clip((*one).into()), String::new()], clip((*one).into())),
        [first @ .., last] => {
            let half = first.len().div_ceil(2);
            (
                [
                    clip(first[..half].join(", ")),
                    clip(first[half..].join(", ")),
                ],
                clip((*last).into()),
            )
        }
    }
}

fn rupees(hundredths: i64) -> Value {
    json!(hundredths as f64 / 100.0)
}

fn day(date: &str) -> String {
    let mut parts: Vec<&str> = date.split('-').collect();
    parts.reverse();
    parts.join("/")
}

/// Invoice numbers compared the way people write them: case, punctuation and
/// leading zeros do not matter.
pub(super) fn plain_number(text: &str) -> String {
    let mut out = String::new();
    let mut digits = String::new();
    for c in text.to_uppercase().chars().chain(['/']) {
        if c.is_ascii_digit() {
            digits.push(c);
            continue;
        }
        out.push_str(digits.trim_start_matches('0'));
        digits.clear();
        if c.is_alphanumeric() {
            out.push(c);
        }
    }
    out
}

impl Store {
    fn seller(&self, company: i64, voucher: i64) -> Result<Address> {
        let p = self.voucher_profile(company, voucher)?;
        let (address, place) = split_address(&p.address);
        Ok(Address {
            name: self.company_name(company)?,
            gstin: p.tax_id.trim().to_uppercase(),
            address,
            place,
            pin: p.postal_code.replace(' ', "").parse().unwrap_or(0),
            state: state_code(&p.region)
                .or_else(|| state_code(&p.tax_id))
                .unwrap_or_default()
                .into(),
            phone: p.phone,
            email: p.email,
        })
    }

    fn buyer(&self, company: i64, s: &Supply) -> Result<Address> {
        let ledger: i64 = self.conn.read_row(
            "SELECT COALESCE((SELECT party_ledger_id FROM invoices WHERE voucher_id = ?1),
                    (SELECT ledger_id FROM postings WHERE voucher_id = ?1 ORDER BY is_party DESC, ABS(amount) DESC LIMIT 1))",
            [s.voucher],
            |r| r.get(0),
        )?;
        let mut p = self.ledger_profile(company, ledger)?;
        if let Some(billed) = self.voucher_address(s.voucher, "bill")? {
            p.address = billed.address;
            p.region = billed.region;
            p.postal_code = billed.postal_code;
        }
        let (address, place) = split_address(&p.address);
        Ok(Address {
            name: if p.mailing_name.trim().is_empty() {
                s.party.clone()
            } else {
                p.mailing_name
            },
            gstin: s.gstin.clone(),
            address,
            place,
            pin: p.postal_code.replace(' ', "").parse().unwrap_or(0),
            state: state_code(&s.gstin)
                .or_else(|| state_code(&p.region))
                .unwrap_or(&s.pos)
                .into(),
            phone: if p.mobile.trim().is_empty() {
                p.phone
            } else {
                p.mobile
            },
            email: p.email,
        })
    }

    /// Where the goods go, when that is not the buyer's place.
    fn consignee(&self, voucher: i64) -> Result<Option<Address>> {
        Ok(self.voucher_address(voucher, "ship")?.map(|ship| {
            let (address, place) = split_address(&ship.address);
            Address {
                state: state_code(&ship.region)
                    .or_else(|| state_code(&ship.gstin))
                    .unwrap_or_default()
                    .into(),
                name: ship.name,
                gstin: ship.gstin,
                address,
                place,
                pin: ship.postal_code.replace(' ', "").parse().unwrap_or(0),
                phone: String::new(),
                email: String::new(),
            }
        }))
    }

    /// Invoices and notes in the layout of the e-invoice schema, version 1.1.
    pub fn einvoice_json(&self, company: i64, vouchers: &[i64]) -> Result<Value> {
        let mut out = Vec::new();
        for voucher in vouchers {
            let seller = self.seller(company, *voucher)?;
            let s = self.gst_supply(company, *voucher)?;
            out.push(self.einvoice(company, &seller, &s).map_err(|error| {
                Error::Validation(format!("{} cannot be an e-invoice: {error}", s.number))
            })?);
        }
        Ok(Value::Array(out))
    }

    fn einvoice(&self, company: i64, seller: &Address, s: &Supply) -> Result<Value> {
        let fail = |text: &str| Err(Error::Validation(text.into()));
        if !s.outward {
            return fail("only sales and notes to customers are reported");
        }
        if !s.irn.is_empty() {
            return fail("it already has an IRN");
        }
        if s.gstin.is_empty() && !s.abroad {
            return fail("the customer has no GSTIN. Sales to consumers are not reported");
        }
        let buyer = self.buyer(company, s)?;
        for (who, a) in [("company", seller), ("customer", &buyer)] {
            let foreign = s.abroad && who == "customer";
            if !foreign && !valid_gstin(&a.gstin) {
                return fail(&format!("the {who}'s GSTIN is not valid"));
            }
            if a.address[0].len() < 3 || a.place.len() < 3 {
                return fail(&format!("the {who}'s address is missing or too short"));
            }
            if !foreign && !(100_000..=999_999).contains(&a.pin) {
                return fail(&format!("the {who}'s postal code is missing"));
            }
        }
        let igst = s.tax().igst != 0;
        let supply = match (s.abroad, s.sez(), igst) {
            (true, _, true) => "EXPWP",
            (true, _, false) => "EXPWOP",
            (_, true, true) => "SEZWP",
            (_, true, false) => "SEZWOP",
            _ if s.registration.to_lowercase().contains("deemed") => "DEXP",
            _ => "B2B",
        };
        let mut items = Vec::new();
        for (index, l) in s.lines.iter().enumerate() {
            if l.hsn.len() < 6 {
                return fail(&format!(
                    "{} needs an HSN or SAC of at least 6 digits",
                    l.description
                ));
            }
            let quantity = if l.quantity == 0 { 1000 } else { l.quantity };
            let price = i128::from(l.taxable) * 1000 / i128::from(quantity);
            items.push(json!({
                "SlNo": (index + 1).to_string(),
                "PrdDesc": l.description,
                "IsServc": if l.services { "Y" } else { "N" },
                "HsnCd": l.hsn,
                "Qty": quantity as f64 / 1000.0,
                "Unit": if l.services { "OTH" } else { unit_code(&l.unit) },
                "UnitPrice": price as f64 / 100.0,
                "TotAmt": rupees(l.taxable),
                "Discount": 0,
                "AssAmt": rupees(l.taxable),
                "GstRt": l.rate as f64 / 1000.0,
                "IgstAmt": rupees(l.igst),
                "CgstAmt": rupees(l.cgst),
                "SgstAmt": rupees(l.sgst),
                "CesAmt": rupees(l.cess),
                "TotItemVal": rupees(l.taxable + l.igst + l.cgst + l.sgst + l.cess),
            }));
        }
        let tax = s.tax();
        let known = s.taxable() + if s.reverse_charge { 0 } else { tax.total() };
        // Rounding of a rupee has its own field. Anything more is another charge.
        let rest = s.total - known;
        let (rounding, charges) = if rest.abs() < 100 {
            (rest, 0)
        } else {
            (0, rest)
        };
        let party = |a: &Address, buyer: bool| {
            let mut value = json!({
                "Gstin": if a.gstin.is_empty() { "URP" } else { &a.gstin },
                "LglNm": a.name,
                "Addr1": a.address[0],
                "Loc": a.place,
                "Pin": if buyer && s.abroad { 999_999 } else { a.pin },
                "Stcd": if buyer && s.abroad { "96" } else { &a.state },
            });
            if buyer {
                value["Pos"] = json!(s.pos);
            }
            if a.address[1].len() >= 3 {
                value["Addr2"] = json!(a.address[1]);
            }
            let phone: String = a.phone.chars().filter(char::is_ascii_digit).collect();
            if (6..=12).contains(&phone.len()) {
                value["Ph"] = json!(phone);
            }
            if a.email.contains('@') {
                value["Em"] = json!(a.email);
            }
            value
        };
        let mut out = json!({
            "Version": "1.1",
            "TranDtls": {
                "TaxSch": "GST",
                "SupTyp": supply,
                "RegRev": if s.reverse_charge { "Y" } else { "N" },
                "IgstOnIntra": "N",
            },
            "DocDtls": {
                "Typ": match (s.note, s.sign) { (false, _) => "INV", (_, 1) => "DBN", _ => "CRN" },
                "No": s.number,
                "Dt": day(&s.date),
            },
            "SellerDtls": party(seller, false),
            "BuyerDtls": party(&buyer, true),
            "ItemList": items,
            "ValDtls": {
                "AssVal": rupees(s.taxable()),
                "CgstVal": rupees(tax.cgst),
                "SgstVal": rupees(tax.sgst),
                "IgstVal": rupees(tax.igst),
                "CesVal": rupees(tax.cess),
                "Discount": rupees((-charges).max(0)),
                "OthChrg": rupees(charges.max(0)),
                "RndOffAmt": rupees(rounding),
                "TotInvVal": rupees(s.total),
            },
        });
        if let Some(ship) = self.consignee(s.voucher)? {
            if ship.address[0].len() < 3
                || ship.place.len() < 3
                || !(100_000..=999_999).contains(&ship.pin)
                || ship.state.is_empty()
            {
                return fail(
                    "the address the goods go to needs a place, a state and a postal code",
                );
            }
            out["ShipDtls"] = json!({
                "LglNm": ship.name,
                "Addr1": ship.address[0],
                "Loc": ship.place,
                "Pin": ship.pin,
                "Stcd": ship.state,
            });
            if !ship.address[1].is_empty() {
                out["ShipDtls"]["Addr2"] = json!(ship.address[1]);
            }
            if !ship.gstin.is_empty() {
                out["ShipDtls"]["Gstin"] = json!(ship.gstin);
            }
        }
        if s.note && !s.original_number.is_empty() && !s.original_date.is_empty() {
            out["RefDtls"] = json!({
                "PrecDocDtls": [{ "InvNo": s.original_number, "InvDt": day(&s.original_date) }],
            });
        }
        Ok(out)
    }

    /// The e-way bill portal's bulk file for some documents.
    pub fn eway_json(&self, company: i64, vouchers: &[i64], by: &Transport) -> Result<Value> {
        let mode = match by.mode.to_lowercase().as_str() {
            "" | "road" => 1,
            "rail" => 2,
            "air" => 3,
            "ship" => 4,
            _ => {
                return Err(Error::Validation(
                    "Transport is by road, rail, air or ship".into(),
                ))
            }
        };
        if by.vehicle.is_empty() && by.transporter_id.is_empty() && by.document.is_empty() {
            return Err(Error::Validation(
                "Give a vehicle number, a transporter id or a transport document".into(),
            ));
        }
        if by.distance > 4000 {
            return Err(Error::Validation(
                "The distance cannot be more than 4,000 km".into(),
            ));
        }
        let mut bills = Vec::new();
        for voucher in vouchers {
            let own = self.seller(company, *voucher)?;
            let s = self.gst_supply(company, *voucher)?;
            let other = self.buyer(company, &s)?;
            let goods: Vec<_> = s.lines.iter().filter(|l| !l.services).collect();
            let Some(first) = goods.first() else {
                return Err(Error::Validation(format!(
                    "{} has no goods to move",
                    s.number
                )));
            };
            let returned = s.note && s.sign < 0;
            let leaves = s.outward != returned;
            for (who, a) in [("company", &own), ("other party", &other)] {
                if s.abroad && who == "other party" {
                    continue;
                }
                if !(100_000..=999_999).contains(&a.pin) {
                    return Err(Error::Validation(format!(
                        "{}: the {who}'s postal code is missing",
                        s.number
                    )));
                }
            }
            let (from, to) = if leaves {
                (&own, &other)
            } else {
                (&other, &own)
            };
            let ship = if leaves {
                self.consignee(s.voucher)?
            } else {
                None
            };
            if ship
                .as_ref()
                .is_some_and(|a| !(100_000..=999_999).contains(&a.pin) || a.state.is_empty())
            {
                return Err(Error::Validation(format!(
                    "{}: the address the goods go to needs a state and a postal code",
                    s.number
                )));
            }
            // The place is where the goods go, the GSTIN is who is billed.
            let there = ship.as_ref().unwrap_or(to);
            let gstin = |a: &Address| {
                if a.gstin.is_empty() {
                    "URP".to_owned()
                } else {
                    a.gstin.clone()
                }
            };
            // 99 and 999999 stand for a place outside India.
            let outside = |a: &Address| s.abroad && std::ptr::eq(a, &other);
            let pin = |a: &Address| if outside(a) { 999_999 } else { a.pin };
            let state = |a: &Address| {
                if outside(a) {
                    99
                } else {
                    a.state.parse::<u32>().unwrap_or(0)
                }
            };
            let tax = s.tax();
            let items: Vec<Value> = goods
                .iter()
                .enumerate()
                .map(|(index, l)| {
                    let rate = |charged: i64, share: i64| {
                        if charged == 0 {
                            json!(0)
                        } else {
                            json!((l.rate / share) as f64 / 1000.0)
                        }
                    };
                    json!({
                        "itemNo": index + 1,
                        "productName": l.description,
                        "productDesc": l.description,
                        "hsnCode": l.hsn.parse::<i64>().unwrap_or(0),
                        "quantity": l.quantity as f64 / 1000.0,
                        "qtyUnit": unit_code(&l.unit),
                        "taxableAmount": rupees(l.taxable),
                        "sgstRate": rate(l.sgst, 2),
                        "cgstRate": rate(l.cgst, 2),
                        "igstRate": rate(l.igst, 1),
                        "cessRate": 0,
                        "cessNonAdvol": 0,
                    })
                })
                .collect();
            bills.push(json!({
                "userGstin": own.gstin,
                "supplyType": if leaves { "O" } else { "I" },
                "subSupplyType": if returned { 7 } else if s.abroad { if leaves { 3 } else { 2 } } else { 1 },
                "docType": if returned { "CHL" } else { "INV" },
                "docNo": s.number,
                "docDate": day(&s.date),
                "transType": if ship.is_some() { 2 } else { 1 },
                "fromGstin": gstin(from),
                "fromTrdName": from.name,
                "fromAddr1": from.address[0],
                "fromAddr2": from.address[1],
                "fromPlace": from.place,
                "fromPincode": pin(from),
                "fromStateCode": state(from),
                "actualFromStateCode": state(from),
                "toGstin": gstin(to),
                "toTrdName": to.name,
                "toAddr1": there.address[0],
                "toAddr2": there.address[1],
                "toPlace": there.place,
                "toPincode": pin(there),
                "toStateCode": state(to),
                "actualToStateCode": state(there),
                "totalValue": rupees(s.taxable()),
                "cgstValue": rupees(tax.cgst),
                "sgstValue": rupees(tax.sgst),
                "igstValue": rupees(tax.igst),
                "cessValue": rupees(tax.cess),
                "TotNonAdvolVal": 0,
                "OthValue": rupees(s.total - s.taxable() - tax.total()),
                "totInvValue": rupees(s.total),
                "transMode": mode,
                "transDistance": by.distance,
                "transporterName": by.transporter,
                "transporterId": by.transporter_id.to_uppercase(),
                "transDocNo": by.document,
                "transDocDate": if by.document_date.is_empty() { String::new() } else { day(&by.document_date) },
                "vehicleNo": by.vehicle.to_uppercase().replace([' ', '-'], ""),
                "vehicleType": "R",
                "mainHsnCode": first.hsn.parse::<i64>().unwrap_or(0),
                "itemList": items,
            }));
        }
        Ok(json!({ "version": "1.0.0621", "billLists": bills }))
    }

    /// Keep the numbers the portals gave to a document.
    pub fn record_portal_numbers(
        &mut self,
        company: i64,
        voucher: i64,
        change: impl FnOnce(&mut crate::details::VoucherDetails),
    ) -> Result<()> {
        let mut details = self.voucher_details(company, voucher)?;
        // Freeze what the return shows today before the row exists.
        if details == Default::default() {
            let s = self.gst_supply(company, voucher)?;
            details.party_name = s.party;
            details.party_gstin = s.gstin;
            details.party_registration = s.registration;
            details.place_of_supply = state_name(&s.pos).into();
        }
        change(&mut details);
        let irn = &details.irn;
        if !irn.is_empty() && !(irn.len() == 64 && irn.bytes().all(|b| b.is_ascii_hexdigit())) {
            return Err(Error::Validation(
                "An IRN has 64 characters, digits and a to f".into(),
            ));
        }
        let bill = &details.eway_bill_number;
        if !bill.is_empty() && !(bill.len() == 12 && bill.bytes().all(|b| b.is_ascii_digit())) {
            return Err(Error::Validation(
                "An e-way bill number has 12 digits".into(),
            ));
        }
        write_voucher_details(&self.conn, company, voucher, &details)
    }

    /// Compare purchases in the books with a GSTR-2B file from the portal.
    pub fn match_gstr2b(&self, company: i64, file: &[u8], period: &Period) -> Result<ReportTable> {
        let theirs = read_gstr2b(file)?;
        let own = self.gst_profile(company)?.tax_id.trim().to_uppercase();
        if !theirs.gstin.is_empty() && !own.is_empty() && theirs.gstin != own {
            return Err(Error::Validation(format!(
                "This file is for {}, not for this company",
                theirs.gstin
            )));
        }
        let ours: Vec<Supply> = self
            .gst_supplies(company, &period.from, &period.to)?
            .into_iter()
            .filter(|s| !s.outward && !s.gstin.is_empty())
            .collect();
        let mut index: HashMap<(String, bool, String), Vec<usize>> = HashMap::new();
        for (at, s) in ours.iter().enumerate() {
            let number = if s.supplier_number.is_empty() {
                &s.number
            } else {
                &s.supplier_number
            };
            index
                .entry((s.gstin.clone(), s.note, plain_number(number)))
                .or_default()
                .push(at);
        }
        let mut table = ReportTable::new(
            "Purchases against GSTR-2B",
            &self.gst_name(company)?,
            &period.label(),
            &[
                ("Result", Text),
                ("Supplier", Text),
                ("GSTIN", Text),
                ("Number", Text),
                ("Date", Date),
                ("Taxable in 2B", Money),
                ("Taxable in books", Money),
                ("Tax in 2B", Money),
                ("Tax in books", Money),
                ("Credit allowed", Text),
                ("Remarks", Text),
                ("Voucher", Count),
            ],
        );
        table.indian_digits = true;
        let mut used = vec![false; ours.len()];
        let mut counts = [0_usize; 4];
        let mut totals = [0_i64; 4];
        let mut rows = Vec::new();
        for t in &theirs.documents {
            let exact = index
                .get(&(t.gstin.clone(), t.note, plain_number(&t.number)))
                .into_iter()
                .flatten()
                .copied()
                .find(|at| !used[*at]);
            // The same supplier and the same amounts under another number.
            let close = |at: &usize| {
                let s = &ours[*at];
                !used[*at]
                    && s.gstin == t.gstin
                    && s.note == t.note
                    && t.tax != 0
                    && (s.tax().total() - t.tax).abs() <= 100
                    && (s.taxable() - t.taxable).abs() <= 100
            };
            let found = exact.or_else(|| (0..ours.len()).find(close));
            let mut remarks = Vec::new();
            let (result, order) = match found {
                None => ("Not in the books", 0),
                Some(at) => {
                    used[at] = true;
                    let s = &ours[at];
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
                    if (s.taxable() - t.taxable).abs() > 100 {
                        remarks.push("Taxable value differs".into());
                    }
                    if (s.tax().total() - t.tax).abs() > 100 {
                        remarks.push("Tax differs".into());
                    } else if (s.tax().igst - t.igst).abs() > 100 {
                        remarks.push("IGST is recorded as CGST and SGST, or the other way".into());
                    }
                    if s.reverse_charge != t.reverse {
                        remarks.push("Reverse charge differs".into());
                    }
                    if remarks.is_empty() {
                        ("Matched", 3)
                    } else {
                        ("Different", 1)
                    }
                }
            };
            counts[order] += 1;
            let mine = found.map(|at| &ours[at]);
            totals[0] += t.taxable;
            totals[2] += t.tax;
            totals[1] += mine.map_or(0, Supply::taxable);
            totals[3] += mine.map_or(0, |s| s.tax().total());
            rows.push((
                order,
                vec![
                    result.into(),
                    if t.supplier.is_empty() {
                        mine.map(|s| s.party.clone()).into()
                    } else {
                        t.supplier.clone().into()
                    },
                    t.gstin.clone().into(),
                    t.number.clone().into(),
                    t.date.clone().into(),
                    t.taxable.into(),
                    mine.map(Supply::taxable).into(),
                    t.tax.into(),
                    mine.map(|s| s.tax().total()).into(),
                    if t.allowed { "Yes" } else { "No" }.into(),
                    remarks.join(". ").into(),
                    mine.map(|s| s.voucher).into(),
                ],
                mine.map(|s| s.voucher),
            ));
        }
        for (s, _) in ours.iter().zip(&used).filter(|(_, used)| !**used) {
            counts[2] += 1;
            totals[1] += s.taxable();
            totals[3] += s.tax().total();
            rows.push((
                2,
                vec![
                    "Not in GSTR-2B".into(),
                    s.party.clone().into(),
                    s.gstin.clone().into(),
                    if s.supplier_number.is_empty() {
                        s.number.clone()
                    } else {
                        s.supplier_number.clone()
                    }
                    .into(),
                    s.date.clone().into(),
                    Cell::Empty,
                    s.taxable().into(),
                    Cell::Empty,
                    s.tax().total().into(),
                    Cell::Empty,
                    Cell::Empty,
                    s.voucher.into(),
                ],
                Some(s.voucher),
            ));
        }
        rows.sort_by_key(|row| row.0);
        for (_, cells, key) in rows {
            table.push_styled(cells, RowStyle::Normal, 0, key);
        }
        table.push_styled(
            vec![
                "Total".into(),
                Cell::Empty,
                Cell::Empty,
                Cell::Empty,
                Cell::Empty,
                totals[0].into(),
                totals[1].into(),
                totals[2].into(),
                totals[3].into(),
                Cell::Empty,
                Cell::Empty,
                Cell::Empty,
            ],
            RowStyle::Total,
            0,
            None,
        );
        table.notes.push(format!(
            "{} matched, {} different, {} not in the books, {} not in GSTR-2B.",
            counts[3], counts[1], counts[0], counts[2]
        ));
        Ok(table)
    }
}

#[derive(Default)]
struct Gstr2b {
    gstin: String,
    documents: Vec<Inward>,
}

struct Inward {
    gstin: String,
    supplier: String,
    note: bool,
    number: String,
    date: String,
    taxable: i64,
    tax: i64,
    igst: i64,
    reverse: bool,
    allowed: bool,
}

fn read_gstr2b(file: &[u8]) -> Result<Gstr2b> {
    let root: Value = serde_json::from_slice(file.strip_prefix(b"\xef\xbb\xbf").unwrap_or(file))
        .map_err(|error| Error::Validation(format!("This is not a GSTR-2B JSON file: {error}")))?;
    let data = root.get("data").unwrap_or(&root);
    let Some(sections) = data.get("docdata") else {
        return Err(Error::Validation(
            "This is not a GSTR-2B JSON file: it has no docdata".into(),
        ));
    };
    let text = |value: &Value, key: &str| value[key].as_str().unwrap_or_default().trim().to_owned();
    let mut out = Gstr2b {
        gstin: text(data, "gstin").to_uppercase(),
        ..Default::default()
    };
    for (section, list, number, note) in
        [("b2b", "inv", "inum", false), ("cdnr", "nt", "ntnum", true)]
    {
        for supplier in sections[section].as_array().into_iter().flatten() {
            for d in supplier[list].as_array().into_iter().flatten() {
                // Newer files hold the totals on the document, older ones by item.
                let sum = |key: &str| -> i64 {
                    let value = |v: &Value| (v[key].as_f64().unwrap_or(0.0) * 100.0).round() as i64;
                    if d.get(key).is_some() {
                        value(d)
                    } else {
                        d["items"].as_array().into_iter().flatten().map(value).sum()
                    }
                };
                let date = text(d, "dt");
                let mut parts: Vec<&str> = date.split('-').collect();
                parts.reverse();
                let igst = sum("igst");
                out.documents.push(Inward {
                    gstin: text(supplier, "ctin").to_uppercase(),
                    supplier: text(supplier, "trdnm"),
                    note,
                    number: text(d, number),
                    date: parts.join("-"),
                    taxable: sum("txval"),
                    igst,
                    tax: igst + sum("cgst") + sum("sgst") + sum("cess"),
                    reverse: text(d, "rev") == "Y",
                    allowed: text(d, "itcavl") != "N",
                });
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_match_across_ways_of_writing_them() {
        assert_eq!(plain_number("INV/0042/26-27"), plain_number("inv-42-26-27"));
        assert_ne!(plain_number("INV-42"), plain_number("INV-420"));
        assert_ne!(plain_number("A1"), plain_number("B1"));
    }

    #[test]
    fn addresses_split_into_lines_and_a_place() {
        let (lines, place) = split_address("12 MG Road\nNear Metro, Indiranagar\nBengaluru");
        assert_eq!(lines, ["12 MG Road, Near Metro", "Indiranagar"]);
        assert_eq!(place, "Bengaluru");
    }
}
