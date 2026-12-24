//! Financial and stock reports.
use super::{arg, lookup::invoice_kind, Arg, Command, Context, Kind::*, Output, AS_OF, FROM, TO};
use crate::{
    reports::{Detail, Period},
    Error, Result,
};
use chrono::{Datelike, NaiveDate};

const DETAIL: Arg = arg(
    "detail",
    Choice(&["groups", "tree", "ledgers"]),
    "How much to show. Defaults to ledgers",
);
const COMPARE: Arg = arg("compare", Flag, "Add the same period of the year before");

pub(super) const COMMANDS: &[Command] = &[
    Command {
        name: "report trial-balance",
        about: "Trial balance with opening, movement and closing",
        writes: false,
        args: &[
            FROM,
            TO,
            DETAIL,
            arg("group", Name, "One account group only"),
        ],
        run: |c| {
            let company = c.company()?;
            let period = c.period(company)?;
            let group = c
                .optional("group")
                .map(|_| c.group(company, "group"))
                .transpose()?;
            Ok(Output::Table(c.store.trial_balance_table(
                company,
                &period,
                detail(c),
                group,
            )?))
        },
    },
    Command {
        name: "report profit-loss",
        about: "Trading and profit and loss account",
        writes: false,
        args: &[FROM, TO, DETAIL, COMPARE],
        run: |c| {
            let company = c.company()?;
            let mut periods = vec![c.period(company)?];
            if c.flag("compare") {
                periods.push(Period::new(
                    &year_before(&periods[0].from)?,
                    &year_before(&periods[0].to)?,
                )?);
            }
            Ok(Output::Table(c.store.profit_and_loss_table(
                company,
                &periods,
                detail(c),
            )?))
        },
    },
    Command {
        name: "report balance-sheet",
        about: "Balance sheet",
        writes: false,
        args: &[
            AS_OF,
            DETAIL,
            arg("compare", Flag, "Add the same day of the year before"),
        ],
        run: |c| {
            let company = c.company()?;
            let mut dates = vec![c.date_or_today("as-of")?];
            if c.flag("compare") {
                dates.push(year_before(&dates[0])?);
            }
            Ok(Output::Table(c.store.balance_sheet_table(
                company,
                &dates,
                detail(c),
            )?))
        },
    },
    Command {
        name: "report day-book",
        about: "Every voucher in a period",
        writes: false,
        args: &[FROM, TO, arg("type", Text, "One voucher type")],
        run: |c| {
            let company = c.company()?;
            let period = c.period(company)?;
            Ok(Output::Table(c.store.day_book_table(
                company,
                &period,
                c.optional("type"),
                "",
            )?))
        },
    },
    Command {
        name: "report ledger",
        about: "Entries and running balance of one ledger, including cash and bank books",
        writes: false,
        args: &[arg("ledger", Name, "Ledger").must().bare(), FROM, TO],
        run: |c| {
            let company = c.company()?;
            let ledger = c.ledger(company, "ledger")?;
            let period = c.period(company)?;
            Ok(Output::Table(
                c.store.ledger_table(company, ledger, &period)?,
            ))
        },
    },
    Command {
        name: "report outstanding",
        about: "Bills still to be received or paid",
        writes: false,
        args: &[
            AS_OF,
            arg("party", Name, "One party"),
            arg("side", Choice(&["receivable", "payable"]), "One side only"),
        ],
        run: |c| {
            let company = c.company()?;
            let as_of = c.date_or_today("as-of")?;
            let party = c
                .optional("party")
                .map(|_| c.ledger(company, "party"))
                .transpose()?;
            Ok(Output::Table(c.store.outstanding_table(
                company,
                &as_of,
                party,
                side(c),
            )?))
        },
    },
    Command {
        name: "report ageing",
        about: "Receivables or payables by days overdue",
        writes: false,
        args: &[
            AS_OF,
            arg(
                "side",
                Choice(&["receivable", "payable"]),
                "Defaults to receivable",
            ),
            arg("days", Text, "Limits, by default 30,60,90"),
        ],
        run: |c| {
            let company = c.company()?;
            let as_of = c.date_or_today("as-of")?;
            let limits = c
                .optional("days")
                .unwrap_or("30,60,90")
                .split(',')
                .map(|part| part.trim().parse())
                .collect::<std::result::Result<Vec<i64>, _>>()
                .map_err(|_| {
                    Error::Validation("Write --days as numbers such as 30,60,90".into())
                })?;
            let side = side(c).unwrap_or(crate::InvoiceKind::Sale);
            Ok(Output::Table(
                c.store.ageing_table(company, &as_of, side, &limits)?,
            ))
        },
    },
    Command {
        name: "report stock",
        about: "Stock quantities and values at average cost",
        writes: false,
        args: &[FROM, TO],
        run: |c| {
            let company = c.company()?;
            let period = c.period(company)?;
            Ok(Output::Table(
                c.store.stock_summary_table(company, &period)?,
            ))
        },
    },
    Command {
        name: "report cash-flow",
        about: "Cash and bank inflow and outflow by month",
        writes: false,
        args: &[FROM, TO],
        run: |c| {
            let company = c.company()?;
            let period = c.period(company)?;
            Ok(Output::Table(c.store.cash_flow_table(company, &period)?))
        },
    },
    Command {
        name: "report ratios",
        about: "Working capital, profitability and turnover ratios",
        writes: false,
        args: &[FROM, TO],
        run: |c| {
            let company = c.company()?;
            let period = c.period(company)?;
            Ok(Output::Table(c.store.ratio_table(company, &period)?))
        },
    },
    Command {
        name: "report exceptions",
        about: "Negative cash and stock, and missing or repeated numbers",
        writes: false,
        args: &[FROM, TO],
        run: |c| {
            let company = c.company()?;
            let period = c.period(company)?;
            Ok(Output::Table(c.store.exception_table(company, &period)?))
        },
    },
];

fn detail(c: &Context<'_>) -> Detail {
    match c.text("detail") {
        "groups" => Detail::Groups,
        "tree" => Detail::Tree,
        _ => Detail::Ledgers,
    }
}

fn side(c: &Context<'_>) -> Option<crate::InvoiceKind> {
    c.optional("side").map(|side| {
        invoice_kind(if side == "payable" {
            "purchase"
        } else {
            "sale"
        })
    })
}

fn year_before(date: &str) -> Result<String> {
    let day = crate::parse_date(date)?;
    NaiveDate::from_ymd_opt(day.year() - 1, day.month(), day.day())
        .or_else(|| NaiveDate::from_ymd_opt(day.year() - 1, day.month(), 28))
        .map(|day| day.to_string())
        .ok_or_else(|| Error::Validation("The date is too early".into()))
}
