//! Arena allocator for AST nodes
//!
//! This arena allocator provides O(1) allocation for parse trees.
//! All nodes are allocated in a single contiguous memory region,
//! providing excellent cache locality and O(1) deallocation (just reset).

use super::ast::AstNode;
use std::collections::HashMap;
use std::mem;
use std::sync::OnceLock;

/// Checkpoint for arena rollback
#[derive(Debug, Clone, Copy)]
pub struct ArenaCheckpoint {
    array_pool_len: usize,
    hash_pool_len: usize,
    input_ref_len: usize,
}

/// String pool entry
#[derive(Debug, Clone, Copy)]
struct StringPoolEntry {
    /// Offset into the string_data buffer
    offset: u32,
    /// Length of the string in bytes
    length: u32,
    /// Original input offset (used when returning InputRef for batch encoding)
    input_offset: u32,
}

/// One pool slot's tag: the low three bits of its word.
const TAG_NIL: u64 = 0;
const TAG_BOOL: u64 = 1;
const TAG_STRING: u64 = 2;
const TAG_ARRAY: u64 = 3;
const TAG_HASH: u64 = 4;
const TAG_INPUT: u64 = 5;
const TAG_INT: u64 = 6;
const TAG_ESCAPE: u64 = 7;

/// The stored-bytes budget (times the input length) below which a
/// parse-end or normalize-boundary array compaction is skipped
/// (rs#1170): when the arena is already this compact, the traversal
/// costs more than it reclaims.
pub(crate) const COMPACT_RATIO_BUDGET: usize = 35;

/// The escape kinds (the low two bits of an escape's 61-bit payload).
const ESC_FLOAT: u64 = 0;
const ESC_BIGINT: u64 = 1;
const ESC_WIDE: u64 = 2;

/// The largest length (or offset) the 29-bit handle field carries.
const MAX_PACKED_LEN: u32 = (1 << 29) - 1;
/// The signed range the 61-bit `Int` payload carries.
const MIN_PACKED_INT: i64 = -(1 << 60);
const MAX_PACKED_INT: i64 = (1 << 60) - 1;

/// A packed AST-node pool (rs#1134): one 8-byte word per slot instead of
/// the 16-byte `AstNode` enum the arena used to store — the array pool
/// was 84% of the 21 KB EXPRESS schema's arena at 16 B/slot.
///
/// The low three bits of a word are the node's tag, the upper 61 its
/// payload:
///
/// | tag | node | payload |
/// |-----|------|---------|
/// | 0 | `Nil` | — |
/// | 1 | `Bool` | the flag |
/// | 2 | `StringRef` | the string-pool index |
/// | 3 | `Array` | pool index (32 bits) \| length (29 bits) << 32 |
/// | 4 | `Hash` | pool index (32 bits) \| length (29 bits) << 32 |
/// | 5 | `InputRef` | offset (32 bits) \| length (29 bits) << 32 |
/// | 6 | `Int` | signed 61-bit value |
/// | 7 | escape | 2-bit kind << 3 \| 59-bit side-table index << 5 |
///
/// The values the 61-bit payload cannot carry — `f64`s, `Int`s outside
/// `[-2^60, 2^60)`, and the rare handle whose length is 2^29 or more —
/// go to the escape side tables whole, so every `AstNode` the public
/// API can express round-trips exactly. The side tables are append-only
/// across rollbacks (their entries are as rare as their conditions) and
/// rebuilt fresh by [`AstArena::compact`].
///
/// The borrowed `&AstNode` accessors (`array_item`, `array_iter`,
/// `hash_item`, `hash_values`) materialize a decoded view on first use
/// (`legacy`) that every mutation drops: the view is rebuilt on the
/// next borrow, so it can never serve a stale node.
struct NodePool {
    /// The packed slot words: 8 bytes per slot.
    words: Vec<u64>,
    /// Escape side tables (see the table above).
    floats: Vec<f64>,
    big_ints: Vec<i64>,
    wide: Vec<AstNode>,
    /// The borrowed `&AstNode` view, materialized on the first legacy
    /// accessor call and dropped by every mutation.
    legacy: OnceLock<Box<[AstNode]>>,
}

impl std::fmt::Debug for NodePool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NodePool")
            .field("len", &self.words.len())
            .field("capacity", &self.words.capacity())
            .field("floats", &self.floats.len())
            .field("big_ints", &self.big_ints.len())
            .field("wide", &self.wide.len())
            .finish()
    }
}

impl NodePool {
    #[inline]
    fn with_capacity(capacity: usize) -> Self {
        Self {
            words: Vec::with_capacity(capacity),
            floats: Vec::new(),
            big_ints: Vec::new(),
            wide: Vec::new(),
            legacy: OnceLock::new(),
        }
    }

    #[inline]
    fn len(&self) -> usize {
        self.words.len()
    }

    #[inline]
    fn is_empty(&self) -> bool {
        self.words.is_empty()
    }

    #[inline]
    fn capacity(&self) -> usize {
        self.words.capacity()
    }

    /// Drop the borrowed view if one was materialized (a single relaxed
    /// check on the hot push path when the legacy accessors went unused).
    #[inline]
    fn touch(&mut self) {
        if self.legacy.get().is_some() {
            self.legacy.take();
        }
    }

    #[inline]
    fn clear(&mut self) {
        self.words.clear();
        self.floats.clear();
        self.big_ints.clear();
        self.wide.clear();
        self.touch();
    }

    #[inline]
    fn truncate(&mut self, len: usize) {
        if len < self.words.len() {
            self.words.truncate(len);
            self.touch();
        }
    }

    #[inline]
    fn reserve(&mut self, additional: usize) {
        self.words.reserve(additional);
    }

    /// Release the spare slot capacity (rs#1170).
    #[inline]
    fn shrink_to_fit(&mut self) {
        self.words.shrink_to_fit();
        self.floats.shrink_to_fit();
        self.big_ints.shrink_to_fit();
        self.wide.shrink_to_fit();
    }

    /// Encode one node into a slot word, appending an escape side entry
    /// when the 61-bit payload cannot carry it.
    #[inline]
    fn encode(&mut self, node: &AstNode) -> u64 {
        match node {
            AstNode::Nil => TAG_NIL,
            AstNode::Bool(b) => ((*b as u64) << 3) | TAG_BOOL,
            AstNode::StringRef { pool_index } => ((*pool_index as u64) << 3) | TAG_STRING,
            AstNode::Array { pool_index, length } => {
                if *length <= MAX_PACKED_LEN {
                    let payload = *pool_index as u64 | ((*length as u64) << 32);
                    (payload << 3) | TAG_ARRAY
                } else {
                    self.escape_wide(node.clone())
                }
            }
            AstNode::Hash { pool_index, length } => {
                if *length <= MAX_PACKED_LEN {
                    let payload = *pool_index as u64 | ((*length as u64) << 32);
                    (payload << 3) | TAG_HASH
                } else {
                    self.escape_wide(node.clone())
                }
            }
            AstNode::InputRef { offset, length } => {
                if *length <= MAX_PACKED_LEN {
                    let payload = *offset as u64 | ((*length as u64) << 32);
                    (payload << 3) | TAG_INPUT
                } else {
                    self.escape_wide(node.clone())
                }
            }
            AstNode::Int(v) => {
                if (MIN_PACKED_INT..=MAX_PACKED_INT).contains(v) {
                    ((*v as u64) << 3) | TAG_INT
                } else {
                    let idx = self.big_ints.len() as u64;
                    self.big_ints.push(*v);
                    (idx << 5) | (ESC_BIGINT << 3) | TAG_ESCAPE
                }
            }
            AstNode::Float(v) => {
                let idx = self.floats.len() as u64;
                self.floats.push(*v);
                (idx << 5) | (ESC_FLOAT << 3) | TAG_ESCAPE
            }
        }
    }

    /// Push one escape's wide node (a handle whose length overflows the
    /// 29-bit field) into the side table and return its slot word.
    #[cold]
    fn escape_wide(&mut self, node: AstNode) -> u64 {
        let idx = self.wide.len() as u64;
        self.wide.push(node);
        (idx << 5) | (ESC_WIDE << 3) | TAG_ESCAPE
    }

    #[inline]
    fn decode(&self, word: u64) -> AstNode {
        match word & 7 {
            TAG_NIL => AstNode::Nil,
            TAG_BOOL => AstNode::Bool((word >> 3) & 1 != 0),
            TAG_STRING => AstNode::StringRef {
                pool_index: (word >> 3) as u32,
            },
            TAG_ARRAY => {
                let payload = word >> 3;
                AstNode::Array {
                    pool_index: payload as u32,
                    length: (payload >> 32) as u32,
                }
            }
            TAG_HASH => {
                let payload = word >> 3;
                AstNode::Hash {
                    pool_index: payload as u32,
                    length: (payload >> 32) as u32,
                }
            }
            TAG_INPUT => {
                let payload = word >> 3;
                AstNode::InputRef {
                    offset: payload as u32,
                    length: (payload >> 32) as u32,
                }
            }
            TAG_INT => AstNode::Int((word as i64) >> 3),
            _ => {
                let idx = (word >> 5) as usize;
                match (word >> 3) & 3 {
                    ESC_FLOAT => AstNode::Float(self.floats[idx]),
                    ESC_BIGINT => AstNode::Int(self.big_ints[idx]),
                    _ => self.wide[idx].clone(),
                }
            }
        }
    }

    #[inline]
    fn get(&self, index: usize) -> AstNode {
        self.decode(self.words[index])
    }

    /// The stored offset of the `InputRef` a slot holds, if it holds one
    /// (the leaf-index and span reads skip the full decode).
    #[inline]
    fn input_offset(&self, index: usize) -> Option<u32> {
        let word = *self.words.get(index)?;
        match word & 7 {
            TAG_INPUT => Some((word >> 3) as u32),
            TAG_ESCAPE if (word >> 3) & 3 == ESC_WIDE => match &self.wide[(word >> 5) as usize] {
                AstNode::InputRef { offset, .. } => Some(*offset),
                _ => None,
            },
            _ => None,
        }
    }

    #[inline]
    fn push(&mut self, node: &AstNode) {
        let word = self.encode(node);
        self.words.push(word);
        self.touch();
    }

    /// Overwrite one slot in place with `node` (the splice's spine
    /// patch). A slot that held an escape leaves its side entry to the
    /// next compaction's rebuild — the condition is as rare as the
    /// encoding's overflow.
    #[inline]
    fn set(&mut self, index: usize, node: &AstNode) {
        let word = self.encode(node);
        self.words[index] = word;
        self.touch();
    }

    /// Rewrite one slot's `InputRef` offset in place (the span-shift
    /// pass). Non-leaf slots are ignored, as the slice walk did.
    #[inline]
    fn set_input_offset(&mut self, index: usize, offset: u32) {
        let word = self.words[index];
        match word & 7 {
            TAG_INPUT => {
                let payload = word >> 3;
                let length = payload >> 32;
                self.words[index] = (((length << 32) | offset as u64) << 3) | TAG_INPUT;
                self.touch();
            }
            TAG_ESCAPE if (word >> 3) & 3 == ESC_WIDE => {
                if let AstNode::InputRef { offset: at, .. } = &mut self.wide[(word >> 5) as usize] {
                    *at = offset;
                    self.touch();
                }
            }
            _ => {}
        }
    }

    /// Rewrite one slot's `InputRef` length in place; false when the
    /// slot holds no leaf.
    #[inline]
    fn set_input_length(&mut self, index: usize, length: u32) -> bool {
        let word = self.words[index];
        match word & 7 {
            TAG_INPUT => {
                let offset = (word >> 3) as u32;
                self.words[index] = if length <= MAX_PACKED_LEN {
                    let payload = offset as u64 | ((length as u64) << 32);
                    (payload << 3) | TAG_INPUT
                } else {
                    self.escape_wide(AstNode::InputRef { offset, length })
                };
                self.touch();
                true
            }
            TAG_ESCAPE if (word >> 3) & 3 == ESC_WIDE => {
                if let AstNode::InputRef { length: at, .. } = &mut self.wide[(word >> 5) as usize] {
                    *at = length;
                    self.touch();
                    true
                } else {
                    false
                }
            }
            _ => false,
        }
    }

    /// The borrowed `&AstNode` view (the legacy borrowing accessors):
    /// decoded on first use, dropped by [`Self::touch`] on any mutation.
    #[inline]
    fn legacy(&self) -> &[AstNode] {
        self.legacy.get_or_init(|| {
            (0..self.words.len())
                .map(|i| self.decode(self.words[i]))
                .collect()
        })
    }

    #[inline]
    fn memory_usage(&self) -> usize {
        self.words.capacity() * mem::size_of::<u64>()
            + self.floats.capacity() * mem::size_of::<f64>()
            + self.big_ints.capacity() * mem::size_of::<i64>()
            + self.wide.capacity() * mem::size_of::<AstNode>()
            + self
                .legacy
                .get()
                .map_or(0, |view| view.len() * mem::size_of::<AstNode>())
    }
}

/// A packed hash-entry pool (rs#1170): one 8-byte word per entry holding
/// BOTH the key's string-pool index and the value node. The previous
/// layout kept the values in a `NodePool` and the keys in a parallel
/// `Vec<u32>` — 12 bytes per pair, 156 KB of the 21 KB EXPRESS schema's
/// raw arena.
///
/// The low three bits are the value's tag, the next 13 the key's
/// string-pool index, the upper 48 the payload:
///
/// | tag | node | payload |
/// |-----|------|---------|
/// | 0 | `Nil` | — |
/// | 1 | `Bool` | the flag |
/// | 2 | `StringRef` | string-pool index |
/// | 3 | `Array` | pool index (28 bits) \| length (20 bits) << 28 |
/// | 4 | `Hash` | same |
/// | 5 | `InputRef` | offset (28 bits) \| length (20 bits) << 28 |
/// | 6 | `Int` | signed 48-bit value |
/// | 7 | escape | 61-bit index into `escapes`, which holds (key, node) |
///
/// Any entry whose key index or payload leaves its field (a string pool
/// past 8,191, a handle past its pool/length range, an `f64`, a big
/// `Int`) goes whole to the `escapes` side table and round-trips
/// exactly.
struct HashPool {
    /// The packed key+value words: 8 bytes per entry.
    words: Vec<u64>,
    /// Whole `(key pool index, value)` pairs the word cannot carry.
    escapes: Vec<(u32, AstNode)>,
    /// The borrowed `&AstNode` value view, materialized on first legacy
    /// access and dropped by every mutation.
    legacy: OnceLock<Box<[AstNode]>>,
}

/// Bits the key field occupies (above the 3-bit tag).
const HASH_KEY_BITS: u32 = 13;
/// The largest string-pool index the key field carries.
const HASH_MAX_KEY: u32 = (1 << HASH_KEY_BITS) - 1;
/// The largest pool index / offset the 28-bit handle field carries.
const HASH_MAX_INDEX: u64 = (1 << 28) - 1;
/// The largest length the 20-bit handle field carries.
const HASH_MAX_LEN: u64 = (1 << 20) - 1;
/// The signed range the 48-bit `Int` payload carries.
const HASH_MIN_INT: i64 = -(1 << 47);
const HASH_MAX_INT: i64 = (1 << 47) - 1;

impl std::fmt::Debug for HashPool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HashPool")
            .field("len", &self.words.len())
            .field("capacity", &self.words.capacity())
            .field("escapes", &self.escapes.len())
            .finish()
    }
}

impl HashPool {
    #[inline]
    fn with_capacity(capacity: usize) -> Self {
        Self {
            words: Vec::with_capacity(capacity),
            escapes: Vec::new(),
            legacy: OnceLock::new(),
        }
    }

    #[inline]
    fn len(&self) -> usize {
        self.words.len()
    }

    #[inline]
    fn is_empty(&self) -> bool {
        self.words.is_empty()
    }

    #[inline]
    fn capacity(&self) -> usize {
        self.words.capacity()
    }

    #[inline]
    fn touch(&mut self) {
        if self.legacy.get().is_some() {
            self.legacy.take();
        }
    }

    #[inline]
    fn clear(&mut self) {
        self.words.clear();
        self.escapes.clear();
        self.touch();
    }

    #[inline]
    fn truncate(&mut self, len: usize) {
        if len < self.words.len() {
            self.words.truncate(len);
            self.touch();
        }
    }

    #[inline]
    fn shrink_to_fit(&mut self) {
        self.words.shrink_to_fit();
        self.escapes.shrink_to_fit();
    }

    /// Encode one key+value pair into a slot word, appending a whole
    /// pair to `escapes` when the word cannot carry it.
    #[inline]
    fn encode(&mut self, key: u32, node: &AstNode) -> u64 {
        if key > HASH_MAX_KEY {
            return self.escape(key, node);
        }
        let payload: Option<u64> = match node {
            AstNode::Nil => Some(0),
            AstNode::Bool(b) => Some(*b as u64),
            AstNode::StringRef { pool_index } => Some(*pool_index as u64),
            AstNode::Array { pool_index, length } => {
                if (*pool_index as u64) <= HASH_MAX_INDEX && (*length as u64) <= HASH_MAX_LEN {
                    Some(*pool_index as u64 | ((*length as u64) << 28))
                } else {
                    None
                }
            }
            AstNode::Hash { pool_index, length } => {
                if (*pool_index as u64) <= HASH_MAX_INDEX && (*length as u64) <= HASH_MAX_LEN {
                    Some(*pool_index as u64 | ((*length as u64) << 28))
                } else {
                    None
                }
            }
            AstNode::InputRef { offset, length } => {
                if (*offset as u64) <= HASH_MAX_INDEX && (*length as u64) <= HASH_MAX_LEN {
                    Some(*offset as u64 | ((*length as u64) << 28))
                } else {
                    None
                }
            }
            AstNode::Int(v) => {
                if (HASH_MIN_INT..=HASH_MAX_INT).contains(v) {
                    Some(*v as u64)
                } else {
                    None
                }
            }
            AstNode::Float(_) => None,
        };
        match payload {
            Some(payload) => {
                let tag = match node {
                    AstNode::Nil => TAG_NIL,
                    AstNode::Bool(_) => TAG_BOOL,
                    AstNode::StringRef { .. } => TAG_STRING,
                    AstNode::Array { .. } => TAG_ARRAY,
                    AstNode::Hash { .. } => TAG_HASH,
                    AstNode::InputRef { .. } => TAG_INPUT,
                    AstNode::Int(_) => TAG_INT,
                    AstNode::Float(_) => unreachable!(),
                };
                tag | ((key as u64) << 3) | ((payload & ((1u64 << 48) - 1)) << 16)
            }
            None => self.escape(key, node),
        }
    }

    #[cold]
    fn escape(&mut self, key: u32, node: &AstNode) -> u64 {
        let idx = self.escapes.len() as u64;
        self.escapes.push((key, node.clone()));
        TAG_ESCAPE | (idx << 3)
    }

    #[inline]
    fn push(&mut self, key: u32, node: &AstNode) {
        let word = self.encode(key, node);
        self.words.push(word);
        self.touch();
    }

    #[inline]
    fn decode(&self, word: u64) -> AstNode {
        let tag = word & 7;
        if tag == TAG_ESCAPE {
            return self.escapes[(word >> 3) as usize].1.clone();
        }
        let payload = word >> 16;
        match tag {
            TAG_NIL => AstNode::Nil,
            TAG_BOOL => AstNode::Bool(payload & 1 != 0),
            TAG_STRING => AstNode::StringRef {
                pool_index: payload as u32,
            },
            TAG_ARRAY => AstNode::Array {
                pool_index: (payload & HASH_MAX_INDEX) as u32,
                length: (payload >> 28) as u32,
            },
            TAG_HASH => AstNode::Hash {
                pool_index: (payload & HASH_MAX_INDEX) as u32,
                length: (payload >> 28) as u32,
            },
            TAG_INPUT => AstNode::InputRef {
                offset: (payload & HASH_MAX_INDEX) as u32,
                length: (payload >> 28) as u32,
            },
            _ => AstNode::Int(((payload << 16) as i64) >> 16),
        }
    }

    #[inline]
    fn get(&self, index: usize) -> AstNode {
        self.decode(self.words[index])
    }

    /// The string-pool index of the key at `index`.
    #[inline]
    fn key(&self, index: usize) -> u32 {
        let word = self.words[index];
        if word & 7 == TAG_ESCAPE {
            self.escapes[(word >> 3) as usize].0
        } else {
            ((word >> 3) & HASH_MAX_KEY as u64) as u32
        }
    }

    /// The stored offset of the `InputRef` a slot holds, if it holds one.
    #[inline]
    fn input_offset(&self, index: usize) -> Option<u32> {
        let word = *self.words.get(index)?;
        match word & 7 {
            TAG_INPUT => Some(((word >> 16) & HASH_MAX_INDEX) as u32),
            TAG_ESCAPE => match &self.escapes[(word >> 3) as usize].1 {
                AstNode::InputRef { offset, .. } => Some(*offset),
                _ => None,
            },
            _ => None,
        }
    }

    /// Rewrite one slot's `InputRef` offset in place (the span-shift
    /// pass). Non-leaf slots are ignored.
    #[inline]
    fn set_input_offset(&mut self, index: usize, offset: u32) {
        let word = self.words[index];
        match word & 7 {
            TAG_INPUT => {
                if (offset as u64) <= HASH_MAX_INDEX {
                    let length = (word >> 16) >> 28;
                    let payload = offset as u64 | (length << 28);
                    self.words[index] = (word & 0xFFFF) | (payload << 16);
                } else {
                    let key = self.key(index);
                    let length = ((word >> 16) >> 28) as u32;
                    self.words[index] = self.encode(key, &AstNode::InputRef { offset, length });
                }
                self.touch();
            }
            TAG_ESCAPE => {
                if let AstNode::InputRef { offset: at, .. } =
                    &mut self.escapes[(word >> 3) as usize].1
                {
                    *at = offset;
                    self.touch();
                }
            }
            _ => {}
        }
    }

    /// Rewrite one slot's `InputRef` length in place; false when the
    /// slot holds no leaf.
    #[inline]
    fn set_input_length(&mut self, index: usize, length: u32) -> bool {
        let word = self.words[index];
        match word & 7 {
            TAG_INPUT => {
                if (length as u64) <= HASH_MAX_LEN {
                    let offset = (word >> 16) & HASH_MAX_INDEX;
                    let payload = offset | ((length as u64) << 28);
                    self.words[index] = (word & 0xFFFF) | (payload << 16);
                } else {
                    let key = self.key(index);
                    let offset = ((word >> 16) & HASH_MAX_INDEX) as u32;
                    self.words[index] = self.encode(key, &AstNode::InputRef { offset, length });
                }
                self.touch();
                true
            }
            TAG_ESCAPE => {
                if let AstNode::InputRef { length: at, .. } =
                    &mut self.escapes[(word >> 3) as usize].1
                {
                    *at = length;
                    self.touch();
                    true
                } else {
                    false
                }
            }
            _ => false,
        }
    }

    /// The borrowed `&AstNode` value view (the legacy borrowing
    /// accessors): decoded on first use, dropped by [`Self::touch`] on
    /// any mutation.
    #[inline]
    fn legacy(&self) -> &[AstNode] {
        self.legacy.get_or_init(|| {
            (0..self.words.len())
                .map(|i| self.decode(self.words[i]))
                .collect()
        })
    }

    #[inline]
    fn memory_usage(&self) -> usize {
        self.words.capacity() * mem::size_of::<u64>()
            + self.escapes.capacity() * mem::size_of::<(u32, AstNode)>()
            + self
                .legacy
                .get()
                .map_or(0, |view| view.len() * mem::size_of::<AstNode>())
    }
}

/// The old→new pool-index maps `AstArena::compact` returns: the
/// caller rewrites the handle holders it owns beyond the arena (the
/// flattened cache entries). Slot i holds the entry's new index, or
/// `u32::MAX` for a dropped (dead) slot.
pub struct PoolRemap {
    /// Array pool: old index → new index.
    pub array: Vec<u32>,
    /// Hash pool: old index → new index.
    pub hash: Vec<u32>,
}

/// Old→new pool-slot mapping described by live bitsets and prefix
/// popcounts rather than dense tables (see [`AstArena::compact_ranked`]).
/// Each lookup is a bit test and a rank: the bitsets are 1/32 the size
/// of a dense map, and no dense map is ever materialized — the session
/// remaps its memo and normalize cache by rank.
pub(crate) enum CompactMap {
    Ranks {
        live_a: Vec<u64>,
        prefix_a: Vec<u32>,
        live_h: Vec<u64>,
        prefix_h: Vec<u32>,
    },
    /// A pool shape the rank path does not cover (escapes, deep or
    /// tracked containers) deferred to the dense [`AstArena::compact`].
    Dense(PoolRemap),
}

impl std::fmt::Debug for CompactMap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CompactMap::Ranks { live_a, live_h, .. } => f
                .debug_struct("Ranks")
                .field("array_words", &live_a.len())
                .field("hash_words", &live_h.len())
                .finish(),
            CompactMap::Dense(map) => f
                .debug_struct("Dense")
                .field("array", &map.array.len())
                .field("hash", &map.hash.len())
                .finish(),
        }
    }
}

impl CompactMap {
    #[inline]
    fn rank_slot(bits: &[u64], prefix: &[u32], i: usize) -> Option<u32> {
        let w = *bits.get(i >> 6)?;
        let bit = i & 63;
        if w & (1u64 << bit) == 0 {
            return None;
        }
        let below = if bit == 0 { 0 } else { w & ((1u64 << bit) - 1) };
        Some(prefix[i >> 6] + below.count_ones())
    }

    /// New array-pool index of old slot `old`, or `None` if it was dead.
    #[inline]
    pub(crate) fn array(&self, old: u32) -> Option<u32> {
        match self {
            CompactMap::Ranks {
                live_a, prefix_a, ..
            } => Self::rank_slot(live_a, prefix_a, old as usize),
            CompactMap::Dense(map) => match map.array.get(old as usize) {
                Some(&new) if new != u32::MAX => Some(new),
                _ => None,
            },
        }
    }

    /// New hash-pool index of old slot `old`, or `None` if it was dead.
    #[inline]
    pub(crate) fn hash(&self, old: u32) -> Option<u32> {
        match self {
            CompactMap::Ranks {
                live_h, prefix_h, ..
            } => Self::rank_slot(live_h, prefix_h, old as usize),
            CompactMap::Dense(map) => match map.hash.get(old as usize) {
                Some(&new) if new != u32::MAX => Some(new),
                _ => None,
            },
        }
    }
}

/// A container's leaf span as its record answers it
/// ([`AstArena::container_span`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ContainerSpan {
    /// (first leaf offset, last leaf end) in the current coordinates.
    Span(u32, u32),
    /// The container holds no `InputRef`.
    Leafless,
    /// No record answers for this container: the caller descends.
    Unknown,
}

/// One container's record in a container-tracked arena: the leaf slots
/// bounding its subtree and the container holding it, so a span probe is
/// a read instead of a descent and an in-place patch can walk upward.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ContainerRecord {
    /// The container's start slot in its pool.
    start: u32,
    /// Its item count.
    len: u32,
    /// The container holding this one's handle (`INDEX_HASH` flags the
    /// hash pool), or `NO_SLOT`.
    parent: u32,
    /// The subtree's leftmost and rightmost leaf slot, or `NO_LEAF`.
    first: u32,
    last: u32,
    /// The arena epoch at the container's store: a slot a rollback or a
    /// reset made reusable starts a new one.
    epoch: u32,
    /// The structure clock this record's extremes were last confirmed at.
    stamp: u32,
    /// A second container claimed this one as a child.
    forked: bool,
}

const NO_SLOT: u32 = u32::MAX - 1;
const NO_LEAF: u32 = u32::MAX;

fn container_node(hash: bool, start: u32, len: u32) -> AstNode {
    if hash {
        AstNode::Hash {
            pool_index: start,
            length: len,
        }
    } else {
        AstNode::Array {
            pool_index: start,
            length: len,
        }
    }
}

/// The arena allocator
#[derive(Debug)]
pub struct AstArena {
    /// String data storage
    string_data: Vec<u8>,
    /// String pool (offset, length) pairs
    string_pool: Vec<StringPoolEntry>,
    /// Hash map for O(1) string lookup (hash -> pool index)
    /// Only used when string_pool.len() >= 64
    string_hash: HashMap<u64, usize>,
    /// Array pool - packed 8-byte slots (see [`NodePool`])
    array_pool: NodePool,
    /// Hash pool - packed key+value 8-byte slots (see [`HashPool`])
    hash_pool: HashPool,
    /// Canonical EMPTY tagged array per tag pool index (rs#1170): the
    /// first empty `[:tag]` stored is kept and every later empty array
    /// of that tag reuses its handle (the zero-match repetition case).
    /// Entries are dropped when a rollback truncates their slot, a
    /// reset clears the pools, or a compaction does not keep it.
    empty_tagged: Vec<(u32, u32)>,
    /// Canonical single-key hashes whose value is a canonical empty
    /// tagged array (rs#1170): `{name: [:repetition]}` is the same value
    /// wherever it is built, and it repeats heavily (4,097 of the 21 KB
    /// schema's 17,093 raw hash slots). `(key pool index, value array
    /// start, hash start)`. Entries are dropped when a rollback,
    /// reset or compaction removes or moves either slot.
    empty_hash: Vec<(u32, u32, u32)>,
    /// Every `InputRef` stored in either pool as (offset, slot), the
    /// hash pool flagged in the slot's top bit: the incremental
    /// session's span shift walks THIS (8 bytes per leaf) instead of
    /// both pools whole (16-24 bytes per node, containers included) —
    /// doc0's shift measured 13 us over ~13k pool entries of which
    /// ~40% are leaves. Rebuilt at compaction (dead leaves drop out).
    input_ref_index: Vec<(u32, u32)>,
    /// The length of the PREFIX of `input_ref_index` that is sorted by
    /// offset (0 when the order is unknown). Primed by sorting once
    /// outside the per-edit budget; monotone suffix shifts preserve the
    /// order, appends extend it only when they keep it, and any
    /// in-place/removal mutation (or a shift that inverts the order at
    /// the split) demotes to 0 — the full-scan fallback. Lets the
    /// shift walk only the suffix at or past its cutoff instead of
    /// scanning every leaf.
    ref_index_sorted: usize,
    /// For every array-pool slot that holds a leaf, its position in
    /// `input_ref_index` — so a slot overwritten in place (the splice's
    /// spine patch) can move its entry in O(1). Hash-pool leaves need no
    /// entry: only array slots are overwritten.
    leaf_pos: HashMap<u32, u32>,
    /// Whether `leaf_pos` matches `input_ref_index` (the map is built
    /// lazily: the plain parse only pushes the index, and the splice's
    /// in-place patch — its only reader — rebuilds the map on first
    /// use; the per-leaf insert it replaced measured ~6% of a corpus
    /// parse, #836).
    leaf_pos_exact: bool,
    /// Whether the map is maintained incrementally (the incremental
    /// session's mode, primed after its initial parse). Off for plain
    /// parses: the per-leaf insert measured ~6% of a corpus parse.
    leaf_pos_tracked: bool,
    /// The span shifts NOT yet written into the pools (rs#1080): the
    /// ordered `(cutoff, delta)` edits, each cutoff in the coordinates
    /// AFTER the entries before it applied (the leaf table's pending
    /// rule, [`crate::portable::token_leaf::LeafTable`]). A pool leaf's
    /// stored offset is in the frame of the last materialization and
    /// reads absolute only through a resolving accessor
    /// ([`Self::resolve`]); a shift is one push instead of the
    /// O(moved leaves) pool pass, which was the last O(document) work in
    /// a keystroke step (34 us p50 on doc3, 27 of them the pool writes).
    /// Bounded by [`AstArena::PENDING_SHIFTS_MAX`]: the pass a shift
    /// defers runs once that many accumulate.
    pending_shifts: Vec<(u32, i64)>,
    /// The smallest cutoff in `pending_shifts` (`u32::MAX` when none):
    /// no entry touches an offset below it, so a read below the edit
    /// resolves in one compare.
    pending_min: u32,
    /// Container tracking (the L3 tier's arena record). Off for plain
    /// parses: every store then pays one branch and nothing else. Per
    /// pool slot, the record's index + 1 (0: no container starts there).
    array_rec: Vec<u32>,
    hash_rec: Vec<u32>,
    /// Each pool's records, sorted by start slot (a rollback truncates
    /// them by binary search).
    array_records: Vec<ContainerRecord>,
    hash_records: Vec<ContainerRecord>,
    containers_tracked: bool,
    container_epoch: u32,
    /// Bumped when an in-place write could not be walked up every chain
    /// holding its subtree: records confirmed before it are re-derived
    /// on their next read.
    structure_clock: u32,
    /// Original input string (for InputRef offset lookup)
    input: Option<String>,
    /// The input length this arena was sized for (`for_input`), used as
    /// the compaction memory-ratio budget when no input string was set.
    input_len_hint: usize,
    /// Generation counter for cache invalidation on rollback
    /// Incremented each time rollback is called
    generation: u32,
    /// Layout epoch (parsanol-rs#1212): bumped whenever a pool slot's
    /// index may change or be dropped — compaction, reset and rollback.
    /// Caches keyed by arena node identity (`pool_index`, `length`)
    /// compare this epoch alongside the arena id: a compaction remaps
    /// live slots down, so a stale `pool_index` may name a different
    /// live node after it.
    layout_epoch: u64,
    /// The last ranked compaction's old→new slot map, with the epoch
    /// it translates from (parsanol-rs#1212). External identity caches
    /// that key on raw arena handles (`pool_index` + length) translate
    /// them across a compaction through [`Self::remap_handle`] instead
    /// of rebuilding every entry. Cleared by reset/rollback/compaction
    /// without a ranked map.
    last_compact: Option<(u64, CompactMap)>,
    /// Process-unique identity (rs#174): dynamic-outcome caches tag
    /// entries with the storing arena's id. Temp arenas are dropped
    /// per dynamic invocation and addresses can be reused by later
    /// allocations — an id never is, so a stale entry can never replay
    /// AstNode indices into a different arena.
    id: usize,
}

static ARENA_ID: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1);

/// Write one indexed leaf's pool node's offset (the pool side of
/// [`AstArena::materialize_shifts`]).
#[inline]
fn set_pool_leaf_offset(
    array_pool: &mut NodePool,
    hash_pool: &mut HashPool,
    slot: u32,
    offset: u32,
) {
    if slot & AstArena::INDEX_HASH != 0 {
        hash_pool.set_input_offset((slot & !AstArena::INDEX_HASH) as usize, offset);
    } else {
        array_pool.set_input_offset(slot as usize, offset);
    }
}

/// The pending shifts composed into ONE delta table over the stored
/// axis: the intervals' starts, sorted, each carrying the total shift
/// its interval reads with (an interval runs to the next one's start,
/// the last to the end of the axis). Composing entry by entry splits
/// only the interval whose current image straddles the new cutoff, so
/// the table stays a handful of rows and the materialization's walk
/// pays one lookup and one add per leaf.
///
/// None when a clamp would land inside the list — an interval whose
/// image starts below zero (a deletion reaching past the document's
/// start) has no constant delta, and the per-leaf ordered resolution
/// is exact where a table is not.
fn composed_shift_pieces(pending: &[(u32, i64)]) -> Option<Vec<(u32, i64)>> {
    let mut pieces: Vec<(u32, i64)> = vec![(0, 0)];
    for &(cutoff, delta) in pending {
        let mut next: Vec<(u32, i64)> = Vec::with_capacity(pieces.len() + 1);
        for (i, &(lo, shift)) in pieces.iter().enumerate() {
            let hi = pieces.get(i + 1).map_or(u32::MAX as i64, |p| p.0 as i64);
            // The stored offset whose image is this entry's cutoff.
            let split = cutoff as i64 - shift;
            if split <= lo as i64 {
                next.push((lo, shift + delta));
            } else if split >= hi {
                next.push((lo, shift));
            } else {
                next.push((lo, shift));
                next.push((split as u32, shift + delta));
            }
        }
        if next.iter().any(|&(lo, shift)| lo as i64 + shift < 0) {
            return None;
        }
        pieces = next;
    }
    Some(pieces)
}

impl AstArena {
    /// Process-unique identity for this arena (stable across clones
    /// and rollbacks; never reused by a later arena).
    #[inline]
    pub fn id(&self) -> usize {
        self.id
    }

    /// How many span shifts stay deferred before the pool pass runs
    /// ([`Self::shift_input_refs`]). Eight is the leaf table's own
    /// budget: the mean keeps 1/8 of the pass it replaced and every
    /// read resolves at most eight entries.
    pub const PENDING_SHIFTS_MAX: usize = 8;

    /// The offset a stored leaf offset reads as: every pending shift
    /// whose cutoff it sits at or above, applied in edit order (each
    /// cutoff is in the coordinates the entries before it left). An
    /// offset below the smallest cutoff is untouched, so the common
    /// read pays one compare.
    #[inline]
    fn resolve(&self, offset: u32) -> u32 {
        if offset < self.pending_min {
            return offset;
        }
        let mut o = offset as i64;
        for &(cutoff, delta) in &self.pending_shifts {
            if o >= cutoff as i64 {
                o = (o + delta).max(0);
            }
        }
        o as u32
    }

    /// `node` as a caller outside the pools reads it: a leaf's offset
    /// resolved to the current input, everything else unchanged.
    #[inline]
    fn resolve_node(&self, node: &AstNode) -> AstNode {
        match node {
            AstNode::InputRef { offset, length } => AstNode::InputRef {
                offset: self.resolve(*offset),
                length: *length,
            },
            other => other.clone(),
        }
    }

    /// The shifts not yet written into the pools (a diagnostic read).
    #[inline]
    pub fn pending_shift_count(&self) -> usize {
        self.pending_shifts.len()
    }

    /// Write every pending shift into the pools and the leaf index —
    /// the O(moved leaves) pass [`Self::shift_input_refs`] defers. Runs
    /// when the pending list reaches [`Self::PENDING_SHIFTS_MAX`] and
    /// before any store hands the pool a node from outside it (such a
    /// node carries a current offset, and the pools must be in the
    /// current frame to keep it).
    ///
    /// Only entries at or above the smallest cutoff can move, so the
    /// walk is the suffix the eager pass always walked, and the shifts
    /// compose into one delta table first (`composed_shift_pieces`): the
    /// walk then pays one lookup and one add per leaf — the eager pass's
    /// own cost — instead of the whole pending list. An offset the composition lands below its
    /// predecessor's (a deletion) drops the sorted-order claim exactly
    /// as the eager pass did.
    pub fn materialize_shifts(&mut self) {
        if self.pending_shifts.is_empty() {
            return;
        }
        let pending = mem::take(&mut self.pending_shifts);
        let floor = self.pending_min;
        self.pending_min = u32::MAX;
        let pieces = composed_shift_pieces(&pending);
        // The table cannot express a clamp in the middle of the list
        // (a deletion past the document's start): those shifts resolve
        // per leaf, in order, exactly as they read.
        let resolve = |o: u32| -> u32 {
            match &pieces {
                Some(pieces) => {
                    let i = pieces.partition_point(|p| p.0 <= o).saturating_sub(1);
                    (o as i64 + pieces[i].1) as u32
                }
                None => {
                    let mut o = o as i64;
                    for &(cutoff, delta) in &pending {
                        if o >= cutoff as i64 {
                            o = (o + delta).max(0);
                        }
                    }
                    o as u32
                }
            }
        };
        let sorted = self.ref_index_sorted.min(self.input_ref_index.len());
        let split = self.input_ref_index[..sorted].partition_point(|ie| ie.0 < floor);
        let mut prev = split.checked_sub(1).map(|i| self.input_ref_index[i].0);
        let mut demote = false;
        for ie in self.input_ref_index[split..].iter_mut() {
            if ie.0 < floor {
                continue;
            }
            let next = resolve(ie.0);
            ie.0 = next;
            set_pool_leaf_offset(&mut self.array_pool, &mut self.hash_pool, ie.1, next);
            if let Some(p) = prev {
                if next < p {
                    demote = true;
                }
            }
            prev = Some(next);
        }
        if demote {
            self.ref_index_sorted = 0;
        }
    }

    /// The inverse of [`Self::resolve`]: the stale-frame offset that
    /// reads as `offset` in the current frame. `None` when no single
    /// stale offset maps there — the offset sits inside text an
    /// insertion added, inside the overlap an ambiguous deletion left,
    /// or behind a clamp — in which case a store must materialize the
    /// pending shifts instead.
    #[inline]
    fn inverse_resolve(&self, offset: u32) -> Option<u32> {
        if self.pending_shifts.is_empty() {
            return Some(offset);
        }
        let mut o = offset as i64;
        for &(cutoff, delta) in self.pending_shifts.iter().rev() {
            let c = cutoff as i64;
            if o < c && o - delta < c {
                // Only the untouched region below the cutoff maps here.
            } else if o >= c && o - delta >= c {
                o -= delta;
            } else {
                return None;
            }
        }
        if o < 0 || o > u32::MAX as i64 {
            return None;
        }
        Some(o as u32)
    }

    /// `node` as the pools hold it while shifts stay pending: a leaf's
    /// offset mapped into the stale frame (so reads through
    /// [`Self::resolve`] still see the current offset without the
    /// O(moved leaves) pass), everything else unchanged. `None` when
    /// the offset has no stale preimage.
    #[inline]
    fn stale_frame_node(&self, node: &AstNode) -> Option<AstNode> {
        match node {
            AstNode::InputRef { offset, length } => Some(AstNode::InputRef {
                offset: self.inverse_resolve(*offset)?,
                length: *length,
            }),
            other => Some(other.clone()),
        }
    }

    /// A store is about to hand the pools a node from outside them:
    /// put it in the pools' (stale) frame, materializing the pending
    /// shifts only when the offset has no preimage there. A store
    /// keeps the pending list lazy this way; materializing on every
    /// store would charge the deferred O(moved leaves) pass to the
    /// first edit after a prefix insertion (parsanol-rs#1212).
    #[inline]
    fn write_frame_node(&mut self, node: &AstNode) -> AstNode {
        if self.pending_shifts.is_empty() {
            return node.clone();
        }
        match self.stale_frame_node(node) {
            Some(stale) => stale,
            None => {
                self.materialize_shifts();
                node.clone()
            }
        }
    }
}

impl Default for AstArena {
    fn default() -> Self {
        Self::new()
    }
}

impl AstArena {
    /// Create a new arena with default capacity
    #[inline]
    pub fn new() -> Self {
        Self::with_capacity(256)
    }

    /// Create a new arena with specified initial capacity
    #[inline]
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            string_data: Vec::with_capacity(4096),
            string_pool: Vec::with_capacity(capacity),
            string_hash: HashMap::new(),
            array_pool: NodePool::with_capacity(capacity * 4),
            input_ref_index: Vec::new(),
            ref_index_sorted: 0,
            leaf_pos: HashMap::new(),
            leaf_pos_exact: true,
            leaf_pos_tracked: false,
            pending_shifts: Vec::new(),
            pending_min: u32::MAX,
            array_rec: Vec::new(),
            hash_rec: Vec::new(),
            array_records: Vec::new(),
            hash_records: Vec::new(),
            containers_tracked: false,
            container_epoch: 0,
            structure_clock: 0,
            hash_pool: HashPool::with_capacity(capacity),
            empty_tagged: Vec::new(),
            empty_hash: Vec::new(),
            input: None,
            input_len_hint: 0,
            generation: 0,
            layout_epoch: 0,
            last_compact: None,
            id: ARENA_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        }
    }

    /// Create a new arena sized for a given input length
    ///
    /// This pre-allocates memory based on expected AST size to reduce
    /// reallocations during parsing.
    ///
    /// # Arguments
    /// * `input_len` - Length of the input string to be parsed
    ///
    /// # Returns
    /// A new arena with appropriately sized buffers
    #[inline]
    pub fn for_input(input_len: usize) -> Self {
        // Estimate AST node count: roughly proportional to input size.
        // A per-char corpus (json) materializes near one span + shape
        // node per byte; the old /50 estimate with a 20_000 clamp
        // regrew the pools several times per parse (the profiled
        // memmove/malloc churn), so size at a quarter of the input and
        // let growth handle outliers.
        let estimated_nodes = (input_len / 4).clamp(64, 4_000_000);

        // String pool: typically smaller than node count (only for keys/literals)
        let string_capacity = (estimated_nodes / 4).max(32);

        // The array pool's true demand is ~1.4 entries/byte on the
        // per-char corpora (the pool probe: doc3.json 151,823 B →
        // 216,954 entries); the /4-based seed doubled twice per parse,
        // each growth a large-block realloc copy. Seed at 4x the input
        // in the packed 8-byte slots — the same bytes as the old 2x
        // seed of 16-byte AstNodes — so the json-class corpora never
        // grow (Phase 2, rs#574) and the EXPRESS VM's ~4 slots/byte
        // (rs#1134) fits without a growth step either.
        let array_capacity = input_len.saturating_mul(4).max(estimated_nodes * 4);

        // String data: estimate ~8 bytes per string on average
        let string_data_capacity = string_capacity * 8;

        Self {
            string_data: Vec::with_capacity(string_data_capacity),
            string_pool: Vec::with_capacity(string_capacity),
            string_hash: HashMap::with_capacity(string_capacity),
            array_pool: NodePool::with_capacity(array_capacity),
            input_ref_index: Vec::new(),
            ref_index_sorted: 0,
            leaf_pos: HashMap::new(),
            leaf_pos_exact: true,
            leaf_pos_tracked: false,
            pending_shifts: Vec::new(),
            pending_min: u32::MAX,
            array_rec: Vec::new(),
            hash_rec: Vec::new(),
            array_records: Vec::new(),
            hash_records: Vec::new(),
            containers_tracked: false,
            container_epoch: 0,
            structure_clock: 0,
            hash_pool: HashPool::with_capacity(estimated_nodes),
            empty_tagged: Vec::new(),
            empty_hash: Vec::new(),
            input: None,
            input_len_hint: input_len,
            id: ARENA_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            generation: 0,
            layout_epoch: 0,
            last_compact: None,
        }
    }

    /// Set the original input string (for InputRef offset lookup)
    #[inline]
    pub fn set_input(&mut self, input: String) {
        self.input = Some(input);
    }

    /// Replace the stored input with `input`, reusing the existing
    /// buffer's allocation when there is one (the retained session's
    /// fast path calls this per keystroke: `set_input(input.to_owned())`
    /// reallocates and copies the whole document every step).
    #[inline]
    pub(crate) fn update_input(&mut self, input: &str) {
        match self.input.as_mut() {
            Some(buf) => {
                buf.clear();
                buf.push_str(input);
            }
            None => self.input = Some(input.to_owned()),
        }
    }

    /// Apply one edit to the stored input in place. The stored buffer
    /// is the pre-edit document (the retained session keeps it current
    /// step by step), so only the edited span is written and the tail
    /// is moved: the fast path's patch costs the edit, not the
    /// document. Returns `false` when the stored buffer does not fit
    /// the edit's shape (no buffer yet, a length mismatch, or a
    /// non-char-boundary span) — the caller falls back to a full
    /// replacement.
    pub(crate) fn patch_input(
        &mut self,
        edit_start: usize,
        edit_end_old: usize,
        delta: i64,
        input: &str,
    ) -> bool {
        let Some(buf) = self.input.as_mut() else {
            return false;
        };
        let Some(old_span) = edit_end_old.checked_sub(edit_start) else {
            return false;
        };
        let new_len = old_span as i64 + delta;
        if new_len < 0 {
            return false;
        }
        let Some(new_end) = edit_start.checked_add(new_len as usize) else {
            return false;
        };
        if edit_end_old > buf.len()
            || new_end > input.len()
            || (buf.len() as i64 + delta) != input.len() as i64
            || !buf.is_char_boundary(edit_start)
            || !buf.is_char_boundary(edit_end_old)
            || !input.is_char_boundary(edit_start)
            || !input.is_char_boundary(new_end)
        {
            return false;
        }
        buf.replace_range(edit_start..edit_end_old, &input[edit_start..new_end]);
        true
    }

    /// Get the original input string
    #[inline]
    pub fn get_input(&self) -> &str {
        self.input.as_deref().unwrap_or("")
    }

    /// Get the current capacity
    #[inline]
    pub fn capacity(&self) -> usize {
        self.array_pool.capacity()
    }

    /// The hash pool's capacity (the array pool's companion diagnostic).
    #[inline]
    pub fn hash_capacity(&self) -> usize {
        self.hash_pool.capacity()
    }

    /// The pool occupancy snapshot (array, hash, string-pool, string-data)
    /// — the tree-build sizing probes.
    #[inline]
    pub fn pool_stats(&self) -> (usize, usize, usize, usize) {
        (
            self.array_pool.len(),
            self.hash_pool.len(),
            self.string_pool.len(),
            self.string_data.len(),
        )
    }

    /// Get the current number of allocated arrays
    #[inline]
    pub fn len(&self) -> usize {
        self.array_pool.len()
    }

    /// Check if the arena is empty (no parse data in array/hash pools)
    ///
    /// Note: This does NOT check string_pool, as strings are preserved
    /// across resets for interning efficiency.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.array_pool.is_empty() && self.hash_pool.is_empty()
    }

    /// Reset the arena for reuse
    ///
    /// This clears all pools but retains allocated memory.
    /// Strings are preserved for interning efficiency.
    /// O(1) operation.
    #[inline]
    pub fn reset(&mut self) {
        self.reset_with_options(false)
    }

    /// Reset the arena with configurable string clearing
    ///
    /// # Arguments
    /// * `clear_strings` - If true, clears the string pool and string data.
    ///   If false, strings are preserved for interning efficiency.
    ///
    /// # When to use
    /// - `clear_strings = false` (default): Best for repeated parsing of similar inputs
    ///   where strings are likely to be reused (e.g., parsing multiple JSON files with
    ///   similar keys)
    /// - `clear_strings = true`: Best for long-running processes that parse many
    ///   different inputs, to prevent unbounded memory growth in the string pool
    ///
    /// # Example
    /// ```ignore
    /// let mut arena = AstArena::new();
    ///
    /// // Parse first input
    /// let result1 = parser.parse(input1, &mut arena);
    /// arena.reset(); // Keep strings for reuse
    ///
    /// // Parse second input (can reuse strings from first)
    /// let result2 = parser.parse(input2, &mut arena);
    /// arena.reset_with_options(true); // Clear strings to free memory
    /// ```
    #[inline]
    pub fn reset_with_options(&mut self, clear_strings: bool) {
        // Always clear the pools that grow per-parse
        self.array_pool.clear();
        self.hash_pool.clear();
        self.empty_tagged.clear();
        self.empty_hash.clear();
        self.ref_index_sorted = 0;
        self.pending_shifts.clear();
        self.pending_min = u32::MAX;
        self.layout_epoch = self.layout_epoch.wrapping_add(1);
        self.last_compact = None;

        // Optionally clear string pools
        if clear_strings {
            self.string_data.clear();
            self.string_pool.clear();
            self.string_hash.clear();
        }
        self.drop_container_records();
    }

    /// Clear only the string pools
    ///
    /// Use this when you want to free string memory while keeping
    /// the array and hash pool state (uncommon).
    #[inline]
    pub fn clear_strings(&mut self) {
        self.string_data.clear();
        self.string_pool.clear();
        self.string_hash.clear();
    }

    /// Save a checkpoint of the arena state
    ///
    /// Returns the current pool lengths. Use with `rollback` to restore
    /// the arena to this state, discarding all entries added after.
    #[inline]
    pub fn checkpoint(&self) -> ArenaCheckpoint {
        ArenaCheckpoint {
            array_pool_len: self.array_pool.len(),
            hash_pool_len: self.hash_pool.len(),
            input_ref_len: self.input_ref_index.len(),
        }
    }

    /// Rollback the arena to a previous checkpoint
    ///
    /// Discards all array and hash entries added after the checkpoint.
    /// String pools are NOT rolled back (they're shared and cheap to keep).
    /// Increments generation to invalidate stale cache entries.
    #[inline]
    pub fn rollback(&mut self, cp: ArenaCheckpoint) {
        self.array_pool.truncate(cp.array_pool_len);
        self.hash_pool.truncate(cp.hash_pool_len);
        // A canonical empty tagged array whose slot was truncated is
        // gone: forget the tag so the next empty stores a fresh node.
        let array_len = self.array_pool.len();
        self.empty_tagged
            .retain(|&(_, start)| (start as usize) < array_len);
        let hash_len = self.hash_pool.len();
        self.empty_hash.retain(|&(_, vstart, hstart)| {
            (vstart as usize) < array_len && (hstart as usize) < hash_len
        });
        // The leaf index follows the pools: entries appended in the
        // truncated suffix name slots that no longer exist. A tracked
        // (incremental) index is rebuilt from the truncated pools; a
        // plain one is append-ordered, so its tail is exactly the
        // discarded leaves.
        if self.leaf_pos_tracked {
            self.rebuild_input_ref_index();
        } else {
            self.input_ref_index.truncate(cp.input_ref_len);
            if self.ref_index_sorted > self.input_ref_index.len() {
                self.ref_index_sorted = self.input_ref_index.len();
            }
            if !self.leaf_pos.is_empty() {
                self.leaf_pos.clear();
                self.leaf_pos_exact = false;
            }
        }
        // A container stored after the checkpoint is gone with its slot
        // range; every survivor was stored before the children it names.
        // The epoch separates the reuse of a truncated slot from the
        // container that held it.
        if self.containers_tracked {
            self.array_records.truncate(
                self.array_records
                    .partition_point(|r| r.start < cp.array_pool_len as u32),
            );
            self.hash_records.truncate(
                self.hash_records
                    .partition_point(|r| r.start < cp.hash_pool_len as u32),
            );
            self.array_rec.truncate(cp.array_pool_len);
            self.hash_rec.truncate(cp.hash_pool_len);
            self.container_epoch = self.container_epoch.wrapping_add(1);
        }
        // Increment generation to invalidate cache entries referencing old
        // arena data. Monotonic, NOT `cp.generation + 1`: nested rollbacks
        // (an inner alternative rolls back, then its enclosing alternative
        // rolls back to an older checkpoint) would rewind the counter to a
        // value stale entries still carry, re-validating entries whose pool
        // slots were truncated and reused (#1037).
        self.generation = self.generation.wrapping_add(1);
        self.layout_epoch = self.layout_epoch.wrapping_add(1);
        self.last_compact = None;
    }

    /// Get the current generation counter
    #[inline]
    pub fn generation(&self) -> u32 {
        self.generation
    }

    /// The layout epoch: bumped whenever pool slots may be renumbered
    /// or dropped (compaction, reset, rollback). Caches keyed by arena
    /// node identity (`pool_index`, `length`) must clear themselves
    /// when this changes (parsanol-rs#1212).
    #[inline]
    pub fn layout_epoch(&self) -> u64 {
        self.layout_epoch
    }

    /// Record the slot map of a ranked compaction that moved the layout
    /// from `epoch_before` to the current epoch (parsanol-rs#1212).
    pub(crate) fn record_compact_remap(&mut self, epoch_before: u64, map: CompactMap) {
        self.last_compact = Some((epoch_before, map));
    }

    /// Whether `epoch` is the current epoch or the epoch a retained
    /// ranked compaction map translates from ([`Self::remap_handle`]
    /// accepts it).
    #[inline]
    pub fn knows_layout_epoch(&self, epoch: u64) -> bool {
        epoch == self.layout_epoch || self.last_compact.as_ref().is_some_and(|(e, _)| *e == epoch)
    }

    /// Translate a raw pool handle recorded at `epoch` (a value of
    /// [`Self::layout_epoch`]) into the current layout. Returns
    /// `Some(pool_index)` when the slot survived the compaction,
    /// `None` when the epoch is unknown (a reset, rollback or a
    /// compaction without a ranked map intervened) or the slot was
    /// dropped. A handle from the current epoch translates to itself.
    ///
    /// An identity cache keyed on arena handles (`pool_index`,
    /// `length`, kind) remaps its keys through this after a compaction
    /// instead of invalidating them.
    #[inline]
    pub fn remap_handle(&self, epoch: u64, is_hash: bool, pool_index: u32) -> Option<u32> {
        if epoch == self.layout_epoch {
            return Some(pool_index);
        }
        let (from, map) = self.last_compact.as_ref()?;
        if *from != epoch {
            return None;
        }
        if is_hash {
            map.hash(pool_index)
        } else {
            map.array(pool_index)
        }
    }

    /// Intern a string and return a reference to it
    ///
    /// If the same string has been interned before, returns a reference
    /// to the existing copy instead of allocating a new one.
    ///
    /// Returns StringRef with the pool index for O(1) string lookup.
    #[inline]
    pub fn intern_string(&mut self, s: &str) -> AstNode {
        AstNode::StringRef {
            pool_index: self.intern_string_index(s),
        }
    }

    /// Intern a string and return its pool index (deduped).
    #[inline]
    pub fn intern_string_index(&mut self, s: &str) -> u32 {
        // Check for existing string first
        if let Some((index, _)) = self.find_interned_string_with_offset(s) {
            return index as u32;
        }

        // Allocate new string in pool
        let pool_offset = self.string_data.len() as u32;
        let length = s.len() as u32;

        self.string_data.extend_from_slice(s.as_bytes());
        self.string_pool.push(StringPoolEntry {
            offset: pool_offset,
            length,
            input_offset: 0,
        });

        let pool_index = (self.string_pool.len() - 1) as u32;

        // Add to hash map for O(1) lookup
        let hash = self.hash_string(s);
        self.string_hash.insert(hash, pool_index as usize);

        pool_index
    }

    /// Store a tagged array whose tag is ALREADY interned — the shape
    /// tags (`:sequence`/`:repetition`/`:maybe`) are per-program
    /// constants, so the VM caches their pool indexes and skips the
    /// per-node intern probe.
    #[inline]
    pub fn store_tagged_array_indexed(
        &mut self,
        tag_pool_index: u32,
        items: &[AstNode],
    ) -> (u32, u32) {
        // Chunked pool growth (Phase 2, rs#574): a tree-dwarfing-input
        // corpus makes the pool double from the small pre-sized seed
        // many times, and each macOS realloc of a large block pays the
        // vm_copy page trap the profile shows. Reserving in >=8192-
        // entry steps cuts the growth count without changing any
        // observable behavior.
        let needed = items.len() + 1;
        if self.array_pool.len() + needed > self.array_pool.capacity() {
            self.array_pool.reserve(needed.max(8192));
        }
        let start = self.array_pool.len() as u32;
        self.array_pool.push(&AstNode::StringRef {
            pool_index: tag_pool_index,
        });
        for item in items {
            let prepared;
            let item = if self.pending_shifts.is_empty() {
                item
            } else {
                prepared = self.write_frame_node(item);
                &prepared
            };
            self.index_leaf(item, self.array_pool.len() as u32);
            self.array_pool.push(item);
        }
        if self.containers_tracked {
            self.track_container(items.iter(), start + 1, start, items.len() as u32 + 1);
        }
        (start, items.len() as u32 + 1)
    }

    /// Intern a string and return an InputRef with the given input offset.
    ///
    /// The returned node is an `InputRef` whose text is the input slice
    /// at `input_offset` of `s.len()` bytes; no handle carries a string
    /// pool index. The pool entry the old implementation pushed was
    /// therefore never referenced by any node and only bloated the
    /// string pool — the normalize joins and the walker's trivia units
    /// (rs#1170: thousands of dead pool entries and tens of KB of
    /// string data on the 21 KB schema). The pool stays for
    /// [`Self::intern_string`], which returns a `StringRef` a pool
    /// index actually serves.
    #[inline]
    pub fn intern_string_with_offset(&mut self, s: &str, input_offset: u32) -> AstNode {
        AstNode::InputRef {
            offset: input_offset,
            length: s.len() as u32,
        }
    }

    /// Compute a hash for a string (using ahash-like algorithm)
    #[inline]
    fn hash_string(&self, s: &str) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hasher = ahash::AHasher::default();
        s.hash(&mut hasher);
        hasher.finish()
    }

    /// Create a reference to a substring of the original input
    ///
    /// This is zero-copy - we just store the offset and length.
    #[inline]
    pub fn input_ref(&self, offset: usize, length: usize) -> AstNode {
        AstNode::InputRef {
            offset: offset as u32,
            length: length as u32,
        }
    }

    /// Get a string from the pool by index
    #[inline]
    pub fn get_string(&self, pool_index: usize) -> &str {
        let entry = &self.string_pool[pool_index];
        let data = &self.string_data[entry.offset as usize..(entry.offset + entry.length) as usize];
        // SAFETY: All strings added to the pool via `add_string()` are valid UTF-8
        // because the function accepts a `&str` which is guaranteed to be valid UTF-8.
        // The bytes are stored unchanged and retrieved as the same slice.
        unsafe { std::str::from_utf8_unchecked(data) }
    }

    /// Get string data from pool entry
    #[inline]
    pub fn get_string_parts(&self, pool_index: usize) -> (&str, u32, u32, u32) {
        let entry = &self.string_pool[pool_index];
        let data = &self.string_data[entry.offset as usize..(entry.offset + entry.length) as usize];
        // SAFETY: All strings added to the pool via `add_string()` are valid UTF-8
        // because the function accepts a `&str` which is guaranteed to be valid UTF-8.
        // The bytes are stored unchanged and retrieved as the same slice.
        let s = unsafe { std::str::from_utf8_unchecked(data) };
        (s, entry.offset, entry.length, entry.input_offset)
    }

    /// The splice's lazy span shift (rs#528's graft diet, rs#1080's
    /// pending form): every InputRef at or after `stale_start` moves by
    /// `delta`. The shift is now a PUSH — one `(cutoff, delta)` entry
    /// the resolving accessors apply — instead of the per-leaf pool
    /// pass (34 us p50 on doc3, 27 of it the pool writes). The pass
    /// runs in [`Self::materialize_shifts`] once
    /// [`Self::PENDING_SHIFTS_MAX`] shifts accumulate, or before any
    /// store brings in a node that already carries a current offset.
    ///
    /// Dead pool nodes (superseded trees) shift harmlessly: nothing
    /// references them, and the resumed pass walks the same index
    /// suffix the eager one walked.
    pub fn shift_input_refs(&mut self, stale_start: u32, delta: i64) {
        if delta == 0 {
            return;
        }
        self.pending_shifts.push((stale_start, delta));
        if stale_start < self.pending_min {
            self.pending_min = stale_start;
        }
        if self.pending_shifts.len() >= Self::PENDING_SHIFTS_MAX {
            self.materialize_shifts();
        }
    }

    /// Rebuild the leaf index from the pools (compaction rewrote every
    /// slot; the dead leaves drop out here).
    fn rebuild_input_ref_index(&mut self) {
        self.input_ref_index.clear();
        self.leaf_pos.clear();
        for i in 0..self.array_pool.len() {
            if let Some(offset) = self.array_pool.input_offset(i) {
                self.input_ref_index.push((offset, i as u32));
            }
        }
        for i in 0..self.hash_pool.len() {
            if let Some(offset) = self.hash_pool.input_offset(i) {
                self.input_ref_index
                    .push((offset, i as u32 | Self::INDEX_HASH));
            }
        }
        if self.leaf_pos_tracked {
            // Incremental sessions read leaf_pos and the sorted index
            // after a compaction.
            self.sort_input_ref_index();
        } else {
            // A plain parse never reads leaf_pos: keep the map lazy and
            // the index unsorted. The sort and the slot→position map
            // were the bulk of a normalize-boundary compaction (rs#1170).
            self.leaf_pos_exact = false;
            self.ref_index_sorted = 0;
        }
    }

    /// Sort the leaf index by offset and rebuild the slot→position map
    /// with it. Called once at priming (outside the per-edit budget)
    /// and after a compaction's index rebuild: every later shift then
    /// binary-searches its cutoff instead of scanning the whole index.
    fn sort_input_ref_index(&mut self) {
        self.input_ref_index.sort_unstable_by_key(|ie| ie.0);
        self.leaf_pos.clear();
        for (pos, &(_, slot)) in self.input_ref_index.iter().enumerate() {
            if slot & Self::INDEX_HASH == 0 {
                self.leaf_pos.insert(slot, pos as u32);
            }
        }
        self.leaf_pos_exact = true;
        self.ref_index_sorted = self.input_ref_index.len();
    }

    /// (leaves indexed, pool entries) — the shift-walk instrument.
    pub fn input_ref_index_len(&self) -> usize {
        self.input_ref_index.len()
    }

    /// Diagnostic pool sizes (array entries, hash entries) — the
    /// shift pass walks both in full.
    pub fn pool_lens(&self) -> (usize, usize) {
        (self.array_pool.len(), self.hash_pool.len())
    }

    /// Reclaim dead pool entries: keep only the trees reachable from
    /// `roots`, compact both pools in place (order-preserving), and
    /// rewrite every Array/Hash handle — in the kept nodes AND in
    /// `roots` — to the new layout. String interning is untouched.
    ///
    /// Trees held by the CALLER from before this call are NOT
    /// remapped: outstanding handles are invalidated at a compaction
    /// boundary. The incremental session re-derives everything it
    /// keeps (the splice navigates `last_root` and the retained cache
    /// entries, both rewritten here), so this is sound for the
    /// retained family; consumers must not hold arena subtrees across
    /// retained parses.
    ///
    /// Returns the old→new index maps for the caller's other
    /// handle holders (the flattened cache entries), or None when the
    /// walk found an inconsistent handle — the arena is left
    /// untouched and the caller keeps the un-compacted layout.
    pub fn compact(&mut self, roots: &mut [AstNode]) -> Option<PoolRemap> {
        // The compaction rewrites every slot's node from the pool's own
        // frame; the pending shifts are written first so the new layout
        // starts at shift zero.
        self.materialize_shifts();
        const UNMAPPED: u32 = u32::MAX;
        const MARK: u32 = u32::MAX - 1;
        let n_a = self.array_pool.len();
        let n_h = self.hash_pool.len();
        if n_a == 0 && n_h == 0 {
            return Some(PoolRemap {
                array: Vec::new(),
                hash: Vec::new(),
            });
        }
        // One array per pool doubles as the visited set (MARK) and the
        // old→new map (numbered in a single pass below): the earlier
        // separate vis/map pair zero-filled and swept four vectors
        // (rs#1170).
        let mut map_a: Vec<u32> = vec![UNMAPPED; n_a];
        let mut map_h: Vec<u32> = vec![UNMAPPED; n_h];

        // Mark: seed from the roots, then walk container ranges.
        // Ranges are contiguous runs allocated by store_array /
        // store_hash, so a marked run start means the whole run is
        // already visited.
        let mut ranges: Vec<(bool, u32, u32)> = Vec::with_capacity(64);
        fn push_container(node: &AstNode, ranges: &mut Vec<(bool, u32, u32)>) {
            match node {
                // A zero-length container owns no pool slot: its handle's
                // pool index is the store-time end (it may equal the pool
                // length), so marking must not treat it as a slot range.
                AstNode::Array { pool_index, length } if *length > 0 => {
                    ranges.push((false, *pool_index, *length))
                }
                AstNode::Hash { pool_index, length } if *length > 0 => {
                    ranges.push((true, *pool_index, *length))
                }
                _ => {}
            }
        }
        for r in roots.iter() {
            push_container(r, &mut ranges);
        }
        let hash_words = &self.hash_pool.words;
        let arr_words = &self.array_pool.words;
        while let Some((is_hash, start, len)) = ranges.pop() {
            if is_hash {
                let s = start as usize;
                if s >= n_h {
                    return None;
                }
                if map_h[s] != UNMAPPED {
                    continue;
                }
                let end = (s + len as usize).min(n_h);
                for (m, &word) in map_h[s..end].iter_mut().zip(&hash_words[s..end]) {
                    if *m == UNMAPPED {
                        *m = MARK;
                        match word & 7 {
                            TAG_ARRAY => {
                                let payload = word >> 16;
                                let length = (payload >> 28) as u32;
                                if length > 0 {
                                    ranges.push((false, (payload & HASH_MAX_INDEX) as u32, length));
                                }
                            }
                            TAG_HASH => {
                                let payload = word >> 16;
                                let length = (payload >> 28) as u32;
                                if length > 0 {
                                    ranges.push((true, (payload & HASH_MAX_INDEX) as u32, length));
                                }
                            }
                            TAG_ESCAPE => {
                                let node = self.hash_pool.decode(word);
                                push_container(&node, &mut ranges);
                            }
                            _ => {}
                        }
                    }
                }
            } else {
                let s = start as usize;
                if s >= n_a {
                    return None;
                }
                if map_a[s] != UNMAPPED {
                    continue;
                }
                let end = (s + len as usize).min(n_a);
                for (m, &word) in map_a[s..end].iter_mut().zip(&arr_words[s..end]) {
                    if *m == UNMAPPED {
                        *m = MARK;
                        match word & 7 {
                            TAG_ARRAY => {
                                let payload = word >> 3;
                                let length = (payload >> 32) as u32;
                                if length > 0 {
                                    ranges.push((false, payload as u32, length));
                                }
                            }
                            TAG_HASH => {
                                let payload = word >> 3;
                                let length = (payload >> 32) as u32;
                                if length > 0 {
                                    ranges.push((true, payload as u32, length));
                                }
                            }
                            TAG_ESCAPE => {
                                let node = self.array_pool.decode(word);
                                push_container(&node, &mut ranges);
                            }
                            _ => {}
                        }
                    }
                }
            }
        }

        // Number the marked slots in their old order.
        let mut next = 0u32;
        for v in map_a.iter_mut() {
            if *v == MARK {
                *v = next;
                next += 1;
            }
        }
        let kept_a = next as usize;
        next = 0;
        for v in map_h.iter_mut() {
            if *v == MARK {
                *v = next;
                next += 1;
            }
        }
        let kept_h = next as usize;

        // Rewrite handles in the kept nodes; every child of a marked
        // range was marked transitively, so UNMAPPED here means an
        // inconsistent handle — abort without mutating.
        let rewrite = |node: &mut AstNode| -> bool {
            match node {
                AstNode::Array { pool_index, length } => {
                    if *length == 0 {
                        // No slot to move: point the handle at a valid
                        // (empty) start so borrowed accessors can still
                        // slice `start..start`.
                        *pool_index = 0;
                        return true;
                    }
                    let Some(&m) = map_a.get(*pool_index as usize) else {
                        return false;
                    };
                    if m == UNMAPPED {
                        return false;
                    }
                    *pool_index = m;
                }
                AstNode::Hash { pool_index, length } => {
                    if *length == 0 {
                        *pool_index = 0;
                        return true;
                    }
                    let Some(&m) = map_h.get(*pool_index as usize) else {
                        return false;
                    };
                    if m == UNMAPPED {
                        return false;
                    }
                    *pool_index = m;
                }
                _ => {}
            }
            true
        };
        // Rewrite the packed words directly into fresh pools with exact
        // capacity (the pushed words are the compacted layout and the
        // old escapes are not carried over). The packed fast path avoids
        // decoding and re-encoding every ordinary slot through AstNode;
        // only escape slots take the slow path.
        fn map_slot(map: &[u32], old: u32) -> Option<u32> {
            match map.get(old as usize) {
                Some(&m) if m != UNMAPPED => Some(m),
                _ => None,
            }
        }
        let mut new_a = NodePool::with_capacity(kept_a);
        for (i, &m) in map_a.iter().enumerate() {
            if m == UNMAPPED {
                continue;
            }
            let word = self.array_pool.words[i];
            match word & 7 {
                TAG_ARRAY | TAG_HASH => {
                    let payload = word >> 3;
                    let pool_index = payload as u32;
                    let length = payload >> 32;
                    if length == 0 {
                        new_a.words.push(word & 7);
                    } else {
                        let map = if word & 7 == TAG_ARRAY {
                            &map_a
                        } else {
                            &map_h
                        };
                        let mapped = map_slot(map, pool_index)?;
                        let payload = mapped as u64 | (length << 32);
                        new_a.words.push((payload << 3) | (word & 7));
                    }
                }
                TAG_ESCAPE => {
                    let mut node = self.array_pool.get(i);
                    if !rewrite(&mut node) {
                        return None;
                    }
                    let word = new_a.encode(&node);
                    new_a.words.push(word);
                }
                _ => new_a.words.push(word),
            }
        }
        let mut new_h = HashPool::with_capacity(kept_h);
        for (i, &m) in map_h.iter().enumerate() {
            if m == UNMAPPED {
                continue;
            }
            let word = self.hash_pool.words[i];
            match word & 7 {
                TAG_ARRAY | TAG_HASH => {
                    let payload = word >> 16;
                    let pool_index = (payload & HASH_MAX_INDEX) as u32;
                    let length = payload >> 28;
                    if length == 0 {
                        new_h.words.push(word & 0xFFFF);
                    } else {
                        let map = if word & 7 == TAG_ARRAY {
                            &map_a
                        } else {
                            &map_h
                        };
                        let mapped = map.get(pool_index as usize).copied()?;
                        if mapped == UNMAPPED || mapped as u64 > HASH_MAX_INDEX {
                            return None;
                        }
                        let payload = mapped as u64 | (length << 28);
                        new_h.words.push((word & 0xFFFF) | (payload << 16));
                    }
                }
                TAG_ESCAPE => {
                    let mut node = self.hash_pool.get(i);
                    if !rewrite(&mut node) {
                        return None;
                    }
                    let key = self.hash_pool.key(i);
                    let word = new_h.encode(key, &node);
                    new_h.words.push(word);
                }
                _ => new_h.words.push(word),
            }
        }
        for r in roots.iter_mut() {
            if !rewrite(r) {
                return None;
            }
        }
        // The canonical empty tagged arrays kept by the compaction move
        // with their slots; a dropped one is forgotten (the next empty
        // stores a fresh node).
        let mut new_empty: Vec<(u32, u32)> = Vec::with_capacity(self.empty_tagged.len());
        for &(tag, start) in &self.empty_tagged {
            if let Some(&m) = map_a.get(start as usize) {
                if m != UNMAPPED {
                    new_empty.push((tag, m));
                }
            }
        }
        let mut new_empty_hash: Vec<(u32, u32, u32)> = Vec::with_capacity(self.empty_hash.len());
        for &(key, vstart, hstart) in &self.empty_hash {
            let (Some(&vm), Some(&hm)) = (map_a.get(vstart as usize), map_h.get(hstart as usize))
            else {
                continue;
            };
            if vm != UNMAPPED && hm != UNMAPPED {
                new_empty_hash.push((key, vm, hm));
            }
        }
        // Remap the leaf index from the old table (append order, one
        // entry per leaf) instead of re-scanning every kept pool slot.
        let mut new_index: Vec<(u32, u32)> = Vec::with_capacity(self.input_ref_index.len());
        for &(offset, slot) in &self.input_ref_index {
            let flag = slot & Self::INDEX_HASH;
            let old = (slot & !Self::INDEX_HASH) as usize;
            let mapped = if flag != 0 {
                map_h.get(old).copied()
            } else {
                map_a.get(old).copied()
            };
            if let Some(m) = mapped {
                if m != UNMAPPED {
                    new_index.push((offset, m | flag));
                }
            }
        }

        self.array_pool = new_a;
        self.hash_pool = new_h;
        self.empty_tagged = new_empty;
        self.empty_hash = new_empty_hash;
        self.input_ref_index = new_index;
        self.leaf_pos.clear();
        if self.leaf_pos_tracked {
            self.sort_input_ref_index();
        } else {
            self.leaf_pos_exact = false;
            self.ref_index_sorted = 0;
        }
        if self.containers_tracked {
            let (slots, records) =
                self.remapped_records(false, &map_a, &map_h, self.array_pool.len());
            self.array_rec = slots;
            self.array_records = records;
            let (slots, records) =
                self.remapped_records(true, &map_a, &map_h, self.hash_pool.len());
            self.hash_rec = slots;
            self.hash_records = records;
        }
        self.layout_epoch = self.layout_epoch.wrapping_add(1);
        self.last_compact = None;
        Some(PoolRemap {
            array: map_a,
            hash: map_h,
        })
    }

    /// Compact only the ARRAY pool (rs#1170): keep the live arrays
    /// reachable from `roots` (order-preserving), rewrite every Array
    /// handle in the kept array slots, the live hash slots and `roots`,
    /// and leave the hash pool's slots where they are.
    ///
    /// The traversal marks two bitsets (8x smaller than the old u32
    /// maps, so a multi-MB schema does not allocate a map many times
    /// its input), the array pool is slid down IN PLACE inside its own
    /// words, and a prefix popcount over the array bitset answers the
    /// old→new handle lookups. A pool whose dead array slots are at
    /// most 15% is left untouched (the caller jumps over the call when
    /// the arena is already inside [`COMPACT_RATIO_BUDGET`]). A plain
    /// parse's remaining dead slots are almost all array slots; the
    /// hash pool's dead fraction is small enough to keep, and
    /// container-tracked arenas (retained sessions) fall back to the
    /// full [`Self::compact`].
    pub(crate) fn compact_arrays(&mut self, roots: &mut [AstNode]) -> Option<()> {
        if self.containers_tracked {
            self.compact(roots)?;
            return Some(());
        }
        self.materialize_shifts();
        let n_a = self.array_pool.len();
        let n_h = self.hash_pool.len();
        if n_a == 0 {
            return Some(());
        }
        // Escaped words (wide handles, f64, far keys) are rare; a full
        // compaction handles them exactly. The side tables are non-empty
        // iff some escape word was encoded since the last clear / full
        // compact, so this is an O(1) test (no full-pool scan).
        if !self.hash_pool.escapes.is_empty()
            || !self.array_pool.floats.is_empty()
            || !self.array_pool.big_ints.is_empty()
            || !self.array_pool.wide.is_empty()
        {
            self.compact(roots)?;
            return Some(());
        }
        #[inline]
        fn is_live(bits: &[u64], i: usize) -> bool {
            (bits[i >> 6] >> (i & 63)) & 1 != 0
        }
        /// Mark every slot in `s..end` live (whole-word mask writes
        /// instead of one read-modify-write per slot).
        fn mark_range(bits: &mut [u64], s: usize, end: usize) {
            let sw = s >> 6;
            let ew = (end - 1) >> 6;
            let first = !0u64 << (s & 63);
            let last = !0u64 >> (63 - ((end - 1) & 63));
            if sw == ew {
                bits[sw] |= first & last;
            } else {
                bits[sw] |= first;
                for w in bits.iter_mut().take(ew).skip(sw + 1) {
                    *w = !0u64;
                }
                bits[ew] |= last;
            }
        }
        #[inline]
        fn live_rank(bits: &[u64], prefix: &[u32], i: usize) -> Option<u32> {
            let w = *bits.get(i >> 6)?;
            let bit = i & 63;
            if w & (1u64 << bit) == 0 {
                return None;
            }
            let below = if bit == 0 { 0 } else { w & ((1u64 << bit) - 1) };
            Some(prefix[i >> 6] + below.count_ones())
        }

        const RANGE_HASH: u64 = 1 << 63;
        const RANGE_LEN_MAX: u32 = (1 << 31) - 1;
        let mut live_a: Vec<u64> = vec![0; n_a.div_ceil(64)];
        let mut live_h: Vec<u64> = vec![0; n_h.div_ceil(64)];
        // One packed u64 per pending container range: bit 63 = hash
        // pool, bits 31..62 = start slot, bits 0..30 = length.
        let mut ranges: Vec<u64> = Vec::with_capacity(256);
        for r in roots.iter() {
            let (is_hash, start, len) = match r {
                AstNode::Array { pool_index, length } if *length > 0 => {
                    (false, *pool_index, *length)
                }
                AstNode::Hash { pool_index, length } if *length > 0 => (true, *pool_index, *length),
                _ => continue,
            };
            if len > RANGE_LEN_MAX {
                self.compact(roots)?;
                return Some(());
            }
            ranges.push(((is_hash as u64) << 63) | ((start as u64) << 31) | len as u64);
        }
        let arr_words = &self.array_pool.words;
        let hash_words = &self.hash_pool.words;
        while let Some(r) = ranges.pop() {
            let is_hash = r & RANGE_HASH != 0;
            let start = ((r >> 31) & 0xFFFF_FFFF) as u32;
            let len = (r & RANGE_LEN_MAX as u64) as u32;
            if is_hash {
                let s = start as usize;
                if s >= n_h {
                    return None;
                }
                if is_live(&live_h, s) {
                    continue;
                }
                let end = (s + len as usize).min(n_h);
                // A range is a container's slot run; runs are disjoint
                // (children live before their parents), so the start
                // check above proves every slot in it is unmarked.
                mark_range(&mut live_h, s, end);
                for &word in &hash_words[s..end] {
                    let tag = word & 7;
                    if tag == TAG_ARRAY || tag == TAG_HASH {
                        let payload = word >> 16;
                        let length = (payload >> 28) as u32;
                        if length > 0 {
                            let child = ((tag == TAG_HASH) as u64) << 63
                                | ((payload & HASH_MAX_INDEX) << 31)
                                | length as u64;
                            ranges.push(child);
                        }
                    }
                }
            } else {
                let s = start as usize;
                if s >= n_a {
                    return None;
                }
                if is_live(&live_a, s) {
                    continue;
                }
                let end = (s + len as usize).min(n_a);
                mark_range(&mut live_a, s, end);
                for &word in &arr_words[s..end] {
                    let tag = word & 7;
                    if tag == TAG_ARRAY || tag == TAG_HASH {
                        let payload = word >> 3;
                        let length = (payload >> 32) as u32;
                        if length > 0 {
                            let child = ((tag == TAG_HASH) as u64) << 63
                                | ((payload & 0xFFFF_FFFF) << 31)
                                | length as u64;
                            ranges.push(child);
                        }
                    }
                }
            }
        }

        // Prefix popcount of the live array slots: rank(i) gives the
        // compacted position of live slot i.
        let mut prefix: Vec<u32> = Vec::with_capacity(live_a.len() + 1);
        let mut acc = 0u32;
        prefix.push(0);
        for &w in &live_a {
            acc += w.count_ones();
            prefix.push(acc);
        }
        let kept_a = acc as usize;

        // A pool with at most 15% dead array slots has almost nothing to
        // reclaim: skip the slide and every handle rewrite rather than
        // paying the traversal for a few dead slots. The normalize
        // boundary (raw + intermediates vs the tiny normalized tree)
        // always compacts, and a schema parse with >20% dead slots
        // still compacts.
        if (n_a - kept_a) * 20 <= n_a * 3 {
            return Some(());
        }

        // Slide the live array words down in place: a contiguous live
        // run moves with one bulk copy (memmove), then only its TAG_ARRAY
        // handles are rewritten; Hash handles and leaves ride unchanged.
        let mut out = 0usize;
        {
            let words = &mut self.array_pool.words;
            for (wi, &bits) in live_a.iter().enumerate() {
                let mut bits = bits;
                while bits != 0 {
                    let start_bit = bits.trailing_zeros() as usize;
                    let shifted = bits >> start_bit;
                    let run_len = ((!shifted).trailing_zeros() as usize).min(64 - start_bit);
                    let s = (wi << 6) + start_bit;
                    let e = s + run_len;
                    if out != s {
                        if run_len == 1 {
                            words[out] = words[s];
                        } else {
                            words.copy_within(s..e, out);
                        }
                    }
                    let dst_end = out + run_len;
                    for word in &mut words[out..dst_end] {
                        if *word & 7 == TAG_ARRAY {
                            let payload = *word >> 3;
                            let length = payload >> 32;
                            *word = if length == 0 {
                                *word & 7
                            } else {
                                let mapped =
                                    live_rank(&live_a, &prefix, payload as u32 as usize)? as u64;
                                ((mapped | (length << 32)) << 3) | TAG_ARRAY
                            };
                        }
                    }
                    out = dst_end;
                    if run_len == 64 {
                        bits = 0;
                    } else {
                        bits &= !(((1u64 << run_len) - 1) << start_bit);
                    }
                }
            }
        }
        debug_assert_eq!(out, kept_a);
        self.array_pool.words.truncate(out);
        self.array_pool.touch();

        // Rewrite the Array handles in the live hash slots (walk the
        // live_h bitset; no per-slot index list was collected).
        let mut any_hash_change = false;
        for (wi, &bits) in live_h.iter().enumerate() {
            let mut bits = bits;
            while bits != 0 {
                let idx = (wi << 6) + bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let word = self.hash_pool.words[idx];
                if word & 7 == TAG_ARRAY {
                    let payload = word >> 16;
                    let pool_index = (payload & HASH_MAX_INDEX) as usize;
                    let length = payload >> 28;
                    if length == 0 {
                        self.hash_pool.words[idx] = word & 0xFFFF;
                        any_hash_change = true;
                    } else {
                        let mapped = live_rank(&live_a, &prefix, pool_index)? as u64;
                        let payload = mapped | (length << 28);
                        self.hash_pool.words[idx] = (word & 0xFFFF) | (payload << 16);
                        any_hash_change = true;
                    }
                }
            }
        }
        if any_hash_change {
            self.hash_pool.touch();
        }
        for r in roots.iter_mut() {
            if let AstNode::Array { pool_index, length } = r {
                if *length == 0 {
                    *pool_index = 0;
                } else {
                    *pool_index = live_rank(&live_a, &prefix, *pool_index as usize)?;
                }
            }
        }
        let mut new_empty: Vec<(u32, u32)> = Vec::with_capacity(self.empty_tagged.len());
        for &(tag, start) in &self.empty_tagged {
            if let Some(m) = live_rank(&live_a, &prefix, start as usize) {
                new_empty.push((tag, m));
            }
        }
        let mut new_empty_hash: Vec<(u32, u32, u32)> = Vec::with_capacity(self.empty_hash.len());
        for &(key, vstart, hstart) in &self.empty_hash {
            if (hstart as usize) < n_h {
                if let Some(vm) = live_rank(&live_a, &prefix, vstart as usize) {
                    new_empty_hash.push((key, vm, hstart));
                }
            }
        }
        self.empty_tagged = new_empty;
        self.empty_hash = new_empty_hash;
        // Rebuild the leaf index from the LIVE slots (walking the two
        // bitsets, not the old index): the normalized tree has a few
        // million live slots while the raw parse leaf index holds tens of
        // millions of dead entries, so filtering the old table scanned
        // far more than emitting the survivors.
        let index = &mut self.input_ref_index;
        index.clear();
        // The array pool was slid to `[0..kept_a)`: every slot there is
        // live and its handle is already remapped.
        let arr_words = &self.array_pool.words;
        for (idx, &word) in arr_words[..kept_a].iter().enumerate() {
            if word & 7 == TAG_INPUT {
                index.push(((word >> 3) as u32, idx as u32));
            }
        }
        let hash_words = &self.hash_pool.words;
        for (wi, &bits) in live_h.iter().enumerate() {
            let mut bits = bits;
            while bits != 0 {
                let idx = (wi << 6) + bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let word = hash_words[idx];
                if word & 7 == TAG_INPUT {
                    index.push((
                        ((word >> 16) & HASH_MAX_INDEX) as u32,
                        idx as u32 | Self::INDEX_HASH,
                    ));
                }
            }
        }
        self.leaf_pos.clear();
        if self.leaf_pos_tracked {
            self.sort_input_ref_index();
        } else {
            self.leaf_pos_exact = false;
            self.ref_index_sorted = 0;
        }
        self.layout_epoch = self.layout_epoch.wrapping_add(1);
        self.last_compact = None;
        Some(())
    }

    /// Compact BOTH pools for a session (parsanol-rs#1212): keep only the
    /// slots reachable from `roots` (order-preserving), slide live runs
    /// in place inside each pool's words, rewrite every container handle
    /// in the kept slots and in `roots`, and return the old→new mapping
    /// as rank bitsets ([`CompactMap`]) instead of dense tables.
    ///
    /// This is the session's compaction: the dense [`AstArena::compact`]
    /// allocates a `u32` map per pool slot, numbers them in a separate
    /// pass, decodes and re-pushes every kept slot into fresh pools, and
    /// hands back the dense maps for the session to remap its memo and
    /// normalize cache. The rank path marks two bitsets (1/32 the map
    /// size), ranks by prefix popcount, memmoves live runs in place, and
    /// lets the session remap its handle holders by rank — no dense map
    /// and no fresh pool ever materializes.
    ///
    /// Pool shapes with escape slots (wide handles, f64, big ints, far
    /// keys) or container-tracked arenas fall back to the dense
    /// [`AstArena::compact`] and wrap its mapping as
    /// [`CompactMap::Dense`]. Returns `None` when the walk found an
    /// inconsistent handle (the arena is left untouched).
    pub(crate) fn compact_ranked(&mut self, roots: &mut [AstNode]) -> Option<CompactMap> {
        if self.containers_tracked
            || !self.hash_pool.escapes.is_empty()
            || !self.array_pool.floats.is_empty()
            || !self.array_pool.big_ints.is_empty()
            || !self.array_pool.wide.is_empty()
        {
            let remap = self.compact(roots)?;
            return Some(CompactMap::Dense(remap));
        }
        self.materialize_shifts();
        let n_a = self.array_pool.len();
        let n_h = self.hash_pool.len();
        if n_a == 0 && n_h == 0 {
            return Some(CompactMap::Ranks {
                live_a: Vec::new(),
                prefix_a: vec![0],
                live_h: Vec::new(),
                prefix_h: vec![0],
            });
        }
        #[inline]
        fn is_live(bits: &[u64], i: usize) -> bool {
            (bits[i >> 6] >> (i & 63)) & 1 != 0
        }
        fn mark_range(bits: &mut [u64], s: usize, end: usize) {
            let sw = s >> 6;
            let ew = (end - 1) >> 6;
            let first = !0u64 << (s & 63);
            let last = !0u64 >> (63 - ((end - 1) & 63));
            if sw == ew {
                bits[sw] |= first & last;
            } else {
                bits[sw] |= first;
                for w in bits.iter_mut().take(ew).skip(sw + 1) {
                    *w = !0u64;
                }
                bits[ew] |= last;
            }
        }
        const RANGE_HASH: u64 = 1 << 63;
        const RANGE_LEN_MAX: u32 = (1 << 31) - 1;
        let mut live_a: Vec<u64> = vec![0; n_a.div_ceil(64)];
        let mut live_h: Vec<u64> = vec![0; n_h.div_ceil(64)];
        let mut ranges: Vec<u64> = Vec::with_capacity(256);
        for r in roots.iter() {
            let (is_hash, start, len) = match r {
                AstNode::Array { pool_index, length } if *length > 0 => {
                    (false, *pool_index, *length)
                }
                AstNode::Hash { pool_index, length } if *length > 0 => (true, *pool_index, *length),
                _ => continue,
            };
            if len > RANGE_LEN_MAX {
                let remap = self.compact(roots)?;
                return Some(CompactMap::Dense(remap));
            }
            ranges.push(((is_hash as u64) << 63) | ((start as u64) << 31) | len as u64);
        }
        // Mark both pools from the roots: the same whole-run bit writes
        // as compact_arrays, decoding each live slot once.
        let arr_words = &self.array_pool.words;
        let hash_words = &self.hash_pool.words;
        while let Some(r) = ranges.pop() {
            let is_hash = r & RANGE_HASH != 0;
            let start = ((r >> 31) & 0xFFFF_FFFF) as u32;
            let len = (r & RANGE_LEN_MAX as u64) as u32;
            if is_hash {
                let s = start as usize;
                if s >= n_h {
                    return None;
                }
                if is_live(&live_h, s) {
                    continue;
                }
                let end = (s + len as usize).min(n_h);
                mark_range(&mut live_h, s, end);
                for &word in &hash_words[s..end] {
                    let tag = word & 7;
                    if tag == TAG_ARRAY || tag == TAG_HASH {
                        let payload = word >> 16;
                        let length = (payload >> 28) as u32;
                        if length > 0 {
                            let child = ((tag == TAG_HASH) as u64) << 63
                                | (((payload & HASH_MAX_INDEX) as u64) << 31)
                                | length as u64;
                            ranges.push(child);
                        }
                    }
                }
            } else {
                let s = start as usize;
                if s >= n_a {
                    return None;
                }
                if is_live(&live_a, s) {
                    continue;
                }
                let end = (s + len as usize).min(n_a);
                mark_range(&mut live_a, s, end);
                for &word in &arr_words[s..end] {
                    let tag = word & 7;
                    if tag == TAG_ARRAY || tag == TAG_HASH {
                        let payload = word >> 3;
                        let length = (payload >> 32) as u32;
                        if length > 0 {
                            let child = ((tag == TAG_HASH) as u64) << 63
                                | ((payload & 0xFFFF_FFFF) << 31)
                                | length as u64;
                            ranges.push(child);
                        }
                    }
                }
            }
        }

        // Prefix popcounts: rank(i) is the compacted position of live
        // slot i in its pool.
        let mut prefix_a: Vec<u32> = Vec::with_capacity(live_a.len() + 1);
        let mut acc = 0u32;
        prefix_a.push(0);
        for &w in &live_a {
            acc += w.count_ones();
            prefix_a.push(acc);
        }
        let kept_a = acc as usize;
        let mut prefix_h: Vec<u32> = Vec::with_capacity(live_h.len() + 1);
        let mut acc = 0u32;
        prefix_h.push(0);
        for &w in &live_h {
            acc += w.count_ones();
            prefix_h.push(acc);
        }
        let kept_h = acc as usize;

        // Slide the live array runs down in place; rewrite both Array
        // and Hash handles inside the moved slots. The hash pool moves
        // too, so hash handles are ranked through live_h/prefix_h.
        let mut out = 0usize;
        {
            let words = &mut self.array_pool.words;
            for (wi, &bits) in live_a.iter().enumerate() {
                let mut bits = bits;
                while bits != 0 {
                    let start_bit = bits.trailing_zeros() as usize;
                    let shifted = bits >> start_bit;
                    let run_len = ((!shifted).trailing_zeros() as usize).min(64 - start_bit);
                    let s = (wi << 6) + start_bit;
                    let e = s + run_len;
                    if out != s {
                        if run_len == 1 {
                            words[out] = words[s];
                        } else {
                            words.copy_within(s..e, out);
                        }
                    }
                    let dst_end = out + run_len;
                    for word in &mut words[out..dst_end] {
                        let tag = *word & 7;
                        if tag == TAG_ARRAY || tag == TAG_HASH {
                            let payload = *word >> 3;
                            let length = payload >> 32;
                            *word = if length == 0 {
                                *word & 7
                            } else {
                                let index = (payload & 0xFFFF_FFFF) as usize;
                                let mapped = if tag == TAG_HASH {
                                    CompactMap::rank_slot(&live_h, &prefix_h, index)? as u64
                                } else {
                                    CompactMap::rank_slot(&live_a, &prefix_a, index)? as u64
                                };
                                ((mapped | (length << 32)) << 3) | tag
                            };
                        }
                    }
                    out = dst_end;
                    if run_len == 64 {
                        bits = 0;
                    } else {
                        bits &= !(((1u64 << run_len) - 1) << start_bit);
                    }
                }
            }
        }
        debug_assert_eq!(out, kept_a);
        self.array_pool.words.truncate(out);
        self.array_pool.touch();

        // Slide the live hash runs down in place; a moved hash word's
        // Array/Hash handle re-ranks against the precomputed prefixes.
        let mut out = 0usize;
        {
            let words = &mut self.hash_pool.words;
            for (wi, &bits) in live_h.iter().enumerate() {
                let mut bits = bits;
                while bits != 0 {
                    let start_bit = bits.trailing_zeros() as usize;
                    let shifted = bits >> start_bit;
                    let run_len = ((!shifted).trailing_zeros() as usize).min(64 - start_bit);
                    let s = (wi << 6) + start_bit;
                    let e = s + run_len;
                    if out != s {
                        if run_len == 1 {
                            words[out] = words[s];
                        } else {
                            words.copy_within(s..e, out);
                        }
                    }
                    let dst_end = out + run_len;
                    for word in &mut words[out..dst_end] {
                        let tag = *word & 7;
                        if tag == TAG_ARRAY || tag == TAG_HASH {
                            let payload = *word >> 16;
                            let index = (payload & HASH_MAX_INDEX) as usize;
                            let length = payload >> 28;
                            *word = if length == 0 {
                                *word & 0xFFFF
                            } else {
                                let mapped = if tag == TAG_HASH {
                                    CompactMap::rank_slot(&live_h, &prefix_h, index)? as u64
                                } else {
                                    CompactMap::rank_slot(&live_a, &prefix_a, index)? as u64
                                };
                                if mapped > HASH_MAX_INDEX {
                                    return None;
                                }
                                let payload = mapped | (length << 28);
                                (*word & 0xFFFF) | (payload << 16)
                            };
                        }
                    }
                    out = dst_end;
                    if run_len == 64 {
                        bits = 0;
                    } else {
                        bits &= !(((1u64 << run_len) - 1) << start_bit);
                    }
                }
            }
        }
        debug_assert_eq!(out, kept_h);
        self.hash_pool.words.truncate(out);
        self.hash_pool.touch();

        // Rewrite the caller's roots.
        for r in roots.iter_mut() {
            match r {
                AstNode::Array { pool_index, length } => {
                    if *length == 0 {
                        *pool_index = 0;
                    } else {
                        *pool_index =
                            CompactMap::rank_slot(&live_a, &prefix_a, *pool_index as usize)?;
                    }
                }
                AstNode::Hash { pool_index, length } => {
                    if *length == 0 {
                        *pool_index = 0;
                    } else {
                        *pool_index =
                            CompactMap::rank_slot(&live_h, &prefix_h, *pool_index as usize)?;
                    }
                }
                _ => {}
            }
        }
        let mut new_empty: Vec<(u32, u32)> = Vec::with_capacity(self.empty_tagged.len());
        for &(tag, start) in &self.empty_tagged {
            if let Some(m) = CompactMap::rank_slot(&live_a, &prefix_a, start as usize) {
                new_empty.push((tag, m));
            }
        }
        let mut new_empty_hash: Vec<(u32, u32, u32)> = Vec::with_capacity(self.empty_hash.len());
        for &(key, vstart, hstart) in &self.empty_hash {
            if let (Some(vm), Some(hm)) = (
                CompactMap::rank_slot(&live_a, &prefix_a, vstart as usize),
                CompactMap::rank_slot(&live_h, &prefix_h, hstart as usize),
            ) {
                new_empty_hash.push((key, vm, hm));
            }
        }
        self.empty_tagged = new_empty;
        self.empty_hash = new_empty_hash;
        // Rebuild the leaf index from the live slots (the array slots
        // are the first `kept_a` words after the slide).
        let index = &mut self.input_ref_index;
        index.clear();
        let arr_words = &self.array_pool.words;
        for (idx, &word) in arr_words[..kept_a].iter().enumerate() {
            if word & 7 == TAG_INPUT {
                index.push(((word >> 3) as u32, idx as u32));
            }
        }
        // The hash pool was slid too: its live slots are the first
        // `kept_h` words.
        let hash_words = &self.hash_pool.words;
        for (idx, &word) in hash_words[..kept_h].iter().enumerate() {
            if word & 7 == TAG_INPUT {
                index.push((
                    ((word >> 16) & HASH_MAX_INDEX) as u32,
                    idx as u32 | Self::INDEX_HASH,
                ));
            }
        }
        self.leaf_pos.clear();
        if self.leaf_pos_tracked {
            self.sort_input_ref_index();
        } else {
            self.leaf_pos_exact = false;
            self.ref_index_sorted = 0;
        }
        self.layout_epoch = self.layout_epoch.wrapping_add(1);
        Some(CompactMap::Ranks {
            live_a,
            prefix_a,
            live_h,
            prefix_h,
        })
    }

    /// One pool's records on the compacted layout: a kept container keeps
    /// its record and its epoch, a dropped parent link ends, and a dropped
    /// extreme retires the record's trust.
    fn remapped_records(
        &self,
        hash: bool,
        map_a: &[u32],
        map_h: &[u32],
        new_len: usize,
    ) -> (Vec<u32>, Vec<ContainerRecord>) {
        let moved = |slot: u32| -> u32 {
            if slot >= NO_SLOT {
                return slot;
            }
            let flag = slot & Self::INDEX_HASH;
            let map = if flag != 0 { map_h } else { map_a };
            match map.get((slot & !Self::INDEX_HASH) as usize) {
                Some(&mapped) if mapped != u32::MAX => mapped | flag,
                _ if slot == NO_LEAF => NO_LEAF,
                _ => NO_SLOT,
            }
        };
        let map = if hash { map_h } else { map_a };
        let mut slots = vec![0u32; new_len];
        let mut records = Vec::with_capacity(self.records(hash).len());
        for rec in self.records(hash) {
            let mapped = map[rec.start as usize];
            if mapped == u32::MAX {
                continue;
            }
            let mut rec = *rec;
            rec.start = mapped;
            rec.parent = moved(rec.parent);
            rec.first = moved(rec.first);
            rec.last = moved(rec.last);
            if rec.first == NO_SLOT || rec.last == NO_SLOT {
                rec.first = NO_LEAF;
                rec.last = NO_LEAF;
                rec.stamp = self.structure_clock.wrapping_sub(1);
            }
            slots[mapped as usize] = records.len() as u32 + 1;
            records.push(rec);
        }
        (slots, records)
    }

    /// The hash-pool flag in an index slot.
    /// The slot flag marking a hash-pool leaf (a leaf table row's slot
    /// carries it, so the fast path's patch writes the right pool).
    pub const INDEX_HASH: u32 = 1 << 31;

    /// Record a pushed pool node in the leaf index when it is a leaf.
    #[inline]
    fn index_leaf(&mut self, node: &AstNode, slot: u32) {
        if let AstNode::InputRef { offset, .. } = node {
            if slot & Self::INDEX_HASH == 0 {
                if self.leaf_pos_tracked {
                    self.leaf_pos
                        .insert(slot, self.input_ref_index.len() as u32);
                } else {
                    self.leaf_pos_exact = false;
                }
            }
            // An append that keeps the order extends the sorted prefix;
            // anything else lands in the unordered tail.
            let extend = self.ref_index_sorted == self.input_ref_index.len()
                && (self.input_ref_index.is_empty()
                    || self.input_ref_index[self.ref_index_sorted - 1].0 <= *offset);
            self.input_ref_index.push((*offset, slot));
            if extend {
                self.ref_index_sorted = self.input_ref_index.len();
            }
        }
    }

    /// Materialize `leaf_pos` from the index (the splice's patch asks
    /// once per session; the plain parse never pays for it).
    fn ensure_leaf_pos(&mut self) {
        if self.leaf_pos_exact {
            return;
        }
        self.leaf_pos.clear();
        for (pos, &(_, slot)) in self.input_ref_index.iter().enumerate() {
            if slot & Self::INDEX_HASH == 0 {
                self.leaf_pos.insert(slot, pos as u32);
            }
        }
        self.leaf_pos_exact = true;
    }

    /// Prime the leaf-position map (the incremental session calls this
    /// once after its initial parse, outside the per-edit budget). The
    /// index is sorted here too so the span shift can binary-search its
    /// cutoff on every later step.
    pub fn prime_leaf_pos(&mut self) {
        self.leaf_pos_tracked = true;
        self.sort_input_ref_index();
    }

    /// Overwrite one array slot in place — the splice's spine patch.
    /// The previous tree's spine is exclusively owned after an edit
    /// inside it (every memo entry whose node is a spine container spans
    /// the edit and is killed), so the slot is the whole patch and every
    /// container above keeps its handle. The leaf index follows the slot
    /// exactly: a leaf that changes hands keeps its entry at the new
    /// offset, a leaf that becomes a container leaves the index, a
    /// container that becomes a leaf enters it.
    pub fn set_array_slot(&mut self, slot: usize, node: AstNode) {
        let node = if self.pending_shifts.is_empty() {
            node
        } else {
            self.write_frame_node(&node)
        };
        self.ensure_leaf_pos();
        let was_leaf = self.array_pool.input_offset(slot).is_some();
        let new_offset = match &node {
            AstNode::InputRef { offset, .. } => Some(*offset),
            _ => None,
        };
        let link = self
            .containers_tracked
            .then(|| self.slot_relink(slot as u32));
        self.array_pool.set(slot, &node);
        if let Some(link) = link.flatten() {
            self.relink_slot(link, slot as u32);
        }
        if !was_leaf && new_offset.is_none() {
            return;
        }
        match (self.leaf_pos.get(&(slot as u32)).copied(), new_offset) {
            (Some(pos), Some(offset)) => {
                // An in-place offset change can break the sorted-order
                // claim at that position.
                if (pos as usize) < self.ref_index_sorted
                    && self.input_ref_index[pos as usize].0 != offset
                {
                    self.ref_index_sorted = 0;
                }
                self.input_ref_index[pos as usize].0 = offset;
            }
            (Some(pos), None) => {
                self.leaf_pos.remove(&(slot as u32));
                self.remove_leaf_index_entry(pos);
            }
            (None, Some(offset)) => {
                self.leaf_pos
                    .insert(slot as u32, self.input_ref_index.len() as u32);
                let extend = self.ref_index_sorted == self.input_ref_index.len()
                    && (self.input_ref_index.is_empty()
                        || self.input_ref_index[self.ref_index_sorted - 1].0 <= offset);
                self.input_ref_index.push((offset, slot as u32));
                if extend {
                    self.ref_index_sorted = self.input_ref_index.len();
                }
            }
            (None, None) => {}
        }
    }

    /// Rewrite ONE leaf's length in place -- the token-width fast
    /// path's whole patch. The leaf's start is unchanged (the edit lay
    /// strictly inside it), so the leaf index, which carries offsets,
    /// stays exact without an update; every container above keeps its
    /// handle. False when the slot holds no leaf (the caller treats it
    /// as a refusal).
    pub fn set_leaf_length(&mut self, slot: u32, length: u32) -> bool {
        if slot & Self::INDEX_HASH != 0 {
            self.hash_pool
                .set_input_length((slot & !Self::INDEX_HASH) as usize, length)
        } else {
            self.array_pool.set_input_length(slot as usize, length)
        }
    }

    /// [`Self::set_leaf_length`] with the fast path's N coherence check
    /// folded in: rewrite the leaf's length only when the slot holds an
    /// InputRef whose (resolved) offset is `expected_offset`. The check
    /// and the write are one pool read (rs#1099: the step read the same
    /// slot twice, once to compare and once to write). False when the
    /// slot names no leaf or another offset — the caller refuses, as it
    /// did on the separate compare.
    pub(crate) fn set_leaf_length_at_offset(
        &mut self,
        slot: u32,
        expected_offset: u32,
        length: u32,
    ) -> bool {
        let (hash, index) = if slot & Self::INDEX_HASH != 0 {
            (true, (slot & !Self::INDEX_HASH) as usize)
        } else {
            (false, slot as usize)
        };
        let stored = if hash {
            match self.hash_pool.input_offset(index) {
                Some(offset) => offset,
                None => return false,
            }
        } else {
            match self.array_pool.input_offset(index) {
                Some(offset) => offset,
                None => return false,
            }
        };
        let resolved = if stored < self.pending_min {
            stored
        } else {
            let mut o = stored as i64;
            for &(cutoff, delta) in &self.pending_shifts {
                if o >= cutoff as i64 {
                    o = (o + delta).max(0);
                }
            }
            o as u32
        };
        if resolved != expected_offset {
            return false;
        }
        if hash {
            self.hash_pool.set_input_length(index, length)
        } else {
            self.array_pool.set_input_length(index, length)
        }
    }

    /// The offset of the leaf a slot holds (None when it holds none):
    /// the fast path's table-versus-arena coherence check.
    pub fn leaf_offset(&self, slot: u32) -> Option<u32> {
        let stored = if slot & Self::INDEX_HASH != 0 {
            self.hash_pool
                .input_offset((slot & !Self::INDEX_HASH) as usize)?
        } else {
            self.array_pool.input_offset(slot as usize)?
        };
        Some(self.resolve(stored))
    }

    /// Drop one leaf-index entry, keeping the moved tail entry's
    /// position current for array slots.
    fn remove_leaf_index_entry(&mut self, pos: u32) {
        let last = self.input_ref_index.len() - 1;
        // The swap moves the tail entry's position (and its offset may
        // not fit the sorted prefix there): drop the order claim.
        self.ref_index_sorted = 0;
        if pos as usize != last {
            let moved = self.input_ref_index[last];
            self.input_ref_index[pos as usize] = moved;
            if moved.1 & Self::INDEX_HASH == 0 {
                self.leaf_pos.insert(moved.1, pos);
            }
        }
        self.input_ref_index.pop();
    }

    /// Store an untagged array; returns (start, length) in the pool.
    pub fn store_array(&mut self, items: &[AstNode]) -> (u32, u32) {
        let start = self.array_pool.len() as u32;
        for item in items {
            let prepared;
            let item = if self.pending_shifts.is_empty() {
                item
            } else {
                prepared = self.write_frame_node(item);
                &prepared
            };
            self.index_leaf(item, self.array_pool.len() as u32);
            self.array_pool.push(item);
        }
        if self.containers_tracked {
            self.track_container(items.iter(), start, start, items.len() as u32);
        }
        (start, items.len() as u32)
    }

    /// Store a tagged array in the pool (for :sequence/:repetition tags)
    ///
    /// The tag is prepended as a StringRef to the items.
    /// Returns the starting index and length.
    #[inline]
    pub fn store_tagged_array(&mut self, tag: &str, items: &[AstNode]) -> (u32, u32) {
        let tag_index = self.intern_string_index(tag);
        self.store_tagged_array_indexed(tag_index, items)
    }

    /// Store a tagged array, sharing one canonical node per tag for
    /// EMPTY arrays (`[:tag]`): an empty tagged array is the same value
    /// wherever it is built (rs#1170). The VM and the walker both
    /// materialize zero-match repetitions through this method, so the
    /// pool holds one `[:repetition]` / `[:sequence]` / `[:maybe]` node
    /// instead of a dead run per zero-match. Non-empty arrays store
    /// fresh. Returns the pool start and length (1 for a shared empty).
    #[inline]
    pub fn store_tagged_array_indexed_canonical(
        &mut self,
        tag_pool_index: u32,
        items: &[AstNode],
    ) -> (u32, u32) {
        if items.is_empty() {
            if let Some(&(_, start)) = self
                .empty_tagged
                .iter()
                .find(|&&(tag, _)| tag == tag_pool_index)
            {
                return (start, 1);
            }
            let (start, length) = self.store_tagged_array_indexed(tag_pool_index, items);
            self.empty_tagged.push((tag_pool_index, start));
            return (start, length);
        }
        self.store_tagged_array_indexed(tag_pool_index, items)
    }

    /// Get array items from pool, their leaf offsets resolved to the
    /// current input (the pools store the frame of the last shift
    /// materialization, rs#1080).
    #[inline]
    pub fn get_array(&self, start: usize, len: usize) -> Vec<AstNode> {
        let mut result = Vec::with_capacity(len);
        for i in 0..len {
            result.push(self.resolve_node(&self.array_pool.get(start + i)));
        }
        result
    }

    /// One array item, leaf offsets resolved — the owned counterpart of
    /// the raw `array_item`.
    #[inline]
    pub fn array_item_at(&self, start: usize, index: usize) -> AstNode {
        self.resolve_node(&self.array_pool.get(start + index))
    }

    /// An array node's items in order, leaf offsets resolved — the
    /// owned counterpart of the raw `array_iter`.
    #[inline]
    pub fn array_iter_at(
        &self,
        start: usize,
        len: usize,
    ) -> impl DoubleEndedIterator<Item = AstNode> + '_ {
        (start..start + len).map(move |i| self.resolve_node(&self.array_pool.get(i)))
    }

    /// A hash node's values in order, leaf offsets resolved — the owned
    /// counterpart of the raw `hash_values`.
    #[inline]
    pub fn hash_values_at(
        &self,
        pool_index: usize,
        len: usize,
    ) -> impl DoubleEndedIterator<Item = AstNode> + '_ {
        (pool_index..pool_index + len).map(move |i| self.resolve_node(&self.hash_pool.get(i)))
    }

    /// One hash pair as `(key text, value)`, the value's leaf offset
    /// resolved — the owned counterpart of the raw `hash_item`.
    #[inline]
    pub fn hash_item_at(&self, pool_index: usize, index: usize) -> (&str, AstNode) {
        (
            self.get_string(self.hash_pool.key(pool_index + index) as usize),
            self.resolve_node(&self.hash_pool.get(pool_index + index)),
        )
    }

    /// Borrow the `index`-th element of an array node's pool run without
    /// copying (`get_array` without the per-call temporary Vec). For
    /// consumers that walk the pool element-wise and build their own
    /// owned containers (the parslet-shaped value trees), this skips one
    /// heap allocation and one AstNode clone per node visited.
    ///
    /// The node is the pool's RAW entry: a leaf's `offset` is in the
    /// frame of the last shift materialization, not the current input
    /// (rs#1080). A caller that reads an offset wants
    /// [`Self::array_item_at`]; this stays for a caller that navigates
    /// containers only (their handles carry no offset).
    #[inline]
    pub fn array_item(&self, start: usize, index: usize) -> &AstNode {
        &self.array_pool.legacy()[start + index]
    }

    /// Borrow an array node's items in order (`get_array` as an
    /// iterator: no temporary Vec, no per-node clone) — the
    /// per-keystroke tree walks of the incremental session.
    ///
    /// RAW pool nodes: a leaf's `offset` is unresolved (rs#1080) — walk
    /// with [`Self::array_iter_at`] unless the walk reads containers
    /// only.
    #[inline]
    pub fn array_iter(
        &self,
        start: usize,
        len: usize,
    ) -> impl DoubleEndedIterator<Item = &AstNode> {
        self.array_pool.legacy()[start..start + len].iter()
    }

    /// Borrow a hash node's values in order (`get_hash_items` without
    /// the per-key String and the temporary Vec).
    ///
    /// RAW pool nodes: a leaf's `offset` is unresolved (rs#1080) — read
    /// with [`Self::hash_values_at`] unless the values are containers
    /// only.
    #[inline]
    pub fn hash_values(
        &self,
        pool_index: usize,
        len: usize,
    ) -> impl DoubleEndedIterator<Item = &AstNode> {
        self.hash_pool.legacy()[pool_index..pool_index + len].iter()
    }

    /// Borrow the `index`-th hash pair as `(key text, value)` without
    /// copying (`get_hash_items` without the per-call temporary Vec and
    /// the per-key String). The key text lives in the interned string
    /// pool; callers that need an owned key pay one `to_string`.
    ///
    /// RAW pool node: a leaf's `offset` is unresolved (rs#1080) — use
    /// [`Self::hash_item_at`] unless only the key is wanted.
    #[inline]
    pub fn hash_item(&self, pool_index: usize, index: usize) -> (&str, &AstNode) {
        (
            self.get_string(self.hash_pool.key(pool_index + index) as usize),
            &self.hash_pool.legacy()[pool_index + index],
        )
    }

    /// Copy a node (and everything it references) from another arena
    /// into this one, returning an equivalent node that points into
    /// this arena's pools. Fragment parses run against a temporary
    /// arena; without adoption their pool references dangle against
    /// the parent arena (GH-76).
    pub fn adopt_node(&mut self, from: &AstArena, node: &AstNode) -> AstNode {
        match node {
            AstNode::StringRef { pool_index } => {
                self.intern_string(from.get_string(*pool_index as usize))
            }
            AstNode::Array { pool_index, length } => {
                let items: Vec<AstNode> = from
                    .get_array(*pool_index as usize, *length as usize)
                    .into_iter()
                    .map(|n| self.adopt_node(from, &n))
                    .collect();
                let (p, l) = self.store_array(&items);
                AstNode::Array {
                    pool_index: p,
                    length: l,
                }
            }
            AstNode::Hash { pool_index, length } => {
                let adopted: Vec<(String, AstNode)> = from
                    .get_hash_items(*pool_index as usize, *length as usize)
                    .into_iter()
                    .map(|(k, v)| (k, self.adopt_node(from, &v)))
                    .collect();
                let refs: Vec<(&str, AstNode)> = adopted
                    .iter()
                    .map(|(k, v)| (k.as_str(), v.clone()))
                    .collect();
                let (p, l) = self.store_hash(&refs);
                AstNode::Hash {
                    pool_index: p,
                    length: l,
                }
            }
            other => other.clone(),
        }
    }

    /// The array-pool start of `node` when it is one of the canonical
    /// empty tagged arrays (rs#1170): a single-slot array handle whose
    /// slot is a cached canonical empty node.
    #[inline]
    fn canonical_empty_array_start(&self, node: &AstNode) -> Option<u32> {
        if let AstNode::Array { pool_index, length } = node {
            if *length == 1 && self.empty_tagged.iter().any(|&(_, s)| s == *pool_index) {
                return Some(*pool_index);
            }
        }
        None
    }

    /// Store a hash in the pool
    ///
    /// Returns the pool index and length.
    #[inline]
    pub fn store_hash(&mut self, pairs: &[(&str, AstNode)]) -> (u32, u32) {
        // A single-pair hash wrapping a canonical empty tagged array is
        // a constant value (`{spaces: [:repetition]}`): reuse the
        // canonical hash node per (key, empty tag) (rs#1170).
        if !self.containers_tracked && pairs.len() == 1 {
            let (key, value) = &pairs[0];
            if let Some(vstart) = self.canonical_empty_array_start(value) {
                let key_pool_index = self.intern_key(key);
                if let Some(&(_, _, start)) = self
                    .empty_hash
                    .iter()
                    .find(|&&(k, vs, _)| k == key_pool_index && vs == vstart)
                {
                    return (start, 1);
                }
                let start = self.hash_pool.len() as u32;
                let prepared;
                let value = if self.pending_shifts.is_empty() {
                    value
                } else {
                    prepared = self.write_frame_node(value);
                    &prepared
                };
                self.index_leaf(value, start | Self::INDEX_HASH);
                self.hash_pool.push(key_pool_index, value);
                self.empty_hash.push((key_pool_index, vstart, start));
                return (start, 1);
            }
        }
        let start = self.hash_pool.len() as u32;

        for (key, value) in pairs {
            let prepared;
            let value = if self.pending_shifts.is_empty() {
                value
            } else {
                prepared = self.write_frame_node(value);
                &prepared
            };
            // Find or intern the key string. `intern_key` registers a
            // newly pooled key in `string_hash` — the invariant
            // `get_hash_pairs_indexed` documents ("equal content
            // implies equal index"). Leaving the new entry
            // unregistered gave every capture its own pool index for
            // the same label, so walker and VM trees disagreed on
            // duplicate-label sequences (rs#1176); it also re-interned
            // every walker key (9.5k strings on the 21 KB schema,
            // rs#1170).
            let key_pool_index = self.intern_key(key);

            self.index_leaf(value, self.hash_pool.len() as u32 | Self::INDEX_HASH);
            self.hash_pool.push(key_pool_index, value);
        }
        if self.containers_tracked {
            let flagged = start | Self::INDEX_HASH;
            self.track_container(
                pairs.iter().map(|(_, value)| value),
                flagged,
                flagged,
                pairs.len() as u32,
            );
        }

        (start, pairs.len() as u32)
    }

    /// Store a single-pair hash whose key is ALREADY interned — the
    /// VM caches the per-instruction name's pool index (the intern
    /// probe otherwise runs on every capture node).
    #[inline]
    pub fn store_hash_indexed_key(&mut self, key_pool_index: u32, value: AstNode) -> (u32, u32) {
        // `{name: [:repetition]}` and friends: one canonical hash node
        // per (key, canonical empty array) (rs#1170).
        if !self.containers_tracked {
            if let Some(vstart) = self.canonical_empty_array_start(&value) {
                if let Some(&(_, _, start)) = self
                    .empty_hash
                    .iter()
                    .find(|&&(k, vs, _)| k == key_pool_index && vs == vstart)
                {
                    return (start, 1);
                }
                let start = self.hash_pool.len() as u32;
                let prepared;
                let value = if self.pending_shifts.is_empty() {
                    &value
                } else {
                    prepared = self.write_frame_node(&value);
                    &prepared
                };
                self.index_leaf(value, start | Self::INDEX_HASH);
                self.hash_pool.push(key_pool_index, value);
                self.empty_hash.push((key_pool_index, vstart, start));
                return (start, 1);
            }
        }
        let start = self.hash_pool.len() as u32;
        let tracked = self.containers_tracked.then(|| value.clone());
        let prepared;
        let value = if self.pending_shifts.is_empty() {
            &value
        } else {
            prepared = self.write_frame_node(&value);
            &prepared
        };
        self.index_leaf(value, start | Self::INDEX_HASH);
        self.hash_pool.push(key_pool_index, value);
        if let Some(value) = tracked {
            let flagged = start | Self::INDEX_HASH;
            self.track_container(std::iter::once(&value), flagged, flagged, 1);
        }
        (start, 1)
    }

    /// Get hash items from pool, their leaf offsets resolved to the
    /// current input (rs#1080).
    #[inline]
    pub fn get_hash_items(&self, pool_index: usize, len: usize) -> Vec<(String, AstNode)> {
        let mut result = Vec::with_capacity(len);
        for i in 0..len {
            let key = self
                .get_string(self.hash_pool.key(pool_index + i) as usize)
                .to_string();
            result.push((key, self.resolve_node(&self.hash_pool.get(pool_index + i))));
        }
        result
    }

    /// Hash items with interned key pool indexes instead of copied
    /// strings. Keys are interned, so equal content implies equal
    /// index: callers compare keys by `u32` equality and only hit
    /// `get_string` when the text itself is needed. The transform's
    /// sequence merge runs this per node, so skipping the per-key
    /// String allocation is the normalize hot path.
    #[inline]
    pub fn get_hash_pairs_indexed(&self, pool_index: usize, len: usize) -> Vec<(u32, AstNode)> {
        let mut result = Vec::with_capacity(len);
        for i in 0..len {
            result.push((
                self.hash_pool.key(pool_index + i),
                self.resolve_node(&self.hash_pool.get(pool_index + i)),
            ));
        }
        result
    }

    /// The interned key pool index of one hash pair — the allocation-free
    /// single-pair counterpart of `get_hash_pairs_indexed` (rs#1189).
    #[inline]
    pub fn hash_key_index_at(&self, pool_index: usize, index: usize) -> u32 {
        self.hash_pool.key(pool_index + index)
    }

    /// One hash pair as `(key pool index, resolved value)` without
    /// allocating a Vec or copying the key text (rs#1189).
    #[inline]
    pub fn hash_pair_indexed_at(&self, pool_index: usize, index: usize) -> (u32, AstNode) {
        (
            self.hash_pool.key(pool_index + index),
            self.resolve_node(&self.hash_pool.get(pool_index + index)),
        )
    }

    /// Store a hash whose keys are already interned pool indexes.
    #[inline]
    pub fn store_hash_indexed(&mut self, pairs: &[(u32, AstNode)]) -> (u32, u32) {
        let start = self.hash_pool.len() as u32;
        for (key_pool_index, value) in pairs {
            let prepared;
            let value = if self.pending_shifts.is_empty() {
                value
            } else {
                prepared = self.write_frame_node(value);
                &prepared
            };
            self.index_leaf(value, self.hash_pool.len() as u32 | Self::INDEX_HASH);
            self.hash_pool.push(*key_pool_index, value);
        }
        if self.containers_tracked {
            let flagged = start | Self::INDEX_HASH;
            self.track_container(
                pairs.iter().map(|(_, value)| value),
                flagged,
                flagged,
                pairs.len() as u32,
            );
        }
        (start, pairs.len() as u32)
    }

    /// Look up (or intern) a key and return its pool index — the
    /// indexed-key counterpart of `find_interned_string` for callers
    /// that join interned and literal keys.
    #[inline]
    pub fn intern_key(&mut self, key: &str) -> u32 {
        if let Some(idx) = self.find_interned_string(key) {
            return idx as u32;
        }
        let offset = self.string_data.len() as u32;
        let length = key.len() as u32;
        self.string_data.extend_from_slice(key.as_bytes());
        self.string_pool.push(StringPoolEntry {
            offset,
            length,
            input_offset: 0,
        });
        let idx = (self.string_pool.len() - 1) as u32;
        self.string_hash.insert(self.hash_string(key), idx as usize);
        idx
    }

    /// Find an interned string in the pool
    ///
    /// Uses hash-based O(1) lookup for all pool sizes since we maintain
    /// the hash map continuously.
    #[inline]
    fn find_interned_string(&self, s: &str) -> Option<usize> {
        // Use hash lookup for O(1) access
        let hash = self.hash_string(s);
        if let Some(&index) = self.string_hash.get(&hash) {
            // Verify it's actually the same string (handle hash collisions)
            let entry = &self.string_pool[index];
            let data =
                &self.string_data[entry.offset as usize..(entry.offset + entry.length) as usize];
            if data == s.as_bytes() {
                return Some(index);
            }
        }
        None
    }

    /// Find interned string and return (pool_index, input_offset)
    fn find_interned_string_with_offset(&self, s: &str) -> Option<(usize, u32)> {
        // Use hash lookup for O(1) access
        let hash = self.hash_string(s);
        if let Some(&index) = self.string_hash.get(&hash) {
            // Verify it's actually the same string (handle hash collisions)
            let entry = &self.string_pool[index];
            let data =
                &self.string_data[entry.offset as usize..(entry.offset + entry.length) as usize];
            if data == s.as_bytes() {
                return Some((index, entry.input_offset));
            }
        }
        None
    }

    /// Get memory usage estimate
    #[inline]
    pub fn memory_usage(&self) -> usize {
        self.string_data.capacity()
            + self.string_pool.capacity() * mem::size_of::<StringPoolEntry>()
            + self.array_pool.memory_usage()
            + self.hash_pool.memory_usage()
            + self.empty_tagged.capacity() * mem::size_of::<(u32, u32)>()
            + self.empty_hash.capacity() * mem::size_of::<(u32, u32, u32)>()
            + (self.array_rec.capacity() + self.hash_rec.capacity()) * mem::size_of::<u32>()
            + (self.array_records.capacity() + self.hash_records.capacity())
                * mem::size_of::<ContainerRecord>()
    }

    /// The stored bytes of every pool `memory_usage` reports (lengths,
    /// not capacities): what the arena would hold after a skip plus
    /// `shrink_to_fit`. Drives the O(1) memory-ratio compaction gate.
    fn used_memory(&self) -> usize {
        let node_view = |view: &OnceLock<Box<[AstNode]>>| {
            view.get()
                .map_or(0, |v| v.len() * mem::size_of::<AstNode>())
        };
        self.string_data.len()
            + self.string_pool.len() * mem::size_of::<StringPoolEntry>()
            + self.array_pool.words.len() * mem::size_of::<u64>()
            + self.array_pool.floats.len() * mem::size_of::<f64>()
            + self.array_pool.big_ints.len() * mem::size_of::<i64>()
            + self.array_pool.wide.len() * mem::size_of::<AstNode>()
            + node_view(&self.array_pool.legacy)
            + self.hash_pool.words.len() * mem::size_of::<u64>()
            + self.hash_pool.escapes.len() * mem::size_of::<(u32, AstNode)>()
            + node_view(&self.hash_pool.legacy)
            + self.empty_tagged.len() * mem::size_of::<(u32, u32)>()
            + self.empty_hash.len() * mem::size_of::<(u32, u32, u32)>()
            + (self.array_rec.len() + self.hash_rec.len()) * mem::size_of::<u32>()
            + (self.array_records.len() + self.hash_records.len())
                * mem::size_of::<ContainerRecord>()
    }

    /// Whether the arena's stored bytes fit `budget` times the input
    /// length: the O(1) parse-end compaction gate. Reads the input
    /// string when set, else the `for_input` length hint. False when no
    /// input length is known.
    pub(crate) fn within_compaction_ratio(&self, budget: usize) -> bool {
        let input_len = self.input.as_ref().map_or(self.input_len_hint, |s| s.len());
        input_len > 0 && self.used_memory() <= input_len.saturating_mul(budget)
    }

    /// Release every pool's spare capacity to its stored length
    /// (rs#1170). Slot indices and string indices do not change. The
    /// VM calls this once at the end of a plain (non-session) parse,
    /// and the compacting normalize boundary after compaction: the
    /// growth reserve otherwise leaves up to 2x headroom over the
    /// slots actually stored.
    pub fn shrink_to_fit(&mut self) {
        self.string_data.shrink_to_fit();
        self.string_pool.shrink_to_fit();
        self.array_pool.shrink_to_fit();
        self.hash_pool.shrink_to_fit();
        self.empty_tagged.shrink_to_fit();
        self.empty_hash.shrink_to_fit();
    }

    /// Allocate an array and return the complete AstNode
    ///
    /// Convenience method that stores the array and creates the AstNode.
    #[inline]
    pub fn alloc_array(&mut self, items: Vec<AstNode>) -> AstNode {
        let (pool_index, length) = self.store_array(&items);
        AstNode::Array { pool_index, length }
    }

    /// Allocate a hash and return the complete AstNode
    ///
    /// Convenience method that stores the hash and creates the AstNode.
    #[inline]
    pub fn alloc_hash(&mut self, pairs: Vec<(String, AstNode)>) -> AstNode {
        // Convert Vec<(String, AstNode)> to &[(&str, AstNode)]
        let refs: Vec<(&str, AstNode)> =
            pairs.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
        let (pool_index, length) = self.store_hash(&refs);
        AstNode::Hash { pool_index, length }
    }
}

/// What an in-place slot write has to know about the tree as it stood
/// before it: the list owning the slot, the node leaving it, and that
/// node's extreme leaf slots.
struct SlotRelink {
    owner: Option<usize>,
    old: AstNode,
    from: (u32, u32),
}

impl AstArena {
    /// Whether the arena keeps container records
    /// ([`Self::track_containers`]).
    #[inline]
    pub fn containers_tracked(&self) -> bool {
        self.containers_tracked
    }

    /// Keep a record per container from now on: the leaf slots bounding
    /// its subtree and the container holding it. The trees under `roots`
    /// are registered by one walk and every later store registers its own
    /// container; a plain parse never calls this and pays one branch per
    /// store.
    pub fn track_containers(&mut self, roots: &[AstNode]) {
        self.containers_tracked = true;
        self.drop_container_records();
        self.array_rec.resize(self.array_pool.len(), 0);
        self.hash_rec.resize(self.hash_pool.len(), 0);
        for root in roots {
            self.register_node(root, NO_SLOT);
        }
        for hash in [false, true] {
            self.records_mut(hash).sort_unstable_by_key(|r| r.start);
            let starts: Vec<u32> = self.records(hash).iter().map(|r| r.start).collect();
            let slots = self.rec_slots_mut(hash);
            slots.fill(0);
            for (i, start) in starts.into_iter().enumerate() {
                slots[start as usize] = i as u32 + 1;
            }
        }
    }

    /// The container's leaf span from its record: the first and the last
    /// leaf slot of its subtree, read at their current offsets — a span
    /// shift or a leaf length written in place needs no maintenance. A
    /// record no upward walk confirmed since the last forked write is
    /// re-derived here (one descent) and trusted again. A handle naming
    /// an unregistered container, or one another container's slot now
    /// answers for, gets [`ContainerSpan::Unknown`].
    pub fn container_span(&mut self, node: &AstNode) -> ContainerSpan {
        let (hash, start, len) = match node {
            AstNode::Array { pool_index, length } => (false, *pool_index, *length),
            AstNode::Hash { pool_index, length } => (true, *pool_index, *length),
            _ => return ContainerSpan::Unknown,
        };
        let Some(i) = self.record_index_at(hash, start) else {
            return ContainerSpan::Unknown;
        };
        if self.records(hash)[i].len != len {
            return ContainerSpan::Unknown;
        }
        let (first, last) = self.trusted_extremes(hash, i);
        if first == NO_LEAF {
            return ContainerSpan::Leafless;
        }
        match (self.leaf_span_at(first), self.leaf_span_at(last)) {
            (Some(head), Some(tail)) => ContainerSpan::Span(head.0, tail.0 + tail.1),
            _ => ContainerSpan::Unknown,
        }
    }

    fn drop_container_records(&mut self) {
        self.array_rec.clear();
        self.hash_rec.clear();
        self.array_records.clear();
        self.hash_records.clear();
        self.container_epoch = self.container_epoch.wrapping_add(1);
    }

    #[inline]
    fn rec_slots(&self, hash: bool) -> &Vec<u32> {
        if hash {
            &self.hash_rec
        } else {
            &self.array_rec
        }
    }

    #[inline]
    fn rec_slots_mut(&mut self, hash: bool) -> &mut Vec<u32> {
        if hash {
            &mut self.hash_rec
        } else {
            &mut self.array_rec
        }
    }

    #[inline]
    fn records(&self, hash: bool) -> &Vec<ContainerRecord> {
        if hash {
            &self.hash_records
        } else {
            &self.array_records
        }
    }

    #[inline]
    fn records_mut(&mut self, hash: bool) -> &mut Vec<ContainerRecord> {
        if hash {
            &mut self.hash_records
        } else {
            &mut self.array_records
        }
    }

    #[inline]
    fn record_index_at(&self, hash: bool, start: u32) -> Option<usize> {
        let idx = *self.rec_slots(hash).get(start as usize)?;
        (idx != 0).then(|| idx as usize - 1)
    }

    #[inline]
    fn node_at(&self, hash: bool, slot: u32) -> AstNode {
        let index = slot as usize;
        if hash {
            if index < self.hash_pool.len() {
                self.hash_pool.get(index)
            } else {
                AstNode::Nil
            }
        } else if index < self.array_pool.len() {
            self.array_pool.get(index)
        } else {
            AstNode::Nil
        }
    }

    /// (offset, length) of the leaf a slot holds; none when it holds
    /// something else or no slot at all.
    fn leaf_span_at(&self, slot: u32) -> Option<(u32, u32)> {
        match self.node_at(slot & Self::INDEX_HASH != 0, slot & !Self::INDEX_HASH) {
            AstNode::InputRef { offset, length } => Some((self.resolve(offset), length)),
            _ => None,
        }
    }

    /// Register one tree's containers bottom-up, `parent` holding its root.
    fn register_node(&mut self, node: &AstNode, parent: u32) -> (u32, u32) {
        match *node {
            AstNode::Array { pool_index, length } => {
                self.register_container(false, pool_index, length, parent)
            }
            AstNode::Hash { pool_index, length } => {
                self.register_container(true, pool_index, length, parent)
            }
            _ => (NO_LEAF, NO_LEAF),
        }
    }

    fn register_container(&mut self, hash: bool, start: u32, len: u32, parent: u32) -> (u32, u32) {
        if let Some(i) = self.record_index_at(hash, start) {
            return self.adopt_parent(hash, i, parent);
        }
        let self_slot = start | if hash { Self::INDEX_HASH } else { 0 };
        let items: Vec<AstNode> = self.nodes_over(hash, start, len);
        let (first, last) = self.extremes_over(items.iter(), self_slot, self_slot, true);
        let record = ContainerRecord {
            start,
            len,
            parent,
            first,
            last,
            epoch: self.container_epoch,
            stamp: self.structure_clock,
            forked: false,
        };
        self.records_mut(hash).push(record);
        let n = self.records(hash).len();
        self.rec_slots_mut(hash)[start as usize] = n as u32;
        (first, last)
    }

    /// The `len` items a container's pool range holds, clamped to the pool.
    fn nodes_over(&self, hash: bool, start: u32, len: u32) -> Vec<AstNode> {
        let pool_len = self.rec_slots(hash).len();
        let end = ((start + len) as usize).min(pool_len);
        let items: Vec<AstNode> = (start as usize..end)
            .map(|i| self.node_at(hash, i as u32))
            .collect();
        items
    }

    /// `parent` now holds this registered container: the link moves to it
    /// and a second distinct parent marks the container forked.
    fn adopt_parent(&mut self, hash: bool, i: usize, parent: u32) -> (u32, u32) {
        let (first, last) = self.trusted_extremes(hash, i);
        let rec = &mut self.records_mut(hash)[i];
        if rec.parent != NO_SLOT && rec.parent != parent {
            rec.forked = true;
        }
        rec.parent = parent;
        (first, last)
    }

    /// The record's extreme leaf slots, re-derived by one descent when no
    /// walk confirmed them since the last forked write.
    fn trusted_extremes(&mut self, hash: bool, i: usize) -> (u32, u32) {
        if self.records(hash)[i].stamp != self.structure_clock {
            let node = self.record_node(hash, i);
            let (first, last) = self.descend_extremes(&node);
            let clock = self.structure_clock;
            let rec = &mut self.records_mut(hash)[i];
            rec.first = first;
            rec.last = last;
            rec.stamp = clock;
        }
        let rec = &self.records(hash)[i];
        (rec.first, rec.last)
    }

    fn record_node(&self, hash: bool, i: usize) -> AstNode {
        let rec = &self.records(hash)[i];
        container_node(hash, rec.start, rec.len)
    }

    /// The items' extreme leaf slots: item i sits at slot `base + i` (the
    /// hash pool's flag rides in `base`). A container item becomes the
    /// child of `self_slot`.
    fn extremes_over<'b>(
        &mut self,
        items: impl Iterator<Item = &'b AstNode>,
        base: u32,
        self_slot: u32,
        register: bool,
    ) -> (u32, u32) {
        let (mut first, mut last) = (NO_LEAF, NO_LEAF);
        for (i, item) in items.enumerate() {
            let slot = base + i as u32;
            let (f, l) = match item {
                AstNode::InputRef { .. } => (slot, slot),
                AstNode::Array { pool_index, length } => {
                    self.claim_container(false, *pool_index, *length, self_slot, register)
                }
                AstNode::Hash { pool_index, length } => {
                    self.claim_container(true, *pool_index, *length, self_slot, register)
                }
                _ => (NO_LEAF, NO_LEAF),
            };
            if f != NO_LEAF {
                if first == NO_LEAF {
                    first = f;
                }
                last = l;
            }
        }
        (first, last)
    }

    fn claim_container(
        &mut self,
        hash: bool,
        start: u32,
        len: u32,
        parent: u32,
        register: bool,
    ) -> (u32, u32) {
        if let Some(i) = self.record_index_at(hash, start) {
            if self.records(hash)[i].len != len {
                // A handle naming a slot another container holds (a tree
                // rolled back and its range reused): not this container.
                return self.descend_extremes(&container_node(hash, start, len));
            }
            return self.adopt_parent(hash, i, parent);
        }
        if register {
            return self.register_container(hash, start, len, parent);
        }
        // Stored before tracking began: measured, never registered.
        self.descend_extremes(&container_node(hash, start, len))
    }

    /// The node's extreme leaf slots: its own slot for a leaf, a
    /// registered container's record, one descent for anything else.
    fn measured_extremes(&mut self, node: &AstNode, slot: u32) -> (u32, u32) {
        match node {
            AstNode::InputRef { .. } => (slot, slot),
            AstNode::Array { pool_index, .. } => match self.record_index_at(false, *pool_index) {
                Some(i) => self.trusted_extremes(false, i),
                None => self.descend_extremes(node),
            },
            AstNode::Hash { pool_index, .. } => match self.record_index_at(true, *pool_index) {
                Some(i) => self.trusted_extremes(true, i),
                None => self.descend_extremes(node),
            },
            _ => (NO_LEAF, NO_LEAF),
        }
    }

    /// The subtree's extreme leaf slots by descent alone — the oracle the
    /// records are held against. `slot` is a leaf's own pool slot.
    fn leaf_slot_in(&self, node: &AstNode, slot: u32, last: bool) -> Option<u32> {
        let (hash, start, len) = match node {
            AstNode::InputRef { .. } => return Some(slot),
            AstNode::Array { pool_index, length } => (false, *pool_index, *length),
            AstNode::Hash { pool_index, length } => (true, *pool_index, *length),
            _ => return None,
        };
        let flag = if hash { Self::INDEX_HASH } else { 0 };
        (0..len as usize).find_map(|k| {
            let i = if last { len as usize - 1 - k } else { k };
            let child_slot = (start + i as u32) | flag;
            let child = self.node_at(hash, child_slot & !Self::INDEX_HASH);
            self.leaf_slot_in(&child, child_slot, last)
        })
    }

    fn descend_extremes(&self, node: &AstNode) -> (u32, u32) {
        (
            self.leaf_slot_in(node, NO_LEAF, false).unwrap_or(NO_LEAF),
            self.leaf_slot_in(node, NO_LEAF, true).unwrap_or(NO_LEAF),
        )
    }

    /// Register the container just pushed over `len` slots from `self_slot`
    /// (the hash pool's flag included): the slot table grows to the pool,
    /// the children take their parent, the record takes the extremes.
    fn track_container<'b>(
        &mut self,
        items: impl Iterator<Item = &'b AstNode>,
        base: u32,
        self_slot: u32,
        len: u32,
    ) {
        let hash = self_slot & Self::INDEX_HASH != 0;
        let start = self_slot & !Self::INDEX_HASH;
        let pool_len = if hash {
            self.hash_pool.len()
        } else {
            self.array_pool.len()
        };
        self.rec_slots_mut(hash).resize(pool_len, 0);
        let (first, last) = self.extremes_over(items, base, self_slot, false);
        let record = ContainerRecord {
            start,
            len,
            parent: NO_SLOT,
            first,
            last,
            epoch: self.container_epoch,
            stamp: self.structure_clock,
            forked: false,
        };
        self.records_mut(hash).push(record);
        let n = self.records(hash).len();
        self.rec_slots_mut(hash)[start as usize] = n as u32;
    }

    /// The list whose range holds `slot`, its record trusted against the
    /// tree as it stands, and the node leaving the slot with its extremes.
    fn slot_relink(&mut self, slot: u32) -> Option<SlotRelink> {
        if slot as usize >= self.array_rec.len() {
            return None;
        }
        let owner = self.array_rec[..=slot as usize]
            .iter()
            .rev()
            .find(|&&x| x != 0)
            .map(|&x| x as usize - 1)
            .filter(|&i| {
                let rec = &self.array_records[i];
                rec.start <= slot && slot < rec.start + rec.len
            });
        if let Some(i) = owner {
            self.trusted_extremes(false, i);
        }
        let old = self.node_at(false, slot);
        let from = self.measured_extremes(&old, slot);
        Some(SlotRelink { owner, old, from })
    }

    /// Complete an in-place slot write: the list's record and every
    /// ancestor's move the extreme the item bounded onto the new one,
    /// walking the parent links while an extreme changes. Past a forked
    /// container the other chain cannot be walked: the structure clock
    /// then retires every record's trust until re-derived.
    fn relink_slot(&mut self, link: SlotRelink, slot: u32) {
        let SlotRelink {
            owner,
            old,
            mut from,
        } = link;
        let new = self.node_at(false, slot);
        let mut to = self.measured_extremes(&new, slot);
        // The container whose handle left the slot is nobody's child there;
        // the one arriving answers to the list.
        let owner_slot = owner.map(|i| self.records(false)[i].start);
        match (&old, &new) {
            (AstNode::Array { pool_index, .. }, _) => self.orphan(false, *pool_index),
            (AstNode::Hash { pool_index, .. }, _) => self.orphan(true, *pool_index),
            _ => {}
        }
        if let Some(owner_slot) = owner_slot {
            match &new {
                AstNode::Array { pool_index, .. } => {
                    if let Some(i) = self.record_index_at(false, *pool_index) {
                        self.adopt_parent(false, i, owner_slot);
                    }
                }
                AstNode::Hash { pool_index, .. } => {
                    if let Some(i) = self.record_index_at(true, *pool_index) {
                        self.adopt_parent(true, i, owner_slot | Self::INDEX_HASH);
                    }
                }
                _ => {}
            }
        }
        let Some(mut i) = owner else { return };
        let mut hash = false;
        let mut touched: Vec<(bool, usize)> = Vec::new();
        let mut forked = false;
        loop {
            let rec = self.records(hash)[i];
            let (mut first, mut last) = (rec.first, rec.last);
            // The child bounded this extreme: the new node's extreme takes
            // over. A leafless child that gained one, or one that lost its
            // last, leaves the neighbour question to a descent.
            let mut remeasure = false;
            if from.0 != NO_LEAF {
                if rec.first == from.0 {
                    if to.0 == NO_LEAF {
                        remeasure = true;
                    } else {
                        first = to.0;
                    }
                }
            } else if to.0 != NO_LEAF {
                remeasure = true;
            }
            if from.1 != NO_LEAF {
                if rec.last == from.1 {
                    if to.1 == NO_LEAF {
                        remeasure = true;
                    } else {
                        last = to.1;
                    }
                }
            } else if to.1 != NO_LEAF {
                remeasure = true;
            }
            if remeasure {
                let node = self.record_node(hash, i);
                (first, last) = self.descend_extremes(&node);
            }
            if first == rec.first && last == rec.last {
                break;
            }
            forked |= rec.forked;
            {
                let r = &mut self.records_mut(hash)[i];
                r.first = first;
                r.last = last;
            }
            touched.push((hash, i));
            if rec.parent == NO_SLOT {
                break;
            }
            let (ph, ps) = (
                rec.parent & Self::INDEX_HASH != 0,
                rec.parent & !Self::INDEX_HASH,
            );
            let Some(pi) = self.record_index_at(ph, ps) else {
                break;
            };
            from = (rec.first, rec.last);
            to = (first, last);
            hash = ph;
            i = pi;
        }
        if forked {
            self.structure_clock = self.structure_clock.wrapping_add(1);
        }
        for (h, i) in touched {
            self.records_mut(h)[i].stamp = self.structure_clock;
        }
    }

    fn orphan(&mut self, hash: bool, start: u32) {
        if let Some(i) = self.record_index_at(hash, start) {
            self.records_mut(hash)[i].parent = NO_SLOT;
        }
    }

    /// The array block directly holding the leaf at `slot`:
    /// `(block start, block len, position inside the block)`. None when
    /// the arena is not container-tracked, the slot is not in the array
    /// pool, or no recorded block covers it.
    pub(crate) fn array_block_of_leaf(&self, slot: u32) -> Option<(u32, u32, u32)> {
        if !self.containers_tracked || slot & Self::INDEX_HASH != 0 {
            return None;
        }
        let last = (slot as usize).min(self.array_rec.len().checked_sub(1)?);
        let pos = self.array_rec[..=last].iter().rposition(|&x| x != 0)?;
        let rec = *self.array_records.get((self.array_rec[pos] as usize) - 1)?;
        (rec.start <= slot && slot < rec.start + rec.len).then_some((
            rec.start,
            rec.len,
            slot - rec.start,
        ))
    }

    /// The array-pool slot holding the handle of the array block at
    /// `block_start`: the block's handle occurs exactly once in an
    /// unshared, container-tracked array block. None when the block's
    /// parent is a hash block, the root, shared (forked), or the handle
    /// is absent or ambiguous.
    pub(crate) fn array_block_parent_slot(&self, block_start: u32) -> Option<u32> {
        if !self.containers_tracked {
            return None;
        }
        let ei = *self.rec_slots(false).get(block_start as usize)?;
        if ei == 0 {
            return None;
        }
        let rec = *self.array_records.get(ei as usize - 1)?;
        if rec.start != block_start || rec.forked {
            return None;
        }
        let parent = rec.parent;
        if parent == NO_SLOT || parent & Self::INDEX_HASH != 0 {
            return None;
        }
        let pi = *self.rec_slots(false).get(parent as usize)?;
        if pi == 0 {
            return None;
        }
        let prec = *self.array_records.get(pi as usize - 1)?;
        if prec.start != parent || prec.forked {
            return None;
        }
        let want = AstNode::Array {
            pool_index: block_start,
            length: rec.len,
        };
        let start = prec.start as usize;
        let end = start.checked_add(prec.len as usize)?;
        if end > self.array_pool.len() {
            return None;
        }
        let mut found = None;
        for i in start..end {
            if self.array_pool.get(i) == want {
                if found.is_some() {
                    return None;
                }
                found = Some(i as u32);
            }
        }
        found
    }

    /// The nodes of an array block (bounds-checked): its tag, when tagged,
    /// is the first entry.
    pub(crate) fn array_block_nodes(&self, start: u32, len: u32) -> Option<Vec<AstNode>> {
        let s = start as usize;
        let e = s.checked_add(len as usize)?;
        (e <= self.array_pool.len()).then(|| {
            (s..e)
                .map(|i| self.resolve_node(&self.array_pool.get(i)))
                .collect()
        })
    }

    /// The container's record for the specs: (parent slot, first and last
    /// leaf slot, epoch, forked).
    #[cfg(test)]
    pub(crate) fn container_record_of(&self, node: &AstNode) -> Option<(u32, u32, u32, u32, bool)> {
        let (hash, start) = match node {
            AstNode::Array { pool_index, .. } => (false, *pool_index),
            AstNode::Hash { pool_index, .. } => (true, *pool_index),
            _ => return None,
        };
        let rec = &self.records(hash)[self.record_index_at(hash, start)?];
        Some((rec.parent, rec.first, rec.last, rec.epoch, rec.forked))
    }

    #[cfg(test)]
    pub(crate) fn arena_epoch(&self) -> u32 {
        self.container_epoch
    }

    #[cfg(test)]
    pub(crate) fn structure_clock(&self) -> u32 {
        self.structure_clock
    }

    #[cfg(test)]
    pub(crate) fn record_table_bytes(&self) -> usize {
        (self.array_rec.capacity() + self.hash_rec.capacity()) * mem::size_of::<u32>()
            + (self.array_records.capacity() + self.hash_records.capacity())
                * mem::size_of::<ContainerRecord>()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_intern_string() {
        let mut arena = AstArena::new();

        let node1 = arena.intern_string("hello");
        let node2 = arena.intern_string("hello");
        let node3 = arena.intern_string("hi");

        // Same string should return same pool index
        match (&node1, &node2) {
            (AstNode::StringRef { pool_index: i1 }, AstNode::StringRef { pool_index: i2 }) => {
                assert_eq!(i1, i2, "same string should have same pool index");
            }
            _ => panic!("Expected StringRef nodes"),
        }

        // Different string should have different pool index
        match (&node1, &node3) {
            (
                AstNode::StringRef { pool_index: i1, .. },
                AstNode::StringRef { pool_index: i2, .. },
            ) => {
                assert_ne!(
                    i1, i2,
                    "different strings should have different pool indices"
                );
            }
            _ => panic!("Expected StringRef nodes"),
        }
    }

    /// The fast path's patch rewrites one leaf's length in either pool
    /// and leaves the leaf index exact (it carries offsets, and the
    /// start did not move).
    #[test]
    fn set_leaf_length_rewrites_a_leaf_in_either_pool() {
        let mut arena = AstArena::new();
        let leaf_a = arena.input_ref(10, 1);
        let leaf_b = arena.input_ref(20, 1);
        let (start, len) = arena.store_tagged_array(":t", &[leaf_a, leaf_b.clone(), AstNode::Nil]);
        let slot_a = start + 1;
        let (hash_start, _) = arena.store_hash(&[(":k", leaf_b)]);
        let slot_h = hash_start | AstArena::INDEX_HASH;
        assert!(arena.set_leaf_length(slot_a, 7));
        assert!(arena.set_leaf_length(slot_h, 5));
        assert_eq!(arena.leaf_offset(slot_a), Some(10));
        assert_eq!(arena.leaf_offset(slot_h), Some(20));
        let items = arena.get_array(start as usize, len as usize);
        assert!(matches!(
            items[1],
            AstNode::InputRef {
                offset: 10,
                length: 7
            }
        ));
        assert_eq!(
            arena.leaf_offset(start + 3),
            None,
            "the Nil slot holds no leaf"
        );
        // A later span shift moves the rewritten leaf by its offset.
        arena.shift_input_refs(10, 2);
        assert_eq!(arena.leaf_offset(slot_a), Some(12));
    }

    /// The splice's in-place spine patch overwrites one slot; the leaf
    /// index must follow it exactly or the next span shift moves the
    /// wrong leaf (a stale entry shifts nothing, a revived one twice).
    #[test]
    fn set_array_slot_keeps_the_leaf_index_exact() {
        let mut arena = AstArena::new();
        let leaf_a = arena.input_ref(10, 1);
        let leaf_b = arena.input_ref(20, 1);
        let (start, len) = arena.store_tagged_array(":t", &[leaf_a, leaf_b, AstNode::Nil]);
        let items = len as usize;
        let slot_a = start as usize + 1;
        let slot_b = start as usize + 2;
        assert_eq!(arena.input_ref_index_len(), 2);

        // A leaf that changes hands keeps its entry, at the new offset.
        arena.set_array_slot(slot_a, arena.input_ref(30, 1));
        // A leaf that becomes a container leaves the index.
        let container = AstNode::Array {
            pool_index: start,
            length: len,
        };
        arena.set_array_slot(slot_b, container.clone());
        assert_eq!(arena.input_ref_index_len(), 1);
        arena.shift_input_refs(5, 3);
        let items_now = arena.get_array(start as usize, items);
        assert!(
            matches!(items_now[1], AstNode::InputRef { offset: 33, .. }),
            "the changed leaf shifts: {:?}",
            items_now[1]
        );
        assert!(matches!(items_now[2], AstNode::Array { .. }));

        // A container that becomes a leaf enters the index.
        arena.set_array_slot(slot_b, arena.input_ref(40, 1));
        assert_eq!(arena.input_ref_index_len(), 2);
        arena.shift_input_refs(35, 1);
        let items_now = arena.get_array(start as usize, items);
        assert!(
            matches!(items_now[1], AstNode::InputRef { offset: 33, .. }),
            "below the edit: untouched"
        );
        assert!(
            matches!(items_now[2], AstNode::InputRef { offset: 41, .. }),
            "the new leaf shifts: {:?}",
            items_now[2]
        );
        assert_eq!(arena.input_ref_index_len(), 2);
    }

    #[test]
    fn patch_input_rewrites_the_edit_span_in_place() {
        let mut arena = AstArena::new();
        arena.update_input("abcdef");
        assert!(arena.patch_input(2, 2, 1, "abXcdef"));
        assert_eq!(arena.get_input(), "abXcdef");
        assert!(arena.patch_input(2, 3, 0, "abYcdef"));
        assert_eq!(arena.get_input(), "abYcdef");
        assert!(arena.patch_input(2, 3, -1, "abcdef"));
        assert_eq!(arena.get_input(), "abcdef");
        assert!(
            !arena.patch_input(0, 5, 0, "other"),
            "a length mismatch refuses"
        );
        assert_eq!(
            arena.get_input(),
            "abcdef",
            "a refused patch writes nothing"
        );
        arena.update_input("aé");
        assert_eq!(arena.get_input(), "aé");
        assert!(
            !arena.patch_input(1, 2, 0, "aé"),
            "a span splitting a multi-byte char refuses"
        );
        assert_eq!(arena.get_input(), "aé");
    }

    #[test]
    fn the_sorted_index_shift_equals_the_full_scan_and_demotes_on_inversion() {
        let mut arena = AstArena::new();
        let leaves: Vec<AstNode> = [5u32, 10, 20, 30, 40]
            .iter()
            .map(|&o| arena.input_ref(o as usize, 1))
            .collect();
        let (start, len) = arena.store_array(&leaves);
        arena.prime_leaf_pos();
        assert_eq!(arena.ref_index_sorted, 5);
        let offsets = |a: &AstArena| -> Vec<u32> {
            a.get_array(start as usize, len as usize)
                .iter()
                .map(|n| match n {
                    AstNode::InputRef { offset, .. } => *offset,
                    other => panic!("not a leaf: {other:?}"),
                })
                .collect()
        };
        arena.shift_input_refs(20, 3);
        assert_eq!(offsets(&arena), vec![5, 10, 23, 33, 43]);
        assert_eq!(
            arena.ref_index_sorted, 5,
            "a monotone suffix shift keeps the order"
        );
        // A deletion at 10 by 6 moves the leaf at 10 to 4, below the
        // untouched prefix leaf at 5: the composed offsets read right
        // away, and the order claim drops when they are written.
        arena.shift_input_refs(10, -6);
        assert_eq!(offsets(&arena), vec![5, 4, 17, 27, 37]);
        arena.materialize_shifts();
        assert_eq!(arena.ref_index_sorted, 0);
        // The full-scan fallback shifts every entry exactly once.
        arena.shift_input_refs(17, 2);
        assert_eq!(offsets(&arena), vec![5, 4, 19, 29, 39]);
        arena.materialize_shifts();
        assert_eq!(offsets(&arena), vec![5, 4, 19, 29, 39]);
    }

    /// The pending form of the same shifts: what a keystroke step now
    /// pays, and what every reader still sees.
    #[test]
    fn a_pending_shift_reads_absolute_and_leaves_the_pools_alone() {
        let mut arena = AstArena::new();
        let leaves: Vec<AstNode> = [5u32, 10, 20, 30, 40]
            .iter()
            .map(|&o| arena.input_ref(o as usize, 1))
            .collect();
        let (start, len) = arena.store_array(&leaves);
        arena.prime_leaf_pos();
        arena.shift_input_refs(20, 3);
        assert_eq!(arena.pending_shift_count(), 1, "the shift is a push");
        let raw = arena.array_item(start as usize, 2).clone();
        assert!(
            matches!(raw, AstNode::InputRef { offset: 20, .. }),
            "the pool node still holds the pre-shift offset: {raw:?}"
        );
        assert!(
            matches!(
                arena.array_item_at(start as usize, 2),
                AstNode::InputRef { offset: 23, .. }
            ),
            "the resolving accessor reads the current offset"
        );
        assert_eq!(
            arena.leaf_offset(start + 2),
            Some(23),
            "the fast path's slot probe resolves too"
        );
        let items = arena.get_array(start as usize, len as usize);
        let offsets: Vec<u32> = items
            .iter()
            .map(|n| match n {
                AstNode::InputRef { offset, .. } => *offset,
                other => panic!("not a leaf: {other:?}"),
            })
            .collect();
        assert_eq!(offsets, vec![5, 10, 23, 33, 43]);
        arena.materialize_shifts();
        assert_eq!(arena.pending_shift_count(), 0);
        assert_eq!(
            arena.array_item_at(start as usize, 2),
            AstNode::InputRef {
                offset: 23,
                length: 1
            }
        );
    }

    /// The composed pending shifts equal the eager one-at-a-time shifts,
    /// including a deletion that inverts the order and a shift at the
    /// very start.
    #[test]
    fn composed_pending_shifts_equal_the_sequential_pass() {
        let edits: [(u32, i64); 6] = [(20, 3), (10, -6), (0, 2), (35, -4), (12, 5), (9, -1)];
        let build = || {
            let mut arena = AstArena::new();
            let leaves: Vec<AstNode> = [0u32, 5, 9, 12, 20, 33, 41, 60]
                .iter()
                .map(|&o| arena.input_ref(o as usize, 1))
                .collect();
            let (start, len) = arena.store_array(&leaves);
            arena.prime_leaf_pos();
            (arena, start, len)
        };
        let read = |a: &AstArena, start: u32, len: u32| -> Vec<u32> {
            a.get_array(start as usize, len as usize)
                .iter()
                .map(|n| match n {
                    AstNode::InputRef { offset, .. } => *offset,
                    other => panic!("not a leaf: {other:?}"),
                })
                .collect()
        };
        // The eager arm: every shift written before the next.
        let (mut eager, s1, l1) = build();
        for (cutoff, delta) in edits {
            eager.shift_input_refs(cutoff, delta);
            eager.materialize_shifts();
        }
        // The pending arm: the same edits pushed, read before any pass.
        let (mut lazy, s2, l2) = build();
        for (cutoff, delta) in edits {
            lazy.shift_input_refs(cutoff, delta);
        }
        assert_eq!(read(&lazy, s2, l2), read(&eager, s1, l1));
        lazy.materialize_shifts();
        assert_eq!(read(&lazy, s2, l2), read(&eager, s1, l1));
        assert_eq!(lazy.pending_shift_count(), 0);
    }

    /// A node from outside the pools carries a current offset: the store
    /// maps it back into the pools' stale frame when the offset has a
    /// pre-image there (the pending shifts stay deferred), and writes
    /// the shifts first only when it does not (an inserted leaf's offset
    /// lies inside the inserted text). Either way the two frames never
    /// meet and the shift moves a later leaf once, not twice.
    #[test]
    fn a_store_of_a_fresh_leaf_keeps_invertible_shifts_deferred() {
        let mut arena = AstArena::new();
        let leaves: Vec<AstNode> = [5u32, 10, 20]
            .iter()
            .map(|&o| arena.input_ref(o as usize, 1))
            .collect();
        let (start, len) = arena.store_array(&leaves);
        arena.prime_leaf_pos();
        arena.shift_input_refs(10, 4);
        // 11 sits inside the inserted gap [10, 14): no stale pre-image.
        let (start2, _len2) = arena.store_array(&[arena.input_ref(11, 1)]);
        assert_eq!(arena.pending_shift_count(), 0, "the gap ran the pass");
        assert_eq!(
            arena.array_item_at(start2 as usize, 0),
            AstNode::InputRef {
                offset: 11,
                length: 1
            },
            "the inserted leaf keeps its own offset"
        );
        let offsets: Vec<u32> = arena
            .get_array(start as usize, len as usize)
            .iter()
            .map(|n| match n {
                AstNode::InputRef { offset, .. } => *offset,
                other => panic!("not a leaf: {other:?}"),
            })
            .collect();
        assert_eq!(offsets, vec![5, 14, 24]);
        // An offset past the shift inverts (x - delta >= cutoff): the
        // store writes it in the stale frame and the shift stays pending.
        arena.shift_input_refs(14, 1);
        arena.set_array_slot(start as usize + 1, arena.input_ref(15, 2));
        assert_eq!(
            arena.pending_shift_count(),
            1,
            "an invertible leaf stays deferred"
        );
        assert_eq!(
            arena.array_item_at(start as usize, 1),
            AstNode::InputRef {
                offset: 15,
                length: 2
            }
        );
        assert_eq!(
            arena.array_item_at(start as usize, 2),
            AstNode::InputRef {
                offset: 25,
                length: 1
            },
            "the leaf above the edit moved once, not twice"
        );
        // The materializing pass lands the same offsets.
        arena.materialize_shifts();
        assert_eq!(arena.pending_shift_count(), 0);
        assert_eq!(
            arena.array_item_at(start as usize, 1),
            AstNode::InputRef {
                offset: 15,
                length: 2
            }
        );
        assert_eq!(
            arena.array_item_at(start as usize, 2),
            AstNode::InputRef {
                offset: 25,
                length: 1
            }
        );
    }

    /// The budget: the pass runs on the shift that fills the list, and a
    /// compaction or a reset leaves no shift behind.
    #[test]
    fn the_pending_list_is_bounded_and_the_boundaries_clear_it() {
        let mut arena = AstArena::new();
        let leaves: Vec<AstNode> = [5u32, 10, 20]
            .iter()
            .map(|&o| arena.input_ref(o as usize, 1))
            .collect();
        let (start, len) = arena.store_array(&leaves);
        arena.prime_leaf_pos();
        for i in 0..AstArena::PENDING_SHIFTS_MAX - 1 {
            arena.shift_input_refs(10, 1);
            assert_eq!(arena.pending_shift_count(), i + 1);
        }
        arena.shift_input_refs(10, 1);
        assert_eq!(
            arena.pending_shift_count(),
            0,
            "the shift that fills the budget ran the pass"
        );
        let offsets: Vec<u32> = arena
            .get_array(start as usize, len as usize)
            .iter()
            .map(|n| match n {
                AstNode::InputRef { offset, .. } => *offset,
                other => panic!("not a leaf: {other:?}"),
            })
            .collect();
        assert_eq!(offsets, vec![5, 18, 28]);
        // A compaction while shifts pend keeps the resolved offsets.
        arena.shift_input_refs(18, 2);
        let mut root = AstNode::Array {
            pool_index: start,
            length: len,
        };
        let remap = arena
            .compact(std::slice::from_mut(&mut root))
            .expect("compacts");
        assert_eq!(arena.pending_shift_count(), 0);
        assert_eq!(remap.array[start as usize], start, "one run stays put");
        let AstNode::Array { pool_index, length } = root else {
            panic!("the root stays an array");
        };
        let offsets: Vec<u32> = arena
            .get_array(pool_index as usize, length as usize)
            .iter()
            .map(|n| match n {
                AstNode::InputRef { offset, .. } => *offset,
                other => panic!("not a leaf: {other:?}"),
            })
            .collect();
        assert_eq!(offsets, vec![5, 20, 30]);
        // A reset drops the list with the pools.
        arena.shift_input_refs(20, 1);
        arena.reset();
        assert_eq!(arena.pending_shift_count(), 0);
    }

    /// The materialization's delta table IS the ordered per-leaf
    /// resolution, for every offset and every edit list — and a list
    /// that would clamp in the middle asks for the per-leaf form.
    #[test]
    fn the_composed_delta_table_equals_the_ordered_resolution() {
        let sequential = |pending: &[(u32, i64)], mut o: i64| -> u32 {
            for &(cutoff, delta) in pending {
                if o >= cutoff as i64 {
                    o = (o + delta).max(0);
                }
            }
            o as u32
        };
        // Deterministic pseudo-random edit lists (an LCG: no dependency
        // for one test), each checked against the ordered resolution at
        // every offset a document of 200 bytes could hold.
        let mut seed = 0x2545_F491_4F6C_DD1Du64;
        let mut next = move || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            (seed >> 33) as u32
        };
        for case in 0..200u32 {
            let n = 1 + (next() % 6) as usize;
            let pending: Vec<(u32, i64)> = (0..n)
                .map(|_| {
                    let cutoff = next() % 200;
                    let delta = (next() % 60) as i64 - 30;
                    (cutoff, delta)
                })
                .collect();
            match composed_shift_pieces(&pending) {
                Some(pieces) => {
                    assert!(
                        pieces.iter().any(|&(lo, shift)| lo as i64 + shift >= 0),
                        "case {case}: a negative image refuses the table"
                    );
                    for o in 0..200u32 {
                        let i = pieces.partition_point(|p| p.0 <= o).saturating_sub(1);
                        assert_eq!(
                            (o as i64 + pieces[i].1) as u32,
                            sequential(&pending, o as i64),
                            "case {case} offset {o} pending {pending:?} pieces {pieces:?}"
                        );
                    }
                }
                None => {
                    // The refusal is allowed only where the ordered form
                    // really does clamp inside the list.
                    let clamps = (0..200u32).any(|o| {
                        let mut x = o as i64;
                        pending.iter().any(|&(cutoff, delta)| {
                            if x >= cutoff as i64 {
                                x += delta;
                                if x < 0 {
                                    return true;
                                }
                            }
                            false
                        })
                    });
                    assert!(
                        clamps,
                        "case {case} refused a list that never clamps: {pending:?}"
                    );
                }
            }
        }
        // The one case the table must refuse: a deletion reaching past
        // the document's start, then a shift on top of the clamp.
        assert!(composed_shift_pieces(&[(0, -50), (10, 5)]).is_none());
        assert!(composed_shift_pieces(&[(100, -20), (150, 3)]).is_some());
    }

    /// A hash pool leaf resolves through the same accessors, and a
    /// rollback keeps the shifts the surviving leaves still need.
    #[test]
    fn hash_leaves_resolve_and_a_rollback_keeps_the_pending_shifts() {
        let mut arena = AstArena::new();
        let (h, hlen) = arena.store_hash(&[("k", arena.input_ref(30, 2))]);
        arena.shift_input_refs(20, -5);
        let (key, value) = arena.hash_item_at(h as usize, 0);
        assert_eq!(key, "k");
        assert_eq!(
            value,
            AstNode::InputRef {
                offset: 25,
                length: 2
            }
        );
        let values: Vec<AstNode> = arena.hash_values_at(h as usize, hlen as usize).collect();
        assert_eq!(
            values,
            vec![AstNode::InputRef {
                offset: 25,
                length: 2
            }]
        );
        let items = arena.get_hash_items(h as usize, hlen as usize);
        assert_eq!(
            items[0].1,
            AstNode::InputRef {
                offset: 25,
                length: 2
            }
        );
        let cp = arena.checkpoint();
        arena.shift_input_refs(20, 3);
        arena.rollback(cp);
        assert_eq!(
            arena.pending_shift_count(),
            2,
            "the survivors still need it"
        );
        assert_eq!(
            arena.hash_item_at(h as usize, 0).1,
            AstNode::InputRef {
                offset: 28,
                length: 2
            }
        );
    }

    #[test]
    fn test_input_ref() {
        let arena = AstArena::new();
        let node = arena.input_ref(10, 5);

        match node {
            AstNode::InputRef { offset, length } => {
                assert_eq!(offset, 10);
                assert_eq!(length, 5);
            }
            _ => panic!("Expected InputRef node"),
        }
    }

    #[test]
    fn test_array() {
        let mut arena = AstArena::new();

        let items = vec![
            arena.intern_string("a"),
            arena.intern_string("b"),
            arena.intern_string("c"),
        ];

        let (start, len) = arena.store_array(&items);

        assert_eq!(start, 0);
        assert_eq!(len, 3);

        let retrieved = arena.get_array(start as usize, len as usize);
        assert_eq!(retrieved.len(), 3);
    }

    #[test]
    fn test_reset() {
        let mut arena = AstArena::new();

        // Add something to array_pool (which is cleared by reset)
        let items = vec![arena.intern_string("a"), arena.intern_string("b")];
        arena.store_array(&items);

        assert!(!arena.is_empty());

        arena.reset();
        assert!(arena.is_empty());
    }

    #[test]
    fn test_reset_with_options_preserve_strings() {
        let mut arena = AstArena::new();

        // Intern some strings
        let node1 = arena.intern_string("hello");
        let node2 = arena.intern_string("world");

        // Add to array pool
        let items = vec![arena.intern_string("a"), arena.intern_string("b")];
        arena.store_array(&items);

        // Reset without clearing strings
        arena.reset_with_options(false);

        // Array/hash pools should be empty
        assert!(arena.is_empty());

        // Strings should still be interned
        let node1_again = arena.intern_string("hello");
        let node2_again = arena.intern_string("world");

        // Should return same StringRef (strings were preserved)
        match (node1, node1_again) {
            (AstNode::StringRef { pool_index: i1 }, AstNode::StringRef { pool_index: i2 }) => {
                assert_eq!(
                    i1, i2,
                    "String 'hello' should have same pool index after reset"
                );
            }
            _ => panic!("Expected StringRef nodes"),
        }
        match (node2, node2_again) {
            (AstNode::StringRef { pool_index: i1 }, AstNode::StringRef { pool_index: i2 }) => {
                assert_eq!(
                    i1, i2,
                    "String 'world' should have same pool index after reset"
                );
            }
            _ => panic!("Expected StringRef nodes"),
        }
    }

    #[test]
    fn test_reset_with_options_clear_strings() {
        let mut arena = AstArena::new();

        // Intern some strings
        let node1 = arena.intern_string("hello");
        let node2 = arena.intern_string("world");

        // Reset with clearing strings
        arena.reset_with_options(true);

        // Everything should be empty
        assert!(arena.is_empty());

        // Interning same strings should create NEW entries
        let node1_again = arena.intern_string("hello");
        let node2_again = arena.intern_string("world");

        // Should return new StringRef nodes (strings were cleared and re-added)
        // Verify the new nodes are StringRef
        match (&node1_again, &node2_again) {
            (AstNode::StringRef { .. }, AstNode::StringRef { .. }) => {}
            _ => panic!("Expected StringRef nodes from intern_string"),
        }
        // Old and new StringRef values differ since pool was cleared
        match (&node1, &node1_again) {
            (
                AstNode::StringRef { pool_index: i1, .. },
                AstNode::StringRef {
                    pool_index: i1_new, ..
                },
            ) => {
                // After clear and re-add, intern_string still returns StringRef (pool index 0)
                assert_eq!(*i1, 0, "original 'hello' should have pool index 0");
                assert_eq!(*i1_new, 0, "re-interned 'hello' should have pool index 0");
            }
            _ => panic!("Expected StringRef nodes"),
        }
        match (&node2, &node2_again) {
            (
                AstNode::StringRef { pool_index: i2, .. },
                AstNode::StringRef {
                    pool_index: i2_new, ..
                },
            ) => {
                assert_eq!(*i2, 1, "original 'world' should have pool index 1");
                assert_eq!(*i2_new, 1, "re-interned 'world' should have pool index 1");
            }
            _ => panic!("Expected StringRef nodes"),
        }
    }

    #[test]
    fn test_clear_strings() {
        let mut arena = AstArena::new();

        // Intern some strings
        arena.intern_string("hello");
        arena.intern_string("world");
        arena.memory_usage();

        // Clear only strings
        arena.clear_strings();

        // Memory usage should be lower (though capacity is retained)
        // The string_data, string_pool, and string_hash are cleared
        // Let's verify by interning again - should start fresh
        let node = arena.intern_string("test");
        match node {
            AstNode::StringRef { pool_index } => {
                assert_eq!(
                    pool_index, 0,
                    "First string after clear_strings should be at pool index 0"
                );
            }
            _ => panic!("Expected StringRef node"),
        }
    }

    #[test]
    fn test_memory_usage() {
        let arena = AstArena::new();
        let usage = arena.memory_usage();
        assert!(usage > 0);
    }

    /// The records' oracle: a container's leaf span by descent alone.
    fn span_by_descent(arena: &AstArena, node: &AstNode) -> Option<(u32, u32)> {
        fn leaf(arena: &AstArena, node: &AstNode, last: bool) -> Option<(u32, u32)> {
            match node {
                AstNode::InputRef { offset, length } => Some((*offset, *length)),
                AstNode::Array { pool_index, length } => {
                    let mut items = arena.array_iter_at(*pool_index as usize, *length as usize);
                    if last {
                        items.rev().find_map(|c| leaf(arena, &c, last))
                    } else {
                        items.find_map(|c| leaf(arena, &c, last))
                    }
                }
                AstNode::Hash { pool_index, length } => {
                    let mut items = arena.hash_values_at(*pool_index as usize, *length as usize);
                    if last {
                        items.rev().find_map(|c| leaf(arena, &c, last))
                    } else {
                        items.find_map(|c| leaf(arena, &c, last))
                    }
                }
                _ => None,
            }
        }
        let (first_off, _) = leaf(arena, node, false)?;
        let last = leaf(arena, node, true)?;
        Some((first_off, last.0 + last.1))
    }

    /// The tree's containers in pre-order, each with the slot of the
    /// container holding it.
    fn containers_of(
        arena: &AstArena,
        node: &AstNode,
        parent: Option<u32>,
        out: &mut Vec<(AstNode, Option<u32>)>,
    ) {
        let slot = match node {
            AstNode::Array { pool_index, .. } => Some(*pool_index),
            AstNode::Hash { pool_index, .. } => Some(*pool_index | AstArena::INDEX_HASH),
            _ => None,
        };
        if let Some(slot) = slot {
            out.push((node.clone(), parent));
            match node {
                AstNode::Array { pool_index, length } => {
                    for child in arena.array_iter_at(*pool_index as usize, *length as usize) {
                        containers_of(arena, &child, Some(slot), out);
                    }
                }
                AstNode::Hash { pool_index, length } => {
                    for child in arena.hash_values_at(*pool_index as usize, *length as usize) {
                        containers_of(arena, &child, Some(slot), out);
                    }
                }
                _ => {}
            }
        }
    }

    /// Every container of the tree answers from its record, and the
    /// answer is the descent's.
    fn assert_spans_exact(arena: &mut AstArena, root: &AstNode) -> usize {
        let mut nodes = Vec::new();
        containers_of(arena, root, None, &mut nodes);
        for (node, _) in &nodes {
            let span = arena.container_span(node);
            let descended = span_by_descent(arena, node);
            match span {
                ContainerSpan::Span(lo, hi) => {
                    assert_eq!(Some((lo, hi)), descended, "the record of {node:?}")
                }
                ContainerSpan::Leafless => {
                    assert_eq!(None, descended, "the record of {node:?}")
                }
                ContainerSpan::Unknown => panic!("no record answers for {node:?}"),
            }
        }
        nodes.len()
    }

    /// The law the record rests on: the spans are the descent's, and the
    /// parent link names the container holding it in the tree.
    fn assert_records_exact(arena: &mut AstArena, root: &AstNode) -> usize {
        let count = assert_spans_exact(arena, root);
        let mut nodes = Vec::new();
        containers_of(arena, root, None, &mut nodes);
        for (node, parent) in &nodes {
            let (rec_parent, ..) = arena.container_record_of(node).expect("a record");
            assert_eq!(
                rec_parent,
                parent.unwrap_or(NO_SLOT),
                "the parent link of {node:?} must be the tree's"
            );
        }
        count
    }

    /// The tree the record tests share, bottom-up:
    /// `{doc: [:sequence A H B]}` with `A = [:repetition 10..12 12..15 nil]`,
    /// `H = {k: 19..23}`, `B = [:repetition 24..25 C]`,
    /// `C = [:sequence 28..33]`.
    fn record_tree(arena: &mut AstArena) -> (AstNode, AstNode, AstNode) {
        let (a, al) = arena.store_tagged_array(
            ":repetition",
            &[arena.input_ref(10, 2), arena.input_ref(12, 3), AstNode::Nil],
        );
        let (h, hl) = arena.store_hash(&[("k", arena.input_ref(19, 4))]);
        let (c, cl) = arena.store_tagged_array(":sequence", &[arena.input_ref(28, 5)]);
        let (b, bl) = arena.store_tagged_array(
            ":repetition",
            &[
                arena.input_ref(24, 1),
                AstNode::Array {
                    pool_index: c,
                    length: cl,
                },
            ],
        );
        let (s, sl) = arena.store_tagged_array(
            ":sequence",
            &[
                AstNode::Array {
                    pool_index: a,
                    length: al,
                },
                AstNode::Hash {
                    pool_index: h,
                    length: hl,
                },
                AstNode::Array {
                    pool_index: b,
                    length: bl,
                },
            ],
        );
        let (r, rl) = arena.store_hash(&[(
            "doc",
            AstNode::Array {
                pool_index: s,
                length: sl,
            },
        )]);
        (
            AstNode::Hash {
                pool_index: r,
                length: rl,
            },
            AstNode::Array {
                pool_index: s,
                length: sl,
            },
            AstNode::Array {
                pool_index: b,
                length: bl,
            },
        )
    }

    fn array(arena: &AstArena, node: &AstNode, index: usize) -> AstNode {
        match node {
            AstNode::Array { pool_index, .. } => arena.array_item_at(*pool_index as usize, index),
            _ => panic!("an array"),
        }
    }

    /// A plain parse allocates nothing for the records and answers
    /// `Unknown`: the store path pays its one branch and no more.
    #[test]
    fn plain_stores_allocate_no_records() {
        let mut arena = AstArena::new();
        let (root, ..) = record_tree(&mut arena);
        for _ in 0..64 {
            let _ = arena.store_tagged_array(":sequence", &[arena.input_ref(0, 1)]);
            let _ = arena.store_hash(&[("k", arena.input_ref(1, 1))]);
        }
        assert!(!arena.containers_tracked());
        assert_eq!(arena.record_table_bytes(), 0);
        assert_eq!(arena.container_span(&root), ContainerSpan::Unknown);
    }

    /// Span, parent and epoch across the store, a leaf length written in
    /// place, the span shift, the in-place slot patch, a rollback, a
    /// compaction and a reset.
    #[test]
    fn records_hold_across_every_arena_mutation() {
        let mut arena = AstArena::new();
        let (root, seq, list) = record_tree(&mut arena);
        let slot_c = match array(&arena, &list, 2) {
            AstNode::Array { pool_index, .. } => pool_index as usize + 1,
            _ => panic!("an array"),
        };
        arena.track_containers(std::slice::from_ref(&root));
        assert!(arena.containers_tracked());
        assert_eq!(assert_records_exact(&mut arena, &root), 6);
        let epoch = arena.arena_epoch();
        assert_eq!(arena.container_span(&root), ContainerSpan::Span(10, 33));
        assert_eq!(arena.container_span(&seq), ContainerSpan::Span(10, 33));
        assert_eq!(
            arena.container_span(&array(&arena, &seq, 3)),
            ContainerSpan::Span(24, 33)
        );
        assert_eq!(
            arena.container_record_of(&root),
            Some((NO_SLOT, 1, 5, epoch, false))
        );
        let seq_start = match seq {
            AstNode::Array { pool_index, .. } => pool_index,
            _ => unreachable!(),
        };
        for i in 1..4 {
            let (parent, ..) = arena.container_record_of(&array(&arena, &seq, i)).unwrap();
            assert_eq!(parent, seq_start, "each item answers to the sequence");
        }

        // One leaf length written in place: the records name slots.
        assert!(arena.set_leaf_length(slot_c as u32, 7));
        assert_eq!(
            arena.container_span(&array(&arena, &seq, 3)),
            ContainerSpan::Span(24, 35)
        );
        assert_eq!(arena.container_span(&root), ContainerSpan::Span(10, 35));

        // The span shift: a container wholly at or after the cutoff moves,
        // one straddling it grows at the end, one below stays.
        arena.shift_input_refs(20, 3);
        assert_eq!(
            arena.container_span(&array(&arena, &seq, 1)),
            ContainerSpan::Span(10, 15)
        );
        assert_eq!(
            arena.container_span(&array(&arena, &seq, 2)),
            ContainerSpan::Span(19, 23)
        );
        assert_eq!(
            arena.container_span(&array(&arena, &seq, 3)),
            ContainerSpan::Span(27, 38)
        );
        assert_eq!(assert_records_exact(&mut arena, &root), 6);

        // The in-place patch, first item: a container with earlier leaves
        // takes the slot and the ancestors' leftmost leaf moves with it.
        let (fresh, fresh_len) =
            arena.store_tagged_array(":sequence", &[arena.input_ref(5, 2), arena.input_ref(7, 1)]);
        let first = seq_start as usize + 1;
        arena.set_array_slot(
            first,
            AstNode::Array {
                pool_index: fresh,
                length: fresh_len,
            },
        );
        assert_eq!(arena.container_span(&seq), ContainerSpan::Span(5, 38));
        assert_eq!(arena.container_span(&root), ContainerSpan::Span(5, 38));
        assert_eq!(
            arena.structure_clock(),
            0,
            "an unshared write walks every chain"
        );
        assert_eq!(assert_records_exact(&mut arena, &root), 6);

        // The first item turns leafless: the leftmost leaf is the next
        // leaf-bearing sibling's.
        arena.set_array_slot(first, AstNode::Nil);
        assert_eq!(arena.container_span(&seq), ContainerSpan::Span(19, 38));
        assert_eq!(assert_records_exact(&mut arena, &root), 5);

        // A leaf where a container stood.
        arena.set_array_slot(first, arena.input_ref(40, 2));
        assert_eq!(arena.container_span(&seq), ContainerSpan::Span(40, 38));
        assert_eq!(arena.container_span(&root), ContainerSpan::Span(40, 38));
        assert_eq!(assert_records_exact(&mut arena, &root), 5);

        // Rollback: the container stored after the checkpoint leaves with
        // its slot range, and the slot's next container is a new node.
        let checkpoint = arena.checkpoint();
        let (dead, dead_len) = arena.store_tagged_array(":sequence", &[arena.input_ref(1, 1)]);
        let dead = AstNode::Array {
            pool_index: dead,
            length: dead_len,
        };
        arena.rollback(checkpoint);
        assert_eq!(arena.container_span(&dead), ContainerSpan::Unknown);
        assert_eq!(assert_records_exact(&mut arena, &root), 5);
        let (again, again_len) = arena.store_tagged_array(":sequence", &[arena.input_ref(1, 1)]);
        assert_eq!(
            arena
                .container_record_of(&AstNode::Array {
                    pool_index: again,
                    length: again_len
                })
                .map(|r| r.3),
            Some(epoch.wrapping_add(1)),
            "a reused slot is a new node: the rollback's epoch follows the priming's"
        );

        // Compaction: the records move with their containers, epochs kept.
        let _ = arena.store_tagged_array(":sequence", &[arena.input_ref(60, 1)]);
        let mut nodes = Vec::new();
        containers_of(&arena, &root, None, &mut nodes);
        let epochs: Vec<u32> = nodes
            .iter()
            .map(|(n, _)| arena.container_record_of(n).unwrap().3)
            .collect();
        let mut roots = [root.clone()];
        arena.compact(&mut roots).expect("a consistent tree");
        assert_eq!(assert_records_exact(&mut arena, &roots[0]), 5);
        let mut after = Vec::new();
        containers_of(&arena, &roots[0], None, &mut after);
        let after_epochs: Vec<u32> = after
            .iter()
            .map(|(n, _)| arena.container_record_of(n).unwrap().3)
            .collect();
        assert_eq!(epochs, after_epochs);

        // A reset empties the pools and the records with them; tracking
        // stays on for the next tree.
        arena.reset();
        assert_eq!(arena.container_span(&roots[0]), ContainerSpan::Unknown);
        let (root, ..) = record_tree(&mut arena);
        assert_eq!(assert_records_exact(&mut arena, &root), 6);
    }

    /// A container two live containers hold is forked: an in-place write
    /// under it cannot walk the other chain, so every record's trust is
    /// retired and re-derived on read — and stays the descent's answer.
    #[test]
    fn a_forked_write_retires_trust_and_the_reads_stay_exact() {
        let mut arena = AstArena::new();
        let (x, xl) = arena.store_tagged_array(
            ":repetition",
            &[arena.input_ref(0, 1), arena.input_ref(1, 1)],
        );
        let shared = AstNode::Array {
            pool_index: x,
            length: xl,
        };
        let (p1, p1l) = arena.store_tagged_array(":sequence", std::slice::from_ref(&shared));
        let (p2, p2l) = arena.store_tagged_array(":sequence", std::slice::from_ref(&shared));
        let (root, root_len) = arena.store_tagged_array(
            ":sequence",
            &[AstNode::Array {
                pool_index: p1,
                length: p1l,
            }],
        );
        let root = AstNode::Array {
            pool_index: root,
            length: root_len,
        };
        let other = AstNode::Array {
            pool_index: p2,
            length: p2l,
        };
        arena.track_containers(&[root.clone(), other.clone()]);
        assert!(arena.container_record_of(&shared).unwrap().4, "two parents");
        assert!(!arena.container_record_of(&root).unwrap().4);
        assert_eq!(arena.container_span(&root), ContainerSpan::Span(0, 2));
        assert_eq!(arena.structure_clock(), 0);

        // The shared list's first leaf becomes a container: the stored
        // parent chain is the other root's, so the walk cannot reach the
        // tree's sequence.
        let (inner, inner_len) = arena.store_tagged_array(":sequence", &[arena.input_ref(9, 1)]);
        arena.set_array_slot(
            x as usize + 1,
            AstNode::Array {
                pool_index: inner,
                length: inner_len,
            },
        );
        assert_eq!(arena.structure_clock(), 1, "the fork retires the trust");
        assert_eq!(arena.container_span(&root), ContainerSpan::Span(9, 2));
        assert_eq!(arena.container_span(&other), ContainerSpan::Span(9, 2));
        assert_eq!(assert_spans_exact(&mut arena, &root), 4);
        assert_eq!(assert_spans_exact(&mut arena, &other), 3);
    }

    /// Every AstNode shape the public API can express round-trips through
    /// the packed 8-byte pool slots exactly — the 61-bit packed field
    /// (Nil/Bool/StringRef/Array/Hash/InputRef/small Int) and every
    /// escape (f64, over-wide Int, over-long handle).
    #[test]
    fn packed_pool_round_trips_every_node_shape() {
        let items = vec![
            AstNode::Nil,
            AstNode::Bool(false),
            AstNode::Bool(true),
            AstNode::Int(0),
            AstNode::Int(-1),
            AstNode::Int(42),
            AstNode::Int(MAX_PACKED_INT),
            AstNode::Int(MIN_PACKED_INT),
            AstNode::Int(MAX_PACKED_INT + 1),
            AstNode::Int(MIN_PACKED_INT - 1),
            AstNode::Int(i64::MAX),
            AstNode::Int(i64::MIN),
            AstNode::Float(1.5),
            AstNode::Float(-2.25),
            AstNode::Float(f64::MAX),
            AstNode::Float(f64::MIN_POSITIVE),
            AstNode::StringRef { pool_index: 0 },
            AstNode::StringRef {
                pool_index: u32::MAX,
            },
            AstNode::InputRef {
                offset: 0,
                length: 0,
            },
            AstNode::InputRef {
                offset: u32::MAX,
                length: MAX_PACKED_LEN,
            },
            AstNode::InputRef {
                offset: 7,
                length: MAX_PACKED_LEN + 1,
            },
            AstNode::InputRef {
                offset: 9,
                length: u32::MAX,
            },
            AstNode::Array {
                pool_index: u32::MAX,
                length: MAX_PACKED_LEN,
            },
            AstNode::Array {
                pool_index: 0,
                length: MAX_PACKED_LEN + 1,
            },
            AstNode::Hash {
                pool_index: 5,
                length: 3,
            },
            AstNode::Hash {
                pool_index: u32::MAX,
                length: MAX_PACKED_LEN + 1,
            },
        ];
        let mut arena = AstArena::new();
        let (start, len) = arena.store_array(&items);
        assert_eq!(arena.get_array(start as usize, len as usize), items);
        // The borrowed legacy view decodes the same shapes.
        for (i, item) in items.iter().enumerate() {
            assert_eq!(arena.array_item(start as usize, i), item);
        }
        assert_eq!(
            arena.array_iter(start as usize, len as usize).count(),
            items.len()
        );
        // A hash pool carries its values identically and keeps its keys
        // aligned across appends.
        let k3 = arena.intern_string_index("k3");
        let k7 = arena.intern_string_index("k7");
        let k9 = arena.intern_string_index("k9");
        let (h1, l1) = arena.store_hash(&[("k1", items[13].clone()), ("k2", items[10].clone())]);
        let (h2, _) = arena.store_hash_indexed_key(k3, items[20].clone());
        let (h3, l3) = arena.store_hash_indexed(&[(k7, items[23].clone()), (k9, items[7].clone())]);
        assert_eq!(h1 + l1, h2);
        assert_eq!(h2 + 1, h3);
        let got = arena.get_hash_items(h1 as usize, l1 as usize);
        assert_eq!(got[0].0, "k1");
        assert_eq!(got[0].1, items[13]);
        assert_eq!(got[1].0, "k2");
        assert_eq!(got[1].1, items[10]);
        assert_eq!(
            arena.hash_item_at(h2 as usize, 0),
            ("k3", items[20].clone())
        );
        assert_eq!(arena.hash_item(h2 as usize, 0).1, &items[20]);
        let got3 = arena.get_hash_pairs_indexed(h3 as usize, l3 as usize);
        assert_eq!(got3[0], (k7, items[23].clone()));
        assert_eq!(got3[1], (k9, items[7].clone()));
        // The legacy hash ref view materialized over both pools.
        let (key, value) = arena.hash_item(h1 as usize, 1);
        assert_eq!((key, value), ("k2", &items[10]));
    }

    /// The borrowed `&AstNode` view never serves a stale node: every
    /// mutation — push, in-place set, length write, offset shift and
    /// rollback — drops it and the next borrow decodes the pool.
    #[test]
    fn legacy_borrow_view_rebuilds_after_mutations() {
        let mut arena = AstArena::new();
        let (a, _) = arena.store_array(&[AstNode::Int(1)]);
        assert_eq!(*arena.array_item(a as usize, 0), AstNode::Int(1));
        // Push after the view was materialized.
        let (b, _) = arena.store_array(&[AstNode::InputRef {
            offset: 4,
            length: 1,
        }]);
        assert_eq!(
            *arena.array_item(b as usize, 0),
            AstNode::InputRef {
                offset: 4,
                length: 1
            }
        );
        // In-place slot write.
        arena.set_array_slot(a as usize, AstNode::Int(9));
        assert_eq!(*arena.array_item(a as usize, 0), AstNode::Int(9));
        // Leaf length write.
        assert!(arena.set_leaf_length(b, 6));
        assert_eq!(
            *arena.array_item(b as usize, 0),
            AstNode::InputRef {
                offset: 4,
                length: 6
            }
        );
        // Rollback drops the truncated slots: the view must see the
        // slot's new occupant, not the pre-rollback node.
        let cp = arena.checkpoint();
        let (c, _) = arena.store_array(&[AstNode::Bool(true)]);
        assert_eq!(*arena.array_item(c as usize, 0), AstNode::Bool(true));
        arena.rollback(cp);
        let (c2, _) = arena.store_array(&[AstNode::Int(77)]);
        assert_eq!(c2, c);
        assert_eq!(*arena.array_item(c2 as usize, 0), AstNode::Int(77));
        // Hash view.
        let (h, _) = arena.store_hash(&[("k", AstNode::Float(2.5))]);
        assert_eq!(arena.hash_item(h as usize, 0).1, &AstNode::Float(2.5));
        let (h2, _) = arena.store_hash(&[("k", AstNode::Float(3.5))]);
        assert_eq!(arena.hash_item(h2 as usize, 0).1, &AstNode::Float(3.5));
        // rs#1176: equal key content interns to one pool index across
        // stores — `get_hash_pairs_indexed` callers compare keys by u32.
        assert_eq!(
            arena.get_hash_pairs_indexed(h as usize, 1)[0].0,
            arena.get_hash_pairs_indexed(h2 as usize, 1)[0].0
        );
    }

    /// The 2^29 length boundary: a leaf length crosses from the packed
    /// 29-bit field into the wide escape, and a span shift writes the
    /// escaped leaf's offset through the side table.
    #[test]
    fn packed_length_boundary_and_wide_shift() {
        let mut arena = AstArena::new();
        let (start, _) = arena.store_array(&[AstNode::InputRef {
            offset: 0,
            length: 1,
        }]);
        let wide_len = MAX_PACKED_LEN + 10;
        assert!(arena.set_leaf_length(start, wide_len));
        assert_eq!(arena.leaf_offset(start), Some(0));
        assert_eq!(
            arena.get_array(start as usize, 1),
            vec![AstNode::InputRef {
                offset: 0,
                length: wide_len
            }]
        );
        // A pending shift resolves on the escaped slot; the pass writes
        // it through the side table.
        arena.shift_input_refs(0, 5);
        assert_eq!(arena.leaf_offset(start), Some(5));
        assert_eq!(
            arena.get_array(start as usize, 1),
            vec![AstNode::InputRef {
                offset: 5,
                length: wide_len
            }]
        );
        arena.materialize_shifts();
        assert_eq!(arena.leaf_offset(start), Some(5));
        // And back into the packed field.
        assert!(arena.set_leaf_length(start, 3));
        assert_eq!(
            arena.get_array(start as usize, 1),
            vec![AstNode::InputRef {
                offset: 5,
                length: 3
            }]
        );
    }

    /// A nested array/hash tree with dead slots and a zero-length
    /// handle, built identically in two arenas.
    fn ranked_compact_fixture(arena: &mut AstArena) -> Vec<AstNode> {
        let _dead1 = arena.store_array(&[AstNode::Int(1), AstNode::Int(2)]);
        let key = arena.intern_string_index("x");
        let (ha, hl) = arena.store_hash(&[("a", AstNode::Int(7)), ("b", arena.input_ref(3, 2))]);
        let (inner, inner_len) = arena.store_array(&[
            AstNode::Hash {
                pool_index: ha,
                length: hl,
            },
            AstNode::StringRef { pool_index: key },
        ]);
        let (empty_a, empty_len) = arena.store_array(&[]);
        let (h2, h2l) = arena.store_hash(&[
            (
                "list",
                AstNode::Array {
                    pool_index: inner,
                    length: inner_len,
                },
            ),
            (
                "e",
                AstNode::Array {
                    pool_index: empty_a,
                    length: empty_len,
                },
            ),
        ]);
        let _dead2 = arena.store_hash(&[("dead", AstNode::Bool(false))]);
        let (outer, outer_len) = arena.store_array(&[
            AstNode::Hash {
                pool_index: h2,
                length: h2l,
            },
            arena.input_ref(10, 4),
        ]);
        let root = AstNode::Array {
            pool_index: outer,
            length: outer_len,
        };
        let hash_root = AstNode::Hash {
            pool_index: ha,
            length: hl,
        };
        vec![root, hash_root]
    }

    /// The ranked (session) compaction produces the same layout, handle
    /// rewrites and slot mapping as the dense `compact`.
    #[test]
    fn compact_ranked_matches_dense_compact_layout() {
        let mut dense = AstArena::new();
        let mut roots_d = ranked_compact_fixture(&mut dense);
        let mut ranked = AstArena::new();
        let mut roots_r = ranked_compact_fixture(&mut ranked);
        assert_eq!(dense.pool_lens(), ranked.pool_lens());
        let (n_a, n_h) = dense.pool_lens();
        let remap = dense.compact(&mut roots_d).expect("dense compact");
        let map = ranked.compact_ranked(&mut roots_r).expect("ranked compact");
        assert_eq!(dense.pool_lens(), ranked.pool_lens());
        assert_eq!(roots_d, roots_r, "roots remapped identically");
        assert_eq!(
            dense.array_pool.words, ranked.array_pool.words,
            "array pool layout identical"
        );
        assert_eq!(
            dense.hash_pool.words, ranked.hash_pool.words,
            "hash pool layout identical"
        );
        let mut dense_index = dense.input_ref_index.clone();
        let mut ranked_index = ranked.input_ref_index.clone();
        dense_index.sort_unstable();
        ranked_index.sort_unstable();
        assert_eq!(dense_index, ranked_index, "leaf index identical");
        for i in 0..n_a as u32 {
            let dense_mapped = match remap.array[i as usize] {
                u32::MAX => None,
                n => Some(n),
            };
            assert_eq!(map.array(i), dense_mapped, "array map at {i}");
        }
        for i in 0..n_h as u32 {
            let dense_mapped = match remap.hash[i as usize] {
                u32::MAX => None,
                n => Some(n),
            };
            assert_eq!(map.hash(i), dense_mapped, "hash map at {i}");
        }
        assert_eq!(dense.empty_tagged, ranked.empty_tagged);
        assert_eq!(dense.empty_hash, ranked.empty_hash);
        assert_eq!(ranked.layout_epoch(), 1);
    }

    /// Compaction keeps escaped nodes intact, rewrites their container
    /// handles and drops the dead slots.
    #[test]
    fn compact_keeps_escaped_nodes() {
        let mut arena = AstArena::new();
        let inner_items = vec![
            AstNode::Float(2.5),
            AstNode::Int(i64::MIN),
            AstNode::InputRef {
                offset: 1,
                length: MAX_PACKED_LEN + 1,
            },
        ];
        let (ia, il) = arena.store_array(&inner_items);
        let outer_items = vec![
            AstNode::Array {
                pool_index: ia,
                length: il,
            },
            AstNode::Bool(true),
        ];
        let (a, al) = arena.store_array(&outer_items);
        let (dead, _) = arena.store_array(&[AstNode::Nil, AstNode::Nil]);
        let mut root = AstNode::Array {
            pool_index: a,
            length: al,
        };
        let remap = arena
            .compact(std::slice::from_mut(&mut root))
            .expect("compacts");
        assert_eq!(remap.array[dead as usize], u32::MAX, "dead run dropped");
        assert_eq!(remap.array[ia as usize], 0, "inner run moved to the front");
        let AstNode::Array { pool_index, length } = root else {
            panic!("root stays an array");
        };
        let outer = arena.get_array(pool_index as usize, length as usize);
        let AstNode::Array { pool_index, length } = outer[0] else {
            panic!("inner stays an array");
        };
        assert_eq!(
            arena.get_array(pool_index as usize, length as usize),
            inner_items
        );
        assert_eq!(outer[1], AstNode::Bool(true));
    }

    /// A zero-length container owns no pool slot: its handle's pool
    /// index may equal the pool length (store_array(&[]) returns the
    /// end). Compaction must neither reject the handle nor rewrite it
    /// out of bounds.
    #[test]
    fn compact_accepts_zero_length_container_handles() {
        let mut arena = AstArena::new();
        let (h1, hl1) = arena.store_hash(&[("x", AstNode::Int(1))]);
        let (empty_h, empty_hl) = arena.store_hash(&[]);
        assert_eq!((empty_h as usize, empty_hl), (1, 0));
        let (a1, al1) = arena.store_array(&[AstNode::Int(5)]);
        let (empty_a, empty_al) = arena.store_array(&[]);
        assert_eq!((empty_a as usize, empty_al), (1, 0));
        let (hroot, hroot_len) = arena.store_hash(&[
            (
                "h",
                AstNode::Hash {
                    pool_index: h1,
                    length: hl1,
                },
            ),
            (
                "a",
                AstNode::Array {
                    pool_index: a1,
                    length: al1,
                },
            ),
            (
                "e",
                AstNode::Array {
                    pool_index: empty_a,
                    length: 0,
                },
            ),
            (
                "eh",
                AstNode::Hash {
                    pool_index: empty_h,
                    length: 0,
                },
            ),
        ]);
        let mut root = AstNode::Hash {
            pool_index: hroot,
            length: hroot_len,
        };
        let remap = arena
            .compact(std::slice::from_mut(&mut root))
            .expect("compacts with zero-length container handles");
        assert_eq!(remap.array[a1 as usize], 0, "the live array run moved");
        let AstNode::Hash { pool_index, length } = root else {
            panic!("root stays a hash");
        };
        let pairs = arena.get_hash_items(pool_index as usize, length as usize);
        assert_eq!(pairs.len(), 4);
        assert_eq!(pairs[0].0, "h");
        assert_eq!(
            pairs[0].1,
            AstNode::Hash {
                pool_index: 0,
                length: hl1
            }
        );
        assert_eq!(
            pairs[1].1,
            AstNode::Array {
                pool_index: 0,
                length: al1
            }
        );
        assert_eq!(
            pairs[2].1,
            AstNode::Array {
                pool_index: 0,
                length: 0
            }
        );
        assert_eq!(
            pairs[3].1,
            AstNode::Hash {
                pool_index: 0,
                length: 0
            }
        );
    }
    /// The canonical empty tagged arrays: one node per tag, reused by
    /// later empty stores; compaction moves the handle and keeps the
    /// reuse, and a rollback that truncates the slot forgets the tag.
    #[test]
    fn canonical_empty_tagged_arrays_share_one_node_per_tag() {
        let mut arena = AstArena::new();
        let rep = arena.intern_string_index(":repetition");
        let seq = arena.intern_string_index(":sequence");
        let (p1, l1) = arena.store_tagged_array_indexed_canonical(rep, &[]);
        let (p2, l2) = arena.store_tagged_array_indexed_canonical(rep, &[]);
        assert_eq!((p1, l1), (p2, l2), "empty repetitions share one node");
        assert_eq!(arena.pool_stats().0, 1, "one tag slot stored");
        let (sp, _) = arena.store_tagged_array_indexed_canonical(seq, &[]);
        assert_ne!(sp, p1, "different tags keep distinct nodes");
        let (np, _) = arena.store_tagged_array_indexed_canonical(seq, &[AstNode::Nil]);
        let (np2, _) = arena.store_tagged_array_indexed_canonical(seq, &[AstNode::Nil]);
        assert_ne!(np, np2, "non-empty arrays store fresh");

        let mut root = AstNode::Array {
            pool_index: p1,
            length: l1,
        };
        arena
            .compact(std::slice::from_mut(&mut root))
            .expect("compacts");
        let AstNode::Array { pool_index, .. } = root else {
            panic!("root is the canonical array");
        };
        let (again, _) = arena.store_tagged_array_indexed_canonical(rep, &[]);
        assert_eq!(again, pool_index, "compaction moves the canonical handle");

        // A canonical slot stored after a checkpoint is forgotten when
        // the rollback truncates it.
        let cp = arena.checkpoint();
        let (sp2, _) = arena.store_tagged_array_indexed_canonical(seq, &[]);
        assert!(arena.empty_tagged.iter().any(|&(tag, _)| tag == seq));
        arena.rollback(cp);
        assert!(
            arena.empty_tagged.iter().all(|&(tag, _)| tag != seq),
            "the truncated canonical slot is forgotten: {sp2} gone"
        );
        assert_eq!(arena.pool_stats().0, 1, "only the kept root remains");
    }

    #[test]
    fn store_hash_interns_each_key_once() {
        let mut arena = AstArena::new();
        let (h1, l1) = arena.store_hash(&[("identifier", AstNode::Nil)]);
        let (h2, l2) = arena.store_hash(&[("identifier", AstNode::Bool(true))]);
        assert_eq!((l1, l2), (1, 1));
        let (_, _, strings, strdata) = arena.pool_stats();
        assert_eq!(strings, 1, "the key text is stored once");
        assert_eq!(strdata, "identifier".len());
        assert_eq!(
            arena.hash_pool.key(h1 as usize),
            arena.hash_pool.key(h2 as usize),
            "both entries reference the same interned key"
        );
    }

    #[test]
    fn compact_arrays_drops_dead_arrays_and_rewrites_hash_handles() {
        let mut arena = AstArena::new();
        let (dead, _) = arena.store_array(&[AstNode::Nil]);
        assert_eq!(dead, 0);
        let live_items = [AstNode::Nil, AstNode::Bool(true)];
        let (live, _) = arena.store_array(&live_items);
        assert_eq!(live, 1);
        let live_node = AstNode::Array {
            pool_index: live,
            length: live_items.len() as u32,
        };
        let (h, _) = arena.store_hash(&[("x", live_node)]);
        let mut root = AstNode::Hash {
            pool_index: h,
            length: 1,
        };
        arena
            .compact_arrays(std::slice::from_mut(&mut root))
            .expect("compacts");
        assert_eq!(arena.pool_stats().0, 2, "the dead leading array is gone");
        assert_eq!(arena.pool_stats().1, 1, "the hash pool is not moved");
        let (key, value) = arena.hash_item_at(h as usize, 0);
        assert_eq!(key, "x");
        assert_eq!(
            value,
            AstNode::Array {
                pool_index: 0,
                length: 2
            },
            "the hash's Array handle is remapped"
        );
        assert_eq!(arena.get_array(0, 2), live_items);
        // A root Array handle is remapped too.
        let mut root_node = arena.alloc_array(vec![AstNode::Array {
            pool_index: 0,
            length: 2,
        }]);
        arena
            .compact_arrays(std::slice::from_mut(&mut root_node))
            .expect("compacts");
        let AstNode::Array { pool_index, length } = root_node else {
            panic!("root is an array");
        };
        assert_eq!(
            arena.get_array(pool_index as usize, length as usize),
            vec![AstNode::Array {
                pool_index: 0,
                length: 2
            }]
        );
    }

    #[test]
    fn compact_arrays_skips_when_dead_slots_are_under_the_threshold() {
        let mut arena = AstArena::new();
        let (dead, _) = arena.store_array(&[AstNode::Bool(true)]);
        assert_eq!(dead, 0);
        let mut children = Vec::new();
        for i in 0..19 {
            let (p, l) = arena.store_array(&[AstNode::Int(i)]);
            children.push(AstNode::Array {
                pool_index: p,
                length: l,
            });
        }
        let (root_idx, root_len) = arena.store_array(&children);
        let mut root = AstNode::Array {
            pool_index: root_idx,
            length: root_len,
        };
        // 39 slots (1 dead, 19 child handles, 19 root items = 38 live:
        // 2.6% dead): below the 15% gate, so the pool and the root handle
        // stay exactly where they are.
        arena
            .compact_arrays(std::slice::from_mut(&mut root))
            .expect("skips");
        assert_eq!(arena.pool_stats().0, 39, "the pool was left untouched");
        assert_eq!(
            root,
            AstNode::Array {
                pool_index: root_idx,
                length: root_len,
            }
        );
        assert_eq!(arena.get_array(0, 1), vec![AstNode::Bool(true)]);
        assert_eq!(
            arena.get_array(root_idx as usize, root_len as usize),
            children
        );
    }

    #[test]
    fn within_compaction_ratio_reads_stored_bytes_and_input_length() {
        let mut arena = AstArena::for_input(1024);
        let (dead, _) = arena.store_array(&[AstNode::Nil]);
        assert_eq!(dead, 0);
        let (live, l) = arena.store_array(&[AstNode::Int(1), AstNode::Int(2)]);
        let _ = arena.store_hash(&[(
            "x",
            AstNode::Array {
                pool_index: live,
                length: l,
            },
        )]);
        assert!(
            arena.within_compaction_ratio(35),
            "the for_input length is the budget when no input is set"
        );
        // A tiny input string overrides the hint: the stored bytes are
        // far past 35x its length.
        let mut big = AstArena::for_input(1024);
        for _ in 0..100 {
            big.store_array(&[AstNode::Nil]);
        }
        big.set_input("tiny".to_string());
        assert!(!big.within_compaction_ratio(35));
        // No input length known: never skip.
        assert!(!AstArena::new().within_compaction_ratio(35));
    }

    #[test]
    fn compact_arrays_falls_back_to_full_compact_on_escaped_hashes() {
        let mut arena = AstArena::new();
        let key = arena.intern_string_index("f");
        let (h, _) = arena.store_hash_indexed_key(key, AstNode::Float(1.25));
        let (dead, _) = arena.store_array(&[AstNode::Nil]);
        assert_eq!(dead, 0);
        let mut root = AstNode::Hash {
            pool_index: h,
            length: 1,
        };
        arena
            .compact_arrays(std::slice::from_mut(&mut root))
            .expect("compacts");
        assert_eq!(
            arena.hash_item_at(root_pool_index(&root) as usize, 0).1,
            AstNode::Float(1.25)
        );
        assert_eq!(arena.pool_stats().0, 0, "the dead array was reclaimed");
    }

    fn root_pool_index(node: &AstNode) -> u32 {
        match node {
            AstNode::Hash { pool_index, .. } | AstNode::Array { pool_index, .. } => *pool_index,
            _ => panic!("container handle expected"),
        }
    }

    #[test]
    fn canonical_empty_tagged_array_hash_shares_one_node() {
        let mut arena = AstArena::new();
        let tag = arena.intern_string_index(":repetition");
        let (astart, alen) = arena.store_tagged_array_indexed_canonical(tag, &[]);
        let empty = AstNode::Array {
            pool_index: astart,
            length: alen,
        };
        let (h1, l1) = arena.store_hash(&[("spaces", empty.clone())]);
        let (h2, l2) = arena.store_hash(&[("spaces", empty.clone())]);
        assert_eq!(
            (h1, l1),
            (h2, l2),
            "same key over the canonical empty array shares one hash node"
        );
        assert_eq!(arena.pool_stats().1, 1, "one hash slot stored");
        let rhs = arena.intern_string_index("rhs");
        let (h3, _) = arena.store_hash_indexed_key(rhs, empty.clone());
        let (h4, _) = arena.store_hash_indexed_key(rhs, empty.clone());
        assert_eq!(h3, h4, "indexed-key store shares the same canonical hash");
        assert_eq!(arena.pool_stats().1, 2);
        let (h5, _) = arena.store_hash(&[("other", empty.clone())]);
        assert_ne!(h5, h1, "a different key stores its own hash");
        assert_eq!(arena.pool_stats().1, 3);

        let mut root = AstNode::Hash {
            pool_index: h1,
            length: 1,
        };
        arena
            .compact(std::slice::from_mut(&mut root))
            .expect("compacts");
        let AstNode::Hash { pool_index, .. } = root else {
            panic!("root is the canonical hash");
        };
        let (again, _) = arena.store_hash(&[("spaces", empty)]);
        assert_eq!(
            again, pool_index,
            "compaction moves the canonical hash handle"
        );
        assert_eq!(arena.pool_stats().1, 1, "only the kept hash remains");

        let cp = arena.checkpoint();
        let (dropped, _) = arena.store_hash(&[(
            "rhs",
            AstNode::Array {
                pool_index: astart,
                length: alen,
            },
        )]);
        assert!(arena
            .empty_hash
            .iter()
            .any(|&(_, _, start)| start == dropped));
        arena.rollback(cp);
        assert!(
            arena
                .empty_hash
                .iter()
                .all(|&(_, _, start)| start != dropped),
            "the truncated canonical hash is forgotten"
        );
    }

    #[test]
    fn hash_pool_packs_keys_and_escapes_round_trip() {
        let mut arena = AstArena::new();
        let k = arena.intern_string_index("k");
        let values = vec![
            AstNode::Nil,
            AstNode::Bool(true),
            AstNode::Int(-42),
            AstNode::Float(1.5),
            AstNode::Int(1i64 << 50),
            AstNode::Array {
                pool_index: 0,
                length: 1 << 21,
            },
            AstNode::InputRef {
                offset: 1 << 29,
                length: 3,
            },
            AstNode::StringRef { pool_index: k },
        ];
        let mut hashes = Vec::new();
        for value in &values {
            let (h, l) = arena.store_hash_indexed_key(k, value.clone());
            assert_eq!(l, 1);
            assert_eq!(arena.hash_pool.key(h as usize), k);
            assert_eq!(arena.hash_pool.get(h as usize), *value);
            hashes.push(AstNode::Hash {
                pool_index: h,
                length: l,
            });
        }
        let (wide_key_hash, _) = arena.store_hash_indexed_key(9000, AstNode::Nil);
        assert_eq!(arena.hash_pool.key(wide_key_hash as usize), 9000);
        assert_eq!(arena.hash_pool.get(wide_key_hash as usize), AstNode::Nil);
        hashes.push(AstNode::Hash {
            pool_index: wide_key_hash,
            length: 1,
        });

        let mut root = arena.alloc_array(hashes);
        arena
            .compact(std::slice::from_mut(&mut root))
            .expect("compacts");
        let AstNode::Array { pool_index, length } = root else {
            panic!("root is the array of hashes");
        };
        let items = arena.get_array(pool_index as usize, length as usize);
        assert_eq!(items.len(), values.len() + 1);
        for (item, value) in items.iter().zip(values.iter().chain([AstNode::Nil].iter())) {
            let AstNode::Hash { pool_index, length } = *item else {
                panic!("array item is a hash");
            };
            assert_eq!(length, 1);
            assert_eq!(arena.hash_pool.get(pool_index as usize), *value);
        }
        let last = items.last().expect("wide-key item");
        let AstNode::Hash { pool_index, .. } = *last else {
            panic!("last item is a hash");
        };
        assert_eq!(arena.hash_pool.key(pool_index as usize), 9000);

        // The span-shift and leaf-length writes keep the packed key.
        let (leaf, _) = arena.store_hash_indexed_key(
            k,
            AstNode::InputRef {
                offset: 5,
                length: 2,
            },
        );
        arena.hash_pool.set_input_offset(leaf as usize, 9);
        assert_eq!(
            arena.hash_pool.get(leaf as usize),
            AstNode::InputRef {
                offset: 9,
                length: 2
            }
        );
        assert!(arena.hash_pool.set_input_length(leaf as usize, 4));
        assert_eq!(
            arena.hash_pool.get(leaf as usize),
            AstNode::InputRef {
                offset: 9,
                length: 4
            }
        );
        assert_eq!(arena.hash_pool.key(leaf as usize), k);
    }

    #[test]
    fn intern_string_with_offset_uses_no_pool_entry() {
        let mut arena = AstArena::new();
        let node = arena.intern_string_with_offset("hello", 7);
        assert_eq!(
            node,
            AstNode::InputRef {
                offset: 7,
                length: 5
            }
        );
        let (_, _, strings, strdata) = arena.pool_stats();
        assert_eq!(
            (strings, strdata),
            (0, 0),
            "the InputRef handle needs no pool entry"
        );
        let _ = arena.intern_string("hello");
        assert_eq!(arena.pool_stats().2, 1, "a StringRef stores the text once");
        assert_eq!(arena.pool_stats().3, 5);
    }

    /// The inverse frame map is exact: whenever a current-frame offset
    /// has a stale pre-image, resolving that pre-image gives the offset
    /// back; the gap an insertion adds and the overlap a deletion leaves
    /// have none.
    #[test]
    fn inverse_resolve_inverts_the_pending_shifts() {
        let lists: [[(u32, i64); 4]; 3] = [
            [(20, 3), (10, -6), (0, 2), (35, -4)],
            [(0, 10), (5, -2), (30, 6), (10, -1)],
            [(10, 4), (12, 5), (5, -3), (40, -8)],
        ];
        for list in lists {
            let mut arena = AstArena::new();
            for (cutoff, delta) in list {
                arena.shift_input_refs(cutoff, delta);
            }
            for o in 0..90u32 {
                if let Some(stale) = arena.inverse_resolve(o) {
                    assert_eq!(
                        arena.resolve(stale),
                        o,
                        "pre-image {stale} of {o} in {list:?}"
                    );
                }
            }
        }
        // A single insertion: [0, 10) maps to itself, [14, ..) shifts
        // back by 4, and the inserted gap [10, 14) has no pre-image.
        let mut arena = AstArena::new();
        arena.shift_input_refs(10, 4);
        assert_eq!(arena.inverse_resolve(5), Some(5));
        for gap in 10..14 {
            assert_eq!(arena.inverse_resolve(gap), None, "gap at {gap}");
        }
        assert_eq!(arena.inverse_resolve(14), Some(10));
        assert_eq!(arena.inverse_resolve(100), Some(96));
        // A deletion that inverts the order: the overlap [8, 10) has
        // two pre-images and refuses inversion.
        arena.shift_input_refs(10, -2);
        for overlap in 8..10 {
            assert_eq!(arena.inverse_resolve(overlap), None, "overlap at {overlap}");
        }
        assert_eq!(arena.inverse_resolve(12), Some(10));
        assert_eq!(arena.resolve(10), 12);
    }

    /// `remap_handle` translates handles recorded before a ranked
    /// compaction into the compacted layout, refuses dropped slots and
    /// unknown epochs, and is the identity for the current epoch.
    #[test]
    fn remap_handle_translates_across_a_ranked_compaction() {
        let mut arena = AstArena::new();
        let dead_a = arena.store_array(&[AstNode::InputRef {
            offset: 0,
            length: 1,
        }]);
        let live_a = arena.store_array(&[
            AstNode::InputRef {
                offset: 5,
                length: 1,
            },
            AstNode::InputRef {
                offset: 9,
                length: 1,
            },
        ]);
        let dead_h = arena.store_hash(&[(
            "k",
            AstNode::InputRef {
                offset: 1,
                length: 1,
            },
        )]);
        let live_h = arena.store_hash(&[(
            "k",
            AstNode::InputRef {
                offset: 2,
                length: 1,
            },
        )]);
        let mut roots = vec![
            AstNode::Array {
                pool_index: live_a.0,
                length: live_a.1,
            },
            AstNode::Hash {
                pool_index: live_h.0,
                length: live_h.1,
            },
        ];
        let epoch_before = arena.layout_epoch();
        let remap = arena
            .compact_ranked(&mut roots)
            .expect("the roots are consistent");
        arena.record_compact_remap(epoch_before, remap);
        let AstNode::Array { pool_index, .. } = roots[0] else {
            panic!("root stays an array");
        };
        let AstNode::Hash {
            pool_index: hash_index,
            ..
        } = roots[1]
        else {
            panic!("root stays a hash");
        };
        assert_eq!(
            arena.remap_handle(epoch_before, false, live_a.0),
            Some(pool_index)
        );
        assert_eq!(arena.remap_handle(epoch_before, false, dead_a.0), None);
        assert_eq!(
            arena.remap_handle(epoch_before, true, live_h.0),
            Some(hash_index)
        );
        assert_eq!(arena.remap_handle(epoch_before, true, dead_h.0), None);
        let now = arena.layout_epoch();
        assert_eq!(arena.remap_handle(now, false, 42), Some(42));
        assert_eq!(
            arena.remap_handle(epoch_before.wrapping_sub(1), false, live_a.0),
            None,
            "an unknown epoch refuses"
        );
        // A reset forgets the map.
        arena.reset();
        assert_eq!(arena.remap_handle(epoch_before, false, live_a.0), None);
    }
}
