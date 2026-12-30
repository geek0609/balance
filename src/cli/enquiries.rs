//! Lookups and yearly chores around the books.
use super::{arg, done, lookup::pick, Command, Context, Kind::*, Output, AS_OF, FROM, TO};
use crate::{parse_quantity, Error, Result};
use serde_json::json;

pub(super) const COMMANDS: &[Command] = &[
    Command {
        name: "item enquiry",
        about: "Stock by godown, cost, prices and the last purchases and sales of an item",
        writes: false,
        args: &[arg("item", Name, "Stock item").must().bare(), AS_OF],
        run: |c| {
            let company = c.company()?;
            let item = c.item_named(company, c.text("item"))?;
            let day = c.date_or_today("as-of")?;
            Ok(Output::Table(c.store.item_enquiry(company, item, &day)?))
        },
    },
    Command {
        name: "report cash-projection",
        about: "Money expected in and out by week or month, from open bills, post-dated vouchers and monthly journals",
        writes: false,
        args: &[
            AS_OF,
            arg("by", Choice(&["week", "month"]), "Defaults to week"),
            arg("periods", Number, "How many. Defaults to 12"),
        ],
        run: |c| {
            let company = c.company()?;
            let day = c.date_or_today("as-of")?;
            let steps = u32::try_from(c.number("periods")?.unwrap_or(12)).unwrap_or(0);
            let monthly = c.optional("by") == Some("month");
            Ok(Output::Table(
                c.store.cash_projection(company, &day, monthly, steps)?,
            ))
        },
    },
    Command {
        name: "todo",
        about: "What is left to do: statement lines without vouchers, post-dated and monthly entries due, overdue bills, taxes to pay and file, mistakes and approvals. Each line names the command for it",
        writes: false,
        args: &[AS_OF],
        run: |c| {
            let company = c.company()?;
            let day = c.date_or_today("as-of")?;
            Ok(Output::Table(c.store.to_do_table(company, &day)?))
        },
    },
    Command {
        name: "find",
        about: "Find a text or an amount anywhere: ledgers with their GSTIN, phone and account, items, barcodes, vouchers, bills, cheques, statement lines, orders and notes",
        writes: false,
        args: &[
            arg("text", Text, "Part of a name, number or note, or an amount").must().many().bare(),
            arg("limit", Number, "Most of each kind to show. Defaults to 50"),
        ],
        run: |c| {
            let company = c.company()?;
            let text: Vec<&str> = c.list("text").iter().filter_map(|word| word.as_str()).collect();
            let limit = usize::try_from(c.number("limit")?.unwrap_or(50)).unwrap_or(50);
            Ok(Output::Table(c.store.find_table(company, &text.join(" "), limit)?))
        },
    },
    Command {
        name: "voucher copy",
        about: "Enter a voucher or invoice again, with a new number and today's date or the one given",
        writes: true,
        args: &[
            arg("voucher", Number, "Voucher id").must().bare(),
            arg("date", Date, "Defaults to today"),
            arg("number", Text, "Defaults to the next one"),
            arg("narration", Text, "Defaults to the same"),
            arg("supplier-number", Text, "The supplier's own number, for a purchase"),
        ],
        run: copy,
    },
    Command {
        name: "report columnar",
        about: "A sales, purchase or other register with one line for each voucher and a column for every ledger, such as goods, freight and each tax",
        writes: false,
        args: &[
            arg("type", Text, "Voucher type. Defaults to Sales").bare(),
            FROM,
            TO,
            arg("groups", Flag, "A column for each account group instead"),
        ],
        run: |c| {
            let company = c.company()?;
            let period = c.period(company)?;
            let kind = c.optional("type").unwrap_or("Sales");
            Ok(Output::Table(c.store.columnar_table(company, &period, kind, c.flag("groups"))?))
        },
    },
    Command {
        name: "report receipts-payments",
        about: "Receipts and payments by group and ledger, from the cash and bank at the start to that at the end",
        writes: false,
        args: &[FROM, TO],
        run: |c| {
            let company = c.company()?;
            let period = c.period(company)?;
            Ok(Output::Table(c.store.receipts_payments_table(company, &period)?))
        },
    },
    Command {
        name: "report payment-days",
        about: "How many days each customer takes to pay, or suppliers are kept waiting, and how much was late",
        writes: false,
        args: &[FROM, TO, arg("suppliers", Flag, "Suppliers instead of customers")],
        run: |c| {
            let company = c.company()?;
            let period = c.period(company)?;
            Ok(Output::Table(
                c.store.payment_days_table(company, &period, !c.flag("suppliers"))?,
            ))
        },
    },
    Command {
        name: "report statistics",
        about: "Number of vouchers of each type and of masters",
        writes: false,
        args: &[FROM, TO],
        run: |c| {
            let company = c.company()?;
            let period = c.period(company)?;
            Ok(Output::Table(c.store.statistics_table(company, &period)?))
        },
    },
    Command {
        name: "database check",
        about: "Check that the file is undamaged and that every voucher in it adds up",
        writes: false,
        args: &[],
        run: |c| Ok(Output::Table(c.store.check_books()?)),
    },
    Command {
        name: "report balance-interest",
        about: "Interest on the daily balance of a loan, deposit or party",
        writes: false,
        args: &[
            arg("ledger", Name, "Ledger").must().bare(),
            FROM,
            TO,
            arg("rate", Text, "Percent a year. Defaults to the rate of the ledger"),
            arg("compound", Flag, "Add the interest to the balance at each month's end"),
        ],
        run: |c| {
            let company = c.company()?;
            Ok(Output::Table(balance_interest(c, company)?.0))
        },
    },
    Command {
        name: "interest post",
        about: "Post the interest of report balance-interest as a journal on the last day",
        writes: true,
        args: &[
            arg("ledger", Name, "Ledger").must().bare(),
            arg("to-ledger", Name, "Interest expense or income ledger").must(),
            FROM,
            TO,
            arg("rate", Text, "Percent a year. Defaults to the rate of the ledger"),
            arg("compound", Flag, "Add the interest to the balance at each month's end"),
        ],
        run: |c| {
            let company = c.company()?;
            let period = c.period(company)?;
            let interest = balance_interest(c, company)?.1;
            if interest == 0 {
                return Err(Error::Validation("There is no interest to post".into()));
            }
            let number = c.store.next_voucher_number(company, crate::VoucherKind::Journal, &period.to)?;
            let postings = [
                crate::Posting { ledger_id: c.ledger(company, "ledger")?, amount: interest },
                crate::Posting { ledger_id: c.ledger(company, "to-ledger")?, amount: -interest },
            ];
            let id = c.store.post_voucher_with_reference(
                company,
                crate::VoucherKind::Journal,
                &number,
                &period.to,
                &format!("Interest from {} to {}", period.from, period.to),
                &postings,
            )?;
            done(id, format!("Interest of {} posted in journal {number}", crate::format_amount(interest.abs())))
        },
    },
    Command {
        name: "interest charge",
        about: "Post interest on overdue bills, one journal for each party. The next time it runs on from there. See report interest",
        writes: true,
        args: &[
            arg("income", Name, "Income ledger, for interest from customers"),
            arg("expense", Name, "Expense ledger, for interest to suppliers"),
            AS_OF,
            arg("rate", Text, "Percent a year. Defaults to the rate of each ledger"),
            arg("party", Name, "One party"),
        ],
        run: |c| {
            let company = c.company()?;
            let day = c.date_or_today("as-of")?;
            let ledger = |c: &Context<'_>, name: &str| {
                c.optional(name)
                    .map(|_| c.ledger(company, name))
                    .transpose()
            };
            let (income, expense) = (ledger(c, "income")?, ledger(c, "expense")?);
            if income.is_none() && expense.is_none() {
                return Err(Error::Validation(
                    "Give the --income ledger, the --expense ledger or both".into(),
                ));
            }
            let party = ledger(c, "party")?;
            let rate = c
                .optional("rate")
                .map(crate::gst::parse_percent)
                .transpose()?;
            let posted = c
                .store
                .charge_interest(company, &day, rate, party, income, expense)?;
            Ok(Output::Value(json!({
                "message": if posted.is_empty() { "There is no interest to charge" } else { "Interest charged" },
                "vouchers": posted.iter().map(|(party, voucher, amount)| json!({
                    "party": party,
                    "voucher": voucher,
                    "interest": crate::format_amount(i64::try_from(*amount).unwrap_or(i64::MAX)),
                })).collect::<Vec<_>>(),
            })))
        },
    },
    Command {
        name: "cheque book",
        about: "Add a cheque book, to follow every leaf. Then --cheque next takes the next one",
        writes: true,
        args: &[
            arg("bank", Name, "Bank ledger").must().bare(),
            arg("first", Text, "First cheque number, such as 000101").must(),
            arg("last", Text, "Last cheque number").must(),
        ],
        run: |c| {
            let company = c.company()?;
            let bank = c.ledger(company, "bank")?;
            let id = c
                .store
                .add_cheque_book(company, bank, c.text("first"), c.text("last"))?;
            done(id, "Cheque book saved")
        },
    },
    Command {
        name: "cheque spoil",
        about: "Mark a cheque as spoilt, lost or stopped, so that it is not used",
        writes: true,
        args: &[
            arg("bank", Name, "Bank ledger").must().bare(),
            arg("number", Text, "Cheque number").must(),
            arg("reason", Text, "Such as Spoilt, Lost or Stopped").must(),
        ],
        run: |c| {
            let company = c.company()?;
            let bank = c.ledger(company, "bank")?;
            c.store
                .spoil_cheque(company, bank, c.text("number"), c.text("reason"))?;
            done(bank, "Cheque marked")
        },
    },
    Command {
        name: "cheque register",
        about: "Every leaf of an account's cheque books: issued, cleared, spoilt or unused",
        writes: false,
        args: &[
            arg("bank", Name, "Bank ledger").must().bare(),
            arg("unused", Flag, "Only the leaves that are left"),
        ],
        run: |c| {
            let company = c.company()?;
            let bank = c.ledger(company, "bank")?;
            Ok(Output::Table(
                c.store.cheque_register(company, bank, c.flag("unused"))?,
            ))
        },
    },
    Command {
        name: "recipe cost",
        about: "What making an item costs now, with what is short",
        writes: false,
        args: &[
            arg("name", Name, "Recipe").must().bare(),
            arg("qty", Text, "Quantity to make. Defaults to 1"),
            arg("charges", Amount, "Wages, power and other costs to add"),
            AS_OF,
        ],
        run: |c| {
            let company = c.company()?;
            let recipes: Vec<_> = c
                .store
                .material_revisions(company)?
                .into_iter()
                .filter(|recipe| recipe.latest)
                .map(|recipe| (recipe.id, recipe.name))
                .collect();
            let revision = pick("recipe", c.text("name"), &recipes)?;
            let quantity = parse_quantity(c.optional("qty").unwrap_or("1"))?;
            let charges = c.amount("charges")?.unwrap_or(0);
            let day = c.date_or_today("as-of")?;
            Ok(Output::Table(c.store.recipe_cost_table(
                company, revision, quantity, &day, charges,
            )?))
        },
    },
];

fn copy(c: &mut Context<'_>) -> Result<Output> {
    use super::entry::{saved_entry, SavedEntry};
    let company = c.company()?;
    let id = c.number("voucher")?.unwrap_or(0);
    let mut args = match saved_entry(c.store, company, id)? {
        SavedEntry::Invoice(values) => values,
        SavedEntry::Detailed(_) => {
            return Err(Error::Validation(
                "This invoice has bills or tax given by hand, so it cannot be copied".into(),
            ))
        }
        SavedEntry::Voucher(voucher) => {
            let names: std::collections::HashMap<i64, String> = c
                .store
                .ledgers(company)?
                .into_iter()
                .map(|ledger| (ledger.id, ledger.name))
                .collect();
            let side = |sign: i64| -> Vec<String> {
                voucher
                    .postings
                    .iter()
                    .filter(|posting| posting.amount.signum() == sign)
                    .map(|posting| {
                        let name = names.get(&posting.ledger_id).map_or("", String::as_str);
                        format!("{name}={}", crate::format_amount(posting.amount.abs()))
                    })
                    .collect()
            };
            let own = c.store.voucher_details(company, id)?.voucher_type_id;
            let own = c
                .store
                .voucher_types(company)?
                .into_iter()
                .find(|kind| Some(kind.id) == own);
            let kind = own.map_or_else(
                || crate::voucher_types::base_name(voucher.kind).to_owned(),
                |own| own.name,
            );
            let mut args = serde_json::Map::new();
            args.insert("type".into(), json!(kind));
            args.insert("debit".into(), json!(side(1)));
            args.insert("credit".into(), json!(side(-1)));
            args.insert("narration".into(), json!(voucher.narration));
            args
        }
    };
    let command = if args.contains_key("kind") {
        "invoice create"
    } else {
        "voucher post"
    };
    args.insert("date".into(), json!(c.date_or_today("date")?));
    // A due date belongs to the old date, and numbers are never used twice.
    for name in ["number", "due", "supplier-number", "supplier-date"] {
        args.remove(name);
    }
    for name in ["number", "narration", "supplier-number"] {
        if let Some(value) = c.optional(name) {
            args.insert(name.into(), json!(value));
        }
    }
    let made =
        super::play_all(c, &[json!({"command": command, "args": args})]).map_err(|error| {
            Error::Validation(error.to_string().trim_start_matches("Entry 1: ").to_owned())
        })?;
    Ok(Output::Value(made.into_iter().next().unwrap_or_default()))
}

/// Used by the cost centre report when more than totals is wanted.
pub(super) fn centre_detail(c: &mut Context<'_>, by_month: bool) -> Result<Output> {
    let company = c.company()?;
    let period = c.period(company)?;
    let centre = match c.optional("centre") {
        Some(name) => {
            let list: Vec<_> = c
                .store
                .cost_centres(company)?
                .into_iter()
                .map(|centre| (centre.id, centre.name))
                .collect();
            Some(pick("cost centre", name, &list)?)
        }
        None => None,
    };
    Ok(Output::Table(
        c.store.centre_detail(company, &period, centre, by_month)?,
    ))
}

fn balance_interest(c: &Context<'_>, company: i64) -> Result<(crate::tables::ReportTable, i64)> {
    let ledger = c.ledger(company, "ledger")?;
    let period = c.period(company)?;
    let rate = c
        .optional("rate")
        .map(crate::gst::parse_percent)
        .transpose()?;
    c.store
        .balance_interest(company, ledger, &period, rate, c.flag("compound"))
}
