//! Goods and services tax: rates, returns, e-invoice and e-way bill data.
use crate::sharing::Cached as _;
use crate::Result;
use rusqlite::{params, Connection};

mod advances;
mod annual;
mod filing;
mod ims;
mod payment;
mod portal;
mod print;
mod rates;
mod registrations;
mod returns;
mod reverse;
mod supplies;

pub use advances::AdvanceTax;
pub(crate) use advances::{migrate as migrate_advances, TABLES as ADVANCE_TABLES};
pub(crate) use filing::{migrate as migrate_filing, TABLES as FILING_TABLES};
pub use filing::{Filing, Return};
pub use ims::{action_name, ImsAnswer};
pub(crate) use ims::{migrate as migrate_ims, TABLES as IMS_TABLES};
pub(crate) use payment::{migrate as migrate_payment, TABLES as PAYMENT_TABLES};
pub use payment::{CreditChanges, GstPayment, Paid};
pub use portal::*;
pub use print::*;
pub use rates::*;
pub(crate) use registrations::{
    mark_voucher, migrate as migrate_registrations, registration_of, save_registration,
    TABLES as REGISTRATION_TABLES,
};
pub(crate) use registrations::{migrate_note_series, migrate_series};
pub use registrations::{Registration, MAIN};
pub use returns::*;
pub use reverse::ReverseCharge;
pub(crate) use reverse::{migrate as migrate_reverse, TABLES as REVERSE_TABLES};
pub use supplies::*;

/// Tables created by this module; checked when a backup is restored.
pub(crate) const TABLES: &[&str] = &["gst_lines"];

pub(crate) fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS gst_lines(
            id INTEGER PRIMARY KEY,
            company_id INTEGER NOT NULL REFERENCES companies(id),
            voucher_id INTEGER NOT NULL REFERENCES vouchers(id),
            description TEXT NOT NULL,
            hsn TEXT NOT NULL DEFAULT '',
            supply_type TEXT NOT NULL DEFAULT 'Goods' CHECK(supply_type IN ('Goods', 'Services')),
            quantity INTEGER NOT NULL DEFAULT 0,
            unit TEXT NOT NULL DEFAULT '',
            taxable INTEGER NOT NULL,
            taxability TEXT NOT NULL DEFAULT 'Taxable',
            rate INTEGER NOT NULL DEFAULT 0,
            cgst INTEGER NOT NULL DEFAULT 0,
            sgst INTEGER NOT NULL DEFAULT 0,
            igst INTEGER NOT NULL DEFAULT 0,
            cess INTEGER NOT NULL DEFAULT 0);
        CREATE INDEX IF NOT EXISTS gst_lines_voucher ON gst_lines(voucher_id);
        CREATE INDEX IF NOT EXISTS gst_lines_company ON gst_lines(company_id);",
    )?;
    Ok(())
}

/// One supply on a sale, purchase or note. All amounts are positive hundredths.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GstLine {
    pub description: String,
    pub hsn: String,
    pub services: bool,
    pub quantity: i64,
    pub unit: String,
    pub taxable: i64,
    pub taxability: String,
    pub rate: i64,
    pub cgst: i64,
    pub sgst: i64,
    pub igst: i64,
    pub cess: i64,
}

/// Tax actually charged on a document.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TaxTotals {
    pub cgst: i64,
    pub sgst: i64,
    pub igst: i64,
    pub cess: i64,
}

impl TaxTotals {
    pub fn total(self) -> i64 {
        self.cgst + self.sgst + self.igst + self.cess
    }
}

const KNOWN_RATES: &[i64] = &[
    0, 100, 250, 1000, 1500, 3000, 5000, 6000, 7500, 12000, 18000, 28000, 40000,
];

/// Share the tax charged over the supplies in proportion to value and rate.
/// The shares always add up to exactly what the document charged.
pub fn spread_tax(lines: &mut [GstLine], tax: TaxTotals) {
    let gst = tax.cgst + tax.sgst + tax.igst;
    let taxable: i128 = lines
        .iter()
        .filter(|l| l.taxability == "Taxable" || l.taxability.is_empty())
        .map(|l| i128::from(l.taxable))
        .sum();
    if gst != 0 && lines.iter().all(|l| l.rate == 0) && taxable > 0 {
        let implied = (i128::from(gst.abs()) * 100_000 / taxable) as i64;
        let rate = KNOWN_RATES
            .iter()
            .copied()
            .min_by_key(|rate| (rate - implied).abs())
            .filter(|rate| (rate - implied).abs() <= 150.max(rate / 20))
            .unwrap_or(implied);
        for line in lines
            .iter_mut()
            .filter(|l| l.taxability == "Taxable" || l.taxability.is_empty())
        {
            line.rate = rate;
        }
    }
    let by_rate: Vec<i128> = lines
        .iter()
        .map(|l| i128::from(l.taxable) * i128::from(l.rate))
        .collect();
    // Until now the cess of a line holds its rate, when that is known.
    let mut by_cess: Vec<i128> = lines
        .iter()
        .map(|l| i128::from(l.taxable) * i128::from(l.cess))
        .collect();
    if by_cess.iter().sum::<i128>() == 0 {
        by_cess.clone_from(&by_rate);
    }
    let share = |amount: i64, weights: &[i128]| -> Vec<i64> {
        let total: i128 = weights.iter().sum();
        let mut out = vec![0; weights.len()];
        if total == 0 {
            if let Some(slot) = out.first_mut() {
                *slot = amount;
            }
            return out;
        }
        let (mut running, mut given) = (0_i128, 0_i64);
        for (slot, weight) in out.iter_mut().zip(weights) {
            running += weight;
            let upto = (i128::from(amount) * running * 2 + total) / (total * 2);
            *slot = upto as i64 - given;
            given += *slot;
        }
        out
    };
    let shares = [
        share(tax.cgst, &by_rate),
        share(tax.sgst, &by_rate),
        share(tax.igst, &by_rate),
        share(tax.cess, &by_cess),
    ];
    for (index, line) in lines.iter_mut().enumerate() {
        line.cgst = shares[0][index];
        line.sgst = shares[1][index];
        line.igst = shares[2][index];
        line.cess = shares[3][index];
    }
}

pub(crate) fn write_lines(
    conn: &Connection,
    company: i64,
    voucher: i64,
    lines: &[GstLine],
) -> Result<()> {
    conn.change("DELETE FROM gst_lines WHERE voucher_id = ?1", [voucher])?;
    let mut stmt = conn.prepare_cached(
        "INSERT INTO gst_lines(company_id, voucher_id, description, hsn, supply_type, quantity, unit, taxable, taxability, rate, cgst, sgst, igst, cess)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
    )?;
    for l in lines {
        stmt.execute(params![
            company,
            voucher,
            l.description,
            l.hsn,
            if l.services { "Services" } else { "Goods" },
            l.quantity,
            l.unit,
            l.taxable,
            if l.taxability.is_empty() {
                "Taxable"
            } else {
                &l.taxability
            },
            l.rate,
            l.cgst,
            l.sgst,
            l.igst,
            l.cess
        ])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tax_shares_add_up_and_missing_rates_are_inferred() {
        let line = |taxable, rate| GstLine {
            taxable,
            rate,
            ..Default::default()
        };
        let mut lines = vec![line(10_000, 0), line(3_333, 0)];
        let tax = TaxTotals {
            cgst: 1200,
            sgst: 1200,
            ..Default::default()
        };
        spread_tax(&mut lines, tax);
        assert_eq!(lines[0].rate, 18000);
        assert_eq!(lines.iter().map(|l| l.cgst).sum::<i64>(), 1200);
        assert_eq!(lines[0].cgst, 900);
        let mut mixed = vec![line(10_000, 5000), line(10_000, 0), line(10_000, 18000)];
        spread_tax(
            &mut mixed,
            TaxTotals {
                igst: 2300,
                ..Default::default()
            },
        );
        assert_eq!(
            [mixed[0].igst, mixed[1].igst, mixed[2].igst],
            [500, 0, 1800]
        );
        // Cess goes to the goods it is charged on.
        let mut cars = vec![line(10_000, 28_000), line(10_000, 28_000)];
        cars[1].cess = 22_000;
        spread_tax(
            &mut cars,
            TaxTotals {
                igst: 5600,
                cess: 2200,
                ..Default::default()
            },
        );
        assert_eq!([cars[0].cess, cars[1].cess], [0, 2200]);
    }
}
