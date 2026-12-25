//! Job work orders and the material that goes with them.
use super::{
    arg, documents::by_number, done, lookup::pick, pair, Arg, Command, Context, Kind::*, Output,
    AS_OF, FROM, TO,
};
use crate::{
    format_quantity,
    job_work::{JobOrder, JobOrderDraft, JobReceipt, JobStep},
    parse_date, parse_quantity,
    tables::{Cell, ColumnKind as Column, ReportTable},
    Error, Result,
};
use serde_json::Value;
use std::collections::HashMap;

const ORDER: Arg = arg("job", Name, "Job work order number or id")
    .must()
    .bare();
const DATE: Arg = arg("date", Date, "Defaults to today");
const CHALLAN: Arg = arg(
    "number",
    Text,
    "Challan number. Defaults to one made from the order number",
);
const MATERIAL: Arg = arg("item", Text, "Item=quantity. Defaults to all that is left").many();
/// Days within which material must come back from a worker.
const YEAR: i64 = 365;

pub(super) const COMMANDS: &[Command] = &[
    Command {
        name: "job order",
        about: "Order job work: our material at a worker, or with --inward a customer's material here",
        writes: true,
        args: &[
            arg("number", Text, "Order number").must().bare(),
            arg("party", Name, "Worker, or the customer with --inward").must(),
            arg("make", Name, "Finished item").must(),
            arg("qty", Text, "Quantity to make").must(),
            arg("component", Text, "Item=quantity of material for the whole order").many(),
            arg("recipe", Name, "Take the material from this recipe instead"),
            arg("godown", Name, "Godown that stands for the worker, or where the customer's material is kept").must(),
            arg("inward", Flag, "A customer's material is worked on here. Use items of its own for it"),
            arg("process", Text, "What is done, such as Stitching"),
            arg("due", Date, "Day the goods are expected"),
            DATE,
        ],
        run: order_create,
    },
    Command {
        name: "job list",
        about: "Job work orders and how much is finished",
        writes: false,
        args: &[arg("all", Flag, "Also closed ones")],
        run: |c| {
            let company = c.company()?;
            let mut table = ReportTable::new(
                "Job work orders",
                &c.store.company_name(company)?,
                "",
                &[
                    ("Date", Column::Date),
                    ("Number", Column::Text),
                    ("Party", Column::Text),
                    ("Kind", Column::Text),
                    ("Item", Column::Text),
                    ("Ordered", Column::Quantity),
                    ("Finished", Column::Quantity),
                    ("Due", Column::Date),
                    ("Status", Column::Text),
                    ("Id", Column::Count),
                ],
            );
            for o in c.store.job_orders(company)? {
                if o.closed && !c.flag("all") {
                    continue;
                }
                let status = match (o.closed, o.finished >= o.quantity) {
                    (true, _) => "Closed",
                    (false, true) => "Finished",
                    _ => "Open",
                };
                table.push(vec![
                    o.date.into(),
                    o.number.into(),
                    o.party.into(),
                    if o.inward { "Inward" } else { "Outward" }.into(),
                    o.item.into(),
                    o.quantity.into(),
                    o.finished.into(),
                    o.due.map_or(Cell::Empty, Cell::from),
                    status.into(),
                    o.id.into(),
                ]);
            }
            Ok(Output::Table(table))
        },
    },
    Command {
        name: "job show",
        about: "Material of a job work order: needed, sent, used, returned and left",
        writes: false,
        args: &[ORDER],
        run: |c| {
            let company = c.company()?;
            let order = find(c, company)?;
            let mut table = ReportTable::new(
                &format!("Job work order {}", order.number),
                &c.store.company_name(company)?,
                &format!(
                    "{} for {}: {} of {} finished",
                    order.item,
                    order.party,
                    format_quantity(order.finished.into()),
                    format_quantity(order.quantity.into()),
                ),
                &[
                    ("Item", Column::Text),
                    ("Needed", Column::Quantity),
                    (if order.inward { "Received" } else { "Sent" }, Column::Quantity),
                    ("Used", Column::Quantity),
                    ("Returned", Column::Quantity),
                    ("Left", Column::Quantity),
                ],
            );
            for m in c.store.job_components(order.id)? {
                let left = m.left();
                table.push(vec![
                    m.item.into(),
                    m.needed.into(),
                    m.material.into(),
                    m.used.into(),
                    m.returned.into(),
                    left.into(),
                ]);
            }
            Ok(Output::Table(table))
        },
    },
    Command {
        name: "job material",
        about: "Send material to the worker, or take it in from the customer. Undo with stock reverse-journal",
        writes: true,
        args: &[
            ORDER,
            MATERIAL,
            arg("back", Flag, "Unused material goes back the other way"),
            arg("godown", Name, "Our own godown. Defaults to the first one"),
            CHALLAN,
            DATE,
        ],
        run: |c| {
            let company = c.company()?;
            let order = find(c, company)?;
            let back = c.flag("back");
            let mut items = quantities(c, company, "item")?;
            if items.is_empty() {
                items = c
                    .store
                    .job_components(order.id)?
                    .iter()
                    .map(|m| {
                        let open = m.needed - m.material + m.returned;
                        (m.item_id, if back { m.left() } else { open })
                    })
                    .filter(|(_, quantity)| *quantity > 0)
                    .collect();
            }
            let own = c.godown(company, c.optional("godown"))?;
            let (date, number) = (c.date_or_today("date")?, challan(c, company, &order)?);
            let id = c
                .store
                .move_job_material(company, order.id, &date, &number, own, &items, back)?;
            done(id, format!("Challan {number} saved as a stock journal"))
        },
    },
    Command {
        name: "job finish",
        about: "Take in finished goods from the worker, or deliver them to the customer. Uses up the material",
        writes: true,
        args: &[
            ORDER,
            arg("qty", Text, "Finished quantity. Defaults to all that is left"),
            arg("used", Text, "Item=quantity of material used. Defaults to the order's proportion").many(),
            arg("scrap", Text, "Item=quantity of scrap that came back").many(),
            arg("scrap-value", Amount, "What the scrap is worth in all. Defaults to nothing"),
            arg("charges", Amount, "The worker's charges, to add to the cost of the goods"),
            arg("value", Amount, "Value of the goods. Defaults to the material's average cost and the charges"),
            arg("godown", Name, "Where the goods go. Defaults to the first godown"),
            CHALLAN,
            DATE,
        ],
        run: finish,
    },
    Command {
        name: "job close",
        about: "Close a job work order, or open it again",
        writes: true,
        args: &[ORDER, arg("reopen", Flag, "Open it again")],
        run: |c| {
            let company = c.company()?;
            let order = find(c, company)?;
            let closed = !c.flag("reopen");
            c.store.close_job_order(company, order.id, closed)?;
            done(
                order.id,
                format!("Order {} is {}", order.number, if closed { "closed" } else { "open" }),
            )
        },
    },
    Command {
        name: "job delete",
        about: "Delete a mistaken job work order that nothing was moved for",
        writes: true,
        args: &[ORDER],
        run: |c| {
            let company = c.company()?;
            let id = find(c, company)?.id;
            super::documents::delete(c, company, crate::voucher_delete::Paper::Job, id)
        },
    },
    Command {
        name: "job stock",
        about: "Material lying with workers, or customers' material here, by the day it was sent",
        writes: false,
        args: &[AS_OF],
        run: stock,
    },
    Command {
        name: "gst itc04",
        about: "Goods sent to workers and received from them, for form ITC-04",
        writes: false,
        args: &[FROM, TO],
        run: itc04,
    },
];

fn find(c: &Context<'_>, company: i64) -> Result<JobOrder> {
    let orders = c.store.job_orders(company)?;
    let list: Vec<_> = orders.iter().map(|o| (o.id, o.number.clone())).collect();
    let id = by_number("job work order", c.text("job"), &list)?;
    c.store.job_order(company, id)
}

fn quantities(c: &Context<'_>, company: i64, name: &str) -> Result<Vec<(i64, i64)>> {
    c.list(name)
        .iter()
        .map(|entry: &Value| {
            let (item, quantity) = pair(entry)?;
            Ok((c.item_named(company, &item)?, parse_quantity(&quantity)?))
        })
        .collect()
}

fn challan(c: &Context<'_>, company: i64, order: &JobOrder) -> Result<String> {
    if let Some(number) = c.optional("number") {
        return Ok(number.to_owned());
    }
    // Reversed ones keep their number.
    let start = format!("{}/", order.number);
    let last = c
        .store
        .stock_journals(company)?
        .iter()
        .filter_map(|j| j.reference.strip_prefix(&start)?.parse::<u64>().ok())
        .max()
        .unwrap_or(0);
    Ok(format!("{start}{}", last + 1))
}

fn order_create(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    let quantity = parse_quantity(c.text("qty"))?;
    let mut item = c.item_named(company, c.text("make"))?;
    let mut components = quantities(c, company, "component")?;
    if let Some(recipe) = c.optional("recipe") {
        if !components.is_empty() {
            return Err(Error::Validation(
                "Give either the material or a recipe".into(),
            ));
        }
        let recipes: Vec<_> = c
            .store
            .material_revisions(company)?
            .into_iter()
            .filter(|r| r.latest)
            .collect();
        let names: Vec<_> = recipes.iter().map(|r| (r.id, r.name.clone())).collect();
        let id = pick("recipe", recipe, &names)?;
        if let Some(found) = recipes.iter().find(|r| r.id == id) {
            if found.output_item_id != item {
                return Err(Error::Validation(format!(
                    "The recipe makes {}, not {}",
                    found.item,
                    c.text("make")
                )));
            }
            item = found.output_item_id;
        }
        components = c
            .store
            .material_requirements(company, id, quantity)?
            .into_iter()
            .map(|need| (need.item_id, need.quantity))
            .collect();
    }
    let draft = JobOrderDraft {
        inward: c.flag("inward"),
        number: c.text("number").to_owned(),
        party_id: c.ledger(company, "party")?,
        item_id: item,
        quantity,
        godown_id: c.godown(company, Some(c.text("godown")))?,
        date: c.date_or_today("date")?,
        due: c.date("due")?,
        process: c.text("process").to_owned(),
        components,
    };
    let id = c.store.create_job_order(company, &draft)?;
    done(id, format!("Job work order {} created", draft.number))
}

fn finish(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    let order = find(c, company)?;
    let date = c.date_or_today("date")?;
    let quantity = match c.optional("qty") {
        Some(text) => parse_quantity(text)?,
        None => order.quantity - order.finished,
    };
    let used = quantities(c, company, "used")?;
    let mut scrap: Vec<_> = quantities(c, company, "scrap")?
        .into_iter()
        .map(|(item, quantity)| (item, quantity, 0))
        .collect();
    if let Some(value) = c.amount("scrap-value")? {
        match scrap.as_mut_slice() {
            [one] => one.2 = value,
            _ => {
                return Err(Error::Validation(
                    "A scrap value needs exactly one item of scrap".into(),
                ))
            }
        }
    }
    let mut receipt = JobReceipt {
        reference: challan(c, company, &order)?,
        quantity,
        into: c.godown(company, c.optional("godown"))?,
        used: (!used.is_empty()).then_some(used),
        scrap,
        value: c.amount("value")?,
        date,
    };
    if let Some(charges) = c.amount("charges")? {
        if receipt.value.is_some() {
            return Err(Error::Validation(
                "Give either the value or the charges".into(),
            ));
        }
        let material = c.store.job_material_cost(company, &order, &receipt)?;
        receipt.value = Some(
            material.ok_or_else(|| {
                Error::Validation(
                    "The cost of the material is not known. Give the value of the goods".into(),
                )
            })? + charges,
        );
    }
    let id = c.store.finish_job(company, order.id, &receipt)?;
    done(
        id,
        format!("Challan {} saved as a stock journal", receipt.reference),
    )
}

fn stock(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    let as_of = c.date_or_today("as-of")?;
    let today = parse_date(&as_of)?;
    let orders: HashMap<i64, JobOrder> = c
        .store
        .job_orders(company)?
        .into_iter()
        .map(|o| (o.id, o))
        .collect();
    // What came back or was used counts against what was sent first.
    let mut sent: Vec<(crate::job_work::JobMove, i64)> = Vec::new();
    for m in c.store.job_moves(company)? {
        if m.date > as_of || m.step == JobStep::Finished {
            continue;
        }
        if m.step == JobStep::Material {
            let quantity = m.quantity;
            sent.push((m, quantity));
            continue;
        }
        let mut gone = m.quantity;
        for (one, left) in &mut sent {
            if one.order_id == m.order_id && one.item_id == m.item_id {
                let part = gone.min(*left);
                *left -= part;
                gone -= part;
            }
        }
    }
    let mut table = ReportTable::new(
        "Material under job work",
        &c.store.company_name(company)?,
        &format!("As of {as_of}"),
        &[
            ("Party", Column::Text),
            ("Kind", Column::Text),
            ("Order", Column::Text),
            ("Challan", Column::Text),
            ("Date", Column::Date),
            ("Item", Column::Text),
            ("Left", Column::Quantity),
            ("Unit", Column::Text),
            ("Days", Column::Count),
        ],
    );
    let mut late = 0;
    for (m, left) in sent {
        let Some(order) = orders.get(&m.order_id).filter(|_| left > 0) else {
            continue;
        };
        let days = (today - parse_date(&m.date)?).num_days();
        late += usize::from(!order.inward && days > YEAR);
        table.push(vec![
            order.party.clone().into(),
            if order.inward { "Inward" } else { "Outward" }.into(),
            order.number.clone().into(),
            m.reference.into(),
            m.date.into(),
            m.item.into(),
            left.into(),
            m.unit.into(),
            days.into(),
        ]);
    }
    if late > 0 {
        table.notes.push(format!(
            "{late} lots are with a worker for more than a year. GST treats inputs that are not back within a year as supplied on the day they were sent."
        ));
    }
    Ok(Output::Table(table))
}

fn itc04(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    let period = c.period(company)?;
    let orders: HashMap<i64, JobOrder> = c
        .store
        .job_orders(company)?
        .into_iter()
        .filter(|o| !o.inward)
        .map(|o| (o.id, o))
        .collect();
    let moves = c.store.job_moves(company)?;
    let mut table = ReportTable::new(
        "Goods sent for job work and received back",
        &c.store.company_name(company)?,
        &period.label(),
        &[
            ("Table", Column::Text),
            ("Worker", Column::Text),
            ("GSTIN", Column::Text),
            ("State", Column::Text),
            ("Challan", Column::Text),
            ("Date", Column::Date),
            ("Item", Column::Text),
            ("Unit", Column::Text),
            ("Quantity", Column::Quantity),
            ("Value", Column::Money),
            ("Work done", Column::Text),
            ("Sent with", Column::Text),
        ],
    );
    let mut unknown = false;
    for m in &moves {
        let Some(order) = orders.get(&m.order_id) else {
            continue;
        };
        if m.date < period.from || m.date > period.to || m.step == JobStep::Used {
            continue;
        }
        let outward = m.step == JobStep::Material;
        let value = if outward {
            c.store
                .average_cost_of(company, &m.date, &[(m.item_id, m.quantity)])?
        } else {
            None
        };
        unknown |= outward && value.is_none();
        let mut challans: Vec<&str> = Vec::new();
        for sent in moves.iter().filter(|s| {
            !outward && s.order_id == m.order_id && s.step == JobStep::Material && s.date <= m.date
        }) {
            if !challans.contains(&sent.reference.as_str()) {
                challans.push(&sent.reference);
            }
        }
        let party = c.store.ledger_profile(company, order.party_id)?;
        table.push(vec![
            if outward { "4 Sent" } else { "5A Received" }.into(),
            order.party.clone().into(),
            party.tax_id.into(),
            party.region.into(),
            m.reference.clone().into(),
            m.date.clone().into(),
            m.item.clone().into(),
            m.unit.clone().into(),
            m.quantity.into(),
            value.map_or(Cell::Empty, Cell::from),
            if outward { "" } else { &order.process }.into(),
            challans.join(", ").into(),
        ]);
    }
    table.notes.push(
        "Values are at average cost on the day. Enter these figures in the form on the portal."
            .into(),
    );
    if unknown {
        table
            .notes
            .push("The cost of some goods is not known, so their value is empty.".into());
    }
    Ok(Output::Table(table))
}
