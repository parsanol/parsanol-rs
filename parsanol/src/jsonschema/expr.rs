//! The PARG expression tree and source emitter behind the JSON Schema
//! lowering (rs#1227).
//!
//! The lowering builds rules as [`Expr`] values and renders them to PARG
//! source text; [`crate::parg::frontend::envelope::compile_source`] then
//! compiles that source into a checksummed artifact envelope — the same
//! compiler every runtime loads, so the lowered grammar is a PARG
//! artifact like any other.

use std::collections::HashMap;
use std::fmt::Write as _;

/// An inclusive code point range.
pub(crate) type Range = (u32, u32);

/// The code point universe of the engine's `char` domain (Unicode scalar
/// values: the surrogate range is not a `char`).
pub(crate) const UNIVERSE: [Range; 2] = [(0, 0xD7FF), (0xE000, 0x10FFFF)];

/// Normalize a range list: clip to the universe, sort, merge overlapping
/// and adjacent ranges.
pub(crate) fn normalize_ranges(ranges: &[Range]) -> Vec<Range> {
    let mut clipped: Vec<Range> = Vec::new();
    for &(lo, hi) in ranges {
        if lo > hi {
            continue;
        }
        for &(ulo, uhi) in &UNIVERSE {
            let l = lo.max(ulo);
            let h = hi.min(uhi);
            if l <= h {
                clipped.push((l, h));
            }
        }
    }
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

/// Whether `c` is inside the normalized range list.
pub(crate) fn ranges_contain(ranges: &[Range], c: u32) -> bool {
    ranges
        .binary_search_by(|&(lo, hi)| {
            if c < lo {
                std::cmp::Ordering::Greater
            } else if c > hi {
                std::cmp::Ordering::Less
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_ok()
}

/// The complement of a range list within the code point universe.
pub(crate) fn complement_ranges(ranges: &[Range]) -> Vec<Range> {
    let normalized = normalize_ranges(ranges);
    let mut out: Vec<Range> = Vec::new();
    for &(ulo, uhi) in &UNIVERSE {
        let mut cursor = ulo;
        for &(lo, hi) in &normalized {
            let l = lo.max(ulo);
            let h = hi.min(uhi);
            if l > h {
                continue;
            }
            if cursor < l {
                out.push((cursor, l - 1));
            }
            if h >= cursor {
                cursor = h.saturating_add(1);
            }
            if cursor > uhi {
                break;
            }
        }
        if cursor <= uhi {
            out.push((cursor, uhi));
        }
    }
    out
}

/// The intersection of two normalized range lists.
pub(crate) fn intersect_ranges(a: &[Range], b: &[Range]) -> Vec<Range> {
    let mut out = Vec::new();
    let (mut i, mut j) = (0usize, 0usize);
    while i < a.len() && j < b.len() {
        let lo = a[i].0.max(b[j].0);
        let hi = a[i].1.min(b[j].1);
        if lo <= hi {
            out.push((lo, hi));
        }
        if a[i].1 < b[j].1 {
            i += 1;
        } else {
            j += 1;
        }
    }
    out
}

/// A PARG expression node.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum Expr {
    /// The builtin `ANY`: any single character.
    Any,
    /// A literal string (only printable-safe text: the constructor
    /// [`Expr::lit`] splits anything else into classes).
    Lit(String),
    /// A set of code points, emitted as `%x` atoms (alternated when the
    /// set needs more than one range).
    Class(Vec<Range>),
    /// A reference to a named rule.
    Ref(String),
    /// A sequence.
    Seq(Vec<Expr>),
    /// An ordered choice. A leading [`Expr::Empty`] marks the choice as
    /// optional — emitted bracketed (`[ rest... ]`).
    Alt(Vec<Expr>),
    /// A bounded repetition: `min*max( inner )`.
    Rep {
        /// The repeated expression.
        inner: Box<Expr>,
        /// The minimum count.
        min: u32,
        /// The maximum count (`None` = unbounded).
        max: Option<u32>,
    },
    /// A positive (`&`) or negative (`!`) lookahead.
    Pred {
        /// `true` for `&x`, `false` for `!x`.
        positive: bool,
        /// The guarded expression.
        inner: Box<Expr>,
    },
    /// The empty string (ε). Only legal as the first branch of an
    /// [`Expr::Alt`] (rendered as an optional bracket) or inside a
    /// [`Expr::Seq`] (dropped); a bare empty rule body is never emitted.
    Empty,
}

impl Expr {
    /// A literal expression for arbitrary text: safe printable ASCII is
    /// emitted as one single-character string atom per character;
    /// everything else is split into class atoms so a literal can never
    /// confuse the PARG lexer. Single-character atoms are also what the
    /// mask oracle can split across vocabulary tokens (a multi-character
    /// `Atom::Str` is atomic for masking).
    pub(crate) fn lit(text: &str) -> Expr {
        let mut parts: Vec<Expr> = Vec::new();
        for ch in text.chars() {
            let safe = ch.is_ascii_graphic() && ch != '"' && ch != '\\';
            if safe {
                parts.push(Expr::Lit(ch.to_string()));
            } else {
                parts.push(Expr::Class(vec![(ch as u32, ch as u32)]));
            }
        }
        match parts.len() {
            0 => Expr::Empty,
            1 => parts.pop().unwrap(),
            _ => Expr::Seq(parts),
        }
    }

    /// The normalized class expression for a range list; `Any` when the
    /// list is the whole universe.
    pub(crate) fn class(ranges: &[Range]) -> Expr {
        let normalized = normalize_ranges(ranges);
        if normalized == UNIVERSE || normalized == vec![(0, 0x10FFFF)] {
            return Expr::Any;
        }
        if normalized.is_empty() {
            return Expr::never();
        }
        Expr::Class(normalized)
    }

    /// A sequence, flattening nested sequences and dropping `Empty`.
    pub(crate) fn seq(items: Vec<Expr>) -> Expr {
        let mut flat = Vec::new();
        for item in items {
            match item {
                Expr::Empty => {}
                Expr::Seq(inner) => flat.extend(inner),
                other => flat.push(other),
            }
        }
        match flat.len() {
            0 => Expr::Empty,
            1 => flat.pop().unwrap(),
            _ => Expr::Seq(flat),
        }
    }

    /// An ordered choice, flattening nested alternations.
    pub(crate) fn alt(branches: Vec<Expr>) -> Expr {
        let mut flat = Vec::new();
        for branch in branches {
            match branch {
                Expr::Alt(inner) => flat.extend(inner),
                other => flat.push(other),
            }
        }
        match flat.len() {
            0 => Expr::never(),
            1 => flat.pop().unwrap(),
            _ => Expr::Alt(flat),
        }
    }

    /// `ε | inner`.
    pub(crate) fn optional(inner: Expr) -> Expr {
        match inner {
            Expr::Empty => Expr::Empty,
            Expr::Alt(branches) if branches.first() == Some(&Expr::Empty) => Expr::Alt(branches),
            Expr::Alt(mut branches) => {
                let mut out = Vec::with_capacity(branches.len() + 1);
                out.push(Expr::Empty);
                out.append(&mut branches);
                Expr::Alt(out)
            }
            other => Expr::Alt(vec![Expr::Empty, other]),
        }
    }

    /// The never-matching expression: `!( ANY ) ANY` — the negative
    /// lookahead only passes at end of input, where `ANY` fails.
    pub(crate) fn never() -> Expr {
        Expr::Seq(vec![
            Expr::Pred {
                positive: false,
                inner: Box::new(Expr::Any),
            },
            Expr::Any,
        ])
    }
}

/// Emit a rule body. `top` selects whether an alternation needs
/// parentheses (the body of a rule or a bracket does not).
fn emit_expr(expr: &Expr, out: &mut String, top: bool) {
    match expr {
        Expr::Any => out.push_str("ANY"),
        Expr::Lit(text) => emit_literal(text, out),
        Expr::Class(ranges) => emit_class(ranges, out),
        Expr::Ref(name) => out.push_str(name),
        Expr::Empty => {
            // Only reachable as a rule body: the never-matching optional
            // is the exact ε-only language.
            out.push_str("[ !( ANY ) ANY ]");
        }
        Expr::Seq(items) => {
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(' ');
                }
                match item {
                    Expr::Alt(_) => {
                        out.push_str("( ");
                        emit_expr(item, out, true);
                        out.push_str(" )");
                    }
                    other => emit_expr(other, out, false),
                }
            }
        }
        Expr::Alt(branches) => {
            if branches.first() == Some(&Expr::Empty) {
                let rest: Vec<&Expr> = branches[1..].iter().collect();
                out.push_str("[ ");
                if rest.is_empty() {
                    out.push_str("!( ANY ) ANY");
                } else {
                    for (index, branch) in rest.iter().enumerate() {
                        if index > 0 {
                            out.push_str(" / ");
                        }
                        emit_branch(branch, out);
                    }
                }
                out.push_str(" ]");
            } else {
                if !top {
                    out.push('(');
                }
                for (index, branch) in branches.iter().enumerate() {
                    if index > 0 {
                        out.push_str(" / ");
                    }
                    emit_branch(branch, out);
                }
                if !top {
                    out.push(')');
                }
            }
        }
        Expr::Rep { inner, min, max } => match (*min, *max) {
            (_, Some(0)) => {
                out.push_str("[ !( ANY ) ANY ]");
            }
            (0, None) => {
                out.push_str("*( ");
                emit_expr(inner, out, true);
                out.push_str(" )");
            }
            (1, None) => {
                out.push_str("1*( ");
                emit_expr(inner, out, true);
                out.push_str(" )");
            }
            (n, None) => {
                let _ = write!(out, "{n}*( ");
                emit_expr(inner, out, true);
                out.push_str(" )");
            }
            (0, Some(1)) => {
                out.push_str("[ ");
                emit_expr(inner, out, true);
                out.push_str(" ]");
            }
            (n, Some(m)) if n == m => {
                let _ = write!(out, "{n}( ");
                emit_expr(inner, out, true);
                out.push_str(" )");
            }
            (n, Some(m)) => {
                let _ = write!(out, "{n}*{m}( ");
                emit_expr(inner, out, true);
                out.push_str(" )");
            }
        },
        Expr::Pred { positive, inner } => {
            out.push(if *positive { '&' } else { '!' });
            out.push_str("( ");
            emit_expr(inner, out, true);
            out.push_str(" )");
        }
    }
}

/// Emit one alternative of a choice/optional bracket: compound branches
/// are parenthesized so precedence never depends on context.
fn emit_branch(branch: &Expr, out: &mut String) {
    match branch {
        Expr::Alt(_) | Expr::Seq(_) => {
            out.push_str("( ");
            emit_expr(branch, out, true);
            out.push_str(" )");
        }
        other => emit_expr(other, out, false),
    }
}

fn emit_literal(text: &str, out: &mut String) {
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            other => out.push(other),
        }
    }
    out.push('"');
}

fn hex_digits(code: u32) -> String {
    if code <= 0xFF {
        format!("{code:02X}")
    } else {
        format!("{code:X}")
    }
}

fn emit_hex(code: u32) -> String {
    format!("%x{}", hex_digits(code))
}

fn emit_class(ranges: &[Range], out: &mut String) {
    // A multi-range class is one PARG class node (`%x{…}`): the compiler
    // turns it into a single regex atom, so a large Unicode/JSON class
    // stays a handful of atoms instead of one atom per range (which
    // overflowed the engine's 16-bit atom ids and made huge classes
    // quadratic to compile).
    if ranges.len() == 1 {
        let (lo, hi) = ranges[0];
        if lo == hi {
            out.push_str(&emit_hex(lo));
        } else {
            let _ = write!(out, "{}-{}", emit_hex(lo), hex_digits(hi));
        }
        return;
    }
    out.push_str("%x{");
    for (index, &(lo, hi)) in ranges.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        if lo == hi {
            out.push_str(&hex_digits(lo));
        } else {
            let _ = write!(out, "{}-{}", hex_digits(lo), hex_digits(hi));
        }
    }
    out.push('}');
}

/// A rule interner and PARG source renderer.
#[derive(Debug, Default)]
pub(crate) struct Grammar {
    rules: Vec<(String, Expr)>,
    by_key: HashMap<String, String>,
    next: usize,
}

impl Grammar {
    /// A fresh grammar with no rules.
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// The number of rules defined so far (the lowering's budget check).
    pub(crate) fn rule_count(&self) -> usize {
        self.rules.len()
    }

    /// A fresh rule name with the given prefix.
    pub(crate) fn fresh(&mut self, prefix: &str) -> String {
        let name = format!("{prefix}{}", self.next);
        self.next += 1;
        name
    }

    /// Reserve a rule name for `key` so a recursive body can refer to it
    /// before the body is known. Returns the existing name when `key` was
    /// already interned.
    pub(crate) fn reserve(&mut self, prefix: &str, key: &str) -> (String, bool) {
        if let Some(existing) = self.by_key.get(key) {
            return (existing.clone(), false);
        }
        let name = self.fresh(prefix);
        self.by_key.insert(key.to_string(), name.clone());
        (name, true)
    }

    /// Define the body of a reserved rule name.
    pub(crate) fn define(&mut self, name: &str, expr: Expr) {
        self.rules.push((name.to_string(), expr));
    }

    /// Intern an expression as a named rule (deduplicated by structural
    /// key). Returns a [`Expr::Ref`] to the rule.
    pub(crate) fn intern(&mut self, prefix: &str, expr: Expr) -> Expr {
        match expr {
            Expr::Ref(_) | Expr::Empty => expr,
            other => {
                let key = format!("{other:?}");
                let (name, fresh) = self.reserve(prefix, &key);
                if fresh {
                    self.define(&name, other);
                }
                Expr::Ref(name)
            }
        }
    }

    /// Render the complete PARG source. `entry` is the rule the artifact
    /// opens on.
    pub(crate) fn source(&self, grammar_name: &str, entry: &str) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "grammar {grammar_name} version \"1.0.0\" edition 2 {{");
        // Every generated rule is structural glue: the artifact is a
        // recognizer (valid/invalid), never a capture tree. Declaring
        // the rules glue also skips edition-2's Named-capture wrapping.
        // That wrapping interacts with the Strict parser's memo
        // namespaces and made a large grammar reject a valid string
        // (Github_ultra---o4826); see the receipt for the reduction.
        for chunk in self.rules.chunks(120) {
            let names: Vec<&str> = chunk.iter().map(|(name, _)| name.as_str()).collect();
            let _ = writeln!(out, "  glue {}", names.join(" "));
        }
        for (name, expr) in &self.rules {
            let _ = write!(out, "  {name} = {{ ");
            emit_expr(expr, &mut out, true);
            out.push_str(" }\n");
        }
        let _ = writeln!(out, "  entry main: {entry}");
        out.push_str("}\n");
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn range_normalization_clips_and_merges() {
        assert_eq!(
            normalize_ranges(&[(0x41, 0x43), (0x44, 0x45), (0x42, 0x44)]),
            vec![(0x41, 0x45)]
        );
        assert_eq!(
            normalize_ranges(&[(0xD7FF, 0xE001)]),
            vec![(0xD7FF, 0xD7FF), (0xE000, 0xE001)]
        );
        assert_eq!(
            complement_ranges(&[(0x30, 0x39)]),
            vec![(0, 0x2F), (0x3A, 0xD7FF), (0xE000, 0x10FFFF)]
        );
        assert_eq!(complement_ranges(&UNIVERSE), Vec::new());
        assert_eq!(
            intersect_ranges(&[(0x30, 0x39), (0x41, 0x5A)], &[(0x35, 0x41)]),
            vec![(0x35, 0x39), (0x41, 0x41)]
        );
    }

    #[test]
    fn emit_shapes() {
        let e = Expr::alt(vec![
            Expr::lit("ab"),
            Expr::seq(vec![
                Expr::class(&[(0x30, 0x39)]),
                Expr::Rep {
                    inner: Box::new(Expr::class(&[(0x61, 0x7A)])),
                    min: 0,
                    max: None,
                },
            ]),
        ]);
        let g = Grammar {
            rules: vec![("r0".to_string(), e)],
            by_key: HashMap::new(),
            next: 1,
        };
        let src = g.source("T", "r0");
        assert!(
            src.contains("r0 = { ( \"a\" \"b\" ) / ( %x30-39 *( %x61-7A ) ) }"),
            "{src}"
        );
        assert!(src.contains("entry main: r0"));
    }

    #[test]
    fn class_ranges_emit_and_compile() {
        let e = Expr::class(&[(0x09, 0x0A), (0x20, 0x21), (0x30, 0x39)]);
        let mut g = Grammar::new();
        let name = g.fresh("c");
        g.define(&name, e);
        let src = g.source("T", &name);
        assert!(src.contains("%x{09-0A,20-21,30-39}"), "{src}");
        let envelope = crate::parg::frontend::envelope::compile_source(&src)
            .unwrap_or_else(|e| panic!("range class compiles: {e}\n{src}"));
        let artifact =
            crate::PargArtifact::from_json(&serde_json::to_string(&envelope).unwrap()).unwrap();
        assert!(artifact.parse_shape("main", "5").is_ok());
        assert!(artifact.parse_shape("main", "\t").is_ok());
        assert!(artifact.parse_shape("main", " ").is_ok());
        assert!(artifact.parse_shape("main", "A").is_err());
        assert!(artifact.parse_shape("main", "").is_err());

        // A multi-range class is one PARG class node (`%x{…}`) → one
        // regex atom (the compact JSON/Unicode class encoding).
        let e = Expr::class(&[(0x30, 0x39), (0x41, 0x5A), (0x5F, 0x5F)]);
        let mut g = Grammar::new();
        let name = g.fresh("c");
        g.define(&name, e);
        let src = g.source("T", &name);
        assert!(src.contains("%x{30-39,41-5A,5F}"), "{src}");
        let envelope = crate::parg::frontend::envelope::compile_source(&src)
            .unwrap_or_else(|e| panic!("multi-range class compiles: {e}\n{src}"));
        let artifact =
            crate::PargArtifact::from_json(&serde_json::to_string(&envelope).unwrap()).unwrap();
        assert!(artifact.parse_shape("main", "5").is_ok());
        assert!(artifact.parse_shape("main", "A").is_ok());
        assert!(artifact.parse_shape("main", "_").is_ok());
        assert!(artifact.parse_shape("main", "a").is_err());
        assert!(artifact.parse_shape("main", "!").is_err());
    }

    #[test]
    fn optional_alt_emits_brackets() {
        let e = Expr::optional(Expr::alt(vec![Expr::lit("a"), Expr::lit("b")]));
        let g = Grammar {
            rules: vec![("r0".to_string(), e)],
            by_key: HashMap::new(),
            next: 1,
        };
        assert!(g.source("T", "r0").contains("r0 = { [ \"a\" / \"b\" ] }"));
    }
}
