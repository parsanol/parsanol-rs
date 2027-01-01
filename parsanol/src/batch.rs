//! Compact batch/slice parsing for downstream Rust bindings (rs#1263).
//!
//! A [`BatchGrammar`] holds one compiled grammar — the decoded
//! [`Grammar`] plus its precomputed parser analyses — and can be shared
//! across calls and threads. Parsing writes the compact tagged-u64
//! encoding (the same flat wire the native batch doors and the C ABI
//! use) into a caller-supplied buffer, so a loop over many inputs
//! allocates once after the first parse.
//!
//! The encoding is documented on [`FlatTree`]; [`FlatTree::visit`]
//! walks it with zero-copy slices of the input for the
//! [`FlatEvent::Str`] leaves.
//!
//! ```
//! use parsanol::batch::{BatchGrammar, FlatEvent};
//!
//! let grammar = BatchGrammar::from_grammar_json(
//!     r#"{"root": 1, "atoms": [{"Str": {"pattern": "ab"}},
//!                            {"Named": {"name": "greeting", "atom": 0}}]}"#,
//! )
//! .expect("grammar compiles");
//!
//! let input = "ab";
//! let tree = grammar.parse(input).expect("parses");
//! let mut seen = Vec::new();
//! tree.visit(input, |event| match event {
//!     FlatEvent::Key(k) => seen.push(format!("key:{k}")),
//!     FlatEvent::Str(s) => seen.push(format!("str:{s}")),
//!     _ => {}
//! })
//! .expect("valid flat wire");
//! assert_eq!(seen, ["key:greeting", "str:ab"]);
//! ```

use std::fmt;

use crate::ffi::shared::{collapse_ast, flatten_ast_to_u64};
use crate::parg::{PargArtifact, PargError};
use crate::portable::arena::AstArena;
use crate::portable::ast::ParseError;
use crate::portable::grammar::Grammar;
use crate::portable::parser::PortableParser;
use crate::portable::parslet_transform::to_parslet_compatible_compact;
use crate::portable::prepared::PreparedGrammar;

/// The tag constants of the flat batch encoding (the same values the
/// C ABI and every native runtime decode).
pub use crate::ffi::shared::{
    TAG_ARRAY_END, TAG_ARRAY_START, TAG_BOOL, TAG_FLOAT, TAG_HASH_END, TAG_HASH_KEY,
    TAG_HASH_START, TAG_INLINE_STRING, TAG_INT, TAG_NIL, TAG_REPETITION, TAG_SEQUENCE, TAG_STRING,
    TAG_SYMBOL,
};

/// An error building a [`BatchGrammar`] or parsing with it.
#[derive(Debug)]
pub enum BatchError {
    /// The grammar JSON could not be decoded.
    InvalidGrammar(String),
    /// The artifact envelope failed validation or names no such entry.
    Artifact(PargError),
    /// The parse failed.
    Parse(ParseError),
}

impl fmt::Display for BatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BatchError::InvalidGrammar(reason) => {
                write!(f, "invalid grammar: {reason}")
            }
            BatchError::Artifact(error) => write!(f, "artifact: {error}"),
            BatchError::Parse(error) => write!(f, "parse failed: {error}"),
        }
    }
}

impl std::error::Error for BatchError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            BatchError::Artifact(error) => Some(error),
            BatchError::Parse(error) => Some(error),
            BatchError::InvalidGrammar(_) => None,
        }
    }
}

/// A compiled grammar that can be parsed many times, from many threads.
///
/// Construction decodes the grammar and precomputes the parser analyses
/// once; a parse never re-reads the grammar source. The handle is
/// `Send + Sync + Clone` (cheap: the grammar and analyses are shared
/// through [`Arc`]s), so one value can serve a whole pool of workers.
///
/// ```
/// use parsanol::batch::BatchGrammar;
/// use std::sync::Arc;
///
/// let grammar = Arc::new(BatchGrammar::from_grammar_json(
///     r#"{"root": 0, "atoms": [{"Str": {"pattern": "x"}}]}"#,
/// )
/// .expect("grammar compiles"));
/// let handles: Vec<_> = (0..2)
///     .map(|_| {
///         let grammar = Arc::clone(&grammar);
///         std::thread::spawn(move || grammar.parse("x").map(|tree| tree.len()))
///     })
///     .collect();
/// for handle in handles {
///     assert!(handle.join().expect("thread").expect("parses") > 0);
/// }
/// ```
#[derive(Debug, Clone)]
pub struct BatchGrammar {
    prepared: PreparedGrammar,
}

impl BatchGrammar {
    /// Compile from a decoded [`Grammar`] (precomputes the analyses once).
    pub fn from_grammar(grammar: Grammar) -> Self {
        Self {
            prepared: PreparedGrammar::new(grammar),
        }
    }

    /// Decode a portable grammar JSON (an artifact entry's `grammar` object).
    pub fn from_grammar_json(grammar_json: &str) -> Result<Self, BatchError> {
        let grammar: Grammar = serde_json::from_str(grammar_json)
            .map_err(|error| BatchError::InvalidGrammar(error.to_string()))?;
        Ok(Self::from_grammar(grammar))
    }

    /// Compile `entry` of a verified [`PargArtifact`] once.
    pub fn from_artifact(artifact: &PargArtifact, entry: &str) -> Result<Self, BatchError> {
        let grammar = artifact.grammar(entry).map_err(BatchError::Artifact)?;
        Ok(Self::from_grammar(grammar))
    }

    /// Compile `entry` (or the artifact's baked default entry when
    /// `entry` is `None`) from artifact JSON text.
    pub fn from_artifact_json(
        artifact_json: &str,
        entry: Option<&str>,
    ) -> Result<Self, BatchError> {
        let artifact = PargArtifact::from_json(artifact_json).map_err(BatchError::Artifact)?;
        let entry = match entry {
            Some(entry) => entry.to_string(),
            None => artifact
                .default_entry()
                .map(str::to_string)
                .ok_or(BatchError::Artifact(PargError::InvalidEnvelope(
                    "artifact names no default_entry; pass an entry name",
                )))?,
        };
        Self::from_artifact(&artifact, &entry)
    }

    /// The compiled grammar.
    pub fn grammar(&self) -> &Grammar {
        self.prepared.grammar()
    }

    /// Parse `input` and return the parslet-compatible flat tree (the
    /// same transformation the batch doors apply: sequences merged,
    /// repetitions shaped, adjacent slices joined), encoded as the
    /// tagged-u64 wire described on [`FlatTree`].
    pub fn parse(&self, input: &str) -> Result<FlatTree, BatchError> {
        let mut tree = FlatTree::default();
        self.parse_into(input, &mut tree)?;
        Ok(tree)
    }

    /// Parse `input` into `tree`, reusing its allocation (clears it
    /// first; its capacity is kept).
    pub fn parse_into(&self, input: &str, tree: &mut FlatTree) -> Result<(), BatchError> {
        self.parse_cells(input, &mut tree.cells)
    }

    /// Parse `input` into `out`, reusing its allocation (clears it
    /// first; its capacity is kept).
    pub fn parse_cells(&self, input: &str, out: &mut Vec<u64>) -> Result<(), BatchError> {
        out.clear();
        let mut arena = AstArena::for_input(input.len());
        arena.set_input(input.to_string());
        let mut parser = self.parser(input, &mut arena);
        let ast = parser.parse().map_err(BatchError::Parse)?;
        let transformed = to_parslet_compatible_compact(&ast, &mut arena, input);
        flatten_ast_to_u64(&transformed, &arena, input, out);
        Ok(())
    }

    /// Parse `input` and return the raw collapsed flat tree — the
    /// `parsanol_c_parse` encoding (collapse only, no parslet
    /// transformation).
    pub fn parse_raw(&self, input: &str) -> Result<FlatTree, BatchError> {
        let mut tree = FlatTree::default();
        self.parse_raw_into(input, &mut tree)?;
        Ok(tree)
    }

    /// [`Self::parse_raw`] into a reusable tree.
    pub fn parse_raw_into(&self, input: &str, tree: &mut FlatTree) -> Result<(), BatchError> {
        self.parse_raw_cells(input, &mut tree.cells)
    }

    /// [`Self::parse_raw`] into a reusable cell buffer.
    pub fn parse_raw_cells(&self, input: &str, out: &mut Vec<u64>) -> Result<(), BatchError> {
        out.clear();
        let mut arena = AstArena::for_input(input.len());
        arena.set_input(input.to_string());
        let mut parser = self.parser(input, &mut arena);
        let ast = parser.parse().map_err(BatchError::Parse)?;
        let collapsed = collapse_ast(&ast, &mut arena);
        flatten_ast_to_u64(&collapsed, &arena, input, out);
        Ok(())
    }

    /// Parse many inputs, one fresh tree per input.
    pub fn parse_batch<'a, I>(&self, inputs: I) -> Vec<Result<FlatTree, BatchError>>
    where
        I: IntoIterator<Item = &'a str>,
    {
        inputs.into_iter().map(|input| self.parse(input)).collect()
    }

    /// Parse many inputs through one reusable tree buffer: `visit` is
    /// called with each input and its result, and the tree allocation
    /// is bounded to the largest input seen.
    pub fn parse_batch_each<'a, I, F>(&self, inputs: I, mut visit: F)
    where
        I: IntoIterator<Item = &'a str>,
        F: FnMut(usize, &'a str, Result<&FlatTree, BatchError>),
    {
        let mut tree = FlatTree::default();
        for (index, input) in inputs.into_iter().enumerate() {
            match self.parse_into(input, &mut tree) {
                Ok(()) => visit(index, input, Ok(&tree)),
                Err(error) => visit(index, input, Err(error)),
            }
        }
    }

    fn parser<'a>(&'a self, input: &'a str, arena: &'a mut AstArena) -> PortableParser<'a> {
        PortableParser::with_analysis(
            self.prepared.grammar(),
            input,
            arena,
            &self.prepared.analysis,
        )
    }
}

/// The flat batch tree of one parse: tagged `u64` cells, the same
/// encoding the native batch doors and the C ABI emit.
///
/// | Tag | Cell layout |
/// |---|---|
/// | `TAG_NIL` 0x00 | the tag alone |
/// | `TAG_BOOL` 0x01 | tag, 0 or 1 |
/// | `TAG_INT` 0x02 | tag, value |
/// | `TAG_FLOAT` 0x03 | tag, IEEE-754 bits |
/// | `TAG_STRING` 0x04 | tag, input byte offset, byte length — a slice of the parsed input |
/// | `TAG_ARRAY_START` 0x05 … `TAG_ARRAY_END` 0x06 | children in between |
/// | `TAG_HASH_START` 0x07 … `TAG_HASH_END` 0x08 | `TAG_HASH_KEY` + value pairs in between |
/// | `TAG_HASH_KEY` 0x09 | tag, byte length, `ceil(length / 8)` little-endian u64 chunks |
/// | `TAG_INLINE_STRING` 0x0A | tag, byte length, chunks |
/// | `TAG_SYMBOL` 0x0B | tag, byte length, chunks (name without the leading `:`) |
///
/// `TAG_STRING` cells are offsets into the input the tree was parsed
/// from: [`FlatTree::visit`] resolves them to zero-copy `&str` slices
/// of that input, and [`FlatTree::input_slice`] does it for one cell.
#[derive(Debug, Default, Clone)]
pub struct FlatTree {
    cells: Vec<u64>,
}

/// One event of a [`FlatTree::visit`] walk.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FlatEvent<'a> {
    /// nil
    Nil,
    /// boolean
    Bool(bool),
    /// integer
    Int(i64),
    /// float
    Float(f64),
    /// a string slice of the parsed input — zero-copy
    Str(&'a str),
    /// an inline string decoded from the cell stream
    Inline(&'a str),
    /// a symbol name (without the leading `:`)
    Symbol(&'a str),
    /// a hash key
    Key(&'a str),
    /// opening `TAG_ARRAY_START`
    ArrayStart,
    /// closing `TAG_ARRAY_END`
    ArrayEnd,
    /// opening `TAG_HASH_START`
    HashStart,
    /// closing `TAG_HASH_END`
    HashEnd,
}

/// A malformed flat cell stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FlatDecodeError {
    /// The stream ended in the middle of a value.
    Truncated {
        /// Cell index where the value ran out.
        at: usize,
    },
    /// A `TAG_STRING` slice does not lie on the input's bounds or a
    /// character boundary.
    InvalidSlice {
        /// Byte offset named by the cell.
        offset: usize,
        /// Byte length named by the cell.
        length: usize,
    },
    /// An inline string, symbol or key is not valid UTF-8.
    InvalidUtf8,
    /// A tag outside the encoding.
    UnknownTag {
        /// The unknown tag value.
        tag: u64,
        /// Cell index holding the tag.
        at: usize,
    },
}

impl fmt::Display for FlatDecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FlatDecodeError::Truncated { at } => {
                write!(f, "flat tree truncated at cell {at}")
            }
            FlatDecodeError::InvalidSlice { offset, length } => {
                write!(f, "invalid input slice at {offset}..+{length}")
            }
            FlatDecodeError::InvalidUtf8 => write!(f, "inline text is not valid UTF-8"),
            FlatDecodeError::UnknownTag { tag, at } => {
                write!(f, "unknown flat tag {tag:#x} at cell {at}")
            }
        }
    }
}

impl std::error::Error for FlatDecodeError {}

impl FlatTree {
    /// The tagged-u64 cells.
    pub fn cells(&self) -> &[u64] {
        &self.cells
    }

    /// Number of cells.
    pub fn len(&self) -> usize {
        self.cells.len()
    }

    /// The cell buffer's capacity (kept across [`Self::clear`] and
    /// `parse_into`, so a batch loop allocates once).
    pub fn capacity(&self) -> usize {
        self.cells.capacity()
    }

    /// Whether the tree is empty.
    pub fn is_empty(&self) -> bool {
        self.cells.is_empty()
    }

    /// Clear the tree, keeping the cell allocation for the next parse.
    pub fn clear(&mut self) {
        self.cells.clear();
    }

    /// Resolve the `TAG_STRING` at cell `cell` against `input` as a
    /// zero-copy slice; `None` when the cell is not a string reference
    /// or the range is not a valid slice of `input`.
    pub fn input_slice<'a>(&self, cell: usize, input: &'a str) -> Option<&'a str> {
        if self.cells.get(cell).copied()? != TAG_STRING {
            return None;
        }
        let offset = *self.cells.get(cell + 1)? as usize;
        let length = *self.cells.get(cell + 2)? as usize;
        input.get(offset..offset.checked_add(length)?)
    }

    /// Walk the tree, calling `visit` for each event in cell order.
    ///
    /// [`FlatEvent::Str`] borrows `input` directly (zero-copy);
    /// inline strings, symbols and keys are decoded into a scratch
    /// buffer and borrowed for the duration of the call.
    pub fn visit(
        &self,
        input: &str,
        mut visit: impl FnMut(FlatEvent<'_>),
    ) -> Result<(), FlatDecodeError> {
        let cells = &self.cells;
        let mut pos = 0usize;
        let mut scratch: Vec<u8> = Vec::new();
        while pos < cells.len() {
            let tag_at = pos;
            let tag = cells[pos];
            pos += 1;
            match tag {
                TAG_NIL => visit(FlatEvent::Nil),
                TAG_BOOL => {
                    let value = take(cells, &mut pos)?;
                    visit(FlatEvent::Bool(value != 0));
                }
                TAG_INT => {
                    let value = take(cells, &mut pos)?;
                    visit(FlatEvent::Int(value as i64));
                }
                TAG_FLOAT => {
                    let value = take(cells, &mut pos)?;
                    visit(FlatEvent::Float(f64::from_bits(value)));
                }
                TAG_STRING => {
                    let offset = take(cells, &mut pos)? as usize;
                    let length = take(cells, &mut pos)? as usize;
                    let end = offset
                        .checked_add(length)
                        .ok_or(FlatDecodeError::InvalidSlice { offset, length })?;
                    let text = input
                        .get(offset..end)
                        .ok_or(FlatDecodeError::InvalidSlice { offset, length })?;
                    visit(FlatEvent::Str(text));
                }
                TAG_ARRAY_START => visit(FlatEvent::ArrayStart),
                TAG_ARRAY_END => visit(FlatEvent::ArrayEnd),
                TAG_HASH_START => visit(FlatEvent::HashStart),
                TAG_HASH_END => visit(FlatEvent::HashEnd),
                TAG_HASH_KEY | TAG_INLINE_STRING | TAG_SYMBOL => {
                    let length = take(cells, &mut pos)? as usize;
                    let chunks = length.div_ceil(8);
                    let end = pos
                        .checked_add(chunks)
                        .filter(|end| *end <= cells.len())
                        .ok_or(FlatDecodeError::Truncated { at: tag_at })?;
                    scratch.clear();
                    for (chunk_index, chunk) in cells[pos..end].iter().enumerate() {
                        let remain = length - chunk_index * 8;
                        let bytes = chunk.to_le_bytes();
                        scratch.extend_from_slice(&bytes[..remain.min(8)]);
                    }
                    pos = end;
                    let text =
                        std::str::from_utf8(&scratch).map_err(|_| FlatDecodeError::InvalidUtf8)?;
                    match tag {
                        TAG_HASH_KEY => visit(FlatEvent::Key(text)),
                        TAG_INLINE_STRING => visit(FlatEvent::Inline(text)),
                        _ => visit(FlatEvent::Symbol(text)),
                    }
                }
                other => {
                    return Err(FlatDecodeError::UnknownTag {
                        tag: other,
                        at: tag_at,
                    })
                }
            }
        }
        Ok(())
    }
}

fn take(cells: &[u64], pos: &mut usize) -> Result<u64, FlatDecodeError> {
    let at = *pos;
    let value = *cells.get(at).ok_or(FlatDecodeError::Truncated { at })?;
    *pos += 1;
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NAMED_AB: &str = r#"{"root": 1, "atoms": [{"Str": {"pattern": "ab"}}, {"Named": {"name": "greeting", "atom": 0}}]}"#;

    fn events(tree: &FlatTree, input: &str) -> Vec<String> {
        let mut out = Vec::new();
        tree.visit(input, |event| out.push(format!("{event:?}")))
            .expect("valid flat wire");
        out
    }

    #[test]
    fn batch_grammar_is_send_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<BatchGrammar>();
        assert_send_sync::<FlatTree>();
    }

    #[test]
    fn parse_emits_the_tagged_u64_tree_with_zero_copy_slices() {
        let grammar = BatchGrammar::from_grammar_json(NAMED_AB).expect("grammar");
        let input = String::from("ab");
        let tree = grammar.parse(&input).expect("parses");
        assert_eq!(
            events(&tree, &input),
            ["HashStart", "Key(\"greeting\")", "Str(\"ab\")", "HashEnd",]
        );
        // The Str event points straight into the input buffer.
        let mut ptr = None;
        tree.visit(&input, |event| {
            if let FlatEvent::Str(s) = event {
                ptr = Some(s.as_ptr());
            }
        })
        .expect("valid");
        let base = input.as_ptr() as usize;
        let ptr = ptr.expect("a string leaf") as usize;
        assert!(ptr >= base && ptr < base + input.len());
    }

    #[test]
    fn parse_into_reuses_the_cell_allocation() {
        let grammar = BatchGrammar::from_grammar_json(NAMED_AB).expect("grammar");
        let mut tree = FlatTree::default();
        grammar.parse_into("ab", &mut tree).expect("parses");
        let capacity = tree.capacity();
        let pointer = tree.cells().as_ptr();
        assert!(capacity >= tree.len());
        grammar.parse_into("ab", &mut tree).expect("parses again");
        assert_eq!(tree.capacity(), capacity, "no growth on a same-size parse");
        assert_eq!(tree.cells().as_ptr(), pointer, "the cell buffer is reused");
        assert_eq!(
            events(&tree, "ab"),
            ["HashStart", "Key(\"greeting\")", "Str(\"ab\")", "HashEnd",]
        );
    }

    #[test]
    fn parse_batch_each_bounds_the_buffer_to_the_largest_input() {
        let grammar = BatchGrammar::from_grammar_json(NAMED_AB).expect("grammar");
        let mut seen = Vec::new();
        grammar.parse_batch_each(["ab", "ab", "ab"], |index, input, result| {
            let tree = result.expect("parses");
            seen.push((index, input.len(), tree.len()));
        });
        assert_eq!(seen, [(0, 2, 8), (1, 2, 8), (2, 2, 8)]);
    }

    #[test]
    fn parse_batch_returns_one_tree_per_input() {
        let grammar = BatchGrammar::from_grammar_json(NAMED_AB).expect("grammar");
        let trees = grammar.parse_batch(["ab", "ab"]);
        assert_eq!(trees.len(), 2);
        for tree in trees {
            assert!(!tree.expect("parses").is_empty());
        }
    }

    #[test]
    fn parse_raw_matches_the_c_abi_collapsed_shape() {
        let grammar = BatchGrammar::from_grammar_json(NAMED_AB).expect("grammar");
        let tree = grammar.parse_raw("ab").expect("parses");
        // Raw collapse keeps the capture as name -> InputRef.
        assert_eq!(
            events(&tree, "ab"),
            ["HashStart", "Key(\"greeting\")", "Str(\"ab\")", "HashEnd",]
        );
    }

    #[test]
    fn parse_failure_is_a_batch_error() {
        let grammar = BatchGrammar::from_grammar_json(NAMED_AB).expect("grammar");
        let error = grammar.parse("zz").expect_err("does not parse");
        assert!(matches!(error, BatchError::Parse(_)), "{error}");
    }

    #[test]
    fn invalid_grammar_json_is_an_error() {
        let error = BatchGrammar::from_grammar_json("{not json").expect_err("rejects");
        assert!(matches!(error, BatchError::InvalidGrammar(_)), "{error}");
    }

    #[test]
    fn visit_reports_a_truncated_stream() {
        let mut tree = FlatTree::default();
        tree.cells.push(TAG_STRING);
        tree.cells.push(0);
        let error = tree.visit("ab", |_| {}).expect_err("truncated");
        assert!(
            matches!(error, FlatDecodeError::Truncated { .. }),
            "{error}"
        );
    }

    #[test]
    fn input_slice_resolves_a_string_cell_and_refuses_others() {
        let grammar = BatchGrammar::from_grammar_json(NAMED_AB).expect("grammar");
        let input = String::from("ab");
        let tree = grammar.parse(&input).expect("parses");
        let cell = tree
            .cells()
            .iter()
            .position(|cell| *cell == TAG_STRING)
            .expect("a string cell");
        assert_eq!(tree.input_slice(cell, &input), Some("ab"));
        assert_eq!(tree.input_slice(0, &input), None);
    }

    #[test]
    fn from_artifact_json_compiles_the_default_entry() {
        let artifact = include_str!("../tests/constrain_fixtures/json.json");
        let grammar =
            BatchGrammar::from_artifact_json(artifact, None).expect("artifact entry compiles");
        assert!(!grammar.grammar().atoms.is_empty());
    }
}
