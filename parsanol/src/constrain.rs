//! The constrained-decoding oracle (rs#530): a parsanol artifact plus
//! a tokenizer's token strings compile to per-step valid-token sets.
//!
//! The state oracle is the recovering envelope's consumed position: a
//! token extends the prefix validly iff the parse of `prefix + token`
//! consumes at least one byte past the prefix (or parses outright).
//! Over-acceptance of a half-matched token is safe at the character
//! level — the next step's mask re-checks the accumulated text, and a
//! dead end never masks the model into an impossible state.

use crate::PargArtifact;
use serde_json::Value;

/// The little-endian wire bytes of a packed mask word slice (rs#988).
/// On a little-endian target a `u32` slice's bytes ARE the wire's LE word
/// bytes, so the encode is one copy; other targets stage per-word.
fn encode_wire(words: &[u32]) -> Vec<u8> {
    let bytes = words.len() * 4;
    let mut out = Vec::with_capacity(bytes + 1);
    #[cfg(target_endian = "little")]
    {
        // SAFETY: `words` is a live slice of `bytes` bytes; the pointer
        // cast only reinterprets each u32 as its native (wire-order) LE
        // byte encoding, and `out` has room for all of them.
        out.extend_from_slice(unsafe {
            std::slice::from_raw_parts(words.as_ptr().cast::<u8>(), bytes)
        });
    }
    #[cfg(not(target_endian = "little"))]
    {
        let mut buf = [0u8; 256];
        for chunk in words.chunks(64) {
            let n = chunk.len() * 4;
            for (dst, w) in buf[..n].chunks_exact_mut(4).zip(chunk) {
                dst.copy_from_slice(&w.to_le_bytes());
            }
            out.extend_from_slice(&buf[..n]);
        }
    }
    out
}

/// One tokenizer entry: the token id and its decoded text.
#[derive(Debug, Clone)]
pub struct Token {
    /// The tokenizer's id.
    pub id: u64,
    /// The token's decoded text.
    pub text: String,
}

/// The per-step mask oracle over one artifact entry.
pub struct TokenOracle<'a> {
    artifact: &'a PargArtifact,
    entry: &'a str,
    vocab: Vec<Token>,
}

impl<'a> TokenOracle<'a> {
    /// Build the oracle over one artifact entry and a tokenizer's
    /// decoded vocabulary.
    pub fn new(artifact: &'a PargArtifact, entry: &'a str, vocab: Vec<Token>) -> Self {
        Self {
            artifact,
            entry,
            vocab,
        }
    }

    /// Whether `candidate` extends `prefix` without dead-ending the
    /// parse. The consuming bound: the recovering envelope's deepest
    /// success must reach past the prefix (the failure wire's offset,
    /// or a full parse).
    pub fn extends(&self, prefix: &str, candidate: &str) -> bool {
        let text = format!("{prefix}{candidate}");
        let boundary = prefix.len();
        match self.artifact.parse_shape_recovering(self.entry, &text) {
            Ok(envelope) => envelope_oracle(&envelope, boundary),
            Err(_) => false,
        }
    }

    /// The valid token ids at `prefix` (the per-step mask set).
    pub fn valid_tokens(&self, prefix: &str) -> Vec<u64> {
        self.vocab
            .iter()
            .filter(|t| self.extends(prefix, &t.text))
            .map(|t| t.id)
            .collect()
    }

    /// The state tracker's step: extend the prefix with `token_text`
    /// and report the new state — finished (a full parse), alive (the
    /// prefix consumes), or dead (the oracle rejects).
    pub fn step(&self, prefix: &str, token_text: &str) -> StepState {
        let text = format!("{prefix}{token_text}");
        if self.artifact.parse_shape(self.entry, &text).is_ok() {
            return StepState::Finished;
        }
        if self.extends(prefix, token_text) {
            StepState::Alive
        } else {
            StepState::Dead
        }
    }

    /// The greedy generator: the deterministic loop driving the oracle
    /// — the first valid token by id each step, until a full parse or
    /// the cap. This is the state-tracker harness the demo runtime
    /// wraps: the mask source is exactly this valid_tokens call.
    pub fn generate(&self, cap: usize) -> Option<(String, Vec<u64>)> {
        let mut prefix = String::new();
        let mut picked: Vec<u64> = Vec::new();
        if self.artifact.parse_shape(self.entry, &prefix).is_ok() {
            return Some((prefix, picked));
        }
        for _ in 0..cap {
            let ids = self.valid_tokens(&prefix);
            let id = *ids.iter().min()?;
            let text = self
                .vocab
                .iter()
                .find(|t| t.id == id)
                .expect("the picked id is from the vocab")
                .text
                .clone();
            prefix.push_str(&text);
            picked.push(id);
            if self.artifact.parse_shape(self.entry, &prefix).is_ok() {
                return Some((prefix, picked));
            }
        }
        None
    }
}

/// The recovering envelope's consumed bound: an ok parse (the whole
/// input consumed) or the failure offset past the prefix boundary.
fn envelope_oracle(envelope: &Value, boundary: usize) -> bool {
    if envelope["ok"].as_bool() == Some(true) {
        return true;
    }
    // The failure wire: the parse consumed up to `consumed_upto` —
    // the token's bytes participate iff that exceeds the prefix.
    envelope["consumed_upto"]
        .as_u64()
        .is_some_and(|c| c as usize > boundary)
}

/// The generation outcome after one token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepState {
    /// The accumulated text parses fully.
    Finished,
    /// The token extends the parse; the generation continues.
    Alive,
    /// The oracle rejects the token at this prefix.
    Dead,
}

/// The per-step mask in the llguidance-compatible token-bitmask wire:
/// one bit per vocabulary token, packed little-endian into u32 words
/// (bit i of word i/32 = token i). The bytes serialize as-is for the
/// logits-processor interface.
#[derive(Debug, Clone)]
pub struct TokenBitmask {
    /// The packed words: bit i of word i/32 = token i allowed.
    pub words: Vec<u32>,
    /// The vocabulary size the mask covers.
    pub vocab_size: usize,
}

impl TokenBitmask {
    /// Whether the token id passes the mask.
    pub fn is_allowed(&self, token_id: u64) -> bool {
        let id = token_id as usize;
        id < self.vocab_size && self.words[id / 32] & (1 << (id % 32)) != 0
    }

    /// The little-endian word bytes (the wire form).
    pub fn to_wire(&self) -> Vec<u8> {
        // One spare byte: the C ABI appends the C-string NUL without
        // reallocating the exact-sized mask buffer (rs#982). The bulk
        // little-endian copy replaces the per-word staging pass (rs#988).
        encode_wire(&self.words)
    }
}

/// The logits-processor-side mask emitter: the bridge between the
/// oracle and a runtime's per-step masking loop (rs#530's runtime
/// integration seam).
pub struct MaskEmitter<'a> {
    oracle: TokenOracle<'a>,
}

impl<'a> MaskEmitter<'a> {
    /// Wrap the oracle as a mask emitter.
    pub fn new(oracle: TokenOracle<'a>) -> Self {
        Self { oracle }
    }

    /// The mask for the next generation step at `prefix`.
    pub fn mask_for(&self, prefix: &str) -> TokenBitmask {
        // The bitset is id-indexed: size by the largest id, not the
        // entry count — tokenizer ids may be sparse or 1-based.
        let vocab_size = self
            .oracle
            .vocab
            .iter()
            .map(|t| t.id as usize)
            .max()
            .unwrap_or(0)
            .saturating_add(1);
        let mut words = vec![0u32; vocab_size.div_ceil(32)];
        for t in &self.oracle.vocab {
            if self.oracle.extends(prefix, &t.text) {
                words[(t.id as usize) / 32] |= 1 << ((t.id as usize) % 32);
            }
        }
        TokenBitmask { words, vocab_size }
    }

    /// The constrained generation loop from the empty prefix.
    pub fn generate(
        &self,
        cap: usize,
        sample: impl Fn(&TokenBitmask) -> u64,
    ) -> Option<(String, Vec<u64>, bool)> {
        self.generate_from("", cap, sample)
    }

    /// The loop seeded at `prefix` (the mid-generation entry: the
    /// runtime replays its own tokens into the tracker and continues).
    pub fn generate_from(
        &self,
        prefix: &str,
        cap: usize,
        sample: impl Fn(&TokenBitmask) -> u64,
    ) -> Option<(String, Vec<u64>, bool)> {
        let mut prefix = prefix.to_string();
        let mut picked = Vec::new();
        if self
            .oracle
            .artifact
            .parse_shape(self.oracle.entry, &prefix)
            .is_ok()
        {
            return Some((prefix, picked, true));
        }
        for _ in 0..cap {
            let mask = self.mask_for(&prefix);
            if mask.words.iter().all(|&w| w == 0) {
                return None; // the valid set drained: the relaxation
                             // path (the recovery envelope) is the
                             // designed continuation
            }
            let id = sample(&mask);
            let text = self.oracle.vocab.iter().find(|t| t.id == id)?.text.clone();
            prefix.push_str(&text);
            picked.push(id);
            if self
                .oracle
                .artifact
                .parse_shape(self.oracle.entry, &prefix)
                .is_ok()
            {
                return Some((prefix, picked, true));
            }
            // Alive by construction: the mask allowed this token, so
            // the parse consumed past the boundary. (A step() check
            // here would misclassify fully-consumed-but-incomplete
            // prefixes as dead — the empty extension consumes
            // nothing.)
        }
        Some((prefix, picked, false))
    }

    /// The relaxed generation loop — the recovery relaxation. The
    /// seed rides as picked token ids (the runtime's own rollout,
    /// possibly off-mask), so when the mask drains at a depth the
    /// loop pops the last pick, bans it at that depth, and retries:
    /// a DFS over the mask lattice that finds a completion whenever
    /// one exists within the budget. This is the no-dead-end
    /// continuation the FSM mask compilers cannot offer — every
    /// re-mask is a fresh oracle parse, so backtracking is free.
    pub fn generate_relaxed(
        &self,
        seed: &[u64],
        budget: usize,
        sample: impl Fn(&TokenBitmask) -> u64,
    ) -> Option<(String, Vec<u64>, bool)> {
        let text_of = |id: u64| -> Option<String> {
            self.oracle
                .vocab
                .iter()
                .find(|t| t.id == id)
                .map(|t| t.text.clone())
        };
        let mut picks: Vec<u64> = seed.to_vec();
        // banned[d] = ids refused at depth d (the drained branches).
        let mut banned: Vec<Vec<u64>> = vec![Vec::new(); picks.len() + 1];
        let mut steps = 0usize;
        loop {
            if steps >= budget {
                let prefix: String = picks.iter().filter_map(|id| text_of(*id)).collect();
                return Some((prefix, picks, false));
            }
            steps += 1;
            let prefix: String = picks.iter().filter_map(|id| text_of(*id)).collect();
            if self
                .oracle
                .artifact
                .parse_shape(self.oracle.entry, &prefix)
                .is_ok()
            {
                return Some((prefix, picks, true));
            }
            let mut mask = self.mask_for(&prefix);
            for &b in &banned[picks.len()] {
                let i = b as usize;
                if i < mask.vocab_size {
                    mask.words[i / 32] &= !(1 << (i % 32));
                }
            }
            if mask.words.iter().all(|&w| w == 0) {
                let last = picks.pop()?;
                banned.truncate(picks.len() + 1);
                banned[picks.len()].push(last);
                continue;
            }
            let id = sample(&mask);
            text_of(id)?;
            picks.push(id);
            banned.push(Vec::new());
        }
    }
}

/// The stateful mask oracle (rs#743). The shipped `parsanol_mask_step`
/// was stateless: every call rebuilt the `TokenOracle` (a full
/// vocabulary clone) and ran the recovery pipeline — spine discovery,
/// journaling parse, arena pairs — PER CANDIDATE TOKEN, so a single
/// 32k-vocab mask cost ~30 ms and a 128k one crossed eleven seconds
/// (the head-to-head receipt, 2026-11-28). This oracle owns the
/// session instead: one memo cache shared across every candidate
/// parse, so the prefix region parses ONCE per step and every later
/// candidate rides packrat hits.
///
/// Safety of the sharing: entries below the LONGEST COMMON PREFIX of
/// every text parsed since their creation are same-text same-outcome
/// (the packrat contract), so each candidate parse first prunes to
/// that region. Entries ABOVE it belong to some other candidate's or
/// step's bytes and would be false hits — they go. Only arena-free
/// survivors (InputRef/Nil: input-relative, no pool indices) are kept
/// — pool-backed entries point into a dropped candidate arena and
/// would dangle; this is the snapshot tier's retention rule, minus
/// the adoption (no tree crosses a candidate boundary here).
/// Character-equivalence partitioning derived from a grammar's terminal atoms.
/// Two characters in the same class are indistinguishable to every `Str`/`Re`
/// matcher in the grammar, so a vocabulary prefix trie can collapse them into
/// one representative edge without changing any mask bit.
struct CharEquiv {
    identity: bool,
    exact_non_ascii: bool,
    ascii_class: [u16; 128],
    rep_ascii: Vec<char>,
    class_ascii_mask: Vec<[u64; 2]>,
}

/// The quotient key of one character: the equivalence class it collapses
/// into (or the exact character when the grammar needs it).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum CharKey {
    AsciiClass(u16),
    NonAsciiLen(u8),
    Exact(char),
}

impl CharEquiv {
    fn from_grammar(grammar: &crate::portable::grammar::Grammar) -> Self {
        use crate::portable::char_class::CharacterPattern;
        use crate::portable::grammar::Atom;
        use crate::portable::regex_cache;

        let mut identity = false;
        let mut exact_non_ascii = false;
        let mut ascii_class = [0u16; 128];
        let mut num_classes: u16 = 1;

        let refine = |ascii_class: &mut [u16; 128], num_classes: &mut u16, pred: &[bool; 128]| {
            let mut split_target = vec![u16::MAX; *num_classes as usize];
            let mut has_false = vec![false; *num_classes as usize];
            let mut has_true = vec![false; *num_classes as usize];
            for b in 0..128 {
                let c = ascii_class[b] as usize;
                if pred[b] {
                    has_true[c] = true;
                } else {
                    has_false[c] = true;
                }
            }
            for b in 0..128 {
                let c = ascii_class[b] as usize;
                if pred[b] && has_false[c] && has_true[c] {
                    let next = if split_target[c] == u16::MAX {
                        let id = *num_classes;
                        *num_classes += 1;
                        split_target[c] = id;
                        id
                    } else {
                        split_target[c]
                    };
                    ascii_class[b] = next;
                }
            }
        };

        let refine_hir = |pattern: &str,
                          ascii_class: &mut [u16; 128],
                          num_classes: &mut u16,
                          exact_non_ascii: &mut bool|
         -> bool {
            use regex_syntax::hir::{Class, Hir, HirKind};
            fn walk(hir: &Hir, preds: &mut Vec<[bool; 128]>, exact_non_ascii: &mut bool) -> bool {
                match hir.kind() {
                    HirKind::Literal(lit) => {
                        let Ok(s) = std::str::from_utf8(&lit.0) else {
                            return false;
                        };
                        for ch in s.chars() {
                            if ch.is_ascii() {
                                let mut p = [false; 128];
                                p[ch as usize] = true;
                                preds.push(p);
                            } else {
                                *exact_non_ascii = true;
                            }
                        }
                        true
                    }
                    HirKind::Class(Class::Unicode(class)) => {
                        let mut p = [false; 128];
                        let mut non_ascii_ranges = Vec::new();
                        for r in class.iter() {
                            let (lo, hi) = (r.start() as u32, r.end() as u32);
                            if lo <= 0x7F {
                                for b in lo..=hi.min(0x7F) {
                                    p[b as usize] = true;
                                }
                            }
                            if hi > 0x7F {
                                non_ascii_ranges.push((lo.max(0x80), hi));
                            }
                        }
                        if !(non_ascii_ranges.is_empty()
                            || non_ascii_ranges.len() == 1
                                && non_ascii_ranges[0] == (0x80, char::MAX as u32))
                        {
                            *exact_non_ascii = true;
                        }
                        preds.push(p);
                        true
                    }
                    HirKind::Capture(cap) => walk(&cap.sub, preds, exact_non_ascii),
                    HirKind::Concat(items) => items.iter().all(|i| walk(i, preds, exact_non_ascii)),
                    _ => false,
                }
            }
            let Ok(hir) = regex_syntax::parse(pattern) else {
                return false;
            };
            let mut preds = Vec::new();
            if !walk(&hir, &mut preds, exact_non_ascii) {
                return false;
            }
            for p in &preds {
                refine(ascii_class, num_classes, p);
            }
            true
        };

        for atom in &grammar.atoms {
            match atom {
                Atom::Str { pattern } => {
                    for ch in pattern.chars() {
                        if ch.is_ascii() {
                            let mut p = [false; 128];
                            p[ch as usize] = true;
                            refine(&mut ascii_class, &mut num_classes, &p);
                        } else {
                            exact_non_ascii = true;
                        }
                    }
                }
                Atom::Re { pattern } => {
                    if let Some(cp) = CharacterPattern::from_pattern(pattern) {
                        let mut p = [false; 128];
                        for (b, slot) in p.iter_mut().enumerate() {
                            *slot = cp.matches(b as u8);
                        }
                        refine(&mut ascii_class, &mut num_classes, &p);
                    } else if let Some(class) = regex_cache::get_or_decode_class(pattern) {
                        refine(&mut ascii_class, &mut num_classes, class.ascii_bitmap());
                        if !class.non_ascii_uniform() {
                            exact_non_ascii = true;
                        }
                    } else if !refine_hir(
                        pattern,
                        &mut ascii_class,
                        &mut num_classes,
                        &mut exact_non_ascii,
                    ) {
                        identity = true;
                        break;
                    }
                }
                Atom::Custom { .. }
                | Atom::Dynamic { .. }
                | Atom::StatePush { .. }
                | Atom::StatePop { .. }
                | Atom::StatePeek { .. }
                | Atom::StateShift { .. }
                | Atom::StateInc { .. }
                | Atom::StateDec { .. }
                | Atom::StateCount { .. }
                | Atom::StateCopy { .. }
                | Atom::StateEq { .. }
                | Atom::StateMatch { .. }
                | Atom::StateSwitch { .. }
                | Atom::Lookbehind { .. }
                | Atom::WordBoundary { .. }
                | Atom::Token { .. }
                | Atom::Tokens { .. } => {
                    identity = true;
                    break;
                }
                _ => {}
            }
        }

        let mut rep_ascii = vec!['\0'; num_classes as usize];
        let mut seen = vec![false; num_classes as usize];
        let mut class_ascii_mask = vec![[0u64; 2]; num_classes as usize];
        if !identity {
            for b in 0u8..128 {
                let c = ascii_class[b as usize] as usize;
                if !seen[c] {
                    seen[c] = true;
                    rep_ascii[c] = b as char;
                }
                class_ascii_mask[c][(b >> 6) as usize] |= 1u64 << (b & 63);
            }
        }
        Self {
            identity,
            exact_non_ascii,
            ascii_class,
            rep_ascii,
            class_ascii_mask,
        }
    }

    /// The quotient key of `ch` — what collapses characters into one trie
    /// edge. `key_props` derives the edge's representative and byte bits
    /// from the key alone, so a sorted build needs only the keys.
    #[inline]
    fn key_of(&self, ch: char) -> CharKey {
        if self.identity {
            return CharKey::Exact(ch);
        }
        if ch.is_ascii() {
            return CharKey::AsciiClass(self.ascii_class[ch as usize]);
        }
        if !self.exact_non_ascii {
            return CharKey::NonAsciiLen(ch.len_utf8() as u8);
        }
        CharKey::Exact(ch)
    }

    /// The edge a key stands for: its representative character, the ASCII
    /// bytes the edge admits, and whether it admits non-ASCII.
    #[inline]
    fn key_props(&self, key: CharKey) -> (char, [u64; 2], bool) {
        match key {
            CharKey::AsciiClass(c) => (
                self.rep_ascii[c as usize],
                self.class_ascii_mask[c as usize],
                false,
            ),
            CharKey::NonAsciiLen(len) => (
                match len {
                    2 => '\u{00E9}',
                    3 => '\u{2603}',
                    _ => '\u{1F600}',
                },
                [0, 0],
                true,
            ),
            CharKey::Exact(ch) => {
                if ch.is_ascii() {
                    let b = ch as u8;
                    let mut m = [0u64; 2];
                    m[(b >> 6) as usize] = 1u64 << (b & 63);
                    (ch, m, false)
                } else {
                    (ch, [0, 0], true)
                }
            }
        }
    }

    /// The dense code of a character's quotient key (rs#1206): the 32-bit
    /// form the trie build keys its (parent, key) index with. Class ids
    /// stay below `0x1_0000`; the non-ASCII length and exact-character
    /// tags sit above it with room for every Unicode scalar.
    #[inline]
    fn key_code_of(&self, ch: char) -> u32 {
        match self.key_of(ch) {
            CharKey::AsciiClass(c) => c as u32,
            CharKey::NonAsciiLen(len) => 0x0020_0000 | len as u32,
            CharKey::Exact(ch) => 0x0040_0000 | ch as u32,
        }
    }

    /// The edge a key code stands for: `key_props` for the `CharKey` the
    /// code encodes.
    #[inline]
    fn props_of_code(&self, code: u32) -> (char, [u64; 2], bool) {
        let key = if code < 0x0010_0000 {
            CharKey::AsciiClass(code as u16)
        } else if code < 0x0040_0000 {
            CharKey::NonAsciiLen((code & 0xFF) as u8)
        } else {
            CharKey::Exact(char::from_u32(code & 0x001F_FFFF).expect("key code holds a scalar"))
        };
        self.key_props(key)
    }

    /// Whether a key code names exactly ONE character (rs#1229): a
    /// one-byte ASCII class, or an exact non-ASCII character. A
    /// multi-character class collapses characters the grammar cannot tell
    /// apart, so no byte inside it is forced; forced-token detection stops
    /// at such an edge.
    #[inline]
    fn is_single_code(&self, code: u32) -> bool {
        if code < 0x0010_0000 {
            let mask = self.class_ascii_mask[code as usize];
            mask[0].count_ones() + mask[1].count_ones() == 1
        } else {
            code >= 0x0040_0000
        }
    }
}

struct TrieNode {
    rep: char,
    edge_ascii: [u64; 2],
    /// Whether the edge admits any non-ASCII codepoint.
    /// (The trie build tests' key-path lookup reads it.)
    #[allow(dead_code)]
    edge_non_ascii: bool,
    /// Whether the edge from the parent to this node is a SINGLE
    /// character (not a collapsed multi-character class): the forced
    /// token detection (rs#1229) can only attribute exact bytes to a
    /// singleton edge. Computed at build from the quotient key.
    single: bool,
    exact_start: u32,
    exact_end: u32,
    sub_start: u32,
    sub_end: u32,
    child_start: u32,
    child_end: u32,
    sub_ascii: [u64; 2],
    sub_has_non_ascii: bool,
    precomp_mask: Option<PrecompMask>,
}

/// A subtree's cached mask (rs#1206, rs#1207): the nonzero words of the
/// node's whole subtree. A subtree whose tokens land in few words — the
/// common case for a character class over a vocabulary's small-id head —
/// is kept as `(word index, word)` pairs, so marking it touches only its
/// words instead of scanning the vocabulary-wide word vector. A subtree
/// spread over most of the wire keeps the dense vector.
enum PrecompMask {
    Sparse(Vec<(u32, u32)>),
    Dense(Vec<u32>),
}

/// The number of nonzero mask words past which a session stops tracking
/// its mask sparsely (rs#1207): a mask spread over more than this many
/// vocabulary words takes the direct wire path, where zeroing and marking
/// the caller's buffer costs no more than tracking would.
const MASK_TRACK_MAX_NZ: usize = 512;

/// One node of the allowed set as the mask walk marked it (rs#1229):
/// `exact` marks the tokens ending exactly at the node (the node's exact
/// range), otherwise the node's whole subtree. Forced-token detection
/// reads these marks to compute the allowed set's longest common prefix
/// (the forced byte prefix) without touching the mask words.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MaskMark {
    node: u32,
    exact: bool,
}

/// The per-step mask outcome forced-token detection reads (rs#1229):
/// whether the prefix parse accepted the whole prefix (an accepting state
/// can stop, so nothing is forced), aborted, and whether the session
/// could step at all.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct MaskStepOutcome {
    prefix_ok: bool,
    prefix_aborted: bool,
    state_ok: bool,
}

/// The mask words of one step, plus the optional record of the words that
/// turned from zero to nonzero (rs#1207). The sparse record lets a
/// tracked step compare its mask with the previous step's by touching
/// only the masks' nonzero words instead of the vocabulary-wide wire.
/// The optional mark log (rs#1229) records the trie marks that produced
/// the bits for forced-token detection; plain steps leave it `None` and
/// pay nothing.
struct MaskWords<'a> {
    words: &'a mut [u32],
    nz: Option<&'a mut Vec<u32>>,
    marks: Option<&'a mut Vec<MaskMark>>,
}

impl<'a> MaskWords<'a> {
    #[inline]
    fn untracked(words: &'a mut [u32]) -> Self {
        Self {
            words,
            nz: None,
            marks: None,
        }
    }

    /// Set `bits` in word `index` (`bits` nonzero), recording the word
    /// the first time it turns nonzero.
    #[inline]
    fn or_word(&mut self, index: usize, bits: u32) {
        let word = &mut self.words[index];
        if *word == 0 {
            if let Some(nz) = self.nz.as_deref_mut() {
                nz.push(index as u32);
            }
            *word = bits;
        } else {
            *word |= bits;
        }
    }

    /// OR the nonzero words of `mask` into the target, recording each
    /// target word that turns nonzero.
    #[inline]
    fn or_mask(&mut self, mask: &[u32]) {
        match self.nz.as_deref_mut() {
            Some(nz) => {
                for (index, (word, &src)) in self.words.iter_mut().zip(mask.iter()).enumerate() {
                    if src == 0 {
                        continue;
                    }
                    if *word == 0 {
                        nz.push(index as u32);
                        *word = src;
                    } else {
                        *word |= src;
                    }
                }
            }
            None => {
                for (word, &src) in self.words.iter_mut().zip(mask.iter()) {
                    *word |= src;
                }
            }
        }
    }
}

struct QuotientTrie {
    nodes: Vec<TrieNode>,
    /// Parent node of each node (`u32::MAX` for the root): the forced
    /// token detection (rs#1229) walks the ancestor chain of the marked
    /// trie nodes to find the allowed set's longest common prefix.
    parents: Vec<u32>,
    children: Vec<u32>,
    token_ids: Vec<u64>,
    vocab_size: usize,
    word_count: usize,
}

/// One open-addressing slot of the trie build's (parent, key) index
/// (rs#1206): the packed key and the child node index; `val == u32::MAX`
/// marks a free slot.
#[derive(Clone, Copy)]
struct BuildSlot {
    key: u64,
    val: u32,
}

impl QuotientTrie {
    /// Build the quotient trie in one pass over the vocabulary (rs#1206):
    /// every token's characters are walked once — sequentially, in
    /// vocabulary order — against one open-addressing table keyed by
    /// (parent node, quotient key), so a node is created on first sight.
    /// The previous build kept a `HashMap` per node and copied the trie
    /// through a recursive flatten.
    ///
    /// The node layout is the original insertion-order layout: the root
    /// is node 0; every parent sits before its children; children are in
    /// first-encounter order; a node's subtree token ids are contiguous
    /// with its exact ids (in vocabulary order) first. The mask is a set
    /// of bits, so no order is observable.
    ///
    /// The tokens arrive as a cloneable `(id, text)` stream (rs#1231):
    /// the session's retained vocabulary is packed (no per-token `String`),
    /// so a grammar update rebuilds the trie without materialising a
    /// `Vec<Token>`. Both passes walk the stream in the same order and it
    /// yields `len` tokens in all.
    fn build<'a, I>(len: usize, tokens: I, equiv: &CharEquiv) -> Self
    where
        I: Iterator<Item = (u64, &'a str)> + Clone,
    {
        let mut max_id: usize = 0;
        let mut nodes: Vec<TrieNode> = Vec::with_capacity(len + 1);
        nodes.push(TrieNode {
            rep: '\0',
            edge_ascii: [0, 0],
            edge_non_ascii: false,
            single: false,
            exact_start: 0,
            exact_end: 0,
            sub_start: 0,
            sub_end: 0,
            child_start: 0,
            child_end: 0,
            sub_ascii: [0, 0],
            sub_has_non_ascii: false,
            precomp_mask: None,
        });
        let mut parents: Vec<u32> = Vec::with_capacity(len + 1);
        parents.push(u32::MAX);
        let mut token_end: Vec<u32> = Vec::with_capacity(len);

        // The (parent, key) -> child index, one table for the whole trie,
        // doubling at 70% load. Starts at 2x the vocabulary: a trie
        // usually has fewer nodes than tokens.
        let mut capacity = (len * 2).next_power_of_two().max(64);
        let mut mask = capacity - 1;
        let mut table: Vec<BuildSlot> = vec![
            BuildSlot {
                key: 0,
                val: u32::MAX,
            };
            capacity
        ];
        let mut filled = 0usize;

        #[inline]
        fn slot_of(key: u64, mask: usize) -> usize {
            let mut h = key.wrapping_mul(0x9E37_79B9_7F4A_7C15);
            h ^= h >> 32;
            (h as usize) & mask
        }

        for (id, text) in tokens.clone() {
            max_id = max_id.max(id as usize);
            let mut cur = 0usize;
            for ch in text.chars() {
                if ch.is_ascii() {
                    let b = ch as u8;
                    nodes[cur].sub_ascii[(b >> 6) as usize] |= 1u64 << (b & 63);
                } else {
                    nodes[cur].sub_has_non_ascii = true;
                }
                let code = equiv.key_code_of(ch);
                let key = ((cur as u64) << 32) | code as u64;
                let mut slot = slot_of(key, mask);
                let child = loop {
                    let entry = table[slot];
                    if entry.val == u32::MAX {
                        break None;
                    }
                    if entry.key == key {
                        break Some(entry.val);
                    }
                    slot = (slot + 1) & mask;
                };
                cur = match child {
                    Some(child) => child as usize,
                    None => {
                        let (rep, edge_ascii, edge_non_ascii) = equiv.props_of_code(code);
                        let single = equiv.is_single_code(code);
                        let child = nodes.len();
                        nodes.push(TrieNode {
                            rep,
                            edge_ascii,
                            edge_non_ascii,
                            single,
                            exact_start: 0,
                            exact_end: 0,
                            sub_start: 0,
                            sub_end: 0,
                            child_start: 0,
                            child_end: 0,
                            sub_ascii: [0, 0],
                            sub_has_non_ascii: false,
                            precomp_mask: None,
                        });
                        parents.push(cur as u32);
                        table[slot] = BuildSlot {
                            key,
                            val: child as u32,
                        };
                        filled += 1;
                        if filled * 10 >= capacity * 7 {
                            let new_capacity = capacity * 2;
                            let new_mask = new_capacity - 1;
                            let mut grown = vec![
                                BuildSlot {
                                    key: 0,
                                    val: u32::MAX,
                                };
                                new_capacity
                            ];
                            for entry in &table {
                                if entry.val != u32::MAX {
                                    let mut s = slot_of(entry.key, new_mask);
                                    while grown[s].val != u32::MAX {
                                        s = (s + 1) & new_mask;
                                    }
                                    grown[s] = *entry;
                                }
                            }
                            table = grown;
                            capacity = new_capacity;
                            mask = new_mask;
                        }
                        child
                    }
                };
            }
            token_end.push(cur as u32);
        }

        // Descendant character bitsets, bottom-up: parents always sit
        // before their children in creation order.
        for idx in (1..nodes.len()).rev() {
            let parent = parents[idx] as usize;
            let (lo, hi, non_ascii) = (
                nodes[idx].sub_ascii[0],
                nodes[idx].sub_ascii[1],
                nodes[idx].sub_has_non_ascii,
            );
            let node = &mut nodes[parent];
            node.sub_ascii[0] |= lo;
            node.sub_ascii[1] |= hi;
            node.sub_has_non_ascii |= non_ascii;
        }

        // Each node's exact token ids (vocabulary order) as a CSR table.
        let node_count = nodes.len();
        let mut exact_count = vec![0u32; node_count];
        for &node in &token_end {
            exact_count[node as usize] += 1;
        }
        let mut exact_off = vec![0u32; node_count];
        let mut cursor = 0u32;
        for (idx, slot) in exact_off.iter_mut().enumerate() {
            *slot = cursor;
            cursor += exact_count[idx];
        }
        let mut exact_ids = vec![0u64; len];
        let mut fill_exact = exact_off.clone();
        for ((id, _), &node) in tokens.zip(&token_end) {
            exact_ids[fill_exact[node as usize] as usize] = id;
            fill_exact[node as usize] += 1;
        }

        // Children ranges: one contiguous slice per node, in creation order.
        let mut child_start = vec![0u32; node_count];
        for &parent in &parents[1..] {
            child_start[parent as usize] += 1;
        }
        let mut cursor = 0u32;
        for slot in child_start.iter_mut() {
            let count = *slot;
            *slot = cursor;
            cursor += count;
        }
        let mut child_end = child_start.clone();
        let mut children = vec![0u32; cursor as usize];
        for (idx, &parent) in parents.iter().enumerate().skip(1) {
            let parent = parent as usize;
            children[child_end[parent] as usize] = idx as u32;
            child_end[parent] += 1;
        }

        // Subtree sizes lift from the exact counts, then one DFS pre-order
        // lays the token ids out: a node's exact ids, then its children's
        // subtrees.
        let mut size = exact_count.clone();
        for idx in (1..node_count).rev() {
            size[parents[idx] as usize] += size[idx];
        }
        let mut token_ids = vec![0u64; len];
        let mut stack: Vec<u32> = vec![0];
        let mut placed = 0u32;
        while let Some(node) = stack.pop() {
            let idx = node as usize;
            let start = placed;
            let count = exact_count[idx];
            placed += count;
            for k in 0..count {
                token_ids[(start + k) as usize] = exact_ids[(exact_off[idx] + k) as usize];
            }
            nodes[idx].sub_start = start;
            nodes[idx].sub_end = start + size[idx];
            nodes[idx].exact_start = start;
            nodes[idx].exact_end = start + count;
            nodes[idx].child_start = child_start[idx];
            nodes[idx].child_end = child_end[idx];
            for pos in (child_start[idx]..child_end[idx]).rev() {
                stack.push(children[pos as usize]);
            }
        }
        debug_assert_eq!(placed as usize, len);
        let vocab_size = max_id.saturating_add(1);
        let word_count = vocab_size.div_ceil(32);

        Self {
            nodes,
            parents,
            children,
            token_ids,
            vocab_size,
            word_count,
        }
    }

    /// The lowest token id ending exactly at a node (the deterministic
    /// pick among duplicate-text tokens for forced-token reporting).
    fn min_exact_id(&self, node_idx: usize) -> u64 {
        let node = &self.nodes[node_idx];
        self.token_ids[node.exact_start as usize..node.exact_end as usize]
            .iter()
            .copied()
            .min()
            .unwrap_or(u64::MAX)
    }

    #[inline]
    fn mark_exact(&self, node_idx: usize, words: &mut MaskWords<'_>) {
        let node = &self.nodes[node_idx];
        let (start, end) = (node.exact_start as usize, node.exact_end as usize);
        if start == end {
            return;
        }
        if let Some(marks) = words.marks.as_deref_mut() {
            marks.push(MaskMark {
                node: node_idx as u32,
                exact: true,
            });
        }
        for &id in &self.token_ids[start..end] {
            let i = id as usize;
            words.or_word(i / 32, 1u32 << (i % 32));
        }
    }

    /// OR a node's whole subtree into `words`. A subtree of 64+ tokens is
    /// dense enough that a per-word mask pays for itself; the mask is
    /// built on the first mark (rs#1206: building it at open made the
    /// open cost linear in the vocabulary's shallow subtrees — 18 MB of
    /// masks at 128k — while the probes that use it never run on a
    /// certificate-resolved trajectory) and cached on the node. It is
    /// kept sparse (nonzero words only) unless the subtree covers more
    /// than half the wire (rs#1207): marking a sparse subtree then costs
    /// its own words, not a scan of the vocabulary-wide word vector.
    #[inline]
    fn mark_subtree(&mut self, node_idx: usize, words: &mut MaskWords<'_>) {
        if let Some(marks) = words.marks.as_deref_mut() {
            marks.push(MaskMark {
                node: node_idx as u32,
                exact: false,
            });
        }
        if let Some(pre) = self.nodes[node_idx].precomp_mask.as_ref() {
            Self::or_precomp(pre, words);
            return;
        }
        let (start, end) = (
            self.nodes[node_idx].sub_start as usize,
            self.nodes[node_idx].sub_end as usize,
        );
        if end - start >= 64 {
            let mut mask = vec![0u32; self.word_count];
            for &id in &self.token_ids[start..end] {
                let i = id as usize;
                mask[i / 32] |= 1u32 << (i % 32);
            }
            let nonzero = mask.iter().filter(|&&word| word != 0).count();
            let pre = if nonzero * 2 <= self.word_count {
                let mut pairs = Vec::with_capacity(nonzero);
                for (index, &value) in mask.iter().enumerate() {
                    if value != 0 {
                        pairs.push((index as u32, value));
                    }
                }
                PrecompMask::Sparse(pairs)
            } else {
                PrecompMask::Dense(mask)
            };
            Self::or_precomp(&pre, words);
            self.nodes[node_idx].precomp_mask = Some(pre);
        } else {
            for &id in &self.token_ids[start..end] {
                let i = id as usize;
                words.or_word(i / 32, 1u32 << (i % 32));
            }
        }
    }

    #[inline]
    fn or_precomp(pre: &PrecompMask, words: &mut MaskWords<'_>) {
        match pre {
            PrecompMask::Sparse(pairs) => {
                for &(index, value) in pairs {
                    words.or_word(index as usize, value);
                }
            }
            PrecompMask::Dense(mask) => words.or_mask(mask),
        }
    }
}

enum ProbeOutcome {
    AllLive,
    AllDead,
    Continue { exact_live: bool },
}

enum RootFilter {
    All,
    Ascii([u64; 2]),
}

/// The root's child index by byte (rs#1079): the per-step walk filters
/// the root's children against the prefix parse's frontier set, and a
/// 32k vocabulary puts ~100 children under the root — one filter test
/// per child per step, all to keep a handful. The quotient trie makes
/// the filter decidable from a byte instead:
///
/// - `ascii_child[b]` is THE root child whose edge admits byte `b`
///   (class edges partition the ASCII range, so the mapping is a
///   function; `u32::MAX` when no child's edge admits `b`). The ASCII
///   frontier filter therefore visits exactly the children the mask can
///   reach, in byte order.
///
/// The index changes WHICH children are visited never WHAT is decided:
/// a child the old loop skipped fails the same predicate here, and a
/// child it visited appears in exactly the same list. Order is
/// irrelevant to the mask (bits are OR'ed, probes are independent).
struct RootIndex {
    ascii_child: Vec<u32>,
    /// The root-child position (0-based within the root's child range)
    /// of `ascii_child[b]` — the per-step seen guard's bit index.
    ascii_child_pos: Vec<u16>,
}

impl RootIndex {
    fn build(trie: &QuotientTrie) -> Self {
        let cs = trie.nodes[0].child_start as usize;
        let ce = trie.nodes[0].child_end as usize;
        let mut ascii_child = vec![u32::MAX; 128];
        let mut ascii_child_pos = vec![0u16; 128];
        for (pos, idx) in (cs..ce).enumerate() {
            let child = trie.children[idx];
            let node = &trie.nodes[child as usize];
            for b in 0..128usize {
                if (node.edge_ascii[b >> 6] & (1u64 << (b & 63))) != 0 {
                    ascii_child[b] = child;
                    ascii_child_pos[b] = pos as u16;
                }
            }
        }
        Self {
            ascii_child,
            ascii_child_pos,
        }
    }
}

/// The seen-guard word count for the root's child range.
fn root_child_words(trie: &QuotientTrie) -> usize {
    let n = (trie.nodes[0].child_end - trie.nodes[0].child_start) as usize;
    n.div_ceil(64).max(1)
}

/// The probe parses' Entity-alias resolution table (rs#1079): for every
/// atom, the atom a probe dispatches instead — the `Entity` chain
/// followed to its end under the same bound the per-dispatch loop used,
/// so the resolution is the loop's own result, computed once.
fn probe_alias_table(grammar: &crate::portable::grammar::Grammar) -> Vec<u16> {
    let bound = grammar.atoms.len();
    (0..bound)
        .map(|atom| {
            let mut id = atom;
            for _ in 0..bound {
                match grammar.get_atom(id) {
                    Some(crate::portable::grammar::Atom::Entity { atom }) => id = *atom,
                    _ => break,
                }
            }
            id as u16
        })
        .collect()
}

/// The probe parses' per-atom dispatch policy (rs#1079): the per-atom
/// facts the dispatch path reads, OR'ed into one byte. Built from the
/// same sources the branches consult, so a parser carrying the table
/// takes exactly the branch a table-less parser would.
fn probe_policy_table(
    grammar: &crate::portable::grammar::Grammar,
    analysis: &std::sync::Arc<crate::portable::parser_analysis::ParserAnalysis>,
    class_leaf: &[Option<crate::portable::parser::ClassLeaf>],
) -> Vec<u8> {
    use crate::portable::parser::{
        PROBE_CAPTURE_WRITE_DEPENDENT, PROBE_DYNAMIC_DEPENDENT, PROBE_MERGED_CLASS, PROBE_NO_CACHE,
        PROBE_STATE_WRITE_DEPENDENT, PROBE_TERMINAL_DIRECT,
    };
    (0..grammar.atoms.len())
        .map(|atom| {
            let mut p = 0u8;
            if analysis.terminal_direct.get(atom).is_some_and(|&d| d) {
                p |= PROBE_TERMINAL_DIRECT;
            }
            if matches!(
                grammar.get_atom(atom),
                Some(crate::portable::grammar::Atom::Alternative { .. })
            ) && class_leaf.get(atom).is_some_and(|entry| entry.is_some())
            {
                p |= PROBE_MERGED_CLASS;
            }
            if grammar.is_no_cache(atom) {
                p |= PROBE_NO_CACHE;
            }
            if analysis.dynamic_dependent.get(atom).is_some_and(|&d| d) {
                p |= PROBE_DYNAMIC_DEPENDENT;
            }
            if analysis.state_write_dependent.get(atom).is_some_and(|&d| d) {
                p |= PROBE_STATE_WRITE_DEPENDENT;
            }
            if analysis
                .capture_write_dependent
                .get(atom)
                .is_some_and(|&d| d)
            {
                p |= PROBE_CAPTURE_WRITE_DEPENDENT;
            }
            p
        })
        .collect()
}

/// The mask machine's single-byte ASCII class-leaf table (rs#1079): for
/// every atom that is semantically exactly a one-byte ASCII membership
/// test — a `Re` whose pattern is a single-character ASCII-only class,
/// or an `Alternative` whose branches all resolve (through the probe
/// alias table) to such `Re`s — its merged ASCII bitmap. The recursive
/// walker remains the reference path for the same decision; the machine
/// evaluates the merged alternative as one leaf and a `Repetition`
/// whose body resolves to one as one bulk scan.
fn class_leaf_table(
    grammar: &crate::portable::grammar::Grammar,
    probe_fixed: &crate::portable::probe_regex::FixedTable,
    probe_alias: &[u16],
) -> Vec<Option<crate::portable::parser::ClassLeaf>> {
    use crate::portable::char_class::{CharRanges, CharacterPattern};
    // A single-byte ASCII class that every `parse_re` probe path agrees
    // on. `CharRanges::from_pattern` must decode the pattern as one
    // Unicode class (or a singleton literal) with no non-ASCII members;
    // the fixed-regex analysis, when present, must be one position with
    // the same ASCII set and no non-ASCII fold; and a `CharacterPattern`
    // fast path, when present, must agree with the bitmap across all
    // 256 bytes (so no non-ASCII byte can match). Under those checks
    // every path: matches exactly the bitmap bytes below the input end
    // (leaving the probe state untouched otherwise), and at the input
    // end records `mark_eof_set(bitmap, false)` + `mark_complete_ascii
    // (bitmap)` — the pair the merged leaf reproduces.
    let single_class = |atom: usize| -> Option<[u64; 2]> {
        let crate::portable::grammar::Atom::Re { pattern } = grammar.get_atom(atom)? else {
            return None;
        };
        let class = CharRanges::from_pattern(pattern)?;
        let ascii_only = class.ascii_only()?;
        let mut bitmap = [0u64; 2];
        for (b, &on) in ascii_only.iter().enumerate() {
            if on {
                bitmap[b >> 6] |= 1u64 << (b & 63);
            }
        }
        if let Some(fixed) = probe_fixed.get(atom).and_then(|entry| entry.as_deref()) {
            if fixed.len() != 1 {
                return None;
            }
            match fixed.start_set() {
                Some((set, non_ascii)) if set == bitmap && !non_ascii => {}
                _ => return None,
            }
        }
        if let Some(cp) = CharacterPattern::from_pattern(pattern) {
            for b in 0..256u16 {
                let want = b < 128 && ascii_only[b as usize];
                if cp.matches(b as u8) != want {
                    return None;
                }
            }
        }
        Some(bitmap)
    };
    let mut table = vec![None; grammar.atoms.len()];
    for (atom, slot) in table.iter_mut().enumerate() {
        match grammar.get_atom(atom) {
            Some(crate::portable::grammar::Atom::Re { .. }) => {
                *slot =
                    single_class(atom).map(|ascii| crate::portable::parser::ClassLeaf { ascii });
            }
            Some(crate::portable::grammar::Atom::Alternative { atoms }) if !atoms.is_empty() => {
                let mut union = [0u64; 2];
                let mut ok = true;
                for &branch in atoms {
                    let resolved = probe_alias
                        .get(branch)
                        .copied()
                        .map_or(branch, |r| r as usize);
                    // The machine resolves a branch through the alias
                    // table before dispatch; the merge is exact only when
                    // it lands on a one-byte ASCII class `Re`.
                    if !matches!(
                        grammar.get_atom(resolved),
                        Some(crate::portable::grammar::Atom::Re { .. })
                    ) {
                        ok = false;
                        break;
                    }
                    match single_class(resolved) {
                        Some(bitmap) => {
                            union[0] |= bitmap[0];
                            union[1] |= bitmap[1];
                        }
                        None => {
                            ok = false;
                            break;
                        }
                    }
                }
                if ok {
                    *slot = Some(crate::portable::parser::ClassLeaf { ascii: union });
                }
            }
            _ => {}
        }
    }
    table
}

/// One vocabulary wire item as the streaming decoder reads it (rs#1206):
/// the two fields the wire carries, each `None` when absent or of the
/// wrong JSON type so the index-and-field error the `Value` walk produced
/// is kept. Decoding straight into these skips the intermediate
/// `serde_json::Value` tree (an ordered map per item, `preserve_order` is
/// on) — the old decode built 128k maps for the benchmark vocabulary.
struct WireVocabItem {
    id: Option<u64>,
    text: Option<String>,
}

enum WireVocabKey {
    Id,
    Text,
    Other,
}

impl<'de> serde::Deserialize<'de> for WireVocabKey {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct KeyVisitor;
        impl serde::de::Visitor<'_> for KeyVisitor {
            type Value = WireVocabKey;
            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a vocabulary item key")
            }
            fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<WireVocabKey, E> {
                Ok(match value {
                    "id" => WireVocabKey::Id,
                    "text" => WireVocabKey::Text,
                    _ => WireVocabKey::Other,
                })
            }
        }
        deserializer.deserialize_identifier(KeyVisitor)
    }
}

/// A wire `id` field: `Some` when it is a JSON unsigned integer, `None`
/// for every other JSON value (the `Value::as_u64` answer).
struct WireId(Option<u64>);

impl<'de> serde::Deserialize<'de> for WireId {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct IdVisitor;
        impl<'de> serde::de::Visitor<'de> for IdVisitor {
            type Value = WireId;
            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a u64 id")
            }
            fn visit_u64<E: serde::de::Error>(self, value: u64) -> Result<WireId, E> {
                Ok(WireId(Some(value)))
            }
            fn visit_i64<E: serde::de::Error>(self, _value: i64) -> Result<WireId, E> {
                Ok(WireId(None))
            }
            fn visit_f64<E: serde::de::Error>(self, _value: f64) -> Result<WireId, E> {
                Ok(WireId(None))
            }
            fn visit_bool<E: serde::de::Error>(self, _value: bool) -> Result<WireId, E> {
                Ok(WireId(None))
            }
            fn visit_str<E: serde::de::Error>(self, _value: &str) -> Result<WireId, E> {
                Ok(WireId(None))
            }
            fn visit_unit<E: serde::de::Error>(self) -> Result<WireId, E> {
                Ok(WireId(None))
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<WireId, A::Error> {
                while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
                Ok(WireId(None))
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<WireId, A::Error> {
                while map
                    .next_entry::<serde::de::IgnoredAny, serde::de::IgnoredAny>()?
                    .is_some()
                {}
                Ok(WireId(None))
            }
        }
        deserializer.deserialize_any(IdVisitor)
    }
}

/// A wire `text` field: `Some` for a JSON string, `None` for every other
/// JSON value (the `Value::as_str` answer).
struct WireText(Option<String>);

impl<'de> serde::Deserialize<'de> for WireText {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct TextVisitor;
        impl<'de> serde::de::Visitor<'de> for TextVisitor {
            type Value = WireText;
            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a string text")
            }
            fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<WireText, E> {
                Ok(WireText(Some(value.to_string())))
            }
            fn visit_string<E: serde::de::Error>(self, value: String) -> Result<WireText, E> {
                Ok(WireText(Some(value)))
            }
            fn visit_bool<E: serde::de::Error>(self, _value: bool) -> Result<WireText, E> {
                Ok(WireText(None))
            }
            fn visit_i64<E: serde::de::Error>(self, _value: i64) -> Result<WireText, E> {
                Ok(WireText(None))
            }
            fn visit_u64<E: serde::de::Error>(self, _value: u64) -> Result<WireText, E> {
                Ok(WireText(None))
            }
            fn visit_f64<E: serde::de::Error>(self, _value: f64) -> Result<WireText, E> {
                Ok(WireText(None))
            }
            fn visit_unit<E: serde::de::Error>(self) -> Result<WireText, E> {
                Ok(WireText(None))
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<WireText, A::Error> {
                while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
                Ok(WireText(None))
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<WireText, A::Error> {
                while map
                    .next_entry::<serde::de::IgnoredAny, serde::de::IgnoredAny>()?
                    .is_some()
                {}
                Ok(WireText(None))
            }
        }
        deserializer.deserialize_any(TextVisitor)
    }
}

impl<'de> serde::Deserialize<'de> for WireVocabItem {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ItemVisitor;
        impl<'de> serde::de::Visitor<'de> for ItemVisitor {
            type Value = WireVocabItem;
            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a vocabulary item")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<WireVocabItem, A::Error> {
                // Later duplicate keys overwrite earlier ones, matching the
                // ordered-map `Value` the old decode walked.
                let mut item = WireVocabItem {
                    id: None,
                    text: None,
                };
                while let Some(key) = map.next_key::<WireVocabKey>()? {
                    match key {
                        WireVocabKey::Id => item.id = map.next_value::<WireId>()?.0,
                        WireVocabKey::Text => item.text = map.next_value::<WireText>()?.0,
                        WireVocabKey::Other => {
                            map.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                Ok(item)
            }
            // A non-object item has neither field (`Value::get` on a
            // non-object is None): consume it and report both absent.
            fn visit_bool<E: serde::de::Error>(self, _value: bool) -> Result<WireVocabItem, E> {
                Ok(WireVocabItem {
                    id: None,
                    text: None,
                })
            }
            fn visit_i64<E: serde::de::Error>(self, _value: i64) -> Result<WireVocabItem, E> {
                Ok(WireVocabItem {
                    id: None,
                    text: None,
                })
            }
            fn visit_u64<E: serde::de::Error>(self, _value: u64) -> Result<WireVocabItem, E> {
                Ok(WireVocabItem {
                    id: None,
                    text: None,
                })
            }
            fn visit_f64<E: serde::de::Error>(self, _value: f64) -> Result<WireVocabItem, E> {
                Ok(WireVocabItem {
                    id: None,
                    text: None,
                })
            }
            fn visit_str<E: serde::de::Error>(self, _value: &str) -> Result<WireVocabItem, E> {
                Ok(WireVocabItem {
                    id: None,
                    text: None,
                })
            }
            fn visit_unit<E: serde::de::Error>(self) -> Result<WireVocabItem, E> {
                Ok(WireVocabItem {
                    id: None,
                    text: None,
                })
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<WireVocabItem, A::Error> {
                while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
                Ok(WireVocabItem {
                    id: None,
                    text: None,
                })
            }
        }
        deserializer.deserialize_any(ItemVisitor)
    }
}

/// Decode a vocabulary wire (`[{"id": u64, "text": str}, ...]`, ids
/// unique) — the vocabulary format `parsanol_mask_open` and the compiled
/// bindings accept.
pub fn parse_token_wire(text: &str) -> Result<Vec<Token>, String> {
    let mut items: Vec<WireVocabItem> = match serde_json::from_str(text) {
        Ok(items) => items,
        // A valid JSON value that is not an array is the "must be an
        // array" refusal; malformed JSON keeps the parser's own message.
        Err(error) => {
            return Err(match error.classify() {
                serde_json::error::Category::Data => "vocabulary json must be an array".to_string(),
                _ => format!("vocabulary json error: {error}"),
            });
        }
    };
    if items.is_empty() {
        return Err("vocabulary json must be a non-empty array".into());
    }
    let mut vocab: Vec<Token> = Vec::with_capacity(items.len());
    for (index, item) in items.iter_mut().enumerate() {
        let id = item
            .id
            .ok_or_else(|| format!("vocabulary[{index}] lacks a u64 \"id\""))?;
        let text = item
            .text
            .take()
            .ok_or_else(|| format!("vocabulary[{index}] lacks a string \"text\""))?;
        vocab.push(Token { id, text });
    }
    if !vocab.windows(2).all(|pair| pair[0].id <= pair[1].id) {
        vocab.sort_by_key(|t| t.id);
    }
    if vocab.windows(2).any(|pair| pair[0].id == pair[1].id) {
        return Err("vocabulary json has duplicate token ids".into());
    }
    Ok(vocab)
}

/// Owns the heap `AstArena` the persistent session parser borrows
/// (rs#1168): created once with `Box::into_raw` in `SessionOracle::new`
/// and reclaimed exactly once in `Drop`. Declared after the parser field
/// so the parser drops first.
struct ArenaOwner(*mut crate::portable::arena::AstArena);

// SAFETY: the pointer owns a unique heap allocation and `AstArena` is a
// plain owned structure (no thread-affine handles); the parser's `&mut`
// is the sole accessor and the session steps take `&mut self`, so no
// second thread can reach the arena.
unsafe impl Send for ArenaOwner {}

// SAFETY: a shared `&ArenaOwner` exposes nothing — the pointer is read
// only in `Drop::drop(&mut self)` and through the parser's `&mut` borrow,
// which is reachable only through `&mut SessionOracle` methods. Sharing
// `&SessionOracle` across threads therefore cannot reach the arena, and
// `SessionOracle` stays `Sync` as it was when the arena was owned inline.
unsafe impl Sync for ArenaOwner {}

impl Drop for ArenaOwner {
    fn drop(&mut self) {
        // SAFETY: the pointer came from `Box::into_raw` in
        // `SessionOracle::new` and is freed exactly once, here.
        unsafe {
            drop(Box::from_raw(self.0));
        }
    }
}

/// The outcome of a tracked mask-wire step (rs#1207): see
/// [`SessionOracle::mask_for_wire_update`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MaskWireUpdate {
    /// The step's mask is byte-identical to the previous tracked step's
    /// mask: a caller holding the wire it last emitted may return it again
    /// without materialising a new one.
    Unchanged,
    /// The step's mask differs from the previous tracked step's: write it
    /// with [`SessionOracle::write_mask_wire`].
    Changed,
    /// The session's masks are too dense to track sparsely; the step was
    /// NOT computed. Use `mask_for_wire_into` (or `mask_advance_into`) for
    /// this step and the following ones.
    Untracked,
}

/// Why a live session refused to re-target its grammar (rs#1231).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionUpdateError {
    /// The new artifact or entry could not be opened — the same failures
    /// `SessionOracle::open_wire` reports (bad JSON, checksum rejection,
    /// unknown entry).
    Open(String),
    /// The committed prefix is not a viable prefix of the new grammar:
    /// the new grammar's parse of the committed text fails at byte
    /// `position` and no continuation of the committed text parses under
    /// the new grammar. `prefix_len` is the committed prefix's byte
    /// length.
    PrefixRejected {
        /// Byte offset inside the committed prefix where the new
        /// grammar's parse failed.
        position: usize,
        /// The committed prefix's byte length.
        prefix_len: usize,
    },
    /// The new grammar's parse of the committed prefix hit a resource
    /// limit, so prefix viability could not be decided.
    PrefixAborted,
}

impl std::fmt::Display for SessionUpdateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SessionUpdateError::Open(message) => {
                write!(f, "session update refused: {message}")
            }
            SessionUpdateError::PrefixRejected {
                position,
                prefix_len,
            } => write!(
                f,
                "committed prefix rejected by the new grammar at byte {position} (prefix length {prefix_len})"
            ),
            SessionUpdateError::PrefixAborted => write!(
                f,
                "committed prefix parse hit a resource limit under the new grammar"
            ),
        }
    }
}

impl std::error::Error for SessionUpdateError {}

/// The session's vocabulary in packed form (rs#1231): the token texts in
/// one allocation with the id and offset arrays, so a live session can
/// rebuild its quotient trie for a new grammar without keeping a `String`
/// per token (a 128k vocabulary costs about 3 MB here against about 7 MB
/// for the equivalent `Vec<Token>`).
struct VocabStore {
    ids: Vec<u64>,
    /// `offsets[i]..offsets[i + 1]` is token `i`'s text in `text`.
    offsets: Vec<usize>,
    text: String,
}

/// The packed vocabulary in token order; cloneable because the trie
/// build walks it twice.
#[derive(Clone)]
struct VocabIter<'a> {
    store: &'a VocabStore,
    index: usize,
}

impl VocabStore {
    fn from_tokens(tokens: &[Token]) -> Self {
        let mut ids = Vec::with_capacity(tokens.len());
        let mut offsets = Vec::with_capacity(tokens.len() + 1);
        let mut text = String::new();
        offsets.push(0);
        for token in tokens {
            ids.push(token.id);
            text.push_str(&token.text);
            offsets.push(text.len());
        }
        Self { ids, offsets, text }
    }

    fn len(&self) -> usize {
        self.ids.len()
    }

    fn iter(&self) -> VocabIter<'_> {
        VocabIter {
            store: self,
            index: 0,
        }
    }
}

impl<'a> Iterator for VocabIter<'a> {
    type Item = (u64, &'a str);

    fn next(&mut self) -> Option<Self::Item> {
        if self.index >= self.store.ids.len() {
            return None;
        }
        let start = self.store.offsets[self.index];
        let end = self.store.offsets[self.index + 1];
        let item = (self.store.ids[self.index], &self.store.text[start..end]);
        self.index += 1;
        Some(item)
    }
}

/// One forced run reported by [`SessionOracle::mask_advance_forced_into`]
/// (rs#1229): the tokens the grammar forces at the session's current state
/// — appendable without a model step — the forced char/byte prefix those
/// tokens cover, and how many tokens were appended before the next
/// branching state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ForcedRun {
    /// The forced token ids, in append order. Each token is allowed by the
    /// mask at the state where it was appended; the session's prefix
    /// advanced by the tokens' texts.
    pub tokens: Vec<u64>,
    /// The forced char/byte prefix the tokens cover: the concatenation of
    /// their texts, identical to the bytes the session prefix grew by.
    pub text: String,
    /// How many forced tokens were appended (`tokens.len()`): the number
    /// of model steps the decoder can skip before the next branching state.
    pub count: usize,
    /// Whether the run stopped at the `max_forced` cap rather than at a
    /// branching state: the state after the run may still be forced.
    pub truncated: bool,
}

/// Stateful constrained-decoding mask oracle (rs#743): decodes the artifact
/// entry and indexes the vocabulary once at open time, then evaluates each
/// `mask_for(prefix)` step over a grammar-equivalence quotient trie with
/// exact EOF/early-live pruning and incremental prefix-cache reuse.
pub struct SessionOracle {
    /// The session's PERSISTENT parser (rs#1168): one `PortableParser`
    /// lives for the session's whole lifetime, holding the memo cache, the
    /// arena borrow, the precomputed tables and the reusable probe box,
    /// so a step resets the per-parse fields in place instead of
    /// constructing and dropping the parser every time. Its grammar and
    /// arena references are `'static` under the field-order invariant
    /// below.
    parser: crate::portable::parser::PortableParser<'static>,
    /// Owns the arena `parser` borrows; drops after the parser.
    _arena_owner: ArenaOwner,
    artifact: PargArtifact,
    entry: String,
    /// The decoded entry the parser's grammar reference points into: the
    /// `Arc` pointee is stable across moves of the oracle, the parser is
    /// declared before this field (so it drops first), and the field is
    /// never replaced.
    decoded: std::sync::Arc<crate::parg::DecodedEntry>,
    trie: QuotientTrie,
    /// The session's vocabulary in packed form (rs#1231): retained so
    /// [`SessionOracle::update`] can rebuild the quotient trie for a new
    /// grammar without the caller re-sending the vocabulary.
    vocab: std::sync::Arc<VocabStore>,
    /// The root's byte-indexed child lookup (rs#1079): the per-step
    /// frontier filter visits the reachable children instead of testing
    /// every one of them.
    root_index: RootIndex,
    /// The ASCII filter's seen guard (rs#1079), one bit per root child
    /// position: a class edge covers several bytes, so the byte loop can
    /// reach the same child more than once. Cleared per step over the
    /// words the walk touched.
    root_seen: Vec<u64>,
    last_text: String,
    scratch: String,
    /// The last step's prefix-parse verdict (rs#1231), read by
    /// [`SessionOracle::update`] to re-validate the committed prefix
    /// against a new grammar: whether the prefix parsed completely,
    /// whether the parse aborted and whether its EOF observations admit
    /// any continuation.
    last_prefix_ok: bool,
    last_prefix_aborted: bool,
    last_prefix_continuable: bool,
    /// The memoized partial resume (rs#972): keep the arena alive across
    /// probes (checkpoint/rollback instead of reset) and retain
    /// pool-backed structural successes below the boundary so a probe
    /// replays the prefix skeleton from the memo and derives only the
    /// frontier atoms. Disabled when the grammar carries a lookahead
    /// atom: a zero-width forward check can inspect bytes past the
    /// entry's end, so a success ending below the boundary is not
    /// necessarily invariant under appending a candidate character; the
    /// conservative arena-free (InputRef/Nil) retention is kept there.
    resume_structural: bool,
    /// The completion-certificate gate (rs#982): with no lookaround,
    /// state, capture, custom or trivia atom a parse's next-byte outcome
    /// depends only on what the terminals saw at the input end, so the
    /// prefix parse's completion observations can certify a leaf probe
    /// without re-deriving the boundary-spanning spine.
    leaf_certificate: bool,
    /// Whether the decoded entry's ASCII state-match policy installed on
    /// the parser at open (it never changes afterwards, so a failed
    /// install means every step takes the abort envelope).
    state_ok: bool,
    /// The last retention boundary (rs#988): every cached entry's
    /// derivation depends only on bytes strictly below this offset, so a
    /// step whose LCP reaches it needs no prune pass, and a step whose
    /// LCP falls short drops the retained definitive failures (their
    /// dependency frontier is the old boundary).
    retained_below: usize,
    /// Reusable mask-word scratch for the wire path (rs#988): the
    /// per-step words are zero-filled and computed in place, and the wire
    /// bytes are copied out once.
    mask_scratch: Vec<u32>,
    /// The tracked mask wire (rs#1207): the latest tracked step's mask
    /// words and the indices of its nonzero words, plus the previous
    /// tracked step's nonzero words as (index, value) pairs the next
    /// step compares against. `wire_seen` and `wire_stamp` answer the set
    /// membership of the new nonzero words without clearing a dense
    /// scratch every step.
    wire_words: Vec<u32>,
    wire_nz: Vec<u32>,
    wire_prev: Vec<(u32, u32)>,
    wire_seen: Vec<u32>,
    wire_stamp: u32,
    /// Whether the session still tracks its masks sparsely: cleared once a
    /// tracked step's mask spans more than `MASK_TRACK_MAX_NZ` nonzero
    /// words, after which the tracked entries answer
    /// [`MaskWireUpdate::Untracked`].
    wire_tracking: bool,
    /// Whether `wire_prev` describes the session's latest wire-producing
    /// step: the direct step entries clear it, so the next tracked step
    /// reports [`MaskWireUpdate::Changed`].
    wire_prev_valid: bool,
    /// The boundary-frontier resume state (rs#1079): the explicit-stack
    /// parse state at the previous step's first EOF observation. A step
    /// whose prefix extends the previous one resumes from it and derives
    /// only the delta past the old boundary; a diverging prefix discards
    /// it (the machine starts cold from the root).
    frontier: crate::portable::parser::MaskFrontier,
    /// Whether the grammar takes the frontier-resume prefix parse
    /// (rs#1079): the certified combinator class with every atom
    /// memoizable (no `no_cache`, dynamic, state-write or capture-write
    /// atom) and every `Entity` alias chain resolving off the wrapper.
    machine_eligible: bool,
    /// Diagnostic: the prefix parses that resumed from a held frontier.
    machine_resumes: u64,
    /// Reusable scratch for the forced-token step (rs#1229): the step's
    /// trie marks, the LCP node path and chain, the LCP text and the
    /// greedy tokenization — taken out during a step and restored after,
    /// so the per-iteration work allocates nothing.
    forced_marks: Vec<MaskMark>,
    forced_path: Vec<u32>,
    forced_chain: Vec<u32>,
    forced_text: String,
    forced_greedy: Vec<(u64, usize)>,
    /// The longest vocabulary token text, in bytes (at least 1): the
    /// lookahead past which a greedy forced token can no longer change
    /// (rs#1229).
    forced_max_token: usize,
    /// Diagnostic: the mask builds the forced steps have run (one per
    /// forced state plus the state the run ends at), readable with
    /// [`Self::forced_fills`] (rs#1229).
    forced_fills: u64,
}

/// `SessionOracle` keeps the auto traits it had before the persistent
/// parser (rs#1168, semver `auto_trait_impl_removed`): the parser's
/// stored `&mut AstArena` is the one `!UnwindSafe` field, an internal
/// implementation detail. The session exposes no `&self` access to the
/// arena and every mutating method takes `&mut self`, so a
/// `&mut SessionOracle` crossing `catch_unwind` is exactly as safe as it
/// was when the arena was owned inline.
impl std::panic::UnwindSafe for SessionOracle {}

impl SessionOracle {
    /// Build the session oracle over one artifact entry (the decode +
    /// analysis compute once, here) and a tokenizer's vocabulary. The
    /// oracle OWNS the artifact — the handle is self-contained.
    pub fn new(
        artifact: PargArtifact,
        entry: &str,
        vocab: Vec<Token>,
    ) -> Result<Self, crate::PargError> {
        let store = std::sync::Arc::new(VocabStore::from_tokens(&vocab));
        // The packed store is the session's only vocabulary copy from
        // here on: release the per-token strings before the trie build.
        drop(vocab);
        Self::with_vocab_store(artifact, entry, store)
    }

    /// [`Self::new`] over an already-packed vocabulary (rs#1231): the
    /// path `update` takes to re-target the session without the caller
    /// re-sending the token texts.
    fn with_vocab_store(
        artifact: PargArtifact,
        entry: &str,
        vocab: std::sync::Arc<VocabStore>,
    ) -> Result<Self, crate::PargError> {
        let decoded = artifact.decoded_entry(entry)?;
        let equiv = CharEquiv::from_grammar(&decoded.grammar);
        let forced_max_token = vocab.iter().map(|(_, t)| t.len()).max().unwrap_or(0).max(1);
        let trie = QuotientTrie::build(vocab.len(), vocab.iter(), &equiv);
        let resume_structural = !decoded
            .grammar
            .atoms
            .iter()
            .any(|atom| matches!(atom, crate::portable::grammar::Atom::Lookahead { .. }));
        let leaf_certificate = resume_structural
            && decoded.grammar.atoms.iter().all(|atom| {
                matches!(
                    atom,
                    crate::portable::grammar::Atom::Str { .. }
                        | crate::portable::grammar::Atom::Re { .. }
                        | crate::portable::grammar::Atom::Sequence { .. }
                        | crate::portable::grammar::Atom::Alternative { .. }
                        | crate::portable::grammar::Atom::Repetition { .. }
                        | crate::portable::grammar::Atom::Named { .. }
                        | crate::portable::grammar::Atom::Entity { .. }
                        | crate::portable::grammar::Atom::Cut
                        | crate::portable::grammar::Atom::Ignore { .. }
                        | crate::portable::grammar::Atom::Constant { .. }
                )
            });
        let probe_fixed = std::sync::Arc::new(
            decoded
                .grammar
                .atoms
                .iter()
                .map(|atom| match atom {
                    crate::portable::grammar::Atom::Re { pattern } => {
                        crate::portable::probe_regex::analyze_fixed(pattern)
                    }
                    _ => None,
                })
                .collect(),
        );
        let grammar_facts = crate::portable::parser::GrammarFacts::compute(&decoded.grammar);
        let root_index = RootIndex::build(&trie);
        let root_seen = vec![0u64; root_child_words(&trie)];
        // The precomputed string-shape table (rs#1168 floor): the
        // whole-string detection is a property of the immutable grammar,
        // derived here once instead of on each session's first Named
        // dispatch through the shared memo's lock.
        let string_span_table = std::sync::Arc::new({
            let mut table = vec![None; decoded.grammar.atoms.len()];
            for atom in &decoded.grammar.atoms {
                if let crate::portable::grammar::Atom::Named { atom: inner, .. } = atom {
                    let index = *inner;
                    if table.get(index).is_some_and(Option::is_none) {
                        table[index] =
                            crate::portable::string_shape::detect(&decoded.grammar, index)
                                .map(std::sync::Arc::new);
                    }
                }
            }
            table
        });
        // The per-Re-atom fast-path classification (rs#1168 floor):
        // `parse_re` reads the `CharacterPattern` / decoded Unicode class
        // by atom index instead of hashing the pattern string in the
        // shared lookup maps on every terminal evaluation.
        let re_class = std::sync::Arc::new(
            decoded
                .grammar
                .atoms
                .iter()
                .map(|atom| match atom {
                    crate::portable::grammar::Atom::Re { pattern } => {
                        crate::portable::parser::ReClass::classify(pattern)
                    }
                    _ => None,
                })
                .collect::<Vec<_>>(),
        );
        // The per-step parser's tables (rs#1079): the alias resolution and
        // the dispatch policy are functions of the immutable grammar, so
        // the session computes them once instead of per dispatch.
        let probe_alias = probe_alias_table(&decoded.grammar);
        let probe_class_leaf = class_leaf_table(&decoded.grammar, &probe_fixed, &probe_alias);
        let probe_policy =
            probe_policy_table(&decoded.grammar, &decoded.analysis, &probe_class_leaf);
        // The frontier-resume gate (rs#1079): the certified combinator
        // class (`leaf_certificate`), every atom memoizable under the
        // probe path's own policy, and every alias chain resolving off
        // the `Entity` wrapper — the machine dispatches the resolved atom
        // exactly as `try_atom_impl`'s probe path does.
        let machine_eligible = leaf_certificate
            && probe_policy.iter().all(|&p| {
                p & !(crate::portable::parser::PROBE_TERMINAL_DIRECT
                    | crate::portable::parser::PROBE_MERGED_CLASS)
                    == 0
            })
            && (0..decoded.grammar.atoms.len()).all(|i| {
                !matches!(
                    decoded.grammar.get_atom(probe_alias[i] as usize),
                    Some(crate::portable::grammar::Atom::Entity { .. })
                )
            });
        let probe_alias = std::sync::Arc::new(probe_alias);
        let probe_policy = std::sync::Arc::new(probe_policy);
        let mut tables = crate::portable::parser::SessionTables::from_analysis(&decoded.analysis);
        tables.string_span_table = Some(string_span_table);
        tables.re_class = Some(re_class);
        tables.probe_fixed = probe_fixed;
        tables.probe_alias = probe_alias;
        tables.probe_policy = probe_policy;
        tables.probe_class_leaf = std::sync::Arc::new(probe_class_leaf);
        // The persistent parser (rs#1168): built once and reused by every
        // step. Its grammar reference points into the decoded entry's
        // `Arc` allocation — the pointee is stable across moves of this
        // oracle, `parser` is declared before `decoded` (so it drops
        // first), and `decoded` is never replaced.
        //
        // SAFETY: the `Arc` keeps the grammar alive for the oracle's
        // whole life and the grammar is immutable.
        let grammar_ref: &'static crate::portable::grammar::Grammar =
            unsafe { &*(&decoded.grammar as *const crate::portable::grammar::Grammar) };
        // The arena the parser borrows is a heap allocation owned by
        // `arena_owner` (declared after `parser`): the raw pointer keeps
        // the address stable across moves of the oracle.
        let arena_raw: *mut crate::portable::arena::AstArena =
            Box::into_raw(Box::new(crate::portable::arena::AstArena::for_input(4096)));
        // SAFETY: `arena_raw` is a fresh, uniquely owned allocation that
        // outlives the parser: `ArenaOwner::drop` reclaims it after the
        // parser field has dropped.
        let arena_ref: &'static mut crate::portable::arena::AstArena = unsafe { &mut *arena_raw };
        let mut parser = crate::portable::parser::PortableParser::new_persistent_session(
            grammar_ref,
            arena_ref,
            crate::portable::cache::DenseCache::new(4096),
            grammar_facts,
            tables,
        );
        parser.disable_arena_rollback();
        parser.set_value_free(leaf_certificate);
        let state_ok = parser
            .set_ascii_state_match_atoms(&decoded.ascii_matches)
            .is_ok();
        let trie_word_count = trie.word_count;
        Ok(Self {
            parser,
            _arena_owner: ArenaOwner(arena_raw),
            artifact,
            entry: entry.to_string(),
            decoded,
            trie,
            vocab,
            root_index,
            root_seen,
            last_text: String::new(),
            scratch: String::new(),
            last_prefix_ok: false,
            last_prefix_aborted: false,
            last_prefix_continuable: false,
            resume_structural,
            leaf_certificate,
            state_ok,
            retained_below: 0,
            mask_scratch: Vec::new(),
            wire_words: vec![0u32; trie_word_count],
            wire_nz: Vec::new(),
            wire_prev: Vec::new(),
            wire_seen: vec![0u32; trie_word_count],
            wire_stamp: 0,
            wire_tracking: true,
            wire_prev_valid: false,
            frontier: crate::portable::parser::MaskFrontier::default(),
            machine_eligible,
            machine_resumes: 0,
            forced_marks: Vec::new(),
            forced_path: Vec::new(),
            forced_chain: Vec::new(),
            forced_text: String::new(),
            forced_greedy: Vec::new(),
            forced_max_token,
            forced_fills: 0,
        })
    }

    #[inline]
    fn cache_ref(&self) -> &crate::portable::cache::DenseCache {
        self.parser.session_cache()
    }

    #[inline]
    fn cache_mut(&mut self) -> &mut crate::portable::cache::DenseCache {
        self.parser.session_cache_mut()
    }

    /// Reset the persistent parser for one step (rs#1168). A
    /// `machine_eligible` session only ever runs the frontier machine
    /// and probe-state-gated walker probes over the certified combinator
    /// class, whose per-step writes stay inside the machine reset's
    /// small field set; every other session takes the full reset.
    #[inline]
    fn begin_step(
        &mut self,
        boundary: usize,
        collect_frontier: bool,
        skip_eof_dependent: bool,
        retain_definitive_failures: bool,
    ) {
        if self.machine_eligible {
            self.parser.begin_machine_step(
                boundary,
                collect_frontier,
                skip_eof_dependent,
                retain_definitive_failures,
            );
        } else {
            self.parser.begin_session_step(
                boundary,
                collect_frontier,
                skip_eof_dependent,
                retain_definitive_failures,
            );
        }
    }

    /// The memoized partial resume's retention: keep every live success
    /// strictly below `boundary` — terminals AND pool-backed structural
    /// entries (the arena stays alive, so their indices remain valid) —
    /// and mark them all arena-persistent so the per-probe arena
    /// rollback's generation bump cannot invalidate them.
    ///
    /// "Live" strips the generation word's flag bits (the consume-all
    /// key flag and the persistence bits): a successful entry left
    /// behind by an internal rollback of the parse (the empty-cache
    /// path) has a mismatched generation and is dropped here, not
    /// revived.
    fn retain_prefix_successes(&mut self, boundary: usize, root_atom: u16) {
        let arena_gen = self.parser.session_arena().generation();
        let cache = self.cache_mut();
        cache.retain_output_adopt_persistent(
            |entry| {
                let flags = crate::portable::cache::CONSUME_ALL_BIT
                    | crate::portable::cache::RETAINED_PERSISTENT_BIT
                    | crate::portable::cache::SNAPSHOT_BIT;
                if (entry.end_pos as usize) >= boundary
                    || (entry.pos == 0 && entry.atom_id == root_atom)
                {
                    return false;
                }
                if !entry.success {
                    // The definitive-failure retention (rs#988): only
                    // failures marked at insertion (their derivation
                    // observed no EOF, so the outcome depends only on
                    // bytes below the boundary) survive a step.
                    return entry.is_retained_persistent();
                }
                entry.is_arena_persistent()
                    // Arena-free values (a matched input span, nil)
                    // never reference a pool slot: they survive an
                    // internal rollback's generation bump.
                    || matches!(
                        entry.to_node(),
                        crate::portable::ast::AstNode::InputRef { .. }
                            | crate::portable::ast::AstNode::Nil
                    )
                    // Pool-backed entries stay only while their pool
                    // slots are live: a success left behind by an
                    // internal rollback of the parse (the empty-cache
                    // path) has a mismatched generation and is dropped
                    // here, not revived.
                    || (entry.generation & !flags) == arena_gen
            },
            |node| node.clone(),
        );
        self.retained_below = boundary;
    }

    /// Undo one probe's memo tail: entries inserted during the probe go;
    /// a canonical rollback failure (the cache recycled or resized)
    /// falls back to keeping only the arena-persistent prefix set.
    fn rollback_probe_tail(
        &mut self,
        base_mark: (usize, u64, usize),
        boundary: usize,
        root_atom: u16,
    ) {
        let resume_structural = self.resume_structural;
        let cache = self.cache_mut();
        if !cache.rollback_tail(base_mark) {
            if resume_structural {
                cache.retain(|entry| entry.is_arena_persistent());
            } else {
                cache.prune_before(boundary, root_atom, true);
            }
        }
    }

    /// Whether `candidate` extends `prefix` without dead-ending the
    /// parse (the consuming bound: the furthest successful match end
    /// passes the prefix). Semantically identical to
    /// `TokenOracle::extends` — a full parse is Ok, a normal failure
    /// counts when max_end crosses the boundary, an abort (depth/
    /// resource) refuses as the recovery envelope path does.
    pub fn extends(&mut self, prefix: &str, candidate: &str) -> bool {
        // This path re-seeds `last_text` with `prefix + candidate`
        // outside the mask step, so a held frontier no longer describes
        // the session's last prefix (rs#1079).
        self.frontier.clear();
        self.scratch.clear();
        self.scratch.push_str(prefix);
        self.scratch.push_str(candidate);
        let text = self.scratch.as_str();
        let boundary = prefix.len();

        let lcp = self
            .last_text
            .as_bytes()
            .iter()
            .zip(text.as_bytes())
            .take_while(|(a, b)| a == b)
            .count();
        let lcp = lcp.min(boundary).min(self.last_text.len());
        let root_atom = self.decoded.grammar.root as u16;
        if self.resume_structural && lcp < self.retained_below {
            // A divergent prefix: the retained definitive failures'
            // dependency frontier is the old boundary (rs#988).
            self.parser
                .session_cache_mut()
                .retain(|entry| entry.success);
        }
        self.parser
            .session_cache_mut()
            .prune_before(lcp, root_atom, true);
        self.retained_below = lcp;

        if !self.resume_structural {
            self.parser.session_arena().reset();
        }
        // Reset the persistent parser's per-parse state and install the
        // step's probe state (skip_eof_dependent, as the memoized partial
        // resume's prefix parse requires).
        // Direct field borrows (not `begin_step`): `text` borrows
        // `self.scratch` across this point, so the whole-`self` helper
        // would conflict.
        if self.machine_eligible {
            self.parser
                .begin_machine_step(usize::MAX, false, true, false);
        } else {
            self.parser
                .begin_session_step(usize::MAX, false, true, false);
        }
        if !self.state_ok {
            self.last_text.clear();
            self.last_text.push_str(text);
            return false;
        }
        let result = self.parser.with_step_input(text, |parser| parser.parse());
        let max_end = self.parser.max_end_pos();
        self.last_text.clear();
        self.last_text.push_str(text);
        if self.resume_structural {
            self.retain_prefix_successes(boundary, root_atom);
        } else {
            self.cache_mut().retain_snapshot_adopt(
                |entry| {
                    entry.success
                        && matches!(
                            entry.to_node(),
                            crate::portable::ast::AstNode::InputRef { .. }
                                | crate::portable::ast::AstNode::Nil
                        )
                },
                |node| node.clone(),
            );
        }
        self.last_prefix_ok = result.is_ok();
        self.last_prefix_aborted = result.as_ref().is_err_and(|error| error.is_abort());
        match result {
            Ok(_) => true,
            Err(error) if error.is_abort() => false,
            Err(_) => max_end > boundary,
        }
    }

    fn probe_current_scratch(
        &mut self,
        boundary: usize,
        base_mark: (usize, u64, usize),
        arena_cp: crate::portable::arena::ArenaCheckpoint,
    ) -> ProbeOutcome {
        let root_atom = self.decoded.grammar.root as u16;
        if !self.resume_structural {
            self.parser.session_arena().reset();
        }
        self.begin_step(boundary, false, false, false);
        if !self.state_ok {
            self.rollback_probe_tail(base_mark, boundary, root_atom);
            if self.resume_structural {
                self.parser.session_arena().rollback(arena_cp);
            }
            return ProbeOutcome::AllDead;
        }
        let result = {
            let scratch = self.scratch.as_str();
            self.parser
                .with_step_input(scratch, |parser| parser.parse())
        };
        let max_end = self.parser.max_end_pos();
        let (probe_early_live, probe_touched_eof) = {
            let probe = self.parser.session_probe();
            (probe.early_live, probe.touched_eof)
        };
        self.rollback_probe_tail(base_mark, boundary, root_atom);
        if self.resume_structural {
            self.parser.session_arena().rollback(arena_cp);
        }

        if probe_early_live {
            ProbeOutcome::AllLive
        } else {
            let exact_live = match result {
                Ok(_) => true,
                Err(error) if error.is_abort() => false,
                Err(_) => max_end > boundary,
            };
            if !exact_live && !probe_touched_eof {
                ProbeOutcome::AllDead
            } else {
                ProbeOutcome::Continue { exact_live }
            }
        }
    }

    /// `root_level`: this is the root's child (depth 1); `seeded`: whether
    /// the probe scratch already holds the step's `prefix` (rs#1168) — it is
    /// materialised on the first probe of the step, so a step whose probes
    /// the certificate resolves never copies the prefix into it.
    #[allow(clippy::too_many_arguments)]
    fn walk_trie_node(
        &mut self,
        prefix: &str,
        root_level: bool,
        seeded: &mut bool,
        node_idx: usize,
        boundary: usize,
        base_mark: (usize, u64, usize),
        arena_cp: crate::portable::arena::ArenaCheckpoint,
        words: &mut MaskWords<'_>,
        cert: Option<([u64; 2], bool)>,
    ) {
        let rep = self.trie.nodes[node_idx].rep;
        // The completion certificate (rs#982, rs#1241): at the root's
        // children the probe input is `prefix + rep` (one representative
        // appended at the end). For a leaf node the only mask bit the
        // probe decides is exact_live; the prefix parse's observed
        // single-byte continuation set decides it exactly, so the probe
        // parse (a full re-derivation of the boundary-spanning spine) is
        // skipped. An ASCII representative is decided by the bitmap; a
        // non-ASCII one is marked only when every non-ASCII codepoint is
        // certified live and is probed otherwise. A non-certified
        // grammar, or a deeper node, falls through to the probe.
        if root_level {
            if let Some((ascii, non_ascii_all)) = cert {
                let node = &self.trie.nodes[node_idx];
                if node.child_start == node.child_end {
                    if rep.is_ascii() {
                        let b = rep as u8;
                        if ascii[(b >> 6) as usize] & (1u64 << (b & 63)) != 0 {
                            self.trie.mark_exact(node_idx, words);
                        }
                        return;
                    }
                    if non_ascii_all {
                        self.trie.mark_exact(node_idx, words);
                        return;
                    }
                }
            }
        }
        if root_level && !*seeded {
            self.scratch.clear();
            self.scratch.push_str(prefix);
            *seeded = true;
        }
        let saved_len = self.scratch.len();
        self.scratch.push(rep);
        match self.probe_current_scratch(boundary, base_mark, arena_cp) {
            ProbeOutcome::AllLive => {
                self.trie.mark_subtree(node_idx, words);
            }
            ProbeOutcome::AllDead => {}
            ProbeOutcome::Continue { exact_live } => {
                if exact_live {
                    self.trie.mark_exact(node_idx, words);
                }
                let cs = self.trie.nodes[node_idx].child_start as usize;
                let ce = self.trie.nodes[node_idx].child_end as usize;
                for idx in cs..ce {
                    let child = self.trie.children[idx] as usize;
                    self.walk_trie_node(
                        prefix, false, seeded, child, boundary, base_mark, arena_cp, words, cert,
                    );
                }
            }
        }
        self.scratch.truncate(saved_len);
    }

    /// The per-step mask (the same wire semantics as
    /// `MaskEmitter::mask_for`: id-indexed bits over the largest id).
    pub fn mask_for(&mut self, prefix: &str) -> TokenBitmask {
        let mut words = vec![0u32; self.trie.word_count];
        self.fill_mask_words(prefix, &mut words);
        TokenBitmask {
            words,
            vocab_size: self.trie.vocab_size,
        }
    }

    /// The per-step mask in wire form (rs#988): the mask words are
    /// computed in the session's reusable scratch and the little-endian
    /// bytes are written once into the returned buffer (one spare byte
    /// for the C ABI's NUL).
    pub(crate) fn mask_for_wire(&mut self, prefix: &str) -> Vec<u8> {
        let word_count = self.trie.word_count;
        let bytes = word_count * 4;
        // The returned wire buffer IS the word store (rs#1079): the words
        // are filled in place, so the step pays neither a scratch
        // zero-fill nor the copy-out `encode_wire` made. The buffer is
        // 4-byte-aligned in practice (the allocator's), and the check
        // keeps the cast sound: an unaligned buffer takes the scratch
        // path below, byte-identical.
        #[cfg(target_endian = "little")]
        {
            let mut out = Vec::with_capacity(bytes + 1);
            if out.as_ptr() as usize % std::mem::align_of::<u32>() == 0 {
                out.resize(bytes, 0);
                // SAFETY: `out` owns `bytes` bytes at a 4-byte-aligned
                // address (checked just above) — exactly `word_count`
                // little-endian u32 words — and no other reference to the
                // buffer is live while `words` is.
                let words = unsafe {
                    std::slice::from_raw_parts_mut(out.as_mut_ptr().cast::<u32>(), word_count)
                };
                self.fill_mask_words(prefix, words);
                return out;
            }
        }
        let mut words = std::mem::take(&mut self.mask_scratch);
        words.clear();
        words.resize(word_count, 0);
        self.fill_mask_words(prefix, &mut words);
        let out = encode_wire(&words);
        self.mask_scratch = words;
        out
    }

    /// The per-step mask written into a CALLER buffer (rs#1079): the
    /// same little-endian word wire `mask_for_wire` returns, with no
    /// intermediate allocation. Returns the wire's full byte length; when
    /// `out` is shorter than that nothing is copied and the caller
    /// retries with `out.len() >=` the returned length.
    pub fn mask_for_wire_into(&mut self, prefix: &str, out: &mut [u8]) -> usize {
        self.mask_for_wire_into_step(prefix, out, None)
    }

    /// The incremental token step (rs#1168): append `token` to the session's
    /// own prefix and write the mask at the extended prefix — byte-identical
    /// to `mask_for_wire_into(previous_prefix + token)`. Only the token is
    /// touched per step: the session's prefix buffer is extended in place
    /// (no copy, no re-scan) and the probe scratch is seeded only if a probe
    /// runs, so the step is flat in the prefix length. A buffer shorter than
    /// the wire is refused WITHOUT advancing the prefix (a caller sizes with
    /// `out.len() == 0` and retries).
    pub fn mask_advance_into(&mut self, token: &str, out: &mut [u8]) -> usize {
        let bytes = self.trie.word_count * 4;
        if out.len() < bytes {
            return bytes;
        }
        let prev_len = self.last_text.len();
        // Take the prefix buffer (a move, not a copy), extend it by the
        // token and hand it to the step as the prefix; on the append path
        // the step leaves `last_text` alone, so the extended buffer lands
        // back here.
        let mut prefix = std::mem::take(&mut self.last_text);
        prefix.push_str(token);
        let needed = self.mask_for_wire_into_step(&prefix, out, Some(prev_len));
        self.last_text = prefix;
        needed
    }

    /// The forced-token advance step (rs#1229): append `token` to the
    /// session's own prefix (`""` = the state at the current prefix), then
    /// append the tokens the grammar forces — the vocabulary tokens that
    /// spell the allowed set's longest common prefix (the forced byte/char
    /// prefix) — until the next branching state or `max_forced` tokens.
    /// The mask at the final state is written into `out` exactly as
    /// `mask_advance_into` writes it at that prefix (the plain mask wire is
    /// unchanged) and the returned [`ForcedRun`] reports the forced token
    /// ids, their text and the count.
    ///
    /// Forced detection is charged against the step it replaces: each
    /// iteration is one ordinary mask build at a state the decoder would
    /// have masked anyway, and the forced prefix is read off the trie marks
    /// that build already made — no extra parse. A state whose allowed
    /// tokens are all on one singleton-character trie chain is forced: the
    /// longest common prefix of the allowed token texts is a prefix of
    /// every continuation, and the accumulated forced bytes are tokenized
    /// greedily (the longest vocabulary token first, a token allowed to
    /// span several forced states), so the reported tokens are the
    /// canonical longest-match tokenization of the forced byte prefix.
    /// The run ends at the next branching (or accepting) state; when the
    /// forced bytes stop matching any vocabulary token, the prefix stops
    /// at the last emitted token. Multi-character character-class edges
    /// stop the prefix (the grammar cannot tell their members apart), and
    /// an accepting or aborted state forces nothing.
    ///
    /// A buffer shorter than `wire_len()` is refused with `Err(wire_len)`
    /// WITHOUT advancing the prefix, as [`Self::mask_advance_into`] does.
    pub fn mask_advance_forced_into(
        &mut self,
        token: &str,
        max_forced: usize,
        out: &mut [u8],
    ) -> Result<ForcedRun, usize> {
        let bytes = self.trie.word_count * 4;
        if out.len() < bytes {
            return Err(bytes);
        }
        let prev_len = self.last_text.len();
        let mut prefix = std::mem::take(&mut self.last_text);
        prefix.push_str(token);
        let run = self.mask_forced_loop(&mut prefix, Some(prev_len), max_forced, out);
        self.last_text = prefix;
        Ok(run)
    }

    /// The forced-run loop behind [`Self::mask_advance_forced_into`]:
    /// fill the mask at `prefix` (marks logged), read the allowed set's
    /// longest common prefix, append its greedy tokenization and repeat
    /// from the next state until a state forces nothing or the cap is hit.
    /// `fill_prev` is the incremental step's previous prefix length; every
    /// iteration after the first extends the prefix it just filled.
    fn mask_forced_loop(
        &mut self,
        prefix: &mut String,
        first_prev: Option<usize>,
        max_forced: usize,
        out: &mut [u8],
    ) -> ForcedRun {
        let word_count = self.trie.word_count;
        let bytes = word_count * 4;
        let base_len = prefix.len();
        let max_token = self.forced_max_token.max(1);
        let mut run = ForcedRun::default();
        let mut fill_prev = first_prev;
        let mut marks = std::mem::take(&mut self.forced_marks);
        let mut path = std::mem::take(&mut self.forced_path);
        let mut chain = std::mem::take(&mut self.forced_chain);
        let mut lcp = std::mem::take(&mut self.forced_text);
        let mut greedy = std::mem::take(&mut self.forced_greedy);
        // The caller buffer is the word store on the aligned LE path (the
        // plain step's invariant); an unaligned or big-endian buffer stages
        // through the session scratch, byte-identical.
        #[cfg(target_endian = "little")]
        let aligned = out.as_ptr() as usize % std::mem::align_of::<u32>() == 0;
        #[cfg(not(target_endian = "little"))]
        let aligned = false;
        let mut scratch: Vec<u32> = if aligned {
            Vec::new()
        } else {
            let mut words = std::mem::take(&mut self.mask_scratch);
            words.clear();
            words.resize(word_count, 0);
            words
        };
        let words: &mut [u32] = if aligned {
            #[cfg(target_endian = "little")]
            {
                // SAFETY: `out` is at least `bytes` long (the caller
                // checked) and 4-byte-aligned (checked above), and no
                // other reference to it is live while `words` is.
                unsafe {
                    std::slice::from_raw_parts_mut(out.as_mut_ptr().cast::<u32>(), word_count)
                }
            }
            #[cfg(not(target_endian = "little"))]
            {
                unreachable!()
            }
        } else {
            scratch.as_mut_slice()
        };
        // `tok_pos`: the byte offset into `run.text` up to which tokens
        // have been emitted (the emitted tokens' texts concatenate to
        // `run.text[..tok_pos]`); `filled_len`: the prefix length of the
        // last mask build. The loop accumulates the forced bytes and
        // tokenizes them greedily (longest vocabulary token first) across
        // the accumulated run, so a forced run is tokenized canonically —
        // one token may span several forced states — instead of one token
        // per state.
        let mut tok_pos = 0usize;
        let mut filled_len: usize;
        let mut wrote_out = false;
        loop {
            words.fill(0);
            marks.clear();
            let outcome = self.fill_mask_words_marked(prefix, words, &mut marks, fill_prev);
            self.forced_fills += 1;
            fill_prev = Some(prefix.len());
            filled_len = prefix.len();
            let natural_end = !outcome.state_ok || outcome.prefix_aborted || outcome.prefix_ok;
            let mut forced_here = false;
            if !natural_end {
                self.forced_lcp_into(&marks, &mut path, &mut chain);
                forced_here = !path.is_empty();
            }
            if !forced_here {
                // The next branching state (or an accepting/aborted one):
                // `out` is the mask the decoder samples from. Tokenize the
                // remaining forced bytes against the end of the run.
                self.greedy_tokenize_from_into(&run.text, tok_pos, &mut greedy);
                for &(id, end) in greedy.iter() {
                    if run.tokens.len() >= max_forced {
                        break;
                    }
                    run.tokens.push(id);
                    tok_pos = end;
                }
                if tok_pos < run.text.len() {
                    // Either the cap stopped the tokenization, or the
                    // remaining forced bytes start no vocabulary token
                    // (the state is not token-forced past the last
                    // emitted token): rewind the prefix to the last
                    // emitted token and mask at that state.
                    run.truncated = run.tokens.len() >= max_forced;
                    self.forced_rewind_refill(prefix, out, base_len, filled_len, tok_pos);
                    run.text.truncate(tok_pos);
                    wrote_out = true;
                }
                break;
            }
            if run.tokens.len() >= max_forced {
                // The cap (`max_forced = 0`) stopped the run at this
                // state: `out` is the mask at `prefix`.
                run.truncated = true;
                break;
            }
            self.lcp_text_into(&path, &mut lcp);
            run.text.push_str(&lcp);
            prefix.push_str(&lcp);
            // Emit the tokens whose choice no further forced bytes can
            // change: the greedy token at `tok_pos` is determined once at
            // least `max_token` forced bytes are accumulated past it (no
            // vocabulary token is longer).
            let mut stop: u8 = 0;
            loop {
                if run.tokens.len() >= max_forced {
                    stop = 1;
                    break;
                }
                if run.text.len() - tok_pos < max_token {
                    break;
                }
                match self.greedy_token_at(&run.text[tok_pos..]) {
                    Some((id, len)) => {
                        run.tokens.push(id);
                        tok_pos += len;
                    }
                    None => {
                        stop = 2;
                        break;
                    }
                }
            }
            if stop != 0 {
                // The cap (1) or a gap no token covers (2) ended the run
                // at the token boundary `tok_pos`: rewind the prefix to
                // that boundary and build the mask at that state.
                run.truncated = stop == 1;
                self.forced_rewind_refill(prefix, out, base_len, filled_len, tok_pos);
                run.text.truncate(tok_pos);
                wrote_out = true;
                break;
            }
        }
        run.count = run.tokens.len();
        if !aligned && !wrote_out {
            #[cfg(target_endian = "little")]
            {
                // SAFETY: `scratch` is `bytes` bytes of live u32 words; the
                // cast reinterprets them as their LE wire bytes, copied into
                // the caller's buffer.
                let src =
                    unsafe { std::slice::from_raw_parts(scratch.as_ptr().cast::<u8>(), bytes) };
                out[..bytes].copy_from_slice(src);
            }
            #[cfg(not(target_endian = "little"))]
            {
                for (dst, w) in out[..bytes].chunks_exact_mut(4).zip(&scratch) {
                    dst.copy_from_slice(&w.to_le_bytes());
                }
            }
            self.mask_scratch = scratch;
        }
        self.forced_marks = marks;
        self.forced_path = path;
        self.forced_chain = chain;
        self.forced_text = lcp;
        self.forced_greedy = greedy;
        run
    }

    /// End a forced run at the token boundary `tok_pos` (the forced text
    /// length covered by the emitted tokens): rewind `prefix` to
    /// `base_len + tok_pos` and build the plain mask there into `out`.
    /// `filled_len` is the prefix length of the loop's last mask build.
    /// When the target state is that last filled prefix, `out` already
    /// holds its mask; otherwise the rewind takes the ordinary
    /// divergent-prefix path (`mask_for_wire_into_step` with the last
    /// filled prefix as the session's previous text), so the cache and
    /// frontier state are exactly a plain step's at the rewound prefix.
    fn forced_rewind_refill(
        &mut self,
        prefix: &mut String,
        out: &mut [u8],
        base_len: usize,
        filled_len: usize,
        tok_pos: usize,
    ) {
        let final_len = base_len + tok_pos;
        if final_len == filled_len {
            prefix.truncate(final_len);
            return;
        }
        debug_assert!(self.last_text.is_empty(), "the forced loop owns last_text");
        self.last_text.push_str(&prefix[..filled_len]);
        prefix.truncate(final_len);
        let _ = self.mask_for_wire_into_step(prefix, out, None);
        self.forced_fills += 1;
        // `mask_for_wire_into_step` stores the rewound prefix as the
        // session's last text; restore the loop's empty invariant (the
        // caller stores the final prefix).
        self.last_text.clear();
    }

    /// The trie node path whose edge labels spell `path` (root child
    /// first): `path` is a `forced_lcp_into` result, so every edge is a
    /// single character and its `rep` is that character.
    fn lcp_text_into(&self, path: &[u32], out: &mut String) {
        out.clear();
        for &node in path {
            out.push(self.trie.nodes[node as usize].rep);
        }
    }

    /// The longest common prefix of the allowed token set, as a trie node
    /// path (root child first, written into `path`), from the mask walk's
    /// mark log (rs#1229). `chain` is scratch.
    ///
    /// Every allowed token's path runs through the marked nodes; the
    /// prefix is the shared ancestor chain of the marked nodes, extended
    /// down the trie while the node has a single char edge and no allowed
    /// exact token (a token text caps the common prefix). A subtree mark
    /// at the common ancestor allows its whole subtree, so the extension
    /// follows that subtree's single-child chain. Multi-character class
    /// edges stop the prefix; an empty `path` means no bytes are forced
    /// (or the mark log is over the work budget: conservative).
    fn forced_lcp_into(&self, marks: &[MaskMark], path: &mut Vec<u32>, chain: &mut Vec<u32>) {
        const MAX_MARKS: usize = 512;
        const MAX_HOPS: usize = 2048;
        path.clear();
        chain.clear();
        if marks.is_empty() || marks.len() > MAX_MARKS {
            return;
        }
        let mut hops = 0usize;
        // Lowest common ancestor of the marked nodes by parent climbing.
        let mut lca = marks[0].node;
        for mark in &marks[1..] {
            let mut a = lca;
            let mut b = mark.node;
            let Some(mut da) = self.node_depth(a, &mut hops) else {
                return;
            };
            let Some(mut db) = self.node_depth(b, &mut hops) else {
                return;
            };
            while da > db {
                a = self.trie.parents[a as usize];
                da -= 1;
            }
            while db > da {
                b = self.trie.parents[b as usize];
                db -= 1;
            }
            while a != b {
                a = self.trie.parents[a as usize];
                b = self.trie.parents[b as usize];
                hops += 2;
                if hops > MAX_HOPS {
                    return;
                }
            }
            lca = a;
            if lca == 0 {
                return;
            }
        }
        if lca == 0 {
            return;
        }
        // The ancestor chain root..=lca.
        let mut node = lca;
        chain.push(node);
        while node != 0 {
            node = self.trie.parents[node as usize];
            hops += 1;
            if hops > MAX_HOPS {
                chain.clear();
                return;
            }
            chain.push(node);
        }
        chain.reverse();
        // A multi-character class edge cannot attribute bytes: stop before
        // the first non-singleton edge.
        let mut len = chain.len();
        for (i, &n) in chain.iter().enumerate().skip(1) {
            if !self.trie.nodes[n as usize].single {
                len = i;
                break;
            }
        }
        if len <= 1 {
            return;
        }
        if len < chain.len() {
            path.extend_from_slice(&chain[1..len]);
            return;
        }
        let mut exact_mark = false;
        let mut subtree_mark = false;
        for mark in marks {
            if mark.node == lca {
                if mark.exact {
                    exact_mark = true;
                } else {
                    subtree_mark = true;
                }
            }
        }
        path.extend_from_slice(&chain[1..]);
        if exact_mark || !subtree_mark {
            return;
        }
        // A subtree mark at the LCA covers its whole subtree: the prefix
        // follows the trie's single-child chain until an allowed exact
        // token (the node's exact range) or a branch/class edge.
        let mut cur = lca;
        loop {
            let node = &self.trie.nodes[cur as usize];
            if node.exact_start != node.exact_end {
                break;
            }
            let cs = node.child_start as usize;
            let ce = node.child_end as usize;
            if ce - cs != 1 {
                break;
            }
            let child = self.trie.children[cs];
            if !self.trie.nodes[child as usize].single {
                break;
            }
            hops += 1;
            if hops > MAX_HOPS {
                path.clear();
                return;
            }
            path.push(child);
            cur = child;
        }
    }

    /// A node's depth (root = 0), charged to the forced-lcp hop budget.
    fn node_depth(&self, mut node: u32, hops: &mut usize) -> Option<usize> {
        let mut depth = 0usize;
        while node != u32::MAX && node != 0 {
            *hops += 1;
            if *hops > 2048 {
                return None;
            }
            node = self.trie.parents[node as usize];
            depth += 1;
        }
        if node == u32::MAX {
            None
        } else {
            Some(depth)
        }
    }

    /// The child of `node` whose edge is exactly the single character `ch`
    /// — a singleton edge with `rep == ch` (rs#1229). The root's ASCII
    /// lookup is the root index; deeper nodes scan their (small) child
    /// range.
    fn child_by_single_char(&self, node: u32, ch: char) -> Option<u32> {
        if node == 0 && ch.is_ascii() {
            let child = self.root_index.ascii_child[ch as usize];
            if child != u32::MAX {
                let n = &self.trie.nodes[child as usize];
                if n.single && n.rep == ch {
                    return Some(child);
                }
            }
            return None;
        }
        let n = &self.trie.nodes[node as usize];
        for idx in n.child_start..n.child_end {
            let child = self.trie.children[idx as usize];
            let c = &self.trie.nodes[child as usize];
            if c.single && c.rep == ch {
                return Some(child);
            }
        }
        None
    }

    /// The greedy longest-match vocabulary token that is a prefix of
    /// `rest` (rs#1229): `(token id, byte length in rest)`, or `None`
    /// when no vocabulary token is a prefix of `rest`.
    fn greedy_token_at(&self, rest: &str) -> Option<(u64, usize)> {
        let mut node = 0u32;
        let mut best: Option<(u64, usize)> = None;
        let mut offset = 0usize;
        loop {
            let n = &self.trie.nodes[node as usize];
            if n.exact_start != n.exact_end {
                best = Some((self.trie.min_exact_id(node as usize), offset));
            }
            let Some(ch) = rest[offset..].chars().next() else {
                break;
            };
            let Some(child) = self.child_by_single_char(node, ch) else {
                break;
            };
            node = child;
            offset += ch.len_utf8();
        }
        match best {
            Some((id, len)) if len > 0 => Some((id, len)),
            _ => None,
        }
    }

    /// Greedy longest-match tokenization of `text[start..]` over the
    /// vocabulary trie (rs#1229): each token is the longest vocabulary
    /// token that is a prefix of the remaining bytes; returns the
    /// `(token id, byte end offset in text)` pairs (written into `out`).
    /// Stops before a byte no token covers (the emitted tokens always
    /// cover a prefix of `text`). Every emitted token's text is a prefix
    /// of the forced text, hence a valid continuation prefix, hence
    /// allowed by the mask.
    fn greedy_tokenize_from_into(&self, text: &str, start: usize, out: &mut Vec<(u64, usize)>) {
        out.clear();
        let mut pos = start;
        while pos < text.len() {
            match self.greedy_token_at(&text[pos..]) {
                Some((id, len)) => {
                    pos += len;
                    out.push((id, pos));
                }
                None => break,
            }
        }
    }

    /// The per-step mask, tracked instead of materialised (rs#1207).
    ///
    /// Computes the mask at `prefix` exactly as `mask_for_wire_into` does
    /// — the same parse, frontier and cache evolution, the same wire —
    /// but keeps the wire's nonzero words in the session instead of
    /// writing them out, and reports whether the mask differs from the
    /// session's previous tracked step's mask: `Unchanged` means a caller
    /// holding the last wire may return it again without
    /// `write_mask_wire` (skipping the vocabulary-wide wire zero-fill and
    /// buffer allocation entirely).
    ///
    /// A grammar's mask is usually sparse — a handful of nonzero words in
    /// a vocabulary-wide wire — so the comparison touches only the masks'
    /// nonzero words. Once a step's mask spans more than
    /// `MASK_TRACK_MAX_NZ` nonzero words the session stops tracking and
    /// later updates answer [`MaskWireUpdate::Untracked`] without
    /// computing the step: the caller takes the direct `mask_for_wire_into`
    /// path for that step and the following ones. A direct step
    /// (`mask_for_wire_into`, `mask_advance_into`, `mask_for`,
    /// `mask_for_wire`) invalidates the comparison, so the next tracked
    /// step reports `Changed`.
    pub fn mask_for_wire_update(&mut self, prefix: &str) -> MaskWireUpdate {
        if !self.wire_tracking {
            self.wire_prev_valid = false;
            return MaskWireUpdate::Untracked;
        }
        self.fill_mask_words_tracked(prefix, None)
    }

    /// The incremental token step of [`SessionOracle::mask_for_wire_update`]
    /// (rs#1168, rs#1207): appends `token` to the session's own prefix,
    /// tracks the mask at the extended prefix and reports whether it
    /// differs from the previous tracked step's mask.
    pub fn mask_advance_wire_update(&mut self, token: &str) -> MaskWireUpdate {
        if !self.wire_tracking {
            self.wire_prev_valid = false;
            return MaskWireUpdate::Untracked;
        }
        let prev_len = self.last_text.len();
        let mut prefix = std::mem::take(&mut self.last_text);
        prefix.push_str(token);
        let update = self.fill_mask_words_tracked(&prefix, Some(prev_len));
        self.last_text = prefix;
        update
    }

    /// Write the wire of the latest tracked step (see
    /// [`SessionOracle::mask_for_wire_update`]) into `out`: the same
    /// little-endian word wire `mask_for_wire_into` produces. Returns the
    /// wire's full byte length; when `out` is shorter than that nothing is
    /// written.
    pub fn write_mask_wire(&self, out: &mut [u8]) -> usize {
        let bytes = self.trie.word_count * 4;
        if out.len() < bytes {
            return bytes;
        }
        out[..bytes].fill(0);
        for &idx in &self.wire_nz {
            let value = self.wire_words[idx as usize];
            let offset = idx as usize * 4;
            out[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }
        bytes
    }

    /// The tracked whole-prefix / advance step (rs#1207): compute the mask
    /// into `wire_words` (clearing only the previous mask's nonzero words
    /// and recording the new nonzero words), compare it with the previous
    /// tracked mask, and keep the new one as the baseline.
    fn fill_mask_words_tracked(
        &mut self,
        prefix: &str,
        append_prev: Option<usize>,
    ) -> MaskWireUpdate {
        let mut words = std::mem::take(&mut self.wire_words);
        let mut nz = std::mem::take(&mut self.wire_nz);
        for &idx in &nz {
            words[idx as usize] = 0;
        }
        nz.clear();
        {
            let mut sink = MaskWords {
                words: &mut words,
                nz: Some(&mut nz),
                marks: None,
            };
            let _ = self.fill_mask_words_step(prefix, &mut sink, append_prev);
        }
        self.wire_words = words;
        if nz.len() > MASK_TRACK_MAX_NZ {
            // Too dense to track: this step is still computed (the caller
            // writes it with `write_mask_wire`), and later tracked steps
            // answer `Untracked`.
            self.wire_tracking = false;
            self.wire_nz = nz;
            self.wire_prev.clear();
            self.wire_prev_valid = false;
            return MaskWireUpdate::Changed;
        }
        let mut changed = !self.wire_prev_valid;
        if !changed {
            if self.wire_prev.len() != nz.len() {
                changed = true;
            } else {
                self.wire_stamp = self.wire_stamp.wrapping_add(1);
                if self.wire_stamp == 0 {
                    self.wire_seen.fill(0);
                    self.wire_stamp = 1;
                }
                let stamp = self.wire_stamp;
                for &idx in &nz {
                    self.wire_seen[idx as usize] = stamp;
                }
                for &(idx, value) in &self.wire_prev {
                    let i = idx as usize;
                    if self.wire_seen[i] != stamp || self.wire_words[i] != value {
                        changed = true;
                        break;
                    }
                }
            }
        }
        self.wire_prev.clear();
        if self.wire_prev.capacity() < nz.len() {
            self.wire_prev.reserve(nz.len());
        }
        for &idx in &nz {
            let value = self.wire_words[idx as usize];
            self.wire_prev.push((idx, value));
        }
        self.wire_nz = nz;
        self.wire_prev_valid = true;
        if changed {
            MaskWireUpdate::Changed
        } else {
            MaskWireUpdate::Unchanged
        }
    }

    fn mask_for_wire_into_step(
        &mut self,
        prefix: &str,
        out: &mut [u8],
        append_prev: Option<usize>,
    ) -> usize {
        let word_count = self.trie.word_count;
        let bytes = word_count * 4;
        self.wire_prev_valid = false;
        // The caller's buffer IS the word store (rs#1079): zeroed once and
        // filled in place, with no copy-out. The same 4-byte-alignment
        // check keeps the cast sound; a shorter, unaligned or
        // big-endian buffer takes the scratch path below, byte-identical.
        #[cfg(target_endian = "little")]
        {
            if out.len() >= bytes && out.as_ptr() as usize % std::mem::align_of::<u32>() == 0 {
                out[..bytes].fill(0);
                // SAFETY: `out[..bytes]` is 4-byte-aligned (checked just
                // above) and live for `word_count` u32 words, and no other
                // reference to it is live while `words` is.
                let slice = unsafe {
                    std::slice::from_raw_parts_mut(out.as_mut_ptr().cast::<u32>(), word_count)
                };
                let mut words = MaskWords::untracked(slice);
                let _ = self.fill_mask_words_step(prefix, &mut words, append_prev);
                return bytes;
            }
        }
        let mut words = std::mem::take(&mut self.mask_scratch);
        words.clear();
        words.resize(word_count, 0);
        {
            let mut sink = MaskWords::untracked(&mut words);
            let _ = self.fill_mask_words_step(prefix, &mut sink, append_prev);
        }
        if out.len() >= bytes {
            #[cfg(target_endian = "little")]
            {
                // SAFETY: `words` is a live slice of `bytes` bytes; the cast
                // reinterprets each u32 as its native (wire-order) LE bytes
                // and `out` has room for all of them.
                let src = unsafe { std::slice::from_raw_parts(words.as_ptr().cast::<u8>(), bytes) };
                out[..bytes].copy_from_slice(src);
            }
            #[cfg(not(target_endian = "little"))]
            {
                for (dst, w) in out[..bytes].chunks_exact_mut(4).zip(&words) {
                    dst.copy_from_slice(&w.to_le_bytes());
                }
            }
        }
        self.mask_scratch = words;
        bytes
    }

    /// Fill `words` (zeroed to `self.trie.word_count` by the caller) with
    /// the per-step mask at `prefix` (the same wire semantics as
    /// `MaskEmitter::mask_for`: id-indexed bits over the largest id).
    fn fill_mask_words(&mut self, prefix: &str, words: &mut [u32]) {
        self.wire_prev_valid = false;
        let mut words = MaskWords::untracked(words);
        let _ = self.fill_mask_words_step(prefix, &mut words, None);
    }

    /// The forced-token mask fill (rs#1229): the plain step plus the mark
    /// log forced-token detection reads. `marks` must be empty; it is
    /// filled with the trie marks that produced the mask bits.
    fn fill_mask_words_marked(
        &mut self,
        prefix: &str,
        words: &mut [u32],
        marks: &mut Vec<MaskMark>,
        append_prev: Option<usize>,
    ) -> MaskStepOutcome {
        self.wire_prev_valid = false;
        let mut sink = MaskWords {
            words,
            nz: None,
            marks: Some(marks),
        };
        self.fill_mask_words_step(prefix, &mut sink, append_prev)
    }

    /// `append_prev`: `Some(prev_len)` on the incremental advance path
    /// (rs#1168) — `prefix` is the session's own prefix buffer already
    /// extended by the chosen token, `last_text` is held by the caller (it
    /// is empty here and stays so), and `prev_len` is the previous prefix's
    /// length for the frontier resume. `None` is the whole-prefix
    /// `mask_step` path.
    ///
    /// Returns the step outcome forced-token detection reads (rs#1229):
    /// whether the prefix parse accepted the whole prefix, aborted, and
    /// whether the session could step at all. The wire is unchanged by
    /// the mark log (`MaskWords::marks`); plain steps pass `None`.
    fn fill_mask_words_step(
        &mut self,
        prefix: &str,
        words: &mut MaskWords<'_>,
        append_prev: Option<usize>,
    ) -> MaskStepOutcome {
        let boundary = prefix.len();
        let root_atom = self.decoded.grammar.root as u16;
        let prev_len = append_prev.unwrap_or(self.last_text.len());

        // Reuse any cached prefix entries strictly below the common prefix
        // with the previous step, then parse `prefix` once to populate the
        // prefix cache and collect the active frontier at `boundary`.
        // An extending prefix: the previous step's boundary frontier
        // applies (rs#1079), and the LCP is the whole previous prefix.
        let (extends, lcp) = if append_prev.is_some() {
            // The incremental step appended the token to the session's own
            // prefix: it extends by construction, so neither the starts_with
            // scan nor the LCP scan runs (rs#1168).
            (true, prev_len)
        } else {
            let extends = boundary >= self.last_text.len()
                && prefix.as_bytes().starts_with(self.last_text.as_bytes());
            let lcp = if extends {
                self.last_text.len()
            } else {
                self.last_text
                    .as_bytes()
                    .iter()
                    .zip(prefix.as_bytes())
                    .take_while(|(a, b)| a == b)
                    .count()
                    .min(boundary)
                    .min(self.last_text.len())
            };
            (extends, lcp)
        };
        if lcp >= self.retained_below {
            // Every cached entry ends below `retained_below` and no
            // root-at-start entry survives retention: the prune would
            // drop nothing, so only the tail boundary resets.
            self.cache_mut().seal_tail();
        } else {
            // A divergent/rewound prefix: a retained definitive
            // failure's dependency frontier is the old boundary, so
            // none can be trusted below a smaller LCP.
            if self.resume_structural {
                self.cache_mut().retain(|entry| entry.success);
            }
            self.cache_mut().prune_before(lcp, root_atom, true);
            self.retained_below = lcp;
        }
        if !self.resume_structural {
            self.parser.session_arena().reset();
        }
        // The append path's cheap retention (rs#1168): remember where this
        // step's delta parse leaves the cache so its provisional entries can
        // be dropped afterwards without re-scanning the retained prefix set
        // (that scan is O(prefix) and would make the advance step grow with
        // the prefix).
        let step_mark = if append_prev.is_some() {
            Some(self.cache_ref().rollback_mark())
        } else {
            None
        };
        // Reset the persistent parser's per-parse state and install the
        // step's probe state: the memoized partial resume keeps the
        // prefix's successes below the boundary (a success whose
        // derivation observed EOF is stale for a longer probe input, so
        // it is not cached), and a pure-combinator grammar keeps a
        // failure whose derivation never consulted the input end — the
        // bytes before the end decide it (rs#972, rs#988).
        self.begin_step(
            boundary,
            true,
            self.resume_structural,
            self.leaf_certificate,
        );
        let (prefix_ok, prefix_aborted) = if self.state_ok {
            let res: Result<(), crate::portable::ParseError> = if self.machine_eligible {
                // The boundary-frontier resume (rs#1079): the explicit
                // stack picks up the previous step's state at the old
                // boundary and derives only the delta. A diverging prefix
                // — or a frontier held for another prefix — starts cold.
                let resume = extends && self.frontier.is_resumable(prev_len);
                if resume {
                    self.machine_resumes += 1;
                }
                let frontier = &mut self.frontier;
                self.parser.with_step_input(prefix, |parser| {
                    parser.parse_mask_frontier(frontier, resume)
                })
            } else {
                self.frontier.clear();
                self.parser
                    .with_step_input(prefix, |parser| parser.parse().map(|_| ()))
            };
            (
                res.is_ok(),
                res.as_ref()
                    .is_err_and(crate::portable::ParseError::is_abort),
            )
        } else {
            self.frontier.clear();
            // The per-step construction's failed state install: a fresh
            // probe state at (boundary, false) rides to the next step.
            self.begin_step(boundary, false, false, false);
            (false, true)
        };
        // Copy out the prefix parse's probe observations (the probe box
        // stays in the parser for the walk's probes).
        let (prefix_frontier_all, prefix_frontier_ascii) = {
            let probe = self.parser.session_probe();
            (probe.frontier_all, probe.frontier_ascii)
        };
        let (prefix_complete_unknown, prefix_complete_ascii, prefix_complete_non_ascii_all) = {
            let probe = self.parser.session_probe();
            (
                probe.complete_unknown,
                probe.complete_ascii,
                probe.complete_non_ascii_all,
            )
        };
        // The prefix-parse verdict the update re-validation reads
        // (rs#1231): whether the parse accepted the prefix, aborted, and
        // whether its EOF observations admit any continuation.
        self.last_prefix_ok = prefix_ok;
        self.last_prefix_aborted = prefix_aborted;
        self.last_prefix_continuable = prefix_frontier_all
            || prefix_frontier_ascii != [0, 0]
            || prefix_complete_unknown
            || prefix_complete_ascii != [0, 0]
            || prefix_complete_non_ascii_all;
        if append_prev.is_none() {
            self.last_text.clear();
            self.last_text.push_str(prefix);
        }

        if !self.state_ok {
            return MaskStepOutcome {
                prefix_ok: false,
                prefix_aborted: true,
                state_ok: false,
            };
        }

        // Keep live successes strictly below `boundary`: every
        // candidate probe agrees with `prefix` there. In the memoized
        // partial resume the arena stays alive, so pool-backed
        // structural entries are retained too (marked arena-persistent)
        // and a probe replays the prefix skeleton from the memo.
        if self.resume_structural {
            if let Some(mark) = step_mark {
                // The incremental advance (rs#1168): the earlier steps'
                // retained successes are already in the cache; this step's
                // delta parse starts at the previous boundary and only its
                // provisional entries (reaching the new boundary) must go.
                // Rolling the delta tail back is O(delta); a cache that
                // could not roll back (recycled or resized during the
                // parse) takes the full retain, byte-identical either way.
                if !self.cache_mut().rollback_tail(mark) {
                    self.retain_prefix_successes(boundary, root_atom);
                }
            } else {
                self.retain_prefix_successes(boundary, root_atom);
            }
        } else {
            let cache = self.cache_mut();
            cache.retain_snapshot_adopt(
                |entry| {
                    entry.success
                        && (entry.end_pos as usize) < boundary
                        && matches!(
                            entry.to_node(),
                            crate::portable::ast::AstNode::InputRef { .. }
                                | crate::portable::ast::AstNode::Nil
                        )
                },
                |node| node.clone(),
            );
            cache.prune_before(boundary, root_atom, true);
            self.retained_below = boundary;
        }
        let base_mark = self.cache_ref().rollback_mark();
        let arena_cp = self.parser.session_arena().checkpoint();

        if prefix_ok {
            self.trie.mark_exact(0, words);
        }

        let filter = if prefix_ok || prefix_aborted || prefix_frontier_all {
            RootFilter::All
        } else {
            RootFilter::Ascii(prefix_frontier_ascii)
        };

        // The completion certificate (rs#982, rs#1241): the prefix
        // parse's observed single-byte continuation set — the ASCII
        // bitmap (a terminal completes, or the string-scan kernel
        // consumes the byte) and the all-non-ASCII flag — decides every
        // leaf probe at the root's children without a probe parse.
        let cert =
            if self.leaf_certificate && !prefix_ok && !prefix_aborted && !prefix_complete_unknown {
                Some((prefix_complete_ascii, prefix_complete_non_ascii_all))
            } else {
                None
            };

        // The probe scratch is seeded lazily by the walk's first probe
        // (rs#1168): a step whose probes the certificate resolves never
        // copies the prefix into it.
        let mut seeded = false;
        // The root's children by the frontier filter (rs#1079): the
        // byte-indexed lookup visits exactly the children the old
        // every-child loop kept, in the filter's own terms — the ASCII
        // set's reachable children, or every child under `All`. A
        // string-interior EOF keeps the frontier `All` (rs#1241: the
        // open string admits interior characters, the closing quote and
        // the escape byte — the kernel's `early_live` certifies the
        // live candidates on the walk itself).
        match filter {
            RootFilter::Ascii(mask) => {
                for (word, &word_bits) in mask.iter().enumerate() {
                    let mut bits = word_bits;
                    while bits != 0 {
                        let b = (word * 64 + bits.trailing_zeros() as usize) as u8;
                        bits &= bits - 1;
                        let child = self.root_index.ascii_child[b as usize];
                        if child == u32::MAX {
                            continue;
                        }
                        let pos = self.root_index.ascii_child_pos[b as usize] as usize;
                        if self.root_seen[pos >> 6] & (1u64 << (pos & 63)) == 0 {
                            self.root_seen[pos >> 6] |= 1u64 << (pos & 63);
                            self.walk_trie_node(
                                prefix,
                                true,
                                &mut seeded,
                                child as usize,
                                boundary,
                                base_mark,
                                arena_cp,
                                words,
                                cert,
                            );
                        }
                    }
                }
                self.root_seen.fill(0);
            }
            RootFilter::All => {
                let cs = self.trie.nodes[0].child_start as usize;
                let ce = self.trie.nodes[0].child_end as usize;
                for idx in cs..ce {
                    let child = self.trie.children[idx] as usize;
                    self.walk_trie_node(
                        prefix,
                        true,
                        &mut seeded,
                        child,
                        boundary,
                        base_mark,
                        arena_cp,
                        words,
                        cert,
                    );
                }
            }
        }
        MaskStepOutcome {
            prefix_ok,
            prefix_aborted,
            state_ok: true,
        }
    }

    /// Open a session from the wire forms the C ABI and the compiled
    /// bindings share: the artifact JSON, an optional entry name (`None`
    /// selects the artifact's default entry — else its first entry), and an
    /// optional vocabulary wire (`[{"id": u64, "text": str}, ...]`; `None`
    /// derives the vocabulary from the artifact's terminals, ids 1..n in
    /// sorted terminal order). The one open path behind
    /// `parsanol_mask_open` and the native Python session.
    pub fn open_wire(
        artifact_json: &str,
        entry: Option<&str>,
        vocab_json: Option<&str>,
    ) -> Result<Self, String> {
        let artifact = PargArtifact::from_json(artifact_json).map_err(|e| e.to_string())?;
        let entry = resolve_session_entry(&artifact, entry)?;
        let vocab = match vocab_json {
            Some(text) => parse_token_wire(text)?,
            None => artifact
                .terminal_vocabulary()
                .into_iter()
                .enumerate()
                .map(|(index, text)| Token {
                    id: (index + 1) as u64,
                    text,
                })
                .collect(),
        };
        SessionOracle::new(artifact, &entry, vocab).map_err(|e| e.to_string())
    }

    /// Open a session from the artifact JSON text, an optional entry name
    /// and an already-decoded vocabulary (rs#1206): the compiled bindings
    /// take the vocabulary as the tokenizer's own (id, text) list, so the
    /// wire form's JSON encode and decode never run. Artifact decoding,
    /// entry resolution and every error string are [`Self::open_wire`]'s.
    pub fn open_with_vocab(
        artifact_json: &str,
        entry: Option<&str>,
        vocab: Vec<Token>,
    ) -> Result<Self, String> {
        let artifact = PargArtifact::from_json(artifact_json).map_err(|e| e.to_string())?;
        let entry = resolve_session_entry(&artifact, entry)?;
        SessionOracle::new(artifact, &entry, vocab).map_err(|e| e.to_string())
    }

    /// Re-target the live session to a new artifact entry over the
    /// session's committed prefix (rs#1231): the runtime grammar-evolution
    /// door an agentic tool-schema change takes mid-generation.
    ///
    /// The committed prefix is the text the session last stepped
    /// (`mask_for*` / `mask_advance*`). The new entry is decoded with the
    /// session's retained vocabulary; the committed prefix is then
    /// re-validated against the new grammar and the session is primed at
    /// it exactly as a fresh session on the new grammar stepped at that
    /// prefix (`Self::new` + `mask_for_wire_into(prefix)`): the next mask
    /// is byte-identical to that fresh replay, and a following advance
    /// continues from the same state.
    ///
    /// A committed prefix the new grammar does not accept — one no
    /// continuation of which parses under the new grammar — is refused
    /// with [`SessionUpdateError::PrefixRejected`], naming the byte
    /// position of the new grammar's failure. Every refusal is
    /// transactional: the session stays on its old grammar, unchanged.
    pub fn update(
        &mut self,
        artifact: PargArtifact,
        entry: &str,
    ) -> Result<(), SessionUpdateError> {
        let candidate = Self::with_vocab_store(artifact, entry, std::sync::Arc::clone(&self.vocab))
            .map_err(|error| SessionUpdateError::Open(error.to_string()))?;
        self.adopt_update(candidate).map(|_| ())
    }

    /// [`Self::update`] from the artifact JSON text and an optional entry
    /// name (`None` = the artifact's default — else first — entry): the
    /// update path the C ABI and the compiled bindings share.
    pub fn update_wire(
        &mut self,
        artifact_json: &str,
        entry: Option<&str>,
    ) -> Result<(), SessionUpdateError> {
        let candidate =
            Self::open_update_candidate(artifact_json, entry, std::sync::Arc::clone(&self.vocab))?;
        self.adopt_update(candidate).map(|_| ())
    }

    /// [`Self::update_wire`] that also writes the next-step mask at the
    /// committed prefix into `out` in the same call (the first-seen
    /// update: re-target plus the next mask). Returns the wire's byte
    /// length. An update never changes the wire length (the session's
    /// vocabulary is fixed), so a buffer as long as [`Self::wire_len`]
    /// always fits; when `out` is shorter nothing is written and the
    /// session is NOT updated, and the call reports the needed length so
    /// the caller retries (as `mask_advance_into`). On a refusal `out` is
    /// not written either.
    pub fn update_wire_into(
        &mut self,
        artifact_json: &str,
        entry: Option<&str>,
        out: &mut [u8],
    ) -> Result<usize, SessionUpdateError> {
        let needed = self.wire_len();
        if out.len() < needed {
            return Ok(needed);
        }
        let candidate =
            Self::open_update_candidate(artifact_json, entry, std::sync::Arc::clone(&self.vocab))?;
        let mask = self.adopt_update(candidate)?;
        out[..needed].copy_from_slice(&mask);
        Ok(needed)
    }

    /// Build a session on the new artifact entry sharing this session's
    /// retained vocabulary, or the open failure.
    fn open_update_candidate(
        artifact_json: &str,
        entry: Option<&str>,
        vocab: std::sync::Arc<VocabStore>,
    ) -> Result<Self, SessionUpdateError> {
        let artifact = PargArtifact::from_json(artifact_json)
            .map_err(|error| SessionUpdateError::Open(error.to_string()))?;
        let entry = resolve_session_entry(&artifact, entry).map_err(SessionUpdateError::Open)?;
        Self::with_vocab_store(artifact, &entry, vocab)
            .map_err(|error| SessionUpdateError::Open(error.to_string()))
    }

    /// Validate `candidate` against this session's committed prefix,
    /// compute its mask at that prefix and make it the session. Returns
    /// the mask (the wire at the committed prefix) on success. On any
    /// refusal `self` is left untouched and `candidate` is dropped.
    fn adopt_update(&mut self, mut candidate: Self) -> Result<Vec<u8>, SessionUpdateError> {
        let mut mask = vec![0u8; candidate.wire_len()];
        let (prefix_ok, prefix_aborted, continuable) = {
            let prefix = self.last_text.as_str();
            let written = candidate.mask_for_wire_into(prefix, &mut mask);
            debug_assert_eq!(written, mask.len());
            debug_assert_eq!(candidate.last_text, prefix);
            (
                candidate.last_prefix_ok,
                candidate.last_prefix_aborted,
                candidate.last_prefix_continuable,
            )
        };
        if !candidate.state_ok || prefix_aborted {
            return Err(SessionUpdateError::PrefixAborted);
        }
        // A prefix the new grammar accepts outright, one whose EOF
        // observations admit a continuation, or one at which some
        // vocabulary token is allowed is a viable prefix; anything else
        // is a rejection, named by the new grammar's failure offset.
        let viable = prefix_ok || continuable || mask.iter().any(|&byte| byte != 0);
        if !viable {
            let prefix_len = self.last_text.len();
            let position =
                update_rejection_position(&candidate.artifact, &candidate.entry, &self.last_text)
                    .map_or(prefix_len, |offset| offset.min(prefix_len));
            return Err(SessionUpdateError::PrefixRejected {
                position,
                prefix_len,
            });
        }
        *self = candidate;
        Ok(mask)
    }

    /// The mask wire's byte length for this session's vocabulary (one
    /// u32 word per 32 token ids up to the largest id).
    pub fn wire_len(&self) -> usize {
        self.trie.word_count * 4
    }

    /// Whether the session's current prefix parses completely (rs#1237):
    /// the grammar's accepting state at the prefix of the session's
    /// latest step (`mask_for`, `mask_for_wire*`, `mask_advance_into`,
    /// `mask_advance_forced_into`, or [`Self::extends`]'s text). The
    /// step's own prefix parse already produced this verdict, so the
    /// query runs no parse and adds no per-step cost — the stop-token
    /// policy reads it instead of re-parsing the prefix. A freshly
    /// opened session (no step yet) reports `false`.
    pub fn prefix_accepting(&self) -> bool {
        self.last_prefix_ok
    }

    /// Diagnostic (rs#1229): the number of mask builds the forced steps
    /// (`mask_advance_forced_into`) have run on this session — one per
    /// forced state, one for the state a run ends at, and one for a
    /// rewind refill (a truncated run or a forced prefix that stops
    /// matching a vocabulary token). Each build is an ordinary mask build
    /// at a state the decoder would have masked anyway; the plain steps
    /// (`mask_for_wire_into`, `mask_advance_into`) do not count.
    pub fn forced_fills(&self) -> u64 {
        self.forced_fills
    }

    /// The artifact this oracle owns (checksum-provenance access for
    /// the handle).
    pub fn artifact(&self) -> &PargArtifact {
        &self.artifact
    }

    /// The entry name.
    pub fn entry(&self) -> &str {
        &self.entry
    }
}

/// The byte offset of the new grammar's deepest failure on the committed
/// prefix (rs#1231): the position [`SessionOracle::update`] names when it
/// refuses a prefix. Read from the artifact parse's failure wire (the
/// walker's diagnostic surface — the session's own probe parse tracks no
/// failure position); `None` when the parse reports no failure wire (the
/// caller then falls back to the prefix length).
fn update_rejection_position(artifact: &PargArtifact, entry: &str, prefix: &str) -> Option<usize> {
    match artifact.parse_shape(entry, prefix) {
        Err(crate::PargError::ParseWire { offset, .. }) => Some(offset),
        _ => None,
    }
}

/// The entry a session opens: the named entry (refused when the artifact
/// has none of that name) or the artifact's default — else its first.
fn resolve_session_entry(artifact: &PargArtifact, entry: Option<&str>) -> Result<String, String> {
    match entry {
        Some(name) => {
            if !artifact.entry_names().contains(&name) {
                return Err(format!("unknown entry {name:?}"));
            }
            Ok(name.to_string())
        }
        None => Ok(artifact
            .default_entry()
            .or_else(|| artifact.entry_names().first().copied())
            .ok_or_else(|| "envelope has no entries".to_string())?
            .to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The persistent parser's internal arena borrow must not change the
    /// public oracle's auto traits (semver: `SessionOracle` stayed
    /// `Send + Sync + UnwindSafe + RefUnwindSafe`).
    #[test]
    fn session_oracle_keeps_its_auto_traits() {
        fn assert_auto<T: Send + Sync + std::panic::UnwindSafe + std::panic::RefUnwindSafe>() {}
        assert_auto::<SessionOracle>();
    }

    /// Concurrency parity pin (rs#1230): independent `SessionOracle`
    /// sessions stepped on separate threads are byte-identical to one
    /// serial session over the same trajectory, and sessions opened
    /// concurrently through the binding's `open_with_vocab` path agree
    /// wire-for-wire (no shared mutable session state across sessions;
    /// the mask wire is unchanged).
    #[test]
    fn concurrent_sessions_match_the_serial_wire() {
        let raw = include_str!("../../benchmarks/published/json-artifact.json");
        let artifact = PargArtifact::from_json(raw).expect("the bench artifact loads");
        let entry = artifact.default_entry().unwrap_or("main").to_string();
        let vocab = bench_vocab(512);
        let traj: Vec<String> = BENCH_DOC.chars().take(16).map(String::from).collect();

        // The serial reference: the root wire, then one advance per token.
        let mut reference =
            SessionOracle::new(artifact.clone(), &entry, vocab.clone()).expect("opens");
        let wire_len = reference.wire_len();
        let mut out = vec![0u8; wire_len];
        assert_eq!(reference.mask_for_wire_into("", &mut out), wire_len);
        let mut expected = vec![out.clone()];
        for token in &traj {
            assert_eq!(reference.mask_advance_into(token, &mut out), wire_len);
            expected.push(out.clone());
        }

        // Eight threads: even workers open their session from a shared
        // artifact clone (`SessionOracle::new`); odd workers open from
        // the artifact JSON text (`open_with_vocab`, the compiled
        // bindings' `mask_open` path). Every wire must match the serial
        // reference at every step.
        let expected_ref: &[Vec<u8>] = &expected;
        std::thread::scope(|scope| {
            let handles: Vec<_> = (0..8)
                .map(|worker| {
                    let artifact = artifact.clone();
                    let entry = entry.clone();
                    let vocab = vocab.clone();
                    let traj = traj.clone();
                    let expected: &[Vec<u8>] = expected_ref;
                    scope.spawn(move || {
                        let mut session = if worker % 2 == 0 {
                            SessionOracle::new(artifact, &entry, vocab).expect("opens")
                        } else {
                            SessionOracle::open_with_vocab(raw, Some(entry.as_str()), vocab)
                                .expect("opens from the wire")
                        };
                        let mut out = vec![0u8; session.wire_len()];
                        assert_eq!(session.mask_for_wire_into("", &mut out), out.len());
                        assert_eq!(out, expected[0], "worker {worker}: root wire");
                        for (step, token) in traj.iter().enumerate() {
                            assert_eq!(
                                session.mask_advance_into(token, &mut out),
                                out.len(),
                                "worker {worker}: step {step} wire length"
                            );
                            assert_eq!(
                                out,
                                expected[step + 1],
                                "worker {worker}: step {step} wire"
                            );
                        }
                    })
                })
                .collect();
            for handle in handles {
                handle.join().expect("worker joins");
            }
        });
    }

    /// The official constrained-decoding benchmark's vocabulary shape
    /// (`benchmarks/published/constrained_decode_bench.py::build_vocab`): all
    /// 256 one-character tokens plus distinct `zzNNNNNN` fillers up to
    /// `size`. The fillers are json-inert — they exist to give the mask
    /// its real width.
    fn bench_vocab(size: usize) -> Vec<Token> {
        let mut vocab: Vec<Token> = Vec::new();
        for b in 0..256u32 {
            vocab.push(Token {
                id: b as u64,
                text: char::from_u32(b).unwrap().to_string(),
            });
        }
        let mut i = 0usize;
        while vocab.len() < size {
            vocab.push(Token {
                id: vocab.len() as u64,
                text: format!("zz{i:06}"),
            });
            i += 1;
        }
        vocab
    }

    /// The benchmark's fixed valid-JSON byte trajectory.
    const BENCH_DOC: &str = r#"{"key": 1, "value": [10, 20, 30], "alpha": {"id": 7, "deep": [true, null]}, "beta": "text"}"#;

    /// The per-step mask cost over the official trajectory (rs#1079):
    /// `PARG1079_VOCAB` (default 32768), `PARG1079_STEPS` (default 28),
    /// `PARG1079_PASSES` (default 7) drive it. Reports the per-leg and
    /// overall medians; every step's mask must allow something.
    #[test]
    #[ignore = "perf probe (rs#1079): the per-step mask medians"]
    fn perf_mask_step_medians() {
        let raw = include_str!("../../benchmarks/published/json-artifact.json");
        let artifact = PargArtifact::from_json(raw).expect("the bench artifact loads");
        let env_num = |name: &str, default: usize| -> usize {
            std::env::var(name)
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(default)
        };
        let (vocab_size, steps, passes) = (
            env_num("PARG1079_VOCAB", 32768),
            env_num("PARG1079_STEPS", 28),
            env_num("PARG1079_PASSES", 7),
        );
        let vocab = bench_vocab(vocab_size);
        let mut session = SessionOracle::new(artifact, "main", vocab).expect("session opens");
        let traj: Vec<char> = BENCH_DOC.chars().take(steps).collect();

        // Warm the session: the first step pays the cold regex compiles.
        let mut warm = String::new();
        for ch in &traj {
            let _ = session.mask_for_wire(&warm);
            warm.push(*ch);
        }

        let med = |v: &mut [u64]| -> u64 {
            v.sort_unstable();
            v[v.len() / 2]
        };
        let mut legs: Vec<u64> = Vec::with_capacity(passes);
        let mut all: Vec<u64> = Vec::with_capacity(passes * traj.len());
        for _ in 0..passes {
            let mut prefix = String::new();
            let mut samples: Vec<u64> = Vec::with_capacity(traj.len());
            for ch in &traj {
                let t0 = std::time::Instant::now();
                let out = session.mask_for_wire(&prefix);
                samples.push(t0.elapsed().as_nanos() as u64);
                assert!(
                    out.iter().any(|&b| b != 0),
                    "the mask allows nothing at {prefix:?}"
                );
                prefix.push(*ch);
            }
            all.extend_from_slice(&samples);
            legs.push(med(&mut samples));
        }
        println!(
            "vocab {vocab_size} steps {steps} passes {passes}: leg medians (ns) {legs:?} -> overall median {} ns",
            med(&mut all)
        );
    }

    /// Concurrent mask-session scaling (rs#1230, SOTA-2028/6-4): N
    /// independent `SessionOracle` sessions stepped by W worker threads.
    /// Each worker owns a disjoint round-robin slice of the sessions and
    /// steps each one through the official trajectory: a whole-prefix
    /// `mask_for_wire_into("")` rewind, then `mask_advance_into` per
    /// token. `PARG1230_VOCAB` (default 32768), `PARG1230_THREADS`
    /// (default 1), `PARG1230_SESSIONS` (default 8), `PARG1230_PASSES`
    /// (default 4), `PARG1230_STEPS` (default 28). Prints one JSON line:
    /// wall seconds, advance/rewind calls, masks/s, and the advance and
    /// rewind per-step latency (ns) min/median/p90/p99/max. One
    /// configuration per process; pair it with `/usr/bin/time -l` for
    /// process CPU time.
    #[test]
    #[ignore = "perf probe (rs#1230): concurrent mask-session scaling"]
    fn perf_mask_concurrency() {
        use std::sync::Barrier;
        use std::time::Instant;

        let raw = include_str!("../../benchmarks/published/json-artifact.json");
        let env_num = |name: &str, default: usize| -> usize {
            std::env::var(name)
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(default)
        };
        let (vocab_size, threads, sessions_n, passes, steps) = (
            env_num("PARG1230_VOCAB", 32768),
            env_num("PARG1230_THREADS", 1).max(1),
            env_num("PARG1230_SESSIONS", 8).max(1),
            env_num("PARG1230_PASSES", 4).max(1),
            env_num("PARG1230_STEPS", 28).min(BENCH_DOC.len()),
        );
        assert!(
            sessions_n >= threads,
            "at least one session per worker thread"
        );
        let artifact = PargArtifact::from_json(raw).expect("the bench artifact loads");
        let vocab = bench_vocab(vocab_size);
        let tokens: Vec<String> = BENCH_DOC
            .as_bytes()
            .iter()
            .take(steps)
            .map(|&b| (b as char).to_string())
            .collect();

        let barrier = Barrier::new(threads + 1);
        let token_slice: &[String] = &tokens;
        let (wall_ns, results) = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..threads)
                .map(|worker| {
                    let barrier = &barrier;
                    let artifact = artifact.clone();
                    let vocab = vocab.clone();
                    let tokens: &[String] = token_slice;
                    scope.spawn(move || {
                        // Each worker opens its own round-robin slice of
                        // the sessions (in parallel across the workers:
                        // a 128k session is a ~25 ms compile on a quiet
                        // host), then warms them.
                        let mut mine: Vec<SessionOracle> = (worker..sessions_n)
                            .step_by(threads)
                            .map(|_| {
                                SessionOracle::new(artifact.clone(), "main", vocab.clone())
                                    .expect("session opens")
                            })
                            .collect();
                        let wire_len = mine[0].wire_len();
                        let mut out = vec![0u8; wire_len];
                        // Warm: one full pass per session on this thread
                        // (thread-local regex/scan caches, frontier state).
                        for session in &mut mine {
                            let _ = session.mask_for_wire_into("", &mut out);
                            for token in tokens {
                                let _ = session.mask_advance_into(token.as_str(), &mut out);
                            }
                        }
                        barrier.wait();
                        // The wall is the span from the earliest
                        // participant's post-barrier timestamp to the
                        // latest finish (a main-thread-only start can
                        // be late when the main thread is descheduled
                        // right after the release).
                        let worker_start = Instant::now();
                        let mut advance_ns: Vec<u64> =
                            Vec::with_capacity(passes * mine.len() * tokens.len());
                        let mut rewind_ns: Vec<u64> = Vec::with_capacity(passes * mine.len());
                        let mut advances = 0u64;
                        let mut rewinds = 0u64;
                        for _ in 0..passes {
                            for session in &mut mine {
                                let t0 = Instant::now();
                                let n = session.mask_for_wire_into("", &mut out);
                                let rewind_elapsed = t0.elapsed().as_nanos() as u64;
                                assert_eq!(n, wire_len);
                                // Positive content assertion (outside the
                                // sample): the mask allows something. The
                                // scan stops at the first nonzero byte, a
                                // few bytes in for the token ids the root
                                // allows.
                                assert!(
                                    out.iter().any(|&b| b != 0),
                                    "the root mask allows nothing"
                                );
                                rewind_ns.push(rewind_elapsed);
                                rewinds += 1;
                                for token in tokens {
                                    let t0 = Instant::now();
                                    let n = session.mask_advance_into(token.as_str(), &mut out);
                                    let elapsed = t0.elapsed().as_nanos() as u64;
                                    assert_eq!(n, wire_len);
                                    assert!(
                                        out.iter().any(|&b| b != 0),
                                        "the mask after a trajectory token allows nothing"
                                    );
                                    advance_ns.push(elapsed);
                                    advances += 1;
                                }
                            }
                        }
                        let worker_end = Instant::now();
                        (
                            worker_start,
                            worker_end,
                            advance_ns,
                            rewind_ns,
                            advances,
                            rewinds,
                        )
                    })
                })
                .collect();
            barrier.wait();
            let release = Instant::now();
            let mut results = Vec::with_capacity(threads);
            for handle in handles {
                results.push(handle.join().expect("worker joins"));
            }
            let start = results
                .iter()
                .map(|result| result.0)
                .chain(std::iter::once(release))
                .min()
                .expect("at least one participant");
            let end = results
                .iter()
                .map(|result| result.1)
                .max()
                .expect("at least one worker");
            (
                end.saturating_duration_since(start).as_nanos() as u64,
                results,
            )
        });

        let mut advance: Vec<u64> = Vec::new();
        let mut rewind: Vec<u64> = Vec::new();
        let (mut advances, mut rewinds) = (0u64, 0u64);
        for (_start, _end, a_samples, r_samples, a, r) in results {
            advance.extend_from_slice(&a_samples);
            rewind.extend_from_slice(&r_samples);
            advances += a;
            rewinds += r;
        }
        advance.sort_unstable();
        rewind.sort_unstable();
        let pick = |samples: &[u64], q: usize, n: usize| -> u64 {
            samples[(samples.len() * q / n).min(samples.len() - 1)]
        };
        let masks_per_s = (advances + rewinds) as f64 / (wall_ns as f64 / 1e9);
        println!(
            "{{\"vocab\":{vocab_size},\"threads\":{threads},\"sessions\":{sessions_n},\
             \"passes\":{passes},\"steps\":{steps},\"wall_ms\":{:.3},\
             \"advance_calls\":{advances},\"rewind_calls\":{rewinds},\
             \"masks_per_s\":{:.0},\"advance_ns\":{{\"min\":{},\"median\":{},\
             \"p90\":{},\"p99\":{},\"max\":{}}},\"rewind_ns\":{{\"min\":{},\
             \"median\":{},\"p90\":{},\"p99\":{},\"max\":{}}}}}",
            wall_ns as f64 / 1e6,
            masks_per_s,
            advance[0],
            pick(&advance, 1, 2),
            pick(&advance, 9, 10),
            pick(&advance, 99, 100),
            advance[advance.len() - 1],
            rewind[0],
            pick(&rewind, 1, 2),
            pick(&rewind, 9, 10),
            pick(&rewind, 99, 100),
            rewind[rewind.len() - 1],
        );
    }

    /// Concurrent session-open scaling (rs#1230, SOTA-2028/6-4): W worker
    /// threads each open `PARG1230_OPENS` (default 4) sessions.
    /// `PARG1230_MODE` selects the path: `binding` (default) parses the
    /// artifact JSON per open — `open_with_vocab`, the compiled
    /// bindings' `mask_open`; `shared` clones one pre-decoded
    /// `PargArtifact` — `SessionOracle::new`, the Rust API.
    /// `PARG1230_VOCAB` (default 32768), `PARG1230_THREADS` (default 1).
    /// Prints one JSON line: wall seconds, opens, opens/s and the
    /// per-thread per-open latency (ms).
    #[test]
    #[ignore = "perf probe (rs#1230): concurrent session open rate"]
    fn perf_mask_open_concurrency() {
        use std::sync::Barrier;
        use std::time::Instant;

        let raw = include_str!("../../benchmarks/published/json-artifact.json");
        let env_num = |name: &str, default: usize| -> usize {
            std::env::var(name)
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(default)
        };
        let (vocab_size, threads, opens) = (
            env_num("PARG1230_VOCAB", 32768),
            env_num("PARG1230_THREADS", 1).max(1),
            env_num("PARG1230_OPENS", 4).max(1),
        );
        let mode = std::env::var("PARG1230_MODE").unwrap_or_else(|_| "binding".to_string());
        let shared = match mode.as_str() {
            "binding" => false,
            "shared" => true,
            other => panic!("unknown PARG1230_MODE {other:?} (binding | shared)"),
        };
        // The shared artifact is decoded once before the timer (the warm
        // grammar a server holds); the binding path re-parses the JSON
        // text on every open, as `parsanol_mask_open` does.
        let artifact = PargArtifact::from_json(raw).expect("the bench artifact loads");
        if shared {
            let _ = artifact.decoded_entry("main").expect("entry decodes");
        }
        let vocab = bench_vocab(vocab_size);

        let barrier = Barrier::new(threads + 1);
        let (wall_ns, opens_done) = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..threads)
                .map(|_| {
                    let barrier = &barrier;
                    let artifact = &artifact;
                    let vocab = &vocab;
                    scope.spawn(move || {
                        // Warm one open per thread (thread-local caches).
                        let warm = if shared {
                            SessionOracle::new(artifact.clone(), "main", vocab.clone())
                                .map_err(|e| e.to_string())
                        } else {
                            SessionOracle::open_with_vocab(raw, Some("main"), vocab.clone())
                        };
                        drop(warm.expect("warm open"));
                        barrier.wait();
                        let worker_start = Instant::now();
                        let mut done = 0u64;
                        for _ in 0..opens {
                            let session = if shared {
                                SessionOracle::new(artifact.clone(), "main", vocab.clone())
                                    .map_err(|e| e.to_string())
                            } else {
                                SessionOracle::open_with_vocab(raw, Some("main"), vocab.clone())
                            };
                            session.expect("session opens");
                            done += 1;
                        }
                        (worker_start, Instant::now(), done)
                    })
                })
                .collect();
            barrier.wait();
            let release = Instant::now();
            let mut results = Vec::with_capacity(threads);
            for handle in handles {
                results.push(handle.join().expect("worker joins"));
            }
            let start = results
                .iter()
                .map(|result| result.0)
                .chain(std::iter::once(release))
                .min()
                .expect("at least one participant");
            let end = results
                .iter()
                .map(|result| result.1)
                .max()
                .expect("at least one worker");
            let done: u64 = results.iter().map(|result| result.2).sum();
            (end.saturating_duration_since(start).as_nanos() as u64, done)
        });

        let opens_per_s = opens_done as f64 / (wall_ns as f64 / 1e9);
        let per_open_ms = wall_ns as f64 / 1e6 / opens as f64;
        println!(
            "{{\"mode\":\"{mode}\",\"vocab\":{vocab_size},\"threads\":{threads},\
             \"opens_per_thread\":{opens},\"opens\":{opens_done},\"wall_ms\":{:.3},\
             \"opens_per_s\":{:.1},\"per_open_ms\":{:.2}}}",
            wall_ns as f64 / 1e6,
            opens_per_s,
            per_open_ms,
        );
    }

    /// Differential pin (rs#1079): the root's byte-indexed child lookup
    /// must keep the wire byte-identical to the stateless oracle on the
    /// vocabulary shape the benchmark drives — all 256 single-character
    /// tokens (so several root children are multi-byte CLASS edges and the
    /// ASCII walk reaches one child through several bytes) plus wide
    /// fillers — across branching, a mid-document rewind, escape and
    /// non-ASCII tokens, and the benchmark's own byte trajectory.
    #[test]
    fn the_root_indexed_walk_matches_the_stateless_wire() {
        let raw = include_str!("../../benchmarks/published/json-artifact.json");
        let artifact = PargArtifact::from_json(raw).expect("the bench artifact loads");
        let entry = artifact.default_entry().unwrap_or("main").to_string();

        // The benchmark shape, scaled to a size the stateless oracle can
        // afford, plus the escape/non-ASCII probes.
        let mut vocab = bench_vocab(280);
        let extras = [
            "\\\"",
            "\\u0041\"",
            "\u{00e9}\"",
            "\u{4e2d}\"",
            "\u{1F600}\"",
            "ey\": 1",
            "true",
            "false",
            "null",
            "12.34e+5",
            "-0",
        ];
        for (i, text) in extras.iter().enumerate() {
            vocab.push(Token {
                id: 100_000 + i as u64 * 7,
                text: (*text).to_string(),
            });
        }

        let prefixes = [
            "",
            "{",
            "{\"",
            "{\"key\"",
            "{\"key\":",
            "{\"key\": ",
            "{\"key\": 1",
            "{\"key\": 1,",
            // branching: the same document opened three ways
            "[",
            "[{",
            "\"",
            "\"\\",
            "\"\\u00",
            // rewinds: shorter prefixes diverging mid-document
            "{\"key\": 1, \"v",
            "{\"key\": 2",
            "{\"key\": t",
            "",
        ];

        let mut session =
            SessionOracle::new(artifact.clone(), &entry, vocab.clone()).expect("session opens");
        assert!(
            session.leaf_certificate,
            "the json artifact takes the certified path"
        );
        assert!(
            session.machine_eligible,
            "the json artifact takes the frontier resume"
        );
        let stateless = MaskEmitter::new(TokenOracle::new(&artifact, &entry, vocab.clone()));
        for prefix in prefixes {
            let want = stateless.mask_for(prefix).to_wire();
            let got = session.mask_for(prefix).to_wire();
            assert_eq!(
                got, want,
                "the root-indexed wire diverged at prefix {prefix:?}"
            );
        }

        // The benchmark's own byte trajectory, sampled across the whole
        // document (key strings, array values, nested objects, the
        // case-folded literals, the closing string): the diverse frontier
        // states the root filter walks. The session advances at EVERY
        // step (the incremental state is the real one) but only the
        // sampled prefixes pay the stateless oracle.
        let mut prefix = String::new();
        for (step, ch) in BENCH_DOC.chars().enumerate() {
            if step % 6 == 5 {
                let want = stateless.mask_for(&prefix).to_wire();
                let got = session.mask_for(&prefix).to_wire();
                assert_eq!(
                    got, want,
                    "the root-indexed wire diverged at trajectory step {step} ({prefix:?})"
                );
            } else {
                let _ = session.mask_for_wire(&prefix);
            }
            prefix.push(ch);
        }
        assert!(
            session.machine_resumes > 0,
            "the trajectory resumes from the boundary frontier"
        );
    }

    /// Regression (rs#1111): a token that starts with a non-ASCII
    /// character (`é"`, `中"`, `😀"`) makes the stateless oracle's
    /// recovery walk probe the spine atoms at every byte offset of the
    /// token — including offsets INSIDE its first multi-byte character.
    /// The probe used to panic on the parser worker (`&self.input[pos..]`
    /// in `parse_re`; the string-shape decoder reading a continuation
    /// byte as a lead byte); the worker caught it, so the whole recovery
    /// envelope came back as `Err("parser worker panicked")` and the
    /// oracle read the candidate as a rejection. On the benchmark
    /// vocabulary shape the walk must be panic-free and every envelope
    /// must come back; the oracle's answers (valid string content
    /// mid-string, no value at the root) are pinned — the mid-string
    /// set is the corrected one of rs#1241 (the whole interior, not
    /// the closing quote alone).
    #[test]
    fn a_non_ascii_leading_token_does_not_panic_the_recovery_walk() {
        let raw = include_str!("../../benchmarks/published/json-artifact.json");
        let artifact = PargArtifact::from_json(raw).expect("the bench artifact loads");
        let entry = artifact.default_entry().unwrap_or("main").to_string();

        let probes = [
            (100_000u64, "\u{00e9}\""),
            (100_007, "\u{4e2d}\""),
            (100_014, "\u{1F600}\""),
        ];
        let mut vocab = bench_vocab(280);
        for (id, text) in probes {
            vocab.push(Token {
                id,
                text: text.to_string(),
            });
        }

        let oracle = TokenOracle::new(&artifact, &entry, vocab.clone());
        for (id, text) in probes {
            // The envelope for the closed and the still-open string: on
            // main the open one's scan stepped inside the character and
            // the parse returned "parser worker panicked".
            for text_all in [
                format!("{{\"{text}"),
                format!("{{\"{}", &text[..text.len() - 1]),
            ] {
                artifact
                    .parse_shape_recovering(&entry, &text_all)
                    .unwrap_or_else(|e| {
                        panic!("the recovery envelope failed on {text_all:?}: {e}")
                    });
            }
            assert!(
                oracle.extends("{\"", text),
                "{text:?} (token {id}) must extend an open string"
            );
            // Closing a string that sits mid-member.
            assert!(
                oracle.extends("{\"k", text),
                "{text:?} (token {id}) must extend an open member string"
            );
            assert!(
                !oracle.extends("", text),
                "{text:?} (token {id}) must not start a value at the root"
            );
        }
        // The same answers through the per-step mask: at `{"` (inside an
        // open key string) every single-character token except the 32
        // control characters is valid string content, and the fillers
        // and the three non-ASCII content tokens extend the same scan
        // (rs#1241: the string-scan kernel used to mask the whole
        // interior out and leave only the closing quote 34).
        let mid = oracle.valid_tokens("{\"");
        let mut want: Vec<u64> = (32..=279).collect();
        want.extend([100_000, 100_007, 100_014]);
        assert_eq!(mid, want, "the mid-string valid set");
        assert!(
            !oracle.valid_tokens("").contains(&0xE9),
            "the root must not allow standalone non-ASCII content"
        );
    }

    /// Regression (rs#1241): the string-scan kernel records its reach
    /// into the recovery bound and the probe's live certificate, so the
    /// mask at the exact prefixes the issue names allows the JSON string
    /// interiors again — the stateless oracle, the session oracle and
    /// the session's own `extends`/`step` agree.
    ///
    /// Before the fix the scan returned early on the interior-EOF
    /// failure without recording progress past the boundary: `{` allowed
    /// only `[\t, \n, \r, space, }]` (the opening `"` of an object key
    /// masked out) and `{"k` allowed only the closing quote.
    #[test]
    fn the_string_span_mask_allows_the_json_string_interiors() {
        let raw = include_str!("../../benchmarks/published/json-artifact.json");
        let artifact = PargArtifact::from_json(raw).expect("the bench artifact loads");
        let entry = artifact.default_entry().unwrap_or("main").to_string();
        // The bench vocabulary: 256 single-character tokens (ids 0..=255)
        // plus 44 `zzNNNNNN` fillers (ids 256..=299).
        let vocab = bench_vocab(300);
        let stateless_oracle = TokenOracle::new(&artifact, &entry, vocab.clone());
        let stateless = MaskEmitter::new(TokenOracle::new(&artifact, &entry, vocab.clone()));
        let mut session =
            SessionOracle::new(artifact.clone(), &entry, vocab.clone()).expect("session opens");

        // `{`: the opening quote of an object key is allowed, next to the
        // whitespace set and the empty-object `}`.
        let at_brace = session.mask_for("{");
        let stateless_brace = stateless.mask_for("{");
        assert_eq!(
            at_brace.to_wire(),
            stateless_brace.to_wire(),
            "the session and stateless wires diverged at `{{`"
        );
        let allowed_brace: Vec<u64> = vocab
            .iter()
            .filter(|t| at_brace.is_allowed(t.id))
            .map(|t| t.id)
            .collect();
        assert_eq!(
            allowed_brace,
            vec![9, 10, 13, 32, 34, 125],
            "at `{{` the mask allows the whitespace, the opening quote and `}}`"
        );
        assert!(
            stateless_brace.is_allowed(34),
            "the stateless mask at `{{` must allow the opening quote (token 34)"
        );

        // `{"k`: inside a string value/key — every printable ASCII and
        // non-ASCII single-character token plus every filler is valid
        // string content; the 32 control characters are the only
        // refusals, and the closing quote and the escape byte pass.
        for prefix in ["{\"k", "{\"key", "\"", "{\"key\": \"val", "{\"k\\"] {
            assert!(
                session.mask_for(prefix).words.iter().any(|&w| w != 0),
                "the mask at prefix {prefix:?} must not be empty"
            );
        }
        let at_interior = session.mask_for("{\"k");
        let stateless_interior = stateless.mask_for("{\"k");
        assert_eq!(
            at_interior.to_wire(),
            stateless_interior.to_wire(),
            "the session and stateless wires diverged at `{{\"k`"
        );
        for tok in &vocab {
            // The control characters are not valid string content; every
            // other single-character token (32..=255) and the fillers
            // (256..=299) are interior content (or the closing quote /
            // the escape byte).
            let expected = tok.id >= 32;
            assert_eq!(
                at_interior.is_allowed(tok.id),
                expected,
                "at `{{\"k` token {} ({:?}) allowed mismatch",
                tok.id,
                tok.text
            );
            assert_eq!(
                stateless_interior.is_allowed(tok.id),
                expected,
                "at `{{\"k` the stateless oracle's token {} ({:?}) allowed mismatch",
                tok.id,
                tok.text
            );
        }

        // The session's per-candidate API agrees at the same prefixes.
        // A fresh session per case: `SessionOracle::extends` keeps its
        // session cache across calls, and a zero-width repetition
        // success whose failed body read a bad byte past the next
        // call's LCP is a pre-existing cache-staleness quirk (the
        // published 1.8.41.0 wheel shows it on `{"k\x01` -> `{"k"`),
        // independent of the string-scan kernel fixed here.
        for (prefix, candidate, expected) in [
            ("{", "\"", true),
            ("{\"k", "e", true),
            ("{\"k", "z", true),
            ("{\"k", "\"", true),
            ("{\"k", "\\", true),
            ("{\"k", "\u{1}", false),
            ("{\"k", "zz000000", true),
            ("{\"k\\", "n", true),
            ("{\"k\\", "q", false),
        ] {
            let mut fresh =
                SessionOracle::new(artifact.clone(), &entry, vocab.clone()).expect("opens");
            assert_eq!(
                fresh.extends(prefix, candidate),
                expected,
                "session.extends({prefix:?}, {candidate:?})"
            );
            let want_state = if expected {
                StepState::Alive
            } else {
                StepState::Dead
            };
            assert_eq!(
                stateless_oracle.step(prefix, candidate),
                want_state,
                "stateless.step({prefix:?}, {candidate:?})"
            );
        }
    }

    /// Regression (rs#1241): the official `constrained_decode_bench.py`
    /// DOC trajectory (its first 28 steps) is allowed at every step by
    /// the session oracle. Before the fix 10 of the 28 steps disallowed
    /// the trajectory's next byte (step 1 `"` after `{`, steps 11–16
    /// `"value"`).
    #[test]
    fn the_bench_trajectory_is_allowed_at_every_step() {
        let raw = include_str!("../../benchmarks/published/json-artifact.json");
        let artifact = PargArtifact::from_json(raw).expect("the bench artifact loads");
        let entry = artifact.default_entry().unwrap_or("main").to_string();
        let vocab = bench_vocab(300);
        let mut session = SessionOracle::new(artifact, &entry, vocab).expect("session opens");
        // The bench's DOC trajectory (identical to BENCH_DOC).
        let doc = "{\"key\": 1, \"value\": [10, 20, 30], \"alpha\": {\"id\": 7, \"deep\": [true, null]}, \"beta\": \"text\"}";
        assert_eq!(
            doc, BENCH_DOC,
            "the trajectory matches the in-crate BENCH_DOC"
        );
        let mut prefix = String::new();
        for (step, ch) in doc.chars().take(28).enumerate() {
            let mask = session.mask_for(&prefix);
            let id = ch as u64;
            assert!(
                mask.is_allowed(id),
                "step {step}: the mask at {prefix:?} must allow the trajectory byte {ch:?} (token {id})"
            );
            prefix.push(ch);
        }
    }

    /// Regression (rs#1241): the masked conformance walk over
    /// `corpus/conformance/string_span.json`. Each `accept`/`capture`
    /// input must be walkable byte by byte through the mask (the next
    /// character's token allowed at every prefix) and parse fully; each
    /// `reject` input must never be accepted. Before the fix the mask at
    /// a string interior allowed only the closing quote, so the five
    /// non-empty accept/capture cases could not be walked (the issue
    /// reported 5/9 failing; on this walk the rejects only passed
    /// because the very first quote was masked out too: 3/9).
    #[test]
    fn the_conformance_string_span_cases_pass_the_mask_walk() {
        let raw = include_str!("../../corpus/conformance/string_span.json");
        let artifact = PargArtifact::from_json(raw).expect("the string_span artifact loads");
        let entry = artifact.default_entry().unwrap_or("main").to_string();
        let tests: Vec<serde_json::Value> = artifact.tests().to_vec();
        assert_eq!(tests.len(), 9, "string_span carries 9 cases");

        // The vocabulary: every distinct character of every case input
        // (one token each) plus a filler.
        let mut chars: Vec<char> = Vec::new();
        for test in &tests {
            for ch in test["input"].as_str().unwrap_or_default().chars() {
                if !chars.contains(&ch) {
                    chars.push(ch);
                }
            }
        }
        let ids: std::collections::HashMap<char, u64> = chars
            .iter()
            .enumerate()
            .map(|(i, ch)| (*ch, 1 + i as u64))
            .collect();
        let mut vocab: Vec<Token> = chars
            .iter()
            .map(|ch| Token {
                id: ids[ch],
                text: ch.to_string(),
            })
            .collect();
        vocab.push(Token {
            id: 1 + vocab.len() as u64,
            text: "zz000000".to_string(),
        });

        let mut session =
            SessionOracle::new(artifact.clone(), &entry, vocab.clone()).expect("session opens");
        let stateless = MaskEmitter::new(TokenOracle::new(&artifact, &entry, vocab.clone()));

        // The two oracles agree on the walk's frontiers (sampled: the
        // stateless oracle is per-candidate recovery, the full differential
        // is pinned by the other tests).
        for prefix in ["", "\"", "\"plain\""] {
            assert_eq!(
                session.mask_for(prefix).to_wire(),
                stateless.mask_for(prefix).to_wire(),
                "the session and stateless wires diverged at {prefix:?}"
            );
        }

        let mut passed = 0usize;
        let mut failures: Vec<String> = Vec::new();
        for test in &tests {
            let kind = test["kind"].as_str().unwrap_or("accept");
            let input = test["input"].as_str().unwrap_or_default();
            // Walk the input through the mask: every character's token
            // must be allowed at its prefix.
            let mut walkable = true;
            let mut prefix = String::new();
            for ch in input.chars() {
                let id = ids[&ch];
                if !session.mask_for(&prefix).is_allowed(id) {
                    walkable = false;
                    break;
                }
                prefix.push(ch);
            }
            let accepted = walkable && artifact.parse_shape(&entry, input).is_ok();
            let ok = if kind == "reject" {
                !accepted
            } else {
                accepted
            };
            if ok {
                passed += 1;
            } else {
                failures.push(format!("{kind} {input:?} walkable={walkable}"));
            }
        }
        assert_eq!(
            passed,
            tests.len(),
            "the masked conformance walk must pass every string_span case: {failures:?}"
        );
    }

    fn artifact(name: &str) -> PargArtifact {
        let raw = match name {
            "isbn" => include_str!("../tests/constrain_fixtures/isbn.json"),
            "json" => include_str!("../tests/constrain_fixtures/json.json"),
            _ => unreachable!(),
        };
        PargArtifact::from_json(raw).expect("the fixture artifact loads")
    }

    /// The isbn vocab: the tokens of an ISBN-shaped generation.
    fn isbn_vocab() -> Vec<Token> {
        [
            (1, "ISBN"),
            (2, " "),
            (3, ":"),
            (4, "0"),
            (5, "9"),
            (6, "7"),
            (7, "8"),
            (8, "-"),
            (9, "X"),
            (10, "978"),
            (11, "-0"),
        ]
        .into_iter()
        .map(|(id, text)| Token {
            id,
            text: text.to_string(),
        })
        .collect()
    }

    /// Differential pin (rs#743): the SessionOracle's masks must be
    /// BYTE-IDENTICAL to the stateless TokenOracle path's across a
    /// generation walk that extends, branches (a shorter prefix
    /// diverging mid-string), and resets — the memo-sharing protocol's
    /// prune rule is only correct if the wire never changes.
    #[test]
    fn the_session_oracle_matches_the_stateless_wire() {
        let vocab = isbn_vocab();
        let stateless_prefixes = |prefixes: &[&str]| -> Vec<Vec<u8>> {
            let artifact = artifact("isbn");
            prefixes
                .iter()
                .map(|p| {
                    let oracle = TokenOracle::new(&artifact, "identifier", vocab.clone());
                    MaskEmitter::new(oracle).mask_for(p).to_wire()
                })
                .collect()
        };
        let prefixes = [
            "",
            "ISBN ",
            "ISBN :978",
            "ISBN :979",
            "ISBN :978-0",
            "ISB",
            "x",
        ];
        let expected = stateless_prefixes(&prefixes);

        let artifact = artifact("isbn");
        let mut oracle =
            SessionOracle::new(artifact, "identifier", vocab).expect("the entry decodes");
        for (prefix, want) in prefixes.iter().zip(&expected) {
            let got = oracle.mask_for(prefix).to_wire();
            assert_eq!(
                got, *want,
                "the session wire diverged at prefix {prefix:?} (last_text {:?})",
                oracle.last_text
            );
        }
    }

    /// The stateful walk: generating through the session oracle must
    /// produce a parse-valid string, and the mid-generation masks must
    /// match a fresh stateless oracle's at every committed prefix —
    /// the growth pattern the real runtime drives.
    #[test]
    fn the_session_generation_walk_matches_fresh_oracles() {
        let artifact = artifact("isbn");
        let vocab = isbn_vocab();
        let mut oracle = SessionOracle::new(artifact.clone(), "identifier", vocab.clone())
            .expect("the entry decodes");
        let mut prefix = String::new();
        for _step in 0..12 {
            let mask = oracle.mask_for(&prefix);
            if mask.words.iter().all(|&w| w == 0) {
                break;
            }
            // The fresh stateless oracle must agree at this prefix.
            let fresh = MaskEmitter::new(TokenOracle::new(&artifact, "identifier", vocab.clone()))
                .mask_for(&prefix)
                .to_wire();
            assert_eq!(mask.to_wire(), fresh, "divergence at {prefix:?}");
            let id = (0..mask.vocab_size as u64)
                .find(|&id| mask.is_allowed(id))
                .expect("the mask is non-empty");
            let text = vocab
                .iter()
                .find(|t| t.id == id)
                .expect("the id is from the vocab")
                .text
                .clone();
            prefix.push_str(&text);
            if artifact.parse_shape("identifier", &prefix).is_ok() {
                break;
            }
        }
        assert!(
            artifact.parse_shape("identifier", &prefix).is_ok(),
            "the walk must reach a full parse: {prefix:?}"
        );
    }

    /// The mask compiler's committed fixture: the per-step valid sets
    /// for the scripted prefix path of an ISBN generation.
    #[test]
    fn the_isbn_mask_fixture() {
        let artifact = artifact("isbn");
        let oracle = TokenOracle::new(&artifact, "identifier", isbn_vocab());

        // Step 0: only tokens that can start an identifier.
        let ids = oracle.valid_tokens("");
        assert!(ids.contains(&1), "ISBN can start: {ids:?}");
        assert!(ids.contains(&4), "0 can start (plain body): {ids:?}");
        assert!(!ids.contains(&8), "a hyphen cannot start: {ids:?}");

        // After "978": the hyphen and the digits continue.
        let ids = oracle.valid_tokens("978");
        assert!(ids.contains(&8), "the hyphen follows 978: {ids:?}");
        assert!(ids.contains(&4), "more digits follow 978: {ids:?}");
        assert!(!ids.contains(&1), "the ISBN prefix cannot re-open: {ids:?}");

        // After "978-0-306-40615-": only the check-digit class.
        let prefix = "978-0-306-40615-";
        let ids = oracle.valid_tokens(prefix);
        assert!(ids.contains(&9), "X closes the body: {ids:?}");
        assert!(ids.contains(&4), "0 closes the body: {ids:?}");

        // The full valid document parses.
        assert!(artifact
            .parse_shape("identifier", "978-0-306-40615-2")
            .is_ok());
    }

    /// The state tracker over the isbn grammar's TRUE incremental
    /// states: `978` alone is already a valid identifier (the
    /// hyphen_body's single digit group), so group boundaries report
    /// Finished and trailing hyphens report Alive.
    #[test]
    fn the_state_tracker_walks_to_finished() {
        let artifact = artifact("isbn");
        let oracle = TokenOracle::new(&artifact, "identifier", isbn_vocab());

        // The prefix walk: (token, expected state after).
        let walk: [(&str, StepState); 14] = [
            ("ISBN", StepState::Alive), // the prefix opened, no body yet
            (" ", StepState::Alive),
            ("978", StepState::Finished), // one digit group = a valid identifier
            ("-", StepState::Alive),      // the hyphen demands another group
            ("0", StepState::Finished),
            ("-", StepState::Alive),
            ("3", StepState::Finished),
            ("-", StepState::Alive),
            ("0", StepState::Finished),
            ("6", StepState::Finished), // growing the last group
            ("1", StepState::Finished),
            ("5", StepState::Finished),
            ("-", StepState::Alive),    // the check digit is pending
            ("2", StepState::Finished), // the digit closes the body
        ];
        let mut prefix = String::new();
        for (text, want) in walk {
            let state = oracle.step(&prefix, text);
            assert_eq!(state, want, "at {prefix:?} + {text:?}");
            prefix.push_str(text);
        }
        assert_eq!(oracle.step(&prefix, ""), StepState::Finished);

        // A dead token at a dead prefix.
        assert_eq!(oracle.step("", "-"), StepState::Dead);
    }

    /// The generator: the greedy loop produces a grammar-valid ISBN;
    /// the validity oracle is the artifact itself.
    #[test]
    fn the_generator_produces_a_valid_isbn() {
        let artifact = artifact("isbn");
        let oracle = TokenOracle::new(&artifact, "identifier", isbn_vocab());
        let Some((text, picked)) = oracle.generate(40) else {
            panic!("the generator dead-ended");
        };
        assert!(
            artifact.parse_shape("identifier", &text).is_ok(),
            "the generated text must parse: {text:?}"
        );
        assert!(!picked.is_empty());
        println!("generated: {text:?} from {} tokens", picked.len());
    }

    /// The mask emitter: the llguidance-compatible wire (the bitset
    /// per step), the sampler-gated generation loop, and the 100%
    /// validity guarantee — the runtime integration's seam (rs#575).
    #[test]
    fn the_mask_emitter_wire_and_generation() {
        let artifact = artifact("isbn");
        let vocab = isbn_vocab();
        let oracle = TokenOracle::new(&artifact, "identifier", vocab.clone());
        let emitter = MaskEmitter::new(oracle);

        // The wire: at "" the allowed set = the non-hyphen starters;
        // the bit for "-" (id 8) is clear in word 0.
        let mask = emitter.mask_for("");
        assert!(!mask.is_allowed(8), "the hyphen is masked out at the start");
        assert!(mask.is_allowed(1), "ISBN is allowed at the start");
        let wire = mask.to_wire();
        assert_eq!(wire.len(), mask.words.len() * 4);
        assert_eq!(wire[8 / 8] & (1 << (8 % 8)), 0, "the wire bit for id 8");

        // The generation loop: the sampler = the lowest allowed id —
        // the closure the runtime's logits pass replaces.
        let lowest = |mask: &TokenBitmask| -> u64 {
            (0..mask.vocab_size as u64)
                .find(|&id| mask.is_allowed(id))
                .expect("the mask is non-empty")
        };
        let (text, picked, complete) = emitter.generate(40, lowest).expect("no dead end");
        assert!(
            artifact.parse_shape("identifier", &text).is_ok(),
            "the generated text must parse: {text:?}"
        );
        assert!(complete, "the loop reached a full parse");
        let replay: String = picked
            .iter()
            .filter_map(|id| vocab.iter().find(|t| t.id == *id).map(|t| t.text.clone()))
            .collect();
        assert_eq!(replay, text, "the picks concatenate to the output");

        // The drained set: at "X" no vocabulary token extends (X is
        // only ever a final check digit, never a start) — the loop
        // reports None, the relaxation trigger.
        let dead = emitter.mask_for("X");
        assert!(
            dead.words.iter().all(|&w| w == 0),
            "X drains this vocab: {dead:?}"
        );
        assert!(emitter.generate_from("X", 40, lowest).is_none());

        // Not every mid-word prefix drains: "978-" demands another
        // digit group, and the digits continue.
        let alive = emitter.mask_for("978-");
        assert!(alive.is_allowed(4), "digits continue after 978-");
    }

    /// The json grammar: the greedy loop composes braces and strings
    /// into a valid document (the second acceptance grammar).
    #[test]
    fn the_generator_produces_valid_json() {
        let raw = include_str!("../tests/constrain_fixtures/json.json");
        let artifact = PargArtifact::from_json(raw).expect("the json artifact loads");
        let entry = artifact.default_entry().unwrap_or("json").to_string();
        let vocab: Vec<Token> = [
            (1, "{"),
            (2, "}"),
            (3, "\""),
            (4, "a"),
            (5, ":"),
            (6, ","),
            (7, "1"),
            (8, " "),
            (9, "["),
            (10, "]"),
        ]
        .into_iter()
        .map(|(id, text)| Token {
            id,
            text: text.to_string(),
        })
        .collect();
        let oracle = TokenOracle::new(&artifact, &entry, vocab);
        if let Some((text, picked)) = oracle.generate(60) {
            assert!(
                artifact.parse_shape(&entry, &text).is_ok(),
                "the generated json must parse: {text:?}"
            );
            println!("json generated: {text:?} from {} tokens", picked.len());
        }
        // The oracle refuses the dead openings regardless of the
        // generator's route.
        assert!(!oracle.extends("", "}"));
    }

    /// The recovery relaxation (rs#575's differentiator): the
    /// runtime's own rollout `{"a"}` — the "}" was never mask-allowed
    /// — engages the mask at a drain. The plain loop reports None;
    /// the relaxed loop pops the dead pick and walks the ":" branch
    /// to a full parse. Every re-mask is a fresh oracle parse, so the
    /// backtrack is free — the no-dead-end continuation the FSM mask
    /// compilers cannot offer.
    #[test]
    fn the_relaxed_loop_recovers_a_dead_rollout() {
        let raw = include_str!("../tests/constrain_fixtures/json.json");
        let artifact = PargArtifact::from_json(raw).expect("the json artifact loads");
        let entry = artifact.default_entry().unwrap_or("json").to_string();
        let vocab: Vec<Token> = [
            (1, "{"),
            (2, "}"),
            (3, "\""),
            (4, "a"),
            (5, ":"),
            (6, ","),
            (7, "1"),
            (8, " "),
            (9, "["),
            (10, "]"),
        ]
        .into_iter()
        .map(|(id, text)| Token {
            id,
            text: text.to_string(),
        })
        .collect();
        let oracle = TokenOracle::new(&artifact, &entry, vocab.clone());
        let emitter = MaskEmitter::new(oracle);
        let lowest = |mask: &TokenBitmask| -> u64 {
            (0..mask.vocab_size as u64)
                .find(|&id| mask.is_allowed(id))
                .expect("the mask is non-empty")
        };

        // The seed rollout: {"a"} — missing the colon.
        let seed: Vec<u64> = vec![1, 3, 4, 3, 2];
        let seed_text: String = seed
            .iter()
            .map(|id| vocab.iter().find(|t| t.id == *id).unwrap().text.clone())
            .collect();
        assert_eq!(seed_text, "{\"a\"}");
        // The drain: nothing continues a missing colon.
        let dead = emitter.mask_for(&seed_text);
        assert!(dead.words.iter().all(|&w| w == 0), "{dead:?}");
        assert!(emitter.generate_from(&seed_text, 40, lowest).is_none());

        // The relaxation: pop the "}", ban it at that depth, continue.
        let (text, picked, complete) = emitter
            .generate_relaxed(&seed, 200, lowest)
            .expect("the relaxation finds a completion");
        assert!(complete, "the relaxed loop reached a full parse: {text}");
        assert!(
            artifact.parse_shape(&entry, &text).is_ok(),
            "the relaxed text must parse: {text:?}"
        );
        assert!(
            text.starts_with("{\"a\":"),
            "the seed minus the dead pick, colon re-opened: {text:?}"
        );
        let replay: String = picked
            .iter()
            .filter_map(|id| vocab.iter().find(|t| t.id == *id).map(|t| t.text.clone()))
            .collect();
        assert_eq!(replay, text, "the picks concatenate to the output");
    }

    #[test]
    fn the_quotient_trie_matches_stateless_wire_on_json_and_escapes() {
        let artifact = artifact("json");
        let entry = artifact.entry_names()[0].to_string();

        let mut vocab: Vec<Token> = (0u32..256)
            .map(|b| Token {
                id: b as u64,
                text: char::from_u32(b).unwrap().to_string(),
            })
            .collect();
        let extras = [
            "",
            "\\",
            "\\\"",
            "\"\"",
            "\"}\"",
            "ey\"",
            "ey\": 1",
            "ab\"cd",
            "\\u0041\"",
            "\\u00",
            "\\q\"",
            "t",
            "tr",
            "tr#",
            "true",
            "truex",
            "f",
            "fa",
            "fa#",
            "false",
            "n",
            "nu",
            "nu#",
            "null",
            "123",
            "12.34e+5",
            "zz000000",
            "zz000001",
            "zz000099",
            "é\"",
            "中\"",
            "😀\"",
            "true", // duplicate text with distinct id
        ];
        for (i, s) in extras.iter().enumerate() {
            vocab.push(Token {
                id: 300 + (i as u64) * 3, // sparse ids
                text: (*s).to_string(),
            });
        }

        let prefixes = [
            "",
            "{",
            "{\"",
            "{\"k",
            "{\"k\\",
            "{\"k\\\"",
            "{\"k\\u00",
            "{\"key\"",
            "{\"key\":",
            "{\"key\": ",
            "{\"key\": t",
            "{\"key\": tr",
            "{\"key\": true",
            "{\"key\": 1",
            "{\"key\": [10, ",
            "{\"key\": [true, null]}",
            "{\"key\": \"hi\"}",
            "x",
            "{\"key\": ", // rewind to shorter prefix
        ];

        let mut session =
            SessionOracle::new(artifact.clone(), &entry, vocab.clone()).expect("session opens");
        let stateless = MaskEmitter::new(TokenOracle::new(&artifact, &entry, vocab.clone()));

        for prefix in prefixes {
            let want = stateless.mask_for(prefix);
            let got = session.mask_for(prefix);
            if got.to_wire() != want.to_wire() {
                let mut diffs = Vec::new();
                for tok in &vocab {
                    let w = want.is_allowed(tok.id);
                    let g = got.is_allowed(tok.id);
                    if w != g {
                        diffs.push((tok.id, tok.text.clone(), w, g));
                    }
                }
                panic!(
                    "wire diverged at prefix {prefix:?}: first diffs (id, text, want, got) = {:?}",
                    &diffs[..diffs.len().min(12)]
                );
            }
        }
    }

    #[test]
    fn the_quotient_trie_matches_stateless_on_lookahead_and_exact_root() {
        let sources = [
            (
                "lookahead",
                "grammar LA version \"1.0.0\" edition 2 {\n  main = \"a\" !\"b\" %x61-7a\n  entry main: main\n}\n",
                vec!["", "a", "ab", "ac"],
            ),
            (
                "exact_quote",
                "grammar EQ version \"1.0.0\" edition 2 {\n  main = \"\\\"\"\n  entry main: main\n}\n",
                vec!["", "\"", "\"x"],
            ),
        ];
        let vocab: Vec<Token> = [
            (0, ""),
            (1, "a"),
            (2, "b"),
            (3, "c"),
            (4, "bc"),
            (5, "cb"),
            (6, "\""),
            (7, "\"x"),
            (8, "x"),
            (9, "zz000000"),
        ]
        .into_iter()
        .map(|(id, text)| Token {
            id,
            text: text.to_string(),
        })
        .collect();

        for (label, src, prefixes) in sources {
            let env = crate::parg::frontend::envelope::compile_source(src).expect("compiles");
            let wire = serde_json::to_string(&env).expect("serializes");
            let art = PargArtifact::from_json(&wire).expect("loads");
            let mut session =
                SessionOracle::new(art.clone(), "main", vocab.clone()).expect("session opens");
            let stateless = MaskEmitter::new(TokenOracle::new(&art, "main", vocab.clone()));
            for prefix in prefixes {
                let want = stateless.mask_for(prefix).to_wire();
                let got = session.mask_for(prefix).to_wire();
                assert_eq!(got, want, "{label} diverged at {prefix:?}");
            }
        }
    }

    /// Differential pin (rs#955): the fixed-regex probe observations must
    /// keep the wire byte-identical to the stateless oracle — mid-literal
    /// prefixes (case-folded true/false/null), value-start EOF, string
    /// interiors, and longer tokens that complete a literal or a string.
    #[test]
    fn the_quotient_trie_matches_stateless_on_fixed_regex_frontiers() {
        let artifact = artifact("json");
        let entry = artifact.entry_names()[0].to_string();
        let texts = [
            "", "{", "}", "[", "]", "\"", ":", ",", " ", "\\", "k", "e", "y", "v", "a", "l", "u",
            "1", "0", "-", ".", "t", "r", "f", "s", "n", "true", "false", "null", "TRUE", "tRuE",
            "FALSE", "NuLl", "tru", "fals", "nul", "ru", "rue", "alse", "ull", "ey\"", "key\"",
            "\"hi\"", "zz000000", "zz000001", "aaa", "abc", "x", "true\"", "false\"",
        ];
        let vocab: Vec<Token> = texts
            .iter()
            .enumerate()
            .map(|(i, text)| Token {
                id: 1 + i as u64,
                text: (*text).to_string(),
            })
            .collect();
        let prefixes = [
            "",
            "{",
            "{\"",
            "{\"k",
            "{\"ke",
            "{\"key",
            "{\"key\"",
            "{\"key\":",
            "{\"key\": ",
            "{\"key\": t",
            "{\"key\": tr",
            "{\"key\": tru",
            "{\"key\": true",
            "{\"key\": TRUE",
            "{\"key\": f",
            "{\"key\": fa",
            "{\"key\": fal",
            "{\"key\": fals",
            "{\"key\": n",
            "{\"key\": nu",
            "{\"key\": nul",
            "{\"key\": [",
            "{\"key\": [t",
            "{\"key\": [tr",
            "{\"key\": \"h",
            "{\"key\": \"hi",
            "{\"key\": 1",
            "{\"key\": ",
            "{\"key\": tru", // rewind / divergence
        ];

        let mut session =
            SessionOracle::new(artifact.clone(), &entry, vocab.clone()).expect("session opens");
        let stateless = MaskEmitter::new(TokenOracle::new(&artifact, &entry, vocab.clone()));
        for prefix in prefixes {
            let want = stateless.mask_for(prefix).to_wire();
            let got = session.mask_for(prefix).to_wire();
            if got != want {
                let bit = |wire: &[u8], id: u64| -> bool {
                    wire.get(id as usize / 8)
                        .is_some_and(|b| b & (1 << (id as usize % 8)) != 0)
                };
                let mut diffs = Vec::new();
                for tok in &vocab {
                    let w = bit(&want, tok.id);
                    let g = bit(&got, tok.id);
                    if w != g {
                        diffs.push((tok.id, tok.text.clone(), w, g));
                    }
                }
                panic!(
                    "wire diverged on fixed-regex frontier at prefix {prefix:?}: {:?}",
                    &diffs[..diffs.len().min(12)]
                );
            }
        }
    }

    /// Differential + retention pin (rs#972): the memoized partial resume
    /// keeps the arena alive across probes and retains pool-backed
    /// structural successes strictly below the boundary, so a probe
    /// replays the prefix skeleton from the memo. The json document's
    /// byte trajectory — commas, strings, nesting, the shapes where a
    /// greedy repetition that probed EOF at the boundary must NOT be
    /// retained — stays byte-identical to the stateless oracle at every
    /// step. A lookahead grammar takes the conservative legacy retention.
    #[test]
    fn the_partial_resume_retains_structural_entries_and_matches_stateless() {
        let artifact = artifact("json");
        let entry = artifact.entry_names()[0].to_string();
        let texts = [
            "", "{", "}", "[", "]", "\"", ":", ",", " ", "\\", "k", "e", "y", "v", "a", "l", "u",
            "1", "0", "-", ".", "t", "r", "f", "s", "n", "true", "false", "null", "2", "3", "key",
            "\"key\"", "value", "zz000000",
        ];
        let vocab: Vec<Token> = texts
            .iter()
            .enumerate()
            .map(|(i, text)| Token {
                id: 1 + i as u64,
                text: (*text).to_string(),
            })
            .collect();
        let doc = "{\"key\": 1, \"value\": [10, 20, 30], \"alpha\": {\"id\": 7, \"deep\": [true, null]}, \"beta\": \"text\"}";
        let mut session =
            SessionOracle::new(artifact.clone(), &entry, vocab.clone()).expect("session opens");
        assert!(
            session.resume_structural,
            "the json grammar takes the structural resume"
        );
        let stateless = MaskEmitter::new(TokenOracle::new(&artifact, &entry, vocab.clone()));
        let mut prefix = String::new();
        for (step, ch) in doc.chars().take(30).enumerate() {
            let want = stateless.mask_for(&prefix).to_wire();
            let got = session.mask_for(&prefix).to_wire();
            assert_eq!(
                got, want,
                "resume wire diverged at step {step} prefix {prefix:?}"
            );
            prefix.push(ch);
        }
        let structural = session
            .cache_ref()
            .entries()
            .filter(|e| e.success && e.is_retained_persistent())
            .count();
        assert!(
            structural > 0,
            "prefix successes are retained below the boundary"
        );
        // The pure-combinator session runs value-free (rs#1040): no AST
        // node is built, so the retained memo entries are node-less and
        // probes still replay the prefix skeleton from their end
        // positions alone.
        assert!(
            session.cache_ref().entries().all(|e| !matches!(
                e.node_tag,
                crate::portable::cache::NodeTag::Array | crate::portable::cache::NodeTag::Hash
            )),
            "the value-free session caches no AST nodes"
        );

        // A lookahead grammar keeps the conservative arena-free retention.
        let src = "grammar LA version \"1.0.0\" edition 2 {\n  main = \"a\" !\"b\" %x61-7a\n  entry main: main\n}\n";
        let env = crate::parg::frontend::envelope::compile_source(src).expect("compiles");
        let wire = serde_json::to_string(&env).expect("serializes");
        let art = PargArtifact::from_json(&wire).expect("loads");
        let la_vocab: Vec<Token> = [(0, ""), (1, "a"), (2, "b"), (3, "ac")]
            .into_iter()
            .map(|(id, text)| Token {
                id,
                text: text.to_string(),
            })
            .collect();
        let la_session =
            SessionOracle::new(art, "main", la_vocab).expect("lookahead session opens");
        assert!(
            !la_session.resume_structural,
            "a lookahead grammar keeps the conservative retention"
        );
    }

    /// Differential pin (rs#982): the completion-certificate leaf shortcut
    /// replaces a leaf probe with the prefix parse's single-byte
    /// completion set. It must agree with the stateless oracle on an
    /// ordered-choice grammar where a later longer alternative's
    /// completion byte is shadowed by an earlier shorter success (PEG
    /// ordered choice does not revisit it), and across a rewind prefix.
    #[test]
    fn the_completion_certificate_matches_stateless_on_ordered_choice() {
        let src = "grammar CC version \"1.0.0\" edition 2 {\n  main = (\"a\" / \"ab\") \"z\"\n  entry main: main\n}\n";
        let env = crate::parg::frontend::envelope::compile_source(src).expect("compiles");
        let wire = serde_json::to_string(&env).expect("serializes");
        let art = PargArtifact::from_json(&wire).expect("loads");
        let vocab: Vec<Token> = ["", "a", "b", "z", "ab", "az", "abz"]
            .iter()
            .enumerate()
            .map(|(i, text)| Token {
                id: i as u64 + 1,
                text: (*text).to_string(),
            })
            .collect();
        let mut session = SessionOracle::new(art.clone(), "main", vocab.clone()).expect("opens");
        assert!(session.resume_structural);
        assert!(
            session.leaf_certificate,
            "the pure-combinator grammar takes the certificate path"
        );
        let stateless = MaskEmitter::new(TokenOracle::new(&art, "main", vocab.clone()));
        for prefix in ["", "a", "ab", "a", "az", "abz", "ab", ""] {
            let want = stateless.mask_for(prefix).to_wire();
            let got = session.mask_for(prefix).to_wire();
            assert_eq!(got, want, "certificate wire diverged at prefix {prefix:?}");
        }
    }

    /// Differential + retention pin (rs#988): a definitive failure — a
    /// cached failure whose derivation never consulted the input end — is
    /// retained across steps (its outcome depends only on the bytes below
    /// the boundary), so the incrementally re-derived spine hits cached
    /// failures instead of re-deriving them. The wire stays byte-identical
    /// to the stateless oracle across the json byte trajectory and across
    /// rewind prefixes that diverge mid-document (where the retained
    /// failures' dependency frontier is invalidated and they are dropped).
    #[test]
    fn the_definitive_failure_retention_matches_stateless() {
        let artifact = artifact("json");
        let entry = artifact.entry_names()[0].to_string();
        let texts = [
            "", "{", "}", "[", "]", "\"", ":", ",", " ", "\\", "k", "e", "y", "v", "a", "l", "u",
            "1", "0", "-", ".", "t", "r", "f", "s", "n", "true", "false", "null", "2", "3", "key",
            "\"key\"", "value", "zz000000",
        ];
        let vocab: Vec<Token> = texts
            .iter()
            .enumerate()
            .map(|(i, text)| Token {
                id: 1 + i as u64,
                text: (*text).to_string(),
            })
            .collect();
        let doc = "{\"key\": 1, \"value\": [10, 20, 30], \"alpha\": {\"id\": 7, \"deep\": [true, null]}, \"beta\": \"text\"}";
        let mut session =
            SessionOracle::new(artifact.clone(), &entry, vocab.clone()).expect("session opens");
        assert!(session.leaf_certificate);
        let stateless = MaskEmitter::new(TokenOracle::new(&artifact, &entry, vocab.clone()));
        let mut prefix = String::new();
        for (step, ch) in doc.chars().take(30).enumerate() {
            let want = stateless.mask_for(&prefix).to_wire();
            let got = session.mask_for(&prefix).to_wire();
            assert_eq!(
                got, want,
                "definitive-failure wire diverged at step {step} prefix {prefix:?}"
            );
            prefix.push(ch);
        }
        let definitive = session
            .cache_ref()
            .entries()
            .filter(|e| !e.success && e.is_retained_persistent())
            .count();
        assert!(
            definitive > 0,
            "definitive failures are retained below the boundary"
        );
        // A rewind that diverges mid-document: the retained failures'
        // dependency frontier is the old boundary, so they are dropped
        // and the wire still agrees with the stateless oracle.
        for rewind in [
            "{\"key\": 1, \"s",
            "{\"key\": 1, \"s\"",
            "{\"key\": 1, \"s\": ",
            "{\"key\": 2",
            "",
            "{",
        ] {
            let want = stateless.mask_for(rewind).to_wire();
            let got = session.mask_for(rewind).to_wire();
            assert_eq!(
                got, want,
                "definitive-failure wire diverged after rewind {rewind:?}"
            );
        }
        // ... and a control: a lookahead grammar never retains failures
        // (its retention keeps successes only).
        let src = "grammar DF version \"1.0.0\" edition 2 {\n  main = \"a\" !\"b\" %x61-7a\n  entry main: main\n}\n";
        let env = crate::parg::frontend::envelope::compile_source(src).expect("compiles");
        let wire = serde_json::to_string(&env).expect("serializes");
        let art = PargArtifact::from_json(&wire).expect("loads");
        let la_vocab: Vec<Token> = [(0, ""), (1, "a"), (2, "b"), (3, "ac")]
            .into_iter()
            .map(|(id, text)| Token {
                id,
                text: text.to_string(),
            })
            .collect();
        let mut la_session =
            SessionOracle::new(art, "main", la_vocab).expect("lookahead session opens");
        let _ = la_session.mask_for("a");
        assert!(
            !la_session
                .cache_ref()
                .entries()
                .any(|e| !e.success && e.is_retained_persistent()),
            "a lookahead grammar retains no failures"
        );
    }

    /// Differential + resume pin (rs#1079): the boundary-frontier resume
    /// must keep the wire byte-identical to the stateless oracle at every
    /// step of the json byte trajectory — each extending step resumes the
    /// explicit-stack parse from the previous step's frontier — and
    /// across mid-document rewinds and branch switches (divergent
    /// prefixes discard the frontier and start cold from the root). A
    /// cold session per step (always the root-start parse) must agree
    /// too, so a resumed step is pinned against a cold parse of the same
    /// prefix.
    #[test]
    fn the_frontier_resume_matches_stateless_across_rewinds_and_branches() {
        let artifact = artifact("json");
        let entry = artifact.entry_names()[0].to_string();
        let texts = [
            "", "{", "}", "[", "]", "\"", ":", ",", " ", "\\", "k", "e", "y", "v", "a", "l", "u",
            "1", "0", "-", ".", "t", "r", "f", "s", "n", "true", "false", "null", "2", "3", "key",
            "\"key\"", "value", "zz000000",
        ];
        let vocab: Vec<Token> = texts
            .iter()
            .enumerate()
            .map(|(i, text)| Token {
                id: 1 + i as u64,
                text: (*text).to_string(),
            })
            .collect();
        let stateless = MaskEmitter::new(TokenOracle::new(&artifact, &entry, vocab.clone()));
        let mut session =
            SessionOracle::new(artifact.clone(), &entry, vocab.clone()).expect("session opens");
        assert!(
            session.machine_eligible,
            "the json artifact takes the frontier resume"
        );
        assert_eq!(session.machine_resumes, 0);

        // The document's prefixes in order: every step after the first is
        // an extension, so the frontier resumes and derives only the
        // delta past the previous boundary.
        let mut prefix = String::new();
        for (step, ch) in BENCH_DOC.chars().take(40).enumerate() {
            let want = stateless.mask_for(&prefix).to_wire();
            let got = session.mask_for(&prefix).to_wire();
            assert_eq!(
                got, want,
                "resume wire diverged at step {step} prefix {prefix:?}"
            );
            if step > 0 {
                assert!(
                    session.machine_resumes > 0,
                    "an extending step must resume from the frontier (step {step})"
                );
            }
            let cold = SessionOracle::new(artifact.clone(), &entry, vocab.clone())
                .expect("cold session opens")
                .mask_for(&prefix)
                .to_wire();
            assert_eq!(
                cold, want,
                "cold-session wire diverged at step {step} prefix {prefix:?}"
            );
            prefix.push(ch);
        }

        // Branch switches and mid-document rewinds: a divergent prefix
        // drops the held frontier and parses cold from the root; an
        // extension after the switch resumes again.
        let switches = [
            "{\"key\": 1, \"v",
            "{\"key\": 2",
            "{\"key\": t",
            "{\"key\": true",
            "{\"key\": 1, \"value\": [10, 20, 30",
            "{\"key\": 1, \"value\": [10, 20, 3",
            "{\"key\": 1, \"value\": [10, 20",
            "",
            "{",
            "{\"k",
            "{\"key\": 1",
        ];
        for switch in switches {
            let want = stateless.mask_for(switch).to_wire();
            let got = session.mask_for(switch).to_wire();
            assert_eq!(
                got, want,
                "resume wire diverged after a switch at {switch:?}"
            );
            // The frontier now describes this prefix, and a repeat call
            // (same prefix = a resumed replay) agrees.
            assert!(session.frontier.is_resumable(switch.len()));
            let again = session.mask_for(switch).to_wire();
            assert_eq!(again, want, "the replay at {switch:?} diverged");
            assert!(
                session.machine_resumes > 0,
                "the replay at {switch:?} must resume from the frontier"
            );
        }
    }

    /// Differential pin (rs#1079): the frontier-resume prefix parse and
    /// the recursive walker (the same session with the resume gate
    /// disabled) must emit the same wire at every step of the json
    /// trajectory, with the escape / `\uXXXX` / non-ASCII vocabulary
    /// shape, and across rewinds and branch switches.
    #[test]
    fn the_frontier_resume_matches_the_recursive_walker() {
        let artifact = artifact("json");
        let entry = artifact.entry_names()[0].to_string();
        let texts = [
            "",
            "{",
            "}",
            "[",
            "]",
            "\"",
            ":",
            ",",
            " ",
            "\\",
            "k",
            "e",
            "y",
            "v",
            "a",
            "l",
            "u",
            "1",
            "0",
            "-",
            ".",
            "t",
            "r",
            "f",
            "s",
            "n",
            "true",
            "false",
            "null",
            "2",
            "3",
            "key",
            "\"key\"",
            "value",
            "\\\"",
            "\\u0041\"",
            "\u{00e9}\"",
            "\u{4e2d}\"",
            "zz000000",
        ];
        let vocab: Vec<Token> = texts
            .iter()
            .enumerate()
            .map(|(i, text)| Token {
                id: 1 + i as u64,
                text: (*text).to_string(),
            })
            .collect();
        let mut resume =
            SessionOracle::new(artifact.clone(), &entry, vocab.clone()).expect("session opens");
        let mut walker =
            SessionOracle::new(artifact.clone(), &entry, vocab).expect("session opens");
        assert!(resume.machine_eligible);
        assert!(walker.machine_eligible);
        // Disable the resume gate on the second session: the same code
        // takes the recursive walker path for every prefix parse.
        walker.machine_eligible = false;

        let mut prefixes: Vec<String> = Vec::new();
        let mut prefix = String::new();
        for ch in BENCH_DOC.chars().take(40) {
            prefixes.push(prefix.clone());
            prefix.push(ch);
        }
        for switch in [
            "{\"key\": 1, \"v",
            "{\"key\": 2",
            "{\"key\": t",
            "{\"key\": 1, \"value\": [10, 20, 30",
            "{\"key\": 1",
            "\"\\u00",
            "\"\\\"",
            "",
            "{",
        ] {
            prefixes.push(switch.to_string());
        }
        for p in &prefixes {
            let a = resume.mask_for(p).to_wire();
            let b = walker.mask_for(p).to_wire();
            assert_eq!(a, b, "the resume wire diverged from the walker at {p:?}");
        }
        assert!(
            resume.machine_resumes > 0,
            "the resume session took the frontier path"
        );
        assert!(
            resume.frontier.tail_skips > 0,
            "the resume session skipped a verified-definitive alternative tail"
        );
    }

    /// Differential pin (rs#1079): the verified-definitive
    /// alternative-tail skip. Once a branch of an alternative fails and
    /// every later branch of the SAME alternative at the SAME position
    /// has a definitive failure (its derivation recorded no EOF
    /// observation, so no appended byte can turn it into a match), the
    /// machine fails the alternative without dispatching that tail — and
    /// the verdict rides the persisted frontier, so the next extending
    /// step skips it too. The wire must stay byte-identical to the
    /// stateless oracle's and to the recursive walker's at every step,
    /// including the steps that skip; a divergent prefix (a rewind, a
    /// branch switch) drops the frontier and with it the verdict, and the
    /// re-walked tail must agree as well.
    #[test]
    fn the_alternative_tail_skip_matches_the_stateless_wire() {
        let artifact = artifact("json");
        let entry = artifact.entry_names()[0].to_string();
        let texts = [
            "",
            "{",
            "}",
            "[",
            "]",
            "\"",
            ":",
            ",",
            " ",
            "\\",
            "k",
            "e",
            "y",
            "v",
            "a",
            "l",
            "u",
            "1",
            "0",
            "-",
            ".",
            "t",
            "r",
            "f",
            "s",
            "n",
            "true",
            "false",
            "null",
            "2",
            "3",
            "key",
            "\"key\"",
            "value",
            "\\\"",
            "\\u0041\"",
            "\u{00e9}\"",
            "\u{4e2d}\"",
            "\u{1F600}\"",
            "zz000000",
        ];
        let vocab: Vec<Token> = texts
            .iter()
            .enumerate()
            .map(|(i, text)| Token {
                id: 1 + i as u64,
                text: (*text).to_string(),
            })
            .collect();
        let stateless = MaskEmitter::new(TokenOracle::new(&artifact, &entry, vocab.clone()));
        let mut session =
            SessionOracle::new(artifact.clone(), &entry, vocab.clone()).expect("session opens");
        assert!(
            session.machine_eligible,
            "the json artifact takes the machine"
        );
        let mut walker =
            SessionOracle::new(artifact.clone(), &entry, vocab.clone()).expect("session opens");
        walker.machine_eligible = false;

        // The trajectory: the skips accumulate on the alternative-rich
        // steps (the value alternative's tail after the in-flight branch
        // fails at the boundary).
        let mut prefix = String::new();
        let mut skipping_steps = 0usize;
        for (step, ch) in BENCH_DOC.chars().take(40).enumerate() {
            let before = session.frontier.tail_skips;
            let want = stateless.mask_for(&prefix).to_wire();
            let got = session.mask_for(&prefix).to_wire();
            let walked = walker.mask_for(&prefix).to_wire();
            assert_eq!(
                got, want,
                "the skip wire diverged at step {step} ({prefix:?})"
            );
            assert_eq!(
                got, walked,
                "the skip wire diverged from the walker at step {step} ({prefix:?})"
            );
            if session.frontier.tail_skips > before {
                skipping_steps += 1;
                if step > 0 {
                    // An extending step's verdict rides the frontier the
                    // previous step persisted.
                    assert!(
                        session.machine_resumes > 0,
                        "a skipping step must have resumed from the frontier (step {step})"
                    );
                }
            }
            prefix.push(ch);
        }
        assert!(
            skipping_steps > 0,
            "the trajectory must skip verified-definitive alternative tails"
        );

        // A divergent prefix drops the frontier, so its verdicts go with
        // it: the tail is re-walked (and re-verified) before it skips
        // again, and the wire agrees throughout.
        for switch in [
            "{\"key\": 1, \"value\": [10, 20",
            "{\"key\": 2",
            "[\"k",
            "",
            "{\"key\": t",
        ] {
            let want = stateless.mask_for(switch).to_wire();
            let got = session.mask_for(switch).to_wire();
            assert_eq!(
                got, want,
                "the skip wire diverged after a switch at {switch:?}"
            );
            let again = session.mask_for(switch).to_wire();
            assert_eq!(again, want, "the replay at {switch:?} diverged");
        }
    }

    /// Differential pin (rs#1079): the merged char-class leaf and the
    /// class-leaf repetition bulk scan. The json artifact's `ws` atom is
    /// an `Alternative` of four one-byte ASCII class `Re`s, its `ws*`
    /// repetition resolves through a body `Alternative`, and the number
    /// and `\uXXXX` grammars carry the `e/E`, `+/-` and hex-digit class
    /// alternatives. The machine evaluates the class `Alternative`s as
    /// one bitmap leaf (`frontier.class_leaves`) and the
    /// class-leaf-bodied repetitions as one bulk scan
    /// (`frontier.class_rep_bulks`); the wire must stay byte-identical
    /// to the stateless oracle's and to the recursive walker's at every
    /// step, across rewinds, branch switches and replays.
    #[test]
    fn the_merged_class_leaf_matches_the_stateless_wire() {
        let artifact = artifact("json");
        let entry = artifact.entry_names()[0].to_string();
        let texts = [
            "",
            "{",
            "}",
            "[",
            "]",
            "\"",
            ":",
            ",",
            " ",
            "\\",
            "k",
            "e",
            "y",
            "v",
            "a",
            "l",
            "u",
            "1",
            "0",
            "-",
            ".",
            "+",
            "t",
            "r",
            "f",
            "s",
            "n",
            "true",
            "false",
            "null",
            "2",
            "3",
            "key",
            "\"key\"",
            "value",
            "\\\"",
            "\\u0041\"",
            "\u{00e9}\"",
            "\u{4e2d}\"",
            "\u{1F600}\"",
            "zz000000",
        ];
        let vocab: Vec<Token> = texts
            .iter()
            .enumerate()
            .map(|(i, text)| Token {
                id: 1 + i as u64,
                text: (*text).to_string(),
            })
            .collect();
        let stateless = MaskEmitter::new(TokenOracle::new(&artifact, &entry, vocab.clone()));
        let mut session =
            SessionOracle::new(artifact.clone(), &entry, vocab.clone()).expect("session opens");
        assert!(
            session.machine_eligible,
            "the json artifact takes the machine"
        );
        let mut walker =
            SessionOracle::new(artifact.clone(), &entry, vocab.clone()).expect("session opens");
        walker.machine_eligible = false;

        // The trajectory: the ws* repetition (a merged class Alternative
        // body) is bulk-scanned on every step, and the frontier resumes.
        let mut prefix = String::new();
        let bulks0 = session.frontier.class_rep_bulks;
        for (step, ch) in BENCH_DOC.chars().take(40).enumerate() {
            let want = stateless.mask_for(&prefix).to_wire();
            let got = session.mask_for(&prefix).to_wire();
            let walked = walker.mask_for(&prefix).to_wire();
            assert_eq!(
                got, want,
                "the merged-leaf wire diverged at step {step} ({prefix:?})"
            );
            assert_eq!(
                got, walked,
                "the merged-leaf wire diverged from the walker at step {step} ({prefix:?})"
            );
            prefix.push(ch);
        }
        assert!(
            session.frontier.class_rep_bulks > bulks0,
            "the trajectory bulk-scans the ws* class repetition"
        );
        assert!(
            session.machine_resumes > 0,
            "the trajectory resumes from the frontier"
        );

        // Exponent and escape prefixes reach the merged Alternative
        // leaves that are not repetition bodies (`e/E`; the hex-digit
        // run), plus the number sign `Maybe` repetition; rewinds and
        // branch switches drop the frontier and must agree throughout.
        let switches = [
            "1e",
            "1e+",
            "1.5E-2",
            "1e+05",
            "{\"k\": 1e",
            "\"\\u00",
            "{\"key\": 1, \"value\": [10, 20",
            "{\"key\": 2",
            "{\"key\": t",
            "1E+",
            "1e5",
            "-1.5e-3",
            "",
            "{",
            "{\"key\": 1",
        ];
        for switch in switches {
            let want = stateless.mask_for(switch).to_wire();
            let got = session.mask_for(switch).to_wire();
            let walked = walker.mask_for(switch).to_wire();
            assert_eq!(
                got, want,
                "the merged-leaf wire diverged after a switch at {switch:?}"
            );
            assert_eq!(
                got, walked,
                "the merged-leaf wire diverged from the walker at {switch:?}"
            );
            let again = session.mask_for(switch).to_wire();
            assert_eq!(again, want, "the replay at {switch:?} diverged");
        }
        assert!(
            session.frontier.class_leaves > 0,
            "an exponent prefix evaluates a merged Alternative leaf"
        );
    }

    /// Differential pin (rs#1168): a long string run advanced token by token
    /// — the named string-span scan resumes from the previous step's clean
    /// EOF stop — must equal the whole-prefix step at every step, and the
    /// stateless oracle at checkpoints, through the opening quote, interior,
    /// an escape (including an escape truncated at the end), and the close.
    #[test]
    fn the_advance_step_through_a_long_string_run_matches_the_wire() {
        let artifact = artifact("json");
        let entry = artifact.entry_names()[0].to_string();
        let texts = ["\"", "a", "\\", "u", "0", "4", "1"];
        let vocab: Vec<Token> = texts
            .iter()
            .enumerate()
            .map(|(i, text)| Token {
                id: 1 + i as u64,
                text: (*text).to_string(),
            })
            .collect();
        let stateless = MaskEmitter::new(TokenOracle::new(&artifact, &entry, vocab.clone()));
        let mut session =
            SessionOracle::new(artifact.clone(), &entry, vocab.clone()).expect("session opens");
        let bytes = session.trie.word_count * 4;
        let mut out = vec![0u8; bytes];
        let mut whole = vec![0u8; bytes];
        let mut prefix = String::new();

        // The opening quote, a 300-char interior run, then a truncated
        // escape (`\u0`), and a complete `\u0041` escape, more interior,
        // and the closing quote.
        let mut tokens: Vec<&str> = vec!["\""];
        tokens.extend(std::iter::repeat_n("a", 300));
        tokens.extend(["\\", "u", "0"]);
        tokens.extend(["\\", "u", "0", "0", "4", "1"]);
        tokens.extend(std::iter::repeat_n("a", 40));
        tokens.push("\"");
        let last = tokens.len() - 1;

        for (step, token) in tokens.iter().enumerate() {
            let _ = session.mask_advance_into(token, &mut out);
            prefix.push_str(token);
            let needed = session.mask_for_wire_into(&prefix, &mut whole);
            assert_eq!(needed, bytes);
            assert_eq!(
                out,
                whole,
                "advance vs whole-prefix diverged at step {step} ({} bytes)",
                prefix.len()
            );
            if step % 64 == 0 || step == last || step == 300 || step == 303 {
                let want = stateless.mask_for(&prefix).to_wire();
                assert_eq!(
                    out,
                    want,
                    "advance vs stateless diverged at step {step} ({} bytes)",
                    prefix.len()
                );
            }
        }
    }

    /// Differential pin (rs#1168): the incremental token step
    /// (`mask_advance_into`) must return the same wire as the whole-prefix
    /// `mask_for_wire_into` and the stateless oracle at every step of a
    /// generation — byte tokens as the bench drives them and multi-character
    /// tokens — and must agree across rewinds, branch switches and replays.
    /// A short buffer is refused without advancing the prefix; the empty
    /// token does not move the prefix.
    #[test]
    fn the_advance_step_matches_the_stateless_wire_across_tokens_and_rewinds() {
        let artifact = artifact("json");
        let entry = artifact.entry_names()[0].to_string();
        let texts = [
            "", "{", "}", "[", "]", "\"", ":", ",", " ", "\\", "k", "e", "y", "v", "a", "l", "u",
            "1", "0", "-", ".", "t", "r", "f", "s", "n", "true", "false", "null", "2", "3", "key",
            "\"key\"", "value", "zz000000",
        ];
        let vocab: Vec<Token> = texts
            .iter()
            .enumerate()
            .map(|(i, text)| Token {
                id: 1 + i as u64,
                text: (*text).to_string(),
            })
            .collect();
        let stateless = MaskEmitter::new(TokenOracle::new(&artifact, &entry, vocab.clone()));
        let mut session =
            SessionOracle::new(artifact.clone(), &entry, vocab.clone()).expect("session opens");
        let bytes = session.trie.word_count * 4;
        let mut out = vec![0u8; bytes];
        let mut prefix = String::new();

        // Byte tokens over the bench trajectory: each step advances by the
        // one-character token and must equal the stateless wire at prefix+ch
        // and the session's own whole-prefix step.
        for (step, ch) in BENCH_DOC.chars().take(40).enumerate() {
            let token = ch.to_string();
            let needed = session.mask_advance_into(&token, &mut out);
            assert_eq!(needed, bytes);
            prefix.push(ch);
            let want = stateless.mask_for(&prefix).to_wire();
            assert_eq!(
                out, want,
                "advance wire diverged at step {step} ({prefix:?})"
            );
            let mut whole = vec![0u8; bytes];
            session.mask_for_wire_into(&prefix, &mut whole);
            assert_eq!(
                whole, out,
                "advance vs whole-prefix step diverged at {prefix:?}"
            );
        }

        // Multi-character tokens: the wire must agree with the stateless
        // oracle at each extended prefix (whether it allows something or not).
        for token in [
            "true", "key", "\"key\"", "value", "false", "null", "zz000000", "1e5",
        ] {
            let _ = session.mask_advance_into(token, &mut out);
            prefix.push_str(token);
            let want = stateless.mask_for(&prefix).to_wire();
            assert_eq!(out, want, "multi-char advance diverged at {prefix:?}");
        }

        // The empty token: the mask at the current prefix, unchanged.
        let _ = session.mask_advance_into("", &mut out);
        assert_eq!(
            out,
            stateless.mask_for(&prefix).to_wire(),
            "empty-token advance diverged"
        );

        // A short buffer is refused WITHOUT advancing the prefix; the retry
        // with the full buffer is the mask at prefix + token.
        let mut short = vec![0xAAu8; bytes - 1];
        let needed = session.mask_advance_into(" ", &mut short);
        assert_eq!(needed, bytes);
        assert!(
            short.iter().all(|&b| b == 0xAA),
            "a short buffer is not touched"
        );
        let _ = session.mask_advance_into(" ", &mut out);
        prefix.push(' ');
        assert_eq!(
            out,
            stateless.mask_for(&prefix).to_wire(),
            "the refused advance moved the prefix"
        );

        // Rewinds and branch switches through the whole-prefix step drop the
        // held frontier; advancing from the new prefix must agree again.
        for switch in ["{\"key\": 1, \"v", "{\"key\": 2", "", "{", "{\"key\": 1"] {
            let got = session.mask_for(switch).to_wire();
            assert_eq!(
                got,
                stateless.mask_for(switch).to_wire(),
                "rewind {switch:?} diverged"
            );
        }
        prefix.clear();
        prefix.push_str("{\"key\": 1");
        let got = session.mask_for(&prefix).to_wire();
        assert_eq!(got, stateless.mask_for(&prefix).to_wire());
        for token in [
            ",", " ", "\"", "v", "a", "l", "u", "e", "\"", ":", " ", "[", "1", "0",
        ] {
            let _ = session.mask_advance_into(token, &mut out);
            prefix.push_str(token);
            let want = stateless.mask_for(&prefix).to_wire();
            assert_eq!(out, want, "advance after rewind diverged at {prefix:?}");
        }
    }

    /// Compile an inline PARG grammar source into an artifact (rs#1229
    /// tests): the engine's own compiler, so the forced-token tests can
    /// pin grammars whose fixed literals are per-character terminals —
    /// the mask oracle allows sub-token splits of them.
    fn compiled_artifact(source: &str) -> PargArtifact {
        let value = crate::parg::frontend::envelope::compile_source(source)
            .expect("the test grammar compiles");
        PargArtifact::from_json(&serde_json::to_string(&value).expect("serializes"))
            .expect("the compiled envelope loads")
    }

    /// The character-wise longest common prefix of a set of token texts.
    fn common_prefix(texts: &[String]) -> String {
        let Some(shortest) = texts.iter().min_by_key(|t| t.chars().count()) else {
            return String::new();
        };
        let mut out = String::new();
        for (i, ch) in shortest.chars().enumerate() {
            if texts.iter().all(|t| t.chars().nth(i) == Some(ch)) {
                out.push(ch);
            } else {
                break;
            }
        }
        out
    }

    /// The forced-token step (rs#1229): from the empty prefix a grammar
    /// with fixed per-character literals forces its literal run as a
    /// sequence of vocabulary tokens, stops at the branching state with
    /// that state's plain mask wire (byte-identical to the stateless
    /// oracle), is maximal (a second step appends nothing), reports the
    /// forced char prefix and count, caps at `max_forced` (truncated)
    /// without dropping the mask or the prefix, and refuses a short
    /// buffer without advancing.
    #[test]
    fn the_forced_step_appends_a_forced_run_and_keeps_the_wire_identical() {
        let artifact = compiled_artifact(
            "grammar ForcedTest version \"1.0.0\" edition 2 {\n\
             main = \"{\" %x22 \"n\" \"a\" \"m\" \"e\" %x22 \":\" \" \" value \"}\"\n\
             value = %x22 \"h\" \"i\" %x22 / %x30-39\n\
             entry main: main\n\
             }\n",
        );
        let vocab: Vec<Token> = [
            (1, "{"),
            (2, "\""),
            (3, "name"),
            (4, "\"name\""),
            (5, ":"),
            (6, " "),
            (7, "hi"),
            (8, "h"),
            (9, "i"),
            (10, "0"),
            (11, "5"),
            (12, "}"),
            (13, "name\""),
            (14, "\"name"),
            (15, ": "),
            (16, "\"hi\""),
            (17, ""),
        ]
        .into_iter()
        .map(|(id, text)| Token {
            id,
            text: text.to_string(),
        })
        .collect();
        let stateless = MaskEmitter::new(TokenOracle::new(&artifact, "main", vocab.clone()));
        let mut session =
            SessionOracle::new(artifact.clone(), "main", vocab.clone()).expect("session opens");
        let bytes = session.wire_len();
        let mut out = vec![0u8; bytes];

        // From the empty prefix the grammar forces `{"name": `: six
        // forced states, tokenized canonically (greedy longest-match over
        // the accumulated forced bytes) into three tokens: `{`, `"name"`
        // (spanning the `"` and `name` forced states) and `: ` (spanning
        // `:` and ` `).
        let run = session
            .mask_advance_forced_into("", 64, &mut out)
            .expect("the buffer fits");
        assert_eq!(run.tokens, vec![1, 4, 15]);
        assert_eq!(run.text, "{\"name\": ");
        assert_eq!(run.count, 3);
        assert!(!run.truncated);
        // Charged against the step it replaces: one mask build per forced
        // state (`{`, `"`, `name`, `"`, `:`, ` `) plus the branching state
        // the run ends at — the seven states a plain decoder would mask.
        assert_eq!(session.forced_fills(), 7);
        assert_eq!(session.last_text, "{\"name\": ");
        let want = stateless.mask_for("{\"name\": ").to_wire();
        assert_eq!(
            out, want,
            "the forced step's mask must be the branching state's plain wire"
        );
        let mut mask = TokenBitmask {
            words: want
                .chunks_exact(4)
                .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                .collect(),
            vocab_size: session.trie.vocab_size,
        };
        assert!(mask.is_allowed(2), "the string value can open");
        assert!(mask.is_allowed(10), "a digit value can open");
        assert!(!mask.is_allowed(12), "the closing brace is not allowed yet");
        assert!(!mask.is_allowed(1), "the object cannot reopen");
        mask.words.clear();

        // Maximal: the state after the run is branching, so another
        // forced step appends nothing and the prefix stays.
        let again = session
            .mask_advance_forced_into("", 64, &mut out)
            .expect("fits");
        assert!(again.tokens.is_empty());
        assert_eq!(again.text, "");
        assert_eq!(again.count, 0);
        assert_eq!(session.last_text, "{\"name\": ");
        assert_eq!(
            session.forced_fills(),
            8,
            "a branching state costs one build"
        );

        // The model samples the value's opening quote: the literal `hi"`
        // and the closing brace are then forced, tokenized as `hi`, `"`,
        // `}`.
        let run = session
            .mask_advance_forced_into("\"", 64, &mut out)
            .expect("fits");
        assert_eq!(run.tokens, vec![7, 2, 12]);
        assert_eq!(run.text, "hi\"}");
        assert_eq!(run.count, 3);
        assert!(!run.truncated);
        assert_eq!(session.last_text, "{\"name\": \"hi\"}");
        assert_eq!(session.forced_fills(), 13, "five states, `h` through `}}`");
        assert_eq!(
            &out[..],
            &stateless.mask_for("{\"name\": \"hi\"}").to_wire()[..],
            "the accepting state's wire"
        );
        // An accepting state forces nothing more.
        let tail = session
            .mask_advance_forced_into("", 64, &mut out)
            .expect("fits");
        assert!(tail.tokens.is_empty());
        assert!(!tail.truncated);

        // The token cap: the run stops after two tokens (mid-run), the
        // prefix and mask are at the reached state, and the next step
        // resumes the run.
        let mut capped =
            SessionOracle::new(artifact.clone(), "main", vocab.clone()).expect("session opens");
        let run = capped
            .mask_advance_forced_into("", 2, &mut out)
            .expect("fits");
        assert_eq!(run.tokens, vec![1, 4]);
        assert_eq!(run.text, "{\"name\"");
        assert_eq!(run.count, 2);
        assert!(run.truncated, "the cap stopped the run");
        assert_eq!(capped.last_text, "{\"name\"");
        assert_eq!(&out[..], &stateless.mask_for("{\"name\"").to_wire()[..]);
        let rest = capped
            .mask_advance_forced_into("", 64, &mut out)
            .expect("fits");
        assert_eq!(rest.tokens, vec![15]);
        assert_eq!(rest.text, ": ");
        assert_eq!(rest.count, 1);
        assert!(!rest.truncated);
        assert_eq!(capped.last_text, "{\"name\": ");

        // A short buffer is refused WITHOUT advancing the prefix or
        // touching the buffer.
        let mut short = vec![0xAAu8; bytes - 1];
        let mut untouched = SessionOracle::new(artifact, "main", vocab).expect("session opens");
        let needed = untouched
            .mask_advance_forced_into("", 64, &mut short)
            .expect_err("the short buffer is refused");
        assert_eq!(needed, bytes);
        assert!(short.iter().all(|&b| b == 0xAA));
        assert_eq!(untouched.last_text, "");
    }

    /// Differential pin (rs#1229): over a schema-constrained JSON walk
    /// with a vocabulary rich in multi-character tokens (and whitespace
    /// tokens), every forced run is (a) sound in its forced bytes — at
    /// every char boundary of the run all allowed tokens start with the
    /// run's next character, (b) a sequence of tokens each allowed at its
    /// own state, covering the forced text with the canonical greedy
    /// longest-match tokenization (no longer allowed token prefixes the
    /// remaining forced bytes), (c) maximal (a second forced step appends
    /// nothing), and (d) the mask written after the run is byte-identical
    /// to the stateless oracle's wire at the reached prefix, as is the
    /// mask after a model token advance that itself finds a forced run.
    /// The final plain wire is also one `mask_advance_into` chain away
    /// from the same state on a parallel session.
    #[test]
    fn the_forced_run_is_sound_and_wire_identical_over_a_schema_walk() {
        let artifact = compiled_artifact(
            "grammar SchemaTest version \"1.0.0\" edition 2 {\n\
             ws = *( %x20 / %x09 / %x0A / %x0D )\n\
             digit = %x30-39\n\
             int = %x30 / ( %x31-39 *digit )\n\
             number = [ %x2D ] int\n\
             string = %x22 *( %x20-21 / %x23-5B / %x5D-10FFFF / %x5C ( %x22 / %x5C / %x2F / %x62 / %x66 / %x6E / %x72 / %x74 / ( %x75 4*( %x30-39 / %x41-46 / %x61-66 ) ) ) ) %x22\n\
             main = ws %x7B ws %x22 %x6E %x61 %x6D %x65 %x22 ws %x3A ws string ws %x2C ws %x22 %x61 %x67 %x65 %x22 ws %x3A ws number ws %x7D ws\n\
             entry main: main\n\
             }\n",
        );
        let texts = [
            "{",
            "\"",
            ":",
            ",",
            "}",
            "age",
            "age\"",
            "\"age\"",
            "name",
            "30",
            "3",
            "0",
            "\"name\"",
            "name\"",
            "\"name\": ",
            "\"Alice\"",
            "Alice",
            "A",
            " ",
            ", ",
            ": ",
            "\"name\"",
            "\"name\":",
        ];
        let vocab: Vec<Token> = texts
            .iter()
            .enumerate()
            .map(|(i, text)| Token {
                id: 1 + i as u64,
                text: (*text).to_string(),
            })
            .collect();
        let stateless = MaskEmitter::new(TokenOracle::new(&artifact, "main", vocab.clone()));
        let text_of = |id: u64| -> &str {
            vocab
                .iter()
                .find(|t| t.id == id)
                .expect("id from the vocab")
                .text
                .as_str()
        };
        let allowed_ids = |prefix: &str| -> Vec<u64> {
            let mask = stateless.mask_for(prefix);
            (0..mask.vocab_size as u64)
                .filter(|&id| mask.is_allowed(id))
                .collect()
        };
        let mut session =
            SessionOracle::new(artifact.clone(), "main", vocab.clone()).expect("session opens");
        let mut plain =
            SessionOracle::new(artifact.clone(), "main", vocab.clone()).expect("session opens");
        let bytes = session.wire_len();
        let mut out = vec![0u8; bytes];
        let mut plain_out = vec![0u8; bytes];
        let mut after = vec![0u8; bytes];
        let mut prefix = String::new();
        let mut forced_runs = 0usize;
        let mut forced_tokens = 0usize;

        let check_run = |session: &mut SessionOracle,
                         out: &mut Vec<u8>,
                         after: &mut Vec<u8>,
                         base: &str,
                         run: &ForcedRun,
                         forced_runs: &mut usize,
                         forced_tokens: &mut usize| {
            assert_eq!(run.count, run.tokens.len());
            // Forced-prefix soundness: at every char boundary of the run
            // the allowed tokens all start with the same next character,
            // and it is the run's next character (a branching state would
            // have ended the run there).
            for (k, _) in run.text.char_indices() {
                let state = format!("{base}{}", &run.text[..k]);
                let ids_k = allowed_ids(&state);
                let texts_k: Vec<String> = ids_k
                    .iter()
                    .map(|&i| text_of(i).to_string())
                    .filter(|t| !t.is_empty())
                    .collect();
                if texts_k.is_empty() {
                    continue;
                }
                let lcp_k = common_prefix(&texts_k);
                let next = run.text[k..].chars().next().expect("char boundary");
                assert!(
                    lcp_k.starts_with(next),
                    "the forced run continues with {next:?} at {state:?} but the allowed tokens share only {lcp_k:?}"
                );
            }
            let mut at = base.to_string();
            let mut offset = 0usize;
            for &id in &run.tokens {
                let ids_here = allowed_ids(&at);
                assert!(
                    ids_here.contains(&id),
                    "forced token {id} ({:?}) is not allowed at {at:?}",
                    text_of(id)
                );
                let rest = &run.text[offset..];
                let piece = text_of(id);
                assert!(
                    rest.starts_with(piece),
                    "forced token {id} ({piece:?}) does not continue the forced text {rest:?} at {at:?}"
                );
                // Canonical tokenization: the emitted token is the longest
                // allowed vocabulary token that prefixes the remaining
                // forced bytes.
                for &other in &ids_here {
                    let otext = text_of(other);
                    assert!(
                        !(otext.len() > piece.len() && rest.starts_with(otext)),
                        "forced token {id} ({piece:?}) is not the longest allowed token prefixing {rest:?} at {at:?}: {other} ({otext:?})"
                    );
                }
                at.push_str(piece);
                offset += piece.len();
            }
            assert_eq!(
                offset,
                run.text.len(),
                "the tokens must cover the forced text"
            );
            assert_eq!(at, format!("{base}{}", run.text));
            assert_eq!(session.last_text, at);
            assert_eq!(
                &out[..],
                &stateless.mask_for(&at).to_wire()[..],
                "the forced step's wire diverged at {at:?}"
            );
            let probe = session
                .mask_advance_forced_into("", 64, after)
                .expect("fits");
            assert!(
                probe.tokens.is_empty(),
                "the forced run at {base:?} was not maximal: {probe:?}"
            );
            if !run.tokens.is_empty() {
                *forced_runs += 1;
                *forced_tokens += run.tokens.len();
            }
        };

        for _step in 0..12 {
            let ids = allowed_ids(&prefix);
            if ids.is_empty() {
                break;
            }
            let run = session
                .mask_advance_forced_into("", 64, &mut out)
                .expect("fits");
            check_run(
                &mut session,
                &mut out,
                &mut after,
                &prefix,
                &run,
                &mut forced_runs,
                &mut forced_tokens,
            );
            let base = session.last_text.clone();
            let ids = allowed_ids(&base);
            let Some(&pick) = ids.iter().find(|&&id| !text_of(id).is_empty()) else {
                break;
            };
            let picked = text_of(pick).to_string();
            let after_token = format!("{base}{picked}");
            let run2 = session
                .mask_advance_forced_into(&picked, 64, &mut out)
                .expect("fits");
            check_run(
                &mut session,
                &mut out,
                &mut after,
                &after_token,
                &run2,
                &mut forced_runs,
                &mut forced_tokens,
            );
            // The same state reached through the plain advance chain: the
            // forced step's wire must be byte-identical to it too.
            let _ = plain.mask_for_wire_into(&base, &mut plain_out);
            for token in
                std::iter::once(picked.as_str()).chain(run2.tokens.iter().map(|&id| text_of(id)))
            {
                let _ = plain.mask_advance_into(token, &mut plain_out);
            }
            assert_eq!(
                out, plain_out,
                "the forced wire diverged from the plain advance chain at {:?}",
                session.last_text
            );
            prefix = session.last_text.clone();
        }
        assert!(
            forced_runs > 0 && forced_tokens > 0,
            "the schema walk must find forced runs"
        );

        // A rewind through the whole-prefix step drops the held state; the
        // forced step from the rewound prefix agrees with the stateless wire.
        for switch in ["{\"name\": \"", "{\"name\"", "", "{"] {
            let _ = session.mask_for(switch);
            let run = session
                .mask_advance_forced_into("", 64, &mut out)
                .expect("fits");
            let at = format!("{switch}{}", run.text);
            assert_eq!(session.last_text, at);
            assert_eq!(&out[..], &stateless.mask_for(&at).to_wire()[..]);
        }
    }

    /// The shared open path (`SessionOracle::open_wire`) and the vocabulary
    /// wire decoder (`parse_token_wire`): the C ABI and the compiled
    /// bindings build the same session from the same wire forms (rs#1168
    /// floor), with the C ABI's error messages kept.
    #[test]
    fn open_wire_and_parse_token_wire_build_the_same_session() {
        let raw = include_str!("../../benchmarks/published/json-artifact.json");
        let vocab = bench_vocab(280);
        let wire = serde_json::to_string(
            &vocab
                .iter()
                .map(|t| serde_json::json!({"id": t.id, "text": t.text}))
                .collect::<Vec<_>>(),
        )
        .expect("vocab wire encodes");
        let mut from_wire =
            SessionOracle::open_wire(raw, Some("main"), Some(&wire)).expect("opens from wire");
        let artifact = PargArtifact::from_json(raw).expect("artifact");
        let mut direct =
            SessionOracle::new(artifact, "main", vocab.clone()).expect("opens directly");
        for prefix in ["", "{", "{\"key\": 1, \"v", "{\"key\": 1, \"value\": [10, "] {
            assert_eq!(
                from_wire.mask_for(prefix).to_wire(),
                direct.mask_for(prefix).to_wire(),
                "the wire-open session diverged at {prefix:?}"
            );
        }

        // The derived vocabulary (ids 1..n over the artifact's terminals)
        // and the default entry.
        let mut derived = SessionOracle::open_wire(raw, None, None).expect("derived opens");
        let artifact = PargArtifact::from_json(raw).expect("artifact");
        let default_entry = artifact
            .default_entry()
            .or_else(|| artifact.entry_names().first().copied())
            .expect("entry")
            .to_string();
        let terminals: Vec<Token> = artifact
            .terminal_vocabulary()
            .into_iter()
            .enumerate()
            .map(|(index, text)| Token {
                id: (index + 1) as u64,
                text,
            })
            .collect();
        let mut expected =
            SessionOracle::new(artifact, &default_entry, terminals).expect("expected");
        assert_eq!(
            derived.mask_for("{\"key").to_wire(),
            expected.mask_for("{\"key").to_wire()
        );

        // The C ABI's error strings.
        assert_eq!(
            parse_token_wire("{}").unwrap_err(),
            "vocabulary json must be an array"
        );
        assert_eq!(
            parse_token_wire("[]").unwrap_err(),
            "vocabulary json must be a non-empty array"
        );
        assert_eq!(
            parse_token_wire("[{\"id\": 1, \"text\": \"a\"}, {\"id\": 1, \"text\": \"b\"}]")
                .unwrap_err(),
            "vocabulary json has duplicate token ids"
        );
        assert_eq!(
            parse_token_wire("[{\"id\": \"x\", \"text\": \"a\"}]").unwrap_err(),
            "vocabulary[0] lacks a u64 \"id\""
        );
        assert!(SessionOracle::open_wire(raw, Some("nope"), None)
            .err()
            .is_some_and(|message| message.contains("unknown entry")));
        assert!(SessionOracle::open_wire("not json", None, None).is_err());
    }

    /// Pin (rs#1206): the streaming vocabulary-wire decode keeps the
    /// `Value` walk's answers on the awkward wires — unknown fields, a
    /// non-object item, field order, duplicate keys (the last wins), a
    /// float/negative id, unsorted ids, a missing text, malformed JSON —
    /// and the already-decoded `open_with_vocab` path opens the same
    /// session with the same error strings as `open_wire`.
    #[test]
    fn parse_token_wire_keeps_the_value_walk_answers() {
        assert_eq!(
            parse_token_wire("[{\"id\": \"x\", \"text\": \"a\"}]").unwrap_err(),
            "vocabulary[0] lacks a u64 \"id\""
        );
        assert_eq!(
            parse_token_wire("[{\"id\": 1.0, \"text\": \"a\"}]").unwrap_err(),
            "vocabulary[0] lacks a u64 \"id\""
        );
        assert_eq!(
            parse_token_wire("[{\"id\": -1, \"text\": \"a\"}]").unwrap_err(),
            "vocabulary[0] lacks a u64 \"id\""
        );
        assert_eq!(
            parse_token_wire("[{\"id\": 1}]").unwrap_err(),
            "vocabulary[0] lacks a string \"text\""
        );
        assert_eq!(
            parse_token_wire("[{\"id\": 1, \"text\": 2}]").unwrap_err(),
            "vocabulary[0] lacks a string \"text\""
        );
        assert_eq!(
            parse_token_wire("[1]").unwrap_err(),
            "vocabulary[0] lacks a u64 \"id\""
        );
        assert_eq!(
            parse_token_wire("{\"id\": 1, \"text\": \"a\"}").unwrap_err(),
            "vocabulary json must be an array"
        );
        assert!(parse_token_wire("[{\"id\": 1,")
            .unwrap_err()
            .starts_with("vocabulary json error:"));
        // Unknown fields are ignored, any field order parses, and a
        // repeated key's last value wins (the ordered-map Value answer).
        let parsed = parse_token_wire(
            "[{\"text\": \"b\", \"extra\": {\"k\": [1, 2]}, \"id\": 2, \"id\": 3}]",
        )
        .expect("unknown fields are ignored");
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].id, 3);
        assert_eq!(parsed[0].text, "b");
        // Out-of-order ids sort; duplicates refuse after the sort.
        let parsed =
            parse_token_wire("[{\"id\": 5, \"text\": \"e\"}, {\"id\": 2, \"text\": \"b\"}]")
                .expect("unsorted ids sort");
        assert_eq!(parsed.iter().map(|t| t.id).collect::<Vec<_>>(), vec![2, 5]);
        assert_eq!(
            parse_token_wire(
                "[{\"id\": 5, \"text\": \"e\"}, {\"id\": 2, \"text\": \"b\"}, {\"id\": 5, \"text\": \"f\"}]"
            )
            .unwrap_err(),
            "vocabulary json has duplicate token ids"
        );

        // The direct-vocabulary open matches the wire open.
        let raw = include_str!("../../benchmarks/published/json-artifact.json");
        let vocab = bench_vocab(64);
        let wire = serde_json::to_string(
            &vocab
                .iter()
                .map(|t| serde_json::json!({"id": t.id, "text": t.text}))
                .collect::<Vec<_>>(),
        )
        .expect("the vocabulary wire encodes");
        let mut from_wire =
            SessionOracle::open_wire(raw, Some("main"), Some(&wire)).expect("wire opens");
        let mut direct =
            SessionOracle::open_with_vocab(raw, Some("main"), vocab).expect("direct opens");
        assert_eq!(direct.wire_len(), from_wire.wire_len());
        for prefix in ["", "{", "{\"key\": 1,"] {
            assert_eq!(
                direct.mask_for(prefix).to_wire(),
                from_wire.mask_for(prefix).to_wire(),
                "the direct open diverged at {prefix:?}"
            );
        }
        assert_eq!(
            SessionOracle::open_with_vocab(raw, Some("nope"), Vec::new())
                .err()
                .unwrap(),
            SessionOracle::open_wire(raw, Some("nope"), None)
                .err()
                .unwrap()
        );
        assert_eq!(
            SessionOracle::open_with_vocab("not json", None, Vec::new())
                .err()
                .unwrap(),
            SessionOracle::open_wire("not json", None, None)
                .err()
                .unwrap()
        );
    }

    /// The children of a trie node, in the trie's own order.
    fn trie_children(trie: &QuotientTrie, node_idx: usize) -> Vec<usize> {
        let node = &trie.nodes[node_idx];
        (node.child_start as usize..node.child_end as usize)
            .map(|idx| trie.children[idx] as usize)
            .collect()
    }

    /// The node a token's quotient key path reaches.
    fn trie_node_for_token(trie: &QuotientTrie, equiv: &CharEquiv, text: &str) -> usize {
        let mut node = 0usize;
        for ch in text.chars() {
            let (rep, edge_ascii, edge_non_ascii) = equiv.key_props(equiv.key_of(ch));
            node = trie_children(trie, node)
                .into_iter()
                .find(|&child| {
                    let n = &trie.nodes[child];
                    n.rep == rep && n.edge_ascii == edge_ascii && n.edge_non_ascii == edge_non_ascii
                })
                .unwrap_or_else(|| {
                    panic!("no child for {:?} on {text:?}", ch);
                });
        }
        node
    }

    /// Pin (rs#1206): the single-pass quotient trie build produces the
    /// same trie the original insertion-order build did. Every token
    /// reaches a node whose exact range holds its id; every node's exact
    /// range sits at the start of its subtree range, the subtree range is
    /// the exact range plus the children's subtree ranges in order, and
    /// the subtree character bitset is the OR of the characters below the
    /// node (the definition the insertion-order propagation implemented).
    /// The awkward words cover: an empty token text, two ids sharing one
    /// text, class-collapsed edges (several characters on one edge),
    /// non-ASCII tokens of all three UTF-8 lengths, and ids out of order.
    #[test]
    fn the_quotient_trie_build_matches_the_token_sets() {
        let raw = include_str!("../../benchmarks/published/json-artifact.json");
        let artifact = PargArtifact::from_json(raw).expect("the bench artifact loads");
        let entry = artifact.default_entry().unwrap_or("main").to_string();
        let mut vocab = vec![
            Token {
                id: 7,
                text: String::new(),
            },
            Token {
                id: 2,
                text: "a".into(),
            },
            Token {
                id: 9,
                text: "a".into(),
            },
            Token {
                id: 1,
                text: "ab".into(),
            },
            Token {
                id: 4,
                text: "b".into(),
            },
            Token {
                id: 3,
                text: "zz000001".into(),
            },
            Token {
                id: 8,
                text: "zz000002".into(),
            },
            Token {
                id: 5,
                text: "\u{00e9}".into(),
            },
            Token {
                id: 6,
                text: "\u{4e2d}x".into(),
            },
            Token {
                id: 10,
                text: "\u{1F600}y".into(),
            },
            Token {
                id: 11,
                text: "1".into(),
            },
            Token {
                id: 12,
                text: "2".into(),
            },
        ];
        for i in 0..80 {
            vocab.push(Token {
                id: 100 + i as u64,
                text: format!("q{i:03}"),
            });
        }
        let opened =
            SessionOracle::new(artifact.clone(), &entry, vocab.clone()).expect("session opens");
        let equiv = CharEquiv::from_grammar(&opened.decoded.grammar);
        let trie = &opened.trie;

        // Every token's key path exists and lands on a node whose exact
        // range holds the token id; the exact ranges partition the table.
        for tok in &vocab {
            let node = trie_node_for_token(trie, &equiv, &tok.text);
            let n = &trie.nodes[node];
            assert!(
                trie.token_ids[n.exact_start as usize..n.exact_end as usize].contains(&tok.id),
                "token {} ({:?}) not in its node's exact range",
                tok.id,
                tok.text
            );
        }
        let exact_entries: usize = trie
            .nodes
            .iter()
            .map(|n| (n.exact_end - n.exact_start) as usize)
            .sum();
        assert_eq!(
            exact_entries,
            vocab.len(),
            "every token id sits in one exact range"
        );

        // Range nesting and contiguity.
        for (idx, node) in trie.nodes.iter().enumerate() {
            let exact = node.exact_start as usize..node.exact_end as usize;
            let sub = node.sub_start as usize..node.sub_end as usize;
            assert!(sub.start <= exact.start && exact.end <= sub.end);
            let mut cursor = exact.end;
            for child in trie_children(trie, idx) {
                let c = &trie.nodes[child];
                assert_eq!(
                    c.sub_start as usize, cursor,
                    "node {idx}: child subtree not contiguous with its parent"
                );
                cursor = c.sub_end as usize;
            }
            assert_eq!(cursor, sub.end, "node {idx}: subtree range mismatch");
        }
        assert_eq!(trie.nodes[0].sub_start, 0);
        assert_eq!(trie.nodes[0].sub_end as usize, vocab.len());

        // The expected subtree character bitsets: direct edge characters,
        // then folded bottom-up through the tree.
        let mut direct: Vec<([u64; 2], bool)> = vec![([0, 0], false); trie.nodes.len()];
        for tok in &vocab {
            let mut node = 0usize;
            for ch in tok.text.chars() {
                if ch.is_ascii() {
                    let b = ch as u8;
                    direct[node].0[(b >> 6) as usize] |= 1u64 << (b & 63);
                } else {
                    direct[node].1 = true;
                }
                let (rep, edge_ascii, edge_non_ascii) = equiv.key_props(equiv.key_of(ch));
                node = trie_children(trie, node)
                    .into_iter()
                    .find(|&child| {
                        let n = &trie.nodes[child];
                        n.rep == rep
                            && n.edge_ascii == edge_ascii
                            && n.edge_non_ascii == edge_non_ascii
                    })
                    .expect("the key path exists");
            }
        }
        fn fold(
            idx: usize,
            trie: &QuotientTrie,
            direct: &[([u64; 2], bool)],
            acc: &mut [([u64; 2], bool)],
        ) {
            let (mut bits, mut non_ascii) = direct[idx];
            for child in trie_children(trie, idx) {
                fold(child, trie, direct, acc);
                bits[0] |= acc[child].0[0];
                bits[1] |= acc[child].0[1];
                non_ascii |= acc[child].1;
            }
            acc[idx] = (bits, non_ascii);
        }
        let mut acc = vec![([0, 0], false); trie.nodes.len()];
        fold(0, trie, &direct, &mut acc);
        for (idx, node) in trie.nodes.iter().enumerate() {
            assert_eq!(
                node.sub_ascii, acc[idx].0,
                "node {idx}: subtree ASCII bitset mismatch"
            );
            assert_eq!(
                node.sub_has_non_ascii, acc[idx].1,
                "node {idx}: subtree non-ASCII flag mismatch"
            );
        }

        // The wire is the stateless oracle's across the awkward tokens.
        let stateless = MaskEmitter::new(TokenOracle::new(&artifact, &entry, vocab.clone()));
        let mut session =
            SessionOracle::new(artifact.clone(), &entry, vocab.clone()).expect("session opens");
        for prefix in [
            "",
            "a",
            "\"a",
            "\"ab",
            "\"b",
            "\"zz000001",
            "\"q000",
            "1",
            "\"\\u00e9",
            "\"\\u4e2d",
            "{\"key\": t",
        ] {
            assert_eq!(
                session.mask_for(prefix).to_wire(),
                stateless.mask_for(prefix).to_wire(),
                "the quotient-trie wire diverged at {prefix:?}"
            );
        }
    }

    /// Pin (rs#1206): the subtree masks open EMPTY and build lazily on the
    /// first mark of a 64+-token subtree — the open no longer allocates a
    /// dense mask per shallow subtree. The mark sets exactly the subtree's
    /// token bits, the built mask is cached and reused, a small subtree is
    /// marked in place without caching, and the session's wires stay
    /// byte-identical to the stateless oracle across the walk.
    #[test]
    fn the_lazy_subtree_masks_match_the_token_sets() {
        let raw = include_str!("../../benchmarks/published/json-artifact.json");
        let artifact = PargArtifact::from_json(raw).expect("the bench artifact loads");
        let entry = artifact.default_entry().unwrap_or("main").to_string();
        let mut vocab = bench_vocab(280);
        // Enough fillers under one class-collapsed subtree to cross the
        // 64-token lazy-mask threshold below the root.
        for i in 0..100u64 {
            vocab.push(Token {
                id: 200_000 + i,
                text: format!("zz0001{i:02}"),
            });
        }
        let stateless = MaskEmitter::new(TokenOracle::new(&artifact, &entry, vocab.clone()));
        let mut session =
            SessionOracle::new(artifact.clone(), &entry, vocab.clone()).expect("session opens");
        assert_eq!(
            session
                .trie
                .nodes
                .iter()
                .filter(|n| n.precomp_mask.is_some())
                .count(),
            0,
            "the trie opens with no subtree masks"
        );

        // A non-root 64+-token subtree: its first mark sets the subtree's
        // bits and caches the dense mask; the cached mark sets the same.
        let big = session
            .trie
            .nodes
            .iter()
            .enumerate()
            .find(|&(idx, n)| idx != 0 && (n.sub_end - n.sub_start) >= 64)
            .map(|(idx, _)| idx)
            .expect("the vocabulary has a 64+-token subtree below the root");
        let big_range =
            session.trie.nodes[big].sub_start as usize..session.trie.nodes[big].sub_end as usize;
        let word_count = session.trie.word_count;
        let mut big_expected = vec![0u32; word_count];
        for &id in &session.trie.token_ids[big_range] {
            let i = id as usize;
            big_expected[i / 32] |= 1u32 << (i % 32);
        }
        let mut words = vec![0u32; word_count];
        {
            let mut sink = MaskWords::untracked(&mut words);
            session.trie.mark_subtree(big, &mut sink);
        }
        assert_eq!(words, big_expected, "the first mark sets the subtree bits");
        assert!(
            session.trie.nodes[big].precomp_mask.is_some(),
            "the dense mask is cached on the node"
        );
        words.fill(0);
        {
            let mut sink = MaskWords::untracked(&mut words);
            session.trie.mark_subtree(big, &mut sink);
        }
        assert_eq!(words, big_expected, "the cached mask sets the same bits");

        // A small subtree is marked in place and stays uncached.
        let small = session
            .trie
            .nodes
            .iter()
            .enumerate()
            .find(|&(idx, n)| {
                idx != 0 && (n.sub_end - n.sub_start) > 0 && (n.sub_end - n.sub_start) < 64
            })
            .map(|(idx, _)| idx)
            .expect("the vocabulary has a small subtree");
        let small_range = session.trie.nodes[small].sub_start as usize
            ..session.trie.nodes[small].sub_end as usize;
        let mut small_expected = vec![0u32; word_count];
        for &id in &session.trie.token_ids[small_range] {
            let i = id as usize;
            small_expected[i / 32] |= 1u32 << (i % 32);
        }
        let mut words = vec![0u32; word_count];
        {
            let mut sink = MaskWords::untracked(&mut words);
            session.trie.mark_subtree(small, &mut sink);
        }
        assert_eq!(
            words, small_expected,
            "the small subtree mark sets its bits"
        );
        assert!(
            session.trie.nodes[small].precomp_mask.is_none(),
            "a small subtree stays uncached"
        );

        // The session's wires stay the stateless oracle's across the walk.
        for prefix in ["", "\"", "\"zz", "\"a", "{\"key\": \"z", "\"\\u00"] {
            assert_eq!(
                session.mask_for(prefix).to_wire(),
                stateless.mask_for(prefix).to_wire(),
                "the lazy subtree mask wire diverged at {prefix:?}"
            );
        }
    }

    /// The benchmark trajectory's prefixes followed by branches and
    /// rewinds (rs#1207): the tracked-wire differential walk.
    fn tracked_walk_prefixes() -> Vec<String> {
        let mut prefixes = Vec::new();
        let mut prefix = String::new();
        prefixes.push(prefix.clone());
        for ch in BENCH_DOC.chars().take(28) {
            prefix.push(ch);
            prefixes.push(prefix.clone());
        }
        for extra in [
            "[",
            "[{",
            "\"",
            "\"\\",
            "\"\\u00",
            "{\"key\": 1, \"v",
            "{\"key\": 2",
            "{\"key\": t",
            "",
            "\"",
            "{\"key\": \"z",
            "\"\\u00",
            "",
        ] {
            prefixes.push(extra.to_string());
        }
        prefixes
    }

    /// Differential pin (rs#1207): the tracked mask wire
    /// (`mask_for_wire_update` + `write_mask_wire`) is byte-identical to
    /// the stateless oracle's wire at every step of the trajectory walk
    /// (branches and rewinds included), reports `Unchanged` exactly when
    /// the wire repeats the previous step's, and a direct step invalidates
    /// the comparison.
    #[test]
    fn the_tracked_wire_matches_the_stateless_wire_and_reports_unchanged() {
        let raw = include_str!("../../benchmarks/published/json-artifact.json");
        let artifact = PargArtifact::from_json(raw).expect("the bench artifact loads");
        let entry = artifact.default_entry().unwrap_or("main").to_string();
        let mut vocab = bench_vocab(280);
        for (i, text) in [
            "\\\"",
            "\\u0041\"",
            "\u{00e9}\"",
            "\u{4e2d}\"",
            "\u{1F600}\"",
            "ey\": 1",
            "true",
            "false",
            "null",
            "12.34e+5",
            "-0",
        ]
        .iter()
        .enumerate()
        {
            vocab.push(Token {
                id: 100_000 + i as u64 * 7,
                text: (*text).to_string(),
            });
        }
        let stateless = MaskEmitter::new(TokenOracle::new(&artifact, &entry, vocab.clone()));
        let mut session =
            SessionOracle::new(artifact.clone(), &entry, vocab.clone()).expect("session opens");
        let prefixes = tracked_walk_prefixes();
        let mut last_wire: Option<Vec<u8>> = None;
        let mut unchanged_steps = 0usize;
        for prefix in &prefixes {
            let want = stateless.mask_for(prefix).to_wire();
            let update = session.mask_for_wire_update(prefix);
            let changed = last_wire.as_ref() != Some(&want);
            match update {
                MaskWireUpdate::Unchanged => {
                    assert!(
                        !changed,
                        "Unchanged reported at {prefix:?} where the wire changed"
                    );
                    unchanged_steps += 1;
                }
                MaskWireUpdate::Changed => {
                    assert!(
                        changed,
                        "Changed reported at {prefix:?} where the wire repeated"
                    );
                    let mut out = vec![0u8; want.len()];
                    assert_eq!(session.write_mask_wire(&mut out), want.len());
                    assert_eq!(out, want, "the tracked wire diverged at {prefix:?}");
                    last_wire = Some(out);
                }
                MaskWireUpdate::Untracked => panic!("the sparse vocabulary never untracks"),
            }
            assert_eq!(
                last_wire.as_deref(),
                Some(want.as_slice()),
                "the last emitted wire diverged at {prefix:?}"
            );
        }
        assert!(
            unchanged_steps >= 10,
            "the trajectory repeats masks ({unchanged_steps} unchanged steps)"
        );

        // A direct step invalidates the comparison: the next tracked step
        // at the same prefix reports Changed with the same wire, and once
        // re-baselined the repeated prefix is Unchanged.
        let prefix = "{\"key\": 1, \"v";
        let want = stateless.mask_for(prefix).to_wire();
        let mut direct = vec![0u8; want.len()];
        assert_eq!(session.mask_for_wire_into(prefix, &mut direct), want.len());
        assert_eq!(direct, want);
        assert_eq!(
            session.mask_for_wire_update(prefix),
            MaskWireUpdate::Changed
        );
        assert_eq!(
            session.mask_for_wire_update(prefix),
            MaskWireUpdate::Unchanged
        );
        let mut out = vec![0u8; want.len()];
        assert_eq!(session.write_mask_wire(&mut out), want.len());
        assert_eq!(out, want);
        // A short output buffer reports the wire length without writing.
        let mut tiny = [0u8; 4];
        assert_eq!(session.write_mask_wire(&mut tiny), want.len());
        assert_eq!(tiny, [0u8; 4]);

        // The tracked path after a divergence matches the stateless wire.
        let other = "{\"key\": 1, \"vz";
        let want_other = stateless.mask_for(other).to_wire();
        let update = session.mask_for_wire_update(other);
        if update == MaskWireUpdate::Changed {
            let mut out = vec![0u8; want_other.len()];
            assert_eq!(session.write_mask_wire(&mut out), want_other.len());
            assert_eq!(out, want_other, "the diverged wire diverged at {other:?}");
        } else {
            assert_eq!(want_other, want, "the diverged prefix repeats the wire");
        }
    }

    /// Differential pin (rs#1207): the tracked incremental token step
    /// (`mask_advance_wire_update`) matches the stateless wire at every
    /// trajectory step and reports `Unchanged` where the mask repeats.
    #[test]
    fn the_tracked_advance_wire_matches_the_stateless_wire() {
        let raw = include_str!("../../benchmarks/published/json-artifact.json");
        let artifact = PargArtifact::from_json(raw).expect("the bench artifact loads");
        let entry = artifact.default_entry().unwrap_or("main").to_string();
        let vocab = bench_vocab(280);
        let stateless = MaskEmitter::new(TokenOracle::new(&artifact, &entry, vocab.clone()));
        let mut session =
            SessionOracle::new(artifact.clone(), &entry, vocab.clone()).expect("session opens");
        let mut prefix = String::new();
        let mut last: Option<Vec<u8>> = None;
        let mut unchanged_steps = 0usize;
        for ch in BENCH_DOC.chars().take(28) {
            prefix.push(ch);
            let want = stateless.mask_for(&prefix).to_wire();
            let update = session.mask_advance_wire_update(&ch.to_string());
            let changed = last.as_ref() != Some(&want);
            match update {
                MaskWireUpdate::Unchanged => {
                    assert!(!changed, "Unchanged at {prefix:?} where the wire changed");
                    unchanged_steps += 1;
                }
                MaskWireUpdate::Changed => {
                    assert!(changed, "Changed at {prefix:?} where the wire repeated");
                    let mut out = vec![0u8; want.len()];
                    assert_eq!(session.write_mask_wire(&mut out), want.len());
                    assert_eq!(out, want, "the tracked advance diverged at {prefix:?}");
                    last = Some(out);
                }
                MaskWireUpdate::Untracked => panic!("the sparse vocabulary never untracks"),
            }
        }
        assert!(
            unchanged_steps >= 5,
            "the trajectory repeats masks ({unchanged_steps} unchanged advance steps)"
        );

        // The advance state stays in step with the whole-prefix step: the
        // next direct advance matches the stateless wire at the extended
        // prefix.
        let next = BENCH_DOC
            .chars()
            .nth(28)
            .expect("the trajectory has 29 chars");
        let mut out = vec![0u8; last.as_ref().expect("a wire was emitted").len()];
        session.mask_advance_into(&next.to_string(), &mut out);
        prefix.push(next);
        assert_eq!(out, stateless.mask_for(&prefix).to_wire());
    }

    /// Pin (rs#1207): a mask that spans more than `MASK_TRACK_MAX_NZ`
    /// nonzero words untracks the session — the transition step's wire is
    /// written complete and byte-identical, later tracked steps answer
    /// `Untracked` without computing, and the direct path stays
    /// byte-identical.
    #[test]
    fn a_dense_mask_untracks_and_the_direct_path_stays_byte_identical() {
        let raw = include_str!("../../benchmarks/published/json-artifact.json");
        let artifact = PargArtifact::from_json(raw).expect("the bench artifact loads");
        let entry = artifact.default_entry().unwrap_or("main").to_string();
        // 256 single-character tokens plus 700 tokens that close a
        // string (`a0000"`..`a0699"`), their ids spread 37 apart: at the
        // empty prefix (value starts only) none is allowed and the mask
        // stays sparse, while at an open string every one of them is —
        // the mask reaches 700 distinct words, past the tracking limit.
        let mut vocab = bench_vocab(256);
        for k in 0..700u64 {
            vocab.push(Token {
                id: 50_000 + k * 37,
                text: format!("a{k:04}\""),
            });
        }
        let stateless = MaskEmitter::new(TokenOracle::new(&artifact, &entry, vocab.clone()));
        let mut session =
            SessionOracle::new(artifact.clone(), &entry, vocab.clone()).expect("session opens");
        assert_eq!(session.mask_for_wire_update(""), MaskWireUpdate::Changed);
        let want0 = stateless.mask_for("").to_wire();
        let mut out = vec![0u8; want0.len()];
        session.write_mask_wire(&mut out);
        assert_eq!(out, want0);
        assert_eq!(session.mask_for_wire_update(""), MaskWireUpdate::Unchanged);

        // Inside an open string the fillers are allowed: the mask turns
        // dense and the transition step is still written complete.
        let prefix = "\"";
        let want = stateless.mask_for(prefix).to_wire();
        assert_eq!(
            session.mask_for_wire_update(prefix),
            MaskWireUpdate::Changed
        );
        let mut out = vec![0u8; want.len()];
        assert_eq!(session.write_mask_wire(&mut out), want.len());
        assert_eq!(out, want, "the dense transition wire diverged");
        assert!(
            !session.wire_tracking,
            "the dense mask untracks the session"
        );

        // Later tracked steps refuse without computing the step.
        let next = "\"a";
        assert_eq!(
            session.mask_for_wire_update(next),
            MaskWireUpdate::Untracked
        );
        assert_eq!(
            session.mask_for_wire_update(next),
            MaskWireUpdate::Untracked
        );

        // The direct path stays byte-identical, before and after the
        // session moves on.
        let want_next = stateless.mask_for(next).to_wire();
        let mut direct = vec![0u8; want_next.len()];
        assert_eq!(
            session.mask_for_wire_into(next, &mut direct),
            want_next.len()
        );
        assert_eq!(direct, want_next, "the untracked direct wire diverged");
        let want_more = stateless.mask_for("\"a0").to_wire();
        session.mask_for_wire_into("\"a0", &mut direct);
        assert_eq!(direct, want_more);
    }

    /// The tool-schema grammar (rs#1231) compiled to its artifact JSON: a
    /// JSON tool call whose `"tool"` value is one of `tools` and whose
    /// `"args"` object fields are `(name, kind)` — `'s'` a JSON string,
    /// `'n'` a JSON number. The schema-change scenario's grammar family:
    /// every version shares the call envelope and the field shapes and
    /// differs only in the tool set and the field set.
    fn tool_schema_json(tools: &[&str], fields: &[(&str, char)]) -> String {
        let tools = tools
            .iter()
            .map(|name| format!("%i\"{name}\""))
            .collect::<Vec<_>>()
            .join(" / ");
        let fields = fields
            .iter()
            .map(|(name, kind)| {
                let value = if *kind == 'n' { "number" } else { "string" };
                format!("%x22 %i\"{name}\" %x22 ws \":\" ws {value}")
            })
            .collect::<Vec<_>>()
            .join(" / ");
        let source = format!(
            concat!(
                "grammar ToolCall version \"1.0.0\" edition 2 {{\n",
                "  ws = *( %x20 / %x09 / %x0A / %x0D )\n",
                "  call = ws \"{{\" ws %x22 %i\"tool\" %x22 ws \":\" ws tool ws \",\" ws %x22 %i\"args\" %x22 ws \":\" ws args ws \"}}\" ws\n",
                "  tool = %x22 ( {tools} ) %x22\n",
                "  args = \"{{\" ws [ field *( ws \",\" ws field ) ] ws \"}}\"\n",
                "  field = {fields}\n",
                "  string = %x22 *( %x20-21 / %x23-5B / %x5D-10FFFF ) %x22\n",
                "  number = %x31-39 *%x30-39\n",
                "  entry main: call\n",
                "}}\n",
            ),
            tools = tools,
            fields = fields,
        );
        let envelope = crate::parg::frontend::envelope::compile_source(&source)
            .unwrap_or_else(|error| panic!("the tool-schema grammar compiles: {error}\n{source}"));
        serde_json::to_string(&envelope).expect("the tool-schema envelope serializes")
    }

    /// The tool-schema vocabulary: the benchmark's single-character head
    /// plus multi-character tokens spanning trie edges and the changing
    /// schema names.
    fn tool_schema_vocab() -> Vec<Token> {
        let mut vocab = bench_vocab(256);
        let extras = [
            "\"search\"",
            "\"weather\"",
            "\"calc\"",
            "\"lookup\"",
            "\"query\"",
            "\"limit\"",
            "\"city\"",
            "\"tool\"",
            "\"args\"",
            "\"lookup_",
            "okup\"",
            "\"cit",
            "ty\"",
            "\"lim",
            "it\"",
            "123",
            "\": ",
            "\", ",
            // The literal completions the boundary-crossing mask allows at
            // an open quoted literal (`{"tool": "` + `lookup"` consumes
            // past the boundary: the regex matches and the closing quote
            // closes the string).
            "search\"",
            "weather\"",
            "calc\"",
            "lookup\"",
            "query\"",
            "limit\"",
            "city\"",
        ];
        for (index, text) in extras.iter().enumerate() {
            vocab.push(Token {
                id: 100_000 + index as u64 * 7,
                text: (*text).to_string(),
            });
        }
        vocab
    }

    /// The wire comparison the update differential pins: every mask word,
    /// not just the changed bits, must match the fresh session's wire.
    fn assert_wire_eq(got: &[u8], want: &[u8], what: &str) {
        assert_eq!(got.len(), want.len(), "{what}: wire byte length");
        for (index, (a, b)) in got.chunks_exact(4).zip(want.chunks_exact(4)).enumerate() {
            assert_eq!(
                a, b,
                "{what}: mask word {index} differs ({a:02x?} vs {b:02x?})"
            );
        }
    }

    /// The committed prefix the update differential uses: mid-args, inside
    /// the `query` string — valid under every schema version of the
    /// tool-schema family.
    const TOOL_PREFIX: &str = "{\"tool\": \"search\", \"args\": {\"query\": \"ab";

    /// Differential pin (rs#1231): re-targeting a live session to a new
    /// grammar over its committed prefix is byte-identical — across every
    /// mask word — to a fresh `SessionOracle::new(new)` replayed to that
    /// prefix, for the next mask and every following whole-prefix and
    /// advance step; and the new grammar's mask actually differs from the
    /// old one at the changed point (the update is not a no-op).
    #[test]
    fn the_session_update_matches_a_fresh_open_over_the_committed_prefix() {
        let old_json = tool_schema_json(
            &["search", "weather", "calc"],
            &[("query", 's'), ("limit", 'n'), ("city", 's')],
        );
        let new_json = tool_schema_json(
            &["search", "weather", "lookup"],
            &[("query", 's'), ("limit", 'n')],
        );
        let old = PargArtifact::from_json(&old_json).expect("the old artifact loads");
        let new = PargArtifact::from_json(&new_json).expect("the new artifact loads");
        let vocab = tool_schema_vocab();

        let mut live = SessionOracle::new(old.clone(), "main", vocab.clone()).expect("old opens");
        let mut fresh = SessionOracle::new(new.clone(), "main", vocab.clone()).expect("new opens");
        let mut wire = vec![0u8; live.wire_len()];
        assert_eq!(live.mask_for_wire_into(TOOL_PREFIX, &mut wire), wire.len());
        let want_prefix = fresh.mask_for_wire(TOOL_PREFIX);

        live.update(new.clone(), "main")
            .expect("the shared prefix is viable under the new grammar");

        // The next mask at the committed prefix: byte-identical.
        let got_prefix = live.mask_for_wire(TOOL_PREFIX);
        assert_wire_eq(&got_prefix, &want_prefix, "mask at the committed prefix");

        // The tracked wire answers the same mask, too.
        assert_eq!(
            live.mask_for_wire_update(TOOL_PREFIX),
            MaskWireUpdate::Changed
        );
        let mut tracked = vec![0u8; want_prefix.len()];
        assert_eq!(live.write_mask_wire(&mut tracked), want_prefix.len());
        assert_wire_eq(&tracked, &want_prefix, "the tracked mask after update");

        // Every following step — advance and whole-prefix alike — agrees
        // with the fresh session replaying the same tokens.
        let mut fresh_wire = vec![0u8; fresh.wire_len()];
        let mut live_wire = vec![0u8; live.wire_len()];
        let mut extended = TOOL_PREFIX.to_string();
        for token in [
            "\"", ",", " ", "\"", "l", "i", "m", "i", "t", "\"", ":", " ", "123", "}", "}",
        ] {
            let want = fresh.mask_advance_into(token, &mut fresh_wire);
            let got = live.mask_advance_into(token, &mut live_wire);
            assert_eq!(got, want, "advance wire length after {token:?}");
            assert_wire_eq(&live_wire, &fresh_wire, &format!("advance {token:?}"));
            extended.push_str(token);
            let want_whole = fresh.mask_for_wire_into(&extended, &mut fresh_wire);
            let got_whole = live.mask_for_wire_into(&extended, &mut live_wire);
            assert_eq!(got_whole, want_whole);
            assert_wire_eq(
                &live_wire,
                &fresh_wire,
                &format!("whole prefix {extended:?}"),
            );
        }

        // The new grammar is observably different: at the opening quote
        // of an args field name, the old grammar allows a token that
        // completes the `"city"` field literal and the new grammar does
        // not — and the updated session answers the new grammar's wire
        // at that prefix (the old grammar's mask differs).
        let field_prefix = "{\"tool\": \"search\", \"args\": {\"query\": \"ab\", \"";
        let city_id = vocab
            .iter()
            .find(|token| token.text == "city\"")
            .expect("the vocab has the city literal completion")
            .id as usize;
        let allows = |wire: &[u8]| wire[city_id / 8] & (1 << (city_id % 8)) != 0;
        let old_wire = SessionOracle::new(old.clone(), "main", vocab.clone())
            .expect("old opens")
            .mask_for_wire(field_prefix);
        let new_wire = SessionOracle::new(new.clone(), "main", vocab.clone())
            .expect("new opens")
            .mask_for_wire(field_prefix);
        assert!(allows(&old_wire), "the old schema allows the city field");
        assert!(!allows(&new_wire), "the new schema has no city field");
        assert_ne!(old_wire, new_wire, "the grammars' masks differ");
        let live_wire = live.mask_for_wire(field_prefix);
        assert_wire_eq(
            &live_wire,
            &new_wire,
            "the updated session at the changed field",
        );
    }

    /// Pin (rs#1231): a committed prefix the new grammar rejects fails the
    /// update loudly, naming the byte position of the new grammar's
    /// failure, and leaves the session on its old grammar, unchanged.
    #[test]
    fn the_session_update_refuses_a_prefix_the_new_grammar_rejects() {
        let old_json = tool_schema_json(
            &["search", "weather", "calc"],
            &[("query", 's'), ("limit", 'n'), ("city", 's')],
        );
        let new_json = tool_schema_json(
            &["search", "weather", "lookup"],
            &[("query", 's'), ("limit", 'n')],
        );
        let old = PargArtifact::from_json(&old_json).expect("the old artifact loads");
        let new = PargArtifact::from_json(&new_json).expect("the new artifact loads");
        let vocab = tool_schema_vocab();
        let mut live = SessionOracle::new(old.clone(), "main", vocab.clone()).expect("old opens");

        // The old grammar accepts the `"city"` field; the new one does not.
        let prefix = "{\"tool\": \"weather\", \"args\": {\"city\": \"x";
        let old_mask = live.mask_for_wire(prefix);
        assert!(
            old_mask.iter().any(|&byte| byte != 0),
            "the old schema accepts this prefix"
        );

        let error = live
            .update(new.clone(), "main")
            .expect_err("the new grammar rejects the committed prefix");
        let rejected_at = 30;
        assert_eq!(
            error,
            SessionUpdateError::PrefixRejected {
                position: rejected_at,
                prefix_len: prefix.len(),
            }
        );
        let message = error.to_string();
        assert!(
            message.contains(&format!("byte {rejected_at}")),
            "the message names the position: {message}"
        );

        // Transactional: the session stays on the old grammar.
        assert_wire_eq(
            &live.mask_for_wire(prefix),
            &old_mask,
            "old grammar after refusal",
        );

        // The same live session still updates over a compatible prefix.
        let compatible = "{\"tool\": \"weather\", \"args\": {";
        let mut wire = vec![0u8; live.wire_len()];
        live.mask_for_wire_into(compatible, &mut wire);
        live.update(new.clone(), "main")
            .expect("the shorter prefix is viable");
        let mut fresh = SessionOracle::new(new.clone(), "main", vocab.clone()).expect("new opens");
        assert_wire_eq(
            &live.mask_for_wire(compatible),
            &fresh.mask_for_wire(compatible),
            "the post-refusal update",
        );
    }

    /// Pin (rs#1231): the wire update entries share `update`'s semantics —
    /// `update_wire_into` emits the next mask in the same call, a short
    /// buffer is refused without updating, and an unreadable artifact or
    /// unknown entry is a transactional `Open` failure.
    #[test]
    fn the_wire_update_entries_and_refusals_are_transactional() {
        let old_json = tool_schema_json(
            &["search", "weather", "calc"],
            &[("query", 's'), ("limit", 'n'), ("city", 's')],
        );
        let new_json = tool_schema_json(
            &["search", "weather", "lookup"],
            &[("query", 's'), ("limit", 'n')],
        );
        let old = PargArtifact::from_json(&old_json).expect("the old artifact loads");
        let new = PargArtifact::from_json(&new_json).expect("the new artifact loads");
        let vocab = tool_schema_vocab();
        let mut live = SessionOracle::new(old.clone(), "main", vocab.clone()).expect("old opens");
        let old_mask = live.mask_for_wire(TOOL_PREFIX);
        let mut fresh = SessionOracle::new(new.clone(), "main", vocab.clone()).expect("new opens");
        let want = fresh.mask_for_wire(TOOL_PREFIX);
        let needed = live.wire_len();

        // A short buffer is refused without updating (the prefix's old
        // grammar mask is still what the session answers).
        let mut short = vec![0xAAu8; needed - 1];
        assert_eq!(
            live.update_wire_into(&new_json, Some("main"), &mut short),
            Ok(needed)
        );
        assert!(short.iter().all(|&byte| byte == 0xAA));
        assert_wire_eq(
            &live.mask_for_wire(TOOL_PREFIX),
            &old_mask,
            "old grammar after the short-buffer refusal",
        );

        // An unknown entry and an unreadable artifact are `Open` failures
        // and change nothing.
        match live.update_wire(&new_json, Some("missing")) {
            Err(SessionUpdateError::Open(message)) => {
                assert!(message.contains("unknown entry"), "{message}")
            }
            other => panic!("expected an Open refusal, got {other:?}"),
        }
        match live.update_wire("{not an artifact", None) {
            Err(SessionUpdateError::Open(_)) => {}
            other => panic!("expected an Open refusal, got {other:?}"),
        }
        assert_wire_eq(
            &live.mask_for_wire(TOOL_PREFIX),
            &old_mask,
            "old grammar after the open refusals",
        );

        // The full buffer: one call updates and emits the next mask.
        let mut out = vec![0u8; needed];
        assert_eq!(
            live.update_wire_into(&new_json, Some("main"), &mut out),
            Ok(needed)
        );
        assert_wire_eq(
            &out,
            &want,
            "update_wire_into's mask at the committed prefix",
        );
        assert_wire_eq(
            &live.mask_for_wire(TOOL_PREFIX),
            &want,
            "the step after update_wire_into",
        );

        // `update_wire` without an entry name resolves the default entry.
        let mut second = SessionOracle::new(old.clone(), "main", vocab.clone()).expect("old opens");
        let mut wire = vec![0u8; second.wire_len()];
        second.mask_for_wire_into(TOOL_PREFIX, &mut wire);
        second
            .update_wire(&new_json, None)
            .expect("the default entry resolves");
        assert_wire_eq(
            &second.mask_for_wire(TOOL_PREFIX),
            &want,
            "the default-entry update",
        );
    }

    /// Pin (rs#1231): successive updates chain over the live session — the
    /// retained vocabulary survives each rebuild, the committed prefix
    /// grows between updates, and every update lands on the state a fresh
    /// session on that grammar produces.
    #[test]
    fn the_session_update_chains_across_schema_versions() {
        let versions = [
            tool_schema_json(&["search", "weather"], &[("query", 's'), ("city", 's')]),
            tool_schema_json(
                &["search", "weather", "lookup"],
                &[("query", 's'), ("city", 's')],
            ),
            tool_schema_json(
                &["search", "weather", "lookup"],
                &[("query", 's'), ("limit", 'n')],
            ),
            tool_schema_json(
                &["search", "lookup", "calc"],
                &[("query", 's'), ("limit", 'n')],
            ),
        ];
        let artifacts: Vec<PargArtifact> = versions
            .iter()
            .map(|json| PargArtifact::from_json(json).expect("the schema version loads"))
            .collect();
        let vocab = tool_schema_vocab();
        let mut live =
            SessionOracle::new(artifacts[0].clone(), "main", vocab.clone()).expect("v0 opens");
        let mut prefix = String::new();
        for (version, artifact) in artifacts.iter().enumerate().skip(1) {
            // Grow the committed prefix before each update: first the call
            // envelope, then the args object and the query string.
            let chunk: &[&str] = match version {
                1 => &[
                    "{", "\"", "t", "o", "o", "l", "\"", ":", " ", "\"", "search", "\"", ",", " ",
                    "\"", "args", "\"", ":", " ", "{",
                ],
                2 => &["\"", "query", "\"", ":", " ", "\"", "a"],
                _ => &["b"],
            };
            for token in chunk {
                let _ = live.mask_advance_into(token, &mut vec![0u8; live.wire_len()]);
                prefix.push_str(token);
            }
            live.update(artifact.clone(), "main")
                .unwrap_or_else(|error| panic!("update to v{version} refused: {error}"));
            let mut fresh =
                SessionOracle::new(artifact.clone(), "main", vocab.clone()).expect("fresh opens");
            assert_wire_eq(
                &live.mask_for_wire(&prefix),
                &fresh.mask_for_wire(&prefix),
                &format!("v{version} at {prefix:?}"),
            );
        }
    }

    /// The benchmark schema family's added tools (rs#1231): one per
    /// schema version (`v01` .. `v15`), each with a distinct initial byte
    /// outside the base tools' initials, so the mask at the tool-value
    /// prefix gains a new byte on every update.
    const ADDED_TOOLS: [&str; 15] = [
        "alpha", "beta", "delta", "echo", "foxtrot", "gamma", "hotel", "india", "juliet", "kilo",
        "lima", "mike", "november", "oscar", "papa",
    ];
    const BASE_TOOLS: [&str; 3] = ["search", "weather", "calc"];
    const BASE_FIELDS: [(&str, char); 2] = [("query", 's'), ("limit", 'n')];

    fn schema_field_source(name: &str, kind: char) -> String {
        let value = if kind == 'n' { "number" } else { "string" };
        format!("%x22 %i\"{name}\" %x22 ws \":\" ws {value}")
    }

    /// The PARG source of benchmark schema version `version` (0..=15):
    /// the base tools and args fields plus the first `version` added
    /// tools and optional `optNN` number fields.
    fn schema_update_source(version: usize) -> String {
        let tools = BASE_TOOLS
            .iter()
            .chain(ADDED_TOOLS[..version].iter())
            .map(|name| format!("%i\"{name}\""))
            .collect::<Vec<_>>()
            .join(" / ");
        let mut fields: Vec<String> = BASE_FIELDS
            .iter()
            .map(|(name, kind)| schema_field_source(name, *kind))
            .collect();
        for k in 1..=version {
            fields.push(schema_field_source(&format!("opt{k:02}"), 'n'));
        }
        let fields = fields.join(" / ");
        format!(
            concat!(
                "grammar ToolCall version \"1.0.0\" edition 2 {{\n",
                "  ## The runtime-grammar-update benchmark schema, version {version}.\n",
                "  ws = *( %x20 / %x09 / %x0A / %x0D )\n",
                "  call = ws \"{{\" ws %x22 %i\"tool\" %x22 ws \":\" ws tool ws \",\" ws %x22 %i\"args\" %x22 ws \":\" ws args ws \"}}\" ws\n",
                "  tool = %x22 ( {tools} ) %x22\n",
                "  args = \"{{\" ws [ field *( ws \",\" ws field ) ] ws \"}}\"\n",
                "  field = {fields}\n",
                "  string = %x22 *( %x20-21 / %x23-5B / %x5D-10FFFF ) %x22\n",
                "  number = %x31-39 *%x30-39\n",
                "  entry main: call\n",
                "}}\n",
            ),
            version = version,
            tools = tools,
            fields = fields,
        )
    }

    /// Fixture writer (rs#1231): compiles the benchmark schema versions
    /// to `benchmarks/published/schema-update/tool_vNN.json`. Run from the
    /// repository root:
    /// `cargo test -p parsanol --lib write_schema_update_artifacts -- --ignored --nocapture`
    #[test]
    #[ignore = "fixture writer (rs#1231): writes benchmarks/published/schema-update/"]
    fn write_schema_update_artifacts() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../benchmarks/published/schema-update");
        std::fs::create_dir_all(&dir).expect("the output directory is writable");
        for version in 0..=ADDED_TOOLS.len() {
            let source = schema_update_source(version);
            let envelope = crate::parg::frontend::envelope::compile_source(&source)
                .unwrap_or_else(|error| panic!("version {version} compiles: {error}\n{source}"));
            let text = serde_json::to_string(&envelope).expect("the envelope serializes");
            let path = dir.join(format!("tool_v{version:02}.json"));
            std::fs::write(&path, text).expect("the artifact writes");
            println!("wrote {}", path.display());
        }
    }

    /// Perf probe (rs#1231): the update latency decomposition over the
    /// benchmark schema family (`v00` -> `v15`) at `PARG1231_VOCAB`
    /// (default 32768) and `PARG1231_PASSES` (default 9). Reports the
    /// per-pass medians (ms) of: the full `update_wire` (JSON text in,
    /// the C ABI/binding path), `PargArtifact::from_json` alone, the
    /// engine update on a prebuilt artifact, a fresh `SessionOracle::new`
    /// open, and one prefix step at the committed prefix.
    #[test]
    #[ignore = "perf probe (rs#1231): the schema-update latency decomposition"]
    fn perf_schema_update_latency_probe() {
        let env_num = |name: &str, default: usize| -> usize {
            std::env::var(name)
                .ok()
                .and_then(|value| value.parse().ok())
                .unwrap_or(default)
        };
        let vocab_size = env_num("PARG1231_VOCAB", 32768);
        let passes = env_num("PARG1231_PASSES", 9);
        let old_json = serde_json::to_string(
            &crate::parg::frontend::envelope::compile_source(&schema_update_source(0))
                .expect("v00 compiles"),
        )
        .expect("serializes");
        let new_json = serde_json::to_string(
            &crate::parg::frontend::envelope::compile_source(&schema_update_source(
                ADDED_TOOLS.len(),
            ))
            .expect("v15 compiles"),
        )
        .expect("serializes");
        let new_artifact = PargArtifact::from_json(&new_json).expect("v15 loads");
        let old_artifact = PargArtifact::from_json(&old_json).expect("v00 loads");
        let vocab = bench_vocab(vocab_size);
        let prefix =
            "{\"tool\": \"search\", \"args\": {\"query\": \"weather report\", \"limit\": 5";
        let ms = |ns: u64| ns as f64 / 1e6;
        let median = |mut samples: Vec<u64>| -> f64 {
            samples.sort_unstable();
            ms(samples[samples.len() / 2])
        };
        let mut update_wire = Vec::new();
        let mut from_json = Vec::new();
        let mut update_built = Vec::new();
        let mut fresh_open = Vec::new();
        let mut prefix_step = Vec::new();
        for _ in 0..passes {
            // The session to update, primed at the committed prefix.
            let mut session =
                SessionOracle::new(old_artifact.clone(), "main", vocab.clone()).expect("opens");
            let mut wire = vec![0u8; session.wire_len()];
            session.mask_for_wire_into(prefix, &mut wire);
            let t0 = std::time::Instant::now();
            session
                .update_wire(&new_json, Some("main"))
                .expect("v15 accepts the prefix");
            update_wire.push(t0.elapsed().as_nanos() as u64);

            let t0 = std::time::Instant::now();
            let decoded = PargArtifact::from_json(&new_json).expect("v15 loads");
            from_json.push(t0.elapsed().as_nanos() as u64);

            let mut session =
                SessionOracle::new(old_artifact.clone(), "main", vocab.clone()).expect("opens");
            let mut wire = vec![0u8; session.wire_len()];
            session.mask_for_wire_into(prefix, &mut wire);
            let t0 = std::time::Instant::now();
            session
                .update(decoded, "main")
                .expect("v15 accepts the prefix");
            update_built.push(t0.elapsed().as_nanos() as u64);

            let t0 = std::time::Instant::now();
            let mut fresh =
                SessionOracle::new(new_artifact.clone(), "main", vocab.clone()).expect("opens");
            fresh_open.push(t0.elapsed().as_nanos() as u64);

            let mut fresh_wire = vec![0u8; fresh.wire_len()];
            let t0 = std::time::Instant::now();
            fresh.mask_for_wire_into(prefix, &mut fresh_wire);
            prefix_step.push(t0.elapsed().as_nanos() as u64);
        }
        println!(
            "vocab {vocab_size} passes {passes}: update_wire median {:.2} ms; \
             from_json {:.2} ms; update(prebuilt) {:.2} ms; fresh open {:.2} ms; \
             prefix step {:.3} ms",
            median(update_wire),
            median(from_json),
            median(update_built),
            median(fresh_open),
            median(prefix_step),
        );
    }

    /// Regression (rs#1253): `SessionOracle` keeps no memo entry whose
    /// derivation read past its own end position (the read-reach gate),
    /// so a zero-width `Maybe`/`Repetition` success whose failed body
    /// read past the next call's LCP no longer shadows the re-derived
    /// parse after a rewind. Before the fix `mask_for("{\"k\u{1}")`
    /// followed by `mask_for("{\"k\"")` returned an empty mask (the
    /// stale zero-width `Maybe` at pos 1, end 1 < lcp 3), while a fresh
    /// session at `{"k"` allowed the continuation; the wire must stay
    /// byte-identical to a fresh session and to the stateless oracle at
    /// every prefix, whatever prefixes were stepped before it.
    #[test]
    fn a_rewound_prefix_matches_a_fresh_session_rs1253() {
        let raw = include_str!("../../benchmarks/published/json-artifact.json");
        let artifact = PargArtifact::from_json(raw).expect("the bench artifact loads");
        let entry = artifact.default_entry().unwrap_or("main").to_string();
        let vocab = bench_vocab(300);
        let stateless = MaskEmitter::new(TokenOracle::new(&artifact, &entry, vocab.clone()));

        // The exact repro: `{"k\x01` then `{"k"`.
        let mut session =
            SessionOracle::new(artifact.clone(), &entry, vocab.clone()).expect("opens");
        let bad = session.mask_for("{\"k\u{1}");
        assert!(
            bad.words.iter().all(|&w| w == 0),
            "the bad control byte at `{{\"k\\x01` drains the mask"
        );
        let rewound = session.mask_for("{\"k\"");
        assert!(
            rewound.words.iter().any(|&w| w != 0),
            "the mask at `{{\"k\"` after `{{\"k\\x01` must not be empty"
        );
        let fresh_wire = {
            let mut fresh =
                SessionOracle::new(artifact.clone(), &entry, vocab.clone()).expect("opens");
            fresh.mask_for("{\"k\"").to_wire()
        };
        assert_eq!(
            rewound.to_wire(),
            fresh_wire,
            "session vs fresh at `{{\"k\"` after `{{\"k\\x01`"
        );
        assert_eq!(
            rewound.to_wire(),
            stateless.mask_for("{\"k\"").to_wire(),
            "session vs stateless at `{{\"k\"` after `{{\"k\\x01`"
        );

        // Differential parity across histories and targets: a session
        // stepped at `history` then at `target` yields a fresh
        // session's wire and the stateless oracle's wire. `{"k\q` pins
        // the non-zero-width case too (the content repetition whose
        // failed escape body read `\q` past its end).
        let histories = ["{\"k\u{1}", "{\"k\\q", "{\"key\": 1", ""];
        let targets = ["{\"k\"", "{\"k\\n", "{\"key\": 1}", ""];
        // The expected wire per target: a fresh session stepped there,
        // and the stateless oracle for the two targets that pin the
        // wire encoding itself.
        let mut expected: Vec<(&str, Vec<u8>)> = Vec::new();
        for target in targets {
            let mut fresh =
                SessionOracle::new(artifact.clone(), &entry, vocab.clone()).expect("opens");
            let fresh_wire = fresh.mask_for(target).to_wire();
            if target == "{\"k\"" || target == "{\"key\": 1}" {
                assert_eq!(
                    fresh_wire,
                    stateless.mask_for(target).to_wire(),
                    "fresh vs stateless at {target:?}"
                );
            }
            expected.push((target, fresh_wire));
        }
        for history in histories {
            for (target, want) in &expected {
                let mut session =
                    SessionOracle::new(artifact.clone(), &entry, vocab.clone()).expect("opens");
                let _ = session.mask_for(history);
                let got = session.mask_for(target).to_wire();
                assert_eq!(
                    got, *want,
                    "session vs fresh: history {history:?} -> target {target:?}"
                );
            }
        }

        // The `extends` candidate path shares the cache: after a failed
        // candidate whose body read past the shared prefix, the next
        // candidate and the following mask step must agree with a fresh
        // session.
        let mut session =
            SessionOracle::new(artifact.clone(), &entry, vocab.clone()).expect("opens");
        assert!(!session.extends("{\"k", "\u{1}"));
        assert!(
            session.extends("{\"k", "e"),
            "`{{\"ke` extends the open member string after the failed candidate"
        );
        let mut fresh = SessionOracle::new(artifact.clone(), &entry, vocab.clone()).expect("opens");
        assert_eq!(
            session.mask_for("{\"k").to_wire(),
            fresh.mask_for("{\"k").to_wire(),
            "the extends candidate side must not shadow the next step"
        );
    }

    /// The JSON artifact with one `Re` atom's pattern replaced by
    /// `pattern` and a freshly baked checksum (rs#1237 fixtures).
    fn artifact_with_regex_pattern(pattern: &str) -> String {
        let mut value: serde_json::Value = serde_json::from_str(include_str!(
            "../../benchmarks/published/json-artifact.json"
        ))
        .expect("the bench artifact parses");
        let target = value["entries"]["main"]["grammar"]["atoms"]
            .as_array_mut()
            .expect("atoms")
            .iter_mut()
            .find_map(|atom| atom.get_mut("Re").and_then(|re| re.get_mut("pattern")))
            .expect("the json artifact has a Re atom");
        *target = serde_json::Value::String(pattern.to_string());
        let mut envelope = value.as_object().expect("object").clone();
        envelope.remove("checksum");
        envelope.remove("byte_checksum");
        let checksum = crate::parg::checksum_hex(&serde_json::Value::Object(envelope.clone()))
            .expect("checksum");
        envelope.insert("checksum".to_string(), serde_json::Value::String(checksum));
        serde_json::Value::Object(envelope).to_string()
    }

    /// Regression (rs#1237): an artifact `Re` terminal whose pattern does
    /// not compile is rejected with the named `PargError::InvalidRegex`
    /// at every open path instead of opening a silently-dead session
    /// whose mask drains on the first step. Before the fix `(` opened
    /// fine and `mask_for("")` returned an empty mask.
    #[test]
    fn invalid_regex_terminal_is_rejected_at_open_rs1237() {
        let invalid = artifact_with_regex_pattern("(");
        let valid = artifact_with_regex_pattern("[ ]");

        // The valid control opens and produces a non-empty root mask.
        let valid_artifact = PargArtifact::from_json(&valid).expect("the sealed artifact loads");
        let vocab = bench_vocab(64);
        let mut control = SessionOracle::new(valid_artifact.clone(), "main", vocab.clone())
            .expect("control opens");
        assert!(
            control.mask_for("").words.iter().any(|&w| w != 0),
            "the control grammar opens and masks"
        );

        // SessionOracle::new: the named error, not a dead session.
        let artifact = PargArtifact::from_json(&invalid).expect("the sealed artifact loads");
        match SessionOracle::new(artifact.clone(), "main", vocab.clone()) {
            Err(crate::PargError::InvalidRegex { pattern, .. }) => {
                assert_eq!(pattern, "(", "the error names the offending pattern");
            }
            Err(other) => panic!("SessionOracle::new must reject with InvalidRegex: {other:?}"),
            Ok(_) => panic!("SessionOracle::new must reject the invalid regex"),
        }

        // open_with_vocab and open_wire (the C ABI's door) carry the
        // same named error.
        let error = match SessionOracle::open_with_vocab(&invalid, Some("main"), vocab.clone()) {
            Err(error) => error,
            Ok(_) => panic!("open_with_vocab must reject the invalid regex"),
        };
        assert!(
            error.contains("invalid regex") && error.contains("pattern \"(\""),
            "open_with_vocab names the pattern: {error}"
        );
        let error = match SessionOracle::open_wire(&invalid, Some("main"), None) {
            Err(error) => error,
            Ok(_) => panic!("open_wire must reject the invalid regex"),
        };
        assert!(
            error.contains("invalid regex") && error.contains("pattern \"(\""),
            "open_wire names the pattern: {error}"
        );

        // A rejection is not cached into a wrong success: the valid
        // artifact still opens on the same thread afterwards.
        let mut again = SessionOracle::new(valid_artifact, "main", vocab)
            .expect("the valid artifact still opens");
        assert!(
            again.mask_for("").words.iter().any(|&w| w != 0),
            "the valid artifact still masks"
        );
    }

    /// Differential pin (rs#1237): `SessionOracle::prefix_accepting`
    /// agrees with a full-prefix parse (`PargArtifact::parse_shape`)
    /// after every mask step flavour — `mask_for`, `mask_for_wire_into`,
    /// `mask_advance_into` and `mask_advance_forced_into` — over a
    /// trajectory with accepting and non-accepting prefixes. The mask
    /// wire is unchanged (byte-identical to the stateless oracle).
    #[test]
    fn prefix_accepting_matches_a_full_prefix_parse_rs1237() {
        let raw = include_str!("../../benchmarks/published/json-artifact.json");
        let artifact = PargArtifact::from_json(raw).expect("the bench artifact loads");
        let entry = artifact.default_entry().unwrap_or("main").to_string();
        let vocab = bench_vocab(300);
        let stateless = MaskEmitter::new(TokenOracle::new(&artifact, &entry, vocab.clone()));
        let accepts = |prefix: &str| artifact.parse_shape(&entry, prefix).is_ok();

        // The empty prefix is not accepting for JSON; the step's verdict
        // agrees with the full-prefix parse.
        let mut session =
            SessionOracle::new(artifact.clone(), &entry, vocab.clone()).expect("opens");
        assert!(!session.prefix_accepting(), "a fresh session reports false");
        assert_eq!(
            session.mask_for("").to_wire(),
            stateless.mask_for("").to_wire()
        );
        assert_eq!(session.prefix_accepting(), accepts(""));

        // Walk a document byte by byte via the incremental advance: the
        // accepting bit flips true exactly at complete-document prefixes.
        let doc = "{\"key\": 1}";
        let mut prefix = String::new();
        for ch in doc.chars() {
            prefix.push(ch);
            let mut out = vec![0u8; session.wire_len()];
            let n = session.mask_advance_into(&ch.to_string(), &mut out);
            assert_eq!(n, out.len());
            assert_eq!(
                session.prefix_accepting(),
                accepts(&prefix),
                "advance acceptance at {prefix:?}"
            );
            assert_eq!(
                session.prefix_accepting(),
                prefix == doc,
                "only the complete document is accepting at {prefix:?}"
            );
        }
        assert!(session.prefix_accepting());

        // Whole-prefix steps at both accepting and non-accepting prefixes.
        for probe in [
            "",
            "{",
            "{}",
            "[]",
            "1",
            "true",
            "null",
            "{\"k\"",
            "{\"k\": 1}",
            "{\"k\": 1} ",
            "{\"k\": 1}x",
            "[1, 2]",
        ] {
            let wire = session.mask_for(probe).to_wire();
            assert_eq!(
                session.prefix_accepting(),
                accepts(probe),
                "whole-prefix acceptance at {probe:?}"
            );
            if probe == "{}" || probe == "{\"k\": 1}" {
                // The mask wire is unchanged: byte-identical to the
                // stateless oracle at an accepting and a non-accepting
                // step.
                assert_eq!(
                    wire,
                    stateless.mask_for(probe).to_wire(),
                    "wire at {probe:?}"
                );
            }
            if probe == "{}" {
                let mut fresh =
                    SessionOracle::new(artifact.clone(), &entry, vocab.clone()).expect("opens");
                assert_eq!(
                    wire,
                    fresh.mask_for(probe).to_wire(),
                    "session wire at {probe:?}"
                );
            }
        }

        // The forced-token step leaves the verdict at the state it ended
        // on (its final prefix).
        for token in ["", "{", "\""] {
            let mut forced =
                SessionOracle::new(artifact.clone(), &entry, vocab.clone()).expect("opens");
            let mut out = vec![0u8; forced.wire_len()];
            let run = forced
                .mask_advance_forced_into(token, 8, &mut out)
                .expect("the forced step fits the buffer");
            let final_prefix = forced.last_text.clone();
            let accepting = forced.prefix_accepting();
            assert_eq!(
                accepting,
                accepts(&final_prefix),
                "forced acceptance at {final_prefix:?} (run {:?})",
                run.text
            );
            assert_eq!(
                out,
                forced.mask_for(&final_prefix).to_wire(),
                "forced wire at {final_prefix:?}"
            );
        }
    }
}
