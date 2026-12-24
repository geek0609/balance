//! Bank statements in PDF files. A PDF only says where each letter goes, so
//! lines and columns are found from the places of the headings, and the
//! running balance shows whether every amount was read right.
use crate::{
    bank_statements::{bank_amount, bank_date, columns},
    Error, Result,
};
use pdf_extract::{output_doc, Document, LoadOptions, MediaBox, OutputDev, OutputError, Transform};

pub fn is_pdf(bytes: &[u8]) -> bool {
    bytes.starts_with(b"%PDF")
}

#[derive(Debug, Clone)]
struct Piece {
    left: f64,
    right: f64,
    text: String,
}

struct Line {
    page: u32,
    /// From the bottom of the page.
    y: f64,
    size: f64,
    words: Vec<Piece>,
}

struct Letter {
    page: u32,
    y: f64,
    size: f64,
    piece: Piece,
}

#[derive(Default)]
struct Letters {
    page: u32,
    found: Vec<Letter>,
}

impl OutputDev for Letters {
    fn begin_page(
        &mut self,
        page: u32,
        _: &MediaBox,
        _: Option<(f64, f64, f64, f64)>,
    ) -> std::result::Result<(), OutputError> {
        self.page = page;
        Ok(())
    }
    fn end_page(&mut self) -> std::result::Result<(), OutputError> {
        Ok(())
    }
    fn output_character(
        &mut self,
        place: &Transform,
        width: f64,
        _: f64,
        font_size: f64,
        text: &str,
    ) -> std::result::Result<(), OutputError> {
        let size = font_size * (place.m11.powi(2) + place.m12.powi(2)).sqrt();
        self.found.push(Letter {
            page: self.page,
            y: place.m32,
            size,
            piece: Piece {
                left: place.m31,
                right: place.m31 + width * size,
                text: text.to_owned(),
            },
        });
        Ok(())
    }
    fn begin_word(&mut self) -> std::result::Result<(), OutputError> {
        Ok(())
    }
    fn end_word(&mut self) -> std::result::Result<(), OutputError> {
        Ok(())
    }
    fn end_line(&mut self) -> std::result::Result<(), OutputError> {
        Ok(())
    }
}

fn letters(bytes: &[u8], password: &str) -> Result<Vec<Letter>> {
    let unreadable = |e: String| Error::Validation(format!("Cannot read the PDF file: {e}"));
    // The reader gives up on some damaged files by panicking.
    let bytes = bytes.to_vec();
    let password = password.to_owned();
    std::thread::Builder::new()
        .name("pdf".into())
        .stack_size(16 << 20)
        .spawn(move || {
            let mut document = Document::load_mem(&bytes).map_err(|e| unreadable(e.to_string()))?;
            if document.is_encrypted() {
                document =
                    Document::load_mem_with_options(&bytes, LoadOptions::with_password(&password))
                        .map_err(|_| {
                            Error::Validation(
                                if password.is_empty() {
                                    "The PDF file has a password. Give it with --pdf-password"
                                } else {
                                    "The password does not open the PDF file"
                                }
                                .into(),
                            )
                        })?;
            }
            let mut letters = Letters::default();
            output_doc(&document, &mut letters).map_err(|e| unreadable(e.to_string()))?;
            Ok(letters.found)
        })
        .map_err(|e| unreadable(e.to_string()))?
        .join()
        .unwrap_or_else(|_| Err(unreadable("it is damaged or of an unusual kind".into())))
}

fn lines(mut letters: Vec<Letter>) -> Vec<Line> {
    letters.retain(|l| l.size > 0.0 && l.y.is_finite() && l.piece.left.is_finite());
    // Letters may stand a little apart. Where spaces are written out, only a
    // wide gap without one starts a new word.
    let spaces = letters
        .iter()
        .filter(|l| l.piece.text.trim().is_empty())
        .count();
    let gap = if spaces * 20 > letters.len() {
        0.35
    } else {
        0.2
    };
    letters.sort_by(|a, b| a.page.cmp(&b.page).then(b.y.total_cmp(&a.y)));
    let mut rows: Vec<Vec<Letter>> = Vec::new();
    for letter in letters {
        match rows.last_mut() {
            Some(row)
                if row[0].page == letter.page
                    && (row[0].y - letter.y).abs() < 0.4 * row[0].size.max(letter.size) =>
            {
                row.push(letter);
            }
            _ => rows.push(vec![letter]),
        }
    }
    rows.into_iter()
        .map(|mut row| {
            row.sort_by(|a, b| a.piece.left.total_cmp(&b.piece.left));
            let (page, y, size) = (row[0].page, row[0].y, row[0].size);
            let mut words: Vec<Piece> = Vec::new();
            let mut broken = true;
            for letter in row {
                if letter.piece.text.trim().is_empty() {
                    broken = true;
                    continue;
                }
                match words.last_mut() {
                    Some(word) if !broken && letter.piece.left - word.right < gap * letter.size => {
                        // Some files print a letter twice to make it bold.
                        let twice = word.text.ends_with(&letter.piece.text)
                            && word.right - letter.piece.left
                                > 0.8 * (letter.piece.right - letter.piece.left);
                        if !twice {
                            word.text.push_str(&letter.piece.text);
                        }
                        word.right = word.right.max(letter.piece.right);
                    }
                    _ => words.push(letter.piece),
                }
                broken = false;
            }
            Line {
                page,
                y,
                size,
                words,
            }
        })
        .filter(|line| !line.words.is_empty())
        .collect()
}

/// Words with ordinary spaces between them, as one piece.
fn phrases(line: &Line) -> Vec<Piece> {
    let mut found: Vec<Piece> = Vec::new();
    for word in &line.words {
        match found.last_mut() {
            Some(last) if word.left - last.right < 0.6 * line.size => {
                last.text.push(' ');
                last.text.push_str(&word.text);
                last.right = word.right;
            }
            _ => found.push(word.clone()),
        }
    }
    found
}

struct Heading {
    out: Option<Piece>,
    into: Option<Piece>,
    amount: Option<Piece>,
    balance: Option<Piece>,
    /// Left end of the first column with amounts.
    money_from: f64,
}

/// The headings, which may stand on up to three lines, and how many they are.
fn heading(lines: &[Line]) -> Option<(Heading, usize)> {
    let mut pieces = phrases(&lines[0]);
    for used in 1..=3 {
        let record =
            csv::StringRecord::from(pieces.iter().map(|p| p.text.as_str()).collect::<Vec<_>>());
        if let Some(c) = columns(&record) {
            let piece = |at: Option<usize>| at.map(|at| pieces[at].clone());
            let heading = Heading {
                out: piece(c.out).filter(|_| c.amount.is_none()),
                into: piece(c.into).filter(|_| c.amount.is_none()),
                amount: piece(c.amount),
                balance: piece(c.balance),
                money_from: 0.0,
            };
            let money_from = [
                &heading.out,
                &heading.into,
                &heading.amount,
                &heading.balance,
            ]
            .into_iter()
            .flatten()
            .map(|p| p.left)
            .fold(f64::MAX, f64::min);
            return Some((
                Heading {
                    money_from,
                    ..heading
                },
                used,
            ));
        }
        let next = lines
            .get(used)
            .filter(|next| next.page == lines[0].page && lines[0].y - next.y < 5.0 * next.size)?;
        for piece in phrases(next) {
            match pieces
                .iter_mut()
                .find(|p| p.left < piece.right && piece.left < p.right)
            {
                Some(above) => {
                    above.text.push(' ');
                    above.text.push_str(&piece.text);
                    above.left = above.left.min(piece.left);
                    above.right = above.right.max(piece.right);
                }
                None => pieces.push(piece),
            }
        }
        pieces.sort_by(|a, b| a.left.total_cmp(&b.left));
    }
    None
}

/// An amount as printed, with two decimals.
fn is_money(text: &str) -> bool {
    let digits = text.trim_matches(|c: char| !c.is_ascii_digit());
    digits
        .rsplit_once('.')
        .is_some_and(|(whole, cents)| cents.len() == 2 && !whole.is_empty())
        && bank_amount(text).is_some()
}

#[derive(Debug, Default)]
struct Row {
    date: String,
    /// Whether the date has its year.
    complete: bool,
    text: String,
    amount: i64,
    balance: Option<i64>,
}

/// A date at the start of the words, and how many of them it takes. The year
/// is missing when it is on the next line.
fn leading_date(words: &[Piece]) -> Option<(String, usize, bool)> {
    let text = |at: usize| words.get(at).map_or("", |w| w.text.trim_end_matches(','));
    let short = |text: &str| text.len() < 3 && text.chars().all(|c| c.is_ascii_digit());
    if !short(text(0)) {
        // Such as 1 Apr 2026 with other separators.
        let whole = text(0).trim_end_matches(['-', '/']);
        if let Some(date) = bank_date(whole) {
            return Some((date, 1, true));
        }
        return bank_date(&format!("{whole}-2000"))
            .is_some()
            .then(|| (whole.to_owned(), 1, false));
    }
    if text(1).is_empty() || !text(1).chars().all(char::is_alphabetic) {
        return None;
    }
    let start = format!("{}-{}", text(0), text(1));
    if is_year(text(2)) {
        return bank_date(&format!("{start}-{}", text(2))).map(|date| (date, 3, true));
    }
    bank_date(&format!("{start}-2000"))
        .is_some()
        .then_some((start, 2, false))
}

fn is_year(text: &str) -> bool {
    text.len() == 4 && text.starts_with("20") && text.chars().all(|c| c.is_ascii_digit())
}

fn read_row(line: &Line, heading: &Heading) -> Result<Option<Row>> {
    // A serial number may come before the date.
    let start = usize::from(
        line.words.len() > 1
            && line.words[0].text.len() < 6
            && line.words[0].text.chars().all(|c| c.is_ascii_digit()),
    );
    let Some((date, count, complete)) = [0, start]
        .into_iter()
        .find_map(|from| leading_date(&line.words[from..]).map(|(d, n, c)| (d, from + n, c)))
    else {
        return Ok(None);
    };
    let mut row = Row {
        date,
        complete,
        ..Row::default()
    };
    let mut side = 0_i64;
    let mut money: Vec<(Piece, i64)> = Vec::new();
    let mut rest = &line.words[count..];
    let mut text: Vec<&str> = Vec::new();
    while let Some(word) = rest.first() {
        // The value date.
        if text.is_empty() && money.is_empty() {
            if let Some((_, count, _)) = leading_date(rest) {
                rest = &rest[count..];
                continue;
            }
        }
        rest = &rest[1..];
        let in_money = word.right > heading.money_from - 2.0 * line.size;
        let plain = word.text.to_lowercase();
        let plain = plain.trim_matches(|c: char| !c.is_alphanumeric());
        if in_money && matches!(plain, "dr" | "cr") {
            let sign = if plain == "dr" { -1 } else { 1 };
            match money.last_mut() {
                Some(last) if word.left - last.0.right < 1.5 * line.size => {
                    last.1 = sign * last.1.abs();
                    last.0.text.push_str(plain);
                }
                _ => side = sign,
            }
        } else if in_money && is_money(&word.text) {
            money.push((word.clone(), bank_amount(&word.text).unwrap_or(0)));
        } else if !(in_money && plain.is_empty()) {
            text.push(&word.text);
        }
    }
    row.text = text.join(" ");
    let unclear = |what: &str| {
        Error::Validation(format!(
            "The line of {} in the statement {what}. Download the statement as CSV or Excel instead",
            row.date
        ))
    };
    let (mut into, mut out) = (0, 0);
    let mut taken = [false; 4];
    for (piece, value) in money {
        let columns = [
            &heading.out,
            &heading.into,
            &heading.amount,
            &heading.balance,
        ];
        let near = columns
            .iter()
            .enumerate()
            .filter_map(|(at, column)| {
                let c = column.as_ref()?;
                let middle = |p: &Piece| f64::midpoint(p.left, p.right);
                let distance = (piece.right - c.right)
                    .abs()
                    .min((piece.left - c.left).abs())
                    .min((middle(&piece) - middle(c)).abs());
                Some((at, distance))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map_or(3, |(at, _)| at);
        if std::mem::replace(&mut taken[near], true) {
            return Err(unclear("has two amounts in one column"));
        }
        let signed = piece.text.to_lowercase().ends_with(['r']) || value < 0;
        match near {
            0 => out = value.abs(),
            1 => into = value.abs(),
            2 if signed => into = value,
            2 => into = if side < 0 { -value } else { value },
            _ => row.balance = Some(value),
        }
    }
    row.amount = into - out;
    Ok(Some(row))
}

/// Whether every balance follows from the one before it, or after it when the
/// newest line comes first. Gives the date of the first line that does not.
fn check(rows: &[Row]) -> std::result::Result<(), String> {
    let wrong = |newest_first: bool| {
        rows.windows(2).find_map(|pair| {
            let (before, after) = if newest_first {
                (&pair[1], &pair[0])
            } else {
                (&pair[0], &pair[1])
            };
            let (was, is) = (before.balance?, after.balance?);
            // Overdrawn accounts may show the balance without a sign.
            let same = was + after.amount == is || after.amount - was == -is;
            (!same).then(|| after.date.clone())
        })
    };
    match (wrong(false), wrong(true)) {
        (Some(date), Some(_)) => Err(date),
        _ => Ok(()),
    }
}

/// The transactions of a statement as CSV text.
pub fn statement(bytes: &[u8], password: &str) -> Result<Vec<u8>> {
    let lines = lines(letters(bytes, password)?);
    if lines.is_empty() {
        return Err(Error::Validation(
            "The PDF file has no text. A scanned statement cannot be read".into(),
        ));
    }
    let mut rows: Vec<Row> = Vec::new();
    let mut layout: Option<Heading> = None;
    let mut last: Option<(u32, f64)> = None;
    let mut at = 0;
    while at < lines.len() {
        let line = &lines[at];
        if let Some((found, used)) = heading(&lines[at..]) {
            layout = Some(found);
            last = None;
            at += used;
            continue;
        }
        at += 1;
        let Some(heading) = &layout else { continue };
        if let Some(row) = read_row(line, heading)? {
            last = Some((line.page, line.y));
            rows.push(row);
        } else if let (Some(row), Some((page, y))) = (rows.last_mut(), last) {
            // More of the description, right under it.
            let close = page == line.page && y - line.y < 1.9 * line.size;
            let money = line.words.iter().any(|w| is_money(&w.text));
            if close && !money {
                let mut words = line.words.as_slice();
                if !row.complete {
                    let year = words
                        .first()
                        .filter(|word| is_year(&word.text))
                        .and_then(|word| bank_date(&format!("{}-{}", row.date, word.text)));
                    if let Some(date) = year {
                        row.date = date;
                        row.complete = true;
                        // The value date breaks off in the same place.
                        let years = words.iter().take(2).filter(|w| is_year(&w.text)).count();
                        words = &words[years..];
                    }
                }
                for word in words.iter().filter(|w| w.left < heading.money_from) {
                    row.text.push(' ');
                    row.text.push_str(&word.text);
                }
                last = Some((page, line.y));
            } else {
                last = None;
            }
        }
    }
    if layout.is_none() {
        return Err(Error::Validation(
            "No headings found in the PDF file. The statement needs columns for the date, the description and the amount, or withdrawals and deposits".into(),
        ));
    }
    if let Some(row) = rows.iter().find(|row| !row.complete) {
        return Err(Error::Validation(format!(
            "The year of the date {} in the PDF file was not found. Download the statement as CSV or Excel instead",
            row.date
        )));
    }
    check(&rows).map_err(|date| {
        Error::Validation(format!(
            "The balances in the PDF file do not follow from the amounts around {date}, so it was not read right. Download the statement as CSV or Excel instead"
        ))
    })?;
    let written = |e: String| Error::Validation(format!("Cannot read the PDF file: {e}"));
    let mut writer = csv::Writer::from_writer(Vec::new());
    writer
        .write_record(["Date", "Description", "Debit", "Credit", "Balance"])
        .map_err(|e| written(e.to_string()))?;
    let money = |value: i64| crate::format_amount(value.into());
    for row in rows.iter().filter(|row| row.amount != 0) {
        writer
            .write_record([
                row.date.clone(),
                row.text.clone(),
                money((-row.amount).max(0)),
                money(row.amount.max(0)),
                row.balance.map(money).unwrap_or_default(),
            ])
            .map_err(|e| written(e.to_string()))?;
    }
    writer.into_inner().map_err(|e| written(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A page with texts at places, as small as a PDF file can be.
    fn page(texts: &[(i32, i32, &str)]) -> Vec<u8> {
        let content: String = texts
            .iter()
            .map(|(x, y, text)| format!("BT /F1 8 Tf {x} {y} Td ({text}) Tj ET\n"))
            .collect();
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".to_owned(),
            format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len() + 1),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_owned(),
        ];
        let mut out = "%PDF-1.4\n".to_owned();
        let mut places = Vec::new();
        for (index, object) in objects.iter().enumerate() {
            places.push(out.len());
            out += &format!("{} 0 obj\n{object}\nendobj\n", index + 1);
        }
        let start = out.len();
        out += "xref\n0 6\n0000000000 65535 f \n";
        for place in places {
            out += &format!("{place:010} 00000 n \n");
        }
        out += &format!("trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n{start}\n%%EOF\n");
        out.into_bytes()
    }

    const TOP: [(i32, i32, &str); 8] = [
        (40, 700, "Account statement of 01/04/2026 to 30/04/2026"),
        (40, 650, "Date"),
        (100, 650, "Narration"),
        (300, 650, "Withdrawal"),
        (300, 641, "Amt."),
        (380, 650, "Deposit"),
        (380, 641, "Amt."),
        (470, 650, "Balance"),
    ];

    #[test]
    fn a_pdf_statement_gives_its_transactions() {
        let mut texts = TOP.to_vec();
        texts.extend([
            (40, 620, "02/04/26"),
            (100, 620, "UPI-ASHA TRADERS-500.00 RENT"),
            (384, 620, "1,500.00"),
            (468, 620, "11,500.00"),
            (100, 610, "REF 998877"),
            (40, 590, "05/04/26"),
            (100, 590, "CHQ PAID 000123"),
            (310, 590, "700.00"),
            (468, 590, "10,800.00"),
            (40, 500, "This is a computer generated statement"),
        ]);
        let text = String::from_utf8(statement(&page(&texts), "").unwrap()).unwrap();
        let lines: Vec<_> = text.lines().skip(1).collect();
        assert_eq!(
            lines,
            [
                "2026-04-02,UPI-ASHA TRADERS-500.00 RENT REF 998877,0.00,1500.00,11500.00",
                "2026-04-05,CHQ PAID 000123,700.00,0.00,10800.00",
            ]
        );
        // An amount that does not fit the balances is not taken on trust.
        texts[15].2 = "600.00";
        let error = statement(&page(&texts), "").unwrap_err().to_string();
        assert!(error.contains("2026-04-05"), "{error}");
        assert!(statement(&page(&[(40, 700, "Hello")]), "").is_err());
        assert!(statement(b"%PDF-1.4 broken", "").is_err());
    }
}
