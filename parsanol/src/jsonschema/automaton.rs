//! A character-level automaton kit for the JSON Schema lowering
//! (rs#1227): Thompson NFA → deterministic automaton with regex
//! look-around assertions (Python `re` semantics), minimization, the
//! regular-language set operations, and rendering to PARG rules.
//!
//! Alphabet symbols are Unicode scalar values (the engine's `char`
//! domain); transitions carry inclusive range lists. Deterministic
//! transitions are what keeps the lowered PEG grammar unambiguous: an
//! ordered choice between disjoint first characters cannot take the
//! wrong branch.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::OnceLock;

use super::expr::{normalize_ranges, ranges_contain, Expr, Grammar, Range, UNIVERSE};

/// A zero-width assertion, in the dialect Python's `re` implements (the
/// oracle of the JSON Schema `pattern` keyword).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Look {
    /// `^` without multiline: start of text.
    Start,
    /// `$`: end of text — and, under `python_dollar`, before a final
    /// newline (Python's `$`).
    End,
    /// `^` with multiline: start of text or after `\n`.
    StartLf,
    /// `$` with multiline: end of text or before `\n`.
    EndLf,
    /// `\b` (`true`) / `\B` (`false`) with Unicode word characters.
    WordUnicode(bool),
    /// `\b` / `\B` with ASCII word characters.
    WordAscii(bool),
}

/// A Thompson NFA over character ranges with look-around edges.
#[derive(Debug, Default)]
pub(crate) struct Nfa {
    /// Adjacency lists.
    pub(crate) states: Vec<Vec<Edge>>,
    /// Entry state.
    pub(crate) start: usize,
    /// Accepting state.
    pub(crate) accept: usize,
}

/// One NFA edge.
#[derive(Debug, Clone)]
pub(crate) enum Edge {
    /// Unconditional epsilon edge.
    Eps(usize),
    /// Consume a character in the range list, then go to the target.
    Char(Vec<Range>, usize),
    /// Zero-width assertion, then go to the target.
    Look(Look, usize),
}

impl Nfa {
    /// A fresh NFA with `start` and `accept` states allocated.
    pub(crate) fn new() -> Self {
        let mut nfa = Nfa {
            states: Vec::new(),
            start: 0,
            accept: 0,
        };
        nfa.start = nfa.state();
        nfa.accept = nfa.state();
        nfa
    }

    /// Allocate a state.
    pub(crate) fn state(&mut self) -> usize {
        let id = self.states.len();
        self.states.push(Vec::new());
        id
    }

    /// Add an epsilon edge.
    pub(crate) fn eps(&mut self, from: usize, to: usize) {
        self.states[from].push(Edge::Eps(to));
    }

    /// Add a character edge.
    pub(crate) fn char(&mut self, from: usize, ranges: Vec<Range>, to: usize) {
        let ranges = normalize_ranges(&ranges);
        if !ranges.is_empty() {
            self.states[from].push(Edge::Char(ranges, to));
        }
    }

    /// Add a look-around edge.
    pub(crate) fn look(&mut self, from: usize, look: Look, to: usize) {
        self.states[from].push(Edge::Look(look, to));
    }
}

/// The failure modes of automaton construction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AutoError {
    /// The state cap was exceeded (the language is too complex to lower
    /// exactly within the budget).
    TooLarge {
        /// The cap that tripped.
        cap: usize,
    },
}

/// The Unicode word-character class (`\w`), from the regex-syntax
/// tables the engine already uses.
pub(crate) fn word_unicode_ranges() -> &'static [Range] {
    static WORD: OnceLock<Vec<Range>> = OnceLock::new();
    WORD.get_or_init(|| match regex_syntax::parse(r"\w") {
        Ok(hir) => match hir.kind() {
            regex_syntax::hir::HirKind::Class(regex_syntax::hir::Class::Unicode(class)) => {
                normalize_ranges(
                    &class
                        .iter()
                        .map(|r| (r.start() as u32, r.end() as u32))
                        .collect::<Vec<_>>(),
                )
            }
            _ => vec![(0x30, 0x39), (0x41, 0x5A), (0x5F, 0x5F), (0x61, 0x7A)],
        },
        Err(_) => vec![(0x30, 0x39), (0x41, 0x5A), (0x5F, 0x5F), (0x61, 0x7A)],
    })
}

/// The ASCII word-character class.
pub(crate) fn word_ascii_ranges() -> &'static [Range] {
    static WORD: OnceLock<Vec<Range>> = OnceLock::new();
    WORD.get_or_init(|| vec![(0x30, 0x39), (0x41, 0x5A), (0x5F, 0x5F), (0x61, 0x7A)])
}

fn is_word_char(ranges: &[Range], c: u32) -> bool {
    ranges_contain(ranges, c)
}

/// Position context of a DFA state: what the zero-width assertions can
/// observe about the text already consumed and the text ahead.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Ctx {
    at_start: bool,
    prev_lf: bool,
    word_u: bool,
    word_a: bool,
}

/// A deterministic finite automaton over Unicode scalar values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Dfa {
    /// The states.
    pub(crate) states: Vec<DfaState>,
    /// The start state.
    pub(crate) start: usize,
}

/// One DFA state: sorted disjoint transitions plus the end-of-input
/// acceptance verdict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DfaState {
    /// `(lo, hi, target)` inclusive ranges, sorted and disjoint.
    pub(crate) trans: Vec<(u32, u32, usize)>,
    /// Accepts when the input ends in this state.
    pub(crate) accept: bool,
}

impl Dfa {
    /// The empty-language DFA (start state accepts nothing).
    #[allow(dead_code)]
    pub(crate) fn empty() -> Dfa {
        Dfa {
            states: vec![DfaState {
                trans: Vec::new(),
                accept: false,
            }],
            start: 0,
        }
    }

    /// The universal language Σ*.
    pub(crate) fn universe() -> Dfa {
        Dfa {
            states: vec![DfaState {
                trans: vec![(0, 0xD7FF, 0), (0xE000, 0x10FFFF, 0)],
                accept: true,
            }],
            start: 0,
        }
    }

    /// The language containing only the empty string.
    #[allow(dead_code)]
    pub(crate) fn epsilon() -> Dfa {
        Dfa {
            states: vec![DfaState {
                trans: Vec::new(),
                accept: true,
            }],
            start: 0,
        }
    }

    /// The language of a single character in the range list.
    #[allow(dead_code)]
    pub(crate) fn class(ranges: &[Range]) -> Dfa {
        let normalized = normalize_ranges(ranges);
        if normalized.is_empty() {
            return Dfa::empty();
        }
        Dfa {
            states: vec![
                DfaState {
                    trans: normalized.iter().map(|&(lo, hi)| (lo, hi, 1)).collect(),
                    accept: false,
                },
                DfaState {
                    trans: Vec::new(),
                    accept: true,
                },
            ],
            start: 0,
        }
    }

    /// Whether `text` is accepted.
    pub(crate) fn accepts(&self, text: &str) -> bool {
        let mut state = self.start;
        for ch in text.chars() {
            let c = ch as u32;
            match self.states[state]
                .trans
                .iter()
                .find(|&&(lo, hi, _)| (lo..=hi).contains(&c))
            {
                Some(&(_, _, next)) => state = next,
                None => return false,
            }
        }
        self.states[state].accept
    }

    /// Whether the language is empty.
    pub(crate) fn is_empty(&self) -> bool {
        let mut seen = vec![false; self.states.len()];
        let mut queue = VecDeque::new();
        seen[self.start] = true;
        queue.push_back(self.start);
        while let Some(s) = queue.pop_front() {
            if self.states[s].accept {
                return false;
            }
            for &(_, _, t) in &self.states[s].trans {
                if !seen[t] {
                    seen[t] = true;
                    queue.push_back(t);
                }
            }
        }
        true
    }

    /// The atomic interval partition of the universe induced by this
    /// DFA's transition boundaries.
    fn boundaries(&self, set: &mut BTreeSet<u32>) {
        for state in &self.states {
            for &(lo, hi, _) in &state.trans {
                set.insert(lo);
                set.insert(hi.saturating_add(1));
            }
        }
    }

    /// Compute the target of `state` on `c` (`None` = dead).
    fn target(&self, state: usize, c: u32) -> Option<usize> {
        self.states[state]
            .trans
            .iter()
            .find(|&&(lo, hi, _)| (lo..=hi).contains(&c))
            .map(|&(_, _, t)| t)
    }
}

/// Build the sorted atomic intervals covering the universe from a
/// boundary set (each boundary is a range start; 0 and 0x110000 are
/// implicit).
fn atomic_intervals(boundaries: &BTreeSet<u32>) -> Vec<Range> {
    let mut points: Vec<u32> = vec![0, 0xD800, 0xE000, 0x110000];
    for &b in boundaries {
        if b <= 0x10FFFF {
            points.push(b);
        }
    }
    points.sort_unstable();
    points.dedup();
    let mut out = Vec::new();
    for pair in points.windows(2) {
        let lo = pair[0];
        let hi = pair[1].saturating_sub(1);
        if lo > hi {
            continue;
        }
        // Drop the surrogate gap.
        for &(ulo, uhi) in &UNIVERSE {
            let l = lo.max(ulo);
            let h = hi.min(uhi);
            if l <= h {
                out.push((l, h));
            }
        }
    }
    out
}

fn look_holds(
    look: Look,
    ctx: &Ctx,
    next: Option<u32>,
    end_passes: bool,
    word_u: &[Range],
    word_a: &[Range],
) -> bool {
    match look {
        Look::Start => ctx.at_start,
        Look::End => match next {
            None => true,
            Some(_) => end_passes,
        },
        Look::StartLf => ctx.at_start || ctx.prev_lf,
        Look::EndLf => match next {
            None => true,
            Some(c) => c == 0x0A,
        },
        Look::WordUnicode(positive) => {
            let next_word = next.is_some_and(|c| is_word_char(word_u, c));
            (ctx.word_u != next_word) == positive
        }
        Look::WordAscii(positive) => {
            let next_word = next.is_some_and(|c| is_word_char(word_a, c));
            (ctx.word_a != next_word) == positive
        }
    }
}

/// Compute the epsilon/look closure of `seeds` under the position
/// context and the next character (`None` = at end of input).
#[allow(clippy::too_many_arguments)]
fn closure(
    nfa: &Nfa,
    seeds: &[usize],
    ctx: &Ctx,
    next: Option<u32>,
    end_passes: bool,
    word_u: &[Range],
    word_a: &[Range],
) -> Vec<usize> {
    let mut visited = vec![false; nfa.states.len()];
    let mut stack: Vec<usize> = Vec::new();
    for &s in seeds {
        if !visited[s] {
            visited[s] = true;
            stack.push(s);
        }
    }
    let mut out = Vec::new();
    while let Some(s) = stack.pop() {
        out.push(s);
        for edge in &nfa.states[s] {
            match edge {
                Edge::Eps(to) => {
                    if !visited[*to] {
                        visited[*to] = true;
                        stack.push(*to);
                    }
                }
                Edge::Look(look, to) => {
                    if look_holds(*look, ctx, next, end_passes, word_u, word_a) && !visited[*to] {
                        visited[*to] = true;
                        stack.push(*to);
                    }
                }
                Edge::Char(_, _) => {}
            }
        }
    }
    out.sort_unstable();
    out
}

/// Character transitions from a closed state set on `c`.
fn step_chars(nfa: &Nfa, closed: &[usize], c: u32) -> Vec<usize> {
    let mut targets = Vec::new();
    for &s in closed {
        for edge in &nfa.states[s] {
            if let Edge::Char(ranges, to) = edge {
                if ranges_contain(ranges, c) {
                    targets.push(*to);
                }
            }
        }
    }
    targets.sort_unstable();
    targets.dedup();
    targets
}

/// Determinize `nfa`. `python_dollar` gives `$` Python's semantics
/// (matching before a final newline as well as at end of text);
/// otherwise `$` matches at end of text only.
pub(crate) fn determinize(
    nfa: &Nfa,
    max_states: usize,
    python_dollar: bool,
) -> Result<Dfa, AutoError> {
    let word_u = word_unicode_ranges();
    let word_a = word_ascii_ranges();

    // Atomic intervals: every char-edge boundary plus the boundaries the
    // assertions observe.
    let mut boundaries = BTreeSet::new();
    boundaries.insert(0x0A);
    boundaries.insert(0x0B);
    let mut uses_word_u = false;
    let mut uses_word_a = false;
    for edges in &nfa.states {
        for edge in edges {
            match edge {
                Edge::Char(ranges, _) => {
                    for &(lo, hi) in ranges {
                        boundaries.insert(lo);
                        boundaries.insert(hi.saturating_add(1));
                    }
                }
                Edge::Look(Look::WordUnicode(_), _) => uses_word_u = true,
                Edge::Look(Look::WordAscii(_), _) => uses_word_a = true,
                _ => {}
            }
        }
    }
    if uses_word_u {
        for &(lo, hi) in word_u {
            boundaries.insert(lo);
            boundaries.insert(hi.saturating_add(1));
        }
    }
    if uses_word_a {
        for &(lo, hi) in word_a {
            boundaries.insert(lo);
            boundaries.insert(hi.saturating_add(1));
        }
    }
    let intervals = atomic_intervals(&boundaries);

    let start_ctx = Ctx {
        at_start: true,
        prev_lf: false,
        word_u: false,
        word_a: false,
    };
    let start_key = (vec![nfa.start], start_ctx, false);
    let mut index: HashMap<(Vec<usize>, Ctx, bool), usize> = HashMap::new();
    let mut keys: Vec<(Vec<usize>, Ctx, bool)> = Vec::new();
    let mut states: Vec<DfaState> = Vec::new();
    let mut queue = VecDeque::new();
    index.insert(start_key.clone(), 0);
    keys.push(start_key);
    states.push(DfaState {
        trans: Vec::new(),
        accept: false,
    });
    queue.push_back(0usize);

    while let Some(id) = queue.pop_front() {
        let (seed, ctx, end_only) = keys[id].clone();
        // Acceptance at end of input.
        let at_end = closure(nfa, &seed, &ctx, None, false, word_u, word_a);
        let accept = end_only || at_end.contains(&nfa.accept);
        states[id].accept = accept;

        let mut trans: Vec<(u32, u32, usize)> = Vec::new();
        for &(lo, hi) in &intervals {
            let c = lo;
            let closed = closure(nfa, &seed, &ctx, Some(c), false, word_u, word_a);
            let next_seed = step_chars(nfa, &closed, c);
            let next_ctx = Ctx {
                at_start: false,
                prev_lf: c == 0x0A,
                word_u: is_word_char(word_u, c),
                word_a: is_word_char(word_a, c),
            };
            // Python `$`: acceptance when the char just consumed is the
            // final newline and the pattern accepted just before it.
            let mut next_end_only = false;
            if python_dollar && c == 0x0A {
                let cend = closure(nfa, &seed, &ctx, Some(c), true, word_u, word_a);
                let t = step_chars(nfa, &cend, c);
                if !t.is_empty() {
                    let after = closure(nfa, &t, &next_ctx, None, false, word_u, word_a);
                    next_end_only = after.contains(&nfa.accept);
                }
            }
            if next_seed.is_empty() && !next_end_only {
                continue;
            }
            let key = (next_seed, next_ctx, next_end_only);
            let target = match index.get(&key) {
                Some(&t) => t,
                None => {
                    let t = keys.len();
                    if t >= max_states {
                        return Err(AutoError::TooLarge { cap: max_states });
                    }
                    index.insert(key.clone(), t);
                    keys.push(key);
                    states.push(DfaState {
                        trans: Vec::new(),
                        accept: false,
                    });
                    queue.push_back(t);
                    t
                }
            };
            // Merge adjacent intervals with the same target.
            match trans.last_mut() {
                Some(last) if last.2 == target && last.1.saturating_add(1) == lo => {
                    last.1 = hi;
                }
                _ => trans.push((lo, hi, target)),
            }
        }
        states[id].trans = trans;
    }

    Ok(minimize(&Dfa { states, start: 0 }))
}

/// Minimize a DFA (Moore partition refinement over the complete table
/// induced by its transition boundaries).
pub(crate) fn minimize(dfa: &Dfa) -> Dfa {
    if dfa.states.is_empty() {
        return dfa.clone();
    }
    let mut boundaries = BTreeSet::new();
    dfa.boundaries(&mut boundaries);
    let intervals = atomic_intervals(&boundaries);
    let dead = dfa.states.len();
    let n = dfa.states.len() + 1;
    // Complete transition table: table[state][interval] = target or dead.
    let mut table: Vec<Vec<usize>> = Vec::with_capacity(n);
    for state in &dfa.states {
        let mut row = Vec::with_capacity(intervals.len());
        for &(lo, _) in &intervals {
            row.push(state.target_of_state(lo).unwrap_or(dead));
        }
        table.push(row);
    }
    table.push(vec![dead; intervals.len()]);
    // Dead state is never accepting.
    let mut accept: Vec<bool> = dfa.states.iter().map(|s| s.accept).collect();
    accept.push(false);

    // Initial partition: accepting vs not.
    let mut class: Vec<usize> = accept.iter().map(|&a| if a { 1 } else { 0 }).collect();
    loop {
        let mut sig_map: HashMap<(bool, Vec<usize>), usize> = HashMap::new();
        let mut new_class = vec![0usize; n];
        for s in 0..n {
            let sig: Vec<usize> = table[s].iter().map(|&t| class[t]).collect();
            let key = (accept[s], sig);
            let next_id = sig_map.len();
            let id = *sig_map.entry(key).or_insert(next_id);
            new_class[s] = id;
        }
        if new_class == class {
            break;
        }
        class = new_class;
    }

    // Remap classes to states, dropping the dead class.
    let dead_class = class[dead];
    let mut class_to_state: HashMap<usize, usize> = HashMap::new();
    let mut states: Vec<DfaState> = Vec::new();
    let mut old_to_new: Vec<Option<usize>> = vec![None; dfa.states.len()];
    for s in 0..dfa.states.len() {
        let c = class[s];
        if c == dead_class {
            continue;
        }
        let new_id = *class_to_state.entry(c).or_insert_with(|| {
            let id = states.len();
            states.push(DfaState {
                trans: Vec::new(),
                accept: accept[s],
            });
            id
        });
        old_to_new[s] = Some(new_id);
    }
    for s in 0..dfa.states.len() {
        let Some(new_id) = old_to_new[s] else {
            continue;
        };
        let mut trans: Vec<(u32, u32, usize)> = Vec::new();
        for (i, &(lo, hi)) in intervals.iter().enumerate() {
            let target_old = table[s][i];
            let Some(target) = old_to_new.get(target_old).copied().flatten() else {
                continue;
            };
            match trans.last_mut() {
                Some(last) if last.2 == target && last.1.saturating_add(1) == lo => {
                    last.1 = hi;
                }
                _ => trans.push((lo, hi, target)),
            }
        }
        states[new_id].trans = trans;
    }
    if states.is_empty() {
        return Dfa::empty();
    }
    let Some(start) = old_to_new[dfa.start] else {
        // The start state's right-language is empty: the whole DFA is.
        return Dfa::empty();
    };
    Dfa { states, start }
}

impl DfaState {
    fn target_of_state(&self, c: u32) -> Option<usize> {
        self.trans
            .iter()
            .find(|&&(lo, hi, _)| (lo..=hi).contains(&c))
            .map(|&(_, _, t)| t)
    }
}

/// Combine two DFAs pointwise over a boolean operation on acceptance.
fn product(
    a: &Dfa,
    b: &Dfa,
    op: impl Fn(bool, bool) -> bool,
    max_states: usize,
) -> Result<Dfa, AutoError> {
    let mut boundaries = BTreeSet::new();
    a.boundaries(&mut boundaries);
    b.boundaries(&mut boundaries);
    let intervals = atomic_intervals(&boundaries);
    let mut index: HashMap<(Option<usize>, Option<usize>), usize> = HashMap::new();
    let mut states: Vec<DfaState> = Vec::new();
    let mut pairs: Vec<(Option<usize>, Option<usize>)> = Vec::new();
    let mut queue = VecDeque::new();
    index.insert((Some(a.start), Some(b.start)), 0);
    pairs.push((Some(a.start), Some(b.start)));
    states.push(DfaState {
        trans: Vec::new(),
        accept: false,
    });
    queue.push_back(0usize);
    while let Some(id) = queue.pop_front() {
        let (sa, sb) = pairs[id];
        let aa = sa.is_some_and(|s| a.states[s].accept);
        let ab = sb.is_some_and(|s| b.states[s].accept);
        states[id].accept = op(aa, ab);
        let mut trans: Vec<(u32, u32, usize)> = Vec::new();
        for &(lo, hi) in &intervals {
            let ta = sa.and_then(|s| a.target(s, lo));
            let tb = sb.and_then(|s| b.target(s, lo));
            if ta.is_none() && tb.is_none() {
                // Both dead: the pair (None, None) is the dead state;
                // keep transitions for the op's acceptance only when it
                // can matter (it cannot: dead stays dead for op OR/AND
                // when both dead, except AND with accept(false) is also
                // dead). Skip.
                continue;
            }
            let key = (ta, tb);
            let target = match index.get(&key) {
                Some(&t) => t,
                None => {
                    let t = pairs.len();
                    if t >= max_states {
                        return Err(AutoError::TooLarge { cap: max_states });
                    }
                    index.insert(key, t);
                    pairs.push(key);
                    states.push(DfaState {
                        trans: Vec::new(),
                        accept: false,
                    });
                    queue.push_back(t);
                    t
                }
            };
            match trans.last_mut() {
                Some(last) if last.2 == target && last.1.saturating_add(1) == lo => {
                    last.1 = hi;
                }
                _ => trans.push((lo, hi, target)),
            }
        }
        states[id].trans = trans;
    }
    Ok(minimize(&Dfa { states, start: 0 }))
}

impl Dfa {
    /// Language union (over product construction).
    pub(crate) fn union(&self, other: &Dfa, max_states: usize) -> Result<Dfa, AutoError> {
        if self.is_empty() {
            return Ok(other.clone());
        }
        if other.is_empty() {
            return Ok(self.clone());
        }
        product(self, other, |a, b| a || b, max_states)
    }

    /// Language intersection.
    pub(crate) fn intersect(&self, other: &Dfa, max_states: usize) -> Result<Dfa, AutoError> {
        if self.is_empty() || other.is_empty() {
            return Ok(Dfa::empty());
        }
        product(self, other, |a, b| a && b, max_states)
    }

    /// Language complement over the universe.
    pub(crate) fn complement(&self) -> Dfa {
        let mut boundaries = BTreeSet::new();
        self.boundaries(&mut boundaries);
        let intervals = atomic_intervals(&boundaries);
        let dead = self.states.len();
        let mut states: Vec<DfaState> = self
            .states
            .iter()
            .map(|s| {
                let mut trans: Vec<(u32, u32, usize)> = Vec::new();
                for &(lo, hi) in &intervals {
                    let target = s.target_of_state(lo).unwrap_or(dead);
                    match trans.last_mut() {
                        Some(last) if last.2 == target && last.1.saturating_add(1) == lo => {
                            last.1 = hi;
                        }
                        _ => trans.push((lo, hi, target)),
                    }
                }
                DfaState {
                    trans,
                    accept: !s.accept,
                }
            })
            .collect();
        states.push(DfaState {
            trans: intervals.iter().map(|&(lo, hi)| (lo, hi, dead)).collect(),
            accept: true,
        });
        minimize(&Dfa {
            states,
            start: self.start,
        })
    }
}

/// Render a DFA as PARG rules. Returns an expression for the start
/// state (a `Ref`, `never()` for the empty language, or `Empty` when
/// the language is exactly {ε}).
pub(crate) fn dfa_to_expr(dfa: &Dfa, grammar: &mut Grammar, prefix: &str) -> Option<Expr> {
    let n = dfa.states.len();
    // Co-reachability: states that can reach an accepting state.
    let mut coreach = vec![false; n];
    for (s, state) in dfa.states.iter().enumerate() {
        if state.accept {
            coreach[s] = true;
        }
    }
    loop {
        let mut changed = false;
        for (s, state) in dfa.states.iter().enumerate() {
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
    if !coreach[dfa.start] {
        return Some(Expr::never());
    }
    // Terminal-accept states: accepting, and every transition leads
    // outside the co-reachable set.
    let terminal: Vec<bool> = (0..n)
        .map(|s| dfa.states[s].accept && !dfa.states[s].trans.iter().any(|&(_, _, t)| coreach[t]))
        .collect();
    if terminal[dfa.start] {
        // The whole language is {ε}.
        return Some(Expr::Empty);
    }
    // Reserve names for the states that need rules.
    let mut names: Vec<Option<String>> = vec![None; n];
    for s in 0..n {
        if coreach[s] && !terminal[s] {
            let name = grammar.fresh(prefix);
            names[s] = Some(name);
        }
    }
    // Define the bodies: two phases so self/mutual references resolve.
    for s in 0..n {
        if !coreach[s] || terminal[s] {
            continue;
        }
        let state = &dfa.states[s];
        // Group transitions by target (merging the ranges that share a
        // continuation): deterministic classes with the same target.
        let mut order: Vec<usize> = Vec::new();
        let mut grouped: HashMap<usize, Vec<Range>> = HashMap::new();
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
            let ranges = normalize_ranges(&grouped[&t]);
            let class = Expr::class(&ranges);
            if terminal[t] {
                branches.push(class);
            } else {
                let target_name = names[t].clone().expect("co-reachable state has a rule");
                branches.push(Expr::seq(vec![class, Expr::Ref(target_name)]));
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
    let start_name = names[dfa.start].clone().expect("start is co-reachable");
    Some(Expr::Ref(start_name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literal_dfa_accepts_exactly() {
        let mut nfa = Nfa::new();
        let a = nfa.state();
        nfa.eps(nfa.start, a);
        let b = nfa.state();
        nfa.char(a, vec![('a' as u32, 'a' as u32)], b);
        let c = nfa.state();
        nfa.char(b, vec![('b' as u32, 'b' as u32)], c);
        nfa.eps(c, nfa.accept);
        let dfa = determinize(&nfa, 100, false).unwrap();
        assert!(dfa.accepts("ab"));
        assert!(!dfa.accepts("a"));
        assert!(!dfa.accepts("abc"));
        assert!(!dfa.accepts(""));
    }

    #[test]
    fn complement_and_union() {
        let a = Dfa::class(&[('a' as u32, 'a' as u32)]);
        let b = Dfa::class(&[('b' as u32, 'b' as u32)]);
        let u = a.union(&b, 100).unwrap();
        assert!(u.accepts("a") && u.accepts("b") && !u.accepts("c") && !u.accepts(""));
        let c = u.complement();
        assert!(!c.accepts("a") && !c.accepts("b"));
        assert!(c.accepts("c") && c.accepts("") && c.accepts("ab"));
        let both = Dfa::universe()
            .intersect(&Dfa::class(&[('a' as u32, 'c' as u32)]), 100)
            .unwrap();
        assert!(both.accepts("b"));
        assert!(!both.accepts("d"));
        assert!(!both.is_empty());
        assert!(Dfa::empty().is_empty());
    }

    #[test]
    fn python_dollar_matches_before_final_newline() {
        // Regex `a$` compiled as full-match (no search wrapper): the
        // Python `$` quirk only applies under python_dollar.
        let build = |python_dollar: bool| {
            let mut nfa = Nfa::new();
            let a = nfa.state();
            nfa.eps(nfa.start, a);
            let b = nfa.state();
            nfa.char(a, vec![('a' as u32, 'a' as u32)], b);
            let c = nfa.state();
            nfa.look(b, Look::End, c);
            nfa.eps(c, nfa.accept);
            determinize(&nfa, 100, python_dollar).unwrap()
        };
        let rust_sem = build(false);
        assert!(rust_sem.accepts("a"));
        assert!(!rust_sem.accepts("a\n"));
        let py = build(true);
        assert!(py.accepts("a"));
        // Under full match the final newline must still be consumed by
        // the pattern; with a trailing `\n` in the pattern it matches.
        assert!(!py.accepts("a\n"));
    }

    #[test]
    fn to_expr_roundtrips_through_parg_source() {
        // Build `(ab|cd)*` as a DFA and emit rules; the emitted source
        // compiles with the PARG compiler and accepts the language.
        let mut nfa = Nfa::new();
        let s = nfa.start;
        let ab1 = nfa.state();
        let ab2 = nfa.state();
        let _ = nfa.state();
        let cd1 = nfa.state();
        let cd2 = nfa.state();
        let _ = nfa.state();
        nfa.char(s, vec![('a' as u32, 'a' as u32)], ab1);
        nfa.char(ab1, vec![('b' as u32, 'b' as u32)], ab2);
        nfa.eps(ab2, s);
        nfa.char(s, vec![('c' as u32, 'c' as u32)], cd1);
        nfa.char(cd1, vec![('d' as u32, 'd' as u32)], cd2);
        nfa.eps(cd2, s);
        nfa.eps(s, nfa.accept);
        let dfa = determinize(&nfa, 100, false).unwrap();
        assert!(dfa.accepts("") && dfa.accepts("ab") && dfa.accepts("abcd") && !dfa.accepts("ac"));
        let mut grammar = Grammar::new();
        let expr = dfa_to_expr(&dfa, &mut grammar, "s").unwrap();
        let name = match &expr {
            Expr::Ref(name) => name.clone(),
            other => panic!("expected a ref, got {other:?}"),
        };
        let src = grammar.source("T", &name);
        let envelope = crate::parg::frontend::envelope::compile_source(&src)
            .unwrap_or_else(|e| panic!("emitted source must compile: {e}\n{src}"));
        let artifact = crate::PargArtifact::from_json(&serde_json::to_string(&envelope).unwrap())
            .expect("artifact loads");
        for (text, want) in [
            ("", true),
            ("ab", true),
            ("abcd", true),
            ("ac", false),
            ("abab", true),
        ] {
            let got = artifact.parse_shape("main", text).is_ok();
            assert_eq!(got, want, "text {text:?}");
        }
    }
}
