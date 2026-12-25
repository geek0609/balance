//! Reports saved with their options under a name.
use super::{
    arg, check, done, find, lookup::pick, parse, remote::allowed, take_globals, Command, Context,
    Globals, Kind, Kind::*, Output, AS_OF, FROM, TO,
};
use crate::{
    tables::{ColumnKind as Column, ReportTable, Shape},
    Error, Result,
};
use serde_json::{json, Map, Value};

const VIEW: super::Arg = arg("name", Name, "Saved view").must().bare();

pub(super) const COMMANDS: &[Command] = &[
    Command {
        name: "view save",
        about: "Keep a report with its options under a name. Leave the dates out to get the current year each time",
        writes: true,
        args: &[
            arg("name", Text, "Name. A view that has it is replaced").must().bare(),
            arg("report", Text, "The command, such as report day-book --type Sales --where \"Amount > 50000\" --sort -Amount").must(),
        ],
        run: |c| {
            let company = c.company()?;
            let line = c.text("report").to_owned();
            read(&line, c.remote)?;
            let name = c.text("name").to_owned();
            let id = c.store.save_view(company, &name, &line)?;
            done(id, format!("View {name} saved"))
        },
    },
    Command {
        name: "view list",
        about: "Saved views",
        writes: false,
        args: &[],
        run: |c| {
            let company = c.company()?;
            let mut table = ReportTable::new(
                "Saved views",
                &c.store.company_name(company)?,
                "",
                &[("Name", Column::Text), ("Report", Column::Text)],
            );
            for view in c.store.saved_views(company)? {
                table.push(vec![view.name.into(), view.line.into()]);
            }
            Ok(Output::Table(table))
        },
    },
    Command {
        name: "view run",
        about: "Show a saved view, for other dates when they are given",
        writes: false,
        args: &[VIEW, FROM, TO, AS_OF],
        run: |c| {
            let company = c.company()?;
            let id = view(c, company)?;
            let views = c.store.saved_views(company)?;
            let line = views
                .into_iter()
                .find(|view| view.id == id)
                .map(|view| view.line)
                .unwrap_or_default();
            let (command, mut values, shape) = read(&line, c.remote)?;
            for name in ["from", "to", "as-of"] {
                let Some(date) = c.date(name)? else { continue };
                if !command.args.iter().any(|a| a.name == name) {
                    return Err(Error::Validation(format!(
                        "This view has no --{name} date"
                    )));
                }
                values.insert(name.into(), json!(date));
            }
            let mut inner = Context::new(c.store, c.database, Some(format!("#{company}")), values);
            inner.remote = c.remote;
            let mut output = (command.run)(&mut inner)?;
            if !shape.is_empty() {
                let Output::Table(table) = &mut output else {
                    return Err(Error::Validation("This report has no rows to choose".into()));
                };
                table.shape(&shape)?;
            }
            Ok(output)
        },
    },
    Command {
        name: "view delete",
        about: "Delete a saved view",
        writes: true,
        args: &[VIEW],
        run: |c| {
            let company = c.company()?;
            let id = view(c, company)?;
            c.store.delete_view(company, id)?;
            done(id, "View deleted")
        },
    },
];

fn view(c: &Context<'_>, company: i64) -> Result<i64> {
    let views: Vec<_> = c
        .store
        .saved_views(company)?
        .into_iter()
        .map(|view| (view.id, view.name))
        .collect();
    pick("view", c.text("name"), &views)
}

/// Words as in a shell, with either kind of quotes.
pub(super) fn words(line: &str) -> Result<Vec<String>> {
    let mut all = Vec::new();
    let mut word: Option<String> = None;
    let mut quote = None;
    for c in line.chars() {
        match quote {
            Some(end) if c == end => quote = None,
            Some(_) => word.get_or_insert_default().push(c),
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            None if c.is_whitespace() => all.extend(word.take()),
            None => word.get_or_insert_default().push(c),
        }
    }
    if quote.is_some() {
        return Err(Error::Validation("A quote is not closed".into()));
    }
    all.extend(word);
    Ok(all)
}

/// The command of a view, which may only read the books.
fn read(line: &str, remote: bool) -> Result<(&'static Command, Map<String, Value>, Shape)> {
    let plain = |failure: super::Failure| Error::Validation(failure.message);
    let mut globals = Globals::default();
    let rest = take_globals(&words(line)?, &mut globals).map_err(plain)?;
    let shape = std::mem::take(&mut globals.shape);
    if globals != Globals::default() {
        return Err(Error::Validation(
            "Of the options for every command, a view keeps only --where, --sort and --columns. Give the others when it is run".into(),
        ));
    }
    let names: Vec<&str> = rest.iter().map(String::as_str).collect();
    let (command, used) = find(&names)
        .ok_or_else(|| Error::Validation(format!("There is no command in \"{line}\"")))?;
    let group = command.name.split(' ').next().unwrap_or_default();
    if command.writes
        || matches!(group, "view" | "serve" | "mcp" | "database" | "tally")
        || command.args.iter().any(|a| a.kind == Kind::File)
    {
        return Err(Error::Validation(format!(
            "\"{}\" cannot be a view. Use a report or list",
            command.name
        )));
    }
    if remote {
        allowed(command).map_err(plain)?;
    }
    let values = parse(command, &rest[used..]).map_err(plain)?;
    check(command, &values).map_err(plain)?;
    Ok((command, values, shape))
}
