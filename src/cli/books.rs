//! Companies, account groups, ledgers and the database file.
use super::gst::{read_rate, CESS_RATE, GST_RATE, HSN, TAXABILITY};
use super::{arg, batch, done, Arg, Command, Context, Kind::*, Output, AS_OF};
use crate::{
    auto_backup,
    gst::RateOwner,
    print_setup,
    tables::{ColumnKind as Column, ReportTable, RowStyle},
    Error, Result, Store,
};
use serde_json::json;

const NAME: Arg = arg("name", Text, "Name").must().bare();
const ALIAS: Arg = arg(
    "alias",
    Text,
    "Another name to find it by, such as a short code",
);
const LEDGER: Arg = arg("ledger", Name, "Ledger").must().bare();
const REASON: Arg = arg("reason", Text, "Why the change is made").must();

pub(super) const COMMANDS: &[Command] = &[
    Command {
        name: "company list",
        about: "List companies",
        writes: false,
        args: &[],
        run: company_list,
    },
    Command {
        name: "company create",
        about: "Create a company with the usual account groups",
        writes: true,
        args: &[
            NAME,
            arg("gstin", Text, "GSTIN. The state is taken from it"),
            arg("state", Text, "State or region"),
            arg("address", Text, "Postal address"),
            arg("pincode", Text, "Postal code"),
            arg("country", Text, "Country"),
            arg("email", Text, "Email address"),
            arg("phone", Text, "Phone number"),
            arg("registration", Text, "Registration type, such as Regular or Composition"),
            arg("year-start", Date, "First day of a financial year"),
            arg("books-start", Date, "Day the books begin"),
            arg("ledgers", Flag, "Also create the usual ledgers: Cash, Sales, Purchases, Round Off, Bank Charges, and with a GSTIN the input and output tax ledgers"),
        ],
        run: |c| {
            let name = c.text("name").to_owned();
            let id = c.store.create_company(&name)?;
            c.company = Some(format!("#{id}"));
            company_update(c)?;
            if c.flag("ledgers") {
                usual_ledgers(c, id)?;
            }
            done(id, format!("Company {name} created"))
        },
    },
    Command {
        name: "company show",
        about: "Show a company's address and registration details",
        writes: false,
        args: &[],
        run: company_show,
    },
    Command {
        name: "company update",
        about: "Change a company's details. Options left out stay as they are",
        writes: true,
        args: &[
            arg("address", Text, "Postal address"),
            arg("state", Text, "State or region"),
            arg("pincode", Text, "Postal code"),
            arg("country", Text, "Country"),
            arg("email", Text, "Email address"),
            arg("phone", Text, "Phone number"),
            arg("gstin", Text, "GSTIN or other tax registration"),
            arg("registration", Text, "Registration type, such as Regular or Composition"),
            arg("year-start", Date, "First day of a financial year"),
            arg("books-start", Date, "Day the books begin"),
        ],
        run: company_update,
    },
    Command {
        name: "company print-setup",
        about: "Logo, signature, terms, UPI code and copies on printed invoices. Options left out stay as they are",
        writes: true,
        args: &[
            arg("logo", File, "PNG or JPEG picture"),
            arg("signature", File, "PNG or JPEG picture of the signature"),
            arg("terms", Text, "Terms and conditions"),
            arg("upi", Text, "UPI address to be paid at, printed as a code with the amount"),
            arg("copies", Number, "Copies of each sales invoice, 1 to 3"),
            arg("bank", Name, "Bank ledger that invoices ask to be paid into. Its account number and IFSC are printed"),
            arg("no-pictures", Flag, "Remove the logo and signature"),
        ],
        run: |c| {
            let company = c.company()?;
            let mut setup = c.store.print_setup(company)?;
            if c.flag("no-pictures") {
                setup.logo.clear();
                setup.signature.clear();
            }
            if c.optional("logo").is_some() {
                setup.logo = print_setup::picture(&c.file("logo")?)?;
            }
            if c.optional("signature").is_some() {
                setup.signature = print_setup::picture(&c.file("signature")?)?;
            }
            if let Some(terms) = c.given("terms") {
                setup.terms = terms.to_owned();
            }
            if let Some(upi) = c.given("upi") {
                setup.upi = upi.to_owned();
            }
            if let Some(copies) = c.number("copies")? {
                setup.copies = copies.try_into().unwrap_or(0);
            }
            if c.optional("bank").is_some() {
                setup.bank = Some(c.ledger(company, "bank")?);
            }
            c.store.save_print_setup(company, &setup)?;
            done(company, "Print setup saved")
        },
    },
    Command {
        name: "company lock",
        about: "Stop changes on or before a date, or remove the lock",
        writes: true,
        args: &[
            arg("through", Date, "Last locked day. Leave out to remove the lock"),
            REASON,
            arg("type", Name, "Only vouchers of this type, such as Sales"),
        ],
        run: |c| {
            let company = c.company()?;
            let through = c.date("through")?;
            if let Some(name) = c.optional("type") {
                let (kind, own) = super::vouchers::entry_type(c, company, name)?;
                let name = own.map_or_else(|| crate::voucher_types::base_name(kind).to_owned(), |own| own.name);
                c.store.set_type_lock(company, &name, through.as_deref(), &c.values_text("reason"))?;
                return done(company, through.map_or(format!("The lock of {name} is removed"), |d| format!("{name} vouchers locked through {d}")));
            }
            c.store
                .set_period_lock(company, through.as_deref(), &c.values_text("reason"))?;
            done(
                company,
                through.map_or("The lock is removed".into(), |d| format!("Locked through {d}")),
            )
        },
    },
    Command {
        name: "company negative-stock",
        about: "Refuse entries that take the stock of a godown below zero from a day on, or allow them again",
        writes: true,
        args: &[
            arg("from", Date, "First day this is refused. Leave out to allow it again"),
            REASON,
        ],
        run: |c| {
            let company = c.company()?;
            let from = c.date("from")?;
            c.store.set_negative_stock_policy(company, from.as_deref(), &c.values_text("reason"))?;
            done(company, from.map_or("Stock may go below zero".into(), |d| format!("Stock may not go below zero from {d}")))
        },
    },
    Command {
        name: "company delete",
        about: "Delete a company with all its vouchers and masters. Make a backup first",
        writes: true,
        args: &[
            arg("name", Text, "Full name of the company, to be sure of the right one").must().bare(),
            arg("vouchers", Number, "How many vouchers it has, when it has any"),
        ],
        run: |c| {
            let wanted = c.text("name").to_owned();
            let company = c
                .store
                .companies()?
                .into_iter()
                .find(|company| company.name == wanted)
                .ok_or_else(|| Error::Validation(format!("There is no company named exactly \"{wanted}\"")))?;
            let vouchers = c.store.company_vouchers(company.id)?;
            if vouchers > 0 && c.number("vouchers")? != Some(vouchers) {
                return Err(Error::Validation(format!(
                    "{wanted} has {vouchers} vouchers, which would be gone. Give --vouchers {vouchers} to delete it"
                )));
            }
            c.store.delete_company(company.id)?;
            done(company.id, format!("{wanted} deleted with {vouchers} vouchers"))
        },
    },
    Command {
        name: "company link",
        about: "Say which other company a ledger stands for, so that combined reports can cancel it out",
        writes: true,
        args: &[
            LEDGER,
            arg("other-company", Name, "Company in the same database. Leave out to remove the link"),
        ],
        run: |c| {
            let company = c.company()?;
            let ledger = c.ledger(company, "ledger")?;
            let list: Vec<_> = c.store.companies()?.into_iter().map(|c| (c.id, c.name)).collect();
            let other = c
                .optional("other-company")
                .map(|name| super::lookup::pick("company", name, &list))
                .transpose()?;
            c.store.link_company_ledger(company, ledger, other)?;
            done(ledger, if other.is_some() { "Ledger linked" } else { "Link removed" })
        },
    },
    Command {
        name: "company links",
        about: "Ledgers that stand for other companies",
        writes: false,
        args: &[],
        run: |c| {
            let company = c.company()?;
            let name = c.store.company_name(company)?;
            let mut table = ReportTable::new(
                "Ledgers for other companies",
                &name,
                "",
                &[("Ledger", Column::Text), ("Company", Column::Text)],
            );
            for link in c.store.company_ledgers(company)? {
                table.push(vec![link.ledger.into(), link.other.into()]);
            }
            Ok(Output::Table(table))
        },
    },
    Command {
        name: "group list",
        about: "List account groups",
        writes: false,
        args: &[],
        run: group_list,
    },
    Command {
        name: "group create",
        about: "Create an account group under another",
        writes: true,
        args: &[NAME, arg("under", Name, "Parent account group").must()],
        run: |c| {
            let company = c.company()?;
            let parent = c.group(company, "under")?;
            let category = c
                .store
                .account_groups(company)?
                .into_iter()
                .find(|g| g.id == parent)
                .map(|g| g.category)
                .ok_or_else(|| Error::Validation("Account group not found".into()))?;
            let id = c
                .store
                .create_group(company, c.text("name"), Some(parent), category)?;
            done(id, format!("Group {} created", c.text("name")))
        },
    },
    Command {
        name: "ledger list",
        about: "List ledgers with their balances",
        writes: false,
        args: &[
            arg("search", Text, "Only names containing this text").bare(),
            arg("group", Text, "Only ledgers directly in this group"),
            AS_OF,
        ],
        run: ledger_list,
    },
    Command {
        name: "ledger show",
        about: "Show a ledger's details",
        writes: false,
        args: &[LEDGER],
        run: ledger_show,
    },
    Command {
        name: "ledger create",
        about: "Create a ledger",
        writes: true,
        args: &[
            NAME,
            arg("under", Name, "Account group").must(),
            ALIAS,
            arg("opening", Text, "Opening balance, such as 5000 or 5000 Cr"),
            arg("opening-date", Date, "Defaults to the start of the financial year"),
            GSTIN, STATE, COUNTRY, ADDRESS, PINCODE, EMAIL, PHONE, PAN, ACCOUNT_NUMBER, IFSC, ACCOUNT_NAME, REGISTRATION, TAX_HEAD, HSN, GST_RATE, CESS_RATE, TAXABILITY,
        ],
        run: ledger_create,
    },
    Command {
        name: "ledger update",
        about: "Change a ledger. Options left out stay as they are",
        writes: true,
        args: &[
            LEDGER,
            arg("rename", Text, "New name"),
            arg("under", Name, "New account group"),
            ALIAS,
            GSTIN, STATE, COUNTRY, ADDRESS, PINCODE, EMAIL, PHONE, PAN, ACCOUNT_NUMBER, IFSC, ACCOUNT_NAME, REGISTRATION, TAX_HEAD, HSN, GST_RATE, CESS_RATE, TAXABILITY,
        ],
        run: ledger_update,
    },
    Command {
        name: "ledger address",
        about: "Keep another address of a party, such as a branch with its own GSTIN or a site goods go to. Use it with --ship-to and --bill-to on an invoice",
        writes: true,
        args: &[
            LEDGER,
            arg("name", Text, "Name of the address, such as Pune branch").must(),
            arg("address", Text, "Postal address"),
            STATE, PINCODE, GSTIN,
            arg("remove", Flag, "Forget this address"),
        ],
        run: |c| {
            let company = c.company()?;
            let ledger = c.ledger(company, "ledger")?;
            let name = c.text("name").to_owned();
            if c.flag("remove") {
                c.store.remove_ledger_address(company, ledger, &name)?;
                return done(ledger, "Address removed");
            }
            let known = c.store.ledger_addresses(company, ledger)?;
            let mut address = known.into_iter().find(|one| one.name.eq_ignore_ascii_case(&name)).unwrap_or_default();
            address.name = name;
            for (option, value) in [
                ("address", &mut address.address),
                ("state", &mut address.region),
                ("pincode", &mut address.postal_code),
                ("gstin", &mut address.gstin),
            ] {
                if let Some(text) = c.given(option) {
                    text.clone_into(value);
                }
            }
            let country = c.store.ledger_profile(company, ledger)?.country;
            tax_number(&address.gstin, &mut address.region, &country, "")?;
            c.store.save_ledger_address(company, ledger, &address)?;
            done(ledger, "Address saved")
        },
    },
    Command {
        name: "ledger addresses",
        about: "Other addresses of a party",
        writes: false,
        args: &[LEDGER],
        run: |c| {
            let company = c.company()?;
            let ledger = c.ledger(company, "ledger")?;
            let mut table = ReportTable::new(
                "Addresses",
                &c.store.company_name(company)?,
                c.text("ledger"),
                &[
                    ("Name", Column::Text),
                    ("Address", Column::Text),
                    ("State", Column::Text),
                    ("Postal code", Column::Text),
                    ("GSTIN", Column::Text),
                ],
            );
            for one in c.store.ledger_addresses(company, ledger)? {
                table.push(vec![one.name.into(), one.address.into(), one.region.into(), one.postal_code.into(), one.gstin.into()]);
            }
            Ok(Output::Table(table))
        },
    },
    Command {
        name: "ledger opening",
        about: "Set a ledger's opening balance",
        writes: true,
        args: &[
            LEDGER,
            arg("amount", Text, "Such as 5000 for debit or 5000 Cr for credit. 0 takes it away").must().bare(),
            arg("date", Date, "Defaults to the start of the financial year"),
        ],
        run: |c| {
            let company = c.company()?;
            let ledger = c.ledger(company, "ledger")?;
            let date = c.date("date")?;
            let text = c.text("amount").to_owned();
            if sided_amount(&text)? == 0 {
                c.store.remove_opening_balance(company, ledger)?;
                return done(ledger, "Opening balance removed");
            }
            let id = set_opening(c, company, ledger, &text, date)?;
            done(id, "Opening balance saved")
        },
    },
    Command {
        name: "ledger opening-bills",
        about: "Split a party's opening balance into its bills, which must add up to it",
        writes: true,
        args: &[
            LEDGER,
            arg("bill", Fields, "Number; amount=500; date=2026-02-10; due=2026-03-12. An advance is on the other side, such as amount=200 Cr for a customer").must().many(),
        ],
        run: |c| {
            let company = c.company()?;
            let ledger = c.ledger(company, "ledger")?;
            let owes = c.store.ledgers(company)?.iter().any(|l| {
                l.id == ledger && l.category == crate::Category::Liability
            });
            let mut bills = Vec::new();
            for value in c.list("bill") {
                let map = super::fields(value, "name", &["amount", "date", "due"])?;
                let need = |key: &str| {
                    super::field(&map, key).map(str::to_owned).ok_or_else(|| {
                        Error::Validation(format!("Each bill needs its {key}"))
                    })
                };
                let text = need("amount")?.to_lowercase();
                let mut amount = sided_amount(&text)?;
                if owes && (text.ends_with("cr") || text.ends_with("dr")) {
                    amount = -amount;
                }
                bills.push(crate::opening_bills::OpeningBillDraft {
                    kind: crate::inventory::InvoiceKind::Sale,
                    party_ledger_id: ledger,
                    reference: need("name")?,
                    original_date: need("date")?,
                    opening_date: String::new(),
                    due_date: super::field(&map, "due").map(str::to_owned),
                    credit_days: None,
                    amount,
                });
            }
            let made = c.store.split_opening_balance(company, ledger, &bills)?;
            done(ledger, format!("Opening balance split into {} bills", made))
        },
    },
    Command {
        name: "database create",
        about: "Create an empty database at the path given with --database",
        writes: false,
        args: &[],
        run: |c| Ok(Output::Value(json!({ "message": format!("{} is ready", c.database.display()) }))),
    },
    Command {
        name: "database backup",
        about: "Copy the database to a new file",
        writes: false,
        args: &[arg("to", File, "New file. Defaults to the folder of automatic backups").bare()],
        run: |c| {
            if c.given("to").is_none() {
                let made = auto_backup::backup_if_due(c.database, true)?;
                let path = made.map(|path| path.display().to_string());
                return Ok(Output::Value(json!({
                    "message": format!("Backup saved to {}", path.clone().unwrap_or_default()),
                    "path": path,
                })));
            }
            c.store.backup_to(c.text("to"))?;
            Ok(Output::Value(json!({ "message": format!("Backup saved to {}", c.text("to")) })))
        },
    },
    Command {
        name: "database restore",
        about: "Check a backup and restore it to a new file",
        writes: false,
        args: &[
            arg("from", File, "Backup file").must().bare(),
            arg("to", File, "New file").must().bare(),
        ],
        run: |c| {
            Store::restore_backup(c.text("from"), c.text("to"))?;
            Ok(Output::Value(json!({ "message": format!("Restored to {}", c.text("to")) })))
        },
    },
    Command {
        name: "database auto-backup",
        about: "Show or change the backups made on their own while the app is open",
        writes: true,
        args: &[
            arg("days", Number, "Days between backups. 0 turns them off"),
            arg("keep", Number, "How many to keep. Older ones are deleted"),
            arg("folder", File, "Where they go. Defaults to Backups beside the database"),
        ],
        run: |c| {
            let mut plan = c.store.backup_plan()?;
            let before = plan.clone();
            let number = |name: &str, now: u32| -> Result<u32> {
                c.number(name)?.map_or(Ok(now), |given| {
                    given
                        .try_into()
                        .map_err(|_| Error::Validation(format!("--{name} is out of range")))
                })
            };
            plan.days = number("days", plan.days)?;
            plan.keep = number("keep", plan.keep)?;
            if let Some(folder) = c.given("folder") {
                plan.folder = folder.to_owned();
            }
            if plan != before {
                c.store.set_backup_plan(&plan)?;
            }
            let kept = auto_backup::kept_backups(c.database, &plan);
            let when = if plan.days == 0 {
                "Automatic backups are off".to_owned()
            } else {
                format!("A backup is made every {} days and {} are kept", plan.days, plan.keep)
            };
            Ok(Output::Value(json!({
                "message": when,
                "days": plan.days,
                "keep": plan.keep,
                "folder": plan.folder_for(c.database).display().to_string(),
                "latest": kept.first().map(|(path, _)| path.display().to_string()),
                "backups": kept.len(),
            })))
        },
    },
    Command {
        name: "query",
        about: "Run a read-only SQL query. Amounts are stored in hundredths, quantities in thousandths",
        writes: false,
        args: &[arg("sql", Text, "One SELECT statement").must().bare()],
        run: |c| Ok(Output::Table(c.store.query_table(c.text("sql"))?)),
    },
    Command {
        name: "batch",
        about: "Run many changes from JSON, all of them or none",
        writes: true,
        args: &[
            arg(
                "file",
                File,
                "Lines of {\"command\": \"voucher post\", \"args\": {...}}, or \"-\" for standard input",
            )
            .bare(),
            arg("entries", Fields, "The same entries as JSON objects, instead of a file").many(),
        ],
        run: batch,
    },
    Command {
        name: "serve",
        about: "Open the books to browsers and agents on other computers",
        writes: false,
        args: super::serve::OPTIONS,
        run: |_| Err(Error::Validation("This starts from the command line".into())),
    },
    Command {
        name: "mcp",
        about: "Talk to an AI agent over the Model Context Protocol on standard input and output",
        writes: false,
        args: &[],
        run: |_| Err(Error::Validation("This starts from the command line".into())),
    },
];

const GSTIN: Arg = arg("gstin", Text, "GSTIN");
const STATE: Arg = arg("state", Text, "State");
const COUNTRY: Arg = arg("country", Text, "Country, when it is not India");
const ADDRESS: Arg = arg("address", Text, "Postal address");
const PINCODE: Arg = arg("pincode", Text, "Postal code");
const EMAIL: Arg = arg("email", Text, "Email address");
const PHONE: Arg = arg("phone", Text, "Phone number");
const PAN: Arg = arg("pan", Text, "Income tax PAN");
const ACCOUNT_NUMBER: Arg = arg("account-number", Text, "Bank account to pay to");
const IFSC: Arg = arg("ifsc", Text, "IFSC of that account's branch");
const ACCOUNT_NAME: Arg = arg(
    "account-name",
    Text,
    "Name on that account. Defaults to the ledger's",
);
const REGISTRATION: Arg = arg(
    "registration",
    Choice(&[
        "Regular",
        "Composition",
        "Unregistered/Consumer",
        "SEZ",
        "Overseas",
    ]),
    "GST registration type",
);
const TAX_HEAD: Arg = arg(
    "tax-head",
    Choice(&["CGST", "SGST/UTGST", "IGST", "Cess"]),
    "Marks a tax ledger as the one for this GST head",
);

impl Context<'_> {
    fn values_text(&self, name: &str) -> String {
        self.text(name).to_owned()
    }
}

fn company_list(c: &mut Context<'_>) -> Result<Output> {
    let mut table = ReportTable::new(
        "Companies",
        "",
        "",
        &[
            ("Name", Column::Text),
            ("GSTIN", Column::Text),
            ("State", Column::Text),
            ("Books from", Column::Date),
        ],
    );
    for company in c.store.companies()? {
        let profile = c.store.company_profile(company.id)?;
        table.push_styled(
            vec![
                company.name.into(),
                profile.tax_id.into(),
                profile.region.into(),
                profile.books_start.into(),
            ],
            RowStyle::Normal,
            0,
            Some(company.id),
        );
    }
    Ok(Output::Table(table))
}

fn company_show(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    let p = c.store.company_profile(company)?;
    Ok(Output::Value(json!({
        "id": company,
        "name": c.store.company_name(company)?,
        "address": p.address,
        "state": p.region,
        "pincode": p.postal_code,
        "country": p.country,
        "email": p.email,
        "phone": p.phone,
        "gstin": p.tax_id,
        "registration": p.registration_type,
        "year_start": p.financial_year_start,
        "books_start": p.books_start,
        "locked_through": c.store.period_lock(company)?.map(|d| d.to_string()),
    })))
}

/// The ledgers nearly every business starts with.
fn usual_ledgers(c: &mut Context<'_>, company: i64) -> Result<()> {
    let groups = c.store.account_groups(company)?;
    let create = |name: &str, group: &str, head: Option<&str>| -> Result<()> {
        if c.store
            .ledgers(company)?
            .iter()
            .any(|ledger| ledger.name.eq_ignore_ascii_case(name))
        {
            return Ok(());
        }
        let group = groups
            .iter()
            .find(|one| one.name == group)
            .ok_or_else(|| Error::Validation(format!("There is no group {group}")))?;
        let id = c.store.create_ledger_in_group(company, name, group.id)?;
        if let Some(head) = head {
            let mut details = c.store.ledger_details(company, id)?;
            details.duty_head = head.into();
            details.tax_type = "GST".into();
            c.store.save_ledger_details(company, id, &details)?;
        }
        Ok(())
    };
    for (name, group) in [
        ("Cash", "Cash-in-Hand"),
        ("Sales", "Sales Accounts"),
        ("Purchases", "Purchase Accounts"),
        ("Round Off", "Indirect Expenses"),
        ("Bank Charges", "Indirect Expenses"),
    ] {
        create(name, group, None)?;
    }
    if c.optional("gstin").is_some() {
        for (tax, head) in [("CGST", "CGST"), ("SGST", "SGST/UTGST"), ("IGST", "IGST")] {
            for side in ["Input", "Output"] {
                create(&format!("{side} {tax}"), "Duties & Taxes", Some(head))?;
            }
        }
    }
    Ok(())
}

fn company_update(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    let mut p = c.store.company_profile(company)?;
    for (name, value) in [
        ("address", &mut p.address),
        ("state", &mut p.region),
        ("pincode", &mut p.postal_code),
        ("country", &mut p.country),
        ("email", &mut p.email),
        ("phone", &mut p.phone),
        ("gstin", &mut p.tax_id),
        ("registration", &mut p.registration_type),
        ("year-start", &mut p.financial_year_start),
        ("books-start", &mut p.books_start),
    ] {
        if let Some(text) = c.given(name) {
            text.clone_into(value);
        }
    }
    tax_number(&p.tax_id, &mut p.region, &p.country, &p.registration_type)?;
    c.store.save_company_profile(company, &p)?;
    done(company, "Company details saved")
}

/// Refuse a GSTIN with a slip in it, and take the state from it.
fn tax_number(number: &str, region: &mut String, country: &str, registration: &str) -> Result<()> {
    let number = number.trim().to_uppercase();
    let kind = registration.to_lowercase();
    let elsewhere = !country.trim().is_empty() && !country.trim().eq_ignore_ascii_case("india");
    // Embassies, online services from abroad and other countries number apart.
    if number.is_empty()
        || elsewhere
        || !number.bytes().any(|b| b.is_ascii_uppercase())
        || ["uin", "embassy", "oidar", "overseas"]
            .iter()
            .any(|word| kind.contains(word))
    {
        return Ok(());
    }
    if !crate::gst::valid_gstin(&number) {
        return Err(Error::Validation(format!(
            "{number} is not a valid GSTIN. A letter or digit is wrong or missing"
        )));
    }
    let code = &number[..2];
    match crate::gst::state_code(region) {
        None => *region = crate::gst::state_name(code).to_owned(),
        // 97 and 99 are not states.
        Some(state) if state != code && !matches!(code, "97" | "99") => {
            return Err(Error::Validation(format!(
                "The GSTIN is of {}, but the state is {region}",
                crate::gst::state_name(code)
            )))
        }
        Some(_) => {}
    }
    Ok(())
}

fn group_list(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    let groups = c.store.account_groups(company)?;
    let mut table = ReportTable::new(
        "Account groups",
        &c.store.company_name(company)?,
        "",
        &[
            ("Name", Column::Text),
            ("Under", Column::Text),
            ("Category", Column::Text),
        ],
    );
    for group in &groups {
        let parent = groups.iter().find(|g| Some(g.id) == group.parent_id);
        table.push_styled(
            vec![
                group.name.as_str().into(),
                parent.map(|g| g.name.as_str()).into(),
                group.category.as_str().into(),
            ],
            RowStyle::Normal,
            0,
            Some(group.id),
        );
    }
    Ok(Output::Table(table))
}

fn ledger_list(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    let as_of = c.date_or_today("as-of")?;
    let groups = c.store.account_groups(company)?;
    let only = c
        .optional("group")
        .map(|_| c.group(company, "group"))
        .transpose()?;
    let search = c.text("search").to_lowercase();
    let balances: std::collections::HashMap<i64, i64> = c
        .store
        .balances_in_period(company, None, Some(&as_of))?
        .into_iter()
        .map(|b| (b.ledger.id, b.amount))
        .collect();
    let mut table = ReportTable::new(
        "Ledgers",
        &c.store.company_name(company)?,
        &format!("Balances at {as_of}"),
        &[
            ("Name", Column::Text),
            ("Group", Column::Text),
            ("Balance", Column::Money),
        ],
    );
    for ledger in c.store.ledgers(company)? {
        if only.is_some_and(|id| ledger.group_id != Some(id))
            || !ledger.name.to_lowercase().contains(&search)
        {
            continue;
        }
        let group = groups.iter().find(|g| Some(g.id) == ledger.group_id);
        table.push_styled(
            vec![
                ledger.name.into(),
                group.map(|g| g.name.as_str()).into(),
                balances.get(&ledger.id).copied().unwrap_or(0).into(),
            ],
            RowStyle::Normal,
            0,
            Some(ledger.id),
        );
    }
    table
        .notes
        .push("Balances are positive for debit and negative for credit.".into());
    Ok(Output::Table(table))
}

fn ledger_show(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    let id = c.ledger(company, "ledger")?;
    let ledger = c
        .store
        .ledgers(company)?
        .into_iter()
        .find(|l| l.id == id)
        .ok_or_else(|| Error::Validation("Ledger not found".into()))?;
    let group = c
        .store
        .account_groups(company)?
        .into_iter()
        .find(|g| Some(g.id) == ledger.group_id);
    let p = c.store.ledger_profile(company, id)?;
    let d = c.store.ledger_details(company, id)?;
    let opening = c.store.opening_balance(company, id)?;
    Ok(Output::Value(json!({
        "id": id,
        "name": ledger.name,
        "group": group.map(|g| g.name),
        "category": ledger.category.as_str(),
        "opening": opening.as_ref().map(|o| crate::format_amount(o.amount)),
        "opening_date": opening.map(|o| o.date),
        "mailing_name": p.mailing_name,
        "address": p.address,
        "state": p.region,
        "pincode": p.postal_code,
        "country": p.country,
        "email": p.email,
        "phone": p.phone,
        "mobile": p.mobile,
        "gstin": p.tax_id,
        "registration": p.tax_registration_type,
        "pan": d.pan,
        "tax_head": d.duty_head,
        "bank_name": d.bank_name,
        "account_number": d.account_number,
        "ifsc": d.ifsc,
    })))
}

fn save_ledger_facts(c: &mut Context<'_>, company: i64, ledger: i64) -> Result<()> {
    let mut profile = c.store.ledger_profile(company, ledger)?;
    let before = profile.clone();
    for (name, value) in [
        ("address", &mut profile.address),
        ("state", &mut profile.region),
        ("country", &mut profile.country),
        ("pincode", &mut profile.postal_code),
        ("email", &mut profile.email),
        ("phone", &mut profile.phone),
        ("gstin", &mut profile.tax_id),
        ("registration", &mut profile.tax_registration_type),
    ] {
        if let Some(text) = c.given(name) {
            text.clone_into(value);
        }
    }
    tax_number(
        &profile.tax_id,
        &mut profile.region,
        &profile.country,
        &profile.tax_registration_type,
    )?;
    if profile != before {
        c.store.save_ledger_profile(company, ledger, &profile)?;
    }
    let mut details = c.store.ledger_details(company, ledger)?;
    let before = details.clone();
    if let Some(pan) = c.given("pan") {
        details.pan = pan.to_uppercase();
    }
    if let Some(head) = c.given("tax-head") {
        head.clone_into(&mut details.duty_head);
        details.tax_type = "GST".into();
    }
    if let Some(number) = c.given("account-number") {
        details.account_number = number.replace(' ', "");
    }
    if let Some(ifsc) = c.given("ifsc") {
        details.ifsc = ifsc.to_uppercase();
        if !ifsc.is_empty() && !crate::supplier_dues::valid_ifsc(&details.ifsc) {
            return Err(Error::Validation("An IFSC looks like HDFC0001234".into()));
        }
    }
    if let Some(name) = c.given("account-name") {
        name.clone_into(&mut details.account_holder);
    }
    if details != before {
        c.store.save_ledger_details(company, ledger, &details)?;
    }
    if let Some(alias) = c.given("alias").map(str::to_owned) {
        c.store
            .set_alias(company, crate::masters::Master::Ledger, ledger, &alias)?;
    }
    Ok(())
}

/// "5000", "5000 Dr" or "5000 Cr".
fn sided_amount(text: &str) -> Result<i64> {
    let lower = text.trim().to_lowercase();
    if let Some(number) = lower.strip_suffix("cr") {
        Ok(-super::amount(number.trim())?)
    } else {
        super::amount(lower.strip_suffix("dr").unwrap_or(&lower).trim())
    }
}

fn set_opening(
    c: &mut Context<'_>,
    company: i64,
    ledger: i64,
    text: &str,
    date: Option<String>,
) -> Result<i64> {
    let date = match date {
        Some(date) => date,
        None => {
            let books = c.store.company_profile(company)?.books_start;
            if books.is_empty() {
                c.store.financial_year(company, &super::today())?.from
            } else {
                books
            }
        }
    };
    c.store
        .set_opening_balance(company, ledger, &date, sided_amount(text)?)
}

fn ledger_create(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    let group = c.group(company, "under")?;
    let opening = c.optional("opening").map(str::to_owned);
    if let Some(text) = &opening {
        sided_amount(text)?;
    }
    let name = c.text("name").to_owned();
    let rate = read_rate(c, company, None)?;
    let id = c.store.create_ledger_in_group(company, &name, group)?;
    save_ledger_facts(c, company, id)?;
    if let Some(rate) = rate {
        c.store
            .set_gst_rate(company, RateOwner::Ledger(id), &rate)?;
    }
    if let Some(text) = opening {
        let date = c.date("opening-date")?;
        set_opening(c, company, id, &text, date)?;
    }
    done(id, format!("Ledger {name} created"))
}

fn ledger_update(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    let id = c.ledger(company, "ledger")?;
    let rate = read_rate(c, company, Some(RateOwner::Ledger(id)))?;
    if c.optional("rename").is_some() || c.optional("under").is_some() {
        let ledger = c
            .store
            .ledgers(company)?
            .into_iter()
            .find(|l| l.id == id)
            .ok_or_else(|| Error::Validation("Ledger not found".into()))?;
        let group = match (c.optional("under"), ledger.group_id) {
            (Some(_), _) => c.group(company, "under")?,
            (None, Some(group)) => group,
            (None, None) => {
                return Err(Error::Validation(
                    "Choose an account group with --under".into(),
                ))
            }
        };
        let name = c.optional("rename").unwrap_or(&ledger.name).to_owned();
        c.store.update_ledger(company, id, &name, group)?;
    }
    save_ledger_facts(c, company, id)?;
    if let Some(rate) = rate {
        c.store
            .set_gst_rate(company, RateOwner::Ledger(id), &rate)?;
    }
    done(id, "Ledger saved")
}
