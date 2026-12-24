//! The fixed asset register and depreciation.
use super::{arg, done, Arg, Command, Context, Kind::*, Output, AS_OF, FROM, TO};
use crate::{
    assets::{rate_for_life, AssetDraft, Method},
    Error, Result, VoucherKind,
};
use serde_json::json;

const ASSET: Arg = arg("asset", Name, "Asset name or id").must().bare();
const NUMBER: Arg = arg("number", Text, "Defaults to the next one");
const DATE: Arg = arg("date", Date, "Defaults to today");

pub(super) const COMMANDS: &[Command] = &[
    Command {
        name: "asset create",
        about: "Put a fixed asset in the register. Its purchase is entered as a bill or voucher",
        writes: true,
        args: &[
            arg("name", Text, "Name").must().bare(),
            arg("ledger", Name, "Fixed asset ledger that holds its cost").must(),
            arg("cost", Text, "Cost without claimed GST").must(),
            arg("used-from", Date, "First day in use").must(),
            arg("method", Choice(&["wdv", "slm"]), "Written down value (the default) or straight line"),
            arg("rate", Text, "Yearly rate in percent"),
            arg("life", Number, "Life in years, in place of a rate"),
            arg("residual", Text, "Value that is left at the end"),
            arg("expense", Name, "Depreciation expense ledger").must(),
            arg("accumulated", Name, "Accumulated depreciation ledger. Without it the asset's own ledger goes down"),
            arg("block", Name, "Income-tax block"),
            arg("depreciated", Text, "Written off before it came into this register"),
            arg("depreciated-to", Date, "Last day that covers"),
            arg("place", Text, "Where it is, its serial number and so on"),
        ],
        run: create,
    },
    Command {
        name: "asset list",
        about: "Assets with their cost, depreciation and value",
        writes: false,
        args: &[AS_OF],
        run: |c| {
            let company = c.company()?;
            Ok(Output::Table(c.store.asset_table(company, &c.date_or_today("as-of")?)?))
        },
    },
    Command {
        name: "asset remove",
        about: "Take an asset out of the register that has no depreciation or sale vouchers",
        writes: true,
        args: &[ASSET],
        run: |c| {
            let company = c.company()?;
            let id = c.store.asset_named(company, c.text("asset"))?;
            c.store.remove_asset(company, id)?;
            done(id, "Asset removed")
        },
    },
    Command {
        name: "asset depreciate",
        about: "Write off depreciation on all assets with one journal, monthly or yearly",
        writes: true,
        args: &[
            arg("to", Date, "Through this day, such as 2027-03-31").must(),
            NUMBER,
        ],
        run: |c| {
            let company = c.company()?;
            let to = c.date_or_today("to")?;
            let number = number(c, company, &to)?;
            let (id, total) = c.store.depreciate_assets(company, &to, &number)?;
            Ok(Output::Value(json!({
                "id": id,
                "number": number,
                "depreciation": crate::format_amount(total),
                "message": format!("Depreciation through {to} saved"),
            })))
        },
    },
    Command {
        name: "asset sell",
        about: "Sell or scrap an asset. Depreciation to that day and the profit or loss are entered too",
        writes: true,
        args: &[
            ASSET,
            DATE,
            arg("price", Text, "Price without GST. Leave out when it is scrapped"),
            arg(
                "account",
                Name,
                "Bank, cash or buyer's ledger. For a GST sale, the ledger the invoice line went to",
            ),
            arg("profit-ledger", Name, "Ledger for the profit or loss").must(),
            NUMBER,
        ],
        run: |c| {
            let company = c.company()?;
            let id = c.store.asset_named(company, c.text("asset"))?;
            let date = c.date_or_today("date")?;
            let account = match c.optional("account") {
                Some(name) => Some(c.ledger_named(company, name)?),
                None => None,
            };
            let result = c.ledger(company, "profit-ledger")?;
            let price = c.amount("price")?.unwrap_or(0);
            let number = number(c, company, &date)?;
            let (voucher, profit) =
                c.store
                    .sell_asset(company, id, &date, price, account, result, &number)?;
            Ok(Output::Value(json!({
                "id": voucher,
                "number": number,
                "profit": crate::format_amount(profit),
                "message": if profit < 0 { "Asset sold at a loss" } else { "Asset sold" },
            })))
        },
    },
    Command {
        name: "asset block",
        about: "Create an income-tax block of assets, such as plant at 15%",
        writes: true,
        args: &[
            arg("name", Text, "Name").must().bare(),
            arg("rate", Text, "Yearly rate in percent").must(),
            arg("opening", Text, "Written-down value at the start of the first tax year"),
            arg("date", Date, "A day in that tax year. Defaults to today").must(),
        ],
        run: |c| {
            let company = c.company()?;
            let rate = percent(c.text("rate"))?;
            let opening = c.amount("opening")?.unwrap_or(0);
            let (name, date) = (c.text("name").to_owned(), c.date_or_today("date")?);
            let id = c.store.create_tax_block(company, &name, rate, opening, &date)?;
            done(id, format!("Block {name} created"))
        },
    },
    Command {
        name: "report depreciation",
        about: "Fixed asset schedule: cost, depreciation and value over a period",
        writes: false,
        args: &[FROM, TO],
        run: |c| {
            let company = c.company()?;
            let period = c.period(company)?;
            Ok(Output::Table(c.store.depreciation_table(company, &period)?))
        },
    },
    Command {
        name: "report tax-depreciation",
        about: "Income-tax depreciation by block, half for assets used under 180 days",
        writes: false,
        args: &[arg("date", Date, "A day in the tax year. Defaults to today")],
        run: |c| {
            let company = c.company()?;
            Ok(Output::Table(
                c.store
                    .tax_depreciation_table(company, &c.date_or_today("date")?)?,
            ))
        },
    },
];

fn number(c: &Context<'_>, company: i64, date: &str) -> Result<String> {
    match c.optional("number") {
        Some(number) => Ok(number.to_owned()),
        None => c
            .store
            .next_voucher_number(company, VoucherKind::Journal, date),
    }
}

fn percent(text: &str) -> Result<i64> {
    crate::gst::parse_percent(text.trim().trim_end_matches('%'))
}

fn create(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    let method = if c.optional("method") == Some("slm") {
        Method::StraightLine
    } else {
        Method::WrittenDown
    };
    let cost = c.amount("cost")?.unwrap_or(0);
    let residual = c.amount("residual")?.unwrap_or(0);
    let rate = match (c.optional("rate"), c.number("life")?) {
        (Some(rate), None) => percent(rate)?,
        (None, Some(years)) => rate_for_life(method, years, cost, residual)?,
        _ => return Err(Error::Validation("Give either --rate or --life".into())),
    };
    let block = match c.optional("block") {
        Some(name) => {
            let list: Vec<_> = c
                .store
                .tax_blocks(company)?
                .into_iter()
                .map(|b| (b.id, b.name))
                .collect();
            Some(super::lookup::pick("block", name, &list)?)
        }
        None => None,
    };
    let draft = AssetDraft {
        name: c.text("name").to_owned(),
        ledger: c.ledger(company, "ledger")?,
        expense: c.ledger(company, "expense")?,
        accumulated: match c.optional("accumulated") {
            Some(name) => Some(c.ledger_named(company, name)?),
            None => None,
        },
        block,
        in_use_from: c.date_or_today("used-from")?,
        cost,
        residual,
        method,
        rate,
        depreciated: c.amount("depreciated")?.unwrap_or(0),
        depreciated_to: c.date("depreciated-to")?,
        place: c.text("place").to_owned(),
    };
    let id = c.store.create_asset(company, &draft)?;
    done(id, format!("Asset {} created", draft.name))
}
