//! Finding companies, ledgers and other records by name or id.
use super::Context;
use crate::{masters::Master, Error, InvoiceKind, Result, VoucherKind};

fn listed(list: &[(i64, String)], name: &str) -> bool {
    let name = name.trim().to_lowercase();
    list.iter()
        .any(|(_, known)| known.trim().to_lowercase() == name)
}

/// Pick a record by exact name, by id, or fail with the closest names.
pub(crate) fn pick(what: &str, wanted: &str, list: &[(i64, String)]) -> Result<i64> {
    let wanted = wanted.trim();
    if let Some((id, _)) = list
        .iter()
        .find(|(_, name)| name.trim().to_lowercase() == wanted.to_lowercase())
    {
        return Ok(*id);
    }
    if let Some((id, _)) = wanted
        .trim_start_matches('#')
        .parse::<i64>()
        .ok()
        .and_then(|wanted| list.iter().find(|(id, _)| *id == wanted))
    {
        return Ok(*id);
    }
    let mut near: Vec<(usize, &str)> = list
        .iter()
        .map(|(_, name)| (distance(wanted, name), name.as_str()))
        .filter(|(score, name)| *score <= name.chars().count().max(4) / 2)
        .collect();
    near.sort();
    let names: Vec<&str> = near.into_iter().take(3).map(|(_, name)| name).collect();
    Err(Error::Validation(if names.is_empty() {
        format!("There is no {what} named \"{wanted}\"")
    } else {
        format!(
            "There is no {what} named \"{wanted}\". Did you mean {}?",
            names.join(", ")
        )
    }))
}

/// Edit distance, with names that contain the text counted as close.
fn distance(wanted: &str, name: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (
        wanted.to_lowercase().chars().collect(),
        name.to_lowercase().chars().collect(),
    );
    if a.len() > 2 && name.to_lowercase().contains(&wanted.to_lowercase()) {
        return 0;
    }
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.iter().enumerate() {
        let mut corner = row[0];
        row[0] = i + 1;
        for (j, y) in b.iter().enumerate() {
            let next = (corner + usize::from(x != y))
                .min(row[j] + 1)
                .min(row[j + 1] + 1);
            corner = row[j + 1];
            row[j + 1] = next;
        }
    }
    row[b.len()]
}

pub(crate) fn voucher_kind(name: &str) -> Result<VoucherKind> {
    use VoucherKind::*;
    Ok(
        match name.to_lowercase().replace(['-', '_'], " ").as_str() {
            "journal" => Journal,
            "payment" => Payment,
            "receipt" => Receipt,
            "contra" | "transfer" => Transfer,
            "sales" => Sales,
            "purchase" => Purchase,
            "credit note" => CreditNote,
            "debit note" => DebitNote,
            _ => {
                return Err(Error::Validation(format!(
                    "Unknown voucher type \"{name}\""
                )))
            }
        },
    )
}

pub(crate) fn invoice_kind(name: &str) -> InvoiceKind {
    if name == "purchase" {
        InvoiceKind::Purchase
    } else {
        InvoiceKind::Sale
    }
}

impl Context<'_> {
    pub fn company(&self) -> Result<i64> {
        let list: Vec<_> = self
            .store
            .companies()?
            .into_iter()
            .map(|c| (c.id, c.name))
            .collect();
        match (&self.company, list.as_slice()) {
            (Some(wanted), _) => pick("company", wanted, &list),
            (None, [only]) => Ok(only.0),
            (None, []) => Err(Error::Validation(
                "There are no companies yet. Use company create or tally migrate".into(),
            )),
            _ => Err(Error::Validation(format!(
                "Choose a company with --company: {}",
                list.iter()
                    .map(|(_, name)| name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ))),
        }
    }
    pub fn ledger_named(&self, company: i64, name: &str) -> Result<i64> {
        if let Some(id) = self.store.named("ledgers", company, name)? {
            return Ok(id);
        }
        let list: Vec<_> = self
            .store
            .ledgers(company)?
            .into_iter()
            .map(|l| (l.id, l.name))
            .collect();
        if !listed(&list, name) {
            if let Some(ledger) = self.store.by_alias(Master::Ledger, company, name)? {
                return Ok(ledger);
            }
        }
        pick("ledger", name, &list)
    }
    pub fn ledger(&self, company: i64, arg: &str) -> Result<i64> {
        self.ledger_named(company, self.text(arg))
    }
    pub fn group(&self, company: i64, arg: &str) -> Result<i64> {
        let list: Vec<_> = self
            .store
            .account_groups(company)?
            .into_iter()
            .map(|g| (g.id, g.name))
            .collect();
        pick("account group", self.text(arg), &list)
    }
    pub fn item_named(&self, company: i64, name: &str) -> Result<i64> {
        if let Some(id) = self.store.named("stock_items", company, name)? {
            return Ok(id);
        }
        let list: Vec<_> = self
            .store
            .stock_items(company)?
            .into_iter()
            .map(|i| (i.id, i.name))
            .collect();
        if !listed(&list, name) {
            if let Some(item) = self.store.item_by_code(company, name)? {
                return Ok(item);
            }
            if let Some(item) = self.store.by_alias(Master::StockItem, company, name)? {
                return Ok(item);
            }
        }
        pick("stock item", name, &list)
    }
    /// The number given, or the next one.
    pub fn document_number(&self, company: i64, papers: crate::reports::Papers) -> Result<String> {
        match self.optional("number") {
            Some(number) => Ok(number.to_owned()),
            None => self.store.next_document_number(company, papers),
        }
    }
    /// The named godown, or the only one there is.
    pub fn godown(&self, company: i64, name: Option<&str>) -> Result<i64> {
        let list: Vec<_> = self
            .store
            .stock_locations(company)?
            .into_iter()
            .map(|l| (l.id, l.name))
            .collect();
        match (name, list.iter().min_by_key(|(id, _)| *id)) {
            (Some(name), _) => pick("godown", name, &list),
            (None, Some((id, _))) => Ok(*id),
            (None, None) => Err(Error::Validation("There are no godowns yet".into())),
        }
    }
}
