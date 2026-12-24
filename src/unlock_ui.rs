//! The screen that asks for the passphrase of encrypted books.
use crate::{theme, App};
use balance::{encryption, Result, Store};
use eframe::egui::{self, Key, RichText};
use std::path::{Path, PathBuf};

type Open = Box<dyn Fn(&Path) -> Result<Store>>;

pub(crate) struct Locked {
    database: PathBuf,
    open: Open,
    passphrase: String,
    error: String,
    app: Option<App>,
}

impl Locked {
    pub(crate) fn new(database: PathBuf, open: Open) -> Self {
        Self {
            database,
            open,
            passphrase: String::new(),
            error: String::new(),
            app: None,
        }
    }

    pub(crate) fn screen(&mut self, ctx: &egui::Context) {
        let p = theme::palette(ctx);
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(p.bg))
            .show(ctx, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(ui.available_height() * 0.24);
                    ui.set_max_width(360.0);
                    theme::card(ui, |ui| {
                        ui.label(
                            RichText::new("These books are encrypted")
                                .font(theme::semibold(22.0))
                                .color(p.text),
                        );
                        ui.add_space(10.0);
                        let width = ui.available_width();
                        let field = ui.add(
                            egui::TextEdit::singleline(&mut self.passphrase)
                                .hint_text("Passphrase")
                                .password(true)
                                .desired_width(width),
                        );
                        let enter = field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                        if !enter && ui.memory(|m| m.focused().is_none()) {
                            field.request_focus();
                        }
                        ui.add_space(8.0);
                        if theme::primary_button(ui, "Open").clicked() || enter {
                            self.unlock(ctx);
                        }
                        if !self.error.is_empty() {
                            ui.colored_label(p.danger, &self.error);
                        }
                    });
                });
            });
    }

    fn unlock(&mut self, ctx: &egui::Context) {
        encryption::give_passphrase(&std::mem::take(&mut self.passphrase));
        match (self.open)(&self.database) {
            Ok(store) => {
                let mut app = App::new(store, self.database.clone());
                app.start_backups(ctx);
                self.app = Some(app);
                ctx.request_repaint();
            }
            Err(error) => self.error = error.to_string(),
        }
    }
}

impl eframe::App for Locked {
    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        visuals.panel_fill.to_normalized_gamma_f32()
    }

    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        match &mut self.app {
            Some(app) => app.update(ctx, frame),
            None => self.screen(ctx),
        }
    }
}
