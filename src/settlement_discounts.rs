//! Noncash discounts recorded alongside a bill settlement.
use crate::inventory::{ledger_category, InvoiceKind};
use crate::sharing::Cached as _;
use crate::{params, Category, Connection, Error, Posting, Result};
use std::collections::HashSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SettlementDiscount {
    pub ledger_id: i64,
    pub amount: i64,
}

pub(crate) fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS settlement_discounts(
            voucher_id INTEGER NOT NULL REFERENCES vouchers(id),
            ledger_id INTEGER NOT NULL REFERENCES ledgers(id),
            amount INTEGER NOT NULL CHECK(amount > 0),
            PRIMARY KEY(voucher_id, ledger_id)
        );",
    )?;
    Ok(())
}

/// An exchange gain on a settled bill is kept as an amount below zero.
pub(crate) fn allow_gains(conn: &Connection) -> Result<()> {
    let strict: bool = conn.read_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table'
            AND name = 'settlement_discounts' AND sql LIKE '%amount > 0%')",
        [],
        |r| r.get(0),
    )?;
    if strict {
        conn.execute_batch(
            "CREATE TABLE settlement_discounts_new(
                voucher_id INTEGER NOT NULL REFERENCES vouchers(id),
                ledger_id INTEGER NOT NULL REFERENCES ledgers(id),
                amount INTEGER NOT NULL CHECK(amount <> 0),
                PRIMARY KEY(voucher_id, ledger_id)
            );
            INSERT INTO settlement_discounts_new SELECT voucher_id, ledger_id, amount FROM settlement_discounts;
            DROP TABLE settlement_discounts;
            ALTER TABLE settlement_discounts_new RENAME TO settlement_discounts;",
        )?;
    }
    Ok(())
}

pub(crate) fn postings(
    conn: &Connection,
    company: i64,
    kind: InvoiceKind,
    bank: i64,
    party: i64,
    settled: i128,
    other_amount: i128,
    discounts: &[SettlementDiscount],
) -> Result<Vec<Posting>> {
    let total = i64::try_from(settled + other_amount)
        .map_err(|_| Error::Validation("Receipt or payment total is too large".into()))?;
    let mut ledgers = HashSet::from([bank, party]);
    let mut discounted = 0_i128;
    let direction = if kind == InvoiceKind::Sale { 1 } else { -1 };
    let mut postings = Vec::with_capacity(2 + discounts.len());
    for discount in discounts {
        let category = ledger_category(conn, company, discount.ledger_id)?;
        // Below zero is a gain, such as one on the exchange rate.
        let gain = discount.amount < 0 && matches!(category, Category::Income | Category::Expense);
        if (discount.amount <= 0 && !gain) || !ledgers.insert(discount.ledger_id) {
            return Err(Error::Validation(
                "Each discount needs a distinct ledger and a positive amount".into(),
            ));
        }
        if !matches!(
            category,
            Category::Income | Category::Expense | Category::Asset | Category::Liability
        ) {
            return Err(Error::Validation(
                "Select an income or expense ledger for the discount, or the ledger for tax deducted by the customer"
                    .into(),
            ));
        }
        discounted += i128::from(discount.amount);
    }
    if discounted > settled {
        return Err(Error::Validation(
            "Discounts cannot exceed the amount allocated to bills".into(),
        ));
    }
    let cash = i64::try_from(i128::from(total) - discounted)
        .ok()
        .filter(|amount| *amount > 0)
        .ok_or_else(|| Error::Validation("Cash or bank amount must be positive".into()))?;
    postings.push(Posting {
        ledger_id: bank,
        amount: direction * cash,
    });
    postings.push(Posting {
        ledger_id: party,
        amount: -direction * total,
    });
    postings.extend(discounts.iter().map(|discount| Posting {
        ledger_id: discount.ledger_id,
        amount: direction * discount.amount,
    }));
    Ok(postings)
}

pub(crate) fn save(
    conn: &Connection,
    voucher: i64,
    discounts: &[SettlementDiscount],
) -> Result<()> {
    for discount in discounts {
        conn.change(
            "INSERT INTO settlement_discounts(voucher_id, ledger_id, amount) VALUES (?1, ?2, ?3)",
            params![voucher, discount.ledger_id, discount.amount],
        )?;
    }
    Ok(())
}

pub(crate) fn read(conn: &Connection, voucher: i64) -> Result<Vec<SettlementDiscount>> {
    let mut stmt = conn.prepare_cached(
        "SELECT ledger_id, amount FROM settlement_discounts WHERE voucher_id = ?1 ORDER BY ledger_id",
    )?;
    let rows = stmt.query_map([voucher], |row| {
        Ok(SettlementDiscount {
            ledger_id: row.get(0)?,
            amount: row.get(1)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn earlier_discounts_are_kept_when_gains_are_allowed() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE vouchers(id INTEGER PRIMARY KEY); CREATE TABLE ledgers(id INTEGER PRIMARY KEY);
             INSERT INTO vouchers VALUES (1), (2); INSERT INTO ledgers VALUES (1);",
        )
        .unwrap();
        migrate(&conn).unwrap();
        let add = "INSERT INTO settlement_discounts(voucher_id, ledger_id, amount) VALUES ";
        conn.execute_batch(&format!("{add}(1, 1, 500)")).unwrap();
        assert!(conn.execute_batch(&format!("{add}(2, 1, -5)")).is_err());
        allow_gains(&conn).unwrap();
        allow_gains(&conn).unwrap();
        conn.execute_batch(&format!("{add}(2, 1, -5)")).unwrap();
        let sum: i64 = conn
            .query_row("SELECT SUM(amount) FROM settlement_discounts", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(sum, 495);
    }
}
