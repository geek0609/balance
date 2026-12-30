//! Bank reconciliation, budgets, cost centres, payroll and the
//! other routines of an accounts office.
use super::{
    amount, arg, done, field, fields, lookup::pick, pair, read_input, Arg, Command, Context,
    Kind::*, Output, AS_OF, FROM, TO,
};
use crate::{
    budgets::{BudgetDraft, BudgetTarget, GroupTarget},
    costs::CostShare,
    format_amount, format_quantity,
    manufacturing::{ByProduct, ComponentDraft, MaterialDraft, ProductionDraft, StockBucket},
    parse_quantity,
    payroll::{EmployeeDraft, PayAmount, PayHeadDraft, PayHeadKind, PayrollDraft},
    payroll_payments::PayrollPaymentDraft,
    payroll_returns::HeadUse,
    pricing::PriceLevel,
    reorder::ReorderRule,
    salaries::{parse_days, Pay, Rounding, SalaryLine, LEGAL_CEILING},
    stock_counts::{CountLine, StockCountDraft},
    supplier_dues::Enterprise,
    tables::{Cell, ColumnKind as Column, ReportTable, RowStyle},
    tds::Challan,
    terms::LedgerTerms,
    Error, Result, VoucherKind,
};
use serde_json::json;
use std::collections::HashMap;

const BANK: Arg = arg("bank", Name, "Bank ledger").must().bare();
const DATE: Arg = arg("date", Date, "Defaults to today");
const REASON: Arg = arg("reason", Text, "Reason").must();
const NUMBER: Arg = arg("number", Text, "Voucher number. Defaults to the next one");
const NAME: Arg = arg("name", Text, "Name").must().bare();
const MONTH: Arg = arg("month", Text, "Month such as 2026-04").must().bare();
const EMPLOYEE: Arg = arg("employee", Name, "Employee code or name").must();

pub(super) const COMMANDS: &[Command] = &[
    Command {
        name: "bank import",
        about: "Import a CSV, Excel or PDF statement of a bank, or a scan of one, and match it with the books",
        writes: true,
        args: &[
            BANK,
            arg("file", File, "CSV, Excel or PDF statement, or a PNG, JPEG or TIFF picture of it").must(),
            arg("pdf-password", Secret, "Password of a PDF statement"),
            arg("no-match", Flag, "Only import"),
        ],
        run: |c| {
            let company = c.company()?;
            let bank = c.ledger(company, "bank")?;
            let mut bytes = read_input(c.text("file"))?;
            let mut scanned = None;
            if crate::pdf::is_pdf(&bytes) || crate::pdf::is_picture(&bytes) {
                let read = crate::pdf::statement(&bytes, c.given_exactly("pdf-password").unwrap_or_default())?;
                (bytes, scanned) = (read.csv, read.scanned);
            }
            let result = c.store.import_statement(company, bank, &bytes)?;
            let (matched, left) = if c.flag("no-match") {
                (0, Vec::new())
            } else {
                c.store.match_statement(company, bank, "9999-12-31")?
            };
            let mut answer = json!({
                "message": format!("{} lines added, {matched} matched", result.added),
                "added": result.added,
                "already_there": result.already_there,
                "matched": matched,
                "unmatched": with_ledgers(c, company, bank, &left)?, }); if let Some(note) = scanned {
                answer["warning"] = note.into();
            }
            Ok(Output::Value(answer))
        },
    },
    Command {
        name: "bank match",
        about: "Match imported statement lines with vouchers. Name one line and one voucher to match them by hand",
        writes: true,
        args: &[
            BANK,
            arg("statement", Number, "Statement line id"),
            arg("voucher", Number, "Voucher id"),
            AS_OF,
        ],
        run: |c| {
            let company = c.company()?;
            let bank = c.ledger(company, "bank")?;
            match (c.number("statement")?, c.number("voucher")?) {
                (Some(line), Some(voucher)) => {
                    let as_of = "9999-12-31";
                    let amount = c
                        .store
                        .bank_statement_entries(company, bank, as_of)?
                        .into_iter()
                        .find(|entry| entry.id == line)
                        .map(|entry| entry.amount);
                    let posting = c
                        .store
                        .bank_report(company, bank, as_of)?
                        .entries
                        .into_iter()
                        .find(|e| e.voucher_id == voucher && Some(e.amount) == amount)
                        .ok_or_else(|| {
                            Error::Validation(
                                "The voucher has no line on this bank with the statement's amount".into(),
                            )
                        })?;
                    c.store.match_bank_statement(company, bank, line, posting.posting_id, "Matched by hand")?;
                    done(line, "Matched")
                }
                (None, None) => {
                    let as_of = c.date_or_today("as-of")?;
                    let (matched, left) = c.store.match_statement(company, bank, &as_of)?;
                    Ok(Output::Value(json!({
                        "message": format!("{matched} matched, {} left", left.len()),
                        "matched": matched, "unmatched": with_ledgers(c, company, bank, &left)?, })))
                }
                _ => Err(Error::Validation("Give both --statement and --voucher, or neither".into())),
            }
        },
    },
    Command {
        name: "bank unmatch",
        about: "Undo the match of a statement line",
        writes: true,
        args: &[BANK, arg("statement", Number, "Statement line id").must(), REASON],
        run: |c| {
            let company = c.company()?;
            let bank = c.ledger(company, "bank")?;
            let line = c.number("statement")?.unwrap_or(0);
            let reason = c.text("reason").to_owned();
            c.store.unmatch_bank_statement(company, bank, line, &reason)?;
            done(line, "Match removed")
        },
    },
    Command {
        name: "bank enter",
        about: "Post the voucher a statement line is missing, such as bank charges, and match it",
        writes: true,
        args: &[
            BANK,
            arg("statement", Number, "Statement line id").must(),
            arg("ledger", Name, "The other ledger. Money of a customer or supplier that no bill takes stays on account").must(),
            arg("bill", Text, "Bill number=amount that the money settles").many(),
            arg("oldest", Flag, "Settle the oldest bills of the party"),
            NUMBER,
            arg("narration", Text, "Defaults to the statement's description"),
        ],
        run: |c| {
            let company = c.company()?;
            let bank = c.ledger(company, "bank")?;
            let other = c.ledger(company, "ledger")?;
            let line = c.number("statement")?.unwrap_or(0);
            let number = c.optional("number").map(str::to_owned);
            let narration = c.text("narration").to_owned();
            if let Some(id) = super::assist::enter_for_party(c, company, bank, line, other)? {
                return done(id, "Voucher posted and matched");
            }
            let id = c.store.enter_statement_line(
                company, bank, line, other, number.as_deref(), &narration,
            )?;
            done(id, "Voucher posted and matched")
        },
    },
    Command {
        name: "bank clear",
        about: "Set the date a voucher cleared at the bank, without a statement",
        writes: true,
        args: &[
            BANK,
            arg("voucher", Number, "Voucher id").must(),
            arg("date", Date, "Clearing date. Leave out to mark it as not cleared"),
            arg("reason", Text, "Reason"),
        ],
        run: |c| {
            let company = c.company()?;
            let bank = c.ledger(company, "bank")?;
            let voucher = c.number("voucher")?.unwrap_or(0);
            let date = c.date("date")?;
            let reason = c.optional("reason").unwrap_or("Bank reconciliation").to_owned();
            let postings: Vec<i64> = c
                .store
                .bank_report(company, bank, "9999-12-31")?
                .entries
                .into_iter()
                .filter(|e| e.voucher_id == voucher)
                .map(|e| e.posting_id)
                .collect();
            if postings.is_empty() {
                return Err(Error::Validation("The voucher does not use this bank".into()));
            }
            for posting in postings {
                c.store.set_bank_clearance(company, bank, posting, date.as_deref(), &reason)?;
            }
            done(voucher, if date.is_some() { "Marked as cleared" } else { "Marked as not cleared" })
        },
    },
    Command {
        name: "bank reconcile",
        about: "Bank reconciliation statement with the entries that have not cleared",
        writes: false,
        args: &[BANK, AS_OF],
        run: bank_reconcile,
    },
    Command {
        name: "bank lines",
        about: "Imported statement lines and whether they are matched",
        writes: false,
        args: &[BANK, AS_OF, arg("open", Flag, "Only lines that are not matched")],
        run: |c| {
            let company = c.company()?;
            let bank = c.ledger(company, "bank")?;
            let as_of = c.date_or_today("as-of")?;
            let mut table = new_table(c, company, "Bank statement", &[
                ("Id", Column::Count),
                ("Date", Column::Date),
                ("Description", Column::Text),
                ("Amount", Column::Money),
                ("Matched", Column::Text),
            ])?;
            for line in c.store.bank_statement_entries(company, bank, &as_of)? {
                if c.flag("open") && line.matched_posting.is_some() {
                    continue;
                }
                table.push(vec![
                    line.id.into(),
                    line.date.into(),
                    line.description.into(),
                    line.amount.into(),
                    if line.matched_posting.is_some() { "Yes" } else { "No" }.into(),
                ]);
            }
            Ok(Output::Table(table))
        },
    },
    Command {
        name: "budget create",
        about: "Set planned amounts for ledgers and groups. The same name again makes a new version",
        writes: true,
        args: &[
            NAME,
            arg("from", Date, "First day").must(),
            arg("to", Date, "Last day").must(),
            arg("target", Text, "Ledger=amount").many(),
            arg("group", Text, "Account group=amount, for everything under it").many(),
            arg("centre", Name, "Cost centre"),
            arg("reason", Text, "Why this version was made"),
        ],
        run: |c| {
            let company = c.company()?;
            let mut targets = Vec::new();
            for entry in c.list("target") {
                let (ledger, value) = pair(entry)?;
                targets.push(BudgetTarget {
                    ledger_id: c.ledger_named(company, &ledger)?,
                    amount: amount(&value)?,
                });
            }
            let known: Vec<_> = c
                .store
                .account_groups(company)?
                .into_iter()
                .map(|g| (g.id, g.name))
                .collect();
            let mut groups = Vec::new();
            for entry in c.list("group") {
                let (group, value) = pair(entry)?;
                groups.push(GroupTarget {
                    group_id: pick("account group", &group, &known)?,
                    amount: amount(&value)?,
                });
            }
            let draft = BudgetDraft {
                name: c.text("name").to_owned(),
                start_date: c.date_or_today("from")?,
                end_date: c.date_or_today("to")?,
                centre_id: c.optional("centre").map(|name| centre(c, company, name)).transpose()?,
                include_children: true,
                reason: c.optional("reason").unwrap_or("Budget").to_owned(),
                targets,
                groups,
            };
            let id = c.store.save_budget_version(company, &draft)?;
            done(id, format!("Budget {} saved", draft.name))
        },
    },
    Command {
        name: "budget report",
        about: "Planned against actual, with the difference",
        writes: false,
        args: &[
            arg("name", Name, "Budget. Defaults to the only one").bare(),
            arg("to", Date, "Last day to count. Planned amounts are then in proportion to the days passed"),
        ],
        run: budget_report,
    },
    Command {
        name: "centre create",
        about: "Create a cost centre",
        writes: true,
        args: &[
            NAME,
            arg("under", Name, "Parent cost centre"),
            arg("category", Text, "Cost category, such as Projects or Regions. Each category shares out an amount on its own"),
        ],
        run: |c| {
            let company = c.company()?;
            let parent = c.optional("under").map(|name| centre(c, company, name)).transpose()?;
            let name = c.text("name").to_owned();
            let category = c.optional("category").map(str::to_owned);
            let id = c.store.create_cost_centre_in(company, &name, parent, category.as_deref())?;
            done(id, format!("Cost centre {name} created"))
        },
    },
    Command {
        name: "centre allocate",
        about: "Share a voucher's income or expense line over cost centres",
        writes: true,
        args: &[
            arg("voucher", Number, "Voucher id").must().bare(),
            arg("ledger", Name, "Income or expense ledger of the voucher").must(),
            arg("share", Text, "Cost centre=amount").must().many(),
            arg("reason", Text, "Reason"),
        ],
        run: |c| {
            let company = c.company()?;
            let voucher = c.number("voucher")?.unwrap_or(0);
            let ledger = c.ledger(company, "ledger")?;
            let posting = c
                .store
                .cost_postings(company, &voucher.to_string())?
                .into_iter()
                .find(|p| p.voucher_id == voucher && p.ledger_id == ledger)
                .ok_or_else(|| Error::Validation("The voucher has no income or expense line on this ledger".into()))?;
            let before = c.store.posting_cost_shares(company, posting.id)?;
            let mut shares = Vec::new();
            for entry in c.list("share") {
                let (name, value) = pair(entry)?;
                shares.push(CostShare { centre_id: centre(c, company, &name)?, amount: amount(&value)? });
            }
            let reason = c.optional("reason").unwrap_or("Allocated").to_owned();
            c.store.save_cost_shares(company, &posting, &before, &shares, &reason)?;
            done(voucher, "Cost centres saved")
        },
    },
    Command {
        name: "centre class",
        about: "Save a class that shares amounts over cost centres, such as Offices --share North=60 --share South=40",
        writes: true,
        args: &[
            arg("name", Text, "Name. A class that has it gets the new shares").must().bare(),
            arg("share", Text, "Cost centre=percent. Together 100").must().many(),
        ],
        run: |c| {
            let company = c.company()?;
            let mut shares = Vec::new();
            for entry in c.list("share") {
                let (name, percent) = pair(entry)?;
                shares.push((centre(c, company, &name)?, crate::gst::parse_percent(&percent)?));
            }
            let name = c.text("name").to_owned();
            let id = c.store.save_cost_class(company, &name, &shares)?;
            done(id, format!("Class {name} saved"))
        },
    },
    Command {
        name: "centre classes",
        about: "Classes and their shares",
        writes: false,
        args: &[],
        run: |c| {
            let company = c.company()?;
            let mut table = ReportTable::new(
                "Cost centre classes",
                &c.store.company_name(company)?,
                "",
                &[("Name", Column::Text), ("Cost centre", Column::Text), ("Share", Column::Percent)],
            );
            for class in c.store.cost_classes(company)? {
                for (_, centre, percent) in class.shares {
                    table.push(vec![class.name.clone().into(), centre.into(), percent.into()]);
                }
            }
            Ok(Output::Table(table))
        },
    },
    Command {
        name: "centre apply",
        about: "Share out all income and expense lines of a voucher by a class",
        writes: true,
        args: &[
            arg("voucher", Number, "Voucher id").must().bare(),
            arg("class", Name, "Cost centre class").must(),
        ],
        run: |c| {
            let company = c.company()?;
            let class = cost_class(c, company, c.text("class"))?;
            let voucher = c.number("voucher")?.unwrap_or(0);
            let lines = c.store.apply_cost_class(company, voucher, class)?;
            done(voucher, format!("{lines} lines shared out"))
        },
    },
    Command {
        name: "centre delete-class",
        about: "Delete a class. What it shared out stays",
        writes: true,
        args: &[arg("class", Name, "Cost centre class").must().bare()],
        run: |c| {
            let company = c.company()?;
            let class = cost_class(c, company, c.text("class"))?;
            c.store.delete_cost_class(company, class)?;
            done(class, "Class deleted")
        },
    },
    Command {
        name: "centre report",
        about: "Income and expense by cost centre",
        writes: false,
        args: &[
            FROM,
            TO,
            arg("by", Choice(&["centre", "ledger", "month", "profit-loss"]), "Totals of each centre, its ledgers or months, or a profit and loss with a column for each centre. Defaults to centre"),
            arg("centre", Name, "One cost centre, with its ledgers"),
        ],
        run: centre_report,
    },
    Command {
        name: "employee create",
        about: "Create an employee",
        writes: true,
        args: &[
            NAME,
            arg("code", Text, "Employee code").must(),
            arg("payable", Name, "Salary payable ledger").must(),
            arg("department", Text, "Department"),
            arg("title", Text, "Job title"),
            arg("joined", Date, "First day"),
            arg("left", Date, "Last day"),
        ],
        run: |c| {
            let company = c.company()?;
            let draft = EmployeeDraft {
                code: c.text("code").to_owned(),
                name: c.text("name").to_owned(),
                department: c.text("department").to_owned(),
                title: c.text("title").to_owned(),
                start_date: c.date("joined")?,
                end_date: c.date("left")?,
                payable_ledger_id: c.ledger(company, "payable")?,
            };
            let id = c.store.create_employee(company, &draft)?;
            done(id, format!("Employee {} created", draft.name))
        },
    },
    Command {
        name: "employee list",
        about: "List employees",
        writes: false,
        args: &[],
        run: |c| {
            let company = c.company()?;
            let mut table = new_table(c, company, "Employees", &[
                ("Id", Column::Count),
                ("Code", Column::Text),
                ("Name", Column::Text),
                ("Department", Column::Text),
                ("Title", Column::Text),
                ("Joined", Column::Date),
                ("Left", Column::Date),
                ("Payable ledger", Column::Text),
            ])?;
            for e in c.store.employees(company)? {
                table.push(vec![
                    e.id.into(),
                    e.details.code.into(),
                    e.details.name.into(),
                    e.details.department.into(),
                    e.details.title.into(),
                    e.details.start_date.into(),
                    e.details.end_date.into(),
                    e.payable_ledger.into(),
                ]);
            }
            Ok(Output::Table(table))
        },
    },
    Command {
        name: "pay-head create",
        about: "Create an earning, deduction or employer contribution",
        writes: true,
        args: &[
            NAME,
            arg("kind", Choice(&["earning", "deduction", "employer"]), "Kind").must(),
            arg("ledger", Name, "Expense ledger, or the liability ledger of a deduction").must(),
            arg("liability", Name, "Liability ledger of an employer contribution"),
        ],
        run: |c| {
            let company = c.company()?;
            let draft = PayHeadDraft {
                kind: match c.text("kind") {
                    "earning" => PayHeadKind::Earning,
                    "deduction" => PayHeadKind::Deduction,
                    _ => PayHeadKind::EmployerContribution,
                },
                name: c.text("name").to_owned(),
                ledger_id: c.ledger(company, "ledger")?,
                liability_ledger_id: c.optional("liability").map(|name| c.ledger_named(company, name)).transpose()?,
            };
            let id = c.store.create_pay_head(company, &draft)?;
            done(id, format!("Pay head {} created", draft.name))
        },
    },
    Command {
        name: "salary set",
        about: "Set what an employee is paid every month from a date",
        writes: true,
        args: &[
            EMPLOYEE.bare(),
            arg("from", Date, "First day it applies").must(),
            arg("line", Fields, "Pay head; amount=20000; percent=12; slab=yes for its pay-head slabs; of=Basic+DA or gross; ceiling=legal for the provident fund limit, or an amount; less=another pay head to take off; only-to=21000; round=nearest, up or exact; per=Pieces for an amount for each one recorded with attendance work; month-has=208 with a percent for each hour, such as percent=200;of=Basic;per=Overtime;month-has=208").must().many(),
        ],
        run: salary_set,
    },
    Command {
        name: "salary show",
        about: "What an employee is paid every month",
        writes: false,
        args: &[EMPLOYEE.bare(), AS_OF],
        run: salary_show,
    },
    Command {
        name: "attendance set",
        about: "Record the days an employee is paid for in a month. Without it the whole month is paid",
        writes: true,
        args: &[
            EMPLOYEE.bare(),
            arg("month", Text, "Month such as 2026-04").must(),
            arg("days", Text, "Days paid, such as 27.5").must(),
            arg("out-of", Text, "Days a full month counts as. Defaults to its calendar days"),
        ],
        run: |c| {
            let company = c.company()?;
            let who = employee(c, company)?;
            let days = parse_days(c.text("days"))?;
            let of = c.optional("out-of").map(parse_days).transpose()?;
            let month = c.text("month").to_owned();
            c.store.set_attendance(company, who, &month, days, of)?;
            done(who, "Attendance saved")
        },
    },
    Command {
        name: "attendance work",
        about: "Record hours, pieces or other work of a month that pay depends on, such as overtime",
        writes: true,
        args: &[
            EMPLOYEE.bare(),
            arg("month", Text, "Month such as 2026-04").must(),
            arg("what", Text, "What is counted, such as Overtime or Pieces. The same word as per= in salary set").must(),
            arg("quantity", Text, "How many in the month, such as 12.5. 0 removes it").must(),
        ],
        run: |c| {
            let company = c.company()?;
            let who = employee(c, company)?;
            let quantity = parse_quantity(c.text("quantity"))?;
            let (month, what) = (c.text("month").to_owned(), c.text("what").to_owned());
            c.store.set_work(company, who, &month, &what, quantity)?;
            done(who, format!("{what} saved"))
        },
    },
    Command {
        name: "attendance list",
        about: "Days paid, hours and pieces of everyone in a month",
        writes: false,
        args: &[MONTH],
        run: |c| {
            let company = c.company()?;
            Ok(Output::Table(c.store.attendance_table(company, c.text("month"))?))
        },
    },
    Command {
        name: "leave type",
        about: "Add a type of leave, or change it: paid or unpaid, and the days allowed in a year from April",
        writes: true,
        args: &[
            arg("name", Text, "Such as Casual, Sick or Without pay").must().bare(),
            arg("pay", Choice(&["paid", "unpaid"]), "Unpaid leave is taken off the salary").must(),
            arg("yearly", Text, "Days allowed in a year, such as 12. Without it there is no limit"),
            arg("carry-forward", Text, "The most unused days that go on to the next year. Without it none do"),
            arg("pro-rata", Flag, "Allow those who join during a year only the part for the months from joining, to the nearest half day"),
        ],
        run: |c| {
            let company = c.company()?;
            let yearly = c.optional("yearly").map(parse_days).transpose()?;
            let carry = c.optional("carry-forward").map(parse_days).transpose()?.unwrap_or(0);
            let (name, paid) = (c.text("name").to_owned(), c.text("pay") == "paid");
            let id = c.store.save_leave_type(company, &name, paid, yearly, carry, c.flag("pro-rata"))?;
            done(id, format!("Leave {name} saved"))
        },
    },
    Command {
        name: "leave set",
        about: "Record the days of leave an employee took in a month. Unpaid leave lowers the salary",
        writes: true,
        args: &[
            EMPLOYEE.bare(),
            arg("month", Text, "Month such as 2026-04").must(),
            arg("type", Name, "Type of leave").must(),
            arg("days", Text, "Days in the month, such as 1.5. 0 removes them").must(),
        ],
        run: |c| {
            let company = c.company()?;
            let who = employee(c, company)?;
            let days = parse_days(c.text("days"))?;
            let types: Vec<_> = c
                .store
                .leave_types(company)?
                .into_iter()
                .map(|t| (t.id, t.name))
                .collect();
            let kind = pick("type of leave", c.text("type"), &types)?;
            let month = c.text("month").to_owned();
            c.store.set_leave(company, who, kind, &month, days)?;
            done(who, "Leave saved")
        },
    },
    Command {
        name: "leave balance",
        about: "Leave allowed, taken and left for every employee in the year from April",
        writes: false,
        args: &[AS_OF],
        run: |c| {
            let company = c.company()?;
            let day = c.date_or_today("as-of")?;
            Ok(Output::Table(c.store.leave_table(company, &day)?))
        },
    },
    Command {
        name: "payroll gratuity",
        about: "Gratuity that has built up for each employee, to pay on leaving or to provide for",
        writes: false,
        args: &[
            arg("as-of", Date, "Defaults to today"),
            arg("of", Text, "Pay heads it goes by, such as Basic+DA. Defaults to the ones called Basic, DA or Dearness"),
        ],
        run: |c| {
            let company = c.company()?;
            let on = c.date_or_today("as-of")?;
            let heads: Vec<_> = c
                .store
                .pay_heads(company)?
                .into_iter()
                .filter(|head| head.details.kind == PayHeadKind::Earning)
                .map(|head| (head.id, head.details.name))
                .collect();
            let chosen: Vec<i64> = match c.optional("of") {
                Some(names) => names
                    .split('+')
                    .map(|name| pick("pay head", name, &heads))
                    .collect::<Result<_>>()?,
                None => heads
                    .iter()
                    .filter(|(_, name)| {
                        let name = name.to_lowercase();
                        name.starts_with("basic") || name.starts_with("dearness") || name == "da"
                    })
                    .map(|(id, _)| *id)
                    .collect(),
            };
            if chosen.is_empty() {
                return Err(Error::Validation("Say which pay heads count, such as --of Basic+DA".into()));
            }
            Ok(Output::Table(c.store.gratuity_table(company, &on, &chosen)?))
        },
    },
    Command {
        name: "payroll run",
        about: "Work out and post a month's salaries for everyone who has not been paid for it",
        writes: true,
        args: &[
            arg("month", Text, "Month such as 2026-04").must().bare(),
            arg("employee", Name, "One employee only"),
            arg("date", Date, "Voucher date. Defaults to the last day of the month"),
            arg("income-tax", Flag, "Work out the income tax and deduct it. See payroll income-tax"),
        ],
        run: payroll_run,
    },
    Command {
        name: "employee details",
        about: "Numbers and bank account of an employee for returns and transfers. Options left out stay as they are",
        writes: true,
        args: &[
            EMPLOYEE.bare(),
            arg("uan", Text, "Universal account number of the provident fund"),
            arg("esi-number", Text, "Insurance number"),
            arg("pan", Text, "PAN"),
            arg("account", Text, "Bank account number"),
            arg("ifsc", Text, "IFSC of the branch"),
        ],
        run: |c| {
            let company = c.company()?;
            let id = employee(c, company)?;
            let mut details = c.store.employee_details(id)?;
            for (name, slot) in [
                ("uan", &mut details.uan),
                ("esi-number", &mut details.esi_number),
                ("pan", &mut details.pan),
                ("account", &mut details.account_number),
                ("ifsc", &mut details.ifsc),
            ] {
                if let Some(value) = c.given(name) {
                    *slot = value.to_owned();
                }
            }
            c.store.save_employee_details(company, id, &details)?;
            done(id, "Employee details saved")
        },
    },
    Command {
        name: "employee earlier-salary",
        about: "Record salary and tax of the year that are not in these books: from before they started, or from another employer",
        writes: true,
        args: &[
            EMPLOYEE.bare(),
            arg("year", Number, "Year in which the financial year starts, such as 2026").must(),
            arg("salary", Amount, "Gross salary paid").must(),
            arg("tax", Amount, "Income tax deducted from it"),
        ],
        run: |c| {
            let company = c.company()?;
            let id = employee(c, company)?;
            let year = i32::try_from(c.number("year")?.unwrap_or(0))
                .ok()
                .filter(|year| (2000..2100).contains(year))
                .ok_or_else(|| Error::Validation("Give the year as 2026".into()))?;
            let salary = c.amount("salary")?.unwrap_or(0);
            let tax = c.amount("tax")?.unwrap_or(0);
            c.store.save_earlier_salary(company, id, year, salary, tax)?;
            done(id, "Earlier salary saved")
        },
    },
    Command {
        name: "employee tax-declaration",
        about: "What an employee declared for the income tax of a year: the regime, allowances, deductions and other income",
        writes: true,
        args: &[
            EMPLOYEE.bare(),
            arg("year", Number, "Year in which the financial year starts, such as 2026").must(),
            arg("regime", Choice(&["new", "old"]), "Tax regime").must(),
            arg("exempt", Amount, "Allowances free of tax, such as for house rent. Old regime only"),
            arg("deductions", Amount, "Savings, insurance, professional tax and so on, within their limits. Old regime only"),
            arg("other-income", Amount, "Other income to deduct tax on"),
            arg("age", Number, "Age in the year when 60 or more"),
        ],
        run: |c| {
            let company = c.company()?;
            let id = employee(c, company)?;
            let year = i32::try_from(c.number("year")?.unwrap_or(0))
                .ok()
                .filter(|year| (2000..2100).contains(year))
                .ok_or_else(|| Error::Validation("Give the year as 2026".into()))?;
            let declaration = crate::payroll_returns::TaxDeclaration {
                old_regime: c.text("regime") == "old",
                exempt: c.amount("exempt")?.unwrap_or(0),
                deductions: c.amount("deductions")?.unwrap_or(0),
                other_income: c.amount("other-income")?.unwrap_or(0),
                age: c.number("age")?.unwrap_or(0),
            };
            c.store.save_tax_declaration(company, id, year, &declaration)?;
            done(id, "Declaration saved")
        },
    },
    Command {
        name: "pay-head slabs",
        about: "Set fixed amounts by monthly earnings, as for professional tax. Your state sets them. Then use slab=yes in salary set",
        writes: true,
        args: &[
            arg("pay-head", Name, "Pay head").must().bare(),
            arg("slab", Text, "Earnings above=amount, such as 10000=200").must().many(),
            arg("month", Number, "Only for this month, such as 2 for February"),
        ],
        run: |c| {
            let company = c.company()?;
            let heads: Vec<_> = c.store.pay_heads(company)?.into_iter().map(|h| (h.id, h.details.name)).collect();
            let head = pick("pay head", c.text("pay-head"), &heads)?;
            let month = match c.number("month")? {
                None => 0,
                Some(month @ 1..=12) => month as u32,
                Some(_) => return Err(Error::Validation("Give a month from 1 to 12".into())),
            };
            let mut slabs = Vec::new();
            for value in c.list("slab") {
                let (above, tax) = pair(value)?;
                slabs.push((amount(&above)?, amount(&tax)?));
            }
            c.store.set_slabs(company, head, month, &slabs)?;
            done(head, "Slabs saved")
        },
    },
    Command {
        name: "pay-head use",
        about: "Say what a pay head is for, so that the provident fund, ESI and income tax returns find it",
        writes: true,
        args: &[
            arg("pay-head", Name, "Pay head").must().bare(),
            arg(
                "for",
                Choice(&["pf", "employer-pf", "employer-pension", "esi", "employer-esi", "income-tax", "professional-tax", "nothing"]),
                "What it is",
            )
            .must(),
        ],
        run: |c| {
            let company = c.company()?;
            let heads: Vec<_> = c.store.pay_heads(company)?.into_iter().map(|h| (h.id, h.details.name)).collect();
            let head = pick("pay head", c.text("pay-head"), &heads)?;
            let used = match c.text("for") {
                "nothing" => None,
                name => Some(HeadUse::parse(name)?),
            };
            c.store.set_head_use(company, head, used)?;
            done(head, "Pay head saved")
        },
    },
    Command {
        name: "payroll pf-file",
        about: "Provident fund return (ECR) of a month, as the text file the portal takes",
        writes: false,
        args: &[MONTH],
        run: |c| {
            let company = c.company()?;
            Ok(Output::Text(c.store.provident_fund_file(company, c.text("month"))?))
        },
    },
    Command {
        name: "payroll esi",
        about: "Wages and contributions of a month for the ESI portal",
        writes: false,
        args: &[MONTH],
        run: |c| {
            let company = c.company()?;
            Ok(Output::Table(c.store.state_insurance_table(company, c.text("month"))?))
        },
    },
    Command {
        name: "payroll pay-tax",
        about: "Deposit the income tax deducted from a month's salaries with a challan",
        writes: true,
        args: &[
            MONTH,
            arg("bank", Name, "Bank ledger").must(),
            arg("challan", Text, "Challan serial number").must(),
            arg("branch-code", Text, "BSR code of the bank branch"),
            arg("interest", Amount, "Interest paid with the same challan"),
            arg("fee", Amount, "Late filing fee paid with the same challan"),
            arg("cost-ledger", Name, "Expense ledger for the interest and fee"),
            DATE,
            NUMBER,
        ],
        run: |c| {
            let company = c.company()?;
            let date = c.date_or_today("date")?;
            let number = number(c, company, VoucherKind::Payment, &date)?;
            let month = c.text("month").to_owned();
            let (serial, branch) = (c.text("challan").to_owned(), c.text("branch-code").to_owned());
            let challan = Challan {
                bank: c.ledger(company, "bank")?,
                date: &date,
                number: &number,
                serial: &serial,
                branch_code: &branch,
                interest: c.amount("interest")?.unwrap_or(0),
                fee: c.amount("fee")?.unwrap_or(0),
                cost_ledger: c.optional("cost-ledger").map(|_| c.ledger(company, "cost-ledger")).transpose()?,
            };
            let (voucher, total) = c.store.deposit_salary_tax(company, &month, &challan)?;
            done(voucher, format!("{} deposited", format_amount(total)))
        },
    },
    Command {
        name: "payroll deposit",
        about: "Pay provident fund, ESI or professional tax of a month to the government",
        writes: true,
        args: &[
            MONTH,
            arg("what", Choice(&["pf", "esi", "professional-tax"]), "What is paid").must(),
            arg("bank", Name, "Bank ledger").must(),
            DATE,
            NUMBER,
            arg("narration", Text, "Such as the challan number"),
        ],
        run: |c| {
            let company = c.company()?;
            let date = c.date_or_today("date")?;
            let number = number(c, company, VoucherKind::Payment, &date)?;
            let month = c.text("month").to_owned();
            let bank = c.ledger(company, "bank")?;
            let (what, group) = match c.text("what") {
                "pf" => ("Provident fund", &[HeadUse::ProvidentFund, HeadUse::EmployerProvidentFund, HeadUse::EmployerPension][..]),
                "esi" => ("ESI", &[HeadUse::StateInsurance, HeadUse::EmployerStateInsurance][..]),
                _ => ("Professional tax", &[HeadUse::ProfessionalTax][..]),
            };
            let narration = match c.optional("narration") {
                Some(text) => text.to_owned(),
                None => format!("{what} of {month}"),
            };
            let (voucher, total) =
                c.store.deposit_contributions(company, &month, group, bank, &date, &number, &narration)?;
            done(voucher, format!("{what} of {month}: {} paid", format_amount(total)))
        },
    },
    Command {
        name: "payroll transfer",
        about: "Accounts and net pay of a month, for a bulk bank transfer",
        writes: false,
        args: &[MONTH],
        run: |c| {
            let company = c.company()?;
            Ok(Output::Table(c.store.salary_transfer_table(company, c.text("month"))?))
        },
    },
    Command {
        name: "payroll income-tax",
        about: "Income tax of the year on each salary and what to deduct in a month",
        writes: false,
        args: &[MONTH],
        run: |c| {
            let company = c.company()?;
            Ok(Output::Table(c.store.income_tax_table(company, c.text("month"))?))
        },
    },
    Command {
        name: "payroll statement",
        about: "A year's salary and income tax of an employee as a page to print",
        writes: false,
        args: &[
            EMPLOYEE.bare(),
            arg("year", Number, "Year in which the financial year starts, such as 2026").must(),
        ],
        run: |c| {
            let company = c.company()?;
            let id = employee(c, company)?;
            let year = i32::try_from(c.number("year")?.unwrap_or(0))
                .map_err(|_| Error::Validation("Give the year as 2026".into()))?;
            Ok(Output::Page(c.store.salary_statement_html(company, id, year)?))
        },
    },
    Command {
        name: "payroll sheet",
        about: "Every pay head by employee, with the totals to pay over",
        writes: false,
        args: &[FROM, TO],
        run: |c| {
            let company = c.company()?;
            let period = c.period(company)?;
            Ok(Output::Table(c.store.pay_sheet(company, &period.from, &period.to)?))
        },
    },
    Command {
        name: "payroll slip",
        about: "Payslip to print. Add --output FILE.pdf or FILE.html",
        writes: false,
        args: &[arg("salary", Number, "Id from payroll list").must().bare()],
        run: |c| {
            let company = c.company()?;
            let salary = c.number("salary")?.unwrap_or(0);
            Ok(Output::Page(c.store.payslip_html(company, salary)?))
        },
    },
    Command {
        name: "payroll post",
        about: "Post one employee's salary for a period",
        writes: true,
        args: &[
            EMPLOYEE,
            arg("from", Date, "First day of the pay period").must(),
            arg("to", Date, "Last day of the pay period").must(),
            arg("pay", Text, "Pay head=amount").must().many(),
            arg("date", Date, "Voucher date. Defaults to the last day of the period"),
            NUMBER,
            arg("narration", Text, "Narration"),
        ],
        run: |c| {
            let company = c.company()?;
            let heads: Vec<_> = c.store.pay_heads(company)?.into_iter().map(|h| (h.id, h.details.name)).collect();
            let mut amounts = Vec::new();
            for entry in c.list("pay") {
                let (name, value) = pair(entry)?;
                amounts.push(PayAmount { head_id: pick("pay head", &name, &heads)?, amount: amount(&value)? });
            }
            let end = c.date_or_today("to")?;
            let date = c.date("date")?.unwrap_or_else(|| end.clone());
            let draft = PayrollDraft {
                employee_id: employee(c, company)?,
                reference: number(c, company, VoucherKind::Journal, &date)?,
                date,
                period_start: c.date_or_today("from")?,
                period_end: end,
                narration: c.text("narration").to_owned(),
                amounts,
            };
            let id = c.store.post_payroll_accrual(company, &draft)?;
            done(id, format!("Salary {} posted", draft.reference))
        },
    },
    Command {
        name: "payroll pay",
        about: "Pay a posted salary, or everything owed for a month",
        writes: true,
        args: &[
            arg("salary", Number, "Id from payroll list").bare(),
            arg("month", Text, "Pay all salaries still owed for this month, such as 2026-04"),
            arg("bank", Name, "Cash or bank ledger").must(),
            arg("amount", Amount, "Defaults to everything still owed"),
            DATE,
            NUMBER,
        ],
        run: |c| {
            let company = c.company()?;
            let date = c.date_or_today("date")?;
            let Some(salary) = c.number("salary")? else {
                return pay_month(c, company, &date);
            };
            let value = match c.amount("amount")? {
                Some(value) => value,
                None => {
                    let owed = c.store.payroll_register(company, None, None, None)?
                        .into_iter()
                        .find(|a| a.id == salary)
                        .ok_or_else(|| Error::Validation("There is no such salary".into()))?
                        .outstanding;
                    i64::try_from(owed).map_err(|_| Error::Validation("The amount is too large".into()))?
                }
            };
            let draft = PayrollPaymentDraft {
                bank_ledger_id: c.ledger(company, "bank")?,
                amount: value,
                reference: number(c, company, VoucherKind::Payment, &date)?,
                date,
                narration: String::new(),
            };
            let id = c.store.pay_payroll_accrual(company, salary, &draft)?;
            done(id, format!("{} paid", format_amount(value)))
        },
    },
    Command {
        name: "payroll list",
        about: "Posted salaries with what is still owed",
        writes: false,
        args: &[FROM, TO, arg("employee", Name, "Employee code or name")],
        run: |c| {
            let company = c.company()?;
            let period = c.period(company)?;
            let who = c.optional("employee").map(|_| employee(c, company)).transpose()?;
            let mut table = new_table(c, company, "Salaries", &[
                ("Id", Column::Count),
                ("Date", Column::Date),
                ("Number", Column::Text),
                ("Employee", Column::Text),
                ("From", Column::Date),
                ("To", Column::Date),
                ("Gross", Column::Money),
                ("Deductions", Column::Money),
                ("Net", Column::Money),
                ("Employer", Column::Money),
                ("Owed", Column::Money),
                ("Reversed", Column::Date),
            ])?;
            for a in c.store.payroll_register(company, Some(&period.from), Some(&period.to), who)? {
                table.push(vec![
                    a.id.into(),
                    a.date.into(),
                    a.reference.into(),
                    a.employee.into(),
                    a.period_start.into(),
                    a.period_end.into(),
                    a.gross.into(),
                    a.deductions.into(),
                    a.net.into(),
                    a.employer_contributions.into(),
                    a.outstanding.into(),
                    a.reversal.map(|r| r.date).into(),
                ]);
            }
            Ok(Output::Table(table))
        },
    },
    Command {
        name: "price set",
        about: "Set an item's price in a price list from a date. The list is created when it is new",
        writes: true,
        args: &[
            arg("item", Name, "Stock item").must().bare(),
            arg("price", Amount, "Price per unit").must(),
            arg("list", Text, "Price list. Defaults to Standard"),
            arg("from-quantity", Text, "Only when at least this many are bought"),
            arg("discount", Text, "Discount in percent"),
            DATE,
            arg("reason", Text, "Reason"),
        ],
        run: |c| {
            let company = c.company()?;
            let item = c.item_named(company, c.text("item"))?;
            let date = c.date_or_today("date")?;
            let price = c.amount("price")?.unwrap_or(0);
            let wanted = c.optional("list").unwrap_or("Standard").to_owned();
            let known = c.store.price_lists(company)?.into_iter().find(|l| l.name.eq_ignore_ascii_case(&wanted));
            let list = match known {
                Some(list) => list.id,
                None => c.store.create_price_list(company, &wanted)?,
            };
            let reason = c.optional("reason").unwrap_or("Price set").to_owned();
            let level = PriceLevel {
                unit_price: price,
                from_quantity: c.optional("from-quantity").map(parse_quantity).transpose()?.unwrap_or(0),
                discount: c.optional("discount").map(|text| parse_quantity(text.trim_end_matches('%'))).transpose()?.unwrap_or(0),
            };
            let id = c.store.record_price_level(company, list, item, &date, level, &reason)?;
            done(id, format!("Price saved in {wanted}"))
        },
    },
    Command {
        name: "price list",
        about: "Prices in a price list with their dates",
        writes: false,
        args: &[arg("list", Name, "Price list. Defaults to Standard").bare()],
        run: |c| {
            let company = c.company()?;
            let lists: Vec<_> = c.store.price_lists(company)?.into_iter().map(|l| (l.id, l.name)).collect();
            let list = pick("price list", c.optional("list").unwrap_or("Standard"), &lists)?;
            let mut table = new_table(c, company, "Prices", &[
                ("Item", Column::Text),
                ("Unit", Column::Text),
                ("From", Column::Date),
                ("From quantity", Column::Quantity),
                ("Price", Column::Money),
                ("Discount %", Column::Quantity),
                ("Reason", Column::Text),
            ])?;
            for p in c.store.stock_price_history(company, list)? {
                table.push(vec![
                    p.item.into(),
                    p.unit.into(),
                    p.effective_date.into(),
                    p.from_quantity.into(),
                    p.unit_price.into(),
                    p.discount.into(),
                    p.reason.into(),
                ]);
            }
            Ok(Output::Table(table))
        },
    },
    Command {
        name: "ledger terms",
        about: "Set the credit period, credit limit, price list and interest rate of a customer, supplier or loan",
        writes: true,
        args: &[
            arg("ledger", Name, "Ledger").must().bare(),
            arg("credit-days", Number, "Credit period in days"),
            arg("credit-limit", Amount, "Highest amount outstanding"),
            arg("price-list", Text, "Price list for this party, or none"),
            arg("interest-rate", Text, "Percent a year on overdue bills or a loan. 0 for none"),
        ],
        run: |c| {
            let company = c.company()?;
            let ledger = c.ledger(company, "ledger")?;
            if let Some(rate) = c.optional("interest-rate").map(crate::gst::parse_percent).transpose()? {
                let mut details = c.store.ledger_details(company, ledger)?;
                details.interest_rate = Some(rate).filter(|rate| *rate > 0);
                c.store.save_ledger_details(company, ledger, &details)?;
            }
            let before = c.store.ledger_terms(company, ledger)?;
            let terms = LedgerTerms {
                credit_days: match c.number("credit-days")? {
                    Some(days) => Some(u32::try_from(days).map_err(|_| Error::Validation("Credit days must not be negative".into()))?),
                    None => before.credit_days,
                },
                credit_limit: c.amount("credit-limit")?.or(before.credit_limit),
            };
            c.store.save_ledger_terms(company, ledger, &terms)?;
            if let Some(name) = c.optional("price-list").map(str::to_owned) {
                let list = if name.eq_ignore_ascii_case("none") {
                    None
                } else {
                    let lists: Vec<_> = c.store.price_lists(company)?.into_iter().map(|l| (l.id, l.name)).collect();
                    Some(pick("price list", &name, &lists)?)
                };
                c.store.set_party_price_list(company, ledger, list)?;
            }
            done(ledger, "Terms saved")
        },
    },
    Command {
        name: "ledger msme",
        about: "Say that a supplier is a micro, small or medium enterprise, which has to be paid in time",
        writes: true,
        args: &[
            arg("ledger", Name, "Supplier").must().bare(),
            arg("size", Choice(&["micro", "small", "medium", "none"]), "Size of the enterprise").must(),
            arg("activity", Choice(&["manufacturing", "services", "trading"]), "What it does. Traders are not covered by the rule"),
            arg("udyam", Text, "Udyam number, such as UDYAM-MH-01-0001234"),
            arg("agreed-days", Number, "Days to pay agreed in writing. Without an agreement it is 15"),
        ],
        run: |c| {
            let company = c.company()?;
            let ledger = c.ledger(company, "ledger")?;
            let before = c.store.enterprise(company, ledger)?.unwrap_or_default();
            let size = match c.text("size") {
                "micro" => "Micro",
                "small" => "Small",
                "medium" => "Medium",
                _ => {
                    c.store.set_enterprise(company, ledger, None)?;
                    return done(ledger, "No longer kept as a micro, small or medium enterprise");
                }
            };
            let enterprise = Enterprise {
                size: size.into(),
                activity: match c.optional("activity") {
                    Some("manufacturing") => "Manufacturing".into(),
                    Some("services") => "Services".into(),
                    Some("trading") => "Trading".into(),
                    _ => before.activity,
                },
                udyam: c.given("udyam").map_or(before.udyam, str::to_owned),
                agreed_days: match c.number("agreed-days")? {
                    Some(days) => Some(u32::try_from(days).map_err(|_| Error::Validation("The days must not be negative".into()))?),
                    None => before.agreed_days,
                },
            };
            c.store.set_enterprise(company, ledger, Some(&enterprise))?;
            done(ledger, "Saved")
        },
    },
    Command {
        name: "bank payments",
        about: "Payments made to accounts of others, to upload on the bank's site. Add --output FILE.csv",
        writes: false,
        args: &[
            BANK,
            arg("from", Date, "First day. Defaults to the last one"),
            arg("to", Date, "Last day. Defaults to today"),
        ],
        run: |c| {
            let company = c.company()?;
            let bank = c.ledger(company, "bank")?;
            let to = c.date_or_today("to")?;
            let from = c.date("from")?.unwrap_or_else(|| to.clone());
            let period = crate::reports::Period::new(&from, &to)?;
            Ok(Output::Table(c.store.payment_file_table(company, bank, &period)?))
        },
    },
    Command {
        name: "bank deposit-slip",
        about: "Cheques and cash to pay into a bank account, with their total",
        writes: false,
        args: &[
            BANK,
            arg("from", Date, "First day. Defaults to the last one"),
            arg("to", Date, "Last day. Defaults to today"),
        ],
        run: |c| {
            let company = c.company()?;
            let bank = c.ledger(company, "bank")?;
            let to = c.date_or_today("to")?;
            let from = c.date("from")?.unwrap_or_else(|| to.clone());
            Ok(Output::Table(c.store.deposit_slip(company, bank, &from, &to)?))
        },
    },
    Command {
        name: "item reorder",
        about: "Set the level at which an item should be ordered again",
        writes: true,
        args: &[
            arg("item", Name, "Stock item").must().bare(),
            arg("level", Text, "Order when stock falls to this quantity").must(),
            arg("quantity", Text, "Quantity to order").must(),
        ],
        run: |c| {
            let company = c.company()?;
            let item = c.item_named(company, c.text("item"))?;
            let rule = ReorderRule {
                enabled: true,
                level: parse_quantity(c.text("level"))?,
                quantity: parse_quantity(c.text("quantity"))?,
            };
            c.store.save_reorder_rule(company, item, &rule)?;
            done(item, "Reorder level saved")
        },
    },
    Command {
        name: "stock count",
        about: "Record a physical count and adjust the books to it",
        writes: true,
        args: &[
            arg("line", Text, "Item=counted quantity").must().many(),
            arg("godown", Name, "Defaults to the first godown"),
            DATE,
            arg("number", Text, "Count number").must(),
            arg("notes", Text, "Notes"),
        ],
        run: |c| {
            let company = c.company()?;
            let mut lines = Vec::new();
            for entry in c.list("line") {
                let (item, counted) = pair(entry)?;
                lines.push(CountLine {
                    item_id: c.item_named(company, &item)?,
                    batch_id: None,
                    counted_quantity: parse_quantity(&counted)?,
                });
            }
            let draft = StockCountDraft {
                location_id: c.godown(company, c.optional("godown"))?,
                date: c.date_or_today("date")?,
                reference: c.text("number").to_owned(),
                notes: c.text("notes").to_owned(),
                lines,
            };
            let plan = c.store.preview_stock_count(company, &draft)?;
            let id = c.store.post_stock_count(company, &plan)?;
            Ok(Output::Value(json!({
                "id": id,
                "message": format!("Count {} posted", draft.reference),
                "lines": plan.lines().iter().map(|l| json!({
                    "item": l.item,
                    "books": format_quantity(l.book_quantity.into()),
                    "counted": format_quantity(l.counted_quantity.into()),
                    "difference": format_quantity(l.variance()),
                })).collect::<Vec<_>>(),
            })))
        },
    },
    Command {
        name: "recipe create",
        about: "Bill of materials: what goes into a finished item",
        writes: true,
        args: &[
            arg("name", Text, "Name. Defaults to the item").bare(),
            arg("item", Name, "Finished item").must(),
            arg("makes", Text, "Quantity one batch makes. Defaults to 1"),
            arg("component", Text, "Item=quantity").must().many(),
            arg("by-product", Fields, "By-product, second product or scrap: Item; qty=2; share=5, its part of the cost in percent").many(),
            arg("reason", Text, "Why this version was made"),
        ],
        run: |c| {
            let company = c.company()?;
            let mut components = Vec::new();
            for entry in c.list("component") {
                let (item, quantity) = pair(entry)?;
                components.push(ComponentDraft {
                    item_id: c.item_named(company, &item)?,
                    quantity: parse_quantity(&quantity)?,
                });
            }
            let draft = MaterialDraft {
                output_item_id: c.item_named(company, c.text("item"))?,
                name: c.optional("name").unwrap_or(c.text("item")).to_owned(),
                output_quantity: parse_quantity(c.optional("makes").unwrap_or("1"))?,
                reason: c.optional("reason").unwrap_or("Recipe").to_owned(), components, by_products: c.list("by-product").iter().map(|entry| {
                    let map = fields(entry, "item", &["qty", "share"])?;
                    let need = |key: &str| {
                        field(&map, key).ok_or_else(|| Error::Validation(format!("A by-product needs {key}")))
                    };
                    Ok(ByProduct {
                        item_id: c.item_named(company, need("item")?)?,
                        quantity: parse_quantity(need("qty")?)?,
                        share: field(&map, "share").map_or(Ok(0), crate::gst::parse_percent)?,
                    })
                }).collect::<Result<_>>()?, };
            let id = c.store.save_material_revision(company, &draft)?;
            done(id, format!("Recipe {} saved", draft.name))
        },
    },
    Command {
        name: "recipe make",
        about: "Make a finished item: uses up the components and adds the item to stock",
        writes: true,
        args: &[
            arg("name", Name, "Recipe").must().bare(),
            arg("qty", Text, "Quantity to make").must(),
            DATE,
            arg("number", Text, "Production number").must(),
            arg("godown", Name, "Where the item goes to and the components come from. Defaults to the first godown"),
            arg("batch", Name, "Batch of what is made"),
            arg("use", Fields, "Another quantity, godown or batch than the recipe has, also for a by-product: Item; qty=5; godown=...; batch=...").many(),
            arg("cost", Amount, "Total cost of what is made. Defaults to the average cost of the components and the charges"),
            arg("charges", Amount, "Wages, power and other costs to add"),
            arg("narration", Text, "Narration"),
        ],
        run: |c| {
            let company = c.company()?;
            let recipes: Vec<_> = c
                .store
                .material_revisions(company)?
                .into_iter()
                .filter(|r| r.latest)
                .map(|r| (r.id, r.name))
                .collect();
            let revision = pick("recipe", c.text("name"), &recipes)?;
            let quantity = parse_quantity(c.text("qty"))?;
            let godown = c.godown(company, c.optional("godown"))?;
            let place = || StockBucket { location_id: godown, batch_id: None };
            let mut needs: Vec<_> = c .store .material_requirements(company, revision, quantity)?
                .into_iter()
                .map(|need| (need.item_id, need.quantity))
                .collect();
            let mut components: HashMap<i64, StockBucket> = needs.iter().map(|(item, _)| (*item, place())).collect();
            let mut actual = HashMap::new();
            for entry in c.list("use") {
                let map = fields(entry, "item", &["qty", "godown", "batch"])?;
                let item = c.item_named(company, field(&map, "item").unwrap_or_default())?;
                if let Some(quantity) = field(&map, "qty") {
                    let quantity = parse_quantity(quantity)?;
                    actual.insert(item, quantity);
                    if let Some(need) = needs.iter_mut().find(|(known, _)| *known == item) {
                        need.1 = quantity;
                    }
                }
                if let Some(bucket) = components.get_mut(&item) {
                    if let Some(name) = field(&map, "godown") {
                        bucket.location_id = c.godown(company, Some(name))?;
                    }
                    bucket.batch_id = super::documents::batch(c, company, item, field(&map, "batch"))?;
                }
            }
            needs.retain(|(_, quantity)| *quantity > 0);
            let made = c.store.material_revisions(company)?.into_iter().find(|r| r.id == revision).map_or(0, |r| r.output_item_id);
            let output = StockBucket { location_id: godown, batch_id: super::documents::batch(c, company, made, c.optional("batch"))? };
            let date = c.date_or_today("date")?;
            let charges = c.amount("charges")?;
            let cost = match c.amount("cost")? {
                Some(_) if charges.is_some() => {
                    return Err(Error::Validation("Give either the cost or the charges".into()))
                }
                Some(cost) => Some(cost),
                None => c
                    .store
                    .average_cost_of(company, &date, &needs)?
                    .map(|cost| cost + charges.unwrap_or(0)),
            };
            if cost.is_none() && charges.is_some() {
                return Err(Error::Validation(
                    "The cost of the components is not known. Give the cost of what is made".into(),
                ));
            }
            let draft = ProductionDraft {
                revision_id: revision,
                date,
                reference: c.text("number").to_owned(),
                narration: c.text("narration").to_owned(),
                quantity,
                output, components, actual, acquisition_cost: cost,
            };
            let id = c.store.post_production_run(company, &draft)?;
            done(id, format!("Production {} posted", draft.reference))
        },
    },
    Command {
        name: "recurring create",
        about: "Create a journal that repeats every month",
        writes: true,
        args: &[
            NAME,
            arg("first", Date, "First day. The same day is used every month").must(),
            arg("debit", Text, "Ledger=amount to debit").must().many(),
            arg("credit", Text, "Ledger=amount to credit").must().many(),
            arg("narration", Text, "Narration"),
        ],
        run: |c| {
            let company = c.company()?;
            let postings = super::trade::postings(c, company)?;
            let first = c.date_or_today("first")?;
            let (name, narration) = (c.text("name").to_owned(), c.text("narration").to_owned());
            let id = c.store.create_monthly_journal(company, &name, &first, &narration, &postings)?;
            done(id, format!("Monthly journal {name} created"))
        },
    },
    Command {
        name: "recurring post",
        about: "Post every monthly journal that is due",
        writes: true,
        args: &[arg("through", Date, "Post those due on or before this day. Defaults to today")],
        run: |c| {
            let company = c.company()?;
            let through = crate::parse_date(&c.date_or_today("through")?)?;
            let mut posted = Vec::new();
            for journal in c.store.monthly_journals(company)? {
                if journal.closed_at.is_some() {
                    continue;
                }
                let mut next = journal.next_date();
                while let Some(date) = next.filter(|date| *date <= through) {
                    let voucher = c.store.post_monthly_journal(company, journal.id, date)?;
                    posted.push(json!({ "name": journal.name, "date": date.to_string(), "voucher": voucher }));
                    next = c
                        .store
                        .monthly_journals(company)?
                        .into_iter()
                        .find(|j| j.id == journal.id)
                        .and_then(|j| j.next_date());
                }
            }
            Ok(Output::Value(json!({
                "message": format!("{} journals posted", posted.len()),
                "posted": posted,
            })))
        },
    },
];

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

/// The lines left over, with the ledger they probably belong to.
fn with_ledgers(
    c: &Context<'_>,
    company: i64,
    bank: i64,
    left: &[crate::bank_statements::UnmatchedLine],
) -> Result<Vec<serde_json::Value>> {
    let found = c.store.suggest_ledgers(company, bank, "9999-12-31")?;
    Ok(left
        .iter()
        .map(|line| {
            let mut json = unmatched(line);
            let suggested = found.iter().find(|one| one.statement == line.statement);
            if let Some((one, (_, name))) =
                suggested.and_then(|one| Some((one, one.ledger.as_ref()?)))
            {
                json["suggested"] = json!({"ledger": name, "why": one.why, "sure": one.sure});
            }
            json
        })
        .collect())
}

fn unmatched(line: &crate::bank_statements::UnmatchedLine) -> serde_json::Value {
    json!({
        "statement": line.statement,
        "date": line.date,
        "description": line.description,
        "amount": format_amount(line.amount),
        "possible_vouchers": line.candidates.iter()
            .map(|(_, number, date)| format!("{number} of {date}"))
            .collect::<Vec<_>>(),
    })
}

fn number(c: &Context<'_>, company: i64, kind: VoucherKind, date: &str) -> Result<String> {
    match c.optional("number") {
        Some(number) => Ok(number.to_owned()),
        None => c.store.next_voucher_number(company, kind, date),
    }
}

fn centre(c: &Context<'_>, company: i64, name: &str) -> Result<i64> {
    let list: Vec<_> = c
        .store
        .cost_centres(company)?
        .into_iter()
        .map(|centre| (centre.id, centre.name))
        .collect();
    pick("cost centre", name, &list)
}

pub(super) fn employee(c: &Context<'_>, company: i64) -> Result<i64> {
    let wanted = c.text("employee");
    let list = c.store.employees(company)?;
    if let Some(found) = list
        .iter()
        .find(|e| e.details.code.eq_ignore_ascii_case(wanted))
    {
        return Ok(found.id);
    }
    let names: Vec<_> = list.into_iter().map(|e| (e.id, e.details.name)).collect();
    pick("employee", wanted, &names)
}

fn bank_reconcile(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    let bank = c.ledger(company, "bank")?;
    let as_of = c.date_or_today("as-of")?;
    let report = c.store.bank_report(company, bank, &as_of)?;
    let mut table = new_table(
        c,
        company,
        "Bank reconciliation",
        &[
            ("Date", Column::Date),
            ("Particulars", Column::Text),
            ("Number", Column::Text),
            ("Amount", Column::Money),
            ("Voucher", Column::Count),
        ],
    )?;
    table.subtitle = format!("{}, as at {as_of}", c.text("bank"));
    let total = |table: &mut ReportTable, text: &str, value: i128| {
        table.push_styled(
            vec![
                Cell::Empty,
                text.into(),
                Cell::Empty,
                value.into(),
                Cell::Empty,
            ],
            RowStyle::Total,
            0,
            None,
        );
    };
    total(&mut table, "Balance in the books", report.book_balance);
    for entry in report.entries.iter().filter(|e| {
        e.cleared_on
            .as_deref()
            .is_none_or(|cleared| cleared > as_of.as_str())
    }) {
        table.push_styled(
            vec![
                entry.date.clone().into(),
                if entry.narration.is_empty() {
                    if entry.amount > 0 {
                        "Received, not in the bank yet"
                    } else {
                        "Paid, not presented yet"
                    }
                    .into()
                } else {
                    entry.narration.clone().into()
                },
                entry.reference.clone().into(),
                (-entry.amount).into(),
                entry.voucher_id.into(),
            ],
            RowStyle::Normal,
            1,
            Some(entry.voucher_id),
        );
    }
    total(&mut table, "Balance at the bank", report.cleared_balance);
    let missing: Vec<_> = c
        .store
        .bank_statement_entries(company, bank, &as_of)?
        .into_iter()
        .filter(|line| line.matched_posting.is_none())
        .collect();
    let mut expected = report.cleared_balance;
    for line in &missing {
        expected += i128::from(line.amount);
        table.push_styled(
            vec![
                line.date.clone().into(),
                format!("{}, not in the books", line.description).into(),
                Cell::Empty,
                line.amount.into(),
                Cell::Empty,
            ],
            RowStyle::Normal,
            1,
            None,
        );
    }
    if !missing.is_empty() {
        total(&mut table, "Balance with those", expected);
        table.notes.push(format!(
            "{} statement lines have no voucher yet. bank suggest names likely ledgers.",
            missing.len()
        ));
    }
    if let Some(balance) = c.store.statement_balance(company, bank, &as_of)? {
        total(
            &mut table,
            "Balance on the statement",
            balance.ending_balance,
        );
    }
    Ok(Output::Table(table))
}

/// The latest version of a budget, by name.
pub(super) fn budget(c: &Context<'_>, company: i64, name: Option<&str>) -> Result<i64> {
    let budgets: Vec<_> = c
        .store
        .budget_versions(company)?
        .into_iter()
        .filter(|b| b.latest)
        .map(|b| (b.id, b.name))
        .collect();
    match (name, budgets.as_slice()) {
        (None, [only]) => Ok(only.0),
        (None, []) => Err(Error::Validation("There are no budgets yet".into())),
        (name, _) => pick("budget", name.unwrap_or_default(), &budgets),
    }
}

fn budget_report(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    let id = budget(c, company, c.optional("name"))?;
    let to = c.date("to")?;
    let report = c.store.budget_report_to(company, id, to.as_deref())?;
    let mut table = new_table(
        c,
        company,
        &format!("Budget {}", report.version.name),
        &[
            ("Ledger", Column::Text),
            ("Category", Column::Text),
            ("Planned", Column::Money),
            ("Actual", Column::Money),
            ("Better or worse", Column::Money),
        ],
    )?;
    table.subtitle = format!("{} to {}", report.version.start_date, report.through);
    if report.through != report.version.end_date {
        table.notes.push(format!(
            "The budget runs to {}. Planned amounts are in proportion to the days passed.",
            report.version.end_date
        ));
    }
    for row in &report.rows {
        table.push_styled(
            vec![
                row.ledger.clone().into(),
                row.category.as_str().into(),
                row.planned.into(),
                row.actual.into(),
                row.planned.map(|_| row.favourable_variance()).into(),
            ],
            if row.group {
                RowStyle::Group
            } else {
                RowStyle::Normal
            },
            0,
            (!row.group).then_some(row.ledger_id),
        );
    }
    table
        .notes
        .push("A negative last column means less income or more expense than planned.".into());
    Ok(Output::Table(table))
}

fn centre_report(c: &mut Context<'_>) -> Result<Output> {
    match c.optional("by") {
        Some("profit-loss") => {
            if c.optional("centre").is_some() {
                return Err(Error::Validation(
                    "--by profit-loss shows all cost centres. Leave out --centre".into(),
                ));
            }
            let company = c.company()?;
            let period = c.period(company)?;
            return Ok(Output::Table(
                c.store.centre_profit_table(company, &period)?,
            ));
        }
        Some("month") => return super::enquiries::centre_detail(c, true),
        Some("ledger") => return super::enquiries::centre_detail(c, false),
        _ if c.optional("centre").is_some() => return super::enquiries::centre_detail(c, false),
        _ => {}
    }
    let company = c.company()?;
    let period = c.period(company)?;
    let report = c
        .store
        .cost_report(company, Some(&period.from), Some(&period.to))?;
    let mut table = new_table(
        c,
        company,
        "Cost centres",
        &[
            ("Cost centre", Column::Text),
            ("Income", Column::Money),
            ("Expenses", Column::Money),
            ("Net", Column::Money),
        ],
    )?;
    table.subtitle = period.label();
    let mut row = |name: String, totals: crate::costs::CostTotals, style| {
        table.push_styled(
            vec![
                name.into(),
                totals.income.into(),
                totals.expenses.into(),
                (totals.income - totals.expenses).into(),
            ],
            style,
            0,
            None,
        );
    };
    for r in report.rows {
        row(r.path, r.including_children, RowStyle::Normal);
    }
    row("Not allocated".into(), report.unallocated, RowStyle::Normal);
    for (name, totals) in report.others {
        row(format!("Not allocated: {name}"), totals, RowStyle::Normal);
    }
    row("Total".into(), report.total, RowStyle::Total);
    Ok(Output::Table(table))
}

fn salary_set(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    let who = employee(c, company)?;
    let from = c.date_or_today("from")?;
    let heads: Vec<_> = c
        .store
        .pay_heads(company)?
        .into_iter()
        .map(|h| (h.id, h.details.name))
        .collect();
    let mut lines = Vec::new();
    for value in c.list("line") {
        let map = fields(
            value,
            "head",
            &[
                "amount",
                "percent",
                "slab",
                "of",
                "ceiling",
                "less",
                "only-to",
                "round",
                "per",
                "month-has",
            ],
        )?;
        let money = |key: &str| field(&map, key).map(amount).transpose();
        let name = field(&map, "head").unwrap_or_default();
        let slab = field(&map, "slab").is_some_and(|text| !text.eq_ignore_ascii_case("no"));
        let per = field(&map, "per").map(str::to_owned);
        let pay = match (money("amount")?, field(&map, "percent")) {
            (None, None) if slab => Pay::Slab,
            (Some(rate), None) if per.is_some() => Pay::PerUnit {
                rate,
                unit: per.unwrap_or_default(),
            },
            (None, Some(percent)) if per.is_some() => Pay::PercentPerUnit {
                percent: parse_quantity(percent.trim_end_matches('%'))?,
                unit: per.unwrap_or_default(),
                month_has: field(&map, "month-has").map_or(Ok(0), parse_quantity)?,
            },
            (Some(amount), None) => Pay::Fixed(amount),
            (None, Some(percent)) => Pay::Percent(crate::gst::parse_percent(percent)?),
            _ => {
                return Err(Error::Validation(format!(
                    "Give {name} an amount, a percent or slab=yes"
                )))
            }
        };
        let base = match field(&map, "of") {
            None => Vec::new(),
            Some(all) if all.eq_ignore_ascii_case("gross") => Vec::new(),
            Some(names) => names
                .split('+')
                .map(|name| pick("pay head", name, &heads))
                .collect::<Result<_>>()?,
        };
        if matches!(pay, Pay::Percent(_) | Pay::PercentPerUnit { .. })
            && field(&map, "of").is_none()
        {
            return Err(Error::Validation(format!(
                "Say what {name} is a percentage of, such as of=Basic or of=gross"
            )));
        }
        lines.push(SalaryLine {
            head_id: pick("pay head", name, &heads)?,
            pay,
            base,
            ceiling: match field(&map, "ceiling") {
                Some(text) if text.eq_ignore_ascii_case("legal") => Some(LEGAL_CEILING),
                _ => money("ceiling")?,
            },
            less: field(&map, "less")
                .map(|name| pick("pay head", name, &heads))
                .transpose()?,
            only_to: money("only-to")?,
            rounding: field(&map, "round").map_or(Ok(Rounding::Nearest), Rounding::parse)?,
        });
    }
    c.store.set_salary(company, who, &from, &lines)?;
    done(who, format!("Salary saved from {from}"))
}

fn salary_show(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    let who = employee(c, company)?;
    let on = c.date_or_today("as-of")?;
    let heads: HashMap<i64, String> = c
        .store
        .pay_heads(company)?
        .into_iter()
        .map(|h| (h.id, h.details.name))
        .collect();
    let name = |id: &i64| heads.get(id).cloned().unwrap_or_default();
    let (from, lines) = c
        .store
        .salary(company, who, &on)?
        .ok_or_else(|| Error::Validation("No salary is set for this employee yet".into()))?;
    let mut table = new_table(
        c,
        company,
        "Salary",
        &[
            ("Pay head", Column::Text),
            ("Amount", Column::Money),
            ("Percent", Column::Percent),
            ("Of", Column::Text),
            ("Ceiling", Column::Text),
            ("Less", Column::Text),
            ("Only up to", Column::Money),
            ("For each", Column::Text),
            ("Rounding", Column::Text),
        ],
    )?;
    table.subtitle = format!("From {from}");
    for line in lines {
        let (fixed, percent) = match line.pay {
            Pay::Fixed(amount) | Pay::PerUnit { rate: amount, .. } => (Some(amount), None),
            Pay::Percent(percent) | Pay::PercentPerUnit { percent, .. } => (None, Some(percent)),
            Pay::Slab => (None, None),
        };
        let per = match &line.pay {
            Pay::PerUnit { unit, .. } => unit.clone(),
            Pay::PercentPerUnit {
                unit, month_has, ..
            } => format!(
                "{unit}, {} a month",
                crate::format_quantity((*month_has).into())
                    .trim_end_matches('0')
                    .trim_end_matches('.')
            ),
            _ => String::new(),
        };
        table.push(vec![
            name(&line.head_id).into(),
            fixed.into(),
            percent.into(),
            if line.pay == Pay::Slab {
                "Slabs".into()
            } else if percent.is_none() {
                Cell::Empty
            } else if line.base.is_empty() {
                "All earnings".into()
            } else {
                line.base
                    .iter()
                    .map(name)
                    .collect::<Vec<_>>()
                    .join(" + ")
                    .into()
            },
            match line.ceiling {
                Some(LEGAL_CEILING) => "Legal".into(),
                other => other.map(format_amount).unwrap_or_default().into(),
            },
            line.less.as_ref().map(name).unwrap_or_default().into(),
            line.only_to.into(),
            per.into(),
            line.rounding.as_str().into(),
        ]);
    }
    Ok(Output::Table(table))
}

fn payroll_run(c: &mut Context<'_>) -> Result<Output> {
    let company = c.company()?;
    let month = c.text("month").to_owned();
    let only = c
        .optional("employee")
        .map(|_| employee(c, company))
        .transpose()?;
    let date = c.date("date")?;
    let mut slips = c.store.plan_payroll(company, &month, only)?;
    if c.flag("income-tax") {
        let head = c.store.income_tax_head(company)?.ok_or_else(|| {
            Error::Validation("Say which pay head is the income tax with pay-head use".into())
        })?;
        for slip in &mut slips {
            let [.., share] = c.store.income_tax_due(company, slip.employee_id, &month)?;
            slip.amounts.retain(|pay| pay.head_id != head);
            if let Ok(amount @ 1..) = i64::try_from(share) {
                slip.amounts.push(PayAmount {
                    head_id: head,
                    amount,
                });
            }
        }
    }
    let ids = c
        .store
        .post_payroll(company, &month, date.as_deref(), &slips)?;
    let posted: HashMap<i64, _> = c
        .store
        .payroll_register(company, None, None, None)?
        .into_iter()
        .map(|salary| (salary.id, salary))
        .collect();
    Ok(Output::Value(json!({
        "message": if ids.is_empty() {
            format!("Nobody is left to pay for {month}")
        } else {
            format!("{} salaries posted for {month}", ids.len())
        },
        "salaries": ids.iter().filter_map(|id| posted.get(id)).map(|s| json!({
            "id": s.id,
            "employee": s.employee,
            "number": s.reference,
            "gross": format_amount(s.gross),
            "deductions": format_amount(s.deductions),
            "net": format_amount(s.net),
            "employer": format_amount(s.employer_contributions),
        })).collect::<Vec<_>>(),
    })))
}

pub(super) fn cost_class(c: &Context<'_>, company: i64, name: &str) -> Result<i64> {
    let list: Vec<_> = c
        .store
        .cost_classes(company)?
        .into_iter()
        .map(|class| (class.id, class.name))
        .collect();
    pick("cost centre class", name, &list)
}

/// Pays every salary that is still owed for a month, each with its own voucher.
fn pay_month(c: &mut Context<'_>, company: i64, date: &str) -> Result<Output> {
    let month = c.text("month").to_owned();
    if month.is_empty() {
        return Err(Error::Validation(
            "Give a salary id, or a month with --month".into(),
        ));
    }
    if c.optional("amount").is_some() || c.optional("number").is_some() {
        return Err(Error::Validation(
            "An amount or number goes with one salary, not with a month".into(),
        ));
    }
    let bank = c.ledger(company, "bank")?;
    let owed: Vec<_> = c
        .store
        .payroll_register(company, None, None, None)?
        .into_iter()
        .filter(|a| {
            a.period_end.starts_with(&format!("{month}-"))
                && a.reversal.is_none()
                && a.outstanding > 0
        })
        .collect();
    if owed.is_empty() {
        return Err(Error::Validation(format!(
            "No salary is owed for {month}. See payroll list"
        )));
    }
    let (mut paid, mut total) = (Vec::new(), 0_i64);
    for salary in owed {
        let value = i64::try_from(salary.outstanding)
            .map_err(|_| Error::Validation("The amount is too large".into()))?;
        let draft = PayrollPaymentDraft {
            bank_ledger_id: bank,
            amount: value,
            reference: c
                .store
                .next_voucher_number(company, VoucherKind::Payment, date)?,
            date: date.to_owned(),
            narration: format!("Salary of {month}"),
        };
        let id = c.store.pay_payroll_accrual(company, salary.id, &draft)?;
        total += value;
        paid.push(json!({ "id": id, "employee": salary.employee, "amount": format_amount(value) }));
    }
    Ok(Output::Value(json!({
        "message": format!("{} salaries of {month} paid, {} in all", paid.len(), format_amount(total)),
        "paid": paid,
    })))
}
