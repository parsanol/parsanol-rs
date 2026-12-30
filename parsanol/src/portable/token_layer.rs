//! The lexer token layer (rs#1105): longest-match token rules per mode,
//! run before the parser, and the token table the parser's `Token`
//! references read.
//!
//! The construct is the [`crate::portable::grammar::Atom::Tokens`]
//! wrapper (a root wrapper like `StateSeed`): it carries a
//! [`crate::portable::grammar::TokenLayer`] — per-mode ordered token
//! rules — and delegates to the entry root atom. The parser-side
//! [`crate::portable::grammar::Atom::Token`] atom matches "the token at
//! this position was produced by rule `name`".
//!
//! # Semantics (ANTLR's lexer)
//!
//! - **Longest match across the mode's token rules.** At a position,
//!   every token rule of the active mode is tried; the **longest**
//!   match wins; **ties break by declaration order**. A rule's
//!   top-level `Alternative` arms are tried as separate candidates
//!   (longest across them too — ANTLR's DFA merges a rule's
//!   alternatives into one maximal-munch contest); *inside* an arm the
//!   engine's PEG semantics apply. A rule matching the empty string is
//!   inert (a zero-length match never wins).
//! - **Commands** run in order after the match: `skip` drops the
//!   matched text, `more` continues the current token (its next match
//!   appends — the token spans from the first `more` rule's start),
//!   `type(T)` sets the emitted token's type, `channel(C)` sends the
//!   token to channel `C` (any channel but the default is invisible to
//!   the parser), `mode(M)`/`pushMode(M)`/`popMode` change the mode
//!   (the push stack is unbounded; a `popMode` on an empty stack keeps
//!   the current mode). Of `skip`/`more`, the last one listed wins.
//! - **Error token.** A position no rule matches lexes a one-code-point
//!   error token: it is not skipped and no `Token` atom matches it, so
//!   the parse fails there.
//! - **Hidden and skipped spans** are invisible to the parser: a
//!   `Token` atom advances over them (before and after its token).
//! - **`EOF`** is the reserved end-of-stream token: a zero-length token
//!   at the end of the default-channel stream, so `Token("EOF")`
//!   succeeds after any trailing hidden tokens and consumes nothing.
//!   No token rule may carry the name.
//! - **Captures in token rule bodies** (rs#1171). A token rule body may
//!   carry captures (`Atom::Named`, the PARG `( expr ) as NAME`). The
//!   lex pass evaluates each candidate body and retains the raw value
//!   tree of the winning match; the parser's `Token` atom returns that
//!   tree in place of the bare token text, so the capture binds exactly
//!   as it would if the rule body were parsed inline (classic capture:
//!   `{ NAME: value }` in the tree, nested captures and all). A rule's
//!   top-level `Alternative` arms stay separate longest-match candidates
//!   (above); captures wrapping the whole rule body (`( A / B ) as NAME`)
//!   are lifted around the contest and re-applied to the winning arm's
//!   value, so maximal munch is unchanged by a capture. Only
//!   parser-visible tokens bind: a skipped or hidden-channel token is
//!   never consumed by the parser, so its captures are dropped (exactly
//!   like skip trivia in a guard-lowered grammar). A `more` chain binds
//!   the emitting rule's captures; earlier segments' are dropped. A
//!   grammar whose token rules carry no captures retains no values and
//!   its tree is byte-identical to the capture-free layer.
//!
//! A grammar without a `Tokens` wrapper never builds a table: the
//! layer costs nothing on the parsers that do not use it.

use super::arena::AstArena;
use super::ast::{AstNode, ParseError};
use super::grammar::{is_default_channel, Atom, Grammar, TokenCommand, TokenLayer, EOF_TOKEN_NAME};
use super::parser::PortableParser;

/// What one lexed row is (`start..end` partitions the input).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RowKind {
    /// A parser-visible token whose type is `names[idx]`
    Token(u32),
    /// A token on a non-default channel (`channel(HIDDEN)` and friends)
    Hidden,
    /// A `-> skip` match (or the text a `more` chain dropped)
    Skipped,
    /// A one-code-point error token: visible, matches no `Token` atom
    Error,
}

#[derive(Debug, Clone)]
struct LexRow {
    start: u32,
    end: u32,
    kind: RowKind,
    /// The raw capture value tree of the token rule body that produced
    /// this parser-visible token (rs#1171), when the rule body carries
    /// captures and the lexer retained values (`lex_into`). `None` for
    /// capture-free rules, skipped/hidden rows and error tokens.
    value: Option<AstNode>,
}

/// The lexed token table for one input: rows partitioning `[0, len]`
/// (the last row is the zero-length `EOF` token), sorted by start.
#[derive(Debug, Clone)]
pub struct TokenTable {
    rows: Vec<LexRow>,
    /// Per row: the index of this row or the next parser-visible row
    /// (`Token`/`Error`); `u32::MAX` when none follows.
    next_visible: Vec<u32>,
    /// Token type names (rule name or `type()` override), interned
    names: Vec<String>,
    input_len: u32,
}

impl TokenTable {
    /// The index of the row starting exactly at `pos`, if any.
    fn row_at(&self, pos: usize) -> Option<usize> {
        let key = u32::try_from(pos).ok()?;
        self.rows.binary_search_by_key(&key, |row| row.start).ok()
    }

    /// The start of the first parser-visible row at or after `pos`,
    /// when `pos` is exactly a row boundary: hidden and skipped spans
    /// are walked over. `None` when `pos` is not a row start (inside a
    /// token or past the input) — no token begins there.
    pub fn visible_start(&self, pos: usize) -> Option<usize> {
        let i = self.row_at(pos)?;
        match self.rows[i].kind {
            RowKind::Token(_) | RowKind::Error => Some(pos),
            RowKind::Hidden | RowKind::Skipped => {
                let j = self.next_visible[i];
                if j == u32::MAX {
                    Some(self.input_len as usize)
                } else {
                    Some(self.rows[j as usize].start as usize)
                }
            }
        }
    }

    /// The token starting exactly at `pos`: its type name and end
    /// offset. `None` when no parser-visible token starts there (a
    /// hidden/skipped span, an error row, the middle of a token, or
    /// past the input).
    pub fn token_at(&self, pos: usize) -> Option<(&str, usize)> {
        let i = self.row_at(pos)?;
        match self.rows[i].kind {
            RowKind::Token(idx) => {
                Some((self.names[idx as usize].as_str(), self.rows[i].end as usize))
            }
            _ => None,
        }
    }

    /// The captured value of the parser-visible token starting exactly
    /// at `pos` (rs#1171), when its token rule body carried captures
    /// and the lexer retained values (`lex_into`).
    pub(crate) fn token_capture_at(&self, pos: usize) -> Option<&AstNode> {
        let i = self.row_at(pos)?;
        match self.rows[i].kind {
            RowKind::Token(_) => self.rows[i].value.as_ref(),
            _ => None,
        }
    }

    /// The number of lexed rows (including hidden/skipped/error/EOF).
    pub fn row_count(&self) -> usize {
        self.rows.len()
    }

    /// The interned token type names, in first-seen order.
    pub fn names(&self) -> &[String] {
        &self.names
    }

    fn intern(&mut self, name: &str) -> u32 {
        if let Some(idx) = self.names.iter().position(|n| n == name) {
            return idx as u32;
        }
        self.names.push(name.to_string());
        (self.names.len() - 1) as u32
    }
}

/// The in-progress token of a `more` chain.
struct Pending {
    start: u32,
    /// The `type()` command seen so far in the chain (last wins).
    type_override: Option<String>,
    /// The last `more` rule's name (the type if no `type()` is set).
    last_name: String,
    /// The last `more` segment's capture value, when it carried one
    /// (rs#1171): emitted with the chain if the input ends first.
    value: Option<AstNode>,
}

/// Where the command list left the matched token.
enum Emission {
    Emit,
    Skip,
    More,
}

/// Lex `input` under `layer`. `Ok` yields the table; `Err` is an
/// invalid grammar (an unknown mode, an `EOF` rule name, a `Token`
/// atom inside a token rule body, a rule atom that is not a valid
/// index).
///
/// The arena-free entry point: token-rule capture values are not
/// retained (there is no arena for them to live in). The parser lexes
/// through [`lex_into`], which keeps the capture values in its own
/// arena so `Atom::Token` can bind them.
pub fn lex(grammar: &Grammar, layer: &TokenLayer, input: &str) -> Result<TokenTable, ParseError> {
    let mut arena = AstArena::new();
    lex_core(grammar, layer, input, &mut arena, false)
}

/// Lex `input` under `layer` with the caller's AST arena: a token rule
/// body's capture values are allocated in `arena` and retained on the
/// table's rows, so the parser's `Token` atom returns them (rs#1171).
/// Called by [`PortableParser`]'s token layer with the parser's arena.
pub fn lex_into(
    grammar: &Grammar,
    layer: &TokenLayer,
    input: &str,
    arena: &mut AstArena,
) -> Result<TokenTable, ParseError> {
    lex_core(grammar, layer, input, arena, true)
}

/// The lex pass: `retain_captures` decides whether token-rule capture
/// values are kept on the table's rows (needs `arena` to outlive the
/// table — [`lex_into`]); `false` keeps the arena-free [`lex`] reading.
fn lex_core(
    grammar: &Grammar,
    layer: &TokenLayer,
    input: &str,
    arena: &mut AstArena,
    retain_captures: bool,
) -> Result<TokenTable, ParseError> {
    validate_layer(grammar, layer)?;

    let mut parser = PortableParser::new(grammar, input, arena);
    parser.set_token_lexing(true);

    let len = input.len();
    let mut table = TokenTable {
        rows: Vec::new(),
        next_visible: Vec::new(),
        names: Vec::new(),
        input_len: len as u32,
    };

    let mut mode: String = layer.default_mode.clone();
    let mut stack: Vec<String> = Vec::new();
    let mut pos: usize = 0;
    let mut pending: Option<Pending> = None;
    let mut first: std::collections::HashMap<usize, Option<[u64; 2]>> =
        std::collections::HashMap::new();
    // Whether a rule body carries any capture (Atom::Named): only such
    // rules retain their body's value tree; the rest stay byte-identical
    // to the capture-free layer. Indexed by body atom, filled lazily.
    let mut capture_flags: Vec<Option<bool>> = vec![None; grammar.atoms.len()];

    while pos < len {
        let rules = layer
            .modes
            .get(&mode)
            .ok_or_else(|| ParseError::InvalidGrammar {
                reason: format!("unknown lexer mode {mode:?}"),
            })?;

        // Longest match across the active mode's rules; ties keep the
        // first rule (strict `>`).
        let mut best: Option<(usize, usize, Option<AstNode>)> = None;
        for (idx, rule) in rules.iter().enumerate() {
            let captured = retain_captures
                && match capture_flags[rule.atom] {
                    Some(flag) => flag,
                    None => {
                        let flag = body_has_capture(grammar, rule.atom);
                        capture_flags[rule.atom] = Some(flag);
                        flag
                    }
                };
            if let Some((end, value)) = longest_match(
                &mut parser,
                grammar,
                rule.atom,
                pos,
                input.as_bytes(),
                &mut first,
                captured,
            )? {
                if end > pos && best.as_ref().is_none_or(|(bend, _, _)| end > *bend) {
                    best = Some((end, idx, value));
                }
            }
        }

        let Some((end, idx, value)) = best else {
            // No rule matched: a one-code-point error token.
            let end = next_char_boundary(input, pos);
            let start = pending.take().map_or(pos as u32, |p| p.start);
            table.rows.push(LexRow {
                start,
                end: end as u32,
                kind: RowKind::Error,
                value: None,
            });
            pos = end;
            continue;
        };

        let rule = &rules[idx];
        let mut state = pending.take().unwrap_or(Pending {
            start: pos as u32,
            type_override: None,
            last_name: String::new(),
            value: None,
        });
        let mut emission = Emission::Emit;
        let mut hidden = false;
        for cmd in &rule.commands {
            match cmd {
                TokenCommand::Skip => emission = Emission::Skip,
                TokenCommand::More => emission = Emission::More,
                TokenCommand::Type(t) => state.type_override = Some(t.clone()),
                TokenCommand::Channel(c) => hidden = !is_default_channel(c.as_str()),
                TokenCommand::Mode(m) => {
                    if !layer.modes.contains_key(m.as_str()) {
                        return Err(ParseError::InvalidGrammar {
                            reason: format!("unknown lexer mode {m:?}"),
                        });
                    }
                    mode = m.clone();
                }
                TokenCommand::PushMode(m) => {
                    if !layer.modes.contains_key(m.as_str()) {
                        return Err(ParseError::InvalidGrammar {
                            reason: format!("unknown lexer mode {m:?}"),
                        });
                    }
                    stack.push(std::mem::replace(&mut mode, m.clone()));
                }
                TokenCommand::PopMode => {
                    if let Some(prev) = stack.pop() {
                        mode = prev;
                    }
                }
            }
        }

        match emission {
            Emission::More => {
                state.last_name = rule.name.clone();
                state.value = value;
                pending = Some(state);
            }
            Emission::Skip => {
                table.rows.push(LexRow {
                    start: state.start,
                    end: end as u32,
                    kind: RowKind::Skipped,
                    value: None,
                });
            }
            Emission::Emit => {
                let name = state
                    .type_override
                    .clone()
                    .unwrap_or_else(|| rule.name.clone());
                let kind = RowKind::Token(table.intern(&name));
                let kind = if hidden { RowKind::Hidden } else { kind };
                table.rows.push(LexRow {
                    start: state.start,
                    end: end as u32,
                    kind,
                    // A hidden token is never consumed by the parser: its
                    // captures cannot bind, exactly like skipped trivia.
                    value: if hidden { None } else { value },
                });
            }
        }
        pos = end;
    }

    // A `more` chain still open at end of input emits with the last
    // `more` rule's type (or its `type()` override) and that rule's
    // capture value.
    if let Some(state) = pending.take() {
        let name = state.type_override.unwrap_or(state.last_name);
        let kind = RowKind::Token(table.intern(&name));
        table.rows.push(LexRow {
            start: state.start,
            end: len as u32,
            kind,
            value: state.value,
        });
    }

    // The reserved zero-length `EOF` token at the end of the stream.
    let eof = table.intern(EOF_TOKEN_NAME);
    table.rows.push(LexRow {
        start: len as u32,
        end: len as u32,
        kind: RowKind::Token(eof),
        value: None,
    });

    // next_visible: the index of this row or the next parser-visible
    // row, computed backwards in one pass.
    let mut next_visible = vec![u32::MAX; table.rows.len()];
    let mut nv = u32::MAX;
    for i in (0..table.rows.len()).rev() {
        if matches!(table.rows[i].kind, RowKind::Token(_) | RowKind::Error) {
            nv = i as u32;
        }
        next_visible[i] = nv;
    }
    table.next_visible = next_visible;

    Ok(table)
}

/// The longest match of one token rule at `pos`, `None` when the rule
/// cannot match there. The rule's top-level `Alternative` arms are
/// separate candidates (maximal munch across a rule's alternatives).
///
/// A candidate whose leading byte set is decidable (a literal, a class,
/// a fold literal — [`leading_byte_mask`]) is skipped when the input
/// byte at `pos` is outside it: the lex loop tries every rule at every
/// token start, and without the filter a wide literal alternation (an
/// opcode list) pays one regex trial per arm per position.
///
/// With `captured`, the winning candidate's value tree is wrapped in the
/// `Named` captures peeled above the rule body's alternatives (rs#1171)
/// and returned beside the end offset.
fn longest_match(
    parser: &mut PortableParser<'_>,
    grammar: &Grammar,
    rule_atom: usize,
    pos: usize,
    input: &[u8],
    first: &mut std::collections::HashMap<usize, Option<[u64; 2]>>,
    captured: bool,
) -> Result<Option<(usize, Option<AstNode>)>, ParseError> {
    let mut best: Option<(usize, Option<AstNode>)> = None;
    let byte = input.get(pos).copied();
    for candidate in rule_candidates(grammar, rule_atom)? {
        let mask = *first
            .entry(candidate.atom)
            .or_insert_with(|| leading_byte_mask(grammar, candidate.atom));
        if let (Some(mask), Some(byte)) = (mask, byte) {
            if byte < 128 && mask[byte as usize / 64] & (1u64 << (byte % 64)) == 0 {
                continue;
            }
        }
        match parser.try_atom_impl(candidate.atom, pos, false) {
            Ok(result) => {
                if result.end_pos > pos && best.as_ref().is_none_or(|(b, _)| result.end_pos > *b) {
                    let value = if captured {
                        Some(parser.wrap_named_chain(&candidate.wraps, result.value))
                    } else {
                        None
                    };
                    best = Some((result.end_pos, value));
                }
            }
            Err(ParseError::Failed { .. }) => {}
            Err(other) => return Err(other),
        }
    }
    Ok(best)
}

/// Whether a token rule body reaches any `Atom::Named` capture through
/// the grammar graph (bounded by the atom count, so a malformed cyclic
/// chain terminates). Only capture-bearing token rules retain their
/// body's value tree (rs#1171).
fn body_has_capture(grammar: &Grammar, start: usize) -> bool {
    let n = grammar.atoms.len();
    let mut stack = vec![start];
    let mut seen = vec![false; n];
    while let Some(idx) = stack.pop() {
        if idx >= n || seen[idx] {
            continue;
        }
        seen[idx] = true;
        match &grammar.atoms[idx] {
            Atom::Named { .. } => return true,
            Atom::Sequence { atoms } | Atom::Alternative { atoms } => {
                stack.extend(atoms.iter().copied());
            }
            Atom::Repetition { atom, .. }
            | Atom::LazyRepetition { atom, .. }
            | Atom::Entity { atom }
            | Atom::Lookahead { atom, .. }
            | Atom::Ignore { atom }
            | Atom::Trivia { atom }
            | Atom::TriviaCapture { atom, .. }
            | Atom::Capture { atom, .. }
            | Atom::Scope { atom } => stack.push(*atom),
            _ => {}
        }
    }
    false
}

/// The ASCII first-byte set of a candidate atom, when it is decidable
/// from the atom alone: a non-empty `Str`, a `Re` whose first element is
/// a literal (optionally under the `(?i:` fold), an escape, or a class.
/// `None` = unknown (the candidate is always tried — never a false
/// skip).
fn leading_byte_mask(grammar: &Grammar, atom: usize) -> Option<[u64; 2]> {
    match grammar.atoms.get(atom)? {
        Atom::Str { pattern } => {
            let first = *pattern.as_bytes().first()?;
            Some(byte_mask(&[first]))
        }
        Atom::Re { pattern } => {
            let (fold, rest) = match pattern.strip_prefix("(?i:") {
                Some(inner) => (true, inner),
                None => (false, pattern.as_str()),
            };
            let (bytes, _) = first_byte_class(rest, fold)?;
            Some(byte_mask(&bytes))
        }
        _ => None,
    }
}

fn byte_mask(bytes: &[u8]) -> [u64; 2] {
    let mut mask = [0u64; 2];
    for &b in bytes {
        if b < 128 {
            mask[b as usize / 64] |= 1u64 << (b % 64);
        }
    }
    mask
}

/// Parse the leading element of a regex source into its ASCII first
/// bytes. Returns `(bytes, consumed)` — `None` when the element is not
/// a literal, escape or class (a group, `.`, `\p{…}`, a quantifier first
/// — unknown). `fold` applies ASCII case folding to the set.
fn first_byte_class(source: &str, fold: bool) -> Option<(Vec<u8>, usize)> {
    let bytes = source.as_bytes();
    let first = *bytes.first()?;
    match first {
        b'[' => {
            // A class up to the matching `]` (no nesting in a regex class).
            let end = source.find(']')?;
            let mut set = Vec::new();
            let mut i = 1;
            let inner = &source[..end + 1];
            let ib = inner.as_bytes();
            while i < end {
                let (lo, next) = class_byte(inner, i)?;
                if next + 1 < end && ib[next] == b'-' {
                    let (hi, after) = class_byte(inner, next + 1)?;
                    for b in lo..=hi {
                        set.push(b);
                    }
                    i = after;
                } else {
                    set.push(lo);
                    i = next;
                }
            }
            if fold {
                for b in set.clone() {
                    if b.is_ascii_lowercase() {
                        set.push(b.to_ascii_uppercase());
                    } else if b.is_ascii_uppercase() {
                        set.push(b.to_ascii_lowercase());
                    }
                }
            }
            set.sort_unstable();
            set.dedup();
            Some((set, end + 1))
        }
        b'\\' => {
            let (b, used) = escape_byte(source)?;
            let mut set = vec![b];
            if fold && b.is_ascii_alphabetic() {
                set.push(if b.is_ascii_lowercase() {
                    b.to_ascii_uppercase()
                } else {
                    b.to_ascii_lowercase()
                });
            }
            Some((set, used))
        }
        // A regex metacharacter as the first element: a group, any-char
        // or anchor — the first byte is not a single literal.
        b'(' | b'.' | b'^' | b'$' | b'*' | b'+' | b'?' | b'{' | b'|' | b')' => None,
        b if b < 128 && b.is_ascii_graphic() => {
            let mut set = vec![b];
            if fold && b.is_ascii_alphabetic() {
                set.push(if b.is_ascii_lowercase() {
                    b.to_ascii_uppercase()
                } else {
                    b.to_ascii_lowercase()
                });
            }
            Some((set, 1))
        }
        _ => None,
    }
}

/// One class member at `i` in `source`: a literal byte or an escape.
fn class_byte(source: &str, i: usize) -> Option<(u8, usize)> {
    let b = *source.as_bytes().get(i)?;
    if b == b'\\' {
        let (b, used) = escape_byte(&source[i..])?;
        Some((b, i + used))
    } else {
        Some((b, i + 1))
    }
}

/// The byte an escape starts with: `\xHH`, `\n`/`\r`/`\t`, or a plain
/// escaped metacharacter `\*`. `\p{…}`/`\d`/`\w`/`\s` are unknown.
fn escape_byte(source: &str) -> Option<(u8, usize)> {
    let rest = source.strip_prefix('\\')?;
    let b = *rest.as_bytes().first()?;
    match b {
        b'x' => {
            let hex = rest.get(1..3)?;
            let val = u8::from_str_radix(hex, 16).ok()?;
            Some((val, 4))
        }
        b'n' => Some((b'\n', 2)),
        b'r' => Some((b'\r', 2)),
        b't' => Some((b'\t', 2)),
        b'0' => Some((0, 2)),
        b if b.is_ascii_punctuation() => Some((b, 2)),
        _ => None,
    }
}

/// One longest-match candidate of a token rule body: the candidate atom
/// and the `Named` capture names peeled from the wrapper chain above a
/// top-level `Alternative` (outermost first), re-applied to the winning
/// arm's value so a capture wrapping a rule's alternatives (`( A / B )
/// as NAME`) does not change maximal munch (rs#1171).
struct RuleCandidate {
    atom: usize,
    wraps: Vec<String>,
}

/// The alternative candidates of a token rule body: the `Entity`/`Named`
/// wrapper chain is followed, and a reached top-level `Alternative`
/// contributes its arms (each carrying the peeled wrapper names).
fn rule_candidates(grammar: &Grammar, rule_atom: usize) -> Result<Vec<RuleCandidate>, ParseError> {
    let mut cur = rule_atom;
    let mut wraps: Vec<String> = Vec::new();
    for _ in 0..grammar.atoms.len() {
        match grammar.atoms.get(cur) {
            Some(Atom::Entity { atom }) => cur = *atom,
            Some(Atom::Named { name, atom }) => {
                wraps.push(name.clone());
                cur = *atom;
            }
            _ => break,
        }
    }
    match grammar.atoms.get(cur) {
        Some(Atom::Alternative { atoms }) => Ok(atoms
            .iter()
            .map(|&atom| RuleCandidate {
                atom,
                wraps: wraps.clone(),
            })
            .collect()),
        Some(_) => Ok(vec![RuleCandidate { atom: cur, wraps }]),
        None => Err(ParseError::InvalidGrammar {
            reason: format!("token rule body atom {rule_atom} is out of range"),
        }),
    }
}

/// Check the layer's wiring before lexing: every rule body is a valid
/// atom index, no rule is named `EOF` (reserved), the default mode
/// exists, and no token rule body reaches a `Token`/`Tokens` atom.
fn validate_layer(grammar: &Grammar, layer: &TokenLayer) -> Result<(), ParseError> {
    if !layer.modes.contains_key(&layer.default_mode) {
        return Err(ParseError::InvalidGrammar {
            reason: format!("lexer default mode {:?} is not defined", layer.default_mode),
        });
    }
    for (mode, rules) in &layer.modes {
        for rule in rules {
            if rule.name == EOF_TOKEN_NAME {
                return Err(ParseError::InvalidGrammar {
                    reason: format!(
                        "lexer rule in mode {mode:?} uses the reserved token name {EOF_TOKEN_NAME:?}"
                    ),
                });
            }
            if rule.atom >= grammar.atoms.len() {
                return Err(ParseError::InvalidGrammar {
                    reason: format!(
                        "lexer rule {:?} body atom {} is out of range",
                        rule.name, rule.atom
                    ),
                });
            }
            if reaches_token_atom(grammar, rule.atom) {
                return Err(ParseError::InvalidGrammar {
                    reason: format!(
                        "lexer rule {:?} body reaches a Token/Tokens atom: a token rule is \
                         character-level",
                        rule.name
                    ),
                });
            }
        }
    }
    Ok(())
}

/// Whether `start` reaches a `Token` or `Tokens` atom through the
/// grammar graph (bounded by the atom count, so a malformed cyclic
/// chain terminates).
fn reaches_token_atom(grammar: &Grammar, start: usize) -> bool {
    let n = grammar.atoms.len();
    let mut stack = vec![start];
    let mut seen = vec![false; n];
    while let Some(idx) = stack.pop() {
        if idx >= n || seen[idx] {
            continue;
        }
        seen[idx] = true;
        match &grammar.atoms[idx] {
            Atom::Token { .. } | Atom::Tokens { .. } => return true,
            Atom::Sequence { atoms } | Atom::Alternative { atoms } => {
                stack.extend(atoms.iter().copied());
            }
            Atom::Repetition { atom, .. }
            | Atom::LazyRepetition { atom, .. }
            | Atom::Named { atom, .. }
            | Atom::Entity { atom }
            | Atom::Lookahead { atom, .. }
            | Atom::Ignore { atom }
            | Atom::Trivia { atom }
            | Atom::TriviaCapture { atom, .. }
            | Atom::Capture { atom, .. }
            | Atom::Scope { atom } => stack.push(*atom),
            _ => {}
        }
    }
    false
}

/// The end of the code point at `pos` (one char, or the input end).
fn next_char_boundary(input: &str, pos: usize) -> usize {
    let mut end = pos + 1;
    while end < input.len() && !input.is_char_boundary(end) {
        end += 1;
    }
    end.min(input.len())
}
