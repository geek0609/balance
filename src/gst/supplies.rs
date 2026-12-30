//! The sales, purchases and notes a GST return is made from.
use super::{
    rates::{state_code, Head, TaxBook},
    registrations::MAIN,
    spread_tax, write_lines, GstLine, TaxTotals,
};
use crate::sharing::Cached as _;
use crate::{
    details::{write_voucher_details, VoucherDetails},
    inventory::{self, InvoiceAdjustment, InvoiceDraft, StockInvoicePosting},
    taxes::InvoiceTaxLine,
    Category, Error, InvoiceKind, Result, Store, VoucherKind,
};
use rusqlite::{params, OptionalExtension};
use std::collections::{hash_map::Entry, BTreeMap, HashMap};

/// One document of a return. Line amounts are positive; the sign says whether
/// the document adds to the period's supplies or takes away from them.
#[derive(Debug, Clone, Default)]
pub struct Supply {
    pub voucher: i64,
    /// Which of the company's registrations made it.
    pub registered_as: i64,
    pub outward: bool,
    /// 1 for an invoice, 1 or -1 for a note.
    pub sign: i64,
    pub note: bool,
    pub number: String,
    pub supplier_number: String,
    pub date: String,
    pub party: String,
    pub gstin: String,
    pub registration: String,
    /// State code of the place of supply, blank when unknown.
    pub pos: String,
    pub interstate: bool,
    pub abroad: bool,
    /// The party has no state, so it counts as local.
    pub stateless: bool,
    /// Its tax may not be claimed as credit.
    pub blocked: bool,
    pub reverse_charge: bool,
    pub original_number: String,
    pub original_date: String,
    pub original_total: i64,
    pub irn: String,
    pub total: i64,
    pub lines: Vec<GstLine>,
}

impl Supply {
    pub fn sez(&self) -> bool {
        self.registration.to_uppercase().contains("SEZ")
    }
    pub fn tax(&self) -> TaxTotals {
        let mut tax = TaxTotals::default();
        for line in &self.lines {
            tax.cgst += line.cgst;
            tax.sgst += line.sgst;
            tax.igst += line.igst;
            tax.cess += line.cess;
        }
        tax
    }
    pub fn taxable(&self) -> i64 {
        self.lines.iter().map(|line| line.taxable).sum()
    }
}

/// How tax is worked out for a new invoice.
#[derive(Debug, Clone, Default)]
pub struct GstChoices {
    /// State name or code. Defaults to the customer's or the company's state.
    pub place_of_supply: Option<String>,
    pub reverse_charge: bool,
    /// Charge IGST on an export or a supply to a SEZ instead of using a bond.
    pub export_with_tax: bool,
    /// The law allows no credit for this purchase, so its tax is cost.
    pub no_credit: bool,
    /// Another address of the party this is billed to, with its own GSTIN.
    pub billed: Option<crate::invoice_extras::PartyAddress>,
    /// Round the total to the nearest rupee using this ledger.
    pub round_off: Option<i64>,
}

/// An invoice with its GST worked out, ready to be saved.
#[derive(Debug, Clone)]
pub struct TaxedInvoice {
    pub draft: InvoiceDraft,
    lines: Vec<GstLine>,
    details: VoucherDetails,
    blocked: bool,
}

struct Party {
    name: String,
    gstin: String,
    registration: String,
    state: Option<&'static str>,
    abroad: bool,
}

impl Store {
    fn gst_party(&self, company: i64, ledger: i64) -> Result<Party> {
        let profile = self.ledger_profile(company, ledger)?;
        let name = self.conn.read_row(
            "SELECT name FROM ledgers WHERE id = ?1 AND company_id = ?2",
            params![ledger, company],
            |r| r.get(0),
        )?;
        let country = profile.country.trim();
        Ok(Party {
            name,
            state: state_code(&profile.region).or_else(|| state_code(&profile.tax_id)),
            abroad: !country.is_empty() && !country.eq_ignore_ascii_case("india"),
            gstin: profile.tax_id.trim().to_uppercase(),
            registration: profile.tax_registration_type,
        })
    }

    /// The state of the registration work is done under.
    pub(super) fn company_state(&self, company: i64) -> Result<Option<&'static str>> {
        Ok(self.state_of(&self.gst_profile(company)?))
    }

    /// Work out GST from the rates in the books, then save the invoice with
    /// its tax and return details in one step.
    pub fn create_gst_invoice(
        &mut self,
        company: i64,
        draft: &InvoiceDraft,
        choices: &GstChoices,
    ) -> Result<i64> {
        let taxed = self.apply_gst(company, draft, choices)?;
        let tx = self.conn.transaction()?;
        let (invoice, voucher) = inventory::insert_direct_invoice(
            &tx,
            company,
            &taxed.draft,
            StockInvoicePosting::Direct,
        )?;
        write_voucher_details(&tx, company, voucher, &taxed.details)?;
        write_lines(&tx, company, voucher, &taxed.lines)?;
        super::payment::mark_blocked(&tx, company, voucher, taxed.blocked)?;
        tx.commit()?;
        Ok(invoice)
    }

    /// Change an invoice. With choices the tax is worked out again, otherwise
    /// the draft's tax and the saved return details stay.
    pub fn update_gst_invoice(
        &mut self,
        company: i64,
        invoice: i64,
        draft: &InvoiceDraft,
        choices: Option<&GstChoices>,
    ) -> Result<()> {
        let voucher: i64 = self.conn.read_row(
            "SELECT voucher_id FROM invoices WHERE id = ?1 AND company_id = ?2",
            params![invoice, company],
            |r| r.get(0),
        )?;
        let chosen = self.chosen_gst_registration();
        let own = self.voucher_registration(voucher)?;
        if chosen.is_some_and(|id| id != own) {
            return Err(Error::Validation(
                "This invoice belongs to another GSTIN. Work under that one to change it".into(),
            ));
        }
        self.registration.set(Some(own));
        let result = self.rewrite_gst_invoice(company, invoice, draft, choices);
        self.registration.set(chosen);
        result
    }

    fn rewrite_gst_invoice(
        &mut self,
        company: i64,
        invoice: i64,
        draft: &InvoiceDraft,
        choices: Option<&GstChoices>,
    ) -> Result<()> {
        let Some(choices) = choices else {
            let voucher: i64 = self.conn.read_row(
                "SELECT voucher_id FROM invoices WHERE id = ?1 AND company_id = ?2",
                params![invoice, company],
                |r| r.get(0),
            )?;
            let kept = self.saved_gst_lines(voucher)?;
            let same = self.invoice_draft(company, invoice)?.total()? == draft.total()?;
            self.update_invoice(company, invoice, draft)?;
            if same && !kept.is_empty() {
                let tx = self.conn.transaction()?;
                write_lines(&tx, company, voucher, &kept)?;
                tx.commit()?;
            }
            return Ok(());
        };
        let mut taxed = self.apply_gst(company, draft, choices)?;
        let voucher: i64 = self.conn.read_row(
            "SELECT voucher_id FROM invoices WHERE id = ?1 AND company_id = ?2",
            params![invoice, company],
            |r| r.get(0),
        )?;
        // Transport and portal details do not come from the lines.
        let old = self.voucher_details(company, voucher)?;
        taxed.details = VoucherDetails {
            party_name: taxed.details.party_name,
            party_gstin: taxed.details.party_gstin,
            party_registration: taxed.details.party_registration,
            place_of_supply: taxed.details.place_of_supply,
            reverse_charge: taxed.details.reverse_charge,
            ..old
        };
        self.update_invoice(company, invoice, &taxed.draft)?;
        self.record_gst(company, invoice, &taxed)
    }

    /// Keep the return details of an invoice made from an order or a note.
    pub fn record_gst(&mut self, company: i64, invoice: i64, taxed: &TaxedInvoice) -> Result<()> {
        let tx = self.conn.transaction()?;
        let voucher = tx.read_row(
            "SELECT voucher_id FROM invoices WHERE id = ?1 AND company_id = ?2",
            params![invoice, company],
            |r| r.get(0),
        )?;
        write_voucher_details(&tx, company, voucher, &taxed.details)?;
        write_lines(&tx, company, voucher, &taxed.lines)?;
        super::payment::mark_blocked(&tx, company, voucher, taxed.blocked)?;
        tx.commit()?;
        Ok(())
    }

    /// Add the tax the books' rates give to an invoice that is not saved yet.
    pub fn apply_gst(
        &self,
        company: i64,
        draft: &InvoiceDraft,
        choices: &GstChoices,
    ) -> Result<TaxedInvoice> {
        let mut choices = choices.clone();
        let mut draft = draft.clone();
        let date = crate::parse_date(&draft.date)?.to_string();
        let sale = draft.kind == InvoiceKind::Sale;
        let business = self.gst_profile(company)?;
        let mut party = self.gst_party(company, draft.party_ledger_id)?;
        if let Some(billed) = &choices.billed {
            if let Some(state) = state_code(&billed.region).or_else(|| state_code(&billed.gstin)) {
                party.state = Some(state);
            }
            party.gstin.clone_from(&billed.gstin);
        }
        let regular = |registration: &str, gstin: &str| {
            !gstin.trim().is_empty()
                && !["Composition", "Unregistered", "Unregistered/Consumer"]
                    .iter()
                    .any(|kind| registration.eq_ignore_ascii_case(kind))
        };
        let home = self.company_state(company)?;
        let place = match &choices.place_of_supply {
            Some(text) => Some(
                state_code(text)
                    .ok_or_else(|| Error::Validation(format!("There is no state named {text}")))?,
            ),
            None if party.abroad && sale => Some("96"),
            None if sale => party.state.or(home),
            None => home,
        };
        let sez = party.registration.to_uppercase().contains("SEZ");
        let supplier = if sale { home } else { party.state };
        let interstate = party.abroad || sez || (supplier.is_some() && supplier != place);
        let charged = !choices.reverse_charge
            && if sale {
                regular(&business.registration_type, &business.tax_id)
                    && (choices.export_with_tax || !(party.abroad || sez))
            } else {
                regular(&party.registration, &party.gstin) && !party.abroad
            };
        if charged && supplier.is_none() {
            return Err(Error::Validation(format!(
                "Set the state of {} first, because it decides between CGST with SGST and IGST",
                if sale { "the company" } else { &party.name }
            )));
        }
        let book = TaxBook::load(&self.conn, company)?;
        let mut lines = Vec::new();
        for line in &draft.lines {
            let billed = line.billed_quantity.unwrap_or(line.quantity);
            let (amount, _) = inventory::discounted_line_amount_with_basis(
                billed,
                line.unit_price,
                &line.discount,
                line.rate_basis.as_ref(),
            )?;
            let ledger = line.trade_ledger_id.unwrap_or(draft.trade_ledger_id);
            lines.push(item_line(
                &book,
                line.item_id,
                ledger,
                billed,
                amount,
                &date,
            ));
        }
        let goods = lines.len();
        let mut charged_to = Vec::new();
        let mut discount = 0_i128;
        for charge in &draft.adjustments {
            let line = charge_line(&book, charge.ledger_id, charge.amount, &date);
            if line.is_none() && charge.amount < 0 && book.is_discount(charge.ledger_id) {
                discount -= i128::from(charge.amount);
            }
            if line.is_some() {
                charged_to.push(charge.ledger_id);
            }
            lines.extend(line);
        }
        // A discount on the bill lowers the value that is taxed.
        let value: i128 = lines.iter().map(|line| i128::from(line.taxable)).sum();
        if discount > 0 && discount <= value {
            let (mut running, mut given) = (0_i128, 0_i128);
            for line in &mut lines {
                running += i128::from(line.taxable);
                let upto = (discount * running * 2 + value) / (value * 2);
                line.taxable -= (upto - given) as i64;
                given = upto;
            }
        }
        // The buyer pays the tax on services from abroad.
        choices.reverse_charge |= !sale
            && party.abroad
            && lines.iter().any(|line| line.services && line.rate != 0)
            && lines.iter().all(|line| line.services || line.taxable == 0);
        let charged = charged && !choices.reverse_charge;
        let mut taxes: BTreeMap<i64, i64> = BTreeMap::new();
        let mut by_rate: BTreeMap<(i64, i64), i128> = BTreeMap::new();
        for line in lines.iter().filter(|l| l.taxability == "Taxable") {
            *by_rate.entry((line.rate, line.cess)).or_default() += i128::from(line.taxable);
        }
        let mut tax = TaxTotals::default();
        let due =
            !(party.abroad || sez) || choices.export_with_tax || (choices.reverse_charge && !sale);
        // Without input credit the tax is part of what the goods cost.
        if choices.no_credit && (sale || choices.reverse_charge) {
            return Err(Error::Validation(
                "Only a purchase the supplier charges tax on can go without credit. For reverse charge use gst reverse-credit".into(),
            ));
        }
        let blocked = choices.no_credit;
        let cost = !sale
            && (blocked
                || ["Composition", "Unregistered", "Unregistered/Consumer"]
                    .iter()
                    .any(|kind| business.registration_type.eq_ignore_ascii_case(kind)));
        for ((rate, cess), taxable) in by_rate {
            let share = |rate: i64| -> Result<i64> {
                i64::try_from((taxable * i128::from(rate) * 2 + 100_000) / 200_000)
                    .map_err(|_| Error::Validation("Tax amount is too large".into()))
            };
            let half = i64::try_from((taxable * i128::from(rate) + 100_000) / 200_000)
                .map_err(|_| Error::Validation("Tax amount is too large".into()))?;
            let heads = if interstate {
                vec![(Head::Integrated, rate, share(rate)?)]
            } else {
                vec![
                    (Head::Central, rate / 2, half),
                    (Head::State, rate / 2, half),
                ]
            };
            for (head, rate, amount) in heads.into_iter().chain([(Head::Cess, cess, share(cess)?)])
            {
                if amount <= 0 || !due {
                    continue;
                }
                match head {
                    Head::Central => tax.cgst += amount,
                    Head::State => tax.sgst += amount,
                    Head::Integrated => tax.igst += amount,
                    Head::Cess => tax.cess += amount,
                }
                if charged && !cost {
                    *taxes.entry(book.tax_ledger(head, sale, rate)?).or_default() += amount;
                }
            }
        }
        if !charged && !choices.reverse_charge {
            tax = TaxTotals::default();
        }
        spread_tax(&mut lines, tax);
        if charged && cost && tax.total() != 0 {
            // The tax on an expense belongs to that expense.
            let mut owners: Vec<(i64, i64)> = vec![(draft.trade_ledger_id, tax.total())];
            for (line, ledger) in lines[goods..].iter().zip(&charged_to) {
                let part = line.cgst + line.sgst + line.igst + line.cess;
                owners[0].1 -= part;
                owners.push((*ledger, part));
            }
            draft
                .adjustments
                .extend(owners.into_iter().filter(|(_, amount)| *amount != 0).map(
                    |(ledger_id, amount)| InvoiceAdjustment {
                        ledger_id,
                        amount,
                        description: "GST without input credit".into(),
                    },
                ));
        }
        if !taxes.is_empty() {
            let mut taxes = taxes.into_iter().map(|(ledger_id, amount)| InvoiceTaxLine {
                ledger_id,
                amount,
                source_rates: Vec::new(),
            });
            let first = taxes.next();
            draft.tax_ledger_id = first.as_ref().map(|t| t.ledger_id);
            draft.tax_amount = first.map_or(0, |t| t.amount);
            draft.additional_taxes = taxes.collect();
            draft.tax_calculation = None;
        }
        if let Some(ledger) = choices.round_off {
            let total: i128 = draft.total()?;
            let difference = (total + 50).div_euclid(100) * 100 - total;
            if difference != 0 {
                draft.adjustments.push(InvoiceAdjustment {
                    ledger_id: ledger,
                    amount: difference as i64,
                    description: "Round off".into(),
                });
            }
        }
        Ok(TaxedInvoice {
            draft,
            lines,
            blocked,
            details: VoucherDetails {
                party_name: party.name,
                party_gstin: party.gstin,
                party_registration: party.registration,
                place_of_supply: place.map(super::state_name).unwrap_or_default().into(),
                reverse_charge: choices.reverse_charge,
                ..Default::default()
            },
        })
    }

    /// Ids and numbers of all sales, purchases and notes.
    pub fn trade_vouchers(&self, company: i64) -> Result<Vec<(i64, String)>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, reference FROM vouchers
             WHERE company_id = ?1 AND kind IN ('Sales', 'Purchase', 'Credit note', 'Debit note') ORDER BY id",
        )?;
        let rows = stmt.query_map([company], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Everything supplied and received in a period, oldest first.
    ///
    /// Those of one registration, as each files its own returns.
    pub fn gst_supplies(&self, company: i64, from: &str, to: &str) -> Result<Vec<Supply>> {
        let own = self.current_registration();
        let mut supplies = self.all_gst_supplies(company, from, to)?;
        supplies.retain(|s| s.registered_as == own);
        Ok(supplies)
    }

    pub(crate) fn all_gst_supplies(
        &self,
        company: i64,
        from: &str,
        to: &str,
    ) -> Result<Vec<Supply>> {
        if let Some(all) = self.recall::<Vec<Supply>>(&format!("supplies {company}"))? {
            let within = all
                .iter()
                .filter(|s| (from..=to).contains(&s.date.as_str()));
            return Ok(within.cloned().collect());
        }
        let name = format!("supplies {company} {from} {to}");
        let found = self.keep(&name, || {
            self.collect_supplies(
                company,
                "v.date BETWEEN ?2 AND ?3",
                params![company, from, to],
            )
        })?;
        Ok(found.to_vec())
    }

    /// Read all documents once, before going through many periods.
    pub(crate) fn gather_supplies(&self, company: i64) -> Result<()> {
        self.keep(&format!("supplies {company}"), || {
            self.collect_supplies(company, "1 = 1", params![company])
        })?;
        Ok(())
    }

    pub fn gst_supply(&self, company: i64, voucher: i64) -> Result<Supply> {
        self.collect_supplies(company, "v.id = ?2", params![company, voucher])?
            .pop()
            .ok_or_else(|| Error::Validation("This voucher is not a sale, purchase or note".into()))
    }

    fn collect_supplies(
        &self,
        company: i64,
        filter: &str,
        values: &[&dyn rusqlite::ToSql],
    ) -> Result<Vec<Supply>> {
        let _steady = self.steady()?;
        let book = TaxBook::load(&self.conn, company)?;
        let marked = self.voucher_registrations(company)?;
        let mut homes = HashMap::from([(MAIN, self.state_of(&self.company_profile(company)?))]);
        for r in self.gst_registrations(company)? {
            homes.insert(r.id, state_code(&r.state));
        }
        // The journal that undoes a note or a plain voucher counts too.
        let mut stmt = self.conn.prepare(&format!(
            "SELECT v.id, v.kind, v.reference, v.date,
                    i.id, i.kind, COALESCE(i.external_reference, ''),
                    COALESCE(ir.invoice_id, cn.invoice_id, cr.invoice_id),
                    COALESCE((SELECT voucher_id FROM invoices WHERE id = ir.invoice_id),
                             cr.voucher_id, vr.original_voucher_id),
                    cn.id
             FROM vouchers v
             LEFT JOIN invoices i ON i.voucher_id = v.id
             LEFT JOIN invoice_reversals ir ON ir.reversal_voucher_id = v.id
             LEFT JOIN invoice_credit_notes cn ON cn.voucher_id = v.id
             LEFT JOIN invoice_credit_notes cr ON cr.reversal_voucher_id = v.id
             LEFT JOIN voucher_reversals vr ON vr.reversal_voucher_id = v.id
             WHERE v.company_id = ?1 AND {filter}
               AND (v.kind IN ('Sales', 'Purchase', 'Credit note', 'Debit note')
                    OR cr.id IS NOT NULL OR vr.id IS NOT NULL)
             ORDER BY v.date, v.id"
        ))?;
        struct Found {
            id: i64,
            number: String,
            date: String,
            invoice: Option<(i64, InvoiceKind)>,
            supplier_number: String,
            linked: Option<i64>,
            undoes: Option<i64>,
            credit: Option<i64>,
        }
        let mut found = Vec::new();
        let mut rows = stmt.query(values)?;
        while let Some(r) = rows.next()? {
            found.push(Found {
                id: r.get(0)?,
                number: r.get(2)?,
                date: r.get(3)?,
                invoice: match (r.get::<_, Option<i64>>(4)?, r.get::<_, Option<String>>(5)?) {
                    (Some(id), Some(kind)) => Some((id, InvoiceKind::parse(&kind)?)),
                    _ => None,
                },
                supplier_number: r.get(6)?,
                linked: r.get(7)?,
                undoes: r.get(8)?,
                credit: r.get(9)?,
            });
        }
        let mut parties: HashMap<i64, Party> = HashMap::new();
        let mut supplies = Vec::new();
        for f in found {
            let postings = self.gst_postings(f.id)?;
            let source = f.undoes.unwrap_or(f.id);
            let registered_as = marked.get(&f.id).copied().unwrap_or(MAIN);
            let home = homes.get(&registered_as).copied().flatten();
            let original_kind: String =
                self.conn
                    .read_row("SELECT kind FROM vouchers WHERE id = ?1", [source], |r| {
                        r.get(0)
                    })?;
            let kind = VoucherKind::parse(&original_kind)?;
            if !matches!(
                kind,
                VoucherKind::Sales
                    | VoucherKind::Purchase
                    | VoucherKind::CreditNote
                    | VoucherKind::DebitNote
            ) {
                continue;
            }
            let trade: i64 = postings
                .iter()
                .filter(|(ledger, _, _)| {
                    book.ledgers
                        .get(ledger)
                        .is_some_and(|l| l.category == Category::Income)
                })
                .map(|(_, amount, _)| amount.abs())
                .sum();
            let bought: i64 = postings
                .iter()
                .filter(|(ledger, _, _)| {
                    book.ledgers
                        .get(ledger)
                        .is_some_and(|l| l.category == Category::Expense)
                })
                .map(|(_, amount, _)| amount.abs())
                .sum();
            let outward = match kind {
                VoucherKind::Sales => true,
                VoucherKind::Purchase => false,
                VoucherKind::CreditNote => trade >= bought,
                _ => trade > bought,
            };
            let mut sign = match kind {
                VoucherKind::Sales | VoucherKind::Purchase => 1,
                VoucherKind::CreditNote if outward => -1,
                VoucherKind::DebitNote if !outward => -1,
                _ => 1,
            };
            if f.undoes.is_some() {
                sign = -sign;
            }
            let party_ledger = match f.invoice.as_ref().map(|i| i.0).or(f.linked) {
                Some(invoice) => Some(self.conn.read_row(
                    "SELECT party_ledger_id FROM invoices WHERE id = ?1",
                    [invoice],
                    |r| r.get::<_, i64>(0),
                )?),
                None => postings
                    .iter()
                    .filter(|(ledger, _, _)| {
                        book.ledgers.get(ledger).is_some_and(|l| {
                            l.head.is_none()
                                && matches!(l.category, Category::Asset | Category::Liability)
                        })
                    })
                    .max_by_key(|(_, amount, party)| (*party, amount.abs()))
                    .map(|(ledger, _, _)| *ledger),
            };
            let details = {
                let own = self.voucher_details(company, f.id)?;
                if own == VoucherDetails::default() && source != f.id {
                    self.voucher_details(company, source)?
                } else {
                    own
                }
            };
            let mut supply = Supply {
                voucher: f.id,
                registered_as,
                outward,
                sign,
                note: f.undoes.is_some()
                    || matches!(kind, VoucherKind::CreditNote | VoucherKind::DebitNote),
                number: f.number,
                supplier_number: f.supplier_number,
                date: f.date,
                reverse_charge: details.reverse_charge,
                original_number: details.original_number.clone(),
                original_date: details.original_date.clone(),
                irn: details.irn.clone(),
                party: details.party_name.clone(),
                gstin: details.party_gstin.clone(),
                registration: details.party_registration.clone(),
                ..Default::default()
            };
            let mut party_state = state_code(&details.party_gstin);
            if let Some(ledger) = party_ledger {
                let party = match parties.entry(ledger) {
                    Entry::Occupied(known) => known.into_mut(),
                    Entry::Vacant(slot) => slot.insert(self.gst_party(company, ledger)?),
                };
                if supply.party.is_empty() {
                    supply.party.clone_from(&party.name);
                }
                // Details saved with the voucher win over today's ledger.
                if details == VoucherDetails::default() {
                    supply.gstin.clone_from(&party.gstin);
                }
                if supply.registration.is_empty() {
                    supply.registration.clone_from(&party.registration);
                }
                party_state = party_state.or(party.state);
                supply.abroad = party.abroad;
                supply.total = postings
                    .iter()
                    .filter(|(id, _, _)| *id == ledger)
                    .map(|(_, amount, _)| amount)
                    .sum::<i64>()
                    .abs();
            }
            if supply.total == 0 {
                supply.total = postings.iter().map(|(_, a, _)| (*a).max(0)).sum();
            }
            let mut charged = Vec::new();
            if let Some(invoice) = f.linked {
                let original = self
                    .conn
                    .read_row(
                        "SELECT v.id, v.reference, v.date, COALESCE((SELECT ABS(SUM(p.amount)) FROM postings p
                            WHERE p.voucher_id = v.id AND p.ledger_id = i.party_ledger_id), 0)
                         FROM invoices i JOIN vouchers v ON v.id = i.voucher_id WHERE i.id = ?1",
                        [invoice],
                        |r| {
                            Ok((
                                r.get::<_, i64>(0)?,
                                r.get::<_, String>(1)?,
                                r.get::<_, String>(2)?,
                                r.get::<_, i64>(3)?,
                            ))
                        },
                    )
                    .optional()?;
                if let Some((voucher, number, date, total)) = original {
                    if supply.original_number.is_empty() {
                        supply.original_number = number;
                        supply.original_date = date;
                    }
                    supply.original_total = total;
                    // A note follows the invoice's place of supply.
                    let first = self.voucher_details(company, voucher)?;
                    if details.place_of_supply.is_empty() {
                        supply.pos = state_code(&first.place_of_supply).unwrap_or("").into();
                    }
                    supply.reverse_charge |= first.reverse_charge;
                    if !outward && first.reverse_charge {
                        charged = self.saved_gst_lines(voucher)?;
                        supply.blocked = self.is_blocked_credit(voucher)?;
                    }
                }
            }
            let place = if supply.pos.is_empty() {
                state_code(&details.place_of_supply).or(if supply.abroad && outward {
                    Some("96")
                } else if outward {
                    party_state.or(home)
                } else {
                    home
                })
            } else {
                state_code(&supply.pos)
            };
            supply.pos = place.unwrap_or_default().into();
            supply.blocked |= self.is_blocked_credit(source)?;
            supply.stateless = !supply.abroad
                && party_state.is_none()
                && party_ledger.is_some_and(|id| !book.is_till(id));
            let supplier = if outward { home } else { party_state };
            supply.interstate = supply.abroad
                || supply.sez()
                || (supplier.is_some() && place.is_some() && supplier != place);
            if !outward && !supply.abroad && !supply.sez() {
                // Tally keeps the supplier's own state as the place here.
                supply.interstate = supplier.is_some() && home.is_some() && supplier != home;
            }
            supply.lines = match self.saved_gst_lines(source)? {
                saved if !saved.is_empty() => saved,
                _ => {
                    let invoice = match f.undoes {
                        Some(_) => self
                            .conn
                            .read_row(
                                "SELECT id FROM invoices WHERE voucher_id = ?1",
                                [source],
                                |r| r.get(0),
                            )
                            .optional()?,
                        None => f.invoice.as_ref().map(|i| i.0),
                    };
                    let source_postings = if source == f.id {
                        postings
                    } else {
                        self.gst_postings(source)?
                    };
                    self.derived_lines(
                        company,
                        &book,
                        invoice,
                        f.credit.zip(f.linked),
                        &source_postings,
                        party_ledger,
                        &supply.date,
                    )?
                }
            };
            if supply.lines.is_empty() {
                continue;
            }
            return_reverse_charge(&mut supply.lines, &charged);
            supplies.push(supply);
        }
        Ok(supplies)
    }

    fn gst_postings(&self, voucher: i64) -> Result<Vec<(i64, i64, bool)>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT ledger_id, amount, COALESCE(is_party, 0) FROM postings WHERE voucher_id = ?1 ORDER BY id",
        )?;
        let rows = stmt.query_map([voucher], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    fn saved_gst_lines(&self, voucher: i64) -> Result<Vec<GstLine>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT description, hsn, supply_type = 'Services', quantity, unit, taxable, taxability, rate, cgst, sgst, igst, cess
             FROM gst_lines WHERE voucher_id = ?1 ORDER BY id",
        )?;
        let rows = stmt.query_map([voucher], |r| {
            Ok(GstLine {
                description: r.get(0)?,
                hsn: r.get(1)?,
                services: r.get(2)?,
                quantity: r.get(3)?,
                unit: r.get(4)?,
                taxable: r.get(5)?,
                taxability: r.get(6)?,
                rate: r.get(7)?,
                cgst: r.get(8)?,
                sgst: r.get(9)?,
                igst: r.get(10)?,
                cess: r.get(11)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Lines of a voucher made without the GST options, from its items,
    /// ledgers and tax postings.
    fn derived_lines(
        &self,
        company: i64,
        book: &TaxBook,
        invoice: Option<i64>,
        credited: Option<(i64, i64)>,
        postings: &[(i64, i64, bool)],
        party: Option<i64>,
        date: &str,
    ) -> Result<Vec<GstLine>> {
        let mut tax = TaxTotals::default();
        let toward_party = postings
            .iter()
            .filter(|(ledger, _, _)| Some(*ledger) == party)
            .map(|(_, amount, _)| amount)
            .sum::<i64>()
            > 0;
        let mut charges = Vec::new();
        for (ledger, amount, _) in postings {
            let Some(facts) = book.ledgers.get(ledger) else {
                continue;
            };
            let toward = (*amount > 0) == toward_party;
            match facts.head {
                Some(_) if toward => {}
                Some(Head::Central) => tax.cgst += amount.abs(),
                Some(Head::State) => tax.sgst += amount.abs(),
                Some(Head::Integrated) => tax.igst += amount.abs(),
                Some(Head::Cess) => tax.cess += amount.abs(),
                None if matches!(facts.category, Category::Income | Category::Expense) => {
                    charges.push((*ledger, if toward { -amount.abs() } else { amount.abs() }));
                }
                None => {}
            }
        }
        let mut lines = Vec::new();
        if let Some(invoice) = invoice.or(credited.map(|(_, invoice)| invoice)) {
            let trade: i64 = self.conn.read_row(
                "SELECT trade_ledger_id FROM invoices WHERE id = ?1",
                [invoice],
                |r| r.get(0),
            )?;
            let mut stmt = self.conn.prepare_cached(
                "SELECT item_id, COALESCE(billed_quantity, quantity), amount, COALESCE(trade_ledger_id, ?2)
                 FROM invoice_lines WHERE invoice_id = ?1 ORDER BY id",
            )?;
            let mut rows = stmt.query(params![invoice, trade])?;
            while let Some(r) = rows.next()? {
                lines.push(item_line(
                    book,
                    r.get(0)?,
                    r.get(3)?,
                    r.get(1)?,
                    r.get(2)?,
                    date,
                ));
            }
            let mut stmt = self.conn.prepare_cached(
                "SELECT ledger_id, amount FROM invoice_adjustments WHERE invoice_id = ?1 ORDER BY id",
            )?;
            let mut rows = stmt.query([invoice])?;
            let services_only = lines.is_empty();
            while let Some(r) = rows.next()? {
                let (ledger, amount) = (r.get(0)?, r.get(1)?);
                match charge_line(book, ledger, amount, date) {
                    Some(line) => lines.push(line),
                    None if services_only && amount > 0 => {
                        lines.push(plain_line(book, ledger, amount));
                    }
                    None => {}
                }
            }
            if let Some((note, _)) = credited {
                let returned = self.invoice_return_lines(company, note)?;
                if !returned.is_empty() {
                    let sold = std::mem::take(&mut lines);
                    for back in returned {
                        let line = sold.iter().find(|line| line.description == back.item);
                        lines.push(GstLine {
                            quantity: back.quantity,
                            taxable: back.net_amount,
                            ..line.cloned().unwrap_or_default()
                        });
                    }
                    spread_tax(&mut lines, tax);
                    return Ok(lines);
                }
                scale(&mut lines, charges.iter().map(|(_, amount)| *amount).sum());
            }
        } else {
            for (ledger, amount) in charges {
                if amount > 0 {
                    lines.push(
                        charge_line(book, ledger, amount, date)
                            .unwrap_or_else(|| plain_line(book, ledger, amount)),
                    );
                }
            }
        }
        spread_tax(&mut lines, tax);
        Ok(lines)
    }
}

/// The supplier charges no tax under reverse charge, so a note against such a
/// bill holds none. It takes back the same share of the bill's tax.
fn return_reverse_charge(lines: &mut [GstLine], charged: &[GstLine]) {
    if lines
        .iter()
        .any(|l| l.cgst != 0 || l.sgst != 0 || l.igst != 0 || l.cess != 0)
    {
        return;
    }
    for line in lines {
        let Some(first) = charged
            .iter()
            .find(|first| first.description == line.description && first.taxable != 0)
        else {
            continue;
        };
        let share = |tax: i64| -> i64 {
            let (whole, over) = (
                i128::from(tax) * i128::from(line.taxable),
                i128::from(first.taxable),
            );
            ((whole * 2 + over) / (over * 2)) as i64
        };
        (line.cgst, line.sgst, line.igst, line.cess) = (
            share(first.cgst),
            share(first.sgst),
            share(first.igst),
            share(first.cess),
        );
    }
}

/// Share a note's value over the lines of the invoice it reduces. How much
/// was returned is not known here, so quantities are left out.
fn scale(lines: &mut Vec<GstLine>, reduction: i64) {
    let total: i128 = lines.iter().map(|line| i128::from(line.taxable)).sum();
    let full = i128::from(reduction) == total;
    let (mut running, mut given) = (0_i128, 0_i64);
    for line in lines.iter_mut() {
        running += i128::from(line.taxable);
        let upto = if total == 0 {
            0
        } else {
            (i128::from(reduction) * running / total) as i64
        };
        line.taxable = upto - given;
        given = upto;
        if !full {
            line.quantity = 0;
        }
    }
    lines.retain(|line| line.taxable != 0);
}

fn item_line(
    book: &TaxBook,
    item: i64,
    ledger: i64,
    quantity: i64,
    taxable: i64,
    date: &str,
) -> GstLine {
    let rate = book
        .rate(Some(item), Some(ledger), date)
        .unwrap_or_default()
        .at_price(if quantity == 0 {
            0
        } else {
            i128::from(taxable.abs()) * 1000 / i128::from(quantity.abs())
        });
    let facts = book.items.get(&item);
    GstLine {
        description: facts.map(|f| f.name.clone()).unwrap_or_default(),
        services: facts.is_some_and(|f| f.services) || rate.hsn.starts_with("99"),
        quantity,
        unit: facts.map_or_else(String::new, |f| {
            if f.unit_code.is_empty() {
                f.unit.clone()
            } else {
                f.unit_code.clone()
            }
        }),
        ..rated(rate, taxable)
    }
}

/// A charge counts as a supply when its ledger has a rate. A round-off does not.
fn charge_line(book: &TaxBook, ledger: i64, taxable: i64, date: &str) -> Option<GstLine> {
    let rate = book.rate(None, Some(ledger), date)?;
    Some(GstLine {
        description: book.ledgers.get(&ledger)?.name.clone(),
        services: true,
        ..rated(rate, taxable)
    })
}

fn plain_line(book: &TaxBook, ledger: i64, taxable: i64) -> GstLine {
    GstLine {
        description: book
            .ledgers
            .get(&ledger)
            .map(|l| l.name.clone())
            .unwrap_or_default(),
        services: true,
        taxability: "Taxable".into(),
        taxable,
        ..Default::default()
    }
}

fn rated(rate: super::Rate, taxable: i64) -> GstLine {
    GstLine {
        hsn: rate.hsn,
        taxable,
        taxability: if rate.taxability.is_empty() {
            "Taxable".into()
        } else {
            rate.taxability
        },
        rate: rate.rate,
        // Holds the cess rate until the tax is shared out.
        cess: rate.cess,
        ..Default::default()
    }
}
