//! Cheque details of bank payments, and printing them on bank cheque leaves.
use crate::sharing::Cached as _;
use crate::{
    banking::BANKS,
    details::{add_bank_instrument, BankInstrument},
    parse_date, required,
    tables::{escape, grouped, rupees_in_words, ColumnKind as Column, ReportTable},
    Error, Result, Store,
};
use rusqlite::{params, OptionalExtension};
use std::fmt::Write as _;

#[derive(Debug, Clone, Default)]
pub struct Cheque {
    pub number: String,
    pub date: Option<String>,
    pub payee: Option<String>,
    /// Cheque, NEFT and so on.
    pub mode: String,
    /// Bank and branch of a cheque received.
    pub drawn_on: String,
}

impl Store {
    /// Record how a payment was made from the bank. Replaces earlier details.
    pub fn save_cheque(&mut self, company: i64, voucher: i64, cheque: &Cheque) -> Result<()> {
        let number = required(&cheque.number, "Cheque or transfer number")?;
        let found: Option<(i64, i64, String)> = self
            .conn
            .read_row(
                &format!(
                    "{BANKS} SELECT p.ledger_id, p.amount, v.date FROM postings p
                     JOIN vouchers v ON v.id = p.voucher_id JOIN ledgers l ON l.id = p.ledger_id
                     WHERE v.company_id = ?1 AND v.id = ?2 AND l.group_id IN (SELECT id FROM bank)
                     ORDER BY p.amount LIMIT 1"
                ),
                params![company, voucher],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((ledger_id, amount, posted)) = found else {
            return Err(Error::Validation(
                "This voucher does not use a bank account".into(),
            ));
        };
        let number = if number.eq_ignore_ascii_case("next") {
            &self.next_cheque(ledger_id)?
        } else {
            number
        };
        let day = match &cheque.date {
            Some(date) => parse_date(date)?.to_string(),
            None => posted,
        };
        let payee = match &cheque.payee {
            Some(payee) => payee.trim().to_owned(),
            None => self.conn.read_row(
                "SELECT l.name FROM postings p JOIN ledgers l ON l.id = p.ledger_id
                 WHERE p.voucher_id = ?1 AND p.ledger_id != ?2 ORDER BY p.is_party DESC, ABS(p.amount) DESC LIMIT 1",
                params![voucher, ledger_id],
                |r| r.get(0),
            ).optional()?.unwrap_or_default(),
        };
        let tx = self.conn.transaction()?;
        tx.change(
            "DELETE FROM bank_instruments WHERE company_id = ?1 AND voucher_id = ?2 AND ledger_id = ?3",
            params![company, voucher, ledger_id],
        )?;
        let used: bool = tx.read_row(
            "SELECT EXISTS(SELECT 1 FROM bank_instruments b WHERE b.company_id = ?1 AND b.ledger_id = ?2 AND b.instrument_number = ?3
                AND b.transaction_type = ?4 AND b.amount < 0 AND NOT EXISTS(SELECT 1 FROM voucher_reversals r WHERE r.original_voucher_id = b.voucher_id))",
            params![company, ledger_id, number, cheque.mode],
            |r| r.get(0),
        )?;
        if used && amount < 0 {
            return Err(Error::Validation(format!(
                "{} {number} was already used from this bank account",
                cheque.mode
            )));
        }
        add_bank_instrument(
            &tx,
            company,
            voucher,
            &BankInstrument {
                ledger_id,
                amount,
                transaction_type: cheque.mode.clone(),
                instrument_number: number.to_owned(),
                instrument_date: Some(day),
                payee,
                bank_name: cheque.drawn_on.trim().to_owned(),
                ..BankInstrument::default()
            },
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Cheques and transfers by their own date.
    pub fn cheque_table(
        &self,
        company: i64,
        bank: Option<i64>,
        from: &str,
        to: &str,
    ) -> Result<ReportTable> {
        let mut table = ReportTable::new(
            "Cheques and transfers",
            &self.company_name(company)?,
            &format!("{from} to {to}"),
            &[
                ("Date", Column::Date),
                ("Type", Column::Text),
                ("Number", Column::Text),
                ("Payee", Column::Text),
                ("Bank", Column::Text),
                ("Paid", Column::Money),
                ("Received", Column::Money),
                ("Cleared", Column::Date),
                ("Voucher id", Column::Text),
            ],
        );
        let mut statement = self.conn.prepare_cached(
            "SELECT COALESCE(NULLIF(b.instrument_date, ''), v.date), b.transaction_type, b.instrument_number, b.payee, l.name, b.amount,
                    (SELECT MAX(c.cleared_on) FROM bank_clearances c JOIN postings p ON p.id = c.posting_id
                     WHERE p.voucher_id = v.id AND p.ledger_id = b.ledger_id), v.id
             FROM bank_instruments b JOIN vouchers v ON v.id = b.voucher_id JOIN ledgers l ON l.id = b.ledger_id
             WHERE b.company_id = ?1 AND (?2 IS NULL OR b.ledger_id = ?2)
               AND COALESCE(NULLIF(b.instrument_date, ''), v.date) BETWEEN ?3 AND ?4
             ORDER BY 1, b.id",
        )?;
        let mut rows = statement.query(params![company, bank, from, to])?;
        while let Some(r) = rows.next()? {
            let amount: i64 = r.get(5)?;
            let voucher: i64 = r.get(7)?;
            let text = |index| {
                r.get::<_, Option<String>>(index)
                    .map(Option::unwrap_or_default)
            };
            table.push_styled(
                vec![
                    text(0)?.into(),
                    text(1)?.into(),
                    text(2)?.into(),
                    text(3)?.into(),
                    text(4)?.into(),
                    (amount < 0).then_some(-amount).into(),
                    (amount > 0).then_some(amount).into(),
                    text(6)?.into(),
                    voucher.to_string().into(),
                ],
                crate::tables::RowStyle::Normal,
                0,
                Some(voucher),
            );
        }
        Ok(table)
    }

    /// A cheque laid out for an Indian CTS-2010 leaf of 202 by 92 mm. The
    /// shift, in millimetres, corrects for the printer.
    pub fn cheque_html(
        &self,
        company: i64,
        voucher: i64,
        account_payee: bool,
        shift: (i64, i64),
    ) -> Result<String> {
        let found: Option<(i64, String, String)> = self
            .conn
            .read_row(
                "SELECT b.amount, COALESCE(NULLIF(b.instrument_date, ''), v.date), b.payee
                 FROM bank_instruments b JOIN vouchers v ON v.id = b.voucher_id
                 WHERE b.company_id = ?1 AND b.voucher_id = ?2 AND b.amount < 0
                   AND (b.transaction_type = '' OR lower(b.transaction_type) LIKE '%cheque%') ORDER BY b.id LIMIT 1",
                params![company, voucher],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((amount, date, payee)) = found else {
            return Err(Error::Validation(
                "This voucher has no cheque. Record one with cheque set".into(),
            ));
        };
        let payee = required(&payee, "Payee")?.to_owned();
        let amount = -i128::from(amount);
        let mut h = format!(
            "<!doctype html><html><head><meta charset=\"utf-8\"><title>Cheque</title><style>@page{{size:202mm 92mm;margin:0}}\
             html,body{{margin:0}}body{{position:relative;width:202mm;height:92mm;overflow:hidden;font:4mm Arial,sans-serif;color:#000}}\
             div{{position:absolute;white-space:nowrap}}.words{{width:140mm;white-space:normal;line-height:8mm;text-indent:18mm}}\
             .cross{{border:solid #000;border-width:.3mm 0;padding:.6mm 3mm;transform:rotate(-35deg);font-size:3mm}}</style></head><body>"
        );
        let mut place = |x: i64, y: i64, class: &str, text: &str| {
            let _ = write!(
                h,
                "<div class=\"{class}\" style=\"left:{}mm;top:{}mm\">{}</div>",
                x + shift.0,
                y + shift.1,
                escape(text)
            );
        };
        for (index, digit) in parse_date(&date)?
            .format("%d%m%Y")
            .to_string()
            .chars()
            .enumerate()
        {
            place(158 + 5 * index as i64, 8, "", &digit.to_string());
        }
        place(24, 20, "", &payee);
        place(
            10,
            27,
            "words",
            &rupees_in_words(amount).replacen("Rupees ", "", 1),
        );
        place(160, 36, "", &format!("{}/-", grouped(amount, 2, true)));
        if account_payee {
            place(4, 12, "cross", "A/C PAYEE ONLY");
        }
        h.push_str("</body></html>");
        Ok(h)
    }
}
