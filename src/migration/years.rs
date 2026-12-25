//! Invoice numbers and bill names that a party uses again in a later year.
//!
//! The importer finds bills by name, so while a migration runs a repeated name
//! carries its year. The marks are taken off again at the end, which leaves
//! every invoice with the number it has in Tally.
use super::{financial_year, key, source::VoucherRecord, Base, Run};
use crate::sharing::Cached as _;
use crate::Result;
use std::collections::{BTreeSet, HashMap, HashSet};

type Name = (bool, String, String);

struct Bill {
    year: String,
    name: String,
    left: i128,
}

fn marked(name: &str, year: &str) -> String {
    format!("{}{}", name.trim(), mark(year))
}

fn mark(year: &str) -> String {
    format!("\u{27e6}{year}\u{27e7}")
}

impl Run<'_, '_> {
    /// Copies of the vouchers that need marks, by their position in Tally's
    /// export, and the years used.
    pub(super) fn mark_years(
        &self,
        order: &[usize],
        known: &HashMap<String, String>,
    ) -> Result<(HashMap<usize, VoucherRecord>, BTreeSet<String>)> {
        // Every name with the years it was used in and what it is called now.
        let mut numbers: HashMap<Name, Vec<(String, String)>> = HashMap::new();
        let mut bills: HashMap<Name, Vec<Bill>> = HashMap::new();
        for invoice in self.store.invoices(self.books.company)? {
            let sale = invoice.kind == crate::inventory::InvoiceKind::Sale;
            let date = invoice
                .opening_bill
                .as_ref()
                .map_or(&invoice.date, |bill| &bill.original_date);
            let year = financial_year(date);
            let party = key(&invoice.party);
            numbers
                .entry((sale, party.clone(), key(&invoice.reference)))
                .or_default()
                .push((year.clone(), invoice.reference.clone()));
            let mut open = |name: &str, left: i128| {
                bills
                    .entry((sale, party.clone(), key(name)))
                    .or_default()
                    .push(Bill {
                        year: year.clone(),
                        name: name.to_owned(),
                        left,
                    });
            };
            if invoice.bill_splits.is_empty() {
                open(&invoice.bill_reference, invoice.outstanding);
            }
            for split in &invoice.bill_splits {
                open(&split.reference, split.outstanding());
            }
        }
        let mut copies = HashMap::new();
        let mut years = BTreeSet::new();
        for &index in order {
            let v = &self.data.vouchers[index];
            if v.cancelled || v.optional || known.contains_key(&v.guid.to_lowercase()) {
                continue;
            }
            let base = self
                .books
                .types
                .get(&key(&v.voucher_type))
                .map_or(Base::Other, |(base, _)| *base);
            let year = financial_year(&v.date);
            let mut copy = None;
            if matches!(base, Base::Sales | Base::Purchase) && !v.number.is_empty() {
                let party = self
                    .books
                    .party_entry(v)
                    .map_or(&v.party, |entry| &v.entries[entry].ledger);
                let used = numbers
                    .entry((base == Base::Sales, key(party), key(&v.number)))
                    .or_default();
                if !used.is_empty() && !used.iter().any(|(other, _)| *other == year) {
                    let copy = copy.get_or_insert_with(|| v.clone());
                    copy.number = marked(&v.number, &year);
                    used.push((year.clone(), copy.number.clone()));
                    years.insert(year.clone());
                } else {
                    used.push((year.clone(), v.number.clone()));
                }
            }
            if matches!(base, Base::CreditNote | Base::DebitNote) && !v.original_number.is_empty() {
                let of = financial_year(&v.original_date);
                let name = (
                    base == Base::CreditNote,
                    key(&v.party),
                    key(&v.original_number),
                );
                let original = numbers
                    .get(&name)
                    .and_then(|used| used.iter().find(|(year, _)| *year == of));
                if let Some((_, original)) = original {
                    if key(original) != key(&v.original_number) {
                        copy.get_or_insert_with(|| v.clone())
                            .original_number
                            .clone_from(original);
                    }
                }
            }
            for (at, entry) in v.entries.iter().enumerate() {
                for (part, bill) in entry.bills.iter().enumerate() {
                    let new = bill.kind.eq_ignore_ascii_case("New Ref");
                    let against = bill.kind.eq_ignore_ascii_case("Agst Ref");
                    let sale = (bill.amount > 0) == new;
                    let name = (sale, key(&entry.ledger), key(&bill.name));
                    let amount = i128::from(bill.amount.unsigned_abs());
                    let called = if new && matches!(base, Base::Sales | Base::Purchase) {
                        let used = bills.entry(name).or_default();
                        let repeated = !used.is_empty() && used.iter().all(|b| b.year != year);
                        let called = if repeated {
                            years.insert(year.clone());
                            marked(&bill.name, &year)
                        } else {
                            bill.name.clone()
                        };
                        used.push(Bill {
                            year: year.clone(),
                            name: called.clone(),
                            left: amount,
                        });
                        called
                    } else if let Some(used) = bills.get_mut(&name).filter(|_| against) {
                        let at = used
                            .iter()
                            .position(|b| b.left >= amount)
                            .or_else(|| used.iter().position(|b| b.left > 0))
                            .unwrap_or(used.len() - 1);
                        used[at].left -= amount;
                        used[at].name.clone()
                    } else {
                        continue;
                    };
                    if key(&called) != key(&bill.name) {
                        copy.get_or_insert_with(|| v.clone()).entries[at].bills[part].name = called;
                    }
                }
            }
            if let Some(copy) = copy {
                copies.insert(index, copy);
            }
        }
        Ok((copies, years))
    }

    /// Take the marks off everything the migration wrote.
    pub(super) fn unmark_years(&self, years: &BTreeSet<String>) -> Result<()> {
        if years.is_empty() {
            return Ok(());
        }
        let columns: HashSet<(String, String)> = self
            .conn()
            .prepare(
                "SELECT m.name, c.name FROM main.sqlite_schema m JOIN pragma_table_info(m.name) c
                 WHERE m.type = 'table' AND m.sql NOT LIKE 'CREATE VIRTUAL%' AND m.name != 'audit_log'
                   AND m.name NOT LIKE 'sqlite_%' AND upper(c.type) = 'TEXT'",
            )?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        for (table, column) in &columns {
            for year in years {
                // Where the plain name is taken, the year stays in a readable form.
                for (words, plain) in [("OR IGNORE", String::new()), ("", format!(" ({year})"))] {
                    self.conn().change(
                        &format!(
                            "UPDATE {words} \"{table}\" SET \"{column}\" = replace(\"{column}\", ?1, ?2) WHERE instr(\"{column}\", ?1) > 0"
                        ),
                        [&mark(year), &plain],
                    )?;
                }
            }
        }
        Ok(())
    }
}
