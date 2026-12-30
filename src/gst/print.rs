//! Printable tax invoice, bill of supply, credit note and debit note.
use super::{format_percent, state_name};
use crate::sharing::Cached as _;
use crate::{
    tables::{escape, grouped, rupees_in_words},
    Error, Result, Store,
};
use std::{collections::BTreeMap, fmt::Write};

fn money(value: i64) -> String {
    grouped(value.into(), 2, true)
}

fn quantity(value: i64) -> String {
    let text = grouped(value.into(), 3, true);
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

/// A QR code as an SVG picture.
pub fn qr_svg(text: &str) -> Result<String> {
    let code = qrcodegen::QrCode::encode_text(text, qrcodegen::QrCodeEcc::Medium)
        .or_else(|_| qrcodegen::QrCode::encode_text(text, qrcodegen::QrCodeEcc::Low))
        .map_err(|_| Error::Validation("The text is too long for a QR code".into()))?;
    let size = code.size();
    let mut path = String::new();
    for y in 0..size {
        for x in 0..size {
            if code.get_module(x, y) {
                let _ = write!(path, "M{},{}h1v1h-1z", x + 4, y + 4);
            }
        }
    }
    let side = size + 8;
    Ok(format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {side} {side}\" shape-rendering=\"crispEdges\"><path fill=\"#fff\" d=\"M0,0h{side}v{side}h-{side}z\"/><path d=\"{path}\"/></svg>"
    ))
}

pub(crate) const STYLE: &str = "@page{size:A4;margin:10mm}body{font:11px 'Segoe UI',Arial,sans-serif;color:#111;margin:0}\
h1{font-size:15px;text-align:center;margin:0 0 6px}.sheet{border:1px solid #333}.row{display:flex;border-bottom:1px solid #333}\
.row>div{flex:1;padding:6px 8px}.row>div+div{border-left:1px solid #333}.big{font-size:14px;font-weight:600}\
.label{color:#555}table{border-collapse:collapse;width:100%}th{font-weight:600;text-align:left;border-bottom:1px solid #333;padding:4px 6px}\
td{padding:4px 6px;vertical-align:top}.lines td{border-bottom:1px solid #ddd}.n{text-align:right;font-variant-numeric:tabular-nums;white-space:nowrap}\
.total td{font-weight:700;border-top:1px solid #333;border-bottom:1px solid #333}.block{border-bottom:1px solid #333;padding:6px 8px}\
.qr{width:34mm;height:34mm;flex:none!important}.qr svg{width:100%;height:100%}.small{font-size:9px;word-break:break-all}\
.sign{text-align:right;padding-top:34px}tr{break-inside:avoid}thead{display:table-header-group}";

impl Store {
    /// The bill on a till roll 80 mm wide.
    pub fn receipt_html(&self, company: i64, voucher: i64) -> Result<String> {
        let s = self.gst_supply(company, voucher)?;
        let business = self.voucher_profile(company, voucher)?;
        let name = self.company_name(company)?;
        let setup = self.print_setup(company)?;
        let mut h = format!(
            "<!doctype html><html><head><meta charset=\"utf-8\"><title>Bill {0}</title><style>@page{{size:80mm auto;margin:3mm}}\
body{{font:11px 'Segoe UI',Arial,sans-serif;color:#000;width:72mm;margin:0 auto}}.c{{text-align:center}}.big{{font-size:14px;font-weight:600}}\
table{{width:100%;border-collapse:collapse}}td{{padding:2px 0;vertical-align:top}}.n{{text-align:right;font-variant-numeric:tabular-nums;white-space:nowrap}}\
.rule td{{border-top:1px dashed #000}}.total td{{font-size:14px;font-weight:700}}.block{{padding:6px 0}}.qr svg{{width:30mm;height:30mm}}</style></head><body>\
<div class=\"c\"><div class=\"big\">{1}</div>{2}",
            escape(&s.number),
            escape(&name),
            escape(business.address.trim()).replace('\n', "<br>")
        );
        for (label, value) in [("Phone", &business.phone), ("GSTIN", &business.tax_id)] {
            if !value.trim().is_empty() {
                let _ = write!(h, "<br>{label} {}", escape(value.trim()));
            }
        }
        let _ = write!(
            h,
            "</div><table><tr class=\"rule\"><td>Bill {}</td><td class=\"n\">{}</td></tr></table><table>",
            escape(&s.number),
            long_date(&s.date)
        );
        for l in &s.lines {
            let _ = write!(
                h,
                "<tr class=\"rule\"><td colspan=\"2\">{}</td></tr><tr><td>{} {}{}</td><td class=\"n\">{}</td></tr>",
                escape(&l.description),
                quantity(l.quantity),
                escape(&l.unit),
                if l.taxability == "Taxable" {
                    format!(" &nbsp; GST {}%", format_percent(l.rate))
                } else {
                    String::new()
                },
                money(l.taxable)
            );
        }
        let tax = s.tax();
        let rest = s.total - s.taxable() - tax.total();
        let mut first = " class=\"rule\"";
        for (label, value) in [
            ("CGST", tax.cgst),
            ("SGST", tax.sgst),
            ("IGST", tax.igst),
            ("Cess", tax.cess),
            ("Other charges and rounding", rest),
        ] {
            if value != 0 {
                let _ = write!(
                    h,
                    "<tr{first}><td>{label}</td><td class=\"n\">{}</td></tr>",
                    money(value)
                );
                first = "";
            }
        }
        let _ = write!(
            h,
            "<tr class=\"rule total\"><td>Total</td><td class=\"n\">{}</td></tr></table>{}<div class=\"block c\">Thank you</div></body></html>",
            money(s.total),
            setup.terms_html()
        );
        Ok(h)
    }

    /// The document as a page ready to print or save as PDF.
    pub fn tax_document_html(&self, company: i64, voucher: i64) -> Result<String> {
        let s = self.gst_supply(company, voucher)?;
        let business = self.voucher_profile(company, voucher)?;
        let name = self.company_name(company)?;
        let setup = self.print_setup(company)?;
        let details = self.voucher_details(company, voucher)?;
        let (party, narration): (i64, String) = self.conn.read_row(
            "SELECT COALESCE((SELECT party_ledger_id FROM invoices WHERE voucher_id = v.id),
                    (SELECT ledger_id FROM postings WHERE voucher_id = v.id ORDER BY is_party DESC, ABS(amount) DESC LIMIT 1)),
                    narration
             FROM vouchers v WHERE id = ?1",
            [voucher],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let mut buyer = self.ledger_profile(company, party)?;
        if let Some(billed) = self.voucher_address(voucher, "bill")? {
            buyer.address = billed.address;
            buyer.region = billed.region;
            buyer.postal_code = billed.postal_code;
        }
        let notes = self.invoice_notes(voucher)?;
        let invoice = self
            .invoices_matching(
                company,
                &crate::invoice_reads::InvoiceFilter {
                    voucher: Some(voucher),
                    ..Default::default()
                },
            )?
            .pop();
        let taxed = s.lines.iter().any(|l| l.taxability == "Taxable");
        let registered = !business.tax_id.trim().is_empty();
        let composition = business
            .registration_type
            .eq_ignore_ascii_case("composition");
        let title = match (s.outward, s.note, s.sign) {
            (true, true, -1) => "Credit Note",
            (_, true, _) => "Debit Note",
            (false, ..) => "Purchase Invoice",
            _ if !registered => "Invoice",
            _ if composition || !taxed => "Bill of Supply",
            _ => "Tax Invoice",
        };
        // Rules 46 and 49 of the GST rules ask for these words.
        let endorsement = if !s.outward || s.note || !registered {
            String::new()
        } else if composition {
            "Composition taxable person, not eligible to collect tax on supplies".to_owned()
        } else if s.abroad || s.sez() {
            format!(
                "Supply meant for {} {}",
                if s.abroad {
                    "export"
                } else {
                    "SEZ unit or SEZ developer for authorised operations"
                },
                if s.tax().igst != 0 {
                    "on payment of integrated tax"
                } else {
                    "under bond or letter of undertaking without payment of integrated tax"
                }
            )
        } else {
            String::new()
        };
        let endorsement = if endorsement.is_empty() {
            endorsement
        } else {
            format!("<p style=\"text-align:center;margin:0 0 6px\"><b>{endorsement}</b></p>")
        };
        let mut h = format!(
            "<!doctype html><html><head><meta charset=\"utf-8\"><title>{} {}</title><style>{STYLE}</style></head><body><h1>{title}</h1>{endorsement}<div class=\"sheet\"><div class=\"row\"><div>",
            escape(title),
            escape(&s.number)
        );
        let field = |h: &mut String, label: &str, value: &str| {
            if !value.trim().is_empty() {
                let _ = write!(
                    h,
                    "<br><span class=\"label\">{label}</span> {}",
                    escape(value.trim())
                );
            }
        };
        let place = |code: &str| {
            if code.is_empty() {
                String::new()
            } else {
                format!("{} ({code})", state_name(code))
            }
        };
        let address = |text: &str, pin: &str| {
            let mut out = escape(text.trim()).replace('\n', "<br>");
            if !pin.trim().is_empty() {
                let _ = write!(out, " {}", escape(pin.trim()));
            }
            out
        };
        let _ = write!(
            h,
            "{}<span class=\"big\">{}</span><br>{}",
            if s.outward {
                setup.logo_html()
            } else {
                String::new()
            },
            escape(&name),
            address(&business.address, &business.postal_code)
        );
        field(
            &mut h,
            "State",
            &place(
                super::state_code(&business.region)
                    .or_else(|| super::state_code(&business.tax_id))
                    .unwrap_or_default(),
            ),
        );
        field(&mut h, "GSTIN", &business.tax_id);
        field(&mut h, "Phone", &business.phone);
        field(&mut h, "Email", &business.email);
        h.push_str("</div><div>");
        let _ = write!(
            h,
            "<span class=\"label\">Number</span> <b>{}</b><br><span class=\"label\">Date</span> <b>{}</b>",
            escape(&s.number),
            long_date(&s.date)
        );
        if s.outward {
            field(&mut h, "Place of supply", &place(&s.pos));
        }
        field(&mut h, "Supplier's number", &s.supplier_number);
        if s.reverse_charge {
            field(&mut h, "Reverse charge", "Yes. The recipient pays the tax");
        }
        if let Some(due) = invoice.as_ref().and_then(|i| i.due_date.as_deref()) {
            field(&mut h, "Due", &long_date(due));
        }
        if !s.original_number.is_empty() {
            field(
                &mut h,
                "Against",
                &format!("{} of {}", s.original_number, long_date(&s.original_date)),
            );
        }
        field(&mut h, "E-way bill", &details.eway_bill_number);
        field(&mut h, "Dispatch", &details.dispatch_details);
        h.push_str("</div>");
        if !details.irn_qr.is_empty() {
            let _ = write!(h, "<div class=\"qr\">{}</div>", qr_svg(&details.irn_qr)?);
        }
        h.push_str("</div>");
        if !details.irn.is_empty() {
            let _ = write!(
                h,
                "<div class=\"block small\">IRN {} &nbsp; Acknowledgement {} {}</div>",
                escape(&details.irn),
                escape(&details.irn_ack_number),
                escape(&details.irn_ack_date)
            );
        }
        let _ = write!(
            h,
            "<div class=\"row\"><div><span class=\"label\">{}</span><br><b>{}</b><br>{}",
            if s.outward { "Bill to" } else { "Supplier" },
            escape(if buyer.mailing_name.trim().is_empty() {
                &s.party
            } else {
                &buyer.mailing_name
            }),
            address(&buyer.address, &buyer.postal_code)
        );
        field(
            &mut h,
            "State",
            &place(
                super::state_code(&s.gstin)
                    .or_else(|| super::state_code(&buyer.region))
                    .unwrap_or_default(),
            ),
        );
        if s.abroad {
            field(&mut h, "Country of destination", &buyer.country);
        }
        field(&mut h, "GSTIN", &s.gstin);
        h.push_str("</div>");
        if !details.consignee.trim().is_empty() {
            let _ = write!(
                h,
                "<div><span class=\"label\">Ship to</span><br>{}</div>",
                address(&details.consignee, "")
            );
        }
        if let Some(ship) = self.voucher_address(voucher, "ship")? {
            let _ = write!(
                h,
                "<div><span class=\"label\">Ship to</span><br><b>{}</b><br>{}",
                escape(&ship.name),
                address(&ship.address, &ship.postal_code)
            );
            field(
                &mut h,
                "State",
                &place(super::state_code(&ship.region).unwrap_or_default()),
            );
            field(&mut h, "GSTIN", &ship.gstin);
            h.push_str("</div>");
        }
        h.push_str("</div><table class=\"lines\"><thead><tr><th>#</th><th>Description</th><th>HSN/SAC</th><th class=\"n\">Quantity</th><th class=\"n\">Rate</th><th class=\"n\">Discount</th><th class=\"n\">GST</th><th class=\"n\">Amount</th></tr></thead><tbody>");
        let priced = invoice.as_ref().map_or(&[][..], |i| &i.lines[..]);
        for (index, l) in s.lines.iter().enumerate() {
            let price = priced.get(index).filter(|p| p.item == l.description);
            let discount = price.map_or(0, |p| p.discount_amount);
            let _ = write!(
                h,
                "<tr><td>{}</td><td>{}</td><td>{}</td><td class=\"n\">{}</td><td class=\"n\">{}</td><td class=\"n\">{}</td><td class=\"n\">{}</td><td class=\"n\">{}</td></tr>",
                index + 1,
                price.and_then(|_| notes.get(index)).filter(|note| !note.is_empty()).map_or_else(
                    || escape(&l.description),
                    |note| format!("{}<br><span class=\"small\">{}</span>", escape(&l.description), escape(note)),
                ),
                escape(&l.hsn),
                if l.services || l.quantity == 0 {
                    String::new()
                } else {
                    let packed = price.and_then(|p| p.rate_basis.as_ref()).filter(|basis| basis.quantity > 0 && l.quantity % basis.quantity == 0);
                    let own = format!("{} {}", quantity(l.quantity), escape(&l.unit));
                    packed.map_or(own.clone(), |basis| format!("{} {}<br><span class=\"small\">{own}</span>", l.quantity / basis.quantity, escape(&basis.unit)))
                },
                price.map(|p| escape(&p.price_label())).unwrap_or_default(),
                if discount == 0 { String::new() } else { money(discount) },
                if composition && s.outward {
                    String::new()
                } else if l.taxability == "Taxable" {
                    format!("{}%", format_percent(l.rate))
                } else {
                    escape(&l.taxability)
                },
                money(l.taxable)
            );
        }
        let tax = s.tax();
        let charged = if s.reverse_charge {
            Default::default()
        } else {
            tax
        };
        let mut line = |text: &str, value: i64, class: &str| {
            let _ = write!(
                h,
                "<tr class=\"{class}\"><td></td><td colspan=\"6\">{}</td><td class=\"n\">{}</td></tr>",
                escape(text),
                money(value)
            );
        };
        line("Value before tax", s.taxable(), "");
        for (label, value) in [
            ("CGST", charged.cgst),
            ("SGST", charged.sgst),
            ("IGST", charged.igst),
            ("Cess", charged.cess),
        ] {
            if value != 0 {
                line(label, value, "");
            }
        }
        let rest = s.total - s.taxable() - charged.total();
        if rest != 0 {
            let label = if rest.abs() < 100 {
                "Round off"
            } else {
                "Other charges"
            };
            line(label, rest, "");
        }
        line("Total", s.total, "total");
        let _ = write!(
            h,
            "</tbody></table><div class=\"block\"><span class=\"label\">Amount in words</span><br><b>{}</b></div>",
            rupees_in_words(s.total.into())
        );
        if let Some(foreign) = self.foreign_total(company, voucher)? {
            let _ = write!(
                h,
                "<div class=\"block\"><span class=\"label\">Amount in {0}</span> <b>{0} {1}</b> at {2} for one {0}</div>",
                escape(&foreign.code),
                escape(&foreign.amount),
                escape(&foreign.rate)
            );
        }
        if taxed && tax.total() != 0 {
            let mut summary: BTreeMap<(&str, i64), [i64; 5]> = BTreeMap::new();
            for l in &s.lines {
                let row = summary.entry((&l.hsn, l.rate)).or_default();
                for (slot, value) in row
                    .iter_mut()
                    .zip([l.taxable, l.cgst, l.sgst, l.igst, l.cess])
                {
                    *slot += value;
                }
            }
            h.push_str("<table><thead><tr><th>HSN/SAC</th><th class=\"n\">Rate</th><th class=\"n\">Taxable value</th><th class=\"n\">CGST</th><th class=\"n\">SGST</th><th class=\"n\">IGST</th><th class=\"n\">Cess</th></tr></thead><tbody>");
            for ((hsn, rate), values) in &summary {
                let _ = write!(
                    h,
                    "<tr><td>{}</td><td class=\"n\">{}%</td>",
                    escape(hsn),
                    format_percent(*rate)
                );
                for value in values {
                    let _ = write!(h, "<td class=\"n\">{}</td>", money(*value));
                }
                h.push_str("</tr>");
            }
            let _ = write!(
                h,
                "</tbody></table><div class=\"block\" style=\"border-top:1px solid #333\"><span class=\"label\">Tax in words</span> {}</div>",
                rupees_in_words(tax.total().into())
            );
        }
        if s.outward {
            h.push_str(&setup.terms_html());
        }
        h.push_str("<div class=\"row\" style=\"border-bottom:0\"><div>");
        if s.outward && !s.note {
            let bank = self.conn.prepare_cached(
                &format!("{} SELECT d.account_holder, COALESCE(NULLIF(d.bank_name, ''), l.name), d.account_number, d.ifsc, d.branch
                 FROM ledger_details d JOIN ledgers l ON l.id = d.ledger_id
                 WHERE d.company_id = ?1 AND d.account_number != '' AND l.group_id IN (SELECT id FROM bank)
                 ORDER BY l.id != ?2, l.id LIMIT 1", crate::banking::BANKS),
            )?.query_map([company, setup.bank.unwrap_or(0)], |r| {
                Ok([r.get::<_, String>(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?])
            })?.next().transpose()?;
            if let Some([holder, bank, account, ifsc, branch]) = bank {
                h.push_str("<b>Pay to</b>");
                field(&mut h, "Name", &holder);
                field(&mut h, "Bank", &bank);
                field(&mut h, "Account", &account);
                field(&mut h, "IFSC", &ifsc);
                field(&mut h, "Branch", &branch);
                h.push_str("<br>");
            }
        }
        if !narration.trim().is_empty() {
            let _ = write!(
                h,
                "<span class=\"label\">Notes</span> {}",
                escape(narration.trim())
            );
        }
        h.push_str("</div>");
        if s.outward && !s.note {
            let due = invoice.as_ref().map_or(0, |i| i.outstanding);
            h.push_str(&setup.upi_html(&name, due.try_into().unwrap_or(0), &s.number)?);
        }
        let _ = write!(
            h,
            "<div>For <b>{}</b>{}</div></div></div></body></html>",
            escape(&name),
            if s.outward {
                setup.signature_html()
            } else {
                "<div class=\"sign\">Authorised signatory</div>".into()
            }
        );
        let copies = if s.outward && !s.note {
            setup.copies
        } else {
            1
        };
        Ok(crate::print_setup::copies(&h, copies))
    }

    /// Several documents as one page to print, each starting on a new sheet.
    pub fn tax_documents_html(&self, company: i64, vouchers: &[i64]) -> Result<String> {
        if vouchers.is_empty() {
            return Err(Error::Validation("There are no invoices to print".into()));
        }
        let pages = vouchers
            .iter()
            .map(|voucher| self.tax_document_html(company, *voucher))
            .collect::<Result<Vec<_>>>()?;
        crate::print_setup::joined(&pages, "Invoices")
    }
}

pub(crate) fn long_date(date: &str) -> String {
    crate::parse_date(date)
        .map_or_else(|_| escape(date), |date| date.format("%d %b %Y").to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qr_codes_are_square_pictures() {
        let svg = qr_svg("https://example.test/pay").unwrap();
        assert!(
            svg.starts_with("<svg") && svg.contains("viewBox=\"0 0 33 33\""),
            "{svg}"
        );
        assert!(qr_svg(&"x".repeat(4000)).is_err());
    }
}
