use std::sync::Arc;

use eframe::egui::{self, Vec2};
use anything_core::SizeDisplayUnit;

use crate::config::{AppConfig, HotkeyChoice, ThemeKind};
use crate::i18n::LocaleCatalog;
use crate::{format_thousands, toggle_pill, SearchApp};
#[cfg(windows)]
use crate::shell;

impl SearchApp {
    pub(crate) fn render_options_dialog(&mut self, ctx: &egui::Context, loc: &LocaleCatalog) {
        if !self.show_options_dialog {
            return;
        }
        let p = self.pal;
        let mut open = self.show_options_dialog;
        let mut save_cfg = false;

        egui::Window::new(loc.tr("header.options", "Options"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .fixed_size(Vec2::new(500.0, 480.0))
            .show(ctx, |ui| {
                ui.label(
                    egui::RichText::new(loc.tr("options.appearance", "Appearance & Window"))
                        .strong()
                        .size(12.5),
                );
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label(loc.tr("options.theme_label", "Theme:"));
                    for kind in [ThemeKind::Light, ThemeKind::Dark, ThemeKind::Classic] {
                        let active = self.config.theme == kind;
                        if ui.add(toggle_pill(kind.label(), active, p)).clicked() {
                            self.set_theme(ctx, kind);
                        }
                    }
                    let mut top = self.config.always_on_top;
                    if ui
                        .checkbox(&mut top, loc.tr("options.always_on_top", "Always on top"))
                        .changed()
                    {
                        self.set_always_on_top(ctx, top);
                    }
                });

                ui.add_space(4.0);
                if ui
                    .checkbox(
                        &mut self.config.stop_service_on_close,
                        loc.tr(
                            "options.stop_service_on_close",
                            "Stop indexing service when Anything closes (0 MB when closed)",
                        ),
                    )
                    .changed()
                {
                    save_cfg = true;
                }

                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label(loc.tr("options.language_label", "Language:"));
                    let cur_lang_lbl = self
                        .available_locales
                        .iter()
                        .find(|(c, _)| *c == self.config.language)
                        .map(|(_, n)| n.clone())
                        .unwrap_or_else(|| self.locale.display_name.clone());
                    let mut picked_lang = self.config.language.clone();
                    egui::ComboBox::from_id_salt("options_lang_combo")
                        .selected_text(cur_lang_lbl)
                        .width(150.0)
                        .show_ui(ui, |ui| {
                            for (code, disp) in &self.available_locales {
                                ui.selectable_value(&mut picked_lang, code.clone(), disp);
                            }
                        });
                    if picked_lang != self.config.language {
                        self.config.language = picked_lang.clone();
                        self.locale = Arc::new(LocaleCatalog::load(&picked_lang));
                        crate::theme::ensure_script_fonts_for_locale(ctx, &picked_lang);
                        save_cfg = true;
                    }
                    if ui.small_button(loc.tr("du.refresh", "Refresh")).clicked() {
                        self.available_locales = LocaleCatalog::discover_available();
                        self.locale = Arc::new(LocaleCatalog::load(&self.config.language));
                    }
                });

                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label(loc.tr("options.hotkey_label", "Global toggle hotkey:"));
                    let mut hk = self.config.hotkey;
                    egui::ComboBox::from_id_salt("options_hotkey_combo")
                        .selected_text(hk.label())
                        .width(150.0)
                        .show_ui(ui, |ui| {
                            for choice in HotkeyChoice::ALL {
                                ui.selectable_value(&mut hk, choice, choice.label());
                            }
                        });
                    if hk != self.config.hotkey {
                        self.config.hotkey = hk;
                        self.tray_host.rebind_hotkey(hk);
                        save_cfg = true;
                    }
                    if self.tray_host.is_hotkey_registered() {
                        ui.label(
                            egui::RichText::new(loc.tr("options.hotkey_ok", "Registered"))
                                .size(11.5)
                                .color(p.status_ok),
                        );
                    } else {
                        ui.label(
                            egui::RichText::new(loc.tr(
                                "options.hotkey_conflict",
                                "In use by another app",
                            ))
                            .size(11.5)
                            .color(p.status_err),
                        );
                    }
                });

                ui.add_space(10.0);
                ui.separator();
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(loc.tr(
                            "options.includes.title",
                            "Custom Include Folders (Non-NTFS / Network / Shares)",
                        ))
                        .strong()
                        .size(12.5),
                    );
                    if self.includes_loading {
                        ui.label(
                            egui::RichText::new(loc.tr("options.includes.syncing", "Syncing..."))
                                .size(11.5)
                                .color(p.accent_blue),
                        );
                    }
                });
                if self.is_standalone_walk {
                    ui.label(
                        egui::RichText::new(loc.tr(
                            "options.includes.requires_service",
                            "Custom includes require running with the background service.",
                        ))
                        .size(11.5)
                        .color(p.text_muted),
                    );
                } else {
                    ui.horizontal(|ui| {
                        let body_font = egui::TextStyle::Body.resolve(ui.style());
                        let inc_hint = loc
                            .tr("options.includes.hint", r"e.g. Z:\SharedDocs or D:\Archive")
                            .to_owned();
                        crate::bidi_shaper::show_bidi_singleline_edit(
                            ui,
                            &mut self.new_include_draft,
                            body_font,
                            p.text_primary,
                            350.0,
                            true,
                            Some(&inc_hint),
                        );
                        if ui
                            .button(loc.tr("options.includes.add", "Add Folder"))
                            .clicked()
                        {
                            let p_str = self.new_include_draft.trim().to_string();
                            if !p_str.is_empty() && !self.include_paths.contains(&p_str) {
                                let mut next = self.include_paths.clone();
                                next.push(p_str);
                                self.new_include_draft.clear();
                                self.dispatch_set_includes(next);
                            }
                        }
                    });
                    egui::ScrollArea::vertical().max_height(130.0).show(ui, |ui| {
                        if self.include_paths.is_empty() {
                            ui.label(
                                egui::RichText::new(loc.tr(
                                    "options.includes.empty",
                                    "All fixed local drives are already indexed automatically.",
                                ))
                                .size(11.5)
                                .color(p.text_muted),
                            );
                        }
                        let mut rem_idx = None;
                        for (i, path_s) in self.include_paths.iter().enumerate() {
                            ui.horizontal(|ui| {
                                ui.label(
                                    egui::RichText::new(
                                        crate::bidi_shaper::format_bidi_path(path_s).as_ref(),
                                    )
                                    .monospace()
                                    .size(12.0),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui
                                            .small_button(loc.tr("dialog.common.remove", "Remove"))
                                            .clicked()
                                        {
                                            rem_idx = Some(i);
                                        }
                                    },
                                );
                            });
                        }
                        if let Some(i) = rem_idx {
                            let mut next = self.include_paths.clone();
                            next.remove(i);
                            self.dispatch_set_includes(next);
                        }
                    });
                }

                ui.add_space(8.0);
                ui.separator();
                ui.add_space(6.0);
                ui.label(
                    egui::RichText::new(loc.tr(
                        "options.servers.title",
                        "Built-in HTTP / JSON LAN Search Server",
                    ))
                    .strong()
                    .size(12.5),
                );
                if self.is_standalone_walk {
                    ui.label(
                        egui::RichText::new(loc.tr(
                            "options.servers.requires_service",
                            "HTTP server requires running with the background service.",
                        ))
                        .size(11.5)
                        .color(p.text_muted),
                    );
                } else {
                    ui.horizontal(|ui| {
                        ui.checkbox(
                            &mut self.http_enabled,
                            loc.tr("options.servers.enable_http", "Enable HTTP Server"),
                        );
                        ui.label(loc.tr("options.servers.bind", "Bind:"));
                        ui.add(
                            egui::TextEdit::singleline(&mut self.http_bind_addr)
                                .desired_width(145.0),
                        );
                        if ui.button(loc.tr("dialog.common.apply", "Apply")).clicked() {
                            let en = self.http_enabled;
                            let addr = self.http_bind_addr.clone();
                            self.dispatch_set_http_config(en, addr);
                        }
                        let dot_col = if self.http_running {
                            p.status_ok
                        } else {
                            p.text_muted
                        };
                        ui.label(
                            egui::RichText::new(if self.http_running {
                                loc.tr("options.servers.running", "Running")
                            } else {
                                loc.tr("options.servers.off", "Off")
                            })
                            .size(11.5)
                            .color(dot_col),
                        );
                    });
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.checkbox(
                            &mut self.etp_enabled,
                            loc.tr("options.servers.enable_etp", "Enable ETP/FTP Server"),
                        );
                        ui.label(loc.tr("options.servers.bind", "Bind:"));
                        ui.add(
                            egui::TextEdit::singleline(&mut self.etp_bind_addr)
                                .desired_width(145.0),
                        );
                        if ui.button(loc.tr("dialog.common.apply", "Apply")).clicked() {
                            let en = self.etp_enabled;
                            let addr = self.etp_bind_addr.clone();
                            self.dispatch_set_etp_config(en, addr);
                        }
                        let dot_col = if self.etp_running {
                            p.status_ok
                        } else {
                            p.text_muted
                        };
                        ui.label(
                            egui::RichText::new(if self.etp_running {
                                loc.tr("options.servers.running", "Running")
                            } else {
                                loc.tr("options.servers.off", "Off")
                            })
                            .size(11.5)
                            .color(dot_col),
                        );
                    });
                }

                ui.add_space(8.0);
                ui.separator();
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(loc.tr(
                            "options.content.title",
                            "Fast Content Index Folders (Trigram Index for content:)",
                        ))
                        .strong()
                        .size(12.5),
                    );
                    if self.content_roots_loading {
                        ui.label(
                            egui::RichText::new(loc.tr("options.content.building", "Building..."))
                                .size(11.5)
                                .color(p.accent_blue),
                        );
                    } else if self.content_indexed_files > 0 {
                        ui.label(
                            egui::RichText::new(loc.tr_fmt(
                                "options.content.files_count",
                                "{count} text files indexed",
                                &[(
                                    "count",
                                    &format_thousands(self.content_indexed_files),
                                )],
                            ))
                            .size(11.5)
                            .color(p.status_ok),
                        );
                    }
                });
                if self.is_standalone_walk {
                    ui.label(
                        egui::RichText::new(loc.tr(
                            "options.content.requires_service",
                            "Fast trigram content indexing requires the background service.",
                        ))
                        .size(11.5)
                        .color(p.text_muted),
                    );
                } else {
                    ui.horizontal(|ui| {
                        let body_font = egui::TextStyle::Body.resolve(ui.style());
                        let content_hint = loc
                            .tr("options.content.hint", r"e.g. H:\Programming\Main Projects")
                            .to_owned();
                        crate::bidi_shaper::show_bidi_singleline_edit(
                            ui,
                            &mut self.new_content_root_draft,
                            body_font,
                            p.text_primary,
                            300.0,
                            true,
                            Some(&content_hint),
                        );
                        if ui
                            .button(loc.tr("options.includes.add", "Add Folder"))
                            .clicked()
                        {
                            let p_str = self.new_content_root_draft.trim().to_string();
                            if !p_str.is_empty() && !self.content_root_paths.contains(&p_str) {
                                let mut next = self.content_root_paths.clone();
                                next.push(p_str);
                                self.new_content_root_draft.clear();
                                self.dispatch_set_content_roots(next);
                            }
                        }
                        if ui
                            .button(loc.tr("options.content.rebuild", "Rebuild"))
                            .clicked()
                        {
                            let next = self.content_root_paths.clone();
                            self.dispatch_set_content_roots(next);
                        }
                    });
                    egui::ScrollArea::vertical()
                        .id_salt("opt_content_roots_scroll")
                        .max_height(80.0)
                        .show(ui, |ui| {
                            if self.content_root_paths.is_empty() {
                                ui.label(
                                    egui::RichText::new(loc.tr(
                                        "options.content.empty",
                                        "No scoped content folders configured (content: scans files on demand).",
                                    ))
                                    .size(11.5)
                                    .color(p.text_muted),
                                );
                            }
                            let mut rem_idx = None;
                            for (i, path_s) in self.content_root_paths.iter().enumerate() {
                                ui.horizontal(|ui| {
                                    ui.label(egui::RichText::new(path_s).monospace().size(11.5));
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if ui
                                                .small_button(loc.tr(
                                                    "dialog.common.remove",
                                                    "Remove",
                                                ))
                                                .clicked()
                                            {
                                                rem_idx = Some(i);
                                            }
                                        },
                                    );
                                });
                            }
                            if let Some(i) = rem_idx {
                                let mut next = self.content_root_paths.clone();
                                next.remove(i);
                                self.dispatch_set_content_roots(next);
                            }
                        });
                }

                ui.add_space(8.0);
                ui.separator();
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    save_cfg |= ui
                        .checkbox(
                            &mut self.config.show_ext_col,
                            loc.tr("table.col.ext", "Ext"),
                        )
                        .changed();
                    save_cfg |= ui
                        .checkbox(
                            &mut self.config.show_attr_col,
                            loc.tr("table.col.attr", "Attr"),
                        )
                        .changed();
                    save_cfg |= ui
                        .checkbox(
                            &mut self.config.show_pathlen_col,
                            loc.tr("table.col.path_len", "Path Len"),
                        )
                        .changed();
                    save_cfg |= ui
                        .checkbox(
                            &mut self.config.show_size_col,
                            loc.tr("table.col.size", "Size"),
                        )
                        .changed();
                    save_cfg |= ui
                        .checkbox(
                            &mut self.config.show_mod_col,
                            loc.tr("details.modified", "Modified"),
                        )
                        .changed();
                    ui.add_space(8.0);
                    ui.label(loc.tr("options.unit_label", "Unit:"));
                    egui::ComboBox::from_id_salt("opt_size_unit")
                        .selected_text(self.config.size_unit.label())
                        .width(120.0)
                        .show_ui(ui, |ui| {
                            for unit in SizeDisplayUnit::ALL {
                                if ui
                                    .selectable_value(&mut self.config.size_unit, unit, unit.label())
                                    .changed()
                                {
                                    save_cfg = true;
                                }
                            }
                        });
                });
                #[cfg(windows)]
                {
                    ui.add_space(6.0);
                    let mut ctx_en = self.explorer_menu_enabled;
                    if ui
                        .checkbox(
                            &mut ctx_en,
                            loc.tr(
                                "options.explorer_menu",
                                "Add \"Search with Anything\" to Windows Explorer folder context menu",
                            ),
                        )
                        .changed()
                    {
                        match shell::set_explorer_menu_enabled(ctx_en) {
                            Ok(()) => {
                                self.explorer_menu_enabled = ctx_en;
                                self.set_toast(if ctx_en {
                                    loc.tr(
                                        "toast.explorer_added",
                                        "Added Explorer context menu entry",
                                    )
                                    .to_owned()
                                } else {
                                    loc.tr(
                                        "toast.explorer_removed",
                                        "Removed Explorer context menu entry",
                                    )
                                    .to_owned()
                                });
                            }
                            Err(e) => {
                                self.set_toast(loc.tr_fmt(
                                    "toast.explorer_error",
                                    "Explorer menu error: {error}",
                                    &[("error", &e)],
                                ));
                            }
                        }
                    }
                }
                if AppConfig::is_portable() {
                    ui.label(
                        egui::RichText::new(loc.tr(
                            "options.portable_active",
                            "Portable Mode active (saving config.ini next to executable)",
                        ))
                        .size(11.0)
                        .color(p.status_ok),
                    );
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui
                        .button(loc.tr("options.manage_excludes", "Manage Excludes..."))
                        .clicked()
                    {
                        self.show_excludes_dialog = true;
                    }
                    if ui
                        .button(loc.tr(
                            "options.manage_filters",
                            "Manage Custom Filters...",
                        ))
                        .clicked()
                    {
                        self.show_custom_filters_dialog = true;
                    }
                    if ui
                        .button(loc.tr("options.manage_bookmarks", "Manage Bookmarks..."))
                        .clicked()
                    {
                        self.show_bookmarks_dialog = true;
                    }
                });
            });
        if !open {
            self.show_options_dialog = false;
        }
        if save_cfg {
            self.config.save();
        }
    }
}
