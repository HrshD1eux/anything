use std::borrow::Cow;
use std::ops::Range;
use eframe::egui::{self, Color32, CornerRadius, FontId, Pos2, Rect, Stroke};
use unicode_bidi::{BidiInfo, Level};

/// Paragraph base direction for visual BiDi layout in `egui`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BaseDirection {
    /// Detect from first strong directional character per UAX #9.
    Auto,
    /// Force Left-to-Right paragraph base (ideal for filesystem paths & filenames).
    Ltr,
    /// Force Right-to-Left paragraph base (ideal for localized RTL UI prose).
    Rtl,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum JoinType {
    /// Right-joining only (joins to preceding character on its visual right, breaks after).
    Right,
    /// Dual-joining (joins on both sides).
    Dual,
    /// Join-causing (Tatweel U+0640, ZWJ U+200D).
    Causing,
    /// Transparent combining mark (does not block joining across itself).
    Transparent,
    /// Non-joining (Latin, digits, spaces, punctuation, ZWNJ).
    NonJoining,
}

#[derive(Clone, Copy)]
struct Forms {
    join: JoinType,
    isolated: char,
    final_form: char,
    initial: Option<char>,
    medial: Option<char>,
}

const fn dual(isolated: char, final_form: char, initial: char, medial: char) -> Forms {
    Forms {
        join: JoinType::Dual,
        isolated,
        final_form,
        initial: Some(initial),
        medial: Some(medial),
    }
}

const fn right(isolated: char, final_form: char) -> Forms {
    Forms {
        join: JoinType::Right,
        isolated,
        final_form,
        initial: None,
        medial: None,
    }
}

fn lookup_forms(ch: char) -> Option<Forms> {
    Some(match ch {
        // Hamza & Alef variants
        '\u{0621}' => return Some(Forms {
            join: JoinType::NonJoining,
            isolated: '\u{FE80}',
            final_form: '\u{FE80}',
            initial: None,
            medial: None,
        }),
        '\u{0622}' => right('\u{FE81}', '\u{FE82}'), // آ
        '\u{0623}' => right('\u{FE83}', '\u{FE84}'), // أ
        '\u{0624}' => right('\u{FE85}', '\u{FE86}'), // ؤ
        '\u{0625}' => right('\u{FE87}', '\u{FE88}'), // إ
        '\u{0626}' => dual('\u{FE89}', '\u{FE8A}', '\u{FE8B}', '\u{FE8C}'), // ئ
        '\u{0627}' => right('\u{FE8D}', '\u{FE8E}'), // ا
        '\u{0671}' => right('\u{FB50}', '\u{FB51}'), // ٱ Alef Wasla
        // Standard Arabic & Persian consonants
        '\u{0628}' => dual('\u{FE8F}', '\u{FE90}', '\u{FE91}', '\u{FE92}'), // ب
        '\u{067E}' => dual('\u{FB56}', '\u{FB57}', '\u{FB58}', '\u{FB59}'), // پ Persian Pe
        '\u{0629}' => right('\u{FE93}', '\u{FE94}'), // ة Teh Marbuta
        '\u{062A}' => dual('\u{FE95}', '\u{FE96}', '\u{FE97}', '\u{FE98}'), // ت
        '\u{062B}' => dual('\u{FE99}', '\u{FE9A}', '\u{FE9B}', '\u{FE9C}'), // ث
        '\u{062C}' => dual('\u{FE9D}', '\u{FE9E}', '\u{FE9F}', '\u{FEA0}'), // ج
        '\u{0686}' => dual('\u{FB7A}', '\u{FB7B}', '\u{FB7C}', '\u{FB7D}'), // چ Persian Che
        '\u{062D}' => dual('\u{FEA1}', '\u{FEA2}', '\u{FEA3}', '\u{FEA4}'), // ح
        '\u{062E}' => dual('\u{FEA5}', '\u{FEA6}', '\u{FEA7}', '\u{FEA8}'), // خ
        '\u{062F}' => right('\u{FEA9}', '\u{FEAA}'), // د
        '\u{0630}' => right('\u{FEAB}', '\u{FEAC}'), // ذ
        '\u{0631}' => right('\u{FEAD}', '\u{FEAE}'), // ر
        '\u{0632}' => right('\u{FEAF}', '\u{FEB0}'), // ز
        '\u{0698}' => right('\u{FB8A}', '\u{FB8B}'), // ژ Persian Zhe
        '\u{0633}' => dual('\u{FEB1}', '\u{FEB2}', '\u{FEB3}', '\u{FEB4}'), // س
        '\u{0634}' => dual('\u{FEB5}', '\u{FEB6}', '\u{FEB7}', '\u{FEB8}'), // ش
        '\u{0635}' => dual('\u{FEB9}', '\u{FEBA}', '\u{FEBB}', '\u{FEBC}'), // ص
        '\u{0636}' => dual('\u{FEBD}', '\u{FEBE}', '\u{FEBF}', '\u{FEC0}'), // ض
        '\u{0637}' => dual('\u{FEC1}', '\u{FEC2}', '\u{FEC3}', '\u{FEC4}'), // ط
        '\u{0638}' => dual('\u{FEC5}', '\u{FEC6}', '\u{FEC7}', '\u{FEC8}'), // ظ
        '\u{0639}' => dual('\u{FEC9}', '\u{FECA}', '\u{FECB}', '\u{FECC}'), // ع
        '\u{063A}' => dual('\u{FECD}', '\u{FECE}', '\u{FECF}', '\u{FED0}'), // غ
        '\u{0641}' => dual('\u{FED1}', '\u{FED2}', '\u{FED3}', '\u{FED4}'), // ف
        '\u{0642}' => dual('\u{FED5}', '\u{FED6}', '\u{FED7}', '\u{FED8}'), // ق
        '\u{0643}' => dual('\u{FED9}', '\u{FEDA}', '\u{FEDB}', '\u{FEDC}'), // ك Arabic Kaf
        '\u{06A9}' => dual('\u{FB8E}', '\u{FB8F}', '\u{FB90}', '\u{FB91}'), // ک Persian Keheh
        '\u{06AF}' => dual('\u{FB92}', '\u{FB93}', '\u{FB94}', '\u{FB95}'), // گ Persian Gaf
        '\u{0644}' => dual('\u{FEDD}', '\u{FEDE}', '\u{FEDF}', '\u{FEE0}'), // ل
        '\u{0645}' => dual('\u{FEE1}', '\u{FEE2}', '\u{FEE3}', '\u{FEE4}'), // م
        '\u{0646}' => dual('\u{FEE5}', '\u{FEE6}', '\u{FEE7}', '\u{FEE8}'), // ن
        '\u{0647}' => dual('\u{FEE9}', '\u{FEEA}', '\u{FEEB}', '\u{FEEC}'), // ه
        '\u{06BE}' => dual('\u{FBAA}', '\u{FBAB}', '\u{FBAC}', '\u{FBAD}'), // ھ Heh Doachashmee
        '\u{06C0}' => right('\u{FBA4}', '\u{FBA5}'), // ۀ Persian Heh with Yeh above
        '\u{0648}' => right('\u{FEED}', '\u{FEEE}'), // و
        '\u{0649}' => right('\u{FEEF}', '\u{FEF0}'), // ى Alef Maksura
        '\u{064A}' => dual('\u{FEF1}', '\u{FEF2}', '\u{FEF3}', '\u{FEF4}'), // ي Arabic Yeh
        '\u{06CC}' => dual('\u{FBFC}', '\u{FBFD}', '\u{FBFE}', '\u{FBFF}'), // ی Persian Farsi Yeh
        _ => return None,
    })
}

fn lam_alef_ligature(alef: char) -> Option<(char, char)> {
    Some(match alef {
        '\u{0622}' => ('\u{FEF5}', '\u{FEF6}'), // ل + آ
        '\u{0623}' => ('\u{FEF7}', '\u{FEF8}'), // ل + أ
        '\u{0625}' => ('\u{FEF9}', '\u{FEFA}'), // ل + إ
        '\u{0627}' => ('\u{FEFB}', '\u{FEFC}'), // ل + ا
        _ => return None,
    })
}

#[inline]
fn is_transparent_mark(ch: char) -> bool {
    matches!(
        ch,
        '\u{0610}'..='\u{061A}'
            | '\u{064B}'..='\u{065F}'
            | '\u{0670}'
            | '\u{06D6}'..='\u{06DC}'
            | '\u{06DF}'..='\u{06E4}'
            | '\u{06E7}'..='\u{06E8}'
            | '\u{06EA}'..='\u{06ED}'
    )
}

#[inline]
fn join_type_of(ch: char) -> JoinType {
    if ch == '\u{0640}' || ch == '\u{200D}' {
        JoinType::Causing
    } else if is_transparent_mark(ch) {
        JoinType::Transparent
    } else if let Some(f) = lookup_forms(ch) {
        f.join
    } else {
        JoinType::NonJoining
    }
}

#[inline]
fn joins_left(j: JoinType) -> bool {
    matches!(j, JoinType::Dual | JoinType::Causing)
}

#[inline]
fn joins_right(j: JoinType) -> bool {
    matches!(j, JoinType::Right | JoinType::Dual | JoinType::Causing)
}

/// Fast check before invoking full contextual shaping + BiDi passes.
#[inline]
pub fn needs_bidi_shaping(text: &str) -> bool {
    if text.is_ascii() {
        return false;
    }
    text.chars().any(|ch| {
        matches!(
            ch,
            '\u{0590}'..='\u{08FF}'
                | '\u{FB1D}'..='\u{FEFC}'
                | '\u{200C}'..='\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2066}'..='\u{2069}'
        )
    })
}

fn bidi_mirror(ch: char) -> char {
    match ch {
        '(' => ')',
        ')' => '(',
        '[' => ']',
        ']' => '[',
        '{' => '}',
        '}' => '{',
        '<' => '>',
        '>' => '<',
        '«' => '»',
        '»' => '«',
        '‹' => '›',
        '›' => '‹',
        _ => ch,
    }
}

struct ShapedChar {
    ch: char,
    highlighted: bool,
    char_start: usize,
    char_end: usize,
}

fn shape_with_spans(text: &str, spans: &[(u16, u16)]) -> Vec<ShapedChar> {
    let raw: Vec<(usize, usize, char)> = text
        .char_indices()
        .map(|(s, ch)| (s, s + ch.len_utf8(), ch))
        .collect();

    let is_hi = |range: Range<usize>| -> bool {
        spans.iter().any(|&(s, e)| {
            let hs = s as usize;
            let he = e as usize;
            hs < he && range.start < he && hs < range.end
        })
    };

    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0usize;
    while i < raw.len() {
        let (start, end, ch) = raw[i];

        // Omit zero-width join controls after they have governed contextual joining.
        if ch == '\u{200C}' || ch == '\u{200D}' {
            i += 1;
            continue;
        }

        // Find previous non-transparent character's joining class.
        let mut prev_join = JoinType::NonJoining;
        let mut p = i;
        while p > 0 {
            p -= 1;
            let jt = join_type_of(raw[p].2);
            if jt != JoinType::Transparent {
                prev_join = jt;
                break;
            }
        }
        let link_prev = joins_left(prev_join);

        // Mandatory Lam-Alef ligature when `ل` is immediately followed by Alef variant.
        if ch == '\u{0644}' && i + 1 < raw.len() {
            if let Some((lig_isol, lig_final)) = lam_alef_ligature(raw[i + 1].2) {
                let alef_end = raw[i + 1].1;
                let shaped = if link_prev { lig_final } else { lig_isol };
                out.push(ShapedChar {
                    ch: shaped,
                    highlighted: is_hi(start..alef_end),
                    char_start: i,
                    char_end: i + 2,
                });
                i += 2;
                continue;
            }
        }

        if let Some(forms) = lookup_forms(ch) {
            // Find next non-transparent character's joining class.
            let mut next_join = JoinType::NonJoining;
            let mut n = i + 1;
            while n < raw.len() {
                let jt = join_type_of(raw[n].2);
                if jt != JoinType::Transparent {
                    next_join = jt;
                    break;
                }
                n += 1;
            }
            let link_next = joins_right(next_join);

            let shaped = match (link_prev, link_next) {
                (true, true) => forms
                    .medial
                    .or(Some(forms.final_form))
                    .unwrap_or(forms.isolated),
                (true, false) => forms.final_form,
                (false, true) => forms.initial.unwrap_or(forms.isolated),
                (false, false) => forms.isolated,
            };
            out.push(ShapedChar {
                ch: shaped,
                highlighted: is_hi(start..end),
                char_start: i,
                char_end: i + 1,
            });
        } else {
            out.push(ShapedChar {
                ch,
                highlighted: is_hi(start..end),
                char_start: i,
                char_end: i + 1,
            });
        }
        i += 1;
    }

    out
}

fn is_directional_isolate_or_mark(ch: char) -> bool {
    matches!(
        ch,
        '\u{200E}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}

fn emit_visual_line(
    line_chars: &[ShapedChar],
    base_dir: BaseDirection,
    emit: &mut impl FnMut(char, bool, usize, usize, bool),
) {
    if line_chars.is_empty() {
        return;
    }

    let mut shaped_str = String::with_capacity(line_chars.len() * 3);
    let mut byte_to_idx = Vec::with_capacity(line_chars.len());
    for (idx, sc) in line_chars.iter().enumerate() {
        byte_to_idx.push((shaped_str.len(), idx));
        shaped_str.push(sc.ch);
    }

    let default_level = match base_dir {
        BaseDirection::Auto => None,
        BaseDirection::Ltr => Some(Level::ltr()),
        BaseDirection::Rtl => Some(Level::rtl()),
    };

    let bidi = BidiInfo::new(&shaped_str, default_level);
    let Some(para) = bidi.paragraphs.first() else {
        for sc in line_chars {
            emit(sc.ch, sc.highlighted, sc.char_start, sc.char_end, false);
        }
        return;
    };

    let (levels, runs) = bidi.visual_runs(para, para.range.clone());
    for run_range in runs {
        if run_range.is_empty() {
            continue;
        }
        let start_pos = byte_to_idx.partition_point(|&(b, _)| b < run_range.start);
        let end_pos = byte_to_idx.partition_point(|&(b, _)| b < run_range.end);
        let slice = &line_chars[start_pos..end_pos];
        let is_rtl = levels
            .get(run_range.start)
            .is_some_and(|lvl| lvl.is_rtl());

        if is_rtl {
            // Keep any trailing transparent combining marks attached to their preceding base char.
            let mut end = slice.len();
            while end > 0 {
                let mut start = end - 1;
                while start > 0 && is_transparent_mark(slice[start].ch) {
                    start -= 1;
                }
                for sc in &slice[start..end] {
                    if !is_directional_isolate_or_mark(sc.ch) {
                        emit(
                            bidi_mirror(sc.ch),
                            sc.highlighted,
                            sc.char_start,
                            sc.char_end,
                            true,
                        );
                    }
                }
                end = start;
            }
        } else {
            for sc in slice {
                if !is_directional_isolate_or_mark(sc.ch) {
                    emit(sc.ch, sc.highlighted, sc.char_start, sc.char_end, false);
                }
            }
        }
    }
}

/// Formats text for display in `egui` (contextual Persian/Arabic shaping + UAX #9 BiDi).
pub fn format_bidi(text: &str, base_dir: BaseDirection) -> Cow<'_, str> {
    if !needs_bidi_shaping(text) {
        return Cow::Borrowed(text);
    }
    let shaped = shape_with_spans(text, &[]);
    let mut out = String::with_capacity(text.len() + 8);
    let mut line_start = 0usize;
    for (idx, sc) in shaped.iter().enumerate() {
        if sc.ch == '\n' {
            emit_visual_line(&shaped[line_start..idx], base_dir, &mut |ch, _, _, _, _| {
                out.push(ch)
            });
            out.push('\n');
            line_start = idx + 1;
        }
    }
    if line_start < shaped.len() {
        emit_visual_line(&shaped[line_start..], base_dir, &mut |ch, _, _, _, _| {
            out.push(ch)
        });
    }
    Cow::Owned(out)
}

/// Convenience formatter for filesystem paths and filenames (forces LTR base level).
#[inline]
pub fn format_bidi_path(text: &str) -> Cow<'_, str> {
    format_bidi(text, BaseDirection::Ltr)
}

/// Convenience formatter for multi-script prose, previews, and hints (Auto base level).
#[inline]
pub fn format_bidi_auto(text: &str) -> Cow<'_, str> {
    format_bidi(text, BaseDirection::Auto)
}

/// Shapes and BiDi-reorders `text` while preserving highlight spans as visual `(run_text, highlighted)` segments.
pub fn format_bidi_highlighted(
    text: &str,
    spans: &[(u16, u16)],
    base_dir: BaseDirection,
) -> Vec<(String, bool)> {
    let shaped = shape_with_spans(text, spans);
    let mut segments: Vec<(String, bool)> = Vec::new();
    let mut push_char = |ch: char, hi: bool, _: usize, _: usize, _: bool| {
        if let Some((last_txt, last_hi)) = segments.last_mut() {
            if *last_hi == hi {
                last_txt.push(ch);
                return;
            }
        }
        let mut s = String::new();
        s.push(ch);
        segments.push((s, hi));
    };

    let mut line_start = 0usize;
    for (idx, sc) in shaped.iter().enumerate() {
        if sc.ch == '\n' {
            emit_visual_line(&shaped[line_start..idx], base_dir, &mut push_char);
            push_char('\n', false, 0, 0, false);
            line_start = idx + 1;
        }
    }
    if line_start < shaped.len() {
        emit_visual_line(&shaped[line_start..], base_dir, &mut push_char);
    }
    segments
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VisualCharSpan {
    pub char_start: usize,
    pub char_end: usize,
    pub is_rtl: bool,
}

/// Shapes and reorders `text`, returning the visual string and per-glyph logical char index mappings.
pub fn format_bidi_mapped(text: &str, base_dir: BaseDirection) -> (String, Vec<VisualCharSpan>) {
    let shaped = shape_with_spans(text, &[]);
    let mut vis = String::with_capacity(text.len() + 8);
    let mut map = Vec::with_capacity(shaped.len());
    let mut line_start = 0usize;
    for (idx, sc) in shaped.iter().enumerate() {
        if sc.ch == '\n' {
            emit_visual_line(
                &shaped[line_start..idx],
                base_dir,
                &mut |ch, _, cs, ce, rtl| {
                    vis.push(ch);
                    map.push(VisualCharSpan {
                        char_start: cs,
                        char_end: ce,
                        is_rtl: rtl,
                    });
                },
            );
            vis.push('\n');
            map.push(VisualCharSpan {
                char_start: sc.char_start,
                char_end: sc.char_end,
                is_rtl: false,
            });
            line_start = idx + 1;
        }
    }
    if line_start < shaped.len() {
        emit_visual_line(&shaped[line_start..], base_dir, &mut |ch, _, cs, ce, rtl| {
            vis.push(ch);
            map.push(VisualCharSpan {
                char_start: cs,
                char_end: ce,
                is_rtl: rtl,
            });
        });
    }
    (vis, map)
}

#[inline]
fn glyph_start_x(pos_x: f32, max_x: f32, is_rtl: bool) -> f32 {
    if is_rtl { max_x } else { pos_x }
}

#[inline]
fn glyph_end_x(pos_x: f32, max_x: f32, is_rtl: bool) -> f32 {
    if is_rtl { pos_x } else { max_x }
}

fn boundary_to_visual_x_from_bounds(
    boundary: usize,
    total_chars: usize,
    bounds: &[(f32, f32)],
    map: &[VisualCharSpan],
    total_w: f32,
) -> f32 {
    if bounds.is_empty() || map.is_empty() {
        return 0.0;
    }
    let b = boundary.min(total_chars);
    for (&(gx0, gx1), m) in bounds.iter().zip(map.iter()) {
        if m.char_start <= b && b < m.char_end {
            let span = (m.char_end - m.char_start).max(1) as f32;
            let t = (b - m.char_start) as f32 / span;
            return if m.is_rtl {
                gx1 - t * (gx1 - gx0)
            } else {
                gx0 + t * (gx1 - gx0)
            };
        }
    }
    for (&(gx0, gx1), m) in bounds.iter().zip(map.iter()) {
        if m.char_end == b {
            return glyph_end_x(gx0, gx1, m.is_rtl);
        }
    }
    // Boundary lies immediately on a dropped character (e.g., ZWNJ/ZWJ): snap to nearest neighbor.
    let mut best_after: Option<(usize, f32)> = None;
    let mut best_before: Option<(usize, f32)> = None;
    for (&(gx0, gx1), m) in bounds.iter().zip(map.iter()) {
        if m.char_start > b {
            let dist = m.char_start - b;
            if best_after.is_none_or(|(d, _)| dist < d) {
                best_after = Some((dist, glyph_start_x(gx0, gx1, m.is_rtl)));
            }
        }
        if m.char_end < b {
            let dist = b - m.char_end;
            if best_before.is_none_or(|(d, _)| dist < d) {
                best_before = Some((dist, glyph_end_x(gx0, gx1, m.is_rtl)));
            }
        }
    }
    best_after
        .or(best_before)
        .map(|(_, x)| x)
        .unwrap_or(total_w)
}

fn visual_x_to_boundary_from_bounds(
    rel_x: f32,
    bounds: &[(f32, f32)],
    map: &[VisualCharSpan],
) -> usize {
    if bounds.is_empty() || map.is_empty() {
        return 0;
    }
    if rel_x <= bounds[0].0 {
        return if map[0].is_rtl {
            map[0].char_end
        } else {
            map[0].char_start
        };
    }
    let last_idx = bounds.len().min(map.len()) - 1;
    if rel_x >= bounds[last_idx].1 {
        return if map[last_idx].is_rtl {
            map[last_idx].char_start
        } else {
            map[last_idx].char_end
        };
    }
    for (&(gx0, gx1), m) in bounds.iter().zip(map.iter()) {
        if rel_x >= gx0 && rel_x <= gx1 {
            let mid = 0.5 * (gx0 + gx1);
            return if m.is_rtl {
                if rel_x < mid { m.char_end } else { m.char_start }
            } else if rel_x < mid {
                m.char_start
            } else {
                m.char_end
            };
        }
    }
    0
}

/// Renders a single-line `egui::TextEdit` with in-place Arabic/Persian contextual shaping & BiDi display.
pub fn show_bidi_singleline_edit(
    ui: &mut egui::Ui,
    text: &mut String,
    font_id: FontId,
    text_color: Color32,
    desired_width: f32,
    frame: bool,
    hint_text: Option<&str>,
) -> egui::Response {
    if !needs_bidi_shaping(text) {
        let mut edit = egui::TextEdit::singleline(text)
            .frame(frame)
            .desired_width(desired_width)
            .font(font_id)
            .text_color(text_color);
        if let Some(hint) = hint_text {
            edit = edit.hint_text(egui::RichText::new(hint).color(ui.visuals().weak_text_color()));
        }
        return ui.add(edit);
    }

    let orig_sel_bg = ui.visuals().selection.bg_fill;
    let orig_cursor_stroke = ui.visuals().text_cursor.stroke;
    let mut edit = egui::TextEdit::singleline(text)
        .frame(frame)
        .desired_width(desired_width)
        .font(font_id.clone())
        .text_color(Color32::TRANSPARENT);
    if let Some(hint) = hint_text {
        edit = edit.hint_text(egui::RichText::new(hint).color(ui.visuals().weak_text_color()));
    }

    let mut out = ui
        .scope(|ui| {
            ui.visuals_mut().selection.bg_fill = Color32::TRANSPARENT;
            ui.visuals_mut().text_cursor.stroke = Stroke::NONE;
            edit.show(ui)
        })
        .inner;

    let (vis_text, vis_map) = format_bidi_mapped(text, BaseDirection::Auto);
    let vis_galley = ui.fonts(|f| f.layout_no_wrap(vis_text, font_id.clone(), text_color));
    let glyphs: Vec<(f32, f32)> = vis_galley
        .rows
        .first()
        .map(|r| r.glyphs.iter().map(|g| (g.pos.x, g.max_x())).collect())
        .unwrap_or_default();

    let total_chars = text.chars().count();
    let clip_rect = out.text_clip_rect;
    let scroll_id = out.response.id.with("bidi_scroll_x");
    let anchor_id = out.response.id.with("bidi_drag_anchor");
    let blink_id = out.response.id.with("bidi_blink_t");
    let mut scroll_x: f32 = ui.ctx().data(|d| d.get_temp(scroll_id)).unwrap_or(0.0);

    // Remap pointer clicks/drags onto the visual BiDi glyph coordinates when not double/triple-clicking.
    let pointer_pressed = ui.input(|i| i.pointer.primary_pressed());
    let pointer_interacting = out.response.clicked()
        || out.response.dragged()
        || (out.response.is_pointer_button_down_on() && pointer_pressed);
    if pointer_interacting && !out.response.double_clicked() && !out.response.triple_clicked() {
        if let Some(ptr) = ui.input(|i| i.pointer.interact_pos()) {
            let rel_x = ptr.x - (clip_rect.left() - scroll_x);
            let c_idx = visual_x_to_boundary_from_bounds(rel_x, &glyphs, &vis_map);
            let new_range = if pointer_pressed || !out.response.dragged() {
                ui.ctx().data_mut(|d| d.insert_temp(anchor_id, c_idx));
                egui::text_selection::CCursorRange::one(egui::text::CCursor::new(c_idx))
            } else {
                let anchor: usize = ui
                    .ctx()
                    .data(|d| d.get_temp(anchor_id))
                    .unwrap_or(c_idx);
                egui::text_selection::CCursorRange::two(
                    egui::text::CCursor::new(anchor),
                    egui::text::CCursor::new(c_idx),
                )
            };
            out.state.cursor.set_char_range(Some(new_range));
            out.state.clone().store(ui.ctx(), out.response.id);
        }
    }

    let cr = out.state.cursor.char_range().unwrap_or_else(|| {
        egui::text_selection::CCursorRange::one(egui::text::CCursor::new(total_chars))
    });
    let caret_x = boundary_to_visual_x_from_bounds(
        cr.primary.index,
        total_chars,
        &glyphs,
        &vis_map,
        vis_galley.size().x,
    );

    let max_scroll = (vis_galley.size().x - clip_rect.width()).max(0.0);
    if caret_x < scroll_x {
        scroll_x = caret_x;
    } else if caret_x > scroll_x + clip_rect.width() {
        scroll_x = caret_x - clip_rect.width();
    }
    scroll_x = scroll_x.clamp(0.0, max_scroll);
    ui.ctx().data_mut(|d| d.insert_temp(scroll_id, scroll_x));

    let base_pos = Pos2::new(clip_rect.left() - scroll_x, out.galley_pos.y);
    let painter = ui.painter().with_clip_rect(clip_rect);

    if cr.primary.index != cr.secondary.index {
        let sel_min = cr.primary.index.min(cr.secondary.index);
        let sel_max = cr.primary.index.max(cr.secondary.index);
        for (&(gx0, gx1), m) in glyphs.iter().zip(vis_map.iter()) {
            if m.char_start < sel_max && m.char_end > sel_min {
                let r = Rect::from_min_max(
                    Pos2::new(base_pos.x + gx0, clip_rect.top()),
                    Pos2::new(base_pos.x + gx1, clip_rect.bottom()),
                );
                painter.rect_filled(r, CornerRadius::ZERO, orig_sel_bg);
            }
        }
    }

    painter.galley(base_pos, vis_galley.clone(), text_color);

    if out.response.has_focus() {
        let now = ui.ctx().input(|i| i.time);
        if out.response.changed() || pointer_interacting {
            ui.ctx().data_mut(|d| d.insert_temp(blink_id, now));
        }
        let t0: f64 = ui.ctx().data(|d| d.get_temp(blink_id)).unwrap_or(now);
        let elapsed = (now - t0).max(0.0);
        if (elapsed % 1.0) < 0.55 {
            let row_h = vis_galley
                .rows
                .first()
                .map(|r| r.height())
                .unwrap_or(clip_rect.height());
            let cx = base_pos.x + caret_x;
            let stroke = Stroke::new(orig_cursor_stroke.width.max(1.5), orig_cursor_stroke.color);
            painter.line_segment(
                [Pos2::new(cx, out.galley_pos.y), Pos2::new(cx, out.galley_pos.y + row_h)],
                stroke,
            );
        }
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
    }

    out.response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_short_circuits_without_allocation() {
        let s = "C:\\Program Files\\Anything\\report.pdf";
        assert!(!needs_bidi_shaping(s));
        assert!(matches!(format_bidi_path(s), Cow::Borrowed(_)));
    }

    #[test]
    fn shapes_persian_word_and_reorders_visually() {
        // Logical: گ ز ا ر ش (gaf, ze, alef, re, shin)
        // Visual LTR expected:
        // shin isolated (\u{FEB5}), re isolated (\u{FEAD}), alef isolated (\u{FE8D}),
        // ze final (\u{FB8B}? wait ze=0632 -> FFEB0 final), gaf initial (\u{FB94})
        let vis = format_bidi_auto("گزارش");
        assert_eq!(vis.chars().collect::<Vec<_>>(), vec![
            '\u{FEB5}', // ش isolated (prev ر is right-joining only)
            '\u{FEAD}', // ر isolated (prev ا is right-joining only)
            '\u{FE8D}', // ا isolated (prev ز is right-joining only)
            '\u{FEB0}', // ز final (joined after گ)
            '\u{FB94}', // گ initial (joins left to ز)
        ]);
    }

    #[test]
    fn shapes_persian_keheh_farsi_yeh_and_zwnj() {
        // "می‌خواهم": می (joined) + ZWNJ (stripped, breaks join) + خواهم (joined)
        let vis = format_bidi_auto("می\u{200C}خواهم");
        assert!(!vis.contains('\u{200C}'));
        let chars: Vec<char> = vis.chars().collect();
        // Visual order: خواهم (reversed) then می (reversed)
        // می: م initial (\u{FEE3}), ی final (\u{FBFD})
        assert_eq!(chars[chars.len() - 2..], ['\u{FBFD}', '\u{FEE3}']);
        // خ in خواهم takes initial (\u{FEA7}) because ZWNJ broke join from ی
        assert_eq!(chars[chars.len() - 3], '\u{FEA7}');
    }

    #[test]
    fn shapes_lam_alef_ligature_and_maps_highlights() {
        // "سلام.pdf" with highlight on "لا" (bytes 2..6: س=0..2, ل=2..4, ا=4..6, م=6..8)
        let text = "سلام.pdf";
        let spans = [(2u16, 6u16)];
        let segs = format_bidi_highlighted(text, &spans, BaseDirection::Ltr);
        let full: String = segs.iter().map(|(s, _)| s.as_str()).collect();
        // سلام -> س initial (\u{FEB3}), لا final (\u{FEFC}), م isolated (\u{FEE1})
        // Visual LTR path: م + لا + س + .pdf
        assert_eq!(full, "\u{FEE1}\u{FEFC}\u{FEB3}.pdf");
        assert!(segs.iter().any(|(s, hi)| *hi && s == "\u{FEFC}"));
    }

    #[test]
    fn path_with_persian_folders_keeps_ltr_hierarchy() {
        let p = r"C:\Users\حسین\گزارش نهایی.pdf";
        let vis = format_bidi_path(p);
        assert!(vis.starts_with(r"C:\Users\"));
        assert!(vis.ends_with(".pdf"));
        assert!(!vis.contains('ح')); // replaced with shaped presentation form
    }

    #[test]
    fn mapped_bidi_boundaries_and_hit_testing_work_for_persian_and_mixed() {
        // Pure Persian: "کاتالوگ" (7 chars)
        let word = "کاتالوگ";
        let (vis, map) = format_bidi_mapped(word, BaseDirection::Auto);
        assert_eq!(vis.chars().count(), 7);
        assert_eq!(map.len(), 7);
        let bounds: Vec<(f32, f32)> = (0..7).map(|i| (i as f32 * 10.0, (i + 1) as f32 * 10.0)).collect();
        // Start of Persian word (0) is on the far right (70.0), end (7) is on the far left (0.0).
        assert_eq!(boundary_to_visual_x_from_bounds(0, 7, &bounds, &map, 70.0), 70.0);
        assert_eq!(boundary_to_visual_x_from_bounds(7, 7, &bounds, &map, 70.0), 0.0);
        // Clicking far left returns logical end (7), clicking far right returns logical start (0).
        assert_eq!(visual_x_to_boundary_from_bounds(1.0, &bounds, &map), 7);
        assert_eq!(visual_x_to_boundary_from_bounds(69.0, &bounds, &map), 0);

        // Ligature + ZWNJ: "سلام" & "می‌خواهم"
        let (vis_salam, map_salam) = format_bidi_mapped("سلام", BaseDirection::Auto);
        assert_eq!(vis_salam.chars().count(), 3);
        let b_salam: Vec<(f32, f32)> = (0..3).map(|i| (i as f32 * 10.0, (i + 1) as f32 * 10.0)).collect();
        assert_eq!(boundary_to_visual_x_from_bounds(0, 4, &b_salam, &map_salam, 30.0), 30.0);
        assert_eq!(boundary_to_visual_x_from_bounds(4, 4, &b_salam, &map_salam, 30.0), 0.0);

        let (vis_zwnj, map_zwnj) = format_bidi_mapped("می\u{200C}خواهم", BaseDirection::Auto);
        assert_eq!(vis_zwnj.chars().count(), 7);
        let b_zwnj: Vec<(f32, f32)> = (0..7).map(|i| (i as f32 * 10.0, (i + 1) as f32 * 10.0)).collect();
        assert_eq!(boundary_to_visual_x_from_bounds(2, 8, &b_zwnj, &map_zwnj, 70.0), 50.0);
        assert_eq!(boundary_to_visual_x_from_bounds(3, 8, &b_zwnj, &map_zwnj, 70.0), 50.0);
    }
}
