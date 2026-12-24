//! Guided move from Tally: choose a source, copy it in the background, then
//! review what arrived and how every balance compares.
use crate::{dialogs, table_ui, theme, App, Page};
use balance::{
    migration::{MigrationOptions, Progress, Target},
    tables::{Cell, ColumnKind, ReportTable, RowStyle},
    tally_link::{TallyCompany, TallyLink},
    Store, TallyData,
};
use eframe::egui::{self, RichText};
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{channel, Receiver, Sender},
        Arc,
    },
    time::Duration,
};

enum Event {
    Companies(Result<Vec<TallyCompany>, String>),
    Progress(String, f32),
    Finished(Result<i64, String>),
}

struct Job {
    events: Receiver<Event>,
    stop: Arc<AtomicBool>,
    text: String,
    fraction: f32,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum Way {
    #[default]
    Live,
    Files,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum View {
    #[default]
    Summary,
    Balances,
    Exceptions,
}

#[derive(Default)]
pub(crate) struct MigrationScreen {
    way: Way,
    host: String,
    port: String,
    companies: Vec<TallyCompany>,
    searched: bool,
    chosen: Option<usize>,
    files: Vec<PathBuf>,
    name: String,
    into: Option<i64>,
    from: String,
    to: String,
    error: String,
    job: Option<Job>,
    run: Option<i64>,
    view: View,
    exception: Option<i64>,
}

fn spawn(work: impl FnOnce(Sender<Event>, Arc<AtomicBool>) + Send + 'static, text: &str) -> Job {
    let (sender, events) = channel();
    let stop = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&stop);
    std::thread::spawn(move || work(sender, flag));
    Job {
        events,
        stop,
        text: text.into(),
        fraction: 0.0,
    }
}

fn copy(
    (database, user): (&std::path::Path, Option<balance::access::User>),
    read: impl FnOnce(&mut dyn FnMut(&str, f32) -> bool) -> balance::Result<TallyData>,
    options: MigrationOptions,
    sender: &Sender<Event>,
    stop: &AtomicBool,
) -> balance::Result<i64> {
    let data = read(&mut |text, done| {
        let _ = sender.send(Event::Progress(text.to_owned(), done * 0.5));
        !stop.load(Ordering::Relaxed)
    })?;
    let mut store = Store::open_existing(database)?;
    store.resume(user);
    store.migrate_from_tally(&data, &options, &mut |Progress { stage, done, total }| {
        let part = done as f32 / total.max(1) as f32;
        let start = match stage {
            "Invoices and settlements" => 0.55,
            "Vouchers" => 0.85,
            "Checking balances" => 0.99,
            _ => 0.5,
        };
        let _ = sender.send(Event::Progress(
            if total > 1 {
                format!("{stage}: {done} of {total}")
            } else {
                stage.to_owned()
            },
            start + part * if start == 0.55 { 0.3 } else { 0.1 },
        ));
        !stop.load(Ordering::Relaxed)
    })
}

fn date_field(ui: &mut egui::Ui, label: &str, value: &mut String) {
    ui.label(label);
    ui.add(
        egui::TextEdit::singleline(value)
            .hint_text("YYYY-MM-DD")
            .desired_width(110.0),
    );
}

impl App {
    pub(crate) fn migration_page(&mut self, ui: &mut egui::Ui) {
        self.poll_migration(ui.ctx());
        let p = theme::ui_palette(ui);
        if let Some(job) = &self.migration_screen.job {
            theme::section(ui, "Working");
            ui.label(&job.text);
            ui.add(egui::ProgressBar::new(job.fraction).show_percentage());
            ui.label(
                RichText::new("You can keep looking around. Nothing is saved until every record has been read and checked.")
                    .color(p.text_muted),
            );
            if ui.button("Stop").clicked() {
                job.stop.store(true, Ordering::Relaxed);
            }
            return;
        }
        if let Some(run) = self.migration_screen.run {
            return self.migration_result(ui, run);
        }
        ui.label(
            RichText::new("Copies ledgers, stock, bills, vouchers, GST details and opening balances, then compares every closing balance with Tally. Tally is only read, never changed.")
                .color(p.text_muted),
        );
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            let screen = &mut self.migration_screen;
            ui.selectable_value(
                &mut screen.way,
                Way::Live,
                "Tally on this computer or network",
            );
            ui.selectable_value(&mut screen.way, Way::Files, "XML files exported from Tally");
        });
        ui.add_space(8.0);
        match self.migration_screen.way {
            Way::Live => self.live_source(ui),
            Way::Files => self.file_source(ui),
        }
        if !self.migration_screen.error.is_empty() {
            ui.add_space(8.0);
            ui.colored_label(p.danger, &self.migration_screen.error);
        }
        self.migration_history(ui);
    }

    fn poll_migration(&mut self, ctx: &egui::Context) {
        let Some(job) = &mut self.migration_screen.job else {
            return;
        };
        ctx.request_repaint_after(Duration::from_millis(100));
        let mut ended = None;
        loop {
            match job.events.try_recv() {
                Ok(Event::Progress(text, fraction)) => {
                    job.text = text;
                    job.fraction = fraction;
                }
                Ok(event) => {
                    ended = Some(event);
                    break;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    ended = Some(Event::Finished(Err(
                        "The migration ended unexpectedly. Nothing was changed.".into(),
                    )));
                    break;
                }
            }
        }
        let Some(event) = ended else { return };
        self.migration_screen.job = None;
        self.migration_screen.error.clear();
        match event {
            Event::Companies(Ok(companies)) => {
                self.migration_screen.searched = true;
                self.migration_screen.chosen = None;
                self.migration_screen.companies = companies;
                if self.migration_screen.companies.len() == 1 {
                    self.choose_tally_company(0);
                }
            }
            Event::Finished(Ok(run)) => {
                self.migration_screen.run = Some(run);
                self.migration_screen.view = View::Summary;
                self.shell.dashboard = None;
                self.message = "The company was imported. Review the balances below.".into();
            }
            Event::Companies(Err(error)) | Event::Finished(Err(error)) => {
                self.migration_screen.error = error;
            }
            Event::Progress(..) => {}
        }
    }

    fn choose_tally_company(&mut self, index: usize) {
        let screen = &mut self.migration_screen;
        let company = &screen.companies[index];
        screen.name.clone_from(&company.name);
        screen.from = company.books_from.clone().unwrap_or_default();
        let today = crate::shell::today();
        screen.to = company
            .last_voucher
            .clone()
            .map_or(today.clone(), |last| last.max(today));
        screen.chosen = Some(index);
    }

    fn live_source(&mut self, ui: &mut egui::Ui) {
        let p = theme::ui_palette(ui);
        let mut choose = None;
        let screen = &mut self.migration_screen;
        if screen.host.is_empty() {
            screen.host = "localhost".into();
            screen.port = "9000".into();
        }
        ui.horizontal(|ui| {
            ui.label("Computer");
            ui.add(egui::TextEdit::singleline(&mut screen.host).desired_width(160.0));
            ui.label("Port");
            ui.add(egui::TextEdit::singleline(&mut screen.port).desired_width(60.0));
            if theme::primary_button(ui, "Find companies").clicked() {
                match screen.port.trim().parse() {
                    Ok(port) => {
                        let link = TallyLink {
                            host: screen.host.trim().to_owned(),
                            port,
                        };
                        screen.job = Some(spawn(
                            move |sender, _| {
                                let found = link.companies().map_err(|e| e.to_string());
                                let _ = sender.send(Event::Companies(found));
                            },
                            "Looking for Tally",
                        ));
                    }
                    Err(_) => screen.error = "Enter the port number, normally 9000".into(),
                }
            }
        });
        if screen.companies.is_empty() {
            ui.label(
                RichText::new(if screen.searched {
                    "Tally answered, but no company is open in it. Open the company and search again."
                } else {
                    "Open the company in Tally first. Tally normally listens on port 9000; F1 Help > Settings > Connectivity shows the setting."
                })
                .color(p.text_muted),
            );
            return;
        }
        ui.add_space(6.0);
        for (index, company) in screen.companies.iter().enumerate() {
            let text = format!(
                "{}   (books from {})",
                company.name,
                company.books_from.as_deref().unwrap_or("unknown date")
            );
            if ui.radio(screen.chosen == Some(index), text).clicked() {
                choose = Some(index);
            }
        }
        if let Some(index) = choose {
            self.choose_tally_company(index);
        }
        let Some(index) = self.migration_screen.chosen else {
            return;
        };
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            date_field(ui, "Books from", &mut self.migration_screen.from);
            date_field(ui, "Copy vouchers up to", &mut self.migration_screen.to);
        });
        let Some(target) = self.migration_target(ui) else {
            return;
        };
        ui.add_space(8.0);
        if theme::primary_button(ui, "Copy this company").clicked() {
            let screen = &mut self.migration_screen;
            let company = screen.companies[index].name.clone();
            let link = TallyLink {
                host: screen.host.trim().to_owned(),
                port: screen.port.trim().parse().unwrap_or(9000),
            };
            let (from, to) = (screen.from.trim().to_owned(), screen.to.trim().to_owned());
            let options = MigrationOptions {
                target,
                books_from: Some(from.clone()),
                source: format!("{company} on {}:{}", link.host, link.port),
            };
            let database = self.database_path.clone();
            let user = self.store.signed_in();
            screen.error.clear();
            screen.job = Some(spawn(
                move |sender, stop| {
                    let result = copy(
                        (&database, user),
                        |progress| link.read_company(&company, &from, &to, progress),
                        options,
                        &sender,
                        &stop,
                    );
                    let _ = sender.send(Event::Finished(result.map_err(|e| e.to_string())));
                },
                "Connecting to Tally",
            ));
        }
    }

    fn file_source(&mut self, ui: &mut egui::Ui) {
        let p = theme::ui_palette(ui);
        ui.label(
            RichText::new("In Tally choose Export > Masters (all masters, XML) and Export > Transactions (XML) for the whole period, then add both files. Several files, such as one per year, can be added together.")
                .color(p.text_muted),
        );
        ui.add_space(6.0);
        let screen = &mut self.migration_screen;
        let mut remove = None;
        for (index, path) in screen.files.iter().enumerate() {
            ui.horizontal(|ui| {
                ui.label(path.display().to_string());
                if theme::ghost_button(ui, "Remove").clicked() {
                    remove = Some(index);
                }
            });
        }
        if let Some(index) = remove {
            screen.files.remove(index);
        }
        if ui.button("Add files…").clicked() {
            for path in dialogs::open_files("Tally exports", "Tally XML", &["xml"]) {
                if !screen.files.contains(&path) {
                    screen.files.push(path);
                }
            }
        }
        if screen.files.is_empty() {
            return;
        }
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            date_field(ui, "Books from", &mut screen.from);
            ui.label(
                RichText::new("Leave blank to use the date in the export, or 1 April before the first voucher.")
                    .color(p.text_muted),
            );
        });
        let Some(target) = self.migration_target(ui) else {
            return;
        };
        ui.add_space(8.0);
        if theme::primary_button(ui, "Copy into Balance").clicked() {
            let screen = &mut self.migration_screen;
            let files = screen.files.clone();
            let names: Vec<_> = files
                .iter()
                .filter_map(|path| path.file_name())
                .map(|name| name.to_string_lossy().into_owned())
                .collect();
            let from = screen.from.trim();
            let options = MigrationOptions {
                target,
                books_from: (!from.is_empty()).then(|| from.to_owned()),
                source: names.join(", "),
            };
            let database = self.database_path.clone();
            let user = self.store.signed_in();
            screen.error.clear();
            screen.job = Some(spawn(
                move |sender, stop| {
                    let read = |progress: &mut dyn FnMut(&str, f32) -> bool| {
                        let mut data = TallyData::default();
                        for (index, path) in files.iter().enumerate() {
                            let name = path.display();
                            let done = index as f32 / files.len() as f32;
                            if !progress(&format!("Reading {name}"), done) {
                                return Err(balance::Error::Validation("Stopped".into()));
                            }
                            let bytes = std::fs::read(path).map_err(|e| {
                                balance::Error::Validation(format!("Cannot read {name}: {e}"))
                            })?;
                            data.read(&bytes)
                                .map_err(|e| balance::Error::Validation(format!("{name}: {e}")))?;
                        }
                        Ok(data)
                    };
                    let result = copy((&database, user), read, options, &sender, &stop);
                    let _ = sender.send(Event::Finished(result.map_err(|e| e.to_string())));
                },
                "Reading files",
            ));
        }
    }

    /// Where the records go. None while the choice is incomplete.
    fn migration_target(&mut self, ui: &mut egui::Ui) -> Option<Target> {
        let companies = self.store.companies().unwrap_or_default();
        let screen = &mut self.migration_screen;
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label("Copy into");
            let current = screen
                .into
                .and_then(|id| companies.iter().find(|c| c.id == id))
                .map_or("A new company", |c| c.name.as_str());
            egui::ComboBox::from_id_salt("migration target")
                .selected_text(current)
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut screen.into, None, "A new company");
                    for company in &companies {
                        ui.selectable_value(&mut screen.into, Some(company.id), &company.name);
                    }
                });
            if screen.into.is_none() {
                ui.add(
                    egui::TextEdit::singleline(&mut screen.name)
                        .hint_text("Company name")
                        .desired_width(260.0),
                );
            } else {
                ui.label("Records copied earlier are recognised and left alone.");
            }
        });
        match screen.into {
            Some(id) => Some(Target::Existing(id)),
            None if screen.name.trim().is_empty() => None,
            None => Some(Target::New(screen.name.trim().to_owned())),
        }
    }

    fn migration_history(&mut self, ui: &mut egui::Ui) {
        let runs = match self.store.migration_runs() {
            Ok(runs) if runs.is_empty() => return,
            Ok(runs) => runs,
            Err(error) => return self.failure(error),
        };
        let companies = self.store.companies().unwrap_or_default();
        theme::section(ui, "Earlier migrations");
        let mut table = ReportTable::new(
            "Migrations",
            "",
            "",
            &[
                ("Finished (UTC)", ColumnKind::Text),
                ("Company", ColumnKind::Text),
                ("Source", ColumnKind::Text),
            ],
        );
        for run in &runs {
            let name = companies
                .iter()
                .find(|c| c.id == run.company)
                .map_or("", |c| c.name.as_str());
            table.push_styled(
                vec![
                    run.finished_at.as_str().into(),
                    name.into(),
                    run.source.as_str().into(),
                ],
                RowStyle::Normal,
                0,
                Some(run.id),
            );
        }
        if let Some(row) = table_ui::show(ui, "migrations", &table, 260.0) {
            self.migration_screen.run = Some(runs[row].id);
            self.migration_screen.view = View::Summary;
        }
    }

    fn migration_result(&mut self, ui: &mut egui::Ui, id: i64) {
        let loaded = (|| -> balance::Result<_> {
            Ok((
                self.store
                    .migration_runs()?
                    .into_iter()
                    .find(|r| r.id == id),
                self.store.migration_counts(id)?,
                self.store.migration_checks(id)?,
                self.store.migration_exceptions(id)?,
            ))
        })();
        let (run, counts, checks, exceptions) = match loaded {
            Ok((Some(run), counts, checks, exceptions)) => (run, counts, checks, exceptions),
            Ok(_) => {
                self.migration_screen.run = None;
                return;
            }
            Err(error) => {
                self.migration_screen.run = None;
                return self.failure(error);
            }
        };
        let company = self
            .store
            .companies()
            .unwrap_or_default()
            .into_iter()
            .find(|c| c.id == run.company)
            .map_or(String::new(), |c| c.name);
        ui.horizontal(|ui| {
            if ui.button("← Back").clicked() {
                self.migration_screen.run = None;
            }
            if theme::primary_button(ui, format!("Open {company}")).clicked() {
                self.switch_company(run.company);
                if self.company == Some(run.company) {
                    self.navigate(Page::Home);
                }
            }
        });
        ui.add_space(8.0);
        let wrong = checks.iter().filter(|c| c.tally != c.books).count();
        let failed = exceptions
            .iter()
            .filter(|e| e.severity == "Not imported" && !e.resolved)
            .count();
        let (vouchers, records): (Vec<_>, Vec<_>) = counts.iter().partition(|c| {
            !matches!(
                c.kind.as_str(),
                "Groups"
                    | "Cost centres"
                    | "Voucher types"
                    | "Ledgers"
                    | "Units"
                    | "Godowns"
                    | "Stock groups"
                    | "Stock items"
            )
        });
        let width = ((ui.available_width() - 36.0) / 4.0).max(150.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 12.0;
            let sum = |rows: &[&balance::migration::MigrationCount]| -> usize {
                rows.iter().map(|c| c.added).sum()
            };
            theme::stat_tile(
                ui,
                width,
                "Vouchers copied",
                &sum(&vouchers).to_string(),
                &format!(
                    "of {} found",
                    vouchers.iter().map(|c| c.found).sum::<usize>()
                ),
                theme::Tone::Neutral,
            );
            theme::stat_tile(
                ui,
                width,
                "Masters added",
                &sum(&records).to_string(),
                "ledgers, items and other lists",
                theme::Tone::Neutral,
            );
            let (value, note, tone) = if checks.is_empty() {
                (
                    "Not checked".to_owned(),
                    "the files hold no closing balances",
                    theme::Tone::Warning,
                )
            } else if wrong == 0 {
                (
                    format!("{} match", checks.len()),
                    "every closing balance agrees",
                    theme::Tone::Success,
                )
            } else {
                (
                    format!("{wrong} differ"),
                    "see Balances",
                    theme::Tone::Danger,
                )
            };
            theme::stat_tile(ui, width, "Balances", &value, note, tone);
            theme::stat_tile(
                ui,
                width,
                "Needs attention",
                &failed.to_string(),
                if failed == 0 {
                    "everything was copied"
                } else {
                    "see Exceptions"
                },
                if failed == 0 {
                    theme::Tone::Success
                } else {
                    theme::Tone::Danger
                },
            );
        });
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            let view = &mut self.migration_screen.view;
            ui.selectable_value(view, View::Summary, "Summary");
            ui.selectable_value(view, View::Balances, format!("Balances ({})", checks.len()));
            ui.selectable_value(
                view,
                View::Exceptions,
                format!("Exceptions ({})", exceptions.len()),
            );
        });
        ui.add_space(6.0);
        let when = format!("{}, finished {} UTC", run.source, run.finished_at);
        let (table, id) = match self.migration_screen.view {
            View::Summary => {
                let mut table = ReportTable::new(
                    "Migration summary",
                    &company,
                    &when,
                    &[
                        ("Records", ColumnKind::Text),
                        ("Found", ColumnKind::Count),
                        ("Copied", ColumnKind::Count),
                        ("Already here", ColumnKind::Count),
                        ("Kept unposted", ColumnKind::Count),
                        ("Not copied", ColumnKind::Count),
                    ],
                );
                for c in &counts {
                    table.push(vec![
                        c.kind.as_str().into(),
                        c.found.into(),
                        c.added.into(),
                        c.present.into(),
                        c.retained.into(),
                        c.failed.into(),
                    ]);
                }
                table.notes.push("Optional, memorandum, reversing and cancelled vouchers are kept with their details but do not affect the accounts, as in Tally.".into());
                (table, "migration summary")
            }
            View::Balances => {
                let mut table = ReportTable::new(
                    "Balance check",
                    &company,
                    &when,
                    &[
                        ("Name", ColumnKind::Text),
                        ("Kind", ColumnKind::Text),
                        ("Tally", ColumnKind::Text),
                        ("Balance", ColumnKind::Text),
                        ("Result", ColumnKind::Text),
                    ],
                );
                for c in &checks {
                    let show = |value: i64| -> Cell {
                        if c.kind != "Stock" {
                            let side = if value < 0 { "Cr" } else { "Dr" };
                            format!(
                                "{} {side}",
                                theme::amount(i128::from(value.abs()), Some("INR"))
                            )
                            .into()
                        } else {
                            balance::inventory::format_quantity(value.into()).into()
                        }
                    };
                    table.push(vec![
                        c.name.as_str().into(),
                        c.kind.as_str().into(),
                        show(c.tally),
                        show(c.books),
                        if c.tally == c.books {
                            "Matches"
                        } else {
                            "Differs"
                        }
                        .into(),
                    ]);
                }
                (table, "migration balances")
            }
            View::Exceptions => {
                let mut table = ReportTable::new(
                    "Migration exceptions",
                    &company,
                    &when,
                    &[
                        ("Record", ColumnKind::Text),
                        ("Date", ColumnKind::Date),
                        ("Reason", ColumnKind::Text),
                        ("Status", ColumnKind::Text),
                    ],
                );
                for e in &exceptions {
                    table.push_styled(
                        vec![
                            e.name.as_str().into(),
                            e.date.clone().into(),
                            e.reason.as_str().into(),
                            if e.resolved {
                                "Dealt with"
                            } else {
                                e.severity.as_str()
                            }
                            .into(),
                        ],
                        RowStyle::Normal,
                        0,
                        Some(e.id),
                    );
                }
                (table, "migration exceptions")
            }
        };
        if let Some(result) = table_ui::export_bar(ui, &table) {
            match result {
                Ok(message) => self.message = message,
                Err(error) => self.failure(error),
            }
        }
        if let Some(row) = table_ui::show(ui, id, &table, 420.0) {
            self.migration_screen.exception = Some(exceptions[row].id);
        }
        let picked = self
            .migration_screen
            .exception
            .and_then(|id| exceptions.iter().find(|e| e.id == id));
        if let Some(e) = picked.filter(|_| self.migration_screen.view == View::Exceptions) {
            theme::section(ui, &e.name);
            ui.label(&e.reason);
            let mut resolved = e.resolved;
            if ui
                .checkbox(&mut resolved, "I have dealt with this")
                .changed()
            {
                if let Err(error) = self.store.resolve_migration_exception(e.id, resolved) {
                    self.failure(error);
                }
            }
            if !e.xml.is_empty() {
                ui.collapsing("Original record", |ui| {
                    ui.add(
                        egui::TextEdit::multiline(&mut e.xml.as_str())
                            .font(egui::TextStyle::Monospace)
                            .desired_width(f32::INFINITY),
                    );
                });
            }
        }
    }
}
