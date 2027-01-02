//! Regex → PARG lowering (rs#1227): parse with `regex-syntax` (the
//! stack already in the tree), Thompson NFA, deterministic automaton,
//! PARG rules.
//!
//! Two semantics are offered:
//!
//! - **full match** — the language of strings the pattern matches in
//!   their entirety (the regex constraint of a structured-output
//!   engine; `$` is end of text);
//! - **search** — the JSON Schema `pattern` keyword's language: the
//!   pattern matches anywhere in the string (Python `re.search`), with
//!   Python's `$` also matching before a final newline.
//!
//! Constructs `regex-syntax` cannot express exactly (look-around,
//! backreferences, byte-mode classes, the CRLF/word-start extensions)
//! are rejected naming the construct — never silently dropped.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use regex_syntax::hir::{Class, Hir, HirKind, Look as HirLook};

use super::automaton::{determinize, AutoError, Dfa, Look, Nfa};
use super::expr::{Expr, Grammar, Range, UNIVERSE};

/// The largest NFA (states) a pattern may expand to — bounded
/// repetitions like `\d{1000}` expand one copy per iteration.
pub(crate) const MAX_NFA_STATES: usize = 50_000;
/// The largest DFA (states) the lowering keeps.
pub(crate) const MAX_DFA_STATES: usize = 4096;

/// A regex lowering failure, naming the construct.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RegexError {
    /// The pattern did not parse as a regex.
    Syntax(String),
    /// The pattern uses a construct outside the exact lowering.
    Unsupported(String),
    /// The automaton exceeded its state budget.
    TooLarge(usize),
}

impl From<AutoError> for RegexError {
    fn from(error: AutoError) -> Self {
        match error {
            AutoError::TooLarge { cap } => RegexError::TooLarge(cap),
        }
    }
}

impl std::fmt::Display for RegexError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RegexError::Syntax(message) => write!(f, "regex does not parse: {message}"),
            RegexError::Unsupported(message) => write!(f, "regex not lowerable: {message}"),
            RegexError::TooLarge(cap) => {
                write!(f, "regex automaton exceeds the {cap}-state lowering cap")
            }
        }
    }
}

impl std::error::Error for RegexError {}

/// Classify a `regex-syntax` parse error: look-around and
/// backreferences are named as such.
fn classify_parse_error(message: &str) -> RegexError {
    let lower = message.to_lowercase();
    if lower.contains("look-around") || lower.contains("lookahead") || lower.contains("lookbehind")
    {
        RegexError::Unsupported("look-around assertion".to_string())
    } else if lower.contains("backreference") {
        RegexError::Unsupported("back-reference".to_string())
    } else {
        RegexError::Syntax(message.to_string())
    }
}

/// Parse `pattern` to HIR with the default (Unicode, case-sensitive)
/// settings Python's `re` uses for `pattern` (no flags).
pub(crate) fn parse_pattern(pattern: &str) -> Result<Hir, RegexError> {
    regex_syntax::parse(pattern).map_err(|error| classify_parse_error(&error.to_string()))
}

/// Build the NFA fragment for `hir` inside `nfa`, returning its
/// `(entry, exit)` states.
fn build_hir(hir: &Hir, nfa: &mut Nfa) -> Result<(usize, usize), RegexError> {
    if nfa.states.len() > MAX_NFA_STATES {
        return Err(RegexError::TooLarge(MAX_NFA_STATES));
    }
    match hir.kind() {
        HirKind::Empty => {
            let s = nfa.state();
            let e = nfa.state();
            nfa.eps(s, e);
            Ok((s, e))
        }
        HirKind::Literal(literal) => {
            let text = std::str::from_utf8(&literal.0)
                .map_err(|_| RegexError::Unsupported("byte-mode literal".to_string()))?;
            let s = nfa.state();
            let mut cur = s;
            for ch in text.chars() {
                let next = nfa.state();
                nfa.char(cur, vec![(ch as u32, ch as u32)], next);
                cur = next;
            }
            Ok((s, cur))
        }
        HirKind::Class(class) => match class {
            Class::Unicode(unicode) => {
                let ranges: Vec<Range> = unicode
                    .iter()
                    .map(|r| (r.start() as u32, r.end() as u32))
                    .collect();
                let s = nfa.state();
                let e = nfa.state();
                nfa.char(s, ranges, e);
                Ok((s, e))
            }
            Class::Bytes(_) => Err(RegexError::Unsupported("byte-mode class (?-u)".to_string())),
        },
        HirKind::Look(look) => {
            let mapped = match look {
                HirLook::Start => Look::Start,
                HirLook::End => Look::End,
                HirLook::StartLF => Look::StartLf,
                HirLook::EndLF => Look::EndLf,
                HirLook::WordUnicode => Look::WordUnicode(true),
                HirLook::WordUnicodeNegate => Look::WordUnicode(false),
                HirLook::WordAscii => Look::WordAscii(true),
                HirLook::WordAsciiNegate => Look::WordAscii(false),
                other => {
                    return Err(RegexError::Unsupported(format!(
                        "look-around assertion {other:?}"
                    )))
                }
            };
            let s = nfa.state();
            let e = nfa.state();
            nfa.look(s, mapped, e);
            Ok((s, e))
        }
        HirKind::Repetition(rep) => {
            if let Some(max) = rep.max {
                if max > 4096 {
                    return Err(RegexError::TooLarge(MAX_NFA_STATES));
                }
            }
            if rep.min > 4096 {
                return Err(RegexError::TooLarge(MAX_NFA_STATES));
            }
            let start = nfa.state();
            let mut cur = start;
            for _ in 0..rep.min {
                let (s, e) = build_hir(&rep.sub, nfa)?;
                nfa.eps(cur, s);
                cur = e;
            }
            match rep.max {
                None => {
                    let loop_state = nfa.state();
                    nfa.eps(cur, loop_state);
                    let (s, e) = build_hir(&rep.sub, nfa)?;
                    nfa.eps(loop_state, s);
                    nfa.eps(e, loop_state);
                    Ok((start, loop_state))
                }
                Some(max) => {
                    for _ in rep.min..max {
                        let (s, e) = build_hir(&rep.sub, nfa)?;
                        let next = nfa.state();
                        nfa.eps(cur, s);
                        nfa.eps(e, next);
                        nfa.eps(cur, next);
                        cur = next;
                    }
                    Ok((start, cur))
                }
            }
        }
        HirKind::Capture(capture) => build_hir(&capture.sub, nfa),
        HirKind::Concat(items) => {
            let start = nfa.state();
            let mut cur = start;
            for item in items {
                let (s, e) = build_hir(item, nfa)?;
                nfa.eps(cur, s);
                cur = e;
            }
            Ok((start, cur))
        }
        HirKind::Alternation(items) => {
            let start = nfa.state();
            let end = nfa.state();
            for item in items {
                let (s, e) = build_hir(item, nfa)?;
                nfa.eps(start, s);
                nfa.eps(e, end);
            }
            Ok((start, end))
        }
    }
}

/// Determinize a regex HIR in full-match mode: the whole input must be
/// matched; `$` is end of text (the ecosystem's regex-constraint
/// semantics).
pub(crate) fn hir_to_full_dfa(hir: &Hir) -> Result<Dfa, RegexError> {
    let mut nfa = Nfa::new();
    let (s, e) = build_hir(hir, &mut nfa)?;
    nfa.eps(nfa.start, s);
    nfa.eps(e, nfa.accept);
    Ok(determinize(&nfa, MAX_DFA_STATES, false)?)
}

/// Determinize a regex HIR in search mode (Python `re.search`): the
/// pattern matches anywhere in the string; `$` matches before a final
/// newline as well as at end of text.
pub(crate) fn hir_to_search_dfa(hir: &Hir) -> Result<Dfa, RegexError> {
    let mut nfa = Nfa::new();
    let pre = nfa.state();
    let post = nfa.state();
    let (s, e) = build_hir(hir, &mut nfa)?;
    nfa.eps(nfa.start, pre);
    nfa.eps(nfa.start, s);
    nfa.char(pre, UNIVERSE.to_vec(), pre);
    nfa.eps(pre, s);
    nfa.eps(e, post);
    nfa.char(post, UNIVERSE.to_vec(), post);
    nfa.eps(post, nfa.accept);
    Ok(determinize(&nfa, MAX_DFA_STATES, true)?)
}

/// The search-mode DFA for a JSON Schema `pattern`, memoized by the
/// pattern text: the same pattern across schemas (or properties) reuses
/// one automaton (and one emitted rule set).
pub(crate) fn pattern_search_dfa(pattern: &str) -> Result<Arc<Dfa>, RegexError> {
    type PatternCache = Mutex<HashMap<String, Result<Arc<Dfa>, RegexError>>>;
    static CACHE: OnceLock<PatternCache> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(map) = cache.lock() {
        if let Some(hit) = map.get(pattern) {
            return hit.clone();
        }
    }
    let built = (|| -> Result<Arc<Dfa>, RegexError> {
        let hir = parse_pattern(pattern)?;
        Ok(Arc::new(hir_to_search_dfa(&hir)?))
    })();
    if let Ok(mut map) = cache.lock() {
        if map.len() >= 512 {
            map.clear();
        }
        map.insert(pattern.to_string(), built.clone());
    }
    built
}

/// The full-match DFA for a standalone regex.
pub(crate) fn regex_full_dfa(pattern: &str) -> Result<Dfa, RegexError> {
    let hir = parse_pattern(pattern)?;
    hir_to_full_dfa(&hir)
}

/// A pattern whose regex HIR lies in the PEG-deterministic subset the
/// lowering renders straight from the syntax tree instead of through
/// the deterministic automaton. Keeping counted repetitions as counted
/// repetitions (`{162}` -> `162( ... )`) avoids the long reset chains a
/// determinized search automaton emits, which bloat the source and
/// stress the PARG compiler's recursive rule-tree walk.
#[derive(Debug, Clone)]
pub(crate) struct DirectPattern {
    hir: Hir,
}

/// Split a top-level `^` / `$` anchor off a pattern HIR. Returns
/// `(start_anchored, end_anchored, body_parts)`.
fn split_anchors(hir: &Hir) -> (bool, bool, Vec<&Hir>) {
    match hir.kind() {
        HirKind::Concat(items) => {
            let mut lo = 0usize;
            let mut hi = items.len();
            let mut start = false;
            let mut end = false;
            if let Some(first) = items.first() {
                if matches!(first.kind(), HirKind::Look(HirLook::Start)) {
                    start = true;
                    lo = 1;
                }
            }
            if hi > lo {
                if let Some(last) = items.last() {
                    if matches!(last.kind(), HirKind::Look(HirLook::End)) {
                        end = true;
                        hi -= 1;
                    }
                }
            }
            (start, end, items[lo..hi].iter().collect())
        }
        HirKind::Look(HirLook::Start) => (true, false, Vec::new()),
        HirKind::Look(HirLook::End) => (false, true, Vec::new()),
        _ => (false, false, vec![hir]),
    }
}

/// The decoded ranges of a single-character HIR atom (literal char,
/// Unicode class, through captures).
fn single_char_ranges(hir: &Hir) -> Option<Vec<Range>> {
    match hir.kind() {
        HirKind::Literal(literal) => {
            let text = std::str::from_utf8(&literal.0).ok()?;
            let mut chars = text.chars();
            let ch = chars.next()?;
            if chars.next().is_some() {
                return None;
            }
            Some(vec![(ch as u32, ch as u32)])
        }
        HirKind::Class(Class::Unicode(unicode)) => Some(
            unicode
                .iter()
                .map(|r| (r.start() as u32, r.end() as u32))
                .collect(),
        ),
        HirKind::Capture(capture) => single_char_ranges(&capture.sub),
        _ => None,
    }
}

/// Whether the direct emitter can render `hir`; `tail` allows a
/// trailing greedy range/unbounded repetition of one character class
/// (safe when nothing follows it).
fn peg_supported(hir: &Hir, tail: bool) -> bool {
    match hir.kind() {
        HirKind::Empty => true,
        HirKind::Literal(literal) => std::str::from_utf8(&literal.0).is_ok(),
        HirKind::Class(Class::Unicode(_)) => true,
        HirKind::Class(Class::Bytes(_)) => false,
        HirKind::Capture(capture) => peg_supported(&capture.sub, tail),
        HirKind::Concat(items) => {
            let last = items.len().saturating_sub(1);
            items
                .iter()
                .enumerate()
                .all(|(index, item)| peg_supported(item, tail && index == last))
        }
        HirKind::Repetition(rep) => {
            if single_char_ranges(&rep.sub).is_some() {
                (rep.min == 0 && rep.max == Some(0)) || rep.max == Some(rep.min) || tail
            } else {
                rep.max == Some(rep.min) && peg_supported(&rep.sub, false)
            }
        }
        HirKind::Alternation(_) | HirKind::Look(_) => false,
    }
}

/// Whether the HIR can match the empty string.
fn hir_nullable(hir: &Hir) -> bool {
    match hir.kind() {
        HirKind::Empty | HirKind::Look(_) => true,
        HirKind::Literal(literal) => literal.0.is_empty(),
        HirKind::Class(_) => false,
        HirKind::Capture(capture) => hir_nullable(&capture.sub),
        HirKind::Concat(items) => items.iter().all(hir_nullable),
        HirKind::Alternation(items) => items.iter().any(hir_nullable),
        HirKind::Repetition(rep) => rep.min == 0 || hir_nullable(&rep.sub),
    }
}

/// Parse `pattern` and return the direct pattern when its HIR is in the
/// PEG-deterministic subset; `Ok(None)` means the DFA path handles it.
pub(crate) fn direct_pattern(pattern: &str) -> Result<Option<DirectPattern>, RegexError> {
    let hir = parse_pattern(pattern)?;
    let (start, end, parts) = split_anchors(&hir);
    // Unanchored start with a trailing `$` needs an end-of-string test
    // the direct emitter cannot express: the DFA path owns it.
    if end && !start {
        return Ok(None);
    }
    let supported = match parts.split_last() {
        None => true,
        Some((last, rest)) => {
            rest.iter().all(|part| peg_supported(part, false)) && peg_supported(last, true)
        }
    };
    if !supported {
        return Ok(None);
    }
    Ok(Some(DirectPattern { hir }))
}

/// Emit one PEG-deterministic HIR node in JSON-text character
/// encoding. `tail` allows a trailing greedy range/unbounded count.
fn emit_peg_expr(hir: &Hir, grammar: &mut Grammar, tail: bool) -> Option<Expr> {
    match hir.kind() {
        HirKind::Empty => Some(Expr::Empty),
        HirKind::Literal(literal) => {
            let text = std::str::from_utf8(&literal.0).ok()?;
            let mut parts = Vec::new();
            for ch in text.chars() {
                let code = ch as u32;
                parts.push(transition_char_expr(&[(code, code)], grammar));
            }
            Some(Expr::seq(parts))
        }
        HirKind::Class(Class::Unicode(unicode)) => {
            let ranges: Vec<Range> = unicode
                .iter()
                .map(|r| (r.start() as u32, r.end() as u32))
                .collect();
            Some(transition_char_expr(&ranges, grammar))
        }
        HirKind::Class(Class::Bytes(_)) => None,
        HirKind::Capture(capture) => emit_peg_expr(&capture.sub, grammar, tail),
        HirKind::Concat(items) => {
            let last = items.len().saturating_sub(1);
            let mut parts = Vec::new();
            for (index, item) in items.iter().enumerate() {
                parts.push(emit_peg_expr(item, grammar, tail && index == last)?);
            }
            Some(Expr::seq(parts))
        }
        HirKind::Repetition(rep) => {
            if let Some(ranges) = single_char_ranges(&rep.sub) {
                if rep.min == 0 && rep.max == Some(0) {
                    return Some(Expr::Empty);
                }
                let inner = transition_char_expr(&ranges, grammar);
                if rep.max == Some(rep.min) {
                    Some(Expr::Rep {
                        inner: Box::new(inner),
                        min: rep.min,
                        max: Some(rep.min),
                    })
                } else if tail {
                    Some(Expr::Rep {
                        inner: Box::new(inner),
                        min: rep.min,
                        max: rep.max,
                    })
                } else {
                    None
                }
            } else if rep.max == Some(rep.min) {
                if rep.min == 0 {
                    return Some(Expr::Empty);
                }
                let inner = emit_peg_expr(&rep.sub, grammar, false)?;
                Some(Expr::Rep {
                    inner: Box::new(inner),
                    min: rep.min,
                    max: Some(rep.min),
                })
            } else {
                None
            }
        }
        HirKind::Alternation(_) | HirKind::Look(_) => None,
    }
}

/// Emit the direct JSON-string content expression for the pattern:
/// the encoded-character language of the strings the pattern matches
/// in search semantics (Python `re.search`; `$` also matches before a
/// final newline).
pub(crate) fn direct_search_expr(direct: &DirectPattern, grammar: &mut Grammar) -> Option<Expr> {
    let (start, end, parts) = split_anchors(&direct.hir);
    if end && !start {
        return None;
    }
    let last = parts.len().saturating_sub(1);
    let mut expr_parts = Vec::with_capacity(parts.len());
    for (index, part) in parts.iter().enumerate() {
        expr_parts.push(emit_peg_expr(part, grammar, index == last)?);
    }
    let body = Expr::seq(expr_parts);
    if start && end {
        // `^body$`: the whole string matches `body`; Python's `$` also
        // accepts one trailing newline. The caller's closing quote
        // pins the end of the string content.
        let newline = transition_char_expr(&[(0x0A, 0x0A)], grammar);
        return Some(Expr::seq(vec![body, Expr::optional(newline)]));
    }
    let jchar = json_char_ref(grammar);
    if start {
        // `^body`: the match starts at the beginning; the rest is free.
        return Some(Expr::seq(vec![
            body,
            Expr::Rep {
                inner: Box::new(jchar),
                min: 0,
                max: None,
            },
        ]));
    }
    // Unanchored search: scan one decoded character at a time until
    // the (deterministic, greedy-safe) body matches, consume it, then
    // the rest of the string is free.
    if parts.iter().all(|part| hir_nullable(part)) {
        return Some(Expr::Rep {
            inner: Box::new(jchar),
            min: 0,
            max: None,
        });
    }
    let scan_step = Expr::seq(vec![
        Expr::Pred {
            positive: false,
            inner: Box::new(body.clone()),
        },
        jchar.clone(),
    ]);
    Some(Expr::seq(vec![
        Expr::Rep {
            inner: Box::new(scan_step),
            min: 0,
            max: None,
        },
        body,
        Expr::Rep {
            inner: Box::new(jchar),
            min: 0,
            max: None,
        },
    ]))
}

/// Render a full-match regex as a standalone PARG grammar source.
pub(crate) fn regex_source(pattern: &str) -> Result<String, RegexError> {
    let dfa = regex_full_dfa(pattern)?;
    let mut grammar = Grammar::new();
    let main = grammar.fresh("main");
    let expr = super::automaton::dfa_to_expr(&dfa, &mut grammar, "q").unwrap_or_else(Expr::never);
    grammar.define(&main, expr);
    Ok(grammar.source("Regex", &main))
}

/// The alternation parts of the JSON-text spelling of a normalized
/// decoded character class: a raw character when JSON allows it
/// literally, the short escapes, `\uXXXX` (one union automaton over the
/// BMP ranges), and surrogate-pair rectangles for the astral ranges
/// (grouped by low-surrogate range).
fn encode_class_parts(normalized: &[Range]) -> Vec<Expr> {
    let mut branches: Vec<Expr> = Vec::new();
    // Raw characters: everything except the control range and the two
    // characters JSON requires escaped.
    let raw: Vec<Range> =
        super::expr::intersect_ranges(normalized, &[(0x20, 0x21), (0x23, 0x5B), (0x5D, 0x10FFFF)]);
    if !raw.is_empty() {
        branches.push(Expr::class(&raw));
    }
    // Short escapes.
    let short: [(u32, &str); 8] = [
        (0x22, "\\\""),
        (0x5C, "\\\\"),
        (0x2F, "\\/"),
        (0x08, "\\b"),
        (0x0C, "\\f"),
        (0x0A, "\\n"),
        (0x0D, "\\r"),
        (0x09, "\\t"),
    ];
    for (code, text) in short {
        if super::expr::ranges_contain(normalized, code) {
            branches.push(Expr::lit(text));
        }
    }
    // \uXXXX for the BMP part: one union automaton over the whole set
    // (grouped by leading nibble), not one expansion per range.
    let bmp = super::expr::intersect_ranges(normalized, &[(0, 0xD7FF), (0xE000, 0xFFFF)]);
    if let Some(hex) = hex4_union(&bmp, 12) {
        branches.push(Expr::seq(vec![
            Expr::Class(vec![(0x5C, 0x5C)]),
            Expr::lit("u"),
            hex,
        ]));
    }
    // Surrogate pairs for the astral part.
    let astral = super::expr::intersect_ranges(normalized, &[(0x10000, 0x10FFFF)]);
    branches.extend(utf16_pair_branches(&astral));
    branches
}

/// Render a class of decoded characters as the JSON text spellings of
/// those characters (the exact encoding grammar: a raw character when
/// JSON allows it literally, the short escapes, `\uXXXX`, and surrogate
/// pairs for astral characters).
#[cfg(test)]
pub(crate) fn encode_class_expr(ranges: &[Range]) -> Expr {
    let normalized = super::expr::normalize_ranges(ranges);
    if normalized.is_empty() {
        return Expr::never();
    }
    Expr::alt(encode_class_parts(&normalized))
}

/// The shared encoding for a class, with long alternations split into
/// interned chunk rules: the PARG compiler's alternatives lint compares
/// a rule's top-level branches pairwise, so a large class must not be a
/// single flat alternation. The chunk rules are ordered choices of
/// disjoint spellings — the same language.
pub(crate) fn encode_class_shared(ranges: &[Range], grammar: &mut Grammar) -> Expr {
    let normalized = super::expr::normalize_ranges(ranges);
    if normalized.is_empty() {
        return Expr::never();
    }
    let parts = encode_class_parts(&normalized);
    if parts.len() <= 16 {
        return grammar.intern("ec", Expr::alt(parts));
    }
    let mut refs: Vec<Expr> = Vec::new();
    for chunk in parts.chunks(16) {
        refs.push(grammar.intern("ec", Expr::alt(chunk.to_vec())));
    }
    grammar.intern("ec", Expr::alt(refs))
}

/// The shared rule for one JSON-text spelling of any decoded
/// character (the universe): reserved under one grammar key so every
/// consumer (string content, key transitions, the length lookahead, the
/// schema walker) refers to the same rule.
pub(crate) fn json_char_ref(grammar: &mut Grammar) -> Expr {
    let (name, fresh) = grammar.reserve("jc", "enc:universe");
    if fresh {
        let body = encode_class_shared(&UNIVERSE, grammar);
        grammar.define(&name, body);
    }
    Expr::Ref(name)
}

/// The expression for one JSON-text spelling of a decoded character in
/// `ranges`. When the complement is a handful of single characters
/// (the usual DFA/classifier transition: "any character except these")
/// the expression is a negative lookahead over the excluded spellings
/// followed by the shared `json_char_ref` rule — compact and exact;
/// otherwise the positive encoding is interned as a shared rule.
pub(crate) fn transition_char_expr(ranges: &[Range], grammar: &mut Grammar) -> Expr {
    let normalized = super::expr::normalize_ranges(ranges);
    if normalized.is_empty() {
        return Expr::never();
    }
    let complement = super::expr::complement_ranges(&normalized);
    if complement.is_empty() {
        return json_char_ref(grammar);
    }
    if complement.len() <= 16 && complement.iter().all(|&(lo, hi)| lo == hi) {
        let excluded = encode_class_shared(&complement, grammar);
        let jc = json_char_ref(grammar);
        return grammar.intern(
            "ec",
            Expr::seq(vec![
                Expr::Pred {
                    positive: false,
                    inner: Box::new(excluded),
                },
                jc,
            ]),
        );
    }
    encode_class_shared(&normalized, grammar)
}

/// The hex-digit class for nibble values `lo..=hi`, accepting both
/// letter cases (JSON hex digits are case-insensitive).
fn nibble_class(lo: u8, hi: u8) -> Expr {
    let mut ranges: Vec<Range> = Vec::new();
    for v in lo..=hi {
        if v < 10 {
            let c = 0x30 + v as u32;
            ranges.push((c, c));
        } else {
            let up = 0x41 + (v - 10) as u32;
            let low = 0x61 + (v - 10) as u32;
            ranges.push((up, up));
            ranges.push((low, low));
        }
    }
    Expr::class(&ranges)
}

/// The fixed-length sequence of `digits` unconstrained hex digits
/// (both cases allowed).
fn hex_any(digits: u32) -> Expr {
    let mut parts = Vec::new();
    for _ in 0..digits {
        parts.push(nibble_class(0, 15));
    }
    Expr::seq(parts)
}

/// The character class of the hex digits whose nibble values are in
/// `digits`.
fn nibble_set(digits: &[u8]) -> Expr {
    let mut ranges: Vec<Range> = Vec::new();
    for &v in digits {
        if v < 10 {
            let c = 0x30 + v as u32;
            ranges.push((c, c));
        } else {
            let up = 0x41 + (v - 10) as u32;
            let low = 0x61 + (v - 10) as u32;
            ranges.push((up, up));
            ranges.push((low, low));
        }
    }
    Expr::class(&ranges)
}

/// Sort and merge numeric ranges over `0..=max` (hex-digit values are
/// plain numbers here — the surrogate gap is not a hole in a hex
/// spelling, `\ud83d` is a valid escape spelling).
fn normalize_numeric(ranges: &[Range], max: u32) -> Vec<Range> {
    let mut clipped: Vec<Range> = ranges
        .iter()
        .filter(|r| r.0 <= r.1)
        .filter_map(|&(lo, hi)| {
            let lo = lo.min(max);
            let hi = hi.min(max);
            if lo <= hi {
                Some((lo, hi))
            } else {
                None
            }
        })
        .collect();
    clipped.sort_unstable();
    let mut out: Vec<Range> = Vec::with_capacity(clipped.len());
    for (lo, hi) in clipped {
        if let Some(last) = out.last_mut() {
            if lo <= last.1.saturating_add(1) {
                if hi > last.1 {
                    last.1 = hi;
                }
                continue;
            }
        }
        out.push((lo, hi));
    }
    out
}

/// The union of the 4-hex-digit spellings of every code point in
/// `ranges` (normalized within `0..2^(shift+4)`), grouped by leading
/// nibble so sub-ranges sharing a suffix share one branch.
fn hex4_union(ranges: &[Range], shift: u32) -> Option<Expr> {
    if ranges.is_empty() {
        return None;
    }
    let max = (1u32 << (shift + 4)) - 1;
    let ranges = normalize_numeric(ranges, max);
    if ranges.is_empty() {
        return None;
    }
    if ranges.len() == 1 && ranges[0].0 == 0 && ranges[0].1 >= max {
        return Some(hex_any(shift / 4 + 1));
    }
    if shift == 0 {
        let mut digits: Vec<u8> = Vec::new();
        for &(lo, hi) in &ranges {
            for v in lo..=hi.min(15) {
                digits.push(v as u8);
            }
        }
        digits.sort_unstable();
        digits.dedup();
        if digits.is_empty() {
            return None;
        }
        if digits.len() == 16 {
            return Some(nibble_class(0, 15));
        }
        return Some(nibble_set(&digits));
    }
    let span = 1u32 << shift;
    let mask = span - 1;
    let mut per_digit: Vec<(u8, Vec<Range>)> = Vec::new();
    for &(lo, hi) in &ranges {
        let first = lo >> shift;
        let last = hi >> shift;
        for d in first..=last {
            let sub_lo = if d == first { lo & mask } else { 0 };
            let sub_hi = if d == last { hi & mask } else { mask };
            match per_digit.iter_mut().find(|(digit, _)| *digit as u32 == d) {
                Some((_, list)) => list.push((sub_lo, sub_hi)),
                None => per_digit.push((d as u8, vec![(sub_lo, sub_hi)])),
            }
        }
    }
    let mut groups: Vec<(Vec<Range>, Vec<u8>)> = Vec::new();
    for (digit, list) in per_digit {
        let canon = normalize_numeric(&list, mask);
        match groups.iter_mut().find(|(existing, _)| *existing == canon) {
            Some((_, digits)) => digits.push(digit),
            None => groups.push((canon, vec![digit])),
        }
    }
    let mut branches: Vec<Expr> = Vec::new();
    for (canon, digits) in groups {
        let head = if digits.len() == 1 {
            nibble_class(digits[0], digits[0])
        } else {
            nibble_set(&digits)
        };
        let tail = hex4_union(&canon, shift - 4)?;
        branches.push(Expr::seq(vec![head, tail]));
    }
    match branches.len() {
        0 => None,
        1 => branches.pop(),
        _ => Some(Expr::Alt(branches)),
    }
}

/// The language of four hex digits spelling the code points `lo..=hi`
/// (both cases allowed); prefix-free alternation (test handle — the
/// class encoder uses [`hex4_union`] directly).
#[cfg(test)]
pub(crate) fn hex4_expr(lo: u32, hi: u32) -> Expr {
    if lo > hi {
        return Expr::never();
    }
    hex4_union(&[(lo, hi)], 12).unwrap_or_else(Expr::never)
}

/// The surrogate-pair spellings of the astral code point ranges
/// `astral` (normalized within `0x10000..=0x10FFFF`), as rectangle
/// groups: pieces with the same low-surrogate range share one branch
/// whose high range is the union automaton over their high surrogates.
fn utf16_pair_branches(astral: &[Range]) -> Vec<Expr> {
    let mut rects: Vec<(u32, u32, u32, u32)> = Vec::new();
    for &(lo, hi) in astral {
        let a = lo - 0x10000;
        let b = hi - 0x10000;
        let h_lo = 0xD800 + (a >> 10);
        let h_hi = 0xD800 + (b >> 10);
        let l_lo = 0xDC00 + (a & 0x3FF);
        let l_hi = 0xDC00 + (b & 0x3FF);
        if h_lo == h_hi {
            rects.push((h_lo, h_lo, l_lo, l_hi));
        } else {
            rects.push((h_lo, h_lo, l_lo, 0xDFFF));
            if h_lo < h_hi - 1 {
                rects.push((h_lo + 1, h_hi - 1, 0xDC00, 0xDFFF));
            }
            rects.push((h_hi, h_hi, 0xDC00, l_hi));
        }
    }
    let mut groups: Vec<((u32, u32), Vec<Range>)> = Vec::new();
    for (h_lo, h_hi, l_lo, l_hi) in rects {
        let low = (l_lo, l_hi);
        match groups.iter_mut().find(|(existing, _)| *existing == low) {
            Some((_, highs)) => highs.push((h_lo, h_hi)),
            None => groups.push((low, vec![(h_lo, h_hi)])),
        }
    }
    groups.sort_unstable_by_key(|(low, _)| *low);
    let mut out = Vec::new();
    for (low, highs) in groups {
        let merged = normalize_numeric(&highs, 0xDBFF);
        let Some(h_expr) = hex4_union(&merged, 12) else {
            continue;
        };
        let Some(l_expr) = hex4_union(&[(low.0, low.1)], 12) else {
            continue;
        };
        out.push(Expr::seq(vec![
            Expr::Class(vec![(0x5C, 0x5C)]),
            Expr::lit("u"),
            h_expr,
            Expr::Class(vec![(0x5C, 0x5C)]),
            Expr::lit("u"),
            l_expr,
        ]));
    }
    out
}

/// The JSON string-content expression for a decoded-character DFA.
/// Returns `Expr::Empty` when the content language is exactly {ε}.
pub(crate) fn json_string_content_expr(decoded: &Dfa, grammar: &mut Grammar, prefix: &str) -> Expr {
    let n = decoded.states.len();
    let mut coreach = vec![false; n];
    for (s, state) in decoded.states.iter().enumerate() {
        if state.accept {
            coreach[s] = true;
        }
    }
    loop {
        let mut changed = false;
        for (s, state) in decoded.states.iter().enumerate() {
            if coreach[s] {
                continue;
            }
            if state.trans.iter().any(|&(_, _, t)| coreach[t]) {
                coreach[s] = true;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    if !coreach[decoded.start] {
        return Expr::never();
    }
    let terminal: Vec<bool> = (0..n)
        .map(|s| {
            decoded.states[s].accept && !decoded.states[s].trans.iter().any(|&(_, _, t)| coreach[t])
        })
        .collect();
    // Names: only non-terminal co-reachable states get rules; the start
    // state always gets one unless the whole language is {ε}.
    let mut names: Vec<Option<String>> = vec![None; n];
    for s in 0..n {
        if coreach[s] && !terminal[s] {
            names[s] = Some(grammar.fresh(prefix));
        }
    }
    for s in 0..n {
        if !coreach[s] || terminal[s] {
            continue;
        }
        let state = &decoded.states[s];
        let mut order: Vec<usize> = Vec::new();
        let mut grouped: std::collections::HashMap<usize, Vec<Range>> =
            std::collections::HashMap::new();
        for &(lo, hi, t) in &state.trans {
            if !coreach[t] {
                continue;
            }
            grouped.entry(t).or_default().push((lo, hi));
            if !order.contains(&t) {
                order.push(t);
            }
        }
        let mut branches: Vec<Expr> = Vec::new();
        for t in order {
            let ranges = super::expr::normalize_ranges(&grouped[&t]);
            let enc = transition_char_expr(&ranges, grammar);
            if terminal[t] {
                branches.push(enc);
            } else {
                let target = names[t].clone().expect("co-reachable state has a rule");
                branches.push(Expr::seq(vec![enc, Expr::Ref(target)]));
            }
        }
        let alt = Expr::alt(branches);
        let body = if state.accept {
            Expr::optional(alt)
        } else {
            alt
        };
        let name = names[s].clone().expect("co-reachable state has a rule");
        grammar.define(&name, body);
    }
    let Some(start_name) = names[decoded.start].clone() else {
        // The start state is terminal-accept: the language is {ε}.
        return Expr::Empty;
    };
    Expr::Ref(start_name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn accepts(dfa: &Dfa, text: &str) -> bool {
        dfa.accepts(text)
    }

    #[test]
    fn literal_and_alternation_and_repetition() {
        let dfa = regex_full_dfa("(ab|cd)+").unwrap();
        assert!(accepts(&dfa, "ab"));
        assert!(accepts(&dfa, "abcdab"));
        assert!(!accepts(&dfa, ""));
        assert!(!accepts(&dfa, "ac"));
    }

    #[test]
    fn prefix_alternation_is_exact_under_full_match() {
        // PEG ordered choice would reject "foobar" for `foo|foobar`;
        // the automaton cannot.
        let dfa = regex_full_dfa("foo|foobar").unwrap();
        assert!(accepts(&dfa, "foo"));
        assert!(accepts(&dfa, "foobar"));
        assert!(!accepts(&dfa, "fooba"));
        let dfa = regex_full_dfa("^(foo|foobar)$").unwrap();
        assert!(accepts(&dfa, "foobar"));
    }

    #[test]
    fn classes_and_unicode() {
        let dfa = regex_full_dfa(r"^[0-9]{2,3}$").unwrap();
        assert!(accepts(&dfa, "12") && accepts(&dfa, "123"));
        assert!(!accepts(&dfa, "1") && !accepts(&dfa, "1234") && !accepts(&dfa, "1a"));
        let dfa = regex_full_dfa(r"^\p{L}+$").unwrap();
        assert!(accepts(&dfa, "héllo"));
        assert!(!accepts(&dfa, "hello1"));
        let dfa = regex_full_dfa(r"^.$").unwrap();
        assert!(accepts(&dfa, "é") && accepts(&dfa, "\r"));
        assert!(!accepts(&dfa, "\n"));
    }

    #[test]
    fn lookaround_and_backreferences_are_named() {
        for (pattern, needle) in [
            (r"^(?!foo)", "look-around"),
            (r"(?<=a)b", "look-around"),
            (r"([a-z])\1", "back-reference"),
        ] {
            let err = regex_full_dfa(pattern).expect_err("must reject");
            match err {
                RegexError::Unsupported(message) => assert!(
                    message.contains(needle),
                    "{pattern}: {message} should name {needle}"
                ),
                other => panic!("{pattern}: unexpected {other:?}"),
            }
        }
    }

    #[test]
    fn search_semantics_with_python_dollar() {
        let dfa = pattern_search_dfa("a$").unwrap();
        assert!(accepts(&dfa, "a"));
        assert!(
            accepts(&dfa, "a\n"),
            "Python `$` matches before final newline"
        );
        assert!(accepts(&dfa, "xa"));
        assert!(accepts(&dfa, "xa\n"));
        assert!(!accepts(&dfa, "a\nb"));
        assert!(!accepts(&dfa, "ab"));
        let dfa = pattern_search_dfa("^ab").unwrap();
        assert!(accepts(&dfa, "ab") && accepts(&dfa, "abc"));
        assert!(!accepts(&dfa, "xab"));
        let dfa = pattern_search_dfa("^[0-9]+$").unwrap();
        assert!(accepts(&dfa, "123"));
        assert!(!accepts(&dfa, "12a"));
        assert!(accepts(&dfa, "12\n"));
    }

    #[test]
    fn word_boundaries() {
        let dfa = pattern_search_dfa(r"\bcat\b").unwrap();
        assert!(accepts(&dfa, "cat") && accepts(&dfa, "a cat!"));
        assert!(!accepts(&dfa, "concatenate"));
        let dfa = pattern_search_dfa(r"\Bcat").unwrap();
        assert!(accepts(&dfa, "concat"));
        assert!(!accepts(&dfa, "cat"));
    }

    #[test]
    fn encoding_spellings_are_exact() {
        // The encoding of 'A' accepts the raw char and the \u spellings
        // in both hex cases.
        let mut grammar = Grammar::new();
        let expr = encode_class_expr(&[('A' as u32, 'A' as u32)]);
        let name = grammar.fresh("e");
        grammar.define(&name, expr);
        let src = grammar.source("T", &name);
        let envelope = crate::parg::frontend::envelope::compile_source(&src).unwrap();
        let artifact =
            crate::PargArtifact::from_json(&serde_json::to_string(&envelope).unwrap()).unwrap();
        for (text, want) in [
            ("A", true),
            ("\\u0041", true),
            ("\\u0041", true),
            ("\\u0041", true),
            ("\\x41", false),
            ("a", false),
        ] {
            assert_eq!(artifact.parse_shape("main", text).is_ok(), want, "{text:?}");
        }
    }

    #[test]
    fn hex_range_alternation_is_prefix_free_and_exact() {
        for (lo, hi) in [
            (0u32, 0u32),
            (0x0009, 0x000B),
            (0x00A0, 0x00FF),
            (0xD7FF, 0xE000),
            (0, 0xFFFF),
        ] {
            let mut grammar = Grammar::new();
            let expr = hex4_expr(lo, hi);
            let name = grammar.fresh("h");
            grammar.define(&name, expr);
            let src = grammar.source("T", &name);
            let envelope = crate::parg::frontend::envelope::compile_source(&src).unwrap();
            let artifact =
                crate::PargArtifact::from_json(&serde_json::to_string(&envelope).unwrap()).unwrap();
            for v in [lo, hi, (lo + hi) / 2] {
                let lower = format!("{v:04x}");
                let upper = format!("{v:04X}");
                assert!(
                    artifact.parse_shape("main", &lower).is_ok(),
                    "{v:#x} {lower}\n{src}"
                );
                assert!(
                    artifact.parse_shape("main", &upper).is_ok(),
                    "{v:#x} {upper}\n{src}"
                );
            }
            if lo > 0 {
                assert!(artifact
                    .parse_shape("main", &format!("{:04x}", lo - 1))
                    .is_err());
            }
            if hi < 0xFFFF {
                assert!(artifact
                    .parse_shape("main", &format!("{:04x}", hi + 1))
                    .is_err());
            }
        }
    }
}
