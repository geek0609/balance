//! Receipts, payment vouchers and other vouchers as pages to print.
use crate::{
    format_amount,
    tables::{escape, grouped, rupees_in_words},
    Error, Result, Store, VoucherKind,
};
use rusqlite::params;
use std::fmt::Write;

impl Store {
    pub fn voucher_html(&self, company: i64, voucher: i64) -> Result<String> {
        let saved = self
            .voucher(company, voucher)?
            .ok_or_else(|| Error::Validation("There is no such voucher".into()))?;
        let business = self.voucher_profile(company, voucher)?;
        let names: std::collections::HashMap<i64, String> = self
            .ledgers(company)?
            .into_iter()
            .map(|l| (l.id, l.name))
            .collect();
        let name = |id: i64| escape(names.get(&id).map_or("", String::as_str));
        let total: i128 = saved
            .postings
            .iter()
            .filter(|p| p.amount > 0)
            .map(|p| i128::from(p.amount))
            .sum();
        let title = match saved.kind {
            VoucherKind::Receipt => "Receipt".to_owned(),
            kind => format!("{} voucher", crate::voucher_types::base_name(kind)),
        };
        let mut h = format!(
            "<!doctype html><html><head><meta charset=\"utf-8\"><title>{title} {}</title><style>{}.words{{font-weight:600}}</style></head><body><h1>{title}</h1><div class=\"sheet\"><div class=\"row\"><div><span class=\"big\">{}</span><br>{}",
            escape(&saved.reference),
            crate::gst::STYLE,
            escape(&self.company_name(company)?),
            escape(business.address.trim()).replace('\n', "<br>"),
        );
        let _ = write!(
            h,
            "</div><div><span class=\"label\">Number</span> {}<br><span class=\"label\">Date</span> {}</div></div>",
            escape(&saved.reference),
            crate::gst::long_date(&saved.date)
        );
        // Money from or to someone reads as a sentence.
        let other = match saved.kind {
            VoucherKind::Receipt => Some(("Received with thanks from", -1)),
            VoucherKind::Payment => Some(("Paid to", 1)),
            _ => None,
        };
        if let Some((text, sign)) = other {
            // An exchange gain is nobody's money.
            let gains = crate::settlement_discounts::read(&self.conn, voucher)?;
            let people: Vec<String> = saved
                .postings
                .iter()
                .filter(|p| p.amount.signum() == sign)
                .filter(|p| gains.iter().all(|gain| gain.ledger_id != p.ledger_id))
                .map(|p| name(p.ledger_id))
                .collect();
            let _ = write!(
                h,
                "<div class=\"block\">{text} <b>{}</b> the sum of <span class=\"words\">{}</span></div>",
                people.join(", "),
                escape(&rupees_in_words(total))
            );
        }
        h.push_str("<table class=\"lines\"><thead><tr><th>Particulars</th><th class=\"n\">Debit</th><th class=\"n\">Credit</th></tr></thead><tbody>");
        for posting in &saved.postings {
            let amount = grouped(posting.amount.unsigned_abs().into(), 2, true);
            let (debit, credit) = if posting.amount < 0 {
                (String::new(), amount)
            } else {
                (amount, String::new())
            };
            let _ = write!(
                h,
                "<tr><td>{}</td><td class=\"n\">{debit}</td><td class=\"n\">{credit}</td></tr>",
                name(posting.ledger_id)
            );
        }
        let sum = grouped(total, 2, true);
        let _ = write!(
            h,
            "<tr class=\"total\"><td>Total</td><td class=\"n\">{sum}</td><td class=\"n\">{sum}</td></tr></tbody></table>"
        );
        let bills = self.bills_of_voucher(company, voucher)?;
        if !bills.is_empty() {
            let list: Vec<String> = bills
                .iter()
                .map(|(bill, amount)| format!("{}: {}", escape(bill), format_amount(*amount)))
                .collect();
            let _ = write!(
                h,
                "<div class=\"block\"><span class=\"label\">Against bills</span> {}</div>",
                list.join("; ")
            );
        }
        for cheque in self.instruments_of_voucher(voucher)? {
            let _ = write!(
                h,
                "<div class=\"block\"><span class=\"label\">Cheque or transfer</span> {}</div>",
                escape(&cheque)
            );
        }
        if other.is_none() {
            let _ = write!(
                h,
                "<div class=\"block words\">{}</div>",
                escape(&rupees_in_words(total))
            );
        }
        if !saved.narration.trim().is_empty() {
            let _ = write!(
                h,
                "<div class=\"block\"><span class=\"label\">Narration</span> {}</div>",
                escape(saved.narration.trim())
            );
        }
        let _ = write!(
            h,
            "<div class=\"row\" style=\"border:0\"><div class=\"sign\" style=\"text-align:left\">{}</div><div class=\"sign\">For {}<br><br><br>Authorised signatory</div></div></div></body></html>",
            if saved.kind == VoucherKind::Payment { "Receiver's signature" } else { "" },
            escape(&self.company_name(company)?)
        );
        Ok(h)
    }

    fn instruments_of_voucher(&self, voucher: i64) -> Result<Vec<String>> {
        let mut statement = self.conn.prepare_cached(
            "SELECT trim(transaction_type || ' ' || instrument_number || COALESCE(' dated ' || NULLIF(instrument_date, ''), ''))
             FROM bank_instruments WHERE voucher_id = ?1 AND instrument_number != '' ORDER BY id",
        )?;
        let rows = statement.query_map([voucher], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Bill numbers and amounts a receipt or payment settles.
    fn bills_of_voucher(&self, company: i64, voucher: i64) -> Result<Vec<(String, i64)>> {
        let mut statement = self.conn.prepare_cached(
            "SELECT v.reference, s.amount
             FROM invoice_settlements s JOIN invoices i ON i.id = s.invoice_id
             JOIN vouchers v ON v.id = i.voucher_id
             WHERE s.company_id = ?1 AND s.voucher_id = ?2
             UNION ALL
             SELECT name, ABS(amount) FROM bill_references
             WHERE company_id = ?1 AND voucher_id = ?2 AND kind = 'Agst Ref'",
        )?;
        let rows =
            statement.query_map(params![company, voucher], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}
