//! On-screen rendering for ReportTable, with an export toolbar.
use crate::{dialogs, theme};
use balance::tables::{ColumnKind, ReportTable, RowStyle};
use eframe::egui::{self, Align2, FontId, Sense, Stroke, Vec2};

/// Excel, CSV, PDF and print buttons. Returns a status message or an error.
pub(crate) fn export_bar(ui: &mut egui::Ui, table: &ReportTable) -> Option<Result<String, String>> {
    let mut result = None;
    ui.horizontal(|ui| {
        for (label, kind, extension) in [
            ("Excel", "Excel workbook", "xlsx"),
            ("CSV", "CSV file", "csv"),
            ("PDF", "PDF file", "pdf"),
        ] {
            if ui.button(label).clicked() {
                let name = format!("{}.{extension}", file_stem(&table.title));
                if let Some(path) = dialogs::save_file("Export report", &name, kind, extension) {
                    result = Some(
                        table
                            .save(&path)
                            .map(|_| format!("Exported {}", path.display()))
                            .map_err(|e| e.to_string()),
                    );
                }
            }
        }
        if ui.button("Print").clicked() {
            result = Some(
                dialogs::print_html(&file_stem(&table.title), &table.to_html())
                    .map(|_| "Opened a printable copy in your browser".to_owned()),
            );
        }
    });
    result
}

fn file_stem(title: &str) -> String {
    title
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == ' ' {
                c
            } else {
                '-'
            }
        })
        .collect()
}

/// Draw the table. Rows with a key are clickable; returns the clicked index.
pub(crate) fn show(
    ui: &mut egui::Ui,
    id: &str,
    table: &ReportTable,
    max_height: f32,
) -> Option<usize> {
    draw(ui, id, table, max_height, None)
}

/// The same with column names that sort the rows. The clicked one is left in `sort`.
pub(crate) fn show_sortable(
    ui: &mut egui::Ui,
    id: &str,
    table: &ReportTable,
    max_height: f32,
    sort: &mut Option<String>,
) -> Option<usize> {
    draw(ui, id, table, max_height, Some(sort))
}

fn draw(
    ui: &mut egui::Ui,
    id: &str,
    table: &ReportTable,
    max_height: f32,
    mut sort: Option<&mut Option<String>>,
) -> Option<usize> {
    const ROW: f32 = 27.0;
    const PAD: f32 = 10.0;
    let p = theme::ui_palette(ui);
    let body = FontId::proportional(13.5);
    let strong = theme::semibold(13.5);
    let char_width = 7.3_f32;
    let mut widths: Vec<f32> = table
        .columns
        .iter()
        .enumerate()
        .map(|(i, column)| {
            let content = table
                .rows
                .iter()
                .take(300)
                .map(|row| {
                    table.cell_text(row, i).chars().count() as f32 * char_width
                        + if i == 0 {
                            f32::from(row.indent) * 18.0
                        } else {
                            0.0
                        }
                })
                .fold(column.name.chars().count() as f32 * char_width, f32::max);
            (content + 2.0 * PAD + 6.0).clamp(64.0, 420.0)
        })
        .collect();
    let total: f32 = widths.iter().sum();
    let available = ui.available_width() - 14.0;
    if total < available {
        let texts: Vec<usize> = (0..widths.len())
            .filter(|&i| table.columns[i].kind == ColumnKind::Text)
            .collect();
        for &i in &texts {
            widths[i] += (available - total) / texts.len() as f32;
        }
    }
    let width: f32 = widths.iter().sum();
    let numeric = |i: usize| !matches!(table.columns[i].kind, ColumnKind::Text | ColumnKind::Date);
    let mut clicked = None;
    egui::ScrollArea::horizontal()
        .id_salt((id, "h"))
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            let paint = |ui: &egui::Ui,
                         rect: egui::Rect,
                         i: usize,
                         x: f32,
                         text: &str,
                         font: &FontId,
                         color,
                         indent: f32| {
                let cell = egui::Rect::from_min_size(
                    egui::pos2(x, rect.top()),
                    Vec2::new(widths[i], rect.height()),
                );
                let painter = ui
                    .painter()
                    .with_clip_rect(cell.shrink2(Vec2::new(3.0, 0.0)).intersect(ui.clip_rect()));
                if numeric(i) {
                    painter.text(
                        egui::pos2(cell.right() - PAD, cell.center().y),
                        Align2::RIGHT_CENTER,
                        text,
                        font.clone(),
                        color,
                    );
                } else {
                    painter.text(
                        egui::pos2(cell.left() + PAD + indent, cell.center().y),
                        Align2::LEFT_CENTER,
                        text,
                        font.clone(),
                        color,
                    );
                }
            };
            let (head, _) = ui.allocate_exact_size(Vec2::new(width, ROW + 2.0), Sense::hover());
            ui.painter().rect_filled(head, 0.0, p.surface_alt);
            ui.painter().hline(
                head.x_range(),
                head.bottom(),
                Stroke::new(1.0, p.border_strong),
            );
            let mut x = head.left();
            for (i, column) in table.columns.iter().enumerate() {
                let mut name = column.name.clone();
                if let Some(sort) = sort.as_deref_mut() {
                    let area = egui::Rect::from_min_size(
                        egui::pos2(x, head.top()),
                        Vec2::new(widths[i], head.height()),
                    );
                    let response = ui
                        .interact(area, ui.id().with((id, "sort", i)), Sense::click())
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .on_hover_text("Sort by this column");
                    let down = format!("-{}", column.name);
                    let up = sort.as_deref() == Some(column.name.as_str());
                    let is_down = sort.as_deref() == Some(down.as_str());
                    if up {
                        name.push_str(" ↑");
                    } else if is_down {
                        name.push_str(" ↓");
                    }
                    // Up, down, and back to the order of the report.
                    if response.clicked() {
                        *sort = if up {
                            Some(down)
                        } else if is_down {
                            None
                        } else {
                            Some(column.name.clone())
                        };
                    }
                }
                paint(
                    ui,
                    head,
                    i,
                    x,
                    &name,
                    &theme::semibold(12.5),
                    p.text_muted,
                    0.0,
                );
                x += widths[i];
            }
            egui::ScrollArea::vertical()
                .id_salt((id, "v"))
                .max_height(max_height)
                .min_scrolled_height(max_height)
                .auto_shrink([false, true])
                .show_rows(ui, ROW, table.rows.len(), |ui, range| {
                    for index in range {
                        let row = &table.rows[index];
                        let sense = if row.key.is_some() {
                            Sense::click()
                        } else {
                            Sense::hover()
                        };
                        let (rect, response) = ui.allocate_exact_size(Vec2::new(width, ROW), sense);
                        if row.style == RowStyle::Total {
                            ui.painter().rect_filled(rect, 0.0, p.surface_alt);
                            ui.painter().hline(
                                rect.x_range(),
                                rect.top(),
                                Stroke::new(1.0, p.border_strong),
                            );
                        }
                        if row.key.is_some() && (response.hovered() || response.has_focus()) {
                            ui.painter().rect_filled(rect, 0.0, p.hover);
                            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                        }
                        ui.painter().hline(
                            rect.x_range(),
                            rect.bottom(),
                            Stroke::new(0.5, p.border),
                        );
                        let font = if row.style == RowStyle::Normal {
                            &body
                        } else {
                            &strong
                        };
                        let mut x = rect.left();
                        for i in 0..table.columns.len() {
                            let text = table.cell_text(row, i);
                            let indent = if i == 0 {
                                f32::from(row.indent) * 18.0
                            } else {
                                0.0
                            };
                            let color = if numeric(i) && text.starts_with('-') {
                                p.danger
                            } else {
                                p.text
                            };
                            paint(ui, rect, i, x, &text, font, color, indent);
                            x += widths[i];
                        }
                        let enter = response.has_focus()
                            && ui.input(|input| input.key_pressed(egui::Key::Enter));
                        if response.clicked() || enter {
                            clicked = Some(index);
                        }
                    }
                });
        });
    if table.rows.is_empty() {
        ui.add_space(10.0);
        ui.label(egui::RichText::new("Nothing to show for these filters.").color(p.text_muted));
    }
    for note in &table.notes {
        ui.label(egui::RichText::new(note).size(12.5).color(p.text_muted));
    }
    clicked
}
