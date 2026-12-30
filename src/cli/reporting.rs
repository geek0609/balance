//! Financial and stock reports.
use super::{arg, lookup::invoice_kind, Arg, Command, Context, Kind::*, Output, AS_OF, FROM, TO};
use crate::{
    analysis::{Cancelling, Statement},
    item_labels::StockSort,
    letters::Letter,
    reports::{Detail, Period},
    trade_reports::{RegisterBy, TradeBy},
    Error, Result,
};
use chrono::{Datelike, NaiveDate};
use serde_json::json;

const DETAIL: Arg = arg(
    "detail",
    Choice(&["groups", "tree", "ledgers"]),
    "How much to show. Defaults to ledgers",
);
const BY: Arg = arg(
    "by",
    Choice(&["month", "quarter", "half-year", "year"]),
    "A column for each of these",
);
const COMPARE: Arg = arg("compare", Flag, "Add the same period of the year before");

pub(super) const COMMANDS: &[Command] = &[
    Command {
        name: "report summary",
        about: "Key figures: profit so far, what is owed and overdue, and low stock",
        writes: false,
        args: &[AS_OF],
        run: |c| {
            let company = c.company()?;
            let day = c.date_or_today("as-of")?;
            let figures = c.store.key_figures(company, &day)?;
            let money = |hundredths: i128| crate::tables::plain(hundredths, 2);
            let mut owed = [(0_i128, 0_usize, 0_i128, 0_usize); 2];
            for bill in c.store.outstanding_invoices(company, &day)? {
                if bill.outstanding == 0 {
                    continue;
                }
                let side = &mut owed[usize::from(bill.kind == crate::InvoiceKind::Purchase)];
                side.0 += bill.outstanding;
                side.1 += 1;
                // Without a due date a bill is due on its day, as in report ageing.
                if *bill.due_date.as_ref().unwrap_or(&bill.date) < day {
                    side.2 += bill.outstanding;
                    side.3 += 1;
                }
            }
            let side = |(all, bills, late, late_bills): (i128, usize, i128, usize)| {
                json!({
                    "outstanding": money(all),
                    "bills": bills,
                    "overdue": money(late),
                    "overdue_bills": late_bills,
                })
            };
            Ok(Output::Value(json!({
                "company": c.store.company_name(company)?,
                "from": figures.from,
                "to": day,
                "income": money(figures.income),
                "expenses": money(figures.expenses),
                "profit": money(figures.profit),
                "assets": money(figures.assets),
                "liabilities": money(figures.liabilities),
                "receivable": side(owed[0]),
                "payable": side(owed[1]),
                "low_stock_items": c.store.low_stock(company, Some(&day))?.len(),
            })))
        },
    },
    Command {
        name: "report trial-balance",
        about: "Trial balance with opening, movement and closing",
        writes: false,
        args: &[
            FROM,
            TO,
            DETAIL,
            arg("group", Name, "One account group only"),
            BY,
            arg(
                "show",
                Choice(&["movement", "closing"]),
                "What the columns of --by hold. Defaults to movement",
            ),
            arg("budget", Name, "Add what this budget plans for the period, and the difference"),
        ],
        run: |c| {
            let company = c.company()?;
            let period = c.period(company)?;
            let group = c
                .optional("group")
                .map(|_| c.group(company, "group"))
                .transpose()?;
            let budget = c
                .optional("budget")
                .map(|name| super::office::budget(c, company, Some(name)))
                .transpose()?;
            if let Some(pieces) = pieces(c, company, &period)? {
                if budget.is_some() {
                    return Err(Error::Validation(
                        "Use either --by or --budget, not both".into(),
                    ));
                }
                return Ok(Output::Table(c.store.balances_by_period_table(
                    company,
                    &period,
                    &pieces,
                    detail(c),
                    group,
                    c.text("show") == "closing",
                )?));
            }
            Ok(Output::Table(c.store.trial_balance_with_budget(
                company,
                &period,
                detail(c),
                group,
                budget,
            )?))
        },
    },
    Command {
        name: "report profit-loss",
        about: "Trading and profit and loss account",
        writes: false,
        args: &[
            FROM,
            TO,
            DETAIL,
            COMPARE,
            BY,
            arg(
                "layout",
                Choice(&["usual", "schedule-iii"]),
                "schedule-iii has the heads companies must use (Division I). Defaults to usual",
            ),
        ],
        run: |c| {
            let company = c.company()?;
            let mut periods = vec![c.period(company)?];
            if c.flag("compare") {
                periods.push(Period::new(
                    &year_before(&periods[0].from)?,
                    &year_before(&periods[0].to)?,
                )?);
            } else if let Some(mut pieces) = pieces(c, company, &periods[0])? {
                // The whole period comes last, as the total.
                if pieces.len() > 1 {
                    pieces.append(&mut periods);
                }
                periods = pieces;
            }
            if c.text("layout") == "schedule-iii" {
                return Ok(Output::Table(c.store.schedule_three_profit_table(
                    company,
                    &periods,
                    detail(c),
                )?));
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
            arg("from", Date, "First day, with --by. Defaults to the start of the financial year"),
            BY,
            arg(
                "layout",
                Choice(&["usual", "schedule-iii"]),
                "schedule-iii has the heads companies must use (Division I). Defaults to usual",
            ),
        ],
        run: |c| {
            let company = c.company()?;
            let mut dates = vec![c.date_or_today("as-of")?];
            if c.flag("compare") {
                dates.push(year_before(&dates[0])?);
            } else if c.optional("by").is_some() {
                let from = match c.date("from")? {
                    Some(from) => from,
                    None => c.store.financial_year(company, &dates[0])?.from,
                };
                let whole = Period::new(&from, &dates[0])?;
                dates = pieces(c, company, &whole)?
                    .into_iter()
                    .flatten()
                    .map(|piece| piece.to)
                    .collect();
            }
            if c.text("layout") == "schedule-iii" {
                return Ok(Output::Table(c.store.schedule_three_table(
                    company,
                    &dates,
                    detail(c),
                )?));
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
        args: &[
            arg("ledger", Name, "Ledger").must().bare(),
            FROM,
            TO,
            arg("monthly", Flag, "Totals and balance of each month"),
        ],
        run: |c| {
            let company = c.company()?;
            let ledger = c.ledger(company, "ledger")?;
            let period = c.period(company)?;
            if c.flag("monthly") {
                return Ok(Output::Table(
                    c.store.ledger_months_table(company, ledger, &period)?,
                ));
            }
            Ok(Output::Table(
                c.store.ledger_table(company, ledger, &period)?,
            ))
        },
    },
    Command {
        name: "report register",
        about: "Number and total of vouchers by month, day or type, such as a sales register",
        writes: false,
        args: &[
            arg("type", Text, "One voucher type. Defaults to all").bare(),
            FROM,
            TO,
            arg("by", Choice(&["month", "day", "type"]), "Defaults to month"),
        ],
        run: |c| {
            let company = c.company()?;
            let period = c.period(company)?;
            let by = match c.text("by") {
                "day" => RegisterBy::Day,
                "type" => RegisterBy::Type,
                _ => RegisterBy::Month,
            };
            Ok(Output::Table(c.store.register_table(
                company,
                &period,
                c.optional("type"),
                by,
            )?))
        },
    },
    Command {
        name: "report profit",
        about: "Sales of goods, their cost and the profit on each bill, item, group or customer",
        writes: false,
        args: &[
            FROM,
            TO,
            arg(
                "by",
                Choice(&["bill", "item", "group", "category", "party"]),
                "Defaults to bill",
            ),
            arg("only", Text, "One item, group, category or customer, as chosen with --by"),
        ],
        run: |c| {
            let company = c.company()?;
            let period = c.period(company)?;
            let by = trade_by(c, TradeBy::Bill);
            Ok(Output::Table(c.store.profit_table(
                company,
                &period,
                by,
                c.optional("only"),
            )?))
        },
    },
    Command {
        name: "report trade",
        about: "Goods bought and sold with average rates, by item, group, category, customer or supplier",
        writes: false,
        args: &[
            FROM,
            TO,
            arg(
                "by",
                Choice(&["item", "group", "category", "party"]),
                "Defaults to item",
            ),
            arg("party", Name, "Dealings with one party only"),
            arg("item", Name, "One item only"),
        ],
        run: |c| {
            let company = c.company()?;
            let period = c.period(company)?;
            let party = c
                .optional("party")
                .map(|_| c.ledger(company, "party"))
                .transpose()?;
            let item = c
                .optional("item")
                .map(|name| c.item_named(company, name))
                .transpose()?;
            let by = trade_by(c, TradeBy::Item);
            Ok(Output::Table(
                c.store.trade_table(company, &period, by, party, item)?,
            ))
        },
    },
    Command {
        name: "report msme",
        about: "Bills of micro and small enterprises, the last day to pay them and what is late",
        writes: false,
        args: &[
            AS_OF,
            arg("late", Flag, "Only what is late"),
            arg(
                "bank-rate",
                Text,
                "Bank rate of the Reserve Bank in percent, to work out the interest due",
            ),
        ],
        run: |c| {
            let company = c.company()?;
            let day = c.date_or_today("as-of")?;
            let rate = c
                .optional("bank-rate")
                .map(crate::gst::parse_percent)
                .transpose()?;
            Ok(Output::Table(
                c.store.msme_table(company, &day, rate, c.flag("late"))?,
            ))
        },
    },
    Command {
        name: "report msme-form",
        about: "Figures of the half-yearly MSME Form 1: paid within 45 days, paid later and still owed",
        writes: false,
        args: &[
            arg(
                "from",
                Date,
                "First day. Defaults to the last half year that is over",
            ),
            arg("to", Date, "Last day"),
        ],
        run: |c| {
            let company = c.company()?;
            let usual = crate::supplier_dues::last_half_year(&super::today())?;
            let period = match (c.date("from")?, c.date("to")?) {
                (None, None) => usual,
                (Some(from), Some(to)) => Period::new(&from, &to)?,
                _ => {
                    return Err(Error::Validation(
                        "Give both the first and the last day".into(),
                    ))
                }
            };
            Ok(Output::Table(c.store.msme_form_table(company, &period)?))
        },
    },
    Command {
        name: "report reorder",
        about: "Items to order again, counting open orders",
        writes: false,
        args: &[],
        run: |c| {
            let company = c.company()?;
            Ok(Output::Table(c.store.reorder_table(company)?))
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
        about: "Stock quantities and values",
        writes: false,
        args: &[
            FROM,
            TO,
            arg(
                "by",
                Choice(&["item", "group", "category", "godown"]),
                "Headings and totals for each. Defaults to item. With godown, what each holds on the last day",
            ),
            arg(
                "only",
                Text,
                "One stock group, one category with --by category, or one godown with --by godown",
            ),
            arg(
                "valued-at",
                Choice(&["average", "monthly-average", "fifo", "lifo", "lifo-yearly", "last-purchase", "standard", "zero"]),
                "Value everything one way, to compare. Defaults to the method of each item",
            ),
        ],
        run: |c| {
            let company = c.company()?;
            let period = c.period(company)?;
            if c.optional("by") == Some("godown") {
                let only = c
                    .optional("only")
                    .map(|name| c.godown(company, Some(name)))
                    .transpose()?;
                return Ok(Output::Table(c.store.stock_by_godown_table(
                    company,
                    &period.to,
                    only,
                    c.optional("valued-at")
                        .and_then(crate::actual_cost::Costing::parse),
                )?));
            }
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
                c.optional("valued-at")
                    .and_then(crate::actual_cost::Costing::parse),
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
            arg(
                "layout",
                Choice(&["usual", "schedule-iii"]),
                "schedule-iii has the heads companies must use (Division I). Defaults to usual",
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
            Ok(Output::Table(c.store.combined_with_layout(
                &chosen,
                statement,
                &period,
                detail(c),
                cancel.then_some(&cancelling),
                c.text("layout") == "schedule-iii",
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

fn trade_by(c: &Context<'_>, usual: TradeBy) -> TradeBy {
    match c.text("by") {
        "bill" => TradeBy::Bill,
        "item" => TradeBy::Item,
        "group" => TradeBy::StockGroup,
        "category" => TradeBy::Category,
        "party" => TradeBy::Party,
        _ => usual,
    }
}

fn detail(c: &Context<'_>) -> Detail {
    match c.text("detail") {
        "groups" => Detail::Groups,
        "tree" => Detail::Tree,
        _ => Detail::Ledgers,
    }
}

/// A period in the pieces asked for with --by.
fn pieces(c: &Context<'_>, company: i64, period: &Period) -> Result<Option<Vec<Period>>> {
    let months = match c.optional("by") {
        Some("month") => 1,
        Some("quarter") => 3,
        Some("half-year") => 6,
        Some("year") => 12,
        _ => return Ok(None),
    };
    let year = c.store.financial_year(company, &period.from)?;
    let starts = crate::parse_date(&year.from)?.month();
    period.split(months, starts).map(Some)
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
