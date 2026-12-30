//! Day-to-day entry: money from and to parties, and changing invoices.
use super::{
    arg,
    lookup::*,
    pair,
    trade::{self, find_invoice, gst_choices, invoice_draft, number, DATE, INVOICE_ARGS, NUMBER},
    Arg, Command, Context,
    Kind::*,
    Output,
};
use crate::sharing::Cached as _;
use crate::{
    cheques::Cheque,
    currencies::{format_foreign_amount, ForeignCurrency, ForeignRate},
    foreign_trade::{scale, to_base, to_foreign},
    format_amount,
    inventory::{InvoiceDraft, InvoiceKind},
    party_money::{PartyBill, PartyReceipt},
    settlement_discounts::SettlementDiscount,
    Category, Error, Result, Store, VoucherKind,
};
use serde_json::{json, Map, Value};
use std::path::Path;

const MONEY: [Arg; 15] = [
    arg("party", Name, "Customer or supplier ledger")
        .must()
        .bare(),
    arg("bank", Name, "Cash or bank ledger").must(),
    arg(
        "amount",
        Amount,
        "Money that changed hands. Defaults to what the bills add up to",
    ),
    arg("bill", Text, "Bill number=amount it settles").many(),
    arg(
        "oldest",
        Flag,
        "Settle the oldest bills with what is not given to a bill",
    ),
    arg(
        "discount",
        Text,
        "Ledger=amount settled without money: a discount, bank charge or TDS receivable",
    )
    .many(),
    arg(
        "advance-gst",
        Text,
        "GST rate, when what stays on account is an advance for a service",
    ),
    DATE,
    NUMBER,
    trade::NARRATION,
    arg("cheque", Text, "Cheque or transfer number"),
    arg(
        "payee",
        Text,
        "Name on the cheque. Defaults to the other ledger",
    ),
    super::currency::CURRENCY,
    super::currency::EXCHANGE_RATE,
    arg(
        "exchange-ledger",
        Name,
        "Post the exchange gain or loss on the bills here. Each --bill amount is then in the foreign currency",
    ),
];
const INVOICE_UPDATE: [Arg; 25] = {
    let mut args = [arg("invoice", Name, "Invoice id or number").must().bare(); 25];
    args[1] = arg(
        "party",
        Name,
        "Another customer or supplier, while nothing is settled",
    );
    let mut index = 2;
    while index < 25 {
        args[index] = INVOICE_ARGS[index - 1];
        index += 1;
    }
    args
};

pub(super) const COMMANDS: &[Command] = &[
    Command {
        name: "party receive",
        about: "Record money from a party. What no bill takes stays on account",
        writes: true,
        args: &MONEY,
        run: |c| money(c, InvoiceKind::Sale),
    },
    Command {
        name: "party pay",
        about: "Record money paid to a party. What no bill takes stays on account",
        writes: true,
        args: &MONEY,
        run: |c| money(c, InvoiceKind::Purchase),
    },
    Command {
        name: "party write-off",
        about: "Settle bills without money: a bad debt goes to an expense, a bill nobody claims to an income. The GST stays payable",
        writes: true,
        args: &[
            arg("party", Name, "Customer or supplier ledger").must(),
            arg("ledger", Name, "Expense or income ledger, such as Bad debts").must(),
            arg("bill", Text, "Bill number=amount").must().many(),
            arg("supplier", Flag, "The bills are from a supplier"),
            DATE,
            NUMBER,
            trade::NARRATION,
        ],
        run: write_off,
    },
    Command {
        name: "invoice update",
        about: "Change an invoice. Giving a line, charge or tax replaces all of them and works out GST again",
        writes: true,
        args: &INVOICE_UPDATE,
        run: invoice_update,
    },
];

/// The bills named with --bill, taken out of the open ones.
fn chosen_bills(
    c: &Context<'_>,
    open: &mut Vec<PartyBill>,
    date: &str,
) -> Result<Vec<(PartyBill, i64)>> {
    let mut bills = Vec::new();
    for entry in c.list("bill") {
        let (name, value) = pair(entry)?;
        let company = c.company()?;
        let theirs = c.store.invoices_by_supplier_number(company, &name)?;
        let at = open
            .iter()
            .position(|bill| bill.number.eq_ignore_ascii_case(&name))
            // The number on the supplier's bill does as well.
            .or_else(|| {
                open.iter().position(|bill| {
                    matches!(bill.source, crate::party_money::BillSource::Invoice(target) if theirs.contains(&target.invoice_id))
                })
            })
            .ok_or_else(|| {
                let known: Vec<String> = open
                    .iter()
                    .take(10)
                    .map(|bill| format!("{} ({})", bill.number, crate::tables::grouped(bill.outstanding, 2, true)))
                    .collect();
                Error::Validation(format!(
                    "{} has no open bill {name} on {date}. {}",
                    c.text("party"),
                    if known.is_empty() { "None is open".into() } else { format!("Open: {}", known.join(", ")) }
                ))
            })?;
        let bill = open.remove(at);
        let value = super::amount(&value)?;
        if value <= 0 || i128::from(value) > bill.outstanding {
            return Err(Error::Validation(format!(
                "Bill {name} has {} open",
                crate::tables::grouped(bill.outstanding, 2, true)
            )));
        }
        bills.push((bill, value));
    }
    Ok(bills)
}

fn write_off(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    let party = c.ledger(company, "party")?;
    let ledger = c.ledger(company, "ledger")?;
    let date = c.date_or_today("date")?;
    let kind = if c.flag("supplier") {
        InvoiceKind::Purchase
    } else {
        InvoiceKind::Sale
    };
    if !c
        .store
        .ledgers(company)?
        .iter()
        .any(|l| l.id == ledger && matches!(l.category, Category::Income | Category::Expense))
    {
        return Err(Error::Validation(
            "Choose an income or expense ledger for what is written off".into(),
        ));
    }
    let mut open = c.store.party_bills(company, party, kind, &date)?;
    let bills = chosen_bills(c, &mut open, &date)?;
    let total: i64 = bills.iter().map(|(_, amount)| amount).sum();
    let number = number(c, company, VoucherKind::Journal, &date)?;
    let narration = match c.text("narration") {
        "" => "Bills written off",
        own => own,
    };
    let receipt = PartyReceipt {
        kind,
        party_ledger_id: party,
        bank_ledger_id: ledger,
        date: date.clone(),
        reference: number.clone(),
        narration: narration.to_owned(),
        bills,
        on_account: 0,
        discounts: Vec::new(),
    };
    let id = c.store.post_party_money(company, &receipt)?;
    Ok(Output::Value(json!({
        "id": id,
        "number": number,
        "date": date,
        "amount": format_amount(total),
        "message": format!("Journal {number} posted"),
    })))
}

/// What a receipt or payment in a foreign currency settles.
struct Realised {
    bills: Vec<(PartyBill, i64)>,
    /// The money, in the books' own currency.
    cash: i64,
    /// The money, in hundredths of the foreign currency.
    foreign: i64,
    on_account: i64,
    /// What the money is worth above what the bills stood at.
    more: i64,
}

/// Settle bills at the rate each was entered at.
fn realise(
    c: &Context<'_>,
    company: i64,
    open: Vec<PartyBill>,
    (currency, rate): &(ForeignCurrency, ForeignRate),
    discount: i64,
) -> Result<Realised> {
    let places = currency.decimal_places;
    let mut open = open
        .into_iter()
        .filter_map(|bill| {
            let known = match bill.source {
                crate::party_money::BillSource::Invoice(target) => {
                    c.store
                        .bill_in_currency(company, target.invoice_id, currency.id)
                }
                crate::party_money::BillSource::Reference => {
                    c.ledger(company, "party").and_then(|party| {
                        c.store
                            .reference_in_currency(company, party, &bill.number, currency.id)
                    })
                }
            };
            match known {
                Ok(Some((base, foreign))) => Some(
                    i64::try_from(bill.outstanding)
                        .map_err(|_| Error::Validation("The bill is too large".into()))
                        .and_then(|left| scale(left, foreign.into(), base.into()))
                        .map(|left| (bill, base, foreign, left)),
                ),
                Ok(None) => None,
                Err(error) => Some(Err(error)),
            }
        })
        .collect::<Result<Vec<_>>>()?;
    let mut bills = Vec::new();
    let mut settled = 0_i64;
    let mut take = |(bill, base, foreign, left): (PartyBill, i64, i64, i64), units: i64| {
        let value = if units == left {
            i64::try_from(bill.outstanding).unwrap_or(i64::MAX)
        } else {
            scale(units, base.into(), foreign.into())?
        };
        settled += value;
        bills.push((bill, value));
        Ok::<(), Error>(())
    };
    let mut used = 0_i64;
    for entry in c.list("bill") {
        let (name, value) = pair(entry)?;
        let theirs = c.store.invoices_by_supplier_number(company, &name)?;
        let at = open
            .iter()
            .position(|one| one.0.number.eq_ignore_ascii_case(&name))
            .or_else(|| {
                open.iter().position(|one| {
                    matches!(one.0.source, crate::party_money::BillSource::Invoice(target) if theirs.contains(&target.invoice_id))
                })
            })
            .ok_or_else(|| {
                Error::Validation(format!(
                    "{} has no open bill {name} in {}",
                    c.text("party"),
                    currency.code
                ))
            })?;
        let one = open.remove(at);
        let units = super::currency::in_units(super::amount(&value)?, currency)?;
        if units <= 0 || units > one.3 {
            return Err(Error::Validation(format!(
                "Bill {name} has {} {} open",
                currency.code,
                format_foreign_amount(one.3, places)
            )));
        }
        used += units;
        take(one, units)?;
    }
    let less = to_foreign(discount, rate.rate, places)?;
    let units = match c.amount("amount")? {
        Some(amount) if amount > 0 => super::currency::in_units(amount, currency)?,
        Some(_) => return Err(Error::Validation("Enter an amount above zero".into())),
        None if used == 0 => {
            return Err(Error::Validation("Give --amount or a --bill".into()));
        }
        None => used - less,
    };
    let mut left = units + less - used;
    if left < 0 {
        return Err(Error::Validation(
            "The bills add up to more than the money".into(),
        ));
    }
    if c.flag("oldest") {
        for one in open {
            let units = one.3.min(left);
            if units > 0 {
                left -= units;
                take(one, units)?;
            }
        }
    }
    let cash = to_base(units, rate.rate, places)?;
    let on_account = to_base(left, rate.rate, places)?;
    let more = if bills.is_empty() {
        0
    } else {
        cash + discount - settled - on_account
    };
    Ok(Realised {
        on_account: if bills.is_empty() { cash } else { on_account },
        bills,
        cash,
        foreign: scale(units, 100, 10_i128.pow(u32::from(places)))?,
        more,
    })
}

fn money(c: &mut Context<'_>, kind: InvoiceKind) -> Result<Output> {
    let company = c.company()?;
    let party = c.ledger(company, "party")?;
    let date = c.date_or_today("date")?;
    let foreign = super::currency::chosen(c, company, &date)?;
    let mut open = c.store.party_bills(company, party, kind, &date)?;
    let exchange = c
        .optional("exchange-ledger")
        .map(|name| c.ledger_named(company, name))
        .transpose()?;
    if exchange.is_some() && foreign.is_none() {
        return Err(Error::Validation(
            "Give --currency with --exchange-ledger".into(),
        ));
    }
    let mut bills = match exchange {
        Some(_) => Vec::new(),
        None => chosen_bills(c, &mut open, &date)?,
    };
    let mut discounts = Vec::new();
    for entry in c.list("discount") {
        let (ledger, value) = pair(entry)?;
        discounts.push(SettlementDiscount {
            ledger_id: c.ledger_named(company, &ledger)?,
            amount: super::amount(&value)?,
        });
    }
    let discount: i64 = discounts.iter().map(|d| d.amount).sum();
    let mut settled: i64 = bills.iter().map(|(_, amount)| amount).sum();
    let realised = match (exchange, &foreign) {
        (Some(_), Some(foreign)) => Some(realise(
            c,
            company,
            std::mem::take(&mut open),
            foreign,
            discount,
        )?),
        _ => None,
    };
    let cash = match c.amount("amount")? {
        _ if realised.is_some() => realised.as_ref().map_or(0, |r| r.cash),
        Some(amount) if amount > 0 => match &foreign {
            Some((_, rate)) => to_base(amount, rate.rate, 2)?,
            None => amount,
        },
        Some(_) => return Err(Error::Validation("Enter an amount above zero".into())),
        None if bills.is_empty() => {
            return Err(Error::Validation("Give --amount or a --bill".into()))
        }
        None => settled - discount,
    };
    let mut left = cash + discount - settled;
    if c.flag("oldest") {
        for bill in open {
            let take = i64::try_from(bill.outstanding)
                .unwrap_or(i64::MAX)
                .min(left);
            if take <= 0 {
                break;
            }
            left -= take;
            settled += take;
            bills.push((bill, take));
        }
    }
    let mut foreign_cash = None;
    let mut gain = 0;
    if let (Some(realised), Some(ledger)) = (realised, exchange) {
        bills = realised.bills;
        settled = bills.iter().map(|(_, amount)| amount).sum();
        left = realised.on_account;
        foreign_cash = Some(realised.foreign);
        if realised.more != 0 {
            discounts.push(SettlementDiscount {
                ledger_id: ledger,
                amount: -realised.more,
            });
        }
        gain = if kind == InvoiceKind::Sale {
            realised.more
        } else {
            -realised.more
        };
    }
    let voucher_kind = if kind == InvoiceKind::Sale {
        VoucherKind::Receipt
    } else {
        VoucherKind::Payment
    };
    let number = number(c, company, voucher_kind, &date)?;
    let receipt = PartyReceipt {
        kind,
        party_ledger_id: party,
        bank_ledger_id: c.ledger(company, "bank")?,
        date: date.clone(),
        reference: number.clone(),
        narration: c.text("narration").to_owned(),
        bills,
        on_account: left,
        discounts,
    };
    let taxed = c
        .optional("advance-gst")
        .map(crate::gst::parse_percent)
        .transpose()?;
    if taxed.is_some() && (kind != InvoiceKind::Sale || left == 0) {
        return Err(Error::Validation(
            "GST on an advance needs money from a customer that no bill takes".into(),
        ));
    }
    let id = c.store.post_party_money(company, &receipt)?;
    if let Some(rate) = taxed {
        c.store.tax_advance(company, id, rate, None)?;
    }
    if let Some((currency, rate)) = foreign {
        let hundredths = match c.amount("amount")?.or(foreign_cash) {
            Some(amount) => amount,
            None => to_foreign(cash, rate.rate, 2)?,
        };
        let mut units = super::currency::in_units(hundredths, &currency)?;
        if discount != 0 {
            units += to_foreign(discount, rate.rate, currency.decimal_places)?;
        }
        let sign = if kind == InvoiceKind::Sale { -1 } else { 1 };
        c.store
            .attach_foreign_amount(company, id, rate.id, party, sign * units)?;
        let bank = c.ledger(company, "bank")?;
        let holds = c
            .store
            .foreign_balances(company, &date)?
            .iter()
            .any(|b| b.ledger_id == bank && b.currency_id == currency.id);
        if holds {
            let units = super::currency::in_units(hundredths, &currency)?;
            c.store
                .attach_foreign_amount(company, id, rate.id, bank, -sign * units)?;
        }
    }
    let mut message = format!("{} {number} posted", voucher_kind.as_str());
    if gain != 0 {
        let word = if gain > 0 { "gain" } else { "loss" };
        message += &format!(" with an exchange {word} of {}", format_amount(gain.abs()));
    }
    if let Some(ledger) = exchange {
        // An earlier revaluation has part of this gain in the books already.
        if c.store.was_revalued(company, party, &date)? {
            let journal = c
                .store
                .next_voucher_number(company, VoucherKind::Journal, &date)?;
            if let Some((_, change)) =
                c.store
                    .revalue_currencies(company, &date, ledger, &journal, Some(party))?
            {
                let word = if change > 0 { "gain" } else { "loss" };
                message += &format!(
                    ". Journal {journal} posts a {word} of {} to allow for the earlier revaluation",
                    format_amount(change.abs())
                );
            }
        }
    }
    if let Some(cheque) = c.optional("cheque") {
        let cheque = Cheque {
            number: cheque.to_owned(),
            date: None,
            payee: c.optional("payee").map(str::to_owned),
            mode: "Cheque".into(),
            drawn_on: String::new(),
        };
        if let Err(e) = c.store.save_cheque(company, id, &cheque) {
            message += &format!(", but the cheque was not recorded: {e}");
        }
    }
    Ok(Output::Value(json!({
        "id": id,
        "number": number,
        "date": date,
        "amount": format_amount(cash),
        "against_bills": format_amount(settled),
        "on_account": format_amount(left),
        "message": message,
    })))
}

fn invoice_update(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    let saved = find_invoice(c, company)?;
    if c.store.is_foreign_voucher(company, saved.voucher_id)? {
        return Err(Error::Validation(
            "An invoice in a foreign currency cannot be changed. Delete it and enter it again"
                .into(),
        ));
    }
    let old = c.store.invoice_draft(company, saved.id)?;
    let anew = ["line", "charge", "tax"]
        .iter()
        .any(|name| !c.list(name).is_empty())
        || c.optional("party").is_some()
        || c.flag("no-gst");
    let party = match c.optional("party") {
        Some(name) => c.ledger_named(company, name)?,
        None => old.party_ledger_id,
    };
    let mut choices = if anew {
        gst_choices(c, company, party)?
    } else {
        None
    };
    if let Some(choices) = &mut choices {
        // What was chosen when the invoice was made still holds.
        let kept = c.store.voucher_details(company, saved.voucher_id)?;
        if party == old.party_ledger_id {
            choices.reverse_charge |= kept.reverse_charge;
            choices.export_with_tax |= old.tax_amount != 0;
            choices.no_credit |= c.store.is_blocked_credit(saved.voucher_id)?;
        }
        if choices.billed.is_none() && party == old.party_ledger_id && c.given("bill-to").is_none()
        {
            choices.billed = c.store.voucher_address(saved.voucher_id, "bill")?;
        }
        if choices.place_of_supply.is_none()
            && c.optional("party").is_none()
            && !kept.place_of_supply.is_empty()
        {
            choices.place_of_supply = Some(kept.place_of_supply);
        }
    }
    let mut draft = if anew {
        let same = c.list("line").is_empty() && c.list("charge").is_empty();
        if same && (choices.is_none() || !c.list("tax").is_empty()) {
            return Err(Error::Validation(
                "Give all the lines and charges again".into(),
            ));
        }
        let mut draft = if same {
            // The same goods for another party. The tax is worked out again.
            let mut draft = old.clone();
            draft.party_ledger_id = party;
            draft.tax_ledger_id = None;
            draft.tax_amount = 0;
            draft.additional_taxes = Vec::new();
            draft.tax_calculation = None;
            draft.adjustments.retain(|one| {
                !matches!(
                    one.description.as_str(),
                    "Round off" | "GST without input credit"
                )
            });
            draft
        } else {
            invoice_draft(c, company, old.kind, party)?
        };
        if c.optional("ledger").is_none() {
            draft.trade_ledger_id = old.trade_ledger_id;
        }
        draft
    } else {
        old.clone()
    };
    keep_unless_given(c, &mut draft, &old)?;
    if anew {
        let before = if draft.party_ledger_id == old.party_ledger_id {
            saved.total
        } else {
            0
        };
        trade::check_limit(c, company, &draft, choices.as_ref(), before)?;
    }
    c.store
        .update_gst_invoice(company, saved.id, &draft, choices.as_ref())?;
    let mut output = trade::created(c, company, saved.id)?;
    if let Output::Value(Value::Object(object)) = &mut output {
        object.insert(
            "message".into(),
            json!(format!("Invoice {} changed", draft.reference)),
        );
    }
    Ok(output)
}

fn keep_unless_given(c: &Context<'_>, draft: &mut InvoiceDraft, old: &InvoiceDraft) -> Result<()> {
    draft.date = c.date("date")?.unwrap_or_else(|| old.date.clone());
    draft.reference = c.optional("number").unwrap_or(&old.reference).to_owned();
    draft.narration = c.given("narration").unwrap_or(&old.narration).to_owned();
    draft.entry_mode = old.entry_mode;
    draft.bill_reference = old.bill_reference.clone();
    draft.due_date = old.due_date.clone();
    draft.credit_days = old.credit_days;
    if c.optional("due").is_some() || c.optional("credit-days").is_some() {
        draft.due_date = c.date("due")?;
        draft.credit_days = c
            .number("credit-days")?
            .map(|days| {
                u32::try_from(days)
                    .map_err(|_| Error::Validation("Credit days must not be negative".into()))
            })
            .transpose()?;
    }
    if let Some(number) = c.optional("supplier-number") {
        draft.external_reference.number = Some(number.to_owned());
    } else {
        draft.external_reference.number = old.external_reference.number.clone();
    }
    draft.external_reference.date = c
        .date("supplier-date")?
        .or_else(|| old.external_reference.date.clone());
    Ok(())
}

/// What an invoice form adds up to, before it is saved.
pub struct InvoicePreview {
    /// Net amount of each line.
    pub lines: Vec<i64>,
    /// Ledger and amount of each tax and of rounding.
    pub additions: Vec<(String, i64)>,
    pub total: i128,
}

/// Work out the taxes and total for the values of "invoice create".
pub fn preview_invoice(
    store: &mut Store,
    company: i64,
    values: &Map<String, Value>,
) -> Result<InvoicePreview> {
    let mut c = Context::new(
        store,
        Path::new(""),
        Some(format!("#{company}")),
        values.clone(),
    );
    let c = &mut c;
    let kind = invoice_kind(c.text("kind"));
    let party = c.ledger(company, "party")?;
    let mut draft = invoice_draft(c, company, kind, party)?;
    let lines = draft
        .lines
        .iter()
        .map(|line| line.net_amount())
        .collect::<Result<_>>()?;
    let given = draft.adjustments.len();
    if let Some(choices) = gst_choices(c, company, party)? {
        draft = c.store.apply_gst(company, &draft, &choices)?.draft;
    }
    let names: std::collections::HashMap<i64, String> = c
        .store
        .ledgers(company)?
        .into_iter()
        .map(|l| (l.id, l.name))
        .collect();
    let name = |id: i64| names.get(&id).cloned().unwrap_or_default();
    let additions = draft
        .tax_ledger_id
        .map(|id| (name(id), draft.tax_amount))
        .into_iter()
        .chain(
            draft
                .additional_taxes
                .iter()
                .map(|t| (name(t.ledger_id), t.amount)),
        )
        .chain(
            draft
                .adjustments
                .iter()
                .skip(given)
                .map(|a| (a.description.clone(), a.amount)),
        )
        .collect();
    Ok(InvoicePreview {
        lines,
        additions,
        total: draft.total()?,
    })
}

/// A saved voucher as the entry screen fills it in.
pub enum SavedEntry {
    /// The values of "invoice update".
    Invoice(Map<String, Value>),
    Voucher(crate::Voucher),
    /// An invoice with details that only its own screen shows.
    Detailed(i64),
}

pub fn saved_entry(store: &mut Store, company: i64, voucher: i64) -> Result<SavedEntry> {
    use rusqlite::OptionalExtension;
    let invoice: Option<i64> = store
        .conn
        .read_row(
            "SELECT id FROM invoices WHERE company_id = ?1 AND voucher_id = ?2",
            [company, voucher],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(id) = invoice {
        return Ok(match invoice_values(store, company, id, voucher)? {
            Some(values) => SavedEntry::Invoice(values),
            None => SavedEntry::Detailed(id),
        });
    }
    if store.is_invoice_voucher(company, voucher)? {
        return Err(Error::Validation(
            "This voucher settles bills, pays salaries or belongs to another document. Reverse it and enter it again".into(),
        ));
    }
    store
        .voucher(company, voucher)?
        .map(SavedEntry::Voucher)
        .ok_or_else(|| Error::Validation("The voucher is gone".into()))
}

/// The values that would create an invoice again, if they add up to the same.
fn invoice_values(
    store: &mut Store,
    company: i64,
    invoice: i64,
    voucher: i64,
) -> Result<Option<Map<String, Value>>> {
    use crate::{format_quantity, inventory::InvoiceDiscount};
    let draft = store.invoice_draft(company, invoice)?;
    if !draft.bill_splits.is_empty()
        || draft.bill_reference.is_some()
        || draft.lines.iter().any(|line| {
            !line.extra_allocations.is_empty()
                || line.billed_quantity.is_some_and(|q| q > line.quantity)
        })
    {
        return Ok(None);
    }
    let names: std::collections::HashMap<i64, String> = store
        .ledgers(company)?
        .into_iter()
        .map(|l| (l.id, l.name))
        .collect();
    let name = |id: i64| names.get(&id).cloned().unwrap_or_default();
    let items: std::collections::HashMap<i64, String> = store
        .stock_items(company)?
        .into_iter()
        .map(|i| (i.id, i.name))
        .collect();
    let godowns: std::collections::HashMap<i64, String> = store
        .stock_locations(company)?
        .into_iter()
        .map(|l| (l.id, l.name))
        .collect();
    let units = store.item_units(company)?;
    let notes = store.invoice_notes(voucher)?;
    let mut lines = Vec::new();
    for (at, line) in draft.lines.iter().enumerate() {
        let billed = line.billed_quantity.unwrap_or(line.quantity);
        // In the unit it was entered in, while the item still has that one.
        let packed = match &line.rate_basis {
            None => None,
            Some(basis) => {
                let known = units.get(&line.item_id).into_iter().flatten().any(|unit| {
                    unit.0.eq_ignore_ascii_case(&basis.unit) && unit.1 == basis.quantity
                });
                let whole =
                    |quantity: i64| i128::from(quantity) * 1000 % i128::from(basis.quantity) == 0;
                if !known || !whole(billed) || !whole(line.quantity) {
                    return Ok(None);
                }
                Some(basis)
            }
        };
        let count = |quantity: i64| {
            packed.map_or(i128::from(quantity), |basis| {
                i128::from(quantity) * 1000 / i128::from(basis.quantity)
            })
        };
        let mut map = Map::new();
        let mut put = |key: &str, value: String| map.insert(key.into(), json!(value));
        put(
            "item",
            items.get(&line.item_id).cloned().unwrap_or_default(),
        );
        put("qty", format_quantity(count(billed)));
        if let Some(basis) = packed {
            put("unit", basis.unit.clone());
        }
        if let Some(note) = notes.get(at).filter(|note| !note.is_empty()) {
            put("note", note.clone());
        }
        put("rate", format_amount(line.unit_price));
        put(
            "godown",
            godowns.get(&line.location_id).cloned().unwrap_or_default(),
        );
        match &line.discount {
            InvoiceDiscount::None => None,
            InvoiceDiscount::Percent(rate) => put("discount", format!("{rate}%")),
            InvoiceDiscount::Fixed(amount) => put("discount", format_amount(*amount)),
        };
        if line.quantity > billed {
            put("free", format_quantity(count(line.quantity - billed)));
        }
        if let Some(ledger) = line.trade_ledger_id {
            put("ledger", name(ledger));
        }
        if let Some(batch) = line.batch_id {
            let name = store
                .stock_batches(company, line.item_id)?
                .into_iter()
                .find(|b| b.id == batch)
                .map(|b| b.name);
            put("batch", name.unwrap_or_default());
        }
        lines.push(Value::Object(map));
    }
    let details = store.voucher_details(company, voucher)?;
    let mut values = Map::new();
    let mut put = |key: &str, value: String| {
        if !value.is_empty() {
            values.insert(key.into(), json!(value));
        }
    };
    put("kind", draft.kind.as_str().to_lowercase());
    put("party", name(draft.party_ledger_id));
    put("ledger", name(draft.trade_ledger_id));
    put("date", draft.date.clone());
    put("number", draft.reference.clone());
    put("narration", draft.narration.clone());
    put("due", draft.due_date.clone().unwrap_or_default());
    put(
        "credit-days",
        draft.credit_days.map(|d| d.to_string()).unwrap_or_default(),
    );
    put(
        "supplier-number",
        draft.external_reference.number.clone().unwrap_or_default(),
    );
    put(
        "supplier-date",
        draft.external_reference.date.clone().unwrap_or_default(),
    );
    put("place-of-supply", details.place_of_supply.clone());
    if details.reverse_charge {
        values.insert("reverse-charge".into(), json!(true));
    }
    if !lines.is_empty() {
        values.insert("line".into(), Value::Array(lines));
    }
    let total = draft.total()?;
    let taxes = |additions: &[(String, i64)]| {
        let mut list = additions.to_vec();
        list.sort();
        list
    };
    let mut before: Vec<(String, i64)> = draft
        .tax_ledger_id
        .map(|id| (name(id), draft.tax_amount))
        .into_iter()
        .chain(
            draft
                .additional_taxes
                .iter()
                .map(|t| (name(t.ledger_id), t.amount)),
        )
        .collect();
    before.sort();
    // The last charge may be what rounded the total.
    let rounding = draft
        .adjustments
        .last()
        .filter(|a| a.amount.abs() < 100)
        .map(|a| a.ledger_id);
    for round_off in [rounding, None] {
        let mut values = values.clone();
        let mut charges = draft.adjustments.as_slice();
        if let Some(ledger) = round_off {
            charges = &charges[..charges.len() - 1];
            values.insert("round-off".into(), json!(name(ledger)));
        }
        if !charges.is_empty() {
            let charges: Vec<Value> = charges
                .iter()
                .map(|a| json!(format!("{}={}", name(a.ledger_id), format_amount(a.amount))))
                .collect();
            values.insert("charge".into(), Value::Array(charges));
        }
        for flag in ["", "export-with-tax", "no-gst"] {
            let mut values = values.clone();
            if !flag.is_empty() {
                values.insert(flag.into(), json!(true));
            }
            let Ok(shown) = preview_invoice(store, company, &values) else {
                continue;
            };
            let mut after = shown.additions;
            if round_off.is_some() {
                after.pop();
            }
            if shown.total == total && taxes(&after) == before {
                return Ok(Some(values));
            }
        }
    }
    Ok(None)
}
