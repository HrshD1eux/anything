use std::borrow::Cow;
use std::ops::Range;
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
            });
        } else {
            out.push(ShapedChar {
                ch,
                highlighted: is_hi(start..end),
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
    emit: &mut impl FnMut(char, bool),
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
            emit(sc.ch, sc.highlighted);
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
                        emit(bidi_mirror(sc.ch), sc.highlighted);
                    }
                }
                end = start;
            }
        } else {
            for sc in slice {
                if !is_directional_isolate_or_mark(sc.ch) {
                    emit(sc.ch, sc.highlighted);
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
            emit_visual_line(&shaped[line_start..idx], base_dir, &mut |ch, _| out.push(ch));
            out.push('\n');
            line_start = idx + 1;
        }
    }
    if line_start < shaped.len() {
        emit_visual_line(&shaped[line_start..], base_dir, &mut |ch, _| out.push(ch));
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
    let mut push_char = |ch: char, hi: bool| {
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
            push_char('\n', false);
            line_start = idx + 1;
        }
    }
    if line_start < shaped.len() {
        emit_visual_line(&shaped[line_start..], base_dir, &mut push_char);
    }
    segments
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
}
