//! Changing and deleting groups, items, godowns and the other masters.
use super::gst::{read_rate, CESS_RATE, GST_RATE, HSN, TAXABILITY};
use super::{
    arg, done,
    forms::{suggestions, Source},
    lookup::pick,
    Arg, Command, Context,
    Kind::*,
    Output,
};
use crate::{masters::Master, payroll::EmployeeDraft, Error, Result};

const RENAME: Arg = arg("rename", Text, "New name");
const GONE: &str = "Delete one that nothing uses. The audit log keeps what it said";

pub(super) const COMMANDS: &[Command] = &[
    Command {
        name: "ledger delete",
        about: "Delete a ledger that nothing uses, with its opening balance. The audit log keeps what it said",
        writes: true,
        args: &[arg("ledger", Name, "Ledger").must().bare()],
        run: |c| {
            let company = c.company()?;
            let id = c.ledger(company, "ledger")?;
            delete(c, company, Master::Ledger, id)
        },
    },
    Command {
        name: "ledger cash-flow",
        about: "Say how the cash flow statement treats a ledger, when its group does not tell it right",
        writes: true,
        args: &[
            arg("ledger", Name, "Ledger").must().bare(),
            arg("as", Choice(&["cash", "operating", "investing", "financing"]), "Money itself, or the kind of flow").must(),
            arg("reason", Text, "Why, for the record"),
        ],
        run: |c| {
            use crate::cash_flow::{CashClass, CashRole};
            let company = c.company()?;
            let ledger = c.ledger(company, "ledger")?;
            let role = match c.text("as") {
                "cash" => CashRole::Cash,
                "investing" => CashRole::Counterpart(CashClass::Investing),
                "financing" => CashRole::Counterpart(CashClass::Financing),
                _ => CashRole::Counterpart(CashClass::Operating),
            };
            let reason = c.optional("reason").unwrap_or("Set by hand").to_owned();
            c.store.save_cash_ledger_rule(company, ledger, role, &reason)?;
            done(ledger, "Saved")
        },
    },
    Command {
        name: "ledger merge",
        about: "Put all entries of a ledger on another one of the same group and delete it, such as a party entered twice. Its name still finds the other",
        writes: true,
        args: &[
            arg("ledger", Name, "Ledger to give up").must().bare(),
            arg("into", Name, "Ledger to keep").must().bare(),
        ],
        run: |c| {
            let company = c.company()?;
            let (from, into) = (c.ledger(company, "ledger")?, c.ledger(company, "into")?);
            merge(c, company, Master::Ledger, from, into)
        },
    },
    Command {
        name: "item merge",
        about: "Put all movements of a stock item on another one with the same unit and delete it. Its name still finds the other",
        writes: true,
        args: &[
            arg("item", Name, "Stock item to give up").must().bare(),
            arg("into", Name, "Stock item to keep").must().bare(),
        ],
        run: |c| {
            let company = c.company()?;
            let from = c.item_named(company, c.text("item"))?;
            let into = c.item_named(company, c.text("into"))?;
            merge(c, company, Master::StockItem, from, into)
        },
    },
    Command {
        name: "group update",
        about: "Rename an account group or put it under another one",
        writes: true,
        args: &[
            arg("group", Name, "Account group").must().bare(),
            RENAME,
            arg("under", Name, "New parent account group"),
        ],
        run: |c| tree_update(c, Master::AccountGroup),
    },
    Command {
        name: "group delete",
        about: GONE,
        writes: true,
        args: &[arg("group", Name, "Account group").must().bare()],
        run: |c| remove(c, Master::AccountGroup),
    },
    Command {
        name: "item update",
        about: "Change a stock item. Options left out stay as they are",
        writes: true,
        args: &[
            arg("item", Name, "Stock item").must().bare(),
            RENAME,
            arg("alias", Text, "Another name to find it by"),
            arg("group", Name, "Stock group"),
            arg("description", Text, "Description"),
            arg("unit", Name, "Unit of measure, while the item is unused"),
            HSN,
            GST_RATE,
            CESS_RATE,
            TAXABILITY,
            arg("supply", Choice(&["goods", "service"]), "Goods or a service"),
        ],
        run: item_update,
    },
    Command {
        name: "item delete",
        about: "Delete a stock item that nothing uses, with its opening quantity. The audit log keeps what it said",
        writes: true,
        args: &[arg("item", Name, "Stock item").must().bare()],
        run: |c| {
            let company = c.company()?;
            let id = c.item_named(company, c.text("item"))?;
            delete(c, company, Master::StockItem, id)
        },
    },
    Command {
        name: "stock-group update",
        about: "Rename a stock group or put it under another one",
        writes: true,
        args: &[
            arg("stock-group", Name, "Stock group").must().bare(),
            RENAME,
            arg("under", Name, "New parent stock group"),
        ],
        run: |c| tree_update(c, Master::StockGroup),
    },
    Command {
        name: "stock-group delete",
        about: GONE,
        writes: true,
        args: &[arg("stock-group", Name, "Stock group").must().bare()],
        run: |c| remove(c, Master::StockGroup),
    },
    Command {
        name: "unit update",
        about: "Change a unit of measure",
        writes: true,
        args: &[
            arg("unit", Name, "Symbol of the unit").must().bare(),
            arg("rename", Text, "New symbol"),
            arg("name", Text, "Formal name"),
            arg("decimals", Number, "Decimal places, 0 to 3. Only more of them once items use the unit"),
        ],
        run: |c| {
            let company = c.company()?;
            let id = find(c, company, Master::Unit)?;
            let places = c
                .number("decimals")?
                .map(u8::try_from)
                .transpose()
                .map_err(|_| Error::Validation("Decimals must be between 0 and 3".into()))?;
            let formal = c.optional("name").map(str::to_owned);
            rename(c, company, Master::Unit, id)?;
            c.store.update_unit(company, id, formal.as_deref(), places)?;
            done(id, "Unit saved")
        },
    },
    Command {
        name: "unit delete",
        about: GONE,
        writes: true,
        args: &[arg("unit", Name, "Symbol of the unit").must().bare()],
        run: |c| remove(c, Master::Unit),
    },
    Command {
        name: "godown update",
        about: "Rename a godown or put it under another one",
        writes: true,
        args: &[
            arg("godown", Name, "Godown").must().bare(),
            RENAME,
            arg("under", Name, "New parent godown"),
            arg("top", Flag, "Under no other godown"),
        ],
        run: |c| tree_update(c, Master::Godown),
    },
    Command {
        name: "godown delete",
        about: GONE,
        writes: true,
        args: &[arg("godown", Name, "Godown").must().bare()],
        run: |c| remove(c, Master::Godown),
    },
    Command {
        name: "centre update",
        about: "Rename a cost centre or put it under another one",
        writes: true,
        args: &[
            arg("centre", Name, "Cost centre").must().bare(),
            RENAME,
            arg("under", Name, "New parent cost centre"),
            arg("top", Flag, "Under no other cost centre"),
        ],
        run: |c| tree_update(c, Master::CostCentre),
    },
    Command {
        name: "centre delete",
        about: GONE,
        writes: true,
        args: &[arg("centre", Name, "Cost centre").must().bare()],
        run: |c| remove(c, Master::CostCentre),
    },
    Command {
        name: "employee update",
        about: "Change an employee, or enter the last day. Options left out stay as they are",
        writes: true,
        args: &[
            arg("employee", Name, "Employee name or code").must().bare(),
            RENAME,
            arg("code", Text, "New employee code"),
            arg("department", Text, "Department"),
            arg("title", Text, "Job title"),
            arg("joined", Date, "First day"),
            arg("left", Date, "Last day"),
        ],
        run: employee_update,
    },
    Command {
        name: "employee delete",
        about: "Delete an employee without salaries, with the salary structure and attendance",
        writes: true,
        args: &[arg("employee", Name, "Employee name or code").must().bare()],
        run: |c| {
            let company = c.company()?;
            let id = super::office::employee(c, company)?;
            delete(c, company, Master::Employee, id)
        },
    },
    Command {
        name: "pay-head update",
        about: "Rename a pay head",
        writes: true,
        args: &[arg("pay-head", Name, "Pay head").must().bare(), RENAME.must()],
        run: |c| only_name(c, Master::PayHead),
    },
    Command {
        name: "pay-head delete",
        about: GONE,
        writes: true,
        args: &[arg("pay-head", Name, "Pay head").must().bare()],
        run: |c| remove(c, Master::PayHead),
    },
    Command {
        name: "price-list update",
        about: "Rename a price list",
        writes: true,
        args: &[arg("list", Name, "Price list").must().bare(), RENAME.must()],
        run: |c| only_name(c, Master::PriceList),
    },
    Command {
        name: "price-list delete",
        about: "Delete a price list that no party is on, with its prices",
        writes: true,
        args: &[arg("list", Name, "Price list").must().bare()],
        run: |c| remove(c, Master::PriceList),
    },
    Command {
        name: "voucher-type delete",
        about: GONE,
        writes: true,
        args: &[arg("voucher-type", Name, "Voucher type").must().bare()],
        run: |c| remove(c, Master::VoucherType),
    },
    Command {
        name: "recipe delete",
        about: "Delete a recipe that nothing was made with",
        writes: true,
        args: &[arg("name", Text, "Recipe").must().bare()],
        run: |c| remove(c, Master::Recipe),
    },
    Command {
        name: "budget delete",
        about: "Delete a budget with all its versions",
        writes: true,
        args: &[arg("name", Text, "Budget").must().bare()],
        run: |c| remove(c, Master::Budget),
    },
];

fn find(c: &Context<'_>, company: i64, master: Master) -> Result<i64> {
    let (source, name) = match master {
        Master::AccountGroup => (Source::AccountGroup, "group"),
        Master::StockGroup => (Source::StockGroup, "stock-group"),
        Master::Unit => (Source::Unit, "unit"),
        Master::Godown => (Source::Godown, "godown"),
        Master::CostCentre => (Source::CostCentre, "centre"),
        Master::PayHead => (Source::PayHead, "pay-head"),
        Master::PriceList => (Source::PriceList, "list"),
        Master::VoucherType => (Source::VoucherType, "voucher-type"),
        Master::Recipe => (Source::Recipe, "name"),
        Master::Budget => (Source::Budget, "name"),
        Master::Ledger => return c.ledger(company, "ledger"),
        Master::StockItem => return c.item_named(company, c.text("item")),
        Master::Employee => return super::office::employee(c, company),
    };
    named(c, company, master, source, c.text(name))
}

fn named(c: &Context<'_>, company: i64, master: Master, source: Source, name: &str) -> Result<i64> {
    pick(
        &master.label().to_lowercase(),
        name,
        &suggestions(&c.store, company, source)?,
    )
}

fn remove(c: &mut Context<'_>, master: Master) -> Result<Output> {
    let company = c.company()?;
    let id = find(c, company, master)?;
    delete(c, company, master, id)
}

fn merge(
    c: &mut Context<'_>,
    company: i64,
    master: Master,
    from: i64,
    into: i64,
) -> Result<Output> {
    let moved = c.store.merge_masters(company, master, from, into)?;
    done(into, format!("Merged. {moved} entries moved"))
}

fn delete(c: &mut Context<'_>, company: i64, master: Master, id: i64) -> Result<Output> {
    c.store.delete_master(company, master, id)?;
    done(id, format!("{} deleted", master.label()))
}

fn rename(c: &mut Context<'_>, company: i64, master: Master, id: i64) -> Result<()> {
    match c.optional("rename").map(str::to_owned) {
        Some(name) => c.store.rename_master(company, master, id, &name),
        None => Ok(()),
    }
}

fn only_name(c: &mut Context<'_>, master: Master) -> Result<Output> {
    let company = c.company()?;
    let id = find(c, company, master)?;
    rename(c, company, master, id)?;
    done(id, format!("{} saved", master.label()))
}

fn tree_update(c: &mut Context<'_>, master: Master) -> Result<Output> {
    let company = c.company()?;
    let id = find(c, company, master)?;
    let source = match master {
        Master::AccountGroup => Source::AccountGroup,
        Master::StockGroup => Source::StockGroup,
        Master::Godown => Source::Godown,
        _ => Source::CostCentre,
    };
    let parent = c
        .optional("under")
        .map(|name| named(c, company, master, source, name))
        .transpose()?;
    if parent.is_some() && c.flag("top") {
        return Err(Error::Validation("Give either --under or --top".into()));
    }
    rename(c, company, master, id)?;
    if parent.is_some() || c.flag("top") {
        c.store.move_master(company, master, id, parent)?;
    }
    done(id, format!("{} saved", master.label()))
}

fn item_update(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    let id = c.item_named(company, c.text("item"))?;
    let owner = crate::gst::RateOwner::StockItem(id);
    let rate = read_rate(c, company, Some(owner))?;
    rename(c, company, Master::StockItem, id)?;
    if c.optional("group").is_some() || c.given("description").is_some() {
        let (name, group, description) = c.store.stock_item(company, id)?;
        let group = match c.optional("group") {
            Some(name) => named(c, company, Master::StockGroup, Source::StockGroup, name)?,
            None => group,
        };
        let description = c.given("description").unwrap_or(&description).to_owned();
        c.store
            .update_stock_item(company, id, &name, group, &description)?;
    }
    if let Some(unit) = c.optional("unit") {
        let unit = named(c, company, Master::Unit, Source::Unit, unit)?;
        c.store.change_item_unit(company, id, unit)?;
    }
    if let Some(alias) = c.given("alias").map(str::to_owned) {
        c.store.set_alias(company, Master::StockItem, id, &alias)?;
    }
    if let Some(rate) = rate {
        c.store.set_gst_rate(company, owner, &rate)?;
    }
    if let Some(supply) = c.optional("supply") {
        let service = supply == "service";
        c.store.set_item_supply(company, id, service)?;
    }
    done(id, "Stock item saved")
}

fn employee_update(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    let id = super::office::employee(c, company)?;
    let old = c
        .store
        .employees(company)?
        .into_iter()
        .find(|e| e.id == id)
        .map(|e| e.details)
        .ok_or_else(|| Error::Validation("Employee not found".into()))?;
    let text = |name: &str, old: String| c.given(name).map_or(old, str::to_owned);
    let draft = EmployeeDraft {
        code: c.optional("code").map_or(old.code, str::to_owned),
        name: c.optional("rename").map_or(old.name, str::to_owned),
        department: text("department", old.department),
        title: text("title", old.title),
        start_date: c.date("joined")?.or(old.start_date),
        // Blank it when someone comes back.
        end_date: if c.given("left") == Some("") {
            None
        } else {
            c.date("left")?.or(old.end_date)
        },
        payable_ledger_id: old.payable_ledger_id,
    };
    c.store.update_employee(company, id, &draft)?;
    done(id, "Employee saved")
}
