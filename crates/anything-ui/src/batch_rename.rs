use eframe::egui::{self, Vec2};
use regex::RegexBuilder;

use crate::i18n::LocaleCatalog;
use crate::{shell, toggle_pill, SearchApp};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RenameCaseMode {
    Keep,
    Lower,
    Upper,
}

#[derive(Clone)]
pub(crate) struct BatchRenameState {
    /// `(full_path, original_name)` pairs.
    pub(crate) items: Vec<(String, String)>,
    pub(crate) find: String,
    pub(crate) replace: String,
    pub(crate) use_regex: bool,
    pub(crate) prefix: String,
    pub(crate) suffix: String,
    pub(crate) counter_start: u32,
    pub(crate) counter_pad: usize,
    pub(crate) case_mode: RenameCaseMode,
}

impl SearchApp {
    pub(crate) fn render_batch_rename_dialog(
        &mut self,
        ctx: &egui::Context,
        loc: &LocaleCatalog,
    ) {
        let p = self.pal;
        let Some(mut batch) = self.batch_rename.take() else {
            return;
        };
        let mut close = false;
        let mut commit = false;
        let preview_names = compute_batch_rename_preview(&batch);
        let mut open = true;

        egui::Window::new(loc.tr_fmt(
            "dialog.batch_rename.title",
            "Batch Rename ({count} items)",
            &[("count", &batch.items.len().to_string())],
        ))
        .open(&mut open)
        .collapsible(false)
        .resizable(true)
        .default_size(Vec2::new(620.0, 420.0))
        .show(ctx, |ui| {
            egui::Grid::new("batch_rename_grid")
                .num_columns(4)
                .spacing([8.0, 6.0])
                .show(ui, |ui| {
                    let body_font = egui::TextStyle::Body.resolve(ui.style());
                    ui.label(loc.tr("dialog.batch_rename.find", "Find:"));
                    crate::bidi_shaper::show_bidi_singleline_edit(
                        ui,
                        &mut batch.find,
                        body_font.clone(),
                        p.text_primary,
                        170.0,
                        true,
                        None,
                    );
                    ui.label(loc.tr("dialog.batch_rename.replace", "Replace:"));
                    crate::bidi_shaper::show_bidi_singleline_edit(
                        ui,
                        &mut batch.replace,
                        body_font.clone(),
                        p.text_primary,
                        170.0,
                        true,
                        None,
                    );
                    ui.end_row();

                    ui.label(loc.tr("dialog.batch_rename.prefix", "Prefix:"));
                    crate::bidi_shaper::show_bidi_singleline_edit(
                        ui,
                        &mut batch.prefix,
                        body_font.clone(),
                        p.text_primary,
                        170.0,
                        true,
                        None,
                    );
                    ui.label(loc.tr(
                        "dialog.batch_rename.suffix",
                        "Suffix (before ext):",
                    ));
                    crate::bidi_shaper::show_bidi_singleline_edit(
                        ui,
                        &mut batch.suffix,
                        body_font,
                        p.text_primary,
                        170.0,
                        true,
                        None,
                    );
                    ui.end_row();
                });
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.checkbox(
                    &mut batch.use_regex,
                    loc.tr("dialog.batch_rename.regex", "Use regex"),
                );
                ui.separator();
                ui.label(loc.tr("dialog.batch_rename.case", "Case:"));
                for (mode, lbl) in [
                    (
                        RenameCaseMode::Keep,
                        loc.tr("dialog.batch_rename.case_keep", "Keep"),
                    ),
                    (
                        RenameCaseMode::Lower,
                        loc.tr("dialog.batch_rename.case_lower", "lower"),
                    ),
                    (
                        RenameCaseMode::Upper,
                        loc.tr("dialog.batch_rename.case_upper", "UPPER"),
                    ),
                ] {
                    let active = batch.case_mode == mode;
                    if ui.add(toggle_pill(lbl, active, p)).clicked() {
                        batch.case_mode = mode;
                    }
                }
                ui.separator();
                ui.label(loc.tr("dialog.batch_rename.start", "{n} start:"));
                ui.add(egui::DragValue::new(&mut batch.counter_start).range(0..=999_999));
                ui.label(loc.tr("dialog.batch_rename.pad", "pad:"));
                ui.add(egui::DragValue::new(&mut batch.counter_pad).range(1..=6));
            });
            ui.label(
                egui::RichText::new(loc.tr(
                    "dialog.batch_rename.tip",
                    "Tip: use {n} in Replace/Prefix/Suffix for sequential numbering (e.g. photo_{n}).",
                ))
                .size(11.5)
                .color(p.text_muted),
            );
            ui.separator();
            egui::ScrollArea::vertical().max_height(210.0).show(ui, |ui| {
                egui::Grid::new("batch_rename_preview")
                    .num_columns(2)
                    .spacing([18.0, 4.0])
                    .show(ui, |ui| {
                        ui.label(
                            egui::RichText::new(loc.tr(
                                "dialog.batch_rename.col_current",
                                "Current Name",
                            ))
                            .strong()
                            .size(11.5),
                        );
                        ui.label(
                            egui::RichText::new(loc.tr(
                                "dialog.batch_rename.col_new",
                                "New Name",
                            ))
                            .strong()
                            .size(11.5),
                        );
                        ui.end_row();
                        for ((_, old_name), new_name) in batch.items.iter().zip(preview_names.iter())
                        {
                            ui.label(
                                egui::RichText::new(
                                    crate::bidi_shaper::format_bidi_path(old_name).as_ref(),
                                )
                                .size(11.5)
                                .color(p.text_secondary),
                            );
                            let changed = old_name != new_name;
                            ui.label(
                                egui::RichText::new(
                                    crate::bidi_shaper::format_bidi_path(new_name).as_ref(),
                                )
                                .size(11.5)
                                .color(if changed { p.accent_blue } else { p.text_muted }),
                            );
                            ui.end_row();
                        }
                    });
            });
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui
                    .button(loc.tr("dialog.batch_rename.apply", "Apply Batch Rename"))
                    .clicked()
                {
                    commit = true;
                }
                if ui.button(loc.tr("dialog.common.cancel", "Cancel")).clicked() {
                    close = true;
                }
            });
        });

        if commit {
            let mut undo_ops = Vec::new();
            let mut renamed = 0usize;
            let mut failed = 0usize;
            for ((old_full, old_name), new_name) in batch.items.iter().zip(preview_names.into_iter())
            {
                if old_name == &new_name {
                    continue;
                }
                match shell::rename_item(old_full, &new_name) {
                    Ok(new_full) => {
                        renamed += 1;
                        undo_ops.push((new_full, old_name.clone()));
                    }
                    Err(_) => failed += 1,
                }
            }
            if !undo_ops.is_empty() {
                self.rename_undo_stack.push(undo_ops);
            }
            if failed == 0 {
                self.set_toast(loc.tr_fmt(
                    "toast.batch_renamed",
                    "Batch renamed {count} item(s) (Ctrl+Z to undo)",
                    &[("count", &renamed.to_string())],
                ));
            } else {
                self.set_toast(loc.tr_fmt(
                    "toast.batch_renamed_partial",
                    "Batch renamed {done} item(s), {failed} failed",
                    &[
                        ("done", &renamed.to_string()),
                        ("failed", &failed.to_string()),
                    ],
                ));
            }
            self.dispatch_fetch(self.cached_offset);
        } else if !close && open {
            self.batch_rename = Some(batch);
        }
    }
}

pub(crate) fn compute_batch_rename_preview(batch: &BatchRenameState) -> Vec<String> {
    let re = if batch.use_regex && !batch.find.is_empty() {
        RegexBuilder::new(&batch.find).build().ok()
    } else {
        None
    };

    batch
        .items
        .iter()
        .enumerate()
        .map(|(i, (_, orig))| {
            let num = format!(
                "{:0width$}",
                batch.counter_start + i as u32,
                width = batch.counter_pad
            );
            let repl = batch.replace.replace("{n}", &num);
            let pref = batch.prefix.replace("{n}", &num);
            let suff = batch.suffix.replace("{n}", &num);

            let mut out = if let Some(ref r) = re {
                r.replace_all(orig, repl.as_str()).into_owned()
            } else if !batch.find.is_empty() {
                orig.replace(&batch.find, &repl)
            } else {
                orig.clone()
            };

            if !pref.is_empty() {
                out = format!("{pref}{out}");
            }
            if !suff.is_empty() {
                if let Some(dot) = out.rfind('.') {
                    if dot > 0 {
                        let (stem, ext) = out.split_at(dot);
                        out = format!("{stem}{suff}{ext}");
                    } else {
                        out.push_str(&suff);
                    }
                } else {
                    out.push_str(&suff);
                }
            }
            match batch.case_mode {
                RenameCaseMode::Keep => out,
                RenameCaseMode::Lower => out.to_lowercase(),
                RenameCaseMode::Upper => out.to_uppercase(),
            }
        })
        .collect()
}
