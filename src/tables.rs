//! A small report model shared by on-screen tables and Excel, CSV and
//! printable HTML exports, so every report looks and exports the same way.
use crate::{Error, Result};

mod shape;
use rust_xlsxwriter::{Format, FormatAlign, FormatBorder, Workbook};
pub use shape::Shape;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColumnKind {
    Text,
    Date,
    /// Hundredths.
    Money,
    /// Thousandths.
    Quantity,
    /// Thousandths of a percent.
    Percent,
    Count,
}

#[derive(Debug, Clone)]
pub struct Column {
    pub name: String,
    pub kind: ColumnKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cell {
    Empty,
    Text(String),
    /// Interpreted using the column's kind.
    Number(i128),
}

impl From<&str> for Cell {
    fn from(value: &str) -> Self {
        if value.is_empty() {
            Self::Empty
        } else {
            Self::Text(value.to_owned())
        }
    }
}
impl From<String> for Cell {
    fn from(value: String) -> Self {
        if value.is_empty() {
            Self::Empty
        } else {
            Self::Text(value)
        }
    }
}
impl From<i64> for Cell {
    fn from(value: i64) -> Self {
        Self::Number(value.into())
    }
}
impl From<i128> for Cell {
    fn from(value: i128) -> Self {
        Self::Number(value)
    }
}
impl From<usize> for Cell {
    fn from(value: usize) -> Self {
        Self::Number(value as i128)
    }
}
impl<T: Into<Cell>> From<Option<T>> for Cell {
    fn from(value: Option<T>) -> Self {
        value.map_or(Self::Empty, Into::into)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RowStyle {
    #[default]
    Normal,
    /// A heading or group row.
    Group,
    Total,
}

#[derive(Debug, Clone)]
pub struct Row {
    pub cells: Vec<Cell>,
    pub indent: u8,
    pub style: RowStyle,
    /// Meaning is defined by the report, for example a ledger or voucher id.
    pub key: Option<i64>,
}

#[derive(Debug, Clone, Default)]
pub struct ReportTable {
    pub title: String,
    pub company: String,
    /// Period, filters or other context shown under the title.
    pub subtitle: String,
    pub columns: Vec<Column>,
    pub rows: Vec<Row>,
    pub notes: Vec<String>,
    /// Group digits as lakh and crore.
    pub indian_digits: bool,
}

impl ReportTable {
    pub fn new(title: &str, company: &str, subtitle: &str, columns: &[(&str, ColumnKind)]) -> Self {
        Self {
            title: title.into(),
            company: company.into(),
            subtitle: subtitle.into(),
            columns: columns
                .iter()
                .map(|(name, kind)| Column {
                    name: (*name).into(),
                    kind: *kind,
                })
                .collect(),
            rows: Vec::new(),
            notes: Vec::new(),
            indian_digits: true,
        }
    }
    pub fn push(&mut self, cells: Vec<Cell>) -> &mut Row {
        self.push_styled(cells, RowStyle::Normal, 0, None)
    }
    pub fn push_styled(
        &mut self,
        cells: Vec<Cell>,
        style: RowStyle,
        indent: u8,
        key: Option<i64>,
    ) -> &mut Row {
        debug_assert_eq!(cells.len(), self.columns.len());
        self.rows.push(Row {
            cells,
            indent,
            style,
            key,
        });
        self.rows.last_mut().expect("row was just added")
    }
    pub fn cell_text(&self, row: &Row, column: usize) -> String {
        match (&row.cells[column], self.columns[column].kind) {
            (Cell::Empty, _) => String::new(),
            (Cell::Text(text), _) => text.clone(),
            (Cell::Number(n), ColumnKind::Money) => grouped(*n, 2, self.indian_digits),
            (Cell::Number(n), ColumnKind::Quantity) => {
                trim_zeros(grouped(*n, 3, self.indian_digits))
            }
            (Cell::Number(n), ColumnKind::Percent) => {
                format!("{}%", trim_zeros(grouped(*n, 3, false)))
            }
            (Cell::Number(n), _) => n.to_string(),
        }
    }

    /// Rows as objects keyed by column name. Amounts and quantities are exact
    /// decimal strings.
    pub fn to_json(&self) -> serde_json::Value {
        use serde_json::{json, Map, Value};
        let keys: Vec<String> = self
            .columns
            .iter()
            .map(|column| column.name.to_lowercase().replace([' ', '-', '/'], "_"))
            .collect();
        let rows: Vec<Value> = self
            .rows
            .iter()
            .map(|row| {
                let mut object = Map::new();
                for ((key, column), cell) in keys.iter().zip(&self.columns).zip(&row.cells) {
                    let value = match (cell, column.kind) {
                        (Cell::Empty, _) => Value::Null,
                        (Cell::Text(text), _) => json!(text),
                        (Cell::Number(n), ColumnKind::Count) => json!(*n as i64),
                        (Cell::Number(n), ColumnKind::Money) => json!(plain(*n, 2)),
                        (Cell::Number(n), _) => json!(trim_zeros(plain(*n, 3))),
                    };
                    object.insert(key.clone(), value);
                }
                if let Some(id) = row.key {
                    object.insert("id".into(), json!(id));
                }
                if row.indent > 0 {
                    object.insert("level".into(), json!(row.indent));
                }
                match row.style {
                    RowStyle::Normal => {}
                    RowStyle::Group => {
                        object.insert("row".into(), json!("group"));
                    }
                    RowStyle::Total => {
                        object.insert("row".into(), json!("total"));
                    }
                }
                Value::Object(object)
            })
            .collect();
        json!({
            "title": self.title,
            "company": self.company,
            "subtitle": self.subtitle,
            "rows": rows,
            "notes": self.notes,
        })
    }
    /// Aligned plain text for a terminal.
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        for heading in [&self.company, &self.title, &self.subtitle] {
            if !heading.is_empty() {
                out += heading;
                out.push('\n');
            }
        }
        let cells: Vec<Vec<String>> = self
            .rows
            .iter()
            .map(|row| {
                (0..self.columns.len())
                    .map(|i| {
                        let pad = if i == 0 {
                            usize::from(row.indent) * 2
                        } else {
                            0
                        };
                        " ".repeat(pad) + &self.cell_text(row, i).replace(['\n', '\r'], " ")
                    })
                    .collect()
            })
            .collect();
        let widths: Vec<usize> = self
            .columns
            .iter()
            .enumerate()
            .map(|(i, column)| {
                cells
                    .iter()
                    .map(|row| row[i].chars().count())
                    .fold(column.name.chars().count(), usize::max)
            })
            .collect();
        let mut line = |values: Vec<&str>| {
            let mut text = String::new();
            for (i, value) in values.into_iter().enumerate() {
                let pad = " ".repeat(widths[i] - value.chars().count());
                if i > 0 {
                    text += "  ";
                }
                if matches!(self.columns[i].kind, ColumnKind::Text | ColumnKind::Date) {
                    text += value;
                    text += &pad;
                } else {
                    text += &pad;
                    text += value;
                }
            }
            out += text.trim_end();
            out.push('\n');
        };
        line(self.columns.iter().map(|c| c.name.as_str()).collect());
        let rules: Vec<String> = widths.iter().map(|w| "-".repeat(*w)).collect();
        line(rules.iter().map(String::as_str).collect());
        for row in &cells {
            line(row.iter().map(String::as_str).collect());
        }
        for note in &self.notes {
            out += note;
            out.push('\n');
        }
        out
    }
    pub fn to_csv(&self) -> Result<Vec<u8>> {
        let fail = |e: csv::Error| Error::Validation(format!("Cannot prepare CSV: {e}"));
        let mut csv = csv::WriterBuilder::new()
            .flexible(true)
            .from_writer(Vec::new());
        for line in [&self.company, &self.title, &self.subtitle] {
            if !line.is_empty() {
                csv.write_record([safe_text(line)]).map_err(fail)?;
            }
        }
        csv.write_record(self.columns.iter().map(|c| c.name.as_str()))
            .map_err(fail)?;
        for row in &self.rows {
            let cells =
                row.cells
                    .iter()
                    .enumerate()
                    .map(|(i, cell)| match (cell, self.columns[i].kind) {
                        (Cell::Empty, _) => String::new(),
                        (Cell::Text(text), _) => safe_text(text),
                        (Cell::Number(n), ColumnKind::Money) => plain(*n, 2),
                        (Cell::Number(n), ColumnKind::Quantity | ColumnKind::Percent) => {
                            plain(*n, 3)
                        }
                        (Cell::Number(n), _) => n.to_string(),
                    });
            csv.write_record(cells).map_err(fail)?;
        }
        csv.into_inner()
            .map_err(|e| Error::Validation(format!("Cannot prepare CSV: {e}")))
    }

    pub fn to_xlsx(&self) -> Result<Vec<u8>> {
        to_xlsx(std::slice::from_ref(self))
    }

    /// A self-contained page intended for the browser's print dialog.
    pub fn to_html(&self) -> String {
        let mut out = String::from("<!doctype html><html><head><meta charset=\"utf-8\"><title>");
        out.push_str(&escape(&self.title));
        out.push_str("</title><style>@page{size:A4;margin:14mm}body{font:12px 'Segoe UI',Arial,sans-serif;color:#182430}h1{font-size:18px;margin:0}h2{font-size:15px;margin:2px 0}p{margin:2px 0 12px;color:#445}table{border-collapse:collapse;width:100%}th{border-top:1px solid #333;border-bottom:1px solid #333;text-align:left;padding:4px 6px}td{padding:3px 6px;vertical-align:top}.n{text-align:right;font-variant-numeric:tabular-nums;white-space:nowrap}.g td{font-weight:600}.t td{font-weight:700;border-top:1px solid #333;border-bottom:1px solid #333}tr{break-inside:avoid}thead{display:table-header-group}</style></head><body>");
        out.push_str(&format!(
            "<h1>{}</h1><h2>{}</h2><p>{}</p><table><thead><tr>",
            escape(&self.company),
            escape(&self.title),
            escape(&self.subtitle)
        ));
        let numeric = |kind| !matches!(kind, ColumnKind::Text | ColumnKind::Date);
        for column in &self.columns {
            out.push_str(&format!(
                "<th{}>{}</th>",
                if numeric(column.kind) {
                    " class=\"n\""
                } else {
                    ""
                },
                escape(&column.name)
            ));
        }
        out.push_str("</tr></thead><tbody>");
        for row in &self.rows {
            out.push_str(match row.style {
                RowStyle::Normal => "<tr>",
                RowStyle::Group => "<tr class=\"g\">",
                RowStyle::Total => "<tr class=\"t\">",
            });
            for (i, column) in self.columns.iter().enumerate() {
                let text = escape(&self.cell_text(row, i));
                if numeric(column.kind) {
                    out.push_str(&format!("<td class=\"n\">{text}</td>"));
                } else if i == 0 && row.indent > 0 {
                    out.push_str(&format!(
                        "<td style=\"padding-left:{}px\">{text}</td>",
                        6 + 16 * u32::from(row.indent)
                    ));
                } else {
                    out.push_str(&format!("<td>{text}</td>"));
                }
            }
            out.push_str("</tr>");
        }
        out.push_str("</tbody></table>");
        for note in &self.notes {
            out.push_str(&format!("<p>{}</p>", escape(note)));
        }
        out.push_str("</body></html>");
        out
    }

    /// Write by file extension: xlsx, csv or html. The file must not exist.
    pub fn save(&self, path: impl AsRef<Path>) -> Result<()> {
        let path = path.as_ref();
        let extension = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let bytes = match extension.as_str() {
            "xlsx" => self.to_xlsx()?,
            "csv" => self.to_csv()?,
            "html" | "htm" => self.to_html().into_bytes(),
            "pdf" => crate::printing::pdf(&self.to_html())?,
            _ => {
                return Err(Error::Validation(
                    "Save reports as .xlsx, .csv, .pdf or .html".into(),
                ))
            }
        };
        write_new(path, &bytes)
    }
}

/// One workbook with a sheet per table.
pub fn to_xlsx(tables: &[ReportTable]) -> Result<Vec<u8>> {
    let fail =
        |e: rust_xlsxwriter::XlsxError| Error::Validation(format!("Cannot prepare workbook: {e}"));
    let mut book = Workbook::new();
    let mut names = std::collections::HashSet::new();
    for table in tables {
        let sheet = book.add_worksheet();
        let base: String = table
            .title
            .chars()
            .filter(|c| !"[]:*?/\\'".contains(*c))
            .take(26)
            .collect();
        let base = if base.trim().is_empty() {
            "Report".to_owned()
        } else {
            base.trim().to_owned()
        };
        let mut name = base.clone();
        let mut n = 2;
        while !names.insert(name.to_lowercase()) {
            name = format!("{base} {n}");
            n += 1;
        }
        sheet.set_name(&name).map_err(fail)?;
        let strong = Format::new().set_bold();
        sheet
            .write_string_with_format(0, 0, &table.company, &strong.clone().set_font_size(14))
            .map_err(fail)?;
        sheet
            .write_string_with_format(1, 0, &table.title, &strong)
            .map_err(fail)?;
        sheet.write_string(2, 0, &table.subtitle).map_err(fail)?;
        let header = Format::new()
            .set_bold()
            .set_border_bottom(FormatBorder::Thin)
            .set_border_top(FormatBorder::Thin);
        for (i, column) in table.columns.iter().enumerate() {
            let col = i as u16;
            let numeric = !matches!(column.kind, ColumnKind::Text | ColumnKind::Date);
            let format = if numeric {
                header.clone().set_align(FormatAlign::Right)
            } else {
                header.clone()
            };
            sheet
                .write_string_with_format(4, col, &column.name, &format)
                .map_err(fail)?;
            let width = table
                .rows
                .iter()
                .take(500)
                .map(|r| table.cell_text(r, i).chars().count() + usize::from(r.indent) * 2)
                .max()
                .unwrap_or(0)
                .max(column.name.chars().count());
            sheet
                .set_column_width(col, (width as f64 + 2.0).clamp(9.0, 60.0))
                .map_err(fail)?;
        }
        sheet.set_freeze_panes(5, 0).map_err(fail)?;
        for (r, row) in table.rows.iter().enumerate() {
            let line = 5 + r as u32;
            for (i, cell) in row.cells.iter().enumerate() {
                let mut format = Format::new();
                if row.style != RowStyle::Normal {
                    format = format.set_bold();
                }
                if row.style == RowStyle::Total {
                    format = format
                        .set_border_top(FormatBorder::Thin)
                        .set_border_bottom(FormatBorder::Thin);
                }
                if i == 0 && row.indent > 0 {
                    format = format.set_indent(row.indent);
                }
                let kind = table.columns[i].kind;
                match cell {
                    Cell::Empty => {
                        if row.style == RowStyle::Total {
                            sheet.write_blank(line, i as u16, &format).map_err(fail)?;
                        }
                    }
                    Cell::Text(text) => {
                        sheet
                            .write_string_with_format(line, i as u16, text, &format)
                            .map_err(fail)?;
                    }
                    Cell::Number(n) => {
                        let (scale, pattern) = match kind {
                            ColumnKind::Money => (100.0, "#,##0.00"),
                            ColumnKind::Quantity => (1000.0, "#,##0.###"),
                            ColumnKind::Percent => (100_000.0, "0.00%"),
                            _ => (1.0, "0"),
                        };
                        sheet
                            .write_number_with_format(
                                line,
                                i as u16,
                                *n as f64 / scale,
                                &format.set_num_format(pattern),
                            )
                            .map_err(fail)?;
                    }
                }
            }
        }
    }
    book.save_to_buffer().map_err(fail)
}

/// Create a file that does not exist yet.
pub fn write_new(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    if !path.is_absolute() {
        return Err(Error::Validation("Enter an absolute path".into()));
    }
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .and_then(|mut file| file.write_all(bytes).and_then(|_| file.flush()))
        .map_err(|e| Error::Validation(format!("Cannot write {}: {e}", path.display())))
}

fn safe_text(value: &str) -> String {
    if value.trim_start().starts_with(['=', '+', '-', '@']) || value.starts_with(char::is_control) {
        format!("'{value}")
    } else {
        value.to_owned()
    }
}

pub fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

pub(crate) fn plain(value: i128, places: usize) -> String {
    let digits = format!("{:0>width$}", value.unsigned_abs(), width = places + 1);
    let (whole, fraction) = digits.split_at(digits.len() - places);
    format!("{}{whole}.{fraction}", if value < 0 { "-" } else { "" })
}

fn trim_zeros(value: String) -> String {
    match value.split_once('.') {
        Some(_) => value.trim_end_matches('0').trim_end_matches('.').to_owned(),
        None => value,
    }
}

/// Format a scaled integer with digit grouping.
pub fn grouped(value: i128, places: usize, indian: bool) -> String {
    let text = plain(value, places);
    let (sign, text) = text
        .strip_prefix('-')
        .map_or(("", text.as_str()), |t| ("-", t));
    let (whole, fraction) = text.split_once('.').unwrap_or((text, ""));
    let mut out = String::new();
    let len = whole.len();
    for (i, digit) in whole.chars().enumerate() {
        let left = len - i;
        let comma = i > 0
            && if indian {
                left == 3 || (left > 3 && (left - 3) % 2 == 0)
            } else {
                left % 3 == 0
            };
        if comma {
            out.push(',');
        }
        out.push(digit);
    }
    format!(
        "{sign}{out}{}{fraction}",
        if fraction.is_empty() { "" } else { "." }
    )
}

/// Rupees in words, as printed on invoices and cheques.
pub fn rupees_in_words(hundredths: i128) -> String {
    const ONES: [&str; 20] = [
        "",
        "One",
        "Two",
        "Three",
        "Four",
        "Five",
        "Six",
        "Seven",
        "Eight",
        "Nine",
        "Ten",
        "Eleven",
        "Twelve",
        "Thirteen",
        "Fourteen",
        "Fifteen",
        "Sixteen",
        "Seventeen",
        "Eighteen",
        "Nineteen",
    ];
    const TENS: [&str; 10] = [
        "", "", "Twenty", "Thirty", "Forty", "Fifty", "Sixty", "Seventy", "Eighty", "Ninety",
    ];
    fn words(n: u128, out: &mut Vec<&'static str>) {
        for (size, name) in [
            (10_000_000_u128, "Crore"),
            (100_000, "Lakh"),
            (1_000, "Thousand"),
            (100, "Hundred"),
        ] {
            if n >= size {
                words(n / size, out);
                out.push(name);
                return words(n % size, out);
            }
        }
        if n >= 20 {
            out.push(TENS[(n / 10) as usize]);
            words(n % 10, out);
        } else if n > 0 {
            out.push(ONES[n as usize]);
        }
    }
    let magnitude = hundredths.unsigned_abs();
    let (rupees, paise) = (magnitude / 100, magnitude % 100);
    let mut parts = Vec::new();
    if hundredths < 0 {
        parts.push("Minus");
    }
    parts.push("Rupees");
    if rupees == 0 {
        parts.push("Zero");
    }
    words(rupees, &mut parts);
    if paise > 0 {
        parts.push("and");
        words(paise, &mut parts);
        parts.push("Paise");
    }
    parts.push("Only");
    parts.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_and_words_follow_indian_conventions() {
        assert_eq!(grouped(123_456_789_00, 2, true), "12,34,56,789.00");
        assert_eq!(grouped(-100_000_00, 2, true), "-1,00,000.00");
        assert_eq!(grouped(1_234_567, 0, false), "1,234,567");
        assert_eq!(grouped(5, 2, true), "0.05");
        assert_eq!(
            rupees_in_words(1_25_050_50),
            "Rupees One Lakh Twenty Five Thousand Fifty and Fifty Paise Only"
        );
        assert_eq!(rupees_in_words(0), "Rupees Zero Only");
    }

    #[test]
    fn exports_every_format_and_neutralises_formulas() {
        let mut table = ReportTable::new(
            "Sample",
            "A & B",
            "April",
            &[("Name", ColumnKind::Text), ("Amount", ColumnKind::Money)],
        );
        table.push(vec!["=1+1".into(), 12_345_i64.into()]);
        table.push_styled(
            vec!["Total".into(), 12_345_i64.into()],
            RowStyle::Total,
            0,
            None,
        );
        let csv = String::from_utf8(table.to_csv().unwrap()).unwrap();
        assert!(csv.contains("'=1+1,123.45"));
        assert!(table.to_html().contains("A &amp; B"));
        assert!(table.to_xlsx().unwrap().starts_with(b"PK"));
    }
}
