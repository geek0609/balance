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
