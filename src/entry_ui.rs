//! Voucher and invoice entry with the keyboard alone: Enter moves on, Ctrl+A
//! saves and Alt+C creates a missing ledger or item.
use crate::{desk_ui::name_box, dialogs, shell, theme, App, Page};
use balance::{
    cli::{
        entry::{preview_invoice, saved_entry, InvoicePreview, SavedEntry},
        forms::{self, Answer, Source},
    },
    entry_reads::{LedgerFacts, RecentEntry},
    format_amount,
    party_money::PartyBill,
    tables::grouped,
    InvoiceKind, VoucherKind,
};
use eframe::egui::{self, Id, Key, Modifiers, RichText};
use serde_json::{json, Map, Value};
use std::{collections::HashMap, rc::Rc};

type Names = Rc<Vec<(i64, String)>>;

const KINDS: [(VoucherKind, &str, &str, &str); 8] = [
    (VoucherKind::Transfer, "Contra", "F4", "contra"),
    (VoucherKind::Payment, "Payment", "F5", "payment"),
    (VoucherKind::Receipt, "Receipt", "F6", "receipt"),
    (VoucherKind::Journal, "Journal", "F7", "journal"),
    (VoucherKind::Sales, "Sales", "F8", "sales"),
    (VoucherKind::Purchase, "Purchase", "F9", "purchase"),
    (
        VoucherKind::CreditNote,
        "Credit note",
        "Ctrl F8",
        "credit-note",
    ),
    (
        VoucherKind::DebitNote,
        "Debit note",
        "Ctrl F9",
        "debit-note",
    ),
];

fn place(kind: VoucherKind) -> usize {
    KINDS
        .iter()
        .position(|(known, ..)| *known == kind)
        .unwrap_or(0)
}

#[derive(Default, Clone, Debug)]
struct Row {
    ledger: String,
    /// The amount of a payment or receipt, or the debit of a journal.
    debit: String,
    credit: String,
}

impl Row {
    fn blank(&self) -> bool {
        self.ledger.trim().is_empty()
            && self.debit.trim().is_empty()
            && self.credit.trim().is_empty()
    }
}

#[derive(Default, Clone, Debug)]
struct ItemRow {
    item: String,
    quantity: String,
    rate: String,
    discount: String,
    godown: String,
    free: String,
    batch: String,
    ledger: String,
    /// The rate and discount filled in, and the quantity they are for.
    offered: Option<[String; 3]>,
}

impl ItemRow {
    fn blank(&self) -> bool {
        self.item.trim().is_empty()
            && self.quantity.trim().is_empty()
            && self.rate.trim().is_empty()
    }

    fn value(&self) -> Value {
        let mut map = Map::new();
        for (key, text) in [
            ("item", &self.item),
            ("qty", &self.quantity),
            ("rate", &self.rate),
            ("discount", &self.discount),
            ("godown", &self.godown),
            ("free", &self.free),
            ("batch", &self.batch),
            ("ledger", &self.ledger),
        ] {
            if !text.trim().is_empty() {
                map.insert(key.into(), json!(text.trim()));
            }
        }
        Value::Object(map)
    }
}

struct Editing {
    voucher: i64,
    alterations: i64,
    /// The form as it was loaded.
    before: String,
}

#[derive(Default)]
struct EntryForm {
    editing: Option<Editing>,
    /// A saved voucher shown as debits and credits, whatever its kind.
    plain: bool,
    date: String,
    number: String,
    narration: String,
    party: String,
    /// Cash or bank, or where the money of a contra comes from.
    bank: String,
    trade: String,
    cheque: String,
    rows: Vec<Row>,
    items: Vec<ItemRow>,
    charges: Vec<Row>,
    discount: Row,
    due: String,
    supplier_number: String,
    supplier_date: String,
    state: String,
    round_off: String,
    reverse_charge: bool,
    no_gst: bool,
    over_limit: bool,
    /// Asking whether to delete the voucher being changed.
    deleting: bool,
    export_with_tax: bool,
    more: bool,
    bills: Vec<(PartyBill, String)>,
    /// The party, day and amount the bills were loaded and shared out for.
    bills_for: String,
    shared_for: String,
    /// Someone typed against a bill, so the shares stay as they are.
    bills_typed: bool,
    preview_for: String,
    preview: Option<Result<InvoicePreview, String>>,
    error: String,
}

impl EntryForm {
    fn in_use(&self) -> bool {
        if let Some(editing) = &self.editing {
            return editing.before != self.typed();
        }
        !self.party.trim().is_empty()
            || !self.narration.trim().is_empty()
            || self
                .rows
                .iter()
                .chain(&self.charges)
                .any(|row| !row.blank())
            || self.items.iter().any(|row| !row.blank())
    }

    /// Everything typed in, to tell whether a loaded voucher was changed.
    fn typed(&self) -> String {
        let rows = |rows: &[Row]| -> Vec<Row> {
            rows.iter().filter(|row| !row.blank()).cloned().collect()
        };
        let items: Vec<_> = self.items.iter().filter(|row| !row.blank()).collect();
        format!(
            "{:?}",
            (
                [
                    &self.date,
                    &self.number,
                    &self.narration,
                    &self.party,
                    &self.trade,
                    &self.due,
                    &self.supplier_number,
                    &self.supplier_date,
                    &self.state,
                    &self.round_off,
                ],
                [self.no_gst, self.reverse_charge, self.export_with_tax],
                items,
                rows(&self.rows),
                rows(&self.charges),
            )
        )
    }

    fn invoice(&self, kind: VoucherKind) -> bool {
        !self.plain && matches!(kind, VoucherKind::Sales | VoucherKind::Purchase)
    }

    fn journal(&self, kind: VoucherKind) -> bool {
        self.plain
            || matches!(
                kind,
                VoucherKind::Journal | VoucherKind::CreditNote | VoucherKind::DebitNote
            )
    }

    fn lines(&self) -> impl Iterator<Item = &Row> {
        self.rows.iter().filter(|row| !row.blank())
    }
}

/// Where a name was being typed when Alt+C was pressed.
#[derive(Clone, Copy, PartialEq)]
enum Slot {
    Party,
    Bank,
    Trade,
    RoundOff,
    Discount,
    Row(usize),
    Charge(usize),
    Item(usize),
}

struct Creating {
    slot: Slot,
    name: String,
    /// Account group of a ledger, or unit of an item.
    under: String,
    gst_rate: String,
    gstin: String,
    state: String,
    error: String,
    fresh: bool,
}

struct Saved {
    kind: VoucherKind,
    voucher: i64,
    what: String,
}

pub(crate) struct Entries {
    kind: VoucherKind,
    forms: [EntryForm; 8],
    names: HashMap<Source, Names>,
    /// Cash and bank ledgers.
    money: Option<Names>,
    facts: HashMap<(i64, String), LedgerFacts>,
    recent: Option<(VoucherKind, Vec<RecentEntry>)>,
    typing: Option<Slot>,
    /// The field to go on from after its ledger or item was created.
    resume: Option<Slot>,
    creating: Option<Creating>,
    saved: Option<Saved>,
    /// Put the cursor in the first field.
    start: bool,
}

impl Default for Entries {
    fn default() -> Self {
        Self {
            kind: VoucherKind::Payment,
            forms: Default::default(),
            names: HashMap::new(),
            money: None,
            facts: HashMap::new(),
            recent: None,
            typing: None,
            resume: None,
            creating: None,
            saved: None,
            start: true,
        }
    }
}

impl Entries {
    pub(crate) fn in_use(&self) -> bool {
        self.forms.iter().any(EntryForm::in_use)
    }

    /// Forget what was read, because the books changed.
    pub(crate) fn refresh(&mut self) {
        self.names.clear();
        self.money = None;
        self.facts.clear();
        self.recent = None;
        for form in &mut self.forms {
            form.bills_for.clear();
            form.preview_for.clear();
        }
    }

    /// Whether the creation window was opened from this field and is done.
    fn resumes(&mut self, slot: Slot, chain: &mut Chain) -> bool {
        let found = self.creating.is_none() && self.resume == Some(slot);
        if found {
            self.resume = None;
            chain.from = Some(chain.ids.len());
        }
        found
    }

    fn known(&mut self, store: &balance::Store, company: i64, source: Source) -> Names {
        self.names
            .entry(source)
            .or_insert_with(|| {
                Rc::new(forms::suggestions(store, company, source).unwrap_or_default())
            })
            .clone()
    }

    fn money(&mut self, store: &balance::Store, company: i64) -> Names {
        self.money
            .get_or_insert_with(|| Rc::new(store.money_ledgers(company).unwrap_or_default()))
            .clone()
    }

    fn id_of(
        &mut self,
        store: &balance::Store,
        company: i64,
        source: Source,
        name: &str,
    ) -> Option<i64> {
        let name = name.trim().to_lowercase();
        if name.is_empty() {
            return None;
        }
        self.known(store, company, source)
            .iter()
            .find(|(_, known)| known.to_lowercase() == name)
            .map(|(id, _)| *id)
    }

    fn facts(
        &mut self,
        store: &balance::Store,
        company: i64,
        ledger: &str,
        date: &str,
    ) -> Option<LedgerFacts> {
        let id = self.id_of(store, company, Source::Ledger, ledger)?;
        if let Some(facts) = self.facts.get(&(id, date.to_owned())) {
            return Some(facts.clone());
        }
        let facts = store.ledger_facts(company, id, date).ok()?;
        self.facts.insert((id, date.to_owned()), facts.clone());
        Some(facts)
    }
}

/// The fields in the order Enter goes through them.
#[derive(Default)]
struct Chain {
    ids: Vec<Id>,
    /// The field that Enter was pressed in, or the place to go on from.
    from: Option<usize>,
}

impl Chain {
    fn add(&mut self, ui: &egui::Ui, response: &egui::Response, picked: bool) -> bool {
        self.ids.push(response.id);
        let entered = response.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
        if entered || picked {
            self.from = Some(self.ids.len());
        }
        entered || picked
    }

    fn text(
        &mut self,
        ui: &mut egui::Ui,
        id: Id,
        text: &mut String,
        width: f32,
        hint: &str,
    ) -> egui::Response {
        let response = ui.add_sized(
            [width, 23.0],
            egui::TextEdit::singleline(text).id(id).hint_text(hint),
        );
        self.add(ui, &response, false);
        response
    }

    /// Returns the response and whether the name is now complete.
    fn name(
        &mut self,
        ui: &mut egui::Ui,
        id: Id,
        text: &mut String,
        names: &Names,
        width: f32,
    ) -> (egui::Response, bool) {
        let before = text.clone();
        let response = name_box(ui, id, text, names, width);
        let picked = *text != before && !response.changed() && !response.lost_focus();
        let entered = self.add(ui, &response, picked);
        let done = entered || response.lost_focus();
        (response, done)
    }

    fn finish(self, ui: &egui::Ui) {
        if let Some(id) = self.from.and_then(|at| self.ids.get(at)) {
            ui.memory_mut(|memory| memory.request_focus(*id));
        }
    }
}

fn labelled<R>(
    ui: &mut egui::Ui,
    name: &str,
    width: f32,
    add: impl FnOnce(&mut egui::Ui) -> R,
) -> R {
    let p = theme::ui_palette(ui);
    ui.allocate_ui_with_layout(
        egui::vec2(width, 62.0),
        egui::Layout::top_down(egui::Align::Min),
        |ui| {
            ui.set_width(width);
            ui.spacing_mut().item_spacing.y = 3.0;
            ui.label(RichText::new(name).size(12.5).color(p.text_muted));
            add(ui)
        },
    )
    .inner
}

fn parsed(text: &str) -> i64 {
    let text = text.trim().replace(',', "");
    match text.strip_prefix('-') {
        Some(rest) => -balance::parse_amount(rest).unwrap_or(0),
        None => balance::parse_amount(&text).unwrap_or(0),
    }
}

fn shown_balance(amount: i64) -> String {
    let side = if amount < 0 { "Cr" } else { "Dr" };
    format!(
        "{} {side}",
        grouped(i128::from(amount.unsigned_abs()), 2, true)
    )
}

fn figure(ui: &mut egui::Ui, text: impl Into<RichText>, width: f32) {
    let galley = egui::WidgetText::from(text.into()).into_galley(
        ui,
        Some(egui::TextWrapMode::Extend),
        width,
        egui::TextStyle::Body,
    );
    let size = egui::vec2(width.max(galley.size().x), 23.0);
    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    let at = rect.right_center() - egui::vec2(galley.size().x, galley.size().y / 2.0);
    ui.painter().galley(at, galley, ui.visuals().text_color());
}

fn keep_blank_row<T: Default>(rows: &mut Vec<T>, blank: impl Fn(&T) -> bool) {
    if rows.last().is_none_or(|row| !blank(row)) {
        rows.push(T::default());
    }
}

impl App {
    pub(crate) fn open_entry(&mut self, kind: VoucherKind) {
        self.entries.kind = kind;
        self.entries.start = true;
        self.navigate(Page::Entry);
    }

    /// Bring a saved voucher back into its form.
    pub(crate) fn edit_entry(&mut self, company: i64, voucher: i64) {
        let alterations = self.store.alterations(company, voucher).unwrap_or(0);
        let entry = match saved_entry(&mut self.store, company, voucher) {
            Ok(entry) => entry,
            Err(error) => return self.failure(error),
        };
        let mut form = EntryForm {
            editing: Some(Editing {
                voucher,
                alterations,
                before: String::new(),
            }),
            ..Default::default()
        };
        let kind = match entry {
            SavedEntry::Detailed(invoice) => {
                match self.store.invoice_draft(company, invoice) {
                    Ok(draft) => {
                        self.load_invoice_form(draft, Some(invoice));
                        self.navigate(Page::Invoice);
                    }
                    Err(error) => self.failure(error),
                }
                return;
            }
            SavedEntry::Voucher(voucher) => {
                let names = self.entries.known(&self.store, company, Source::Ledger);
                form.plain = true;
                form.date = voucher.date;
                form.number = voucher.reference;
                form.narration = voucher.narration;
                form.rows = voucher
                    .postings
                    .iter()
                    .map(|posting| {
                        let amount = format_amount(posting.amount.saturating_abs());
                        let (debit, credit) = if posting.amount < 0 {
                            (String::new(), amount)
                        } else {
                            (amount, String::new())
                        };
                        Row {
                            ledger: names
                                .iter()
                                .find(|(id, _)| *id == posting.ledger_id)
                                .map(|(_, name)| name.clone())
                                .unwrap_or_default(),
                            debit,
                            credit,
                        }
                    })
                    .collect();
                voucher.kind
            }
            SavedEntry::Invoice(values) => {
                fill_invoice(&mut form, &values);
                if values["kind"] == "sale" {
                    VoucherKind::Sales
                } else {
                    VoucherKind::Purchase
                }
            }
        };
        let old = &self.entries.forms[place(kind)];
        if old.in_use() && old.editing.as_ref().is_none_or(|e| e.voucher != voucher) {
            self.open_entry(kind);
            self.message = "Save or clear this voucher before opening another one.".into();
            return;
        }
        let before = form.typed();
        if let Some(editing) = &mut form.editing {
            editing.before = before;
        }
        self.entries.forms[place(kind)] = form;
        self.message.clear();
        self.open_entry(kind);
    }

    pub(crate) fn entry_page(&mut self, ui: &mut egui::Ui, company: i64) {
        let mut entries = std::mem::take(&mut self.entries);
        let mut form = std::mem::take(&mut entries.forms[place(entries.kind)]);
        let kind = entries.kind;
        let (save, create) = ui.input_mut(|input| {
            (
                input.consume_key(Modifiers::COMMAND, Key::A)
                    || input.consume_key(Modifiers::COMMAND, Key::Enter),
                input.consume_key(Modifiers::ALT, Key::C),
            )
        });
        let open = entries.creating.is_some();
        if create && !open {
            entries.creating = entries.typing.map(|slot| Creating::new(slot, kind, &form));
        }
        if form.date.is_empty() {
            form.date = shell::today();
        }
        let next = kind_tabs(ui, kind, form.editing.is_some());
        ui.add_space(6.0);
        entries.typing = None;
        let mut chain = Chain::default();
        ui.push_id(("entry", place(kind)), |ui| {
            // Behind the small window nothing takes the keyboard.
            ui.add_enabled_ui(!open, |ui| {
                self.entry_fields(ui, company, &mut entries, &mut form, &mut chain);
            });
        });
        let clicked = self.entry_buttons(ui, &mut entries, &mut form, &mut chain);
        if entries.start && !open {
            // The date is there already, so begin with what must be typed.
            if let Some(id) = chain.ids.get(2) {
                ui.memory_mut(|memory| memory.request_focus(*id));
            }
            entries.start = false;
        } else if !open {
            chain.finish(ui);
        }
        if (save && !open) || clicked {
            self.save_entry(company, &mut entries, &mut form);
        }
        entries.forms[place(kind)] = form;
        if open {
            self.create_window(ui.ctx(), company, &mut entries, save);
        }
        let mut change = None;
        self.recent_list(ui, company, &mut entries, &mut change);
        if let Some(next) = next {
            entries.kind = next;
            entries.start = true;
            entries.typing = None;
        }
        self.entries = entries;
        if let Some(voucher) = change {
            self.edit_entry(company, voucher);
        }
    }

    fn entry_fields(
        &mut self,
        ui: &mut egui::Ui,
        company: i64,
        entries: &mut Entries,
        form: &mut EntryForm,
        chain: &mut Chain,
    ) {
        let kind = entries.kind;
        let invoice = form.invoice(kind);
        let grid = form.journal(kind);
        ui.horizontal_top(|ui| {
            labelled(ui, "Date", 104.0, |ui| {
                chain.text(
                    ui,
                    ui.id().with("date"),
                    &mut form.date,
                    104.0,
                    "YYYY-MM-DD",
                )
            });
            labelled(ui, "Number", 104.0, |ui| {
                chain.text(
                    ui,
                    ui.id().with("number"),
                    &mut form.number,
                    104.0,
                    "Automatic",
                )
            });
            if invoice {
                let party = if kind == VoucherKind::Sales {
                    "Customer"
                } else {
                    "Supplier"
                };
                labelled(ui, party, 270.0, |ui| {
                    self.ledger_box(
                        ui,
                        company,
                        entries,
                        chain,
                        Slot::Party,
                        &mut form.party,
                        &form.date,
                        270.0,
                    );
                });
                if kind == VoucherKind::Purchase {
                    labelled(ui, "Their invoice number", 130.0, |ui| {
                        chain.text(
                            ui,
                            ui.id().with("their"),
                            &mut form.supplier_number,
                            130.0,
                            "",
                        )
                    });
                    labelled(ui, "Their date", 104.0, |ui| {
                        chain.text(
                            ui,
                            ui.id().with("their-date"),
                            &mut form.supplier_date,
                            104.0,
                            "YYYY-MM-DD",
                        )
                    });
                }
            } else if !grid {
                let name = match kind {
                    VoucherKind::Transfer => "Money goes to",
                    VoucherKind::Payment => "Paid from",
                    _ => "Received in",
                };
                labelled(ui, name, 270.0, |ui| {
                    self.ledger_box(
                        ui,
                        company,
                        entries,
                        chain,
                        Slot::Bank,
                        &mut form.bank,
                        &form.date,
                        270.0,
                    );
                });
            }
        });
        if invoice {
            self.item_rows(ui, company, entries, form, chain);
        } else if grid {
            self.journal_rows(ui, company, entries, form, chain);
        } else {
            self.money_rows(ui, company, entries, form, chain);
        }
        ui.add_space(4.0);
        labelled(ui, "Narration", 560.0, |ui| {
            chain.text(
                ui,
                ui.id().with("narration"),
                &mut form.narration,
                560.0,
                "",
            )
        });
    }

    /// A ledger's name with its balance below.
    #[allow(clippy::too_many_arguments)]
    fn ledger_box(
        &mut self,
        ui: &mut egui::Ui,
        company: i64,
        entries: &mut Entries,
        chain: &mut Chain,
        slot: Slot,
        text: &mut String,
        date: &str,
        width: f32,
    ) -> bool {
        let p = theme::ui_palette(ui);
        let contra = entries.kind == VoucherKind::Transfer && matches!(slot, Slot::Row(_));
        let names = if slot == Slot::Bank || contra {
            entries.money(&self.store, company)
        } else {
            entries.known(&self.store, company, Source::Ledger)
        };
        let id = ui.id().with(("ledger", slot.key()));
        let (response, done) = chain.name(ui, id, text, &names, width);
        if response.has_focus() {
            entries.typing = Some(slot);
        }
        let done = done | entries.resumes(slot, chain);
        if matches!(slot, Slot::Party | Slot::Bank) {
            let facts = entries.facts(&self.store, company, text, date);
            let line = facts.map_or_else(String::new, |f| {
                format!("Balance {}", shown_balance(f.balance))
            });
            ui.label(RichText::new(line).size(12.0).color(p.text_muted));
        }
        done
    }

    fn journal_rows(
        &mut self,
        ui: &mut egui::Ui,
        company: i64,
        entries: &mut Entries,
        form: &mut EntryForm,
        chain: &mut Chain,
    ) {
        let p = theme::ui_palette(ui);
        keep_blank_row(&mut form.rows, Row::blank);
        let sum = |rows: &[Row]| {
            rows.iter().fold((0_i64, 0_i64), |(debit, credit), row| {
                (
                    debit.saturating_add(parsed(&row.debit)),
                    credit.saturating_add(parsed(&row.credit)),
                )
            })
        };
        let mut ended = false;
        egui::Grid::new("journal")
            .spacing([10.0, 6.0])
            .show(ui, |ui| {
                for heading in ["Ledger", "Debit", "Credit"] {
                    ui.label(RichText::new(heading).size(12.5).color(p.text_muted));
                }
                ui.end_row();
                let count = form.rows.len();
                for index in 0..count {
                    let (debit, credit) = sum(&form.rows);
                    let row = &mut form.rows[index];
                    let done = self.ledger_box(
                        ui,
                        company,
                        entries,
                        chain,
                        Slot::Row(index),
                        &mut row.ledger,
                        &form.date,
                        330.0,
                    );
                    if done && index + 1 == count && row.blank() {
                        ended = chain.from == Some(chain.ids.len());
                    }
                    if done
                        && !row.ledger.trim().is_empty()
                        && row.debit.is_empty()
                        && row.credit.is_empty()
                    {
                        // Offer what is missing to balance the voucher.
                        match debit.cmp(&credit) {
                            std::cmp::Ordering::Greater => {
                                row.credit = format_amount(debit - credit)
                            }
                            std::cmp::Ordering::Less => row.debit = format_amount(credit - debit),
                            std::cmp::Ordering::Equal => {}
                        }
                    }
                    let on_credit = !row.credit.trim().is_empty() && row.debit.trim().is_empty();
                    if on_credit && chain.from == Some(chain.ids.len()) {
                        chain.from = Some(chain.ids.len() + 1);
                    }
                    chain.text(
                        ui,
                        ui.id().with(("debit", index)),
                        &mut row.debit,
                        120.0,
                        "",
                    );
                    if !row.debit.trim().is_empty() && chain.from == Some(chain.ids.len()) {
                        chain.from = Some(chain.ids.len() + 1);
                    }
                    chain.text(
                        ui,
                        ui.id().with(("credit", index)),
                        &mut row.credit,
                        120.0,
                        "",
                    );
                    ui.end_row();
                }
            });
        if ended {
            chain.from = Some(chain.ids.len());
        }
        let (debit, credit) = sum(&form.rows);
        let text = if debit == credit {
            format!("Total {}", grouped(debit.into(), 2, true))
        } else {
            format!("Not balanced: {}", shown_balance(debit - credit))
        };
        ui.label(RichText::new(text).color(if debit == credit {
            p.text_muted
        } else {
            p.warning
        }));
    }

    fn money_rows(
        &mut self,
        ui: &mut egui::Ui,
        company: i64,
        entries: &mut Entries,
        form: &mut EntryForm,
        chain: &mut Chain,
    ) {
        let p = theme::ui_palette(ui);
        keep_blank_row(&mut form.rows, Row::blank);
        let kind = entries.kind;
        let mut ended = false;
        egui::Grid::new("money")
            .spacing([10.0, 6.0])
            .show(ui, |ui| {
                let heading = match kind {
                    VoucherKind::Transfer => "Money comes from",
                    VoucherKind::Payment => "Paid to or for",
                    _ => "Received from or for",
                };
                for heading in [heading, "Amount", ""] {
                    ui.label(RichText::new(heading).size(12.5).color(p.text_muted));
                }
                ui.end_row();
                let count = form.rows.len();
                for (index, row) in form.rows.iter_mut().enumerate() {
                    let done = self.ledger_box(
                        ui,
                        company,
                        entries,
                        chain,
                        Slot::Row(index),
                        &mut row.ledger,
                        &form.date,
                        330.0,
                    );
                    if done && index + 1 == count && row.blank() {
                        ended = chain.from == Some(chain.ids.len());
                    }
                    chain.text(
                        ui,
                        ui.id().with(("amount", index)),
                        &mut row.debit,
                        120.0,
                        "",
                    );
                    let facts = entries.facts(&self.store, company, &row.ledger, &form.date);
                    ui.label(
                        RichText::new(facts.map_or_else(String::new, |f| {
                            format!("Balance {}", shown_balance(f.balance))
                        }))
                        .size(12.0)
                        .color(p.text_muted),
                    );
                    ui.end_row();
                }
            });
        if ended {
            chain.from = Some(chain.ids.len());
        }
        if form.lines().count() > 1 {
            let total = form.lines().map(|row| i128::from(parsed(&row.debit))).sum();
            ui.label(
                RichText::new(format!("Total {}", grouped(total, 2, true))).color(p.text_muted),
            );
        }
        self.bill_rows(ui, company, entries, form, chain);
        if kind != VoucherKind::Transfer {
            ui.add_space(4.0);
            ui.horizontal_top(|ui| {
                labelled(ui, "Cheque or transfer number", 200.0, |ui| {
                    chain.text(ui, ui.id().with("cheque"), &mut form.cheque, 200.0, "")
                });
                if self.money_party(company, entries, form).is_some() {
                    labelled(ui, "Discount or charge ledger", 230.0, |ui| {
                        self.ledger_box(
                            ui,
                            company,
                            entries,
                            chain,
                            Slot::Discount,
                            &mut form.discount.ledger,
                            &form.date,
                            230.0,
                        );
                    });
                    labelled(ui, "Discount amount", 110.0, |ui| {
                        chain.text(
                            ui,
                            ui.id().with("discount"),
                            &mut form.discount.debit,
                            110.0,
                            "",
                        )
                    });
                }
            });
        }
    }

    /// The party a payment or receipt settles bills with.
    fn money_party(
        &self,
        company: i64,
        entries: &mut Entries,
        form: &EntryForm,
    ) -> Option<(String, InvoiceKind)> {
        let side = match entries.kind {
            VoucherKind::Receipt => InvoiceKind::Sale,
            VoucherKind::Payment => InvoiceKind::Purchase,
            _ => return None,
        };
        let mut lines = form.lines();
        let (row, None) = (lines.next()?, lines.next()) else {
            return None;
        };
        let facts = entries.facts(&self.store, company, &row.ledger, &form.date)?;
        (facts.party == Some(side) || !form.bills.is_empty())
            .then(|| (row.ledger.trim().to_owned(), side))
    }

    fn bill_rows(
        &mut self,
        ui: &mut egui::Ui,
        company: i64,
        entries: &mut Entries,
        form: &mut EntryForm,
        chain: &mut Chain,
    ) {
        let p = theme::ui_palette(ui);
        let side = match entries.kind {
            VoucherKind::Receipt => InvoiceKind::Sale,
            VoucherKind::Payment => InvoiceKind::Purchase,
            _ => return,
        };
        let filled: Vec<Row> = form.lines().take(2).cloned().collect();
        let only = filled.first().filter(|_| filled.len() == 1).cloned();
        let key = only.as_ref().map_or_else(String::new, |row| {
            format!("{}|{}", row.ledger.trim().to_lowercase(), form.date.trim())
        });
        if form.bills_for != key {
            let id = only
                .as_ref()
                .and_then(|row| entries.id_of(&self.store, company, Source::Ledger, &row.ledger));
            form.bills = id
                .and_then(|id| {
                    self.store
                        .party_bills(company, id, side, form.date.trim())
                        .ok()
                })
                .unwrap_or_default()
                .into_iter()
                .map(|bill| (bill, String::new()))
                .collect();
            form.bills_for = key;
            form.shared_for.clear();
            form.bills_typed = false;
        }
        let Some(row) = only.filter(|_| !form.bills.is_empty()) else {
            return;
        };
        let money = parsed(&row.debit).saturating_add(parsed(&form.discount.debit));
        let share = money.to_string();
        if !form.bills_typed && form.shared_for != share {
            let mut left = i128::from(money.max(0));
            for (bill, amount) in &mut form.bills {
                let take = left.min(bill.outstanding);
                left -= take;
                *amount = if take > 0 {
                    format_amount(i64::try_from(take).unwrap_or(i64::MAX))
                } else {
                    String::new()
                };
            }
            form.shared_for = share;
        }
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("Open bills").font(theme::semibold(13.5)));
            if form.bills_typed && ui.small_button("Oldest first").clicked() {
                form.bills_typed = false;
                form.shared_for.clear();
            }
        });
        let mut settled = 0_i64;
        egui::ScrollArea::vertical()
            .id_salt("bills")
            .max_height(230.0)
            .show(ui, |ui| {
                egui::Grid::new("bills")
                    .striped(true)
                    .spacing([14.0, 4.0])
                    .show(ui, |ui| {
                        for heading in ["Bill", "Date", "Due", "Open", "Settle now"] {
                            ui.label(RichText::new(heading).size(12.5).color(p.text_muted));
                        }
                        ui.end_row();
                        for (index, (bill, amount)) in form.bills.iter_mut().enumerate() {
                            ui.label(&bill.number);
                            ui.label(&bill.date);
                            ui.label(bill.due_date.as_deref().unwrap_or_default());
                            figure(ui, grouped(bill.outstanding, 2, true), 100.0);
                            let edit =
                                chain.text(ui, ui.id().with(("bill", index)), amount, 110.0, "");
                            if edit.has_focus() {
                                edit.scroll_to_me(None);
                            }
                            form.bills_typed |= edit.changed();
                            settled = settled.saturating_add(parsed(amount));
                            ui.end_row();
                        }
                    });
            });
        let left = money - settled;
        if !row.debit.trim().is_empty() {
            let (text, color) = match left {
                0 => ("All of it settles bills".to_owned(), p.text_muted),
                left if left > 0 => (
                    format!("{} stays on account", grouped(left.into(), 2, true)),
                    p.text_muted,
                ),
                left => (
                    format!(
                        "The bills take {} too much",
                        grouped((-left).into(), 2, true)
                    ),
                    p.danger,
                ),
            };
            ui.label(RichText::new(text).color(color));
        }
    }

    fn item_rows(
        &mut self,
        ui: &mut egui::Ui,
        company: i64,
        entries: &mut Entries,
        form: &mut EntryForm,
        chain: &mut Chain,
    ) {
        let p = theme::ui_palette(ui);
        keep_blank_row(&mut form.items, ItemRow::blank);
        keep_blank_row(&mut form.charges, Row::blank);
        self.preview_entry(company, entries, form);
        let kind = entries.kind;
        let side = if kind == VoucherKind::Sales {
            InvoiceKind::Sale
        } else {
            InvoiceKind::Purchase
        };
        let items = entries.known(&self.store, company, Source::StockItem);
        let godowns = entries.known(&self.store, company, Source::Godown);
        let several = godowns.len() > 1;
        let party = entries.id_of(&self.store, company, Source::Ledger, &form.party);
        let amounts: Vec<i64> = match &form.preview {
            Some(Ok(preview)) => preview.lines.clone(),
            _ => Vec::new(),
        };
        let mut ended = false;
        let mut removed = None;
        egui::Grid::new("items")
            .spacing([10.0, 6.0])
            .show(ui, |ui| {
                for heading in ["Item", "Quantity", "Rate", "Discount"] {
                    ui.label(RichText::new(heading).size(12.5).color(p.text_muted));
                }
                if several {
                    ui.label(RichText::new("Godown").size(12.5).color(p.text_muted));
                }
                figure(
                    ui,
                    RichText::new("Amount").size(12.5).color(p.text_muted),
                    110.0,
                );
                ui.end_row();
                let count = form.items.len();
                let mut shown = amounts.iter();
                for (index, row) in form.items.iter_mut().enumerate() {
                    let id = ui.id().with(("item", index));
                    let (response, done) = chain.name(ui, id, &mut row.item, &items, 300.0);
                    if response.has_focus() {
                        entries.typing = Some(Slot::Item(index));
                    }
                    let done = done | entries.resumes(Slot::Item(index), chain);
                    if done && index + 1 == count && row.blank() {
                        ended = chain.from == Some(chain.ids.len());
                    }
                    chain.text(
                        ui,
                        ui.id().with(("quantity", index)),
                        &mut row.quantity,
                        80.0,
                        "",
                    );
                    // An offered rate follows the quantity until it is typed over.
                    let follows = row.offered.as_ref().is_some_and(|[rate, off, quantity]| {
                        *rate == row.rate && *off == row.discount && *quantity != row.quantity
                    });
                    if (done && row.rate.is_empty()) || follows {
                        let item =
                            entries.id_of(&self.store, company, Source::StockItem, &row.item);
                        if let Some(item) = item {
                            let (rate, discount) =
                                self.offered_rate(company, side, party, item, &form.date, row);
                            row.offered =
                                Some([rate.clone(), discount.clone(), row.quantity.clone()]);
                            row.rate = rate;
                            row.discount = discount;
                        }
                    }
                    chain.text(ui, ui.id().with(("rate", index)), &mut row.rate, 90.0, "");
                    chain.text(
                        ui,
                        ui.id().with(("off", index)),
                        &mut row.discount,
                        74.0,
                        "5% or 20",
                    );
                    if several {
                        chain.name(
                            ui,
                            ui.id().with(("godown", index)),
                            &mut row.godown,
                            &godowns,
                            130.0,
                        );
                    }
                    let amount = counted(row).then(|| shown.next()).flatten();
                    figure(
                        ui,
                        amount.map_or_else(String::new, |a| grouped((*a).into(), 2, true)),
                        110.0,
                    );
                    if !row.blank()
                        && theme::ghost_button(ui, RichText::new("✖").size(11.0))
                            .on_hover_text("Remove this line")
                            .clicked()
                    {
                        removed = Some(index);
                    }
                    ui.end_row();
                }
            });
        if let Some(index) = removed {
            form.items.remove(index);
        }
        if ended {
            chain.from = Some(chain.ids.len());
        }
        ui.add_space(6.0);
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                ui.set_width(470.0);
                let mut ended = false;
                egui::Grid::new("charges")
                    .spacing([10.0, 6.0])
                    .show(ui, |ui| {
                        for heading in ["Service or other charge", "Amount"] {
                            ui.label(RichText::new(heading).size(12.5).color(p.text_muted));
                        }
                        ui.end_row();
                        let count = form.charges.len();
                        for (index, row) in form.charges.iter_mut().enumerate() {
                            let done = self.ledger_box(
                                ui,
                                company,
                                entries,
                                chain,
                                Slot::Charge(index),
                                &mut row.ledger,
                                &form.date,
                                300.0,
                            );
                            if done && index + 1 == count && row.blank() {
                                ended = chain.from == Some(chain.ids.len());
                            }
                            chain.text(
                                ui,
                                ui.id().with(("charge", index)),
                                &mut row.debit,
                                110.0,
                                "",
                            );
                            ui.end_row();
                        }
                    });
                if ended {
                    chain.from = Some(chain.ids.len());
                }
            });
            ui.vertical(|ui| totals(ui, form));
        });
        ui.add_space(4.0);
        ui.checkbox(&mut form.more, "Due date, GST and ledger options");
        if form.more {
            self.invoice_options(ui, company, entries, form, chain);
        }
    }

    fn invoice_options(
        &mut self,
        ui: &mut egui::Ui,
        company: i64,
        entries: &mut Entries,
        form: &mut EntryForm,
        chain: &mut Chain,
    ) {
        let name = if entries.kind == VoucherKind::Sales {
            "Sales ledger"
        } else {
            "Purchase ledger"
        };
        ui.horizontal_top(|ui| {
            labelled(ui, "Due date", 104.0, |ui| {
                chain.text(ui, ui.id().with("due"), &mut form.due, 104.0, "YYYY-MM-DD")
            });
            labelled(ui, name, 210.0, |ui| {
                self.ledger_box(
                    ui,
                    company,
                    entries,
                    chain,
                    Slot::Trade,
                    &mut form.trade,
                    &form.date,
                    210.0,
                );
            });
            labelled(ui, "Round off with ledger", 210.0, |ui| {
                self.ledger_box(
                    ui,
                    company,
                    entries,
                    chain,
                    Slot::RoundOff,
                    &mut form.round_off,
                    &form.date,
                    210.0,
                );
            });
            labelled(ui, "Place of supply", 160.0, |ui| {
                chain.text(
                    ui,
                    ui.id().with("state"),
                    &mut form.state,
                    160.0,
                    "The party's state",
                )
            });
        });
        ui.horizontal(|ui| {
            ui.checkbox(&mut form.no_gst, "No GST");
            ui.checkbox(&mut form.reverse_charge, "Reverse charge");
            ui.checkbox(&mut form.export_with_tax, "Export or SEZ with IGST");
        });
    }

    /// The rate to offer for an item: the party's price list, or what the item
    /// last cost. The discount stays as typed when the list has none.
    fn offered_rate(
        &self,
        company: i64,
        side: InvoiceKind,
        party: Option<i64>,
        item: i64,
        date: &str,
        row: &ItemRow,
    ) -> (String, String) {
        let quantity = balance::parse_quantity(&row.quantity).unwrap_or(0);
        let listed = party.and_then(|party| {
            self.store
                .sale_price(
                    company,
                    party,
                    item,
                    date,
                    quantity,
                    side == InvoiceKind::Sale,
                )
                .ok()
                .flatten()
        });
        if let Some(level) = listed {
            let offered = row.offered.as_ref().is_some_and(|o| o[1] == row.discount);
            let discount = if level.discount > 0 {
                format!("{}%", balance::format_quantity(level.discount.into()))
            } else if offered {
                String::new()
            } else {
                row.discount.clone()
            };
            return (format_amount(level.unit_price), discount);
        }
        let last = self.store.last_rate(company, side, party, item);
        let rate = last.ok().flatten().map(format_amount).unwrap_or_default();
        (rate, row.discount.clone())
    }

    fn preview_entry(&mut self, company: i64, entries: &Entries, form: &mut EntryForm) {
        let ready = !form.party.trim().is_empty()
            && (form.items.iter().any(counted) || form.charges.iter().any(charged));
        if !ready {
            form.preview = None;
            form.preview_for.clear();
            return;
        }
        let mut values = invoice_values(form, entries.kind);
        values.insert("number".into(), json!("-"));
        let key = Value::Object(values.clone()).to_string();
        if form.preview_for != key {
            form.preview = Some(
                preview_invoice(&mut self.store, company, &values)
                    .map_err(|e| e.to_string().replace("--", "")),
            );
            form.preview_for = key;
        }
    }

    fn entry_buttons(
        &mut self,
        ui: &mut egui::Ui,
        entries: &mut Entries,
        form: &mut EntryForm,
        chain: &mut Chain,
    ) -> bool {
        let p = theme::ui_palette(ui);
        if !form.error.is_empty() {
            ui.colored_label(p.danger, &form.error);
        }
        if form.error.contains("over the credit limit") {
            ui.checkbox(&mut form.over_limit, "Allow it this time");
        }
        if form.editing.is_some() && ui.input_mut(|i| i.consume_key(Modifiers::ALT, Key::D)) {
            form.deleting = true;
        }
        if form.deleting {
            self.delete_buttons(ui, entries, form);
        }
        let mut clicked = false;
        ui.horizontal(|ui| {
            let save = theme::primary_button(
                ui,
                if form.editing.is_some() {
                    "Save changes"
                } else {
                    "Save"
                },
            );
            chain.ids.push(save.id);
            clicked = save.clicked();
            if (form.in_use() || form.editing.is_some())
                && ui
                    .button(if form.editing.is_some() {
                        "Cancel the change"
                    } else {
                        "Clear"
                    })
                    .clicked()
            {
                let date = std::mem::take(&mut form.date);
                *form = EntryForm {
                    date,
                    ..Default::default()
                };
                entries.start = true;
            }
            if form.editing.is_some() && !form.deleting && ui.button("Delete").clicked() {
                form.deleting = true;
            }
            if let Some(saved) = entries.saved.as_ref().filter(|s| s.kind == entries.kind) {
                ui.add_space(8.0);
                ui.label(RichText::new(&saved.what).color(p.success));
                if ui.button("Print").clicked() {
                    self.print_voucher(saved.voucher);
                }
            }
        });
        ui.add_space(2.0);
        ui.label(
            RichText::new("Enter moves to the next field. Ctrl+A saves. Alt+C creates a ledger or item while you type its name.")
                .size(12.0)
                .color(p.text_faint),
        );
        clicked
    }

    fn delete_buttons(&mut self, ui: &mut egui::Ui, entries: &mut Entries, form: &mut EntryForm) {
        let (Some(company), Some(editing)) = (self.company, &form.editing) else {
            return;
        };
        let voucher = editing.voucher;
        let mut keep = None;
        ui.horizontal(|ui| {
            ui.label("Take this voucher out of the books? The audit log keeps what it said.");
            if ui.button("Delete it").clicked() {
                keep = Some(false);
            }
            if ui
                .button("Cancel it, keep the number")
                .on_hover_text("The number stays used and is listed as cancelled in GSTR-1")
                .clicked()
            {
                keep = Some(true);
            }
            if ui.button("No").clicked() {
                form.deleting = false;
            }
        });
        let Some(keep) = keep else { return };
        match self.store.delete_voucher(company, voucher, keep) {
            Ok(()) => {
                *form = EntryForm {
                    date: std::mem::take(&mut form.date),
                    ..Default::default()
                };
                entries.refresh();
                entries.start = true;
                entries.saved = None;
                self.message = if keep {
                    "Voucher cancelled".into()
                } else {
                    "Voucher deleted".into()
                };
                self.shell.dashboard = None;
                for desk in self.desks.values_mut() {
                    desk.refresh();
                }
            }
            Err(error) => {
                form.deleting = false;
                form.error = error.to_string();
            }
        }
    }

    /// The tax invoice or note, or the plain voucher for anything else.
    pub(crate) fn print_voucher(&mut self, voucher: i64) {
        let Some(company) = self.company else { return };
        let page = self.store.trade_vouchers(company).and_then(|trade| {
            if trade.iter().any(|(id, _)| *id == voucher) {
                self.store.tax_document_html(company, voucher)
            } else {
                self.store.voucher_html(company, voucher)
            }
        });
        match page {
            Ok(html) => match dialogs::print_html("Voucher", &html) {
                Ok(()) => self.message = "Opened a printable copy in your browser".into(),
                Err(error) => self.failure(error),
            },
            Err(error) => self.failure(error),
        }
    }

    fn save_entry(&mut self, company: i64, entries: &mut Entries, form: &mut EntryForm) {
        let (command, values) = match self.entry_values(company, entries, form) {
            Ok(found) => found,
            Err(error) => {
                form.error = error;
                return;
            }
        };
        if let Some(editing) = &form.editing {
            match self.store.alterations(company, editing.voucher) {
                Ok(now) if now == editing.alterations => {}
                Ok(_) => {
                    form.error =
                        "Someone else changed this voucher. Cancel the change and open it again"
                            .into();
                    return;
                }
                Err(error) => {
                    form.error = error.to_string();
                    return;
                }
            }
        }
        match forms::submit(
            &mut self.store,
            &self.database_path,
            company,
            command,
            &values,
            false,
        ) {
            Ok(answer) => {
                let json = match answer {
                    Answer::Value(json) => json,
                    _ => Value::Null,
                };
                let invoice = command.starts_with("invoice");
                entries.saved = Some(Saved {
                    kind: entries.kind,
                    voucher: json[if invoice { "voucher" } else { "id" }]
                        .as_i64()
                        .unwrap_or(0),
                    what: json["message"].as_str().unwrap_or("Saved").to_owned(),
                });
                // The next voucher is usually for the same day and bank.
                *form = EntryForm {
                    date: std::mem::take(&mut form.date),
                    bank: std::mem::take(&mut form.bank),
                    round_off: std::mem::take(&mut form.round_off),
                    trade: std::mem::take(&mut form.trade),
                    ..Default::default()
                };
                entries.refresh();
                entries.start = true;
                self.message.clear();
                self.shell.dashboard = None;
                for desk in self.desks.values_mut() {
                    desk.refresh();
                }
            }
            Err(error) => {
                form.error = error
                    .to_string()
                    .replace(". Use --over-limit to allow it", "")
            }
        }
    }

    fn entry_values(
        &self,
        company: i64,
        entries: &mut Entries,
        form: &EntryForm,
    ) -> Result<(&'static str, Map<String, Value>), String> {
        let kind = entries.kind;
        if form.invoice(kind) {
            // A line that is only half filled in must not be dropped.
            let mut values = invoice_values(form, kind);
            let lines: Vec<Value> = form
                .items
                .iter()
                .filter(|row| !row.blank())
                .map(ItemRow::value)
                .collect();
            if !lines.is_empty() {
                values.insert("line".into(), Value::Array(lines));
            }
            if form.over_limit {
                values.insert("over-limit".into(), json!(true));
            }
            if form.party.trim().is_empty() {
                return Err("Choose the party".into());
            }
            return Ok(match &form.editing {
                Some(editing) => {
                    values.remove("kind");
                    values.insert(
                        "invoice".into(),
                        json!(format!("#{}", self.invoice_of(company, editing.voucher)?)),
                    );
                    // Cleared fields must be cleared in the books as well.
                    values.entry("narration").or_insert(json!(""));
                    ("invoice update", values)
                }
                None => ("invoice create", values),
            });
        }
        let mut values = Map::new();
        put(&mut values, "date", &form.date);
        put(&mut values, "number", &form.number);
        put(&mut values, "narration", &form.narration);
        let entry =
            |ledger: &str, amount: &str| json!(format!("{}={}", ledger.trim(), amount.trim()));
        let lines: Vec<&Row> = form.lines().collect();
        if lines.is_empty() {
            return Err("Fill in at least one line".into());
        }
        if let Some(row) = lines.iter().find(|row| row.ledger.trim().is_empty()) {
            return Err(format!("Choose the ledger for {}{}", row.debit, row.credit));
        }
        let grid = form.journal(kind);
        let side = |credit: bool| -> Vec<Value> {
            lines
                .iter()
                .map(|row| (row, if credit { &row.credit } else { &row.debit }))
                .filter(|(_, amount)| !amount.trim().is_empty())
                .map(|(row, amount)| entry(&row.ledger, amount))
                .collect()
        };
        if grid {
            if let Some(row) = lines
                .iter()
                .find(|row| row.debit.trim().is_empty() == row.credit.trim().is_empty())
            {
                return Err(format!(
                    "Enter either a debit or a credit for {}",
                    row.ledger
                ));
            }
            values.insert("debit".into(), Value::Array(side(false)));
            values.insert("credit".into(), Value::Array(side(true)));
            values.insert("type".into(), json!(KINDS[place(kind)].3));
            if let Some(editing) = &form.editing {
                values.insert("voucher".into(), json!(editing.voucher.to_string()));
                values.entry("narration").or_insert(json!(""));
                return Ok(("voucher update", values));
            }
            return Ok(("voucher post", values));
        }
        if form.bank.trim().is_empty() {
            return Err("Choose the cash or bank ledger".into());
        }
        let money = entries.money(&self.store, company);
        let contra = lines.iter().filter(|_| kind == VoucherKind::Transfer);
        for name in contra.map(|row| &row.ledger).chain([&form.bank]) {
            if !money
                .iter()
                .any(|(_, m)| m.eq_ignore_ascii_case(name.trim()))
            {
                return Err(format!("{} is not a cash or bank ledger", name.trim()));
            }
        }
        if let Some((party, _)) = self.money_party(company, entries, form) {
            put(&mut values, "party", &party);
            put(&mut values, "bank", &form.bank);
            put(&mut values, "amount", &lines[0].debit);
            put(&mut values, "cheque", &form.cheque);
            let bills: Vec<Value> = form
                .bills
                .iter()
                .filter(|(_, amount)| parsed(amount) != 0)
                .map(|(bill, amount)| entry(&bill.number, amount))
                .collect();
            if !bills.is_empty() {
                values.insert("bill".into(), Value::Array(bills));
            }
            if !form.discount.blank() {
                values.insert(
                    "discount".into(),
                    json!([entry(&form.discount.ledger, &form.discount.debit)]),
                );
            }
            let command = if kind == VoucherKind::Receipt {
                "party receive"
            } else {
                "party pay"
            };
            return Ok((command, values));
        }
        if let Some(row) = lines.iter().find(|row| row.debit.trim().is_empty()) {
            return Err(format!("Enter the amount for {}", row.ledger));
        }
        let total: i64 = lines.iter().map(|row| parsed(&row.debit)).sum();
        let bank = Value::Array(vec![entry(&form.bank, &format_amount(total))]);
        let others = Value::Array(side(false));
        let (debit, credit) = if kind == VoucherKind::Payment {
            (others, bank)
        } else {
            (bank, others)
        };
        values.insert("debit".into(), debit);
        values.insert("credit".into(), credit);
        values.insert("type".into(), json!(KINDS[place(kind)].3));
        put(&mut values, "cheque", &form.cheque);
        Ok(("voucher post", values))
    }

    fn invoice_of(&self, company: i64, voucher: i64) -> Result<i64, String> {
        self.store
            .invoices_matching(
                company,
                &balance::invoice_reads::InvoiceFilter {
                    voucher: Some(voucher),
                    ..Default::default()
                },
            )
            .map_err(|e| e.to_string())?
            .first()
            .map(|invoice| invoice.id)
            .ok_or_else(|| "The invoice is gone".into())
    }

    fn recent_list(
        &mut self,
        ui: &mut egui::Ui,
        company: i64,
        entries: &mut Entries,
        change: &mut Option<i64>,
    ) {
        let p = theme::ui_palette(ui);
        if entries
            .recent
            .as_ref()
            .is_none_or(|(kind, _)| *kind != entries.kind)
        {
            let list = self
                .store
                .recent_entries(company, entries.kind, 10)
                .unwrap_or_default();
            entries.recent = Some((entries.kind, list));
        }
        let Some((_, list)) = &entries.recent else {
            return;
        };
        if list.is_empty() {
            return;
        }
        ui.add_space(12.0);
        ui.separator();
        ui.label(RichText::new("Entered last").font(theme::semibold(13.5)));
        egui::Grid::new("recent")
            .striped(true)
            .spacing([18.0, 4.0])
            .show(ui, |ui| {
                for entry in list {
                    let new = entries
                        .saved
                        .as_ref()
                        .is_some_and(|s| s.voucher == entry.voucher);
                    let color = if new { p.success } else { p.text };
                    for text in [&entry.date, &entry.number, &entry.ledger] {
                        ui.label(RichText::new(text).color(color));
                    }
                    figure(
                        ui,
                        RichText::new(grouped(entry.amount.into(), 2, true)).color(color),
                        120.0,
                    );
                    if ui.small_button("Change").clicked() {
                        *change = Some(entry.voucher);
                    }
                    ui.end_row();
                }
            });
    }

    fn create_window(
        &mut self,
        ctx: &egui::Context,
        company: i64,
        entries: &mut Entries,
        save: bool,
    ) {
        let Some(mut new) = entries.creating.take() else {
            return;
        };
        let item = matches!(new.slot, Slot::Item(_));
        let source = if item {
            Source::Unit
        } else {
            Source::AccountGroup
        };
        let groups = entries.known(&self.store, company, source);
        let mut chain = Chain::default();
        let mut submit = save;
        let mut close = ctx.input(|i| i.key_pressed(Key::Escape));
        egui::Window::new(if item {
            "Create an item"
        } else {
            "Create a ledger"
        })
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, [0.0, -60.0])
        .show(ctx, |ui| {
            let p = theme::ui_palette(ui);
            ui.set_width(330.0);
            labelled(ui, "Name", 300.0, |ui| {
                chain.text(ui, ui.id().with("name"), &mut new.name, 300.0, "")
            });
            labelled(ui, if item { "Unit" } else { "Under" }, 300.0, |ui| {
                chain.name(ui, ui.id().with("under"), &mut new.under, &groups, 300.0)
            });
            if !item {
                labelled(ui, "GSTIN", 300.0, |ui| {
                    chain.text(ui, ui.id().with("gstin"), &mut new.gstin, 300.0, "")
                });
                labelled(ui, "State", 300.0, |ui| {
                    chain.text(ui, ui.id().with("state"), &mut new.state, 300.0, "")
                });
            }
            labelled(ui, "GST rate %", 300.0, |ui| {
                chain.text(
                    ui,
                    ui.id().with("rate"),
                    &mut new.gst_rate,
                    300.0,
                    "Leave empty when it has none",
                )
            });
            if !new.error.is_empty() {
                ui.colored_label(p.danger, &new.error);
            }
            ui.horizontal(|ui| {
                let button = theme::primary_button(ui, "Create");
                chain.ids.push(button.id);
                submit |= button.clicked();
                close |= ui.button("Cancel").clicked();
            });
            if std::mem::take(&mut new.fresh) {
                let at = usize::from(!new.name.is_empty());
                ui.memory_mut(|memory| memory.request_focus(chain.ids[at]));
            } else {
                std::mem::take(&mut chain).finish(ui);
            }
        });
        if submit {
            let mut values = Map::new();
            put(&mut values, "name", &new.name);
            put(&mut values, if item { "unit" } else { "under" }, &new.under);
            put(&mut values, "gst-rate", &new.gst_rate);
            put(&mut values, "gstin", &new.gstin);
            put(&mut values, "state", &new.state);
            let command = if item { "item create" } else { "ledger create" };
            match forms::submit(
                &mut self.store,
                &self.database_path,
                company,
                command,
                &values,
                false,
            ) {
                Ok(_) => {
                    let kind = entries.kind;
                    if let Some(text) = new.slot.text(&mut entries.forms[place(kind)]) {
                        *text = new.name.trim().to_owned();
                    }
                    entries.refresh();
                    entries.resume = Some(new.slot);
                    return;
                }
                Err(error) => new.error = error.to_string(),
            }
        }
        if close {
            entries.resume = Some(new.slot);
        } else {
            entries.creating = Some(new);
        }
    }
}

impl Slot {
    fn key(self) -> (u8, usize) {
        match self {
            Slot::Party => (0, 0),
            Slot::Bank => (1, 0),
            Slot::Trade => (2, 0),
            Slot::RoundOff => (3, 0),
            Slot::Discount => (4, 0),
            Slot::Row(index) => (5, index),
            Slot::Charge(index) => (6, index),
            Slot::Item(index) => (7, index),
        }
    }

    fn text(self, form: &mut EntryForm) -> Option<&mut String> {
        match self {
            Slot::Party => Some(&mut form.party),
            Slot::Bank => Some(&mut form.bank),
            Slot::Trade => Some(&mut form.trade),
            Slot::RoundOff => Some(&mut form.round_off),
            Slot::Discount => Some(&mut form.discount.ledger),
            Slot::Row(index) => form.rows.get_mut(index).map(|row| &mut row.ledger),
            Slot::Charge(index) => form.charges.get_mut(index).map(|row| &mut row.ledger),
            Slot::Item(index) => form.items.get_mut(index).map(|row| &mut row.item),
        }
    }
}

impl Creating {
    fn new(slot: Slot, kind: VoucherKind, form: &EntryForm) -> Self {
        let under = match (slot, kind) {
            (Slot::Party, VoucherKind::Sales) | (Slot::Row(_), VoucherKind::Receipt) => {
                "Sundry Debtors"
            }
            (Slot::Party, _) => "Sundry Creditors",
            (Slot::Bank, _) | (Slot::Row(_), VoucherKind::Transfer) => "Bank Accounts",
            (Slot::Trade, VoucherKind::Sales) => "Sales Accounts",
            (Slot::Trade, _) => "Purchase Accounts",
            (Slot::RoundOff | Slot::Discount, _) => "Indirect Expenses",
            _ => "",
        };
        let mut typed = EntryForm {
            party: form.party.clone(),
            bank: form.bank.clone(),
            trade: form.trade.clone(),
            round_off: form.round_off.clone(),
            discount: form.discount.clone(),
            rows: form.rows.clone(),
            charges: form.charges.clone(),
            items: form.items.clone(),
            ..Default::default()
        };
        Self {
            slot,
            name: slot
                .text(&mut typed)
                .map(std::mem::take)
                .unwrap_or_default(),
            under: under.into(),
            gst_rate: String::new(),
            gstin: String::new(),
            state: String::new(),
            error: String::new(),
            fresh: true,
        }
    }
}

/// Whether an item line is complete enough to work out.
fn counted(row: &ItemRow) -> bool {
    !row.item.trim().is_empty() && !row.quantity.trim().is_empty() && !row.rate.trim().is_empty()
}

fn charged(row: &Row) -> bool {
    !row.ledger.trim().is_empty() && !row.debit.trim().is_empty()
}

fn put(values: &mut Map<String, Value>, key: &str, text: &str) {
    if !text.trim().is_empty() {
        values.insert(key.into(), json!(text.trim()));
    }
}

/// The form in the shape "invoice create" takes.
fn invoice_values(form: &EntryForm, kind: VoucherKind) -> Map<String, Value> {
    let mut values = Map::new();
    let side = if kind == VoucherKind::Sales {
        "sale"
    } else {
        "purchase"
    };
    put(&mut values, "kind", side);
    for (key, text) in [
        ("party", &form.party),
        ("ledger", &form.trade),
        ("date", &form.date),
        ("number", &form.number),
        ("narration", &form.narration),
        ("due", &form.due),
        ("supplier-number", &form.supplier_number),
        ("supplier-date", &form.supplier_date),
        ("place-of-supply", &form.state),
        ("round-off", &form.round_off),
    ] {
        put(&mut values, key, text);
    }
    for (key, on) in [
        ("no-gst", form.no_gst),
        ("reverse-charge", form.reverse_charge),
        ("export-with-tax", form.export_with_tax),
    ] {
        if on {
            values.insert(key.into(), json!(true));
        }
    }
    let lines: Vec<Value> = form
        .items
        .iter()
        .filter(|row| counted(row))
        .map(ItemRow::value)
        .collect();
    if !lines.is_empty() {
        values.insert("line".into(), Value::Array(lines));
    }
    let charges: Vec<Value> = form
        .charges
        .iter()
        .filter(|row| charged(row))
        .map(|row| json!(format!("{}={}", row.ledger.trim(), row.debit.trim())))
        .collect();
    if !charges.is_empty() {
        values.insert("charge".into(), Value::Array(charges));
    }
    values
}

fn fill_invoice(form: &mut EntryForm, values: &Map<String, Value>) {
    let text = |key: &str| {
        values
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    let flag = |key: &str| values.get(key) == Some(&json!(true));
    form.party = text("party");
    form.trade = text("ledger");
    form.date = text("date");
    form.number = text("number");
    form.narration = text("narration");
    form.due = text("due");
    form.supplier_number = text("supplier-number");
    form.supplier_date = text("supplier-date");
    form.state = text("place-of-supply");
    form.round_off = text("round-off");
    form.no_gst = flag("no-gst");
    form.reverse_charge = flag("reverse-charge");
    form.export_with_tax = flag("export-with-tax");
    let list = |key: &str| {
        values
            .get(key)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    form.items = list("line")
        .iter()
        .map(|line| {
            let text = |key: &str| line[key].as_str().unwrap_or_default().to_owned();
            ItemRow {
                item: text("item"),
                quantity: text("qty"),
                rate: text("rate"),
                discount: text("discount"),
                godown: text("godown"),
                free: text("free"),
                batch: text("batch"),
                ledger: text("ledger"),
                offered: None,
            }
        })
        .collect();
    form.charges = list("charge")
        .iter()
        .filter_map(|charge| charge.as_str()?.rsplit_once('='))
        .map(|(ledger, amount)| Row {
            ledger: ledger.to_owned(),
            debit: amount.to_owned(),
            credit: String::new(),
        })
        .collect();
}

fn totals(ui: &mut egui::Ui, form: &EntryForm) {
    let p = theme::ui_palette(ui);
    match &form.preview {
        None => {}
        Some(Err(error)) => {
            ui.label(RichText::new(error).color(p.warning));
        }
        Some(Ok(preview)) => {
            egui::Grid::new("totals")
                .spacing([18.0, 4.0])
                .show(ui, |ui| {
                    let goods: i128 = preview.lines.iter().map(|a| i128::from(*a)).sum();
                    let charges: i128 = form
                        .charges
                        .iter()
                        .filter(|row| charged(row))
                        .map(|row| i128::from(parsed(&row.debit)))
                        .sum();
                    let mut rows = vec![("Before tax".to_owned(), goods + charges)];
                    rows.extend(
                        preview
                            .additions
                            .iter()
                            .map(|(name, amount)| (name.clone(), i128::from(*amount))),
                    );
                    for (name, amount) in rows {
                        ui.label(RichText::new(name).color(p.text_muted));
                        figure(ui, grouped(amount, 2, true), 120.0);
                        ui.end_row();
                    }
                    ui.label(RichText::new("Total").font(theme::semibold(15.0)));
                    figure(
                        ui,
                        RichText::new(grouped(preview.total, 2, true)).font(theme::semibold(15.0)),
                        120.0,
                    );
                    ui.end_row();
                });
        }
    }
}

/// The voucher kinds with their keys. Returns the one clicked.
fn kind_tabs(ui: &mut egui::Ui, kind: VoucherKind, editing: bool) -> Option<VoucherKind> {
    let p = theme::ui_palette(ui);
    let mut next = None;
    ui.horizontal_wrapped(|ui| {
        for (tab, name, key, _) in KINDS {
            if ui
                .selectable_label(tab == kind, name)
                .on_hover_text(key)
                .clicked()
                && tab != kind
            {
                next = Some(tab);
            }
        }
        if editing {
            ui.label(RichText::new("Changing a saved voucher").color(p.warning));
        }
    });
    next
}
