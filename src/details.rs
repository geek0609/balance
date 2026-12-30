//! Descriptive records shared by several modules: voucher types, statutory
//! voucher details, bill references, bank instruments, ledger particulars and
//! dated HSN and tax rates. Monetary amounts are hundredths, debit positive.
//! Rates are held in thousandths of a percent (18% is 18000).
use crate::sharing::Cached as _;
use crate::{Error, Result, Store};
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::BTreeMap;

pub(crate) const TABLES: &[&str] = &[
    "voucher_types",
    "voucher_details",
    "bill_references",
    "bank_instruments",
    "ledger_details",
    "stock_item_details",
    "tax_rates",
];

pub(crate) fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS voucher_types(
            id INTEGER PRIMARY KEY,
            company_id INTEGER NOT NULL REFERENCES companies(id),
            name TEXT NOT NULL COLLATE NOCASE,
            base_kind TEXT NOT NULL,
            abbreviation TEXT NOT NULL DEFAULT '',
            numbering TEXT NOT NULL DEFAULT 'Automatic' CHECK(numbering IN ('Automatic', 'Manual', 'None')),
            prefix TEXT NOT NULL DEFAULT '',
            suffix TEXT NOT NULL DEFAULT '',
            width INTEGER NOT NULL DEFAULT 0 CHECK(width BETWEEN 0 AND 12),
            start_number INTEGER NOT NULL DEFAULT 1 CHECK(start_number >= 0),
            restart TEXT NOT NULL DEFAULT 'Yearly' CHECK(restart IN ('Never', 'Yearly', 'Monthly')),
            prevent_duplicates INTEGER NOT NULL DEFAULT 1 CHECK(prevent_duplicates IN (0, 1)),
            active INTEGER NOT NULL DEFAULT 1 CHECK(active IN (0, 1)),
            UNIQUE(company_id, name));
        CREATE TABLE IF NOT EXISTS voucher_details(
            voucher_id INTEGER PRIMARY KEY REFERENCES vouchers(id),
            company_id INTEGER NOT NULL REFERENCES companies(id),
            voucher_type_id INTEGER REFERENCES voucher_types(id),
            party_name TEXT NOT NULL DEFAULT '',
            party_gstin TEXT NOT NULL DEFAULT '',
            party_registration TEXT NOT NULL DEFAULT '',
            place_of_supply TEXT NOT NULL DEFAULT '',
            reverse_charge INTEGER NOT NULL DEFAULT 0 CHECK(reverse_charge IN (0, 1)),
            supply_type TEXT NOT NULL DEFAULT '',
            original_number TEXT NOT NULL DEFAULT '',
            original_date TEXT NOT NULL DEFAULT '',
            consignee TEXT NOT NULL DEFAULT '',
            dispatch_details TEXT NOT NULL DEFAULT '',
            irn TEXT NOT NULL DEFAULT '',
            irn_ack_number TEXT NOT NULL DEFAULT '',
            irn_ack_date TEXT NOT NULL DEFAULT '',
            irn_qr TEXT NOT NULL DEFAULT '',
            eway_bill_number TEXT NOT NULL DEFAULT '',
            eway_bill_date TEXT NOT NULL DEFAULT '');
        CREATE INDEX IF NOT EXISTS voucher_details_company ON voucher_details(company_id);
        CREATE TABLE IF NOT EXISTS bill_references(
            id INTEGER PRIMARY KEY,
            company_id INTEGER NOT NULL REFERENCES companies(id),
            voucher_id INTEGER NOT NULL REFERENCES vouchers(id),
            ledger_id INTEGER NOT NULL REFERENCES ledgers(id),
            kind TEXT NOT NULL CHECK(kind IN ('New Ref', 'Agst Ref', 'Advance', 'On Account')),
            name TEXT NOT NULL,
            amount INTEGER NOT NULL CHECK(amount != 0),
            bill_date TEXT,
            due_date TEXT);
        CREATE INDEX IF NOT EXISTS bill_references_voucher ON bill_references(voucher_id);
        CREATE INDEX IF NOT EXISTS bill_references_ledger ON bill_references(company_id, ledger_id, name);
        CREATE TABLE IF NOT EXISTS bank_instruments(
            id INTEGER PRIMARY KEY,
            company_id INTEGER NOT NULL REFERENCES companies(id),
            voucher_id INTEGER NOT NULL REFERENCES vouchers(id),
            ledger_id INTEGER NOT NULL REFERENCES ledgers(id),
            amount INTEGER NOT NULL,
            transaction_type TEXT NOT NULL DEFAULT '',
            instrument_number TEXT NOT NULL DEFAULT '',
            instrument_date TEXT,
            bank_date TEXT,
            payee TEXT NOT NULL DEFAULT '',
            bank_name TEXT NOT NULL DEFAULT '',
            branch TEXT NOT NULL DEFAULT '',
            account_number TEXT NOT NULL DEFAULT '',
            ifsc TEXT NOT NULL DEFAULT '');
        CREATE INDEX IF NOT EXISTS bank_instruments_voucher ON bank_instruments(voucher_id);
        CREATE INDEX IF NOT EXISTS bank_instruments_ledger ON bank_instruments(company_id, ledger_id);
        CREATE TABLE IF NOT EXISTS ledger_details(
            ledger_id INTEGER PRIMARY KEY REFERENCES ledgers(id),
            company_id INTEGER NOT NULL REFERENCES companies(id),
            alias TEXT NOT NULL DEFAULT '',
            pan TEXT NOT NULL DEFAULT '',
            tax_type TEXT NOT NULL DEFAULT '',
            duty_head TEXT NOT NULL DEFAULT '',
            bill_wise INTEGER NOT NULL DEFAULT 0 CHECK(bill_wise IN (0, 1)),
            cost_centres INTEGER NOT NULL DEFAULT 0 CHECK(cost_centres IN (0, 1)),
            bank_name TEXT NOT NULL DEFAULT '',
            branch TEXT NOT NULL DEFAULT '',
            account_holder TEXT NOT NULL DEFAULT '',
            account_number TEXT NOT NULL DEFAULT '',
            ifsc TEXT NOT NULL DEFAULT '',
            interest_rate INTEGER CHECK(interest_rate >= 0),
            deductee_type TEXT NOT NULL DEFAULT '',
            nature_of_payment TEXT NOT NULL DEFAULT '');
        CREATE TABLE IF NOT EXISTS stock_item_details(
            item_id INTEGER PRIMARY KEY REFERENCES stock_items(id),
            company_id INTEGER NOT NULL REFERENCES companies(id),
            alias TEXT NOT NULL DEFAULT '',
            part_number TEXT NOT NULL DEFAULT '',
            barcode TEXT NOT NULL DEFAULT '',
            category TEXT NOT NULL DEFAULT '',
            supply_type TEXT NOT NULL DEFAULT 'Goods' CHECK(supply_type IN ('Goods', 'Services')),
            valuation_method TEXT NOT NULL DEFAULT '',
            unit_code TEXT NOT NULL DEFAULT '');
        CREATE TABLE IF NOT EXISTS tax_rates(
            id INTEGER PRIMARY KEY,
            company_id INTEGER NOT NULL REFERENCES companies(id),
            owner_kind TEXT NOT NULL CHECK(owner_kind IN ('Company', 'AccountGroup', 'Ledger', 'StockGroup', 'StockItem')),
            owner_id INTEGER NOT NULL,
            effective_from TEXT NOT NULL,
            hsn TEXT NOT NULL DEFAULT '',
            description TEXT NOT NULL DEFAULT '',
            taxability TEXT NOT NULL DEFAULT 'Taxable' CHECK(taxability IN ('Taxable', 'Exempt', 'Nil Rated', 'Non-GST', 'Unknown')),
            rate INTEGER NOT NULL DEFAULT 0 CHECK(rate BETWEEN 0 AND 100000),
            cess_rate INTEGER NOT NULL DEFAULT 0 CHECK(cess_rate >= 0),
            reverse_charge INTEGER NOT NULL DEFAULT 0 CHECK(reverse_charge IN (0, 1)),
            UNIQUE(company_id, owner_kind, owner_id, effective_from));",
    )?;
    Ok(())
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LedgerDetails {
    pub alias: String,
    pub pan: String,
    /// "GST", "TDS", "TCS", "Others" or blank.
    pub tax_type: String,
    /// For GST ledgers: "CGST", "SGST/UTGST", "IGST" or "Cess".
    pub duty_head: String,
    pub bill_wise: bool,
    pub cost_centres: bool,
    pub bank_name: String,
    pub branch: String,
    pub account_holder: String,
    pub account_number: String,
    pub ifsc: String,
    /// Yearly interest in thousandths of a percent.
    pub interest_rate: Option<i64>,
    pub deductee_type: String,
    pub nature_of_payment: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VoucherDetails {
    pub voucher_type_id: Option<i64>,
    pub party_name: String,
    pub party_gstin: String,
    /// "Regular", "Composition", "Unregistered/Consumer", "SEZ" and so on.
    pub party_registration: String,
    /// State name, as used by the GST portal's state list.
    pub place_of_supply: String,
    pub reverse_charge: bool,
    pub supply_type: String,
    pub original_number: String,
    pub original_date: String,
    pub consignee: String,
    pub dispatch_details: String,
    pub irn: String,
    pub irn_ack_number: String,
    pub irn_ack_date: String,
    pub irn_qr: String,
    pub eway_bill_number: String,
    pub eway_bill_date: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BillReference {
    pub ledger_id: i64,
    /// "New Ref", "Agst Ref", "Advance" or "On Account".
    pub kind: String,
    pub name: String,
    pub amount: i64,
    pub bill_date: Option<String>,
    pub due_date: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BankInstrument {
    pub ledger_id: i64,
    pub amount: i64,
    pub transaction_type: String,
    pub instrument_number: String,
    pub instrument_date: Option<String>,
    pub bank_date: Option<String>,
    pub payee: String,
    pub bank_name: String,
    pub branch: String,
    pub account_number: String,
    pub ifsc: String,
}

pub(crate) fn write_ledger_details(
    conn: &Connection,
    company: i64,
    ledger: i64,
    d: &LedgerDetails,
) -> Result<()> {
    conn.change(
        "INSERT INTO ledger_details(ledger_id, company_id, alias, pan, tax_type, duty_head, bill_wise, cost_centres, bank_name, branch, account_holder, account_number, ifsc, interest_rate, deductee_type, nature_of_payment)
         SELECT id, company_id, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16 FROM ledgers WHERE id = ?1 AND company_id = ?2
         ON CONFLICT(ledger_id) DO UPDATE SET alias=excluded.alias, pan=excluded.pan, tax_type=excluded.tax_type, duty_head=excluded.duty_head, bill_wise=excluded.bill_wise, cost_centres=excluded.cost_centres, bank_name=excluded.bank_name, branch=excluded.branch, account_holder=excluded.account_holder, account_number=excluded.account_number, ifsc=excluded.ifsc, interest_rate=excluded.interest_rate, deductee_type=excluded.deductee_type, nature_of_payment=excluded.nature_of_payment",
        params![ledger, company, d.alias.trim(), d.pan.trim().to_uppercase(), d.tax_type, d.duty_head, d.bill_wise, d.cost_centres, d.bank_name.trim(), d.branch.trim(), d.account_holder.trim(), d.account_number.trim(), d.ifsc.trim().to_uppercase(), d.interest_rate, d.deductee_type, d.nature_of_payment],
    )
    .and_then(|n| if n == 1 { Ok(()) } else { Err(rusqlite::Error::QueryReturnedNoRows) })
    .map_err(|e| match e {
        rusqlite::Error::QueryReturnedNoRows => {
            Error::Validation("Ledger not found in the selected company".into())
        }
        other => other.into(),
    })
}

pub(crate) fn write_voucher_details(
    conn: &Connection,
    company: i64,
    voucher: i64,
    d: &VoucherDetails,
) -> Result<()> {
    let rows = conn.change(
        "INSERT INTO voucher_details(voucher_id, company_id, voucher_type_id, party_name, party_gstin, party_registration, place_of_supply, reverse_charge, supply_type, original_number, original_date, consignee, dispatch_details, irn, irn_ack_number, irn_ack_date, irn_qr, eway_bill_number, eway_bill_date)
         SELECT id, company_id, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19 FROM vouchers WHERE id = ?1 AND company_id = ?2
         ON CONFLICT(voucher_id) DO UPDATE SET voucher_type_id=excluded.voucher_type_id, party_name=excluded.party_name, party_gstin=excluded.party_gstin, party_registration=excluded.party_registration, place_of_supply=excluded.place_of_supply, reverse_charge=excluded.reverse_charge, supply_type=excluded.supply_type, original_number=excluded.original_number, original_date=excluded.original_date, consignee=excluded.consignee, dispatch_details=excluded.dispatch_details, irn=excluded.irn, irn_ack_number=excluded.irn_ack_number, irn_ack_date=excluded.irn_ack_date, irn_qr=excluded.irn_qr, eway_bill_number=excluded.eway_bill_number, eway_bill_date=excluded.eway_bill_date",
        params![voucher, company, d.voucher_type_id, d.party_name.trim(), d.party_gstin.trim().to_uppercase(), d.party_registration, d.place_of_supply, d.reverse_charge, d.supply_type, d.original_number, d.original_date, d.consignee, d.dispatch_details, d.irn, d.irn_ack_number, d.irn_ack_date, d.irn_qr, d.eway_bill_number, d.eway_bill_date],
    )?;
    if rows == 0 {
        return Err(Error::Validation(
            "Voucher not found in the selected company".into(),
        ));
    }
    Ok(())
}

/// Keep the bills a voucher names within what it comes to for the party. A
/// single bill that is settled follows a smaller amount. Anything else is
/// refused, since only a person can say which bills are meant.
pub(crate) fn fit_bill_references(
    conn: &Connection,
    voucher: i64,
    postings: &[crate::Posting],
) -> Result<()> {
    let mut found: BTreeMap<i64, Vec<(i64, String, i64)>> = BTreeMap::new();
    let mut statement = conn.prepare_cached(
        "SELECT ledger_id, id, kind, amount FROM bill_references WHERE voucher_id = ?1 ORDER BY id",
    )?;
    let mut rows = statement.query([voucher])?;
    while let Some(row) = rows.next()? {
        found
            .entry(row.get(0)?)
            .or_default()
            .push((row.get(1)?, row.get(2)?, row.get(3)?));
    }
    for (ledger, bills) in found {
        let named: i128 = bills.iter().map(|bill| i128::from(bill.2)).sum();
        let now: i128 = postings
            .iter()
            .filter(|posting| posting.ledger_id == ledger)
            .map(|posting| i128::from(posting.amount))
            .sum();
        if named == 0 || (now.signum() == named.signum() && now.abs() >= named.abs()) {
            continue;
        }
        match bills.as_slice() {
            [(id, kind, _)] if kind == "Agst Ref" && now.signum() == named.signum() => {
                conn.change(
                    "UPDATE bill_references SET amount = ?1 WHERE id = ?2",
                    params![now as i64, id],
                )?;
            }
            _ => {
                return Err(Error::Validation(
                    "This voucher names bills that come to more than its new amount for the party. Delete it and enter it again with the bills"
                        .into(),
                ));
            }
        }
    }
    Ok(())
}

pub(crate) fn add_bill_reference(
    conn: &Connection,
    company: i64,
    voucher: i64,
    b: &BillReference,
) -> Result<()> {
    conn.change(
        "INSERT INTO bill_references(company_id, voucher_id, ledger_id, kind, name, amount, bill_date, due_date) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![company, voucher, b.ledger_id, b.kind, b.name.trim(), b.amount, b.bill_date, b.due_date],
    )?;
    Ok(())
}

pub(crate) fn add_bank_instrument(
    conn: &Connection,
    company: i64,
    voucher: i64,
    b: &BankInstrument,
) -> Result<()> {
    conn.change(
        "INSERT INTO bank_instruments(company_id, voucher_id, ledger_id, amount, transaction_type, instrument_number, instrument_date, bank_date, payee, bank_name, branch, account_number, ifsc) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
        params![company, voucher, b.ledger_id, b.amount, b.transaction_type, b.instrument_number, b.instrument_date, b.bank_date, b.payee, b.bank_name, b.branch, b.account_number, b.ifsc],
    )?;
    Ok(())
}

impl Store {
    pub fn ledger_details(&self, company: i64, ledger: i64) -> Result<LedgerDetails> {
        Ok(self
            .conn
            .read_row(
                "SELECT alias, pan, tax_type, duty_head, bill_wise, cost_centres, bank_name, branch, account_holder, account_number, ifsc, interest_rate, deductee_type, nature_of_payment FROM ledger_details WHERE company_id = ?1 AND ledger_id = ?2",
                params![company, ledger],
                |r| {
                    Ok(LedgerDetails {
                        alias: r.get(0)?,
                        pan: r.get(1)?,
                        tax_type: r.get(2)?,
                        duty_head: r.get(3)?,
                        bill_wise: r.get(4)?,
                        cost_centres: r.get(5)?,
                        bank_name: r.get(6)?,
                        branch: r.get(7)?,
                        account_holder: r.get(8)?,
                        account_number: r.get(9)?,
                        ifsc: r.get(10)?,
                        interest_rate: r.get(11)?,
                        deductee_type: r.get(12)?,
                        nature_of_payment: r.get(13)?,
                    })
                },
            )
            .optional()?
            .unwrap_or_default())
    }

    pub fn save_ledger_details(
        &self,
        company: i64,
        ledger: i64,
        details: &LedgerDetails,
    ) -> Result<()> {
        write_ledger_details(&self.conn, company, ledger, details)
    }

    pub fn voucher_details(&self, company: i64, voucher: i64) -> Result<VoucherDetails> {
        Ok(self
            .conn
            .read_row(
                "SELECT voucher_type_id, party_name, party_gstin, party_registration, place_of_supply, reverse_charge, supply_type, original_number, original_date, consignee, dispatch_details, irn, irn_ack_number, irn_ack_date, irn_qr, eway_bill_number, eway_bill_date FROM voucher_details WHERE company_id = ?1 AND voucher_id = ?2",
                params![company, voucher],
                |r| {
                    Ok(VoucherDetails {
                        voucher_type_id: r.get(0)?,
                        party_name: r.get(1)?,
                        party_gstin: r.get(2)?,
                        party_registration: r.get(3)?,
                        place_of_supply: r.get(4)?,
                        reverse_charge: r.get(5)?,
                        supply_type: r.get(6)?,
                        original_number: r.get(7)?,
                        original_date: r.get(8)?,
                        consignee: r.get(9)?,
                        dispatch_details: r.get(10)?,
                        irn: r.get(11)?,
                        irn_ack_number: r.get(12)?,
                        irn_ack_date: r.get(13)?,
                        irn_qr: r.get(14)?,
                        eway_bill_number: r.get(15)?,
                        eway_bill_date: r.get(16)?,
                    })
                },
            )
            .optional()?
            .unwrap_or_default())
    }

    pub fn save_voucher_details(
        &self,
        company: i64,
        voucher: i64,
        details: &VoucherDetails,
    ) -> Result<()> {
        write_voucher_details(&self.conn, company, voucher, details)
    }
}
