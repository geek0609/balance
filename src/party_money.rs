//! Money received from and paid to parties, set against their open bills.
use crate::sharing::Cached as _;
use crate::{
    advances::AdvanceDraft,
    details::{add_bill_reference, BillReference},
    inventory::{BillSettlementAllocation, BillSettlementTarget, InvoiceKind, PartyMoney},
    parse_date,
    settlement_discounts::SettlementDiscount,
    Error, Posting, Result, Store, VoucherDraft, VoucherKind,
};
use rusqlite::params;
use std::collections::HashMap;

/// Where an open bill comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BillSource {
    Invoice(BillSettlementTarget),
    /// A bill named on an ordinary voucher, such as one copied from Tally.
    Reference,
}

#[derive(Debug, Clone)]
pub struct PartyBill {
    pub source: BillSource,
    pub number: String,
    pub date: String,
    pub due_date: Option<String>,
    pub outstanding: i128,
}

#[derive(Debug, Clone)]
pub struct PartyReceipt {
    /// A sale for money coming in, a purchase for money going out.
    pub kind: InvoiceKind,
    pub party_ledger_id: i64,
    pub bank_ledger_id: i64,
    pub date: String,
    pub reference: String,
    pub narration: String,
    pub bills: Vec<(PartyBill, i64)>,
    pub on_account: i64,
    pub discounts: Vec<SettlementDiscount>,
}

impl Store {
    /// Open bills to receive from (sales) or pay to (purchases) a party,
    /// oldest first.
    pub fn party_bills(
        &self,
        company: i64,
        party: i64,
        kind: InvoiceKind,
        as_of: &str,
    ) -> Result<Vec<PartyBill>> {
        let as_of = parse_date(as_of)?.to_string();
        // A bill open on the day may have been settled by a later voucher.
        let still_open: HashMap<_, _> = self
            .outstanding_bills(company, "9999-12-31", Some(party))?
            .into_iter()
            .map(|bill| ((bill.invoice_id, bill.split_id), bill.outstanding))
            .collect();
        let mut bills: Vec<PartyBill> = self
            .outstanding_bills(company, &as_of, Some(party))?
            .into_iter()
            .filter(|bill| bill.kind == kind)
            .filter_map(|mut bill| {
                let open = *still_open.get(&(bill.invoice_id, bill.split_id))?;
                bill.outstanding = bill.outstanding.min(open);
                (bill.outstanding > 0).then_some(bill)
            })
            .map(|bill| PartyBill {
                source: BillSource::Invoice(BillSettlementTarget {
                    invoice_id: bill.invoice_id,
                    split_id: bill.split_id,
                }),
                number: bill.bill_reference,
                date: bill.date,
                due_date: bill.due_date,
                outstanding: bill.outstanding,
            })
            .collect();
        let sign = if kind == InvoiceKind::Sale { 1 } else { -1 };
        let mut statement = self.conn.prepare_cached(
            "SELECT MIN(b.name), MIN(COALESCE(b.bill_date, v.date)), MIN(b.due_date),
                    MIN(SUM(CASE WHEN v.date <= ?3 THEN b.amount ELSE 0 END) * ?4, SUM(b.amount) * ?4)
             FROM bill_references b JOIN vouchers v ON v.id = b.voucher_id
             WHERE b.company_id = ?1 AND b.ledger_id = ?2 AND b.kind != 'On Account'
             GROUP BY lower(trim(b.name))
             HAVING MIN(SUM(CASE WHEN v.date <= ?3 THEN b.amount ELSE 0 END) * ?4, SUM(b.amount) * ?4) > 0",
        )?;
        let rows = statement.query_map(params![company, party, as_of, sign], |r| {
            Ok(PartyBill {
                source: BillSource::Reference,
                number: r.get(0)?,
                date: r.get(1)?,
                due_date: r.get(2)?,
                outstanding: r.get::<_, i64>(3)?.into(),
            })
        })?;
        for bill in rows {
            let bill = bill?;
            if !bills
                .iter()
                .any(|known| known.number.eq_ignore_ascii_case(bill.number.trim()))
            {
                bills.push(bill);
            }
        }
        bills.sort_by(|a, b| (&a.date, &a.number).cmp(&(&b.date, &b.number)));
        Ok(bills)
    }

    pub fn add_bill_references(
        &mut self,
        company: i64,
        voucher: i64,
        bills: &[BillReference],
    ) -> Result<()> {
        for bill in bills {
            add_bill_reference(&self.conn, company, voucher, bill)?;
        }
        Ok(())
    }

    /// Save one receipt or payment. Returns the voucher.
    pub fn post_party_money(&mut self, company: i64, money: &PartyReceipt) -> Result<i64> {
        if money.on_account < 0 {
            return Err(Error::Validation(
                "The bills add up to more than the money".into(),
            ));
        }
        let targets: Vec<BillSettlementAllocation> = money
            .bills
            .iter()
            .filter_map(|(bill, amount)| match bill.source {
                BillSource::Invoice(target) => Some(BillSettlementAllocation {
                    target,
                    amount: *amount,
                }),
                BillSource::Reference => None,
            })
            .collect();
        if money.bills.is_empty() {
            if !money.discounts.is_empty() {
                return Err(Error::Validation(
                    "Choose the bills the discount is for".into(),
                ));
            }
            let advance = self.post_party_advance(
                company,
                &AdvanceDraft {
                    kind: money.kind,
                    party_ledger_id: money.party_ledger_id,
                    bank_ledger_id: money.bank_ledger_id,
                    date: money.date.clone(),
                    reference: money.reference.clone(),
                    amount: money.on_account,
                    narration: money.narration.clone(),
                },
            )?;
            return Ok(self.conn.read_row(
                "SELECT voucher_id FROM party_advances WHERE id = ?1",
                [advance],
                |r| r.get(0),
            )?);
        }
        if targets.len() == money.bills.len() {
            return self.settle_party(
                company,
                &PartyMoney {
                    bank_ledger_id: money.bank_ledger_id,
                    date: &money.date,
                    reference: &money.reference,
                    narration: &money.narration,
                    bills: &targets,
                    on_account: money.on_account,
                    discounts: &money.discounts,
                },
            );
        }
        if !targets.is_empty() {
            return Err(Error::Validation(
                "Invoices and bills of ordinary vouchers need separate receipts or payments".into(),
            ));
        }
        self.settle_references(company, money)
    }

    fn settle_references(&mut self, company: i64, money: &PartyReceipt) -> Result<i64> {
        let total = money.bills.iter().map(|(_, amount)| amount).sum::<i64>() + money.on_account;
        let sign = if money.kind == InvoiceKind::Sale {
            1
        } else {
            -1
        };
        let discount: i64 = money.discounts.iter().map(|d| d.amount).sum();
        let mut postings = vec![
            Posting {
                ledger_id: money.bank_ledger_id,
                amount: (total - discount) * sign,
            },
            Posting {
                ledger_id: money.party_ledger_id,
                amount: -total * sign,
            },
        ];
        postings.extend(money.discounts.iter().map(|d| Posting {
            ledger_id: d.ledger_id,
            amount: d.amount * sign,
        }));
        let written_off = matches!(
            crate::inventory::ledger_category(&self.conn, company, money.bank_ledger_id)?,
            crate::Category::Income | crate::Category::Expense
        );
        let id = self.post_voucher_draft(
            company,
            VoucherDraft {
                kind: if written_off {
                    VoucherKind::Journal
                } else if money.kind == InvoiceKind::Sale {
                    VoucherKind::Receipt
                } else {
                    VoucherKind::Payment
                },
                reference: &money.reference,
                date: &money.date,
                narration: &money.narration,
                postings: &postings,
                party_lines: &[1],
            },
        )?;
        let tx = self.conn.transaction()?;
        let entry = |kind: &str, name: &str, amount: i64| {
            add_bill_reference(
                &tx,
                company,
                id,
                &BillReference {
                    ledger_id: money.party_ledger_id,
                    kind: kind.into(),
                    name: name.into(),
                    amount: -amount * sign,
                    bill_date: None,
                    due_date: None,
                },
            )
        };
        for (bill, amount) in &money.bills {
            entry("Agst Ref", &bill.number, *amount)?;
        }
        if money.on_account > 0 {
            entry("On Account", "", money.on_account)?;
        }
        tx.commit()?;
        Ok(id)
    }
}
