//! Foreign currencies, their rates and vouchers in them.
use super::{arg, done, pair, trade, Arg, Command, Context, Kind::*, Output, AS_OF};
use crate::{
    currencies::{
        format_exchange_rate, parse_exchange_rate, parse_foreign_amount, ForeignCurrency,
        ForeignPosting, ForeignRate, ForeignVoucherDraft,
    },
    foreign_trade::{to_base, to_foreign},
    format_amount,
    inventory::{InvoiceDiscount, InvoiceDraft, InvoiceKind},
    tables::{ColumnKind as Column, ReportTable},
    Error, Result, VoucherKind,
};

pub(super) const CURRENCY: Arg = arg("currency", Text, "Code such as USD, when amounts are in it");
pub(super) const EXCHANGE_RATE: Arg = arg(
    "exchange-rate",
    Text,
    "Rupees for one unit. Defaults to the last rate recorded",
);
const CODE: Arg = arg("currency", Text, "Code such as USD").must().bare();
const DATE: Arg = arg("date", Date, "Defaults to today");

pub(super) const COMMANDS: &[Command] = &[
    Command {
        name: "currency list",
        about: "Foreign currencies with their latest rates",
        writes: false,
        args: &[],
        run: |c| {
            let company = c.company()?;
            let mut table = ReportTable::new(
                "Currencies",
                &c.store.company_name(company)?,
                "",
                &[
                    ("Currency", Column::Text),
                    ("Decimals", Column::Count),
                    ("Rate", Column::Text),
                    ("From", Column::Date),
                ],
            );
            for currency in c.store.foreign_currencies(company)? {
                let rate = c.store.foreign_rate_on(company, &currency, "9999-12-31")?;
                table.push(vec![
                    currency.code.into(),
                    i64::from(currency.decimal_places).into(),
                    rate.as_ref()
                        .map_or(String::new(), |r| format_exchange_rate(r.rate))
                        .into(),
                    rate.map_or(String::new(), |r| r.date).into(),
                ]);
            }
            Ok(Output::Table(table))
        },
    },
    Command {
        name: "currency create",
        about: "Add a foreign currency",
        writes: true,
        args: &[
            CODE,
            arg("decimals", Number, "Decimal places. Defaults to 2"),
            arg("base", Text, "Currency of the books. Defaults to INR"),
        ],
        run: |c| {
            let company = c.company()?;
            if c.store.company_base_currency(company)?.is_none() {
                let base = c.optional("base").unwrap_or("INR").to_owned();
                c.store.set_company_base_currency(company, &base)?;
            }
            let places = u8::try_from(c.number("decimals")?.unwrap_or(2)).unwrap_or(u8::MAX);
            let code = c.text("currency").to_owned();
            done(
                c.store.add_foreign_currency(company, &code, places)?,
                format!("Currency {} added", code.to_uppercase()),
            )
        },
    },
    Command {
        name: "currency rate",
        about: "Record an exchange rate from a date",
        writes: true,
        args: &[
            CODE,
            arg("rate", Text, "Rupees for one unit").must(),
            DATE,
            arg("reason", Text, "Reason"),
        ],
        run: |c| {
            let company = c.company()?;
            let currency = c
                .store
                .foreign_currency_named(company, c.text("currency"))?;
            let date = c.date_or_today("date")?;
            let rate = parse_exchange_rate(c.text("rate"))?;
            let reason = c.optional("reason").unwrap_or("Rate recorded").to_owned();
            done(
                c.store
                    .record_foreign_rate(company, currency.id, &date, rate, &reason)?,
                "Rate recorded",
            )
        },
    },
    Command {
        name: "currency post",
        about: "Post a journal, payment, receipt or transfer with amounts in a foreign currency",
        writes: true,
        args: &[
            CODE,
            arg(
                "type",
                Choice(&["journal", "payment", "receipt", "contra"]),
                "Voucher type",
            )
            .must(),
            DATE,
            arg("debit", Text, "Ledger=amount in the foreign currency")
                .must()
                .many(),
            arg("credit", Text, "Ledger=amount in the foreign currency")
                .must()
                .many(),
            EXCHANGE_RATE,
            arg(
                "rounding",
                Name,
                "Ledger for a paisa left over by the conversion",
            ),
            trade::NUMBER,
            trade::NARRATION,
            arg(
                "bill",
                Text,
                "Party=bill number the voucher starts, for the party's whole amount",
            )
            .many(),
        ],
        run: currency_post,
    },
    Command {
        name: "currency differences",
        about: "Exchange gain or loss of each customer and supplier, realised and unrealised",
        writes: false,
        args: &[AS_OF],
        run: |c| {
            let company = c.company()?;
            let as_of = c.date_or_today("as-of")?;
            let every: Vec<crate::Posting> = c
                .store
                .ledgers(company)?
                .iter()
                .map(|l| crate::Posting {
                    ledger_id: l.id,
                    amount: 1,
                })
                .collect();
            let parties: Vec<i64> = trade::party_lines(c, company, &every)?
                .into_iter()
                .map(|at| every[at].ledger_id)
                .collect();
            Ok(Output::Table(
                c.store
                    .exchange_difference_table(company, &as_of, &parties)?,
            ))
        },
    },
    Command {
        name: "currency balances",
        about: "Balances in foreign currencies with the gain or loss at the latest rate",
        writes: false,
        args: &[AS_OF],
        run: |c| {
            let company = c.company()?;
            let as_of = c.date_or_today("as-of")?;
            Ok(Output::Table(
                c.store.foreign_balance_table(company, &as_of)?,
            ))
        },
    },
    Command {
        name: "currency revalue",
        about: "Bring foreign balances to the latest rate and post the gain or loss",
        writes: true,
        args: &[
            arg("ledger", Name, "Ledger for exchange gain or loss").must(),
            arg("only", Name, "Only this customer, supplier or bank"),
            DATE,
            trade::NUMBER,
        ],
        run: |c| {
            let company = c.company()?;
            let date = c.date_or_today("date")?;
            let ledger = c.ledger(company, "ledger")?;
            let only = c
                .optional("only")
                .map(|name| c.ledger_named(company, name))
                .transpose()?;
            let number = trade::number(c, company, VoucherKind::Journal, &date)?;
            match c
                .store
                .revalue_currencies(company, &date, ledger, &number, only)?
            {
                Some((id, gain)) if gain < 0 => {
                    done(id, format!("Loss of {} posted", format_amount(-gain)))
                }
                Some((id, gain)) => done(id, format!("Gain of {} posted", format_amount(gain))),
                None => done(0, "The balances are at this rate already"),
            }
        },
    },
];

fn currency_post(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    let date = c.date_or_today("date")?;
    let (currency, _) =
        chosen(c, company, &date)?.ok_or_else(|| Error::Validation("Give the currency".into()))?;
    let kind = match c.text("type") {
        "payment" => VoucherKind::Payment,
        "receipt" => VoucherKind::Receipt,
        "contra" => VoucherKind::Transfer,
        _ => VoucherKind::Journal,
    };
    let mut postings = Vec::new();
    for (side, sign) in [("debit", 1), ("credit", -1)] {
        for entry in c.list(side) {
            let (ledger, value) = pair(entry)?;
            postings.push(ForeignPosting {
                ledger_id: c.ledger_named(company, &ledger)?,
                amount: sign
                    * parse_foreign_amount(&value.replace(',', ""), currency.decimal_places)?,
            });
        }
    }
    let draft = ForeignVoucherDraft {
        currency_id: currency.id,
        kind,
        reference: trade::number(c, company, kind, &date)?,
        date,
        narration: c.text("narration").to_owned(),
        rounding_ledger: c
            .optional("rounding")
            .map(|name| c.ledger_named(company, name))
            .transpose()?,
        postings,
    };
    let plan = c.store.preview_foreign_voucher(company, &draft)?;
    let mut bills: Vec<crate::details::BillReference> = Vec::new();
    for entry in c.list("bill") {
        let (party, name) = pair(entry)?;
        let ledger_id = c.ledger_named(company, &party)?;
        let whole: i64 = plan
            .lines()
            .iter()
            .filter(|line| line.ledger_id == ledger_id)
            .map(|line| line.base_amount)
            .sum();
        if whole == 0 || bills.iter().any(|bill| bill.ledger_id == ledger_id) {
            return Err(Error::Validation(format!(
                "Give one bill for {party}, with an amount in the voucher"
            )));
        }
        let kind = if whole > 0 {
            InvoiceKind::Sale
        } else {
            InvoiceKind::Purchase
        };
        if c.store
            .party_bills(company, ledger_id, kind, "9999-12-31")?
            .iter()
            .any(|bill| bill.number.trim().eq_ignore_ascii_case(name.trim()))
        {
            return Err(Error::Validation(format!(
                "{party} already has a bill {name}"
            )));
        }
        bills.push(crate::details::BillReference {
            ledger_id,
            kind: "New Ref".into(),
            name: name.trim().to_owned(),
            amount: whole,
            bill_date: None,
            due_date: None,
        });
    }
    let id = c.store.post_foreign_voucher(company, &plan)?;
    c.store.add_bill_references(company, id, &bills)?;
    done(id, format!("Voucher {} posted", draft.reference))
}

/// The currency and rate of a voucher, when it is not in the books' own.
pub(super) fn chosen(
    c: &mut Context<'_>,
    company: i64,
    date: &str,
) -> Result<Option<(ForeignCurrency, ForeignRate)>> {
    let Some(code) = c.optional("currency").map(str::to_owned) else {
        if c.optional("exchange-rate").is_some() {
            return Err(Error::Validation("Give the currency of the rate".into()));
        }
        return Ok(None);
    };
    let currency = c.store.foreign_currency_named(company, &code)?;
    let given = c
        .optional("exchange-rate")
        .map(parse_exchange_rate)
        .transpose()?;
    let rate = c.store.voucher_rate(company, &currency, date, given)?;
    Ok(Some((currency, rate)))
}

/// Turn a draft written in a foreign currency into the books' own. Returns
/// what it came to before and after, without tax worked out later.
pub(super) fn convert_invoice(draft: &mut InvoiceDraft, rate: i64) -> Result<(i64, i64)> {
    let small = |total: i128| {
        i64::try_from(total).map_err(|_| Error::Validation("The invoice is too large".into()))
    };
    let foreign = small(draft.total()?)?;
    // Prices are typed with two decimals whatever the currency has.
    let base = |amount: i64| to_base(amount, rate, 2);
    for line in &mut draft.lines {
        line.unit_price = base(line.unit_price)?;
        if let InvoiceDiscount::Fixed(amount) = &mut line.discount {
            *amount = base(*amount)?;
        }
    }
    for charge in &mut draft.adjustments {
        charge.amount = base(charge.amount)?;
    }
    draft.tax_amount = base(draft.tax_amount)?;
    for tax in &mut draft.additional_taxes {
        tax.amount = base(tax.amount)?;
    }
    Ok((foreign, small(draft.total()?)?))
}

/// The whole of an invoice in its currency: the prices as typed, and the tax
/// added in rupees at the rate.
pub(super) fn invoice_total(
    (foreign, base): (i64, i64),
    total: i64,
    currency: &ForeignCurrency,
    rate: i64,
) -> Result<i64> {
    let hundredths = foreign + to_foreign(total - base, rate, 2)?;
    in_units(hundredths, currency)
}

/// Hundredths as the smallest unit of a currency.
pub(super) fn in_units(hundredths: i64, currency: &ForeignCurrency) -> Result<i64> {
    let units = i128::from(hundredths) * 10_i128.pow(u32::from(currency.decimal_places));
    if units % 100 != 0 {
        return Err(Error::Validation(format!(
            "{} has {} decimal places",
            currency.code, currency.decimal_places
        )));
    }
    i64::try_from(units / 100).map_err(|_| Error::Validation("The amount is too large".into()))
}
