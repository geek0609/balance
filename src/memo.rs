//! What the screens read, kept until the books change.
use crate::App;
use balance::Result;
use std::{any::Any, cell::RefCell, collections::HashMap, rc::Rc};

/// Rows shown on a page at once. The totals always count all of them.
pub(crate) const SHOWN: usize = 300;

#[derive(Default)]
pub(crate) struct Memo {
    revision: (u64, i64),
    kept: HashMap<String, Rc<dyn Any>>,
}

pub(crate) type Memory = RefCell<Memo>;

impl App {
    /// Reads something once and keeps it until a row changes, here or on
    /// another computer. The key must name everything the answer depends on.
    pub(crate) fn remember<T: 'static>(
        &self,
        key: String,
        load: impl FnOnce(&balance::Store) -> Result<T>,
    ) -> Result<Rc<T>> {
        let revision = (
            self.store.changes_made(),
            self.shell.seen_version().unwrap_or_default(),
        );
        {
            let mut memo = self.memo.borrow_mut();
            if memo.revision != revision {
                memo.kept.clear();
                memo.revision = revision;
            }
            let kept = memo.kept.get(&key).cloned();
            if let Some(found) = kept.and_then(|any| any.downcast::<T>().ok()) {
                return Ok(found);
            }
        }
        let found = Rc::new(load(&self.store)?);
        let mut memo = self.memo.borrow_mut();
        // Typing in a filter asks for something new at every key.
        if memo.kept.len() >= 24 {
            memo.kept.clear();
        }
        memo.kept.insert(key, found.clone());
        Ok(found)
    }

    pub(crate) fn all_invoices(
        &self,
        company: i64,
    ) -> Result<Rc<Vec<balance::inventory::InvoiceSummary>>> {
        self.remember(format!("invoices {company}"), |store| {
            store.invoices(company)
        })
    }

    /// What can be settled, with captions.
    pub(crate) fn open_bills(
        &self,
        company: i64,
    ) -> Result<Rc<Vec<(balance::inventory::BillSettlementTarget, String)>>> {
        let invoices = self.all_invoices(company)?;
        self.remember(format!("open bills {company}"), |_| {
            Ok(crate::outstanding_bill_choices(invoices.iter()))
        })
    }
}

pub(crate) fn more_rows(ui: &mut eframe::egui::Ui, all: usize) {
    if all > SHOWN {
        ui.weak(format!(
            "The first {SHOWN} of {all} are shown. Narrow the dates or search to see others."
        ));
    }
}
