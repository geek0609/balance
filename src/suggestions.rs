//! Which ledger a line of a bank statement belongs to, learned from the lines
//! matched before.
use crate::sharing::Cached as _;
use crate::{format_amount, parse_date, Result, Store};
use rusqlite::params;
use std::collections::{BTreeMap, HashSet};

#[derive(Debug, Clone)]
pub struct Suggestion {
    pub statement: i64,
    pub date: String,
    pub description: String,
    pub amount: i64,
    pub ledger: Option<(i64, String)>,
    /// Bills the money settles, with how much.
    pub bills: Vec<(String, i64)>,
    pub why: String,
    /// Good enough to enter without asking.
    pub sure: bool,
}

/// Words every other line has say nothing about who was paid.
const COMMON: &[&str] = &[
    "upi",
    "neft",
    "imps",
    "rtgs",
    "ach",
    "nach",
    "ecs",
    "transfer",
    "trf",
    "tfr",
    "payment",
    "paid",
    "from",
    "the",
    "ref",
    "bank",
    "ltd",
    "limited",
    "pvt",
    "private",
    "india",
    "to",
    "by",
    "for",
    "and",
    "cr",
    "dr",
    "txn",
    "inb",
    "mob",
    "net",
    "banking",
    "online",
    "pos",
    "bil",
    "cheque",
    "chq",
    "deposit",
    "withdrawal",
    "a/c",
    "ac",
];

fn words(text: &str) -> HashSet<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| word.chars().count() > 2 && !COMMON.contains(word))
        // Reference numbers differ every time.
        .filter(|word| word.chars().filter(char::is_ascii_digit).count() * 2 < word.len())
        .map(str::to_owned)
        .collect()
}

/// From 0 to 100.
fn likeness(a: &HashSet<String>, b: &HashSet<String>) -> usize {
    let both = a.intersection(b).count();
    if both == 0 {
        return 0;
    }
    let all = a.union(b).count();
    let small = a.len().min(b.len());
    let part = if both >= 2 { 90 * both / small } else { 0 };
    (100 * both / all).max(part)
}

impl Store {
    /// The likely ledger of every statement line without a voucher.
    pub fn suggest_ledgers(&self, company: i64, bank: i64, as_of: &str) -> Result<Vec<Suggestion>> {
        let lines: Vec<_> = self
            .bank_statement_entries(company, bank, as_of)?
            .into_iter()
            .filter(|line| line.matched_posting.is_none())
            .collect();
        if lines.is_empty() {
            return Ok(Vec::new());
        }
        let mut statement = self.conn.prepare_cached(
            "SELECT s.description, s.amount > 0, (SELECT o.ledger_id FROM postings o WHERE o.voucher_id = p.voucher_id
                 AND o.ledger_id != p.ledger_id ORDER BY ABS(o.amount) DESC, o.id LIMIT 1), s.date
             FROM bank_matches m JOIN bank_statement_entries s ON s.id = m.statement_id JOIN postings p ON p.id = m.posting_id
             WHERE m.company_id = ?1 ORDER BY s.date DESC, s.id DESC LIMIT 5000",
        )?;
        let history: Vec<(HashSet<String>, bool, i64, String)> = statement
            .query_map([company], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, bool>(1)?,
                    r.get::<_, Option<i64>>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .filter_map(|(text, money_in, ledger, date)| {
                Some((words(&text), money_in, ledger?, date))
            })
            .collect();
        let ledgers = self.ledgers(company)?;
        // Money that comes in is no expense, and money that goes out no income.
        let of = |category| -> HashSet<i64> {
            ledgers
                .iter()
                .filter(|ledger| ledger.category == category)
                .map(|ledger| ledger.id)
                .collect()
        };
        let (incomes, expenses) = (of(crate::Category::Income), of(crate::Category::Expense));
        let names: BTreeMap<i64, String> = ledgers
            .into_iter()
            .filter(|ledger| ledger.id != bank)
            .map(|ledger| (ledger.id, ledger.name))
            .collect();
        let named: Vec<(i64, HashSet<String>)> = names
            .iter()
            .map(|(id, name)| (*id, words(name)))
            .filter(|(_, words)| words.iter().any(|word| word.len() > 3))
            .collect();
        let debtors = self.ledgers_under(company, &["Sundry Debtors"])?;
        let creditors = self.ledgers_under(company, &["Sundry Creditors"])?;
        let cash = self.ledgers_under(company, &["Cash-in-Hand"])?;
        let mut open: Vec<_> = self
            .open_bills(company, as_of)?
            .into_iter()
            .filter(|bill| !bill.on_account)
            .collect();
        let mut found = Vec::new();
        for line in lines {
            let said = words(&line.description);
            let low = line.description.to_lowercase();
            let money_in = line.amount > 0;
            let mut fits: BTreeMap<i64, (usize, String)> = BTreeMap::new();
            let wrong_way = if money_in { &expenses } else { &incomes };
            let mut fit = |ledger: i64, score: usize, why: String| {
                // Unless an earlier line went there too.
                if wrong_way.contains(&ledger) && !why.starts_with("Like") {
                    return;
                }
                if score > fits.get(&ledger).map_or(0, |(best, _)| *best) {
                    fits.insert(ledger, (score, why));
                }
            };
            for (then, then_in, ledger, date) in &history {
                let score = likeness(&said, then);
                if *then_in == money_in && score >= 50 {
                    fit(*ledger, score, format!("Like the line of {date}"));
                }
            }
            for (ledger, name) in &named {
                if name.is_subset(&said) {
                    fit(*ledger, 85 + name.len().min(5), "The line names it".into());
                }
            }
            let mut usual =
                |telling: &[&str], needs: &[&str], ids: Option<&HashSet<i64>>, why: &str| {
                    let spoken = low
                        .split(|c: char| !c.is_alphanumeric())
                        .any(|word| telling.contains(&word));
                    let mut fitting = names.iter().filter(|(id, name)| {
                        let name = name.to_lowercase();
                        !wrong_way.contains(id)
                            && ids.is_none_or(|ids| ids.contains(id))
                            && needs.iter().all(|need| name.contains(need))
                    });
                    if let (true, Some((id, _)), None) = (spoken, fitting.next(), fitting.next()) {
                        fit(*id, 80, why.into());
                    }
                };
            if !money_in {
                usual(
                    &["charges", "chrg", "chrgs", "chg", "chgs", "fee", "fees"],
                    &["bank", "charge"],
                    None,
                    "Bank charges",
                );
            }
            usual(&["interest", "int"], &["interest"], None, "Interest");
            usual(&["atm", "cash", "csh"], &[], Some(&cash), "Cash");
            // A bill of just this amount.
            let exact: Vec<usize> = (0..open.len())
                .filter(|at| open[*at].amount == i128::from(line.amount))
                .filter(|at| {
                    let day = open[*at].date.as_deref();
                    day.is_none_or(|day| day <= line.date.as_str())
                })
                .collect();
            for at in &exact {
                let (party, reference) = (open[*at].party_id, open[*at].reference.clone());
                let known = fits.get(&party).map(|(score, why)| (*score, why.clone()));
                let (score, why) = match known {
                    Some((score, why)) => (
                        score + 15,
                        format!("{why}, and bill {reference} is for this amount"),
                    ),
                    None if exact.len() == 1 => {
                        (65, format!("Only bill {reference} is for this amount"))
                    }
                    None => continue,
                };
                fits.insert(party, (score, why));
            }
            let mut order: Vec<(usize, i64, String)> = fits
                .into_iter()
                .map(|(ledger, (score, why))| (score, ledger, why))
                .collect();
            order.sort_by_key(|(score, ledger, _)| (std::cmp::Reverse(*score), *ledger));
            let second = order.get(1).map_or(0, |(score, ..)| *score);
            let mut suggestion = Suggestion {
                statement: line.id,
                date: line.date.clone(),
                description: line.description,
                amount: line.amount,
                ledger: None,
                bills: Vec::new(),
                why: String::new(),
                sure: false,
            };
            if let Some((score, ledger, why)) = order.into_iter().next() {
                suggestion.sure = score >= 80 && score >= second + 10;
                suggestion.why = why;
                suggestion.ledger = names.get(&ledger).map(|name| (ledger, name.clone()));
                let party = if money_in { &debtors } else { &creditors };
                if party.contains(&ledger) {
                    // The bill of this amount, or the oldest ones first. What
                    // one line settles is gone for the next.
                    let mut left = i128::from(line.amount);
                    let mut mine: Vec<usize> = (0..open.len())
                        .filter(|at| open[*at].party_id == ledger)
                        .filter(|at| {
                            let day = open[*at].date.as_deref();
                            day.is_none_or(|day| day <= line.date.as_str())
                        })
                        .collect();
                    mine.sort_by_key(|at| (open[*at].amount != left, open[*at].date.clone()));
                    for at in mine {
                        let part = if money_in {
                            open[at].amount.min(left)
                        } else {
                            open[at].amount.max(left)
                        };
                        if left == 0 || part.signum() != left.signum() {
                            continue;
                        }
                        left -= part;
                        open[at].amount -= part;
                        suggestion.bills.push((
                            open[at].reference.clone(),
                            i64::try_from(part.abs()).unwrap_or(i64::MAX),
                        ));
                    }
                    open.retain(|bill| bill.amount != 0);
                }
            }
            found.push(suggestion);
        }
        parse_date(as_of)?;
        Ok(found)
    }

    /// The voucher's posting on a bank ledger, matched with a statement line.
    pub fn match_voucher(
        &mut self,
        company: i64,
        bank: i64,
        line: i64,
        voucher: i64,
    ) -> Result<()> {
        let posting: i64 = self.conn.read_row(
            "SELECT id FROM postings WHERE voucher_id = ?1 AND ledger_id = ?2",
            params![voucher, bank],
            |r| r.get(0),
        )?;
        self.match_bank_statement(company, bank, line, posting, "Entered from the statement")
    }
}

impl Suggestion {
    pub fn settles(&self) -> String {
        self.bills
            .iter()
            .map(|(number, amount)| format!("{number}={}", format_amount(*amount)))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_are_alike_by_their_names() {
        let line = |text: &str| {
            likeness(
                &words("UPI-SHREE CATERERS-shree@okicici-4123"),
                &words(text),
            )
        };
        assert_eq!(line("UPI-SHREE CATERERS-shree@okicici-9977"), 100);
        assert!(line("NEFT SHREE CATERERS") >= 80);
        assert!(line("UPI-SHREE TRAVELS-ram@okaxis") < 50);
        assert_eq!(line("UPI-ASHA STORES"), 0);
    }
}
