//! Orders, quotations, delivery and receipt notes, returns and advances.
use super::{
    amount, arg, done, field, fields,
    lookup::{invoice_kind, pick},
    pair,
    trade::{check_limit, created, gst_choices, invoice_draft, INVOICE_ARGS},
    Arg, Command, Context,
    Kind::*,
    Output, AS_OF, FROM, TO,
};
use crate::{
    advances::AdvanceDraft,
    format_amount, format_quantity,
    invoice_credits::CreditLineDraft,
    invoice_returns::StockReturnDraft,
    orders::{OrderDraft, OrderLine},
    parse_quantity,
    reports::Papers,
    stock_notes::{StockNoteDraft, StockNoteLineDraft},
    tables::{ColumnKind as Column, ReportTable},
    voucher_delete::Paper,
    Error, InvoiceKind, Result, VoucherKind,
};
use serde_json::json;

const DATE: Arg = arg("date", Date, "Defaults to today");
const NUMBER: Arg = arg("number", Text, "Defaults to the next one");
const REASON: Arg = arg("reason", Text, "Reason").must();
const SIDE: Arg = arg("kind", Choice(&["sale", "purchase"]), "Sale or purchase").must();
const PARTY: Arg = arg("party", Name, "Customer or supplier ledger").must();
const LINE: Arg = arg("line", Fields, "Item; qty=10; rate=50; discount=5%")
    .must()
    .many();
const ORDER_LINE: Arg = arg(
    "line",
    Fields,
    "Item; qty=10; rate=50; discount=5%; godown=..",
)
.must()
.many();
const ORDER: Arg = arg("order", Name, "Order number or id").must().bare();
const QUOTE: Arg = arg("quotation", Name, "Quotation number or id")
    .must()
    .bare();
const NOTE: Arg = arg("note", Name, "Note number or id").must().bare();
const EXPECTED: Arg = arg("expected", Date, "Expected delivery");
const NOTES: Arg = arg("notes", Text, "Notes");
const PAGE: &str = "Page to print. Add --output FILE.pdf or FILE.html";

pub(super) const COMMANDS: &[Command] = &[
    Command {
        name: "order list",
        about: "List sales and purchase orders",
        writes: false,
        args: &[
            arg("kind", Choice(&["sale", "purchase"]), "Sales or purchases only"),
            arg("open", Flag, "Leave out fulfilled and closed orders"),
        ],
        run: order_list,
    },
    Command {
        name: "order show",
        about: "Show an order with what is delivered and billed",
        writes: false,
        args: &[ORDER],
        run: order_show,
    },
    Command {
        name: "order create",
        about: "Create a sales or purchase order",
        writes: true,
        args: &[SIDE, PARTY, NUMBER, DATE, EXPECTED, ORDER_LINE, NOTES],
        run: |c| {
            let company = c.company()?;
            let draft = order_draft(c, company, Papers::Orders)?;
            let mut godowns = Vec::new();
            for (value, line) in c.list("line").iter().zip(&draft.lines) {
                let map = fields(value, "item", ORDER_FIELDS)?;
                if let Some(name) = field(&map, "godown") {
                    godowns.push((line.item_id, c.godown(company, Some(name))?));
                }
            }
            let id = c.store.create_order(company, &draft)?;
            for (item, godown) in godowns {
                c.store.set_order_godown(company, id, item, godown)?;
            }
            let limit = c.store.ledger_terms(company, draft.party_ledger_id)?.credit_limit;
            if let Some(limit) = limit.filter(|_| draft.kind == InvoiceKind::Sale) {
                let owed = c.store.ledger_facts(company, draft.party_ledger_id, "9999-12-31")?.balance;
                let mut after = i128::from(owed);
                for line in &draft.lines {
                    after += i128::from(crate::inventory::discounted_line_amount(line.quantity, line.unit_price, &crate::inventory::InvoiceDiscount::None)?.0);
                }
                if after > i128::from(limit) {
                    return done(id, format!(
                        "Order {} created. With it the customer owes {} before tax, over the credit limit of {}",
                        draft.reference, crate::tables::grouped(after, 2, true), crate::format_amount(limit)
                    ));
                }
            }
            done(id, format!("Order {} created", draft.reference))
        },
    },
    Command {
        name: "order close",
        about: "Close an order that will not be completed",
        writes: true,
        args: &[ORDER, REASON],
        run: |c| {
            let company = c.company()?;
            let order = find_order(c, company)?;
            let reason = c.text("reason").to_owned();
            c.store.close_order(company, order, &reason)?;
            done(order, "Order closed")
        },
    },
    Command {
        name: "order delete",
        about: "Delete a mistaken order that nothing was delivered or billed for. Its quotation is open again",
        writes: true,
        args: &[ORDER],
        run: |c| {
            let company = c.company()?;
            let id = find_order(c, company)?;
            delete(c, company, Paper::Order, id)
        },
    },
    Command {
        name: "order print",
        about: PAGE,
        writes: false,
        args: &[ORDER],
        run: |c| {
            let company = c.company()?;
            let order = find_order(c, company)?;
            page(|path| c.store.export_order_html(company, order, path))
        },
    },
    Command {
        name: "order invoice",
        about: "Invoice an order. Takes the same options as invoice create",
        writes: true,
        args: ORDER_INVOICE,
        run: |c| {
            let company = c.company()?;
            let order = find_order(c, company)?;
            let side = c
                .store
                .orders(company)?
                .into_iter()
                .find(|o| o.id == order)
                .map(|o| (o.kind, o.party_ledger_id))
                .ok_or_else(|| Error::Validation("Order not found".into()))?;
            let mut draft = invoice_draft(c, company, side.0, side.1)?;
            let named = c.store.order_godowns(company, order)?;
            // A line that names no godown takes the one of the order.
            for (value, line) in c.list("line").iter().zip(&mut draft.lines) {
                let given = match value.as_str() {
                    Some(text) => text
                        .split(';')
                        .filter_map(|part| part.split_once('='))
                        .any(|(key, _)| key.trim().eq_ignore_ascii_case("godown")),
                    None => value["godown"].as_str().is_some_and(|name| !name.is_empty()),
                };
                if !given {
                    line.location_id = named
                        .get(&line.item_id)
                        .copied()
                        .unwrap_or(line.location_id);
                }
            }
            if draft.lines.is_empty() {
                let godown = c.godown(company, None)?;
                let detail = c.store.order_detail(company, order)?;
                draft.lines = detail
                    .lines
                    .iter()
                    .filter(|l| l.line.quantity > l.fulfilled + l.preclosed)
                    .map(|l| {
                        super::trade::plain_line(
                            l.line.item_id,
                            named.get(&l.line.item_id).copied().unwrap_or(godown),
                            l.line.quantity - l.fulfilled - l.preclosed,
                            l.line.unit_price,
                        )
                    })
                    .collect();
            }
            let id = match gst_choices(c, company, side.1)? {
                Some(choices) => {
                    check_limit(c, company, &draft, Some(&choices), 0)?;
                    let taxed = c.store.apply_gst(company, &draft, &choices)?;
                    let id = c.store.invoice_order(company, order, &taxed.draft)?;
                    c.store.record_gst(company, id, &taxed)?;
                    id
                }
                None => {
                    check_limit(c, company, &draft, None, 0)?;
                    c.store.invoice_order(company, order, &draft)?
                }
            };
            created(c, company, id)
        },
    },
    Command {
        name: "order pending",
        about: "Quantities still to deliver or receive",
        writes: false,
        args: &[
            arg("kind", Choice(&["sale", "purchase"]), "Sales or purchases only"),
            arg("through", Date, "Expected on or before this day"),
        ],
        run: |c| {
            let company = c.company()?;
            let through = c.date("through")?;
            let rows = c.store.pending_order_schedule(
                company,
                c.optional("kind").map(invoice_kind),
                through.as_deref(),
            )?;
            let mut table = new_table(
                c,
                company,
                "Pending orders",
                &[
                    ("Kind", Column::Text),
                    ("Order", Column::Text),
                    ("Party", Column::Text),
                    ("Expected", Column::Date),
                    ("Item", Column::Text),
                    ("Unit", Column::Text),
                    ("Remaining", Column::Quantity),
                ],
            )?;
            for row in rows {
                table.push(vec![
                    row.kind.as_str().into(),
                    row.reference.into(),
                    row.party.into(),
                    row.expected_on.map(|date| date.to_string()).into(),
                    row.item.into(),
                    row.unit.into(),
                    row.remaining.into(),
                ]);
            }
            Ok(Output::Table(table))
        },
    },
    Command {
        name: "quotation list",
        about: "List quotations",
        writes: false,
        args: &[],
        run: quotation_list,
    },
    Command {
        name: "quotation create",
        about: "Create a quotation",
        writes: true,
        args: &[
            SIDE,
            PARTY,
            NUMBER,
            DATE,
            EXPECTED,
            LINE,
            NOTES,
            arg("valid-through", Date, "Last day the prices hold"),
        ],
        run: |c| {
            let company = c.company()?;
            let draft = order_draft(c, company, Papers::Quotations)?;
            let valid = c.date("valid-through")?;
            let id = c.store.create_quotation(company, &draft, valid.as_deref())?;
            done(id, format!("Quotation {} created", draft.reference))
        },
    },
    Command {
        name: "quotation accept",
        about: "Turn a quotation into an order",
        writes: true,
        args: &[
            QUOTE,
            arg("number", Text, "Order number. Defaults to the next one"),
            DATE,
            EXPECTED,
        ],
        run: |c| {
            let company = c.company()?;
            let quote = find_quote(c, company)?;
            let date = c.date_or_today("date")?;
            let expected = c.date("expected")?;
            let number = c.document_number(company, Papers::Orders)?;
            let id = c
                .store
                .convert_quotation(company, quote, &number, &date, expected.as_deref())?;
            done(id, format!("Order {number} created from the quotation"))
        },
    },
    Command {
        name: "quotation close",
        about: "Close a quotation that was not accepted",
        writes: true,
        args: &[QUOTE, REASON],
        run: |c| {
            let company = c.company()?;
            let quote = find_quote(c, company)?;
            let reason = c.text("reason").to_owned();
            c.store.close_quotation(company, quote, &reason)?;
            done(quote, "Quotation closed")
        },
    },
    Command {
        name: "quotation delete",
        about: "Delete a mistaken quotation. An order made from it stays",
        writes: true,
        args: &[QUOTE],
        run: |c| {
            let company = c.company()?;
            let id = find_quote(c, company)?;
            delete(c, company, Paper::Quotation, id)
        },
    },
    Command {
        name: "quotation print",
        about: PAGE,
        writes: false,
        args: &[QUOTE],
        run: |c| {
            let company = c.company()?;
            let quote = find_quote(c, company)?;
            page(|path| c.store.export_quotation_html(company, quote, path))
        },
    },
    Command {
        name: "note list",
        about: "List delivery and receipt notes",
        writes: false,
        args: &[],
        run: |c| {
            let company = c.company()?;
            let mut table = new_table(
                c,
                company,
                "Delivery and receipt notes",
                &[
                    ("Id", Column::Count),
                    ("Kind", Column::Text),
                    ("Number", Column::Text),
                    ("Date", Column::Date),
                    ("Party", Column::Text),
                    ("Status", Column::Text),
                ],
            )?;
            for note in c.store.stock_notes(company, None)? {
                table.push(vec![
                    note.id.into(),
                    if note.kind == InvoiceKind::Sale {
                        "Delivery"
                    } else {
                        "Receipt"
                    }
                    .into(),
                    note.reference.clone().into(),
                    note.date.clone().into(),
                    note.party.clone().into(),
                    note.status().into(),
                ]);
            }
            Ok(Output::Table(table))
        },
    },
    Command {
        name: "note create",
        about: "Deliver goods to a customer or receive them from a supplier before the invoice",
        writes: true,
        args: &[
            SIDE,
            arg("party", Name, "Customer or supplier ledger. Not needed with an order"),
            NUMBER,
            DATE,
            arg("order", Name, "Order the goods belong to"),
            arg("line", Fields, "Item; qty=10; rate=50; godown=..; batch=... Defaults to everything still open on the order").many(),
            arg("narration", Text, "Narration"),
        ],
        run: note_create,
    },
    Command {
        name: "note invoice",
        about: "Invoice a delivery or receipt note. Takes the same options as invoice create",
        writes: true,
        args: NOTE_INVOICE,
        run: |c| {
            let company = c.company()?;
            let note = find_note(c, company)?;
            let mut draft = invoice_draft(c, company, note.kind, note.party_ledger_id)?;
            let also: Vec<String> = c.optional("also").unwrap_or_default().split(',').map(|name| name.trim().to_owned()).filter(|name| !name.is_empty()).collect();
            if !also.is_empty() {
                if !draft.lines.is_empty() {
                    return Err(Error::Validation("Several notes are invoiced in full. Leave out --line".into()));
                }
                let mut sources = Vec::new();
                let mut notes = vec![note.id];
                for name in &also {
                    let id = note_named(c, company, name)?.id;
                    if !notes.contains(&id) {
                        notes.push(id);
                    }
                }
                for id in notes {
                    for l in c.store.stock_note_lines(company, id)?.iter().filter(|l| l.unbilled() > 0) {
                        let mut line = super::trade::plain_line(l.values.item_id, l.values.location_id, l.unbilled(), l.values.unit_price);
                        line.batch_id = l.values.batch_id;
                        draft.lines.push(line);
                        sources.push(l.id);
                    }
                }
                let choices = gst_choices(c, company, note.party_ledger_id)?;
                check_limit(c, company, &draft, choices.as_ref(), 0)?;
                let id = match choices {
                    Some(choices) => {
                        let taxed = c.store.apply_gst(company, &draft, &choices)?;
                        let id = c.store.invoice_stock_notes(company, &sources, &taxed.draft)?;
                        c.store.record_gst(company, id, &taxed)?;
                        id
                    }
                    None => c.store.invoice_stock_notes(company, &sources, &draft)?,
                };
                return created(c, company, id);
            }
            if draft.lines.is_empty() {
                draft.lines = c
                    .store
                    .stock_note_lines(company, note.id)?
                    .iter()
                    .filter(|l| l.unbilled() > 0)
                    .map(|l| {
                        let mut line = super::trade::plain_line(
                            l.values.item_id,
                            l.values.location_id,
                            l.unbilled(),
                            l.values.unit_price,
                        );
                        line.batch_id = l.values.batch_id;
                        line
                    })
                    .collect();
            }
            let id = match gst_choices(c, company, note.party_ledger_id)? {
                Some(choices) => {
                    check_limit(c, company, &draft, Some(&choices), 0)?;
                    let taxed = c.store.apply_gst(company, &draft, &choices)?;
                    let id = c.store.invoice_stock_note(company, note.id, &taxed.draft)?;
                    c.store.record_gst(company, id, &taxed)?;
                    id
                }
                None => {
                    check_limit(c, company, &draft, None, 0)?;
                    c.store.invoice_stock_note(company, note.id, &draft)?
                }
            };
            created(c, company, id)
        },
    },
    Command {
        name: "note reverse",
        about: "Cancel a delivery or receipt note",
        writes: true,
        args: &[NOTE, DATE, REASON],
        run: |c| {
            let company = c.company()?;
            let note = find_note(c, company)?;
            let date = c.date_or_today("date")?;
            let reason = c.text("reason").to_owned();
            c.store.reverse_stock_note(company, note.id, &date, &reason)?;
            done(note.id, "Note cancelled")
        },
    },
    Command {
        name: "note delete",
        about: "Delete a mistaken delivery or receipt note that is not invoiced, with the stock it moved",
        writes: true,
        args: &[NOTE],
        run: |c| {
            let company = c.company()?;
            let id = find_note(c, company)?.id;
            delete(c, company, Paper::Note, id)
        },
    },
    Command {
        name: "note print",
        about: PAGE,
        writes: false,
        args: &[NOTE],
        run: |c| {
            let company = c.company()?;
            let note = find_note(c, company)?;
            page(|path| c.store.export_stock_note_html(company, note.id, path))
        },
    },
    Command {
        name: "note print-run",
        about: "Print many delivery or receipt notes as one document, each on its own page. Add --output FILE.pdf or FILE.html",
        writes: false,
        args: &[
            FROM,
            TO,
            arg("kind", Choice(&["sale", "purchase"]), "Delivery notes of sales, which is the default, or receipt notes of purchases"),
            arg("party", Name, "One party"),
        ],
        run: |c| {
            let company = c.company()?;
            let period = c.period(company)?;
            let kind = c.optional("kind").map_or(InvoiceKind::Sale, invoice_kind);
            let party = c
                .optional("party")
                .map(|_| c.ledger(company, "party"))
                .transpose()?;
            let mut notes = c.store.stock_notes(company, None)?;
            // Cancelled notes are left out.
            notes.retain(|n| {
                n.kind == kind
                    && n.reversed_on.is_none()
                    && party.is_none_or(|id| id == n.party_ledger_id)
                    && (period.from.as_str()..=period.to.as_str()).contains(&n.date.as_str())
            });
            if notes.is_empty() {
                return Err(Error::Validation("There are no notes to print".into()));
            }
            notes.sort_by(|a, b| (&a.date, a.id).cmp(&(&b.date, b.id)));
            let pages = notes
                .iter()
                .map(|n| page_text(|path| c.store.export_stock_note_html(company, n.id, path)))
                .collect::<Result<Vec<_>>>()?;
            Ok(Output::Page(crate::print_setup::joined(&pages, "Notes")?))
        },
    },
    Command {
        name: "letter statement",
        about: "Statements of account for all customers as one document, each on its own page. Add --output FILE.pdf or FILE.html",
        writes: false,
        args: &[
            FROM,
            TO,
            arg("kind", Choice(&["customer", "supplier"]), "Defaults to customers"),
        ],
        run: |c| {
            let company = c.company()?;
            let period = c.period(company)?;
            let (from, to) = (Some(period.from.as_str()), Some(period.to.as_str()));
            let group = if c.optional("kind") == Some("supplier") {
                "Sundry Creditors"
            } else {
                "Sundry Debtors"
            };
            let mut parties = Vec::new();
            for id in c.store.ledgers_under(company, &[group])? {
                let account = c.store.ledger_register(company, id, from, to)?;
                // Parties with nothing to show get no page.
                if account.opening_balance != 0 || !account.entries.is_empty() {
                    parties.push((account.ledger.name.to_lowercase(), id));
                }
            }
            if parties.is_empty() {
                return Err(Error::Validation("There are no statements to print".into()));
            }
            parties.sort();
            let pages = parties
                .iter()
                .map(|(_, id)| {
                    page_text(|path| c.store.export_ledger_statement_html(company, *id, from, to, path))
                })
                .collect::<Result<Vec<_>>>()?;
            Ok(Output::Page(crate::print_setup::joined(&pages, "Statements of account")?))
        },
    },
    Command {
        name: "invoice print-run",
        about: "Print many invoices as one document, each on its own page. Add --output FILE.pdf or FILE.html",
        writes: false,
        args: &[
            FROM,
            TO,
            arg("kind", Choice(&["sale", "purchase"]), "Defaults to sales"),
            arg("party", Name, "One party"),
            arg("invoice", Name, "Print these invoices or notes, in this order, instead of a period")
                .bare()
                .many(),
        ],
        run: print_run,
    },
    Command {
        name: "invoice return",
        about: "Return goods or reduce an invoice with a credit or debit note",
        writes: true,
        args: &[
            arg("invoice", Name, "Invoice id or number").must().bare(),
            NUMBER,
            DATE,
            REASON,
            arg("line", Fields, "Item; qty=2; godown=..; batch=.. to return goods").many(),
            arg("reduce", Text, "Ledger=amount to reduce a sales, purchase or charge ledger without goods").many(),
            arg("tax", Text, "Tax ledger=amount. Defaults to the invoice's tax on the value returned").many(),
        ],
        run: invoice_return,
    },
    Command {
        name: "advance list",
        about: "Advances with what is still unused",
        writes: false,
        args: &[AS_OF],
        run: |c| {
            let company = c.company()?;
            let as_of = c.date("as-of")?;
            let mut table = new_table(
                c,
                company,
                "Advances",
                &[
                    ("Id", Column::Count),
                    ("Kind", Column::Text),
                    ("Party", Column::Text),
                    ("Date", Column::Date),
                    ("Reference", Column::Text),
                    ("Amount", Column::Money),
                    ("Used", Column::Money),
                    ("Left", Column::Money),
                ],
            )?;
            for a in c.store.party_advances(company, as_of.as_deref())? {
                table.push(vec![
                    a.id.into(),
                    a.kind.as_str().into(),
                    a.party.into(),
                    a.date.into(),
                    a.reference.into(),
                    a.amount.into(),
                    a.applied.into(),
                    a.available.into(),
                ]);
            }
            Ok(Output::Table(table))
        },
    },
    Command {
        name: "advance create",
        about: "Record money received or paid before an invoice",
        writes: true,
        args: &[
            SIDE,
            PARTY,
            arg("bank", Name, "Cash or bank ledger").must(),
            arg("amount", Amount, "Amount").must(),
            DATE,
            arg("number", Text, "Voucher number. Defaults to the next one"),
            arg("narration", Text, "Narration"),
        ],
        run: |c| {
            let company = c.company()?;
            let kind = invoice_kind(c.text("kind"));
            let date = c.date_or_today("date")?;
            let voucher = if kind == InvoiceKind::Sale {
                VoucherKind::Receipt
            } else {
                VoucherKind::Payment
            };
            let draft = AdvanceDraft {
                kind,
                party_ledger_id: c.ledger(company, "party")?,
                bank_ledger_id: c.ledger(company, "bank")?,
                reference: match c.optional("number") {
                    Some(number) => number.to_owned(),
                    None => c.store.next_voucher_number(company, voucher, &date)?,
                },
                date,
                amount: c.amount("amount")?.unwrap_or(0),
                narration: c.text("narration").to_owned(),
            };
            let id = c.store.post_party_advance(company, &draft)?;
            done(
                id,
                format!(
                    "Advance {} recorded. Use it with advance apply {id} --invoice NUMBER",
                    draft.reference
                ),
            )
        },
    },
    Command {
        name: "advance apply",
        about: "Use an advance against an invoice",
        writes: true,
        args: &[
            arg("advance", Number, "Advance id").must().bare(),
            arg("invoice", Name, "Invoice id or number").must(),
            arg("amount", Amount, "Defaults to as much as possible"),
            DATE,
        ],
        run: |c| {
            let company = c.company()?;
            let advance = c.number("advance")?.unwrap_or(0);
            let invoice = super::trade::find_invoice(c, company)?;
            let date = c.date_or_today("date")?;
            let value = match c.amount("amount")? {
                Some(value) => value,
                None => {
                    let left = c
                        .store
                        .party_advances(company, None)?
                        .into_iter()
                        .find(|a| a.id == advance)
                        .ok_or_else(|| Error::Validation("There is no such advance".into()))?
                        .available;
                    i64::try_from(left.min(invoice.outstanding))
                        .map_err(|_| Error::Validation("The amount is too large".into()))?
                }
            };
            let id = c
                .store
                .apply_party_advance(company, advance, invoice.id, &date, value, "")?;
            done(
                id,
                format!("{} used against {}", format_amount(value), invoice.reference),
            )
        },
    },
];

const ORDER_INVOICE: &[Arg] = &{
    let mut args = INVOICE_ARGS;
    args[0] = ORDER;
    args
};
const NOTE_INVOICE: &[Arg] = &{
    let mut args = [NOTE; 25];
    let mut index = 1;
    while index < 24 {
        args[index] = INVOICE_ARGS[index];
        index += 1;
    }
    args[24] = arg(
        "also",
        Text,
        "Other notes of the same party for this invoice, separated by commas",
    );
    args
};

fn new_table(
    c: &Context<'_>,
    company: i64,
    title: &str,
    columns: &[(&str, Column)],
) -> Result<ReportTable> {
    let mut table = ReportTable::new(title, &c.store.company_name(company)?, "", columns);
    table.indian_digits = true;
    Ok(table)
}

pub(super) fn delete(c: &mut Context<'_>, company: i64, paper: Paper, id: i64) -> Result<Output> {
    c.store.delete_paper(company, paper, id)?;
    done(id, format!("{} deleted", paper.label()))
}

/// An order with its party and number.
pub(super) fn order_page(c: &Context<'_>, company: i64) -> Result<(i64, String, String)> {
    let id = find_order(c, company)?;
    let order = c
        .store
        .orders(company)?
        .into_iter()
        .find(|o| o.id == id)
        .ok_or_else(|| Error::Validation("Order not found".into()))?;
    let html = page_text(|path| c.store.export_order_html(company, id, path))?;
    Ok((order.party_ledger_id, order.reference, html))
}

pub(super) fn quotation_page(c: &Context<'_>, company: i64) -> Result<(i64, String, String)> {
    let id = find_quote(c, company)?;
    let quote = c
        .store
        .quotations(company)?
        .into_iter()
        .find(|q| q.id == id)
        .ok_or_else(|| Error::Validation("Quotation not found".into()))?;
    let html = page_text(|path| c.store.export_quotation_html(company, id, path))?;
    Ok((quote.party_ledger_id, quote.reference, html))
}

fn print_run(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    let named = c.list("invoice");
    let mut vouchers = Vec::new();
    if named.is_empty() {
        let period = c.period(company)?;
        let party = c
            .optional("party")
            .map(|_| c.ledger(company, "party"))
            .transpose()?;
        let kind = c.optional("kind").map_or(InvoiceKind::Sale, invoice_kind);
        let filter = crate::invoice_reads::InvoiceFilter {
            party,
            from: Some(&period.from),
            to: Some(&period.to),
            brief: true,
            ..Default::default()
        };
        let mut found = c.store.invoices_matching(company, &filter)?;
        // Cancelled invoices and bills from before the books are left out.
        found.retain(|i| i.kind == kind && i.reversal.is_none() && i.opening_bill.is_none());
        found.sort_by(|a, b| (&a.date, a.voucher_id).cmp(&(&b.date, b.voucher_id)));
        let branch = c.store.chosen_gst_registration();
        for invoice in found {
            if branch.is_none() || branch == Some(c.store.voucher_registration(invoice.voucher_id)?)
            {
                vouchers.push(invoice.voucher_id);
            }
        }
    } else {
        if ["from", "to", "kind", "party"]
            .iter()
            .any(|name| c.optional(name).is_some())
        {
            return Err(Error::Validation(
                "Give invoice numbers, or a period and party, not both".into(),
            ));
        }
        for value in named {
            let text = value
                .as_str()
                .map_or_else(|| value.to_string(), str::to_owned);
            let voucher = super::gst::document(c, company, &text)?;
            if !vouchers.contains(&voucher) {
                vouchers.push(voucher);
            }
        }
    }
    Ok(Output::Page(
        c.store.tax_documents_html(company, &vouchers)?,
    ))
}

fn page(make: impl FnOnce(std::path::PathBuf) -> Result<()>) -> Result<Output> {
    page_text(make).map(Output::Page)
}

/// The older documents are written to a file, so read the file back.
fn page_text(make: impl FnOnce(std::path::PathBuf) -> Result<()>) -> Result<String> {
    let path = std::env::temp_dir().join(format!(
        "balance-page-{}-{:x}.html",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |age| age.as_nanos())
    ));
    let made = make(path.clone());
    let text = std::fs::read_to_string(&path);
    let _ = std::fs::remove_file(&path);
    made?;
    text.map_err(|error| Error::Validation(format!("Cannot prepare the page: {error}")))
}

pub(super) fn by_number(what: &str, wanted: &str, list: &[(i64, String)]) -> Result<i64> {
    let same: Vec<i64> = list
        .iter()
        .filter(|(_, number)| number.eq_ignore_ascii_case(wanted.trim()))
        .map(|(id, _)| *id)
        .collect();
    match same.as_slice() {
        [one] => Ok(*one),
        [] => pick(what, wanted, list),
        many => Err(Error::Validation(format!(
            "Several have the number {wanted}. Use one of these ids: {}",
            many.iter()
                .map(|id| format!("#{id}"))
                .collect::<Vec<_>>()
                .join(", ")
        ))),
    }
}

fn find_order(c: &Context<'_>, company: i64) -> Result<i64> {
    let list: Vec<_> = c
        .store
        .orders(company)?
        .into_iter()
        .map(|o| (o.id, o.reference))
        .collect();
    by_number("order", c.text("order"), &list)
}

fn find_quote(c: &Context<'_>, company: i64) -> Result<i64> {
    let list: Vec<_> = c
        .store
        .quotations(company)?
        .into_iter()
        .map(|q| (q.id, q.reference))
        .collect();
    by_number("quotation", c.text("quotation"), &list)
}

fn find_note(c: &Context<'_>, company: i64) -> Result<crate::stock_notes::StockNote> {
    note_named(c, company, c.text("note"))
}

fn note_named(c: &Context<'_>, company: i64, name: &str) -> Result<crate::stock_notes::StockNote> {
    let mut notes = c.store.stock_notes(company, None)?;
    let list: Vec<_> = notes.iter().map(|n| (n.id, n.reference.clone())).collect();
    let id = by_number("note", name, &list)?;
    let at = notes.iter().position(|n| n.id == id).unwrap_or(0);
    Ok(notes.swap_remove(at))
}

const ORDER_FIELDS: &[&str] = &["qty", "rate", "discount", "godown"];

fn order_draft(c: &Context<'_>, company: i64, papers: Papers) -> Result<OrderDraft> {
    let party = c.ledger(company, "party")?;
    let date = c.date_or_today("date")?;
    let lines = c
        .list("line")
        .iter()
        .map(|value| {
            let allowed = match papers {
                Papers::Orders => ORDER_FIELDS,
                _ => &ORDER_FIELDS[..3],
            };
            let map = fields(value, "item", allowed)?;
            let need = |key: &str| {
                field(&map, key)
                    .ok_or_else(|| Error::Validation(format!("A line needs {key}: {value}")))
            };
            let item = c.item_named(company, need("item")?)?;
            let (quantity, holds) = super::trade::packed_quantity(c, company, item, need("qty")?)?;
            Ok(OrderLine {
                item_id: item,
                quantity,
                unit_price: match field(&map, "rate") {
                    // An order keeps the price after the discount.
                    Some(rate) => match field(&map, "discount") {
                        None => super::trade::unit_price(amount(rate)?, holds)?,
                        Some(text) => {
                            let share = crate::gst::parse_percent(text.trim_end_matches('%'))?;
                            if !(0..=100_000).contains(&share) {
                                return Err(Error::Validation(
                                    "A discount is between 0 and 100%".into(),
                                ));
                            }
                            let left = i128::from(amount(rate)?) * i128::from(100_000 - share);
                            let net = i64::try_from((left + 50_000) / 100_000).unwrap_or(i64::MAX);
                            super::trade::unit_price(net, holds)?
                        }
                    },
                    None => c
                        .store
                        .sale_price(
                            company,
                            party,
                            item,
                            &date,
                            quantity,
                            c.text("kind") == "sale",
                        )?
                        .map(|level| level.net_price())
                        .ok_or_else(|| Error::Validation(format!("A line needs rate: {value}")))?,
                },
            })
        })
        .collect::<Result<_>>()?;
    Ok(OrderDraft {
        kind: invoice_kind(c.text("kind")),
        party_ledger_id: party,
        reference: c.document_number(company, papers)?,
        date,
        expected_on: c.date("expected")?,
        notes: c.text("notes").to_owned(),
        lines,
    })
}

fn order_list(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    let kind = c.optional("kind").map(invoice_kind);
    let mut table = new_table(
        c,
        company,
        "Orders",
        &[
            ("Id", Column::Count),
            ("Kind", Column::Text),
            ("Number", Column::Text),
            ("Date", Column::Date),
            ("Party", Column::Text),
            ("Expected", Column::Date),
            ("Status", Column::Text),
        ],
    )?;
    for order in c.store.orders(company)? {
        use crate::orders::OrderStatus::{Closed, Fulfilled, Open, Partial};
        let status = match order.status {
            Open => "Open",
            Partial => "Partly fulfilled",
            Fulfilled => "Fulfilled",
            Closed => "Closed",
        };
        let finished = matches!(order.status, Fulfilled | Closed);
        if kind.is_some_and(|kind| kind != order.kind) || (c.flag("open") && finished) {
            continue;
        }
        table.push(vec![
            order.id.into(),
            order.kind.as_str().into(),
            order.reference.into(),
            order.date.into(),
            order.party.into(),
            order.expected_on.into(),
            status.into(),
        ]);
    }
    Ok(Output::Table(table))
}

fn order_show(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    let id = find_order(c, company)?;
    let detail = c.store.order_detail(company, id)?;
    let named = c.store.order_godowns(company, id)?;
    let places = c.store.stock_locations(company)?;
    let godown = |item: i64| {
        let id = named.get(&item)?;
        places.iter().find(|p| p.id == *id).map(|p| p.name.clone())
    };
    let quantity = |value: i64| format_quantity(value.into());
    Ok(Output::Value(json!({
        "id": id,
        "kind": detail.summary.kind.as_str(),
        "number": detail.summary.reference,
        "date": detail.summary.date,
        "expected": detail.summary.expected_on,
        "party": detail.summary.party,
        "notes": detail.summary.notes,
        "lines": detail.lines.iter().map(|l| json!({
            "item": l.item,
            "unit": l.unit,
            "godown": godown(l.line.item_id),
            "ordered": quantity(l.line.quantity),
            "rate": format_amount(l.line.unit_price),
            "fulfilled": quantity(l.fulfilled),
            "billed": quantity(l.billed),
            "cancelled": quantity(l.preclosed),
        })).collect::<Vec<_>>(),
        "invoices": detail.invoices.iter().map(|i| json!({
            "id": i.id, "number": i.reference, "date": i.date, "reversed": i.reversal_date,
        })).collect::<Vec<_>>(),
        "total": crate::tables::grouped(detail.total, 2, false).replace(',', ""),
    })))
}

fn quotation_list(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    let mut table = new_table(
        c,
        company,
        "Quotations",
        &[
            ("Id", Column::Count),
            ("Kind", Column::Text),
            ("Number", Column::Text),
            ("Date", Column::Date),
            ("Party", Column::Text),
            ("Valid through", Column::Date),
            ("Status", Column::Text),
        ],
    )?;
    for quote in c.store.quotations(company)? {
        table.push(vec![
            quote.id.into(),
            quote.kind.as_str().into(),
            quote.reference.clone().into(),
            quote.date.clone().into(),
            quote.party.clone().into(),
            quote.valid_through.clone().into(),
            quote.status().into(),
        ]);
    }
    Ok(Output::Table(table))
}

fn note_create(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    let kind = invoice_kind(c.text("kind"));
    let order = c
        .optional("order")
        .map(|_| find_order(c, company))
        .transpose()?;
    let detail = order
        .map(|id| c.store.order_detail(company, id))
        .transpose()?;
    let party = match (&detail, c.optional("party")) {
        (_, Some(_)) => c.ledger(company, "party")?,
        (Some(detail), None) => detail.summary.party_ledger_id,
        (None, None) => {
            return Err(Error::Validation("Give --party or --order".into()));
        }
    };
    let named = match order {
        Some(id) => c.store.order_godowns(company, id)?,
        None => Default::default(),
    };
    let mut lines = Vec::new();
    for value in c.list("line") {
        let map = fields(value, "item", &["qty", "rate", "godown", "batch"])?;
        let item = c.item_named(company, field(&map, "item").unwrap_or_default())?;
        let ordered = detail
            .as_ref()
            .and_then(|d| d.lines.iter().find(|l| l.line.item_id == item));
        let text = field(&map, "qty")
            .ok_or_else(|| Error::Validation(format!("A line needs qty: {value}")))?;
        let (quantity, holds) = super::trade::packed_quantity(c, company, item, text)?;
        lines.push(StockNoteLineDraft {
            item_id: item,
            location_id: match (field(&map, "godown"), named.get(&item)) {
                (None, Some(id)) => *id,
                (name, _) => c.godown(company, name)?,
            },
            batch_id: batch(c, company, item, field(&map, "batch"))?,
            quantity,
            unit_price: match (field(&map, "rate"), ordered) {
                (Some(rate), _) => super::trade::unit_price(amount(rate)?, holds)?,
                (None, Some(line)) => line.line.unit_price,
                (None, None) => 0,
            },
        });
    }
    if let (true, Some(detail)) = (lines.is_empty(), &detail) {
        let godown = c.godown(company, None)?;
        for l in &detail.lines {
            let open = l.line.quantity - l.fulfilled - l.preclosed;
            if open > 0 {
                lines.push(StockNoteLineDraft {
                    item_id: l.line.item_id,
                    location_id: named.get(&l.line.item_id).copied().unwrap_or(godown),
                    batch_id: None,
                    quantity: open,
                    unit_price: l.line.unit_price,
                });
            }
        }
    }
    let draft = StockNoteDraft {
        kind,
        date: c.date_or_today("date")?,
        reference: c.document_number(company, Papers::Notes)?,
        party_ledger_id: party,
        order_id: order,
        narration: c.text("narration").to_owned(),
        lines,
    };
    let id = c.store.post_stock_note(company, &draft)?;
    let word = if kind == InvoiceKind::Sale {
        "Delivery"
    } else {
        "Receipt"
    };
    done(id, format!("{word} note {} posted", draft.reference))
}

pub(super) fn batch(
    c: &Context<'_>,
    company: i64,
    item: i64,
    name: Option<&str>,
) -> Result<Option<i64>> {
    let Some(name) = name else { return Ok(None) };
    let list: Vec<_> = c
        .store
        .stock_batches(company, item)?
        .into_iter()
        .map(|b| (b.id, b.name))
        .collect();
    pick("batch", name, &list).map(Some)
}

fn invoice_return(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    let invoice = super::trade::find_invoice(c, company)?;
    let date = c.date_or_today("date")?;
    let sources = c.store.invoice_return_sources(company, invoice.id)?;
    let mut returned: Vec<StockReturnDraft> = Vec::new();
    for value in c.list("line") {
        let map = fields(value, "item", &["qty", "godown", "batch"])?;
        let name = field(&map, "item").unwrap_or_default();
        let mut left = parse_quantity(
            field(&map, "qty")
                .ok_or_else(|| Error::Validation(format!("A line needs qty: {value}")))?,
        )?;
        let same = |wanted: Option<&str>, actual: &str| {
            wanted.is_none_or(|wanted| wanted.eq_ignore_ascii_case(actual))
        };
        for source in &sources {
            let a = &source.allocation;
            if left == 0
                || !a.item.eq_ignore_ascii_case(name)
                || !same(field(&map, "godown"), &a.location)
                || !same(field(&map, "batch"), a.batch.as_deref().unwrap_or(""))
            {
                continue;
            }
            let quantity = left.min(a.remaining);
            if quantity > 0 {
                left -= quantity;
                returned.push(StockReturnDraft {
                    source: source.source,
                    quantity,
                });
            }
        }
        if left > 0 {
            return Err(Error::Validation(format!(
                "Only part of {name} can be returned. {} more than the invoice has left",
                format_quantity(left.into())
            )));
        }
    }
    let mut reductions = Vec::new();
    for entry in c.list("reduce") {
        let (ledger, value) = pair(entry)?;
        reductions.push(CreditLineDraft {
            ledger_id: c.ledger_named(company, &ledger)?,
            is_tax: false,
            amount: amount(&value)?,
        });
    }
    if returned.is_empty() == reductions.is_empty() {
        return Err(Error::Validation(
            "Give --line to return goods, or --reduce to lower the invoice without goods".into(),
        ));
    }
    let mut taxes = Vec::new();
    for entry in c.list("tax") {
        let (ledger, value) = pair(entry)?;
        taxes.push(CreditLineDraft {
            ledger_id: c.ledger_named(company, &ledger)?,
            is_tax: true,
            amount: amount(&value)?,
        });
    }
    if taxes.is_empty() {
        let value = if returned.is_empty() {
            reductions.iter().map(|r| i128::from(r.amount)).sum()
        } else {
            c.store
                .stock_return_subtotal(company, invoice.id, &returned)?
        };
        taxes = share_of_tax(c, company, &invoice, &returned, value)?;
    }
    let number = match c.optional("number") {
        Some(number) => number.to_owned(),
        None => {
            let kind = if invoice.kind == InvoiceKind::Sale {
                VoucherKind::CreditNote
            } else {
                VoucherKind::DebitNote
            };
            // A note belongs to the GSTIN of its invoice.
            let branch = c.store.voucher_registration(invoice.voucher_id)?;
            c.store.under_registration(branch, |store| {
                store.next_voucher_number(company, kind, &date)
            })?
        }
    };
    let reason = c.text("reason").to_owned();
    let id = if returned.is_empty() {
        reductions.extend(taxes);
        c.store
            .post_invoice_credit(company, invoice.id, &date, &number, &reason, &reductions)?
    } else {
        c.store.post_stock_return_from_invoice(
            company, invoice.id, &date, &number, &reason, &returned, &taxes, None,
        )?
    };
    let note = c
        .store
        .invoice_credit_notes(company, invoice.id)?
        .into_iter()
        .find(|note| note.id == id);
    if let Some(note) = &note {
        c.store.credit_foreign_invoice(
            company,
            invoice.voucher_id,
            note.voucher_id,
            invoice.party_ledger_id,
        )?;
    }
    Ok(Output::Value(json!({
        "id": id,
        "voucher": note.as_ref().map(|n| n.voucher_id),
        "number": number,
        "amount": note.map(|n| format_amount(n.amount)),
        "message": format!("Note {number} posted against invoice {}", invoice.reference),
    })))
}

/// Tax on the goods sent back, at the rate each item was taxed.
fn share_of_tax(
    c: &Context<'_>,
    company: i64,
    invoice: &crate::inventory::InvoiceSummary,
    returned: &[StockReturnDraft],
    value: i128,
) -> Result<Vec<CreditLineDraft>> {
    let components = c.store.invoice_credit_components(company, invoice.id)?;
    let lines = c.store.gst_supply(company, invoice.voucher_id)?.lines;
    let weight = |rate: i64, taxable: i128| taxable * i128::from(rate);
    let whole: i128 = lines.iter().map(|l| weight(l.rate, l.taxable.into())).sum();
    let part: i128 = if returned.is_empty() {
        let total: i128 = lines.iter().map(|l| i128::from(l.taxable)).sum();
        if total == 0 {
            0
        } else {
            whole * value / total
        }
    } else {
        let sources = c.store.invoice_return_sources(company, invoice.id)?;
        let mut part = 0;
        for draft in returned {
            let single =
                c.store
                    .stock_return_subtotal(company, invoice.id, std::slice::from_ref(draft))?;
            let rate = sources
                .iter()
                .find(|s| s.source == draft.source)
                .and_then(|s| lines.iter().find(|l| l.description == s.allocation.item))
                .map_or(0, |l| l.rate);
            part += weight(rate, single);
        }
        part
    };
    if whole == 0 {
        return Ok(Vec::new());
    }
    let mut taxes = Vec::new();
    for tax in &invoice.taxes {
        let exact = (i128::from(tax.amount) * part * 2 + whole) / (whole * 2);
        let left = components
            .iter()
            .find(|component| component.is_tax && component.ledger == tax.ledger)
            .map_or(0, |component| component.remaining);
        let amount = i64::try_from(exact.min(left))
            .map_err(|_| Error::Validation("The tax is too large".into()))?;
        if amount > 0 {
            if let Some(component) = components
                .iter()
                .find(|component| component.is_tax && component.ledger == tax.ledger)
            {
                taxes.push(CreditLineDraft {
                    ledger_id: component.ledger_id,
                    is_tax: true,
                    amount,
                });
            }
        }
    }
    Ok(taxes)
}
