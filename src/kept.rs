//! Results worth keeping until the books change, as a page asks for the same
//! figures several times.
use crate::{Result, Store};
use rusqlite::TransactionState;
use std::{any::Any, cell::RefCell, collections::HashMap, sync::Arc};

/// Changes made here, changes made elsewhere, and who is signed in.
type Stamp = (u64, i64, Option<i64>);
type Results = HashMap<String, Arc<dyn Any + Send + Sync>>;

#[derive(Default)]
pub(crate) struct Kept(RefCell<(Option<Stamp>, Results)>);

const MOST: usize = 32;

impl Store {
    /// The stamp of the books as saved. Unsaved work may still be undone, so
    /// nothing is kept from it.
    fn stamp(&self) -> Result<Option<Stamp>> {
        if self.conn.transaction_state(None::<&str>)? == TransactionState::Write {
            return Ok(None);
        }
        let user = self.signed_in().map(|user| user.id);
        Ok(Some((self.changes_made(), self.data_version()?, user)))
    }

    fn known<T: Any + Send + Sync>(&self, stamp: Stamp, name: &str) -> Option<Arc<T>> {
        let mut kept = self.kept.0.borrow_mut();
        if kept.0 != Some(stamp) {
            *kept = (Some(stamp), Results::new());
        }
        kept.1.get(name).cloned()?.downcast().ok()
    }

    /// What was kept under this name, if the books are still the same.
    pub(crate) fn recall<T: Any + Send + Sync>(&self, name: &str) -> Result<Option<Arc<T>>> {
        Ok(self.stamp()?.and_then(|stamp| self.known(stamp, name)))
    }

    pub(crate) fn keep<T: Any + Send + Sync>(
        &self,
        name: &str,
        make: impl FnOnce() -> Result<T>,
    ) -> Result<Arc<T>> {
        let Some(stamp) = self.stamp()? else {
            return Ok(Arc::new(make()?));
        };
        if let Some(known) = self.known(stamp, name) {
            return Ok(known);
        }
        let made = Arc::new(make()?);
        let mut kept = self.kept.0.borrow_mut();
        // The stamp is from before the work, so a change meanwhile shows.
        if kept.0 == Some(stamp) {
            if kept.1.len() >= MOST {
                kept.1.clear();
            }
            kept.1.insert(name.to_owned(), made.clone());
        }
        Ok(made)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn results_last_until_the_books_change() {
        let mut store = Store::memory().unwrap();
        store.create_company("One").unwrap();
        let count = |store: &Store| -> usize {
            let known = store.keep("count", || Ok(store.companies()?.len()));
            *known.unwrap()
        };
        assert_eq!(count(&store), 1);
        assert!(store.recall::<usize>("count").unwrap().is_some());
        let tried: Result<usize> = store.as_one(false, |store| {
            store.create_company("Two")?;
            Ok(count(store))
        });
        assert_eq!(tried.unwrap(), 2);
        // What was undone leaves nothing behind.
        assert_eq!(count(&store), 1);
        store.create_company("Two").unwrap();
        assert!(store.recall::<usize>("count").unwrap().is_none());
        assert_eq!(count(&store), 2);
    }
}
