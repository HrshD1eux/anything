use eframe::egui::{self, Align2, Color32, CornerRadius, FontId, Pos2, Rect, Stroke, Vec2};

use crate::theme::{ICON_FOLDER_FILL, ICON_FOLDER_STROKE};

/// Generates a crisp 32x32 RGBA Anything window/taskbar icon.
pub fn app_icon_data() -> egui::IconData {
    let size = 32usize;
    let mut rgba = vec![0u8; size * size * 4];

    for y in 0..size {
        for x in 0..size {
            let fx = x as f32 + 0.5;
            let fy = y as f32 + 0.5;
            let idx = (y * size + x) * 4;

            let pad = 2.0f32;
            let rad = 7.0f32;
            let dx = (fx - 16.0).abs() - (16.0 - pad - rad);
            let dy = (fy - 16.0).abs() - (16.0 - pad - rad);
            let dist = dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - rad;

            if dist <= 0.6 {
                let alpha = (0.6 - dist).clamp(0.0, 1.0);
                let t = y as f32 / (size as f32);
                let mut r = 0.0;
                let mut g = 120.0 * (1.0 - t) + 82.0 * t;
                let mut b = 212.0 * (1.0 - t) + 155.0 * t;

                let cx = fx - 13.8;
                let cy = fy - 13.8;
                let ring_d = (cx.hypot(cy) - 5.6).abs();
                let hx = fx - 18.0;
                let hy = fy - 18.0;
                let proj = ((hx + hy) * 0.5).clamp(0.0, 5.6);
                let handle_d = (hx - proj).hypot(hy - proj);

                let glyph_d = ring_d.min(handle_d);
                if glyph_d < 1.5 {
                    let w = (1.5 - glyph_d).clamp(0.0, 1.0);
                    r = r * (1.0 - w) + 255.0 * w;
                    g = g * (1.0 - w) + 255.0 * w;
                    b = b * (1.0 - w) + 255.0 * w;
                }

                rgba[idx] = r as u8;
                rgba[idx + 1] = g as u8;
                rgba[idx + 2] = b as u8;
                rgba[idx + 3] = (alpha * 255.0) as u8;
            }
        }
    }

    egui::IconData {
        rgba,
        width: size as u32,
        height: size as u32,
    }
}

#[derive(Clone, Copy)]
enum FileBadgeKind {
    CorelDraw,
    Word,
    Excel,
    PowerPoint,
    Pdf,
    Photoshop,
    Illustrator,
    Code,
    Image,
    Video,
    Audio,
    Archive,
    Executable,
    PlainText,
}

fn classify_file(name: &str) -> FileBadgeKind {
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "cdr" | "cdt" | "cmx" | "cdx" => FileBadgeKind::CorelDraw,
        "doc" | "docx" | "docm" | "rtf" | "odt" => FileBadgeKind::Word,
        "xls" | "xlsx" | "xlsm" | "csv" | "ods" => FileBadgeKind::Excel,
        "ppt" | "pptx" | "ppsx" | "odp" => FileBadgeKind::PowerPoint,
        "pdf" => FileBadgeKind::Pdf,
        "psd" | "psb" => FileBadgeKind::Photoshop,
        "ai" | "eps" => FileBadgeKind::Illustrator,
        "rs" | "py" | "ts" | "tsx" | "js" | "jsx" | "c" | "cpp" | "h" | "hpp" | "go" | "cs"
        | "java" | "toml" | "json" | "yaml" | "yml" | "sql" | "html" | "css" | "xml" => {
            FileBadgeKind::Code
        }
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "svg" | "bmp" | "ico" | "tiff" | "tif"
        | "heic" => FileBadgeKind::Image,
        "mp4" | "mkv" | "avi" | "mov" | "webm" | "wmv" | "flv" | "m4v" => FileBadgeKind::Video,
        "mp3" | "wav" | "flac" | "aac" | "ogg" | "m4a" | "opus" | "wma" => FileBadgeKind::Audio,
        "zip" | "7z" | "rar" | "tar" | "gz" | "xz" | "zst" | "bz2" => FileBadgeKind::Archive,
        "exe" | "msi" | "bat" | "cmd" | "ps1" | "dll" => FileBadgeKind::Executable,
        _ => FileBadgeKind::PlainText,
    }
}

/// Draws a crisp 18x18 Fluent folder or branded file-type vector icon (CorelDRAW, Word, PDF,
/// Excel, PowerPoint, Code, Image, Video, Audio, Archive, Executable).
pub fn paint_typed_entry_icon(ui: &mut egui::Ui, name: &str, is_dir: bool) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(18.0, 18.0), egui::Sense::hover());
    let p = ui.painter();
    let r = rect.shrink(1.0);

    if is_dir {
        let tab = Rect::from_min_max(
            Pos2::new(r.left(), r.top() + 1.5),
            Pos2::new(r.left() + r.width() * 0.48, r.top() + 5.0),
        );
        p.rect_filled(tab, CornerRadius::same(1), ICON_FOLDER_STROKE);

        let body = Rect::from_min_max(
            Pos2::new(r.left(), r.top() + 3.5),
            Pos2::new(r.right(), r.bottom() - 1.5),
        );
        p.rect_filled(body, CornerRadius::same(2), ICON_FOLDER_FILL);
        p.rect_stroke(
            body,
            CornerRadius::same(2),
            Stroke::new(1.0, ICON_FOLDER_STROKE),
            egui::StrokeKind::Inside,
        );
        return;
    }

    let kind = classify_file(name);
    match kind {
        FileBadgeKind::CorelDraw => {
            paint_badge_card(p, r, Color32::from_rgb(22, 163, 74), "CDR", 6.2);
        }
        FileBadgeKind::Word => {
            paint_badge_card(p, r, Color32::from_rgb(29, 78, 216), "W", 9.0);
        }
        FileBadgeKind::Excel => {
            paint_badge_card(p, r, Color32::from_rgb(21, 128, 61), "X", 9.0);
        }
        FileBadgeKind::PowerPoint => {
            paint_badge_card(p, r, Color32::from_rgb(234, 88, 12), "P", 9.0);
        }
        FileBadgeKind::Pdf => {
            paint_badge_card(p, r, Color32::from_rgb(220, 38, 38), "PDF", 6.0);
        }
        FileBadgeKind::Photoshop => {
            paint_badge_card(p, r, Color32::from_rgb(2, 132, 199), "Ps", 8.0);
        }
        FileBadgeKind::Illustrator => {
            paint_badge_card(p, r, Color32::from_rgb(180, 83, 9), "Ai", 8.0);
        }
        FileBadgeKind::Code => {
            paint_badge_card(p, r, Color32::from_rgb(37, 99, 235), "</>", 6.5);
        }
        FileBadgeKind::Image => {
            let box_r = Rect::from_min_max(
                Pos2::new(r.left() + 1.0, r.top() + 1.0),
                Pos2::new(r.right() - 1.0, r.bottom() - 1.0),
            );
            p.rect_filled(box_r, CornerRadius::same(3), Color32::from_rgb(13, 148, 136));
            // Simple crisp mountain + sun silhouette
            p.circle_filled(
                Pos2::new(box_r.left() + 4.5, box_r.top() + 4.5),
                1.6,
                Color32::from_rgb(254, 240, 138),
            );
            p.add(egui::Shape::convex_polygon(
                vec![
                    Pos2::new(box_r.left() + 2.0, box_r.bottom() - 2.0),
                    Pos2::new(box_r.center().x - 0.5, box_r.center().y),
                    Pos2::new(box_r.right() - 2.0, box_r.bottom() - 2.0),
                ],
                Color32::from_rgba_unmultiplied(255, 255, 255, 220),
                Stroke::NONE,
            ));
        }
        FileBadgeKind::Video => {
            let box_r = Rect::from_min_max(
                Pos2::new(r.left() + 1.0, r.top() + 1.0),
                Pos2::new(r.right() - 1.0, r.bottom() - 1.0),
            );
            p.rect_filled(box_r, CornerRadius::same(3), Color32::from_rgb(147, 51, 234));
            let c = box_r.center();
            p.add(egui::Shape::convex_polygon(
                vec![
                    Pos2::new(c.x - 2.2, c.y - 3.5),
                    Pos2::new(c.x + 3.5, c.y),
                    Pos2::new(c.x - 2.2, c.y + 3.5),
                ],
                Color32::WHITE,
                Stroke::NONE,
            ));
        }
        FileBadgeKind::Audio => {
            paint_badge_card(p, r, Color32::from_rgb(124, 58, 237), "MP3", 5.8);
        }
        FileBadgeKind::Archive => {
            paint_badge_card(p, r, Color32::from_rgb(217, 119, 6), "ZIP", 6.2);
        }
        FileBadgeKind::Executable => {
            let box_r = Rect::from_min_max(
                Pos2::new(r.left() + 1.0, r.top() + 1.5),
                Pos2::new(r.right() - 1.0, r.bottom() - 1.5),
            );
            p.rect_filled(box_r, CornerRadius::same(2), Color32::from_rgb(51, 65, 85));
            let bar = Rect::from_min_max(
                Pos2::new(box_r.left() + 1.0, box_r.top() + 1.0),
                Pos2::new(box_r.right() - 1.0, box_r.top() + 4.0),
            );
            p.rect_filled(bar, CornerRadius::same(1), Color32::from_rgb(96, 165, 250));
        }
        FileBadgeKind::PlainText => {
            let page = Rect::from_min_max(
                Pos2::new(r.left() + 2.0, r.top() + 0.5),
                Pos2::new(r.right() - 2.0, r.bottom() - 0.5),
            );
            p.rect_filled(page, CornerRadius::same(2), Color32::WHITE);
            p.rect_stroke(
                page,
                CornerRadius::same(2),
                Stroke::new(1.0_f32, Color32::from_rgb(148, 163, 184)),
                egui::StrokeKind::Inside,
            );
            for dy in [4.5_f32, 7.5_f32, 10.5_f32] {
                p.line_segment(
                    [
                        Pos2::new(page.left() + 2.5, page.top() + dy),
                        Pos2::new(page.right() - 2.5, page.top() + dy),
                    ],
                    Stroke::new(1.0_f32, Color32::from_rgb(165, 175, 188)),
                );
            }
        }
    }
}

fn paint_badge_card(
    p: &egui::Painter,
    r: Rect,
    bg: Color32,
    label: &str,
    font_size: f32,
) {
    let box_r = Rect::from_min_max(
        Pos2::new(r.left() + 0.5, r.top() + 0.5),
        Pos2::new(r.right() - 0.5, r.bottom() - 0.5),
    );
    p.rect_filled(box_r, CornerRadius::same(3), bg);
    p.text(
        box_r.center(),
        Align2::CENTER_CENTER,
        label,
        FontId::proportional(font_size),
        Color32::WHITE,
    );
}

pub fn paint_search_icon(ui: &mut egui::Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(15.0, 15.0), egui::Sense::hover());
    let p = ui.painter();
    let center = Pos2::new(rect.left() + 6.0, rect.top() + 6.0);
    p.circle_stroke(center, 4.5, Stroke::new(1.5, color));
    p.line_segment(
        [
            Pos2::new(center.x + 3.2, center.y + 3.2),
            Pos2::new(rect.right() - 1.5, rect.bottom() - 1.5),
        ],
        Stroke::new(1.6, color),
    );
}

pub fn paint_sort_chevron(ui: &mut egui::Ui, asc: bool, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(10.0, 10.0), egui::Sense::hover());
    let cx = rect.center().x;
    let cy = rect.center().y;
    let pts = if asc {
        vec![
            Pos2::new(cx - 3.5, cy + 1.5),
            Pos2::new(cx, cy - 2.0),
            Pos2::new(cx + 3.5, cy + 1.5),
        ]
    } else {
        vec![
            Pos2::new(cx - 3.5, cy - 1.5),
            Pos2::new(cx, cy + 2.0),
            Pos2::new(cx + 3.5, cy - 1.5),
        ]
    };
    ui.painter().add(egui::Shape::line(pts, Stroke::new(1.4, color)));
}

pub fn paint_status_dot(ui: &mut egui::Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(10.0, 10.0), egui::Sense::hover());
    ui.painter().circle_filled(rect.center(), 4.0, color);
}
