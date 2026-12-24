//! Income tax deducted or collected at source.
use super::{amount, arg, done, lookup::*, trade, Command, Context, Kind::*, Output, FROM, TO};
use crate::{
    format_amount,
    gst::{format_percent, parse_percent},
    inventory::InvoiceKind,
    tables::{ColumnKind as Column, ReportTable},
    tds::{common_collections, common_sections, Deduction, Section},
    Error, Result, VoucherKind,
};
use serde_json::json;

const LIMIT: &str = "Amount, or none";

pub(super) const COMMANDS: &[Command] = &[
    Command {
        name: "tds setup",
        about: "Add the common TDS and TCS sections for bills from April 2026. Check the rates and limits before using them",
        writes: true,
        args: &[
            arg("ledger", Name, "Liability ledger the tax is owed on, such as TDS Payable").must(),
            arg("tcs-ledger", Name, "Liability ledger for tax collected from customers. Adds the TCS sections too"),
        ],
        run: |c| {
            let company = c.company()?;
            let ledger = c.ledger(company, "ledger")?;
            let known = c.store.tds_sections(company)?;
            let mut sections = common_sections(ledger);
            if c.optional("tcs-ledger").is_some() {
                sections.extend(common_collections(c.ledger(company, "tcs-ledger")?));
            }
            sections.retain(|s| !known.iter().any(|k| k.name.eq_ignore_ascii_case(&s.name)));
            c.store.save_tds_sections(company, &sections)?;
            Ok(Output::Value(json!({
                "message": format!("{} sections added", sections.len()),
                "note": "Rates and limits come from published summaries, not the Act itself. Check them with your accountant. See tds sections",
            })))
        },
    },
    Command {
        name: "tds sections",
        about: "Sections with their rates and limits",
        writes: false,
        args: &[],
        run: sections,
    },
    Command {
        name: "tds section",
        about: "Add a TDS or TCS section or change its rates and limits",
        writes: true,
        args: &[
            arg("name", Text, "Name, such as Contracts").must().bare(),
            arg("tax", Choice(&["tds", "tcs"]), "Deducted from suppliers or collected from customers. Defaults to tds"),
            arg("rate", Text, "Percent for everyone"),
            arg("individual-rate", Text, "Percent for individuals and Hindu undivided families"),
            arg("no-pan-rate", Text, "Least percent without a PAN"),
            arg("code", Text, "Payment code for everyone"),
            arg("individual-code", Text, "Payment code for individuals"),
            arg("bill-limit", Text, LIMIT),
            arg("month-limit", Text, LIMIT),
            arg("year-limit", Text, LIMIT),
            arg("excess-only", Choice(&["yes", "no"]), "Tax only what is above the yearly limit"),
            arg("ledger", Name, "Liability ledger the tax is owed on"),
        ],
        run: section_save,
    },
    Command {
        name: "tds deduct",
        about: "Record a bill or payment and post the tax on it. Record those below the limits too, so that yearly totals are right",
        writes: true,
        args: &[
            arg("section", Text, "Section name").must(),
            arg("invoice", Name, "Invoice the tax is for. Gives the party, date and amount before GST"),
            arg("party", Name, "Party, when there is no invoice"),
            arg("amount", Amount, "Amount before GST. Defaults to the invoice"),
            trade::DATE,
            arg("tax", Amount, "Use this tax instead, such as with a lower rate certificate"),
            trade::NUMBER,
            trade::NARRATION,
        ],
        run: deduct,
    },
    Command {
        name: "tds deposit",
        about: "Pay the tax recorded up to a day with a challan",
        writes: true,
        args: &[
            arg("up-to", Date, "Include tax up to this day").must(),
            arg("bank", Name, "Bank ledger").must(),
            arg("challan", Text, "Challan serial number").must(),
            arg("branch-code", Text, "BSR code of the bank branch"),
            arg("section", Text, "One section only"),
            trade::DATE,
            trade::NUMBER,
        ],
        run: |c| {
            let company = c.company()?;
            let section = c
                .optional("section")
                .map(|name| section(c, company, name))
                .transpose()?;
            let up_to = c.date_or_today("up-to")?;
            let bank = c.ledger(company, "bank")?;
            let date = c.date_or_today("date")?;
            let number = number(c, company, VoucherKind::Payment, &date)?;
            let (challan, branch) = (c.text("challan").to_owned(), c.text("branch-code").to_owned());
            let (voucher, total) = c.store.deposit_tds(
                company,
                section.map(|s| s.id),
                &up_to,
                bank,
                &date,
                &number,
                &challan,
                &branch,
            )?;
            done(voucher, format!("{} deposited", format_amount(total)))
        },
    },
    Command {
        name: "tds challans",
        about: "Challans that paid a period's tax, with the tax by section, for the quarterly statement",
        writes: false,
        args: &[FROM, TO],
        run: |c| {
            let company = c.company()?;
            let period = c.period(company)?;
            Ok(Output::Table(c.store.tds_challans(company, &period.from, &period.to)?))
        },
    },
    Command {
        name: "tds list",
        about: "Tax by party with PAN and challan, for the quarterly statement",
        writes: false,
        args: &[
            FROM,
            TO,
            arg("tax", Choice(&["tds", "tcs"]), "Defaults to tds"),
            arg("unpaid", Flag, "Only what is not deposited yet"),
            arg("all", Flag, "Also bills below the limits"),
        ],
        run: |c| {
            let company = c.company()?;
            let period = c.period(company)?;
            Ok(Output::Table(c.store.tds_table(
                company,
                &period.from,
                &period.to,
                c.text("tax") == "tcs",
                c.flag("unpaid"),
                c.flag("all"),
            )?))
        },
    },
];

fn section(c: &Context<'_>, company: i64, name: &str) -> Result<Section> {
    let mut all = c.store.tds_sections(company)?;
    if all.is_empty() {
        return Err(Error::Validation(
            "There are no sections yet. Start with tds setup".into(),
        ));
    }
    let names: Vec<_> = all.iter().map(|s| (s.id, s.name.clone())).collect();
    let id = pick("section", name, &names)?;
    let index = all.iter().position(|s| s.id == id).unwrap_or(0);
    Ok(all.swap_remove(index))
}

fn number(c: &Context<'_>, company: i64, kind: VoucherKind, date: &str) -> Result<String> {
    match c.optional("number") {
        Some(number) => Ok(number.to_owned()),
        None => c.store.next_voucher_number(company, kind, date),
    }
}

fn sections(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    let mut table = ReportTable::new(
        "Tax sections",
        &c.store.company_name(company)?,
        "",
        &[
            ("Name", Column::Text),
            ("Tax", Column::Text),
            ("Code", Column::Text),
            ("Individual code", Column::Text),
            ("Rate", Column::Percent),
            ("Individual rate", Column::Percent),
            ("No PAN rate", Column::Percent),
            ("Bill limit", Column::Money),
            ("Month limit", Column::Money),
            ("Year limit", Column::Money),
            ("Excess only", Column::Text),
        ],
    );
    table.indian_digits = true;
    for s in c.store.tds_sections(company)? {
        table.push(vec![
            s.name.into(),
            if s.collected { "TCS" } else { "TDS" }.into(),
            s.code_other.into(),
            s.code_individual.into(),
            s.rate_other.into(),
            s.rate_individual.into(),
            s.rate_no_pan.into(),
            s.single_limit.into(),
            s.month_limit.into(),
            s.year_limit.into(),
            if s.excess_only { "Yes" } else { "" }.into(),
        ]);
    }
    Ok(Output::Table(table))
}

fn section_save(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    let name = c.text("name").to_owned();
    let known = c
        .store
        .tds_sections(company)?
        .into_iter()
        .find(|s| s.name.eq_ignore_ascii_case(&name));
    let percent = |key: &str| c.optional(key).map(parse_percent).transpose();
    let ledger = c
        .optional("ledger")
        .map(|_| c.ledger(company, "ledger"))
        .transpose()?;
    let mut s = match known {
        Some(known) => known,
        None => {
            let (Some(rate), Some(ledger_id)) = (percent("rate")?, ledger) else {
                return Err(Error::Validation(format!(
                    "{name} is new. Give its --rate and --ledger"
                )));
            };
            Section {
                id: 0,
                name,
                collected: false,
                code_individual: String::new(),
                code_other: String::new(),
                rate_individual: rate,
                rate_other: rate,
                rate_no_pan: 20_000,
                single_limit: None,
                month_limit: None,
                year_limit: None,
                excess_only: false,
                ledger_id,
            }
        }
    };
    if let Some(ledger) = ledger {
        s.ledger_id = ledger;
    }
    if let Some(tax) = c.optional("tax") {
        s.collected = tax == "tcs";
    }
    if let Some(rate) = percent("rate")? {
        (s.rate_individual, s.rate_other) = (rate, rate);
    }
    if let Some(rate) = percent("individual-rate")? {
        s.rate_individual = rate;
    }
    if let Some(rate) = percent("no-pan-rate")? {
        s.rate_no_pan = rate;
    }
    if [s.rate_individual, s.rate_other, s.rate_no_pan]
        .iter()
        .any(|rate| *rate > 100_000)
    {
        return Err(Error::Validation("A rate cannot be above 100%".into()));
    }
    if let Some(code) = c.optional("code") {
        code.clone_into(&mut s.code_other);
        code.clone_into(&mut s.code_individual);
    }
    if let Some(code) = c.optional("individual-code") {
        code.clone_into(&mut s.code_individual);
    }
    for (key, limit) in [
        ("bill-limit", &mut s.single_limit),
        ("month-limit", &mut s.month_limit),
        ("year-limit", &mut s.year_limit),
    ] {
        if let Some(text) = c.optional(key) {
            *limit = if text.eq_ignore_ascii_case("none") {
                None
            } else {
                Some(amount(text)?)
            };
        }
    }
    if let Some(excess) = c.optional("excess-only") {
        s.excess_only = excess == "yes";
    }
    let message = format!("Section {} saved", s.name);
    c.store.save_tds_sections(company, &[s])?;
    Ok(Output::Value(json!({ "message": message })))
}

fn deduct(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    let section = section(c, company, c.text("section"))?;
    let invoice = c
        .optional("invoice")
        .map(|_| trade::find_invoice(c, company))
        .transpose()?;
    let party = match (&invoice, c.optional("party")) {
        (Some(_), Some(_)) => {
            return Err(Error::Validation(
                "The invoice already gives the party".into(),
            ))
        }
        (Some(invoice), None) => {
            if (invoice.kind == InvoiceKind::Sale) != section.collected {
                return Err(Error::Validation(format!(
                    "{} is {} invoices",
                    section.name,
                    if section.collected {
                        "collected on sales"
                    } else {
                        "deducted from purchase"
                    }
                )));
            }
            if invoice.reversal.is_some() {
                return Err(Error::Validation("This invoice was reversed".into()));
            }
            invoice.party_ledger_id
        }
        (None, Some(_)) => c.ledger(company, "party")?,
        (None, None) => {
            return Err(Error::Validation(
                "Give an --invoice, or a --party and an --amount".into(),
            ))
        }
    };
    let base = match (c.amount("amount")?, &invoice) {
        (Some(amount), _) => amount,
        (None, Some(invoice)) => {
            // Goods and services, without the GST on them.
            let taxes: i128 = invoice.taxes.iter().map(|t| i128::from(t.amount)).sum();
            i64::try_from(invoice.total - taxes)
                .map_err(|_| Error::Validation("The amount is too large".into()))?
        }
        (None, None) => return Err(Error::Validation("Give the --amount before GST".into())),
    };
    let date = match (c.date("date")?, &invoice) {
        (Some(date), _) => date,
        (None, Some(invoice)) => invoice.date.clone(),
        (None, None) => super::today(),
    };
    let kind = if invoice.is_some() && !section.collected {
        VoucherKind::Payment
    } else {
        VoucherKind::Journal
    };
    let number = number(c, company, kind, &date)?;
    let tax = c.amount("tax")?;
    let narration = c.optional("narration").map_or_else(
        || {
            format!(
                "{} on {}, {}",
                if section.collected { "TCS" } else { "TDS" },
                format_amount(base),
                section.name
            )
        },
        str::to_owned,
    );
    let (working, voucher) = c.store.deduct_tds(
        company,
        &Deduction {
            section: &section,
            party,
            base,
            date: &date,
            invoice: invoice.as_ref(),
            tax,
            number: &number,
            narration: &narration,
        },
    )?;
    Ok(Output::Value(json!({
        "voucher": voucher,
        "number": voucher.map(|_| number),
        "amount": format_amount(base),
        "taxed_amount": format_amount(working.taxed_base),
        "rate": format_percent(working.rate),
        "tax": format_amount(working.tax),
        "code": working.code,
        "pan": working.pan,
        "message": if voucher.is_some() {
            format!("Tax of {} posted", format_amount(working.tax))
        } else {
            "Recorded. No tax is due yet".into()
        },
        "warning": working.pan.is_empty().then_some("The party has no valid PAN, so the higher rate applies"),
    })))
}
