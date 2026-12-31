use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use eframe::egui::{self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, Stroke, Vec2};

use crate::config::ThemeKind;

#[derive(Debug, Clone, Copy)]
pub struct ThemePalette {
    pub dark: bool,
    pub bg_chrome: Color32,
    pub bg_surface: Color32,
    pub bg_panel: Color32,
    pub bg_header: Color32,
    pub bg_hover: Color32,
    pub bg_selected: Color32,
    pub bg_pill_track: Color32,
    pub bg_pill_active: Color32,
    pub bg_match_pill: Color32,
    pub bg_bar_track: Color32,
    pub bg_bar_fill: Color32,
    pub border_subtle: Color32,
    pub border_input: Color32,
    pub accent_blue: Color32,
    pub accent_blue_dark: Color32,
    pub text_primary: Color32,
    pub text_secondary: Color32,
    pub text_muted: Color32,
    pub status_ok: Color32,
    pub status_warn: Color32,
    pub status_err: Color32,
}

impl ThemePalette {
    pub fn for_kind(kind: ThemeKind) -> Self {
        match kind {
            ThemeKind::Light => Self {
                dark: false,
                bg_chrome: Color32::from_rgb(245, 246, 248),
                bg_surface: Color32::from_rgb(255, 255, 255),
                bg_panel: Color32::from_rgb(249, 250, 251),
                bg_header: Color32::from_rgb(248, 250, 252),
                bg_hover: Color32::from_rgb(241, 245, 249),
                bg_selected: Color32::from_rgb(229, 241, 251),
                bg_pill_track: Color32::from_rgb(233, 236, 240),
                bg_pill_active: Color32::from_rgb(232, 242, 252),
                bg_match_pill: Color32::from_rgb(195, 223, 255),
                bg_bar_track: Color32::from_rgb(238, 242, 246),
                bg_bar_fill: Color32::from_rgb(59, 130, 246),
                border_subtle: Color32::from_rgb(226, 232, 240),
                border_input: Color32::from_rgb(203, 213, 225),
                accent_blue: Color32::from_rgb(0, 103, 192),
                accent_blue_dark: Color32::from_rgb(0, 78, 146),
                text_primary: Color32::from_rgb(15, 23, 42),
                text_secondary: Color32::from_rgb(71, 85, 105),
                text_muted: Color32::from_rgb(100, 116, 139),
                status_ok: Color32::from_rgb(22, 163, 74),
                status_warn: Color32::from_rgb(217, 119, 6),
                status_err: Color32::from_rgb(220, 38, 38),
            },
            ThemeKind::Dark => Self {
                dark: true,
                bg_chrome: Color32::from_rgb(24, 24, 27),
                bg_surface: Color32::from_rgb(17, 17, 20),
                bg_panel: Color32::from_rgb(22, 23, 27),
                bg_header: Color32::from_rgb(28, 29, 34),
                bg_hover: Color32::from_rgb(35, 38, 46),
                bg_selected: Color32::from_rgb(28, 52, 84),
                bg_pill_track: Color32::from_rgb(36, 37, 42),
                bg_pill_active: Color32::from_rgb(25, 55, 92),
                bg_match_pill: Color32::from_rgb(39, 79, 131),
                bg_bar_track: Color32::from_rgb(39, 39, 46),
                bg_bar_fill: Color32::from_rgb(56, 189, 248),
                border_subtle: Color32::from_rgb(45, 47, 56),
                border_input: Color32::from_rgb(63, 66, 78),
                accent_blue: Color32::from_rgb(56, 189, 248),
                accent_blue_dark: Color32::from_rgb(14, 165, 233),
                text_primary: Color32::from_rgb(241, 245, 249),
                text_secondary: Color32::from_rgb(179, 189, 204),
                text_muted: Color32::from_rgb(118, 128, 144),
                status_ok: Color32::from_rgb(34, 197, 94),
                status_warn: Color32::from_rgb(245, 158, 11),
                status_err: Color32::from_rgb(239, 68, 68),
            },
            ThemeKind::Classic => Self {
                dark: false,
                bg_chrome: Color32::from_rgb(240, 240, 240),
                bg_surface: Color32::from_rgb(255, 255, 255),
                bg_panel: Color32::from_rgb(247, 247, 247),
                bg_header: Color32::from_rgb(244, 244, 244),
                bg_hover: Color32::from_rgb(229, 243, 255),
                bg_selected: Color32::from_rgb(204, 232, 255),
                bg_pill_track: Color32::from_rgb(225, 225, 225),
                bg_pill_active: Color32::from_rgb(204, 232, 255),
                bg_match_pill: Color32::from_rgb(188, 221, 255),
                bg_bar_track: Color32::from_rgb(230, 230, 230),
                bg_bar_fill: Color32::from_rgb(0, 120, 215),
                border_subtle: Color32::from_rgb(217, 217, 217),
                border_input: Color32::from_rgb(173, 173, 173),
                accent_blue: Color32::from_rgb(0, 120, 215),
                accent_blue_dark: Color32::from_rgb(0, 90, 158),
                text_primary: Color32::from_rgb(10, 10, 10),
                text_secondary: Color32::from_rgb(68, 68, 68),
                text_muted: Color32::from_rgb(112, 112, 112),
                status_ok: Color32::from_rgb(16, 124, 16),
                status_warn: Color32::from_rgb(194, 109, 0),
                status_err: Color32::from_rgb(196, 43, 28),
            },
        }
    }
}

pub const ICON_FOLDER_FILL: Color32 = Color32::from_rgb(248, 197, 71);
pub const ICON_FOLDER_STROKE: Color32 = Color32::from_rgb(202, 138, 4);

fn register_font(
    fonts: &mut FontDefinitions,
    name: &str,
    path: &str,
    proportional: bool,
    make_primary: bool,
    monospace: bool,
) -> bool {
    let Ok(bytes) = std::fs::read(path) else {
        return false;
    };
    fonts
        .font_data
        .insert(name.into(), Arc::new(FontData::from_owned(bytes)));
    if proportional {
        let list = fonts.families.entry(FontFamily::Proportional).or_default();
        if make_primary {
            list.insert(0, name.into());
        } else {
            list.push(name.into());
        }
    }
    if monospace {
        let list = fonts.families.entry(FontFamily::Monospace).or_default();
        if make_primary && !proportional {
            list.insert(0, name.into());
        } else {
            list.push(name.into());
        }
    }
    true
}

#[cfg_attr(windows, allow(dead_code))]
fn register_first(
    fonts: &mut FontDefinitions,
    name: &str,
    paths: &[&str],
    proportional: bool,
    make_primary: bool,
    monospace: bool,
) {
    for path in paths {
        if register_font(fonts, name, path, proportional, make_primary, monospace) {
            break;
        }
    }
}

static FONT_STATE: Mutex<Option<FontDefinitions>> = Mutex::new(None);
static CJK_LOADED: AtomicBool = AtomicBool::new(false);
static INDIC_LOADED: AtomicBool = AtomicBool::new(false);

pub fn install_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();

    // Load only compact core/Latin/Arabic/Persian fonts (~2.2 MB on Windows) so startup RAM stays tiny;
    // heavy CJK/Indic font collections (~45 MB) load lazily on demand only when needed.
    #[cfg(windows)]
    {
        register_font(&mut fonts, "segoe", r"C:\Windows\Fonts\segoeui.ttf", true, true, false);
        register_font(&mut fonts, "arabic_tahoma", r"C:\Windows\Fonts\tahoma.ttf", true, false, true);
        register_font(&mut fonts, "consolas", r"C:\Windows\Fonts\consola.ttf", false, true, true);
        if let Some(mono) = fonts.families.get_mut(&FontFamily::Monospace) {
            if let Some(pos) = mono.iter().position(|n| n == "consolas") {
                let c = mono.remove(pos);
                mono.insert(0, c);
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        register_font(&mut fonts, "sf_sys", "/System/Library/Fonts/SFNS.ttf", true, true, false);
        register_first(
            &mut fonts,
            "arabic_tahoma",
            &[
                "/System/Library/Fonts/Supplemental/Tahoma.ttf",
                "/System/Library/Fonts/Supplemental/Arial.ttf",
                "/Library/Fonts/Arial.ttf",
            ],
            true,
            false,
            true,
        );
        register_font(&mut fonts, "arabic_geeza", "/System/Library/Fonts/GeezaPro.ttc", true, false, true);
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        register_first(
            &mut fonts,
            "noto_sans",
            &[
                "/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf",
                "/usr/share/fonts/noto/NotoSans-Regular.ttf",
            ],
            true,
            false,
            false,
        );
        register_first(
            &mut fonts,
            "vazirmatn",
            &[
                "/usr/share/fonts/truetype/vazirmatn/Vazirmatn-Regular.ttf",
                "/usr/share/fonts/vazirmatn/Vazirmatn-Regular.ttf",
            ],
            true,
            false,
            true,
        );
        register_first(
            &mut fonts,
            "noto_arabic",
            &[
                "/usr/share/fonts/truetype/noto/NotoSansArabic-Regular.ttf",
                "/usr/share/fonts/noto/NotoSansArabic-Regular.ttf",
                "/usr/share/fonts/truetype/noto/NotoNaskhArabic-Regular.ttf",
                "/usr/share/fonts/noto/NotoNaskhArabic-Regular.ttf",
                "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
                "/usr/share/fonts/TTF/DejaVuSans.ttf",
                "/usr/share/fonts/truetype/freefont/FreeSans.ttf",
            ],
            true,
            false,
            true,
        );
    }

    *FONT_STATE.lock().unwrap() = Some(fonts.clone());
    ctx.set_fonts(fonts);
}

#[inline]
fn is_cjk_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{3040}'..='\u{30FF}'
            | '\u{3130}'..='\u{318F}'
            | '\u{3400}'..='\u{4DBF}'
            | '\u{4E00}'..='\u{9FFF}'
            | '\u{AC00}'..='\u{D7AF}'
            | '\u{F900}'..='\u{FAFF}'
    )
}

#[inline]
fn is_indic_char(ch: char) -> bool {
    matches!(ch, '\u{0900}'..='\u{0DFF}')
}

fn load_cjk_fonts(ctx: &egui::Context) {
    if CJK_LOADED.swap(true, Ordering::AcqRel) {
        return;
    }
    let mut guard = FONT_STATE.lock().unwrap();
    let Some(fonts) = guard.as_mut() else {
        return;
    };
    let mut added = false;
    #[cfg(windows)]
    {
        added |= register_font(fonts, "cjk_zh", r"C:\Windows\Fonts\msyh.ttc", true, false, true);
        added |= register_font(fonts, "cjk_ja", r"C:\Windows\Fonts\YuGothR.ttc", true, false, false);
        added |= register_font(fonts, "cjk_ko", r"C:\Windows\Fonts\malgun.ttf", true, false, false);
    }
    #[cfg(target_os = "macos")]
    {
        added |= register_font(fonts, "cjk_zh", "/System/Library/Fonts/PingFang.ttc", true, false, true);
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        added |= register_first_ret(
            fonts,
            "noto_cjk",
            &[
                "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
                "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
            ],
            true,
            false,
            true,
        );
    }
    if added {
        ctx.set_fonts(fonts.clone());
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
fn register_first_ret(
    fonts: &mut FontDefinitions,
    name: &str,
    paths: &[&str],
    proportional: bool,
    make_primary: bool,
    monospace: bool,
) -> bool {
    for path in paths {
        if register_font(fonts, name, path, proportional, make_primary, monospace) {
            return true;
        }
    }
    false
}

fn load_indic_fonts(ctx: &egui::Context) {
    if INDIC_LOADED.swap(true, Ordering::AcqRel) {
        return;
    }
    let mut guard = FONT_STATE.lock().unwrap();
    let Some(fonts) = guard.as_mut() else {
        return;
    };
    #[cfg(windows)]
    let added = register_font(fonts, "indic", r"C:\Windows\Fonts\Nirmala.ttf", true, false, false);
    #[cfg(not(windows))]
    let added = false;
    if added {
        ctx.set_fonts(fonts.clone());
    }
}

/// Lazily loads heavy system CJK/Indic font packs only when non-ASCII glyphs are actually displayed.
#[inline]
pub fn ensure_script_fonts_for_text(ctx: &egui::Context, text: &str) {
    if text.is_ascii() {
        return;
    }
    if CJK_LOADED.load(Ordering::Relaxed) && INDIC_LOADED.load(Ordering::Relaxed) {
        return;
    }
    let need_cjk = !CJK_LOADED.load(Ordering::Relaxed) && text.chars().any(is_cjk_char);
    let need_indic = !INDIC_LOADED.load(Ordering::Relaxed) && text.chars().any(is_indic_char);
    if need_cjk {
        load_cjk_fonts(ctx);
    }
    if need_indic {
        load_indic_fonts(ctx);
    }
}

pub fn ensure_script_fonts_for_locale(ctx: &egui::Context, code: &str) {
    let lc = code.to_ascii_lowercase();
    if lc.starts_with("zh") || lc.starts_with("ja") || lc.starts_with("ko") {
        load_cjk_fonts(ctx);
    } else if lc.starts_with("hi") {
        load_indic_fonts(ctx);
    }
}

/// Hot-swaps the active `egui::Visuals` palette at runtime with zero restart required.
pub fn apply_theme(ctx: &egui::Context, kind: ThemeKind) -> ThemePalette {
    let p = ThemePalette::for_kind(kind);
    // Keep menu popups in the same theme as the toolbar, even when the OS theme differs.
    let theme = if p.dark { egui::Theme::Dark } else { egui::Theme::Light };
    ctx.set_theme(theme);
    let mut style = (*ctx.style_of(theme)).clone();
    let mut v = if p.dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };

    v.window_fill = p.bg_surface;
    v.panel_fill = p.bg_chrome;
    v.extreme_bg_color = p.bg_surface;
    v.faint_bg_color = p.bg_panel;
    v.code_bg_color = p.bg_panel;

    v.window_stroke = Stroke::new(1.0, p.border_input);
    v.window_corner_radius = CornerRadius::same(8);

    v.selection.bg_fill = p.bg_selected;
    v.selection.stroke = Stroke::new(1.0, p.accent_blue);

    v.widgets.noninteractive.bg_fill = p.bg_chrome;
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, p.border_subtle);
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0, p.text_primary);
    v.widgets.noninteractive.corner_radius = CornerRadius::same(4);

    v.widgets.inactive.bg_fill = p.bg_surface;
    v.widgets.inactive.weak_bg_fill = p.bg_surface;
    v.widgets.inactive.bg_stroke = Stroke::new(1.0, p.border_input);
    v.widgets.inactive.fg_stroke = Stroke::new(1.0, p.text_primary);
    v.widgets.inactive.corner_radius = CornerRadius::same(6);

    v.widgets.hovered.bg_fill = p.bg_hover;
    v.widgets.hovered.weak_bg_fill = p.bg_hover;
    v.widgets.hovered.bg_stroke = Stroke::new(1.0, p.accent_blue);
    v.widgets.hovered.fg_stroke = Stroke::new(1.0, p.text_primary);
    v.widgets.hovered.corner_radius = CornerRadius::same(6);

    v.widgets.active.bg_fill = p.bg_selected;
    v.widgets.active.weak_bg_fill = p.bg_selected;
    v.widgets.active.bg_stroke = Stroke::new(1.0, p.accent_blue_dark);
    v.widgets.active.fg_stroke = Stroke::new(1.0, p.text_primary);
    v.widgets.active.corner_radius = CornerRadius::same(6);

    style.visuals = v;
    style.spacing.item_spacing = Vec2::new(8.0, 5.0);
    style.spacing.button_padding = Vec2::new(10.0, 5.0);
    style.spacing.scroll = egui::style::ScrollStyle {
        bar_width: 9.0,
        ..Default::default()
    };

    ctx.set_style_of(theme, style);
    p
}

#[inline]
pub fn row_layout(rtl: bool) -> egui::Layout {
    if rtl {
        egui::Layout::right_to_left(egui::Align::Center)
    } else {
        egui::Layout::left_to_right(egui::Align::Center)
    }
}
