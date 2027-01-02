//! A compact MessagePack decoder for the packed artifact's index and
//! body blocks (rs#1209).
//!
//! The packed format v2 encodes its index and its body blocks as
//! MessagePack of a `serde_json::Value` tree (`packed::pack`). The load
//! path used `rmp_serde::from_slice::<Value>` for both, which pulls the
//! generic `Deserializer::any_inner` monomorphization family into the
//! wasm cold-start code: a dozen instantiations compiled with Liftoff on
//! the first packed load (rs#1209: ~66 KiB of wasm body, the largest
//! single term of the cold load). Decoding into `Value` needs no serde
//! visitor generics — the wire is a closed set of tags — so this module
//! walks it directly in one small non-generic function.
//!
//! The produced tree is the one `rmp_serde::from_slice::<Value>`
//! produces: integers become `serde_json::Number`s (i64/u64), floats
//! f64 (a non-finite float becomes `Null`, as `Number::from_f64` does),
//! strings and containers map to `String`/`Array`/`Object` in first-key
//! order, and a `{"$serde_json::private::Number": "<digits>"}` map —
//! how a build with `serde_json`'s `arbitrary_precision` feature spells
//! a number — decodes to that number, so an artifact packed by the wasm
//! build loads identically in every Rust build.
//!
//! `packed::pack` keeps encoding with `rmp_serde`; nothing here changes
//! the bytes on the wire.

use serde::de::value::BorrowedStrDeserializer;
use serde::de::{
    self, Deserialize, DeserializeSeed, EnumAccess, MapAccess, SeqAccess, VariantAccess, Visitor,
};
use serde::Deserializer;
use serde_json::{Map, Number, Value};

/// The nesting depth rmp-serde's decoder allows by default.
const MAX_DEPTH: usize = 1024;

/// The key `serde_json` uses for a number under `arbitrary_precision`.
const NUMBER_TOKEN: &str = "$serde_json::private::Number";

/// Decode one MessagePack value into a `serde_json::Value`.
///
/// Bytes after the value are ignored (rmp-serde's `from_slice` does not
/// require the input to end at the value). A malformed input, an
/// unsupported tag (extension, binary) or nesting past [`MAX_DEPTH`]
/// is an error.
pub(crate) fn decode_value(bytes: &[u8]) -> Result<Value, ()> {
    let mut decoder = Decoder { bytes, pos: 0 };
    decoder.value(0)
}

struct Decoder<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl Decoder<'_> {
    #[inline]
    fn byte(&mut self) -> Result<u8, ()> {
        let byte = *self.bytes.get(self.pos).ok_or(())?;
        self.pos += 1;
        Ok(byte)
    }

    #[inline]
    fn take(&mut self, len: usize) -> Result<&[u8], ()> {
        let end = self.pos.checked_add(len).ok_or(())?;
        let slice = self.bytes.get(self.pos..end).ok_or(())?;
        self.pos = end;
        Ok(slice)
    }

    fn be_u16(&mut self) -> Result<u16, ()> {
        let bytes = self.take(2)?;
        Ok(u16::from_be_bytes([bytes[0], bytes[1]]))
    }

    fn be_u32(&mut self) -> Result<u32, ()> {
        let bytes = self.take(4)?;
        Ok(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn be_u64(&mut self) -> Result<u64, ()> {
        let bytes = self.take(8)?;
        let mut array = [0u8; 8];
        array.copy_from_slice(bytes);
        Ok(u64::from_be_bytes(array))
    }

    fn string(&mut self, len: usize) -> Result<String, ()> {
        let bytes = self.take(len)?;
        std::str::from_utf8(bytes)
            .map(str::to_owned)
            .map_err(|_| ())
    }

    fn array(&mut self, len: usize, depth: usize) -> Result<Value, ()> {
        let mut items = Vec::with_capacity(len.min(self.bytes.len() - self.pos));
        for _ in 0..len {
            items.push(self.value(depth + 1)?);
        }
        Ok(Value::Array(items))
    }

    fn map(&mut self, len: usize, depth: usize) -> Result<Value, ()> {
        // The arbitrary-precision number spelling: a one-entry map keyed
        // by the serde_json private token, whose value is the decimal
        // text. `Number` re-reads the text through serde_json's own
        // number parser, so the digits and the sign are kept verbatim.
        let mut map = Map::with_capacity(len);
        for index in 0..len {
            let key = match self.value(depth + 1)? {
                Value::String(key) => key,
                // rmp-serde decodes a Value map through `deserialize_any`
                // and serde_json's Map keys are strings; a non-string key
                // is not a valid envelope either way.
                _ => return Err(()),
            };
            let value = self.value(depth + 1)?;
            if index == 0 && key == NUMBER_TOKEN {
                if let Value::String(digits) = &value {
                    // Parse the digits directly: routing this through
                    // `serde_json::from_str` pulled serde_json's text
                    // deserializer monomorphization into the wasm load
                    // path (~3 KiB of lazily compiled body for a
                    // dozen small integers in the index).
                    return Ok(Value::Number(value_number_from_digits(digits).ok_or(())?));
                }
            }
            map.insert(key, value);
        }
        Ok(Value::Object(map))
    }

    fn value(&mut self, depth: usize) -> Result<Value, ()> {
        if depth >= MAX_DEPTH {
            return Err(());
        }
        let tag = self.byte()?;
        match tag {
            // positive fixint
            0x00..=0x7f => Ok(Value::Number(Number::from(u64::from(tag)))),
            // fixmap
            0x80..=0x8f => self.map(usize::from(tag & 0x0f), depth),
            // fixarray
            0x90..=0x9f => self.array(usize::from(tag & 0x0f), depth),
            // fixstr
            0xa0..=0xbf => self.string(usize::from(tag & 0x1f)).map(Value::String),
            0xc0 => Ok(Value::Null),
            0xc2 => Ok(Value::Bool(false)),
            0xc3 => Ok(Value::Bool(true)),
            // float 32 / 64
            0xca => Ok(float_value(f64::from(f32::from_bits(self.be_u32()?)))),
            0xcb => Ok(float_value(f64::from_bits(self.be_u64()?))),
            // uint 8/16/32/64
            0xcc => Ok(Value::Number(Number::from(u64::from(self.byte()?)))),
            0xcd => Ok(Value::Number(Number::from(u64::from(self.be_u16()?)))),
            0xce => Ok(Value::Number(Number::from(u64::from(self.be_u32()?)))),
            0xcf => Ok(Value::Number(Number::from(self.be_u64()?))),
            // int 8/16/32/64
            0xd0 => Ok(Value::Number(Number::from(i64::from(self.byte()? as i8)))),
            0xd1 => Ok(Value::Number(Number::from(
                i64::from(self.be_u16()? as i16),
            ))),
            0xd2 => Ok(Value::Number(Number::from(
                i64::from(self.be_u32()? as i32),
            ))),
            0xd3 => Ok(Value::Number(Number::from(self.be_u64()? as i64))),
            // str 8/16/32
            0xd9 => {
                let len = usize::from(self.byte()?);
                self.string(len).map(Value::String)
            }
            0xda => {
                let len = usize::from(self.be_u16()?);
                self.string(len).map(Value::String)
            }
            0xdb => {
                let len = self.be_u32()? as usize;
                self.string(len).map(Value::String)
            }
            // array 16/32
            0xdc => {
                let len = usize::from(self.be_u16()?);
                self.array(len, depth)
            }
            0xdd => {
                let len = self.be_u32()? as usize;
                self.array(len, depth)
            }
            // map 16/32
            0xde => {
                let len = usize::from(self.be_u16()?);
                self.map(len, depth)
            }
            0xdf => {
                let len = self.be_u32()? as usize;
                self.map(len, depth)
            }
            // negative fixint
            0xe0..=0xff => Ok(Value::Number(Number::from(i64::from(tag as i8)))),
            // bin, ext and the reserved tag never appear in a Value tree
            0xc1 | 0xc4..=0xc9 | 0xd4..=0xd8 => Err(()),
        }
    }
}

/// `Number::from_f64` maps a non-finite float to `Null` (serde_json's
/// `ValueVisitor::visit_f64` behavior).
#[inline]
fn float_value(value: f64) -> Value {
    Number::from_f64(value).map_or(Value::Null, Value::Number)
}

/// Parse the decimal digits of an arbitrary-precision number into a
/// `serde_json::Number` without going through serde_json's text
/// deserializer.
fn value_number_from_digits(digits: &str) -> Option<Number> {
    let float_spelling = digits.bytes().any(|b| matches!(b, b'.' | b'e' | b'E'));
    if !float_spelling {
        if let Ok(value) = digits.parse::<u64>() {
            return Some(Number::from(value));
        }
        if let Ok(value) = digits.parse::<i64>() {
            return Some(Number::from(value));
        }
    }
    let value = digits.parse::<f64>().ok()?;
    if !value.is_finite() {
        return None;
    }
    Number::from_f64(value)
}

// ---------------------------------------------------------------------
// Direct deserialization of a `serde::Deserialize` value from a
// MessagePack block (rs#1209).
//
// The grammar block of a packed artifact is MessagePack of the JSON
// grammar `Value`. Decoding it into a `serde_json::Value` tree first
// (with the `preserve_order` IndexMap maps and the `arbitrary_precision`
// number maps the wasm build writes) and then deserializing `Grammar`
// from that tree was the dominant term of the warm packed first parse
// (~83 us on the JSON artifact). This reader walks the same bytes
// straight into the target's serde `Deserialize` impl: no intermediate
// tree, no per-number `String`, borrowed strings.
//
// The wire is the one `packed::pack` writes (a `serde_json::Value`
// encoded by `rmp_serde`): maps carry string keys; a number written by
// an `arbitrary_precision` build is the one-entry map
// `{"$serde_json::private::Number": "<digits>"}`, parsed here with the
// same integer/float acceptance `serde_json`'s arbitrary-precision
// `Number` has; plain MessagePack integers/floats (what a native
// build's `Value` encodes) are accepted too.
// ---------------------------------------------------------------------

/// Deserialize `T` straight from a MessagePack block.
pub(crate) fn deserialize<'de, T: Deserialize<'de>>(
    bytes: &'de [u8],
) -> Result<T, serde_json::Error> {
    let mut reader = Reader {
        bytes,
        pos: 0,
        depth: 0,
    };
    T::deserialize(&mut reader)
}

/// Whether `haystack` contains `needle`.
pub(crate) fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    let first = needle[0];
    let mut index = 0;
    while let Some(offset) = haystack[index..].iter().position(|&byte| byte == first) {
        let at = index + offset;
        if at + needle.len() > haystack.len() {
            return false;
        }
        if &haystack[at..at + needle.len()] == needle {
            return true;
        }
        index = at + 1;
    }
    false
}

type Error = serde_json::Error;

/// A decoded MessagePack number.
enum Num {
    U(u64),
    I(i64),
    F(f64),
}

struct Reader<'de> {
    bytes: &'de [u8],
    pos: usize,
    depth: usize,
}

impl<'de> Reader<'de> {
    #[inline]
    fn peek(&self) -> Result<u8, Error> {
        self.bytes
            .get(self.pos)
            .copied()
            .ok_or_else(|| de::Error::custom("truncated messagepack value"))
    }

    #[inline]
    fn take(&mut self, len: usize) -> Result<&'de [u8], Error> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or_else(|| de::Error::custom("messagepack length overflow"))?;
        let slice = self
            .bytes
            .get(self.pos..end)
            .ok_or_else(|| de::Error::custom("truncated messagepack value"))?;
        self.pos = end;
        Ok(slice)
    }

    fn be_u16(&mut self) -> Result<u16, Error> {
        let bytes = self.take(2)?;
        Ok(u16::from_be_bytes([bytes[0], bytes[1]]))
    }

    fn be_u32(&mut self) -> Result<u32, Error> {
        let bytes = self.take(4)?;
        Ok(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn be_u64(&mut self) -> Result<u64, Error> {
        let bytes = self.take(8)?;
        let mut array = [0u8; 8];
        array.copy_from_slice(bytes);
        Ok(u64::from_be_bytes(array))
    }

    #[inline]
    fn enter(&mut self) -> Result<(), Error> {
        if self.depth >= MAX_DEPTH {
            return Err(de::Error::custom("messagepack nesting too deep"));
        }
        self.depth += 1;
        Ok(())
    }

    #[inline]
    fn leave(&mut self) {
        self.depth -= 1;
    }

    /// Read a string header and its bytes as a borrowed `&str`.
    fn read_str(&mut self) -> Result<&'de str, Error> {
        let tag = self.peek()?;
        self.pos += 1;
        let len = match tag {
            0xa0..=0xbf => usize::from(tag & 0x1f),
            0xd9 => usize::from(self.byte()?),
            0xda => usize::from(self.be_u16()?),
            0xdb => self.be_u32()? as usize,
            _ => return Err(de::Error::custom("expected a messagepack string")),
        };
        let bytes = self.take(len)?;
        std::str::from_utf8(bytes)
            .map_err(|_| de::Error::custom("invalid UTF-8 string in messagepack"))
    }

    #[inline]
    fn byte(&mut self) -> Result<u8, Error> {
        let byte = self.peek()?;
        self.pos += 1;
        Ok(byte)
    }

    fn read_bin(&mut self) -> Result<&'de [u8], Error> {
        let tag = self.peek()?;
        self.pos += 1;
        let len = match tag {
            0xc4 => usize::from(self.byte()?),
            0xc5 => usize::from(self.be_u16()?),
            0xc6 => self.be_u32()? as usize,
            _ => return Err(de::Error::custom("expected a messagepack binary")),
        };
        self.take(len)
    }

    /// At a map tag: consume the header and return the entry count.
    fn read_map_len(&mut self) -> Result<usize, Error> {
        let tag = self.byte()?;
        Ok(match tag {
            0x80..=0x8f => usize::from(tag & 0x0f),
            0xde => usize::from(self.be_u16()?),
            0xdf => self.be_u32()? as usize,
            _ => return Err(de::Error::custom("expected a messagepack map")),
        })
    }

    /// At an array tag: consume the header and return the element count.
    fn read_array_len(&mut self) -> Result<usize, Error> {
        let tag = self.byte()?;
        Ok(match tag {
            0x90..=0x9f => usize::from(tag & 0x0f),
            0xdc => usize::from(self.be_u16()?),
            0xdd => self.be_u32()? as usize,
            _ => return Err(de::Error::custom("expected a messagepack array")),
        })
    }

    /// At a map tag that may be the arbitrary-precision number spelling
    /// `{"$serde_json::private::Number": "<digits>"}`: when it is, consume
    /// it and return the digits; otherwise leave the position untouched
    /// and return `None`.
    fn magic_digits(&mut self) -> Result<Option<&'de str>, Error> {
        let tag = self.peek()?;
        if !(matches!(tag, 0x80..=0x8f | 0xde | 0xdf)) {
            return Ok(None);
        }
        let save = self.pos;
        if self.read_map_len()? != 1 {
            self.pos = save;
            return Ok(None);
        }
        if self
            .peek()
            .is_ok_and(|t| matches!(t, 0xa0..=0xbf | 0xd9 | 0xda | 0xdb))
        {
            let key = self.read_str()?;
            if key == NUMBER_TOKEN {
                let digits = self.read_str()?;
                return Ok(Some(digits));
            }
        }
        self.pos = save;
        Ok(None)
    }

    /// Read one number in any wire form.
    fn read_number(&mut self) -> Result<Num, Error> {
        let tag = self.peek()?;
        match tag {
            0x00..=0x7f => {
                self.pos += 1;
                Ok(Num::U(u64::from(tag)))
            }
            0xe0..=0xff => {
                self.pos += 1;
                Ok(Num::I(i64::from(tag as i8)))
            }
            0xcc => {
                self.pos += 1;
                Ok(Num::U(u64::from(self.byte()?)))
            }
            0xcd => {
                self.pos += 1;
                Ok(Num::U(u64::from(self.be_u16()?)))
            }
            0xce => {
                self.pos += 1;
                Ok(Num::U(u64::from(self.be_u32()?)))
            }
            0xcf => {
                self.pos += 1;
                Ok(Num::U(self.be_u64()?))
            }
            0xd0 => {
                self.pos += 1;
                Ok(Num::I(i64::from(self.byte()? as i8)))
            }
            0xd1 => {
                self.pos += 1;
                Ok(Num::I(i64::from(self.be_u16()? as i16)))
            }
            0xd2 => {
                self.pos += 1;
                Ok(Num::I(i64::from(self.be_u32()? as i32)))
            }
            0xd3 => {
                self.pos += 1;
                Ok(Num::I(self.be_u64()? as i64))
            }
            0xca => {
                self.pos += 1;
                Ok(Num::F(f64::from(f32::from_bits(self.be_u32()?))))
            }
            0xcb => {
                self.pos += 1;
                Ok(Num::F(f64::from_bits(self.be_u64()?)))
            }
            0x80..=0x8f | 0xde | 0xdf => match self.magic_digits()? {
                Some(digits) => number_from_digits(digits),
                None => Err(de::Error::custom("expected a number, found a map")),
            },
            _ => Err(de::Error::custom("expected a number")),
        }
    }

    fn int_u64(&mut self, max: u64) -> Result<u64, Error> {
        match self.read_number()? {
            Num::U(value) if value <= max => Ok(value),
            Num::I(value) if value >= 0 && value as u64 <= max => Ok(value as u64),
            _ => Err(de::Error::custom("integer out of range")),
        }
    }

    fn int_i64(&mut self, min: i64, max: i64) -> Result<i64, Error> {
        match self.read_number()? {
            Num::I(value) if value >= min && value <= max => Ok(value),
            Num::U(value) if value <= max as u64 => Ok(value as i64),
            _ => Err(de::Error::custom("integer out of range")),
        }
    }

    fn skip_value(&mut self) -> Result<(), Error> {
        let tag = self.byte()?;
        match tag {
            0x00..=0x7f | 0xc0 | 0xc2 | 0xc3 | 0xe0..=0xff => Ok(()),
            0xcc | 0xd0 => {
                self.take(1)?;
                Ok(())
            }
            0xcd | 0xd1 => {
                self.take(2)?;
                Ok(())
            }
            0xca | 0xce | 0xd2 => {
                self.take(4)?;
                Ok(())
            }
            0xcb | 0xcf | 0xd3 => {
                self.take(8)?;
                Ok(())
            }
            0xa0..=0xbf => {
                self.take(usize::from(tag & 0x1f))?;
                Ok(())
            }
            0xd9 => {
                let len = usize::from(self.byte()?);
                self.take(len)?;
                Ok(())
            }
            0xda => {
                let len = usize::from(self.be_u16()?);
                self.take(len)?;
                Ok(())
            }
            0xdb => {
                let len = self.be_u32()? as usize;
                self.take(len)?;
                Ok(())
            }
            0xc4 => {
                let len = usize::from(self.byte()?);
                self.take(len)?;
                Ok(())
            }
            0xc5 => {
                let len = usize::from(self.be_u16()?);
                self.take(len)?;
                Ok(())
            }
            0xc6 => {
                let len = self.be_u32()? as usize;
                self.take(len)?;
                Ok(())
            }
            0x90..=0x9f => self.skip_items(usize::from(tag & 0x0f)),
            0xdc => {
                let len = usize::from(self.be_u16()?);
                self.skip_items(len)
            }
            0xdd => {
                let len = self.be_u32()? as usize;
                self.skip_items(len)
            }
            0x80..=0x8f => self.skip_pairs(usize::from(tag & 0x0f)),
            0xde => {
                let len = usize::from(self.be_u16()?);
                self.skip_pairs(len)
            }
            0xdf => {
                let len = self.be_u32()? as usize;
                self.skip_pairs(len)
            }
            _ => Err(de::Error::custom("unsupported messagepack tag")),
        }
    }

    fn skip_items(&mut self, len: usize) -> Result<(), Error> {
        self.enter()?;
        for _ in 0..len {
            self.skip_value()?;
        }
        self.leave();
        Ok(())
    }

    fn skip_pairs(&mut self, len: usize) -> Result<(), Error> {
        self.enter()?;
        for _ in 0..len {
            self.skip_value()?;
            self.skip_value()?;
        }
        self.leave();
        Ok(())
    }
}

/// The decimal text of an arbitrary-precision number, as `serde_json`'s
/// `Number::as_u64` / `as_i64` / `as_f64` accept it.
fn number_from_digits(digits: &str) -> Result<Num, Error> {
    let float_spelling = digits.bytes().any(|b| matches!(b, b'.' | b'e' | b'E'));
    if !float_spelling {
        if let Ok(value) = digits.parse::<u64>() {
            return Ok(Num::U(value));
        }
        if let Ok(value) = digits.parse::<i64>() {
            return Ok(Num::I(value));
        }
    }
    match digits.parse::<f64>() {
        Ok(value) if value.is_finite() => Ok(Num::F(value)),
        _ => Err(de::Error::custom("invalid number")),
    }
}

/// Feed an arbitrary-precision number's digits to `visitor` as the
/// natural `serde_json` number visits (u64 / i64 / f64).
fn visit_digits<'de, V: Visitor<'de>>(digits: &'de str, visitor: V) -> Result<V::Value, Error> {
    match number_from_digits(digits)? {
        Num::U(value) => visitor.visit_u64(value),
        Num::I(value) => visitor.visit_i64(value),
        Num::F(value) => visitor.visit_f64(value),
    }
}

struct SeqReader<'a, 'de> {
    reader: &'a mut Reader<'de>,
    remaining: usize,
}

impl Drop for SeqReader<'_, '_> {
    fn drop(&mut self) {
        self.reader.leave();
    }
}

impl<'de> SeqAccess<'de> for SeqReader<'_, 'de> {
    type Error = Error;

    fn next_element_seed<T: DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> Result<Option<T::Value>, Self::Error> {
        if self.remaining == 0 {
            return Ok(None);
        }
        self.remaining -= 1;
        seed.deserialize(&mut *self.reader).map(Some)
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.remaining)
    }
}

struct MapReader<'a, 'de> {
    reader: &'a mut Reader<'de>,
    remaining: usize,
}

impl Drop for MapReader<'_, '_> {
    fn drop(&mut self) {
        self.reader.leave();
    }
}

impl<'de> MapAccess<'de> for MapReader<'_, 'de> {
    type Error = Error;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, Self::Error> {
        if self.remaining == 0 {
            return Ok(None);
        }
        self.remaining -= 1;
        seed.deserialize(&mut *self.reader).map(Some)
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(
        &mut self,
        seed: V,
    ) -> Result<V::Value, Self::Error> {
        seed.deserialize(&mut *self.reader)
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.remaining)
    }
}

/// The enum access for a single-key map `{"Variant": value}`.
struct MapEnum<'a, 'de> {
    reader: &'a mut Reader<'de>,
    variant: &'de str,
}

impl<'a, 'de> EnumAccess<'de> for MapEnum<'a, 'de> {
    type Error = Error;
    type Variant = MapVariant<'a, 'de>;

    fn variant_seed<V: DeserializeSeed<'de>>(
        self,
        seed: V,
    ) -> Result<(V::Value, Self::Variant), Self::Error> {
        let value = seed.deserialize(BorrowedStrDeserializer::<Error>::new(self.variant))?;
        Ok((
            value,
            MapVariant {
                reader: self.reader,
            },
        ))
    }
}

struct MapVariant<'a, 'de> {
    reader: &'a mut Reader<'de>,
}

impl<'de> VariantAccess<'de> for MapVariant<'_, 'de> {
    type Error = Error;

    fn unit_variant(self) -> Result<(), Error> {
        Ok(())
    }

    fn newtype_variant_seed<T: DeserializeSeed<'de>>(self, seed: T) -> Result<T::Value, Error> {
        seed.deserialize(&mut *self.reader)
    }

    fn tuple_variant<V: Visitor<'de>>(self, len: usize, visitor: V) -> Result<V::Value, Error> {
        let reader = self.reader;
        let actual = reader.read_array_len()?;
        if actual != len {
            return Err(de::Error::invalid_length(
                actual,
                &"the variant's tuple length",
            ));
        }
        reader.enter()?;
        visitor.visit_seq(SeqReader {
            reader,
            remaining: actual,
        })
    }

    fn struct_variant<V: Visitor<'de>>(
        self,
        _fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Error> {
        let reader = self.reader;
        reader.enter()?;
        let len = reader.read_map_len()?;
        visitor.visit_map(MapReader {
            reader,
            remaining: len,
        })
    }
}

/// The enum access for a bare string unit variant `"Variant"`.
struct UnitEnum<'de> {
    variant: &'de str,
}

impl<'de> EnumAccess<'de> for UnitEnum<'de> {
    type Error = Error;
    type Variant = UnitVariant;

    fn variant_seed<V: DeserializeSeed<'de>>(
        self,
        seed: V,
    ) -> Result<(V::Value, Self::Variant), Self::Error> {
        let value = seed.deserialize(BorrowedStrDeserializer::<Error>::new(self.variant))?;
        Ok((value, UnitVariant))
    }
}

struct UnitVariant;

impl<'de> VariantAccess<'de> for UnitVariant {
    type Error = Error;

    fn unit_variant(self) -> Result<(), Error> {
        Ok(())
    }

    fn newtype_variant_seed<T: DeserializeSeed<'de>>(self, _seed: T) -> Result<T::Value, Error> {
        Err(de::Error::custom("expected a unit variant"))
    }

    fn tuple_variant<V: Visitor<'de>>(self, _len: usize, _visitor: V) -> Result<V::Value, Error> {
        Err(de::Error::custom("expected a unit variant"))
    }

    fn struct_variant<V: Visitor<'de>>(
        self,
        _fields: &'static [&'static str],
        _visitor: V,
    ) -> Result<V::Value, Error> {
        Err(de::Error::custom("expected a unit variant"))
    }
}

impl<'de> Deserializer<'de> for &mut Reader<'de> {
    type Error = Error;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        let tag = self.peek()?;
        match tag {
            0x80..=0x8f | 0xde | 0xdf => {
                if let Some(digits) = self.magic_digits()? {
                    return visit_digits(digits, visitor);
                }
                self.enter()?;
                let len = self.read_map_len()?;
                visitor.visit_map(MapReader {
                    reader: self,
                    remaining: len,
                })
            }
            0x00..=0x7f | 0xe0..=0xff | 0xcc..=0xd3 | 0xca | 0xcb => match self.read_number()? {
                Num::U(value) => visitor.visit_u64(value),
                Num::I(value) => visitor.visit_i64(value),
                Num::F(value) => visitor.visit_f64(value),
            },
            0xc0 => {
                self.pos += 1;
                visitor.visit_unit()
            }
            0xc2 => {
                self.pos += 1;
                visitor.visit_bool(false)
            }
            0xc3 => {
                self.pos += 1;
                visitor.visit_bool(true)
            }
            0xa0..=0xbf | 0xd9 | 0xda | 0xdb => visitor.visit_borrowed_str(self.read_str()?),
            0x90..=0x9f | 0xdc | 0xdd => {
                self.enter()?;
                let len = self.read_array_len()?;
                visitor.visit_seq(SeqReader {
                    reader: self,
                    remaining: len,
                })
            }
            0xc4..=0xc6 => {
                let bytes = self.read_bin()?;
                visitor.visit_borrowed_bytes(bytes)
            }
            _ => Err(de::Error::custom("unsupported messagepack tag")),
        }
    }

    fn deserialize_bool<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        match self.byte()? {
            0xc2 => visitor.visit_bool(false),
            0xc3 => visitor.visit_bool(true),
            _ => Err(de::Error::custom("expected a boolean")),
        }
    }

    fn deserialize_i8<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_i8(self.int_i64(i64::from(i8::MIN), i64::from(i8::MAX))? as i8)
    }

    fn deserialize_i16<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_i16(self.int_i64(i64::from(i16::MIN), i64::from(i16::MAX))? as i16)
    }

    fn deserialize_i32<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_i32(self.int_i64(i64::from(i32::MIN), i64::from(i32::MAX))? as i32)
    }

    fn deserialize_i64<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_i64(self.int_i64(i64::MIN, i64::MAX)?)
    }

    fn deserialize_i128<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        if let Some(digits) = self.magic_digits()? {
            let value = digits
                .parse::<i128>()
                .map_err(|_| de::Error::custom("invalid i128 number"))?;
            return visitor.visit_i128(value);
        }
        match self.read_number()? {
            Num::I(value) => visitor.visit_i128(i128::from(value)),
            Num::U(value) => visitor.visit_i128(i128::from(value)),
            Num::F(_) => Err(de::Error::custom("expected an integer")),
        }
    }

    fn deserialize_u8<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_u8(self.int_u64(u64::from(u8::MAX))? as u8)
    }

    fn deserialize_u16<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_u16(self.int_u64(u64::from(u16::MAX))? as u16)
    }

    fn deserialize_u32<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_u32(self.int_u64(u64::from(u32::MAX))? as u32)
    }

    fn deserialize_u64<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_u64(self.int_u64(u64::MAX)?)
    }

    fn deserialize_u128<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        if let Some(digits) = self.magic_digits()? {
            let value = digits
                .parse::<u128>()
                .map_err(|_| de::Error::custom("invalid u128 number"))?;
            return visitor.visit_u128(value);
        }
        match self.read_number()? {
            Num::U(value) => visitor.visit_u128(u128::from(value)),
            Num::I(value) if value >= 0 => visitor.visit_u128(value as u128),
            _ => Err(de::Error::custom("expected an unsigned integer")),
        }
    }

    fn deserialize_f32<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        match self.read_number()? {
            Num::U(value) => visitor.visit_f32(value as f32),
            Num::I(value) => visitor.visit_f32(value as f32),
            Num::F(value) => visitor.visit_f32(value as f32),
        }
    }

    fn deserialize_f64<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        match self.read_number()? {
            Num::U(value) => visitor.visit_f64(value as f64),
            Num::I(value) => visitor.visit_f64(value as f64),
            Num::F(value) => visitor.visit_f64(value),
        }
    }

    fn deserialize_char<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        let text = self.read_str()?;
        let mut chars = text.chars();
        match (chars.next(), chars.next()) {
            (Some(c), None) => visitor.visit_char(c),
            _ => Err(de::Error::custom("expected a single-character string")),
        }
    }

    fn deserialize_str<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_borrowed_str(self.read_str()?)
    }

    fn deserialize_string<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_borrowed_str(self.read_str()?)
    }

    fn deserialize_bytes<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        let bytes = self.read_bin()?;
        visitor.visit_borrowed_bytes(bytes)
    }

    fn deserialize_byte_buf<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        let bytes = self.read_bin()?;
        visitor.visit_byte_buf(bytes.to_vec())
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        if self.peek()? == 0xc0 {
            self.pos += 1;
            visitor.visit_none()
        } else {
            visitor.visit_some(self)
        }
    }

    fn deserialize_unit<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        if self.byte()? == 0xc0 {
            visitor.visit_unit()
        } else {
            Err(de::Error::custom("expected nil"))
        }
    }

    fn deserialize_unit_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        self.deserialize_unit(visitor)
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_seq<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.enter()?;
        let len = self.read_array_len()?;
        visitor.visit_seq(SeqReader {
            reader: self,
            remaining: len,
        })
    }

    fn deserialize_tuple<V: Visitor<'de>>(
        self,
        len: usize,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        self.enter()?;
        let actual = self.read_array_len()?;
        if actual != len {
            return Err(de::Error::invalid_length(actual, &"the tuple length"));
        }
        visitor.visit_seq(SeqReader {
            reader: self,
            remaining: actual,
        })
    }

    fn deserialize_tuple_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        len: usize,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        self.deserialize_tuple(len, visitor)
    }

    fn deserialize_map<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.enter()?;
        let len = self.read_map_len()?;
        visitor.visit_map(MapReader {
            reader: self,
            remaining: len,
        })
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        self.enter()?;
        let len = self.read_map_len()?;
        visitor.visit_map(MapReader {
            reader: self,
            remaining: len,
        })
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        let tag = self.peek()?;
        if matches!(tag, 0xa0..=0xbf | 0xd9 | 0xda | 0xdb) {
            let variant = self.read_str()?;
            return visitor.visit_enum(UnitEnum { variant });
        }
        if matches!(tag, 0x80..=0x8f | 0xde | 0xdf) {
            let len = self.read_map_len()?;
            if len != 1 {
                return Err(de::Error::invalid_length(len, &"a single-key map"));
            }
            let variant = self.read_str()?;
            return visitor.visit_enum(MapEnum {
                reader: self,
                variant,
            });
        }
        Err(de::Error::custom("expected an enum variant"))
    }

    fn deserialize_identifier<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_borrowed_str(self.read_str()?)
    }

    fn deserialize_ignored_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.skip_value()?;
        visitor.visit_unit()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn roundtrip(value: &Value) {
        let mut bytes = Vec::new();
        rmp_serde::encode::write_named(&mut bytes, value).expect("a Value encodes");
        let decoded = decode_value(&bytes).expect("the encoder's bytes decode");
        assert_eq!(&decoded, value, "decode diverges for {value:?}");
    }

    #[test]
    fn decodes_what_rmp_serde_writes_for_a_value() {
        for value in [
            Value::Null,
            json!(true),
            json!(false),
            json!(0),
            json!(-1),
            json!(127),
            json!(128),
            json!(u64::MAX),
            json!(i64::MIN),
            json!(1.5),
            json!(-0.0),
            json!(1e300),
            json!(""),
            json!("plain"),
            json!("é😀\u{2028}"),
            json!([]),
            json!({}),
            json!([1, "two", [3, { "k": null }], { "a": true, "b": false }]),
            json!({ "object": { "member": [1, 2, 3] }, "x": "y" }),
        ] {
            roundtrip(&value);
        }
        // Lengths past the fix forms (str8/str16, array16, map16).
        roundtrip(&Value::Array((0..300).map(|n| json!(n)).collect()));
        roundtrip(&Value::String("x".repeat(300)));
        let map: serde_json::Map<String, Value> =
            (0..70_000).map(|n| (format!("k{n}"), json!(n))).collect();
        roundtrip(&Value::Object(map));
    }

    #[test]
    fn decodes_the_arbitrary_precision_number_map() {
        // {"$serde_json::private::Number": "42"} as a fixmap(1) of
        // fixstr/fixstr.
        let mut bytes = vec![0x81];
        let key = NUMBER_TOKEN.as_bytes();
        bytes.push(0xa0 | key.len() as u8);
        bytes.extend_from_slice(key);
        bytes.extend_from_slice(&[0xa2, b'4', b'2']);
        assert_eq!(decode_value(&bytes).expect("decodes"), json!(42));

        let mut negative = vec![0x81];
        negative.push(0xa0 | key.len() as u8);
        negative.extend_from_slice(key);
        let text = b"-1.5e3";
        negative.push(0xa0 | text.len() as u8);
        negative.extend_from_slice(text);
        assert_eq!(decode_value(&negative).expect("decodes"), json!(-1500.0));

        // A non-number value under the token refuses, as it does under
        // arbitrary_precision.
        let mut bad = vec![0x81];
        bad.push(0xa0 | key.len() as u8);
        bad.extend_from_slice(key);
        bad.extend_from_slice(&[0xa3, b'a', b'b', b'c']);
        assert_eq!(decode_value(&bad), Err(()));
    }

    #[test]
    fn refuses_malformed_input_and_matches_rmp_trailing_byte_rules() {
        assert_eq!(decode_value(&[]), Err(()));
        assert_eq!(decode_value(&[0xc1]), Err(()));
        assert_eq!(decode_value(&[0xc4, 0x01, 0x00]), Err(()));
        assert_eq!(decode_value(&[0xa5, b'a', b'b']), Err(()));
        assert_eq!(decode_value(&[0x91]), Err(()));
        assert_eq!(decode_value(&[0x81, 0x00, 0x00]), Err(()));
        assert_eq!(decode_value(&[0xff, 0x00]), Ok(json!(-1)));
        // Trailing bytes after the value are ignored, like
        // rmp_serde::from_slice.
        assert_eq!(decode_value(&[0x00, 0xff, 0xff]), Ok(json!(0)));
        // Nesting past the depth limit refuses instead of overflowing
        // the stack. The guard trips at depth 1024; a debug build's
        // recursive frames need more than a test thread's 2 MiB stack
        // to reach it, so run the probe on a thread with room.
        let mut nested = vec![0x00];
        for _ in 0..1100 {
            nested.splice(0..0, [0x91]);
        }
        let nested_result = std::thread::Builder::new()
            .stack_size(32 * 1024 * 1024)
            .spawn(move || decode_value(&nested))
            .expect("spawns")
            .join()
            .expect("does not overflow");
        assert_eq!(nested_result, Err(()));
    }

    /// Rewrite every number in `value` to the arbitrary-precision
    /// spelling the wasm build's `serde_json` writes:
    /// `{"$serde_json::private::Number": "<digits>"}`.
    fn magic_numbers(value: &Value) -> Value {
        match value {
            Value::Number(number) => {
                let mut map = Map::new();
                map.insert(NUMBER_TOKEN.to_string(), Value::String(number.to_string()));
                Value::Object(map)
            }
            Value::Array(items) => Value::Array(items.iter().map(magic_numbers).collect()),
            Value::Object(map) => Value::Object(
                map.iter()
                    .map(|(key, value)| (key.clone(), magic_numbers(value)))
                    .collect(),
            ),
            other => other.clone(),
        }
    }

    /// Serialize `grammar_value` both ways a packed body block can be
    /// spelled (plain MessagePack numbers as a native build writes, and
    /// the arbitrary-precision number maps the wasm build writes) and
    /// check the direct reader produces the same `Grammar` as the
    /// `serde_json::Value` deserializer.
    fn check_grammar(artifact_json: &str, entry: &str) {
        use crate::portable::grammar::Grammar;
        let artifact: Value = serde_json::from_str(artifact_json).expect("artifact json");
        let grammar_value = artifact["entries"][entry]["grammar"].clone();
        let expected = Grammar::deserialize(&grammar_value).expect("value path decodes");
        for spelling in [grammar_value.clone(), magic_numbers(&grammar_value)] {
            let mut bytes = Vec::new();
            rmp_serde::encode::write_named(&mut bytes, &spelling).expect("encodes");
            let direct: Grammar = deserialize(&bytes).expect("direct path decodes");
            assert_eq!(direct, expected, "direct decode diverges");
        }
    }

    #[test]
    fn deserializes_grammars_straight_from_msgpack() {
        check_grammar(
            include_str!("../../../benchmarks/published/json-artifact.json"),
            "main",
        );
        check_grammar(
            include_str!("../../../parsanol/tests/constrain_fixtures/isbn.json"),
            "identifier",
        );
        check_grammar(
            include_str!("../../../benchmarks/receipts/fixtures/state_atoms.json"),
            "counter",
        );
        check_grammar(
            include_str!("../../../benchmarks/receipts/fixtures/state_atoms.json"),
            "stack",
        );
        check_grammar(
            include_str!("../../../benchmarks/receipts/fixtures/express_sized.artifact.json"),
            "main",
        );
    }

    #[test]
    fn direct_decode_refuses_malformed_blocks() {
        use crate::portable::grammar::Grammar;
        assert!(deserialize::<Grammar>(&[]).is_err());
        assert!(deserialize::<Grammar>(&[0xc1]).is_err());
        assert!(deserialize::<Grammar>(&[0x91]).is_err());
        assert!(deserialize::<Grammar>(&[0x00]).is_err());
        // A grammar block with trailing bytes still decodes, as the
        // value path's `rmp_serde::from_slice` did.
        let mut bytes = vec![0x82, 0xa5];
        bytes.extend_from_slice(b"atoms");
        bytes.extend_from_slice(&[0x90, 0xa4]);
        bytes.extend_from_slice(b"root");
        bytes.push(0x00);
        bytes.push(0xff);
        let grammar: Grammar = deserialize(&bytes).expect("decodes");
        assert!(grammar.atoms.is_empty());
        assert_eq!(grammar.root, 0);
    }

    #[test]
    fn contains_bytes_finds_short_tokens() {
        assert!(contains_bytes(b"xxStateMatchAsciiyy", b"StateMatchAscii"));
        assert!(!contains_bytes(b"StateMatchAsci", b"StateMatchAscii"));
        assert!(!contains_bytes(b"StateMatchAsciX", b"StateMatchAscii"));
        assert!(!contains_bytes(b"abcabcabd", b"abcd"));
        assert!(contains_bytes(b"abcabcabcd", b"abcd"));
    }
}
