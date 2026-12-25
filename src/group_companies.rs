//! Ledgers that stand for another company of the same group, and what they
//! cancel out in the combined statements.
use crate::sharing::Cached as _;
use crate::{Error, Result, Store};
use rusqlite::{params, Connection};
use std::collections::{HashMap, HashSet};

pub(crate) const TABLES: &[&str] = &["company_ledgers"];

pub(crate) fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS company_ledgers(
            ledger_id INTEGER PRIMARY KEY REFERENCES ledgers(id),
            company_id INTEGER NOT NULL REFERENCES companies(id),
            other_company_id INTEGER NOT NULL REFERENCES companies(id),
            CHECK(company_id != other_company_id));",
    )?;
    Ok(())
}

/// A ledger kept for the dealings with another company in this database.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompanyLedger {
    pub ledger_id: i64,
    pub ledger: String,
    pub other_id: i64,
    pub other: String,
}

impl Store {
    /// Say which company a ledger stands for, or that it stands for none.
    pub fn link_company_ledger(
        &mut self,
        company: i64,
        ledger: i64,
        other: Option<i64>,
    ) -> Result<()> {
        let balance: Option<bool> = self
            .ledgers(company)?
            .into_iter()
            .find(|l| l.id == ledger)
            .map(|l| {
                !matches!(
                    l.category,
                    crate::Category::Income | crate::Category::Expense
                )
            });
        match balance {
            None => return Err(Error::Validation("Ledger not found".into())),
            Some(false) => {
                return Err(Error::Validation(
                    "Choose the party, loan, investment or capital ledger of the other company. Income and expenses on its vouchers are found from there".into(),
                ))
            }
            Some(true) => {}
        }
        let Some(other) = other else {
            self.conn.change(
                "DELETE FROM company_ledgers WHERE company_id = ?1 AND ledger_id = ?2",
                [company, ledger],
            )?;
            return Ok(());
        };
        if other == company {
            return Err(Error::Validation("Choose another company".into()));
        }
        self.company_name(other)?;
        self.conn.change(
            "INSERT INTO company_ledgers(ledger_id, company_id, other_company_id) VALUES (?1, ?2, ?3)
             ON CONFLICT(ledger_id) DO UPDATE SET other_company_id = excluded.other_company_id",
            [ledger, company, other],
        )?;
        Ok(())
    }

    pub fn company_ledgers(&self, company: i64) -> Result<Vec<CompanyLedger>> {
        let mut statement = self.conn.prepare_cached(
            "SELECT k.ledger_id, l.name, k.other_company_id, c.name
             FROM company_ledgers k JOIN ledgers l ON l.id = k.ledger_id
             JOIN companies c ON c.id = k.other_company_id
             WHERE k.company_id = ?1 ORDER BY c.name, l.name",
        )?;
        let rows = statement.query_map([company], |r| {
            Ok(CompanyLedger {
                ledger_id: r.get(0)?,
                ledger: r.get(1)?,
                other_id: r.get(2)?,
                other: r.get(3)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Income and expenses on the vouchers of these ledgers in a period, debit
    /// positive. Opening balances are not dealings of the period.
    pub(crate) fn dealings(
        &self,
        company: i64,
        ledgers: &HashSet<i64>,
        from: &str,
        to: &str,
    ) -> Result<HashMap<i64, i128>> {
        let mut statement = self.conn.prepare_cached(
            "SELECT p.ledger_id, SUM(p.amount)
             FROM vouchers v JOIN postings p ON p.voucher_id = v.id
             JOIN ledgers l ON l.id = p.ledger_id
             WHERE v.company_id = ?1 AND v.date BETWEEN ?2 AND ?3
               AND l.category IN ('Income', 'Expense')
               AND EXISTS(SELECT 1 FROM postings x JOIN company_ledgers k ON k.ledger_id = x.ledger_id
                          WHERE x.voucher_id = v.id AND k.other_company_id = ?4)
               AND NOT EXISTS(SELECT 1 FROM postings o JOIN company_controls c
                              ON c.opening_difference_ledger_id = o.ledger_id
                              WHERE o.voucher_id = v.id AND c.company_id = v.company_id)
               AND NOT EXISTS(SELECT 1 FROM postings x JOIN company_ledgers k ON k.ledger_id = x.ledger_id
                              WHERE x.voucher_id = v.id AND k.other_company_id < ?4
                                AND k.other_company_id IN (SELECT value FROM json_each(?5)))
             GROUP BY p.ledger_id",
        )?;
        let links = self.company_ledgers(company)?;
        let others: HashSet<i64> = links
            .iter()
            .filter(|link| ledgers.contains(&link.ledger_id))
            .map(|link| link.other_id)
            .collect();
        // A voucher with two of the companies counts for the first of them.
        let list = format!(
            "[{}]",
            others
                .iter()
                .map(i64::to_string)
                .collect::<Vec<_>>()
                .join(",")
        );
        let mut sums = HashMap::new();
        for other in &others {
            let rows = statement.query_map(params![company, from, to, other, list], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
            })?;
            for row in rows {
                let (ledger, amount) = row?;
                *sums.entry(ledger).or_insert(0) += i128::from(amount);
            }
        }
        Ok(sums)
    }

    /// What the ledgers for another company come to on a date.
    pub(crate) fn balance_with(&self, company: i64, other: i64, date: &str) -> Result<i128> {
        let sum: i64 = self.conn.read_row(
            "SELECT COALESCE(SUM(p.amount), 0) FROM company_ledgers k
             JOIN postings p ON p.ledger_id = k.ledger_id JOIN vouchers v ON v.id = p.voucher_id
             WHERE k.company_id = ?1 AND k.other_company_id = ?2 AND v.date <= ?3",
            params![company, other, date],
            |r| r.get(0),
        )?;
        Ok(sum.into())
    }
}
