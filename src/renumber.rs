//! Numbering the vouchers of a type again, in the order of their dates.
use crate::{
    parse_date,
    sharing::Cached as _,
    voucher_types::{base_name, fill, VoucherType},
    Error, Result, Store, VoucherKind,
};
use chrono::NaiveDate;
use rusqlite::{params, OptionalExtension};
use std::collections::{HashMap, HashSet};

/// A voucher whose number changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Renumbered {
    pub voucher: i64,
    pub date: String,
    pub old: String,
    pub new: String,
}

struct Entry {
    id: i64,
    date: String,
    number: String,
    own: bool,
    /// The type, or the series of the GSTIN it was made for.
    series: VoucherType,
}

/// Where one run of numbers has got to.
struct Run {
    next: u64,
    taken: HashSet<String>,
}

impl Store {
    /// Number the vouchers of a type again by date, from a day to the end of
    /// its financial year. Numbers before that day stay and are followed on.
    pub fn renumber_vouchers(
        &mut self,
        company: i64,
        voucher_type: &VoucherType,
        from: &str,
    ) -> Result<Vec<Renumbered>> {
        let kind = voucher_type.kind().ok_or_else(|| {
            Error::Validation(format!(
                "{} vouchers do not post to the ledgers",
                voucher_type.name
            ))
        })?;
        if voucher_type.numbering != "Automatic" {
            return Err(Error::Validation(format!(
                "{} vouchers are not numbered automatically",
                voucher_type.name
            )));
        }
        let from = parse_date(from)?.to_string();
        let first = self.numbering_period(company, voucher_type, &from)?;
        let year = self.financial_year(company, &from)?;
        let begin = first.from.min(year.from);
        let end = if voucher_type.restart == "Never" {
            first.to
        } else {
            year.to
        };
        let standard = base_name(kind).eq_ignore_ascii_case(&voucher_type.name);
        let mut branches = HashMap::new();
        if standard && kind == VoucherKind::Sales {
            for r in self.gst_registrations(company)? {
                if !r.invoice_prefix.is_empty() {
                    let mut series = VoucherType::new("Sales", kind);
                    series.prefix = r.invoice_prefix;
                    branches.insert(r.id, series);
                }
            }
        }
        let entries = self
            .conn
            .prepare(
                "SELECT v.id, v.date, v.reference, t.name,
                        COALESCE((SELECT g.registration_id FROM voucher_registrations g WHERE g.voucher_id = v.id), 0),
                        EXISTS(SELECT 1 FROM opening_bills o JOIN invoices i ON i.id = o.invoice_id WHERE i.voucher_id = v.id)
                 FROM vouchers v
                 LEFT JOIN voucher_details d ON d.voucher_id = v.id
                 LEFT JOIN voucher_types t ON t.id = d.voucher_type_id
                 WHERE v.company_id = ?1 AND v.kind = ?2 AND v.date BETWEEN ?3 AND ?4
                   AND NOT EXISTS(SELECT 1 FROM opening_balances o WHERE o.voucher_id = v.id)
                   AND NOT EXISTS(SELECT 1 FROM opening_balance_clears o WHERE v.id IN (o.original_voucher_id, o.clearing_voucher_id))
                 ORDER BY v.date, v.id",
            )?
            .query_map(params![company, kind.as_str(), begin, end], |r| {
                let name: Option<String> = r.get(3)?;
                Ok(Entry {
                    id: r.get(0)?,
                    date: r.get(1)?,
                    number: r.get(2)?,
                    // Bills from before the books keep the number they had.
                    own: !r.get::<_, bool>(5)?
                        && name.map_or(standard, |name| name.eq_ignore_ascii_case(&voucher_type.name)),
                    series: branches.get(&r.get::<_, i64>(4)?).unwrap_or(voucher_type).clone(),
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut runs: HashMap<(String, String), Run> = HashMap::new();
        let mut changes = Vec::new();
        for entry in entries.iter().filter(|e| e.own && e.date >= from) {
            let series = &entry.series;
            let period = self.numbering_period(company, series, &entry.date)?;
            let key = (period.from.clone(), series.prefix.clone());
            if !runs.contains_key(&key) {
                let mut run = Run {
                    next: series.start,
                    taken: self
                        .cancelled_numbers(company, &voucher_type.name, &period.from, &period.to)?
                        .iter()
                        .map(|number| number.to_lowercase())
                        .collect(),
                };
                for other in entries.iter().filter(|e| {
                    (!e.own || e.date < from) && e.date >= period.from && e.date <= period.to
                }) {
                    run.taken.insert(other.number.to_lowercase());
                    if other.own && other.series == *series {
                        let (prefix, suffix) = self.around(company, series, &other.date)?;
                        let number = other
                            .number
                            .to_lowercase()
                            .strip_prefix(&prefix.to_lowercase())
                            .and_then(|rest| rest.strip_suffix(&suffix.to_lowercase()))
                            .and_then(|digits| digits.parse::<u64>().ok());
                        run.next = run.next.max(number.map_or(0, |n| n.saturating_add(1)));
                    }
                }
                runs.insert(key.clone(), run);
            }
            let Some(run) = runs.get_mut(&key) else {
                continue;
            };
            let (prefix, suffix) = self.around(company, series, &entry.date)?;
            let width = series.width;
            let new = loop {
                let number = format!("{prefix}{:0width$}{suffix}", run.next);
                run.next = run.next.saturating_add(1);
                if !run.taken.contains(&number.to_lowercase()) {
                    break number;
                }
            };
            if new != entry.number {
                changes.push(Renumbered {
                    voucher: entry.id,
                    date: entry.date.clone(),
                    old: entry.number.clone(),
                    new,
                });
            }
        }
        for change in &changes {
            self.may_renumber(company, kind, change)?;
        }
        let tx = self.conn.transaction()?;
        for change in &changes {
            tx.change(
                "UPDATE vouchers SET reference = ?1 WHERE id = ?2 AND company_id = ?3",
                params![change.new, change.voucher, company],
            )?;
        }
        tx.commit()?;
        Ok(changes)
    }

    /// The text before and after a number on a date.
    fn around(&self, company: i64, t: &VoucherType, date: &str) -> Result<(String, String)> {
        let day: NaiveDate = parse_date(date)?;
        let year = self.financial_year(company, date)?;
        Ok((fill(&t.prefix, day, &year), fill(&t.suffix, day, &year)))
    }

    /// Refuse a change that others already rely on.
    fn may_renumber(&self, company: i64, kind: VoucherKind, change: &Renumbered) -> Result<()> {
        let Renumbered {
            voucher,
            date,
            old,
            new,
        } = change;
        let stop = |why: String| {
            Err(Error::Validation(format!(
                "{} {old} of {date} would become {new}, but {why}. No number was changed",
                base_name(kind)
            )))
        };
        if let Some(cutoff) = self.period_lock(company)? {
            if parse_date(date)? <= cutoff {
                return stop(format!(
                    "the books are locked up to {cutoff}. Start after that with --from"
                ));
            }
        }
        let filed: Option<String> = self
            .conn
            .read_row(
                "SELECT MAX(to_date) FROM gst_filings WHERE company_id = ?1 AND ?2 BETWEEN from_date AND to_date",
                params![company, date],
                |r| r.get(0),
            )?;
        if let Some(to) = filed {
            return stop(format!(
                "a GST return up to {to} is filed. Start after that with --from"
            ));
        }
        let on_portal: bool = self
            .conn
            .read_row(
                "SELECT irn <> '' OR eway_bill_number <> '' FROM voucher_details WHERE voucher_id = ?1",
                [voucher],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(false);
        if on_portal {
            return stop("it has an IRN or an e-way bill with this number".into());
        }
        if kind == VoucherKind::Purchase {
            let unnamed: bool = self.conn.read_row(
                "SELECT EXISTS(SELECT 1 FROM invoices WHERE voucher_id = ?1 AND COALESCE(external_reference, '') = '')",
                [voucher],
                |r| r.get(0),
            )?;
            if unnamed {
                return stop(
                    "the supplier's own number is not entered, so this may be it. Enter it with invoice update --supplier-number"
                        .into(),
                );
            }
        }
        let used: bool = self.conn.read_row(
            "SELECT EXISTS(SELECT 1 FROM bill_references b JOIN postings p ON p.ledger_id = b.ledger_id
                WHERE p.voucher_id = ?2 AND b.company_id = ?1 AND lower(trim(b.name)) IN (lower(?3), lower(?4)))
             OR EXISTS(SELECT 1 FROM voucher_details d WHERE d.company_id = ?1 AND ?3 <> '' AND lower(d.original_number) = lower(?3))
             OR EXISTS(SELECT 1 FROM invoices i LEFT JOIN invoice_bill_splits s ON s.invoice_id = i.id
                WHERE i.company_id = ?1 AND i.voucher_id <> ?2 AND lower(COALESCE(s.reference, i.bill_reference)) = lower(?4))",
            params![company, voucher, old, new],
            |r| r.get(0),
        )?;
        if used {
            return stop("another entry names a bill by one of these numbers".into());
        }
        Ok(())
    }
}
