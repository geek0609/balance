//! Reading a supplier's bill from the text of a PDF file or a scan. Bills have
//! no fixed layout, so labels are looked for and the amounts have to add up.
use crate::{bank_statements::bank_date, gst::valid_gstin, Result};

/// Words that stand close together, with their place on the line.
#[derive(Debug, Clone)]
pub struct Phrase {
    pub left: f64,
    pub right: f64,
    pub text: String,
}

#[derive(Debug, Clone)]
pub struct TextLine {
    pub page: u32,
    pub phrases: Vec<Phrase>,
}

impl TextLine {
    pub fn text(&self) -> String {
        let words: Vec<&str> = self.phrases.iter().map(|p| p.text.as_str()).collect();
        words.join("  ")
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct BillLine {
    pub description: String,
    pub hsn: String,
    /// In thousandths.
    pub quantity: i64,
    pub rate: i64,
    /// Such as 5% or empty.
    pub discount: String,
    pub amount: i64,
}

#[derive(Debug, Default)]
pub struct Bill {
    pub supplier: String,
    pub gstin: String,
    /// Whether the bill names one of the given GSTINs as the buyer.
    pub for_us: bool,
    pub number: String,
    pub date: String,
    pub taxable: Option<i64>,
    /// CGST, SGST, IGST and cess.
    pub taxes: [i64; 4],
    pub round_off: i64,
    pub total: Option<i64>,
    /// Whether the taxable value, the taxes and the rounding make the total.
    pub adds_up: bool,
    pub lines: Vec<BillLine>,
    /// Whether the lines make up the taxable value.
    pub lines_add_up: bool,
}

/// Read a bill. The GSTINs are those of the buyer.
pub fn read(bytes: &[u8], password: &str, own: &[String]) -> Result<(Bill, Vec<TextLine>, bool)> {
    let (lines, scanned) = crate::pdf::text_lines(bytes, password)?;
    Ok((understand(&lines, own), lines, scanned))
}

fn understand(lines: &[TextLine], own: &[String]) -> Bill {
    let mut bill = Bill::default();
    let mut gstins: Vec<String> = Vec::new();
    for line in lines {
        let upper = line.text().to_uppercase();
        // Some files put gaps inside of words.
        let joined: String = upper.chars().filter(|c| !c.is_whitespace()).collect();
        let windows = (0..joined.len()).filter_map(|at| joined.get(at..at + 15));
        for word in upper
            .split(|c: char| !c.is_ascii_alphanumeric())
            .chain(windows)
        {
            if let Some(word) = gstin(word).filter(|word| !gstins.contains(word)) {
                gstins.push(word);
            }
        }
    }
    let ours = |gstin: &String| own.iter().any(|own| own.eq_ignore_ascii_case(gstin));
    bill.for_us = gstins.iter().any(ours);
    bill.gstin = gstins
        .iter()
        .find(|gstin| !ours(gstin))
        .cloned()
        .unwrap_or_default();
    bill.supplier = seller(lines);
    let number = |text: &str| {
        let word = text
            .split_whitespace()
            .next()?
            .trim_matches([',', ';', ':']);
        let fits = word.len() <= 25
            && word.chars().any(|c| c.is_ascii_digit())
            && !valid_gstin(word)
            && bank_date(word).is_none();
        fits.then(|| word.to_owned())
    };
    let labels = [
        "tax invoice no",
        "invoice number",
        "invoice no",
        "invoice #",
        "inv. no",
        "inv no",
        "bill number",
        "bill no",
        "document no",
        "memo no",
    ];
    let other = ["order", "original", "delivery", "way bill", "e-way", "eway"];
    bill.number = value(lines, &labels, &other, number)
        // A label on its own near the top.
        .or_else(|| {
            let bare = ["number", "no.", "invoice", "bill"];
            let any = ('a'..='z').map(String::from).collect::<Vec<_>>();
            let any: Vec<&str> = any.iter().map(String::as_str).collect();
            value(&lines[..lines.len().min(12)], &bare, &any, number)
        })
        .unwrap_or_default();
    let not = [
        "due", "order", "delivery", "ack", "challan", "print", "supply", "valid", "way", "original",
    ];
    bill.date = [
        "invoice date",
        "inv. date",
        "inv date",
        "bill date",
        "date of invoice",
        "invoice dt",
        "dated",
        "date",
    ]
    .iter()
    .find_map(|label| value(lines, &[label], &not, date))
    .unwrap_or_default();
    amounts(lines, &mut bill);
    items(lines, &mut bill);
    bill
}

/// A GSTIN, also when a letter and a digit that look alike were mixed up. Its
/// last character shows whether that is right.
fn gstin(word: &str) -> Option<String> {
    if valid_gstin(word) {
        return Some(word.to_owned());
    }
    if word.len() != 15 || !word.is_ascii() {
        return None;
    }
    let mended: String = word
        .chars()
        .enumerate()
        .map(|(at, c)| match (at, c) {
            (0 | 1 | 7..=10 | 12, 'O') => '0',
            (0 | 1 | 7..=10 | 12, 'I' | 'L') => '1',
            (0 | 1 | 7..=10, 'S') => '5',
            (0 | 1 | 7..=10, 'B') => '8',
            (0 | 1 | 7..=10, 'Z') | (13, '2') => {
                if at == 13 {
                    'Z'
                } else {
                    '2'
                }
            }
            (2..=6 | 11, '0') => 'O',
            (2..=6 | 11, '1') => 'I',
            (2..=6 | 11, '5') => 'S',
            (2..=6 | 11, '8') => 'B',
            _ => c,
        })
        .collect();
    valid_gstin(&mended).then_some(mended)
}

/// The first line that looks like a name.
fn seller(lines: &[TextLine]) -> String {
    let titles = [
        "invoice",
        "original",
        "duplicate",
        "triplicate",
        "recipient",
        "bill of supply",
        "page",
        "gstin",
        "irn",
        "ack",
        "credit",
        "cash",
        "memo",
        "e-way",
        "copy",
        "transporter",
    ];
    lines
        .iter()
        .take(15)
        .flat_map(|line| &line.phrases)
        .map(|phrase| {
            let text = phrase.text.trim();
            let low = text.to_lowercase();
            [
                "m/s.",
                "m/s",
                "for ",
                "from:",
                "seller:",
                "supplier:",
                "sold by:",
                "sold by",
            ]
            .iter()
            .find_map(|start| {
                low.starts_with(start)
                    .then(|| text[start.len()..].trim_start_matches([':', ' ']))
            })
            .unwrap_or(text)
            .to_owned()
        })
        .find(|text| {
            let low = text.to_lowercase();
            text.chars().filter(|c| c.is_alphabetic()).count() >= 4
                && !titles.iter().any(|title| low.contains(title))
        })
        .unwrap_or_default()
}

/// What stands after a label, in the next column or under it.
fn value<T>(
    lines: &[TextLine],
    labels: &[&str],
    not: &[&str],
    read: impl Fn(&str) -> Option<T>,
) -> Option<T> {
    let clean = |text: &str| {
        text.trim_start_matches(|c: char| c.is_whitespace() || ":.#-=)".contains(c))
            .trim()
            .to_owned()
    };
    for label in labels {
        for (at, line) in lines.iter().enumerate() {
            for (index, phrase) in line.phrases.iter().enumerate() {
                // Lower case letters take as many bytes only in ASCII.
                let low = phrase.text.to_ascii_lowercase();
                let Some(start) = low.find(label) else {
                    continue;
                };
                let whole = low[..start]
                    .chars()
                    .next_back()
                    .is_none_or(|c| !c.is_alphanumeric());
                let before = &low[..start];
                if !whole || not.iter().any(|word| before.contains(word)) {
                    continue;
                }
                let end = start + label.len();
                if let Some(found) = read(&clean(&phrase.text[end..])) {
                    return Some(found);
                }
                if let Some(found) = line
                    .phrases
                    .get(index + 1)
                    .and_then(|next| read(&clean(&next.text)))
                {
                    return Some(found);
                }
                let below = lines[at + 1..]
                    .iter()
                    .take(2)
                    .filter(|below| below.page == line.page)
                    .flat_map(|below| &below.phrases)
                    .filter(|below| below.left < phrase.right && below.right > phrase.left)
                    .find_map(|below| read(&clean(&below.text)));
                if below.is_some() {
                    return below;
                }
            }
        }
    }
    None
}

fn date(text: &str) -> Option<String> {
    let words: Vec<&str> = text
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|word| !word.is_empty())
        .collect();
    let first = words.first()?;
    let day = first
        .trim_end_matches(|c: char| c.is_ascii_alphabetic())
        .parse::<u32>()
        .ok()
        .map(|day| day.to_string());
    let found = bank_date(first).or_else(|| {
        let (second, third) = (words.get(1)?, words.get(2)?);
        // 12 May 2026, 12th May 2026 or May 12 2026
        bank_date(&format!("{}-{second}-{third}", day.as_deref()?))
    });
    let found = found.or_else(|| {
        let (second, third) = (words.get(1)?, words.get(2)?);
        bank_date(&format!("{second}-{first}-{third}"))
    })?;
    ("2000"..="2099")
        .contains(&found.get(..4)?)
        .then_some(found)
}

/// An amount with two decimals, or any number where an amount must be.
fn money(word: &str, any: bool) -> Option<i64> {
    let digits = word
        .trim_matches(|c: char| !c.is_ascii_digit())
        .replace(',', "");
    let (whole, cents) = digits.split_once('.').unwrap_or((&digits, ""));
    let plain = |text: &str| text.chars().all(|c| c.is_ascii_digit());
    if whole.is_empty() || whole.len() > 13 || !plain(whole) || !plain(cents) {
        return None;
    }
    let amount = match cents.len() {
        2 => format!("{whole}{cents}"),
        0 if any => format!("{whole}00"),
        _ => return None,
    };
    let taken_away = word.starts_with('-') || word.starts_with("(-)") || word.starts_with("₹-");
    let amount: i64 = amount.parse().ok()?;
    Some(if taken_away { -amount } else { amount })
}

fn head(word: &str) -> Option<usize> {
    let letters: String = word.chars().filter(char::is_ascii_alphabetic).collect();
    match letters.to_ascii_lowercase().as_str() {
        "cgst" => Some(0),
        "sgst" | "utgst" | "sgstutgst" => Some(1),
        "igst" => Some(2),
        "cess" => Some(3),
        _ => None,
    }
}

fn amounts(lines: &[TextLine], bill: &mut Bill) {
    let mut seen = std::collections::HashSet::new();
    let mut all = Vec::new();
    let (mut strong, mut weak) = (Vec::new(), Vec::new());
    let mut taxable = Vec::new();
    let mut rounding = 0;
    for line in lines {
        let text = line.text();
        let low = text
            .to_lowercase()
            .replace("central tax", "cgst")
            .replace("state tax", "sgst")
            .replace("integrated tax", "igst");
        let words: Vec<&str> = low.split_whitespace().collect();
        let found: Vec<i64> = words.iter().filter_map(|word| money(word, false)).collect();
        all.extend(&found);
        let last = found.last().copied();
        let has = |labels: &[&str]| labels.iter().any(|label| low.contains(label));
        if words.iter().any(|word| word.starts_with("round")) {
            rounding = last.unwrap_or(rounding);
            if low.contains("less") {
                rounding = -rounding.abs();
            }
            continue;
        }
        if words.iter().any(|word| head(word).is_some()) {
            // Each amount belongs to the tax named before it.
            let mut taxes = [None; 4];
            let mut now = None;
            for word in &words {
                if let Some(found) = head(word) {
                    now = Some(found);
                } else if let (Some(tax), Some(amount)) = (now, money(word, false)) {
                    if !word.ends_with('%') {
                        taxes[tax] = Some(amount);
                    }
                }
            }
            // The same line on every copy or page counts once.
            if taxes.iter().any(Option::is_some) {
                if seen.insert(words.join(" ")) {
                    for (sum, tax) in bill.taxes.iter_mut().zip(taxes) {
                        *sum += tax.unwrap_or(0);
                    }
                }
                continue;
            }
        }
        let any = || {
            last.or_else(|| {
                words
                    .iter()
                    .rev()
                    .find_map(|word| money(word, true))
                    .filter(|a| *a > 0)
            })
        };
        if has(&[
            "taxable",
            "sub total",
            "subtotal",
            "sub-total",
            "assessable",
            "before tax",
            "basic amount",
            "basic value",
        ]) {
            taxable.extend(any());
        } else if has(&[
            "in words",
            "total tax",
            "tax amount",
            "total qty",
            "total quantity",
            "total discount",
        ]) {
        } else if has(&[
            "grand total",
            "invoice total",
            "invoice value",
            "total amount",
            "amount payable",
            "net payable",
            "bill amount",
            "invoice amount",
            "net amount",
            "total payable",
            "amount due",
            "total value",
            "bill value",
            "total invoice",
        ]) {
            strong.extend(any());
        } else if words
            .iter()
            .any(|word| word.trim_matches(|c: char| !c.is_alphabetic()) == "total")
        {
            weak.extend(any());
        }
    }
    let tax: i64 = bill.taxes.iter().sum();
    // Totals that fit the other amounts are better than any other.
    let mut totals = strong;
    totals.sort_unstable_by(|a, b| b.cmp(a));
    weak.sort_unstable_by(|a, b| b.cmp(a));
    totals.extend(weak);
    if totals.is_empty() {
        totals.extend(all.iter().max());
    }
    for bases in [&taxable, &all] {
        for total in &totals {
            for rounding in [rounding, -rounding] {
                let base = total - tax - rounding;
                // One amount alone proves nothing when there is no tax.
                let proof = bases.iter().filter(|amount| **amount == base).count();
                let enough = if tax == 0 && rounding == 0 { 2 } else { 1 };
                if base > 0 && (proof >= enough || proof > 0 && std::ptr::eq(bases, &taxable)) {
                    bill.taxable = Some(base);
                    bill.round_off = rounding;
                    bill.total = Some(*total);
                    bill.adds_up = true;
                    return;
                }
            }
        }
    }
    bill.total = totals.first().copied();
    bill.taxable = taxable.first().copied();
    bill.round_off = rounding;
}

fn items(lines: &[TextLine], bill: &mut Bill) {
    for line in lines {
        let text = line.text();
        let words: Vec<&str> = text.split_whitespace().collect();
        if words
            .iter()
            .any(|word| head(word).is_some() || word.to_lowercase().starts_with("total"))
        {
            continue;
        }
        let number = |word: &str| -> Option<i128> {
            let word = word.trim_start_matches(['₹', '@']);
            if !word.starts_with(|c: char| c.is_ascii_digit()) {
                return None;
            }
            // "5Nos" is a quantity too.
            let word = word
                .trim_end_matches(|c: char| c.is_ascii_alphabetic() || c == '.')
                .replace(',', "");
            let (whole, part) = word.split_once('.').unwrap_or((&word, ""));
            if whole.len() > 12 || part.len() > 3 {
                return None;
            }
            format!("{whole}{part:0<3}").parse().ok()
        };
        let numbers: Vec<(usize, i128)> = words
            .iter()
            .enumerate()
            .filter(|(_, word)| !word.ends_with('%'))
            .filter_map(|(at, word)| Some((at, number(word)?)))
            .collect();
        let Some((name_ends, _)) = numbers.iter().find(|(at, _)| {
            words[..*at]
                .iter()
                .any(|word| word.chars().filter(|c| c.is_alphabetic()).count() > 1)
        }) else {
            continue;
        };
        let code = |word: &str| {
            matches!(word.len(), 4 | 6 | 8) && word.chars().all(|c| c.is_ascii_digit())
        };
        // Quantity, then rate, then amount. A part of the name may be a
        // number, so the amount is tried from the right.
        let mut found = None;
        'search: for last in (2..numbers.len()).rev() {
            let (amount_at, amount) = numbers[last];
            if money(words[amount_at], false).is_none() || amount == 0 {
                continue;
            }
            for first in 0..last - 1 {
                for second in first + 1..last {
                    let ((q_at, quantity), (r_at, rate)) = (numbers[first], numbers[second]);
                    if quantity == 0 || rate == 0 || code(words[q_at]) && words[q_at].len() > 4 {
                        continue;
                    }
                    let gross = quantity * rate / 1000;
                    if (gross - amount).abs() <= 10 {
                        found = Some((q_at, quantity, rate, String::new(), amount));
                        break 'search;
                    }
                    for word in &words[r_at + 1..amount_at] {
                        let percent =
                            number(word.trim_end_matches('%')).filter(|p| *p > 0 && *p < 100_000);
                        if percent
                            .is_some_and(|p| (gross * (100_000 - p) / 100_000 - amount).abs() <= 10)
                        {
                            let shown = word.trim_end_matches('%');
                            found = Some((q_at, quantity, rate, format!("{shown}%"), amount));
                            break 'search;
                        }
                    }
                }
            }
        }
        let Some((q_at, quantity, rate, discount, amount)) = found else {
            continue;
        };
        let hsn = words[..q_at]
            .iter()
            .rfind(|word| code(word))
            .copied()
            .unwrap_or_default();
        let ends = words[..q_at]
            .iter()
            .rposition(|word| *word == hsn)
            .unwrap_or(q_at.max(*name_ends))
            .min(q_at);
        let mut name = &words[..ends];
        if name.len() > 1
            && name[0]
                .trim_end_matches(['.', ')'])
                .chars()
                .all(|c| c.is_ascii_digit())
        {
            name = &name[1..];
        }
        let (Ok(quantity), Ok(rate), Ok(amount)) = (
            i64::try_from(quantity),
            i64::try_from(rate / 10),
            i64::try_from(amount / 10),
        ) else {
            continue;
        };
        bill.lines.push(BillLine {
            description: name.join(" "),
            hsn: hsn.to_owned(),
            quantity,
            rate,
            discount,
            amount,
        });
    }
    let sum: i64 = bill.lines.iter().map(|line| line.amount).sum();
    bill.lines_add_up = !bill.lines.is_empty() && bill.taxable == Some(sum);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lines with columns split at two spaces, each letter ten wide.
    fn page(text: &str) -> Vec<TextLine> {
        text.lines()
            .map(|line| {
                let mut phrases = Vec::new();
                let mut at = 0;
                for part in line.split("  ") {
                    let start = part.len() - part.trim_start().len();
                    if !part.trim().is_empty() {
                        phrases.push(Phrase {
                            left: (at + start) as f64 * 10.0,
                            right: (at + part.len()) as f64 * 10.0,
                            text: part.trim().to_owned(),
                        });
                    }
                    at += part.len() + 2;
                }
                TextLine { page: 1, phrases }
            })
            .collect()
    }

    #[test]
    fn a_bill_in_the_usual_layout_is_read() {
        let bill = understand(
            &page(
                "                     TAX INVOICE      (ORIGINAL FOR RECIPIENT)
Metro Steels Pvt Ltd            Invoice No.          Dated
12 Mill Road, Bengaluru         MS/26-27/0042        12-May-26
GSTIN/UIN: 29AAGCB7383J1Z4      Delivery Note        Mode of Payment
Buyer (Bill to)                 Buyer's Order No.    Dated
Traders                         PO-77                1-May-26
GSTIN/UIN: 27AAPFU0939F1ZV
Sl  Description of Goods  HSN/SAC  Quantity  Rate  per  Disc. %  Amount
1  Bolt M8 x 40  7318  100 Nos  12.50  Nos    1,250.00
2  Steel sheet  72085110  2.500 Kg  400.00  Kg  5 %  950.00
      OUTPUT CGST @ 9%      198.00
      OUTPUT SGST @ 9%      198.00
Less :  Round Off      (-)0.45
      Total      ₹ 2,595.55
Amount Chargeable (in words)
HSN/SAC  Taxable Value  Central Tax  State Tax  Total Tax Amount
Total  2,200.00  198.00  198.00  396.00",
            ),
            &["27AAPFU0939F1ZV".into()],
        );
        assert_eq!(bill.supplier, "Metro Steels Pvt Ltd");
        assert_eq!(
            (bill.gstin.as_str(), bill.for_us),
            ("29AAGCB7383J1Z4", true)
        );
        assert_eq!(
            (bill.number.as_str(), bill.date.as_str()),
            ("MS/26-27/0042", "2026-05-12")
        );
        assert_eq!(bill.taxes, [19_800, 19_800, 0, 0]);
        assert_eq!(
            (bill.taxable, bill.round_off, bill.total),
            (Some(220_000), -45, Some(259_555))
        );
        assert!(bill.adds_up && bill.lines_add_up);
        assert_eq!(
            bill.lines[0],
            BillLine {
                description: "Bolt M8 x 40".into(),
                hsn: "7318".into(),
                quantity: 100_000,
                rate: 1250,
                discount: String::new(),
                amount: 125_000
            }
        );
        assert_eq!(
            (bill.lines[1].quantity, bill.lines[1].discount.as_str()),
            (2500, "5%")
        );
    }

    #[test]
    fn labels_and_values_on_one_line_are_read() {
        let bill = understand(
            &page(
                "Cloud Hosting India LLP
GSTIN 29AAGCB7383J1Z4
Invoice Number: CH-9981   Invoice Date: May 3, 2026   Due Date: 02/06/2026
Hosting for May
Sub Total   5,000.00
IGST 18%   900.00
Grand Total   Rs. 5,900.00",
            ),
            &[],
        );
        assert_eq!(
            (bill.number.as_str(), bill.date.as_str()),
            ("CH-9981", "2026-05-03")
        );
        assert_eq!(
            (bill.taxable, bill.taxes[2], bill.total),
            (Some(500_000), 90_000, Some(590_000))
        );
        assert!(bill.adds_up && !bill.for_us && !bill.lines_add_up);
        // A wrong digit is noticed.
        let bill = understand(
            &page("Invoice No 7\nTaxable  5,000.00\nIGST  900.00\nTotal  5,980.00"),
            &[],
        );
        assert!(!bill.adds_up);
        assert_eq!(bill.number, "7");
        assert_eq!(gstin("29AAGCB7383JIZ4").as_deref(), Some("29AAGCB7383J1Z4"));
        assert_eq!(gstin("29AAGCB7384JIZ4"), None);
    }
}
