//! Cost centre classes: fixed shares of a voucher's income and expense lines.
use crate::sharing::Cached as _;
use crate::{costs::CostShare, required, Error, Result, Store};
use rusqlite::{params, Connection};

pub(crate) const TABLES: &[&str] = &["cost_classes", "cost_class_shares"];

/// All of an amount, in thousandths of a percent.
const WHOLE: i64 = 100_000;

pub(crate) fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS cost_classes(
            id INTEGER PRIMARY KEY,
            company_id INTEGER NOT NULL REFERENCES companies(id),
            name TEXT NOT NULL,
            name_key TEXT NOT NULL,
            UNIQUE(company_id, name_key)
        );
        CREATE TABLE IF NOT EXISTS cost_class_shares(
            class_id INTEGER NOT NULL REFERENCES cost_classes(id),
            centre_id INTEGER NOT NULL REFERENCES cost_centres(id),
            percent INTEGER NOT NULL CHECK(percent > 0),
            PRIMARY KEY(class_id, centre_id)
        );",
    )?;
    Ok(())
}

#[derive(Debug, Clone)]
pub struct CostClass {
    pub id: i64,
    pub name: String,
    /// Cost centre, its name and its share in thousandths of a percent.
    pub shares: Vec<(i64, String, i64)>,
}

/// Split an amount so that the parts add up to it.
fn split(amount: i64, percents: &[(i64, i64)]) -> Vec<CostShare> {
    let (mut done, mut before) = (0, 0);
    percents
        .iter()
        .map(|(centre_id, percent)| {
            done += percent;
            let upto = (i128::from(amount) * i128::from(done) / i128::from(WHOLE)) as i64;
            let part = upto - before;
            before = upto;
            CostShare {
                centre_id: *centre_id,
                amount: part,
            }
        })
        .filter(|share| share.amount != 0)
        .collect()
}

impl Store {
    /// Save a class. One with the same name gets the new shares.
    pub fn save_cost_class(
        &mut self,
        company: i64,
        name: &str,
        shares: &[(i64, i64)],
    ) -> Result<i64> {
        let name = required(name, "Name of the class")?;
        if shares.iter().any(|(_, percent)| *percent <= 0)
            || shares.iter().map(|(_, percent)| percent).sum::<i64>() != WHOLE
        {
            return Err(Error::Validation(
                "The shares of a class must add up to 100 percent".into(),
            ));
        }
        let tx = self.conn.transaction()?;
        let id: i64 = tx.read_row(
            "INSERT INTO cost_classes(company_id, name, name_key) VALUES (?1, ?2, ?3)
             ON CONFLICT(company_id, name_key) DO UPDATE SET name = excluded.name RETURNING id",
            params![company, name, name.to_lowercase()],
            |r| r.get(0),
        )?;
        tx.change("DELETE FROM cost_class_shares WHERE class_id = ?1", [id])?;
        for (centre, percent) in shares {
            let saved = tx.change(
                "INSERT INTO cost_class_shares(class_id, centre_id, percent)
                 SELECT ?1, id, ?3 FROM cost_centres WHERE id = ?2 AND company_id = ?4",
                params![id, centre, percent, company],
            )?;
            if saved == 0 {
                return Err(Error::Validation("Cost centre not found".into()));
            }
        }
        tx.commit()?;
        Ok(id)
    }

    pub fn cost_classes(&self, company: i64) -> Result<Vec<CostClass>> {
        let mut statement = self.conn.prepare_cached(
            "SELECT k.id, k.name, c.id, c.name, s.percent FROM cost_classes k
             JOIN cost_class_shares s ON s.class_id = k.id
             JOIN cost_centres c ON c.id = s.centre_id
             WHERE k.company_id = ?1 ORDER BY k.name_key, s.rowid",
        )?;
        let mut rows = statement.query([company])?;
        let mut found: Vec<CostClass> = Vec::new();
        while let Some(r) = rows.next()? {
            let id = r.get(0)?;
            if found.last().map(|class| class.id) != Some(id) {
                found.push(CostClass {
                    id,
                    name: r.get(1)?,
                    shares: Vec::new(),
                });
            }
            if let Some(class) = found.last_mut() {
                class.shares.push((r.get(2)?, r.get(3)?, r.get(4)?));
            }
        }
        Ok(found)
    }

    pub fn delete_cost_class(&mut self, company: i64, id: i64) -> Result<()> {
        let tx = self.conn.transaction()?;
        tx.change(
            "DELETE FROM cost_class_shares WHERE class_id IN
                (SELECT id FROM cost_classes WHERE id = ?1 AND company_id = ?2)",
            [id, company],
        )?;
        tx.change(
            "DELETE FROM cost_classes WHERE id = ?1 AND company_id = ?2",
            [id, company],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Share out every income and expense line of a voucher by a class.
    pub fn apply_cost_class(&mut self, company: i64, voucher: i64, class: i64) -> Result<usize> {
        let class = self
            .cost_classes(company)?
            .into_iter()
            .find(|known| known.id == class)
            .ok_or_else(|| Error::Validation("There is no such class".into()))?;
        let percents: Vec<_> = class.shares.iter().map(|(id, _, p)| (*id, *p)).collect();
        let lines: Vec<_> = self
            .cost_postings(company, &voucher.to_string())?
            .into_iter()
            .filter(|line| line.voucher_id == voucher)
            .collect();
        if lines.is_empty() {
            return Err(Error::Validation(
                "The voucher has no income or expense line to share out".into(),
            ));
        }
        let reason = format!("Class {}", class.name);
        self.as_one(true, |store| -> Result<()> {
            for line in &lines {
                let before = store.posting_cost_shares(company, line.id)?;
                let shares = split(line.amount, &percents);
                if before != shares {
                    store.save_cost_shares(company, line, &before, &shares, &reason)?;
                }
            }
            Ok(())
        })?;
        Ok(lines.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shares_add_up_to_the_amount() {
        let thirds = [(1, 33_333), (2, 33_333), (3, 33_334)];
        for amount in [100, 101, -9_999, 1] {
            let parts = split(amount, &thirds);
            assert_eq!(parts.iter().map(|p| p.amount).sum::<i64>(), amount);
        }
    }
}
