//! The binary shaped-tree wire (`PSW1`): the typed sibling of the JSON
//! shaped-tree wire that `parsanol_parg_parse` / `parsanol_parg_parse_prepared`
//! return (rs#1172).
//!
//! The JSON wire is the shaped tree serialized by `serde_json`; a runtime
//! that decodes it pays a text scan (quotes, escapes, number spellings,
//! structural brackets) before every Python/Ruby object exists. This wire
//! carries the same `serde_json::Value` tree as typed tokens with
//! per-wire tables, so a decoder builds the objects in one pass over the
//! bytes. The JSON wire stays the default for existing callers; the
//! binary wire is opt-in through the `*_parse_*_binary` C ABI entries.
//!
//! Layout (all varints are unsigned LEB128, 7 bits per byte, low group
//! first):
//!
//! ```text
//! magic            4 bytes: b"PSW1"
//! key table        uvarint count, then count × (uvarint len, UTF-8 bytes)
//! string table     uvarint count, then count × (uvarint len, UTF-8 bytes)
//! shape table      uvarint count, then count × (uvarint arity, arity × uvarint key index)
//! value            exactly one value encoding (below); no trailing bytes
//! ```
//!
//! Value tags:
//!
//! ```text
//! 0x00  null
//! 0x01  false
//! 0x02  true
//! 0x03  integer: zigzag(i64) as uvarint
//! 0x04  integer: u64 as uvarint (only for values above i64::MAX)
//! 0x05  float: 8 bytes, IEEE-754 f64 little-endian
//! 0x06  string: uvarint string-table index (shared per wire)
//! 0x07  array: uvarint len, then len values
//! 0x08  object: uvarint shape index, then one value per shape key in order
//! ```
//!
//! The key table holds the distinct object keys, the string table the
//! distinct string values, and the shape table the distinct key sequences
//! (each object's keys in its own order): a decoder creates each key
//! string once, copies a per-shape template dict, and reads the object's
//! values in order — the same tree, key order included, the JSON wire
//! carries.

use super::shape_json::LineIndex;
use crate::portable::ast::AstNode;
use crate::portable::AstArena;
use serde_json::{Map, Number, Value};

/// The wire's magic and version.
pub const MAGIC: &[u8; 4] = b"PSW1";

const TAG_NULL: u8 = 0x00;
const TAG_FALSE: u8 = 0x01;
const TAG_TRUE: u8 = 0x02;
const TAG_INT: u8 = 0x03;
const TAG_UINT: u8 = 0x04;
const TAG_FLOAT: u8 = 0x05;
const TAG_STRING: u8 = 0x06;
const TAG_ARRAY: u8 = 0x07;
const TAG_OBJECT: u8 = 0x08;

/// Nesting bound for decode: a shaped tree deeper than this is refused
/// rather than allowed to exhaust the stack on a malformed wire.
const MAX_DEPTH: usize = 1000;

fn put_uvarint(mut value: u64, out: &mut Vec<u8>) {
    while value >= 0x80 {
        out.push((value as u8) | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

fn zigzag(value: i64) -> u64 {
    ((value << 1) ^ (value >> 63)) as u64
}

fn unzigzag(value: u64) -> i64 {
    ((value >> 1) as i64) ^ -((value & 1) as i64)
}

struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Reader { bytes, pos: 0 }
    }

    fn byte(&mut self) -> Result<u8, String> {
        let byte = self
            .bytes
            .get(self.pos)
            .copied()
            .ok_or_else(|| "truncated wire".to_string())?;
        self.pos += 1;
        Ok(byte)
    }

    fn uvarint(&mut self) -> Result<u64, String> {
        let mut value: u64 = 0;
        let mut shift = 0u32;
        loop {
            let byte = self.byte()?;
            if shift == 63 && byte > 1 {
                return Err("varint overflow".to_string());
            }
            value |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Ok(value);
            }
            shift += 7;
            if shift > 63 {
                return Err("varint overflow".to_string());
            }
        }
    }

    fn index(&mut self, what: &str) -> Result<u32, String> {
        let value = self.uvarint()?;
        u32::try_from(value).map_err(|_| format!("{what} index out of range"))
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], String> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or_else(|| "truncated wire".to_string())?;
        if end > self.bytes.len() {
            return Err("truncated wire".to_string());
        }
        let slice = &self.bytes[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn string_table(&mut self) -> Result<Vec<String>, String> {
        let count = self.index("table")? as usize;
        if count > self.bytes.len() - self.pos {
            return Err("table count exceeds the wire".to_string());
        }
        let mut table = Vec::with_capacity(count);
        for _ in 0..count {
            let len = self.index("string")? as usize;
            let slice = self.take(len)?;
            let text = std::str::from_utf8(slice).map_err(|_| "string is not UTF-8".to_string())?;
            table.push(text.to_string());
        }
        Ok(table)
    }

    fn value(
        &mut self,
        depth: usize,
        keys: &[String],
        strings: &[String],
        shapes: &[Vec<u32>],
    ) -> Result<Value, String> {
        if depth > MAX_DEPTH {
            return Err("nesting too deep".to_string());
        }
        let tag = self.byte()?;
        match tag {
            TAG_NULL => Ok(Value::Null),
            TAG_FALSE => Ok(Value::Bool(false)),
            TAG_TRUE => Ok(Value::Bool(true)),
            TAG_INT => {
                let raw = self.uvarint()?;
                Ok(Value::from(unzigzag(raw)))
            }
            TAG_UINT => {
                let raw = self.uvarint()?;
                Ok(Value::from(raw))
            }
            TAG_FLOAT => {
                let slice = self.take(8)?;
                let mut word = [0u8; 8];
                word.copy_from_slice(slice);
                let value = f64::from_le_bytes(word);
                Ok(serde_json::Number::from_f64(value)
                    .map(Value::Number)
                    .unwrap_or(Value::Null))
            }
            TAG_STRING => {
                let index = self.index("string")? as usize;
                let text = strings
                    .get(index)
                    .ok_or_else(|| "string index out of range".to_string())?;
                Ok(Value::String(text.clone()))
            }
            TAG_ARRAY => {
                let len = self.index("array")? as usize;
                if len > self.bytes.len() - self.pos {
                    return Err("array length exceeds the wire".to_string());
                }
                let mut items = Vec::with_capacity(len);
                for _ in 0..len {
                    items.push(self.value(depth + 1, keys, strings, shapes)?);
                }
                Ok(Value::Array(items))
            }
            TAG_OBJECT => {
                let shape_index = self.index("shape")? as usize;
                let shape = shapes
                    .get(shape_index)
                    .ok_or_else(|| "shape index out of range".to_string())?;
                let mut object = Map::new();
                for &key_index in shape {
                    let key = keys
                        .get(key_index as usize)
                        .ok_or_else(|| "key index out of range".to_string())?;
                    let item = self.value(depth + 1, keys, strings, shapes)?;
                    object.insert(key.clone(), item);
                }
                Ok(Value::Object(object))
            }
            _ => Err(format!("unknown value tag {tag:#04x}")),
        }
    }
}

/// Decode a `PSW1` wire back into the shaped tree it encodes. Provided
/// for the engine's differential tests and any in-Rust consumer; every
/// length is bounds-checked, so a malformed wire is an error, never a
/// panic.
pub fn decode(bytes: &[u8]) -> Result<Value, String> {
    if bytes.len() < 4 || &bytes[..4] != MAGIC {
        return Err("not a PSW1 wire".to_string());
    }
    let mut reader = Reader::new(&bytes[4..]);
    let keys = reader.string_table()?;
    let strings = reader.string_table()?;
    let shape_count = reader.index("shape table")? as usize;
    if shape_count > reader.bytes.len() - reader.pos {
        return Err("shape table count exceeds the wire".to_string());
    }
    let mut shapes = Vec::with_capacity(shape_count);
    for _ in 0..shape_count {
        let arity = reader.index("shape arity")? as usize;
        if arity > reader.bytes.len() - reader.pos {
            return Err("shape arity exceeds the wire".to_string());
        }
        let mut shape = Vec::with_capacity(arity);
        for _ in 0..arity {
            let key = reader.index("shape key")?;
            if key as usize >= keys.len() {
                return Err("shape key out of range".to_string());
            }
            shape.push(key);
        }
        shapes.push(shape);
    }
    let value = reader.value(0, &keys, &strings, &shapes)?;
    if reader.pos != reader.bytes.len() {
        return Err("trailing bytes after the value".to_string());
    }
    Ok(value)
}

// ---------------------------------------------------------------------------
// The encoder
// ---------------------------------------------------------------------------
//
// The engine runs the encode on its parser worker inside the parse call, so
// its cost is on the critical path of every binary parse: the traversal
// interns keys, values and shapes in one pass (recording the id sequence
// for the write pass), and the write pass touches no map at all. The
// tables are small direct-mapped caches plus open addressing — no
// general-purpose hasher is constructed per encode.

/// A direct-mapped cache of an interned string's id: one `u32` per slot
/// (id + 1, zero empty) checked against the owning table's entry, so a
/// hit is a sample-byte hash, an array read and a comparison — the full
/// bytes are never hashed on a hit. The cache is only a hint: entries
/// are verified by content, so slot collisions cost a fallback scan and
/// nothing else.
struct InternCache<const SLOTS: usize> {
    ids: [u32; SLOTS],
}

impl<const SLOTS: usize> InternCache<SLOTS> {
    fn new() -> Self {
        InternCache { ids: [0; SLOTS] }
    }

    #[inline]
    fn slot(text: &str) -> usize {
        let bytes = text.as_bytes();
        let key = (bytes.len() as u64)
            | ((bytes.first().copied().unwrap_or(0) as u64) << 8)
            | ((bytes.get(1).copied().unwrap_or(0) as u64) << 16)
            | ((bytes.last().copied().unwrap_or(0) as u64) << 24)
            | ((bytes.get(bytes.len() >> 1).copied().unwrap_or(0) as u64) << 32);
        // SplitMix-style finalizer: multiply, fold the high half in, mix
        // again, then fold — the plain multiply put six-letter keys in a
        // handful of slots because only its high bits were read.
        let mut mixed = key.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        mixed ^= mixed >> 32;
        mixed = mixed.wrapping_mul(0xBF58_476D_1CE4_E5B9);
        mixed ^= mixed >> 32;
        (mixed as usize) & (SLOTS - 1)
    }

    #[inline]
    fn get(&self, entries: &[&str], text: &str, slot: usize) -> Option<u32> {
        let cached = self.ids[slot];
        if cached != 0 {
            let id = cached - 1;
            if entries[id as usize] == text {
                return Some(id);
            }
        }
        None
    }

    #[inline]
    fn put(&mut self, slot: usize, id: u32) {
        self.ids[slot] = id + 1;
    }
}

/// A word-at-a-time content hash for the string table: the byte-at-a-time
/// FNV chain cost ~1 ns per byte on the long span strings (a padded slice
/// is hundreds of bytes), where the 8-byte loop is a fraction of that.
fn hash_bytes(bytes: &[u8]) -> u64 {
    let mut hash: u64 =
        0xcbf2_9ce4_8422_2325 ^ (bytes.len() as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    let mut chunks = bytes.chunks_exact(8);
    for chunk in &mut chunks {
        let mut word = [0u8; 8];
        word.copy_from_slice(chunk);
        hash ^= u64::from_le_bytes(word);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    let remainder = chunks.remainder();
    if !remainder.is_empty() {
        let mut word = [0u8; 8];
        word[..remainder.len()].copy_from_slice(remainder);
        hash ^= u64::from_le_bytes(word);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash ^ (hash >> 32)
}

/// The object keys: a tiny list (the schema names plus a grammar's capture
/// labels), interned by a direct-mapped cache and a linear scan.
struct KeyTable<'a> {
    entries: Vec<&'a str>,
    cache: InternCache<256>,
}

impl<'a> KeyTable<'a> {
    fn new() -> Self {
        KeyTable {
            entries: Vec::new(),
            cache: InternCache::new(),
        }
    }

    #[inline]
    fn intern(&mut self, text: &'a str) -> u32 {
        let slot = InternCache::<256>::slot(text);
        if let Some(id) = self.cache.get(&self.entries, text, slot) {
            return id;
        }
        let id = match self.entries.iter().position(|entry| *entry == text) {
            Some(index) => index as u32,
            None => {
                let id = self.entries.len() as u32;
                self.entries.push(text);
                id
            }
        };
        self.cache.put(slot, id);
        id
    }
}

/// The distinct string values: a direct-mapped cache in front of an
/// open-addressed table (FNV hash, linear probing, load factor <= 1/2).
struct StringTable<'a> {
    entries: Vec<&'a str>,
    hashes: Vec<u64>,
    slots: Vec<u32>,
    mask: usize,
    cache: InternCache<256>,
}

const EMPTY_SLOT: u32 = u32::MAX;

impl<'a> StringTable<'a> {
    fn new() -> Self {
        StringTable {
            entries: Vec::with_capacity(32),
            hashes: Vec::with_capacity(32),
            slots: vec![EMPTY_SLOT; 32],
            mask: 31,
            cache: InternCache::new(),
        }
    }

    fn grow(&mut self) {
        let capacity = self.slots.len() * 2;
        self.slots = vec![EMPTY_SLOT; capacity];
        self.mask = capacity - 1;
        for (index, &hash) in self.hashes.iter().enumerate() {
            let mut slot = (hash as usize) & self.mask;
            while self.slots[slot] != EMPTY_SLOT {
                slot = (slot + 1) & self.mask;
            }
            self.slots[slot] = index as u32;
        }
    }

    #[inline]
    fn intern(&mut self, text: &'a str) -> u32 {
        let cache_slot = InternCache::<256>::slot(text);
        if let Some(id) = self.cache.get(&self.entries, text, cache_slot) {
            return id;
        }
        let hash = hash_bytes(text.as_bytes());
        let mut slot = (hash as usize) & self.mask;
        loop {
            let entry = self.slots[slot];
            if entry == EMPTY_SLOT {
                break;
            }
            let index = entry as usize;
            if self.hashes[index] == hash && self.entries[index] == text {
                self.cache.put(cache_slot, entry);
                return entry;
            }
            slot = (slot + 1) & self.mask;
        }
        let id = self.entries.len() as u32;
        if (self.entries.len() + 1) * 2 > self.slots.len() {
            self.grow();
            let mut slot = (hash as usize) & self.mask;
            while self.slots[slot] != EMPTY_SLOT {
                slot = (slot + 1) & self.mask;
            }
            self.slots[slot] = id;
        } else {
            self.slots[slot] = id;
        }
        self.entries.push(text);
        self.hashes.push(hash);
        self.cache.put(cache_slot, id);
        id
    }
}

/// The distinct object shapes (key-id sequences in object key order).
struct ShapeTable {
    shapes: Vec<Vec<u32>>,
    cache: InternCache<256>,
}

impl ShapeTable {
    fn new() -> Self {
        ShapeTable {
            shapes: Vec::new(),
            cache: InternCache::new(),
        }
    }

    #[inline]
    fn intern(&mut self, ids: &[u32]) -> u32 {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for &id in ids {
            hash ^= u64::from(id);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        hash = (hash ^ ids.len() as u64).wrapping_mul(0x0000_0100_0000_01b3);
        let slot = hash as usize & 255;
        let cached = self.cache.ids[slot];
        if cached != 0 {
            let id = cached - 1;
            if self.shapes[id as usize].as_slice() == ids {
                return id;
            }
        }
        for (index, shape) in self.shapes.iter().enumerate() {
            if shape.as_slice() == ids {
                let id = index as u32;
                self.cache.ids[slot] = id + 1;
                return id;
            }
        }
        let id = self.shapes.len() as u32;
        self.shapes.push(ids.to_vec());
        self.cache.ids[slot] = id + 1;
        id
    }
}

/// The encoder's first pass over the tree: everywhere it will later write a
/// table index (a string id, an object's shape id) the id is recorded in
/// traversal order, so the write pass pops ids without a single lookup.
struct Encoder<'a> {
    keys: KeyTable<'a>,
    strings: StringTable<'a>,
    shapes: ShapeTable,
    shape_ids: Vec<u32>,
    string_ids: Vec<u32>,
}

impl<'a> Encoder<'a> {
    fn new() -> Self {
        Encoder {
            keys: KeyTable::new(),
            strings: StringTable::new(),
            shapes: ShapeTable::new(),
            shape_ids: Vec::new(),
            string_ids: Vec::new(),
        }
    }

    fn collect(&mut self, value: &'a Value) {
        match value {
            Value::Object(map) => {
                let arity = map.len();
                if arity <= 8 {
                    let mut ids = [0u32; 8];
                    for (slot, key) in ids.iter_mut().zip(map.keys()) {
                        *slot = self.keys.intern(key.as_str());
                    }
                    let shape = self.shapes.intern(&ids[..arity]);
                    self.shape_ids.push(shape);
                } else {
                    let ids: Vec<u32> = map
                        .keys()
                        .map(|key| self.keys.intern(key.as_str()))
                        .collect();
                    let shape = self.shapes.intern(&ids);
                    self.shape_ids.push(shape);
                }
                for item in map.values() {
                    self.collect(item);
                }
            }
            Value::Array(items) => {
                for item in items {
                    self.collect(item);
                }
            }
            Value::String(text) => {
                let id = self.strings.intern(text.as_str());
                self.string_ids.push(id);
            }
            _ => {}
        }
    }
}

/// Encode a shaped tree as a `PSW1` wire.
pub fn encode(value: &Value) -> Vec<u8> {
    let mut encoder = Encoder::new();
    encoder.collect(value);
    let table_bytes: usize = encoder
        .keys
        .entries
        .iter()
        .chain(encoder.strings.entries.iter())
        .map(|text| text.len() + 1)
        .sum();
    let mut out = Vec::with_capacity(16 + table_bytes);
    out.extend_from_slice(MAGIC);
    write_table(&encoder.keys.entries, &mut out);
    write_table(&encoder.strings.entries, &mut out);
    put_uvarint(encoder.shapes.shapes.len() as u64, &mut out);
    for shape in &encoder.shapes.shapes {
        put_uvarint(shape.len() as u64, &mut out);
        for id in shape {
            put_uvarint(u64::from(*id), &mut out);
        }
    }
    let mut cursors = (0usize, 0usize);
    write_value(
        value,
        &encoder.shape_ids,
        &encoder.string_ids,
        &mut cursors,
        &mut out,
    );
    debug_assert_eq!(cursors.0, encoder.shape_ids.len());
    debug_assert_eq!(cursors.1, encoder.string_ids.len());
    out
}

fn write_table(entries: &[&str], out: &mut Vec<u8>) {
    put_uvarint(entries.len() as u64, out);
    for entry in entries {
        put_uvarint(entry.len() as u64, out);
        out.extend_from_slice(entry.as_bytes());
    }
}

fn write_value(
    value: &Value,
    shape_ids: &[u32],
    string_ids: &[u32],
    cursors: &mut (usize, usize),
    out: &mut Vec<u8>,
) {
    match value {
        Value::Null => out.push(TAG_NULL),
        Value::Bool(false) => out.push(TAG_FALSE),
        Value::Bool(true) => out.push(TAG_TRUE),
        Value::Number(number) => {
            if let Some(int) = number.as_i64() {
                out.push(TAG_INT);
                put_uvarint(zigzag(int), out);
            } else if let Some(uint) = number.as_u64() {
                out.push(TAG_UINT);
                put_uvarint(uint, out);
            } else if let Some(float) = number.as_f64() {
                out.push(TAG_FLOAT);
                out.extend_from_slice(&float.to_le_bytes());
            } else {
                out.push(TAG_NULL);
            }
        }
        Value::String(_) => {
            out.push(TAG_STRING);
            put_uvarint(u64::from(string_ids[cursors.1]), out);
            cursors.1 += 1;
        }
        Value::Array(items) => {
            out.push(TAG_ARRAY);
            put_uvarint(items.len() as u64, out);
            for item in items {
                write_value(item, shape_ids, string_ids, cursors, out);
            }
        }
        Value::Object(map) => {
            out.push(TAG_OBJECT);
            put_uvarint(u64::from(shape_ids[cursors.0]), out);
            cursors.0 += 1;
            for item in map.values() {
                write_value(item, shape_ids, string_ids, cursors, out);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Direct AST encoder (rs#1189)
// ---------------------------------------------------------------------------
//
// The shaped tree can be encoded straight from the arena without building
// the `serde_json::Value` tree: the tables intern the same strings/keys/
// shapes in the same traversal order, and the write pass emits the same
// value stream — byte-identical to `encode(&ast_to_value(..))`.

struct AstEncoder<'a> {
    keys: KeyTable<'a>,
    strings: StringTable<'a>,
    shapes: ShapeTable,
    shape_ids: Vec<u32>,
    string_ids: Vec<u32>,
    /// The shape id of the five-key slice object every `InputRef`
    /// renders (`value, line, column, offset, length`), resolved on the
    /// first leaf: rs#1209 — a document with tens of thousands of leaves
    /// paid the five key interns and the shape intern per leaf.
    input_ref_shape: Option<u32>,
}

impl<'a> AstEncoder<'a> {
    fn new() -> Self {
        AstEncoder {
            keys: KeyTable::new(),
            strings: StringTable::new(),
            shapes: ShapeTable::new(),
            shape_ids: Vec::new(),
            string_ids: Vec::new(),
            input_ref_shape: None,
        }
    }

    fn collect_pairs(&mut self, pairs: &[(u32, AstNode)], arena: &'a AstArena, input: &'a str) {
        let ids: Vec<u32> = pairs
            .iter()
            .map(|(key_index, _)| self.keys.intern(arena.get_string(*key_index as usize)))
            .collect();
        let shape = self.shapes.intern(&ids);
        self.shape_ids.push(shape);
        for (_, value) in pairs {
            self.collect(value, arena, input);
        }
    }

    fn collect(&mut self, node: &AstNode, arena: &'a AstArena, input: &'a str) {
        match node {
            AstNode::Array { pool_index, length } => {
                let start = *pool_index as usize;
                for index in 0..*length as usize {
                    let item = arena.array_item_at(start, index);
                    self.collect(&item, arena, input);
                }
            }
            AstNode::Hash { pool_index, length } => {
                let start = *pool_index as usize;
                let len = *length as usize;
                if hash_has_duplicate_keys(arena, start, len) {
                    let pairs = deduped_hash_pairs(arena, start, len);
                    self.collect_pairs(&pairs, arena, input);
                    return;
                }
                if len <= 8 {
                    let mut ids = [0u32; 8];
                    for (slot, index) in ids.iter_mut().zip(0..len) {
                        let key_index = arena.hash_key_index_at(start, index);
                        *slot = self.keys.intern(arena.get_string(key_index as usize));
                    }
                    let shape = self.shapes.intern(&ids[..len]);
                    self.shape_ids.push(shape);
                } else {
                    let ids: Vec<u32> = (0..len)
                        .map(|index| {
                            let key_index = arena.hash_key_index_at(start, index);
                            self.keys.intern(arena.get_string(key_index as usize))
                        })
                        .collect();
                    let shape = self.shapes.intern(&ids);
                    self.shape_ids.push(shape);
                }
                for index in 0..len {
                    let value = arena.hash_item_at(start, index).1;
                    self.collect(&value, arena, input);
                }
            }
            AstNode::InputRef { offset, length } => {
                let shape = match self.input_ref_shape {
                    Some(shape) => shape,
                    None => {
                        let ids = [
                            self.keys.intern("value"),
                            self.keys.intern("line"),
                            self.keys.intern("column"),
                            self.keys.intern("offset"),
                            self.keys.intern("length"),
                        ];
                        let shape = self.shapes.intern(&ids);
                        self.input_ref_shape = Some(shape);
                        shape
                    }
                };
                self.shape_ids.push(shape);
                let offset = *offset as usize;
                let length = *length as usize;
                let value = input.get(offset..offset + length).unwrap_or_default();
                let id = self.strings.intern(value);
                self.string_ids.push(id);
            }
            AstNode::StringRef { pool_index } => {
                let id = self.strings.intern(arena.get_string(*pool_index as usize));
                self.string_ids.push(id);
            }
            _ => {}
        }
    }
}

fn hash_has_duplicate_keys(arena: &AstArena, pool_index: usize, length: usize) -> bool {
    for index in 0..length {
        let key = arena.hash_key_index_at(pool_index, index);
        for earlier in 0..index {
            if arena.hash_key_index_at(pool_index, earlier) == key {
                return true;
            }
        }
    }
    false
}

/// The hash's pairs with `serde_json::Map`'s duplicate-key behavior: the
/// first occurrence keeps its position, the last occurrence's value wins.
fn deduped_hash_pairs(arena: &AstArena, pool_index: usize, length: usize) -> Vec<(u32, AstNode)> {
    let mut pairs: Vec<(u32, AstNode)> = Vec::with_capacity(length);
    for index in 0..length {
        let (key, value) = arena.hash_pair_indexed_at(pool_index, index);
        if let Some(pos) = pairs.iter().position(|(existing, _)| *existing == key) {
            pairs[pos] = (key, value);
        } else {
            pairs.push((key, value));
        }
    }
    pairs
}

/// Encode a shaped tree as a `PSW1` wire directly from the arena — the
/// same bytes `encode(&ast_to_value(node, arena, input))` produces, with
/// no intermediate `Value` tree (rs#1189).
pub(crate) fn encode_ast(node: &AstNode, arena: &AstArena, input: &str) -> Vec<u8> {
    let lines = LineIndex::new(input);
    let mut encoder = AstEncoder::new();
    encoder.collect(node, arena, input);
    let table_bytes: usize = encoder
        .keys
        .entries
        .iter()
        .chain(encoder.strings.entries.iter())
        .map(|text| text.len() + 1)
        .sum();
    // The wire runs about 0.9-1.06x the input on the JSON corpus plus
    // the table entries; reserving both avoids repeated wasm reallocations.
    let mut out = Vec::with_capacity(16 + table_bytes + input.len() + 64);
    out.extend_from_slice(MAGIC);
    write_table(&encoder.keys.entries, &mut out);
    write_table(&encoder.strings.entries, &mut out);
    put_uvarint(encoder.shapes.shapes.len() as u64, &mut out);
    for shape in &encoder.shapes.shapes {
        put_uvarint(shape.len() as u64, &mut out);
        for id in shape {
            put_uvarint(u64::from(*id), &mut out);
        }
    }
    let mut writer = AstValueWriter {
        arena,
        input,
        lines: &lines,
        shape_ids: &encoder.shape_ids,
        string_ids: &encoder.string_ids,
        cursors: (0usize, 0usize),
        out,
    };
    writer.write(node);
    debug_assert_eq!(writer.cursors.0, encoder.shape_ids.len());
    debug_assert_eq!(writer.cursors.1, encoder.string_ids.len());
    writer.out
}

/// The write pass over the shaped AST: pops the table ids recorded by
/// [`AstEncoder::collect`] in the same traversal order and emits the
/// value stream (rs#1189).
struct AstValueWriter<'a> {
    arena: &'a AstArena,
    input: &'a str,
    lines: &'a LineIndex,
    shape_ids: &'a [u32],
    string_ids: &'a [u32],
    cursors: (usize, usize),
    out: Vec<u8>,
}

impl<'a> AstValueWriter<'a> {
    fn write(&mut self, node: &AstNode) {
        match node {
            AstNode::Nil => self.out.push(TAG_NULL),
            AstNode::Bool(false) => self.out.push(TAG_FALSE),
            AstNode::Bool(true) => self.out.push(TAG_TRUE),
            AstNode::Int(value) => {
                self.out.push(TAG_INT);
                put_uvarint(zigzag(*value), &mut self.out);
            }
            AstNode::Float(float) => {
                let value = Number::from_f64(*float)
                    .map(Value::Number)
                    .unwrap_or(Value::Null);
                write_value(
                    &value,
                    self.shape_ids,
                    self.string_ids,
                    &mut self.cursors,
                    &mut self.out,
                );
            }
            AstNode::StringRef { .. } => {
                self.out.push(TAG_STRING);
                put_uvarint(u64::from(self.string_ids[self.cursors.1]), &mut self.out);
                self.cursors.1 += 1;
            }
            AstNode::InputRef { offset, length } => {
                let offset = *offset as usize;
                let length = *length as usize;
                let value = self.input.get(offset..offset + length).unwrap_or_default();
                let (line, column) = self.lines.line_column(self.input, offset);
                let char_len = if value.is_ascii() {
                    value.len()
                } else {
                    value.chars().count()
                };
                self.out.push(TAG_OBJECT);
                put_uvarint(u64::from(self.shape_ids[self.cursors.0]), &mut self.out);
                self.cursors.0 += 1;
                self.out.push(TAG_STRING);
                put_uvarint(u64::from(self.string_ids[self.cursors.1]), &mut self.out);
                self.cursors.1 += 1;
                for number in [line, column, offset, char_len] {
                    self.out.push(TAG_INT);
                    put_uvarint(zigzag(number as i64), &mut self.out);
                }
            }
            AstNode::Array { pool_index, length } => {
                let start = *pool_index as usize;
                self.out.push(TAG_ARRAY);
                put_uvarint(*length as u64, &mut self.out);
                for index in 0..*length as usize {
                    let item = self.arena.array_item_at(start, index);
                    self.write(&item);
                }
            }
            AstNode::Hash { pool_index, length } => {
                let start = *pool_index as usize;
                let len = *length as usize;
                self.out.push(TAG_OBJECT);
                put_uvarint(u64::from(self.shape_ids[self.cursors.0]), &mut self.out);
                self.cursors.0 += 1;
                if hash_has_duplicate_keys(self.arena, start, len) {
                    let pairs = deduped_hash_pairs(self.arena, start, len);
                    for (_, value) in &pairs {
                        self.write(value);
                    }
                } else {
                    for index in 0..len {
                        let value = self.arena.hash_item_at(start, index).1;
                        self.write(&value);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parg::shape_json::ast_to_value;

    /// rs#1189: the direct AST encoder emits the same bytes as encoding
    /// the `Value` tree, across every value kind, non-ASCII slices,
    /// float edge cases and a duplicate-key hash.
    #[test]
    fn direct_ast_encoder_matches_the_value_encoder_byte_for_byte() {
        let input = "aé\nbé";
        let mut arena = AstArena::for_input(64);
        let pooled = arena.intern_string("pooled \"é\"\n\t\\");
        let array = arena.store_array(&[
            AstNode::Nil,
            AstNode::Bool(true),
            AstNode::Bool(false),
            AstNode::Int(-5),
            AstNode::Int(0),
            AstNode::Float(1.5),
            AstNode::Float(-0.0),
            AstNode::Float(f64::NAN),
            AstNode::Float(f64::INFINITY),
            pooled.clone(),
        ]);
        let empty_array = arena.store_array(&[]);
        let empty_hash = arena.store_hash(&[]);
        let duplicate_hash = arena.store_hash(&[
            (
                "dup",
                AstNode::InputRef {
                    offset: 0,
                    length: 1,
                },
            ),
            (
                "other",
                AstNode::InputRef {
                    offset: 1,
                    length: 2,
                },
            ),
            (
                "dup",
                AstNode::InputRef {
                    offset: 4,
                    length: 1,
                },
            ),
        ]);
        let node = AstNode::Array {
            pool_index: array.0,
            length: array.1,
        };
        let root = arena.store_array(&[
            node,
            AstNode::Array {
                pool_index: empty_array.0,
                length: empty_array.1,
            },
            AstNode::Hash {
                pool_index: empty_hash.0,
                length: empty_hash.1,
            },
            AstNode::Hash {
                pool_index: duplicate_hash.0,
                length: duplicate_hash.1,
            },
            AstNode::InputRef {
                offset: 1,
                length: 2,
            },
            AstNode::InputRef {
                offset: 4,
                length: 1,
            },
        ]);
        let root = AstNode::Array {
            pool_index: root.0,
            length: root.1,
        };
        let value = ast_to_value(&root, &arena, input);
        let expected = encode(&value);
        let direct = encode_ast(&root, &arena, input);
        assert_eq!(direct, expected);
        assert_eq!(decode(&direct).expect("direct wire decodes"), value);
    }
}
