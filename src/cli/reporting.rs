//! Financial and stock reports.
use super::{arg, lookup::invoice_kind, Arg, Command, Context, Kind::*, Output, AS_OF, FROM, TO};
use crate::{
    analysis::{Cancelling, Statement},
    item_labels::StockSort,
    letters::Letter,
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
        name: "letter reminder",
        about: "Reminders to customers with overdue bills, one page for each",
        writes: false,
        args: &[
            arg("party", Name, "One customer. Defaults to everyone overdue").bare(),
            arg(
                "overdue",
                Number,
                "Only bills late by more than this many days. Defaults to 0",
            ),
            AS_OF,
        ],
        run: |c| {
            let overdue = c.number("overdue")?.unwrap_or(0);
            letters(c, Letter::Reminder { overdue })
        },
    },
    Command {
        name: "letter confirmation",
        about: "Letters asking customers and suppliers to confirm their balance, one page for each",
        writes: false,
        args: &[
            arg(
                "party",
                Name,
                "One party. Defaults to everyone with a balance",
            )
            .bare(),
            AS_OF,
        ],
        run: |c| letters(c, Letter::Confirmation),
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
            let limits = day_limits(c)?;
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
        args: &[
            FROM,
            TO,
            arg(
                "by",
                Choice(&["item", "group", "category"]),
                "Headings and totals for each. Defaults to item",
            ),
            arg(
                "only",
                Text,
                "One stock group, or one category with --by category",
            ),
        ],
        run: |c| {
            let company = c.company()?;
            let period = c.period(company)?;
            let by = match c.optional("by") {
                Some("category") => StockSort::Categories,
                None | Some("item") if c.optional("only").is_none() => StockSort::Items,
                _ => StockSort::Groups,
            };
            Ok(Output::Table(c.store.stock_summary_by(
                company,
                &period,
                by,
                c.optional("only"),
            )?))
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
        name: "report due-dates",
        about:
            "GST, TDS, provident fund and ESI to pay and file, with the interest on what is late",
        writes: false,
        args: &[
            arg(
                "from",
                Date,
                "First month. Defaults to the start of the financial year",
            ),
            arg(
                "to",
                Date,
                "How things stand on this day. Defaults to today",
            ),
            arg("all", Flag, "Also what is paid already"),
        ],
        run: |c| {
            let company = c.company()?;
            let to = c.date_or_today("to")?;
            let from = match c.date("from")? {
                Some(from) => from,
                None => c.store.financial_year(company, &to)?.from,
            };
            Ok(Output::Table(c.store.due_dates_table(
                company,
                &crate::reports::Period::new(&from, &to)?,
                c.flag("all"),
            )?))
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
    Command {
        name: "report funds-flow",
        about: "Where money came from and what it was used for",
        writes: false,
        args: &[FROM, TO],
        run: |c| {
            let company = c.company()?;
            let period = c.period(company)?;
            Ok(Output::Table(c.store.funds_flow_table(company, &period)?))
        },
    },
    Command {
        name: "report interest",
        about: "Interest on overdue bills",
        writes: false,
        args: &[
            AS_OF,
            arg(
                "rate",
                Text,
                "Percent a year. Defaults to the rate of each ledger",
            ),
            arg("party", Name, "One party"),
        ],
        run: |c| {
            let company = c.company()?;
            let day = c.date_or_today("as-of")?;
            let rate = c
                .optional("rate")
                .map(crate::gst::parse_percent)
                .transpose()?;
            let party = c
                .optional("party")
                .map(|_| c.ledger(company, "party"))
                .transpose()?;
            Ok(Output::Table(
                c.store.interest_table(company, &day, rate, party)?,
            ))
        },
    },
    Command {
        name: "report stock-ageing",
        about: "Stock on hand by how long ago it came in",
        writes: false,
        args: &[AS_OF, arg("days", Text, "Limits, by default 30,60,90")],
        run: |c| {
            let company = c.company()?;
            let day = c.date_or_today("as-of")?;
            let limits = day_limits(c)?;
            Ok(Output::Table(
                c.store.stock_ageing_table(company, &day, &limits)?,
            ))
        },
    },
    Command {
        name: "combined report",
        about: "One statement for several companies, with a column for each",
        writes: false,
        args: &[
            arg(
                "statement",
                Choice(&["balance-sheet", "profit-loss", "trial-balance"]),
                "Defaults to balance-sheet",
            ),
            arg(
                "companies",
                Text,
                "Names separated by commas. Defaults to all",
            ),
            FROM,
            TO,
            DETAIL,
            arg(
                "cancel",
                Flag,
                "Cancel out what the companies owe and sell each other. Link their ledgers first, with company link",
            ),
            arg(
                "stock-profit",
                Amount,
                "With --cancel: profit in goods bought from each other and still in stock at the end",
            ),
            arg(
                "opening-stock-profit",
                Amount,
                "With --cancel: the same for the stock at the start",
            ),
        ],
        run: |c| {
            let all: Vec<(i64, String)> = c
                .store
                .companies()?
                .into_iter()
                .map(|company| (company.id, company.name))
                .collect();
            let chosen: Vec<i64> = match c.optional("companies") {
                None => all.iter().map(|(id, _)| *id).collect(),
                Some(names) => names
                    .split(',')
                    .map(|name| super::lookup::pick("company", name.trim(), &all))
                    .collect::<Result<_>>()?,
            };
            let cancelling = Cancelling {
                opening_stock_profit: c.amount("opening-stock-profit")?.unwrap_or(0),
                closing_stock_profit: c.amount("stock-profit")?.unwrap_or(0),
            };
            let cancel = c.flag("cancel");
            if !cancel && (c.optional("stock-profit").is_some() || c.optional("opening-stock-profit").is_some()) {
                return Err(Error::Validation("Profit in stock is only taken out with --cancel".into()));
            }
            let first = *chosen
                .first()
                .ok_or_else(|| Error::Validation("There are no companies yet".into()))?;
            let period = c.period(first)?;
            let statement = match c.text("statement") {
                "profit-loss" => Statement::ProfitAndLoss,
                "trial-balance" => Statement::TrialBalance,
                _ => Statement::BalanceSheet,
            };
            Ok(Output::Table(c.store.combined_table(
                &chosen,
                statement,
                &period,
                detail(c),
                cancel.then_some(&cancelling),
            )?))
        },
    },
];

fn day_limits(c: &Context<'_>) -> Result<Vec<i64>> {
    c.optional("days")
        .unwrap_or("30,60,90")
        .split(',')
        .map(|part| part.trim().parse())
        .collect::<std::result::Result<_, _>>()
        .map_err(|_| Error::Validation("Write --days as numbers such as 30,60,90".into()))
}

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

fn letters(c: &mut Context<'_>, letter: Letter) -> Result<Output> {
    let company = c.company()?;
    let as_of = c.date_or_today("as-of")?;
    let party = c
        .optional("party")
        .map(|name| c.ledger_named(company, name))
        .transpose()?;
    Ok(Output::Page(
        c.store.letters_html(company, letter, &as_of, party)?.0,
    ))
}
