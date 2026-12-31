use std::sync::Arc;

use eframe::egui::{self, CornerRadius, Pos2, Rect, Stroke, Vec2};
use egui_extras::{Column, TableBuilder};
use anything_core::{format_size, format_size_with_unit};
use anything_ipc::IpcDiskUsageEntry;

use crate::icons::paint_typed_entry_icon;
use crate::{format_thousands, shell, SearchApp};

pub(crate) struct DiskUsageState {
    pub(crate) loading: bool,
    pub(crate) current_entry_id: Option<u32>,
    pub(crate) current_path: String,
    pub(crate) parent_entry_id: Option<u32>,
    pub(crate) total_size: u64,
    pub(crate) elapsed_us: u64,
    pub(crate) items: Arc<Vec<IpcDiskUsageEntry>>,
    pub(crate) error: Option<String>,
}

impl Default for DiskUsageState {
    fn default() -> Self {
        Self {
            loading: false,
            current_entry_id: None,
            current_path: "All Volumes".into(),
            parent_entry_id: None,
            total_size: 0,
            elapsed_us: 0,
            items: Arc::new(Vec::new()),
            error: None,
        }
    }
}

impl SearchApp {
    pub(crate) fn render_disk_usage_view(&mut self, ui: &mut egui::Ui) {
        if let Some(err) = self.disk_usage.error.clone() {
            self.render_offline_card(ui, &err);
            return;
        }
        let p = self.pal;
        let loc = Arc::clone(&self.locale);
        let rtl = loc.is_rtl();
        let is_all_volumes = self.disk_usage.current_entry_id.is_none();
        let items = Arc::clone(&self.disk_usage.items);

        let sum_vol_total: u64 = items.iter().map(|i| i.volume_total_bytes).sum();
        let sum_vol_free: u64 = items.iter().map(|i| i.volume_free_bytes).sum();
        let sum_vol_used: u64 = items
            .iter()
            .map(|i| {
                if i.volume_total_bytes > 0 {
                    i.volume_total_bytes.saturating_sub(i.volume_free_bytes)
                } else {
                    i.size
                }
            })
            .sum();
        let sum_indexed: u64 = items.iter().map(|i| i.size).sum();

        egui::Frame::NONE
            .fill(p.bg_panel)
            .inner_margin(egui::Margin::symmetric(12, 8))
            .stroke(Stroke::new(1.0, p.border_subtle))
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(8.0, 6.0);
                    let can_up = !is_all_volumes;
                    if ui
                        .add_enabled(can_up, egui::Button::new(loc.tr("du.up", "Up")))
                        .clicked()
                    {
                        self.dispatch_disk_usage(self.disk_usage.parent_entry_id);
                    }
                    if ui.button(loc.tr("du.all_volumes", "All Volumes")).clicked() {
                        self.dispatch_disk_usage(None);
                    }
                    if ui.button(loc.tr("du.refresh", "Refresh")).clicked() {
                        self.dispatch_disk_usage(self.disk_usage.current_entry_id);
                    }
                    ui.separator();
                    ui.label(
                        egui::RichText::new(
                            crate::bidi_shaper::format_bidi_path(&self.disk_usage.current_path)
                                .as_ref(),
                        )
                        .size(13.0)
                        .strong()
                        .color(p.text_primary),
                    );
                    if self.disk_usage.loading {
                        ui.label(
                            egui::RichText::new(loc.tr("du.calculating", "Calculating..."))
                                .color(p.text_muted),
                        );
                    } else if is_all_volumes && !items.is_empty() && sum_vol_total > 0 {
                        let used_pct = (sum_vol_used as f64 / sum_vol_total as f64) * 100.0;
                        ui.separator();
                        ui.label(
                            egui::RichText::new(format!(
                                "{}: {}   |   {}: {} ({:.1}%)   |   {}: {}   |   {}: {}",
                                loc.tr("du.col.total_space", "Total Space"),
                                format_size(sum_vol_total, false),
                                loc.tr("du.col.used_space", "Used Space"),
                                format_size(sum_vol_used, false),
                                used_pct,
                                loc.tr("du.col.free_space", "Free Space"),
                                format_size(sum_vol_free, false),
                                loc.tr("du.col.total_size", "Total Size"),
                                format_size(sum_indexed, false),
                            ))
                            .size(12.0)
                            .color(p.text_secondary),
                        );
                    }
                });
            });

        let total = self.disk_usage.total_size.max(1);
        let avail_w = ui.available_width();
        let du_ctx = ui.ctx().clone();

        if is_all_volumes {
            let count_w = 88.0;
            let cap_w = 100.0;
            let free_w = 100.0;
            let used_w = 100.0;
            let bar_w = (avail_w * 0.24).clamp(140.0, 230.0);
            let name_w = (avail_w - bar_w - used_w - free_w - cap_w - count_w - 40.0).max(110.0);
            let track_w = (bar_w - 58.0).clamp(52.0, 140.0);

            TableBuilder::new(ui)
                .striped(false)
                .resizable(true)
                .sense(egui::Sense::click())
                .cell_layout(crate::theme::row_layout(rtl))
                .column(Column::initial(name_w).at_least(100.0).clip(true))
                .column(Column::initial(bar_w).at_least(130.0).clip(true))
                .column(Column::initial(used_w).at_least(80.0).clip(true))
                .column(Column::initial(free_w).at_least(80.0).clip(true))
                .column(Column::initial(cap_w).at_least(80.0).clip(true))
                .column(Column::initial(count_w).at_least(70.0).clip(true))
                .header(28.0, |mut h| {
                    for (lbl, right) in [
                        (loc.tr("table.col.name", "Name"), rtl),
                        (loc.tr("du.col.share", "Share"), rtl),
                        (loc.tr("du.col.used_space", "Used Space"), !rtl),
                        (loc.tr("du.col.free_space", "Free Space"), !rtl),
                        (loc.tr("du.col.total_space", "Total Space"), !rtl),
                        (loc.tr("du.col.items", "Items"), !rtl),
                    ] {
                        h.col(|ui| {
                            let rect = ui.max_rect();
                            ui.painter().rect_filled(rect, CornerRadius::ZERO, p.bg_header);
                            ui.painter().line_segment(
                                [rect.left_bottom(), rect.right_bottom()],
                                Stroke::new(1.0, p.border_subtle),
                            );
                            let layout = if right {
                                egui::Layout::right_to_left(egui::Align::Center)
                            } else {
                                egui::Layout::left_to_right(egui::Align::Center)
                            };
                            ui.with_layout(layout, |ui| {
                                ui.add_space(8.0);
                                ui.label(
                                    egui::RichText::new(lbl)
                                        .size(12.0)
                                        .strong()
                                        .color(p.text_secondary),
                                );
                            });
                        });
                    }
                })
                .body(|body| {
                    body.rows(30.0, items.len(), |mut row_ui| {
                        let item = &items[row_ui.index()];
                        let has_cap = item.volume_total_bytes > 0;
                        let used = if has_cap {
                            item.volume_total_bytes.saturating_sub(item.volume_free_bytes)
                        } else {
                            item.size
                        };
                        let pct = if has_cap {
                            (used as f64 / item.volume_total_bytes as f64).clamp(0.0, 1.0)
                        } else {
                            (item.size as f64 / total as f64).clamp(0.0, 1.0)
                        };
                        let mut drill = false;

                        row_ui.col(|ui| {
                            ui.add_space(8.0);
                            paint_typed_entry_icon(ui, &item.name, item.is_dir);
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(
                                        crate::bidi_shaper::format_bidi_path(&item.name).as_ref(),
                                    )
                                    .size(13.0)
                                    .strong()
                                    .color(p.text_primary),
                                )
                                .truncate()
                                .sense(egui::Sense::hover()),
                            );
                        });

                        row_ui.col(|ui| {
                            ui.horizontal(|ui| {
                                let (track, _) = ui.allocate_exact_size(
                                    Vec2::new(track_w, 8.0),
                                    egui::Sense::hover(),
                                );
                                ui.painter()
                                    .rect_filled(track, CornerRadius::same(4), p.bg_bar_track);
                                let fill_w = (track.width() * pct as f32)
                                    .max(if used > 0 { 3.0 } else { 0.0 });
                                let fill = Rect::from_min_max(
                                    track.left_top(),
                                    Pos2::new(track.left() + fill_w, track.bottom()),
                                );
                                ui.painter()
                                    .rect_filled(fill, CornerRadius::same(4), p.bg_bar_fill);
                                ui.label(
                                    egui::RichText::new(format!("{:.1}%", pct * 100.0))
                                        .size(11.5)
                                        .color(p.text_secondary),
                                );
                            });
                        });

                        row_ui.col(|ui| {
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.add_space(8.0);
                                ui.label(
                                    egui::RichText::new(format_size_with_unit(
                                        used,
                                        false,
                                        self.config.size_unit,
                                    ))
                                    .size(12.0)
                                    .strong()
                                    .color(p.text_primary),
                                )
                                .on_hover_text(format!(
                                    "Indexed user/system files: {}",
                                    format_size_with_unit(item.size, false, self.config.size_unit)
                                ));
                            });
                        });

                        row_ui.col(|ui| {
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.add_space(8.0);
                                let free_str = if has_cap {
                                    format_size_with_unit(
                                        item.volume_free_bytes,
                                        false,
                                        self.config.size_unit,
                                    )
                                } else {
                                    "-".into()
                                };
                                ui.label(
                                    egui::RichText::new(free_str)
                                        .size(12.0)
                                        .color(p.text_secondary),
                                );
                            });
                        });

                        row_ui.col(|ui| {
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.add_space(8.0);
                                let cap_str = if has_cap {
                                    format_size_with_unit(
                                        item.volume_total_bytes,
                                        false,
                                        self.config.size_unit,
                                    )
                                } else {
                                    "-".into()
                                };
                                ui.label(
                                    egui::RichText::new(cap_str)
                                        .size(12.0)
                                        .color(p.text_secondary),
                                );
                            });
                        });

                        row_ui.col(|ui| {
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.add_space(8.0);
                                ui.label(
                                    egui::RichText::new(format_thousands(item.item_count as usize))
                                        .size(12.0)
                                        .color(p.text_muted),
                                );
                            });
                        });

                        let row_resp = row_ui.response();
                        if row_resp.double_clicked() || (item.is_dir && row_resp.clicked()) {
                            drill = true;
                        }
                        let mut copy_du_path = false;
                        row_resp.context_menu(|ui| {
                            if ui.button(loc.tr("menu.open", "Open")).clicked() {
                                shell::open_item(&item.full_path);
                                ui.close_menu();
                            }
                            if ui
                                .button(loc.tr("menu.reveal", "Show in File Explorer"))
                                .clicked()
                            {
                                shell::reveal_in_explorer(&item.full_path);
                                ui.close_menu();
                            }
                            if ui
                                .button(loc.tr("details.copy_path", "Copy Full Path"))
                                .clicked()
                            {
                                copy_du_path = true;
                                ui.close_menu();
                            }
                            if ui.button(loc.tr("menu.properties", "Properties")).clicked() {
                                shell::show_properties(&item.full_path);
                                ui.close_menu();
                            }
                        });
                        if copy_du_path {
                            du_ctx.copy_text(item.full_path.clone());
                            self.set_toast(loc.tr("toast.copied_path", "Copied full path").to_owned());
                        }

                        if drill {
                            if item.is_dir {
                                self.dispatch_disk_usage(Some(item.entry_id));
                            } else {
                                shell::open_item(&item.full_path);
                            }
                        }
                    });
                });
        } else {
            let bar_w = (avail_w * 0.24).clamp(140.0, 220.0);
            let size_w = 100.0;
            let count_w = 90.0;
            let name_w = (avail_w - bar_w - size_w - count_w - 32.0).max(140.0);
            let track_w = (bar_w - 58.0).clamp(52.0, 140.0);

            TableBuilder::new(ui)
                .striped(false)
                .resizable(true)
                .sense(egui::Sense::click())
                .cell_layout(crate::theme::row_layout(rtl))
                .column(Column::initial(name_w).at_least(120.0).clip(true))
                .column(Column::initial(bar_w).at_least(120.0).clip(true))
                .column(Column::initial(size_w).at_least(80.0).clip(true))
                .column(Column::initial(count_w).at_least(70.0).clip(true))
                .header(28.0, |mut h| {
                    for (lbl, right) in [
                        (loc.tr("table.col.name", "Name"), rtl),
                        (loc.tr("du.col.share", "Share"), rtl),
                        (loc.tr("table.col.size", "Size"), !rtl),
                        (loc.tr("du.col.items", "Items"), !rtl),
                    ] {
                        h.col(|ui| {
                            let rect = ui.max_rect();
                            ui.painter().rect_filled(rect, CornerRadius::ZERO, p.bg_header);
                            ui.painter().line_segment(
                                [rect.left_bottom(), rect.right_bottom()],
                                Stroke::new(1.0, p.border_subtle),
                            );
                            let layout = if right {
                                egui::Layout::right_to_left(egui::Align::Center)
                            } else {
                                egui::Layout::left_to_right(egui::Align::Center)
                            };
                            ui.with_layout(layout, |ui| {
                                ui.add_space(8.0);
                                ui.label(
                                    egui::RichText::new(lbl)
                                        .size(12.0)
                                        .strong()
                                        .color(p.text_secondary),
                                );
                            });
                        });
                    }
                })
                .body(|body| {
                    body.rows(28.0, items.len(), |mut row_ui| {
                        let item = &items[row_ui.index()];
                        let pct = (item.size as f64 / total as f64).clamp(0.0, 1.0);
                        let mut drill = false;

                        row_ui.col(|ui| {
                            ui.add_space(8.0);
                            paint_typed_entry_icon(ui, &item.name, item.is_dir);
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(
                                        crate::bidi_shaper::format_bidi_path(&item.name).as_ref(),
                                    )
                                    .size(13.0)
                                    .color(p.text_primary),
                                )
                                .truncate()
                                .sense(egui::Sense::hover()),
                            );
                        });

                        row_ui.col(|ui| {
                            ui.horizontal(|ui| {
                                let (track, _) = ui.allocate_exact_size(
                                    Vec2::new(track_w, 8.0),
                                    egui::Sense::hover(),
                                );
                                ui.painter()
                                    .rect_filled(track, CornerRadius::same(4), p.bg_bar_track);
                                let fill_w = (track.width() * pct as f32)
                                    .max(if item.size > 0 { 3.0 } else { 0.0 });
                                let fill = Rect::from_min_max(
                                    track.left_top(),
                                    Pos2::new(track.left() + fill_w, track.bottom()),
                                );
                                ui.painter()
                                    .rect_filled(fill, CornerRadius::same(4), p.bg_bar_fill);
                                ui.label(
                                    egui::RichText::new(format!("{:.1}%", pct * 100.0))
                                        .size(11.5)
                                        .color(p.text_secondary),
                                );
                            });
                        });

                        row_ui.col(|ui| {
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.add_space(8.0);
                                ui.label(
                                    egui::RichText::new(format_size_with_unit(
                                        item.size,
                                        false,
                                        self.config.size_unit,
                                    ))
                                    .size(12.0)
                                    .color(p.text_primary),
                                );
                            });
                        });

                        row_ui.col(|ui| {
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.add_space(8.0);
                                ui.label(
                                    egui::RichText::new(format_thousands(item.item_count as usize))
                                        .size(12.0)
                                        .color(p.text_muted),
                                );
                            });
                        });

                        let row_resp = row_ui.response();
                        if row_resp.double_clicked() || (item.is_dir && row_resp.clicked()) {
                            drill = true;
                        }
                        let mut copy_du_path = false;
                        row_resp.context_menu(|ui| {
                            if ui.button(loc.tr("menu.open", "Open")).clicked() {
                                shell::open_item(&item.full_path);
                                ui.close_menu();
                            }
                            if ui
                                .button(loc.tr("menu.reveal", "Show in File Explorer"))
                                .clicked()
                            {
                                shell::reveal_in_explorer(&item.full_path);
                                ui.close_menu();
                            }
                            if ui
                                .button(loc.tr("details.copy_path", "Copy Full Path"))
                                .clicked()
                            {
                                copy_du_path = true;
                                ui.close_menu();
                            }
                            if ui.button(loc.tr("menu.properties", "Properties")).clicked() {
                                shell::show_properties(&item.full_path);
                                ui.close_menu();
                            }
                        });
                        if copy_du_path {
                            du_ctx.copy_text(item.full_path.clone());
                            self.set_toast(loc.tr("toast.copied_path", "Copied full path").to_owned());
                        }

                        if drill {
                            if item.is_dir {
                                self.dispatch_disk_usage(Some(item.entry_id));
                            } else {
                                shell::open_item(&item.full_path);
                            }
                        }
                    });
                });
        }
    }
}
