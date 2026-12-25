//! Opening the books to browsers on other computers from the app.
use crate::{theme, App};
use balance::cli::serve::{certificate_folder, start, Options, Server};
use eframe::egui::{self, RichText};

const PORT: u16 = 8790;

impl App {
    pub(crate) fn network_card(&mut self, ui: &mut egui::Ui) {
        let p = theme::ui_palette(ui);
        let mut stop = false;
        theme::card(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new("Other computers").font(theme::semibold(15.0)));
            match &self.shell.network {
                Some(server) => {
                    ui.label("Open one of these addresses in a browser and sign in. The books stay open to others while this app runs.");
                    for link in &server.links {
                        ui.horizontal(|ui| {
                            ui.hyperlink(link);
                            if ui.small_button("Copy").clicked() {
                                ui.ctx().copy_text(link.clone());
                            }
                        });
                    }
                    if let Some(fingerprint) = &server.fingerprint {
                        ui.label(
                            RichText::new(
                                "Browsers warn on the first visit, because this computer made its own certificate. Compare its SHA-256 fingerprint before going on:",
                            )
                            .color(p.text_muted),
                        );
                        ui.label(RichText::new(fingerprint).monospace().size(11.5));
                    }
                    ui.add_space(4.0);
                    stop = ui.button("Close to other computers").clicked();
                }
                None => {
                    ui.label("Let people on this network work in these books with a browser, each with their own name and role.");
                    ui.add_space(4.0);
                    if ui.button("Open to other computers").clicked() {
                        self.open_network();
                    }
                }
            }
        });
        if stop {
            self.shell.network = None;
            self.message = "Closed to other computers".into();
        }
        ui.add_space(10.0);
    }

    fn open_network(&mut self) {
        let options = Options {
            listen: format!("0.0.0.0:{PORT}"),
            folder: certificate_folder(),
            ..Options::default()
        };
        match start(&self.database_path, &options) {
            Ok(server) => self.shell.network = Some(server),
            Err(error) => self.message = error.to_string(),
        }
    }
}

pub(crate) type Network = Option<Server>;
