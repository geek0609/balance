//! Keep, sort and choose rows and columns of any report.
use super::{Cell, ColumnKind, ReportTable, Row, RowStyle};
use crate::{Error, Result};
use std::cmp::Ordering;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Shape {
    /// "Debit > 1000", "Party ~ traders", or words that any cell may have.
    pub conditions: Vec<String>,
    /// A column, with "-" in front for the largest first.
    pub sort: Option<String>,
    /// Columns to show, separated by commas.
    pub columns: Option<String>,
}

impl Shape {
    pub fn is_empty(&self) -> bool {
        self.conditions.is_empty() && self.sort.is_none() && self.columns.is_none()
    }
}

fn plain(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// A number in the unit the column keeps.
fn number(text: &str, kind: ColumnKind) -> Result<i128> {
    let bad = || Error::Validation(format!("\"{text}\" is not a number"));
    let digits = match kind {
        ColumnKind::Money => 2,
        ColumnKind::Quantity | ColumnKind::Percent => 3,
        _ => 0,
    };
    let clean = text.replace([',', '%'], "");
    let (minus, clean) = match clean.trim().strip_prefix('-') {
        Some(rest) => (true, rest.to_owned()),
        None => (false, clean.trim().to_owned()),
    };
    let (whole, part) = clean.split_once('.').unwrap_or((&clean, ""));
    if whole.is_empty() && part.is_empty() || part.len() > digits {
        return Err(bad());
    }
    let all = format!("{whole}{part:0<digits$}");
    if !all.bytes().all(|b| b.is_ascii_digit()) {
        return Err(bad());
    }
    let value: i128 = all.parse().map_err(|_| bad())?;
    Ok(if minus { -value } else { value })
}

enum Test {
    Anywhere(String),
    Column(usize, &'static str, String, Option<i128>),
}

impl ReportTable {
    fn column_named(&self, name: &str) -> Result<usize> {
        let wanted = plain(name);
        let names: Vec<String> = self.columns.iter().map(|c| plain(&c.name)).collect();
        if let Some(at) = names.iter().position(|name| *name == wanted) {
            return Ok(at);
        }
        let near: Vec<usize> = (0..names.len())
            .filter(|at| !wanted.is_empty() && names[*at].contains(&wanted))
            .collect();
        match near.as_slice() {
            [one] => Ok(*one),
            _ => {
                let all: Vec<&str> = self.columns.iter().map(|c| c.name.as_str()).collect();
                Err(Error::Validation(format!(
                    "There is no one column \"{}\". Use one of: {}",
                    name.trim(),
                    all.join(", ")
                )))
            }
        }
    }

    fn test(&self, text: &str) -> Result<Test> {
        let found = text
            .char_indices()
            .find(|(_, c)| matches!(c, '<' | '>' | '=' | '!' | '~'));
        let Some((at, _)) = found else {
            return Ok(Test::Anywhere(text.trim().to_lowercase()));
        };
        let operator = ["<=", ">=", "!=", "<", ">", "=", "~"]
            .into_iter()
            .find(|operator| text[at..].starts_with(operator))
            .ok_or_else(|| Error::Validation(format!("Cannot read the condition \"{text}\"")))?;
        let column = self.column_named(&text[..at])?;
        let value = text[at + operator.len()..].trim();
        let kind = self.columns[column].kind;
        let numeric = !matches!(kind, ColumnKind::Text | ColumnKind::Date);
        let value_number = (numeric && operator != "~" && !value.is_empty())
            .then(|| number(value, kind))
            .transpose()?;
        let value = match kind {
            ColumnKind::Date if operator != "~" && !value.is_empty() => crate::cli::date(value)?,
            _ => value.to_lowercase(),
        };
        Ok(Test::Column(column, operator, value, value_number))
    }

    fn passes(&self, row: &Row, test: &Test) -> bool {
        match test {
            Test::Anywhere(words) => (0..self.columns.len())
                .any(|at| self.cell_text(row, at).to_lowercase().contains(words)),
            Test::Column(at, "~", value, _) => {
                self.cell_text(row, *at).to_lowercase().contains(value)
            }
            Test::Column(at, operator, value, number) => {
                let order = match (&row.cells[*at], number) {
                    (Cell::Empty, _) if value.is_empty() => Ordering::Equal,
                    (Cell::Empty, _) => return *operator == "!=",
                    (Cell::Number(n), Some(number)) => n.cmp(number),
                    _ => self.cell_text(row, *at).to_lowercase().cmp(value),
                };
                match *operator {
                    "=" => order.is_eq(),
                    "!=" => order.is_ne(),
                    "<" => order.is_lt(),
                    ">" => order.is_gt(),
                    "<=" => order.is_le(),
                    _ => order.is_ge(),
                }
            }
        }
    }

    /// Filtered or sorted rows stand on their own, without group headings.
    /// Columns that the report itself adds up are added up again.
    pub fn shape(&mut self, shape: &Shape) -> Result<()> {
        let tests = shape
            .conditions
            .iter()
            .map(|text| self.test(text))
            .collect::<Result<Vec<_>>>()?;
        if !tests.is_empty() || shape.sort.is_some() {
            let plain_rows = self.rows.iter().any(|row| row.style == RowStyle::Normal);
            let (totals, mut rows): (Vec<Row>, Vec<Row>) = std::mem::take(&mut self.rows)
                .into_iter()
                .partition(|row| row.style == RowStyle::Total);
            rows.retain(|row| !plain_rows || row.style == RowStyle::Normal);
            let sum = |rows: &[Row], at: usize| -> i128 {
                rows.iter()
                    .map(|row| match row.cells[at] {
                        Cell::Number(n) => n,
                        _ => 0,
                    })
                    .sum()
            };
            let added: Vec<usize> = (0..self.columns.len())
                .filter(|at| {
                    let whole = Cell::Number(sum(&rows, *at));
                    matches!(
                        self.columns[*at].kind,
                        ColumnKind::Money | ColumnKind::Quantity
                    ) && totals.iter().any(|total| total.cells[*at] == whole)
                })
                .collect();
            let before = rows.len();
            rows.retain(|row| tests.iter().all(|test| self.passes(row, test)));
            if let Some(sort) = &shape.sort {
                let (down, name) = match sort.trim().strip_prefix('-') {
                    Some(name) => (true, name),
                    None => (false, sort.trim()),
                };
                let at = self.column_named(name)?;
                rows.sort_by(|a, b| {
                    let order = match (&a.cells[at], &b.cells[at]) {
                        (Cell::Empty, Cell::Empty) => return Ordering::Equal,
                        (Cell::Empty, _) => return Ordering::Greater,
                        (_, Cell::Empty) => return Ordering::Less,
                        (Cell::Number(a), Cell::Number(b)) => a.cmp(b),
                        (Cell::Text(a), Cell::Text(b)) => a.to_lowercase().cmp(&b.to_lowercase()),
                        (Cell::Number(_), Cell::Text(_)) => Ordering::Less,
                        (Cell::Text(_), Cell::Number(_)) => Ordering::Greater,
                    };
                    if down {
                        order.reverse()
                    } else {
                        order
                    }
                });
            }
            for row in &mut rows {
                row.indent = 0;
            }
            if !added.is_empty() {
                let mut cells = vec![Cell::Empty; self.columns.len()];
                for at in &added {
                    cells[*at] = Cell::Number(sum(&rows, *at));
                }
                if let Some(at) = self.columns.iter().position(|c| c.kind == ColumnKind::Text) {
                    cells[at] = "Total".into();
                }
                rows.push(Row {
                    cells,
                    indent: 0,
                    style: RowStyle::Total,
                    key: None,
                });
            }
            if !tests.is_empty() {
                let kept = rows.iter().filter(|r| r.style != RowStyle::Total).count();
                self.notes.insert(
                    0,
                    format!(
                        "{kept} of {before} rows, where {}.",
                        shape.conditions.join(" and ")
                    ),
                );
            }
            self.rows = rows;
        }
        if let Some(names) = &shape.columns {
            let chosen = names
                .split(',')
                .map(|name| self.column_named(name))
                .collect::<Result<Vec<_>>>()?;
            self.columns = chosen.iter().map(|at| self.columns[*at].clone()).collect();
            for row in &mut self.rows {
                row.cells = chosen.iter().map(|at| row.cells[*at].clone()).collect();
            }
        }
        Ok(())
    }
}
