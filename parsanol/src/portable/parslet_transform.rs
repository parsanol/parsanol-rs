//! Parslet-compatible AST transformation
//!
//! This module provides transformation from raw parse trees to Parslet-compatible
//! format. It implements the same sequence flattening semantics as Parslet, making
//! the output consistent across Rust, Ruby, and other language bindings.
//!
//! # What is Parslet Transformation?
//!
//! When parsing sequences with named captures, Parslet applies special semantics:
//!
//! ```text
//! // Grammar: str("SCHEMA ") >> match("[a-z]+").label("name") >> str(";")
//! // Input: "SCHEMA test;"
//!
//! // Raw AST (before transformation):
//! ["SCHEMA ", {:name => "test"}, ";"]
//!
//! // Parslet-compatible AST (after transformation):
//! {:name => "test"}
//! ```
//!
//! The transformation:
//! 1. Merges all named captures into a single hash
//! 2. Discards unnamed strings (when named captures are present)
//! 3. Handles repetition vs wrapper patterns correctly
//!
//! # Repetition vs Wrapper Patterns
//!
//! The transformation distinguishes between two common patterns:
//!
//! ## Repetition Pattern
//!
//! ```text
//! // Grammar: match("[a-z]").label("letter").repeat(1, None)
//! // Input: "abc"
//!
//! // Raw: [{:letter => "a"}, {:letter => "b"}, {:letter => "c"}]
//! // Transformed: [{:letter => "a"}, {:letter => "b"}, {:letter => "c"}]
//! ```
//!
//! Values are SIMPLE (strings), so keep as array.
//!
//! ## Wrapper Pattern
//!
//! ```text
//! // Grammar: expr.label("syntax") >> stmt.label("syntax")
//! // Input: "foo bar"
//!
//! // Raw: [{:syntax => {:expr => "foo"}}, {:syntax => {:stmt => "bar"}}]
//! // Transformed: {:syntax => {:expr => "foo", :stmt => "bar"}}
//! ```
//!
//! Values are HASHES with DIFFERENT inner keys, so merge under wrapper key.
//!
//! # Usage
//!
//! ```rust,ignore
//! use parsanol::portable::{Grammar, AstArena};
//! use parsanol::portable::parser_dsl::{GrammarBuilder, str, re};
//! use parsanol::portable::parslet_transform::to_parslet_compatible;
//!
//! // Build grammar
//! let grammar = GrammarBuilder::new()
//!     .rule("schema", str("SCHEMA ") >> re("[a-z]+").label("name") >> str(";"))
//!     .build();
//!
//! // Parse with arena
//! let input = "SCHEMA test;";
//! let mut arena = AstArena::for_input(input.len());
//! let mut parser = parsanol::portable::parser::PortableParser::new(&grammar, input, &mut arena);
//!
//! // Parse raw AST
//! let raw_ast = parser.parse().unwrap();
//!
//! // Transform to Parslet-compatible format
//! let parslet_ast = to_parslet_compatible(&raw_ast, &mut arena, input);
//!
//! // parslet_ast is now: {:name => "test"}
//! ```

use ahash::AHashMap;

use super::arena::{AstArena, PoolRemap, COMPACT_RATIO_BUDGET};
use super::ast::AstNode;

/// Transform a raw AST to Parslet-compatible format
///
/// This function applies Parslet's sequence flattening semantics to produce
/// a more idiomatic AST structure.
///
/// # Arguments
///
/// * `node` - The root AST node to transform
/// * `arena` - The arena containing the AST data (modified to store transformed nodes)
/// * `input` - The original input string (for string references)
///
/// # Returns
///
/// A new AST node with Parslet-compatible structure.
///
/// # Example
///
/// ```rust,ignore
/// use parsanol::portable::parslet_transform::to_parslet_compatible;
///
/// let raw = parser.parse("SCHEMA test;")?;
/// let transformed = to_parslet_compatible(&raw, &mut arena, input);
/// // transformed: {:name => "test"} instead of ["SCHEMA ", {:name => "test"}, ";"]
/// ```
pub fn to_parslet_compatible(node: &AstNode, arena: &mut AstArena, input: &str) -> AstNode {
    let mut scratch = TransformScratch::default();
    to_parslet_compatible_in(node, arena, input, false, None, &mut scratch)
}

/// Counters of the most recent [`NormalizeCache::normalize`] call.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NormalizeStats {
    /// Raw container nodes answered from the cache (the whole subtree
    /// skipped in one lookup).
    pub hits: u64,
    /// Raw container nodes normalized fresh.
    pub misses: u64,
    /// Cache entries after the call.
    pub entries: usize,
}

/// The identity of a raw arena container node in the normalization
/// cache: its pool kind, start index and length, plus the `named`
/// transform context (the one flag the transform threads through).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct NormalizeKey {
    pool_index: u32,
    length: u32,
    /// bit 0: hash container; bit 1: named context.
    flags: u8,
}

impl NormalizeKey {
    fn for_node(node: &AstNode, named: bool) -> Option<Self> {
        let (pool_index, length, is_hash) = match node {
            AstNode::Array { pool_index, length } => (*pool_index, *length, false),
            AstNode::Hash { pool_index, length } => (*pool_index, *length, true),
            _ => return None,
        };
        // Empty containers occupy no pool slots, so their pool index is
        // not an identity; they normalize trivially anyway.
        if length == 0 {
            return None;
        }
        Some(Self {
            pool_index,
            length,
            flags: u8::from(is_hash) | (u8::from(named) << 1),
        })
    }

    fn remap_with<F: Fn(bool, u32) -> Option<u32>>(self, lookup: &F) -> Option<Self> {
        let new = lookup(self.flags & 1 != 0, self.pool_index)?;
        Some(Self {
            pool_index: new,
            ..self
        })
    }
}

/// A normalized-subtree cache keyed by the raw arena container's
/// identity (`pool_index`, `length`, container kind, `named` flag) —
/// parsanol-rs#1169.
///
/// [`NormalizeCache::normalize`] produces the same tree as
/// [`to_parslet_compatible`], but answers every raw container whose
/// subtree is unchanged since the previous call in one lookup. Over a
/// [`crate::VmSession`] an edit keeps the untouched regions' raw arena
/// identities (the rule-call memo carries them verbatim or re-keys them
/// in place), so only the edited region and the containers on its path
/// to the root re-normalize.
///
/// Soundness:
/// - Cached normalized nodes live in the same arena and are shared
///   between successive normalized roots; treat them as immutable.
/// - Pooled `InputRef` leaves of cached subtrees move through
///   [`AstArena::shift_input_refs`] like any other arena leaf.
/// - The cache clears itself when the arena identity (`AstArena::id`)
///   or its rollback generation (`AstArena::generation`) changes, or
///   when the caller's input is not the arena's stored input.
/// - Across [`AstArena::compact`], call [`NormalizeCache::remap`] with
///   the returned [`PoolRemap`]; entries whose raw key or normalized
///   output did not survive are dropped.
#[derive(Debug, Default)]
pub struct NormalizeCache {
    arena_id: Option<usize>,
    generation: u32,
    /// Pool lengths after the last normalize call (a smaller pool means
    /// an arena reset truncated the slots the cache keys point at);
    /// `None` after a remap, whose new lengths the cache does not see.
    pool_lens: Option<(usize, usize)>,
    entries: AHashMap<NormalizeKey, AstNode>,
    /// Cold-populate mode (parsanol-rs#1212): the first normalize of an
    /// arena walks the whole tree once, so nearly every container is a
    /// guaranteed lookup miss. The walk skips the probe and inserts the
    /// entries directly into the pre-reserved table; the flag clears
    /// when the walk ends.
    populate: bool,
    stats: NormalizeStats,
}

impl NormalizeCache {
    /// An empty cache.
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of cached raw-container identities.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the cache holds no entries.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Counters of the most recent [`Self::normalize`] call.
    pub fn stats(&self) -> NormalizeStats {
        self.stats
    }

    /// Drop every cached subtree.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.populate = true;
        self.stats = NormalizeStats::default();
    }

    /// Normalize `node` to Parslet-compatible shape in `arena`,
    /// reusing cached normalized subtrees keyed by raw arena node
    /// identity. Semantically identical to [`to_parslet_compatible`]
    /// when the arena and input are unchanged; the returned tree may
    /// share normalized subtrees with earlier results.
    pub fn normalize(&mut self, node: &AstNode, arena: &mut AstArena, input: &str) -> AstNode {
        let arena_id = arena.id();
        let generation = arena.generation();
        let lens = arena.pool_lens();
        if self.arena_id != Some(arena_id)
            || self.generation != generation
            || self
                .pool_lens
                .is_some_and(|prev| lens.0 < prev.0 || lens.1 < prev.1)
        {
            self.entries.clear();
            self.arena_id = Some(arena_id);
            self.generation = generation;
            self.reserve_for_pools(lens);
        }
        // Offsets and slices in a cached normalized node were resolved
        // against the stored input; a caller passing an input that
        // differs from the arena's stored one cannot reuse them. (An
        // arena with no stored input trusts the caller to pass the
        // same input consistently.)
        if !self.entries.is_empty() {
            let stored = arena.get_input();
            if !stored.is_empty() && stored != input {
                self.entries.clear();
                self.reserve_for_pools(lens);
            }
        }
        self.stats = NormalizeStats::default();
        let mut scratch = TransformScratch::default();
        let out = to_parslet_compatible_in(node, arena, input, false, Some(self), &mut scratch);
        self.populate = false;
        self.stats.entries = self.entries.len();
        self.pool_lens = Some(arena.pool_lens());
        out
    }

    /// Pre-size the entry table for a cold populate from the arena's
    /// pool sizes: raw containers run at roughly one per 18 array slots
    /// and one per 2 hash slots on the EXPRESS/JSON shapes, so the
    /// estimate lands within ~15% of the real count. Skipping this
    /// leaves the table to grow through ~17 rehash cycles during the
    /// cold normalize (parsanol-rs#1212).
    fn reserve_for_pools(&mut self, lens: (usize, usize)) {
        let estimate = lens
            .0
            .checked_div(18)
            .unwrap_or(0)
            .saturating_add(lens.1 / 2)
            .max(16);
        if self.entries.capacity() < estimate {
            self.entries.reserve(estimate);
        }
        self.populate = true;
    }

    /// Remap the cache across an [`AstArena::compact`]: keys and
    /// normalized outputs move with the pools; entries whose raw node
    /// or normalized output was dropped are removed.
    pub fn remap(&mut self, remap: &PoolRemap) {
        self.remap_with(|is_hash, old| {
            let map = if is_hash { &remap.hash } else { &remap.array };
            match map.get(old as usize) {
                Some(&new) if new != u32::MAX => Some(new),
                _ => None,
            }
        });
    }

    /// Remap the cache across [`AstArena::compact_ranked`] (the
    /// session's rank-based mapping): same contract as [`Self::remap`].
    pub(crate) fn remap_slots(&mut self, map: &crate::portable::arena::CompactMap) {
        self.remap_with(|is_hash, old| {
            if is_hash {
                map.hash(old)
            } else {
                map.array(old)
            }
        });
    }

    fn remap_with<F: Fn(bool, u32) -> Option<u32>>(&mut self, lookup: F) {
        let mut entries = AHashMap::with_capacity(self.entries.len());
        for (key, value) in self.entries.drain() {
            let Some(key) = key.remap_with(&lookup) else {
                continue;
            };
            let Some(value) = remap_normalized_value(value, &lookup) else {
                continue;
            };
            entries.insert(key, value);
        }
        self.entries = entries;
        self.stats.entries = self.entries.len();
        self.pool_lens = None;
    }

    fn lookup(&mut self, node: &AstNode, named: bool) -> Option<AstNode> {
        let key = NormalizeKey::for_node(node, named)?;
        if self.populate {
            // Cold populate: the table is still empty, so the probe
            // would always miss; the walk records the entry instead.
            self.stats.misses += 1;
            return None;
        }
        match self.entries.get(&key) {
            Some(hit) => {
                self.stats.hits += 1;
                Some(hit.clone())
            }
            None => {
                self.stats.misses += 1;
                None
            }
        }
    }

    fn store(&mut self, node: &AstNode, named: bool, out: &AstNode) {
        let Some(key) = NormalizeKey::for_node(node, named) else {
            return;
        };
        // An inline `InputRef` result is not a pooled leaf, so the
        // arena's span shift would not move its offset on a later edit.
        // Skip caching it: such results are tiny to recompute.
        if matches!(out, AstNode::InputRef { .. }) {
            return;
        }
        self.entries.insert(key, out.clone());
    }
}

/// Remap a cached normalized output across a pool compaction.
/// Zero-length containers reference no slots and keep a canonical
/// empty handle; a non-empty handle whose first slot did not survive
/// drops the entry.
fn remap_normalized_value<F: Fn(bool, u32) -> Option<u32>>(
    value: AstNode,
    lookup: &F,
) -> Option<AstNode> {
    match value {
        AstNode::Array { pool_index, length } => {
            if length == 0 {
                return Some(AstNode::Array {
                    pool_index: 0,
                    length: 0,
                });
            }
            let new = lookup(false, pool_index)?;
            Some(AstNode::Array {
                pool_index: new,
                length,
            })
        }
        AstNode::Hash { pool_index, length } => {
            if length == 0 {
                return Some(AstNode::Hash {
                    pool_index: 0,
                    length: 0,
                });
            }
            let new = lookup(true, pool_index)?;
            Some(AstNode::Hash {
                pool_index: new,
                length,
            })
        }
        other => Some(other),
    }
}

/// [`to_parslet_compatible`] for the parse boundary: after normalizing,
/// the arena's array pool is compacted to the normalized tree — the raw
/// tree's array slots and the normalize pass's abandoned intermediates
/// are reclaimed — and every pool's spare capacity is released. The
/// hash pool's slots are kept (no second hash-pool rebuild).
///
/// The compaction is skipped when the arena's stored bytes are already
/// within 35x the input (the parse-end budget): the traversal would
/// spend more than it reclaims.
///
/// The returned node is the normalized tree; when compacted, every
/// other handle into this arena (including the raw tree handed in) is
/// invalid after the call. The string pool is kept (the normalized
/// tree's `StringRef`s index it). Callers that discard the raw tree
/// use this — the FFI tiers, `parse_with_builder`, the event/linearizer
/// paths; the capture materializer, which keeps using the raw subtree,
/// calls [`to_parslet_compatible`].
pub fn to_parslet_compatible_compact(node: &AstNode, arena: &mut AstArena, input: &str) -> AstNode {
    let mut scratch = TransformScratch::default();
    let mut shaped = to_parslet_compatible_in(node, arena, input, false, None, &mut scratch);
    drop(scratch);
    // The normalized tree's array slots are compacted and the dead raw
    // arrays are reclaimed; the hash pool keeps its slots (the parser
    // already trimmed its dead arrays and the normalized tree writes a
    // compact set), which stays well under the 45x boundary without a
    // second hash-pool rebuild (rs#1170).
    if !arena.within_compaction_ratio(COMPACT_RATIO_BUDGET) {
        let _ = arena.compact_arrays(std::slice::from_mut(&mut shaped));
    }
    arena.shrink_to_fit();
    shaped
}

/// [`to_parslet_compatible`] with ruby's `named` flag (rs#574): TRUE
/// exactly at a hash value (each key's value is a Named capture's
/// direct value), FALSE at sequence members and the root — the shallow
/// thread of `CanFlatten#flatten`. Drives the zero-match repetition
/// law: ruby's flatten_repetition returns [] under a Named wrapper and
/// the plain empty string (the zero-join) elsewhere.
///
/// `cache` (parsanol-rs#1169) answers unchanged raw containers in one
/// lookup; `None` is the plain non-incremental transform.
fn to_parslet_compatible_in(
    node: &AstNode,
    arena: &mut AstArena,
    input: &str,
    named: bool,
    mut cache: Option<&mut NormalizeCache>,
    scratch: &mut TransformScratch,
) -> AstNode {
    if let Some(hit) = cache.as_deref_mut().and_then(|c| c.lookup(node, named)) {
        return hit;
    }
    let out = match node {
        AstNode::Array { pool_index, length } => transform_array(
            *pool_index,
            *length,
            arena,
            input,
            named,
            &mut cache,
            scratch,
        ),
        AstNode::Hash { pool_index, length } => {
            transform_hash(*pool_index, *length, arena, input, &mut cache, scratch)
        }
        other => other.clone(),
    };
    if let Some(c) = cache {
        c.store(node, named, &out);
    }
    out
}

/// The tag class of an array's first item — the three tags the transform
/// treats specially, compared without allocating the tag text (rs#1189).
#[derive(Clone, Copy, PartialEq, Eq)]
enum ArrayTag {
    Maybe,
    Repetition,
    Other,
}

/// A depth-reused pool for the transform's per-node item vectors
/// (rs#1189): the raw tree has an array node every handful of leaves (21.9k
/// on the 152 KB JSON doc3), so a fresh `Vec` per array node was tens of
/// thousands of allocator calls. The pool holds only the vectors the active
/// recursion path is using; the transform's scratch dies with the call.
#[derive(Default)]
struct TransformScratch {
    items: Vec<Vec<AstNode>>,
}

impl TransformScratch {
    fn take(&mut self) -> Vec<AstNode> {
        self.items.pop().unwrap_or_default()
    }

    fn release(&mut self, mut items: Vec<AstNode>) {
        items.clear();
        self.items.push(items);
    }
}

/// The [`AstNode::Array`] arm of the transform: tag stripping,
/// `:maybe` / `:repetition` handling, and the sequence/repetition
/// flattening over the transformed items. Reads the array pool in place
/// (no per-array Vec copies, rs#1189).
fn transform_array(
    pool_index: u32,
    length: u32,
    arena: &mut AstArena,
    input: &str,
    named: bool,
    cache: &mut Option<&mut NormalizeCache>,
    scratch: &mut TransformScratch,
) -> AstNode {
    let start = pool_index as usize;
    let len = length as usize;

    // Only the FIRST element can be a tag (":sequence",
    // ":repetition", ":maybe"). Stripping ':'-prefixed strings
    // anywhere else would eat literal colons from the input,
    // which the Ruby transformer never does.
    let tag = if len > 0 {
        let first = arena.array_item_at(start, 0);
        tag_class(&first, arena)
    } else {
        None
    };
    let begin = if tag.is_some() { 1 } else { 0 };
    let content_len = len - begin;

    match tag {
        // A maybe flattens to its single value, never to an array.
        Some(ArrayTag::Maybe) => {
            if content_len == 0 {
                return arena.intern_string("");
            }
            let item = arena.array_item_at(start, begin);
            return to_parslet_compatible_in(
                &item,
                arena,
                input,
                false,
                cache.as_deref_mut(),
                scratch,
            );
        }
        // Repetitions keep their items (joined only when every
        // item is a string); they never merge named captures.
        // The EMPTY repetition is ruby's zero-match marker:
        // [] under a Named wrapper, "" (the zero-join) elsewhere.
        Some(ArrayTag::Repetition) if content_len == 0 => {
            if named {
                return store_array_node(&[], arena);
            }
            return arena.intern_string("");
        }
        // An empty :sequence matched no content and flattens to
        // "" (Ruby semantics; e.g. a labeled sequence of optional
        // clauses with none present).
        Some(ArrayTag::Other) if content_len == 0 => {
            return arena.intern_string("");
        }
        Some(_) | None => {}
    }

    let mut transformed_items = scratch.take();
    transformed_items.reserve(content_len);
    for index in 0..content_len {
        let item = arena.array_item_at(start, begin + index);
        transformed_items.push(to_parslet_compatible_in(
            &item,
            arena,
            input,
            false,
            cache.as_deref_mut(),
            scratch,
        ));
    }
    let out = match tag {
        Some(ArrayTag::Repetition) => flatten_repetition(&transformed_items, arena, input),
        _ => flatten_sequence(&transformed_items, arena, input),
    };
    scratch.release(transformed_items);
    out
}

/// The [`AstNode::Hash`] arm of the transform: single-key capture
/// wrappers (the common case) vs multi-key merges. Reads the hash pool
/// in place: no key `String` copies and no per-node Vec (rs#1189).
fn transform_hash(
    pool_index: u32,
    length: u32,
    arena: &mut AstArena,
    input: &str,
    cache: &mut Option<&mut NormalizeCache>,
    scratch: &mut TransformScratch,
) -> AstNode {
    if length == 1 {
        let (key_index, value) = arena.hash_pair_indexed_at(pool_index as usize, 0);
        transform_single_key_hash(key_index, &value, arena, input, cache, scratch)
    } else {
        transform_multi_key_hash(
            pool_index as usize,
            length as usize,
            arena,
            input,
            cache,
            scratch,
        )
    }
}

/// The text of a tag node (StringRef or InputRef pointing to a string
/// starting with ':'), or `None` when the node is not a tag.
fn tag_str<'a>(node: &AstNode, arena: &'a AstArena) -> Option<&'a str> {
    match node {
        AstNode::StringRef { pool_index } => {
            let (s, _, _, _) = arena.get_string_parts(*pool_index as usize);
            s.starts_with(':').then_some(s)
        }
        AstNode::InputRef { offset, length } => {
            let start = *offset as usize;
            let end = start + *length as usize;
            arena
                .get_input()
                .get(start..end)
                .filter(|s| s.starts_with(':'))
        }
        _ => None,
    }
}

/// The tag class of a node, when it is a tag.
fn tag_class(node: &AstNode, arena: &AstArena) -> Option<ArrayTag> {
    tag_str(node, arena).map(|text| match text {
        ":maybe" => ArrayTag::Maybe,
        ":repetition" => ArrayTag::Repetition,
        _ => ArrayTag::Other,
    })
}

/// Check if a node is a tag (StringRef or InputRef pointing to string starting with ':')
fn is_tag_node(node: &AstNode, arena: &AstArena) -> bool {
    tag_str(node, arena).is_some()
}

/// Array node whose first element is the given tag.
fn is_tagged_with(node: &AstNode, tag: &str, arena: &AstArena) -> bool {
    match node {
        AstNode::Array { pool_index, length } if *length > 0 => {
            let first = arena.array_item_at(*pool_index as usize, 0);
            tag_str(&first, arena) == Some(tag)
        }
        _ => false,
    }
}

/// Empty string node (zero-length input ref or empty interned string).
fn is_empty_string_node(node: &AstNode, arena: &AstArena) -> bool {
    match node {
        AstNode::InputRef { length, .. } => *length == 0,
        AstNode::StringRef { pool_index } => arena.get_string(*pool_index as usize).is_empty(),
        _ => false,
    }
}

/// Whether every array item is a single-key hash whose key is the
/// interned `key_index` (and there is at least one item). With
/// `skip_tags`, tag nodes are ignored rather than counted. Walks the
/// pool in place — no per-item Vec or key copy (rs#1189).
fn all_array_items_hash_with_key(
    start: usize,
    len: usize,
    skip_tags: bool,
    key_index: u32,
    arena: &AstArena,
) -> bool {
    let mut seen = 0;
    for index in 0..len {
        let item = arena.array_item_at(start, index);
        if skip_tags && is_tag_node(&item, arena) {
            continue;
        }
        seen += 1;
        if single_key_hash_index(&item, arena) != Some(key_index) {
            return false;
        }
    }
    seen > 0
}

/// Accumulates the stringlike parts of a flattened repetition/sequence
/// without copying their text: offsets and total length are recorded, and
/// a contiguous input-slice run is returned as one zero-copy `InputRef`
/// (`rs#1189`). Only a non-contiguous join needs a second pass to build
/// the concatenated string.
struct StringJoin {
    first_input_offset: Option<u32>,
    next_expected: Option<u32>,
    contiguous: bool,
    parts: usize,
    total_len: usize,
}

impl StringJoin {
    fn new() -> Self {
        StringJoin {
            first_input_offset: None,
            next_expected: None,
            contiguous: true,
            parts: 0,
            total_len: 0,
        }
    }

    /// Record one item; `false` when it is not stringlike (an InputRef or
    /// a StringRef) and the caller must take its fallback path.
    fn push(&mut self, node: &AstNode, arena: &AstArena, input: &str) -> bool {
        match node {
            AstNode::InputRef { offset, length } => {
                if self.first_input_offset.is_none() {
                    self.first_input_offset = Some(*offset);
                }
                if self
                    .next_expected
                    .is_some_and(|expected| expected != *offset)
                {
                    self.contiguous = false;
                }
                self.next_expected = Some(offset + length);
                if let Some(s) = input.get(*offset as usize..(*offset + *length) as usize) {
                    self.parts += 1;
                    self.total_len += s.len();
                }
                true
            }
            AstNode::StringRef { pool_index } => {
                let (s, _, _, _) = arena.get_string_parts(*pool_index as usize);
                if !s.starts_with(':') {
                    if !s.is_empty() {
                        self.contiguous = false;
                    }
                    self.parts += 1;
                    self.total_len += s.len();
                }
                true
            }
            _ => false,
        }
    }

    /// The joined text IS the input slice at the first offset when every
    /// non-empty part is an adjacent `InputRef` (empty StringRefs and
    /// skipped tags contribute nothing), so no bytes need to be copied.
    fn contiguous_slice(&self) -> Option<AstNode> {
        if self.contiguous && self.parts > 0 {
            self.first_input_offset.map(|offset| AstNode::InputRef {
                offset,
                length: self.total_len as u32,
            })
        } else {
            None
        }
    }
}

/// Visit the repetition's items with one level of nested arrays
/// expanded, pool items resolved, until `visit` returns `false`.
fn visit_flat(
    items: &[AstNode],
    arena: &AstArena,
    mut visit: impl FnMut(&AstNode) -> bool,
) -> bool {
    for item in items {
        match item {
            AstNode::Array { pool_index, length } => {
                let start = *pool_index as usize;
                for index in 0..*length as usize {
                    let node = arena.array_item_at(start, index);
                    if !visit(&node) {
                        return false;
                    }
                }
            }
            other => {
                if !visit(other) {
                    return false;
                }
            }
        }
    }
    true
}

/// Materialize the flattened repetition item list (only the fallback
/// paths need the owned Vec).
fn collect_flat(items: &[AstNode], arena: &AstArena) -> Vec<AstNode> {
    let mut flat = Vec::with_capacity(items.len());
    visit_flat(items, arena, |node| {
        flat.push(node.clone());
        true
    });
    flat
}

/// Append one stringlike item's text to a non-contiguous join.
fn append_join_part(joined: &mut String, node: &AstNode, arena: &AstArena, input: &str) {
    match node {
        AstNode::InputRef { offset, length } => {
            if let Some(s) = input.get(*offset as usize..(*offset + *length) as usize) {
                joined.push_str(s);
            }
        }
        AstNode::StringRef { pool_index } => {
            let (s, _, _, _) = arena.get_string_parts(*pool_index as usize);
            if !s.starts_with(':') {
                joined.push_str(s);
            }
        }
        _ => {}
    }
}

/// Repetition flattening (port of the Ruby transformer's
/// flatten_repetition): flatten one level of nested arrays, join when
/// every remaining item is a string, otherwise keep the item array.
/// The pool is walked in place; contiguous string runs stay zero-copy
/// `InputRef`s and only non-contiguous joins concatenate (rs#1189).
fn flatten_repetition(items: &[AstNode], arena: &mut AstArena, input: &str) -> AstNode {
    let mut total = 0usize;
    let mut any_hash = false;
    visit_flat(items, arena, |node| {
        total += 1;
        if matches!(node, AstNode::Hash { .. }) {
            any_hash = true;
        }
        true
    });
    if total == 0 {
        return store_array_node(&[], arena);
    }
    // Parslet flatten law (V3, ruby#231): when any iteration is a map,
    // keep exactly the map iterations and drop text/other items. The
    // corpus shape phase caught this divergence: Rust kept the text.
    if any_hash {
        let mut hashes = Vec::new();
        visit_flat(items, arena, |node| {
            if matches!(node, AstNode::Hash { .. }) {
                hashes.push(node.clone());
            }
            true
        });
        return store_array_node(&hashes, arena);
    }
    let mut state = StringJoin::new();
    let mut has_other = false;
    visit_flat(items, arena, |node| {
        if !state.push(node, arena, input) {
            has_other = true;
            return false;
        }
        true
    });
    if has_other {
        let flat = collect_flat(items, arena);
        return store_array_node(&flat, arena);
    }
    if state.parts == 0 {
        return arena.intern_string("");
    }
    if let Some(slice) = state.contiguous_slice() {
        return slice;
    }
    let mut joined = String::with_capacity(state.total_len);
    visit_flat(items, arena, |node| {
        append_join_part(&mut joined, node, arena, input);
        true
    });
    if state.parts == 1 {
        if let Some(offset) = state.first_input_offset {
            return AstNode::InputRef {
                offset,
                length: joined.len() as u32,
            };
        }
    }
    arena.intern_string(&joined)
}

fn store_array_node(items: &[AstNode], arena: &mut AstArena) -> AstNode {
    let (pool_index, length) = arena.store_array(items);
    AstNode::Array { pool_index, length }
}

/// Transform a single-key hash (the common case)
///
/// Single-key hashes are produced by named captures like `.label("name")`.
/// Ports the Ruby transformer's transform_single_key_hash, including its
/// repetition detection: a repetition value keeps its items (each
/// non-hash item re-wrapped under the key) instead of merging.
/// Ruby parity: a capture whose raw child is an ABSENT optional
/// ([":maybe"] tagged empty array) flattens to nil, never "" — the
/// named-maybe arm of CanFlatten#flatten. Only a direct capture knows
/// the named context; inside sequences the unnamed arm ("") applies.
fn raw_value_is_absent_maybe(value: &AstNode, arena: &AstArena) -> bool {
    let AstNode::Array { pool_index, length } = value else {
        return false;
    };
    if *length == 0 {
        return false;
    }
    let start = *pool_index as usize;
    let first = arena.array_item_at(start, 0);
    if tag_str(&first, arena) != Some(":maybe") {
        return false;
    }
    (0..*length as usize).all(|index| is_tag_node(&arena.array_item_at(start, index), arena))
}

fn transform_single_key_hash(
    key_index: u32,
    value: &AstNode,
    arena: &mut AstArena,
    input: &str,
    cache: &mut Option<&mut NormalizeCache>,
    scratch: &mut TransformScratch,
) -> AstNode {
    if raw_value_is_absent_maybe(value, arena) {
        return wrap_with_key_indexed(key_index, AstNode::Nil, arena);
    }
    // The key's value is the Named capture's direct value (named=true,
    // rs#574's shallow flag).
    let transformed =
        to_parslet_compatible_in(value, arena, input, true, cache.as_deref_mut(), scratch);

    let is_tagged_repetition = is_tagged_with(value, ":repetition", arena);
    let is_raw_array_repetition = match value {
        AstNode::Array { pool_index, length } => all_array_items_hash_with_key(
            *pool_index as usize,
            *length as usize,
            true,
            key_index,
            arena,
        ),
        _ => false,
    };
    let is_empty_repetition = matches!(value, AstNode::Array { length: 0, .. });
    let is_transformed_repetition = match &transformed {
        AstNode::Array { pool_index, length } => all_array_items_hash_with_key(
            *pool_index as usize,
            *length as usize,
            false,
            key_index,
            arena,
        ),
        _ => false,
    };
    let is_repetition = is_tagged_repetition
        || is_raw_array_repetition
        || is_transformed_repetition
        || is_empty_repetition;

    if is_repetition {
        transform_repetition_value(key_index, transformed, arena)
    } else if let AstNode::Array { .. } = transformed {
        transform_array_value(key_index, &transformed, arena)
    } else {
        wrap_with_key_indexed(key_index, transformed, arena)
    }
}

fn wrap_with_key_indexed(key_index: u32, value: AstNode, arena: &mut AstArena) -> AstNode {
    let (pool_idx, len) = arena.store_hash_indexed_key(key_index, value);
    AstNode::Hash {
        pool_index: pool_idx,
        length: len,
    }
}

/// Port of the Ruby transformer's transform_repetition_value.
fn transform_repetition_value(
    key_index: u32,
    transformed: AstNode,
    arena: &mut AstArena,
) -> AstNode {
    let result = match &transformed {
        AstNode::Array { pool_index, length } => {
            let start = *pool_index as usize;
            let len = *length as usize;
            if len == 0 {
                store_array_node(&[], arena)
            } else if (0..len)
                .all(|index| matches!(arena.array_item_at(start, index), AstNode::Hash { .. }))
            {
                transformed.clone()
            } else {
                let mut rewrapped = Vec::with_capacity(len);
                for index in 0..len {
                    let item = arena.array_item_at(start, index);
                    rewrapped.push(wrap_with_key_indexed(key_index, item, arena));
                }
                store_array_node(&rewrapped, arena)
            }
        }
        other if is_empty_string_node(other, arena) => store_array_node(&[], arena),
        other => other.clone(),
    };
    wrap_with_key_indexed(key_index, result, arena)
}

/// Port of the Ruby transformer's transform_array_value (non-repetition
/// arrays): empty arrays become an empty string, anything else is kept.
fn transform_array_value(key_index: u32, transformed: &AstNode, arena: &mut AstArena) -> AstNode {
    let value = if let AstNode::Array { length: 0, .. } = transformed {
        arena.intern_string("")
    } else {
        transformed.clone()
    };
    wrap_with_key_indexed(key_index, value, arena)
}

/// Transform a multi-key hash (rare case). Reads the pairs in place:
/// no per-pair key `String` copies, no intermediate refs Vec (rs#1189).
fn transform_multi_key_hash(
    pool_index: usize,
    length: usize,
    arena: &mut AstArena,
    input: &str,
    cache: &mut Option<&mut NormalizeCache>,
    scratch: &mut TransformScratch,
) -> AstNode {
    let mut transformed: Vec<(u32, AstNode)> = Vec::with_capacity(length);
    for index in 0..length {
        let (key_index, value) = arena.hash_pair_indexed_at(pool_index, index);
        let value = if raw_value_is_absent_maybe(&value, arena) {
            AstNode::Nil
        } else {
            // Each key's value is a Named capture's direct value
            // (named=true, rs#574's shallow flag).
            to_parslet_compatible_in(&value, arena, input, true, cache.as_deref_mut(), scratch)
        };
        transformed.push((key_index, value));
    }
    let (pool_idx, len) = arena.store_hash_indexed(&transformed);
    AstNode::Hash {
        pool_index: pool_idx,
        length: len,
    }
}

/// The interned key index of a single-key hash node, when it is one.
fn single_key_hash_index(node: &AstNode, arena: &AstArena) -> Option<u32> {
    match node {
        AstNode::Hash { pool_index, length } if *length == 1 => {
            Some(arena.hash_key_index_at(*pool_index as usize, 0))
        }
        _ => None,
    }
}

/// Flatten a sequence according to Parslet semantics
///
/// This is the core transformation logic that implements:
/// 1. Merge named captures into single hash
/// 2. Discard unnamed strings when named captures present
/// 3. Handle repetition vs wrapper patterns
fn flatten_sequence(items: &[AstNode], arena: &mut AstArena, input: &str) -> AstNode {
    if items.is_empty() {
        return AstNode::Array {
            pool_index: 0,
            length: 0,
        };
    }

    // Ruby CanFlatten#flatten_sequence is a left fold of merge_fold.
    // Critically, Hash+Array hoists (`[hash] + array`) rather than
    // splicing the array first — that distinction is what keeps
    // `item >> (sep >> item).repeat` as a list when `sep` is a named
    // capture (EXPRESS `op_comma`, `op_delim`). Splicing first turns
    // those into Hash+Hash pairs that last-wins-merge and drop every
    // element but the last (the multi-parameter/attribute bug).
    //
    // Array+"" / Array+Nil keep the array (#83): an empty-maybe's ""
    // behaves like parslet's nil and is dropped when a structured
    // sibling is present.
    if items
        .iter()
        .any(|i| matches!(i, AstNode::Array { .. } | AstNode::Nil))
    {
        return fold_sequence_ruby(items, arena, input);
    }

    // DON'T unwrap single items - let the caller handle this
    // This preserves repetition results like [{:x => 1}]
    // The caller (transform_single_key_hash or parent sequence) will decide
    // whether to merge or keep as array based on context
    if items.len() == 1 {
        // Check if this single item is a hash (repetition result)
        // If so, return it as an array to preserve the repetition structure
        if matches!(items[0], AstNode::Hash { .. }) {
            let (pool_idx, len) = arena.store_array(items);
            return AstNode::Array {
                pool_index: pool_idx,
                length: len,
            };
        }
        // Non-hash single item: return as-is
        return items[0].clone();
    }

    // SEQUENCE PATTERN: proceed with existing merge logic
    // Second pass: collect all data without mutating arena. Keys are
    // interned pool indexes: equality is u32 equality and the final
    // store skips re-interning.
    //
    // A sequence of sibling hashes merges last-wins, matching Ruby
    // `CanFlatten#merge_fold` / Parslet ("Duplicate subtrees while
    // merging result ... only the values of the latter will be kept").
    // True repetitions arrive as `:repetition`-tagged arrays (handled
    // above) or as array items (the `fold_sequence_ruby` path), so a
    // flat run of hashes never means "keep as array": the earlier
    // duplicate-key → array heuristic misread same-label captures in
    // one sequence — e.g. a JSON member whose key and value both carry
    // the `string` label — as a repetition as soon as the two hashes
    // shared an interned key index (rs#1176, the VM lane's wire).
    let mut merged_hash: Vec<(u32, AstNode)> = Vec::new();
    let mut strings = StringJoin::new();
    let mut total_items = 0;

    for item in items {
        match item {
            AstNode::Hash { pool_index, length } => {
                let start = *pool_index as usize;
                for index in 0..*length as usize {
                    let (k, v) = arena.hash_pair_indexed_at(start, index);
                    // Check if key already exists (will be overwritten)
                    if let Some(pos) = merged_hash.iter().position(|(key, _)| *key == k) {
                        merged_hash[pos] = (k, v);
                    } else {
                        merged_hash.push((k, v));
                    }
                }
                total_items += 1;
            }
            AstNode::InputRef { .. } | AstNode::StringRef { .. } => {
                strings.push(item, arena, input);
                total_items += 1;
            }
            // Arrays and Nils never reach this loop: the fold above
            // handles every sequence carrying one.
            AstNode::Array { .. } | AstNode::Nil => {}
            _ => {
                total_items += 1;
            }
        }
    }

    // PARSLET SEQUENCE SEMANTICS:
    // If there are named captures (hashes), return ONLY the merged hash:
    // duplicate labels merge last-wins (Ruby CanFlatten#merge_fold).
    if !merged_hash.is_empty() {
        let (pool_idx, len) = arena.store_hash_indexed(&merged_hash);
        return AstNode::Hash {
            pool_index: pool_idx,
            length: len,
        };
    }

    // No named captures - handle strings
    if strings.parts > 0 {
        if strings.parts == 1 {
            // Return single string as InputRef with correct offset
            if let Some(offset) = strings.first_input_offset {
                return AstNode::InputRef {
                    offset,
                    length: strings.total_len as u32,
                };
            }
            let text = items
                .iter()
                .find_map(|item| match item {
                    AstNode::StringRef { pool_index } => {
                        let (s, _, _, _) = arena.get_string_parts(*pool_index as usize);
                        (!s.starts_with(':')).then(|| s.to_string())
                    }
                    _ => None,
                })
                .unwrap_or_default();
            return arena.intern_string(&text);
        }
        // A consecutive input-slice run decodes from the raw input, so
        // it needs no copy; across a consumed-but-valueless gap the
        // joined value must ride the pool (ruby keeps the concatenated
        // string).
        if let Some(slice) = strings.contiguous_slice() {
            return slice;
        }
        let mut joined = String::with_capacity(strings.total_len);
        for item in items {
            append_join_part(&mut joined, item, arena, input);
        }
        return arena.intern_string(&joined);
    }

    // Only other items
    if total_items == 0 {
        return AstNode::Array {
            pool_index: 0,
            length: 0,
        };
    }

    if items.len() == 1 {
        items[0].clone()
    } else {
        let (pool_idx, len) = arena.store_array(items);
        AstNode::Array {
            pool_index: pool_idx,
            length: len,
        }
    }
}

/// Left-fold a sequence with Ruby CanFlatten#merge_fold semantics.
///
/// Preserves the Hash↔Array distinction that splicing would destroy:
/// `item >> (sep >> item).repeat` stays a list even when `sep` is named.
fn fold_sequence_ruby(items: &[AstNode], arena: &mut AstArena, input: &str) -> AstNode {
    let mut acc: Option<AstNode> = None;
    for item in items {
        // Drop bare nils and empty arrays (absent optionals / failed
        // maybes / zero-occurrence repetitions — Ruby can_flatten
        // skips both and merges siblings). Treated as Nil above.
        if matches!(item, AstNode::Nil) {
            continue;
        }
        if let AstNode::Array { pool_index, length } = item {
            if *length == 0 {
                continue;
            }
            // Inflate a (start, start) view so the merge_fold below
            // can match on it; cheaper than cloning the array values
            // into a new AstNode just to check.
            let _ = *pool_index;
        }
        acc = Some(match acc {
            None => item.clone(),
            Some(left) => merge_fold_ruby(left, item.clone(), arena, input),
        });
    }
    match acc {
        Some(node) => node,
        None => arena.intern_string(""),
    }
}

/// Ruby `CanFlatten#merge_fold` — equal types merge, unequal hoist.
fn merge_fold_ruby(left: AstNode, right: AstNode, arena: &mut AstArena, input: &str) -> AstNode {
    match (&left, &right) {
        // Hash + Hash → last-wins merge (duplicate .as labels in a pure sequence).
        (
            AstNode::Hash {
                pool_index: lp,
                length: ll,
            },
            AstNode::Hash {
                pool_index: rp,
                length: rl,
            },
        ) => {
            let mut merged: Vec<(u32, AstNode)> = Vec::with_capacity((*ll + *rl) as usize);
            for index in 0..*ll as usize {
                let (k, v) = arena.hash_pair_indexed_at(*lp as usize, index);
                if let Some(pos) = merged.iter().position(|(key, _)| *key == k) {
                    merged[pos] = (k, v);
                } else {
                    merged.push((k, v));
                }
            }
            for index in 0..*rl as usize {
                let (k, v) = arena.hash_pair_indexed_at(*rp as usize, index);
                if let Some(pos) = merged.iter().position(|(key, _)| *key == k) {
                    merged[pos] = (k, v);
                } else {
                    merged.push((k, v));
                }
            }
            let (pool_idx, len) = arena.store_hash_indexed(&merged);
            AstNode::Hash {
                pool_index: pool_idx,
                length: len,
            }
        }

        // Array + Array → concat.
        (
            AstNode::Array {
                pool_index: lp,
                length: ll,
            },
            AstNode::Array {
                pool_index: rp,
                length: rl,
            },
        ) => {
            let mut out = Vec::with_capacity((*ll + *rl) as usize);
            for index in 0..*ll as usize {
                out.push(arena.array_item_at(*lp as usize, index));
            }
            for index in 0..*rl as usize {
                out.push(arena.array_item_at(*rp as usize, index));
            }
            let (pool_idx, len) = arena.store_array(&out);
            AstNode::Array {
                pool_index: pool_idx,
                length: len,
            }
        }

        // Hash + Array → [hash] + array  (list pattern: first item + repetition).
        (AstNode::Hash { .. }, AstNode::Array { pool_index, length }) => {
            let mut out = Vec::with_capacity(*length as usize + 1);
            out.push(left);
            for index in 0..*length as usize {
                out.push(arena.array_item_at(*pool_index as usize, index));
            }
            let (pool_idx, len) = arena.store_array(&out);
            AstNode::Array {
                pool_index: pool_idx,
                length: len,
            }
        }

        // Array + Hash → array + [hash].
        (AstNode::Array { pool_index, length }, AstNode::Hash { .. }) => {
            let mut out = Vec::with_capacity(*length as usize + 1);
            for index in 0..*length as usize {
                out.push(arena.array_item_at(*pool_index as usize, index));
            }
            out.push(right);
            let (pool_idx, len) = arena.store_array(&out);
            AstNode::Array {
                pool_index: pool_idx,
                length: len,
            }
        }

        // Structured + stringlike → keep structured (unnamed tokens discarded
        // when named captures / arrays are present). Covers #83 empty-maybe "".
        (AstNode::Hash { .. } | AstNode::Array { .. }, other) if is_stringlike(other, arena) => {
            left
        }
        (other, AstNode::Hash { .. } | AstNode::Array { .. }) if is_stringlike(other, arena) => {
            right
        }

        // Both stringlike: Ruby parity (CanFlatten#merge_fold) —
        // Slice+Slice concatenates keeping the left offset; a plain
        // String meeting a Slice loses ("the slice wins"); two plain
        // Strings concatenate without position.
        (l, r) if is_stringlike(l, arena) && is_stringlike(r, arena) => {
            let l_has_offset = matches!(l, AstNode::InputRef { .. });
            let r_has_offset = matches!(r, AstNode::InputRef { .. });
            match (l_has_offset, r_has_offset) {
                (true, true) => {
                    let (
                        AstNode::InputRef {
                            offset: lo,
                            length: l_len,
                        },
                        AstNode::InputRef {
                            offset: ro,
                            length: r_len,
                        },
                    ) = (l, r)
                    else {
                        unreachable!("both operands are InputRefs");
                    };
                    let ls = input
                        .get(*lo as usize..(*lo + *l_len) as usize)
                        .unwrap_or("");
                    let rs = input
                        .get(*ro as usize..(*ro + *r_len) as usize)
                        .unwrap_or("");
                    // Two slices merge zero-copy only when they are
                    // contiguous: an InputRef decodes as the raw input
                    // slice, so across a consumed-but-valueless gap
                    // (Ignore/Trivia) it would read the gap's bytes and
                    // lose the true value — ruby keeps the concatenated
                    // string ("a" + "b" over trivia is "ab"@0). Ride the
                    // string pool instead.
                    if *lo + *l_len == *ro {
                        AstNode::InputRef {
                            offset: *lo,
                            length: (ls.len() + rs.len()) as u32,
                        }
                    } else {
                        let mut joined = String::with_capacity(ls.len() + rs.len());
                        joined.push_str(ls);
                        joined.push_str(rs);
                        arena.intern_string(&joined)
                    }
                }
                (true, false) => l.clone(),
                (false, true) => r.clone(),
                (false, false) => {
                    let mut joined = String::new();
                    for node in [l, r] {
                        if let AstNode::StringRef { pool_index } = node {
                            let (s, _, _, _) = arena.get_string_parts(*pool_index as usize);
                            joined.push_str(s);
                        }
                    }
                    arena.intern_string(&joined)
                }
            }
        }

        // Fallback: prefer structured side, else right.
        (AstNode::Hash { .. } | AstNode::Array { .. }, _) => left,
        (_, AstNode::Hash { .. } | AstNode::Array { .. }) => right,
        _ => right,
    }
}

fn is_stringlike(node: &AstNode, arena: &AstArena) -> bool {
    match node {
        AstNode::InputRef { .. } => true,
        AstNode::StringRef { pool_index } => {
            let s = arena.get_string(*pool_index as usize);
            !s.starts_with(':') // tags are metadata, not content
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::portable::grammar::{Atom, Grammar, RepetitionTag};
    use crate::portable::parser::PortableParser;
    use crate::portable::parser_dsl::{dynamic, re, ref_, seq, str, GrammarBuilder, ParsletExt};

    #[test]
    fn merged_text_across_trivia_keeps_the_true_value() {
        // seq[Trivia(ws*), "a", Trivia(ws*), "b"] over "a b": ruby keeps
        // the concatenated value "ab"@0 — the merged node must not decode
        // as the raw input slice across the trivia gap (which reads "a ").
        let mut grammar = Grammar::new();
        let ws_re = grammar.add_atom(Atom::Re {
            pattern: r"\s".to_string(),
        });
        let ws = grammar.add_atom(Atom::Repetition {
            atom: ws_re,
            min: 0,
            max: None,
            tag: RepetitionTag::Repetition,
        });
        let skip = grammar.add_atom(Atom::Trivia { atom: ws });
        let a = grammar.add_atom(Atom::Str {
            pattern: "a".to_string(),
        });
        let b = grammar.add_atom(Atom::Str {
            pattern: "b".to_string(),
        });
        grammar.root = grammar.add_atom(Atom::Sequence {
            atoms: vec![skip, a, skip, b],
        });

        let (result, arena) = parse_and_transform("a b", &grammar);
        let text = match &result {
            AstNode::StringRef { pool_index } => arena.get_string(*pool_index as usize).to_string(),
            other => panic!("expected pooled string, got {other:?}"),
        };
        assert_eq!(text, "ab");
    }

    #[test]
    fn joined_repetition_across_trivia_keeps_the_true_value() {
        // rep(seq[Trivia(ws*), letter]) over "a b": iterations contribute
        // non-contiguous slices "a" and "b"; the joined repetition value
        // must read "ab", not the slice across the gap.
        let mut grammar = Grammar::new();
        let ws_re = grammar.add_atom(Atom::Re {
            pattern: r"\s".to_string(),
        });
        let ws = grammar.add_atom(Atom::Repetition {
            atom: ws_re,
            min: 0,
            max: None,
            tag: RepetitionTag::Repetition,
        });
        let skip = grammar.add_atom(Atom::Trivia { atom: ws });
        let letter = grammar.add_atom(Atom::Re {
            pattern: "[a-z]".to_string(),
        });
        let body = grammar.add_atom(Atom::Sequence {
            atoms: vec![skip, letter],
        });
        grammar.root = grammar.add_atom(Atom::Repetition {
            atom: body,
            min: 1,
            max: None,
            tag: RepetitionTag::Repetition,
        });

        let (result, arena) = parse_and_transform("a b", &grammar);
        let text = match &result {
            AstNode::StringRef { pool_index } => arena.get_string(*pool_index as usize).to_string(),
            other => panic!("expected pooled string, got {other:?}"),
        };
        assert_eq!(text, "ab");
    }

    #[test]
    fn compact_boundary_reclaims_the_raw_tree_and_dead_intermediates() {
        let grammar = GrammarBuilder::new()
            .rule(
                "schema",
                seq(vec![
                    dynamic(str("SCHEMA ")),
                    dynamic(re("[a-z]+").label("name")),
                    dynamic(str(";")),
                ]),
            )
            .build();
        let input = "SCHEMA test;";
        let mut arena = AstArena::for_input(input.len());
        let mut parser = PortableParser::new(&grammar, input, &mut arena);
        let raw = parser.parse().unwrap();
        let (raw_arr, raw_hash, _, _) = arena.pool_stats();
        // Push the stored bytes past the 35x input budget so the
        // normalize boundary runs the compaction.
        for _ in 0..100 {
            arena.store_array(&[AstNode::Nil]);
        }
        let shaped = to_parslet_compatible_compact(&raw, &mut arena, input);
        let (arr, hash, _, _) = arena.pool_stats();
        assert_eq!(arr, 0, "no raw array slot survives the normalize boundary");
        assert!(raw_arr > arr, "the raw tree's array slots were reclaimed");
        // The hash pool's slots are kept (no second hash-pool rebuild);
        // the normalized tree's own one-pair hash is among them.
        assert!(hash >= 1 && raw_hash <= hash);
        let AstNode::Hash { pool_index, length } = shaped else {
            panic!("expected the normalized hash");
        };
        let pairs = arena.get_hash_items(pool_index as usize, length as usize);
        assert_eq!(pairs.len(), 1);
        assert_eq!(pairs[0].0, "name");
    }

    #[test]
    fn compact_boundary_skips_when_under_the_memory_ratio_budget() {
        let grammar = GrammarBuilder::new()
            .rule(
                "schema",
                seq(vec![
                    dynamic(str("SCHEMA ")),
                    dynamic(re("[a-z]+").label("name")),
                    dynamic(str(";")),
                ]),
            )
            .build();
        let input = "SCHEMA test;";
        let mut arena = AstArena::for_input(input.len());
        let mut parser = PortableParser::new(&grammar, input, &mut arena);
        let raw = parser.parse().unwrap();
        let (raw_arr, _, _, _) = arena.pool_stats();
        let shaped = to_parslet_compatible_compact(&raw, &mut arena, input);
        assert_eq!(
            arena.pool_stats().0,
            raw_arr,
            "within 35x input the normalize boundary leaves the array pool alone"
        );
        let AstNode::Hash { pool_index, length } = shaped else {
            panic!("expected the normalized hash");
        };
        assert_eq!(
            arena.get_hash_items(pool_index as usize, length as usize)[0].0,
            "name"
        );
    }

    fn parse_and_transform(input: &str, grammar: &Grammar) -> (AstNode, AstArena) {
        let mut arena = AstArena::for_input(input.len());
        let mut parser = PortableParser::new(grammar, input, &mut arena);
        let raw = parser.parse().unwrap();
        let transformed = to_parslet_compatible(&raw, &mut arena, input);
        (transformed, arena)
    }

    #[test]
    fn duplicate_labels_in_a_sequence_merge_last_wins() {
        // rs#1176: two captures sharing one label in a single sequence merge
        // last-wins (Ruby CanFlatten#merge_fold / Parslet's "Duplicate
        // subtrees ... only the values of the latter will be kept"), never a
        // repetition array. The bug surfaced when the VM and walker trees
        // shared an interned key index for the label (a JSON member's key
        // and value are both captured as `string`).
        let grammar = GrammarBuilder::new()
            .rule(
                "root",
                seq(vec![
                    dynamic(str("a").label("x")),
                    dynamic(str(":")),
                    dynamic(str("b").label("x")),
                ]),
            )
            .build();

        let (result, arena) = parse_and_transform("a:b", &grammar);
        let AstNode::Hash { pool_index, length } = result else {
            panic!("Expected hash, got {result:?}");
        };
        let pairs = arena.get_hash_items(pool_index as usize, length as usize);
        assert_eq!(pairs.len(), 1, "duplicate label collapses to one key");
        assert_eq!(pairs[0].0, "x");
        let AstNode::InputRef { offset, length } = pairs[0].1 else {
            panic!("expected the last value slice, got {:?}", pairs[0].1);
        };
        assert_eq!(
            &"a:b"[offset as usize..(offset + length) as usize],
            "b",
            "last value wins"
        );
    }

    #[test]
    fn test_sequence_flattening() {
        // Grammar: str("SCHEMA ") >> re("[a-z]+").label("name") >> str(";")
        let grammar = GrammarBuilder::new()
            .rule(
                "schema",
                seq(vec![
                    dynamic(str("SCHEMA ")),
                    dynamic(re("[a-z]+").label("name")),
                    dynamic(str(";")),
                ]),
            )
            .build();

        let (result, arena) = parse_and_transform("SCHEMA test;", &grammar);

        // Should produce: {:name => "test"}
        if let AstNode::Hash { pool_index, length } = result {
            let pairs = arena.get_hash_items(pool_index as usize, length as usize);
            assert_eq!(pairs.len(), 1);
            assert_eq!(pairs[0].0, "name");
        } else {
            panic!("Expected hash, got {:?}", result);
        }
    }

    #[test]
    fn test_repetition_pattern() {
        // Grammar: re("[a-z]").label("letter").repeat(1, None)
        // This produces: Repetition(Named("letter", Match("[a-z]")), 1, None)
        // Which parses "abc" into: [{letter: "a"}, {letter: "b"}, {letter: "c"}]
        // After transformation, this should stay as an array of hashes (repetition pattern)
        // The array is tagged with :repetition for proper transformation
        let grammar = GrammarBuilder::new()
            .rule("letters", re("[a-z]").label("letter").repeat(1, None))
            .build();

        let (result, arena) = parse_and_transform("abc", &grammar);

        // For repetition pattern with named captures BEFORE repeat,
        // the result should be an ARRAY with :repetition tag + hashes
        if let AstNode::Array { pool_index, length } = result {
            let items = arena.get_array(pool_index as usize, length as usize);
            // Array has 3 items (tag is stripped by to_parslet_compatible)
            assert_eq!(
                items.len(),
                3,
                "should have 3 hash items after tag stripping"
            );

            // All items should be hashes with key "letter" (no tag after stripping)
            for item in items.iter() {
                if let AstNode::Hash {
                    pool_index: h_p,
                    length: h_l,
                } = item
                {
                    let pairs = arena.get_hash_items(*h_p as usize, *h_l as usize);
                    assert_eq!(pairs.len(), 1);
                    assert_eq!(pairs[0].0, "letter");
                } else {
                    panic!("Expected hash in array, got {:?}", item);
                }
            }
        } else {
            panic!("Expected array, got {:?}", result);
        }
    }

    #[test]
    fn test_named_capture_before_repeat() {
        // Grammar: re("[a-z]+").repeat(1, None).label("word")
        let grammar = GrammarBuilder::new()
            .rule("word", re("[a-z]+").repeat(1, None).label("word"))
            .build();

        let (result, arena) = parse_and_transform("hello", &grammar);

        // Should produce: {:word => "hello"}
        if let AstNode::Hash { pool_index, length } = result {
            let pairs = arena.get_hash_items(pool_index as usize, length as usize);
            assert_eq!(pairs.len(), 1);
            assert_eq!(pairs[0].0, "word");
        } else {
            panic!("Expected hash, got {:?}", result);
        }
    }

    #[test]
    fn test_same_outer_key_repetition() {
        // Grammar: A.repeat.label("x") >> B.repeat.label("x")
        // This produces: [{x: A1}, {x: A2}, {x: B1}, {x: B2}]
        // All hashes have the same outer key "x" -> should be REPETITION
        let grammar = GrammarBuilder::new()
            .rule(
                "test",
                seq(vec![
                    str("a").label("x").repeat(1, None),
                    str("b").label("x").repeat(1, None),
                ]),
            )
            .build();

        let (result, arena) = parse_and_transform("ab", &grammar);

        // Should produce an ARRAY (repetition pattern), not a merged hash
        match result {
            AstNode::Array { pool_index, length } => {
                let items = arena.get_array(pool_index as usize, length as usize);
                assert_eq!(items.len(), 2, "should have 2 items in array");
            }
            AstNode::Hash { pool_index, length } => {
                let pairs = arena.get_hash_items(pool_index as usize, length as usize);
                panic!(
                    "Expected array, got hash with {} keys: {:?}",
                    pairs.len(),
                    pairs.iter().map(|(k, _)| k).collect::<Vec<_>>()
                );
            }
            _ => panic!("Expected array, got {:?}", result),
        }
    }

    #[test]
    fn test_separator_repetition_pattern() {
        // Grammar: item >> (separator >> item).repeat  (X (',' X)*)
        // The first item and repetition items share the same key (:name).
        // The has_duplicate_labels check must NOT incorrectly merge these.
        // This is the pattern used in EXPRESS USE clauses:
        //   namedTypeOrRename >> (op_comma >> namedTypeOrRename).repeat
        let grammar = GrammarBuilder::new()
            .rule(
                "list",
                seq(vec![
                    dynamic(ref_("item")),
                    dynamic(seq(vec![dynamic(ref_("sep")), dynamic(ref_("item"))]).many()),
                ]),
            )
            .rule("item", re("[a-z]+").label("name"))
            .rule("sep", str(","))
            .build();

        let (result, arena) = parse_and_transform("a,b", &grammar);

        // The result should be an array with 2 items (not merged into 1)
        match result {
            AstNode::Array { pool_index, length } => {
                let items = arena.get_array(pool_index as usize, length as usize);
                assert_eq!(
                    items.len(),
                    2,
                    "should have 2 items in array, got {}: {:?}",
                    items.len(),
                    items
                );

                // Both items should be hashes with key "name"
                for (i, item) in items.iter().enumerate() {
                    if let AstNode::Hash {
                        pool_index: h_p,
                        length: h_l,
                    } = item
                    {
                        let pairs = arena.get_hash_items(*h_p as usize, *h_l as usize);
                        assert_eq!(
                            pairs.len(),
                            1,
                            "item {} should have 1 key, got {}: {:?}",
                            i,
                            pairs.len(),
                            pairs.iter().map(|(k, _)| k).collect::<Vec<_>>()
                        );
                        assert_eq!(pairs[0].0, "name", "item {} should have key 'name'", i);
                    } else {
                        panic!("Expected hash for item {}, got {:?}", i, item);
                    }
                }
            }
            AstNode::Hash { pool_index, length } => {
                let pairs = arena.get_hash_items(pool_index as usize, length as usize);
                panic!(
                    "Expected array, got hash with {} keys: {:?}",
                    pairs.len(),
                    pairs.iter().map(|(k, _)| k).collect::<Vec<_>>()
                );
            }
            _ => panic!("Expected array, got {:?}", result),
        }
    }

    #[test]
    fn test_literal_colon_not_stripped_as_tag() {
        // Grammar: str("--") >> match("[0-9IP:]").repeat(1, None), all
        // labeled "m". A ':' in the input is content, not a tag: the
        // joined string must keep every character. (Regressed as
        // "--IP1:" remarks truncating to "--I" when colons were
        // stripped anywhere in an array.)
        let grammar = GrammarBuilder::new()
            .rule(
                "test",
                seq(vec![
                    dynamic(str("--")),
                    dynamic(re("[0-9IP:]").repeat(1, None)),
                ])
                .label("m"),
            )
            .build();

        let (result, arena) = parse_and_transform("--IP1:", &grammar);

        let text = match &result {
            AstNode::Hash { pool_index, length } => {
                let pairs = arena.get_hash_items(*pool_index as usize, *length as usize);
                assert_eq!(pairs.len(), 1);
                match &pairs[0].1 {
                    AstNode::StringRef { pool_index } => {
                        arena.get_string(*pool_index as usize).to_string()
                    }
                    AstNode::InputRef { offset, length } => "--IP1:"
                        .get(*offset as usize..(*offset + *length) as usize)
                        .expect("valid range")
                        .to_string(),
                    other => panic!("expected string, got {:?}", other),
                }
            }
            other => panic!("expected hash, got {:?}", other),
        };
        assert_eq!(text, "--IP1:");
    }

    #[test]
    fn test_named_separator_repetition_pattern() {
        // Same shape as test_separator_repetition_pattern but the
        // separator is a named capture — exactly the EXPRESS
        // `op_comma` / `op_delim` / `op_colon` pattern that the
        // previous flatten_sequence dropped when the inner .as made
        // sibling hashes multi-key. The fold-based path keeps the
        // Hash+Array hoist.
        let grammar = GrammarBuilder::new()
            .rule(
                "list",
                seq(vec![
                    dynamic(ref_("item")),
                    dynamic(seq(vec![dynamic(ref_("sep")), dynamic(ref_("item"))]).many()),
                ]),
            )
            .rule("item", re("[a-z]+").label("name"))
            .rule("sep", str(",").label("sep"))
            .build();

        let (result, arena) = parse_and_transform("a,b,c", &grammar);

        match result {
            AstNode::Array { pool_index, length } => {
                let items = arena.get_array(pool_index as usize, length as usize);
                assert_eq!(
                    items.len(),
                    3,
                    "should have 3 items in array, got {}: {:?}",
                    items.len(),
                    items
                );
                if let AstNode::Hash {
                    pool_index: h_p,
                    length: h_l,
                } = &items[0]
                {
                    let pairs = arena.get_hash_items(*h_p as usize, *h_l as usize);
                    assert_eq!(
                        pairs.len(),
                        1,
                        "item 0 should have 1 key, got {:?}",
                        pairs.iter().map(|(k, _)| k).collect::<Vec<_>>()
                    );
                    assert_eq!(pairs[0].0, "name");
                } else {
                    panic!("expected name hash for item 0, got {:?}", items[0]);
                }
                for (i, item) in items.iter().enumerate().skip(1) {
                    if let AstNode::Hash {
                        pool_index: h_p,
                        length: h_l,
                    } = item
                    {
                        let pairs = arena.get_hash_items(*h_p as usize, *h_l as usize);
                        let keys: std::collections::HashSet<_> =
                            pairs.iter().map(|(k, _)| k.as_str()).collect();
                        assert!(
                            keys.contains("name") && keys.contains("sep"),
                            "item {i} should have sep+name keys, got {:?}",
                            pairs.iter().map(|(k, _)| k).collect::<Vec<_>>()
                        );
                    } else {
                        panic!("expected sep+name hash, got {:?}", item);
                    }
                }
            }
            AstNode::Hash { pool_index, length } => {
                let pairs = arena.get_hash_items(pool_index as usize, length as usize);
                panic!(
                    "Expected array, got hash with {} keys: {:?}",
                    pairs.len(),
                    pairs.iter().map(|(k, _)| k).collect::<Vec<_>>()
                );
            }
            other => panic!("Expected array, got {:?}", other),
        }
    }

    #[test]
    fn test_named_separator_multi_attribute() {
        // EXACT EXPRESS shape from grammar/parser.rb:314 — the multi-
        // parameter / multi-attribute bug. Each list item is either
        // {id} (first) or {comma, id} (rest), hoisted into an Array
        // by the fold — every id survives, not just the last.
        let grammar = GrammarBuilder::new()
            .rule(
                "list",
                seq(vec![
                    dynamic(ref_("id")),
                    dynamic(seq(vec![dynamic(ref_("comma")), dynamic(ref_("id"))]).many()),
                ]),
            )
            .rule("id", re("[a-z]+").label("id"))
            .rule("comma", str(",").label("comma"))
            .build();

        let (result, arena) = parse_and_transform("a,b,c,d", &grammar);

        match result {
            AstNode::Array { pool_index, length } => {
                let items = arena.get_array(pool_index as usize, length as usize);
                assert_eq!(items.len(), 4, "should have 4 items, got {}", items.len());
                for (i, item) in items.iter().enumerate() {
                    if let AstNode::Hash {
                        pool_index: h_p,
                        length: h_l,
                    } = item
                    {
                        let pairs = arena.get_hash_items(*h_p as usize, *h_l as usize);
                        let keys: std::collections::HashSet<_> =
                            pairs.iter().map(|(k, _)| k.as_str()).collect();
                        assert!(keys.contains("id"), "item {i} missing id");
                        if i > 0 {
                            assert!(keys.contains("comma"), "item {i} missing comma");
                        }
                    } else {
                        panic!("expected id hash, got {:?}", item);
                    }
                }
            }
            other => panic!("Expected array, got {:?}", other),
        }
    }

    #[test]
    fn test_empty_sequence_flattens_to_empty_string() {
        // Grammar: str("E") >> (str("A").optional >> str("B").optional).label("m") >> str("z")
        // A labeled sequence whose content matched nothing flattens to ""
        // (Ruby native semantics; e.g. EXPRESS entityHead.subsuper with
        // neither SUPERTYPE nor SUBTYPE present).
        let grammar = GrammarBuilder::new()
            .rule(
                "test",
                seq(vec![
                    dynamic(str("E")),
                    dynamic(seq(vec![str("A").optional(), str("B").optional()]).label("m")),
                    dynamic(str("z")),
                ]),
            )
            .build();

        let (result, arena) = parse_and_transform("Ez", &grammar);

        match result {
            AstNode::Hash { pool_index, length } => {
                let pairs = arena.get_hash_items(pool_index as usize, length as usize);
                assert_eq!(pairs.len(), 1);
                assert_eq!(pairs[0].0, "m");
                let text = match &pairs[0].1 {
                    AstNode::StringRef { pool_index } => {
                        arena.get_string(*pool_index as usize).to_string()
                    }
                    AstNode::InputRef { offset, length } => arena
                        .get_input()
                        .get(*offset as usize..(*offset + *length) as usize)
                        .expect("valid input range")
                        .to_string(),
                    other => panic!("expected empty string, got {:?}", other),
                };
                assert_eq!(text, "");
            }
            other => panic!("expected hash, got {:?}", other),
        }
    }

    #[test]
    fn normalize_cache_reuses_raw_container_identities() {
        // A raw container identity (pool kind/index/length + named) answers
        // from the cache; a repeat call and a new arena/generation re-seed.
        let grammar = GrammarBuilder::new()
            .rule("document", ref_("item").repeat(1, None))
            .rule(
                "item",
                seq(vec![
                    dynamic(re("[a-z]+").label("key")),
                    dynamic(str("=")),
                    dynamic(re("[0-9]+").label("val")),
                    dynamic(str(";")),
                ]),
            )
            .build();
        let input = "aa=1;bb=2;cc=3;";
        let mut arena = AstArena::for_input(input.len());
        arena.set_input(input.to_string());
        let raw = {
            let mut parser = PortableParser::new(&grammar, input, &mut arena);
            parser.parse().expect("parse")
        };
        let checkpoint = arena.checkpoint();

        let mut cache = NormalizeCache::new();
        let first = cache.normalize(&raw, &mut arena, input);
        let cold = cache.stats();
        assert!(cold.misses > 0, "cold normalize: {cold:?}");
        assert_eq!(cold.hits, 0, "cold normalize: {cold:?}");
        assert!(cold.entries > 0, "cold normalize: {cold:?}");

        // Same raw root, same arena: the root container answers in one hit.
        let second = cache.normalize(&raw, &mut arena, input);
        assert_eq!(first, second);
        let warm = cache.stats();
        assert_eq!(warm.misses, 0, "warm normalize: {warm:?}");
        assert!(warm.hits > 0, "warm normalize: {warm:?}");

        // A rollback bumps the arena generation and truncates the pooled
        // normalized nodes; the cache must clear and re-normalize.
        arena.rollback(checkpoint);
        let _ = cache.normalize(&raw, &mut arena, input);
        assert_eq!(
            cache.stats().hits,
            0,
            "rollback must clear: {:?}",
            cache.stats()
        );
        assert!(cache.stats().misses > 0, "rollback must re-normalize");

        // A stored input that differs from the caller's clears the cache.
        arena.set_input("unrelated".to_string());
        let _ = cache.normalize(&raw, &mut arena, input);
        assert_eq!(
            cache.stats().hits,
            0,
            "input mismatch must clear: {:?}",
            cache.stats()
        );
        assert!(cache.stats().entries > 0);
    }
}
