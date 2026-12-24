//! Screens drawn from the command list: the report centre, GST, bank
//! statements and every other action.
use crate::{dialogs, shell, table_ui, theme, App, Page};
use balance::{
    cli::forms::{self, Answer, Form, Input, Source},
    tables::{Cell, ColumnKind, ReportTable},
};
use eframe::egui::{self, RichText};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap};

/// The commands of a screen under their headings, with the names shown.
type Menu = &'static [(&'static str, &'static [(&'static str, &'static str)])];

const REPORTS: Menu = &[
    (
        "Statements",
        &[
            ("report balance-sheet", "Balance sheet"),
            ("report profit-loss", "Profit and loss"),
            ("report trial-balance", "Trial balance"),
            ("report cash-flow", "Cash flow"),
            ("report funds-flow", "Funds flow"),
            ("report ratios", "Ratios"),
            ("combined report", "Several companies"),
            ("company link", "Ledger for another company"),
            ("company links", "Ledgers for other companies"),
        ],
    ),
    (
        "Books",
        &[
            ("report day-book", "Day book"),
            ("report ledger", "Ledger statement"),
            ("report register", "Registers by month"),
            ("ledger list", "Ledger balances"),
            ("report exceptions", "Exceptions"),
            ("held list", "Held vouchers"),
            ("attachment list", "Attachments"),
        ],
    ),
    (
        "Money owed",
        &[
            ("report outstanding", "Outstanding bills"),
            ("report ageing", "Ageing"),
            ("report interest", "Interest on late bills"),
            ("advance list", "Advances"),
            ("currency balances", "Foreign currency"),
            ("letter reminder", "Payment reminders"),
            ("letter confirmation", "Balance confirmations"),
        ],
    ),
    (
        "Buying and selling",
        &[
            ("report profit", "Profit on sales"),
            ("report trade", "Purchases and sales"),
            ("report reorder", "Items to order"),
            ("report msme", "Dues to small enterprises"),
            ("report msme-form", "MSME Form 1"),
            ("ledger msme", "Mark a small enterprise"),
        ],
    ),
    (
        "Stock",
        &[
            ("report stock", "Stock summary"),
            ("report stock-ageing", "Stock ageing"),
            ("item movements", "Item movements"),
            ("item list", "Quantities"),
            ("order pending", "Pending orders"),
            ("job list", "Job work orders"),
            ("job stock", "Material under job work"),
            ("price list", "Price list"),
        ],
    ),
    (
        "Office",
        &[
            ("centre report", "Cost centres"),
            ("budget report", "Budget"),
            ("payroll list", "Salaries"),
            ("payroll sheet", "Pay sheet"),
            ("payroll slip", "Payslip"),
            ("payroll pf-file", "Provident fund file"),
            ("payroll esi", "ESI contribution"),
            ("payroll income-tax", "Income tax on salaries"),
            ("payroll transfer", "Bank transfer list"),
            ("employee details", "UAN, PAN and bank account"),
            ("pay-head use", "What a pay head is for"),
        ],
    ),
];

const GST: Menu = &[
    (
        "Returns",
        &[
            ("gst gstr3b", "GSTR-3B"),
            ("gst gstr1", "GSTR-1"),
            ("gst check", "Check documents"),
            ("gst reverse-charge", "Reverse charge to post"),
            ("gst post-reverse-charge", "Post reverse charge"),
            ("gst match", "Match GSTR-2B"),
        ],
    ),
    (
        "Files for the portal",
        &[
            ("gst gstr1-file", "GSTR-1 file"),
            ("gst gstr3b-file", "GSTR-3B file"),
            ("gst einvoice", "E-invoice file"),
            ("gst eway", "E-way bill file"),
            ("gst record", "Save IRN and e-way number"),
        ],
    ),
    (
        "TDS and TCS",
        &[
            ("tds list", "Tax deducted or collected"),
            ("tds deduct", "Record a bill"),
            ("tds deposit", "Deposit with a challan"),
            ("payroll pay-tax", "Deposit tax on salaries"),
            ("tds return-check", "Check a quarterly statement"),
            ("tds return-file", "Quarterly statement file"),
            ("tds deductor", "TAN and person responsible"),
            ("tds sections", "Sections and rates"),
            ("tds section", "Change a section"),
            ("tds setup", "Add common sections"),
        ],
    ),
    (
        "Setup",
        &[
            ("gst rates", "Rates"),
            ("gst set-rate", "Set a rate"),
            ("gst registrations", "GSTINs of the company"),
            ("gst set-registration", "Add a GSTIN"),
            ("invoice print", "Print a tax invoice"),
            ("company print-setup", "Logo, terms and UPI on invoices"),
        ],
    ),
];

const BANK: Menu = &[
    (
        "Statements",
        &[
            ("bank import", "Import a statement"),
            ("bank lines", "Statement lines"),
            ("bank match", "Match"),
            ("bank enter", "Enter a missing voucher"),
            ("bank reconcile", "Reconciliation"),
            ("bank clear", "Set a clearing date"),
            ("bank unmatch", "Undo a match"),
        ],
    ),
    (
        "Payments",
        &[
            ("bank payments", "Payments to send"),
            ("ledger update", "Account of a supplier"),
        ],
    ),
    (
        "Cheques",
        &[
            ("cheque list", "Cheques and transfers"),
            ("cheque set", "Record a cheque"),
            ("cheque print", "Print a cheque"),
        ],
    ),
];

const ACCESS: Menu = &[
    (
        "Users",
        &[
            ("user list", "Users and roles"),
            ("user create", "Add a user"),
            ("user update", "Change a role"),
            ("user password", "Set a password"),
        ],
    ),
    (
        "Audit log",
        &[
            ("audit list", "Changes"),
            ("audit verify", "Check for tampering"),
        ],
    ),
    (
        "Encryption",
        &[
            ("database encrypt", "Encrypt or change the passphrase"),
            ("database decrypt", "Remove the encryption"),
        ],
    ),
];

enum Draft {
    Text(String),
    Flag(bool),
    Rows(Vec<Vec<String>>),
}

enum Shown {
    Table(ReportTable),
    Facts {
        facts: Vec<(String, String)>,
        tables: Vec<ReportTable>,
        json: Value,
    },
    Page(String),
    Text(String),
}

type Drafts = BTreeMap<&'static str, Draft>;

/// One screen: what is chosen, the form as filled in, and the last result.
pub(crate) struct Desk {
    form: Form,
    drafts: Drafts,
    shown: Option<Result<Shown, String>>,
    rehearsed: bool,
    search: String,
    /// Reports to return to after following a row.
    trail: Vec<(Form, Map<String, Value>)>,
    names: HashMap<Source, Vec<(i64, String)>>,
}

impl Desk {
    fn open(name: &str, values: &Map<String, Value>) -> Option<Self> {
        let form = forms::forms().into_iter().find(|form| form.name == name)?;
        let drafts = form
            .fields
            .iter()
            .map(|field| {
                let given = values.get(field.name);
                let text = given.and_then(Value::as_str).unwrap_or_default().to_owned();
                let draft = match &field.input {
                    Input::Flag => Draft::Flag(given == Some(&json!(true))),
                    Input::Pairs(..) => Draft::Rows(vec![vec![String::new(); 2]]),
                    Input::Rows(_, keys) => Draft::Rows(vec![vec![String::new(); keys.len() + 1]]),
                    Input::Choice(options) if field.required && text.is_empty() => {
                        Draft::Text(options[0].to_owned())
                    }
                    _ => Draft::Text(text),
                };
                (field.name, draft)
            })
            .collect();
        Some(Self {
            form,
            drafts,
            shown: None,
            rehearsed: false,
            search: String::new(),
            trail: Vec::new(),
            names: HashMap::new(),
        })
    }

    pub(crate) fn refresh(&mut self) {
        self.names.clear();
        if !self.form.writes {
            self.shown = None;
        }
    }

    /// The form in the shape a command takes.
    fn values(&self) -> Map<String, Value> {
        let mut values = Map::new();
        for field in &self.form.fields {
            let value = match (&self.drafts[field.name], &field.input) {
                (Draft::Flag(on), _) => on.then(|| json!(true)),
                (Draft::Text(text), _) => (!text.trim().is_empty()).then(|| json!(text.trim())),
                (Draft::Rows(rows), input) => {
                    let rows: Vec<Value> = rows
                        .iter()
                        .filter(|row| row.iter().any(|cell| !cell.trim().is_empty()))
                        .map(|row| match input {
                            Input::Rows(source, keys) => {
                                let mut object = Map::new();
                                // The key the command knows the first column by.
                                let first = if *source == Source::PayHead {
                                    "head"
                                } else {
                                    "item"
                                };
                                for (key, cell) in std::iter::once(&first).chain(keys).zip(row) {
                                    if !cell.trim().is_empty() {
                                        object.insert((*key).into(), json!(cell.trim()));
                                    }
                                }
                                Value::Object(object)
                            }
                            _ => json!(format!("{}={}", row[0].trim(), row[1].trim())),
                        })
                        .collect();
                    (!rows.is_empty()).then_some(Value::Array(rows))
                }
            };
            if let Some(value) = value {
                values.insert(field.name.into(), value);
            }
        }
        values
    }

    fn complete(&self) -> bool {
        let values = self.values();
        self.form
            .fields
            .iter()
            .all(|field| !field.required || values.contains_key(field.name))
    }
}

fn label(name: &str) -> String {
    match name {
        "hsn" | "gstin" | "pan" | "irn" | "sql" => name.to_uppercase(),
        "qty" => "Quantity".into(),
        "as-of" => "As at".into(),
        "gst-rate" => "GST rate %".into(),
        "no-gst" => "No GST".into(),
        "place-of-supply" => "Place of supply".into(),
        "line" => "Lines".into(),
        _ => sentence(name),
    }
}

/// The name of a command on screen.
fn title(command: &str) -> String {
    if command == "voucher show" {
        return "Voucher".into();
    }
    [REPORTS, GST, BANK, ACCESS]
        .into_iter()
        .flatten()
        .flat_map(|(_, items)| *items)
        .find(|(name, _)| *name == command)
        .map_or_else(
            || sentence(&command.replacen(' ', ": ", 1)),
            |(_, title)| (*title).into(),
        )
}

fn sentence(text: &str) -> String {
    let text = text.replace(['-', '_'], " ");
    let mut letters = text.chars();
    letters
        .next()
        .map(|first| first.to_uppercase().chain(letters).collect())
        .unwrap_or_default()
}

/// Where a click on a row leads.
fn follow(command: &str) -> Option<(&'static str, &'static str)> {
    match command {
        "report trial-balance"
        | "report profit-loss"
        | "report balance-sheet"
        | "report outstanding"
        | "report ageing"
        | "budget report"
        | "ledger list" => Some(("report ledger", "ledger")),
        "report msme" | "report msme-form" => Some(("report ledger", "ledger")),
        "report stock" | "report reorder" | "item list" => Some(("item movements", "item")),
        "report day-book" | "report ledger" | "voucher list" | "bank reconcile" => {
            Some(("voucher show", "voucher"))
        }
        _ => None,
    }
}

fn plain(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        Value::Bool(yes) => if *yes { "Yes" } else { "No" }.into(),
        Value::Array(list) => list.iter().map(plain).collect::<Vec<_>>().join(", "),
        other => other.to_string(),
    }
}

fn shown(answer: Answer, command: &str, company: &str) -> Shown {
    match answer {
        Answer::Page(html) => Shown::Page(html),
        Answer::Text(text) => Shown::Text(text),
        Answer::Table(mut table) => {
            if follow(command).is_none() {
                // Other tables lead to a voucher when they name one.
                let column = table.columns.iter().position(|c| c.name == "Voucher");
                for row in &mut table.rows {
                    row.key = match column.map(|at| &row.cells[at]) {
                        Some(Cell::Number(id)) => i64::try_from(*id).ok(),
                        _ => None,
                    };
                }
            }
            Shown::Table(table)
        }
        Answer::Value(json) => {
            let mut facts = Vec::new();
            let mut tables = Vec::new();
            for (key, value) in json.as_object().into_iter().flatten() {
                let rows: Vec<&Map<String, Value>> = value
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_object)
                    .collect();
                if rows.is_empty() {
                    let text = match value {
                        Value::Object(_) => continue,
                        value => plain(value),
                    };
                    if !text.is_empty() {
                        facts.push((sentence(key), text));
                    }
                    continue;
                }
                let mut names: Vec<&String> = Vec::new();
                for name in rows.iter().flat_map(|row| row.keys()) {
                    if !names.contains(&name) {
                        names.push(name);
                    }
                }
                let headings: Vec<String> = names.iter().map(|name| sentence(name)).collect();
                let columns: Vec<(&str, ColumnKind)> = headings
                    .iter()
                    .map(|name| (name.as_str(), ColumnKind::Text))
                    .collect();
                let mut table = ReportTable::new(&sentence(key), company, "", &columns);
                for row in rows {
                    table.push(
                        names
                            .iter()
                            .map(|name| row.get(*name).map(plain).into())
                            .collect(),
                    );
                }
                tables.push(table);
            }
            Shown::Facts {
                facts,
                tables,
                json,
            }
        }
    }
}

/// A text box that suggests names while typing. The arrow keys move through
/// the names, and Enter or Tab takes the marked one.
pub(crate) fn name_box(
    ui: &mut egui::Ui,
    id: egui::Id,
    text: &mut String,
    names: &[(i64, String)],
    width: f32,
) -> egui::Response {
    #[derive(Clone, Default)]
    struct State {
        held: bool,
        marked: Option<usize>,
        typed: String,
        /// A name that is already filled in shows no list until it is touched.
        quiet: bool,
    }
    let popup = id.with("names");
    let mut state: State = ui.data(|data| data.get_temp(popup)).unwrap_or_default();
    let mut step = 0_isize;
    if ui.memory(|memory| memory.has_focus(id)) {
        ui.input_mut(|input| {
            let none = egui::Modifiers::NONE;
            step += input.count_and_consume_key(none, egui::Key::ArrowDown) as isize;
            step -= input.count_and_consume_key(none, egui::Key::ArrowUp) as isize;
        });
    }
    let edit = ui.add_sized(
        [width, 23.0],
        egui::TextEdit::singleline(text)
            .id(id)
            .hint_text("Type to search"),
    );
    if !edit.has_focus() && !edit.lost_focus() && !state.held {
        return edit;
    }
    let typed = text.trim().to_lowercase();
    let exact = names.iter().any(|(_, name)| name.to_lowercase() == typed);
    let mut matches: Vec<&str> = names
        .iter()
        .map(|(_, name)| name.as_str())
        .filter(|name| exact || name.to_lowercase().contains(&typed))
        .collect();
    matches.sort_by_key(|name| {
        let name = name.to_lowercase();
        (exact && name != typed, !name.starts_with(&typed))
    });
    matches.truncate(200);
    if state.typed != typed || edit.gained_focus() {
        state.marked = None;
        state.quiet = exact && !edit.changed();
        state.typed.clone_from(&typed);
    }
    state.quiet &= step == 0 && !edit.clicked();
    if step != 0 && !matches.is_empty() {
        let last = matches.len() - 1;
        let from = state.marked.or((!typed.is_empty()).then_some(0));
        state.marked = Some(match from {
            Some(at) => at.saturating_add_signed(step).min(last),
            None => 0,
        });
    }
    let marked = state
        .marked
        .or((!typed.is_empty() && !matches.is_empty()).then_some(0));
    let mut keep = false;
    if (edit.has_focus() && !state.quiet) || state.held {
        let area = egui::Area::new(popup)
            .order(egui::Order::Foreground)
            .fixed_pos(edit.rect.left_bottom() + egui::vec2(0.0, 3.0))
            .show(ui.ctx(), |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.set_width(width.max(220.0));
                    egui::ScrollArea::vertical()
                        .max_height(240.0)
                        .show(ui, |ui| {
                            ui.with_layout(
                                egui::Layout::top_down_justified(egui::Align::Min),
                                |ui| {
                                    if matches.is_empty() {
                                        ui.weak(if names.is_empty() {
                                            "Nothing to choose yet"
                                        } else {
                                            "No match"
                                        });
                                    }
                                    for (index, name) in matches.iter().enumerate() {
                                        let row = ui.selectable_label(marked == Some(index), *name);
                                        if step != 0 && marked == Some(index) {
                                            row.scroll_to_me(None);
                                        }
                                        if row.clicked() {
                                            *text = (*name).to_owned();
                                            return true;
                                        }
                                    }
                                    false
                                },
                            )
                            .inner
                        })
                        .inner
                })
            });
        let picked = area.inner.inner;
        keep = !picked && area.response.contains_pointer();
        if picked {
            ui.memory_mut(|memory| memory.surrender_focus(id));
        }
    }
    let left = edit.lost_focus()
        && !keep
        && ui.input(|input| {
            input.key_pressed(egui::Key::Enter) || input.key_pressed(egui::Key::Tab)
        });
    if left && (!exact || state.marked.is_some()) {
        if let Some(name) = marked.and_then(|at| matches.get(at)) {
            *text = (*name).to_owned();
        }
    }
    state.held = keep;
    ui.data_mut(|data| data.insert_temp(popup, state));
    edit
}

impl App {
    /// Show a screen with one of its commands chosen.
    pub(crate) fn open_desk(&mut self, page: Page, name: &str) {
        if let Some(desk) = Desk::open(name, &Map::new()) {
            self.desks.insert(page, desk);
            self.navigate(page);
        }
    }

    pub(crate) fn desk_page(&mut self, ui: &mut egui::Ui, company: i64) {
        let page = self.page;
        let menu = match page {
            Page::Gst => GST,
            Page::BankStatements => BANK,
            Page::Access => ACCESS,
            Page::Actions => &[],
            _ => REPORTS,
        };
        let first = menu
            .first()
            .map_or("ledger create", |(_, items)| items[0].0);
        let mut desk = match self.desks.remove(&page) {
            Some(desk) => desk,
            None => match Desk::open(first, &Map::new()) {
                Some(desk) => desk,
                None => return,
            },
        };
        let mut chosen = None;
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(
                egui::vec2(210.0, ui.available_height()),
                egui::Layout::top_down_justified(egui::Align::Min),
                |ui| chosen = menu_list(ui, menu, &mut desk),
            );
            ui.add_space(14.0);
            ui.vertical(|ui| {
                ui.set_width(ui.available_width());
                self.desk_form(ui, company, &mut desk);
            });
        });
        if let Some(name) = chosen {
            let mut values = desk.values();
            // The period and other shared fields carry over to the next report.
            let writes = desk.form.writes;
            let search = std::mem::take(&mut desk.search);
            if let Some(mut next) = Desk::open(name, &Map::new()) {
                if !next.form.writes && !writes {
                    values.retain(|key, _| {
                        matches!(key.as_str(), "from" | "to" | "as-of" | "month" | "bank")
                    });
                    next = Desk::open(name, &values).unwrap_or(next);
                }
                next.search = search;
                desk = next;
            }
        }
        self.desks.entry(page).or_insert(desk);
    }

    fn desk_run(&mut self, company: i64, desk: &mut Desk, rehearse: bool) {
        let name = desk.form.name;
        let answer = forms::submit(
            &mut self.store,
            &self.database_path,
            company,
            name,
            &desk.values(),
            rehearse,
        );
        desk.rehearsed = rehearse;
        let saved = desk.form.writes && !rehearse;
        match answer {
            Ok(answer) => {
                let shown = shown(answer, name, &self.company_name);
                if saved {
                    if let Shown::Facts { json, .. } = &shown {
                        self.message = json["message"].as_str().unwrap_or("Saved").to_owned();
                    }
                    self.shell.dashboard = None;
                    if let Some(mut next) = Desk::open(name, &Map::new()) {
                        next.search = std::mem::take(&mut desk.search);
                        *desk = next;
                    }
                }
                desk.shown = Some(Ok(shown));
            }
            Err(error) => desk.shown = Some(Err(error.to_string())),
        }
    }

    fn desk_form(&mut self, ui: &mut egui::Ui, company: i64, desk: &mut Desk) {
        let p = theme::ui_palette(ui);
        let title = title(desk.form.name);
        ui.horizontal(|ui| {
            if !desk.trail.is_empty() && ui.button("← Back").clicked() {
                if let Some((form, values)) = desk.trail.pop() {
                    if let Some(mut earlier) = Desk::open(form.name, &values) {
                        earlier.trail = std::mem::take(&mut desk.trail);
                        earlier.search = std::mem::take(&mut desk.search);
                        *desk = earlier;
                    }
                }
            }
            ui.label(
                RichText::new(&title)
                    .font(theme::semibold(18.0))
                    .color(p.text),
            );
        });
        if desk.form.about != title {
            ui.label(RichText::new(desk.form.about).color(p.text_muted));
        }
        ui.add_space(8.0);
        let mut changed = self.desk_fields(ui, company, desk);
        ui.add_space(6.0);
        if desk.form.writes {
            let ready = desk.complete();
            ui.horizontal(|ui| {
                let verb = desk.form.name.rsplit(' ').next().unwrap_or_default();
                let save = ui
                    .add_enabled_ui(ready, |ui| theme::primary_button(ui, sentence(verb)))
                    .inner;
                let preview = ui
                    .add_enabled(ready, egui::Button::new("Try without saving"))
                    .on_hover_text("Does the work on a copy of the books and shows the result");
                if save.clicked() {
                    self.desk_run(company, desk, false);
                } else if preview.clicked() {
                    self.desk_run(company, desk, true);
                }
                if !ready {
                    ui.weak("Fill in the fields marked with *");
                }
            });
        } else {
            changed |= desk.shown.is_none() && ui.memory(|memory| memory.focused().is_none());
            if desk.complete() {
                // Files are only read when asked for.
                let quiet = !desk.form.fields.iter().any(|f| f.input == Input::File);
                let asked = ui.button("Show").clicked();
                if asked || (changed && quiet) {
                    self.desk_run(company, desk, false);
                }
            } else {
                ui.weak("Fill in the fields marked with *");
            }
        }
        ui.add_space(8.0);
        self.desk_result(ui, desk);
    }

    /// Returns true when the form was changed and the change is finished.
    fn desk_fields(&mut self, ui: &mut egui::Ui, company: i64, desk: &mut Desk) -> bool {
        let p = theme::ui_palette(ui);
        let mut settled = false;
        let Desk {
            form,
            drafts,
            names,
            ..
        } = desk;
        let mut known = |store: &balance::Store, source: Source| {
            names
                .entry(source)
                .or_insert_with(|| forms::suggestions(store, company, source).unwrap_or_default())
                .clone()
        };
        let period = form
            .fields
            .iter()
            .any(|f| f.name == "from" && f.input == Input::Date);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(12.0, 8.0);
            for field in &form.fields {
                let Some(draft) = drafts.get_mut(field.name) else {
                    continue;
                };
                if let Draft::Rows(_) = draft {
                    continue;
                }
                let id = ui.id().with((form.name, field.name));
                ui.allocate_ui_with_layout(
                    egui::vec2(200.0, 48.0),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        ui.spacing_mut().item_spacing.y = 3.0;
                        let mut name = label(field.name);
                        if field.required {
                            name.push_str(" *");
                        }
                        if !matches!(draft, Draft::Flag(_)) {
                            ui.label(RichText::new(&name).size(12.5).color(p.text_muted));
                        }
                        let response = match (draft, &field.input) {
                            (Draft::Flag(on), _) => {
                                ui.add_space(18.0);
                                let response = ui.checkbox(on, name);
                                settled |= response.changed();
                                response
                            }
                            (Draft::Text(text), Input::Choice(options)) => {
                                let shown = if text.is_empty() {
                                    "Default".to_owned()
                                } else {
                                    sentence(text)
                                };
                                egui::ComboBox::from_id_salt(id)
                                    .selected_text(shown)
                                    .width(184.0)
                                    .show_ui(ui, |ui| {
                                        if !field.required {
                                            settled |= ui
                                                .selectable_value(text, String::new(), "Default")
                                                .changed();
                                        }
                                        for option in *options {
                                            settled |= ui
                                                .selectable_value(
                                                    text,
                                                    (*option).to_owned(),
                                                    sentence(option),
                                                )
                                                .changed();
                                        }
                                    })
                                    .response
                            }
                            (Draft::Text(text), Input::Name(source)) => {
                                let before = text.clone();
                                let list = known(&self.store, *source);
                                let response = name_box(ui, id, text, &list, 184.0);
                                settled |= response.lost_focus()
                                    || (*text != before && !response.changed());
                                response
                            }
                            (Draft::Text(text), Input::File) => {
                                ui.horizontal(|ui| {
                                    let response = ui.add(
                                        egui::TextEdit::singleline(text)
                                            .id(id)
                                            .desired_width(112.0),
                                    );
                                    if ui.button("Browse").clicked() {
                                        let kind = if matches!(
                                            form.name,
                                            "bank import" | "sheet import"
                                        ) {
                                            ("Excel or CSV file", ["xlsx", "xls", "csv", "txt"])
                                        } else {
                                            ("JSON file", ["json", "txt", "json", "txt"])
                                        };
                                        if let Some(path) =
                                            dialogs::open_files("Choose a file", kind.0, &kind.1)
                                                .first()
                                        {
                                            *text = path.display().to_string();
                                            settled = true;
                                        }
                                    }
                                    response
                                })
                                .inner
                            }
                            (Draft::Text(text), input) => {
                                let hint = match (input, field.name) {
                                    (Input::Date, _) => "YYYY-MM-DD",
                                    (Input::Amount, _) => "0.00",
                                    (_, "month") => "YYYY-MM",
                                    _ => "",
                                };
                                let response = ui.add(
                                    egui::TextEdit::singleline(text)
                                        .id(id)
                                        .password(field.input == Input::Secret)
                                        .hint_text(hint)
                                        .desired_width(184.0),
                                );
                                settled |= response.lost_focus();
                                response
                            }
                            (Draft::Rows(_), _) => return,
                        };
                        response.on_hover_text(field.help);
                    },
                );
            }
        });
        if period {
            settled |= period_buttons(ui, drafts);
        }
        for field in &form.fields {
            let (Some(Draft::Rows(rows)), Some((source, headings))) = (
                drafts.get_mut(field.name),
                match &field.input {
                    Input::Pairs(source, amount) => Some((*source, vec![(*amount).to_owned()])),
                    Input::Rows(source, keys) => {
                        Some((*source, keys.iter().map(|key| label(key)).collect()))
                    }
                    _ => None,
                },
            ) else {
                continue;
            };
            ui.add_space(6.0);
            let mut name = label(field.name);
            if field.required {
                name.push_str(" *");
            }
            ui.label(RichText::new(name).font(theme::semibold(13.5)))
                .on_hover_text(field.help);
            let list = known(&self.store, source);
            let mut removed = None;
            egui::Grid::new((form.name, field.name))
                .spacing([8.0, 6.0])
                .show(ui, |ui| {
                    ui.label(RichText::new("Name").size(12.5).color(p.text_muted));
                    for heading in &headings {
                        ui.label(RichText::new(heading).size(12.5).color(p.text_muted));
                    }
                    ui.end_row();
                    let count = rows.len();
                    for (index, row) in rows.iter_mut().enumerate() {
                        for (column, cell) in row.iter_mut().enumerate() {
                            let id = ui.id().with((field.name, index, column));
                            let heading = column.checked_sub(1).map(|at| headings[at].as_str());
                            match heading {
                                None => {
                                    name_box(ui, id, cell, &list, 180.0);
                                }
                                Some("Godown") => {
                                    let godowns = known(&self.store, Source::Godown);
                                    name_box(ui, id, cell, &godowns, 100.0);
                                }
                                Some("Ledger") => {
                                    let ledgers = known(&self.store, Source::Ledger);
                                    name_box(ui, id, cell, &ledgers, 110.0);
                                }
                                Some(_) => {
                                    ui.add_sized(
                                        [66.0, 23.0],
                                        egui::TextEdit::singleline(cell).id(id),
                                    );
                                }
                            }
                        }
                        if count > 1 && ui.small_button("Remove").clicked() {
                            removed = Some(index);
                        }
                        ui.end_row();
                    }
                });
            if let Some(index) = removed {
                rows.remove(index);
            }
            if ui.small_button("+ Add a row").clicked() {
                let width = rows.first().map_or(2, Vec::len);
                rows.push(vec![String::new(); width]);
            }
        }
        settled
    }

    fn desk_result(&mut self, ui: &mut egui::Ui, desk: &mut Desk) {
        let p = theme::ui_palette(ui);
        let mut opened = None;
        let mut report = None;
        let mut change = None;
        let mut print = None;
        match &desk.shown {
            None => {}
            Some(Err(error)) => {
                ui.colored_label(p.danger, error);
            }
            Some(Ok(shown)) => {
                if desk.form.writes && desk.rehearsed {
                    ui.colored_label(p.warning, "This was a trial. Nothing was saved.");
                }
                match shown {
                    Shown::Table(table) => {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(&table.subtitle).color(p.text_muted));
                            report = table_ui::export_bar(ui, table);
                        });
                        ui.add_space(4.0);
                        if let Some(row) = table_ui::show(ui, desk.form.name, table, 520.0) {
                            opened = table.rows[row].key;
                        }
                    }
                    Shown::Text(text) => {
                        if theme::primary_button(ui, "Save file").clicked() {
                            report = save_text(desk.form.name, text, "txt");
                        }
                        ui.add_space(6.0);
                        egui::ScrollArea::horizontal()
                            .id_salt("text-file")
                            .show(ui, |ui| ui.monospace(text));
                    }
                    Shown::Page(html) => {
                        ui.label("The page is ready.");
                        if theme::primary_button(ui, "Open to print").clicked() {
                            report = Some(
                                dialogs::print_html(&sentence(desk.form.name), html)
                                    .map(|()| "Opened a printable copy in your browser".into()),
                            );
                        }
                    }
                    Shown::Facts {
                        facts,
                        tables,
                        json,
                    } => {
                        if desk.form.name == "voucher show" {
                            ui.horizontal(|ui| {
                                if ui.button("Change").clicked() {
                                    change = json["id"].as_i64();
                                }
                                if ui.button("Print").clicked() {
                                    print = json["id"].as_i64();
                                }
                            });
                        }
                        egui::Grid::new((desk.form.name, "facts"))
                            .spacing([18.0, 6.0])
                            .show(ui, |ui| {
                                for (name, value) in facts {
                                    ui.label(RichText::new(name).color(p.text_muted));
                                    ui.add(egui::Label::new(value).selectable(true));
                                    ui.end_row();
                                }
                            });
                        for table in tables {
                            ui.add_space(8.0);
                            ui.label(RichText::new(&table.title).font(theme::semibold(14.0)));
                            let height = (table.rows.len() as f32 * 27.0).clamp(60.0, 320.0);
                            table_ui::show(ui, &table.title, table, height);
                        }
                        if !desk.form.writes && desk.form.name.starts_with("gst ") {
                            ui.add_space(8.0);
                            if theme::primary_button(ui, "Save file").clicked() {
                                report = save_json(desk.form.name, json);
                            }
                        }
                    }
                }
            }
        }
        match report {
            Some(Ok(message)) => self.message = message,
            Some(Err(error)) => self.failure(error),
            None => {}
        }
        if let Some(voucher) = print {
            self.print_voucher(voucher);
        }
        if let (Some(voucher), Some(company)) = (change, self.company) {
            self.edit_entry(company, voucher);
        }
        if let Some(key) = opened {
            let (name, field) = follow(desk.form.name).unwrap_or(("voucher show", "voucher"));
            let values = desk.values();
            let mut next = Map::new();
            next.insert(field.into(), json!(self.desk_name(field, key)));
            if name != "voucher show" {
                if let Some(from) = values.get("from") {
                    next.insert("from".into(), from.clone());
                }
                if let Some(to) = values.get("to").or_else(|| values.get("as-of")) {
                    next.insert("to".into(), to.clone());
                }
            }
            if let Some(mut target) = Desk::open(name, &next) {
                target.trail = std::mem::take(&mut desk.trail);
                target.trail.push((desk.form.clone(), values));
                target.search = std::mem::take(&mut desk.search);
                *desk = target;
            }
        }
    }

    /// A record's name for its form field, or its id when it has none.
    fn desk_name(&self, field: &str, key: i64) -> String {
        let source = match field {
            "ledger" => Source::Ledger,
            "item" => Source::StockItem,
            _ => return key.to_string(),
        };
        self.company
            .and_then(|company| forms::suggestions(&self.store, company, source).ok())
            .and_then(|list| list.into_iter().find(|(id, _)| *id == key))
            .map_or_else(|| key.to_string(), |(_, name)| name)
    }
}

fn save_json(command: &str, json: &Value) -> Option<Result<String, String>> {
    save_text(command, &format!("{json:#}\n"), "json")
}

fn save_text(command: &str, text: &str, kind: &str) -> Option<Result<String, String>> {
    let name = format!("{}.{kind}", sentence(command));
    let path = dialogs::save_file("Save file", &name, "File for the portal", kind)?;
    Some(
        std::fs::write(&path, text)
            .map(|()| format!("Exported {}", path.display()))
            .map_err(|error| format!("Cannot save the file: {error}")),
    )
}

fn period_buttons(ui: &mut egui::Ui, drafts: &mut Drafts) -> bool {
    use chrono::{Datelike, Months, NaiveDate};
    let Ok(today) = NaiveDate::parse_from_str(&shell::today(), "%Y-%m-%d") else {
        return false;
    };
    let mut changed = false;
    ui.horizontal(|ui| {
        let month = today.with_day(1).unwrap_or(today);
        let back =
            |date: NaiveDate, months| date.checked_sub_months(Months::new(months)).unwrap_or(date);
        let year = back(month, (month.month() + 8) % 12);
        let quarter = back(month, (month.month() + 2) % 3);
        for (name, from, months) in [
            ("This month", month, 1),
            ("Last month", back(month, 1), 1),
            ("This quarter", quarter, 3),
            ("This year", year, 12),
            ("Last year", back(year, 12), 12),
        ] {
            if ui.small_button(name).clicked() {
                let to = from
                    .checked_add_months(Months::new(months))
                    .and_then(|date| date.pred_opt())
                    .unwrap_or(from);
                for (field, date) in [("from", from), ("to", to)] {
                    drafts.insert(field, Draft::Text(date.to_string()));
                }
                if let Some(Draft::Text(text)) = drafts.get_mut("month") {
                    text.clear();
                }
                changed = true;
            }
        }
    });
    changed
}

/// The list on the left. Returns the command that was picked.
fn menu_list(ui: &mut egui::Ui, menu: Menu, desk: &mut Desk) -> Option<&'static str> {
    let mut chosen = None;
    let current = desk.form.name;
    if !menu.is_empty() {
        for (heading, items) in menu {
            ui.add_space(4.0);
            theme::caption_label(ui, heading);
            for (name, title) in *items {
                if ui.selectable_label(current == *name, *title).clicked() {
                    chosen = Some(*name);
                }
            }
        }
        return chosen;
    }
    ui.add(egui::TextEdit::singleline(&mut desk.search).hint_text("Search actions"));
    let wanted = desk.search.to_lowercase();
    let mut listed: Vec<Form> = forms::forms()
        .into_iter()
        .filter(|form| {
            wanted
                .split_whitespace()
                .all(|word| form.name.contains(word) || form.about.to_lowercase().contains(word))
        })
        .collect();
    listed.sort_by_key(|form| form.name.split(' ').next());
    egui::ScrollArea::vertical()
        .id_salt("actions")
        .max_height(640.0)
        .show(ui, |ui| {
            let mut last = "";
            for form in &listed {
                let (group, verb) = form.name.split_once(' ').unwrap_or((form.name, ""));
                if group != last {
                    last = group;
                    ui.add_space(4.0);
                    theme::caption_label(ui, &sentence(group));
                }
                if ui
                    .selectable_label(
                        current == form.name,
                        if group == "gst" {
                            title(form.name)
                        } else {
                            sentence(verb)
                        },
                    )
                    .on_hover_text(form.about)
                    .clicked()
                {
                    chosen = Some(form.name);
                }
            }
        });
    chosen
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menus_name_commands_that_exist() {
        let known: Vec<&str> = forms::forms().iter().map(|form| form.name).collect();
        for (_, items) in [REPORTS, GST, BANK, ACCESS].into_iter().flatten() {
            for (name, _) in *items {
                assert!(known.contains(name), "{name}");
            }
        }
        for name in &known {
            if let Some((target, field)) = follow(name) {
                let desk = Desk::open(target, &Map::new()).unwrap();
                assert!(desk.form.fields.iter().any(|f| f.name == field));
            }
        }
    }

    #[test]
    fn a_filled_form_becomes_command_values() {
        let mut desk = Desk::open("invoice create", &Map::new()).unwrap();
        assert!(!desk.complete());
        desk.drafts.insert("party", Draft::Text(" Asha ".into()));
        if let Some(Draft::Rows(rows)) = desk.drafts.get_mut("line") {
            rows[0][0] = "Bolt".into();
            rows[0][1] = "2".into();
        }
        let values = desk.values();
        assert_eq!(values["kind"], "sale");
        assert_eq!(values["party"], "Asha");
        assert_eq!(values["line"], json!([{"item": "Bolt", "qty": "2"}]));
        assert!(desk.complete());
    }
}
