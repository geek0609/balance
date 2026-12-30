//! Entries typed the way they are said, such as "paid 5000 rent from HDFC
//! yesterday". The words only choose an ordinary command and its options, so
//! everything else works as if that had been used.
use super::{arg, play_all, Command, Context, Kind::*, Output};
use crate::{format_amount, masters::Master, parse_date, Error, InvoiceKind, Result};
use chrono::{Datelike, Days, Months, NaiveDate, Weekday};
use serde_json::{json, Map, Value};
use std::{collections::HashSet, ops::Range};

pub(super) const COMMANDS: &[Command] = &[Command {
    name: "enter",
    about: "Make an entry from a sentence, such as: paid 5000 rent from HDFC yesterday. Or received 12000 from Asha in HDFC for bill S1. Or sold 5 Bolt at 20 to Asha",
    writes: true,
    args: &[
        arg("text", Text, "The entry in words, or several, each in quotes").must().many().bare(),
        arg("show", Flag, "Only show what would be entered"),
    ],
    run: enter,
}];

fn enter(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    let given: Vec<String> = c
        .list("text")
        .iter()
        .map(|value| value.as_str().unwrap_or_default().trim().to_owned())
        .filter(|text| !text.is_empty())
        .collect();
    let lines = if given.iter().all(|text| text.contains(' ')) {
        given
    } else {
        vec![given.join(" ")]
    };
    let mut results = Vec::new();
    let many = lines.len() > 1;
    for line in &lines {
        // One after the other, as an entry may settle what the last one left.
        let (command, args) = understand(c, company, line).map_err(|error| match many {
            true => Error::Validation(format!("\"{line}\": {error}")),
            false => error,
        })?;
        let mut answer = json!({ "text": line, "command": command, "args": args });
        if !c.flag("show") {
            let entry = json!({ "command": command, "args": args });
            let made = play_all(c, &[entry])
                .map_err(|error| {
                    Error::Validation(error.to_string().trim_start_matches("Entry 1: ").to_owned())
                })?
                .into_iter()
                .next()
                .unwrap_or_default();
            if let (Some(answer), Value::Object(made)) = (answer.as_object_mut(), made) {
                answer.extend(made);
            }
        }
        answer["understood"] = json!(in_words(command, &args));
        results.push(answer);
    }
    let message = |answer: &Value| {
        let said = answer["message"].as_str().map(|text| format!("{text}. "));
        format!(
            "{}{}",
            said.unwrap_or_default(),
            answer["understood"].as_str().unwrap_or_default()
        )
    };
    if results.len() == 1 {
        let mut answer = results.remove(0);
        answer["message"] = json!(message(&answer));
        return Ok(Output::Value(answer));
    }
    let said: Vec<String> = results.iter().map(message).collect();
    Ok(Output::Value(
        json!({ "message": said.join("\n"), "entries": results }),
    ))
}

/// The chosen command and options as a sentence to check.
fn in_words(command: &str, args: &Map<String, Value>) -> String {
    let text = |name: &str| args.get(name).and_then(Value::as_str).unwrap_or_default();
    let list = |name: &str| -> String {
        let values = args.get(name).and_then(Value::as_array);
        let values = values.into_iter().flatten().filter_map(Value::as_str);
        values
            .map(|value| match command {
                "invoice create" => value.replace("; qty=", " × ").replace("; rate=", " at "),
                _ => value.replace('=', " "),
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut said = match command {
        "party pay" | "party receive" => {
            let (verb, way, account) = if command == "party pay" {
                ("Pay", "to", "from")
            } else {
                ("Receive", "from", "into")
            };
            let bills = if args.contains_key("bill") {
                format!("against {}", list("bill"))
            } else if args.contains_key("oldest") {
                "against the oldest bills".into()
            } else {
                "on account".into()
            };
            format!(
                "{verb} {} {way} {} {account} {}, {bills}",
                text("amount"),
                text("party"),
                text("bank")
            )
        }
        "invoice create" => format!(
            "{} {}: {}",
            if text("kind") == "sale" {
                "Sale to"
            } else {
                "Purchase from"
            },
            text("party"),
            list("line")
        ),
        _ => {
            let kind = text("type");
            let first = kind.get(..1).unwrap_or_default().to_uppercase();
            format!(
                "{first}{}: debit {}, credit {}",
                kind.get(1..).unwrap_or_default(),
                list("debit"),
                list("credit")
            )
        }
    };
    let date = if text("date").is_empty() {
        "today"
    } else {
        text("date")
    };
    said += &format!(", {}{date}", if date == "today" { "" } else { "on " });
    if !text("cheque").is_empty() {
        said += &format!(", cheque {}", text("cheque"));
    }
    if !text("credit-days").is_empty() {
        said += &format!(", {} days credit", text("credit-days"));
    }
    if !text("narration").is_empty() {
        said += &format!(", \"{}\"", text("narration"));
    }
    said
}

/// Whether the text is meant as an entry and not as the name of a report.
pub fn is_entry(text: &str) -> bool {
    let words = Words::new(text);
    words.low.first().is_some_and(|word| verb(word).is_some())
        && words.low.iter().any(|word| digits(word))
}

#[derive(Clone, Copy, PartialEq)]
enum Verb {
    Pay,
    Receive,
    Deposit,
    Withdraw,
    Move,
    Sell,
    Buy,
    Journal,
}

fn verb(word: &str) -> Option<Verb> {
    Some(match word {
        "paid" | "pay" | "payment" | "spent" | "spend" | "gave" => Verb::Pay,
        "received" | "receive" | "receipt" | "recd" | "got" | "collected" => Verb::Receive,
        "deposited" | "deposit" => Verb::Deposit,
        "withdrew" | "withdraw" | "withdrawn" => Verb::Withdraw,
        "transferred" | "transfer" | "moved" | "contra" => Verb::Move,
        "sold" | "sell" | "sale" => Verb::Sell,
        "bought" | "buy" | "purchased" | "purchase" => Verb::Buy,
        "debit" | "dr" | "debited" | "journal" => Verb::Journal,
        _ => return None,
    })
}

const FILLERS: &[&str] = &[
    "a", "an", "the", "to", "from", "by", "via", "through", "in", "into", "on", "at", "of", "for",
    "towards", "against", "agst", "with", "and", "&", "as", "rs", "rs.", "inr", "using", "dated",
    "cheque", "chq", "neft", "rtgs", "imps", "upi", "bill", "bills", "invoice", "being", "worth",
    "last", "account", "a/c", "ac",
];

fn problem<T>(text: impl Into<String>) -> Result<T> {
    Err(Error::Validation(text.into()))
}

struct Words {
    all: Vec<String>,
    low: Vec<String>,
    used: Vec<bool>,
}

impl Words {
    fn new(text: &str) -> Self {
        let all: Vec<String> = text
            .replace(['₹', '"'], " ")
            .replace(", ", " , ")
            .replace('@', " @ ")
            .split_whitespace()
            .map(|word| match word {
                "," => ",".to_owned(),
                _ => word.trim_end_matches([',', ';', '.']).to_owned(),
            })
            .filter(|word| !word.is_empty())
            .collect();
        Self {
            low: all.iter().map(|word| word.to_lowercase()).collect(),
            used: vec![false; all.len()],
            all,
        }
    }
    fn take(&mut self, range: Range<usize>) {
        for at in range {
            self.used[at] = true;
        }
    }
    fn free(&self, at: usize) -> Option<&str> {
        (at < self.low.len() && !self.used[at]).then(|| self.low[at].as_str())
    }
    fn before(&self, at: usize) -> &str {
        at.checked_sub(1).map_or("", |at| self.low[at].as_str())
    }
}

fn digits(word: &str) -> bool {
    word.chars().any(|c| c.is_ascii_digit())
}

/// "5000", "5,000.50", "5k", "2.5l" or "1.2cr" in hundredths, with the next
/// word when it says how large the unit is.
fn money(words: &Words, at: usize) -> Option<(i64, usize)> {
    let word = words.free(at)?;
    let word = word.trim_start_matches("rs.").trim_start_matches("rs");
    let word = word.trim_end_matches("/-").replace(',', "");
    let end = word
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(word.len());
    let (number, unit) = word.split_at(end);
    if !digits(number) {
        return None;
    }
    let size = |unit: &str| {
        Some(match unit {
            "k" | "thousand" => 1_000,
            "l" | "lac" | "lakh" | "lakhs" | "lacs" => 100_000,
            "cr" | "crore" | "crores" => 10_000_000,
            _ => return None,
        })
    };
    let (times, count) = match unit {
        "" => match words.free(at + 1).and_then(size) {
            Some(times) => (times, 2),
            None => (1, 1),
        },
        unit => (size(unit)?, 1),
    };
    let (whole, part) = number.split_once('.').unwrap_or((number, ""));
    let scale = 10_i64.checked_pow(u32::try_from(part.len()).ok()?)?;
    let number: i64 = format!("{whole}{part}").parse().ok()?;
    let value = i128::from(number) * i128::from(times) * 100;
    if value % i128::from(scale) != 0 {
        return None;
    }
    let value = i64::try_from(value / i128::from(scale)).ok()?;
    (value > 0).then_some((value, count))
}

const MONTHS: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];

fn month(word: &str) -> Option<u32> {
    let at = MONTHS.iter().position(|name| word.starts_with(name))?;
    let full = [
        "january",
        "february",
        "march",
        "april",
        "may",
        "june",
        "july",
        "august",
        "september",
        "october",
        "november",
        "december",
    ];
    (word.len() == 3 || word == "sept" || full[at] == word).then_some(at as u32 + 1)
}

/// The day the words from here on name, and how many words that takes. A day
/// without a year is the last one there was.
fn day(words: &Words, at: usize, today: NaiveDate) -> Option<(NaiveDate, usize)> {
    let word = words.free(at)?;
    let back = |days: u64| today.checked_sub_days(Days::new(days));
    let in_year = |month: u32, day: u32, year: Option<i32>| match year {
        Some(year) => {
            NaiveDate::from_ymd_opt(if year < 100 { 2000 + year } else { year }, month, day)
        }
        None => NaiveDate::from_ymd_opt(today.year(), month, day)
            .filter(|date| *date <= today)
            .or_else(|| NaiveDate::from_ymd_opt(today.year() - 1, month, day)),
    };
    let year = |word: Option<&str>| -> Option<i32> {
        word?
            .parse()
            .ok()
            .filter(|year| (2000..2100).contains(year))
    };
    match word {
        "today" => return Some((today, 1)),
        "yesterday" => return Some((back(1)?, 1)),
        "tomorrow" => return Some((today.checked_add_days(Days::new(1))?, 1)),
        "day"
            if words.free(at + 1) == Some("before") && words.free(at + 2) == Some("yesterday") =>
        {
            return Some((back(2)?, 3))
        }
        _ => {}
    }
    if let Ok(weekday) = word.parse::<Weekday>() {
        let days =
            (7 + today.weekday().num_days_from_monday() - weekday.num_days_from_monday()) % 7;
        return Some((back(if days == 0 { 7 } else { days.into() })?, 1));
    }
    if let Some(date) = parse_date(word).ok().filter(|date| date.year() >= 1900) {
        return Some((date, 1));
    }
    let number = |word: &str| -> Option<u32> {
        ["st", "nd", "rd", "th"]
            .iter()
            .fold(word, |word, end| word.strip_suffix(end).unwrap_or(word))
            .parse()
            .ok()
            .filter(|day| (1..=31).contains(day))
    };
    let parts: Vec<&str> = word.split(['/', '-', '.']).collect();
    if let [day, second, rest @ ..] = parts.as_slice() {
        let day = number(day)?;
        let named = month(second);
        let month = named.or_else(|| second.parse().ok())?;
        let year = match rest {
            // 12.5 is an amount, not the 12th of May.
            [] if word.contains('.') => return None,
            [] => None,
            [year] => Some(year.parse().ok()?),
            _ => return None,
        };
        return Some((in_year(month, day, year)?, 1));
    }
    let next = words.free(at + 1)?;
    let (month, day) = match (number(word), month(next)) {
        (Some(day), Some(month)) => (month, day),
        _ => (month(word)?, number(next)?),
    };
    let year = year(words.free(at + 2));
    Some((
        in_year(month, day, year)?,
        if year.is_some() { 3 } else { 2 },
    ))
}

/// A date in the words people use, for every option that takes a date.
pub(super) fn spoken_date(text: &str, today: NaiveDate) -> Option<NaiveDate> {
    let words = Words::new(text);
    let (date, count) = day(&words, 0, today)?;
    (count == words.all.len()).then_some(date)
}

#[derive(Clone)]
struct Found {
    id: i64,
    name: String,
    score: i32,
    range: Range<usize>,
}

fn near(a: &str, b: &str) -> bool {
    // One letter wrong, missing, extra or two swapped.
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    if a.len().abs_diff(b.len()) > 1 {
        return false;
    }
    let start = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let (a, b) = (&a[start..], &b[start..]);
    let end = a
        .iter()
        .rev()
        .zip(b.iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let (a, b) = (&a[..a.len() - end], &b[..b.len() - end]);
    (a.len() <= 1 && b.len() <= 1) || (a.len() == 2 && b.len() == 2 && a[0] == b[1] && a[1] == b[0])
}

/// Names that the free words may mean, best first.
fn mentions(words: &Words, names: &[(i64, String)]) -> Vec<Found> {
    let mut found: Vec<Found> = Vec::new();
    for (id, name) in names {
        let low = name.to_lowercase();
        let parts: Vec<&str> = low
            .split(|c: char| c.is_whitespace() || matches!(c, '-' | '(' | ')' | ','))
            .filter(|part| !part.is_empty())
            .collect();
        let mut best: Option<Found> = None;
        for start in 0..words.low.len() {
            for skip in 0..parts.len() {
                let (mut at, mut score, mut matched) = (start, 0, 0);
                for part in &parts[skip..] {
                    let Some(word) = words.free(at) else { break };
                    let gain = if word == *part {
                        10
                    } else if word.len() >= 3 && part.starts_with(word) && !FILLERS.contains(&word)
                    {
                        7
                    } else if word.len() >= 5 && near(word, part) {
                        5
                    } else {
                        break;
                    };
                    score += gain;
                    matched += 1;
                    at += 1;
                }
                let full = matched == parts.len();
                // "The" or "of" on its own says nothing.
                let telling = (start..at).any(|at| !FILLERS.contains(&words.low[at].as_str()));
                if matched == 0 || (!full && !telling) {
                    continue;
                }
                score += if full {
                    6
                } else {
                    -((parts.len() - matched) as i32)
                };
                score -= if skip > 0 { 3 } else { 0 };
                if best.as_ref().is_none_or(|best| score > best.score) {
                    best = Some(Found {
                        id: *id,
                        name: name.clone(),
                        score,
                        range: start..at,
                    });
                }
            }
        }
        found.extend(best);
    }
    found.sort_by_key(|found| -found.score);
    found
}

/// The best one, unless two fit equally well.
fn single(found: &[Found], what: &str) -> Result<Option<Found>> {
    let Some(best) = found.first() else {
        return Ok(None);
    };
    let equal: Vec<&str> = found
        .iter()
        .filter(|other| other.score == best.score)
        .map(|other| other.name.as_str())
        .collect();
    if equal.len() > 1 {
        return problem(format!(
            "Which {what} do you mean: {}?",
            equal[..equal.len().min(6)].join(", ")
        ));
    }
    Ok(Some(best.clone()))
}

struct Books {
    all: Vec<(i64, String)>,
    money: HashSet<i64>,
    cash: HashSet<i64>,
    debtors: HashSet<i64>,
    creditors: HashSet<i64>,
}

impl Books {
    fn new(c: &Context<'_>, company: i64) -> Result<Self> {
        let under = |names: &[&str]| c.store.ledgers_under(company, names);
        Ok(Self {
            all: c
                .store
                .ledgers(company)?
                .into_iter()
                .map(|ledger| (ledger.id, ledger.name))
                .collect(),
            money: under(&[
                "Bank Accounts",
                "Bank OD A/c",
                "Bank OCC A/c",
                "Cash-in-Hand",
            ])?,
            cash: under(&["Cash-in-Hand"])?,
            debtors: under(&["Sundry Debtors"])?,
            creditors: under(&["Sundry Creditors"])?,
        })
    }
    fn list(&self, keep: impl Fn(i64) -> bool) -> Vec<(i64, String)> {
        self.all
            .iter()
            .filter(|(id, _)| keep(*id))
            .cloned()
            .collect()
    }
    fn only(&self, ids: &HashSet<i64>) -> Option<(i64, String)> {
        let mut list = self.list(|id| ids.contains(&id));
        (list.len() == 1).then(|| list.remove(0))
    }
    /// Ledgers mentioned, with those meant by an alias.
    fn mentioned(
        &self,
        c: &Context<'_>,
        company: i64,
        words: &Words,
        keep: impl Fn(i64) -> bool,
    ) -> Result<Vec<Found>> {
        let list = self.list(&keep);
        let mut found = mentions(words, &list);
        for start in 0..words.low.len() {
            for end in start + 1..=(start + 3).min(words.low.len()) {
                if (start..end).any(|at| words.used[at])
                    || FILLERS.contains(&words.low[start].as_str())
                {
                    break;
                }
                let text = words.all[start..end].join(" ");
                let Some(id) = c.store.by_alias(Master::Ledger, company, &text)? else {
                    continue;
                };
                if let Some((id, name)) = list.iter().find(|(known, _)| *known == id) {
                    found.retain(|found| found.id != *id);
                    found.push(Found {
                        id: *id,
                        name: name.clone(),
                        score: 10 * (end - start) as i32 + 6,
                        range: start..end,
                    });
                }
            }
        }
        found.sort_by_key(|found| -found.score);
        Ok(found)
    }
}

fn understand(
    c: &Context<'_>,
    company: i64,
    text: &str,
) -> Result<(&'static str, Map<String, Value>)> {
    let mut words = Words::new(text);
    let Some((at, verb)) = (0..words.low.len()).find_map(|at| Some((at, verb(&words.low[at])?)))
    else {
        return problem("Start with paid, received, deposited, withdrew, transferred, sold, bought or debit, such as: paid 5000 rent from HDFC yesterday");
    };
    words.take(at..at + 1);
    let mut args = Map::new();
    if let Some(at) = (0..words.low.len())
        .find(|at| matches!(words.low[*at].as_str(), "being" | "note" | "narration"))
    {
        args.insert("narration".into(), json!(words.all[at + 1..].join(" ")));
        words.take(at..words.low.len());
    }
    let today = parse_date(&super::today())?;
    // Dates that say on come first, so that a number before is an amount.
    let places = 0..words.low.len();
    let date = places
        .clone()
        .filter(|at| matches!(words.before(*at), "on" | "dated"))
        .chain(places)
        .find_map(|at| Some((at, day(&words, at, today)?)));
    if let Some((at, (date, count))) = date {
        words.take(at..at + count);
        if matches!(words.before(at), "on" | "dated" | "last") {
            words.take(at - 1..at);
        }
        args.insert("date".into(), json!(date.to_string()));
    }
    let date = args
        .get("date")
        .and_then(Value::as_str)
        .unwrap_or("today")
        .to_owned();
    for at in 0..words.low.len().saturating_sub(1) {
        let kind = matches!(
            words.low[at].as_str(),
            "cheque" | "chq" | "check" | "utr" | "ref" | "neft" | "rtgs" | "imps" | "upi"
        );
        let next = words.free(at + 1).is_some_and(|word| {
            (digits(word) && word.len() >= 3 && !word.contains(',')) || word == "next"
        });
        if kind && next && money_elsewhere(&words, at + 1) {
            args.insert("cheque".into(), json!(words.all[at + 1]));
            words.take(at..at + 2);
        }
    }
    let mut bills = Vec::new();
    for at in 0..words.low.len() {
        if !matches!(
            words.low[at].as_str(),
            "bill" | "bills" | "invoice" | "inv" | "against" | "agst"
        ) {
            continue;
        }
        let mut next = at + 1;
        while let Some(word) = words.free(next) {
            if digits(word) {
                bills.push(words.all[next].clone());
                words.take(next..next + 1);
            } else if !matches!(word, "," | "and" | "&" | "no" | "number")
                || bills.is_empty() && matches!(word, "," | "and" | "&")
            {
                break;
            }
            next += 1;
        }
    }
    let books = Books::new(c, company)?;
    if matches!(verb, Verb::Sell | Verb::Buy) {
        return trade(c, company, &books, words, verb == Verb::Sell, bills, args);
    }
    let Some((at, (amount, count))) =
        (0..words.low.len()).find_map(|at| Some((at, money(&words, at)?)))
    else {
        return problem("Say how much, such as 5000, 5k or 2.5 lakh");
    };
    words.take(at..at + count);
    let share = |name: &str| json!([format!("{name}={}", format_amount(amount).replace(',', ""))]);
    if verb == Verb::Journal {
        let Some(split) = (0..words.low.len())
            .find(|at| matches!(words.low[*at].as_str(), "credit" | "cr" | "credited"))
        else {
            return problem("Say which ledger to credit, such as: debit Rent credit Asha 5000");
        };
        words.take(split..split + 1);
        let found = books.mentioned(c, company, &words, |_| true)?;
        let (debits, credits): (Vec<Found>, Vec<Found>) = {
            // A name used on both sides counts where it fits best.
            let side = |first: bool| {
                let mut words = Words {
                    all: words.all.clone(),
                    low: words.low.clone(),
                    used: words.used.clone(),
                };
                words.take(if first {
                    split..words.low.len()
                } else {
                    0..split
                });
                books.mentioned(c, company, &words, |id| {
                    found.iter().any(|found| found.id == id)
                })
            };
            (side(true)?, side(false)?)
        };
        let (Some(debit), Some(credit)) = (
            single(&debits, "ledger to debit")?,
            single(&credits, "ledger to credit")?,
        ) else {
            return problem(
                "Name a ledger to debit and one to credit, such as: debit Rent credit Asha 5000",
            );
        };
        args.insert("type".into(), json!("journal"));
        args.insert("debit".into(), share(&debit.name));
        args.insert("credit".into(), share(&credit.name));
        return Ok(("voucher post", args));
    }
    if matches!(verb, Verb::Deposit | Verb::Withdraw | Verb::Move) {
        let (from, to) = moved(c, company, &books, &mut words, verb)?;
        args.insert("type".into(), json!("contra"));
        args.insert("debit".into(), share(&to));
        args.insert("credit".into(), share(&from));
        note(&words, &mut args);
        return Ok(("voucher post", args));
    }
    let pays = verb == Verb::Pay;
    let mut money = books.mentioned(c, company, &words, |id| books.money.contains(&id))?;
    let others = books.mentioned(c, company, &words, |id| !books.money.contains(&id))?;
    for found in &mut money {
        let way = words.before(found.range.start);
        let ways: &[&str] = if pays {
            &["from", "by", "via", "through", "in", "using"]
        } else {
            &["in", "into", "to", "by", "via", "through"]
        };
        found.score += if ways.contains(&way) { 2 } else { 0 };
    }
    // The best pair that does not read one word twice.
    let apart = |a: &Found, b: &Found| a.range.end <= b.range.start || b.range.end <= a.range.start;
    let mut pairs: Vec<(i32, Option<&Found>, &Found)> = Vec::new();
    for other in &others {
        pairs.push((other.score, None, other));
        for money in money.iter().filter(|money| apart(money, other)) {
            pairs.push((other.score + money.score, Some(money), other));
        }
    }
    pairs.sort_by_key(|(score, ..)| -score);
    let Some((best, account, other)) = pairs.first().cloned() else {
        let whom = if pays {
            "what or whom the money was for"
        } else {
            "whom or what the money came from"
        };
        return problem(format!(
            "Name a ledger that says {whom}. No ledger fits the words \"{}\"",
            rest(&words)
        ));
    };
    let equal: Vec<&(i32, Option<&Found>, &Found)> =
        pairs.iter().filter(|(score, ..)| *score == best).collect();
    if equal.len() > 1 {
        let mut names: Vec<&str> = Vec::new();
        for (_, money, one) in equal {
            let name = if one.id == other.id {
                money.map_or("", |money| &money.name)
            } else {
                &one.name
            };
            if !names.contains(&name) && !name.is_empty() {
                names.push(name);
            }
        }
        if other.id != pairs[1].2.id && !names.contains(&other.name.as_str()) {
            names.insert(0, &other.name);
        } else if let (true, Some(account)) = (other.id == pairs[1].2.id, account) {
            if !names.contains(&account.name.as_str()) {
                names.insert(0, &account.name);
            }
        }
        return problem(format!(
            "Which ledger do you mean: {}?",
            names[..names.len().min(6)].join(", ")
        ));
    }
    let account_name = match account {
        Some(account) => account.name.clone(),
        None => match books.only(&books.money) {
            Some((_, name)) => name,
            None => {
                let names: Vec<String> = books
                    .list(|id| books.money.contains(&id))
                    .into_iter()
                    .map(|(_, name)| name)
                    .take(8)
                    .collect();
                return problem(format!(
                    "Say {} which account: {}",
                    if pays { "from" } else { "into" },
                    names.join(", ")
                ));
            }
        },
    };
    let mut taken = vec![other.range.clone()];
    taken.extend(account.map(|account| account.range.clone()));
    let other = other.clone();
    for range in taken {
        words.take(range);
    }
    note(&words, &mut args);
    let party = if pays {
        &books.creditors
    } else {
        &books.debtors
    };
    if party.contains(&other.id) {
        let kind = if pays {
            InvoiceKind::Purchase
        } else {
            InvoiceKind::Sale
        };
        args.insert("party".into(), json!(other.name));
        args.insert("bank".into(), json!(account_name));
        args.insert(
            "amount".into(),
            json!(format_amount(amount).replace(',', "")),
        );
        let open = c
            .store
            .party_bills(company, other.id, kind, &super::date(&date)?)?;
        let mut left = i128::from(amount);
        let mut chosen = Vec::new();
        for name in &bills {
            let Some(bill) = open
                .iter()
                .find(|bill| bill.number.eq_ignore_ascii_case(name))
            else {
                let numbers: Vec<&str> = open
                    .iter()
                    .map(|bill| bill.number.as_str())
                    .take(8)
                    .collect();
                return problem(format!(
                    "{} has no open bill {name}. Open are: {}",
                    other.name,
                    numbers.join(", ")
                ));
            };
            let part = bill.outstanding.min(left);
            left -= part;
            if part > 0 {
                chosen.push((bill, part));
            }
        }
        if bills.is_empty() {
            // A bill of just this amount is the one that was paid.
            chosen.extend(
                open.iter()
                    .find(|bill| bill.outstanding == left)
                    .map(|bill| (bill, left)),
            );
            if chosen.is_empty() && !open.is_empty() {
                args.insert("oldest".into(), json!(true));
            }
        }
        if !chosen.is_empty() {
            let list: Vec<String> = chosen
                .iter()
                .map(|(bill, part)| format!("{}={}", bill.number, plain(*part)))
                .collect();
            args.insert("bill".into(), json!(list));
        }
        return Ok((if pays { "party pay" } else { "party receive" }, args));
    }
    if !bills.is_empty() {
        let kept = args
            .get("narration")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let text = format!("{kept} Bill {}", bills.join(", "));
        args.insert("narration".into(), json!(text.trim()));
    }
    args.insert(
        "type".into(),
        json!(if pays { "payment" } else { "receipt" }),
    );
    let (debit, credit) = if pays {
        (&other.name, &account_name)
    } else {
        (&account_name, &other.name)
    };
    args.insert("debit".into(), share(debit));
    args.insert("credit".into(), share(credit));
    Ok(("voucher post", args))
}

fn plain(amount: i128) -> String {
    format_amount(i64::try_from(amount).unwrap_or(i64::MAX)).replace(',', "")
}

fn money_elsewhere(words: &Words, not: usize) -> bool {
    (0..words.low.len()).any(|at| at != not && money(words, at).is_some())
}

/// What was said but not used, without words that only join.
fn rest(words: &Words) -> String {
    let left: Vec<usize> = (0..words.low.len()).filter(|at| !words.used[*at]).collect();
    let telling =
        |at: &&usize| !FILLERS.contains(&words.low[**at].as_str()) && words.low[**at] != ",";
    let (Some(first), Some(last)) = (left.iter().find(telling), left.iter().rev().find(telling))
    else {
        return String::new();
    };
    left.iter()
        .filter(|at| (first..=last).contains(at))
        .map(|at| words.all[*at].as_str())
        .collect::<Vec<_>>()
        .join(" ")
}

fn note(words: &Words, args: &mut Map<String, Value>) {
    let rest = rest(words);
    if !rest.is_empty() && !args.contains_key("narration") {
        let mut letters = rest.chars();
        let text = letters
            .next()
            .map(|first| first.to_uppercase().collect::<String>() + letters.as_str());
        args.insert("narration".into(), json!(text));
    }
}

/// Where money between own accounts came from and went to.
fn moved(
    c: &Context<'_>,
    company: i64,
    books: &Books,
    words: &mut Words,
    verb: Verb,
) -> Result<(String, String)> {
    let (mut from, mut to) = (None, None);
    let mut loose = Vec::new();
    for _ in 0..2 {
        let found = books.mentioned(c, company, words, |id| books.money.contains(&id))?;
        let Some(found) = single(&found, "account")? else {
            break;
        };
        let side = match words.before(found.range.start) {
            "from" => &mut from,
            "to" | "into" | "in" => &mut to,
            _ => {
                words.take(found.range.clone());
                loose.push(found.name);
                continue;
            }
        };
        words.take(found.range.clone());
        *side = Some(found.name);
    }
    for name in loose {
        if from.is_none() {
            from = Some(name);
        } else {
            to = to.or(Some(name));
        }
    }
    let cash = || {
        books
            .only(&books.cash)
            .map(|(_, name)| name)
            .ok_or_else(|| {
                Error::Validation(
                    "Name both accounts, such as: transferred 5000 from HDFC to Cash".into(),
                )
            })
    };
    match (from, to, verb) {
        (Some(from), Some(to), _) if from != to => Ok((from, to)),
        (None, Some(to), Verb::Deposit) | (Some(to), None, Verb::Deposit) => Ok((cash()?, to)),
        (Some(from), None, Verb::Withdraw) | (None, Some(from), Verb::Withdraw) => {
            Ok((from, cash()?))
        }
        _ => problem("Name both accounts, such as: transferred 5000 from HDFC to Cash"),
    }
}

/// "sold 5 Bolt at 20 and 2 Nut to Asha".
fn trade(
    c: &Context<'_>,
    company: i64,
    books: &Books,
    mut words: Words,
    sale: bool,
    bills: Vec<String>,
    mut args: Map<String, Value>,
) -> Result<(&'static str, Map<String, Value>)> {
    let usual = if sale {
        &books.debtors
    } else {
        &books.creditors
    };
    let way = if sale { "to" } else { "from" };
    let mut parties = books.mentioned(c, company, &words, |id| {
        books.debtors.contains(&id) || books.creditors.contains(&id) || books.money.contains(&id)
    })?;
    for party in &mut parties {
        party.score += if usual.contains(&party.id) { 1 } else { 0 };
        party.score += if words.before(party.range.start) == way {
            4
        } else {
            0
        };
    }
    parties.sort_by_key(|party| -party.score);
    let Some(party) = single(&parties, "party")? else {
        return problem(format!(
            "Say {way} whom, such as: {} 5 Bolt at 20 {way} Asha",
            if sale { "sold" } else { "bought" }
        ));
    };
    words.take(party.range.clone());
    if words.before(party.range.start) == way {
        words.take(party.range.start - 1..party.range.start);
    }
    // "due in 30 days" or "30 days credit".
    if let Some(at) = (1..words.low.len()).find(|at| {
        words.low[*at] == "days"
            && words
                .free(at - 1)
                .is_some_and(|word| word.parse::<u32>().is_ok())
    }) {
        args.insert("credit-days".into(), json!(words.low[at - 1]));
        words.take(at - 1..at + 1);
        for at in 0..words.low.len() {
            if matches!(words.low[at].as_str(), "due" | "credit") {
                words.take(at..at + 1);
            }
        }
    }
    let items: Vec<(i64, String)> = c
        .store
        .stock_items(company)?
        .into_iter()
        .map(|item| (item.id, item.name))
        .collect();
    let mut lines = Vec::new();
    // Names go first, so that an item called "Nut and bolt" stays whole.
    loop {
        let found = mentions(&words, &items);
        let Some(first) = found
            .iter()
            .filter(|item| item.score >= 5)
            .min_by_key(|item| (item.range.start, -item.score))
        else {
            break;
        };
        let here: Vec<Found> = found
            .iter()
            .filter(|item| item.range.start == first.range.start)
            .cloned()
            .collect();
        let Some(item) = single(&here, "item")? else {
            break;
        };
        words.take(item.range.clone());
        let number = |words: &Words, at: usize| {
            words
                .free(at)
                .map(|word| word.replace(',', ""))
                .filter(|word| word.parse::<f64>().is_ok_and(|number| number > 0.0))
        };
        // The quantity stands before the name, perhaps with its unit between.
        let quantity = (item.range.start.saturating_sub(3)..item.range.start)
            .rev()
            .find_map(|at| Some((at, number(&words, at)?)));
        let Some((at, quantity)) = quantity else {
            return problem(format!(
                "Say how many {}, such as 5 {}",
                item.name, item.name
            ));
        };
        words.take(at..item.range.start);
        let mut line = format!("{}; qty={quantity}", item.name);
        let mut at = item.range.end;
        while words
            .free(at)
            .is_some_and(|word| matches!(word, "at" | "@" | "rate" | "for" | "each" | "rs" | "rs."))
        {
            if let Some(rate) = number(&words, at + 1) {
                line += &format!("; rate={rate}");
                words.take(at..at + 2);
                break;
            }
            at += 1;
        }
        lines.push(line);
    }
    if lines.is_empty() {
        return problem(format!("No stock item fits the words \"{}\"", rest(&words)));
    }
    args.insert("kind".into(), json!(if sale { "sale" } else { "purchase" }));
    args.insert("party".into(), json!(party.name));
    args.insert("line".into(), json!(lines));
    if let Some(number) = bills.into_iter().next() {
        args.insert(
            if sale { "number" } else { "supplier-number" }.into(),
            json!(number),
        );
    }
    if let Some(left) = (0..words.low.len()).find(|at| !words.used[*at] && digits(&words.low[*at]))
    {
        // A number nobody understood must not be lost.
        return problem(format!(
            "What is {} for? Write each line as: 5 Bolt at 20",
            words.all[left]
        ));
    }
    note(&words, &mut args);
    Ok(("invoice create", args))
}

/// Months ahead or back, kept here with the other ways to name a day.
pub(super) fn month_edge(text: &str, today: NaiveDate) -> Option<NaiveDate> {
    let first = today.with_day(1)?;
    match text {
        "month start" => Some(first),
        "month end" => first.checked_add_months(Months::new(1))?.pred_opt(),
        "last month start" => first.checked_sub_months(Months::new(1)),
        "last month end" => first.pred_opt(),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_are_named_in_many_ways() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 30).unwrap();
        let named = |text: &str| spoken_date(text, today).map(|day| day.to_string());
        for (text, date) in [
            ("today", "2026-12-30"),
            ("yesterday", "2026-12-29"),
            ("day before yesterday", "2026-12-28"),
            ("monday", "2026-12-28"),
            ("Wednesday", "2026-12-23"),
            ("5/5", "2026-05-05"),
            ("31/12", "2025-12-31"),
            ("5-6-26", "2026-06-05"),
            ("5-Jun-2026", "2026-06-05"),
            ("5th may", "2026-05-05"),
            ("May 5 2027", "2027-05-05"),
            ("2026-01-02", "2026-01-02"),
        ] {
            assert_eq!(named(text).as_deref(), Some(date), "{text}");
        }
        for text in ["", "12.5", "31/2", "5000", "maybe 5", "5 may rent"] {
            assert_eq!(named(text), None, "{text}");
        }
        let words = Words::new("rs.5,000.50 2.5 lakh 5k 1cr 0");
        let amounts: Vec<_> = (0..words.all.len())
            .map(|at| money(&words, at).map(|(amount, _)| amount))
            .collect();
        assert_eq!(
            amounts,
            [
                Some(500_050),
                Some(25_000_000),
                None,
                Some(500_000),
                Some(1_000_000_000),
                None
            ]
        );
        assert!(near("travle", "travel") && near("rnt", "rent") && !near("rat", "rent"));
    }
}
