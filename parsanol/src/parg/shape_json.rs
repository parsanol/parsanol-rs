//! The shaped-tree wire renderers (rs#1189): the `serde_json::Value` tree,
//! the direct AST→JSON text writer, and the O(log n) line/column index
//! every slice leaf carries.
//!
//! The JSON text the wasm binding returns for a shape used to be built in
//! two materialized steps — the shaped AST converted to a
//! `serde_json::Value` tree (`ast_to_value`), then that tree serialized to
//! text (`serde_json::to_string`). The direct writer emits the exact same
//! bytes straight from the shaped AST: one pass over the arena, no
//! intermediate `Value` objects, no per-object `Map`, and the line/column
//! index built once per tree.

use crate::portable::ast::AstNode;
use crate::portable::AstArena;
use serde_json::Value;

/// The wire's line/column at a byte offset: line counts newlines,
/// column counts CHARACTERS since the last one — the guide's Slice
/// contract (offsets stay bytes; the Ruby engine's slice.rb is the
/// reference arithmetic).
///
/// A shape renders one slice object per `InputRef` leaf, and the naive
/// per-leaf scan (`input[..offset]`) is O(offset): across a 281 KB
/// document with 9,893 shaped leaves that is ~1.4 GB of scanning
/// (rs#1176 measured the quadratic term dominating both the native and
/// wasm shape lanes: 0.26 -> 20.6 us/B from 13 KB to 281 KB). One
/// index per rendered tree — newline positions plus, only for
/// non-ASCII input, UTF-8 continuation-byte positions — makes every
/// lookup O(log n) with the identical wire values.
pub(crate) struct LineIndex {
    newlines: Vec<usize>,
    continuations: Vec<usize>,
    ascii: bool,
}

impl LineIndex {
    pub(crate) fn new(input: &str) -> Self {
        // rs#1209: two word-at-a-time passes replace the byte-at-a-time
        // branch loop (which cost ~2 cycles per byte — a third of a
        // millisecond on the 281 KB document, and a fixed per-call cost
        // on every small document): `is_ascii` checks a machine word at a
        // time, and the newline scan tests eight bytes per iteration with
        // the classic `(x - 0x01..) & !x & 0x80..` zero-byte mask.
        let bytes = input.as_bytes();
        let ascii = bytes.is_ascii();
        let mut newlines = Vec::new();
        let mut index = 0usize;
        while index + 8 <= bytes.len() {
            let mut chunk = [0u8; 8];
            chunk.copy_from_slice(&bytes[index..index + 8]);
            let word = u64::from_le_bytes(chunk);
            let x = word ^ 0x0A0A_0A0A_0A0A_0A0A;
            let mut mask = x.wrapping_sub(0x0101_0101_0101_0101) & !x & 0x8080_8080_8080_8080;
            while mask != 0 {
                newlines.push(index + (mask.trailing_zeros() as usize >> 3));
                mask &= mask - 1;
            }
            index += 8;
        }
        while index < bytes.len() {
            if bytes[index] == b'\n' {
                newlines.push(index);
            }
            index += 1;
        }
        let continuations = if ascii {
            Vec::new()
        } else {
            bytes
                .iter()
                .enumerate()
                .filter(|(_, &byte)| byte & 0xC0 == 0x80)
                .map(|(index, _)| index)
                .collect()
        };
        Self {
            newlines,
            continuations,
            ascii,
        }
    }

    #[inline]
    pub(crate) fn line_column(&self, input: &str, offset: usize) -> (usize, usize) {
        let offset = offset.min(input.len());
        // Newlines strictly before `offset`: a newline at `offset` starts the
        // line the offset is reported on, not the previous one (the old
        // `input[..offset].matches('\n').count()`).
        let line_index = self.newlines.partition_point(|&newline| newline < offset);
        let line = line_index + 1;
        let line_start = if line_index == 0 {
            0
        } else {
            self.newlines[line_index - 1] + 1
        };
        let column = if self.ascii {
            offset - line_start + 1
        } else {
            // UTF-8: characters = bytes minus continuation bytes.
            let before_start = self
                .continuations
                .partition_point(|&position| position < line_start);
            let before_offset = self
                .continuations
                .partition_point(|&position| position < offset);
            (offset - line_start) - (before_offset - before_start) + 1
        };
        (line, column)
    }
}

/// The shaped AST as a `serde_json::Value` tree (the public Rust return
/// type of `PargArtifact::parse_shape`).
pub(crate) fn ast_to_value(node: &AstNode, arena: &AstArena, input: &str) -> Value {
    let lines = LineIndex::new(input);
    ast_to_value_indexed(node, arena, input, &lines)
}

pub(crate) fn ast_to_value_indexed(
    node: &AstNode,
    arena: &AstArena,
    input: &str,
    lines: &LineIndex,
) -> Value {
    match node {
        AstNode::Nil => Value::Null,
        AstNode::Bool(b) => Value::Bool(*b),
        AstNode::Int(n) => (*n).into(),
        AstNode::Float(f) => serde_json::Number::from_f64(*f)
            .map(Value::Number)
            .unwrap_or(Value::Null),
        AstNode::StringRef { pool_index } => {
            Value::String(arena.get_string(*pool_index as usize).to_string())
        }
        AstNode::InputRef { offset, length } => {
            let offset = *offset as usize;
            let length = *length as usize;
            let value = input.get(offset..offset + length).unwrap_or_default();
            let (line, column) = lines.line_column(input, offset);
            // Wire contract (Slice parity): offsets are byte positions,
            // line/column are character counts, length is the
            // character count (content.size).
            serde_json::json!({
                "value": value,
                "line": line,
                "column": column,
                "offset": offset,
                "length": value.chars().count(),
            })
        }
        AstNode::Array { pool_index, length } => {
            let start = *pool_index as usize;
            let mut items = Vec::with_capacity(*length as usize);
            for index in 0..*length as usize {
                let item = arena.array_item_at(start, index);
                items.push(ast_to_value_indexed(&item, arena, input, lines));
            }
            Value::Array(items)
        }
        AstNode::Hash { pool_index, length } => {
            let start = *pool_index as usize;
            let mut object = serde_json::Map::new();
            for index in 0..*length as usize {
                let (key, value) = arena.hash_item_at(start, index);
                object.insert(
                    key.to_string(),
                    ast_to_value_indexed(&value, arena, input, lines),
                );
            }
            Value::Object(object)
        }
    }
}

/// Render a shaped tree as the shape's JSON text directly from the AST —
/// the same bytes `serde_json::to_string(&ast_to_value(..))` produces
/// (object key order and duplicate-key first-position/last-value
/// semantics included), without materializing the `Value` tree.
pub(crate) fn shape_json(node: &AstNode, arena: &AstArena, input: &str) -> String {
    let lines = LineIndex::new(input);
    // The shape wire runs about 2.5-2.8x the input on the JSON corpus;
    // reserving 3x avoids the wasm allocator's large realloc+copy on growth.
    let mut out = String::with_capacity(input.len().saturating_mul(3) + 64);
    write_shape_json(node, arena, input, &lines, &mut out);
    out
}

pub(crate) fn write_shape_json(
    node: &AstNode,
    arena: &AstArena,
    input: &str,
    lines: &LineIndex,
    out: &mut String,
) {
    use std::fmt::Write as _;
    match node {
        AstNode::Nil => out.push_str("null"),
        AstNode::Bool(true) => out.push_str("true"),
        AstNode::Bool(false) => out.push_str("false"),
        AstNode::Int(n) => {
            let _ = write!(out, "{n}");
        }
        AstNode::Float(f) => match serde_json::Number::from_f64(*f) {
            Some(number) => {
                let _ = write!(out, "{number}");
            }
            None => out.push_str("null"),
        },
        AstNode::StringRef { pool_index } => {
            write_json_string(arena.get_string(*pool_index as usize), out);
        }
        AstNode::InputRef { offset, length } => {
            let offset = *offset as usize;
            let length = *length as usize;
            let value = input.get(offset..offset + length).unwrap_or_default();
            let (line, column) = lines.line_column(input, offset);
            let char_len = if value.is_ascii() {
                value.len()
            } else {
                value.chars().count()
            };
            out.push_str("{\"value\":");
            write_json_string(value, out);
            let _ = write!(
                out,
                ",\"line\":{line},\"column\":{column},\"offset\":{offset},\"length\":{char_len}}}"
            );
        }
        AstNode::Array { pool_index, length } => {
            let start = *pool_index as usize;
            out.push('[');
            for index in 0..*length as usize {
                if index > 0 {
                    out.push(',');
                }
                let item = arena.array_item_at(start, index);
                write_shape_json(&item, arena, input, lines, out);
            }
            out.push(']');
        }
        AstNode::Hash { pool_index, length } => {
            let start = *pool_index as usize;
            let len = *length as usize;
            // The Value path (an IndexMap) collapses duplicate keys to the
            // first key's position with the last value; a shaped hash is
            // normally duplicate-free, so check and only fall back for the
            // rare hash that carries a duplicate.
            let mut duplicate = false;
            for index in 0..len {
                let key_index = arena.hash_key_index_at(start, index);
                for earlier in 0..index {
                    if arena.hash_key_index_at(start, earlier) == key_index {
                        duplicate = true;
                        break;
                    }
                }
                if duplicate {
                    break;
                }
            }
            if duplicate {
                let value = ast_to_value_indexed(node, arena, input, lines);
                out.push_str(&serde_json::to_string(&value).expect("a shape value serializes"));
                return;
            }
            out.push('{');
            for index in 0..len {
                if index > 0 {
                    out.push(',');
                }
                let key_index = arena.hash_key_index_at(start, index);
                write_json_string(arena.get_string(key_index as usize), out);
                out.push(':');
                let value = arena.hash_item_at(start, index).1;
                write_shape_json(&value, arena, input, lines, out);
            }
            out.push('}');
        }
    }
}

/// Write a JSON string literal exactly as `serde_json` escapes it: quotes,
/// backslashes and control bytes take their short escapes (`\b \t \n \f
/// \r`) or `\u00xx` with lowercase hex; every other byte (including
/// non-ASCII UTF-8) is copied verbatim.
fn write_json_string(s: &str, out: &mut String) {
    out.push('"');
    let bytes = s.as_bytes();
    let mut start = 0;
    for (index, &byte) in bytes.iter().enumerate() {
        let escape = match byte {
            b'"' => "\\\"",
            b'\\' => "\\\\",
            0x08 => "\\b",
            0x09 => "\\t",
            0x0a => "\\n",
            0x0c => "\\f",
            0x0d => "\\r",
            byte if byte < 0x20 => {
                if index > start {
                    out.push_str(&s[start..index]);
                }
                const HEX: &[u8; 16] = b"0123456789abcdef";
                out.push_str("\\u00");
                out.push(HEX[(byte >> 4) as usize] as char);
                out.push(HEX[(byte & 0x0f) as usize] as char);
                start = index + 1;
                continue;
            }
            _ => continue,
        };
        if index > start {
            out.push_str(&s[start..index]);
        }
        out.push_str(escape);
        start = index + 1;
    }
    if start < bytes.len() {
        out.push_str(&s[start..]);
    }
    out.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_string_escaping_matches_serde_json_for_every_byte() {
        let mut text = String::new();
        for byte in 0u8..=0x7f {
            text.push(byte as char);
        }
        text.push('\u{2028}');
        text.push('\u{00e9}');
        text.push('\u{1f600}');
        let mut out = String::new();
        write_json_string(&text, &mut out);
        assert_eq!(out, serde_json::to_string(&text).unwrap());
    }

    #[test]
    fn direct_writer_matches_the_value_serializer_on_representative_nodes() {
        let input = "{\"a\": \"x\\nA\", \"b\": [1, -2, 3.5, true, false, null], \"c\": \"\u{00e9}\u{1f600}\"}";
        let mut arena = AstArena::for_input(input.len().max(64));
        let string = arena.intern_string("pooled: \"text\"\n\t\\");
        let array = arena.store_array(&[string.clone(), AstNode::Nil, AstNode::Int(-7)]);
        let hash = arena.store_hash(&[
            ("first", string.clone()),
            (
                "array",
                AstNode::Array {
                    pool_index: array.0,
                    length: array.1,
                },
            ),
            (
                "leaf",
                AstNode::InputRef {
                    offset: 1,
                    length: 4,
                },
            ),
        ]);
        let node = AstNode::Hash {
            pool_index: hash.0,
            length: hash.1,
        };
        let direct = shape_json(&node, &arena, input);
        let via_value = serde_json::to_string(&ast_to_value_indexed(
            &node,
            &arena,
            input,
            &LineIndex::new(input),
        ))
        .unwrap();
        assert_eq!(direct, via_value);
    }

    #[test]
    fn line_index_matches_the_byte_loop_across_lengths_and_bytes() {
        // rs#1209: the SWAR newline scan + is_ascii decide exactly what
        // the byte-at-a-time loop did, at every alignment (0..=17 bytes
        // around the eight-byte word) and with non-ASCII continuations.
        let mut inputs: Vec<String> = vec![
            String::new(),
            "x".to_string(),
            "abc\ndef\n\nghi".to_string(),
            "é\n中\n😀 x\ny".to_string(),
            "\n\n\n\n\n\n\n\n\n\n\n".to_string(),
            "\u{00e9}".repeat(9),
        ];
        for length in 0..=17 {
            let mut text = String::new();
            for index in 0..length {
                text.push(if index == length / 2 { '\n' } else { 'a' });
            }
            inputs.push(text);
        }
        for input in inputs {
            let index = LineIndex::new(&input);
            // Reference: the byte loop the SWAR scan replaced.
            let mut newlines = Vec::new();
            let mut continuations = Vec::new();
            let mut ascii = true;
            for (offset, &byte) in input.as_bytes().iter().enumerate() {
                if byte == b'\n' {
                    newlines.push(offset);
                } else if byte >= 0x80 {
                    ascii = false;
                    if byte & 0xC0 == 0x80 {
                        continuations.push(offset);
                    }
                }
            }
            assert_eq!(index.newlines, newlines, "newlines for {input:?}");
            assert_eq!(
                index.continuations, continuations,
                "continuations for {input:?}"
            );
            assert_eq!(index.ascii, ascii, "ascii for {input:?}");
            for offset in 0..=input.len() {
                let (line, column) = index.line_column(&input, offset);
                let line_count = newlines.partition_point(|&newline| newline < offset);
                let expected_line = line_count + 1;
                let line_start = if line_count == 0 {
                    0
                } else {
                    newlines[line_count - 1] + 1
                };
                let expected_column = if ascii {
                    offset - line_start + 1
                } else {
                    // bytes minus the UTF-8 continuation bytes in between
                    let skipped = continuations.partition_point(|&position| position < offset)
                        - continuations.partition_point(|&position| position < line_start);
                    (offset - line_start) - skipped + 1
                };
                assert_eq!(
                    (line, column),
                    (expected_line, expected_column),
                    "line/column at {offset} for {input:?}"
                );
            }
        }
    }

    #[test]
    fn direct_writer_matches_the_value_serializer_for_duplicate_hash_keys() {
        let input = "abc";
        let mut arena = AstArena::for_input(64);
        let hash = arena.store_hash(&[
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
                    length: 1,
                },
            ),
            (
                "dup",
                AstNode::InputRef {
                    offset: 2,
                    length: 1,
                },
            ),
        ]);
        let node = AstNode::Hash {
            pool_index: hash.0,
            length: hash.1,
        };
        let direct = shape_json(&node, &arena, input);
        let via_value = serde_json::to_string(&ast_to_value_indexed(
            &node,
            &arena,
            input,
            &LineIndex::new(input),
        ))
        .unwrap();
        assert_eq!(direct, via_value);
    }
}
