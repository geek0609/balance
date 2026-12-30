//! The commands described as forms, so the desktop app can offer all of them
//! without a screen written for each.
use super::{commands, last_day, parse_json, rehearse, Command, Context, Kind, Output};
use crate::{tables::ReportTable, voucher_types::base_name, Error, Result, Store, VoucherKind};
use serde_json::{Map, Value};
use std::path::Path;

/// Where the suggestions for a field come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Source {
    Company,
    Ledger,
    /// Ledgers, those of customers and suppliers first.
    Party,
    /// Ledgers, cash and banks first.
    Money,
    AccountGroup,
    StockItem,
    StockGroup,
    Unit,
    Godown,
    CostCentre,
    Employee,
    PayHead,
    PriceList,
    Budget,
    Recipe,
    Invoice,
    Order,
    Quotation,
    Note,
    VoucherType,
    Asset,
    TaxBlock,
    Batch,
    StockJournal,
    Dispatch,
    Job,
    Scenario,
    View,
    CostClass,
    VoucherClass,
    LeaveType,
}

impl Source {
    pub const ALL: [Self; 31] = [
        Self::Company,
        Self::Ledger,
        Self::Party,
        Self::Money,
        Self::AccountGroup,
        Self::StockItem,
        Self::StockGroup,
        Self::Unit,
        Self::Godown,
        Self::CostCentre,
        Self::Employee,
        Self::PayHead,
        Self::PriceList,
        Self::Budget,
        Self::Recipe,
        Self::Invoice,
        Self::Order,
        Self::Quotation,
        Self::Note,
        Self::VoucherType,
        Self::Asset,
        Self::TaxBlock,
        Self::Batch,
        Self::StockJournal,
        Self::Dispatch,
        Self::Job,
        Self::Scenario,
        Self::View,
        Self::CostClass,
        Self::VoucherClass,
        Self::LeaveType,
    ];
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Input {
    Text,
    Date,
    Amount,
    Number,
    Flag,
    Choice(&'static [&'static str]),
    File,
    Secret,
    Name(Source),
    /// Rows of a name and an amount or quantity.
    Pairs(Source, &'static str),
    /// Rows of a name with details, by key.
    Rows(Source, Vec<&'static str>),
}

#[derive(Debug, Clone)]
pub struct Field {
    pub name: &'static str,
    pub help: &'static str,
    pub input: Input,
    pub required: bool,
}

#[derive(Debug, Clone)]
pub struct Form {
    pub name: &'static str,
    pub about: &'static str,
    /// Changes the books.
    pub writes: bool,
    pub fields: Vec<Field>,
}

pub enum Answer {
    Table(ReportTable),
    Value(Value),
    /// A page to print.
    Page(String),
    /// A text file for another program.
    Text(String),
    /// An email to look over and send.
    Mail(crate::mail::Mail),
}

/// Commands about files and databases have their own screens, or make no sense
/// in a window.
fn hidden(name: &str) -> bool {
    let group = name.split(' ').next().unwrap_or_default();
    let shown = matches!(
        name,
        "database auto-backup" | "database encrypt" | "database decrypt"
    );
    matches!(
        group,
        "database" | "query" | "batch" | "tally" | "serve" | "mcp"
    ) && !shown
        || matches!(name, "company list" | "company create")
}

/// An option every report has, on top of the arguments of its command.
const WITH_HELD: &str = "with-held";
const SCENARIO: &str = "scenario";

pub fn forms() -> Vec<Form> {
    commands()
        .filter(|command| !hidden(command.name))
        .map(|command| Form {
            name: command.name,
            about: command.about,
            writes: command.writes,
            fields: command
                .args
                .iter()
                .map(|arg| Field {
                    name: arg.name,
                    help: arg.help,
                    input: input(command, arg),
                    required: arg.required,
                })
                .chain(command.name.starts_with("report ").then_some(Field {
                    name: SCENARIO,
                    help: "Count only the held vouchers of this scenario",
                    input: Input::Name(Source::Scenario),
                    required: false,
                }))
                .chain(command.name.starts_with("report ").then_some(Field {
                    name: WITH_HELD,
                    help: "Also count held vouchers",
                    input: Input::Flag,
                    required: false,
                }))
                .collect(),
        })
        .collect()
}

fn input(command: &Command, arg: &super::Arg) -> Input {
    match arg.kind {
        Kind::Text if arg.many => Input::Pairs(
            source(command.name, arg.name),
            if matches!(arg.name, "component" | "line") {
                "Quantity"
            } else {
                "Amount"
            },
        ),
        Kind::Text => Input::Text,
        Kind::Date => Input::Date,
        Kind::Amount => Input::Amount,
        Kind::Number => Input::Number,
        Kind::Flag => Input::Flag,
        Kind::Choice(options) => Input::Choice(options),
        Kind::File => Input::File,
        Kind::Secret => Input::Secret,
        Kind::Name => Input::Name(source(command.name, arg.name)),
        // The help shows an example such as "Item; qty=10; rate=50".
        Kind::Fields => Input::Rows(
            source(command.name, arg.name),
            arg.help
                .split(';')
                .skip(1)
                .filter_map(|part| part.split_once('='))
                .map(|(key, _)| key.trim())
                .collect(),
        ),
    }
}

fn source(command: &str, arg: &str) -> Source {
    let group = command.split(' ').next().unwrap_or_default();
    match (arg, group) {
        ("name", "budget") | ("budget", _) => Source::Budget,
        ("name", "recipe") => Source::Recipe,
        ("name", "scenario") => Source::Scenario,
        ("name", "view") => Source::View,
        ("class", "centre") | ("centre-class", _) => Source::CostClass,
        ("class", _) => Source::VoucherClass,
        ("into" | "other-company", _) => Source::Company,
        ("type", "leave") => Source::LeaveType,
        ("one" | "of", "unit") => Source::Unit,
        ("type" | "voucher-type", _) => Source::VoucherType,
        ("line", "salary") => Source::PayHead,
        ("asset", _) => Source::Asset,
        ("block", _) => Source::TaxBlock,
        ("batch", _) => Source::Batch,
        ("journal", "stock") => Source::StockJournal,
        ("dispatch", _) => Source::Dispatch,
        ("job", _) => Source::Job,
        ("recipe", "job") => Source::Recipe,
        ("make" | "used" | "scrap", "job") => Source::StockItem,
        ("out" | "in", "stock") => Source::StockItem,
        ("item" | "component" | "line", _) => Source::StockItem,
        ("unit", _) => Source::Unit,
        ("godown" | "from" | "to", _) | ("under", "godown") => Source::Godown,
        ("stock-group", _) | ("group", "item") | ("under", "stock-group") => Source::StockGroup,
        ("centre" | "share", _) | ("under", "centre") => Source::CostCentre,
        ("group" | "under", _) => Source::AccountGroup,
        ("employee", _) => Source::Employee,
        ("pay" | "pay-head", _) => Source::PayHead,
        ("list", _) => Source::PriceList,
        ("bill", "voucher") => Source::Ledger,
        ("invoice" | "bill", _) => Source::Invoice,
        ("order", _) => Source::Order,
        ("quotation", _) => Source::Quotation,
        ("note", _) => Source::Note,
        ("party" | "customer" | "supplier", _) => Source::Party,
        ("bank", _) => Source::Money,
        _ => Source::Ledger,
    }
}

/// Names to suggest, with their ids.
pub fn suggestions(store: &Store, company: i64, source: Source) -> Result<Vec<(i64, String)>> {
    macro_rules! names {
        ($list:expr) => {
            $list?.into_iter().map(|x| (x.id, x.name)).collect()
        };
    }
    macro_rules! references {
        ($list:expr) => {
            $list?
                .into_iter()
                .rev()
                .map(|x| (x.id, x.reference))
                .collect()
        };
    }
    Ok(match source {
        Source::Company => names!(store.companies()),
        Source::Asset => names!(store.assets(company)),
        Source::TaxBlock => names!(store.tax_blocks(company)),
        Source::StockJournal => store
            .stock_journals(company)?
            .into_iter()
            .map(|j| (j.id, j.reference))
            .collect(),
        Source::Scenario => names!(store.scenarios(company)),
        Source::View => names!(store.saved_views(company)),
        Source::CostClass => names!(store.cost_classes(company)),
        Source::VoucherClass => names!(store.voucher_classes(company)),
        Source::LeaveType => names!(store.leave_types(company)),
        Source::Job => store
            .job_orders(company)?
            .into_iter()
            .rev()
            .map(|o| (o.id, o.number))
            .collect(),
        Source::Dispatch => references!(store.stock_dispatches(company, None)),
        Source::Batch => {
            let mut batches = Vec::new();
            for item in store.stock_items(company)? {
                batches.extend(
                    store
                        .stock_batches(company, item.id)?
                        .into_iter()
                        .map(|b| (b.id, b.name)),
                );
            }
            batches
        }
        Source::Ledger => names!(store.ledgers(company)),
        Source::Party | Source::Money => {
            let first = store.ledgers_under(
                company,
                if source == Source::Party {
                    &["Sundry Debtors", "Sundry Creditors"]
                } else {
                    &[
                        "Bank Accounts",
                        "Cash-in-Hand",
                        "Bank OD A/c",
                        "Bank OCC A/c",
                    ]
                },
            )?;
            let mut all: Vec<(i64, String)> = names!(store.ledgers(company));
            all.sort_by_key(|(id, _)| !first.contains(id));
            all
        }
        Source::AccountGroup => names!(store.account_groups(company)),
        Source::StockItem => names!(store.stock_items(company)),
        Source::StockGroup => names!(store.stock_groups(company)),
        Source::Unit => store
            .stock_units(company)?
            .into_iter()
            .map(|u| (u.id, u.symbol))
            .collect(),
        Source::Godown => names!(store.stock_locations(company)),
        Source::CostCentre => names!(store.cost_centres(company)),
        Source::PriceList => names!(store.price_lists(company)),
        Source::Employee => store
            .employees(company)?
            .into_iter()
            .map(|e| (e.id, e.details.name))
            .collect(),
        Source::PayHead => store
            .pay_heads(company)?
            .into_iter()
            .map(|h| (h.id, h.details.name))
            .collect(),
        Source::Budget => store
            .budget_versions(company)?
            .into_iter()
            .filter(|b| b.latest)
            .map(|b| (b.id, b.name))
            .collect(),
        Source::Recipe => store
            .material_revisions(company)?
            .into_iter()
            .filter(|r| r.latest)
            .map(|r| (r.id, r.name))
            .collect(),
        Source::VoucherType => {
            let own = store.voucher_types(company)?;
            VoucherKind::ALL
                .into_iter()
                .map(|kind| (0, base_name(kind).to_owned()))
                .chain(
                    own.into_iter()
                        .filter(|t| t.active && t.kind().is_some())
                        .filter(|t| t.name != t.base)
                        .map(|t| (t.id, t.name)),
                )
                .collect()
        }
        Source::Invoice => store.invoice_numbers(company)?,
        Source::Order => references!(store.orders(company)),
        Source::Quotation => references!(store.quotations(company)),
        Source::Note => references!(store.stock_notes(company, None)),
    })
}

/// Run a command with the values of its form. A rehearsal works on a copy and
/// leaves the books as they are.
pub fn submit(
    store: &mut Store,
    database: &Path,
    company: i64,
    name: &str,
    values: &Map<String, Value>,
    rehearsal: bool,
) -> Result<Answer> {
    let plain = |message: String| Error::Validation(message.replace("--", ""));
    let command = commands()
        .find(|command| command.name == name)
        .ok_or_else(|| plain(format!("There is no command {name}")))?;
    let mut values = values.clone();
    let scenario = values
        .remove(SCENARIO)
        .and_then(|name| name.as_str().map(str::to_owned))
        .filter(|name| !name.trim().is_empty());
    let held = values.remove(WITH_HELD) == Some(Value::Bool(true)) || scenario.is_some();
    let held = held && !command.writes;
    let values = parse_json(command, &values).map_err(|failure| plain(failure.message))?;
    let play = |store: &mut Store| {
        let mut context = Context::new(store, database, Some(format!("#{company}")), values);
        if held {
            let day = last_day(&context)?;
            context
                .store
                .unrestricted(|copy| copy.include_held(company, &day, scenario.as_deref()))?;
        }
        (command.run)(&mut context).map_err(super::Failure::from)
    };
    let output = if held {
        rehearse(store, play)
    } else if rehearsal && command.writes {
        super::try_out(command, store, play)
    } else {
        let _turn = command
            .writes
            .then(|| crate::sharing::take_turn(database))
            .transpose()?;
        super::in_one_go(command, store, play)
    }
    .map_err(|failure| plain(failure.message))?;
    Ok(match output {
        Output::Table(table) => Answer::Table(table),
        Output::Value(value) => Answer::Value(value),
        Output::Page(html) => Answer::Page(html),
        Output::Text(text) => Answer::Text(text),
        Output::Mail(mail) => Answer::Mail(mail),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn newer_commands_have_a_menu_and_suggestions() {
        use super::super::menus::{BANK, GST, REPORTS};
        let forms = forms();
        for name in [
            "invoice print-run",
            "gst profit-loss",
            "report stock",
            "report balance-sheet",
            "report profit-loss",
            "report trial-balance",
            "budget report",
            "centre report",
            "ledger opening-bills",
            "leave type",
            "leave set",
            "leave balance",
            "held list",
            "held post",
            "voucher renumber",
            "unit create",
        ] {
            assert!(forms.iter().any(|form| form.name == name), "{name}");
            assert!(
                [REPORTS, GST, BANK]
                    .into_iter()
                    .flatten()
                    .flat_map(|(_, items)| *items)
                    .any(|(command, _)| *command == name),
                "{name}"
            );
        }
        assert_eq!(source("leave set", "type"), Source::LeaveType);
        assert_eq!(source("unit create", "one"), Source::Unit);
        assert_eq!(source("unit create", "of"), Source::Unit);
        assert_eq!(source("voucher renumber", "type"), Source::VoucherType);
        for (command, field) in [
            ("report stock", "by"),
            ("report balance-sheet", "layout"),
            ("report profit-loss", "layout"),
            ("report trial-balance", "budget"),
            ("budget report", "to"),
            ("centre report", "by"),
        ] {
            let form = forms.iter().find(|form| form.name == command).unwrap();
            assert!(
                form.fields.iter().any(|f| f.name == field),
                "{command} {field}"
            );
        }
    }

    #[test]
    fn every_form_has_usable_fields() {
        let store = Store::memory().unwrap();
        let company = store.create_company("Forms").unwrap();
        for form in forms() {
            for field in &form.fields {
                let source = match &field.input {
                    Input::Name(source) | Input::Pairs(source, _) => *source,
                    Input::Rows(source, keys) => {
                        assert!(
                            ["qty", "percent", "amount"]
                                .iter()
                                .any(|key| keys.contains(key)),
                            "{} {}",
                            form.name,
                            field.name
                        );
                        *source
                    }
                    _ => continue,
                };
                suggestions(&store, company, source).unwrap();
            }
        }
    }

    #[test]
    fn a_form_can_be_tried_before_it_is_saved() {
        let mut store = Store::memory().unwrap();
        let company = store.create_company("Forms").unwrap();
        let path = std::env::temp_dir().join(format!("balance-forms-{}.db", std::process::id()));
        let values = json!({"name": "Rent", "under": "Indirect Expenses"});
        let mut submit = |values: &Value, rehearsal| {
            submit(
                &mut store,
                &path,
                company,
                "ledger create",
                values.as_object().unwrap(),
                rehearsal,
            )
        };
        assert!(submit(&values, true).is_ok());
        assert!(submit(&values, false).is_ok());
        assert!(submit(&values, false).is_err());
        let error = submit(&json!({"name": "Tea"}), false).err().unwrap();
        assert!(!error.to_string().contains("--"));
        let _ = std::fs::remove_file(path.with_extension("db.lock"));
    }
}
