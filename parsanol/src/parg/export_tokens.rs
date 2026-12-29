//! The lexer token-layer analysis behind the constrained-decoding
//! lowering (rs#1154): what a `tokens { … }` block's `Token`/`Tokens`
//! atoms lower to and which layers are rejected naming the construct.
//!
//! # What the layer means
//!
//! The engine lexes the whole input first (longest match across the
//! active mode's token rules, ties by declaration order; `skip` and
//! non-default channels are invisible to the parser), then parses the
//! token stream: a [`Token`] atom matches the token of that type at the
//! position (walking over hidden spans) and consumes it through any
//! hidden spans that follow; `EOF` is the zero-length end-of-stream
//! token. The decoder targets (XGrammar EBNF, llguidance Lark) are
//! character-level context-free grammars with no lexer, so a token
//! layer lowers only when the lexer's maximal-munch contest cannot
//! change what the parser sees:
//!
//! 1. one active mode: no `-> mode` / `pushMode` / `popMode` commands in
//!    the default mode (rules in modes nothing switches to are dead
//!    and ignored), and no `-> more` rules;
//! 2. the parser is over token references only (sequence, alternative,
//!    repetition, maybe, named/entity structure and `Token` atoms);
//! 3. the active rules' first-character sets are pairwise disjoint, so
//!    at any position at most one rule can match;
//! 4. no mid-token split can hand a token rule's strict prefix to a
//!    rule the parser could accept after it (the maximal-munch
//!    continuation check below).
//!
//! Under those conditions the lowerer inlines each `Token(name)` as
//! its rule bodies followed by the hidden-span star, and the whole
//! layer as a leading hidden star plus that body — the exact language
//! the engine accepts. Everything else rejects naming the construct
//! (the importer philosophy in reverse): never a silent approximation.

use regex_automata::nfa::thompson::{State, WhichCaptures, NFA};
use regex_automata::util::primitives::StateID;
use regex_syntax::hir::{Hir, HirKind};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::portable::grammar::{is_default_channel, TokenCommand, TokenLayer, EOF_TOKEN_NAME};

use super::export::ExportError;

/// One active lexer rule, classified by what its matches mean to the
/// parser.
enum RuleKind {
    /// `skip` or a non-default channel: the text is invisible.
    Hidden,
    /// Emits a parser-visible token of this type (`-> type(T)` or the
    /// rule's own name).
    Visible(String),
}

struct RuleSpec {
    name: String,
    atom: usize,
    kind: RuleKind,
}

/// The lowerable plan for one entry's token layer.
pub(crate) struct TokenPlan {
    /// The hidden-span star expression (`( skip-body )*`), `None` when
    /// the layer has no hidden rules.
    pub hidden_star: Option<String>,
    /// Emitted token type -> the lowered union of the rule bodies that
    /// emit it, in declaration order.
    pub types: HashMap<String, String>,
}

/// The active rules of a layer, with mode commands and `more` rejected
/// and inert empty-matching rules dropped.
fn rule_specs(
    layer: &Value,
    dialect: &str,
    unsupported: &dyn Fn(&str) -> ExportError,
) -> Result<Vec<RuleSpec>, ExportError> {
    let layer: TokenLayer = serde_json::from_value(layer.clone()).map_err(|e| ExportError {
        message: format!("{dialect}: malformed lexer token layer: {e}"),
    })?;
    let rules = layer
        .modes
        .get(&layer.default_mode)
        .ok_or_else(|| unsupported("a lexer token layer whose default mode is not defined"))?;
    let mut specs = Vec::with_capacity(rules.len());
    for rule in rules {
        // The commands run in order; the last skip/more decides the
        // emission, the last type() the emitted type, the last
        // channel() whether the token is hidden.
        #[derive(PartialEq)]
        enum Emission {
            Emit,
            Skip,
            More,
        }
        let mut emission = Emission::Emit;
        let mut type_override: Option<String> = None;
        let mut hidden = false;
        for command in &rule.commands {
            match command {
                TokenCommand::Skip => emission = Emission::Skip,
                TokenCommand::More => emission = Emission::More,
                TokenCommand::Type(name) => type_override = Some(name.clone()),
                TokenCommand::Channel(channel) => hidden = !is_default_channel(channel),
                TokenCommand::Mode(_) | TokenCommand::PushMode(_) | TokenCommand::PopMode => {
                    return Err(unsupported(
                        "a lexer mode switch (-> mode / pushMode / popMode)",
                    ));
                }
            }
        }
        if emission == Emission::More {
            return Err(unsupported(&format!(
                "a -> more lexer token rule ({})",
                rule.name
            )));
        }
        if type_override.as_deref() == Some(EOF_TOKEN_NAME) {
            return Err(unsupported(
                "a lexer rule -> type(\"EOF\") (the reserved end-of-stream token)",
            ));
        }
        let kind = if emission == Emission::Skip || hidden {
            RuleKind::Hidden
        } else {
            RuleKind::Visible(type_override.unwrap_or_else(|| rule.name.clone()))
        };
        specs.push(RuleSpec {
            name: rule.name.clone(),
            atom: rule.atom,
            kind,
        });
    }
    Ok(specs)
}

/// Analyze the active rules and the parser atom tree, then build the
/// lowered type bodies and hidden star. `lower_body` lowers one rule
/// body (the caller's existing atom lowering), `star` spells the
/// unbounded repetition of the hidden union, `dialect` is the error
/// prefix ("xgrammar export" / "llguidance export").
pub(crate) fn build_plan(
    atoms: &[Value],
    layer: &Value,
    parser_root: usize,
    lower_body: &mut dyn FnMut(usize) -> Result<String, ExportError>,
    star: &dyn Fn(&str) -> Result<String, ExportError>,
    dialect: &str,
    unsupported: &dyn Fn(&str) -> ExportError,
) -> Result<TokenPlan, ExportError> {
    let specs = rule_specs(layer, dialect, unsupported)?;
    let mut active: Vec<ActiveRule> = Vec::new();
    for spec in &specs {
        let body = lower_body(spec.atom)?;
        let hir = hir_from_atoms(atoms, spec.atom, &mut Vec::new(), unsupported)?;
        let (ranges, nullable) = hir_first(&hir, unsupported)?;
        let nfa = NFA::compiler()
            .configure(NFA::config().which_captures(WhichCaptures::None))
            .build_from_hir(&hir)
            .map_err(|e| {
                unsupported(&format!(
                    "a lexer token rule {:?} body that cannot be compiled ({e})",
                    spec.name
                ))
            })?;
        // A rule matching only the empty string never wins the lexer's
        // longest match (zero-length matches are ignored): inert.
        if !accepts_nonempty_word(&nfa) {
            continue;
        }
        if let RuleKind::Visible(_) = &spec.kind {
            if nullable {
                return Err(unsupported(&format!(
                    "a lexer token rule {:?} that can match the empty string",
                    spec.name
                )));
            }
        }
        active.push(ActiveRule {
            name: spec.name.clone(),
            emitted: match &spec.kind {
                RuleKind::Hidden => None,
                RuleKind::Visible(t) => Some(t.clone()),
            },
            body,
            ranges,
            nfa,
        });
    }

    // At most one rule may match at any input position: pairwise
    // disjoint first-character sets (a contest between two rules is
    // the longest-match lexer, which no target dialect carries).
    for i in 0..active.len() {
        for j in (i + 1)..active.len() {
            if ranges_intersect(&active[i].ranges, &active[j].ranges) {
                return Err(unsupported(&format!(
                    "overlapping lexer token rules {:?} and {:?} (the longest-match lexer contest)",
                    active[i].name, active[j].name
                )));
            }
        }
    }

    // The parser side: only token references and parser structure; EOF
    // only in tail position; every reference names an emitted type.
    let type_names: BTreeSet<String> = active.iter().filter_map(|r| r.emitted.clone()).collect();
    let mut referenced_types: BTreeSet<String> = BTreeSet::new();
    validate_parser(
        atoms,
        parser_root,
        true,
        &mut Vec::new(),
        &type_names,
        &mut referenced_types,
        dialect,
        unsupported,
    )?;

    // Rule id lookups: type -> the visible rules that emit it; hidden
    // rules are always walkable over between tokens.
    let mut type_to_rules: HashMap<&str, BTreeSet<usize>> = HashMap::new();
    let hidden_ids: BTreeSet<usize> = active
        .iter()
        .enumerate()
        .filter(|(_, r)| r.emitted.is_none())
        .map(|(i, _)| i)
        .collect();
    for (i, rule) in active.iter().enumerate() {
        if let Some(t) = &rule.emitted {
            type_to_rules.entry(t.as_str()).or_default().insert(i);
        }
    }
    let mut ctx = ParserCtx {
        atoms,
        type_to_rules: &type_to_rules,
        nullable: HashMap::new(),
        start: HashMap::new(),
        hidden_ids: &hidden_ids,
    };
    let mut occ: HashMap<String, BTreeSet<usize>> = HashMap::new();
    collect_follows(
        &mut ctx,
        parser_root,
        &BTreeSet::new(),
        &mut occ,
        &mut Vec::new(),
    )?;

    // The maximal-munch continuation check: if a strict prefix of one
    // member of rule R can be followed by the rest of a longer member of
    // R whose first byte can also start a rule the parser may accept
    // right after this token, the naive lowering would split the token
    // where the lexer does not.
    let visible_followers: BTreeSet<usize> = referenced_types
        .iter()
        .filter_map(|t| type_to_rules.get(t.as_str()))
        .flatten()
        .copied()
        .collect();
    for rule in &active {
        let followers: BTreeSet<usize> = match &rule.emitted {
            None => visible_followers.clone(),
            Some(t) => occ.get(t).cloned().unwrap_or_default(),
        };
        let Some(cont) = continuation_bytes(&rule.nfa).map_err(|_| {
            unsupported(&format!(
                "a lexer token rule {:?} whose mid-token continuations cannot be bounded",
                rule.name
            ))
        })?
        else {
            return Err(unsupported(&format!(
                "a lexer token rule {:?} whose mid-token continuations cannot be bounded",
                rule.name
            )));
        };
        if cont.is_empty() {
            continue;
        }
        for j in followers {
            let first = first_bytes(&active[j].ranges);
            if cont.iter().any(|b| first.contains(b)) {
                return Err(unsupported(&format!(
                    "a lexer token rule {:?} that can be split mid-token before token rule {:?} (the longest-match lexer contest)",
                    rule.name, active[j].name
                )));
            }
        }
    }

    // Inert rules (their type has no producing rule) were dropped above;
    // the parser validation already rejected references to those types.
    let mut bodies: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    let mut hidden_bodies: Vec<&str> = Vec::new();
    for rule in &active {
        match &rule.emitted {
            Some(t) => bodies.entry(t.clone()).or_default().push(&rule.body),
            None => hidden_bodies.push(&rule.body),
        }
    }
    let types = bodies
        .into_iter()
        .map(|(t, bodies)| (t, union_body(&bodies)))
        .collect();
    let hidden_star = if hidden_bodies.is_empty() {
        None
    } else {
        Some(star(&union_body(&hidden_bodies))?)
    };
    Ok(TokenPlan { hidden_star, types })
}

struct ActiveRule {
    name: String,
    emitted: Option<String>,
    body: String,
    /// The rule language's possible first characters (sorted inclusive
    /// code-point ranges).
    ranges: Vec<(u32, u32)>,
    nfa: NFA,
}

fn union_body(bodies: &[&str]) -> String {
    if bodies.len() == 1 {
        bodies[0].to_string()
    } else {
        format!("( {} )", bodies.join(" | "))
    }
}

// ---------------------------------------------------------------------------
// The wire atoms -> regex-syntax HIR
// ---------------------------------------------------------------------------

fn atom_fields<'a>(
    atoms: &'a [Value],
    index: usize,
    unsupported: &dyn Fn(&str) -> ExportError,
) -> Result<(&'a str, &'a Value), ExportError> {
    atoms
        .get(index)
        .and_then(Value::as_object)
        .and_then(|o| o.iter().next())
        .map(|(tag, fields)| (tag.as_str(), fields))
        .ok_or_else(|| {
            unsupported(&format!(
                "a lexer token rule body atom {index} that is not a single-tag object"
            ))
        })
}

fn hir_from_atoms(
    atoms: &[Value],
    index: usize,
    stack: &mut Vec<usize>,
    unsupported: &dyn Fn(&str) -> ExportError,
) -> Result<Hir, ExportError> {
    if stack.contains(&index) {
        return Err(unsupported(&format!(
            "a recursive lexer token rule body (atom {index} re-enters)"
        )));
    }
    let (tag, fields) = atom_fields(atoms, index, unsupported)?;
    stack.push(index);
    let out = hir_uncached(atoms, index, tag, fields, stack, unsupported);
    stack.pop();
    out
}

fn hir_uncached(
    atoms: &[Value],
    index: usize,
    tag: &str,
    fields: &Value,
    stack: &mut Vec<usize>,
    unsupported: &dyn Fn(&str) -> ExportError,
) -> Result<Hir, ExportError> {
    match tag {
        "Str" => {
            let pattern = fields.get("pattern").and_then(Value::as_str).unwrap_or("");
            Ok(Hir::literal(pattern.as_bytes().to_vec()))
        }
        "Re" => {
            let pattern = fields.get("pattern").and_then(Value::as_str).unwrap_or("");
            regex_syntax::parse(pattern)
                .map_err(|_| unsupported(&format!("regex pattern {pattern:?}")))
        }
        "Sequence" | "Alternative" => {
            let children = fields
                .get("atoms")
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    unsupported(&format!(
                        "a lexer token rule atom {index} without an atom index list"
                    ))
                })?;
            let mut subs = Vec::with_capacity(children.len());
            for child in children {
                let child = child.as_u64().ok_or_else(|| {
                    unsupported(&format!(
                        "a lexer token rule atom {index} with a non-integer child"
                    ))
                })? as usize;
                subs.push(hir_from_atoms(atoms, child, stack, unsupported)?);
            }
            Ok(if tag == "Sequence" {
                Hir::concat(subs)
            } else {
                Hir::alternation(subs)
            })
        }
        "Repetition" | "Maybe" => {
            let child = fields.get("atom").and_then(Value::as_u64).ok_or_else(|| {
                unsupported(&format!(
                    "a lexer token rule {tag} atom {index} without a body"
                ))
            })? as usize;
            let sub = hir_from_atoms(atoms, child, stack, unsupported)?;
            let (min, max) = if tag == "Maybe" {
                (0u32, Some(1u32))
            } else {
                let min = fields.get("min").and_then(Value::as_u64).unwrap_or(0);
                let min = u32::try_from(min).map_err(|_| {
                    unsupported(&format!(
                        "a lexer token rule repetition bound past u32 at atom {index}"
                    ))
                })?;
                let max = match fields.get("max") {
                    None | Some(Value::Null) => None,
                    Some(v) => {
                        let m = v.as_u64().ok_or_else(|| {
                            unsupported(&format!(
                                "a lexer token rule repetition atom {index} with a non-integer max"
                            ))
                        })?;
                        Some(u32::try_from(m).map_err(|_| {
                            unsupported(&format!(
                                "a lexer token rule repetition bound past u32 at atom {index}"
                            ))
                        })?)
                    }
                };
                (min, max)
            };
            Ok(Hir::repetition(regex_syntax::hir::Repetition {
                min,
                max,
                greedy: true,
                sub: Box::new(sub),
            }))
        }
        "Named" | "Entity" => {
            let child = fields.get("atom").and_then(Value::as_u64).ok_or_else(|| {
                unsupported(&format!(
                    "a lexer token rule {tag} atom {index} without a body"
                ))
            })? as usize;
            hir_from_atoms(atoms, child, stack, unsupported)
        }
        other => Err(unsupported(&format!(
            "atom {other} in a lexer token rule body"
        ))),
    }
}

/// The possible first characters of a HIR language and whether it can
/// match the empty string. Byte classes and position assertions have no
/// character-level reading here: rejected naming the construct.
fn hir_first(
    hir: &Hir,
    unsupported: &dyn Fn(&str) -> ExportError,
) -> Result<(Vec<(u32, u32)>, bool), ExportError> {
    match hir.kind() {
        HirKind::Empty => Ok((Vec::new(), true)),
        HirKind::Literal(lit) => {
            let text = std::str::from_utf8(&lit.0)
                .map_err(|_| unsupported("a lexer token rule literal that is not valid UTF-8"))?;
            match text.chars().next() {
                None => Ok((Vec::new(), true)),
                Some(c) => Ok((vec![(c as u32, c as u32)], false)),
            }
        }
        HirKind::Class(regex_syntax::hir::Class::Unicode(class)) => {
            let mut ranges = Vec::new();
            for item in class.iter() {
                ranges.push((item.start() as u32, item.end() as u32));
            }
            Ok((normalize_ranges(ranges), false))
        }
        HirKind::Class(regex_syntax::hir::Class::Bytes(_)) => Err(unsupported(
            "a byte-class regex (?-u:…) in a lexer token rule",
        )),
        HirKind::Look(_) => Err(unsupported(
            "a regex position assertion (^ / $ / \\b) in a lexer token rule",
        )),
        HirKind::Repetition(rep) => {
            let (ranges, nullable) = hir_first(&rep.sub, unsupported)?;
            Ok((ranges, rep.min == 0 || nullable))
        }
        HirKind::Capture(cap) => hir_first(&cap.sub, unsupported),
        HirKind::Concat(subs) => {
            let mut ranges: Vec<(u32, u32)> = Vec::new();
            let mut nullable = true;
            for sub in subs {
                let (r, n) = hir_first(sub, unsupported)?;
                ranges = union_ranges(&ranges, &r);
                if !n {
                    nullable = false;
                    break;
                }
            }
            Ok((ranges, nullable))
        }
        HirKind::Alternation(subs) => {
            let mut ranges: Vec<(u32, u32)> = Vec::new();
            let mut nullable = false;
            for sub in subs {
                let (r, n) = hir_first(sub, unsupported)?;
                ranges = union_ranges(&ranges, &r);
                nullable |= n;
            }
            Ok((ranges, nullable))
        }
    }
}

fn normalize_ranges(mut ranges: Vec<(u32, u32)>) -> Vec<(u32, u32)> {
    ranges.sort_unstable();
    let mut out: Vec<(u32, u32)> = Vec::with_capacity(ranges.len());
    for (lo, hi) in ranges {
        if let Some(last) = out.last_mut() {
            if lo <= last.1.saturating_add(1) {
                last.1 = last.1.max(hi);
                continue;
            }
        }
        out.push((lo, hi));
    }
    out
}

fn union_ranges(a: &[(u32, u32)], b: &[(u32, u32)]) -> Vec<(u32, u32)> {
    let mut all = Vec::with_capacity(a.len() + b.len());
    all.extend_from_slice(a);
    all.extend_from_slice(b);
    normalize_ranges(all)
}

fn ranges_intersect(a: &[(u32, u32)], b: &[(u32, u32)]) -> bool {
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        if a[i].1 < b[j].0 {
            i += 1;
        } else if b[j].1 < a[i].0 {
            j += 1;
        } else {
            return true;
        }
    }
    false
}

/// Every byte that can begin the UTF-8 encoding of a character in the
/// ranges (the char-level first set read as byte-level lead bytes).
fn first_bytes(ranges: &[(u32, u32)]) -> BTreeSet<u8> {
    let mut out = BTreeSet::new();
    for &(lo, hi) in ranges {
        if lo <= 0x7F {
            for b in lo..=hi.min(0x7F) {
                out.insert(b as u8);
            }
        }
        if hi > 0x7F {
            let lead = |code: u32| {
                let mut buf = [0u8; 4];
                char::from_u32(code).map_or(0xF4, |ch| ch.encode_utf8(&mut buf).as_bytes()[0])
            };
            let lo = lo.max(0x80);
            let mut b = lead(lo);
            let end = lead(hi);
            loop {
                out.insert(b);
                if b >= end {
                    break;
                }
                b += 1;
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// NFA queries: non-empty language, mid-token continuation bytes
// ---------------------------------------------------------------------------

enum Node {
    Eps(Vec<u32>),
    Bytes(Vec<(u8, u8, u32)>),
    Match,
    Fail,
}

fn nfa_nodes(nfa: &NFA) -> Vec<Node> {
    nfa.states()
        .iter()
        .map(|state| match state {
            State::ByteRange { trans } => {
                Node::Bytes(vec![(trans.start, trans.end, trans.next.as_u32())])
            }
            State::Sparse(sparse) => Node::Bytes(
                sparse
                    .transitions
                    .iter()
                    .map(|t| (t.start, t.end, t.next.as_u32()))
                    .collect(),
            ),
            State::Dense(dense) => {
                // StateID::ZERO is the dense table's "no transition".
                let mut ranges: Vec<(u8, u8, u32)> = Vec::new();
                for (b, sid) in dense.transitions.iter().enumerate() {
                    if *sid == StateID::ZERO {
                        continue;
                    }
                    let target = sid.as_u32();
                    match ranges.last_mut() {
                        Some(last) if last.2 == target && last.1 + 1 == b as u8 => {
                            last.1 = b as u8;
                        }
                        _ => ranges.push((b as u8, b as u8, target)),
                    }
                }
                Node::Bytes(ranges)
            }
            State::Union { alternates } => {
                Node::Eps(alternates.iter().map(|s| s.as_u32()).collect())
            }
            State::BinaryUnion { alt1, alt2 } => Node::Eps(vec![alt1.as_u32(), alt2.as_u32()]),
            State::Capture { next, .. } => Node::Eps(vec![next.as_u32()]),
            State::Match { .. } => Node::Match,
            State::Fail | State::Look { .. } => Node::Fail,
        })
        .collect()
}

fn eps_closure(nodes: &[Node], seeds: impl IntoIterator<Item = u32>) -> Vec<u32> {
    let mut seen: Vec<bool> = vec![false; nodes.len()];
    let mut stack: Vec<u32> = Vec::new();
    for seed in seeds {
        let seed = seed as usize;
        if seed < nodes.len() && !seen[seed] {
            seen[seed] = true;
            stack.push(seed as u32);
        }
    }
    let mut out = Vec::new();
    while let Some(s) = stack.pop() {
        out.push(s);
        if let Node::Eps(targets) = &nodes[s as usize] {
            for &t in targets {
                let t = t as usize;
                if t < nodes.len() && !seen[t] {
                    seen[t] = true;
                    stack.push(t as u32);
                }
            }
        }
    }
    out.sort_unstable();
    out
}

/// Whether the NFA accepts at least one non-empty word (the lexer
/// ignores zero-length matches, so a rule with only ε is inert).
fn accepts_nonempty_word(nfa: &NFA) -> bool {
    let nodes = nfa_nodes(nfa);
    let start = nfa.start_anchored().as_u32();
    let mut seen: Vec<[bool; 2]> = vec![[false; 2]; nodes.len()];
    let mut stack: Vec<(u32, bool)> = Vec::new();
    for s in eps_closure(&nodes, [start]) {
        if !seen[s as usize][0] {
            seen[s as usize][0] = true;
            stack.push((s, false));
        }
    }
    while let Some((s, consumed)) = stack.pop() {
        let (targets, is_match) = match &nodes[s as usize] {
            Node::Eps(targets) => (targets.clone(), false),
            Node::Bytes(ranges) => (ranges.iter().map(|r| r.2).collect::<Vec<_>>(), false),
            Node::Match => (Vec::new(), true),
            Node::Fail => (Vec::new(), false),
        };
        if is_match && consumed {
            return true;
        }
        let next = if matches!(nodes[s as usize], Node::Bytes(_))
            || matches!(nodes[s as usize], Node::Match)
        {
            true
        } else {
            consumed
        };
        for t in eps_closure(&nodes, targets) {
            let slot = &mut seen[t as usize][usize::from(next)];
            if !*slot {
                *slot = true;
                stack.push((t, next));
            }
        }
    }
    false
}

const SUBSET_CAP: usize = 20_000;

/// The bytes `c` such that some accepting prefix `u` of a word of the
/// rule's language can be followed by `c` while staying in the
/// language (a prefix `u ∈ L` extends to `u·c·w ∈ L`). `Ok(None)` means
/// the bound cap was hit (the caller rejects conservatively naming the
/// rule).
fn continuation_bytes(nfa: &NFA) -> Result<Option<BTreeSet<u8>>, ()> {
    let nodes = nfa_nodes(nfa);
    let n = nodes.len();
    // Live states: those from which a Match is reachable (bytes or ε).
    let mut reverse: Vec<Vec<u32>> = vec![Vec::new(); n];
    for (s, node) in nodes.iter().enumerate() {
        match node {
            Node::Eps(targets) => {
                for &t in targets {
                    if (t as usize) < n {
                        reverse[t as usize].push(s as u32);
                    }
                }
            }
            Node::Bytes(ranges) => {
                for &(_, _, t) in ranges {
                    if (t as usize) < n {
                        reverse[t as usize].push(s as u32);
                    }
                }
            }
            Node::Match | Node::Fail => {}
        }
    }
    let mut live = vec![false; n];
    let mut queue: Vec<u32> = Vec::new();
    for (s, node) in nodes.iter().enumerate() {
        if matches!(node, Node::Match) {
            live[s] = true;
            queue.push(s as u32);
        }
    }
    while let Some(s) = queue.pop() {
        for &p in &reverse[s as usize] {
            if !live[p as usize] {
                live[p as usize] = true;
                queue.push(p);
            }
        }
    }

    // Byte equivalence classes: every boundary of every byte range.
    let mut bounds: BTreeSet<u8> = BTreeSet::new();
    for node in &nodes {
        if let Node::Bytes(ranges) = node {
            for &(lo, hi, _) in ranges {
                bounds.insert(lo);
                if hi < 255 {
                    bounds.insert(hi + 1);
                }
            }
        }
    }
    let reps: Vec<u8> = bounds.into_iter().collect();
    let class_range = |rep: u8| -> (u8, u8) {
        // The class runs to the byte before the next boundary.
        let next = reps
            .iter()
            .copied()
            .find(|&b| b > rep)
            .map_or(256u16, u16::from);
        (rep, (next - 1) as u8)
    };

    let start = nfa.start_anchored().as_u32();
    let start_set = eps_closure(&nodes, [start]);
    let mut seen: HashMap<Vec<u32>, usize> = HashMap::new();
    let mut queue: Vec<Vec<u32>> = Vec::new();
    seen.insert(start_set.clone(), 0);
    queue.push(start_set);
    let mut cont: BTreeSet<u8> = BTreeSet::new();
    let mut head = 0;
    while head < queue.len() {
        if seen.len() > SUBSET_CAP {
            return Ok(None);
        }
        let subset = queue[head].clone();
        head += 1;
        let accepting = subset
            .iter()
            .any(|&s| matches!(nodes[s as usize], Node::Match));
        for &rep in &reps {
            let mut targets: Vec<u32> = Vec::new();
            for &s in &subset {
                if let Node::Bytes(ranges) = &nodes[s as usize] {
                    for &(lo, hi, t) in ranges {
                        if lo <= rep && rep <= hi {
                            targets.push(t);
                        }
                    }
                }
            }
            if targets.is_empty() {
                continue;
            }
            let next = eps_closure(&nodes, targets);
            if accepting && next.iter().any(|&t| live[t as usize]) {
                let (lo, hi) = class_range(rep);
                for b in lo..=hi {
                    cont.insert(b);
                }
            }
            if !seen.contains_key(&next) {
                let id = queue.len();
                seen.insert(next.clone(), id);
                queue.push(next);
            }
        }
    }
    Ok(Some(cont))
}

// ---------------------------------------------------------------------------
// The parser atom tree
// ---------------------------------------------------------------------------

fn atom_tag<'a>(
    atoms: &'a [Value],
    index: usize,
    unsupported: &dyn Fn(&str) -> ExportError,
) -> Result<(&'a str, &'a Value), ExportError> {
    atoms
        .get(index)
        .and_then(Value::as_object)
        .and_then(|o| o.iter().next())
        .map(|(tag, fields)| (tag.as_str(), fields))
        .ok_or_else(|| {
            unsupported(&format!(
                "a lexer token-layer parser atom {index} that is not a single-tag object"
            ))
        })
}

fn wire_children(
    fields: &Value,
    index: usize,
    unsupported: &dyn Fn(&str) -> ExportError,
) -> Result<Vec<usize>, ExportError> {
    fields
        .get("atoms")
        .and_then(Value::as_array)
        .and_then(|atoms| {
            atoms
                .iter()
                .map(|a| a.as_u64().map(|v| v as usize))
                .collect::<Option<Vec<_>>>()
        })
        .ok_or_else(|| {
            unsupported(&format!(
                "a lexer token-layer parser atom {index} without an atom index list"
            ))
        })
}

#[allow(clippy::too_many_arguments)]
fn validate_parser(
    atoms: &[Value],
    index: usize,
    tail: bool,
    stack: &mut Vec<usize>,
    type_names: &BTreeSet<String>,
    referenced: &mut BTreeSet<String>,
    dialect: &str,
    unsupported: &dyn Fn(&str) -> ExportError,
) -> Result<(), ExportError> {
    if stack.contains(&index) {
        return Err(ExportError {
            message: format!(
                "{dialect}: recursive grammar: atom {index} re-enters while being lowered \
                 (inline EBNF cannot carry recursive rules)"
            ),
        });
    }
    let (tag, fields) = atom_tag(atoms, index, unsupported)?;
    stack.push(index);
    let out = validate_parser_uncached(
        atoms,
        index,
        tag,
        fields,
        tail,
        stack,
        type_names,
        referenced,
        dialect,
        unsupported,
    );
    stack.pop();
    out
}

#[allow(clippy::too_many_arguments)]
fn validate_parser_uncached(
    atoms: &[Value],
    index: usize,
    tag: &str,
    fields: &Value,
    tail: bool,
    stack: &mut Vec<usize>,
    type_names: &BTreeSet<String>,
    referenced: &mut BTreeSet<String>,
    dialect: &str,
    unsupported: &dyn Fn(&str) -> ExportError,
) -> Result<(), ExportError> {
    match tag {
        "Token" => {
            let name = fields.get("name").and_then(Value::as_str).unwrap_or("");
            if name == EOF_TOKEN_NAME {
                if !tail {
                    return Err(unsupported(
                        "an EOF token reference followed by other content (the end-of-stream token only lowers in tail position)",
                    ));
                }
                return Ok(());
            }
            if !type_names.contains(name) {
                return Err(unsupported(&format!(
                    "a token reference {name:?} that no lexer rule of the active mode emits"
                )));
            }
            referenced.insert(name.to_string());
            Ok(())
        }
        "Sequence" => {
            let children = wire_children(fields, index, unsupported)?;
            for (i, &child) in children.iter().enumerate() {
                let child_tail = tail && i + 1 == children.len();
                validate_parser(
                    atoms,
                    child,
                    child_tail,
                    stack,
                    type_names,
                    referenced,
                    dialect,
                    unsupported,
                )?;
            }
            Ok(())
        }
        "Alternative" => {
            let children = wire_children(fields, index, unsupported)?;
            for child in children {
                validate_parser(
                    atoms,
                    child,
                    tail,
                    stack,
                    type_names,
                    referenced,
                    dialect,
                    unsupported,
                )?;
            }
            Ok(())
        }
        "Repetition" | "Maybe" => {
            let child = fields.get("atom").and_then(Value::as_u64).ok_or_else(|| {
                unsupported(&format!(
                    "a lexer token-layer parser {tag} atom {index} without a body"
                ))
            })? as usize;
            if find_eof(atoms, child).is_some() {
                return Err(unsupported(
                    "an EOF token reference inside a repetition or optional (the end-of-stream token only lowers in tail position)",
                ));
            }
            validate_parser(
                atoms,
                child,
                false,
                stack,
                type_names,
                referenced,
                dialect,
                unsupported,
            )
        }
        "Named" | "Entity" => {
            let child = fields.get("atom").and_then(Value::as_u64).ok_or_else(|| {
                unsupported(&format!(
                    "a lexer token-layer parser {tag} atom {index} without a body"
                ))
            })? as usize;
            validate_parser(
                atoms,
                child,
                tail,
                stack,
                type_names,
                referenced,
                dialect,
                unsupported,
            )
        }
        "Tokens" => Err(unsupported("a nested lexer token layer")),
        other => Err(unsupported(&format!(
            "a character-level atom ({other}) in a lexer token-layer parser"
        ))),
    }
}

fn find_eof(atoms: &[Value], index: usize) -> Option<usize> {
    let mut stack = vec![index];
    let mut seen = BTreeSet::new();
    while let Some(i) = stack.pop() {
        if !seen.insert(i) {
            continue;
        }
        let (tag, fields) = match atom_tag(atoms, i, &|what| ExportError {
            message: what.to_string(),
        }) {
            Ok(parts) => parts,
            Err(_) => continue,
        };
        match tag {
            "Token" => {
                if fields.get("name").and_then(Value::as_str) == Some(EOF_TOKEN_NAME) {
                    return Some(i);
                }
            }
            "Sequence" | "Alternative" => {
                if let Some(children) = fields.get("atoms").and_then(Value::as_array) {
                    for c in children {
                        if let Some(c) = c.as_u64() {
                            stack.push(c as usize);
                        }
                    }
                }
            }
            "Repetition" | "Maybe" | "Named" | "Entity" => {
                if let Some(c) = fields.get("atom").and_then(Value::as_u64) {
                    stack.push(c as usize);
                }
            }
            _ => {}
        }
    }
    None
}

struct ParserCtx<'a> {
    atoms: &'a [Value],
    type_to_rules: &'a HashMap<&'a str, BTreeSet<usize>>,
    nullable: HashMap<usize, bool>,
    start: HashMap<usize, BTreeSet<usize>>,
    hidden_ids: &'a BTreeSet<usize>,
}

impl<'a> ParserCtx<'a> {
    fn atom_nullable(&mut self, index: usize) -> bool {
        if let Some(&hit) = self.nullable.get(&index) {
            return hit;
        }
        let (tag, fields) = match atom_tag(self.atoms, index, &|what| ExportError {
            message: what.to_string(),
        }) {
            Ok(parts) => parts,
            Err(_) => return false,
        };
        let out = match tag {
            "Token" => fields.get("name").and_then(Value::as_str) == Some(EOF_TOKEN_NAME),
            "Sequence" => fields
                .get("atoms")
                .and_then(Value::as_array)
                .map(|children| {
                    children
                        .iter()
                        .filter_map(Value::as_u64)
                        .all(|c| self.atom_nullable(c as usize))
                })
                .unwrap_or(true),
            "Alternative" => fields
                .get("atoms")
                .and_then(Value::as_array)
                .map(|children| {
                    children
                        .iter()
                        .filter_map(Value::as_u64)
                        .any(|c| self.atom_nullable(c as usize))
                })
                .unwrap_or(true),
            "Repetition" => {
                let child = fields.get("atom").and_then(Value::as_u64).unwrap_or(0) as usize;
                let min = fields.get("min").and_then(Value::as_u64).unwrap_or(0);
                min == 0 || self.atom_nullable(child)
            }
            "Maybe" => true,
            "Named" | "Entity" => {
                let child = fields.get("atom").and_then(Value::as_u64).unwrap_or(0) as usize;
                self.atom_nullable(child)
            }
            _ => false,
        };
        self.nullable.insert(index, out);
        out
    }

    fn start_rules(&mut self, index: usize) -> BTreeSet<usize> {
        if let Some(hit) = self.start.get(&index) {
            return hit.clone();
        }
        let (tag, fields) = match atom_tag(self.atoms, index, &|what| ExportError {
            message: what.to_string(),
        }) {
            Ok(parts) => parts,
            Err(_) => return BTreeSet::new(),
        };
        let mut out = BTreeSet::new();
        match tag {
            "Token" => {
                let name = fields.get("name").and_then(Value::as_str).unwrap_or("");
                if name != EOF_TOKEN_NAME {
                    if let Some(ids) = self.type_to_rules.get(name) {
                        out.extend(ids.iter().copied());
                    }
                }
            }
            "Sequence" => {
                let children: Vec<usize> = fields
                    .get("atoms")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_u64)
                            .map(|v| v as usize)
                            .collect()
                    })
                    .unwrap_or_default();
                for child in children {
                    out.extend(self.start_rules(child));
                    if !self.atom_nullable(child) {
                        break;
                    }
                }
            }
            "Alternative" => {
                let children: Vec<usize> = fields
                    .get("atoms")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_u64)
                            .map(|v| v as usize)
                            .collect()
                    })
                    .unwrap_or_default();
                for child in children {
                    out.extend(self.start_rules(child));
                }
            }
            "Repetition" | "Maybe" | "Named" | "Entity" => {
                let child = fields.get("atom").and_then(Value::as_u64).unwrap_or(0) as usize;
                out.extend(self.start_rules(child));
            }
            _ => {}
        }
        self.start.insert(index, out.clone());
        out
    }
}

/// Walk the parser tree accumulating, for every token type, the set of
/// rules that can start a lowered match right after a token of that
/// type (the hidden rules always can: the hidden star follows every
/// token). `after` is the set of rules that can start the continuation
/// following the current node.
fn collect_follows(
    ctx: &mut ParserCtx<'_>,
    index: usize,
    after: &BTreeSet<usize>,
    occ: &mut HashMap<String, BTreeSet<usize>>,
    stack: &mut Vec<usize>,
) -> Result<(), ExportError> {
    if stack.contains(&index) {
        return Ok(());
    }
    let (tag, fields) = atom_tag(ctx.atoms, index, &|what| ExportError {
        message: what.to_string(),
    })?;
    stack.push(index);
    let out = (|| -> Result<(), ExportError> {
        match tag {
            "Token" => {
                let name = fields.get("name").and_then(Value::as_str).unwrap_or("");
                if name != EOF_TOKEN_NAME {
                    let mut follow = ctx.hidden_ids.clone();
                    follow.extend(after.iter().copied());
                    occ.entry(name.to_string()).or_default().extend(follow);
                }
                Ok(())
            }
            "Sequence" => {
                let children: Vec<usize> = fields
                    .get("atoms")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_u64)
                            .map(|v| v as usize)
                            .collect()
                    })
                    .unwrap_or_default();
                // Continuation sets from the tail backwards: the last
                // child's continuation is the node's own `after`.
                let mut after_i: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); children.len()];
                let mut cur = after.clone();
                for i in (0..children.len()).rev() {
                    after_i[i] = cur.clone();
                    let mut next = if ctx.atom_nullable(children[i]) {
                        cur.clone()
                    } else {
                        BTreeSet::new()
                    };
                    next.extend(ctx.start_rules(children[i]));
                    cur = next;
                }
                for (i, &child) in children.iter().enumerate() {
                    collect_follows(ctx, child, &after_i[i], occ, stack)?;
                }
                Ok(())
            }
            "Alternative" => {
                let children: Vec<usize> = fields
                    .get("atoms")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_u64)
                            .map(|v| v as usize)
                            .collect()
                    })
                    .unwrap_or_default();
                for child in children {
                    collect_follows(ctx, child, after, occ, stack)?;
                }
                Ok(())
            }
            "Repetition" | "Maybe" | "Named" | "Entity" => {
                let child = fields.get("atom").and_then(Value::as_u64).unwrap_or(0) as usize;
                let child_after = if tag == "Repetition" {
                    let max = fields.get("max");
                    let single = matches!(max, Some(v) if v.as_u64() == Some(1));
                    if single {
                        after.clone()
                    } else {
                        let mut next = after.clone();
                        next.extend(ctx.start_rules(child));
                        next
                    }
                } else {
                    after.clone()
                };
                collect_follows(ctx, child, &child_after, occ, stack)
            }
            _ => Ok(()),
        }
    })();
    stack.pop();
    out
}
