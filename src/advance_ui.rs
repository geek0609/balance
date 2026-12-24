use super::{
    money, outstanding_bill_choices, pick_account, pick_settlement_bill, reference_with_bill, App,
};
use balance::advances::{AdvanceDraft, AdvancePartDraft, PartyAdvance};
use balance::inventory::{BillSettlementTarget, InvoiceKind};
use balance::{parse_amount, Category, Error, Result};
use eframe::egui;

struct AdvanceEntry {
    kind: InvoiceKind,
    party: Option<i64>,
    bank: Option<i64>,
    date: String,
    reference: String,
    amount: String,
    narration: String,
    parts: Vec<AdvancePartForm>,
}
impl Default for AdvanceEntry {
    fn default() -> Self {
        Self {
            kind: InvoiceKind::Sale,
            party: None,
            bank: None,
            date: String::new(),
            reference: String::new(),
            amount: String::new(),
            narration: String::new(),
            parts: Vec::new(),
        }
    }
}
impl AdvanceEntry {
    fn draft(&self, amount: i64) -> Result<AdvanceDraft> {
        Ok(AdvanceDraft {
            kind: self.kind,
            party_ledger_id: self
                .party
                .ok_or_else(|| Error::Validation("Select the party ledger".into()))?,
            bank_ledger_id: self
                .bank
                .ok_or_else(|| Error::Validation("Select the cash or bank ledger".into()))?,
            date: self.date.clone(),
            reference: self.reference.clone(),
            amount,
            narration: self.narration.clone(),
        })
    }
}

#[derive(Default)]
pub(super) struct AdvancePartForm {
    reference: String,
    amount: String,
}

pub(super) fn advance_part_fields(ui: &mut egui::Ui, parts: &mut Vec<AdvancePartForm>) {
    let mut remove = None;
    for (index, part) in parts.iter_mut().enumerate() {
        ui.push_id(("advance-reference", index), |ui| {
            ui.horizontal(|ui| {
                ui.label("Advance reference");
                crate::theme::text_field(ui, &mut part.reference);
                ui.label("Amount");
                crate::theme::text_field(ui, &mut part.amount);
                if ui.button("Remove").clicked() {
                    remove = Some(index);
                }
            });
        });
    }
    if let Some(index) = remove {
        parts.remove(index);
    }
    if ui.button("Add advance reference").clicked() {
        parts.push(AdvancePartForm::default());
    }
}

pub(super) fn advance_part_drafts(
    parts: &[AdvancePartForm],
    on_account: i64,
) -> Result<Vec<AdvancePartDraft>> {
    let mut drafts = Vec::with_capacity(parts.len() + 1);
    for part in parts {
        let reference = part.reference.trim();
        if reference.is_empty() {
            return Err(Error::Validation(
                "Enter a reference for each named advance".into(),
            ));
        }
        drafts.push(AdvancePartDraft {
            reference: reference.into(),
            amount: parse_amount(&part.amount)?,
        });
    }
    if on_account > 0 {
        drafts.push(AdvancePartDraft {
            reference: String::new(),
            amount: on_account,
        });
    }
    Ok(drafts)
}

#[derive(Default)]
struct ReversalForm {
    date: String,
    reference: String,
    reason: String,
}

#[derive(Default)]
struct AllocationForm {
    bill: Option<BillSettlementTarget>,
    date: String,
    amount: String,
    narration: String,
}

#[derive(Default)]
struct ReleaseForm {
    allocation: i64,
    date: String,
    reason: String,
}

#[derive(Default)]
pub(super) struct AdvanceScreen {
    entry: AdvanceEntry,
    selected: Option<i64>,
    reversal: Option<ReversalForm>,
    allocation: AllocationForm,
    release: Option<ReleaseForm>,
    search: String,
    as_of: String,
    kind: Option<InvoiceKind>,
}
impl AdvanceScreen {
    fn select(&mut self, selected: Option<i64>) {
        self.selected = selected;
        self.reversal = None;
        self.allocation = AllocationForm::default();
        self.release = None;
    }
}

impl App {
    pub(super) fn advances_page(&mut self, ui: &mut egui::Ui, company: i64) {
        crate::theme::section(ui, "Customer and supplier advances");
        egui::CollapsingHeader::new("Record advance")
            .default_open(true)
            .show(ui, |ui| {
                self.advance_entry_form(ui, company);
            });
        ui.separator();
        crate::theme::section(ui, "Advance register");
        ui.horizontal_wrapped(|ui| {
            egui::ComboBox::from_id_salt("advance-kind-filter")
                .selected_text(
                    self.advance_screen
                        .kind
                        .map(kind_label)
                        .unwrap_or("All types"),
                )
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.advance_screen.kind, None, "All types");
                    for kind in InvoiceKind::ALL {
                        ui.selectable_value(
                            &mut self.advance_screen.kind,
                            Some(kind),
                            kind_label(kind),
                        );
                    }
                });
            ui.add(
                egui::TextEdit::singleline(&mut self.advance_screen.search)
                    .hint_text("Party or reference"),
            );
            ui.label("As of");
            ui.add(
                egui::TextEdit::singleline(&mut self.advance_screen.as_of)
                    .hint_text("YYYY-MM-DD")
                    .desired_width(110.0),
            );
        });
        let date = self.advance_screen.as_of.trim();
        let advances = match self
            .store
            .party_advances(company, (!date.is_empty()).then_some(date))
        {
            Ok(advances) => advances,
            Err(error) => {
                self.failure(error);
                return;
            }
        };
        let search = self.advance_screen.search.trim().to_lowercase();
        let mut found = false;
        for advance in advances {
            if self
                .advance_screen
                .kind
                .is_some_and(|kind| kind != advance.kind)
                || (!search.is_empty()
                    && !advance.party.to_lowercase().contains(&search)
                    && !advance.reference.to_lowercase().contains(&search)
                    && !advance
                        .source_bill
                        .as_ref()
                        .and_then(|bill| bill.reference.as_deref())
                        .is_some_and(|reference| reference.to_lowercase().contains(&search)))
            {
                continue;
            }
            found = true;
            let current = self.advance_screen.selected == Some(advance.id);
            let status = if advance.reversal.is_some() {
                " | Reversed"
            } else {
                ""
            };
            let reference = advance
                .source_bill
                .as_ref()
                .and_then(|bill| bill.reference.as_deref())
                .map_or_else(
                    || advance.reference.clone(),
                    |name| reference_with_bill(&advance.reference, name),
                );
            if ui
                .selectable_label(
                    current,
                    format!(
                        "{} | {} | {} | {} | {}{status}",
                        advance.date,
                        kind_label(advance.kind),
                        advance.party,
                        reference,
                        money(advance.amount.into())
                    ),
                )
                .clicked()
            {
                self.advance_screen.select((!current).then_some(advance.id));
            }
            if self.advance_screen.selected == Some(advance.id) {
                self.advance_details(ui, company, &advance);
            }
        }
        if !found {
            ui.label("No matching advances.");
        }
    }

    fn advance_entry_form(&mut self, ui: &mut egui::Ui, company: i64) {
        let ledgers = match self.store.ledgers(company) {
            Ok(ledgers) => ledgers,
            Err(error) => {
                self.failure(error);
                return;
            }
        };
        let banks = ledgers
            .iter()
            .filter(|ledger| ledger.category == Category::Asset)
            .cloned()
            .collect::<Vec<_>>();
        let parties = ledgers
            .into_iter()
            .filter(|ledger| matches!(ledger.category, Category::Asset | Category::Liability))
            .collect::<Vec<_>>();
        let form = &mut self.advance_screen.entry;
        egui::ComboBox::from_id_salt("advance-kind")
            .selected_text(kind_label(form.kind))
            .show_ui(ui, |ui| {
                for kind in InvoiceKind::ALL {
                    ui.selectable_value(&mut form.kind, kind, kind_label(kind));
                }
            });
        pick_account(
            ui,
            "advance-party",
            "Party",
            &parties,
            &mut form.party,
            false,
        );
        pick_account(
            ui,
            "advance-bank",
            "Cash or bank",
            &banks,
            &mut form.bank,
            false,
        );
        let amount_label = if form.parts.is_empty() {
            "Amount"
        } else {
            "On-account amount (optional)"
        };
        egui::Grid::new("advance-voucher-fields").show(ui, |ui| {
            for (label, field) in [
                ("Date (YYYY-MM-DD)", &mut form.date),
                ("Reference", &mut form.reference),
                (amount_label, &mut form.amount),
                ("Narration", &mut form.narration),
            ] {
                ui.label(label);
                crate::theme::text_field(ui, field);
                ui.end_row();
            }
        });
        advance_part_fields(ui, &mut form.parts);
        if ui.button("Post advance").clicked() {
            let result = (|| -> Result<i64> {
                if form.parts.is_empty() {
                    let draft = form.draft(parse_amount(&form.amount)?)?;
                    return self.store.post_party_advance(company, &draft);
                }
                let on_account = if form.amount.trim().is_empty() {
                    0
                } else {
                    parse_amount(&form.amount)?
                };
                let parts = advance_part_drafts(&form.parts, on_account)?;
                let total = i64::try_from(
                    parts
                        .iter()
                        .map(|part| i128::from(part.amount))
                        .sum::<i128>(),
                )
                .map_err(|_| Error::Validation("Advance total is too large".into()))?;
                let ids = self.store.post_party_advance_with_parts(
                    company,
                    &form.draft(total)?,
                    &parts,
                )?;
                Ok(ids[0])
            })();
            match result {
                Ok(id) => {
                    form.reference.clear();
                    form.amount.clear();
                    form.narration.clear();
                    form.parts.clear();
                    self.advance_screen.select(Some(id));
                    self.message = format!("Advance {id} posted");
                }
                Err(error) => self.failure(error),
            }
        }
    }

    fn advance_details(&mut self, ui: &mut egui::Ui, company: i64, advance: &PartyAdvance) {
        if let Some(original) = &advance.opening_original_date {
            ui.label(format!(
                "Opening advance {} | Voucher {} | Original date {original}",
                advance.id, advance.voucher_id
            ));
        } else {
            ui.label(format!(
                "Advance {} | Voucher {} | Cash or bank: {}",
                advance.id, advance.voucher_id, advance.bank
            ));
        }
        if let Some(bill) = &advance.source_bill {
            ui.label(match &bill.reference {
                Some(reference) => format!("{} | {reference}", bill.kind),
                None => bill.kind.clone(),
            });
            if let Some(date) = &bill.due_date {
                ui.label(format!("Due date {date}"));
            }
            if let Some(days) = bill.credit_days {
                ui.label(format!("Credit period {days} days"));
            }
        }
        if !advance.narration.is_empty() {
            ui.label(&advance.narration);
        }
        ui.label(format!(
            "On account {} | Applied {} | Available {}",
            money(advance.amount.into()),
            money(advance.applied),
            money(advance.available)
        ));
        self.advance_allocation_history(ui, company, advance);
        if let Some(reversal) = &advance.reversal {
            ui.label(format!(
                "Reversed {} | {} (voucher {}) | {}",
                reversal.date, reversal.reference, reversal.voucher_id, reversal.reason
            ));
            return;
        }
        if !self.advance_screen.as_of.trim().is_empty() {
            return;
        }
        if advance.available > 0 {
            egui::CollapsingHeader::new("Apply advance to an invoice")
                .id_salt(advance.id)
                .show(ui, |ui| self.advance_allocation_form(ui, company, advance));
        }
        let combined =
            advance.includes_settlements || advance.includes_refunds || advance.shares_voucher;
        let reverse_label = if combined {
            "Reverse whole receipt / payment"
        } else {
            "Reverse advance"
        };
        if self.advance_screen.reversal.is_none()
            && ui
                .add_enabled(advance.applied == 0, egui::Button::new(reverse_label))
                .on_disabled_hover_text("Release the active allocations first.")
                .clicked()
        {
            self.advance_screen.reversal = Some(ReversalForm::default());
        }
        let Some(form) = &mut self.advance_screen.reversal else {
            return;
        };
        if combined {
            ui.label("This reverses every allocation on the receipt or payment. Release any active applications first.");
        }
        egui::Grid::new(("reverse-advance", advance.id)).show(ui, |ui| {
            for (label, field) in [
                ("Reversal date (YYYY-MM-DD)", &mut form.date),
                ("Reference", &mut form.reference),
                ("Reason", &mut form.reason),
            ] {
                ui.label(label);
                crate::theme::text_field(ui, field);
                ui.end_row();
            }
        });
        let mut reverse = false;
        let mut dismiss = false;
        ui.horizontal(|ui| {
            reverse = ui.button("Post reversal").clicked();
            dismiss = ui.button("Cancel").clicked();
        });
        if reverse {
            match self.store.reverse_party_advance(
                company,
                advance.id,
                &form.date,
                &form.reference,
                &form.reason,
            ) {
                Ok(id) => {
                    dismiss = true;
                    self.message = format!("Advance reversed with voucher {id}");
                }
                Err(error) => self.failure(error),
            }
        }
        if dismiss {
            self.advance_screen.reversal = None;
        }
    }

    fn advance_allocation_form(&mut self, ui: &mut egui::Ui, company: i64, advance: &PartyAdvance) {
        let invoices = match self.all_invoices(company) {
            Ok(invoices) => invoices,
            Err(error) => {
                self.failure(error);
                return;
            }
        };
        let choices = outstanding_bill_choices(invoices.iter().filter(|invoice| {
            invoice.party_ledger_id == advance.party_ledger_id
                && invoice.kind == advance.kind
                && invoice.reversal.is_none()
        }));
        if choices.is_empty() {
            ui.label("No outstanding bills for this party and type.");
            return;
        }
        let form = &mut self.advance_screen.allocation;
        pick_settlement_bill(ui, ("advance-bill", advance.id), &choices, &mut form.bill);
        egui::Grid::new(("apply-advance", advance.id)).show(ui, |ui| {
            for (label, value) in [
                ("Allocation date (YYYY-MM-DD)", &mut form.date),
                ("Amount", &mut form.amount),
                ("Narration", &mut form.narration),
            ] {
                ui.label(label);
                crate::theme::text_field(ui, value);
                ui.end_row();
            }
        });
        if ui
            .add_enabled(form.bill.is_some(), egui::Button::new("Apply advance"))
            .clicked()
        {
            let result = (|| {
                let bill = form
                    .bill
                    .ok_or_else(|| Error::Validation("Select a bill".into()))?;
                let amount = parse_amount(&form.amount)?;
                self.store.apply_party_advance_to_bill(
                    company,
                    advance.id,
                    bill,
                    &form.date,
                    amount,
                    &form.narration,
                )
            })();
            match result {
                Ok(id) => {
                    *form = AllocationForm::default();
                    self.advance_screen.reversal = None;
                    self.message = format!("Advance allocation {id} saved");
                }
                Err(error) => self.failure(error),
            }
        }
    }

    fn advance_allocation_history(
        &mut self,
        ui: &mut egui::Ui,
        company: i64,
        advance: &PartyAdvance,
    ) {
        let through = self.advance_screen.as_of.trim();
        let live = through.is_empty();
        let allocations =
            match self
                .store
                .advance_allocations(company, advance.id, (!live).then_some(through))
            {
                Ok(allocations) => allocations,
                Err(error) => {
                    self.failure(error);
                    return;
                }
            };
        if allocations.is_empty() {
            return;
        }
        egui::CollapsingHeader::new("Allocation history")
            .default_open(true)
            .id_salt(advance.id)
            .show(ui, |ui| {
                for row in allocations {
                    ui.label(format!(
                        "{} | Invoice {} ({}) | {}",
                        row.date,
                        reference_with_bill(&row.invoice_reference, &row.bill_reference),
                        row.invoice_id,
                        money(row.amount.into())
                    ));
                    if !row.narration.is_empty() {
                        ui.small(&row.narration);
                    }
                    if let Some(date) = &row.released_on {
                        ui.small(format!(
                            "Released {date} | {}",
                            row.release_reason.as_deref().unwrap_or_default()
                        ));
                        continue;
                    }
                    if live && advance.reversal.is_none() {
                        ui.push_id(row.id, |ui| {
                            if ui.button("Release allocation").clicked() {
                                self.advance_screen.release = Some(ReleaseForm {
                                    allocation: row.id,
                                    ..ReleaseForm::default()
                                });
                            }
                            self.release_advance_form(ui, company, row.id);
                        });
                    }
                }
            });
    }

    fn release_advance_form(&mut self, ui: &mut egui::Ui, company: i64, allocation: i64) {
        let Some(form) = &mut self.advance_screen.release else {
            return;
        };
        if allocation != form.allocation {
            return;
        }
        ui.label("Release the full allocation. The bill balance and available advance will increase from the release date.");
        ui.horizontal_wrapped(|ui| {
            ui.label("Date");
            ui.add(egui::TextEdit::singleline(&mut form.date).hint_text("YYYY-MM-DD"));
            ui.label("Reason");
            crate::theme::text_field(ui, &mut form.reason);
        });
        let mut release = false;
        let mut dismiss = false;
        ui.horizontal(|ui| {
            release = ui.button("Save release").clicked();
            dismiss = ui.button("Cancel").clicked();
        });
        if release {
            match self.store.release_advance_allocation(
                company,
                allocation,
                &form.date,
                &form.reason,
            ) {
                Ok(()) => {
                    dismiss = true;
                    self.message = "Advance allocation released".into();
                }
                Err(error) => self.failure(error),
            }
        }
        if dismiss {
            self.advance_screen.release = None;
        }
    }
}

fn kind_label(kind: InvoiceKind) -> &'static str {
    match kind {
        InvoiceKind::Sale => "Customer receipt",
        InvoiceKind::Purchase => "Supplier payment",
    }
}
