//! Rows of cells from an Excel workbook or a delimited text file.
use crate::{Error, Result};
use calamine::{Data, Reader};
use std::io::Cursor;

/// Cells as text, with dates written as 2026-04-01. Empty rows are kept, so
/// that a row can be named by its number.
pub fn read_rows(bytes: &[u8]) -> Result<Vec<Vec<String>>> {
    if is_workbook(bytes) {
        return workbook(bytes);
    }
    let text = decode(bytes);
    let delimiter = [b',', b'\t', b';', b'|']
        .into_iter()
        .max_by_key(|d| text.bytes().filter(|b| b == d).count())
        .unwrap_or(b',');
    let mut reader = csv::ReaderBuilder::new()
        .has_headers(false)
        .flexible(true)
        .delimiter(delimiter)
        .from_reader(text.as_bytes());
    let mut rows = Vec::new();
    let (mut line, mut seen) = (0, 0);
    for record in reader.records() {
        let record = record.map_err(|e| Error::Validation(format!("Cannot read the file: {e}")))?;
        // The reader passes over empty lines, and gives the place before them.
        let place = record.position().map_or(0, |p| p.byte() as usize);
        let blank = text.as_bytes()[place..]
            .iter()
            .take_while(|b| matches!(b, b'\r' | b'\n'))
            .count();
        let start = place + blank;
        line += text.as_bytes()[seen..start]
            .iter()
            .filter(|b| **b == b'\n')
            .count();
        seen = start;
        rows.resize(rows.len().max(line), Vec::new());
        rows.push(record.iter().map(|cell| cell.trim().to_owned()).collect());
    }
    Ok(rows)
}

/// Whether the bytes are an Excel file, new or old.
pub fn is_workbook(bytes: &[u8]) -> bool {
    bytes.starts_with(b"PK\x03\x04") || bytes.starts_with(&[0xD0, 0xCF, 0x11, 0xE0])
}

fn decode(bytes: &[u8]) -> String {
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    if let Some(wide) = bytes.strip_prefix(b"\xFF\xFE") {
        let units: Vec<u16> = wide
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    String::from_utf8_lossy(bytes).into_owned()
}

fn workbook(bytes: &[u8]) -> Result<Vec<Vec<String>>> {
    let fail = |e: calamine::Error| {
        Error::Validation(format!(
            "Cannot read the workbook: {e}. If it has a password, save a copy without one"
        ))
    };
    let mut book = calamine::open_workbook_auto_from_rs(Cursor::new(bytes)).map_err(fail)?;
    // The first sheet with anything on it.
    for name in book.sheet_names() {
        let range = book.worksheet_range(&name).map_err(fail)?;
        if range.is_empty() {
            continue;
        }
        let (top, left) = range.start().unwrap_or_default();
        let mut rows = vec![Vec::new(); top as usize];
        rows.extend(range.rows().map(|row| {
            std::iter::repeat_n(String::new(), left as usize)
                .chain(row.iter().map(cell))
                .collect()
        }));
        return Ok(rows);
    }
    Err(Error::Validation("The workbook is empty".into()))
}

fn cell(data: &Data) -> String {
    match data {
        Data::String(text) => text.trim().to_owned(),
        Data::Int(number) => number.to_string(),
        Data::Float(number) => plain_number(*number),
        Data::Bool(yes) => if *yes { "yes" } else { "no" }.into(),
        Data::DateTime(moment) if moment.is_datetime() => moment
            .as_datetime()
            .map_or_else(String::new, |at| at.date().to_string()),
        Data::DateTimeIso(text) => text.chars().take(10).collect(),
        other => other.to_string().trim().to_owned(),
    }
}

/// Without the noise of binary fractions, and without an exponent.
fn plain_number(number: f64) -> String {
    let text = format!("{number:.6}");
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

/// A workbook as delimited text, for readers of that. Other files stay as they
/// are.
pub(crate) fn as_text(bytes: &[u8]) -> Result<std::borrow::Cow<'_, [u8]>> {
    if !is_workbook(bytes) {
        return Ok(bytes.into());
    }
    let mut writer = csv::WriterBuilder::new()
        .flexible(true)
        .from_writer(Vec::new());
    for row in workbook(bytes)? {
        writer
            .write_record(&row)
            .map_err(|e| Error::Validation(format!("Cannot read the workbook: {e}")))?;
    }
    writer
        .into_inner()
        .map(Into::into)
        .map_err(|e| Error::Validation(format!("Cannot read the workbook: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workbooks_and_text_give_the_same_rows() {
        let mut book = rust_xlsxwriter::Workbook::new();
        let sheet = book.add_worksheet();
        let day = rust_xlsxwriter::Format::new().set_num_format("dd-mm-yyyy");
        sheet.write(1, 0, "Date").unwrap();
        sheet.write(1, 1, "Amount").unwrap();
        let date = rust_xlsxwriter::ExcelDateTime::parse_from_str("2026-04-05").unwrap();
        sheet.write_with_format(2, 0, &date, &day).unwrap();
        sheet.write(2, 1, 1234.1).unwrap();
        let bytes = book.save_to_buffer().unwrap();
        let rows = read_rows(&bytes).unwrap();
        assert_eq!(rows[1], ["Date", "Amount"]);
        assert_eq!(rows[2], ["2026-04-05", "1234.1"]);
        let text = read_rows(b"\nDate;Amount\n2026-04-05;1234.1\n").unwrap();
        assert_eq!(text, rows);
        assert_eq!(plain_number(100200300400.0), "100200300400");
        assert_eq!(plain_number(0.1 + 0.2), "0.3");
    }
}
