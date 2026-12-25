use eframe::egui::{self, Vec2};

use crate::i18n::LocaleCatalog;
use crate::{format_thousands, SearchApp, APP_ID};

impl SearchApp {
    pub(crate) fn render_help_dialog(&mut self, ctx: &egui::Context, loc: &LocaleCatalog) {
        if !self.show_help_dialog {
            return;
        }
        let p = self.pal;
        let mut open = self.show_help_dialog;

        egui::Window::new(loc.tr(
            "help.title",
            "Help: Keyboard Shortcuts & Query Syntax",
        ))
        .open(&mut open)
        .collapsible(false)
        .resizable(false)
        .fixed_size(Vec2::new(560.0, 440.0))
        .show(ctx, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.label(
                    egui::RichText::new(loc.tr(
                        "help.shortcuts_title",
                        "Keyboard Navigation & Shortcuts",
                    ))
                    .strong()
                    .size(13.0),
                );
                ui.add_space(4.0);
                egui::Grid::new("help_shortcuts_grid")
                    .num_columns(2)
                    .spacing([20.0, 4.0])
                    .show(ui, |ui| {
                        for (k, v) in [
                            (self.config.hotkey.label(), loc.tr("help.shortcut.toggle", "Show / Hide Anything globally")),
                            ("Ctrl+L / Ctrl+F", loc.tr("help.shortcut.focus", "Focus search box")),
                            ("Ctrl+T / Ctrl+W", loc.tr("help.shortcut.tabs", "New search tab / Close current tab")),
                            ("Down (in search)", loc.tr("help.shortcut.down_focus", "Move focus into results table")),
                            ("Up / Down / PgUp / PgDn", loc.tr("help.shortcut.nav", "Navigate rows (Shift+Arrows range select)")),
                            ("Home / End", loc.tr("help.shortcut.home_end", "Jump to top / bottom result")),
                            ("Ctrl+A / Ctrl+Shift+A", loc.tr("help.shortcut.select_all", "Select all loaded rows")),
                            ("Enter / Ctrl+Enter", loc.tr("help.shortcut.open", "Open selected item / Open folder in Explorer")),
                            ("Ctrl+C / Ctrl+Shift+C", loc.tr("help.shortcut.copy", "Copy selected file(s) / Copy full path(s)")),
                            ("F2 / Ctrl+Z / Del", loc.tr("help.shortcut.rename_del", "Rename or Batch Rename / Undo rename / Recycle Bin")),
                            ("Ctrl+I / Ctrl+U / Ctrl+R", loc.tr("help.shortcut.modes", "Toggle Match Case / Match Path / Regex")),
                            ("Ctrl+B", loc.tr("help.shortcut.word", "Toggle Whole Word match")),
                            ("Ctrl+D / Ctrl+Shift+B", loc.tr("help.shortcut.bookmarks", "Add bookmark / Organize bookmarks")),
                            ("Ctrl+Shift+F", loc.tr("help.shortcut.filters", "Organize custom filter pills")),
                            ("Ctrl+S / Ctrl+O", loc.tr("help.shortcut.export_efu", "Export ALL matches / Open .efu File List")),
                            ("Alt+P", loc.tr("help.shortcut.preview", "Toggle Details & Preview pane")),
                            ("Ctrl+P", loc.tr("help.shortcut.options", "Open Options (Theme, Hotkey, Include folders)")),
                            ("F5 / Esc / F1", loc.tr("help.shortcut.refresh", "Refresh / Clear filters or close / Toggle this Help")),
                        ] {
                            ui.label(egui::RichText::new(k).monospace().size(11.5));
                            ui.label(egui::RichText::new(v).size(11.5).color(p.text_secondary));
                            ui.end_row();
                        }
                    });

                ui.add_space(10.0);
                ui.separator();
                ui.add_space(6.0);
                ui.label(
                    egui::RichText::new(loc.tr("help.syntax_title", "Search Query Syntax"))
                        .strong()
                        .size(13.0),
                );
                ui.add_space(4.0);
                egui::Grid::new("help_syntax_grid")
                    .num_columns(2)
                    .spacing([20.0, 4.0])
                    .show(ui, |ui| {
                        for (k, v) in [
                            ("foo bar | baz !tmp", loc.tr("help.syntax.bool", "AND (space), OR (|), NOT (!), grouping (...)")),
                            ("ext:rs;toml;pdf", loc.tr("help.syntax.ext", "Match one or more file extensions")),
                            ("size:>50mb  size:>1pb", loc.tr("help.syntax.size", "Size filter (b, kb..eb, pib/eib, bit/kbit..ebit)")),
                            ("dm:today  dm:2026-01-01", loc.tr("help.syntax.dm", "Modified date (today, yesterday, thisweek, YYYY-MM-DD)")),
                            ("path:projects", loc.tr("help.syntax.path", "Match substring in full path")),
                            ("file: / dir:", loc.tr("help.syntax.file_dir", "Match files only / folders only")),
                            ("fuzzy:query", loc.tr("help.syntax.fuzzy", "Fuzzy match (or toggle Fuzzy pill)")),
                            ("regex:^lib_.*\\.rs$", loc.tr("help.syntax.regex", "Regular expression match")),
                            ("ww:main  case:README", loc.tr("help.syntax.ww_case", "Inline whole-word / case-sensitive term")),
                            ("content:\"TODO\"", loc.tr("help.syntax.content", "Search UTF-8 / UTF-16 file contents (<= 32 MB, skips cloud files)")),
                            ("width:>=1920 height:1080", loc.tr("help.syntax.dims", "Image dimensions (PNG, JPEG, GIF, BMP, WebP)")),
                            ("empty: / childcount:>10", loc.tr("help.syntax.empty_cc", "Empty folders/files or immediate folder child count")),
                            ("depth:<=3 / attrib:h", loc.tr("help.syntax.depth_attrib", "Folder hierarchy depth or hidden/system/dir flags")),
                        ] {
                            ui.label(egui::RichText::new(k).monospace().size(11.5));
                            ui.label(egui::RichText::new(v).size(11.5).color(p.text_secondary));
                            ui.end_row();
                        }
                    });

                ui.add_space(10.0);
                ui.separator();
                ui.add_space(6.0);
                ui.label(
                    egui::RichText::new(loc.tr("help.about_title", "About & License"))
                        .strong()
                        .size(13.0),
                );
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new(format!(
                        "Anything v{} ({}) — GNU GPLv3",
                        env!("CARGO_PKG_VERSION"),
                        APP_ID,
                    ))
                    .size(11.5)
                    .color(p.text_primary),
                );
                ui.label(
                    egui::RichText::new(
                        "Copyright (C) 2026 HrshD1eux <hrshd1eux@proton.me>. All rights reserved. Licensed under GNU GPL v3.0.",
                    )
                    .size(11.0)
                    .color(p.text_muted),
                );
            });
        });
        if !open {
            self.show_help_dialog = false;
        }
    }

    pub(crate) fn render_status_dialog(&mut self, ctx: &egui::Context, loc: &LocaleCatalog) {
        if !self.show_status_dialog {
            return;
        }
        let p = self.pal;
        let mut open = self.show_status_dialog;

        egui::Window::new(loc.tr(
            "dialog.status.title",
            "Index Status & Query Reference",
        ))
        .open(&mut open)
        .collapsible(false)
        .resizable(false)
        .fixed_size(Vec2::new(450.0, 360.0))
        .show(ctx, |ui| {
            if let Some(info) = &self.daemon_status {
                if let Some(err) = &info.error {
                    ui.label(egui::RichText::new(err).color(p.status_err));
                } else {
                    egui::Grid::new("status_grid")
                        .num_columns(2)
                        .spacing([16.0, 5.0])
                        .show(ui, |ui| {
                            ui.label(loc.tr("dialog.status.indexed", "Indexed Objects:"));
                            ui.label(format_thousands(info.total_indexed));
                            ui.end_row();
                            ui.label(loc.tr("dialog.status.volumes", "Volumes:"));
                            ui.label(if info.volumes.is_empty() {
                                "-".into()
                            } else {
                                info.volumes.join(", ")
                            });
                            ui.end_row();
                            ui.label(loc.tr("dialog.status.memory", "Index Memory:"));
                            ui.label(format!("{:.1} MB", info.memory_mb));
                            ui.end_row();
                            ui.label(loc.tr("dialog.status.revision", "Revision:"));
                            ui.label(info.revision.to_string());
                            ui.end_row();
                            ui.label(loc.tr("dialog.status.state", "State:"));
                            ui.label(if info.indexing {
                                loc.tr("dialog.status.scanning", "Scanning")
                            } else {
                                loc.tr("dialog.status.ready", "Ready")
                            });
                            ui.end_row();
                        });
                }
            }
            ui.add_space(10.0);
            ui.separator();
            ui.add_space(6.0);
            egui::Grid::new("syntax_ref")
                .num_columns(2)
                .spacing([14.0, 4.0])
                .show(ui, |ui| {
                    for (k, v) in [
                        ("ext:rs;toml", loc.tr("help.syntax.ext", "Match one or more file extensions")),
                        ("size:>50mb", loc.tr("help.syntax.size", "Size filter (b, kb..eb, pib/eib, bit/kbit..ebit)")),
                        ("dm:today", loc.tr("help.syntax.dm", "Modified date (today, yesterday, thisweek, YYYY-MM-DD)")),
                        ("fuzzy:main", loc.tr("help.syntax.fuzzy", "Fuzzy match (or toggle Fuzzy pill)")),
                        ("content:\"TODO\"", loc.tr("help.syntax.content", "Search UTF-8 / UTF-16 file contents (<= 32 MB, skips cloud files)")),
                        ("regex:^lib", loc.tr("help.syntax.regex", "Regular expression match")),
                        ("Ctrl+D / F2 / Del", loc.tr("help.shortcut.rename_del", "Rename or Batch Rename / Undo rename / Recycle Bin")),
                        ("Ctrl+C / Drag", loc.tr("help.shortcut.copy", "Copy selected file(s) / Copy full path(s)")),
                    ] {
                        ui.label(egui::RichText::new(k).monospace().size(11.5));
                        ui.label(egui::RichText::new(v).size(11.5).color(p.text_secondary));
                        ui.end_row();
                    }
                });
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if ui.button(loc.tr("du.refresh", "Refresh")).clicked() {
                    self.query_daemon_status();
                }
                if ui
                    .button(loc.tr("dialog.status.hide_tray", "Hide to Tray"))
                    .clicked()
                {
                    self.window_visible = false;
                    self.show_status_dialog = false;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
                }
            });
        });
        if !open {
            self.show_status_dialog = false;
        }
    }
}
