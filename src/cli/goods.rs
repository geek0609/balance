//! Stock journals, goods on the way, batches and changes to orders.
use super::{
    amount, arg, documents::by_number, done, field, fields, lookup::pick, Arg, Command, Context,
    Kind::*, Output, AS_OF, FROM, TO,
};
use crate::{
    orders::{OrderAmendmentDraft, OrderLine},
    parse_quantity,
    stock_journals::{
        StockJournalDraft, StockJournalKind, StockJournalLineDraft, StockJournalSide,
    },
    stock_transit::{StockArrivalDraft, StockDispatchDraft},
    tables::{Cell, ColumnKind as Column, ReportTable},
    voucher_delete::Paper,
    Error, Result,
};
use serde_json::{json, Value};

const DATE: Arg = arg("date", Date, "Defaults to today");
const NUMBER: Arg = arg("number", Text, "Defaults to the next one");
const REASON: Arg = arg("reason", Text, "Reason").must();
const ITEM: Arg = arg("item", Name, "Stock item").must().bare();
const ORDER: Arg = arg("order", Name, "Order number or id").must().bare();
const JOURNAL: Arg = arg("journal", Name, "Stock journal number or id")
    .must()
    .bare();
const DISPATCH: Arg = arg("dispatch", Name, "Dispatch number or id").must().bare();
const MOVES: &str = "Item; qty=10; godown=...; batch=...; amount=500";

const EXTRA: Arg = arg(
    "extra-cost",
    Amount,
    "Freight and the like, added to the value of the stock. Enter its payment as usual",
);

fn extra_cost(c: &Context<'_>) -> Result<Option<i64>> {
    let extra = c
        .optional("extra-cost")
        .map(crate::parse_amount)
        .transpose()?;
    if extra.is_some_and(|extra| extra <= 0) {
        return Err(Error::Validation(
            "The extra cost must be more than zero".into(),
        ));
    }
    Ok(extra)
}

pub(super) const COMMANDS: &[Command] = &[
    Command {
        name: "stock journal",
        about: "Use up some items and take in others, such as for repacking, breakage or assembly",
        writes: true,
        args: &[
            arg("out", Fields, MOVES).many(),
            arg("in", Fields, MOVES).many(),
            DATE,
            NUMBER,
            arg("narration", Text, "Narration"),
            arg("manufacturing", Flag, "Call it a manufacturing journal"),
        ],
        run: journal,
    },
    Command {
        name: "stock journals",
        about: "List stock journals with their items",
        writes: false,
        args: &[FROM, TO],
        run: journals,
    },
    Command {
        name: "stock reverse-journal",
        about: "Undo a stock journal with an opposite one",
        writes: true,
        args: &[JOURNAL, REASON, DATE, NUMBER],
        run: |c| {
            let company = c.company()?;
            let list: Vec<_> = c
                .store
                .stock_journals(company)?
                .into_iter()
                .map(|j| (j.id, j.reference))
                .collect();
            let id = by_number("stock journal", c.text("journal"), &list)?;
            let number = journal_number(c, company)?;
            let date = c.date_or_today("date")?;
            let reason = c.text("reason").to_owned();
            let undo = c
                .store
                .reverse_stock_journal(company, id, &date, &number, &reason)?;
            done(undo, format!("Stock journal {number} saved"))
        },
    },
    Command {
        name: "stock delete-journal",
        about: "Delete a mistaken stock journal, also one of a job work order",
        writes: true,
        args: &[JOURNAL],
        run: |c| {
            let company = c.company()?;
            let list: Vec<_> = c
                .store
                .stock_journals(company)?
                .into_iter()
                .map(|j| (j.id, j.reference))
                .collect();
            let id = by_number("stock journal", c.text("journal"), &list)?;
            super::documents::delete(c, company, Paper::StockJournal, id)
        },
    },
    Command {
        name: "stock entries",
        about: "Adjustments, transfers, dispatches, counts and production with their ids",
        writes: false,
        args: &[FROM, TO],
        run: |c| {
            let company = c.company()?;
            let period = c.period(company)?;
            Ok(Output::Table(
                c.store.stock_entries_table(company, &period)?,
            ))
        },
    },
    Command {
        name: "stock delete",
        about: "Delete a mistaken stock entry by its kind and id, as stock entries lists them",
        writes: true,
        args: &[
            arg(
                "kind",
                Choice(&["adjustment", "transfer", "dispatch", "count", "production"]),
                "Kind of entry",
            )
            .must()
            .bare(),
            arg("id", Number, "Id").must().bare(),
        ],
        run: |c| {
            let company = c.company()?;
            let paper = match c.text("kind") {
                "transfer" => Paper::Transfer,
                "dispatch" => Paper::Dispatch,
                "count" => Paper::Count,
                "production" => Paper::Production,
                _ => Paper::Adjustment,
            };
            let id = c.number("id")?.unwrap_or(0);
            super::documents::delete(c, company, paper, id)
        },
    },
    Command {
        name: "stock dispatch",
        about: "Send stock to another godown where it arrives later",
        writes: true,
        args: &[
            ITEM,
            arg("qty", Text, "Quantity in the item's unit").must(),
            arg("from", Name, "Godown the stock leaves").must(),
            arg("to", Name, "Godown it is meant for").must(),
            arg("batch", Name, "Batch"),
            arg("number", Text, "Dispatch or lorry receipt number").must(),
            EXTRA,
            REASON,
            DATE,
        ],
        run: |c| {
            let company = c.company()?;
            let item = c.item_named(company, c.text("item"))?;
            let draft = StockDispatchDraft {
                item_id: item,
                batch_id: batch(c, company, item, c.optional("batch"))?,
                from_location_id: c.godown(company, Some(c.text("from")))?,
                to_location_id: c.godown(company, Some(c.text("to")))?,
                date: c.date_or_today("date")?,
                quantity: super::trade::packed_quantity(c, company, item, c.text("qty"))?.0,
                reference: c.text("number").to_owned(),
                reason: c.text("reason").to_owned(),
            };
            let extra = extra_cost(c)?;
            let id = c.store.dispatch_stock(company, &draft)?;
            if let Some(extra) = extra {
                c.store.set_stock_dispatch_cost(company, id, extra)?;
            }
            done(id, format!("{} is on its way", draft.reference))
        },
    },
    Command {
        name: "stock arrive",
        about: "Take in stock that was dispatched, or take it back where it came from",
        writes: true,
        args: &[
            DISPATCH,
            arg("qty", Text, "Defaults to all that is on the way"),
            arg("returned", Flag, "It came back to the godown it left"),
            arg(
                "number",
                Text,
                "Arrival number. Defaults to one made from the dispatch number",
            ),
            arg("reason", Text, "Reason"),
            EXTRA,
            DATE,
        ],
        run: |c| {
            let company = c.company()?;
            let extra = extra_cost(c)?;
            if extra.is_some() && c.flag("returned") {
                return Err(Error::Validation(
                    "Goods that came back take no extra cost. Enter it as an expense".into(),
                ));
            }
            let sent = c.store.stock_dispatches(company, None)?;
            let list: Vec<_> = sent.iter().map(|d| (d.id, d.reference.clone())).collect();
            let id = by_number("dispatch", c.text("dispatch"), &list)?;
            let on_way = sent
                .iter()
                .find(|d| d.id == id)
                .ok_or_else(|| Error::Validation("Dispatch not found".into()))?;
            let returned = c.flag("returned");
            let draft = StockArrivalDraft {
                date: c.date_or_today("date")?,
                quantity: match c.optional("qty") {
                    Some(text) => {
                        let item = c.item_named(company, &on_way.item)?;
                        super::trade::packed_quantity(c, company, item, text)?.0
                    }
                    None => on_way.in_transit(),
                },
                returned,
                reference: match c.optional("number") {
                    Some(number) => number.to_owned(),
                    None => {
                        let before = c.store.stock_arrivals(company, id, None)?.len();
                        format!("{}/{}", on_way.reference, before + 1)
                    }
                },
                reason: c
                    .optional("reason")
                    .unwrap_or(if returned { "Returned" } else { "Received" })
                    .to_owned(),
            };
            let arrival = c.store.record_stock_arrival(company, id, &draft)?;
            if let Some(extra) = extra {
                c.store.set_stock_arrival_cost(company, arrival, extra)?;
            }
            done(arrival, "Arrival saved")
        },
    },
    Command {
        name: "stock in-transit",
        about: "Dispatches with what has arrived and what is still on the way",
        writes: false,
        args: &[AS_OF, arg("all", Flag, "Also those that have arrived")],
        run: |c| {
            let company = c.company()?;
            let as_of = c.date("as-of")?;
            let mut table = ReportTable::new(
                "Stock in transit",
                &c.store.company_name(company)?,
                &as_of
                    .as_deref()
                    .map(|day| format!("As of {day}"))
                    .unwrap_or_default(),
                &[
                    ("Date", Column::Date),
                    ("Number", Column::Text),
                    ("Item", Column::Text),
                    ("From", Column::Text),
                    ("To", Column::Text),
                    ("Sent", Column::Quantity),
                    ("Received", Column::Quantity),
                    ("Returned", Column::Quantity),
                    ("On the way", Column::Quantity),
                    ("Id", Column::Count),
                ],
            );
            for d in c.store.stock_dispatches(company, as_of.as_deref())? {
                if d.in_transit() == 0 && !c.flag("all") {
                    continue;
                }
                let on_way = d.in_transit();
                table.push(vec![
                    d.date.into(),
                    d.reference.into(),
                    d.item.into(),
                    d.from.into(),
                    d.to.into(),
                    d.quantity.into(),
                    d.received.into(),
                    d.returned.into(),
                    on_way.into(),
                    d.id.into(),
                ]);
            }
            Ok(Output::Table(table))
        },
    },
    Command {
        name: "batch create",
        about: "Create a batch or lot of an item",
        writes: true,
        args: &[
            ITEM,
            arg("name", Text, "Batch number").must(),
            arg("made", Date, "Manufacturing date"),
            arg("expires", Date, "Expiry date"),
        ],
        run: |c| {
            let company = c.company()?;
            let item = c.item_named(company, c.text("item"))?;
            let id = c.store.create_stock_batch(
                company,
                item,
                c.text("name"),
                c.date("made")?.as_deref(),
                c.date("expires")?.as_deref(),
            )?;
            done(id, format!("Batch {} created", c.text("name")))
        },
    },
    Command {
        name: "batch delete",
        about: "Delete a batch that nothing uses",
        writes: true,
        args: &[
            arg("item", Name, "Stock item").must(),
            arg("batch", Name, "Batch").must().bare(),
        ],
        run: |c| {
            let company = c.company()?;
            let item = c.item_named(company, c.text("item"))?;
            let id = batch(c, company, item, c.optional("batch"))?
                .ok_or_else(|| Error::Validation("Name the batch".into()))?;
            super::documents::delete(c, company, Paper::Batch, id)
        },
    },
    Command {
        name: "batch list",
        about: "Batches with their quantity and expiry",
        writes: false,
        args: &[
            arg("item", Name, "One item only").bare(),
            AS_OF,
            arg(
                "expiring",
                Number,
                "Only those that expire within this many days",
            ),
        ],
        run: batches,
    },
    Command {
        name: "order amend",
        about: "Change an order. What it said before is kept. Giving a line replaces all lines",
        writes: true,
        args: &[
            ORDER,
            arg("line", Fields, "Item; qty=10; rate=50").many(),
            arg("expected", Date, "New delivery date"),
            arg("notes", Text, "New notes"),
            arg("number", Text, "New order number"),
            REASON,
        ],
        run: amend,
    },
    Command {
        name: "order close-line",
        about: "Give up on the rest of one item of an order",
        writes: true,
        args: &[
            ORDER,
            arg("item", Name, "Item").must(),
            arg("qty", Text, "Defaults to all that is not delivered"),
            REASON,
            DATE,
        ],
        run: |c| {
            let company = c.company()?;
            let order = order(c, company)?;
            let item = c.item_named(company, c.text("item"))?;
            let quantity = match c.optional("qty") {
                Some(text) => parse_quantity(text)?,
                None => c
                    .store
                    .order_detail(company, order)?
                    .lines
                    .iter()
                    .filter(|l| l.line.item_id == item)
                    .map(|l| l.line.quantity - l.fulfilled - l.preclosed)
                    .sum(),
            };
            let (date, reason) = (c.date_or_today("date")?, c.text("reason").to_owned());
            let id = c
                .store
                .preclose_order_line(company, order, item, &date, quantity, &reason)?;
            done(id, "Rest of the line closed")
        },
    },
    Command {
        name: "order reopen-line",
        about: "Expect an item again that was given up on",
        writes: true,
        args: &[ORDER, arg("item", Name, "Item").must(), REASON, DATE],
        run: |c| {
            let company = c.company()?;
            let order = order(c, company)?;
            let item = c.item_named(company, c.text("item"))?;
            let detail = c.store.order_detail(company, order)?;
            let name = detail
                .lines
                .iter()
                .find(|l| l.line.item_id == item)
                .map(|l| l.item.clone())
                .unwrap_or_default();
            let closure = detail
                .line_closures
                .iter()
                .rev()
                .find(|l| l.item == name && l.reopened_on.is_none())
                .map(|l| l.id)
                .ok_or_else(|| Error::Validation("This item is not closed on the order".into()))?;
            let (date, reason) = (c.date_or_today("date")?, c.text("reason").to_owned());
            c.store
                .reopen_order_line(company, order, closure, &date, &reason)?;
            done(closure, "Line opened again")
        },
    },
];

fn order(c: &Context<'_>, company: i64) -> Result<i64> {
    let list: Vec<_> = c
        .store
        .orders(company)?
        .into_iter()
        .map(|o| (o.id, o.reference))
        .collect();
    by_number("order", c.text("order"), &list)
}

fn batch(c: &Context<'_>, company: i64, item: i64, name: Option<&str>) -> Result<Option<i64>> {
    let Some(name) = name else {
        return Ok(None);
    };
    let list: Vec<_> = c
        .store
        .stock_batches(company, item)?
        .into_iter()
        .map(|b| (b.id, b.name))
        .collect();
    pick("batch", name, &list).map(Some)
}

fn journal_number(c: &Context<'_>, company: i64) -> Result<String> {
    if let Some(number) = c.optional("number") {
        return Ok(number.to_owned());
    }
    let highest = c
        .store
        .stock_journals(company)?
        .iter()
        .filter_map(|j| j.reference.parse::<u64>().ok())
        .max()
        .unwrap_or(0);
    Ok((highest + 1).to_string())
}

fn journal(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    let mut lines = Vec::new();
    for (name, side) in [
        ("out", StockJournalSide::Source),
        ("in", StockJournalSide::Destination),
    ] {
        for value in c.list(name) {
            let map = fields(value, "item", &["qty", "godown", "batch", "amount"])?;
            let item = c.item_named(company, field(&map, "item").unwrap_or_default())?;
            let text = field(&map, "qty")
                .ok_or_else(|| Error::Validation(format!("A line needs qty: {value}")))?;
            let (quantity, _) = super::trade::packed_quantity(c, company, item, text)?;
            lines.push(StockJournalLineDraft {
                side,
                item_id: item,
                location_id: c.godown(company, field(&map, "godown"))?,
                batch_id: batch(c, company, item, field(&map, "batch"))?,
                quantity,
                amount: field(&map, "amount").map(amount).transpose()?,
            });
        }
    }
    if lines.is_empty() {
        return Err(Error::Validation("Give at least one --out or --in".into()));
    }
    let draft = StockJournalDraft {
        kind: if c.flag("manufacturing") {
            StockJournalKind::Manufacturing
        } else {
            StockJournalKind::Stock
        },
        date: c.date_or_today("date")?,
        reference: journal_number(c, company)?,
        narration: c.text("narration").to_owned(),
        lines,
    };
    let preview = c.store.preview_stock_journal(company, &draft)?;
    let id = c.store.post_stock_journal(company, &preview)?;
    Ok(Output::Value(json!({
        "id": id,
        "number": draft.reference,
        "balances": preview.balances().iter().map(|b| json!({
            "item": b.item,
            "godown": b.location,
            "batch": b.batch,
            "before": crate::format_quantity(b.before),
            "after": crate::format_quantity(b.after()),
        })).collect::<Vec<Value>>(),
        "message": format!("Stock journal {} saved", draft.reference),
    })))
}

fn journals(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    let period = c.period(company)?;
    let mut table = ReportTable::new(
        "Stock journals",
        &c.store.company_name(company)?,
        &period.label(),
        &[
            ("Date", Column::Date),
            ("Number", Column::Text),
            ("Type", Column::Text),
            ("Item", Column::Text),
            ("Godown", Column::Text),
            ("Batch", Column::Text),
            ("Quantity", Column::Quantity),
            ("Value", Column::Money),
            ("Narration", Column::Text),
            ("Reversed", Column::Date),
            ("Id", Column::Count),
        ],
    );
    for j in c.store.stock_journals(company)?.into_iter().rev() {
        if j.date < period.from || j.date > period.to {
            continue;
        }
        for entry in c.store.stock_journal_entries(company, j.id)? {
            for part in &entry.allocations {
                table.push(vec![
                    j.date.as_str().into(),
                    j.reference.as_str().into(),
                    j.voucher_type.as_str().into(),
                    entry.item.as_str().into(),
                    part.location.as_str().into(),
                    part.batch.clone().unwrap_or_default().into(),
                    part.quantity.into(),
                    part.amount.into(),
                    j.narration.as_str().into(),
                    j.reversal.as_ref().map(|r| r.date.clone()).into(),
                    j.id.into(),
                ]);
            }
        }
    }
    table
        .notes
        .push("Negative quantities went out and positive ones came in.".into());
    Ok(Output::Table(table))
}

fn batches(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    let as_of = c.date_or_today("as-of")?;
    let within = c.number("expiring")?;
    let limit = within
        .map(|days| {
            let days = u64::try_from(days)
                .map_err(|_| Error::Validation("Days must not be negative".into()))?;
            Ok::<_, Error>((crate::parse_date(&as_of)? + chrono::Days::new(days)).to_string())
        })
        .transpose()?;
    let only = c
        .optional("item")
        .map(|name| c.item_named(company, name))
        .transpose()?;
    let mut table = ReportTable::new(
        "Batches",
        &c.store.company_name(company)?,
        &format!("As of {as_of}"),
        &[
            ("Item", Column::Text),
            ("Batch", Column::Text),
            ("Made", Column::Date),
            ("Expires", Column::Date),
            ("Quantity", Column::Quantity),
            ("Status", Column::Text),
        ],
    );
    for item in c.store.stock_items(company)? {
        if only.is_some_and(|id| id != item.id) {
            continue;
        }
        for b in c.store.stock_batches(company, item.id)? {
            if let Some(limit) = &limit {
                if b.expires_on.as_ref().is_none_or(|day| day > limit) {
                    continue;
                }
            }
            let quantity =
                c.store
                    .stock_batch_quantity(company, item.id, b.id, None, Some(&as_of))?;
            let expired = b.expires_on.as_ref().is_some_and(|day| *day < as_of);
            table.push(vec![
                item.name.as_str().into(),
                b.name.into(),
                b.manufactured_on.into(),
                b.expires_on.into(),
                Cell::from(quantity),
                if expired { "Expired" } else { "" }.into(),
            ]);
        }
    }
    Ok(Output::Table(table))
}

fn amend(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    let id = order(c, company)?;
    let current = c.store.order_detail(company, id)?;
    let mut lines: Vec<OrderLine> = current.lines.iter().map(|l| l.line.clone()).collect();
    if !c.list("line").is_empty() {
        let before = lines;
        lines = c
            .list("line")
            .iter()
            .map(|value| {
                let map = fields(value, "item", &["qty", "rate"])?;
                let item = c.item_named(company, field(&map, "item").unwrap_or_default())?;
                let old = before.iter().find(|l| l.item_id == item);
                let missing =
                    |key: &str| Error::Validation(format!("A new line needs {key}: {value}"));
                let (quantity, holds) = match field(&map, "qty") {
                    Some(text) => super::trade::packed_quantity(c, company, item, text)?,
                    None => (old.map(|l| l.quantity).ok_or_else(|| missing("qty"))?, 1000),
                };
                Ok(OrderLine {
                    item_id: item,
                    quantity,
                    unit_price: match field(&map, "rate") {
                        Some(text) => super::trade::unit_price(amount(text)?, holds)?,
                        None => old.map(|l| l.unit_price).ok_or_else(|| missing("rate"))?,
                    },
                })
            })
            .collect::<Result<_>>()?;
    }
    let draft = OrderAmendmentDraft {
        base_revision: current.summary.revision,
        reference: c
            .optional("number")
            .unwrap_or(&current.summary.reference)
            .to_owned(),
        expected_on: match c.date("expected")? {
            Some(day) => Some(day),
            None => current.summary.expected_on.clone(),
        },
        notes: c
            .given("notes")
            .unwrap_or(&current.summary.notes)
            .to_owned(),
        lines,
        reason: c.text("reason").to_owned(),
    };
    c.store.amend_order(company, id, &draft)?;
    done(id, format!("Order {} changed", draft.reference))
}
