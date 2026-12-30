//! Moving companies from Tally.
use super::{arg, lookup::pick, read_input, Arg, Command, Context, Kind::*, Output, FROM, TO};
use crate::{
    migration::{MigrationOptions, Target},
    tables::{ColumnKind as Column, ReportTable, RowStyle},
    tally_export::import_envelope,
    tally_link::{TallyCompany, TallyLink},
    Error, Result, TallyData,
};
use serde_json::json;

const HOST: Arg = arg(
    "host",
    Text,
    "Computer running Tally. Defaults to localhost",
);
const PORT: Arg = arg("port", Number, "Tally's port. Defaults to 9000");
const RUN: Arg = arg("run", Number, "Migration id. Defaults to the latest").bare();

pub(super) const COMMANDS: &[Command] = &[
    Command {
        name: "tally companies",
        about: "List the companies open in a running Tally",
        writes: false,
        args: &[HOST, PORT],
        run: |c| {
            let mut table = ReportTable::new(
                "Companies open in Tally",
                "",
                "",
                &[
                    ("Name", Column::Text),
                    ("Books from", Column::Date),
                    ("Last voucher", Column::Date),
                ],
            );
            for company in link(c)?.companies()? {
                table.push(vec![
                    company.name.into(),
                    company.books_from.into(),
                    company.last_voucher.into(),
                ]);
            }
            Ok(Output::Table(table))
        },
    },
    Command {
        name: "tally migrate",
        about:
            "Copy a company from Tally, live or from exported XML files, and check every balance",
        writes: true,
        args: &[
            arg(
                "from-company",
                Text,
                "Name in Tally. Defaults to the only open one",
            ),
            arg("file", File, "Exported XML file, instead of a live copy").many(),
            arg("into", Name, "Existing company to add to"),
            arg(
                "name",
                Text,
                "Name for the new company. Defaults to the name in Tally",
            ),
            arg(
                "books-from",
                Date,
                "First day of the books. Defaults to the day in Tally",
            ),
            arg("to", Date, "Last voucher date to copy. Defaults to today"),
            HOST,
            PORT,
        ],
        run: migrate,
    },
    Command {
        name: "tally export",
        about: "Write masters and vouchers as XML files that Tally imports, to keep both in step or to go back",
        writes: true,
        args: &[
            arg("folder", Text, "Folder for Masters.xml and Transactions.xml. Existing files with these names are replaced").must().bare(),
            FROM,
            TO,
            arg("all", Flag, "Also what came from Tally, for a new company there"),
        ],
        run: |c| {
            let company = c.company()?;
            let period = c.period(company)?;
            let folder = std::path::PathBuf::from(c.text("folder"));
            let books = c
                .store
                .tally_books(company, &period.from, &period.to, c.flag("all"))?;
            let failed = |e: std::io::Error| {
                Error::Validation(format!("Cannot write to {}: {e}", folder.display()))
            };
            std::fs::create_dir_all(&folder).map_err(failed)?;
            for (name, report, records) in [
                ("Masters.xml", "All Masters", &books.masters),
                ("Transactions.xml", "Vouchers", &books.vouchers),
            ] {
                // UTF-16 keeps the rupee sign and Indian language names intact.
                let mut bytes = vec![0xff, 0xfe];
                bytes.extend(
                    import_envelope(report, "", records)
                        .encode_utf16()
                        .flat_map(u16::to_le_bytes),
                );
                std::fs::write(folder.join(name), bytes).map_err(failed)?;
            }
            Ok(Output::Value(json!({
                "folder": folder.display().to_string(),
                "masters": books.masters.len(),
                "vouchers": books.vouchers.len(),
                "notes": books.notes,
                "next": "In Tally, import Masters.xml under Import, Masters, and then Transactions.xml under Import, Transactions.",
            })))
        },
    },
    Command {
        name: "tally send",
        about: "Put vouchers entered here, and the masters they need, into the company open in Tally. Changed vouchers replace the ones sent before",
        writes: true,
        args: &[
            arg("to-company", Text, "Name in Tally. Defaults to the only open one"),
            FROM,
            TO,
            arg("check", Flag, "Only list what would be sent"),
            HOST,
            PORT,
        ],
        run: send,
    },
    Command {
        name: "tally runs",
        about: "List migrations done so far",
        writes: false,
        args: &[],
        run: |c| {
            let companies = c.store.companies()?;
            let mut table = ReportTable::new(
                "Migrations",
                "",
                "",
                &[
                    ("Finished UTC", Column::Text),
                    ("Company", Column::Text),
                    ("Source", Column::Text),
                ],
            );
            for run in c.store.migration_runs()? {
                let company = companies.iter().find(|x| x.id == run.company);
                table.push_styled(
                    vec![
                        run.finished_at.into(),
                        company.map(|x| x.name.as_str()).into(),
                        run.source.into(),
                    ],
                    RowStyle::Normal,
                    0,
                    Some(run.id),
                );
            }
            Ok(Output::Table(table))
        },
    },
    Command {
        name: "tally summary",
        about: "Count the records found, copied and refused",
        writes: false,
        args: &[RUN],
        run: |c| {
            let run = latest(c)?;
            let mut table = ReportTable::new(
                "Migration summary",
                "",
                "",
                &[
                    ("Records", Column::Text),
                    ("Found", Column::Count),
                    ("Copied", Column::Count),
                    ("Already here", Column::Count),
                    ("Kept unposted", Column::Count),
                    ("Not copied", Column::Count),
                ],
            );
            for n in c.store.migration_counts(run)? {
                table.push(vec![
                    n.kind.into(),
                    n.found.into(),
                    n.added.into(),
                    n.present.into(),
                    n.retained.into(),
                    n.failed.into(),
                ]);
            }
            Ok(Output::Table(table))
        },
    },
    Command {
        name: "tally checks",
        about: "Compare every closing balance with Tally",
        writes: false,
        args: &[RUN, arg("all", Flag, "Include balances that agree")],
        run: |c| {
            let run = latest(c)?;
            let mut table = ReportTable::new(
                "Balance check",
                "",
                "",
                &[
                    ("Kind", Column::Text),
                    ("Name", Column::Text),
                    ("Tally", Column::Text),
                    ("Balance", Column::Text),
                    ("Agrees", Column::Text),
                ],
            );
            let checks = c.store.migration_checks(run)?;
            let agree = checks.iter().filter(|x| x.tally == x.books).count();
            for check in &checks {
                if check.tally == check.books && !c.flag("all") {
                    continue;
                }
                let show = |value: i64| {
                    if check.kind != "Stock" {
                        crate::format_amount(value)
                    } else {
                        crate::format_quantity(value.into())
                    }
                };
                table.push(vec![
                    check.kind.as_str().into(),
                    check.name.as_str().into(),
                    show(check.tally).into(),
                    show(check.books).into(),
                    if check.tally == check.books {
                        "yes"
                    } else {
                        "no"
                    }
                    .into(),
                ]);
            }
            table
                .notes
                .push(format!("{agree} of {} balances agree.", checks.len()));
            Ok(Output::Table(table))
        },
    },
    Command {
        name: "tally exceptions",
        about: "List records that were not copied or need attention",
        writes: false,
        args: &[RUN],
        run: |c| {
            let run = latest(c)?;
            let mut table = ReportTable::new(
                "Migration exceptions",
                "",
                "",
                &[
                    ("Status", Column::Text),
                    ("Record", Column::Text),
                    ("Date", Column::Date),
                    ("Reason", Column::Text),
                ],
            );
            for e in c.store.migration_exceptions(run)? {
                table.push_styled(
                    vec![
                        if e.resolved {
                            "Dealt with".into()
                        } else {
                            e.severity.into()
                        },
                        e.name.into(),
                        e.date.into(),
                        e.reason.into(),
                    ],
                    RowStyle::Normal,
                    0,
                    Some(e.id),
                );
            }
            Ok(Output::Table(table))
        },
    },
];

fn link(c: &Context<'_>) -> Result<TallyLink> {
    let mut link = TallyLink::default();
    if let Some(host) = c.optional("host") {
        link.host = host.to_owned();
    }
    if let Some(port) = c.number("port")? {
        link.port = u16::try_from(port)
            .map_err(|_| Error::Validation("The port must be between 1 and 65535".into()))?;
    }
    Ok(link)
}

/// The company to work with among those open in Tally.
fn open_company(link: &TallyLink, wanted: Option<&str>, option: &str) -> Result<TallyCompany> {
    let mut open = link.companies()?;
    match wanted {
        Some(wanted) => {
            let list: Vec<_> = open
                .iter()
                .enumerate()
                .map(|(index, company)| (index as i64, company.name.clone()))
                .collect();
            let index = pick("company open in Tally", wanted, &list)? as usize;
            Ok(open.swap_remove(index))
        }
        None if open.len() == 1 => Ok(open.remove(0)),
        None if open.is_empty() => Err(Error::Validation(
            "Tally answered, but no company is open in it".into(),
        )),
        None => Err(Error::Validation(format!(
            "Choose a company with --{option}: {}",
            open.iter()
                .map(|x| x.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ))),
    }
}

fn send(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    let period = c.period(company)?;
    let link = link(c)?;
    let there = open_company(&link, c.optional("to-company"), "to-company")?.name;
    let books = c
        .store
        .tally_books(company, &period.from, &period.to, false)?;
    let names = link.master_names(&there)?;
    if !names.iter().any(|(kind, _)| kind == "Group") {
        return Err(Error::Validation(format!(
            "Tally did not list the masters of {there}, so nothing was sent"
        )));
    }
    let masters: Vec<_> = books
        .masters
        .iter()
        .filter(|master| {
            !names.contains(&(master.kind.to_owned(), master.name.trim().to_lowercase()))
        })
        .collect();
    let mut vouchers = Vec::new();
    for voucher in &books.vouchers {
        if !c.store.sent_to_tally(company, voucher)? {
            vouchers.push(voucher);
        }
    }
    let mut table = ReportTable::new(
        if c.flag("check") {
            "To be sent to Tally"
        } else {
            "Sent to Tally"
        },
        &c.store.company_name(company)?,
        &format!("Into {there}, {}", period.label()),
        &[
            ("Date", Column::Date),
            ("Record", Column::Text),
            ("Result", Column::Text),
        ],
    );
    let mut refused = 0;
    let total = masters.len() + vouchers.len();
    for (index, record) in masters.iter().chain(&vouchers).enumerate() {
        let master = record.date.is_empty();
        let result = if c.flag("check") {
            "Waiting".to_owned()
        } else {
            let report = if master { "All Masters" } else { "Vouchers" };
            match link.send(&there, report, &[*record])? {
                Ok(_) => {
                    if !master {
                        c.store.mark_sent_to_tally(company, record)?;
                    }
                    "Sent".to_owned()
                }
                Err(reason) => {
                    refused += 1;
                    format!("Refused: {reason}")
                }
            }
        };
        if index % 50 == 49 {
            c.progress(&format!("{} of {total}", index + 1));
        }
        let label = if master {
            format!("{} {}", record.kind, record.name)
        } else {
            record.name.clone()
        };
        table.push(vec![
            record.date.as_str().into(),
            label.into(),
            result.into(),
        ]);
    }
    table.notes.extend(books.notes);
    if total == 0 {
        table.notes.push("Tally has everything already.".into());
    } else if refused > 0 {
        table.notes.push(format!(
            "Tally refused {refused} of {total}. Correct them and send again; the rest is not sent twice."
        ));
    }
    Ok(Output::Table(table))
}

fn latest(c: &Context<'_>) -> Result<i64> {
    let runs = c.store.migration_runs()?;
    match c.number("run")? {
        Some(id) if runs.iter().any(|run| run.id == id) => Ok(id),
        Some(id) => Err(Error::Validation(format!("There is no migration {id}"))),
        None => runs
            .iter()
            .map(|run| run.id)
            .max()
            .ok_or_else(|| Error::Validation("Nothing has been migrated yet".into())),
    }
}

fn migrate(c: &mut Context<'_>) -> Result<Output> {
    let books_from = c.date("books-from")?;
    let mut data = TallyData::default();
    let (source, name, books_from) = if c.list("file").is_empty() {
        let link = link(c)?;
        let company = open_company(&link, c.optional("from-company"), "from-company")?;
        let from = books_from
            .or_else(|| company.books_from.clone())
            .ok_or_else(|| Error::Validation("Enter --books-from".into()))?;
        let to = c.date_or_today("to")?;
        data = link.read_company(&company.name, &from, &to, &mut |text, _| {
            c.progress(text);
            true
        })?;
        (
            format!("{} on {}:{}", company.name, link.host, link.port),
            company.name.clone(),
            Some(from),
        )
    } else {
        let mut names = Vec::new();
        for file in c.list("file") {
            let path = file.as_str().unwrap_or_default();
            data.read(&read_input(path)?)
                .map_err(|e| Error::Validation(format!("{path}: {e}")))?;
            names.push(path.rsplit(['/', '\\']).next().unwrap_or(path).to_owned());
        }
        let name = data.company.name.clone();
        (names.join(", "), name, books_from)
    };
    let target = if c.optional("into").is_some() {
        let list: Vec<_> = c
            .store
            .companies()?
            .into_iter()
            .map(|x| (x.id, x.name))
            .collect();
        Target::Existing(pick("company", c.text("into"), &list)?)
    } else {
        let name = c.optional("name").unwrap_or(&name).to_owned();
        if name.is_empty() {
            return Err(Error::Validation(
                "The files do not name the company. Use --name".into(),
            ));
        }
        Target::New(name)
    };
    let options = MigrationOptions {
        target,
        books_from,
        source,
    };
    let show = c.progress;
    let run = c.store.migrate_from_tally(&data, &options, &mut |p| {
        if show {
            eprint!("\r{:<70}", format!("{} {} of {}", p.stage, p.done, p.total));
        }
        true
    })?;
    if show {
        eprintln!();
    }
    let counts = c.store.migration_counts(run)?;
    let checks = c.store.migration_checks(run)?;
    let differ = checks.iter().filter(|x| x.tally != x.books).count();
    let failed: usize = counts.iter().map(|n| n.failed).sum();
    let listed = c.store.migration_exceptions(run)?.len();
    Ok(Output::Value(json!({
        "id": run,
        "message": if checks.is_empty() && failed == 0 {
            "Copied, but the files hold no closing balances, so nothing was compared. See tally exceptions".to_owned()
        } else if differ + failed == 0 && listed > 0 {
            format!("Copied and every balance agrees, but {listed} things need a look. See tally exceptions")
        } else if differ + failed == 0 {
            "Copied. Every record and balance agrees".to_owned()
        } else {
            format!("Copied with {failed} records refused and {differ} balances different. See tally exceptions and tally checks")
        },
        "copied": counts.iter().map(|n| n.added).sum::<usize>(),
        "already_here": counts.iter().map(|n| n.present).sum::<usize>(),
        "kept_unposted": counts.iter().map(|n| n.retained).sum::<usize>(),
        "refused": failed,
        "to_look_at": listed,
        "balances_checked": checks.len(),
        "balances_different": differ,
    })))
}
