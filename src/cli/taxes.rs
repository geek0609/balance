//! Income tax deducted or collected at source.
use super::{
    amount, arg, done, lookup::*, trade, Arg, Command, Context, Kind::*, Output, FROM, TO,
};
use crate::{
    foreign_tax::{nature, ForeignPayment},
    format_amount,
    gst::{format_percent, parse_percent},
    inventory::InvoiceKind,
    tables::{ColumnKind as Column, ReportTable},
    tds::{common_collections, common_sections, Challan, Deduction, Section},
    tds_returns::{quarter_before, Form, Statement},
    Error, Result, VoucherKind,
};
use serde_json::json;

const LIMIT: &str = "Amount, or none";
const FORM: Arg = arg(
    "form",
    Choice(&["140", "144", "143", "138"]),
    "140 for payments, 144 for payments abroad, 143 for tax collected, 138 for salaries. Defaults to 140",
);
const QUARTER: Arg = arg(
    "quarter",
    Choice(&["Q1", "Q2", "Q3", "Q4"]),
    "Q1 is April to June. Defaults to the last one that ended",
);
const YEAR: Arg = arg(
    "year",
    Number,
    "Year in which the tax year starts, such as 2026",
);
const TOKEN: Arg = arg(
    "last-token",
    Text,
    "15-digit token of the last statement filed on this form. Leave out for the first one",
);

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
            arg("certificate", Text, "Number of the certificate for a lower rate, for the quarterly statement"),
            arg("nature", Text, "What a payment abroad is: royalty, technical-fees, interest, dividend, investment-income, other or a code of Form 144"),
            arg("treaty-rate", Text, "Percent under a tax treaty, for a payment abroad"),
            arg("grossed-up", Flag, "You bear the tax of the party abroad, and the amount includes it"),
            arg("remittance-form", Text, "Acknowledgement number of the remittance form (15CA)"),
            arg("reason", Text, "Letter of the quarterly statement for no tax or another rate, such as B for a declaration, T for a transporter or Y for below the limit. A for a certificate and C for no PAN are filled in"),
            trade::NUMBER,
            trade::NARRATION,
        ],
        run: deduct,
    },
    Command {
        name: "tds remove",
        about: "Take out a bill that was recorded without tax. For one with tax, delete its voucher",
        writes: true,
        args: &[
            arg("section", Text, "Section name").must(),
            arg("party", Name, "Party of the bill").must(),
            arg("date", Date, "Date of the bill").must(),
            arg("amount", Amount, "Amount of the bill, if there are several that day"),
        ],
        run: |c| {
            let company = c.company()?;
            let section = section(c, company, c.text("section"))?;
            let party = c.ledger(company, "party")?;
            let (date, amount) = (c.date_or_today("date")?, c.amount("amount")?);
            let base = c
                .store
                .remove_untaxed(company, section.id, party, &date, amount)?;
            Ok(Output::Value(json!({
                "message": format!("Bill of {} removed", format_amount(base)),
            })))
        },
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
            arg("tax", Choice(&["tds", "tcs"]), "One kind only. The two need a challan each"),
            arg("interest", Amount, "Interest paid with the same challan"),
            arg("fee", Amount, "Late filing fee paid with the same challan"),
            arg("cost-ledger", Name, "Expense ledger for the interest and fee"),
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
            let collected = c.optional("tax").map(|tax| tax == "tcs");
            let date = c.date_or_today("date")?;
            let number = number(c, company, VoucherKind::Payment, &date)?;
            let (serial, branch) = (c.text("challan").to_owned(), c.text("branch-code").to_owned());
            let challan = Challan {
                bank: c.ledger(company, "bank")?,
                date: &date,
                number: &number,
                serial: &serial,
                branch_code: &branch,
                interest: c.amount("interest")?.unwrap_or(0),
                fee: c.amount("fee")?.unwrap_or(0),
                cost_ledger: c.optional("cost-ledger").map(|_| c.ledger(company, "cost-ledger")).transpose()?,
            };
            let (voucher, total) = c.store.deposit_tds(
                company,
                section.map(|s| s.id),
                collected,
                &up_to,
                &challan,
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
        name: "tds deductor",
        about: "TAN and the person responsible, for the quarterly statements. Options left out stay as they are",
        writes: true,
        args: &[
            arg("tan", Text, "Tax deduction account number"),
            arg("pan", Text, "PAN of the company. Defaults to the one in its GSTIN"),
            arg(
                "kind",
                Choice(&["company", "branch", "firm", "individual", "association", "trust", "body-of-individuals", "artificial-person"]),
                "What the company is",
            ),
            arg("person", Text, "Who signs the statements"),
            arg("designation", Text, "Such as Director"),
            arg("person-pan", Text, "PAN of that person"),
            arg("address", Text, "Address of that person. This and the rest default to the company's"),
            arg("state", Text, "State"),
            arg("pincode", Text, "PIN code"),
            arg("email", Text, "Email address"),
            arg("phone", Text, "Ten-digit phone number"),
        ],
        run: deductor,
    },
    Command {
        name: "tds foreign-party",
        about: "Mark a party as abroad, for Form 144. Its country, address, email and phone come from its ledger. Options left out stay as they are",
        writes: true,
        args: &[
            arg("party", Name, "Party ledger").must().bare(),
            arg(
                "status",
                Choice(&["company", "individual", "undivided-family", "association", "association-of-companies", "cooperative", "firm", "body-of-individuals", "artificial-person", "other"]),
                "What the party is. Defaults to what its PAN says",
            ),
            arg("tax-id", Text, "Tax number in its own country"),
            arg("opted-out", Choice(&["yes", "no"]), "Whether it opted out of the usual tax regime in India. Defaults to no"),
        ],
        run: |c| {
            let company = c.company()?;
            let ledger = c.ledger(company, "party")?;
            let mut party = c.store.foreign_party(company, ledger)?.unwrap_or_default();
            if let Some(status) = c.optional("status") {
                status.clone_into(&mut party.status);
            }
            if let Some(tax_id) = c.optional("tax-id") {
                tax_id.clone_into(&mut party.tax_id);
            }
            if let Some(answer) = c.optional("opted-out") {
                party.opted_out = answer == "yes";
            }
            c.store.save_foreign_party(company, ledger, &party)?;
            let profile = c.store.ledger_profile(company, ledger)?;
            Ok(Output::Value(json!({
                "message": "Party saved as abroad",
                "status": party.status,
                "tax_id": party.tax_id,
                "opted_out": party.opted_out,
                "country": profile.country,
                "address": profile.address,
            })))
        },
    },
    Command {
        name: "tds return-check",
        about: "What goes into a quarterly TDS or TCS statement, and what has to be put right first",
        writes: false,
        args: &[FORM, QUARTER, YEAR, TOKEN],
        run: |c| Ok(Output::Table(statement(c)?.table())),
    },
    Command {
        name: "tds return-file",
        about: "Quarterly TDS or TCS statement, as the text file that Protean's file validation utility takes",
        writes: false,
        args: &[FORM, QUARTER, YEAR, TOKEN],
        run: |c| Ok(Output::Text(statement(c)?.file(&super::today())?)),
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

fn statement(c: &Context<'_>) -> Result<Statement> {
    let company = c.company()?;
    let (year, quarter) = quarter_before(&super::today())?;
    let year = match c.number("year")? {
        Some(year) => i32::try_from(year)
            .map_err(|_| Error::Validation("Write the year such as 2026".into()))?,
        None => year,
    };
    let quarter = match c.optional("quarter") {
        Some(text) => text.trim_start_matches('Q').parse().unwrap_or(0),
        None => quarter,
    };
    let form = Form::parse(c.optional("form").unwrap_or("140"))?;
    c.store
        .tax_statement(company, form, year, quarter, c.optional("last-token"))
}

fn deductor(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    let mut d = c.store.tax_deductor(company)?;
    for (key, field) in [
        ("tan", &mut d.tan),
        ("pan", &mut d.pan),
        ("kind", &mut d.kind),
        ("person", &mut d.person),
        ("designation", &mut d.designation),
        ("person-pan", &mut d.person_pan),
        ("address", &mut d.person_address),
        ("state", &mut d.person_state),
        ("pincode", &mut d.person_pincode),
        ("email", &mut d.person_email),
        ("phone", &mut d.person_phone),
    ] {
        if let Some(text) = c.optional(key) {
            text.clone_into(field);
        }
    }
    c.store.save_tax_deductor(company, &d)?;
    let d = c.store.tax_deductor(company)?;
    Ok(Output::Value(json!({
        "message": "Deductor saved",
        "tan": d.tan,
        "pan": d.pan,
        "kind": d.kind,
        "person": d.person,
        "designation": d.designation,
        "person_pan": d.person_pan,
        "address": d.person_address,
        "state": d.person_state,
        "pincode": d.person_pincode,
        "email": d.person_email,
        "phone": d.person_phone,
    })))
}

fn section(c: &Context<'_>, company: i64, name: &str) -> Result<Section> {
    let mut all = c.store.tds_sections(company)?;
    if all.is_empty() {
        return Err(Error::Validation(
            "There are no sections yet. Start with tds setup".into(),
        ));
    }
    let names: Vec<_> = all.iter().map(|s| (s.id, s.name.clone())).collect();
    // 194I, 194-I and Sec 194I are the same section.
    let plain = |text: &str| {
        text.to_lowercase()
            .replace("section", "")
            .replace("sec", "")
            .replace(|c: char| !c.is_alphanumeric(), "")
    };
    let wanted = plain(name);
    let close: Vec<_> = names
        .iter()
        .filter(|one| {
            plain(&one.1) == wanted || one.1.split_whitespace().any(|word| plain(word) == wanted)
        })
        .collect();
    let id = match close[..] {
        [only] => only.0,
        _ => pick("section", name, &names).map_err(|_| {
            let all: Vec<&str> = names.iter().map(|one| one.1.as_str()).collect();
            Error::Validation(format!(
                "There is no section {name}. There are {}",
                all.join(", ")
            ))
        })?,
    };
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
    let abroad = ForeignPayment {
        nature: c.optional("nature").map(nature).transpose()?,
        treaty_rate: c.optional("treaty-rate").map(parse_percent).transpose()?,
        grossed_up: c.flag("grossed-up"),
        remittance: c.text("remittance-form").to_owned(),
    };
    let certificate = c.text("certificate").to_owned();
    let reason = c.text("reason").to_uppercase();
    let (working, voucher) = c.store.deduct_tds(
        company,
        &Deduction {
            abroad,
            section: &section,
            party,
            base,
            date: &date,
            invoice: invoice.as_ref(),
            tax,
            reason: &reason,
            certificate: &certificate,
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
        "warning": (working.pan.is_empty() && working.tax > 0).then_some("The party has no valid PAN, so the higher rate applies"),
    })))
}
