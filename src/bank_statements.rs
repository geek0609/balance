//! Reading the CSV statements banks offer for download and finding the
//! vouchers they belong to.
use crate::sharing::Cached as _;
use crate::{
    banking::StatementRow, parse_date, Error, Posting, Result, Store, VoucherDraft, VoucherKind,
};
use rusqlite::params;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};

/// What an import did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StatementImport {
    pub added: usize,
    pub already_there: usize,
}

/// A statement line that could belong to several vouchers, or to none.
#[derive(Debug, Clone)]
pub struct UnmatchedLine {
    pub statement: i64,
    pub date: String,
    pub description: String,
    pub amount: i64,
    /// Posting, voucher number and voucher date.
    pub candidates: Vec<(i64, String, String)>,
}

/// Dates as Indian banks write them: day first, with a name or a number for
/// the month and two or four digits for the year.
pub(crate) fn bank_date(text: &str) -> Option<String> {
    let text = text.trim();
    // A time may follow the date.
    let text = match text.split_once(' ') {
        Some((date, _)) if date.len() >= 8 => date,
        _ => text,
    };
    if parse_date(text).is_ok() {
        return parse_date(text).ok().map(|date| date.to_string());
    }
    let plain = text.replace(['/', '.', ' '], "-");
    let year = plain.rsplit('-').next().map_or(0, str::len);
    let formats: &[&str] = if year == 4 {
        &["%d-%m-%Y", "%d-%b-%Y", "%d-%B-%Y"]
    } else {
        &["%d-%m-%y", "%d-%b-%y"]
    };
    formats
        .iter()
        .find_map(|format| chrono::NaiveDate::parse_from_str(&plain, format).ok())
        .map(|date| date.to_string())
}

/// "1,234.50", "1,234.50 Dr", "(1,234.50)" or "-1234.5" in hundredths.
pub(crate) fn bank_amount(text: &str) -> Option<i64> {
    let lower = text.trim().to_lowercase().replace([',', '₹', ' '], "");
    if lower.is_empty() || lower == "-" {
        return Some(0);
    }
    let (body, negative) = if let Some(body) = lower.strip_suffix("dr") {
        (body, true)
    } else if let Some(body) = lower.strip_suffix("cr") {
        (body, false)
    } else if let Some(body) = lower.strip_prefix('(').and_then(|t| t.strip_suffix(')')) {
        (body, true)
    } else if let Some(body) = lower.strip_prefix('-') {
        (body, true)
    } else {
        (lower.strip_prefix('+').unwrap_or(&lower), false)
    };
    let body = body.trim_end_matches('.');
    let value = crate::parse_amount(body).ok()?;
    Some(if negative { -value } else { value })
}

pub(crate) struct Columns {
    pub date: usize,
    pub text: usize,
    pub reference: Option<usize>,
    pub amount: Option<usize>,
    pub side: Option<usize>,
    pub out: Option<usize>,
    pub into: Option<usize>,
    pub balance: Option<usize>,
}

pub(crate) fn columns(row: &csv::StringRecord) -> Option<Columns> {
    let names: Vec<String> = row
        .iter()
        .map(|name| {
            name.trim_start_matches('\u{feff}')
                .to_lowercase()
                .chars()
                .filter(char::is_ascii_alphabetic)
                .collect()
        })
        .collect();
    let find = |wanted: &[&str]| {
        wanted
            .iter()
            .find_map(|wanted| names.iter().position(|name| name == wanted))
            .or_else(|| {
                wanted
                    .iter()
                    .filter(|wanted| wanted.len() > 5)
                    .find_map(|wanted| names.iter().position(|name| name.starts_with(wanted)))
            })
    };
    let out = find(&[
        "withdrawal",
        "withdrawals",
        "withdrawalamt",
        "debit",
        "debitamount",
        "dr",
        "paidout",
    ]);
    let into = find(&[
        "deposit",
        "deposits",
        "depositamt",
        "credit",
        "creditamount",
        "cr",
        "paidin",
    ]);
    let amount = find(&["amount", "transactionamount", "amountinr", "amt"]);
    if amount.is_none() && (out.is_none() || into.is_none()) {
        return None;
    }
    Some(Columns {
        date: find(&[
            "date",
            "transactiondate",
            "txndate",
            "trandate",
            "postdate",
            "valuedate",
        ])?,
        text: find(&[
            "narration",
            "description",
            "particulars",
            "transactionremarks",
            "remarks",
            "details",
            "transactiondetails",
        ])?,
        reference: find(&[
            "chqrefno",
            "refno",
            "chequeno",
            "referenceno",
            "chequenumber",
            "transactionid",
            "refnochequeno",
            "reference",
            "id",
            "utr",
        ]),
        amount: amount.filter(|_| out.is_none() || into.is_none()),
        side: find(&["crdr", "drcr", "type", "debitcredit", "transactiontype"]),
        out,
        into,
        balance: find(&["balance", "closingbalance", "runningbalance", "balanceinr"]),
    })
}

/// Read a downloaded CSV statement. The heading row is found by its column
/// names, so title lines above it and totals below it do no harm.
pub fn read_statement(bytes: &[u8]) -> Result<Vec<StatementRow>> {
    let bytes = crate::sheets::as_text(bytes)?;
    let text = String::from_utf8_lossy(&bytes);
    let delimiter = [b',', b'\t', b';', b'|']
        .into_iter()
        .max_by_key(|d| text.bytes().filter(|b| b == d).count())
        .unwrap_or(b',');
    let mut reader = csv::ReaderBuilder::new()
        .has_headers(false)
        .flexible(true)
        .delimiter(delimiter)
        .from_reader(text.as_bytes());
    let mut layout = None;
    let mut rows = Vec::new();
    let mut repeats: HashMap<String, usize> = HashMap::new();
    for (index, record) in reader.records().enumerate() {
        let record = record.map_err(|e| {
            Error::Validation(format!(
                "Cannot read line {} of the statement: {e}",
                index + 1
            ))
        })?;
        let Some(c) = &layout else {
            layout = columns(&record);
            continue;
        };
        let cell = |at: Option<usize>| at.and_then(|at| record.get(at)).unwrap_or("").trim();
        let Some(date) = bank_date(cell(Some(c.date))) else {
            continue;
        };
        let wrong = |what: &str| {
            Error::Validation(format!(
                "Line {} of the statement has an amount that cannot be read: {what}",
                index + 1
            ))
        };
        let read = |at: Option<usize>| bank_amount(cell(at)).ok_or_else(|| wrong(cell(at)));
        let amount = if c.amount.is_some() {
            let value = read(c.amount)?;
            let side = cell(c.side).to_lowercase();
            let deposit = side.starts_with("dep");
            if side.starts_with('d') && !deposit || side.starts_with("wi") {
                -value.abs()
            } else {
                value
            }
        } else {
            read(c.into)?.abs() - read(c.out)?.abs()
        };
        if amount == 0 {
            continue;
        }
        let reference = cell(c.reference);
        let mut description = cell(Some(c.text))
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let plain = reference.trim_start_matches('0');
        if !plain.is_empty() && !description.contains(plain) {
            description = format!("{description} ({reference})");
        }
        // The same line read again must get the same id.
        let key = format!("{date}|{description}|{amount}|{}", cell(c.balance));
        let repeat = repeats.entry(key.clone()).or_insert(0);
        *repeat += 1;
        let digest = Sha256::digest(format!("{key}|{repeat}"));
        rows.push(StatementRow {
            external_id: digest[..12].iter().map(|b| format!("{b:02x}")).collect(),
            date,
            description,
            amount,
        });
    }
    if layout.is_none() {
        return Err(Error::Validation(
            "No heading row found. The statement needs columns for the date, the description and the amount, or withdrawals and deposits".into(),
        ));
    }
    if rows.is_empty() {
        return Err(Error::Validation(
            "The statement has no transactions".into(),
        ));
    }
    Ok(rows)
}

/// Words of a name worth looking for in a bank's description.
fn words(text: &str) -> HashSet<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| word.len() > 3)
        .map(str::to_owned)
        .collect()
}

impl Store {
    /// Add a downloaded statement. Lines already imported are left alone, so
    /// overlapping statements can be imported one after another.
    pub fn import_statement(
        &mut self,
        company: i64,
        ledger: i64,
        bytes: &[u8],
    ) -> Result<StatementImport> {
        let rows = read_statement(bytes)?;
        let known: bool = self.conn.read_row(
            "SELECT EXISTS(SELECT 1 FROM ledgers WHERE id = ?1 AND company_id = ?2 AND category IN ('Asset', 'Liability'))",
            params![ledger, company],
            |r| r.get(0),
        )?;
        if !known {
            return Err(Error::Validation("Choose a bank ledger".into()));
        }
        let mut result = StatementImport::default();
        let tx = self.conn.transaction()?;
        for row in &rows {
            let exists: bool = tx.read_row(
                "SELECT EXISTS(SELECT 1 FROM bank_statement_entries WHERE company_id = ?1 AND ledger_id = ?2 AND external_id = ?3)",
                params![company, ledger, row.external_id],
                |r| r.get(0),
            )?;
            if exists {
                result.already_there += 1;
                continue;
            }
            tx.change(
                "INSERT INTO bank_statement_entries(company_id, ledger_id, external_id, date, description, amount) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![company, ledger, row.external_id, row.date, row.description, row.amount],
            )?;
            result.added += 1;
        }
        tx.commit()?;
        Ok(result)
    }

    /// Match statement lines to vouchers with the same amount. A line is only
    /// matched when one voucher clearly fits. The rest is returned.
    pub fn match_statement(
        &mut self,
        company: i64,
        ledger: i64,
        as_of: &str,
    ) -> Result<(usize, Vec<UnmatchedLine>)> {
        struct Open {
            posting: i64,
            number: String,
            date: chrono::NaiveDate,
            amount: i64,
            instrument: String,
            words: HashSet<String>,
        }
        let mut open: Vec<Open> = {
            let mut stmt = self.conn.prepare_cached(
                "SELECT p.id, v.reference, v.date, p.amount,
                        COALESCE((SELECT instrument_number FROM bank_instruments b
                                  WHERE b.voucher_id = v.id AND b.ledger_id = p.ledger_id AND b.instrument_number != '' LIMIT 1), ''),
                        COALESCE((SELECT GROUP_CONCAT(l.name, ' ') FROM postings o JOIN ledgers l ON l.id = o.ledger_id
                                  WHERE o.voucher_id = v.id AND o.ledger_id != p.ledger_id), '') || ' ' || v.narration
                 FROM postings p JOIN vouchers v ON v.id = p.voucher_id
                 WHERE v.company_id = ?1 AND p.ledger_id = ?2
                   AND NOT EXISTS(SELECT 1 FROM bank_clearances c WHERE c.posting_id = p.id)
                   AND NOT EXISTS(SELECT 1 FROM bank_matches m WHERE m.posting_id = p.id)
                   AND NOT EXISTS(SELECT 1 FROM voucher_reversals r WHERE r.original_voucher_id = v.id OR r.reversal_voucher_id = v.id)
                   AND NOT EXISTS(SELECT 1 FROM postings o JOIN company_controls k ON k.company_id = v.company_id AND k.opening_difference_ledger_id = o.ledger_id WHERE o.voucher_id = v.id)
                 ORDER BY v.date, v.id",
            )?;
            let mut rows = stmt.query(params![company, ledger])?;
            let mut open = Vec::new();
            while let Some(r) = rows.next()? {
                open.push(Open {
                    posting: r.get(0)?,
                    number: r.get(1)?,
                    date: parse_date(&r.get::<_, String>(2)?)?,
                    amount: r.get(3)?,
                    instrument: r.get::<_, String>(4)?.trim_start_matches('0').to_owned(),
                    words: words(&r.get::<_, String>(5)?),
                });
            }
            open
        };
        let lines: Vec<_> = self
            .bank_statement_entries(company, ledger, as_of)?
            .into_iter()
            .filter(|line| line.matched_posting.is_none())
            .collect();
        let mut matched = 0;
        let mut left = Vec::new();
        for line in lines {
            let day = parse_date(&line.date)?;
            let text = line.description.to_lowercase();
            let said = words(&line.description);
            let mut scored: Vec<(usize, i64, usize)> = open
                .iter()
                .enumerate()
                .filter(|(_, o)| o.amount == line.amount)
                .filter_map(|(index, o)| {
                    // A cheque can clear months later, but not before its date.
                    let late = (day - o.date).num_days();
                    (0..=180).contains(&late).then(|| {
                        let named = o.instrument.len() >= 4 && text.contains(&o.instrument);
                        let score =
                            usize::from(named) * 100 + o.words.intersection(&said).count() * 10;
                        (score, -late.abs(), index)
                    })
                })
                .collect();
            scored.sort_unstable_by(|a, b| b.cmp(a));
            let clear = match scored.as_slice() {
                [] => None,
                [(score, late, index)] => (*score > 0 || *late >= -31).then_some(*index),
                // The same amount twice: the text has to tell them apart.
                [first, second, ..] => (first.0 > second.0).then_some(first.2),
            };
            if let Some(index) = clear {
                let posting = open.remove(index).posting;
                self.match_bank_statement(
                    company,
                    ledger,
                    line.id,
                    posting,
                    "Matched automatically",
                )?;
                matched += 1;
            } else {
                left.push(UnmatchedLine {
                    statement: line.id,
                    date: line.date,
                    description: line.description,
                    amount: line.amount,
                    candidates: scored
                        .iter()
                        .map(|(_, _, index)| {
                            let o = &open[*index];
                            (o.posting, o.number.clone(), o.date.to_string())
                        })
                        .collect(),
                });
            }
        }
        Ok((matched, left))
    }

    /// Post the voucher a statement line is missing, such as bank charges or
    /// interest, and match the two.
    pub fn enter_statement_line(
        &mut self,
        company: i64,
        ledger: i64,
        statement: i64,
        other: i64,
        number: Option<&str>,
        narration: &str,
    ) -> Result<i64> {
        let (date, description, amount): (String, String, i64) = self
            .conn
            .read_row(
                "SELECT date, description, amount FROM bank_statement_entries s
                 WHERE id = ?1 AND company_id = ?2 AND ledger_id = ?3
                   AND NOT EXISTS(SELECT 1 FROM bank_matches m WHERE m.statement_id = s.id)",
                params![statement, company, ledger],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .map_err(|error| match error {
                rusqlite::Error::QueryReturnedNoRows => Error::Validation(
                    "This statement line does not exist or is already matched".into(),
                ),
                other => other.into(),
            })?;
        let kind = if amount > 0 {
            VoucherKind::Receipt
        } else {
            VoucherKind::Payment
        };
        let number = match number {
            Some(number) => number.to_owned(),
            None => self.next_voucher_number(company, kind, &date)?,
        };
        let voucher = self.post_voucher_draft(
            company,
            VoucherDraft {
                party_lines: &[],
                kind,
                reference: &number,
                date: &date,
                narration: if narration.is_empty() {
                    &description
                } else {
                    narration
                },
                postings: &[
                    Posting {
                        ledger_id: ledger,
                        amount,
                    },
                    Posting {
                        ledger_id: other,
                        amount: -amount,
                    },
                ],
            },
        )?;
        let posting: i64 = self.conn.read_row(
            "SELECT id FROM postings WHERE voucher_id = ?1 AND ledger_id = ?2",
            params![voucher, ledger],
            |r| r.get(0),
        )?;
        self.match_bank_statement(
            company,
            ledger,
            statement,
            posting,
            "Entered from the statement",
        )?;
        Ok(voucher)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statements_of_different_banks_are_read() {
        let hdfc = "HDFC BANK Ltd.\nStatement of account\n\nDate,Narration,Chq./Ref.No.,Value Dt,Withdrawal Amt.,Deposit Amt.,Closing Balance\n01/04/26,UPI-ASHA STORES,0000412345,01/04/26,,\"1,250.00\",\"11,250.00\"\n02/04/26,CHARGES,,02/04/26,17.70,,\"11,232.30\"\n\nSTATEMENT SUMMARY,,,,,,\n";
        let rows = read_statement(hdfc.as_bytes()).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(
            (rows[0].date.as_str(), rows[0].amount),
            ("2026-04-01", 125_000)
        );
        assert_eq!(rows[0].description, "UPI-ASHA STORES (0000412345)");
        assert_eq!(rows[1].amount, -1_770);
        let sbi = "Txn Date\tValue Date\tDescription\tRef No./Cheque No.\tDebit\tCredit\tBalance\n5 Apr 2026\t5 Apr 2026\tTO TRANSFER\t\t500.00\t \t100.00\n";
        let rows = read_statement(sbi.as_bytes()).unwrap();
        assert_eq!(
            (rows[0].date.as_str(), rows[0].amount),
            ("2026-04-05", -50_000)
        );
        let signed = "Transaction Date,Remarks,Amount,CR/DR\n03-Apr-2026,Rent,\"5,000.00\",DR\n04-Apr-2026,Refund,20,CR\n";
        let rows = read_statement(signed.as_bytes()).unwrap();
        assert_eq!([rows[0].amount, rows[1].amount], [-500_000, 2_000]);
        // The same two lines get different ids, and the same ids every time.
        let twice = "Date,Description,Amount\n2026-04-01,Tea,-10\n2026-04-01,Tea,-10\n";
        let rows = read_statement(twice.as_bytes()).unwrap();
        assert_ne!(rows[0].external_id, rows[1].external_id);
        assert_eq!(
            rows[1].external_id,
            read_statement(twice.as_bytes()).unwrap()[1].external_id
        );
        assert!(read_statement(b"a,b\n1,2\n").is_err());
        assert!(read_statement(b"Date,Description,Amount\n2026-04-01,Tea,ten\n").is_err());
    }
}
