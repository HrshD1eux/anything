use std::sync::Arc;

use eframe::egui::{self, Color32, CornerRadius, Stroke};
use anything_core::format_size;
use anything_ipc::{IpcDupeMode, IpcDuplicateGroup};

use crate::icons::paint_typed_entry_icon;
use crate::{join_parent_name, shell, toggle_pill, SearchApp};

pub(crate) struct DuplicatesState {
    pub(crate) loading: bool,
    pub(crate) mode: IpcDupeMode,
    pub(crate) max_groups: usize,
    pub(crate) max_hash_mb: u64,
    pub(crate) total_groups: usize,
    pub(crate) total_wasted_bytes: u64,
    pub(crate) elapsed_us: u64,
    pub(crate) groups: Arc<Vec<IpcDuplicateGroup>>,
    pub(crate) error: Option<String>,
}

impl Default for DuplicatesState {
    fn default() -> Self {
        Self {
            loading: false,
            mode: IpcDupeMode::SameSizeAndName,
            max_groups: 500,
            max_hash_mb: 2048,
            total_groups: 0,
            total_wasted_bytes: 0,
            elapsed_us: 0,
            groups: Arc::new(Vec::new()),
            error: None,
        }
    }
}

impl SearchApp {
    pub(crate) fn render_duplicates_view(&mut self, ui: &mut egui::Ui) {
        if let Some(err) = self.duplicates.error.clone() {
            self.render_offline_card(ui, &err);
            return;
        }
        let p = self.pal;
        let loc = Arc::clone(&self.locale);

        egui::Frame::NONE
            .fill(p.bg_panel)
            .inner_margin(egui::Margin::symmetric(12, 8))
            .stroke(Stroke::new(1.0, p.border_subtle))
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    let scan_btn = egui::Button::new(
                        egui::RichText::new(loc.tr("dupes.scan", "Scan Duplicates"))
                            .size(12.5)
                            .color(Color32::WHITE),
                    )
                    .fill(p.accent_blue)
                    .stroke(Stroke::NONE)
                    .corner_radius(CornerRadius::same(6));
                    if ui.add(scan_btn).clicked() {
                        self.dispatch_duplicates();
                    }

                    ui.separator();
                    for (mode, label) in [
                        (
                            IpcDupeMode::SameSizeAndName,
                            loc.tr("dupes.mode.size_name", "Size + Name"),
                        ),
                        (
                            IpcDupeMode::SameSizeOnly,
                            loc.tr("dupes.mode.size_only", "Size Only"),
                        ),
                        (
                            IpcDupeMode::FuzzyName,
                            loc.tr("dupes.mode.fuzzy_name", "Fuzzy Name"),
                        ),
                        (
                            IpcDupeMode::SimilarImages,
                            loc.tr("dupes.mode.similar_images", "Similar Images"),
                        ),
                        (
                            IpcDupeMode::AudioTags,
                            loc.tr("dupes.mode.audio_tags", "Audio Tags"),
                        ),
                        (
                            IpcDupeMode::ExactBlake3,
                            loc.tr("dupes.mode.blake3", "BLAKE3 Exact"),
                        ),
                    ] {
                        let active = self.duplicates.mode == mode;
                        if ui.add(toggle_pill(label, active, p)).clicked() {
                            self.duplicates.mode = mode;
                        }
                    }

                    ui.separator();
                    let max_lbl = if self.duplicates.max_groups == 0 {
                        loc.tr("dupes.max_all", "Max: All").to_string()
                    } else {
                        loc.tr_fmt(
                            "dupes.max_n",
                            "Max: {count}",
                            &[("count", &self.duplicates.max_groups.to_string())],
                        )
                    };
                    egui::ComboBox::from_id_salt("dupe_max_groups")
                        .selected_text(max_lbl)
                        .width(88.0)
                        .show_ui(ui, |ui| {
                            for g in [200usize, 500, 1000] {
                                ui.selectable_value(
                                    &mut self.duplicates.max_groups,
                                    g,
                                    loc.tr_fmt(
                                        "dupes.groups_n",
                                        "{count} groups",
                                        &[("count", &g.to_string())],
                                    ),
                                );
                            }
                            ui.selectable_value(
                                &mut self.duplicates.max_groups,
                                0,
                                loc.tr("dupes.all_unlimited", "All (Unlimited)"),
                            );
                        });

                    if matches!(
                        self.duplicates.mode,
                        IpcDupeMode::ExactBlake3
                            | IpcDupeMode::SimilarImages
                            | IpcDupeMode::AudioTags
                    ) {
                        let cap_lbl = if self.duplicates.max_hash_mb == 0 {
                            loc.tr("dupes.cap_all", "Cap: All sizes").to_string()
                        } else {
                            loc.tr_fmt(
                                "dupes.cap_mb",
                                "Cap: {mb} MB",
                                &[("mb", &self.duplicates.max_hash_mb.to_string())],
                            )
                        };
                        egui::ComboBox::from_id_salt("dupe_hash_cap")
                            .selected_text(cap_lbl)
                            .width(105.0)
                            .show_ui(ui, |ui| {
                                ui.selectable_value(
                                    &mut self.duplicates.max_hash_mb,
                                    512,
                                    loc.tr("dupes.cap_512mb", "Up to 512 MB"),
                                );
                                ui.selectable_value(
                                    &mut self.duplicates.max_hash_mb,
                                    2048,
                                    loc.tr("dupes.cap_2gb", "Up to 2 GB"),
                                );
                                ui.selectable_value(
                                    &mut self.duplicates.max_hash_mb,
                                    0,
                                    loc.tr("dupes.all_sizes", "All sizes"),
                                );
                            });
                    }

                    if self.duplicates.loading {
                        ui.label(
                            egui::RichText::new(loc.tr("dupes.scanning", "Scanning duplicates..."))
                                .color(p.accent_blue),
                        );
                    } else {
                        let scope = self.effective_query();
                        let scope_str = if scope.is_empty() {
                            loc.tr("du.all_volumes", "All Volumes").to_string()
                        } else {
                            format!("Scope: {scope}")
                        };
                        ui.label(
                            egui::RichText::new(
                                crate::bidi_shaper::format_bidi_auto(&scope_str).as_ref(),
                            )
                            .size(11.5)
                            .color(p.text_muted),
                        );
                    }
                });
            });

        let groups = Arc::clone(&self.duplicates.groups);
        if groups.is_empty() && !self.duplicates.loading {
            ui.add_space(40.0);
            ui.vertical_centered(|ui| {
                ui.label(
                    egui::RichText::new(loc.tr(
                        "dupes.none_found",
                        "No duplicate files found for the current scope.",
                    ))
                    .size(13.0)
                    .color(p.text_muted),
                );
            });
            return;
        }

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.add_space(8.0);
                for g in groups.iter() {
                    egui::Frame::NONE
                        .fill(p.bg_surface)
                        .corner_radius(CornerRadius::same(8))
                        .stroke(Stroke::new(1.0, p.border_subtle))
                        .inner_margin(egui::Margin::same(10))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    egui::RichText::new(format!(
                                        "{} copies  |  {} each  |  {} wasted",
                                        g.items.len(),
                                        format_size(g.size, false),
                                        format_size(g.wasted_bytes, false)
                                    ))
                                    .size(12.5)
                                    .strong()
                                    .color(p.text_primary),
                                );
                                if let Some(h) = &g.hash_hex {
                                    let lbl = if h.contains(':') || h == "fuzzy-name" {
                                        h.clone()
                                    } else {
                                        format!("blake3:{h}")
                                    };
                                    ui.label(
                                        egui::RichText::new(lbl)
                                            .monospace()
                                            .size(11.5)
                                            .color(p.text_muted),
                                    );
                                }
                            });
                            ui.add_space(4.0);
                            for item in &g.items {
                                let full = join_parent_name(&item.parent_path, &item.name);
                                ui.horizontal(|ui| {
                                    paint_typed_entry_icon(ui, &item.name, false);
                                    ui.label(
                                        egui::RichText::new(
                                            crate::bidi_shaper::format_bidi_path(&full).as_ref(),
                                        )
                                        .size(12.0)
                                        .color(p.text_secondary),
                                    );
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if ui
                                                .small_button(loc.tr("details.delete", "Delete"))
                                                .clicked()
                                            {
                                                self.delete_targets =
                                                    vec![(full.clone(), item.name.clone())];
                                            }
                                            if ui
                                                .small_button(loc.tr(
                                                    "details.reveal",
                                                    "Show in File Explorer",
                                                ))
                                                .clicked()
                                            {
                                                shell::reveal_in_explorer(&full);
                                            }
                                            if ui
                                                .small_button(loc.tr("details.open", "Open"))
                                                .clicked()
                                            {
                                                shell::open_item(&full);
                                            }
                                        },
                                    );
                                });
                            }
                        });
                    ui.add_space(6.0);
                }
            });
    }
}
