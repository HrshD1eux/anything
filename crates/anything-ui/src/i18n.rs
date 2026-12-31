use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

use crate::bidi_shaper::{format_bidi, format_bidi_auto, needs_bidi_shaping, BaseDirection};

pub const EMBEDDED_EN_JSON: &str = include_str!("../locales/en.json");

#[derive(Debug, Clone)]
pub struct LocaleCatalog {
    #[allow(dead_code)]
    pub code: String,
    pub display_name: String,
    strings: HashMap<String, String>,
    visual_strings: HashMap<String, String>,
}

impl Default for LocaleCatalog {
    fn default() -> Self {
        Self::english()
    }
}

fn build_visual_strings(
    strings: &HashMap<String, String>,
    base: BaseDirection,
) -> HashMap<String, String> {
    let mut visual = HashMap::new();
    for (k, v) in strings {
        if !v.contains('{') && needs_bidi_shaping(v) {
            visual.insert(k.clone(), format_bidi(v, base).into_owned());
        }
    }
    visual
}

fn is_rtl_code_or_meta(code: &str, strings: &HashMap<String, String>) -> bool {
    if let Some(dir) = strings.get("_meta.direction") {
        return dir.trim().eq_ignore_ascii_case("rtl");
    }
    let lc = code.to_ascii_lowercase();
    let base = lc.split(['-', '_']).next().unwrap_or("");
    matches!(base, "ar" | "he" | "fa" | "ur" | "ps" | "sd")
}

impl LocaleCatalog {
    pub fn english() -> Self {
        let strings = parse_flat_json(EMBEDDED_EN_JSON);
        Self {
            code: "en".to_string(),
            display_name: "English".to_string(),
            strings,
            visual_strings: HashMap::new(),
        }
    }

    pub fn load(code: &str) -> Self {
        let clean = sanitize_locale_code(code);
        if clean.is_empty() || clean.eq_ignore_ascii_case("en") {
            return Self::english();
        }
        let mut base = parse_flat_json(EMBEDDED_EN_JSON);
        let mut display_name = clean.clone();
        for dir in locale_search_dirs() {
            let candidate = dir.join(format!("{clean}.json"));
            if let Ok(raw) = std::fs::read_to_string(candidate) {
                let parsed = parse_flat_json(&raw);
                if let Some(n) = parsed
                    .get("_meta.native_name")
                    .or_else(|| parsed.get("_meta.language_name"))
                {
                    if !n.trim().is_empty() {
                        display_name = format_bidi_auto(n).into_owned();
                    }
                }
                for (k, v) in parsed {
                    if !v.trim().is_empty() {
                        base.insert(k, v);
                    }
                }
                let rtl = is_rtl_code_or_meta(&clean, &base);
                let base_dir = if rtl {
                    BaseDirection::Rtl
                } else {
                    BaseDirection::Auto
                };
                let visual_strings = build_visual_strings(&base, base_dir);
                return Self {
                    code: clean,
                    display_name,
                    strings: base,
                    visual_strings,
                };
            }
        }
        Self::english()
    }

    #[inline]
    pub fn is_rtl(&self) -> bool {
        is_rtl_code_or_meta(&self.code, &self.strings)
    }

    #[inline]
    pub fn tr<'a>(&'a self, key: &str, fallback: &'a str) -> &'a str {
        self.visual_strings
            .get(key)
            .or_else(|| self.strings.get(key))
            .map(String::as_str)
            .unwrap_or(fallback)
    }

    pub fn tr_fmt(&self, key: &str, fallback: &str, vars: &[(&str, &str)]) -> String {
        let mut out = self
            .strings
            .get(key)
            .map(String::as_str)
            .unwrap_or(fallback)
            .to_string();
        for (name, val) in vars {
            out = out.replace(&format!("{{{name}}}"), val);
        }
        if needs_bidi_shaping(&out) {
            let base = if self.is_rtl() {
                BaseDirection::Rtl
            } else {
                BaseDirection::Auto
            };
            format_bidi(&out, base).into_owned()
        } else {
            out
        }
    }

    /// Discovers installed `<lang>.json` translation packs in `locales/` folders.
    pub fn discover_available() -> Vec<(String, String)> {
        let mut found: BTreeMap<String, String> = BTreeMap::new();
        found.insert("en".to_string(), "English".to_string());
        for dir in locale_search_dirs() {
            let Ok(entries) = std::fs::read_dir(dir) else {
                continue;
            };
            for ent in entries.flatten() {
                let path = ent.path();
                if path.extension().and_then(|s| s.to_str()) != Some("json") {
                    continue;
                }
                let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                    continue;
                };
                let code = sanitize_locale_code(stem);
                if code.is_empty() || code == "en" {
                    continue;
                }
                let label = std::fs::read_to_string(&path)
                    .ok()
                    .and_then(|raw| {
                        let m = parse_flat_json(&raw);
                        m.get("_meta.native_name")
                            .or_else(|| m.get("_meta.language_name"))
                            .cloned()
                    })
                    .filter(|s| !s.trim().is_empty())
                    .map(|s| format_bidi_auto(&s).into_owned())
                    .unwrap_or_else(|| code.clone());
                found.insert(code, label);
            }
        }
        found.into_iter().collect()
    }
}

pub fn locale_search_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(p) = exe.parent() {
            dirs.push(p.join("locales"));
        }
    }
    if let Some(cfg_dir) = crate::config::AppConfig::config_path().parent() {
        let cand = cfg_dir.join("locales");
        if !dirs.contains(&cand) {
            dirs.push(cand);
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    dirs.push(PathBuf::from("/usr/share/anything/locales"));
    dirs
}

fn sanitize_locale_code(raw: &str) -> String {
    raw.trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        .collect()
}

/// Zero-dependency parser for flat UTF-8 JSON translation maps (`{"key": "value"}`).
pub fn parse_flat_json(input: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0usize;

    let skip_ws = |idx: &mut usize| {
        while *idx < chars.len() && chars[*idx].is_whitespace() {
            *idx += 1;
        }
    };

    skip_ws(&mut i);
    if i >= chars.len() || chars[i] != '{' {
        return map;
    }
    i += 1;

    while i < chars.len() {
        skip_ws(&mut i);
        if i >= chars.len() || chars[i] == '}' {
            break;
        }
        if chars[i] == ',' {
            i += 1;
            continue;
        }
        if chars[i] != '"' {
            break;
        }
        let Some(key) = parse_json_string(&chars, &mut i) else {
            break;
        };
        skip_ws(&mut i);
        if i >= chars.len() || chars[i] != ':' {
            break;
        }
        i += 1;
        skip_ws(&mut i);
        if i >= chars.len() || chars[i] != '"' {
            break;
        }
        let Some(val) = parse_json_string(&chars, &mut i) else {
            break;
        };
        map.insert(key, val);
    }

    map
}

fn parse_json_string(chars: &[char], i: &mut usize) -> Option<String> {
    if *i >= chars.len() || chars[*i] != '"' {
        return None;
    }
    *i += 1;
    let mut out = String::new();
    while *i < chars.len() {
        let c = chars[*i];
        *i += 1;
        match c {
            '"' => return Some(out),
            '\\' => {
                if *i >= chars.len() {
                    return None;
                }
                let esc = chars[*i];
                *i += 1;
                match esc {
                    '"' => out.push('"'),
                    '\\' => out.push('\\'),
                    '/' => out.push('/'),
                    'b' => out.push('\u{0008}'),
                    'f' => out.push('\u{000C}'),
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    'u' => {
                        if *i + 4 > chars.len() {
                            return None;
                        }
                        let hex: String = chars[*i..*i + 4].iter().collect();
                        *i += 4;
                        let code = u16::from_str_radix(&hex, 16).ok()?;
                        if (0xD800..=0xDBFF).contains(&code)
                            && *i + 6 <= chars.len()
                            && chars[*i] == '\\'
                            && chars[*i + 1] == 'u'
                        {
                            let lo_hex: String = chars[*i + 2..*i + 6].iter().collect();
                            if let Ok(lo) = u16::from_str_radix(&lo_hex, 16) {
                                *i += 6;
                                let cp = 0x10000
                                    + (((code as u32 - 0xD800) << 10) | (lo as u32 - 0xDC00));
                                if let Some(ch) = char::from_u32(cp) {
                                    out.push(ch);
                                    continue;
                                }
                            }
                        }
                        if let Some(ch) = char::from_u32(code as u32) {
                            out.push(ch);
                        }
                    }
                    other => out.push(other),
                }
            }
            other => out.push(other),
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_en_json_parses_completely() {
        let cat = LocaleCatalog::english();
        assert_eq!(cat.tr("nav.search", "Search"), "Search");
        assert!(cat.tr("header.search_hint", "").contains("\"TODO\""));
        assert_eq!(
            cat.tr_fmt("dupes.max_n", "Max: {count}", &[("count", "500")]),
            "Max: 500"
        );
        assert!(cat.strings.len() >= 190);
    }

    #[test]
    fn unicode_escapes_and_cjk_parse_cleanly() {
        let m = parse_flat_json(r#"{"nav.search": "搜索", "esc": "a\"b\\c\n\u4e2d\u6587"}"#);
        assert_eq!(m.get("nav.search").map(String::as_str), Some("搜索"));
        assert_eq!(m.get("esc").map(String::as_str), Some("a\"b\\c\n中文"));
    }

    fn extract_placeholders(text: &str) -> Vec<&str> {
        let mut out = Vec::new();
        let mut start = None;
        for (idx, ch) in text.char_indices() {
            match ch {
                '{' => start = Some(idx),
                '}' => {
                    if let Some(s) = start.take() {
                        out.push(&text[s..=idx]);
                    }
                }
                _ => {}
            }
        }
        out.sort_unstable();
        out
    }

    #[test]
    fn all_bundled_locale_files_parse_with_all_english_keys() {
        const CORE_COMPLETE_LOCALES: &[&str] = &[
            "en", "ar", "de", "es", "fr", "hi", "id", "it", "ja", "ko", "pt-BR", "ru", "tr", "vi",
            "zh-CN", "zh-TW",
        ];

        let en = LocaleCatalog::english();
        let locales_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("locales");
        let mut count = 0usize;
        let mut core_count = 0usize;
        for entry in std::fs::read_dir(&locales_dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            count += 1;
            let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
            let is_core = CORE_COMPLETE_LOCALES.contains(&stem);
            if is_core {
                core_count += 1;
            }
            let raw = std::fs::read_to_string(&path).unwrap();
            let parsed = parse_flat_json(&raw);
            assert!(
                !parsed.is_empty(),
                "locale file {} parsed empty",
                path.display()
            );
            assert!(
                parsed
                    .get("_meta.native_name")
                    .or_else(|| parsed.get("_meta.language_name"))
                    .is_some_and(|v| !v.is_empty()),
                "locale file {} missing `_meta.native_name` or `_meta.language_name`",
                path.display()
            );
            for key in parsed.keys() {
                assert!(
                    en.strings.contains_key(key),
                    "locale file {} contains unknown key `{key}`",
                    path.display()
                );
            }
            for (key, en_val) in &en.strings {
                match parsed.get(key).filter(|v| !v.is_empty()) {
                    Some(val) => {
                        assert_eq!(
                            extract_placeholders(val),
                            extract_placeholders(en_val),
                            "locale file {} key `{key}` has mismatched placeholders",
                            path.display()
                        );
                    }
                    None if is_core => {
                        panic!("core locale file {} missing key `{key}`", path.display());
                    }
                    None => {}
                }
            }
        }
        assert_eq!(
            core_count,
            CORE_COMPLETE_LOCALES.len(),
            "expected all {} core locale files, found {core_count}",
            CORE_COMPLETE_LOCALES.len()
        );
        assert!(count >= 16, "expected >= 16 locale files, got {count}");
    }

    #[test]
    fn arabic_locale_marks_rtl() {
        let mut ar = LocaleCatalog::english();
        ar.code = "ar".to_string();
        assert!(ar.is_rtl());
        assert!(!LocaleCatalog::english().is_rtl());
    }
}
