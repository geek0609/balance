//! What an invoice may carry beside its amounts: other addresses of a party,
//! where the goods go, a note under a line, and costs that belong to the goods.
//! Also units an item is packed in.
use crate::sharing::Cached as _;
use crate::{required, Error, Result, Store};
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::HashMap;

pub(crate) const TABLES: &[&str] = &[
    "ledger_addresses",
    "voucher_addresses",
    "invoice_line_extras",
    "item_units",
];

pub(crate) fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS ledger_addresses(
            id INTEGER PRIMARY KEY,
            company_id INTEGER NOT NULL REFERENCES companies(id),
            ledger_id INTEGER NOT NULL REFERENCES ledgers(id),
            name TEXT NOT NULL COLLATE NOCASE,
            address TEXT NOT NULL,
            region TEXT NOT NULL,
            postal_code TEXT NOT NULL,
            gstin TEXT NOT NULL,
            UNIQUE(ledger_id, name)
        );
        CREATE TABLE IF NOT EXISTS voucher_addresses(
            id INTEGER PRIMARY KEY,
            company_id INTEGER NOT NULL REFERENCES companies(id),
            voucher_id INTEGER NOT NULL REFERENCES vouchers(id),
            role TEXT NOT NULL CHECK(role IN ('bill', 'ship')),
            name TEXT NOT NULL,
            address TEXT NOT NULL,
            region TEXT NOT NULL,
            postal_code TEXT NOT NULL,
            gstin TEXT NOT NULL,
            UNIQUE(voucher_id, role)
        );
        CREATE TABLE IF NOT EXISTS invoice_line_extras(
            line_id INTEGER PRIMARY KEY REFERENCES invoice_lines(id),
            company_id INTEGER NOT NULL REFERENCES companies(id),
            note TEXT NOT NULL DEFAULT '',
            landed INTEGER NOT NULL DEFAULT 0
        );
        CREATE TABLE IF NOT EXISTS item_units(
            id INTEGER PRIMARY KEY,
            company_id INTEGER NOT NULL REFERENCES companies(id),
            item_id INTEGER NOT NULL REFERENCES stock_items(id),
            name TEXT NOT NULL COLLATE NOCASE,
            quantity INTEGER NOT NULL CHECK(quantity > 0),
            UNIQUE(item_id, name)
        );",
    )?;
    for column in ["above_value", "above_rate"] {
        let known: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('tax_rates') WHERE name = ?1)",
            [column],
            |r| r.get(0),
        )?;
        if !known {
            conn.execute_batch(&format!(
                "ALTER TABLE tax_rates ADD COLUMN {column} INTEGER"
            ))?;
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PartyAddress {
    pub name: String,
    pub address: String,
    pub region: String,
    pub postal_code: String,
    pub gstin: String,
}

fn read_address(row: &rusqlite::Row<'_>) -> rusqlite::Result<PartyAddress> {
    Ok(PartyAddress {
        name: row.get(0)?,
        address: row.get(1)?,
        region: row.get(2)?,
        postal_code: row.get(3)?,
        gstin: row.get(4)?,
    })
}

/// The part of the charges on a purchase that is cost of the goods in a line.
pub(crate) fn landed(conn: &Connection, line: i64) -> Result<i64> {
    Ok(conn
        .read_row(
            "SELECT landed FROM invoice_line_extras WHERE line_id = ?1",
            [line],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(0))
}

type Extras = Vec<(i64, String, i64)>;

/// Take the extras off lines that are about to be written again.
pub(crate) fn take(conn: &Connection, invoice: i64) -> Result<Extras> {
    let found = conn
        .prepare_cached(
            "SELECT l.item_id, COALESCE(e.note, ''), COALESCE(e.landed, 0) FROM invoice_lines l
             LEFT JOIN invoice_line_extras e ON e.line_id = l.id WHERE l.invoice_id = ?1 ORDER BY l.id",
        )?
        .query_map([invoice], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    conn.change(
        "DELETE FROM invoice_line_extras WHERE line_id IN (SELECT id FROM invoice_lines WHERE invoice_id = ?1)",
        [invoice],
    )?;
    Ok(found)
}

/// Put them on the new lines with the same items in the same places.
pub(crate) fn give(conn: &Connection, company: i64, invoice: i64, taken: &Extras) -> Result<()> {
    if taken.iter().all(|extra| extra.1.is_empty() && extra.2 == 0) {
        return Ok(());
    }
    for ((line, item), extra) in lines(conn, invoice)?.into_iter().zip(taken) {
        if item == extra.0 {
            write(conn, company, line, &extra.1, extra.2)?;
        }
    }
    Ok(())
}

fn lines(conn: &Connection, invoice: i64) -> Result<Vec<(i64, i64)>> {
    Ok(conn
        .prepare_cached("SELECT id, item_id FROM invoice_lines WHERE invoice_id = ?1 ORDER BY id")?
        .query_map([invoice], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?)
}

fn write(conn: &Connection, company: i64, line: i64, note: &str, landed: i64) -> Result<()> {
    conn.change("DELETE FROM invoice_line_extras WHERE line_id = ?1", [line])?;
    if !note.is_empty() || landed != 0 {
        conn.change(
            "INSERT INTO invoice_line_extras(line_id, company_id, note, landed) VALUES (?1, ?2, ?3, ?4)",
            params![line, company, note, landed],
        )?;
    }
    Ok(())
}

impl Store {
    /// The notes under the lines and the costs to share out over them. What is
    /// None stays.
    pub fn set_invoice_extras(
        &mut self,
        company: i64,
        invoice: i64,
        notes: Option<&[String]>,
        landed: Option<i64>,
    ) -> Result<()> {
        let lines = lines(&self.conn, invoice)?;
        let amounts: Vec<i64> = self
            .conn
            .prepare_cached("SELECT amount FROM invoice_lines WHERE invoice_id = ?1 ORDER BY id")?
            .query_map([invoice], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let whole: i128 = amounts.iter().map(|amount| i128::from(*amount)).sum();
        let (mut running, mut given) = (0_i128, 0_i128);
        for (at, ((line, _), amount)) in lines.iter().zip(&amounts).enumerate() {
            let (note, before): (String, i64) = self
                .conn
                .read_row(
                    "SELECT note, landed FROM invoice_line_extras WHERE line_id = ?1",
                    [line],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?
                .unwrap_or_default();
            running += i128::from(*amount);
            let share = match landed {
                None => before,
                Some(_) if whole == 0 => 0,
                Some(cost) => {
                    let upto = i128::from(cost) * running / whole;
                    let share = upto - given;
                    given = upto;
                    i64::try_from(share).unwrap_or(0)
                }
            };
            let note = match notes {
                Some(notes) => notes.get(at).cloned().unwrap_or_default(),
                None => note,
            };
            write(&self.conn, company, *line, note.trim(), share)?;
        }
        Ok(())
    }

    /// Purchases by the number on the supplier's bill.
    pub fn invoices_by_supplier_number(&self, company: i64, number: &str) -> Result<Vec<i64>> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT id FROM invoices i WHERE company_id = ?1 AND external_reference = ?2 COLLATE NOCASE
                 AND NOT EXISTS(SELECT 1 FROM invoice_reversals r WHERE r.invoice_id = i.id) ORDER BY id",
            )?
            .query_map(params![company, number.trim()], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// The note under every line of an invoice, in order.
    pub fn invoice_notes(&self, voucher: i64) -> Result<Vec<String>> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT COALESCE(e.note, '') FROM invoices i JOIN invoice_lines l ON l.invoice_id = i.id
                 LEFT JOIN invoice_line_extras e ON e.line_id = l.id WHERE i.voucher_id = ?1 ORDER BY l.id",
            )?
            .query_map([voucher], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn ledger_addresses(&self, company: i64, ledger: i64) -> Result<Vec<PartyAddress>> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT name, address, region, postal_code, gstin FROM ledger_addresses
                 WHERE company_id = ?1 AND ledger_id = ?2 ORDER BY name",
            )?
            .query_map([company, ledger], read_address)?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn save_ledger_address(
        &mut self,
        company: i64,
        ledger: i64,
        address: &PartyAddress,
    ) -> Result<()> {
        let name = required(&address.name, "Name of the address")?;
        self.conn.change(
            "INSERT INTO ledger_addresses(company_id, ledger_id, name, address, region, postal_code, gstin)
             SELECT company_id, id, ?3, ?4, ?5, ?6, ?7 FROM ledgers WHERE id = ?2 AND company_id = ?1
             ON CONFLICT(ledger_id, name) DO UPDATE SET address = excluded.address, region = excluded.region,
                postal_code = excluded.postal_code, gstin = excluded.gstin",
            params![company, ledger, name, address.address.trim(), address.region.trim(), address.postal_code.trim(), address.gstin.trim().to_uppercase()],
        )?;
        Ok(())
    }

    pub fn remove_ledger_address(&mut self, company: i64, ledger: i64, name: &str) -> Result<()> {
        let gone = self.conn.change(
            "DELETE FROM ledger_addresses WHERE company_id = ?1 AND ledger_id = ?2 AND name = ?3",
            params![company, ledger, name.trim()],
        )?;
        if gone == 0 {
            return Err(Error::Validation(format!(
                "There is no address named {name}"
            )));
        }
        Ok(())
    }

    /// Where a voucher is billed ("bill") or its goods go ("ship"), when that
    /// is not the party's own address.
    pub fn voucher_address(&self, voucher: i64, role: &str) -> Result<Option<PartyAddress>> {
        Ok(self
            .conn
            .read_row(
                "SELECT name, address, region, postal_code, gstin FROM voucher_addresses WHERE voucher_id = ?1 AND role = ?2",
                params![voucher, role],
                read_address,
            )
            .optional()?)
    }

    pub fn set_voucher_address(
        &mut self,
        company: i64,
        voucher: i64,
        role: &str,
        address: Option<&PartyAddress>,
    ) -> Result<()> {
        self.conn.change(
            "DELETE FROM voucher_addresses WHERE voucher_id = ?1 AND role = ?2",
            params![voucher, role],
        )?;
        if let Some(a) = address {
            self.conn.change(
                "INSERT INTO voucher_addresses(company_id, voucher_id, role, name, address, region, postal_code, gstin)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![company, voucher, role, a.name, a.address, a.region, a.postal_code, a.gstin],
            )?;
        }
        Ok(())
    }

    /// Units each item is packed in, with how much of its own unit one holds.
    pub fn item_units(&self, company: i64) -> Result<HashMap<i64, Vec<(String, i64)>>> {
        let mut statement = self.conn.prepare_cached(
            "SELECT item_id, name, quantity FROM item_units WHERE company_id = ?1 ORDER BY item_id, quantity",
        )?;
        let mut rows = statement.query([company])?;
        let mut units = HashMap::<i64, Vec<_>>::new();
        while let Some(row) = rows.next()? {
            units
                .entry(row.get(0)?)
                .or_default()
                .push((row.get(1)?, row.get(2)?));
        }
        Ok(units)
    }

    /// Say how much one unit such as a box holds. None forgets the unit.
    pub fn set_item_unit(
        &mut self,
        company: i64,
        item: i64,
        name: &str,
        holds: Option<i64>,
    ) -> Result<()> {
        let name = required(name, "Unit")?;
        self.conn.change(
            "DELETE FROM item_units WHERE company_id = ?1 AND item_id = ?2 AND name = ?3",
            params![company, item, name],
        )?;
        if let Some(holds) = holds {
            if holds <= 0 {
                return Err(Error::Validation(
                    "A unit must hold more than nothing".into(),
                ));
            }
            self.conn.change(
                "INSERT INTO item_units(company_id, item_id, name, quantity)
                 SELECT company_id, id, ?3, ?4 FROM stock_items WHERE id = ?2 AND company_id = ?1",
                params![company, item, name, holds],
            )?;
        }
        Ok(())
    }
}
