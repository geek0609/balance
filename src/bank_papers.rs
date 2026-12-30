//! Papers that go with money: the advice sent with a payment and the slip that
//! cheques and cash are paid into the bank with.
use crate::sharing::Cached as _;
use crate::{
    banking::BANKS,
    gst::{long_date, STYLE},
    tables::{escape, grouped, rupees_in_words, Cell, ColumnKind as Column, ReportTable, RowStyle},
    Error, Result, Store,
};
use rusqlite::{params, OptionalExtension};
use std::fmt::Write;

/// A payment as its receiver needs to know it.
#[derive(Debug, Clone, Default)]
pub struct Advice {
    pub party_id: i64,
    pub party: String,
    pub number: String,
    pub date: String,
    pub amount: i64,
    pub html: String,
}

const PAGE: &str = ".sheet{max-width:180mm;margin:0 auto}.block:last-child{border:0}";

impl Store {
    /// Whom an invoice or note was given to or came from.
    pub(crate) fn party_of_voucher(&self, voucher: i64) -> Result<Option<i64>> {
        Ok(self
            .conn
            .read_row(
                "SELECT ledger_id FROM postings WHERE voucher_id = ?1 ORDER BY is_party DESC, ABS(amount) DESC LIMIT 1",
                [voucher],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// The letter that tells a supplier which bills a payment is for.
    pub fn payment_advice(&self, company: i64, voucher: i64) -> Result<Advice> {
        let found: Option<(String, String)> = self
            .conn
            .read_row(
                "SELECT reference, date FROM vouchers WHERE company_id = ?1 AND id = ?2 AND kind = 'Payment'",
                params![company, voucher],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((number, date)) = found else {
            return Err(Error::Validation(
                "Choose a payment voucher by its id, as in voucher list".into(),
            ));
        };
        let party: Option<(i64, String, i64)> = self
            .conn
            .read_row(
                "SELECT l.id, l.name, SUM(p.amount) FROM postings p JOIN ledgers l ON l.id = p.ledger_id
                 WHERE p.voucher_id = ?1 AND p.amount > 0 GROUP BY l.id ORDER BY MAX(p.is_party) DESC, 3 DESC LIMIT 1",
                [voucher],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((party_id, party, owed)) = party else {
            return Err(Error::Validation("This voucher pays nobody".into()));
        };
        let paid: i64 = self.conn.read_row(
            &format!(
                "{BANKS} SELECT COALESCE(-SUM(p.amount), 0) FROM postings p JOIN ledgers l ON l.id = p.ledger_id
                 JOIN account_groups g ON g.id = l.group_id
                 WHERE p.voucher_id = ?2 AND l.company_id = ?1 AND (l.group_id IN (SELECT id FROM bank) OR g.name = 'Cash-in-Hand')"
            ),
            params![company, voucher],
            |r| r.get(0),
        )?;
        let paid = if paid == 0 { owed } else { paid };
        let profile = self.ledger_profile(company, party_id)?;
        let details = self.ledger_details(company, party_id)?;
        let business = self.voucher_profile(company, voucher)?;
        let setup = self.print_setup(company)?;
        let name = self.company_name(company)?;
        let mut h = format!(
            "<!doctype html><html><head><meta charset=\"utf-8\"><title>Payment advice {}</title><style>{STYLE}{PAGE}</style></head><body><h1>Payment advice</h1><div class=\"sheet\"><div class=\"row\"><div>{}<span class=\"big\">{}</span><br>{}</div><div><span class=\"label\">Number</span> {}<br><span class=\"label\">Date</span> {}</div></div>",
            escape(&number),
            setup.logo_html(),
            escape(&name),
            escape(business.address.trim()).replace('\n', "<br>"),
            escape(&number),
            long_date(&date)
        );
        let mailing = Some(profile.mailing_name.trim())
            .filter(|name| !name.is_empty())
            .unwrap_or(&party);
        let _ = write!(
            h,
            "<div class=\"block\"><span class=\"label\">To</span><br><b>{}</b><br>{} {}</div><div class=\"block\">We have paid you <b>₹{}</b> ({})",
            escape(mailing),
            escape(profile.address.trim()).replace('\n', "<br>"),
            escape(profile.postal_code.trim()),
            grouped(paid.into(), 2, true),
            rupees_in_words(paid.into())
        );
        let instrument: Option<(String, String, String)> = self
            .conn
            .read_row(
                "SELECT transaction_type, instrument_number, COALESCE(NULLIF(instrument_date, ''), ?2)
                 FROM bank_instruments WHERE voucher_id = ?1 AND amount < 0 AND instrument_number != '' ORDER BY id LIMIT 1",
                params![voucher, date],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        if let Some((kind, number, day)) = &instrument {
            let _ = write!(
                h,
                " by {} {} dated {}",
                escape(if kind.is_empty() { "cheque" } else { kind }),
                escape(number),
                long_date(day)
            );
        }
        let transfer = instrument
            .as_ref()
            .is_some_and(|(kind, ..)| !kind.is_empty() && !kind.to_lowercase().contains("cheque"));
        if transfer && !details.account_number.is_empty() {
            let end: String = details
                .account_number
                .chars()
                .rev()
                .take(4)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            let _ = write!(h, " to your account ending {}", escape(&end));
        }
        h.push_str(".</div>");
        let mut statement = self.conn.prepare_cached(
            "SELECT COALESCE(NULLIF(i.external_reference, ''), v.reference), v.date, s.amount
             FROM invoice_settlements s JOIN invoices i ON i.id = s.invoice_id JOIN vouchers v ON v.id = i.voucher_id
             WHERE s.company_id = ?1 AND s.voucher_id = ?2
             UNION ALL
             SELECT name, COALESCE(bill_date, ''), ABS(amount) FROM bill_references
             WHERE company_id = ?1 AND voucher_id = ?2 AND kind = 'Agst Ref' AND ledger_id = ?3",
        )?;
        let bills = statement
            .query_map(params![company, voucher, party_id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?
            .collect::<rusqlite::Result<Vec<(String, String, i64)>>>()?;
        let mut statement = self.conn.prepare_cached(
            "SELECT l.name, d.amount FROM settlement_discounts d JOIN ledgers l ON l.id = d.ledger_id
             WHERE d.voucher_id = ?1 ORDER BY l.name",
        )?;
        let kept = statement
            .query_map([voucher], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<Vec<(String, i64)>>>()?;
        let settled: i64 = bills.iter().map(|(.., amount)| amount).sum();
        let less: i64 = kept.iter().map(|(_, amount)| amount).sum();
        let ahead = paid + less - settled;
        h.push_str("<table class=\"lines\"><thead><tr><th>Bill</th><th>Date</th><th class=\"n\">Amount</th></tr></thead><tbody>");
        let mut line = |text: &str, date: &str, amount: i64, class: &str| {
            let _ = write!(
                h,
                "<tr{class}><td>{}</td><td>{date}</td><td class=\"n\">{}</td></tr>",
                escape(text),
                grouped(amount.into(), 2, true)
            );
        };
        for (bill, date, amount) in &bills {
            let date = if date.is_empty() {
                String::new()
            } else {
                long_date(date)
            };
            line(bill, &date, *amount, "");
        }
        for (ledger, amount) in &kept {
            let word = if *amount > 0 { "Less" } else { "Add" };
            line(&format!("{word} {ledger}"), "", -amount, "");
        }
        if ahead > 0 {
            line(
                if bills.is_empty() {
                    "Payment"
                } else {
                    "On account"
                },
                "",
                ahead,
                "",
            );
        }
        line("Paid", "", paid, " class=\"total\"");
        h.push_str("</tbody></table>");
        let _ = write!(
            h,
            "<div class=\"block\"><div class=\"sign\" style=\"padding-top:8px\">For {}</div>{}</div></div></body></html>",
            escape(&name),
            setup.signature_html()
        );
        Ok(Advice {
            party_id,
            party,
            number,
            date,
            amount: paid,
            html: h,
        })
    }

    /// Cheques and cash to pay into a bank account, for the slip.
    pub fn deposit_slip(
        &self,
        company: i64,
        bank: i64,
        from: &str,
        to: &str,
    ) -> Result<ReportTable> {
        let account = self.ledger_details(company, bank)?;
        let name: String =
            self.conn
                .read_row("SELECT name FROM ledgers WHERE id = ?1", [bank], |r| {
                    r.get(0)
                })?;
        let mut subtitle = name;
        if !account.account_number.is_empty() {
            subtitle += &format!(", account {}", account.account_number);
        }
        let mut table = ReportTable::new(
            "Deposit slip",
            &self.company_name(company)?,
            &subtitle,
            &[
                ("Type", Column::Text),
                ("Cheque", Column::Text),
                ("Dated", Column::Date),
                ("Drawn on", Column::Text),
                ("From", Column::Text),
                ("Amount", Column::Money),
                ("Voucher", Column::Text),
            ],
        );
        table.indian_digits = true;
        // A receipt is a cheque when it says so. Money from the cash box is cash.
        let mut statement = self.conn.prepare_cached(
            "SELECT 'Cheque', b.instrument_number, COALESCE(NULLIF(b.instrument_date, ''), v.date),
                    trim(b.bank_name || ' ' || b.branch), b.payee, b.amount, v.reference, v.id, v.date
             FROM bank_instruments b JOIN vouchers v ON v.id = b.voucher_id
             WHERE b.company_id = ?1 AND b.ledger_id = ?2 AND b.amount > 0 AND v.date BETWEEN ?3 AND ?4
               AND (b.transaction_type = '' OR lower(b.transaction_type) LIKE '%cheque%') AND b.instrument_number != ''
               AND NOT EXISTS(SELECT 1 FROM bank_clearances c JOIN postings p ON p.id = c.posting_id
                              WHERE p.voucher_id = v.id AND p.ledger_id = ?2)
               AND NOT EXISTS(SELECT 1 FROM voucher_reversals r WHERE r.original_voucher_id = v.id)
             UNION ALL
             SELECT 'Cash', '', v.date, '', '', p.amount, v.reference, v.id, v.date
             FROM postings p JOIN vouchers v ON v.id = p.voucher_id
             WHERE v.company_id = ?1 AND p.ledger_id = ?2 AND p.amount > 0 AND v.date BETWEEN ?3 AND ?4
               AND EXISTS(SELECT 1 FROM postings o JOIN ledgers l ON l.id = o.ledger_id JOIN account_groups g ON g.id = l.group_id
                          WHERE o.voucher_id = v.id AND o.amount < 0 AND g.name = 'Cash-in-Hand')
               AND NOT EXISTS(SELECT 1 FROM bank_clearances c WHERE c.posting_id = p.id)
               AND NOT EXISTS(SELECT 1 FROM voucher_reversals r WHERE r.original_voucher_id = v.id)
             ORDER BY 1 DESC, 9, 8",
        )?;
        let mut rows = statement.query(params![company, bank, from, to])?;
        let mut totals = [0_i128; 2];
        let mut count = 0;
        while let Some(r) = rows.next()? {
            let kind: String = r.get(0)?;
            let amount: i64 = r.get(5)?;
            totals[usize::from(kind == "Cash")] += i128::from(amount);
            count += usize::from(kind == "Cheque");
            let text = |at| r.get::<_, String>(at).map(Cell::from);
            table.push_styled(
                vec![
                    kind.into(),
                    text(1)?,
                    text(2)?,
                    text(3)?,
                    text(4)?,
                    amount.into(),
                    text(6)?,
                ],
                RowStyle::Normal,
                0,
                Some(r.get(7)?),
            );
        }
        if table.rows.is_empty() {
            table
                .notes
                .push("There are no cheques or cash to deposit in this period.".into());
            return Ok(table);
        }
        let total = totals[0] + totals[1];
        let blank = || Cell::from(String::new());
        table.push_styled(
            vec![
                "Total".to_owned().into(),
                blank(),
                blank(),
                blank(),
                blank(),
                total.into(),
                blank(),
            ],
            RowStyle::Total,
            0,
            None,
        );
        table.notes.push(format!(
            "{count} cheques of ₹{} and cash of ₹{}. {}",
            grouped(totals[0], 2, true),
            grouped(totals[1], 2, true),
            rupees_in_words(total)
        ));
        Ok(table)
    }
}
