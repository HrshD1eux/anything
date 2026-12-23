use std::sync::Arc;

use memchr::memmem;
use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use regex::{Regex, RegexBuilder};
use anything_core::arena::{hash_ext_str, to_lowercase_fast};
use anything_core::{local_midnight_unix, local_ymd_to_unix};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CmpOp {
    Eq,
    Gt,
    Ge,
    Lt,
    Le,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct SearchModes {
    pub match_case: bool,
    pub match_path: bool,
    pub whole_word: bool,
    pub regex_mode: bool,
}

#[derive(Clone)]
pub struct PreparsedFuzzy {
    pub raw: String,
    pub pattern: Arc<Pattern>,
}

impl std::fmt::Debug for PreparsedFuzzy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreparsedFuzzy")
            .field("raw", &self.raw)
            .finish()
    }
}

#[derive(Debug, Clone)]
pub enum FilterPred {
    MatchAll,
    Substring {
        raw: String,
        lower: String,
        match_case: bool,
        match_path: bool,
        whole_word: bool,
    },
    Fuzzy(PreparsedFuzzy),
    Wildcard {
        regex: Regex,
        match_path: bool,
    },
    Regex {
        regex: Regex,
        match_path: bool,
    },
    PathContains {
        raw: String,
        lower: String,
        match_case: bool,
    },
    Extensions(Vec<u32>),
    Size {
        op: CmpOp,
        bytes: u64,
    },
    Modified {
        op: CmpOp,
        unix_secs: i64,
    },
    Content {
        raw: String,
        lower: String,
        match_case: bool,
    },
    Width {
        op: CmpOp,
        px: u32,
    },
    Height {
        op: CmpOp,
        px: u32,
    },
    Empty,
    ChildCount {
        op: CmpOp,
        count: u32,
    },
    Depth {
        op: CmpOp,
        depth: u32,
    },
    Attribs {
        mask: u8,
    },
    FilesOnly,
    DirsOnly,
}

#[derive(Debug, Clone)]
pub enum QueryExpr {
    Pred(FilterPred),
    Not(Box<QueryExpr>),
    And(Vec<QueryExpr>),
    Or(Vec<QueryExpr>),
}

impl QueryExpr {
    /// Returns the first plain substring or fuzzy terms (for UI highlight spans).
    pub fn primary_highlight_terms(&self, out: &mut Vec<String>) {
        match self {
            QueryExpr::Pred(FilterPred::Substring { lower, .. }) => {
                if !lower.is_empty() {
                    out.push(lower.clone());
                }
            }
            QueryExpr::Pred(FilterPred::Fuzzy(f)) => {
                if !f.raw.is_empty() {
                    out.push(to_lowercase_fast(&f.raw));
                }
            }
            QueryExpr::And(items) | QueryExpr::Or(items) => {
                for item in items {
                    item.primary_highlight_terms(out);
                }
            }
            QueryExpr::Not(_) | QueryExpr::Pred(_) => {}
        }
    }

    pub fn has_fuzzy_pred(&self) -> bool {
        match self {
            QueryExpr::Pred(FilterPred::Fuzzy(_)) => true,
            QueryExpr::Not(inner) => inner.has_fuzzy_pred(),
            QueryExpr::And(items) | QueryExpr::Or(items) => {
                items.iter().any(|e| e.has_fuzzy_pred())
            }
            _ => false,
        }
    }

    pub fn has_content_pred(&self) -> bool {
        match self {
            QueryExpr::Pred(
                FilterPred::Content { .. }
                | FilterPred::Width { .. }
                | FilterPred::Height { .. },
            ) => true,
            QueryExpr::Not(inner) => inner.has_content_pred(),
            QueryExpr::And(items) | QueryExpr::Or(items) => {
                items.iter().any(|e| e.has_content_pred())
            }
            _ => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    Or,
    LParen,
    RParen,
    Bang,
    Word(String),
    Quoted(String),
}

fn tokenize(input: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;

    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        match c {
            '|' => {
                tokens.push(Token::Or);
                i += 1;
            }
            '(' => {
                tokens.push(Token::LParen);
                i += 1;
            }
            ')' => {
                tokens.push(Token::RParen);
                i += 1;
            }
            '!' => {
                tokens.push(Token::Bang);
                i += 1;
            }
            '"' => {
                i += 1;
                let mut s = String::new();
                while i < chars.len() && chars[i] != '"' {
                    s.push(chars[i]);
                    i += 1;
                }
                if i < chars.len() && chars[i] == '"' {
                    i += 1;
                }
                tokens.push(Token::Quoted(s));
            }
            _ => {
                let mut s = String::new();
                while i < chars.len() {
                    let ch = chars[i];
                    if ch.is_whitespace() || matches!(ch, '|' | '(' | ')') {
                        break;
                    }
                    if ch == '"' {
                        // Consume inline quoted segment inside e.g. path:"Program Files"
                        i += 1;
                        while i < chars.len() && chars[i] != '"' {
                            s.push(chars[i]);
                            i += 1;
                        }
                        if i < chars.len() && chars[i] == '"' {
                            i += 1;
                        }
                    } else {
                        s.push(ch);
                        i += 1;
                    }
                }
                tokens.push(Token::Word(s));
            }
        }
    }
    tokens
}

pub fn parse_query(input: &str, now_unix_secs: i64) -> QueryExpr {
    parse_query_with_options(input, now_unix_secs, false, SearchModes::default())
}

pub fn parse_query_with_mode(input: &str, now_unix_secs: i64, fuzzy_mode: bool) -> QueryExpr {
    parse_query_with_options(input, now_unix_secs, fuzzy_mode, SearchModes::default())
}

pub fn parse_query_with_options(
    input: &str,
    now_unix_secs: i64,
    fuzzy_mode: bool,
    modes: SearchModes,
) -> QueryExpr {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return QueryExpr::Pred(FilterPred::MatchAll);
    }
    let tokens = tokenize(trimmed);
    if tokens.is_empty() {
        return QueryExpr::Pred(FilterPred::MatchAll);
    }
    let mut pos = 0usize;
    parse_or(&tokens, &mut pos, now_unix_secs, fuzzy_mode, modes)
}

fn parse_or(
    tokens: &[Token],
    pos: &mut usize,
    now: i64,
    fuzzy: bool,
    modes: SearchModes,
) -> QueryExpr {
    let mut branches = vec![parse_and(tokens, pos, now, fuzzy, modes)];
    while *pos < tokens.len() && tokens[*pos] == Token::Or {
        *pos += 1;
        if *pos < tokens.len() {
            branches.push(parse_and(tokens, pos, now, fuzzy, modes));
        }
    }
    if branches.len() == 1 {
        branches.pop().unwrap()
    } else {
        QueryExpr::Or(branches)
    }
}

fn parse_and(
    tokens: &[Token],
    pos: &mut usize,
    now: i64,
    fuzzy: bool,
    modes: SearchModes,
) -> QueryExpr {
    let mut items = Vec::new();
    while *pos < tokens.len() {
        match &tokens[*pos] {
            Token::Or | Token::RParen => break,
            _ => items.push(parse_unary(tokens, pos, now, fuzzy, modes)),
        }
    }
    if items.is_empty() {
        QueryExpr::Pred(FilterPred::MatchAll)
    } else if items.len() == 1 {
        items.pop().unwrap()
    } else {
        // Order cheap predicates before Substring/Path/Regex/Content.
        items.sort_by_key(expr_cost);
        QueryExpr::And(items)
    }
}

fn expr_cost(expr: &QueryExpr) -> u8 {
    match expr {
        QueryExpr::Pred(p) => match p {
            FilterPred::MatchAll => 0,
            FilterPred::FilesOnly | FilterPred::DirsOnly | FilterPred::Attribs { .. } => 1,
            FilterPred::Extensions(_) => 2,
            FilterPred::Size { .. }
            | FilterPred::Modified { .. }
            | FilterPred::Empty
            | FilterPred::ChildCount { .. }
            | FilterPred::Depth { .. } => 3,
            FilterPred::Substring { match_path: false, .. } => 4,
            FilterPred::Fuzzy(_) | FilterPred::Wildcard { .. } => 5,
            FilterPred::Regex { .. } => 6,
            FilterPred::PathContains { .. } | FilterPred::Substring { match_path: true, .. } => 7,
            FilterPred::Width { .. } | FilterPred::Height { .. } => 9,
            FilterPred::Content { .. } => 10,
        },
        QueryExpr::Not(inner) => expr_cost(inner).saturating_add(1),
        QueryExpr::And(_) => 5,
        QueryExpr::Or(_) => 6,
    }
}

fn parse_unary(
    tokens: &[Token],
    pos: &mut usize,
    now: i64,
    fuzzy: bool,
    modes: SearchModes,
) -> QueryExpr {
    if *pos < tokens.len() && tokens[*pos] == Token::Bang {
        *pos += 1;
        let inner = parse_unary(tokens, pos, now, fuzzy, modes);
        return QueryExpr::Not(Box::new(inner));
    }
    parse_primary(tokens, pos, now, fuzzy, modes)
}

fn parse_primary(
    tokens: &[Token],
    pos: &mut usize,
    now: i64,
    fuzzy: bool,
    modes: SearchModes,
) -> QueryExpr {
    if *pos >= tokens.len() {
        return QueryExpr::Pred(FilterPred::MatchAll);
    }
    match &tokens[*pos] {
        Token::LParen => {
            *pos += 1;
            let expr = parse_or(tokens, pos, now, fuzzy, modes);
            if *pos < tokens.len() && tokens[*pos] == Token::RParen {
                *pos += 1;
            }
            expr
        }
        Token::Quoted(q) => {
            *pos += 1;
            if q.is_empty() {
                QueryExpr::Pred(FilterPred::MatchAll)
            } else if modes.regex_mode {
                if let Ok(re) = RegexBuilder::new(q).case_insensitive(!modes.match_case).build() {
                    return QueryExpr::Pred(FilterPred::Regex {
                        regex: re,
                        match_path: modes.match_path,
                    });
                }
                QueryExpr::Pred(FilterPred::Substring {
                    raw: q.clone(),
                    lower: to_lowercase_fast(q),
                    match_case: modes.match_case,
                    match_path: modes.match_path,
                    whole_word: modes.whole_word,
                })
            } else {
                QueryExpr::Pred(FilterPred::Substring {
                    raw: q.clone(),
                    lower: to_lowercase_fast(q),
                    match_case: modes.match_case,
                    match_path: modes.match_path,
                    whole_word: modes.whole_word,
                })
            }
        }
        Token::Word(w) => {
            *pos += 1;
            parse_word_predicate(w, now, fuzzy, modes)
        }
        _ => {
            *pos += 1;
            QueryExpr::Pred(FilterPred::MatchAll)
        }
    }
}

fn make_fuzzy_pred(raw: &str, match_case: bool) -> FilterPred {
    let case_matching = if match_case {
        CaseMatching::Respect
    } else {
        CaseMatching::Ignore
    };
    let pat = Pattern::parse(raw, case_matching, Normalization::Smart);
    FilterPred::Fuzzy(PreparsedFuzzy {
        raw: raw.to_string(),
        pattern: Arc::new(pat),
    })
}

fn parse_word_predicate(word: &str, now: i64, fuzzy_mode: bool, modes: SearchModes) -> QueryExpr {
    let lower_full = to_lowercase_fast(word);

    if lower_full == "file:" {
        return QueryExpr::Pred(FilterPred::FilesOnly);
    }
    if lower_full == "dir:" || lower_full == "folder:" {
        return QueryExpr::Pred(FilterPred::DirsOnly);
    }
    if lower_full == "empty:" {
        return QueryExpr::Pred(FilterPred::Empty);
    }
    if let Some(rest) = strip_prefix_ci(word, "childcount:") {
        let (op, num) = parse_cmp_prefix(rest.trim());
        if let Ok(count) = num.trim().parse::<u32>() {
            return QueryExpr::Pred(FilterPred::ChildCount { op, count });
        }
    }
    if let Some(rest) = strip_prefix_ci(word, "depth:")
        .or_else(|| strip_prefix_ci(word, "parents:"))
    {
        let (op, num) = parse_cmp_prefix(rest.trim());
        if let Ok(depth) = num.trim().parse::<u32>() {
            return QueryExpr::Pred(FilterPred::Depth { op, depth });
        }
    }
    if let Some(rest) = strip_prefix_ci(word, "attrib:") {
        let mut mask = 0u8;
        for ch in rest.bytes() {
            match ch.to_ascii_lowercase() {
                b'h' => mask |= anything_core::FLAG_HIDDEN,
                b's' => mask |= anything_core::FLAG_SYSTEM,
                b'd' => mask |= anything_core::FLAG_DIR,
                _ => {}
            }
        }
        if mask != 0 {
            return QueryExpr::Pred(FilterPred::Attribs { mask });
        }
    }
    if let Some(rest) = strip_prefix_ci(word, "width:") {
        let (op, num) = parse_cmp_prefix(rest.trim());
        if let Ok(px) = num.trim().parse::<u32>() {
            return QueryExpr::Pred(FilterPred::Width { op, px });
        }
    }
    if let Some(rest) = strip_prefix_ci(word, "height:") {
        let (op, num) = parse_cmp_prefix(rest.trim());
        if let Ok(px) = num.trim().parse::<u32>() {
            return QueryExpr::Pred(FilterPred::Height { op, px });
        }
    }

    if let Some(rest) = strip_prefix_ci(word, "ext:") {
        let hashes: Vec<u32> = rest
            .split([';', ','])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(hash_ext_str)
            .filter(|&h| h != 0)
            .collect();
        if !hashes.is_empty() {
            return QueryExpr::Pred(FilterPred::Extensions(hashes));
        }
    }

    if let Some(rest) = strip_prefix_ci(word, "size:") {
        if let Some((op, bytes)) = parse_size_filter(rest) {
            return QueryExpr::Pred(FilterPred::Size { op, bytes });
        }
    }

    if let Some(rest) = strip_prefix_ci(word, "dm:") {
        if let Some((op, unix_secs)) = parse_date_filter(rest, now) {
            return QueryExpr::Pred(FilterPred::Modified { op, unix_secs });
        }
    }

    if let Some(rest) = strip_prefix_ci(word, "path:") {
        if !rest.is_empty() {
            let norm = rest.replace('/', "\\");
            return QueryExpr::Pred(FilterPred::PathContains {
                lower: to_lowercase_fast(&norm),
                raw: norm,
                match_case: modes.match_case,
            });
        }
    }

    if let Some(rest) = strip_prefix_ci(word, "content:") {
        if !rest.is_empty() {
            return QueryExpr::Pred(FilterPred::Content {
                raw: rest.to_string(),
                lower: to_lowercase_fast(rest),
                match_case: modes.match_case,
            });
        }
    }

    if let Some(rest) = strip_prefix_ci(word, "fuzzy:") {
        if !rest.is_empty() {
            return QueryExpr::Pred(make_fuzzy_pred(rest, modes.match_case));
        }
    }

    if let Some(rest) = strip_prefix_ci(word, "regex:") {
        if let Ok(re) = RegexBuilder::new(rest)
            .case_insensitive(!modes.match_case)
            .build()
        {
            return QueryExpr::Pred(FilterPred::Regex {
                regex: re,
                match_path: modes.match_path,
            });
        }
    }

    if let Some(rest) = strip_prefix_ci(word, "ww:") {
        if !rest.is_empty() {
            return QueryExpr::Pred(FilterPred::Substring {
                raw: rest.to_string(),
                lower: to_lowercase_fast(rest),
                match_case: modes.match_case,
                match_path: modes.match_path,
                whole_word: true,
            });
        }
    }

    if let Some(rest) = strip_prefix_ci(word, "case:") {
        if !rest.is_empty() {
            return QueryExpr::Pred(FilterPred::Substring {
                raw: rest.to_string(),
                lower: to_lowercase_fast(rest),
                match_case: true,
                match_path: modes.match_path,
                whole_word: modes.whole_word,
            });
        }
    }

    if modes.regex_mode {
        if let Ok(re) = RegexBuilder::new(word)
            .case_insensitive(!modes.match_case)
            .build()
        {
            return QueryExpr::Pred(FilterPred::Regex {
                regex: re,
                match_path: modes.match_path,
            });
        }
    }

    if word.contains('\\') || word.contains('/') {
        let norm = word.replace('/', "\\");
        return QueryExpr::Pred(FilterPred::PathContains {
            lower: to_lowercase_fast(&norm),
            raw: norm,
            match_case: modes.match_case,
        });
    }

    if word.contains('*') || word.contains('?') {
        if let Some(re) = wildcard_to_regex(word, !modes.match_case) {
            return QueryExpr::Pred(FilterPred::Wildcard {
                regex: re,
                match_path: modes.match_path,
            });
        }
    }

    if fuzzy_mode {
        QueryExpr::Pred(make_fuzzy_pred(word, modes.match_case))
    } else {
        QueryExpr::Pred(FilterPred::Substring {
            raw: word.to_string(),
            lower: lower_full,
            match_case: modes.match_case,
            match_path: modes.match_path,
            whole_word: modes.whole_word,
        })
    }
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() >= prefix.len() && s[..prefix.len()].eq_ignore_ascii_case(prefix) {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

fn wildcard_to_regex(pat: &str, case_insensitive: bool) -> Option<Regex> {
    let mut re = String::with_capacity(pat.len() * 2 + 2);
    re.push('^');
    for ch in pat.chars() {
        match ch {
            '*' => re.push_str(".*"),
            '?' => re.push('.'),
            _ => re.push_str(&regex::escape(&ch.to_string())),
        }
    }
    re.push('$');
    RegexBuilder::new(&re)
        .case_insensitive(case_insensitive)
        .build()
        .ok()
}

fn parse_cmp_prefix(s: &str) -> (CmpOp, &str) {
    if let Some(r) = s.strip_prefix(">=") {
        (CmpOp::Ge, r)
    } else if let Some(r) = s.strip_prefix("<=") {
        (CmpOp::Le, r)
    } else if let Some(r) = s.strip_prefix('>') {
        (CmpOp::Gt, r)
    } else if let Some(r) = s.strip_prefix('<') {
        (CmpOp::Lt, r)
    } else if let Some(r) = s.strip_prefix('=') {
        (CmpOp::Eq, r)
    } else {
        (CmpOp::Eq, s)
    }
}

fn parse_size_filter(raw: &str) -> Option<(CmpOp, u64)> {
    let (op, rest) = parse_cmp_prefix(raw.trim());
    let lower = rest.trim().to_ascii_lowercase();
    // Explicit bit units (`bit`, `kbit`, `mbit`, `gbit`, `tbit`, `pbit`, `ebit`) plus byte units
    // up through Exabytes / Zetta/Yotta (`kb`..`eb`, `kib`..`eib`). Case-insensitive `kb`/`mb`/`gb`/`tb`/`pb`/`eb`
    // stays byte-scaled for compatibility with standard query syntax.
    let (num_str, mult_u128, is_bits): (&str, u128, bool) = if let Some(n) = lower.strip_suffix("ebit") {
        (n, 1024u128.pow(6), true)
    } else if let Some(n) = lower.strip_suffix("pbit") {
        (n, 1024u128.pow(5), true)
    } else if let Some(n) = lower.strip_suffix("tbit") {
        (n, 1024u128.pow(4), true)
    } else if let Some(n) = lower.strip_suffix("gbit") {
        (n, 1024u128.pow(3), true)
    } else if let Some(n) = lower.strip_suffix("mbit") {
        (n, 1024u128.pow(2), true)
    } else if let Some(n) = lower.strip_suffix("kbit") {
        (n, 1024u128, true)
    } else if let Some(n) = lower.strip_suffix("bits").or_else(|| lower.strip_suffix("bit")) {
        (n, 1, true)
    } else if let Some(n) = lower.strip_suffix("eib").or_else(|| lower.strip_suffix("eb")) {
        (n, 1024u128.pow(6), false)
    } else if let Some(n) = lower.strip_suffix("pib").or_else(|| lower.strip_suffix("pb")) {
        (n, 1024u128.pow(5), false)
    } else if let Some(n) = lower.strip_suffix("tib").or_else(|| lower.strip_suffix("tb")) {
        (n, 1024u128.pow(4), false)
    } else if let Some(n) = lower.strip_suffix("gib").or_else(|| lower.strip_suffix("gb")) {
        (n, 1024u128.pow(3), false)
    } else if let Some(n) = lower.strip_suffix("mib").or_else(|| lower.strip_suffix("mb")) {
        (n, 1024u128.pow(2), false)
    } else if let Some(n) = lower.strip_suffix("kib").or_else(|| lower.strip_suffix("kb")) {
        (n, 1024u128, false)
    } else if let Some(n) = lower.strip_suffix("bytes").or_else(|| lower.strip_suffix("byte")) {
        (n, 1, false)
    } else if let Some(n) = lower.strip_suffix('b') {
        (n, 1, false)
    } else if let Some(n) = lower.strip_suffix('e') {
        (n, 1024u128.pow(6), false)
    } else if let Some(n) = lower.strip_suffix('p') {
        (n, 1024u128.pow(5), false)
    } else if let Some(n) = lower.strip_suffix('t') {
        (n, 1024u128.pow(4), false)
    } else if let Some(n) = lower.strip_suffix('g') {
        (n, 1024u128.pow(3), false)
    } else if let Some(n) = lower.strip_suffix('m') {
        (n, 1024u128.pow(2), false)
    } else if let Some(n) = lower.strip_suffix('k') {
        (n, 1024u128, false)
    } else {
        (lower.as_str(), 1, false)
    };
    let val: f64 = num_str.trim().parse().ok()?;
    let scaled = val * (mult_u128 as f64);
    let bytes_f = if is_bits { scaled / 8.0 } else { scaled };
    let bytes = if bytes_f >= u64::MAX as f64 {
        u64::MAX
    } else {
        bytes_f.max(0.0).round() as u64
    };
    Some((op, bytes))
}

fn parse_date_filter(raw: &str, now_secs: i64) -> Option<(CmpOp, i64)> {
    let trimmed = raw.trim().to_ascii_lowercase();
    match trimmed.as_str() {
        "today" => {
            return Some((CmpOp::Ge, local_midnight_unix(now_secs)));
        }
        "yesterday" => {
            let today = local_midnight_unix(now_secs);
            return Some((CmpOp::Ge, today - 86_400));
        }
        "thisweek" | "week" => {
            return Some((CmpOp::Ge, now_secs - 7 * 86_400));
        }
        "thismonth" | "month" => {
            return Some((CmpOp::Ge, now_secs - 30 * 86_400));
        }
        _ => {}
    }
    let (op, rest) = parse_cmp_prefix(&trimmed);
    let parts: Vec<&str> = rest.split('-').collect();
    if parts.len() != 3 {
        return None;
    }
    let y: i64 = parts[0].parse().ok()?;
    let m: i64 = parts[1].parse().ok()?;
    let d: i64 = parts[2].parse().ok()?;
    Some((op, local_ymd_to_unix(y, m, d)))
}

#[inline]
pub fn find_all_match_spans(haystack_lower: &str, needles_lower: &[String]) -> Vec<(u16, u16)> {
    let h = haystack_lower.as_bytes();
    let mut spans = Vec::new();
    for needle in needles_lower {
        if needle.is_empty() {
            continue;
        }
        let n = needle.as_bytes();
        let mut start = 0usize;
        while let Some(pos) = memmem::find(&h[start..], n) {
            let abs_start = start + pos;
            let abs_end = abs_start + n.len();
            if abs_end <= u16::MAX as usize {
                spans.push((abs_start as u16, abs_end as u16));
            }
            start = abs_end;
            if spans.len() >= 8 {
                break;
            }
        }
    }
    spans.sort_unstable();
    spans
}
