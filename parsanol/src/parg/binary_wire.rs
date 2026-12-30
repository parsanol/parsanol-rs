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

use std::collections::HashMap;

use serde_json::{Map, Value};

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

/// First-seen table of strings, by content.
struct Table<'a> {
    entries: Vec<&'a str>,
    ids: HashMap<&'a str, u32>,
}

impl<'a> Table<'a> {
    fn new() -> Self {
        Table {
            entries: Vec::new(),
            ids: HashMap::new(),
        }
    }

    fn intern(&mut self, text: &'a str) -> u32 {
        if let Some(&id) = self.ids.get(text) {
            return id;
        }
        let id = self.entries.len() as u32;
        self.entries.push(text);
        self.ids.insert(text, id);
        id
    }
}

fn shape_hash(map: &Map<String, Value>) -> u64 {
    // FNV-1a over the key bytes with a separator: order-sensitive, and
    // cheap on the short schema names objects repeat.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for key in map.keys() {
        for &byte in key.as_bytes() {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        hash ^= 0xff;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn shape_matches(keys: &Table<'_>, shape: &[u32], map: &Map<String, Value>) -> bool {
    if shape.len() != map.len() {
        return false;
    }
    shape
        .iter()
        .zip(map.keys())
        .all(|(&id, key)| keys.entries[id as usize] == key.as_str())
}

/// The shape id for `map`'s keys, registering it on first sight.
fn intern_shape(
    keys: &Table<'_>,
    shapes: &mut Vec<Vec<u32>>,
    by_hash: &mut HashMap<u64, Vec<u32>>,
    map: &Map<String, Value>,
) -> u32 {
    let hash = shape_hash(map);
    if let Some(candidates) = by_hash.get(&hash) {
        for &id in candidates {
            if shape_matches(keys, &shapes[id as usize], map) {
                return id;
            }
        }
    }
    let id = shapes.len() as u32;
    let shape: Vec<u32> = map.keys().map(|key| keys.ids[key.as_str()]).collect();
    shapes.push(shape);
    by_hash.entry(hash).or_default().push(id);
    id
}

fn lookup_shape(
    keys: &Table<'_>,
    shapes: &[Vec<u32>],
    by_hash: &HashMap<u64, Vec<u32>>,
    map: &Map<String, Value>,
) -> u32 {
    let hash = shape_hash(map);
    let candidates = by_hash
        .get(&hash)
        .expect("collect registered every object's shape");
    for &id in candidates {
        if shape_matches(keys, &shapes[id as usize], map) {
            return id;
        }
    }
    unreachable!("collect registered every object's shape");
}

/// Encode a shaped tree as a `PSW1` wire.
pub fn encode(value: &Value) -> Vec<u8> {
    let mut keys: Table<'_> = Table::new();
    let mut strings: Table<'_> = Table::new();
    let mut shapes: Vec<Vec<u32>> = Vec::new();
    let mut by_hash: HashMap<u64, Vec<u32>> = HashMap::new();
    collect(value, &mut keys, &mut strings, &mut shapes, &mut by_hash);
    let mut out = Vec::with_capacity(64 + value_node_count(value) * 3);
    out.extend_from_slice(MAGIC);
    write_table(&keys.entries, &mut out);
    write_table(&strings.entries, &mut out);
    put_uvarint(shapes.len() as u64, &mut out);
    for shape in &shapes {
        put_uvarint(shape.len() as u64, &mut out);
        for id in shape {
            put_uvarint(u64::from(*id), &mut out);
        }
    }
    write_value(value, &keys, &strings, &shapes, &by_hash, &mut out);
    out
}

fn value_node_count(value: &Value) -> usize {
    match value {
        Value::Array(items) => 1 + items.iter().map(value_node_count).sum::<usize>(),
        Value::Object(map) => 1 + map.values().map(value_node_count).sum::<usize>(),
        _ => 1,
    }
}

fn write_table(entries: &[&str], out: &mut Vec<u8>) {
    put_uvarint(entries.len() as u64, out);
    for entry in entries {
        put_uvarint(entry.len() as u64, out);
        out.extend_from_slice(entry.as_bytes());
    }
}

fn collect<'a>(
    value: &'a Value,
    keys: &mut Table<'a>,
    strings: &mut Table<'a>,
    shapes: &mut Vec<Vec<u32>>,
    by_hash: &mut HashMap<u64, Vec<u32>>,
) {
    match value {
        Value::Object(map) => {
            for key in map.keys() {
                keys.intern(key.as_str());
            }
            intern_shape(keys, shapes, by_hash, map);
            for item in map.values() {
                collect(item, keys, strings, shapes, by_hash);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect(item, keys, strings, shapes, by_hash);
            }
        }
        Value::String(text) => {
            strings.intern(text.as_str());
        }
        _ => {}
    }
}

fn write_value(
    value: &Value,
    keys: &Table<'_>,
    strings: &Table<'_>,
    shapes: &[Vec<u32>],
    by_hash: &HashMap<u64, Vec<u32>>,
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
        Value::String(text) => {
            out.push(TAG_STRING);
            put_uvarint(u64::from(strings.ids[text.as_str()]), out);
        }
        Value::Array(items) => {
            out.push(TAG_ARRAY);
            put_uvarint(items.len() as u64, out);
            for item in items {
                write_value(item, keys, strings, shapes, by_hash, out);
            }
        }
        Value::Object(map) => {
            out.push(TAG_OBJECT);
            let shape = lookup_shape(keys, shapes, by_hash, map);
            put_uvarint(u64::from(shape), out);
            for item in map.values() {
                write_value(item, keys, strings, shapes, by_hash, out);
            }
        }
    }
}
