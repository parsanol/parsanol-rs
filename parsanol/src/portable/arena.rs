//! Arena allocator for AST nodes
//!
//! This arena allocator provides O(1) allocation for parse trees.
//! All nodes are allocated in a single contiguous memory region,
//! providing excellent cache locality and O(1) deallocation (just reset).

use super::ast::AstNode;
use std::collections::HashMap;
use std::mem;

/// Checkpoint for arena rollback
#[derive(Debug, Clone, Copy)]
pub struct ArenaCheckpoint {
    array_pool_len: usize,
    hash_pool_len: usize,
    generation: u32,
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

/// Hash pool entry - key-value pair
#[derive(Debug, Clone)]
struct HashPoolEntry {
    /// Key string pool index
    key_pool_index: u32,
    /// Value node
    value: AstNode,
}

/// Array pool entry - stores AstNode directly
#[derive(Debug, Clone)]
struct ArrayPoolEntry {
    /// The AST node
    value: AstNode,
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
    /// Array pool - stores AST nodes
    array_pool: Vec<ArrayPoolEntry>,
    /// Hash pool - key-value pairs
    hash_pool: Vec<HashPoolEntry>,
    /// Every `InputRef` stored in either pool as (offset, slot), the
    /// hash pool flagged in the slot's top bit: the incremental
    /// session's span shift walks THIS (8 bytes per leaf) instead of
    /// both pools whole (16-24 bytes per node, containers included) —
    /// doc0's shift measured 13 us over ~13k pool entries of which
    /// ~40% are leaves. Rebuilt at compaction (dead leaves drop out).
    input_ref_index: Vec<(u32, u32)>,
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
    /// Original input string (for InputRef offset lookup)
    input: Option<String>,
    /// Generation counter for cache invalidation on rollback
    /// Incremented each time rollback is called
    generation: u32,
    /// Process-unique identity (rs#174): dynamic-outcome caches tag
    /// entries with the storing arena's id. Temp arenas are dropped
    /// per dynamic invocation and addresses can be reused by later
    /// allocations — an id never is, so a stale entry can never replay
    /// AstNode indices into a different arena.
    id: usize,
}

static ARENA_ID: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1);

impl AstArena {
    /// Process-unique identity for this arena (stable across clones
    /// and rollbacks; never reused by a later arena).
    #[inline]
    pub fn id(&self) -> usize {
        self.id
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
            array_pool: Vec::with_capacity(capacity * 2),
            input_ref_index: Vec::new(),
            leaf_pos: HashMap::new(),
            leaf_pos_exact: true,
            leaf_pos_tracked: false,
            hash_pool: Vec::with_capacity(capacity),
            input: None,
            generation: 0,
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
        // each growth a large-block realloc copy. Seed at 2x the input
        // so the json-class corpora never grow (Phase 2, rs#574).
        let array_capacity = input_len.saturating_mul(2).max(estimated_nodes * 2);

        // String data: estimate ~8 bytes per string on average
        let string_data_capacity = string_capacity * 8;

        Self {
            string_data: Vec::with_capacity(string_data_capacity),
            string_pool: Vec::with_capacity(string_capacity),
            string_hash: HashMap::with_capacity(string_capacity),
            array_pool: Vec::with_capacity(array_capacity),
            input_ref_index: Vec::new(),
            leaf_pos: HashMap::new(),
            leaf_pos_exact: true,
            leaf_pos_tracked: false,
            hash_pool: Vec::with_capacity(estimated_nodes),
            input: None,
            id: ARENA_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            generation: 0,
        }
    }

    /// Set the original input string (for InputRef offset lookup)
    #[inline]
    pub fn set_input(&mut self, input: String) {
        self.input = Some(input);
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

        // Optionally clear string pools
        if clear_strings {
            self.string_data.clear();
            self.string_pool.clear();
            self.string_hash.clear();
        }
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
            generation: self.generation,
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
        // Increment generation to invalidate cache entries referencing old arena data
        self.generation = cp.generation.wrapping_add(1);
    }

    /// Get the current generation counter
    #[inline]
    pub fn generation(&self) -> u32 {
        self.generation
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
        self.array_pool.push(ArrayPoolEntry {
            value: AstNode::StringRef {
                pool_index: tag_pool_index,
            },
        });
        for item in items {
            self.index_leaf(item, self.array_pool.len() as u32);
            self.array_pool.push(ArrayPoolEntry {
                value: item.clone(),
            });
        }
        (start, items.len() as u32 + 1)
    }

    /// Intern a string and return an InputRef with the given input offset.
    ///
    /// An existing pool entry is reused only when both content and
    /// stored input offset match: InputRef semantics are "a slice of
    /// the original input at this offset", so deduping an equal string
    /// interned at a different position would hand back a node whose
    /// input slice reads different bytes than the interned content.
    #[inline]
    pub fn intern_string_with_offset(&mut self, s: &str, input_offset: u32) -> AstNode {
        // Check for existing string first
        if let Some((index, stored_offset)) = self.find_interned_string_with_offset(s) {
            if stored_offset == input_offset {
                return AstNode::InputRef {
                    offset: stored_offset,
                    length: self.string_pool[index].length,
                };
            }
        }

        // Allocate new string in pool
        let pool_offset = self.string_data.len() as u32;
        let length = s.len() as u32;

        self.string_data.extend_from_slice(s.as_bytes());
        self.string_pool.push(StringPoolEntry {
            offset: pool_offset,
            length,
            input_offset,
        });

        let pool_index = (self.string_pool.len() - 1) as u32;

        // Add to hash map for O(1) lookup
        let hash = self.hash_string(s);
        self.string_hash.insert(hash, pool_index as usize);

        // Return InputRef with the provided input_offset
        AstNode::InputRef {
            offset: input_offset,
            length,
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

    /// Store an array in the pool
    ///
    /// Arrays are flattened for cache efficiency.
    /// Returns the starting index and length.
    #[inline]
    /// The splice's lazy span shift (rs#528's graft diet): every
    /// InputRef at or after `stale_start` moves by `delta` — the
    /// bulk equivalent of the deep `copy_shift_tree` walk. The
    /// splice then re-references the suffix items' handles instead
    /// of deep-restoring every node (the leaves are inline values
    /// in these flat pools, so the pass is sequential and cheap).
    /// Dead pool nodes (superseded trees) shift harmlessly: nothing
    /// references them.
    pub fn shift_input_refs(&mut self, stale_start: u32, delta: i64) {
        let shifted = |offset: u32| ((offset as i64) + delta).max(0) as u32;
        for ie in &mut self.input_ref_index {
            if ie.0 < stale_start {
                continue;
            }
            ie.0 = shifted(ie.0);
            let slot = ie.1;
            let node = if slot & Self::INDEX_HASH != 0 {
                &mut self.hash_pool[(slot & !Self::INDEX_HASH) as usize].value
            } else {
                &mut self.array_pool[slot as usize].value
            };
            if let AstNode::InputRef { offset, .. } = node {
                *offset = shifted(*offset);
            }
        }
    }

    /// Rebuild the leaf index from the pools (compaction rewrote every
    /// slot; the dead leaves drop out here).
    fn rebuild_input_ref_index(&mut self) {
        self.input_ref_index.clear();
        self.leaf_pos.clear();
        self.leaf_pos_exact = true;
        for (i, entry) in self.array_pool.iter().enumerate() {
            if let AstNode::InputRef { offset, .. } = &entry.value {
                self.leaf_pos
                    .insert(i as u32, self.input_ref_index.len() as u32);
                self.input_ref_index.push((*offset, i as u32));
            }
        }
        for (i, entry) in self.hash_pool.iter().enumerate() {
            if let AstNode::InputRef { offset, .. } = &entry.value {
                self.input_ref_index
                    .push((*offset, i as u32 | Self::INDEX_HASH));
            }
        }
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
        const UNMAPPED: u32 = u32::MAX;
        let n_a = self.array_pool.len();
        let n_h = self.hash_pool.len();
        if n_a == 0 && n_h == 0 {
            return Some(PoolRemap {
                array: Vec::new(),
                hash: Vec::new(),
            });
        }
        let mut vis_a = vec![false; n_a];
        let mut vis_h = vec![false; n_h];

        // Mark: seed from the roots, then walk container ranges.
        // Ranges are contiguous runs allocated by store_array /
        // store_hash, so a marked run start means the whole run is
        // already visited.
        let mut ranges: Vec<(bool, u32, u32)> = Vec::new();
        let push_container = |node: &AstNode, ranges: &mut Vec<(bool, u32, u32)>| match node {
            AstNode::Array { pool_index, length } => ranges.push((false, *pool_index, *length)),
            AstNode::Hash { pool_index, length } => ranges.push((true, *pool_index, *length)),
            _ => {}
        };
        for r in roots.iter() {
            push_container(r, &mut ranges);
        }
        while let Some((is_hash, start, len)) = ranges.pop() {
            if is_hash {
                let s = start as usize;
                if s >= n_h {
                    return None;
                }
                if vis_h[s] {
                    continue;
                }
                let end = (s + len as usize).min(n_h);
                for (vis, entry) in vis_h[s..end].iter_mut().zip(self.hash_pool[s..end].iter()) {
                    *vis = true;
                    push_container(&entry.value, &mut ranges);
                }
            } else {
                let s = start as usize;
                if s >= n_a {
                    return None;
                }
                if vis_a[s] {
                    continue;
                }
                let end = (s + len as usize).min(n_a);
                for (vis, entry) in vis_a[s..end].iter_mut().zip(self.array_pool[s..end].iter()) {
                    *vis = true;
                    push_container(&entry.value, &mut ranges);
                }
            }
        }

        // Compact: order-preserving positional remap (every marked
        // slot maps to its own new position, so any handle — run
        // start or interior — resolves).
        let mut map_a: Vec<u32> = vec![UNMAPPED; n_a];
        let mut map_h: Vec<u32> = vec![UNMAPPED; n_h];
        let mut new_a: Vec<ArrayPoolEntry> =
            Vec::with_capacity(vis_a.iter().filter(|&&b| b).count());
        for i in 0..n_a {
            if vis_a[i] {
                map_a[i] = new_a.len() as u32;
                new_a.push(ArrayPoolEntry {
                    value: self.array_pool[i].value.clone(),
                });
            }
        }
        let mut new_h: Vec<HashPoolEntry> =
            Vec::with_capacity(vis_h.iter().filter(|&&b| b).count());
        for i in 0..n_h {
            if vis_h[i] {
                map_h[i] = new_h.len() as u32;
                new_h.push(HashPoolEntry {
                    key_pool_index: self.hash_pool[i].key_pool_index,
                    value: self.hash_pool[i].value.clone(),
                });
            }
        }

        // Rewrite handles in the kept nodes; every child of a marked
        // range was marked transitively, so UNMAPPED here means an
        // inconsistent handle — abort without mutating.
        let rewrite = |node: &mut AstNode| -> bool {
            match node {
                AstNode::Array { pool_index, .. } => {
                    let m = map_a[*pool_index as usize];
                    if m == UNMAPPED {
                        return false;
                    }
                    *pool_index = m;
                }
                AstNode::Hash { pool_index, .. } => {
                    let m = map_h[*pool_index as usize];
                    if m == UNMAPPED {
                        return false;
                    }
                    *pool_index = m;
                }
                _ => {}
            }
            true
        };
        for entry in &mut new_a {
            if !rewrite(&mut entry.value) {
                return None;
            }
        }
        for entry in &mut new_h {
            if !rewrite(&mut entry.value) {
                return None;
            }
        }
        for r in roots.iter_mut() {
            if !rewrite(r) {
                return None;
            }
        }

        self.array_pool = new_a;
        self.hash_pool = new_h;
        self.rebuild_input_ref_index();
        Some(PoolRemap {
            array: map_a,
            hash: map_h,
        })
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
            self.input_ref_index.push((*offset, slot));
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
    /// once after its initial parse, outside the per-edit budget).
    pub fn prime_leaf_pos(&mut self) {
        self.leaf_pos_tracked = true;
        self.ensure_leaf_pos();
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
        self.ensure_leaf_pos();
        let was_leaf = matches!(self.array_pool[slot].value, AstNode::InputRef { .. });
        let new_offset = match &node {
            AstNode::InputRef { offset, .. } => Some(*offset),
            _ => None,
        };
        self.array_pool[slot].value = node;
        if !was_leaf && new_offset.is_none() {
            return;
        }
        match (self.leaf_pos.get(&(slot as u32)).copied(), new_offset) {
            (Some(pos), Some(offset)) => self.input_ref_index[pos as usize].0 = offset,
            (Some(pos), None) => {
                self.leaf_pos.remove(&(slot as u32));
                self.remove_leaf_index_entry(pos);
            }
            (None, Some(offset)) => {
                self.leaf_pos
                    .insert(slot as u32, self.input_ref_index.len() as u32);
                self.input_ref_index.push((offset, slot as u32));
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
        let node = if slot & Self::INDEX_HASH != 0 {
            &mut self.hash_pool[(slot & !Self::INDEX_HASH) as usize].value
        } else {
            &mut self.array_pool[slot as usize].value
        };
        match node {
            AstNode::InputRef { length: at, .. } => {
                *at = length;
                true
            }
            _ => false,
        }
    }

    /// The offset of the leaf a slot holds (None when it holds none):
    /// the fast path's table-versus-arena coherence check.
    pub fn leaf_offset(&self, slot: u32) -> Option<u32> {
        let node = if slot & Self::INDEX_HASH != 0 {
            &self.hash_pool[(slot & !Self::INDEX_HASH) as usize].value
        } else {
            &self.array_pool.get(slot as usize)?.value
        };
        match node {
            AstNode::InputRef { offset, .. } => Some(*offset),
            _ => None,
        }
    }

    /// Drop one leaf-index entry, keeping the moved tail entry's
    /// position current for array slots.
    fn remove_leaf_index_entry(&mut self, pos: u32) {
        let last = self.input_ref_index.len() - 1;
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
            self.index_leaf(item, self.array_pool.len() as u32);
            self.array_pool.push(ArrayPoolEntry {
                value: item.clone(),
            });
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

    /// Get array items from pool
    #[inline]
    pub fn get_array(&self, start: usize, len: usize) -> Vec<AstNode> {
        let mut result = Vec::with_capacity(len);
        for i in 0..len {
            result.push(self.array_pool[start + i].value.clone());
        }
        result
    }

    /// Borrow the `index`-th element of an array node's pool run without
    /// copying (`get_array` without the per-call temporary Vec). For
    /// consumers that walk the pool element-wise and build their own
    /// owned containers (the parslet-shaped value trees), this skips one
    /// heap allocation and one AstNode clone per node visited.
    #[inline]
    pub fn array_item(&self, start: usize, index: usize) -> &AstNode {
        &self.array_pool[start + index].value
    }

    /// Borrow an array node's items in order (`get_array` as an
    /// iterator: no temporary Vec, no per-node clone) — the
    /// per-keystroke tree walks of the incremental session.
    #[inline]
    pub fn array_iter(
        &self,
        start: usize,
        len: usize,
    ) -> impl DoubleEndedIterator<Item = &AstNode> {
        self.array_pool[start..start + len].iter().map(|e| &e.value)
    }

    /// Borrow a hash node's values in order (`get_hash_items` without
    /// the per-key String and the temporary Vec).
    #[inline]
    pub fn hash_values(
        &self,
        pool_index: usize,
        len: usize,
    ) -> impl DoubleEndedIterator<Item = &AstNode> {
        self.hash_pool[pool_index..pool_index + len]
            .iter()
            .map(|e| &e.value)
    }

    /// Borrow the `index`-th hash pair as `(key text, value)` without
    /// copying (`get_hash_items` without the per-call temporary Vec and
    /// the per-key String). The key text lives in the interned string
    /// pool; callers that need an owned key pay one `to_string`.
    #[inline]
    pub fn hash_item(&self, pool_index: usize, index: usize) -> (&str, &AstNode) {
        let entry = &self.hash_pool[pool_index + index];
        (self.get_string(entry.key_pool_index as usize), &entry.value)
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

    /// Store a hash in the pool
    ///
    /// Returns the pool index and length.
    #[inline]
    pub fn store_hash(&mut self, pairs: &[(&str, AstNode)]) -> (u32, u32) {
        let start = self.hash_pool.len() as u32;

        for (key, value) in pairs {
            // Find or intern the key string
            let key_pool_index = if let Some(idx) = self.find_interned_string(key) {
                idx as u32
            } else {
                // Add new string to pool
                let offset = self.string_data.len() as u32;
                let length = key.len() as u32;
                self.string_data.extend_from_slice(key.as_bytes());
                self.string_pool.push(StringPoolEntry {
                    offset,
                    length,
                    input_offset: 0,
                });
                (self.string_pool.len() - 1) as u32
            };

            self.index_leaf(value, self.hash_pool.len() as u32 | Self::INDEX_HASH);
            self.hash_pool.push(HashPoolEntry {
                key_pool_index,
                value: value.clone(),
            });
        }

        (start, pairs.len() as u32)
    }

    /// Store a single-pair hash whose key is ALREADY interned — the
    /// VM caches the per-instruction name's pool index (the intern
    /// probe otherwise runs on every capture node).
    #[inline]
    pub fn store_hash_indexed_key(&mut self, key_pool_index: u32, value: AstNode) -> (u32, u32) {
        let start = self.hash_pool.len() as u32;
        self.index_leaf(&value, start | Self::INDEX_HASH);
        self.hash_pool.push(HashPoolEntry {
            key_pool_index,
            value,
        });
        (start, 1)
    }

    /// Get hash items from pool
    #[inline]
    pub fn get_hash_items(&self, pool_index: usize, len: usize) -> Vec<(String, AstNode)> {
        let mut result = Vec::with_capacity(len);
        for i in 0..len {
            let entry = &self.hash_pool[pool_index + i];
            let key = self.get_string(entry.key_pool_index as usize).to_string();
            result.push((key, entry.value.clone()));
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
            let entry = &self.hash_pool[pool_index + i];
            result.push((entry.key_pool_index, entry.value.clone()));
        }
        result
    }

    /// Store a hash whose keys are already interned pool indexes.
    #[inline]
    pub fn store_hash_indexed(&mut self, pairs: &[(u32, AstNode)]) -> (u32, u32) {
        let start = self.hash_pool.len() as u32;
        for (key_pool_index, value) in pairs {
            self.index_leaf(value, self.hash_pool.len() as u32 | Self::INDEX_HASH);
            self.hash_pool.push(HashPoolEntry {
                key_pool_index: *key_pool_index,
                value: value.clone(),
            });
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
            + self.array_pool.capacity() * mem::size_of::<ArrayPoolEntry>()
            + self.hash_pool.capacity() * mem::size_of::<HashPoolEntry>()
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
}
