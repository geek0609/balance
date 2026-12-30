//! Voucher classes: usual options of an entry under a name.
use super::{
    arg, commands, done, gather, lookup::pick, views::words, Command, Context, Kind, Kind::*,
    Output,
};
use crate::{
    tables::{ColumnKind as Column, ReportTable},
    Error, Result,
};
use serde_json::{Map, Value};

const CLASS: super::Arg = arg("class", Name, "Voucher class").must().bare();

pub(super) const COMMANDS: &[Command] = &[
    Command {
        name: "voucher-class save",
        about: "Keep the usual options of an entry under a name, to use them with --class",
        writes: true,
        args: &[
            arg("name", Text, "Name. A class that has it is replaced")
                .must()
                .bare(),
            arg(
                "for",
                Choice(&["invoice", "voucher"]),
                "invoice create or voucher post",
            )
            .must(),
            arg(
                "options",
                Text,
                "Such as --ledger \"Export sales\" --charge Freight=500 --round-off \"Round off\"",
            )
            .must(),
        ],
        run: |c| {
            let company = c.company()?;
            let command = match c.text("for") {
                "invoice" => "invoice create",
                _ => "voucher post",
            };
            let options = c.text("options").to_owned();
            read(command, &options)?;
            let name = c.text("name").to_owned();
            let id = c
                .store
                .save_voucher_class(company, &name, command, &options)?;
            done(id, format!("Class {name} saved"))
        },
    },
    Command {
        name: "voucher-class list",
        about: "Voucher classes and what they fill in",
        writes: false,
        args: &[],
        run: |c| {
            let company = c.company()?;
            let mut table = ReportTable::new(
                "Voucher classes",
                &c.store.company_name(company)?,
                "",
                &[
                    ("Name", Column::Text),
                    ("For", Column::Text),
                    ("Options", Column::Text),
                ],
            );
            for class in c.store.voucher_classes(company)? {
                table.push(vec![
                    class.name.into(),
                    class.command.into(),
                    class.options.into(),
                ]);
            }
            Ok(Output::Table(table))
        },
    },
    Command {
        name: "voucher-class delete",
        about: "Delete a voucher class. Entries made with it stay",
        writes: true,
        args: &[CLASS],
        run: |c| {
            let company = c.company()?;
            let list: Vec<_> = c
                .store
                .voucher_classes(company)?
                .into_iter()
                .map(|class| (class.id, class.name))
                .collect();
            let id = pick("voucher class", c.text("class"), &list)?;
            c.store.delete_voucher_class(company, id)?;
            done(id, "Class deleted")
        },
    },
];

/// The options of a class by name. They need not be complete.
fn read(command: &str, options: &str) -> Result<Map<String, Value>> {
    let command = commands()
        .find(|known| known.name == command)
        .ok_or_else(|| Error::Validation(format!("There is no command {command}")))?;
    let values =
        gather(command, &words(options)?).map_err(|failure| Error::Validation(failure.message))?;
    for name in values.keys() {
        let file = command
            .args
            .iter()
            .any(|a| a.name == name && a.kind == Kind::File);
        if file || matches!(name.as_str(), "class" | "number" | "date") {
            return Err(Error::Validation(format!("A class cannot keep --{name}")));
        }
    }
    Ok(values)
}

/// Fill in what the class named with --class has and the entry leaves out.
pub(super) fn fill(c: &mut Context<'_>, company: i64, command: &str) -> Result<()> {
    let Some(name) = c.optional("class").map(str::to_owned) else {
        return Ok(());
    };
    let classes: Vec<_> = c
        .store
        .voucher_classes(company)?
        .into_iter()
        .filter(|class| class.command == command)
        .collect();
    let list: Vec<_> = classes
        .iter()
        .map(|class| (class.id, class.name.clone()))
        .collect();
    let id = pick("voucher class", &name, &list)?;
    let options = classes
        .into_iter()
        .find(|class| class.id == id)
        .map(|class| class.options)
        .unwrap_or_default();
    for (name, value) in read(command, &options)? {
        // A percentage of a voucher class goes with the amounts of the entry.
        if command == "voucher post" && matches!(name.as_str(), "debit" | "credit") {
            if let (Some(Value::Array(own)), Value::Array(kept)) = (c.values.get_mut(&name), &value)
            {
                own.extend(
                    kept.iter()
                        .filter(|one| one.as_str().is_some_and(|text| text.trim().ends_with('%')))
                        .cloned(),
                );
                continue;
            }
        }
        c.values.entry(name).or_insert(value);
    }
    Ok(())
}
