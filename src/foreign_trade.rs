//! Invoices, receipts and payments in a foreign currency: what is owed in it,
//! and the gain or loss as its rate moves.
use crate::sharing::Cached as _;
use crate::{
    currencies::{format_exchange_rate, format_foreign_amount, ForeignCurrency, ForeignRate},
    parse_date, required,
    tables::{ColumnKind as Column, ReportTable, RowStyle},
    Error, Posting, Result, Store, VoucherDraft, VoucherKind,
};
use rusqlite::{params, Connection, OptionalExtension};

pub(crate) const TABLES: &[&str] = &["currency_revaluations"];

pub(crate) fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS currency_revaluations(
            voucher_id INTEGER PRIMARY KEY REFERENCES vouchers(id),
            company_id INTEGER NOT NULL REFERENCES companies(id)
        );",
    )?;
    Ok(())
}

/// A ledger's balance in a foreign currency and what it stands at in the books.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForeignBalance {
    pub ledger_id: i64,
    pub ledger: String,
    pub currency_id: i64,
    pub code: String,
    pub places: u8,
    /// Debit is above zero.
    pub foreign: i64,
    pub base: i64,
}

/// The amount of a voucher in its foreign currency.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForeignTotal {
    pub code: String,
    pub amount: String,
    pub rate: String,
}

/// Foreign units in the books' currency, both in their smallest units.
pub fn to_base(amount: i64, rate: i64, places: u8) -> Result<i64> {
    scale(
        amount,
        i128::from(rate),
        10_i128.pow(u32::from(places)) * 1_000_000,
    )
}

pub fn to_foreign(amount: i64, rate: i64, places: u8) -> Result<i64> {
    if rate <= 0 {
        return Err(Error::Validation("Exchange rate must be positive".into()));
    }
    scale(
        amount,
        10_i128.pow(u32::from(places)) * 1_000_000,
        i128::from(rate),
    )
}

pub(crate) fn scale(amount: i64, by: i128, over: i128) -> Result<i64> {
    let product = i128::from(amount).abs() * by;
    let (product, over) = if over < 0 {
        (-product, -over)
    } else {
        (product, over)
    };
    let rounded = (product + product.signum() * over / 2) / over;
    i64::try_from(rounded * i128::from(amount.signum()))
        .map_err(|_| Error::Validation("The converted amount is too large".into()))
}

impl Store {
    pub fn foreign_currency_named(&self, company: i64, code: &str) -> Result<ForeignCurrency> {
        self.foreign_currencies(company)?
            .into_iter()
            .find(|c| c.code.eq_ignore_ascii_case(code.trim()))
            .ok_or_else(|| {
                Error::Validation(format!(
                    "There is no currency {}. Add it with currency create",
                    code.trim()
                ))
            })
    }

    /// The latest rate on a date.
    pub fn foreign_rate_on(
        &self,
        company: i64,
        currency: &ForeignCurrency,
        date: &str,
    ) -> Result<Option<ForeignRate>> {
        let date = parse_date(date)?.to_string();
        Ok(self
            .foreign_rates(company, currency.id)?
            .into_iter()
            .filter(|rate| rate.date <= date)
            .max_by(|a, b| (&a.date, a.id).cmp(&(&b.date, b.id))))
    }

    /// The rate for a voucher. A rate given by hand is recorded for the date.
    pub fn voucher_rate(
        &mut self,
        company: i64,
        currency: &ForeignCurrency,
        date: &str,
        given: Option<i64>,
    ) -> Result<ForeignRate> {
        let known = self.foreign_rate_on(company, currency, date)?;
        let missing = || {
            Error::Validation(format!(
                "There is no rate for {} on {date}. Give --exchange-rate",
                currency.code
            ))
        };
        match given {
            None => known.ok_or_else(missing),
            Some(rate) => match known {
                Some(known) if known.rate == rate => Ok(known),
                _ => {
                    self.record_foreign_rate(
                        company,
                        currency.id,
                        date,
                        rate,
                        "Used on a voucher",
                    )?;
                    self.foreign_rate_on(company, currency, date)?
                        .ok_or_else(missing)
                }
            },
        }
    }

    /// Record what a saved voucher's entries on one ledger are in a foreign
    /// currency.
    pub fn attach_foreign_amount(
        &mut self,
        company: i64,
        voucher: i64,
        rate: i64,
        ledger: i64,
        foreign: i64,
    ) -> Result<()> {
        let tx = self.conn.transaction()?;
        attach(&tx, company, voucher, rate, ledger, foreign)?;
        tx.commit()?;
        Ok(())
    }

    /// Give a credit or debit note its share of a foreign invoice's amount.
    pub fn credit_foreign_invoice(
        &mut self,
        company: i64,
        invoice_voucher: i64,
        note_voucher: i64,
        party: i64,
    ) -> Result<()> {
        let billed: Option<(i64, i64, i64)> = self
            .conn
            .read_row(
                "SELECT f.rate_id, SUM(p.amount), SUM(a.foreign_amount) FROM foreign_vouchers f
                 JOIN postings p ON p.voucher_id = f.voucher_id JOIN foreign_posting_amounts a ON a.posting_id = p.id
                 WHERE f.company_id = ?1 AND f.voucher_id = ?2 AND p.ledger_id = ?3 GROUP BY f.rate_id",
                params![company, invoice_voucher, party],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((rate, base, foreign)) = billed else {
            return Ok(());
        };
        let credited: i64 = self.conn.read_row(
            "SELECT COALESCE(SUM(amount), 0) FROM postings WHERE voucher_id = ?1 AND ledger_id = ?2",
            params![note_voucher, party],
            |r| r.get(0),
        )?;
        let share = scale(credited, i128::from(foreign), i128::from(base))?;
        if share == 0 {
            return Ok(());
        }
        self.attach_foreign_amount(company, note_voucher, rate, party, share)
    }

    /// What the voucher that starts a named bill has for the party, in the
    /// books' money and in the foreign currency.
    pub fn reference_in_currency(
        &self,
        company: i64,
        party: i64,
        name: &str,
        currency: i64,
    ) -> Result<Option<(i64, i64)>> {
        let (base, foreign): (Option<i64>, Option<i64>) = self.conn.read_row(
            "SELECT ABS(SUM(p.amount)), ABS(SUM(a.foreign_amount)) FROM postings p
             JOIN foreign_posting_amounts a ON a.posting_id = p.id
             JOIN foreign_vouchers f ON f.voucher_id = p.voucher_id JOIN foreign_rates r ON r.id = f.rate_id
             WHERE f.company_id = ?1 AND p.ledger_id = ?2 AND r.currency_id = ?4 AND p.voucher_id = (
                SELECT b.voucher_id FROM bill_references b WHERE b.company_id = ?1 AND b.ledger_id = ?2
                  AND b.kind = 'New Ref' AND lower(trim(b.name)) = lower(trim(?3)) ORDER BY b.voucher_id LIMIT 1)",
            params![company, party, name, currency],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        Ok(base
            .zip(foreign)
            .filter(|(base, foreign)| *base > 0 && *foreign > 0))
    }

    /// Exchange gain or loss of each party: on money that has come or gone,
    /// and on what is still open at the rate of the date.
    pub fn exchange_difference_table(
        &self,
        company: i64,
        as_of: &str,
        parties: &[i64],
    ) -> Result<ReportTable> {
        let mut table = ReportTable::new(
            "Exchange differences",
            &self.company_name(company)?,
            &format!("Up to {as_of}. Losses are below zero"),
            &[
                ("Party", Column::Text),
                ("Currency", Column::Text),
                ("Realised", Column::Money),
                ("Unrealised", Column::Money),
                ("Total", Column::Money),
                ("Not yet posted", Column::Money),
            ],
        );
        table.indian_digits = true;
        let mut statement = self.conn.prepare(
            "SELECT p.amount, a.foreign_amount, r.rate,
                    EXISTS(SELECT 1 FROM invoices i WHERE i.voucher_id = v.id)
             FROM foreign_vouchers f JOIN vouchers v ON v.id = f.voucher_id JOIN foreign_rates r ON r.id = f.rate_id
             JOIN postings p ON p.voucher_id = v.id JOIN foreign_posting_amounts a ON a.posting_id = p.id
             WHERE f.company_id = ?1 AND v.date <= ?2 AND p.ledger_id = ?3",
        )?;
        let mut sums = [0_i64; 4];
        for balance in self.foreign_balances(company, as_of)? {
            if !parties.contains(&balance.ledger_id) {
                continue;
            }
            let entries = statement
                .query_map(
                    params![company, parse_date(as_of)?.to_string(), balance.ledger_id],
                    |r| {
                        Ok((
                            r.get::<_, i64>(0)?,
                            r.get::<_, i64>(1)?,
                            r.get::<_, i64>(2)?,
                            r.get::<_, bool>(3)?,
                        ))
                    },
                )?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let (mut realised, mut base) = (0, 0);
            for (amount, foreign, rate, invoice) in entries {
                base += amount;
                if !invoice {
                    realised += amount - to_base(foreign, rate, balance.places)?;
                }
            }
            let value = self.value_on(company, &balance, as_of)?.1.ok_or_else(|| {
                Error::Validation(format!("There is no rate for {} on {as_of}", balance.code))
            })?;
            let open = value - base;
            let amounts = [realised, open, realised + open, value - balance.base];
            if amounts.iter().all(|amount| *amount == 0) {
                continue;
            }
            let mut row = vec![balance.ledger.into(), balance.code.into()];
            for (sum, amount) in sums.iter_mut().zip(amounts) {
                *sum += amount;
                row.push(amount.into());
            }
            table.push_styled(row, RowStyle::Normal, 0, Some(balance.ledger_id));
        }
        let mut total = vec!["Total".into(), "".into()];
        total.extend(sums.map(|sum| sum.into()));
        table.push_styled(total, RowStyle::Total, 0, None);
        table.notes.push(
            "Realised is what --exchange-ledger posted on receipts and payments. currency revalue posts what is not yet posted.".into(),
        );
        Ok(table)
    }

    /// Whether a ledger was brought to a new rate by a date.
    pub fn was_revalued(&self, company: i64, ledger: i64, date: &str) -> Result<bool> {
        Ok(self.conn.read_row(
            "SELECT EXISTS(SELECT 1 FROM currency_revaluations c JOIN vouchers v ON v.id = c.voucher_id
                JOIN postings p ON p.voucher_id = v.id
                WHERE v.company_id = ?1 AND p.ledger_id = ?2 AND v.date <= ?3
                  AND NOT EXISTS(SELECT 1 FROM voucher_reversals x WHERE x.original_voucher_id = v.id))",
            params![company, ledger, date],
            |r| r.get(0),
        )?)
    }

    /// What an invoice came to for the party, in the books' money and in the
    /// foreign currency. Nothing when it is not in that currency.
    pub fn bill_in_currency(
        &self,
        company: i64,
        invoice: i64,
        currency: i64,
    ) -> Result<Option<(i64, i64)>> {
        let (base, foreign): (Option<i64>, Option<i64>) = self.conn.read_row(
            "SELECT ABS(SUM(p.amount)), ABS(SUM(a.foreign_amount)) FROM invoices i
             JOIN foreign_vouchers f ON f.voucher_id = i.voucher_id JOIN foreign_rates r ON r.id = f.rate_id
             JOIN postings p ON p.voucher_id = i.voucher_id AND p.ledger_id = i.party_ledger_id
             JOIN foreign_posting_amounts a ON a.posting_id = p.id
             WHERE i.company_id = ?1 AND i.id = ?2 AND r.currency_id = ?3",
            params![company, invoice, currency],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        Ok(base
            .zip(foreign)
            .filter(|(base, foreign)| *base > 0 && *foreign > 0))
    }

    /// What a voucher came to in its foreign currency.
    pub fn foreign_total(&self, company: i64, voucher: i64) -> Result<Option<ForeignTotal>> {
        Ok(self
            .conn
            .read_row(
                "SELECT c.code, c.decimal_places, r.rate,
                        (SELECT COALESCE(MAX(SUM(MAX(a.foreign_amount, 0)), -SUM(MIN(a.foreign_amount, 0))), 0)
                         FROM postings p JOIN foreign_posting_amounts a ON a.posting_id = p.id WHERE p.voucher_id = f.voucher_id)
                 FROM foreign_vouchers f JOIN foreign_rates r ON r.id = f.rate_id JOIN foreign_currencies c ON c.id = r.currency_id
                 WHERE f.company_id = ?1 AND f.voucher_id = ?2",
                params![company, voucher],
                |r| {
                    Ok(ForeignTotal {
                        code: r.get(0)?,
                        amount: format_foreign_amount(r.get(3)?, r.get(1)?),
                        rate: format_exchange_rate(r.get(2)?),
                    })
                },
            )
            .optional()?)
    }

    /// Every ledger with entries in a foreign currency.
    pub fn foreign_balances(&self, company: i64, as_of: &str) -> Result<Vec<ForeignBalance>> {
        let as_of = parse_date(as_of)?.to_string();
        // Entries without a foreign amount count only when they bring the
        // ledger to a new rate.
        let mut statement = self.conn.prepare(
            "WITH entries AS (
                SELECT p.ledger_id, r.currency_id, a.foreign_amount, p.amount
                FROM foreign_vouchers f JOIN vouchers v ON v.id = f.voucher_id
                JOIN foreign_rates r ON r.id = f.rate_id JOIN postings p ON p.voucher_id = v.id
                JOIN foreign_posting_amounts a ON a.posting_id = p.id
                WHERE f.company_id = ?1 AND v.date <= ?2),
             moves AS (
                SELECT p.ledger_id, p.amount FROM postings p JOIN vouchers v ON v.id = p.voucher_id
                WHERE v.company_id = ?1 AND v.date <= ?2 AND (
                    v.id IN (SELECT voucher_id FROM currency_revaluations)
                    OR v.id IN (SELECT x.reversal_voucher_id FROM voucher_reversals x JOIN currency_revaluations y ON y.voucher_id = x.original_voucher_id)))
             SELECT e.ledger_id, l.name, c.id, c.code, c.decimal_places, SUM(e.foreign_amount),
                    SUM(e.amount) + COALESCE((SELECT SUM(m.amount) FROM moves m WHERE m.ledger_id = e.ledger_id), 0),
                    COUNT(*) OVER (PARTITION BY e.ledger_id)
             FROM entries e JOIN ledgers l ON l.id = e.ledger_id JOIN foreign_currencies c ON c.id = e.currency_id
             WHERE l.category IN ('Asset', 'Liability')
             GROUP BY e.ledger_id, c.id ORDER BY l.name, c.code",
        )?;
        let mut rows = statement.query(params![company, as_of])?;
        let mut found = Vec::new();
        while let Some(r) = rows.next()? {
            let ledger: String = r.get(1)?;
            if r.get::<_, i64>(7)? > 1 {
                return Err(Error::Validation(format!(
                    "{ledger} has entries in more than one foreign currency. Use one ledger for each"
                )));
            }
            found.push(ForeignBalance {
                ledger_id: r.get(0)?,
                ledger,
                currency_id: r.get(2)?,
                code: r.get(3)?,
                places: r.get(4)?,
                foreign: r.get(5)?,
                base: r.get(6)?,
            });
        }
        Ok(found)
    }

    /// Balances in foreign currencies at the rates of a date, with the gain or
    /// loss not yet in the books.
    pub fn foreign_balance_table(&self, company: i64, as_of: &str) -> Result<ReportTable> {
        let mut table = ReportTable::new(
            "Foreign currency balances",
            &self.company_name(company)?,
            &format!("As at {as_of}. Credit balances are below zero"),
            &[
                ("Ledger", Column::Text),
                ("Currency", Column::Text),
                ("Foreign balance", Column::Money),
                ("In the books", Column::Money),
                ("Rate", Column::Text),
                ("At this rate", Column::Money),
                ("Gain or loss", Column::Money),
            ],
        );
        table.indian_digits = true;
        let mut sum = 0;
        for balance in self.foreign_balances(company, as_of)? {
            if balance.foreign == 0 && balance.base == 0 {
                continue;
            }
            let (rate, value) = self.value_on(company, &balance, as_of)?;
            let gain = value.map(|value| value - balance.base);
            sum += gain.unwrap_or(0);
            table.push_styled(
                vec![
                    balance.ledger.into(),
                    balance.code.into(),
                    (balance.foreign * 100 / 10_i64.pow(u32::from(balance.places))).into(),
                    balance.base.into(),
                    rate.into(),
                    value.into(),
                    gain.into(),
                ],
                RowStyle::Normal,
                0,
                Some(balance.ledger_id),
            );
        }
        let mut total = vec!["Total".into()];
        total.extend((0..5).map(|_| "".into()));
        total.push(sum.into());
        table.push_styled(total, RowStyle::Total, 0, None);
        table
            .notes
            .push("Below zero is a loss. currency revalue posts it.".into());
        Ok(table)
    }

    fn value_on(
        &self,
        company: i64,
        balance: &ForeignBalance,
        as_of: &str,
    ) -> Result<(String, Option<i64>)> {
        if balance.foreign == 0 {
            return Ok((String::new(), Some(0)));
        }
        let currency = ForeignCurrency {
            id: balance.currency_id,
            code: balance.code.clone(),
            decimal_places: balance.places,
        };
        Ok(match self.foreign_rate_on(company, &currency, as_of)? {
            Some(rate) => (
                format_exchange_rate(rate.rate),
                Some(to_base(balance.foreign, rate.rate, balance.places)?),
            ),
            None => (String::new(), None),
        })
    }

    /// Post a journal that brings foreign balances to the rates of a date.
    /// Returns the voucher and the gain, or nothing when they agree already.
    pub fn revalue_currencies(
        &mut self,
        company: i64,
        date: &str,
        gain_ledger: i64,
        number: &str,
        only: Option<i64>,
    ) -> Result<Option<(i64, i64)>> {
        required(number, "Voucher number")?;
        let mut postings = Vec::new();
        let mut gain = 0;
        for balance in self.foreign_balances(company, date)? {
            if only.is_some_and(|ledger| ledger != balance.ledger_id) {
                continue;
            }
            let value = self.value_on(company, &balance, date)?.1.ok_or_else(|| {
                Error::Validation(format!("There is no rate for {} on {date}", balance.code))
            })?;
            let change = value - balance.base;
            if change != 0 {
                gain += change;
                postings.push(Posting {
                    ledger_id: balance.ledger_id,
                    amount: change,
                });
            }
        }
        if postings.is_empty() {
            return Ok(None);
        }
        if gain != 0 {
            postings.push(Posting {
                ledger_id: gain_ledger,
                amount: -gain,
            });
        }
        let voucher = self.post_voucher_draft(
            company,
            VoucherDraft {
                kind: VoucherKind::Journal,
                reference: number,
                date,
                narration: &format!("Foreign balances at the rates of {date}"),
                postings: &postings,
                party_lines: &[],
            },
        )?;
        self.conn.change(
            "INSERT INTO currency_revaluations(voucher_id, company_id) VALUES (?1, ?2)",
            params![voucher, company],
        )?;
        Ok(Some((voucher, gain)))
    }
}

fn attach(
    conn: &Connection,
    company: i64,
    voucher: i64,
    rate: i64,
    ledger: i64,
    foreign: i64,
) -> Result<()> {
    let postings: Vec<(i64, i64)> = conn
        .prepare(
            "SELECT p.id, p.amount FROM postings p JOIN vouchers v ON v.id = p.voucher_id
             WHERE v.company_id = ?1 AND v.id = ?2 AND p.ledger_id = ?3 ORDER BY p.id",
        )?
        .query_map(params![company, voucher, ledger], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let total: i128 = postings.iter().map(|(_, amount)| i128::from(*amount)).sum();
    if total == 0 || (total > 0) != (foreign > 0) {
        return Err(Error::Validation(
            "The voucher has no such amount in the foreign currency".into(),
        ));
    }
    conn.change(
        "INSERT OR IGNORE INTO foreign_vouchers(voucher_id, company_id, rate_id) VALUES (?1, ?2, ?3)",
        params![voucher, company, rate],
    )?;
    let mut left = foreign;
    for (index, (posting, amount)) in postings.iter().enumerate() {
        let share = if index + 1 == postings.len() {
            left
        } else {
            (i128::from(foreign) * i128::from(*amount) / total) as i64
        };
        left -= share;
        if share != 0 {
            conn.change(
                "INSERT INTO foreign_posting_amounts(posting_id, foreign_amount) VALUES (?1, ?2)",
                params![posting, share],
            )?;
        }
    }
    Ok(())
}
