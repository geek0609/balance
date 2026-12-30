//! Stock items, units, godowns and movements.
use super::gst::{read_rate, CESS_RATE, GST_RATE, HSN, TAXABILITY};
use super::{arg, done, lookup::pick, Arg, Command, Context, Kind::*, Output, AS_OF, FROM, TO};
use crate::{
    actual_cost::Costing,
    parse_quantity,
    tables::{Cell, ColumnKind as Column, ReportTable, RowStyle},
    Error, Result,
};

const NAME: Arg = arg("name", Text, "Name").must().bare();
const ITEM: Arg = arg("item", Name, "Stock item").must().bare();
const QTY: Arg = arg("qty", Text, "Quantity in the item's unit").must();
const DATE: Arg = arg("date", Date, "Defaults to today");

pub(super) const COMMANDS: &[Command] = &[
    Command {
        name: "item list",
        about: "List stock items with quantities",
        writes: false,
        args: &[
            arg("search", Text, "Only names containing this text").bare(),
            arg("godown", Name, "Quantities in one godown"),
            AS_OF,
        ],
        run: item_list,
    },
    Command {
        name: "item create",
        about: "Create a stock item",
        writes: true,
        args: &[
            NAME,
            arg("unit", Name, "Unit of measure").must(),
            arg("group", Name, "Stock group. Defaults to the first one"),
            arg(
                "alias",
                Text,
                "Another name to find it by, such as a part number",
            ),
            arg("description", Text, "Description"),
            arg("opening-qty", Text, "Opening quantity"),
            arg("opening-value", Amount, "Value of the opening quantity"),
            arg(
                "opening-date",
                Date,
                "Defaults to the start of the books or financial year",
            ),
            arg("godown", Name, "Godown holding the opening quantity"),
            HSN,
            GST_RATE,
            CESS_RATE,
            TAXABILITY,
            arg("service", Flag, "A service, not goods"),
        ],
        run: item_create,
    },
    Command {
        name: "item unit",
        about: "Say how much a box, dozen or bag of an item holds, to enter invoices in it. Without --holds the unit is forgotten",
        writes: true,
        args: &[
            ITEM,
            arg("unit", Text, "Such as Box").must(),
            arg("holds", Text, "How many of the item's own unit, such as 12"),
        ],
        run: |c| {
            let company = c.company()?;
            let item = c.item_named(company, c.text("item"))?;
            let unit = c.text("unit").to_owned();
            let holds = c.optional("holds").map(crate::inventory::parse_quantity).transpose()?;
            c.store.set_item_unit(company, item, &unit, holds)?;
            done(item, if holds.is_some() { format!("Unit {unit} saved") } else { format!("Unit {unit} forgotten") })
        },
    },
    Command {
        name: "item units",
        about: "Units items are packed in",
        writes: false,
        args: &[],
        run: |c| {
            let company = c.company()?;
            let units = c.store.item_units(company)?;
            let mut table = ReportTable::new(
                "Packing units",
                &c.store.company_name(company)?,
                "",
                &[("Item", Column::Text), ("Unit", Column::Text), ("Holds", Column::Quantity), ("Of", Column::Text)],
            );
            for item in c.store.stock_items(company)? {
                for (unit, holds) in units.get(&item.id).into_iter().flatten() {
                    table.push(vec![item.name.clone().into(), unit.as_str().into(), (*holds).into(), item.unit.clone().into()]);
                }
            }
            Ok(Output::Table(table))
        },
    },
    Command {
        name: "item category",
        about:
            "Put an item in a stock category such as a brand. Leave the category out to remove it",
        writes: true,
        args: &[ITEM, arg("category", Text, "Category")],
        run: |c| {
            let company = c.company()?;
            let item = c.item_named(company, c.text("item"))?;
            let category = c.text("category").to_owned();
            c.store.set_item_category(company, item, &category)?;
            done(item, "Category saved")
        },
    },
    Command {
        name: "item valuation",
        about: "Choose how closing stock is valued in the accounts, for one item, a stock group or everything. Without a method it lists what is chosen",
        writes: true,
        args: &[
            arg("item", Name, "One stock item").bare(),
            arg("group", Name, "Every item directly in this stock group"),
            arg("all", Flag, "Every item"),
            arg(
                "method",
                Choice(&["average", "monthly-average", "fifo", "lifo", "lifo-yearly", "last-purchase", "standard", "zero"]),
                "Average cost is the usual one, and standard uses item standard-cost",
            ),
        ],
        run: item_valuation,
    },
    Command {
        name: "item standard-cost",
        about: "Set the standard cost of an item from a date, for the standard valuation method",
        writes: true,
        args: &[
            ITEM,
            arg("cost", Text, "Cost of one unit").must(),
            arg("date", Date, "First day. Defaults to today"),
            arg("reason", Text, "Reason"),
        ],
        run: |c| {
            let company = c.company()?;
            let item = c.item_named(company, c.text("item"))?;
            let date = c.date_or_today("date")?;
            let cost = crate::parse_amount(c.text("cost"))?;
            let reason = c.optional("reason").unwrap_or("Standard cost").to_owned();
            c.store
                .record_standard_stock_cost(company, item, &date, cost, &reason)?;
            done(item, "Standard cost saved")
        },
    },
    Command {
        name: "item barcode",
        about: "Give an item a barcode or a code of its own. It can have several",
        writes: true,
        args: &[
            ITEM,
            arg("code", Text, "Barcode").must(),
            arg("remove", Flag, "Take the code away"),
        ],
        run: |c| {
            let company = c.company()?;
            let item = c.item_named(company, c.text("item"))?;
            let code = c.text("code").to_owned();
            if c.flag("remove") {
                c.store.remove_item_code(company, &code)?;
                return done(item, "Barcode removed");
            }
            c.store.add_item_code(company, item, &code)?;
            done(item, "Barcode saved")
        },
    },
    Command {
        name: "item movements",
        about: "Show the movements of one item",
        writes: false,
        args: &[ITEM, FROM, TO, arg("godown", Name, "One godown")],
        run: item_movements,
    },
    Command {
        name: "item adjust",
        about: "Record a stock gain or loss. Use a negative quantity for a loss",
        writes: true,
        args: &[
            ITEM,
            QTY,
            arg("value", Amount, "Total cost of stock added"),
            arg("reason", Text, "Reason").must(),
            DATE,
            arg("godown", Name, "Defaults to the first godown"),
        ],
        run: |c| {
            let company = c.company()?;
            let item = c.item_named(company, c.text("item"))?;
            let godown = c.godown(company, c.optional("godown"))?;
            let text = c.text("qty");
            let quantity = match text.strip_prefix('-') {
                Some(lost) => -super::trade::packed_quantity(c, company, item, lost)?.0,
                None => super::trade::packed_quantity(c, company, item, text)?.0,
            };
            let date = c.date_or_today("date")?;
            let reason = c.text("reason").to_owned();
            let value = c.amount("value")?;
            let id = c
                .store
                .adjust_stock_at(company, item, godown, &date, quantity, &reason)?;
            if let Some(value) = value {
                c.store
                    .set_stock_receipt_cost(company, id, value, &reason)?;
            }
            done(id, "Stock adjustment saved")
        },
    },
    Command {
        name: "item transfer",
        about: "Move stock between godowns",
        writes: true,
        args: &[
            ITEM,
            QTY,
            arg("from", Name, "Godown the stock leaves").must(),
            arg("to", Name, "Godown the stock enters").must(),
            arg("reason", Text, "Reason").must(),
            arg("extra-cost", Amount, "Freight and the like, added to the value of the stock. Enter its payment as usual"),
            DATE,
        ],
        run: |c| {
            let company = c.company()?;
            let item = c.item_named(company, c.text("item"))?;
            let from = c.godown(company, Some(c.text("from")))?;
            let to = c.godown(company, Some(c.text("to")))?;
            let extra = c.optional("extra-cost").map(crate::parse_amount).transpose()?;
            if extra.is_some_and(|extra| extra <= 0) {
                return Err(Error::Validation("The extra cost must be more than zero".into()));
            }
            let (quantity, _) = super::trade::packed_quantity(c, company, item, c.text("qty"))?;
            let id = c.store.transfer_stock(
                company,
                item,
                from,
                to,
                &c.date_or_today("date")?,
                quantity,
                c.text("reason"),
            )?;
            if let Some(extra) = extra {
                c.store.set_stock_transfer_cost(company, id, extra)?;
            }
            done(id, "Transfer saved")
        },
    },
    Command {
        name: "unit list",
        about: "List units of measure",
        writes: false,
        args: &[],
        run: |c| {
            let company = c.company()?;
            let mut table = ReportTable::new(
                "Units",
                &c.store.company_name(company)?,
                "",
                &[
                    ("Symbol", Column::Text),
                    ("Name", Column::Text),
                    ("Decimals", Column::Count),
                ],
            );
            for unit in c.store.stock_units(company)? {
                table.push_styled(
                    vec![
                        unit.symbol.into(),
                        unit.formal_name.into(),
                        i64::from(unit.decimal_places).into(),
                    ],
                    RowStyle::Normal,
                    0,
                    Some(unit.id),
                );
            }
            Ok(Output::Table(table))
        },
    },
    Command {
        name: "unit create",
        about: "Create a unit of measure",
        writes: true,
        args: &[
            arg("symbol", Text, "Such as Nos or kg, or Box of 12 Nos for a compound unit").must().bare(),
            arg("name", Text, "Formal name"),
            arg("one", Name, "For a compound unit, the larger unit, such as Box"),
            arg("holds", Text, "How many of the smaller unit are in it, such as 12"),
            arg("of", Name, "The smaller unit, such as Nos. Stock is kept in it"),
            arg("decimals", Number, "Decimal places, 0 to 3. Defaults to 0"),
        ],
        run: |c| {
            let company = c.company()?;
            let places = u8::try_from(c.number("decimals")?.unwrap_or(0))
                .map_err(|_| Error::Validation("Decimals must be between 0 and 3".into()))?;
            let symbol = c.text("symbol");
            let parts = (c.optional("one"), c.optional("holds"), c.optional("of"));
            if let (Some(one), Some(holds), Some(of)) = parts {
                if c.optional("name").is_some() || c.optional("decimals").is_some() {
                    return Err(Error::Validation(
                        "A compound unit takes its name and decimals from its two units".into(),
                    ));
                }
                let units: Vec<_> = c
                    .store
                    .stock_units(company)?
                    .into_iter()
                    .map(|unit| (unit.id, unit.symbol))
                    .collect();
                let one = pick("unit", one, &units)?;
                let of = pick("unit", of, &units)?;
                let id = c
                    .store
                    .create_compound_stock_unit(company, symbol, one, of, holds)?;
                return done(id, format!("Unit {symbol} created"));
            }
            if parts != (None, None, None) {
                return Err(Error::Validation(
                    "A compound unit needs --one, --holds and --of, such as --one Box --holds 12 --of Nos".into(),
                ));
            }
            let id = c.store.create_stock_unit(
                company,
                symbol,
                c.optional("name").unwrap_or(symbol),
                places,
            )?;
            done(id, format!("Unit {symbol} created"))
        },
    },
    Command {
        name: "godown list",
        about: "List godowns",
        writes: false,
        args: &[],
        run: |c| {
            let company = c.company()?;
            let list = c.store.stock_locations(company)?;
            names_table(
                c,
                company,
                "Godowns",
                list.into_iter()
                    .map(|l| (l.id, l.name, l.parent_id))
                    .collect(),
            )
        },
    },
    Command {
        name: "godown create",
        about: "Create a godown",
        writes: true,
        args: &[NAME, arg("under", Name, "Parent godown")],
        run: |c| {
            let company = c.company()?;
            let parent = c
                .optional("under")
                .map(|name| c.godown(company, Some(name)))
                .transpose()?;
            let id = c
                .store
                .create_stock_location_under(company, c.text("name"), parent)?;
            done(id, format!("Godown {} created", c.text("name")))
        },
    },
    Command {
        name: "stock-group list",
        about: "List stock groups",
        writes: false,
        args: &[],
        run: |c| {
            let company = c.company()?;
            let list = c.store.stock_groups(company)?;
            names_table(
                c,
                company,
                "Stock groups",
                list.into_iter()
                    .map(|g| (g.id, g.name, g.parent_id))
                    .collect(),
            )
        },
    },
    Command {
        name: "stock-group create",
        about: "Create a stock group",
        writes: true,
        args: &[
            NAME,
            arg(
                "under",
                Name,
                "Parent stock group. Defaults to the first one",
            ),
        ],
        run: |c| {
            let company = c.company()?;
            let parent = stock_group(c, company, "under")?;
            let id = c
                .store
                .create_stock_group(company, c.text("name"), parent)?;
            done(id, format!("Stock group {} created", c.text("name")))
        },
    },
];

fn names_table(
    c: &Context<'_>,
    company: i64,
    title: &str,
    list: Vec<(i64, String, Option<i64>)>,
) -> Result<Output> {
    let mut table = ReportTable::new(
        title,
        &c.store.company_name(company)?,
        "",
        &[("Name", Column::Text), ("Under", Column::Text)],
    );
    for (id, name, parent) in &list {
        let parent = list.iter().find(|(id, ..)| Some(*id) == *parent);
        table.push_styled(
            vec![
                name.as_str().into(),
                parent.map(|(_, name, _)| name.as_str()).into(),
            ],
            RowStyle::Normal,
            0,
            Some(*id),
        );
    }
    Ok(Output::Table(table))
}

fn stock_group(c: &Context<'_>, company: i64, arg: &str) -> Result<i64> {
    let groups = c.store.stock_groups(company)?;
    match c.optional(arg) {
        Some(name) => pick(
            "stock group",
            name,
            &groups
                .into_iter()
                .map(|g| (g.id, g.name))
                .collect::<Vec<_>>(),
        ),
        None => groups
            .iter()
            .map(|g| g.id)
            .min()
            .ok_or_else(|| Error::Validation("There are no stock groups".into())),
    }
}

fn item_valuation(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    let groups = c.store.stock_groups(company)?;
    let mut items = c.store.stock_items(company)?;
    if c.optional("item").is_some() {
        let item = c.item_named(company, c.text("item"))?;
        items.retain(|known| known.id == item);
    } else if c.optional("group").is_some() {
        let group = stock_group(c, company, "group")?;
        items.retain(|known| known.group_id == group);
    } else if c.optional("method").is_some() && !c.flag("all") {
        return Err(Error::Validation(
            "Give an item, a --group or --all to change".into(),
        ));
    }
    if let Some(costing) = c.optional("method").and_then(Costing::parse) {
        for item in &items {
            c.store.set_item_costing(company, item.id, costing)?;
        }
    }
    let chosen = c.store.item_costings(company)?;
    let mut table = ReportTable::new(
        "Stock valuation methods",
        &c.store.company_name(company)?,
        "",
        &[
            ("Item", Column::Text),
            ("Group", Column::Text),
            ("Method", Column::Text),
        ],
    );
    for item in items {
        let group = groups.iter().find(|group| group.id == item.group_id);
        let costing = chosen.get(&item.id).copied().unwrap_or_default();
        table.push(vec![
            item.name.into(),
            group.map_or("", |group| group.name.as_str()).into(),
            costing.name().into(),
        ]);
    }
    Ok(Output::Table(table))
}

fn item_list(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    let as_of = c.date_or_today("as-of")?;
    let search = c.text("search").to_lowercase();
    let balances = match c.optional("godown") {
        Some(name) => {
            let godown = c.godown(company, Some(name))?;
            c.store
                .location_stock_quantities(company, godown, true, Some(&as_of))?
        }
        None => c.store.stock_balances(company, Some(&as_of))?,
    };
    let groups = c.store.stock_groups(company)?;
    let mut table = ReportTable::new(
        "Stock items",
        &c.store.company_name(company)?,
        &format!("Quantities at {as_of}"),
        &[
            ("Name", Column::Text),
            ("Group", Column::Text),
            ("Quantity", Column::Quantity),
            ("Unit", Column::Text),
        ],
    );
    for balance in balances {
        if !balance.item.name.to_lowercase().contains(&search) {
            continue;
        }
        let group = groups.iter().find(|g| g.id == balance.item.group_id);
        table.push_styled(
            vec![
                balance.item.name.into(),
                group.map(|g| g.name.as_str()).into(),
                balance.quantity.into(),
                balance.item.unit.into(),
            ],
            RowStyle::Normal,
            0,
            Some(balance.item.id),
        );
    }
    Ok(Output::Table(table))
}

fn item_create(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    let units: Vec<_> = c
        .store
        .stock_units(company)?
        .into_iter()
        .map(|u| (u.id, u.symbol))
        .collect();
    let unit = pick("unit", c.text("unit"), &units)?;
    let group = stock_group(c, company, "group")?;
    let opening = c.optional("opening-qty").map(parse_quantity).transpose()?;
    let value = c.amount("opening-value")?;
    if value.is_some() && opening.is_none() {
        return Err(Error::Validation(
            "An opening value also needs --opening-qty".into(),
        ));
    }
    let date = match c.date("opening-date")? {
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
    let godown = c.godown(company, c.optional("godown"))?;
    let rate = read_rate(c, company, None)?;
    let id = c.store.create_stock_item_with_description(
        company,
        c.text("name"),
        unit,
        group,
        c.text("description"),
    )?;
    if let Some(quantity) = opening.filter(|quantity| *quantity != 0) {
        let receipt =
            c.store
                .adjust_stock_at(company, id, godown, &date, quantity, "Opening stock")?;
        if let Some(value) = value {
            c.store
                .set_stock_receipt_cost(company, receipt, value, "Opening stock value")?;
        }
    }
    if let Some(rate) = rate {
        c.store
            .set_gst_rate(company, crate::gst::RateOwner::StockItem(id), &rate)?;
    }
    if c.flag("service") {
        c.store.set_item_supply(company, id, true)?;
    }
    if let Some(alias) = c.given("alias").map(str::to_owned) {
        c.store
            .set_alias(company, crate::masters::Master::StockItem, id, &alias)?;
    }
    done(id, format!("Stock item {} created", c.text("name")))
}

fn item_movements(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    let item = c.item_named(company, c.text("item"))?;
    let period = c.period(company)?;
    let godown = c
        .optional("godown")
        .map(|name| c.godown(company, Some(name)))
        .transpose()?;
    let register =
        c.store
            .stock_register_at(company, item, godown, Some(&period.from), Some(&period.to))?;
    let mut table = ReportTable::new(
        &register.item.name,
        &c.store.company_name(company)?,
        &format!(
            "{} to {}, in {}",
            period.from, period.to, register.item.unit
        ),
        &[
            ("Date", Column::Date),
            ("Particulars", Column::Text),
            ("Inward", Column::Quantity),
            ("Outward", Column::Quantity),
            ("Balance", Column::Quantity),
        ],
    );
    let edge = |name: &str, quantity: i128| {
        vec![
            Cell::Empty,
            name.into(),
            Cell::Empty,
            Cell::Empty,
            quantity.into(),
        ]
    };
    table.push_styled(
        edge("Opening", register.opening_quantity),
        RowStyle::Group,
        0,
        None,
    );
    for m in register.movements {
        table.push(vec![
            m.date.into(),
            m.description.into(),
            (m.quantity > 0).then_some(m.quantity).into(),
            (m.quantity < 0).then_some(-m.quantity).into(),
            m.running_quantity.into(),
        ]);
    }
    table.push_styled(
        edge("Closing", register.closing_quantity),
        RowStyle::Total,
        0,
        None,
    );
    Ok(Output::Table(table))
}
