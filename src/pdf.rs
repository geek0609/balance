//! Bank statements in PDF files and scans. A PDF only says where each letter goes, so
//! lines and columns are found from the places of the headings, and the
//! running balance shows whether every amount was read right.
use crate::{
    bank_statements::{bank_amount, bank_date, columns},
    bills::{Phrase, TextLine},
    ocr::{is_numeric, usual_height, Word},
    Error, Result,
};
use pdf_extract::{output_doc, Document, LoadOptions, MediaBox, OutputDev, OutputError, Transform};

pub fn is_pdf(bytes: &[u8]) -> bool {
    bytes.starts_with(b"%PDF")
}

/// A photo or scan in PNG, JPEG or TIFF.
pub fn is_picture(bytes: &[u8]) -> bool {
    [&b"\x89PNG"[..], b"\xff\xd8\xff", b"II*\0", b"MM\0*"]
        .iter()
        .any(|start| bytes.starts_with(start))
}

/// The transactions of a statement as CSV text.
pub struct Transactions {
    pub csv: Vec<u8>,
    /// What to look at when the lines were read from a picture.
    pub scanned: Option<String>,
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

/// Put digits back that became letters, and the point before the paise that
/// became a comma.
fn mend(text: &str) -> String {
    if !is_numeric(text) {
        return text.to_owned();
    }
    let mended: String = text
        .chars()
        .map(|c| match c {
            'O' | 'o' => '0',
            'l' | 'I' | '|' => '1',
            c => c,
        })
        .collect();
    match mended.rsplit_once(',') {
        Some((whole, paise)) if paise.len() == 2 && !whole.contains('.') => {
            format!("{whole}.{paise}")
        }
        _ => mended,
    }
}

/// Lines of scanned pages from the places of their words.
fn scanned_lines(pages: Vec<Vec<Word>>) -> Vec<Line> {
    let mut lines = Vec::new();
    for (page, mut words) in (1..).zip(pages) {
        words.retain(|word| !word.text.trim().is_empty());
        if words.is_empty() {
            continue;
        }
        let height = usual_height(&words);
        let middle = |word: &Word| word.top + word.height / 2.0;
        words.sort_by(|a, b| middle(a).total_cmp(&middle(b)));
        let mut rows: Vec<Vec<Word>> = Vec::new();
        for word in words {
            match rows.last_mut() {
                Some(row)
                    if middle(&word) - row.iter().map(middle).sum::<f64>() / (row.len() as f64)
                        < 0.55 * height =>
                {
                    row.push(word);
                }
                _ => rows.push(vec![word]),
            }
        }
        for mut row in rows {
            row.sort_by(|a, b| a.left.total_cmp(&b.left));
            let y = -row.iter().map(middle).sum::<f64>() / row.len() as f64;
            let mut pieces: Vec<Piece> = Vec::new();
            for word in row {
                let mark = |c: Option<char>| matches!(c, Some(',' | '.' | '/' | '-'));
                // An amount or date is often taken apart, mostly at a mark.
                let joins = pieces.last().is_some_and(|last| {
                    let marked = mark(last.text.chars().last()) || mark(word.text.chars().next());
                    word.left - last.right < if marked { 0.7 } else { 0.42 } * height
                        && is_numeric(&last.text)
                        && is_numeric(&word.text)
                });
                let right = word.left + word.width;
                match pieces.last_mut().filter(|_| joins) {
                    Some(last) => {
                        last.text.push_str(&word.text);
                        last.right = right;
                    }
                    None => pieces.push(Piece {
                        left: word.left,
                        right,
                        text: word.text,
                    }),
                }
            }
            for piece in &mut pieces {
                piece.text = mend(&piece.text);
            }
            lines.push(Line {
                page,
                y,
                // Words are lower than the size of their type.
                size: 1.3 * height,
                words: pieces,
            });
        }
    }
    lines
}

/// Put right a balance that the amounts on both sides bear out, and an amount
/// between two balances that are borne out themselves. Gives the dates.
fn repair(rows: &mut [Row]) -> Vec<String> {
    let date = |row: &Row| bank_date(&row.date);
    let newest_first = rows.first().and_then(date) > rows.last().and_then(date);
    if newest_first {
        rows.reverse();
    }
    let follows = |rows: &[Row], at: usize| {
        at > 0
            && at < rows.len()
            && rows[at - 1].balance.map(|was| was + rows[at].amount) == rows[at].balance
            && rows[at].balance.is_some()
    };
    let mut mended = Vec::new();
    for at in 1..rows.len() {
        let Some(was) = rows[at - 1].balance.filter(|_| !follows(rows, at)) else {
            continue;
        };
        let expected = was + rows[at].amount;
        let next = rows.get(at + 1);
        if next.is_some_and(|next| {
            rows[at].amount != 0 && next.amount != 0 && next.balance == Some(expected + next.amount)
        }) {
            rows[at].balance = Some(expected);
        } else if follows(rows, at - 1) && follows(rows, at + 1) {
            rows[at].amount = rows[at].balance.unwrap_or(was) - was;
        } else {
            continue;
        }
        mended.push(rows[at].date.clone());
    }
    if newest_first {
        rows.reverse();
    }
    mended.dedup();
    mended
}

/// Text recognition can take one digit for another, so every amount has to be
/// borne out by a balance and the dates have to be in order.
fn check_scan(rows: &[Row], mended: &[String]) -> Result<String> {
    let trouble = |why: String| {
        Err(Error::Validation(format!(
            "{why}, so the scan cannot be trusted. Download the statement from the bank instead, or scan it again more sharply"
        )))
    };
    if let Some(row) = rows.iter().find(|row| row.balance.is_none()) {
        return trouble(format!("The line of {} has no readable balance", row.date));
    }
    let dates: Vec<_> = rows.iter().filter_map(|row| bank_date(&row.date)).collect();
    let newest_first = dates.first() > dates.last();
    let mixed = dates.windows(2).find(|pair| {
        if newest_first {
            pair[0] < pair[1]
        } else {
            pair[0] > pair[1]
        }
    });
    if let Some(pair) = mixed {
        return trouble(format!(
            "The dates {} and {} are out of order",
            pair[0], pair[1]
        ));
    }
    // Nothing comes before the oldest line to check it against.
    let first = if newest_first {
        rows.last()
    } else {
        rows.first()
    };
    let mut note = "Read from a scan. The balances bear out the amounts".to_owned();
    if let Some(row) = first.filter(|row| row.amount != 0) {
        note += &format!(
            ", except the first one, {} on {}. Check it against the paper",
            crate::format_amount(row.amount.into()),
            row.date
        );
    }
    if !mended.is_empty() {
        note += &format!(
            ". Figures that were not clear were worked out from the balances around them on {}",
            mended.join(", ")
        );
    }
    note += ". Look over the descriptions, which nothing bears out";
    Ok(note)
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

/// Read a statement in a PDF file, a scan or a photo.
pub fn statement(bytes: &[u8], password: &str) -> Result<Transactions> {
    let mut lines = if is_pdf(bytes) {
        lines(letters(bytes, password)?)
    } else {
        Vec::new()
    };
    let scanned = lines.is_empty();
    if scanned {
        lines = scanned_lines(crate::ocr::read(bytes, password)?);
    }
    if lines.is_empty() {
        return Err(Error::Validation("The file has no text to read".into()));
    }
    let mut rows = read_rows(&lines)?;
    let mended = if scanned {
        repair(&mut rows)
    } else {
        Vec::new()
    };
    check(&rows).map_err(|date| {
        Error::Validation(format!(
            "The balances do not follow from the amounts around {date}, so it was not read right. Download the statement as CSV or Excel instead"
        ))
    })?;
    Ok(Transactions {
        csv: as_csv(&rows)?,
        scanned: scanned.then(|| check_scan(&rows, &mended)).transpose()?,
    })
}

/// The text of a PDF file or picture line by line, and whether it was read
/// from a picture.
pub(crate) fn text_lines(bytes: &[u8], password: &str) -> Result<(Vec<TextLine>, bool)> {
    let mut found = if is_pdf(bytes) {
        lines(letters(bytes, password)?)
    } else {
        Vec::new()
    };
    let scanned = found.is_empty();
    if scanned {
        found = scanned_lines(crate::ocr::read(bytes, password)?);
    }
    if found.is_empty() {
        return Err(Error::Validation("The file has no text to read".into()));
    }
    let lines = found.iter().map(|line| TextLine {
        page: line.page,
        phrases: phrases(line)
            .into_iter()
            .map(|piece| Phrase {
                left: piece.left,
                right: piece.right,
                text: piece.text,
            })
            .collect(),
    });
    Ok((lines.collect(), scanned))
}

fn read_rows(lines: &[Line]) -> Result<Vec<Row>> {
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
            "No headings found in the file. The statement needs columns for the date, the description and the amount, or withdrawals and deposits".into(),
        ));
    }
    if let Some(row) = rows.iter().find(|row| !row.complete) {
        return Err(Error::Validation(format!(
            "The year of the date {} was not found. Download the statement as CSV or Excel instead",
            row.date
        )));
    }
    Ok(rows)
}

fn as_csv(rows: &[Row]) -> Result<Vec<u8>> {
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
pub(crate) mod tests {
    use super::*;

    /// A page with texts at places, as small as a PDF file can be.
    pub(crate) fn page(texts: &[(i32, i32, &str)]) -> Vec<u8> {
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
        let text = String::from_utf8(statement(&page(&texts), "").unwrap().csv).unwrap();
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
        let error = statement(&page(&texts), "").err().unwrap().to_string();
        assert!(error.contains("2026-04-05"), "{error}");
        assert!(statement(&page(&[(40, 700, "Hello")]), "").is_err());
        assert!(statement(b"%PDF-1.4 broken", "").is_err());
    }

    #[test]
    fn a_scan_is_only_taken_when_the_balances_agree() {
        let mut texts = TOP.to_vec();
        texts.extend([
            (40, 620, "02/04/2026"),
            (100, 620, "UPI ASHA TRADERS RENT"),
            (384, 620, "1,500.00"),
            (468, 620, "11,500.00"),
            (40, 590, "05/04/2026"),
            (100, 590, "CHQ PAID 000123"),
            (310, 590, "700.00"),
            (468, 590, "10,800.00"),
        ]);
        // The same page read as a picture.
        let words = match crate::ocr::read(&page(&texts), "") {
            Ok(words) => words,
            Err(e) => {
                assert!(e.to_string().contains("Windows"), "{e}");
                return;
            }
        };
        let rows = read_rows(&scanned_lines(words)).unwrap();
        check(&rows).unwrap();
        let text = String::from_utf8(as_csv(&rows).unwrap()).unwrap();
        assert!(
            text.contains("RENT,0.00,1500.00,11500.00") && text.contains(",700.00,0.00,10800.00"),
            "{text}"
        );
        assert!(check_scan(&rows, &[])
            .unwrap()
            .contains("1500.00 on 2026-04-02"));
    }

    #[test]
    fn words_of_a_scan_are_put_together() {
        assert_eq!(mend("1,5O0.0O"), "1,500.00");
        assert_eq!(mend("11,500,00"), "11,500.00");
        assert_eq!(mend("1,5oo.oo"), "1,500.00");
        assert_eq!(mend("1,500"), "1,500");
        assert_eq!(mend("HDFC0001234"), "HDFC0001234");
        assert_eq!(mend("lOl"), "lOl");
        let word = |left: f64, top: f64, width: f64, text: &str| Word {
            text: text.into(),
            left,
            top,
            width,
            height: 20.0,
        };
        let lines = scanned_lines(vec![vec![
            word(500.0, 101.0, 60.0, "500.00"),
            word(100.0, 100.0, 40.0, "Rent"),
            word(480.0, 103.0, 18.0, "1,"),
            word(100.0, 140.0, 40.0, "Next"),
        ]]);
        let texts: Vec<Vec<&str>> = lines
            .iter()
            .map(|line| line.words.iter().map(|w| w.text.as_str()).collect())
            .collect();
        assert_eq!(texts, [vec!["Rent", "1,500.00"], vec!["Next"]]);
        let row = |date: &str, amount, balance| Row {
            date: date.into(),
            complete: true,
            amount,
            balance,
            ..Row::default()
        };
        let trusted = |rows: &[Row]| check_scan(rows, &[]).map_err(|e| e.to_string());
        assert!(trusted(&[row("2026-04-02", 5, None)])
            .unwrap_err()
            .contains("no readable balance"));
        assert!(trusted(&[
            row("2026-04-02", 5, Some(5)),
            row("2026-04-22", 5, Some(10)),
            row("2026-04-04", 5, Some(15)),
        ])
        .unwrap_err()
        .contains("out of order"));
        // A wrong balance and a missing amount, among right ones.
        let right = [
            (5, 105),
            (20, 125),
            (-10, 115),
            (7, 122),
            (8, 130),
            (-30, 100),
        ];
        let read = |wrong: &[(usize, i64, Option<i64>)], newest_first: bool| {
            let mut rows: Vec<Row> = (1..)
                .zip(right)
                .map(|(day, (amount, balance))| {
                    row(&format!("2026-04-0{day}"), amount, Some(balance))
                })
                .collect();
            for (at, amount, balance) in wrong {
                (rows[*at].amount, rows[*at].balance) = (*amount, *balance);
            }
            if newest_first {
                rows.reverse();
            }
            let mended = repair(&mut rows);
            if newest_first {
                rows.reverse();
            }
            let same = rows.iter().zip(right).all(|(row, (amount, balance))| {
                row.amount == amount && row.balance == Some(balance)
            });
            (same, mended)
        };
        for newest_first in [false, true] {
            let wrong = [(1, 20, Some(925)), (4, 0, Some(130))];
            let (same, mended) = read(&wrong, newest_first);
            assert!(same);
            assert_eq!(mended, ["2026-04-02", "2026-04-05"]);
            assert_eq!(read(&[], newest_first), (true, Vec::new()));
            // Nothing bears out what is next to another mistake or at the end.
            assert!(!read(&[(2, 0, None)], newest_first).0);
            assert!(!read(&[(5, 30, Some(100))], newest_first).0);
        }
    }
}
