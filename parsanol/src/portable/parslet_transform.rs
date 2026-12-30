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
    to_parslet_compatible_in(node, arena, input, false, None)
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

    fn remap(self, remap: &PoolRemap) -> Option<Self> {
        let map = if self.flags & 1 != 0 {
            &remap.hash
        } else {
            &remap.array
        };
        let new = *map.get(self.pool_index as usize)?;
        if new == u32::MAX {
            return None;
        }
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
            }
        }
        self.stats = NormalizeStats::default();
        let out = to_parslet_compatible_in(node, arena, input, false, Some(self));
        self.stats.entries = self.entries.len();
        self.pool_lens = Some(arena.pool_lens());
        out
    }

    /// Remap the cache across an [`AstArena::compact`]: keys and
    /// normalized outputs move with the pools; entries whose raw node
    /// or normalized output was dropped are removed.
    pub fn remap(&mut self, remap: &PoolRemap) {
        let mut entries = AHashMap::with_capacity(self.entries.len());
        for (key, value) in self.entries.drain() {
            let Some(key) = key.remap(remap) else {
                continue;
            };
            let Some(value) = remap_normalized_value(value, remap) else {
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
fn remap_normalized_value(value: AstNode, remap: &PoolRemap) -> Option<AstNode> {
    match value {
        AstNode::Array { pool_index, length } => {
            if length == 0 {
                return Some(AstNode::Array {
                    pool_index: 0,
                    length: 0,
                });
            }
            let new = *remap.array.get(pool_index as usize)?;
            if new == u32::MAX {
                return None;
            }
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
            let new = *remap.hash.get(pool_index as usize)?;
            if new == u32::MAX {
                return None;
            }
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
    let mut shaped = to_parslet_compatible_in(node, arena, input, false, None);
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
) -> AstNode {
    if let Some(hit) = cache.as_deref_mut().and_then(|c| c.lookup(node, named)) {
        return hit;
    }
    let out = match node {
        AstNode::Array { pool_index, length } => {
            transform_array(*pool_index, *length, arena, input, named, &mut cache)
        }
        AstNode::Hash { pool_index, length } => {
            transform_hash(*pool_index, *length, arena, input, &mut cache)
        }
        other => other.clone(),
    };
    if let Some(c) = cache {
        c.store(node, named, &out);
    }
    out
}

/// The [`AstNode::Array`] arm of the transform: tag stripping,
/// `:maybe` / `:repetition` handling, and the sequence/repetition
/// flattening over the transformed items.
fn transform_array(
    pool_index: u32,
    length: u32,
    arena: &mut AstArena,
    input: &str,
    named: bool,
    cache: &mut Option<&mut NormalizeCache>,
) -> AstNode {
    let items = arena.get_array(pool_index as usize, length as usize);

    // Only the FIRST element can be a tag (":sequence",
    // ":repetition", ":maybe"). Stripping ':'-prefixed strings
    // anywhere else would eat literal colons from the input,
    // which the Ruby transformer never does.
    let (tag_kind, content): (Option<String>, Vec<AstNode>) = match items.split_first() {
        Some((first, rest)) if is_tag_node(first, arena) => {
            (Some(tag_text(first, arena)), rest.to_vec())
        }
        _ => (None, items.clone()),
    };

    match tag_kind.as_deref() {
        // A maybe flattens to its single value, never to an array.
        Some(":maybe") => {
            if content.is_empty() {
                return arena.intern_string("");
            }
            return to_parslet_compatible_in(
                &content[0],
                arena,
                input,
                false,
                cache.as_deref_mut(),
            );
        }
        // Repetitions keep their items (joined only when every
        // item is a string); they never merge named captures.
        // The EMPTY repetition is ruby's zero-match marker:
        // [] under a Named wrapper, "" (the zero-join) elsewhere.
        Some(":repetition") => {
            if content.is_empty() {
                if named {
                    return store_array_node(&[], arena);
                }
                return arena.intern_string("");
            }
            let transformed_items: Vec<AstNode> = content
                .iter()
                .map(|item| {
                    to_parslet_compatible_in(item, arena, input, false, cache.as_deref_mut())
                })
                .collect();
            return flatten_repetition(&transformed_items, arena, input);
        }
        // An empty :sequence matched no content and flattens to
        // "" (Ruby semantics; e.g. a labeled sequence of optional
        // clauses with none present).
        Some(tag) if tag != ":repetition" && tag != ":maybe" && content.is_empty() => {
            return arena.intern_string("");
        }
        Some(_) | None => {}
    }

    let transformed_items: Vec<AstNode> = content
        .iter()
        .map(|item| to_parslet_compatible_in(item, arena, input, false, cache.as_deref_mut()))
        .collect();
    flatten_sequence(&transformed_items, arena, input)
}

/// The [`AstNode::Hash`] arm of the transform: single-key capture
/// wrappers (the common case) vs multi-key merges.
fn transform_hash(
    pool_index: u32,
    length: u32,
    arena: &mut AstArena,
    input: &str,
    cache: &mut Option<&mut NormalizeCache>,
) -> AstNode {
    let pairs = arena.get_hash_items(pool_index as usize, length as usize);
    if pairs.len() == 1 {
        transform_single_key_hash(&pairs[0], arena, input, cache)
    } else {
        transform_multi_key_hash(&pairs, arena, input, cache)
    }
}

/// Check if a node is a tag (StringRef or InputRef pointing to string starting with ':')
fn is_tag_node(node: &AstNode, arena: &AstArena) -> bool {
    match node {
        AstNode::StringRef { pool_index } => {
            let (s, _, _, _) = arena.get_string_parts(*pool_index as usize);
            s.starts_with(':')
        }
        AstNode::InputRef { offset, length } => {
            // Get string from input and check if it's a tag
            let start = *offset as usize;
            let end = start + *length as usize;
            if let Some(s) = arena.get_input().get(start..end) {
                s.starts_with(':')
            } else {
                false
            }
        }
        _ => false,
    }
}

/// Text of a tag node (the tag string itself).
fn tag_text(node: &AstNode, arena: &AstArena) -> String {
    match node {
        AstNode::StringRef { pool_index } => arena.get_string(*pool_index as usize).to_string(),
        AstNode::InputRef { offset, length } => arena
            .get_input()
            .get(*offset as usize..(*offset + *length) as usize)
            .unwrap_or("")
            .to_string(),
        _ => String::new(),
    }
}

/// Array node whose first element is the given tag.
fn is_tagged_with(node: &AstNode, tag: &str, arena: &AstArena) -> bool {
    match node {
        AstNode::Array { pool_index, length } if *length > 0 => {
            let items = arena.get_array(*pool_index as usize, *length as usize);
            items
                .first()
                .is_some_and(|first| is_tag_node(first, arena) && tag_text(first, arena) == tag)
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

/// Items of an array node, when the node is an array.
fn array_items_of(node: &AstNode, arena: &AstArena) -> Option<Vec<AstNode>> {
    match node {
        AstNode::Array { pool_index, length } => {
            Some(arena.get_array(*pool_index as usize, *length as usize))
        }
        _ => None,
    }
}

/// All items are single-key hashes carrying `key`.
fn all_items_hash_with_key(items: &[AstNode], key: &str, arena: &AstArena) -> bool {
    !items.is_empty() && items.iter().all(|item| is_hash_with_key(item, key, arena))
}

/// Repetition flattening (port of the Ruby transformer's
/// flatten_repetition): flatten one level of nested arrays, join when
/// every remaining item is a string, otherwise keep the item array.
fn flatten_repetition(items: &[AstNode], arena: &mut AstArena, input: &str) -> AstNode {
    let mut flat: Vec<AstNode> = Vec::with_capacity(items.len());
    for item in items {
        match item {
            AstNode::Array { pool_index, length } => {
                flat.extend(arena.get_array(*pool_index as usize, *length as usize));
            }
            other => flat.push(other.clone()),
        }
    }
    if flat.is_empty() {
        return store_array_node(&[], arena);
    }
    // Parslet flatten law (V3, ruby#231): when any iteration is a map,
    // keep exactly the map iterations and drop text/other items. The
    // corpus shape phase caught this divergence: Rust kept the text.
    if flat.iter().any(|item| matches!(item, AstNode::Hash { .. })) {
        let hashes: Vec<AstNode> = flat
            .into_iter()
            .filter(|item| matches!(item, AstNode::Hash { .. }))
            .collect();
        return store_array_node(&hashes, arena);
    }
    let mut string_parts: Vec<String> = Vec::with_capacity(flat.len());
    let mut first_input_offset: Option<u32> = None;
    let mut next_expected: Option<u32> = None;
    let mut contiguous = true;
    for item in &flat {
        match item {
            AstNode::InputRef { offset, length } => {
                if first_input_offset.is_none() {
                    first_input_offset = Some(*offset);
                }
                if next_expected.is_some_and(|expected| expected != *offset) {
                    contiguous = false;
                }
                next_expected = Some(offset + length);
                if let Some(s) = input.get(*offset as usize..(*offset + *length) as usize) {
                    string_parts.push(s.to_string());
                }
            }
            AstNode::StringRef { pool_index } => {
                let (s, _, _, _) = arena.get_string_parts(*pool_index as usize);
                if !s.starts_with(':') {
                    if !s.is_empty() {
                        contiguous = false;
                    }
                    string_parts.push(s.to_string());
                }
            }
            _ => return store_array_node(&flat, arena),
        }
    }
    join_string_parts(&string_parts, first_input_offset, contiguous, arena)
}

fn store_array_node(items: &[AstNode], arena: &mut AstArena) -> AstNode {
    let (pool_index, length) = arena.store_array(items);
    AstNode::Array { pool_index, length }
}

fn join_string_parts(
    string_parts: &[String],
    first_input_offset: Option<u32>,
    contiguous: bool,
    arena: &mut AstArena,
) -> AstNode {
    if string_parts.len() == 1 {
        if let Some(offset) = first_input_offset {
            return arena.intern_string_with_offset(&string_parts[0], offset);
        }
        return arena.intern_string(&string_parts[0]);
    }
    let joined: String = string_parts.concat();
    // Only a consecutive input-slice run decodes exactly from the raw
    // input; across a consumed-but-valueless gap (Ignore/Trivia) the
    // offset-preserved InputRef would read the gap's bytes. Ruby keeps
    // the concatenated string — ride the pool when in doubt.
    match (contiguous, first_input_offset) {
        (true, Some(offset)) => arena.intern_string_with_offset(&joined, offset),
        _ => arena.intern_string(&joined),
    }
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
    is_tagged_with(value, ":maybe", arena)
        && array_items_of(value, arena)
            .is_some_and(|items| items.iter().all(|item| is_tag_node(item, arena)))
}

fn transform_single_key_hash(
    pair: &(String, AstNode),
    arena: &mut AstArena,
    input: &str,
    cache: &mut Option<&mut NormalizeCache>,
) -> AstNode {
    let (key, value) = pair;
    let key_str = key.as_str();
    if raw_value_is_absent_maybe(value, arena) {
        return wrap_with_key(key_str, AstNode::Nil, arena);
    }
    // The key's value is the Named capture's direct value (named=true,
    // rs#574's shallow flag).
    let transformed = to_parslet_compatible_in(value, arena, input, true, cache.as_deref_mut());

    let is_tagged_repetition = is_tagged_with(value, ":repetition", arena);
    let is_raw_array_repetition = array_items_of(value, arena)
        .map(|items| {
            // Exclude the tag itself when checking raw items.
            let content: Vec<AstNode> = items
                .into_iter()
                .filter(|i| !is_tag_node(i, arena))
                .collect();
            all_items_hash_with_key(&content, key_str, arena)
        })
        .unwrap_or(false);
    let is_empty_repetition = matches!(value, AstNode::Array { length: 0, .. });
    let is_transformed_repetition = array_items_of(&transformed, arena)
        .map(|items| all_items_hash_with_key(&items, key_str, arena))
        .unwrap_or(false);
    let is_repetition = is_tagged_repetition
        || is_raw_array_repetition
        || is_transformed_repetition
        || is_empty_repetition;

    if is_repetition {
        transform_repetition_value(key_str, transformed, arena)
    } else if let AstNode::Array { .. } = transformed {
        transform_array_value(key_str, &transformed, arena)
    } else {
        wrap_with_key(key_str, transformed, arena)
    }
}

fn wrap_with_key(key: &str, value: AstNode, arena: &mut AstArena) -> AstNode {
    let (pool_idx, len) = arena.store_hash(&[(key, value)]);
    AstNode::Hash {
        pool_index: pool_idx,
        length: len,
    }
}

/// Port of the Ruby transformer's transform_repetition_value.
fn transform_repetition_value(key: &str, transformed: AstNode, arena: &mut AstArena) -> AstNode {
    let result = match &transformed {
        AstNode::Array { pool_index, length } => {
            let items = arena.get_array(*pool_index as usize, *length as usize);
            if items.is_empty() {
                store_array_node(&[], arena)
            } else if items.iter().all(|i| matches!(i, AstNode::Hash { .. })) {
                transformed.clone()
            } else {
                let rewrapped: Vec<AstNode> = items
                    .iter()
                    .map(|item| wrap_with_key(key, item.clone(), arena))
                    .collect();
                store_array_node(&rewrapped, arena)
            }
        }
        other if is_empty_string_node(other, arena) => store_array_node(&[], arena),
        other => other.clone(),
    };
    wrap_with_key(key, result, arena)
}

/// Port of the Ruby transformer's transform_array_value (non-repetition
/// arrays): empty arrays become an empty string, anything else is kept.
fn transform_array_value(key: &str, transformed: &AstNode, arena: &mut AstArena) -> AstNode {
    let value = if let AstNode::Array { length: 0, .. } = transformed {
        arena.intern_string("")
    } else {
        transformed.clone()
    };
    wrap_with_key(key, value, arena)
}

/// Transform a multi-key hash (rare case)
fn transform_multi_key_hash(
    pairs: &[(String, AstNode)],
    arena: &mut AstArena,
    input: &str,
    cache: &mut Option<&mut NormalizeCache>,
) -> AstNode {
    // Transform values first, then collect references
    let transformed_owned: Vec<(String, AstNode)> = pairs
        .iter()
        .map(|(k, v)| {
            let value = if raw_value_is_absent_maybe(v, arena) {
                AstNode::Nil
            } else {
                // Each key's value is a Named capture's direct value
                // (named=true, rs#574's shallow flag).
                to_parslet_compatible_in(v, arena, input, true, cache.as_deref_mut())
            };
            (k.clone(), value)
        })
        .collect();

    let transformed_refs: Vec<(&str, AstNode)> = transformed_owned
        .iter()
        .map(|(k, v)| (k.as_str(), v.clone()))
        .collect();

    let (pool_idx, len) = arena.store_hash(&transformed_refs);
    AstNode::Hash {
        pool_index: pool_idx,
        length: len,
    }
}

/// Check if a node is a hash with a specific key
fn is_hash_with_key(node: &AstNode, key: &str, arena: &AstArena) -> bool {
    if let AstNode::Hash { pool_index, length } = node {
        let pairs = arena.get_hash_items(*pool_index as usize, *length as usize);
        pairs.len() == 1 && pairs[0].0 == key
    } else {
        false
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
    let mut string_parts: Vec<String> = Vec::new();
    let mut first_input_offset: Option<u32> = None;
    let mut next_expected: Option<u32> = None;
    let mut contiguous = true;
    let mut total_items = 0;

    for item in items {
        match item {
            AstNode::Hash { pool_index, length } => {
                let pairs = arena.get_hash_pairs_indexed(*pool_index as usize, *length as usize);
                for (k, v) in pairs {
                    // Check if key already exists (will be overwritten)
                    if let Some(pos) = merged_hash.iter().position(|(key, _)| *key == k) {
                        merged_hash[pos] = (k, v);
                    } else {
                        merged_hash.push((k, v));
                    }
                }
                total_items += 1;
            }
            AstNode::InputRef { offset, length } => {
                // Track first InputRef offset for joined strings
                if first_input_offset.is_none() {
                    first_input_offset = Some(*offset);
                }
                if next_expected.is_some_and(|expected| expected != *offset) {
                    contiguous = false;
                }
                next_expected = Some(offset + length);
                // Get string from input
                let start = *offset as usize;
                let end = start + *length as usize;
                if let Some(s) = input.get(start..end) {
                    string_parts.push(s.to_string());
                }
                total_items += 1;
            }
            AstNode::StringRef { pool_index } => {
                let (s, _, _, _) = arena.get_string_parts(*pool_index as usize);
                // Skip tags (strings starting with ':') - these are metadata, not content
                if !s.starts_with(':') {
                    string_parts.push(s.to_string());
                }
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
    if !string_parts.is_empty() {
        if string_parts.len() == 1 {
            // Return single string as InputRef with correct offset
            if let Some(offset) = first_input_offset {
                return arena.intern_string_with_offset(&string_parts[0], offset);
            }
            return arena.intern_string(&string_parts[0]);
        } else {
            // Join strings: an offset-preserved InputRef decodes as the
            // raw input slice, so only a consecutive slice run can keep
            // it — across a consumed-but-valueless gap the joined value
            // must ride the pool (ruby keeps the concatenated string).
            let joined: String = string_parts.join("");
            match (contiguous, first_input_offset) {
                (true, Some(offset)) => {
                    return arena.intern_string_with_offset(&joined, offset);
                }
                _ => return arena.intern_string(&joined),
            }
        }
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
            let mut merged: Vec<(u32, AstNode)> =
                arena.get_hash_pairs_indexed(*lp as usize, *ll as usize);
            for (k, v) in arena.get_hash_pairs_indexed(*rp as usize, *rl as usize) {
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
            let mut out = arena.get_array(*lp as usize, *ll as usize).to_vec();
            out.extend(arena.get_array(*rp as usize, *rl as usize).iter().cloned());
            let (pool_idx, len) = arena.store_array(&out);
            AstNode::Array {
                pool_index: pool_idx,
                length: len,
            }
        }

        // Hash + Array → [hash] + array  (list pattern: first item + repetition).
        (AstNode::Hash { .. }, AstNode::Array { pool_index, length }) => {
            let mut out = vec![left];
            out.extend(
                arena
                    .get_array(*pool_index as usize, *length as usize)
                    .iter()
                    .cloned(),
            );
            let (pool_idx, len) = arena.store_array(&out);
            AstNode::Array {
                pool_index: pool_idx,
                length: len,
            }
        }

        // Array + Hash → array + [hash].
        (AstNode::Array { pool_index, length }, AstNode::Hash { .. }) => {
            let mut out = arena
                .get_array(*pool_index as usize, *length as usize)
                .to_vec();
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
                    let (ls, lo) = stringlike_text(l, arena, input);
                    let (rs, _) = stringlike_text(r, arena, input);
                    let joined = format!("{ls}{rs}");
                    // Two slices merge zero-copy only when they are
                    // contiguous: an InputRef decodes as the raw input
                    // slice, so across a consumed-but-valueless gap
                    // (Ignore/Trivia) it would read the gap's bytes and
                    // lose the true value — ruby keeps the concatenated
                    // string ("a" + "b" over trivia is "ab"@0). Ride the
                    // string pool instead.
                    let contiguous = match (&l, &r) {
                        (
                            AstNode::InputRef { offset, length, .. },
                            AstNode::InputRef { offset: ro, .. },
                        ) => offset + length == *ro,
                        _ => false,
                    };
                    if contiguous {
                        arena.intern_string_with_offset(&joined, lo.unwrap())
                    } else {
                        arena.intern_string(&joined)
                    }
                }
                (true, false) => l.clone(),
                (false, true) => r.clone(),
                (false, false) => {
                    let (ls, _) = stringlike_text(l, arena, input);
                    let (rs, _) = stringlike_text(r, arena, input);
                    arena.intern_string(&format!("{ls}{rs}"))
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

fn stringlike_text(node: &AstNode, arena: &AstArena, input: &str) -> (String, Option<u32>) {
    match node {
        AstNode::InputRef { offset, length } => {
            let start = *offset as usize;
            let end = start + *length as usize;
            let s = input.get(start..end).unwrap_or("").to_string();
            (s, Some(*offset))
        }
        AstNode::StringRef { pool_index } => {
            let (s, _, _, _) = arena.get_string_parts(*pool_index as usize);
            (s.to_string(), None)
        }
        _ => (String::new(), None),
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
