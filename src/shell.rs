//! The application frame: navigation, page header, status bar, the Go To
//! palette, keyboard shortcuts, notifications and the dashboard.

use crate::theme::{self, Palette, Tone};
use crate::{App, Page};
use balance::gst::MAIN;
use balance::inventory::InvoiceKind;
use balance::{DayBookEntry, VoucherKind};
use eframe::egui::{
    self, emath::GuiRounding as _, Align, Align2, Color32, CornerRadius, FontId, Key, Layout,
    Margin, Modifiers, RichText, Sense, Stroke, Theme, Vec2,
};
use std::time::{Duration, Instant};

pub(crate) const VERSION: &str = match option_env!("BALANCE_UPDATE_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};

pub(crate) struct NavItem {
    pub page: Page,
    pub icon: &'static str,
    pub label: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub keywords: &'static str,
}

pub(crate) struct NavSection {
    pub title: &'static str,
    pub items: &'static [NavItem],
}

const fn nav(
    page: Page,
    icon: &'static str,
    label: &'static str,
    title: &'static str,
    description: &'static str,
    keywords: &'static str,
) -> NavItem {
    NavItem {
        page,
        icon,
        label,
        title,
        description,
        keywords,
    }
}

pub(crate) const NAV: &[NavSection] = &[
    NavSection {
        title: "Overview",
        items: &[nav(
            Page::Home,
            "🏠",
            "Dashboard",
            "Dashboard",
            "Key figures, recent activity and quick actions",
            "home gateway overview summary",
        )],
    },
    NavSection {
        title: "Masters",
        items: &[
            nav(
                Page::Company,
                "🏢",
                "Companies",
                "Companies",
                "Create and select companies, and keep their details and period lock",
                "company profile period lock cutoff financial year select switch",
            ),
            nav(
                Page::Ledger,
                "📒",
                "Ledgers & groups",
                "Ledgers",
                "Chart of accounts, opening balances, party details and payment terms",
                "ledger account group chart opening balance party credit terms debtor creditor",
            ),
            nav(
                Page::Currencies,
                "💱",
                "Currencies",
                "Currencies",
                "Base currency, foreign currencies and exchange rates",
                "forex exchange rate foreign",
            ),
            nav(
                Page::CostCentres,
                "🎯",
                "Cost centres",
                "Cost centres",
                "Track income and expenses by department, project or site",
                "cost centre center allocation",
            ),
            nav(
                Page::Budgets,
                "📊",
                "Budgets",
                "Budgets",
                "Plan amounts by ledger and compare them with actuals",
                "budget variance plan",
            ),
        ],
    },
    NavSection {
        title: "Transactions",
        items: &[
            nav(
                Page::Entry,
                "⌨",
                "Entry",
                "Enter vouchers and invoices",
                "Payments, receipts, journals, sales and purchases with the keyboard",
                "entry voucher invoice payment receipt contra journal sales purchase post",
            ),
            nav(
                Page::Voucher,
                "✏",
                "Vouchers",
                "Voucher entry",
                "Journal, payment, receipt, contra, sales and purchase vouchers",
                "voucher journal payment receipt contra transfer entry posting",
            ),
            nav(
                Page::Invoice,
                "📃",
                "Invoices",
                "Invoices",
                "Bill customers, record supplier invoices and settle them",
                "invoice bill sales purchase settlement credit debit note",
            ),
            nav(
                Page::Orders,
                "📋",
                "Orders & quotations",
                "Sales and purchase orders",
                "Quotations, sales orders and purchase orders",
                "order quotation quote so po",
            ),
            nav(
                Page::Advances,
                "💳",
                "Advances",
                "Customer and supplier advances",
                "Money received or paid before an invoice exists",
                "advance deposit prepayment",
            ),
            nav(
                Page::Recurring,
                "🔁",
                "Monthly journals",
                "Monthly journals",
                "Journals that repeat every month",
                "recurring repeat schedule standing",
            ),
            nav(
                Page::Payroll,
                "👥",
                "Payroll",
                "Payroll",
                "Employees, pay heads, accruals and salary payments",
                "salary employee pay wages",
            ),
        ],
    },
    NavSection {
        title: "Inventory",
        items: &[
            nav(
                Page::Stock,
                "📦",
                "Stock items",
                "Stock",
                "Items, units, groups, locations, batches, prices and movements",
                "stock item unit godown location batch price list reorder transfer adjustment",
            ),
            nav(
                Page::StockNotes,
                "🚚",
                "Delivery & receipt notes",
                "Delivery and receipt notes",
                "Goods sent to customers and received from suppliers",
                "delivery note receipt note challan grn dispatch",
            ),
            nav(
                Page::StockCounts,
                "📑",
                "Stock counts",
                "Physical stock counts",
                "Count stock on hand and post the differences",
                "physical count stocktake verification",
            ),
            nav(
                Page::StockJournals,
                "⇄",
                "Stock journals",
                "Stock journals",
                "Post and review warehouse movements, losses and production",
                "stock journal warehouse transfer consumption production by-products import",
            ),
            nav(
                Page::Manufacturing,
                "🏭",
                "Manufacturing",
                "Manufacturing",
                "Bills of materials and production runs",
                "bom production assembly",
            ),
            nav(
                Page::Valuation,
                "💹",
                "Stock valuation",
                "Stock valuation",
                "Inventory value and stock ageing",
                "fifo average cost valuation closing stock ageing aging",
            ),
        ],
    },
    NavSection {
        title: "Banking",
        items: &[
            nav(
                Page::Bank,
                "🏦",
                "Bank reconciliation",
                "Bank clearance",
                "Clear bank entries and match imported statements",
                "bank reconciliation brs clearance statement csv",
            ),
            nav(
                Page::BankStatements,
                "📄",
                "Bank statements",
                "Bank statements",
                "Import statements from any bank and match them with the books",
                "bank import statement csv match reconcile hdfc icici sbi",
            ),
        ],
    },
    NavSection {
        title: "Reports",
        items: &[
            nav(
                Page::Reports,
                "📈",
                "Report centre",
                "Reports",
                "Statements, books, money owed and stock, with Excel, CSV and print",
                "financial statements trial balance profit loss p&l balance sheet ratios ageing stock summary exceptions",
            ),
            nav(
                Page::DayBook,
                "📖",
                "Day book",
                "Day book",
                "Every voucher in a date range",
                "daybook vouchers list",
            ),
            nav(
                Page::Register,
                "📜",
                "Ledger activity",
                "Ledger activity",
                "Postings and running balance for a ledger",
                "ledger statement account register vouchers",
            ),
            nav(
                Page::Outstanding,
                "⏳",
                "Outstanding",
                "Outstanding invoices",
                "Receivables and payables with ageing",
                "receivable payable ageing bills due overdue",
            ),
            nav(
                Page::InvoiceRegister,
                "📁",
                "Sales & purchase register",
                "Sales and purchase register",
                "Invoices by date, party and kind",
                "sales register purchase register invoice list",
            ),
            nav(
                Page::TaxRegister,
                "🏷",
                "Tax register",
                "Invoice tax register",
                "Tax charged and paid on invoices",
                "gst vat tax",
            ),
            nav(
                Page::CashFlow,
                "💰",
                "Cash flow",
                "Cash flow",
                "Cash movement by operating, investing and financing activity",
                "cash flow statement",
            ),
        ],
    },
    NavSection {
        title: "GST",
        items: &[nav(
            Page::Gst,
            "🧾",
            "GST returns",
            "GST",
            "GSTR-1, GSTR-3B, checks, rates and files for the portals",
            "gst gstr1 gstr3b gstr2b einvoice irn eway bill hsn rate return",
        )],
    },
    NavSection {
        title: "Data",
        items: &[
            nav(
                Page::Import,
                "📥",
                "Import",
                "Import",
                "Bring records in from Excel, CSV or an accounting XML export",
                "import xml excel csv sheet migrate",
            ),
            nav(
                Page::Backup,
                "💾",
                "Back up & restore",
                "Back up data",
                "Snapshot the database or restore a backup into a new file",
                "backup restore snapshot",
            ),
            nav(
                Page::Migration,
                "🔀",
                "Move from Tally",
                "Move from Tally",
                "Copy companies straight from TallyPrime or from its XML exports and check every balance",
                "tally migrate import wizard xml connect port 9000",
            ),
            nav(
                Page::Actions,
                "🧰",
                "All actions",
                "All actions",
                "Everything the command line can do, as forms",
                "action command cli form other more create list",
            ),
            nav(
                Page::Access,
                "🔑",
                "Users & audit log",
                "Users and audit log",
                "Who can open the books, what they may do, and every change made",
                "user role password permission security audit trail edit log",
            ),
        ],
    },
];

pub(crate) fn nav_item(page: Page) -> (&'static NavSection, &'static NavItem) {
    NAV.iter()
        .find_map(|section| {
            section
                .items
                .iter()
                .find(|item| item.page == page)
                .map(|item| (section, item))
        })
        .expect("every page has a navigation entry")
}

fn needs_company(page: Page) -> bool {
    !matches!(
        page,
        Page::Home | Page::Company | Page::Backup | Page::Migration
    )
}

#[derive(Clone, Copy, PartialEq)]
enum Action {
    Go(Page),
    Voucher(VoucherKind),
    Invoice(InvoiceKind),
    Company(i64),
    ToggleTheme,
    /// Save the entry typed as a sentence.
    Say,
    /// Open what a line of the to-do list names.
    ToDo(usize),
    Undo,
    Redo,
}

/// Function-key shortcuts for transaction entry.
const SHORTCUTS: &[(&str, &str, Action)] = &[
    ("F4", "Contra", Action::Voucher(VoucherKind::Transfer)),
    ("F5", "Payment", Action::Voucher(VoucherKind::Payment)),
    ("F6", "Receipt", Action::Voucher(VoucherKind::Receipt)),
    ("F7", "Journal", Action::Voucher(VoucherKind::Journal)),
    ("F8", "Sales", Action::Invoice(InvoiceKind::Sale)),
    ("F9", "Purchase", Action::Invoice(InvoiceKind::Purchase)),
];

/// The form shown until someone signs in.
#[derive(Default)]
pub(crate) struct SignIn {
    name: String,
    password: String,
    error: String,
}

struct GoTo {
    query: String,
    /// What the typed sentence would enter, or what is wrong with it.
    said: Option<Result<String, String>>,
    selected: usize,
    focus: bool,
}

struct Entry {
    icon: &'static str,
    label: String,
    detail: String,
    keys: &'static str,
    haystack: String,
    action: Action,
}

#[derive(Default)]
pub(crate) struct Shell {
    go_to: Option<GoTo>,
    pub(crate) dashboard: Option<Dashboard>,
    message_seen: String,
    message_since: Option<Instant>,
    pub last_failure: String,
    /// Lets browsers on other computers in, while it is there.
    pub(crate) network: crate::network_ui::Network,
    /// The books as last seen, to notice what others save.
    seen: Option<(Instant, i64)>,
}

impl Shell {
    /// The change counter of other computers, as last looked at.
    pub(crate) fn seen_version(&self) -> Option<i64> {
        self.seen.map(|(_, version)| version)
    }

    pub(crate) fn go_to_is_open(&self) -> bool {
        self.go_to.is_some()
    }
}

pub(crate) struct Dashboard {
    company: i64,
    loaded: Instant,
    data: Result<DashboardData, String>,
}

struct DashboardData {
    today: String,
    currency: Option<String>,
    income: i128,
    expenses: i128,
    profit: i128,
    assets: i128,
    liabilities: i128,
    from: String,
    receivable: i128,
    receivable_count: usize,
    overdue: i128,
    overdue_count: usize,
    payable: i128,
    payable_count: usize,
    low_stock: usize,
    voucher_count: usize,
    recent: Vec<DayBookEntry>,
    /// Read once the figures are on the screen, as it takes longer.
    to_do: Option<Result<Vec<balance::to_do::ToDo>, String>>,
}

pub(crate) fn today() -> String {
    static OFFSET: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
        + OFFSET.get_or_init(balance::cli::local_offset);
    chrono::DateTime::from_timestamp(seconds, 0)
        .map(|d| d.date_naive().format("%Y-%m-%d").to_string())
        .unwrap_or_default()
}

/// Infer how to present a status message. Screens report successes and errors
/// through the same field; failures routed through App::failure are exact.
fn classify(message: &str, last_failure: &str) -> Tone {
    if message == last_failure {
        return Tone::Danger;
    }
    let lower = message.to_lowercase();
    const PROBLEMS: &[&str] = &[
        "cannot",
        "can't",
        "could not",
        "couldn't",
        "failed",
        "invalid",
        "must",
        "not ",
        "unable",
        "error",
        "missing",
        "required",
        "requires",
        "exceed",
        "unknown",
        "denied",
    ];
    const SUCCESSES: &[&str] = &[
        "saved",
        "created",
        "posted",
        "exported",
        "recorded",
        "added",
        "updated",
        "removed",
        "matched",
        "restored",
        "calculated",
        "filled",
        "prepared",
        "loaded",
        "released",
        "reversed",
        "cleared",
        "closed",
        "imported",
        "skipped",
        "converted",
        "applied",
        "deleted",
        "generated",
        "copied",
    ];
    let problem = PROBLEMS.iter().any(|p| lower.contains(p)) || lower.starts_with("no ");
    let success = lower
        .split(|c: char| !c.is_alphanumeric())
        .any(|word| SUCCESSES.contains(&word));
    match (success, problem) {
        (true, false) => Tone::Success,
        (true, true) => Tone::Warning,
        _ if lower.starts_with("select ")
            || lower.starts_with("enter ")
            || lower.starts_with("choose ")
            || lower.starts_with("save or discard") =>
        {
            Tone::Warning
        }
        _ => Tone::Danger,
    }
}

fn initials(name: &str) -> String {
    let mut letters: String = name
        .split_whitespace()
        .filter_map(|w| w.chars().find(|c| c.is_alphanumeric()))
        .take(2)
        .collect();
    if letters.is_empty() {
        letters.push('?');
    }
    letters.to_uppercase()
}

fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_owned()
    } else {
        let mut cut: String = text.chars().take(max.saturating_sub(1)).collect();
        cut.push('…');
        cut
    }
}

impl App {
    pub(crate) fn shell_update(&mut self, ctx: &egui::Context) {
        let p = theme::palette(ctx);
        if self.store.needs_sign_in().unwrap_or(true) {
            return self.sign_in_screen(ctx, &p);
        }
        self.notice_others(ctx);
        self.notice_backups();
        self.handle_shortcuts(ctx);
        self.take_dropped_file(ctx);
        self.sidebar(ctx, &p);
        self.status_bar(ctx, &p);
        self.page_header(ctx, &p);
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(p.bg))
            .show(ctx, |ui| {
                self.message_banner(ui, &p);
                egui::ScrollArea::vertical()
                    .id_salt(("page", self.page))
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        egui::Frame::new()
                            .inner_margin(Margin {
                                left: 24,
                                right: 24,
                                top: 18,
                                bottom: 32,
                            })
                            .show(ui, |ui| self.page_body(ui));
                    });
            });
        self.go_to_palette(ctx, &p);
    }

    /// Reload what is on screen when someone else has saved something.
    fn notice_others(&mut self, ctx: &egui::Context) {
        const PAUSE: Duration = Duration::from_secs(3);
        if self.shell.seen.is_some_and(|(at, _)| at.elapsed() < PAUSE) {
            return;
        }
        ctx.request_repaint_after(PAUSE);
        let Ok(version) = self.store.data_version() else {
            return;
        };
        if self.shell.seen.is_some_and(|(_, seen)| seen != version) {
            self.shell.dashboard = None;
            for desk in self.desks.values_mut() {
                desk.refresh();
            }
            self.entries.refresh();
        }
        self.shell.seen = Some((Instant::now(), version));
    }

    /// A file dropped on the window opens the form that reads it.
    fn take_dropped_file(&mut self, ctx: &egui::Context) {
        let dropped = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .find_map(|file| file.path.clone())
        });
        let (Some(path), true) = (dropped, self.company.is_some()) else {
            return;
        };
        let kind = path
            .extension()
            .map(|kind| kind.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        let Some(command) = balance::cli::menus::reader_of(&kind) else {
            self.message =
                "Drop a bill as PDF or photo, or a bank statement as CSV or Excel".into();
            return;
        };
        let values = serde_json::Map::from_iter([(
            "file".to_owned(),
            serde_json::Value::from(path.display().to_string()),
        )]);
        self.open_desk_with(Page::Actions, command, &values);
    }

    fn sign_in_screen(&mut self, ctx: &egui::Context, p: &Palette) {
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(p.bg))
            .show(ctx, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(ui.available_height() * 0.24);
                    ui.set_max_width(360.0);
                    theme::card(ui, |ui| {
                        ui.label(
                            RichText::new("Sign in to Balance")
                                .font(theme::semibold(22.0))
                                .color(p.text),
                        );
                        ui.add_space(10.0);
                        let width = ui.available_width();
                        let name = ui.add(
                            egui::TextEdit::singleline(&mut self.sign_in.name)
                                .hint_text("Name")
                                .desired_width(width),
                        );
                        let password = ui.add(
                            egui::TextEdit::singleline(&mut self.sign_in.password)
                                .hint_text("Password")
                                .password(true)
                                .desired_width(width),
                        );
                        if self.sign_in.name.is_empty() && ui.memory(|m| m.focused().is_none()) {
                            name.request_focus();
                        }
                        let enter =
                            password.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                        ui.add_space(8.0);
                        if theme::primary_button(ui, "Sign in").clicked() || enter {
                            let password = std::mem::take(&mut self.sign_in.password);
                            match self.store.sign_in(&self.sign_in.name, &password) {
                                Ok(_) => self.sign_in = SignIn::default(),
                                Err(error) => self.sign_in.error = error.to_string(),
                            }
                        }
                        if !self.sign_in.error.is_empty() {
                            ui.colored_label(p.danger, &self.sign_in.error);
                        }
                    });
                });
            });
    }

    /// Forget what is on screen before someone else signs in.
    fn sign_out(&mut self) {
        if self.has_unsaved_edits() {
            self.message = "Save or discard the current edits before signing out.".into();
            return;
        }
        if let Err(error) = self.store.sign_out() {
            return self.failure(error);
        }
        self.company = None;
        self.reset_company_forms();
        self.message.clear();
        self.shell.dashboard = None;
        self.page = Page::Home;
    }

    pub(crate) fn navigate(&mut self, page: Page) {
        if self.page != page {
            self.page = page;
            self.message.clear();
        }
        if page == Page::Home {
            self.shell.dashboard = None;
        }
        // The books may have changed since a report was last shown.
        if let Some(desk) = self.desks.get_mut(&page) {
            desk.refresh();
        }
    }

    pub(crate) fn switch_company(&mut self, company: i64) {
        if self.company == Some(company) {
            return;
        }
        if self.has_unsaved_edits() {
            self.message = "Save or discard the current edits before changing company.".into();
            return;
        }
        if let Err(error) = self.store.use_gst_registration(None) {
            self.message = error.to_string();
            return;
        }
        self.company = Some(company);
        self.reset_company_forms();
        self.message.clear();
        self.shell.dashboard = None;
    }

    fn run(&mut self, ctx: &egui::Context, action: Action) {
        let company_needed = !matches!(action, Action::Company(_) | Action::ToggleTheme)
            && !matches!(action, Action::Go(page) if !needs_company(page));
        if company_needed && self.company.is_none() {
            self.navigate(Page::Home);
            self.message = "Select a company first.".into();
            return;
        }
        match action {
            Action::Go(page) => self.navigate(page),
            Action::Voucher(kind) => self.open_entry(kind),
            Action::Invoice(kind) => self.open_entry(kind.voucher_kind()),
            Action::Company(id) => {
                self.switch_company(id);
                if self.company == Some(id) {
                    self.navigate(Page::Home);
                }
            }
            Action::ToggleTheme => {
                let next = match ctx.theme() {
                    Theme::Dark => Theme::Light,
                    Theme::Light => Theme::Dark,
                };
                ctx.set_theme(next);
            }
            Action::Say => {}
            Action::ToDo(index) => {
                let entry = match &self.shell.dashboard {
                    Some(Dashboard { data: Ok(data), .. }) => match &data.to_do {
                        Some(Ok(list)) => list.get(index).cloned(),
                        _ => None,
                    },
                    _ => None,
                };
                if let Some(entry) = entry {
                    let page = match entry.command.split(' ').next() {
                        Some("report") => Page::Reports,
                        Some("gst") => Page::Gst,
                        Some("bank") => Page::BankStatements,
                        _ => Page::Actions,
                    };
                    self.open_desk_with(page, &entry.command, &entry.values);
                }
            }
            Action::Undo => self.do_at_once("undo", ""),
            Action::Redo => self.do_at_once("redo", ""),
        }
    }

    /// Run a command that needs no form.
    fn do_at_once(&mut self, command: &str, text: &str) {
        let Some(company) = self.company else {
            return;
        };
        self.message = match self.say(company, command, text, false) {
            Ok(message) => message,
            Err(error) => error,
        };
        self.shell.dashboard = None;
        self.entries.refresh();
        for desk in self.desks.values_mut() {
            desk.refresh();
        }
    }

    fn say(
        &mut self,
        company: i64,
        command: &str,
        text: &str,
        show: bool,
    ) -> Result<String, String> {
        let mut values = serde_json::Map::new();
        if !text.is_empty() {
            values.insert("text".into(), serde_json::json!([text]));
        }
        if show {
            values.insert("show".into(), serde_json::json!(true));
        }
        let answer = balance::cli::forms::submit(
            &mut self.store,
            &self.database_path,
            company,
            command,
            &values,
            show,
        );
        match answer {
            Ok(balance::cli::forms::Answer::Value(json)) => {
                Ok(json["message"].as_str().unwrap_or("Done").to_owned())
            }
            Ok(_) => Ok("Done".into()),
            Err(error) => Err(error.to_string()),
        }
    }

    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        if self.shell.go_to.is_some() {
            return;
        }
        let typing = ctx.memory(|m| m.focused()).is_some();
        let (open, action) = ctx.input_mut(|i| {
            let open = i.consume_key(Modifiers::COMMAND, Key::K)
                || i.consume_key(Modifiers::COMMAND, Key::G)
                || i.consume_key(Modifiers::ALT, Key::G);
            let action = if !typing && i.consume_key(Modifiers::COMMAND, Key::Z) {
                Some(Action::Undo)
            } else if !typing && i.consume_key(Modifiers::COMMAND, Key::Y) {
                Some(Action::Redo)
            } else if i.consume_key(Modifiers::COMMAND, Key::F8) {
                Some(Action::Voucher(VoucherKind::CreditNote))
            } else if i.consume_key(Modifiers::COMMAND, Key::F9) {
                Some(Action::Voucher(VoucherKind::DebitNote))
            } else if i.consume_key(Modifiers::COMMAND, Key::H) {
                Some(Action::Go(Page::Home))
            } else {
                [Key::F4, Key::F5, Key::F6, Key::F7, Key::F8, Key::F9]
                    .into_iter()
                    .zip(SHORTCUTS)
                    .find(|(key, _)| i.consume_key(Modifiers::NONE, *key))
                    .map(|(_, (_, _, action))| *action)
            };
            (open, action)
        });
        if open {
            self.shell.go_to = Some(GoTo {
                query: String::new(),
                said: None,
                selected: 0,
                focus: true,
            });
        }
        if let Some(action) = action {
            self.run(ctx, action);
        }
    }

    fn sidebar(&mut self, ctx: &egui::Context, p: &Palette) {
        egui::SidePanel::left("navigation")
            .exact_width(252.0)
            .resizable(false)
            .show_separator_line(false)
            .frame(egui::Frame::new().fill(p.sidebar_bg).inner_margin(Margin {
                left: 12,
                right: 12,
                top: 16,
                bottom: 10,
            }))
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                self.brand(ui, p);
                ui.add_space(14.0);
                self.company_switcher(ui, p);
                ui.add_space(8.0);
                if self.go_to_button(ui, p) {
                    self.shell.go_to = Some(GoTo {
                        query: String::new(),
                        said: None,
                        selected: 0,
                        focus: true,
                    });
                }
                ui.add_space(6.0);
                let footer = 40.0;
                let mut target = None;
                egui::ScrollArea::vertical()
                    .id_salt("navigation-scroll")
                    .max_height((ui.available_height() - footer).max(80.0))
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for section in NAV {
                            ui.add_space(12.0);
                            ui.horizontal(|ui| {
                                ui.add_space(10.0);
                                ui.label(theme::caption(section.title, p.sidebar_muted));
                            });
                            ui.add_space(2.0);
                            for item in section.items {
                                let dim = needs_company(item.page) && self.company.is_none();
                                if nav_row(
                                    ui,
                                    p,
                                    item.icon,
                                    item.label,
                                    self.page == item.page,
                                    dim,
                                )
                                .clicked()
                                {
                                    target = Some(item.page);
                                }
                            }
                        }
                        ui.add_space(8.0);
                    });
                if let Some(page) = target {
                    self.run(ctx, Action::Go(page));
                }
                self.sidebar_footer(ui, p);
            });
    }

    fn brand(&self, ui: &mut egui::Ui, p: &Palette) {
        ui.horizontal(|ui| {
            ui.add_space(6.0);
            let (rect, _) = ui.allocate_exact_size(Vec2::splat(32.0), Sense::hover());
            // The mark, a square B whose counters are an equals sign, on a grid
            // of half points. See assets/mark.svg.
            let painter = ui.painter();
            let corner = rect.min.round_to_pixels(painter.pixels_per_point());
            let at = |x: f32, y: f32| corner + Vec2::new(x, y);
            let block = |x0, y0, x1, y1, color| {
                let area = egui::Rect::from_min_max(at(x0, y0), at(x1, y1));
                painter.rect_filled(area, CornerRadius::ZERO, color);
            };
            block(2.0, 1.0, 30.0, 31.0, p.sidebar_text);
            block(8.0, 7.0, 23.0, 13.0, p.sidebar_bg);
            block(8.0, 19.0, 23.0, 25.0, p.sidebar_bg);
            painter.add(egui::Shape::convex_polygon(
                vec![at(30.5, 10.5), at(25.0, 16.0), at(30.5, 21.5)],
                p.sidebar_bg,
                Stroke::NONE,
            ));
            ui.add_space(4.0);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                ui.label(
                    RichText::new("Balance")
                        .font(theme::semibold(17.0))
                        .color(p.sidebar_text),
                );
                ui.label(
                    RichText::new("Accounting & inventory")
                        .size(11.0)
                        .color(p.sidebar_muted),
                );
            });
        });
    }

    fn company_switcher(&mut self, ui: &mut egui::Ui, p: &Palette) {
        let companies = self.store.companies().unwrap_or_default();
        let current = self
            .company
            .and_then(|id| companies.iter().find(|c| c.id == id))
            .map(|c| c.name.clone());
        let width = ui.available_width();
        let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 52.0), Sense::click());
        let hovered = response.hovered();
        let painter = ui.painter();
        painter.rect_filled(
            rect,
            CornerRadius::same(theme::CORNER),
            if hovered {
                p.sidebar_hover
            } else {
                p.sidebar_surface
            },
        );
        theme::paint_outline(
            ui,
            rect,
            if response.has_focus() {
                p.sidebar_text
            } else {
                p.sidebar_border
            },
            theme::CORNER,
        );
        let avatar = egui::Pos2::new(rect.left() + 26.0, rect.center().y);
        let name = current.as_deref().unwrap_or("Choose a company");
        let registrations = self
            .company
            .and_then(|id| self.store.gst_registrations(id).ok())
            .unwrap_or_default();
        let chosen_registration = self.store.chosen_gst_registration().unwrap_or(MAIN);
        let caption = match registrations.iter().find(|r| r.id == chosen_registration) {
            Some(r) => truncate(&format!("GSTIN  {}", r.name), 24),
            None if registrations.is_empty() => "COMPANY".to_owned(),
            None => "GSTIN  Main".to_owned(),
        };
        painter.circle_filled(
            avatar,
            15.0,
            if current.is_some() {
                p.accent
            } else {
                p.sidebar_hover
            },
        );
        painter.text(
            avatar,
            Align2::CENTER_CENTER,
            if current.is_some() {
                initials(name)
            } else {
                "+".into()
            },
            theme::semibold(12.0),
            if current.is_some() {
                p.on_accent
            } else {
                p.sidebar_text
            },
        );
        painter.text(
            egui::Pos2::new(rect.left() + 50.0, rect.top() + 15.0),
            Align2::LEFT_CENTER,
            &caption,
            theme::semibold(9.5),
            p.sidebar_muted,
        );
        painter.text(
            egui::Pos2::new(rect.left() + 50.0, rect.top() + 34.0),
            Align2::LEFT_CENTER,
            truncate(name, 20),
            theme::semibold(14.0),
            p.sidebar_text,
        );
        painter.text(
            egui::Pos2::new(rect.right() - 14.0, rect.center().y),
            Align2::RIGHT_CENTER,
            "⬇",
            FontId::proportional(11.0),
            p.sidebar_muted,
        );
        let response = response
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text("Switch company");
        let mut chosen = None;
        let mut manage = false;
        let mut registration = None;
        egui::Popup::menu(&response).width(width).show(|ui| {
            ui.set_min_width(width - 12.0);
            if companies.is_empty() {
                ui.label(RichText::new("No companies yet").weak());
            }
            for company in &companies {
                let selected = self.company == Some(company.id);
                if ui
                    .selectable_label(
                        selected,
                        format!("{}   {}", initials(&company.name), company.name),
                    )
                    .clicked()
                {
                    chosen = Some(company.id);
                }
            }
            if !registrations.is_empty() {
                ui.separator();
                ui.label(RichText::new("Work under GSTIN").weak());
                let main = std::iter::once((MAIN, "Main"));
                for (id, name) in main.chain(registrations.iter().map(|r| (r.id, r.name.as_str())))
                {
                    if ui
                        .selectable_label(id == chosen_registration, name)
                        .clicked()
                    {
                        registration = Some(id);
                    }
                }
            }
            ui.separator();
            if ui.button("⚙  Manage companies…").clicked() {
                manage = true;
            }
        });
        if let (Some(id), Some(company)) = (registration, self.company) {
            if self.has_unsaved_edits() {
                self.message = "Save or discard the current edits before changing GSTIN.".into();
            } else if let Err(error) = self.store.use_gst_registration(Some((company, id))) {
                self.message = error.to_string();
            } else {
                self.shell.dashboard = None;
                self.reset_company_forms();
            }
        }
        if let Some(id) = chosen {
            self.switch_company(id);
        }
        if manage {
            self.navigate(Page::Company);
        }
    }

    fn go_to_button(&self, ui: &mut egui::Ui, p: &Palette) -> bool {
        let width = ui.available_width();
        let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 34.0), Sense::click());
        let painter = ui.painter();
        painter.rect_filled(
            rect,
            CornerRadius::same(theme::CORNER),
            if response.hovered() {
                p.sidebar_hover
            } else {
                p.sidebar_surface
            },
        );
        theme::paint_outline(
            ui,
            rect,
            if response.has_focus() {
                p.sidebar_text
            } else {
                p.sidebar_border
            },
            theme::CORNER,
        );
        painter.text(
            rect.left_center() + Vec2::new(12.0, 0.0),
            Align2::LEFT_CENTER,
            "🔍  Go to…",
            FontId::proportional(13.0),
            p.sidebar_muted,
        );
        let keys = egui::Rect::from_center_size(
            egui::Pos2::new(rect.right() - 30.0, rect.center().y),
            Vec2::new(44.0, 20.0),
        );
        painter.rect_filled(keys, CornerRadius::same(theme::CORNER), p.sidebar_bg);
        painter.text(
            keys.center(),
            Align2::CENTER_CENTER,
            "Ctrl K",
            FontId::proportional(11.0),
            p.sidebar_muted,
        );
        response
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text("Jump to any screen or action (Ctrl+K or Alt+G)")
            .clicked()
    }

    fn sidebar_footer(&self, ui: &mut egui::Ui, p: &Palette) {
        let rect = ui.available_rect_before_wrap();
        ui.painter().hline(
            rect.x_range(),
            rect.top(),
            Stroke::new(1.0, p.sidebar_border),
        );
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.add_space(6.0);
            ui.label(
                RichText::new(format!("v{VERSION}"))
                    .size(11.0)
                    .color(p.sidebar_muted),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let file = self
                    .database_path
                    .file_name()
                    .map(|f| f.to_string_lossy().into_owned())
                    .unwrap_or_default();
                ui.label(
                    RichText::new(format!("🗄 {}", truncate(&file, 22)))
                        .size(11.0)
                        .color(p.sidebar_muted),
                )
                .on_hover_text(format!("Database: {}", self.database_path.display()));
            });
        });
    }

    fn status_bar(&mut self, ctx: &egui::Context, p: &Palette) {
        egui::TopBottomPanel::bottom("status")
            .frame(
                egui::Frame::new()
                    .fill(p.surface_alt)
                    .inner_margin(Margin::symmetric(16, 5)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 5.0;
                    theme::kbd(ui, "Ctrl K", false);
                    ui.label(RichText::new("Go to").size(11.5).color(p.text_muted));
                    for (keys, label, _) in SHORTCUTS {
                        ui.add_space(6.0);
                        theme::kbd(ui, keys, false);
                        ui.label(RichText::new(*label).size(11.5).color(p.text_muted));
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(
                            RichText::new(self.database_path.display().to_string())
                                .size(11.0)
                                .color(p.text_faint),
                        )
                        .on_hover_text("Database file");
                    });
                });
            });
    }

    fn page_header(&mut self, ctx: &egui::Context, p: &Palette) {
        let (section, item) = nav_item(self.page);
        egui::TopBottomPanel::top("page-header")
            .frame(
                egui::Frame::new()
                    .fill(p.surface_alt)
                    .inner_margin(Margin::symmetric(24, 12)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            ui.label(RichText::new(section.title).size(12.0).color(p.text_faint));
                            ui.label(RichText::new("›").size(12.0).color(p.text_faint));
                            ui.label(RichText::new(item.label).size(12.0).color(p.text_muted));
                        });
                        ui.label(
                            RichText::new(item.title)
                                .font(theme::semibold(22.0))
                                .color(p.text),
                        );
                        ui.label(RichText::new(item.description).size(12.5).color(p.text_muted));
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let dark = ctx.theme() == Theme::Dark;
                        if ui
                            .add(
                                egui::Button::new(RichText::new(if dark { "☀" } else { "🌙" }).size(15.0))
                                    .min_size(Vec2::splat(32.0)),
                            )
                            .on_hover_text(if dark {
                                "Switch to light theme"
                            } else {
                                "Switch to dark theme"
                            })
                            .clicked()
                        {
                            self.run(ctx, Action::ToggleTheme);
                        }
                        if let Some(user) = self.store.signed_in() {
                            if ui.button("Sign out").clicked() {
                                self.sign_out();
                            }
                            ui.label(RichText::new(&user.name).color(p.text_muted))
                                .on_hover_text(user.role.as_str());
                        }
                        #[cfg(all(windows, target_arch = "x86_64", feature = "windows-updater"))]
                        self.updates.show(ui);
                        if let Some(company) = self.company {
                            if let Ok(Some(date)) = self.store.period_lock(company) {
                                theme::badge(ui, &format!("🔒 Locked through {date}"), Tone::Warning)
                                    .on_hover_text(
                                        "Transactions dated on or before this day are locked. Change it on the Companies page.",
                                    );
                            }
                            if let Ok(Some(code)) = self.store.company_base_currency(company) {
                                theme::badge(ui, &code, Tone::Neutral).on_hover_text("Base currency");
                            }
                        }
                    });
                });
            });
    }

    fn message_banner(&mut self, ui: &mut egui::Ui, p: &Palette) {
        if self.message.is_empty() {
            self.shell.message_since = None;
            return;
        }
        if self.shell.message_seen != self.message || self.shell.message_since.is_none() {
            self.shell.message_seen = self.message.clone();
            self.shell.message_since = Some(Instant::now());
        }
        let tone = classify(&self.message, &self.shell.last_failure);
        if tone == Tone::Success {
            const SHOW_FOR: Duration = Duration::from_secs(8);
            let age = self
                .shell
                .message_since
                .map(|t| t.elapsed())
                .unwrap_or_default();
            if age >= SHOW_FOR {
                self.message.clear();
                return;
            }
            ui.ctx().request_repaint_after(SHOW_FOR - age);
        }
        let (fg, bg) = tone.colors(p);
        let icon = match tone {
            Tone::Success => "✔",
            Tone::Danger | Tone::Warning => "⚠",
            _ => "ℹ",
        };
        let mut dismiss = false;
        egui::Frame::new()
            .fill(bg)
            .stroke(Stroke::new(1.0, p.border))
            .corner_radius(CornerRadius::same(theme::CORNER))
            .inner_margin(Margin::symmetric(14, 9))
            .outer_margin(Margin {
                left: 24,
                right: 24,
                top: 14,
                bottom: 0,
            })
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(icon).size(15.0).color(fg));
                    let width = (ui.available_width() - 36.0).max(80.0);
                    ui.allocate_ui_with_layout(
                        Vec2::new(width, 20.0),
                        Layout::left_to_right(Align::Center),
                        |ui| {
                            ui.add(
                                egui::Label::new(RichText::new(&self.message).color(p.text)).wrap(),
                            );
                        },
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        dismiss = theme::ghost_button(ui, RichText::new("✖").size(12.0).color(fg))
                            .on_hover_text("Dismiss")
                            .clicked();
                    });
                });
            });
        if dismiss {
            self.message.clear();
        }
    }

    fn page_body(&mut self, ui: &mut egui::Ui) {
        let (_, item) = nav_item(self.page);
        theme::set_page_title(ui.ctx(), item.title);
        match self.page {
            Page::Home => return self.dashboard(ui),
            Page::Company => return theme::card(ui, |ui| self.company_page(ui)),
            Page::Backup => return theme::card(ui, |ui| self.backup_page(ui)),
            Page::Migration => return theme::card(ui, |ui| self.migration_page(ui)),
            _ => {}
        }
        let Some(company) = self.company else {
            return self.choose_company_first(ui);
        };
        theme::card(ui, |ui| match self.page {
            Page::Home | Page::Company | Page::Backup | Page::Migration => {}
            Page::Ledger => self.ledger_page(ui, company),
            Page::Entry => self.entry_page(ui, company),
            Page::Voucher => self.voucher_page(ui, company),
            Page::Recurring => self.show_recurring_journals(ui, company),
            Page::Currencies => self.currency_page(ui, company),
            Page::Register => self.register_page(ui, company),
            Page::DayBook => self.day_book_page(ui, company),
            Page::Outstanding => self.outstanding_page(ui, company),
            Page::Advances => self.advances_page(ui, company),
            Page::InvoiceRegister => self.invoice_register_page(ui, company),
            Page::TaxRegister => self.tax_register_page(ui, company),
            Page::Bank => self.bank_page(ui, company),
            Page::CashFlow => self.cash_flow_page(ui, company),
            Page::Stock => self.stock_page(ui, company),
            Page::StockCounts => self.stock_counts_page(ui, company),
            Page::StockJournals => self.stock_journals_page(ui, company),
            Page::StockNotes => self.stock_notes_page(ui, company),
            Page::Valuation => self.valuation_page(ui, company),
            Page::Manufacturing => self.manufacturing_page(ui, company),
            Page::Invoice => self.invoice_page(ui, company),
            Page::Orders => self.orders_page(ui, company),
            Page::Import => self.import_page(ui, company),
            Page::Reports | Page::Gst | Page::BankStatements | Page::Actions | Page::Access => {
                self.desk_page(ui, company)
            }
            Page::CostCentres => self.cost_page(ui, company),
            Page::Budgets => self.budgets_page(ui, company),
            Page::Payroll => self.payroll_page(ui, company),
        });
    }

    fn choose_company_first(&mut self, ui: &mut egui::Ui) {
        let p = theme::ui_palette(ui);
        let mut go = false;
        theme::card(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(24.0);
                ui.label(RichText::new("🏢").size(36.0).color(p.text_faint));
                ui.add_space(6.0);
                ui.label(
                    RichText::new("Choose a company first")
                        .font(theme::semibold(18.0))
                        .color(p.text),
                );
                ui.label(
                    RichText::new(
                        "This screen works on one company's books. Pick the company to continue.",
                    )
                    .color(p.text_muted),
                );
                ui.add_space(10.0);
                go = theme::primary_button(ui, "Choose a company").clicked();
                ui.add_space(24.0);
            });
        });
        if go {
            self.navigate(Page::Home);
        }
    }

    fn go_to_entries(&self, ctx: &egui::Context) -> Vec<Entry> {
        let mut entries = Vec::new();
        let mut push = |icon, label: String, detail: String, keys, keywords: &str, action| {
            let haystack = format!("{label} {detail} {keywords}").to_lowercase();
            entries.push(Entry {
                icon,
                label,
                detail,
                keys,
                haystack,
                action,
            });
        };
        for (keys, label, action) in SHORTCUTS {
            let (icon, text) = match action {
                Action::Invoice(_) => ("📃", format!("New {} invoice", label.to_lowercase())),
                _ => ("✏", format!("New {} voucher", label.to_lowercase())),
            };
            push(
                icon,
                text,
                "Create".into(),
                *keys,
                "new create add entry",
                *action,
            );
        }
        push(
            "✏",
            "New credit note".into(),
            "Create".into(),
            "Ctrl F8",
            "voucher new create",
            Action::Voucher(VoucherKind::CreditNote),
        );
        push(
            "✏",
            "New debit note".into(),
            "Create".into(),
            "Ctrl F9",
            "voucher new create",
            Action::Voucher(VoucherKind::DebitNote),
        );
        for section in NAV {
            for item in section.items {
                push(
                    item.icon,
                    item.title.into(),
                    section.title.into(),
                    if item.page == Page::Home {
                        "Ctrl H"
                    } else {
                        ""
                    },
                    &format!("{} {} {}", item.label, item.description, item.keywords),
                    Action::Go(item.page),
                );
            }
        }
        for company in self.store.companies().unwrap_or_default() {
            push(
                "🏢",
                format!("Switch to {}", company.name),
                "Company".into(),
                "",
                "company open select",
                Action::Company(company.id),
            );
        }
        let dark = ctx.theme() == Theme::Dark;
        push(
            if dark { "☀" } else { "🌙" },
            if dark {
                "Use light theme"
            } else {
                "Use dark theme"
            }
            .into(),
            "Appearance".into(),
            "",
            "theme dark light mode appearance colour color",
            Action::ToggleTheme,
        );
        push(
            "↶",
            "Undo the last change".into(),
            "Change".into(),
            "Ctrl Z",
            "undo take back",
            Action::Undo,
        );
        push(
            "↷",
            "Do again what was undone".into(),
            "Change".into(),
            "Ctrl Y",
            "redo again",
            Action::Redo,
        );
        entries
    }

    fn go_to_palette(&mut self, ctx: &egui::Context, p: &Palette) {
        let Some(mut state) = self.shell.go_to.take() else {
            return;
        };
        let mut entries = self.go_to_entries(ctx);
        let query = state.query.trim().to_lowercase();
        let sentence = self
            .company
            .filter(|_| balance::cli::quick::is_entry(&state.query));
        if let Some(company) = sentence {
            if state.said.is_none() {
                state.said = Some(self.say(company, "enter", state.query.trim(), true));
            }
            let label = match &state.said {
                Some(Ok(said)) => format!("Enter: {said}"),
                Some(Err(problem)) => problem.clone(),
                None => String::new(),
            };
            entries.push(Entry {
                icon: "✏",
                label,
                detail: String::new(),
                keys: "",
                haystack: query.clone(),
                action: Action::Say,
            });
        }
        let mut matches: Vec<(usize, &Entry)> = entries
            .iter()
            .filter(|e| {
                query
                    .split_whitespace()
                    .all(|word| e.haystack.contains(word))
            })
            .map(|e| {
                let label = e.label.to_lowercase();
                let rank = if e.action == Action::Say {
                    0
                } else if query.is_empty() {
                    1
                } else if label.starts_with(&query) {
                    0
                } else if label.contains(&query) {
                    1
                } else {
                    2
                };
                (rank, e)
            })
            .collect();
        matches.sort_by_key(|(rank, _)| *rank);
        let (down, up, enter, escape) = ctx.input_mut(|i| {
            (
                i.consume_key(Modifiers::NONE, Key::ArrowDown),
                i.consume_key(Modifiers::NONE, Key::ArrowUp),
                i.consume_key(Modifiers::NONE, Key::Enter),
                i.consume_key(Modifiers::NONE, Key::Escape),
            )
        });
        if !matches.is_empty() {
            if down {
                state.selected = (state.selected + 1) % matches.len();
            }
            if up {
                state.selected = (state.selected + matches.len() - 1) % matches.len();
            }
            state.selected = state.selected.min(matches.len() - 1);
        }
        let mut chosen = if enter && !matches.is_empty() {
            Some(state.selected)
        } else {
            None
        };
        let id = egui::Id::new("go-to");
        let modal = egui::Modal::new(id)
            .backdrop_color(Color32::from_black_alpha(110))
            .area(egui::Modal::default_area(id).anchor(Align2::CENTER_TOP, Vec2::new(0.0, 90.0)))
            .frame(
                egui::Frame::new()
                    .fill(p.surface)
                    .stroke(Stroke::new(1.0, p.border_strong))
                    .corner_radius(CornerRadius::same(theme::CORNER))
                    .inner_margin(Margin::same(10)),
            )
            .show(ctx, |ui| {
                ui.set_width(600.0);
                ui.horizontal(|ui| {
                    ui.add_space(6.0);
                    ui.label(RichText::new("🔍").size(16.0).color(p.text_faint));
                    let edit = ui.add(
                        egui::TextEdit::singleline(&mut state.query)
                            .hint_text("Search, or type an entry: paid 5000 rent from HDFC")
                            .font(FontId::proportional(17.0))
                            .frame(false)
                            .desired_width(f32::INFINITY)
                            .margin(Margin::symmetric(4, 8)),
                    );
                    if state.focus {
                        edit.request_focus();
                        state.focus = false;
                    }
                    if edit.changed() {
                        state.selected = 0;
                        state.said = None;
                    }
                });
                ui.separator();
                egui::ScrollArea::vertical()
                    .max_height(400.0)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        if matches.is_empty() {
                            ui.add_space(16.0);
                            ui.vertical_centered(|ui| {
                                ui.label(RichText::new("No matches").color(p.text_muted));
                            });
                            ui.add_space(16.0);
                        }
                        for (index, (_, entry)) in matches.iter().enumerate() {
                            let selected = index == state.selected;
                            let row = palette_row(ui, p, entry, selected);
                            if selected && (up || down) {
                                row.scroll_to_me(None);
                            }
                            if row.clicked() {
                                chosen = Some(index);
                            }
                        }
                    });
                ui.separator();
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    ui.add_space(6.0);
                    for (keys, label) in [("↑↓", "move"), ("Enter", "open"), ("Esc", "close")] {
                        theme::kbd(ui, keys, false);
                        ui.label(RichText::new(label).size(11.5).color(p.text_muted));
                        ui.add_space(8.0);
                    }
                });
            });
        let action = chosen
            .and_then(|index| matches.get(index))
            .map(|(_, e)| e.action);
        let wrong = action == Some(Action::Say) && !matches!(state.said, Some(Ok(_)));
        let text = state.query.trim().to_owned();
        if (action.is_none() || wrong) && !escape && !modal.should_close() {
            self.shell.go_to = Some(state);
        }
        match action {
            Some(Action::Say) if !wrong => self.do_at_once("enter", &text),
            Some(action) => self.run(ctx, action),
            None => {}
        }
    }

    fn dashboard(&mut self, ui: &mut egui::Ui) {
        let Some(company) = self.company else {
            return self.welcome(ui);
        };
        let stale =
            self.shell.dashboard.as_ref().is_none_or(|d| {
                d.company != company || d.loaded.elapsed() > Duration::from_secs(600)
            });
        if stale {
            self.shell.dashboard = Some(Dashboard {
                company,
                loaded: Instant::now(),
                data: self.load_dashboard(company),
            });
        }
        let Some(mut dashboard) = self.shell.dashboard.take() else {
            return;
        };
        if let Ok(data) = &mut dashboard.data {
            if data.to_do.is_none() {
                if stale {
                    ui.ctx().request_repaint();
                } else {
                    let list = self.store.to_do(company, &data.today);
                    data.to_do = Some(list.map_err(|e| e.to_string()));
                }
            }
        }
        let mut action = None;
        let mut refresh = false;
        match &dashboard.data {
            Ok(data) => self.draw_dashboard(ui, data, &mut action, &mut refresh),
            Err(error) => {
                theme::card(ui, |ui| {
                    ui.colored_label(
                        ui.visuals().error_fg_color,
                        format!("Could not load the dashboard: {error}"),
                    );
                    refresh = ui.button("Try again").clicked();
                });
            }
        }
        if !refresh {
            self.shell.dashboard = Some(dashboard);
        }
        if let Some(action) = action {
            self.run(ui.ctx(), action);
        }
    }

    fn load_dashboard(&self, company: i64) -> Result<DashboardData, String> {
        let _steady = self.store.steady().map_err(|e| e.to_string())?;
        let today = today();
        let report = self
            .store
            .key_figures(company, &today)
            .map_err(|e| e.to_string())?;
        let outstanding = self
            .store
            .outstanding_invoices(company, &today)
            .map_err(|e| e.to_string())?;
        let low_stock = self
            .store
            .low_stock(company, Some(&today))
            .map_err(|e| e.to_string())?
            .len();
        let (voucher_count, recent) = self
            .store
            .latest_in_day_book(company, &today, 8)
            .map_err(|e| e.to_string())?;
        let mut data = DashboardData {
            today,
            currency: self.store.company_base_currency(company).ok().flatten(),
            income: report.income,
            expenses: report.expenses,
            profit: report.profit,
            assets: report.assets,
            liabilities: report.liabilities,
            from: report.from,
            receivable: 0,
            receivable_count: 0,
            overdue: 0,
            overdue_count: 0,
            payable: 0,
            payable_count: 0,
            low_stock,
            voucher_count,
            recent,
            to_do: None,
        };
        for invoice in outstanding.iter().filter(|i| i.outstanding != 0) {
            match invoice.kind {
                InvoiceKind::Sale => {
                    data.receivable += invoice.outstanding;
                    data.receivable_count += 1;
                    if invoice.overdue_days.is_some_and(|d| d > 0) {
                        data.overdue += invoice.outstanding;
                        data.overdue_count += 1;
                    }
                }
                InvoiceKind::Purchase => {
                    data.payable += invoice.outstanding;
                    data.payable_count += 1;
                }
            }
        }
        Ok(data)
    }

    fn draw_dashboard(
        &self,
        ui: &mut egui::Ui,
        d: &DashboardData,
        action: &mut Option<Action>,
        refresh: &mut bool,
    ) {
        let p = theme::ui_palette(ui);
        let currency = d.currency.as_deref();
        let symbol = theme::currency_symbol(currency);
        let money = |value: i128| format!("{symbol}{}", theme::amount(value, currency));
        let company = self
            .company
            .and_then(|id| {
                self.store
                    .companies()
                    .ok()?
                    .into_iter()
                    .find(|c| c.id == id)
            })
            .map(|c| c.name)
            .unwrap_or_default();

        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.label(
                    RichText::new(&company)
                        .font(theme::semibold(20.0))
                        .color(p.text),
                );
                ui.label(
                    RichText::new(format!(
                        "Through {} · {} posted vouchers",
                        d.today, d.voucher_count
                    ))
                    .color(p.text_muted),
                );
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("↻  Refresh").clicked() {
                    *refresh = true;
                }
            });
        });
        ui.add_space(12.0);

        let since = format!("Since {}", d.from);
        let tiles = [
            (
                "Income",
                money(d.income),
                since.clone(),
                Tone::Success,
                Page::Reports,
            ),
            (
                "Expenses",
                money(d.expenses),
                "With the change in stock".to_owned(),
                Tone::Neutral,
                Page::Reports,
            ),
            (
                "Net profit",
                money(d.profit),
                if d.profit >= 0 {
                    since.clone()
                } else {
                    format!("A loss {}", since.to_lowercase())
                },
                if d.profit >= 0 {
                    Tone::Success
                } else {
                    Tone::Danger
                },
                Page::Reports,
            ),
            (
                "Receivables",
                money(d.receivable),
                if d.overdue_count > 0 {
                    format!(
                        "{} open · {} overdue ({})",
                        d.receivable_count,
                        d.overdue_count,
                        money(d.overdue)
                    )
                } else {
                    format!("{} open invoices · none overdue", d.receivable_count)
                },
                if d.overdue_count > 0 {
                    Tone::Danger
                } else {
                    Tone::Info
                },
                Page::Outstanding,
            ),
            (
                "Payables",
                money(d.payable),
                format!("{} open supplier invoices", d.payable_count),
                Tone::Accent,
                Page::Outstanding,
            ),
            (
                "Low stock",
                d.low_stock.to_string(),
                if d.low_stock == 1 {
                    "item at or below its reorder level".to_owned()
                } else {
                    "items at or below their reorder level".to_owned()
                },
                if d.low_stock > 0 {
                    Tone::Warning
                } else {
                    Tone::Neutral
                },
                Page::Stock,
            ),
        ];
        let gap = 14.0;
        let available = ui.available_width();
        let columns = (((available + gap) / (230.0 + gap)).floor() as usize).clamp(1, 6);
        let columns = match columns {
            4 | 5 => 3,
            n => n,
        };
        let width = (available - gap * (columns as f32 - 1.0)) / columns as f32;
        for row in tiles.chunks(columns) {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for (label, value, note, tone, page) in row {
                    let response = theme::stat_tile(ui, width, label, value, note, *tone)
                        .interact(Sense::click())
                        .on_hover_cursor(egui::CursorIcon::PointingHand);
                    if response.hovered() || response.has_focus() {
                        theme::paint_outline(ui, response.rect, p.accent, theme::CORNER);
                    }
                    if response.clicked() {
                        *action = Some(Action::Go(*page));
                    }
                }
            });
            ui.add_space(gap - ui.spacing().item_spacing.y);
        }

        let wide = available > 900.0;
        let left_width = if wide {
            (available - gap) * 0.6
        } else {
            available
        };
        let right_width = if wide {
            available - gap - left_width
        } else {
            available
        };
        let picked = std::cell::Cell::new(None);
        if let Some(Err(error)) = &d.to_do {
            ui.colored_label(
                ui.visuals().error_fg_color,
                format!("Could not read what is left to do: {error}"),
            );
        }
        let to_do = match &d.to_do {
            Some(Ok(list)) => list.as_slice(),
            _ => &[],
        };
        if !to_do.is_empty() {
            theme::card(ui, |ui| {
                ui.set_width(ui.available_width());
                theme::card_title(ui, "To do", None);
                let height = if to_do.len() > 7 {
                    7.0 * 28.0
                } else {
                    f32::INFINITY
                };
                egui::ScrollArea::vertical()
                    .id_salt("dashboard-to-do")
                    .max_height(height)
                    .show(ui, |ui| {
                        for (index, entry) in to_do.iter().enumerate() {
                            ui.horizontal(|ui| {
                                if ui
                                    .link(RichText::new(&entry.what).color(p.accent))
                                    .clicked()
                                {
                                    picked.set(Some(Action::ToDo(index)));
                                }
                                if entry.count > 1 {
                                    ui.label(
                                        RichText::new(entry.count.to_string())
                                            .font(theme::semibold(13.5))
                                            .color(p.text),
                                    );
                                }
                                if let Some(amount) = entry.amount {
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        ui.label(RichText::new(money(amount)).color(p.text));
                                    });
                                }
                            });
                        }
                    });
            });
            ui.add_space(gap);
        }
        let mut recent = |ui: &mut egui::Ui| {
            ui.set_width(left_width);
            theme::card(ui, |ui| {
                ui.horizontal(|ui| {
                    theme::card_title(ui, "Recent vouchers", Some("The latest entries by date"));
                    ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                        if theme::ghost_button(ui, RichText::new("Open day book →").color(p.accent))
                            .clicked()
                        {
                            picked.set(Some(Action::Go(Page::DayBook)));
                        }
                    });
                });
                if d.recent.is_empty() {
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new("No vouchers yet. Press F5, F6 or F7 to record one.")
                            .color(p.text_muted),
                    );
                    ui.add_space(8.0);
                    return;
                }
                let amount_width = 130.0;
                let rest =
                    (ui.available_width() - 76.0 - 84.0 - amount_width - 3.0 * 14.0).max(120.0);
                let left = Layout::left_to_right(Align::Center);
                egui::Grid::new("dashboard-recent")
                    .num_columns(4)
                    .spacing(Vec2::new(14.0, 8.0))
                    .min_col_width(0.0)
                    .show(ui, |ui| {
                        for heading in ["Date", "Type", "Particulars"] {
                            ui.label(theme::caption(heading, p.text_faint));
                        }
                        ui.allocate_ui_with_layout(
                            Vec2::new(amount_width, 20.0),
                            Layout::right_to_left(Align::Center),
                            |ui| {
                                ui.label(theme::caption("Amount", p.text_faint));
                            },
                        );
                        ui.end_row();
                        for entry in &d.recent {
                            let voucher = &entry.voucher;
                            ui.label(RichText::new(&voucher.date).color(p.text_muted));
                            ui.allocate_ui_with_layout(Vec2::new(84.0, 20.0), left, |ui| {
                                let name = balance::voucher_types::base_name(voucher.kind);
                                theme::badge(ui, name, voucher_tone(voucher.kind))
                            });
                            let particulars =
                                match (voucher.reference.trim(), voucher.narration.trim()) {
                                    ("", "") => format!("Voucher #{}", voucher.id),
                                    ("", narration) => narration.to_owned(),
                                    (reference, "") => reference.to_owned(),
                                    (reference, narration) => format!("{reference} · {narration}"),
                                };
                            ui.allocate_ui_with_layout(Vec2::new(rest, 20.0), left, |ui| {
                                ui.set_min_width(rest);
                                ui.add(egui::Label::new(&particulars).truncate())
                                    .on_hover_text(format!(
                                        "Voucher #{}\n{particulars}",
                                        voucher.id
                                    ));
                            });
                            ui.allocate_ui_with_layout(
                                Vec2::new(amount_width, 20.0),
                                Layout::right_to_left(Align::Center),
                                |ui| {
                                    ui.label(
                                        RichText::new(money(entry.debit_total))
                                            .font(theme::semibold(13.5))
                                            .color(p.text),
                                    );
                                },
                            );
                            ui.end_row();
                        }
                    });
            });
        };
        let mut side = |ui: &mut egui::Ui| {
            ui.set_width(right_width);
            theme::card(ui, |ui| {
                theme::card_title(
                    ui,
                    "Quick actions",
                    Some("Function keys work from any screen"),
                );
                let button_width = (ui.available_width() - 8.0) / 2.0;
                let quick = [
                    ("✏", "Payment", "F5", Action::Voucher(VoucherKind::Payment)),
                    ("✏", "Receipt", "F6", Action::Voucher(VoucherKind::Receipt)),
                    ("✏", "Journal", "F7", Action::Voucher(VoucherKind::Journal)),
                    ("✏", "Contra", "F4", Action::Voucher(VoucherKind::Transfer)),
                    (
                        "📃",
                        "Sales invoice",
                        "F8",
                        Action::Invoice(InvoiceKind::Sale),
                    ),
                    (
                        "📃",
                        "Purchase invoice",
                        "F9",
                        Action::Invoice(InvoiceKind::Purchase),
                    ),
                    ("📒", "Ledgers", "", Action::Go(Page::Ledger)),
                    ("📈", "Financial reports", "", Action::Go(Page::Reports)),
                ];
                for pair in quick.chunks(2) {
                    ui.horizontal(|ui| {
                        for (icon, label, keys, target) in pair {
                            let mut button = egui::Button::new(format!("{icon}  {label}"))
                                .min_size(Vec2::new(button_width, 34.0));
                            if !keys.is_empty() {
                                button = button.right_text(
                                    RichText::new(*keys).size(11.0).color(p.text_faint),
                                );
                            }
                            if ui.add(button).clicked() {
                                picked.set(Some(*target));
                            }
                        }
                    });
                }
            });
            ui.add_space(gap);
            theme::card(ui, |ui| {
                theme::card_title(ui, "Financial position", None);
                egui::Grid::new("dashboard-position")
                    .num_columns(2)
                    .spacing(Vec2::new(14.0, 8.0))
                    .show(ui, |ui| {
                        for (label, value) in [
                            ("Assets", d.assets),
                            ("Liabilities", d.liabilities),
                            ("Owners' funds and profit", d.assets - d.liabilities),
                        ] {
                            ui.label(RichText::new(label).color(p.text_muted));
                            ui.label(
                                RichText::new(money(value))
                                    .font(theme::semibold(14.0))
                                    .color(p.text),
                            );
                            ui.end_row();
                        }
                    });
            });
        };
        if wide {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                ui.vertical(&mut recent);
                ui.vertical(&mut side);
            });
        } else {
            recent(ui);
            ui.add_space(gap);
            side(ui);
        }
        if let Some(picked) = picked.get() {
            *action = Some(picked);
        }
    }

    fn welcome(&mut self, ui: &mut egui::Ui) {
        let p = theme::ui_palette(ui);
        let companies = self.store.companies().unwrap_or_default();
        let mut chosen = None;
        let mut create = false;
        let mut migrate = false;
        let width = ui.available_width().min(640.0);
        ui.vertical_centered(|ui| {
            ui.add_space(24.0);
            ui.set_max_width(width);
            theme::card(ui, |ui| {
                ui.add_space(6.0);
                ui.label(
                    RichText::new("Welcome to Balance")
                        .font(theme::semibold(26.0))
                        .color(p.text),
                );
                ui.label(
                    RichText::new(if companies.is_empty() {
                        "Create your first company to start keeping books."
                    } else {
                        "Pick the company you want to work on."
                    })
                    .color(p.text_muted),
                );
                ui.add_space(14.0);
                for company in &companies {
                    let (rect, response) = ui
                        .allocate_exact_size(Vec2::new(ui.available_width(), 52.0), Sense::click());
                    let painter = ui.painter();
                    painter.rect_filled(
                        rect,
                        CornerRadius::same(theme::CORNER),
                        if response.hovered() {
                            p.hover
                        } else {
                            p.surface_alt
                        },
                    );
                    theme::paint_outline(
                        ui,
                        rect,
                        if response.hovered() {
                            p.accent
                        } else {
                            p.border
                        },
                        theme::CORNER,
                    );
                    let avatar = egui::Pos2::new(rect.left() + 28.0, rect.center().y);
                    painter.circle_filled(avatar, 16.0, p.accent);
                    painter.text(
                        avatar,
                        Align2::CENTER_CENTER,
                        initials(&company.name),
                        theme::semibold(12.5),
                        p.on_accent,
                    );
                    painter.text(
                        egui::Pos2::new(rect.left() + 56.0, rect.center().y),
                        Align2::LEFT_CENTER,
                        &company.name,
                        theme::semibold(15.0),
                        p.text,
                    );
                    painter.text(
                        egui::Pos2::new(rect.right() - 16.0, rect.center().y),
                        Align2::RIGHT_CENTER,
                        "Open →",
                        FontId::proportional(13.0),
                        if response.hovered() {
                            p.accent
                        } else {
                            p.text_faint
                        },
                    );
                    if response
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                    {
                        chosen = Some(company.id);
                    }
                    ui.add_space(2.0);
                }
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    create = theme::primary_button(
                        ui,
                        if companies.is_empty() {
                            "+  Create your first company"
                        } else {
                            "+  New company"
                        },
                    )
                    .clicked();
                    migrate = ui.button("Move from Tally").clicked();
                });
                ui.add_space(4.0);
            });
            ui.add_space(14.0);
            ui.label(
                RichText::new("Tip: press Ctrl+K anywhere to jump to a screen.")
                    .size(12.0)
                    .color(p.text_faint),
            );
        });
        if let Some(id) = chosen {
            self.switch_company(id);
        }
        if migrate {
            self.navigate(Page::Migration);
        }
        if create {
            self.navigate(Page::Company);
        }
    }
}

fn voucher_tone(kind: VoucherKind) -> Tone {
    match kind {
        VoucherKind::Payment | VoucherKind::Purchase | VoucherKind::DebitNote => Tone::Warning,
        VoucherKind::Receipt | VoucherKind::Sales | VoucherKind::CreditNote => Tone::Success,
        VoucherKind::Transfer => Tone::Info,
        VoucherKind::Journal => Tone::Neutral,
    }
}

fn nav_row(
    ui: &mut egui::Ui,
    p: &Palette,
    icon: &str,
    label: &str,
    selected: bool,
    dim: bool,
) -> egui::Response {
    let width = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 32.0), Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel, true, selected, label)
    });
    let painter = ui.painter();
    if selected {
        painter.rect_filled(rect, CornerRadius::same(theme::CORNER), p.selection);
    } else if response.hovered() {
        painter.rect_filled(rect, CornerRadius::same(theme::CORNER), p.sidebar_hover);
    }
    let text = if selected {
        p.on_selection
    } else if dim {
        p.sidebar_muted
    } else {
        p.sidebar_text
    };
    painter.text(
        rect.left_center() + Vec2::new(22.0, 0.0),
        Align2::CENTER_CENTER,
        icon,
        FontId::proportional(14.0),
        if selected {
            p.on_selection
        } else {
            p.sidebar_muted
        },
    );
    painter.text(
        rect.left_center() + Vec2::new(40.0, 0.0),
        Align2::LEFT_CENTER,
        label,
        if selected {
            theme::semibold(13.5)
        } else {
            FontId::proportional(13.5)
        },
        text,
    );
    if response.has_focus() {
        theme::paint_outline(ui, rect, text, theme::CORNER);
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn palette_row(ui: &mut egui::Ui, p: &Palette, entry: &Entry, selected: bool) -> egui::Response {
    let width = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 38.0), Sense::click());
    let painter = ui.painter();
    if selected {
        painter.rect_filled(rect, CornerRadius::same(theme::CORNER), p.selection);
    } else if response.hovered() {
        painter.rect_filled(rect, CornerRadius::same(theme::CORNER), p.hover);
    }
    painter.text(
        rect.left_center() + Vec2::new(20.0, 0.0),
        Align2::CENTER_CENTER,
        entry.icon,
        FontId::proportional(15.0),
        if selected {
            p.on_selection
        } else {
            p.text_muted
        },
    );
    painter.text(
        rect.left_center() + Vec2::new(40.0, 0.0),
        Align2::LEFT_CENTER,
        &entry.label,
        if selected {
            theme::semibold(14.0)
        } else {
            FontId::proportional(14.0)
        },
        if selected { p.on_selection } else { p.text },
    );
    let mut right = rect.right() - 12.0;
    if !entry.keys.is_empty() {
        let galley = painter.layout_no_wrap(
            entry.keys.to_owned(),
            FontId::proportional(11.0),
            p.text_muted,
        );
        let keys = egui::Rect::from_min_size(
            egui::Pos2::new(right - galley.size().x - 10.0, rect.center().y - 10.0),
            Vec2::new(galley.size().x + 10.0, 20.0),
        );
        painter.rect_filled(keys, CornerRadius::same(4), p.surface_alt);
        theme::paint_outline(ui, keys, p.border_strong, 4);
        painter.galley(
            keys.min + Vec2::new(5.0, (20.0 - galley.size().y) / 2.0),
            galley,
            p.text_muted,
        );
        right = keys.left() - 10.0;
    }
    painter.text(
        egui::Pos2::new(right, rect.center().y),
        Align2::RIGHT_CENTER,
        &entry.detail,
        FontId::proportional(12.0),
        if selected {
            p.on_selection
        } else {
            p.text_faint
        },
    );
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

#[cfg(test)]
mod tests {
    use super::{classify, NAV};
    use crate::theme::Tone;
    use crate::App;
    use balance::{Category, Posting, Store};
    use eframe::egui;

    #[test]
    fn classifies_status_messages() {
        assert!(classify("Voucher 4 saved", "") == Tone::Success);
        assert!(
            classify(
                "Opening bill 3 posted. Find it under Invoices or Outstanding.",
                ""
            ) == Tone::Success
        );
        assert!(classify("No opening balance recorded for this ledger", "") == Tone::Warning);
        assert!(classify("Select a stock item", "") == Tone::Warning);
        assert!(classify("Saved. Could not refresh the register: busy", "") == Tone::Warning);
        assert!(classify("The start date must not be after the end date", "") == Tone::Danger);
        assert!(classify("Invoice 2 saved", "Invoice 2 saved") == Tone::Danger);
    }

    #[test]
    fn every_page_is_listed_once() {
        let mut pages: Vec<_> = NAV
            .iter()
            .flat_map(|s| s.items.iter().map(|i| i.page))
            .collect();
        let total = pages.len();
        pages.sort_by_key(|p| format!("{p:?}"));
        pages.dedup();
        assert_eq!(pages.len(), total);
        assert_eq!(total, 34);
    }

    #[test]
    fn dashboard_renders_with_a_consistent_cutoff() {
        let mut store = Store::memory().unwrap();
        let company = store.create_company("Dashboard demo").unwrap();
        let cash = store
            .create_ledger(company, "Cash", Category::Asset)
            .unwrap();
        let income = store
            .create_ledger(company, "Services", Category::Income)
            .unwrap();
        let today = super::today();
        for (date, amount) in [(today.as_str(), 1000), ("9999-12-31", 9000)] {
            store
                .post_voucher(
                    company,
                    date,
                    "Example",
                    &[
                        Posting {
                            ledger_id: cash,
                            amount,
                        },
                        Posting {
                            ledger_id: income,
                            amount: -amount,
                        },
                    ],
                )
                .unwrap();
        }
        let mut app = App::new(store, "demo.db".into());
        app.switch_company(company);
        for mode in [egui::Theme::Light, egui::Theme::Dark] {
            let context = egui::Context::default();
            crate::theme::install(&context);
            context.set_theme(mode);
            let frame = context.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1360.0, 860.0),
                    )),
                    ..Default::default()
                },
                |context| app.shell_update(context),
            );
            assert_eq!(context.theme(), mode);
            assert!(!frame.shapes.is_empty());
        }
        let dashboard = app.shell.dashboard.as_ref().unwrap().data.as_ref().unwrap();
        assert_eq!(dashboard.voucher_count, 1);
        assert_eq!(dashboard.recent[0].voucher.date, today);
        assert_eq!(dashboard.income, 1000);
        assert_eq!(dashboard.assets, 1000);
    }
}
