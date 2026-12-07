//! The fast path's leaf table (token-width fast path, stage 2).
//!
//! The splice tiers find the edited leaf by walking the run table; the
//! walk fails to pair candidates in whole regimes (design §2.1: the
//! bridge tails). The leaf table is the O(log n) lookup that walk
//! performs, held as session state instead: one row per input leaf,
//! sorted by offset, each carrying the leaf's slot, its producer and
//! the producer's certificate (S1, [`crate::portable::token_cert`]).
//!
//! Seeding pairs the arena's leaves with the parser's recorded frames
//! by exact span and takes the INNERMOST certified record as the
//! producer: by the recording rule every `try_atom_impl` whose value is
//! an input reference records a frame, innermost first, so the first
//! certified candidate in record order is the producer the fast path
//! re-lexes (design obligation O1). A leaf with no certified producer
//! is `Unsafe` forever -- the row may be looked up but never edited
//! through the fast path.
//!
//! Maintenance (the edit steps) is deliberately not here yet: an FP step
//! changes one row's length in place (order-stable), and a probe/bridge
//! step re-pairs the re-derived item's rows; stage 4 wires both behind
//! `PARG_NO_TOKEN_FASTPATH`. This stage is the table and its pairing
//! rule, with tests.

use crate::portable::token_cert::SlotCert;

/// One input leaf: the row the fast path looks up by offset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LeafRow {
    /// The leaf's start in the input.
    pub offset: u32,
    /// The leaf's length in bytes.
    pub length: u32,
    /// The input-reference slot holding it.
    pub slot: u32,
    /// The producer's certificate (`Unsafe` refuses the fast path).
    pub cert: SlotCert,
    /// The atom whose derivation produced the leaf (the innermost
    /// certified frame); `usize::MAX` when no certified frame paired.
    pub producer: usize,
    /// The spine run and item the leaf was recorded under, once the
    /// maintenance steps attach it (`None` at seeding).
    pub run: Option<(u16, u32)>,
}

/// The leaf table: rows sorted by offset (leaves never overlap at the
/// same offset; a strictly-inside edit adds or removes none).
#[derive(Debug, Default, Clone)]
pub struct LeafTable {
    rows: Vec<LeafRow>,
}

impl LeafTable {
    /// Seed from a parse.
    ///
    /// `leaves` are `(slot, offset, length)` in any order (the arena's
    /// input references); `records` are `(atom, start, end)` in ABSOLUTE
    /// input coordinates, innermost first (the recording order);
    /// `cert` classifies an atom (the S1 certificate's `slot`). A leaf
    /// whose span matches no certified record is `Unsafe`.
    pub fn seed(
        leaves: impl IntoIterator<Item = (u32, u32, u32)>,
        records: &[(usize, u32, u32)],
        cert: impl Fn(usize) -> SlotCert,
    ) -> Self {
        // Pair by span in one pass, dense over the input and without a
        // hash: `head[start]` is the first rigid record at a start (an
        // index into `rigid`, stored + 1), `next` chains the rest.
        // Record order is innermost first, so a span is keyed once (the
        // first certified record wins) and never overwritten. Chains are
        // short (a literal and a class at most). O(leaves + records).
        let mut head: Vec<u32> = Vec::new();
        let mut next: Vec<u32> = Vec::new();
        let mut rigid: Vec<(u32, u32, usize)> = Vec::new(); // (end, start, atom)
        for &(atom, start, end) in records {
            if !cert(atom).is_rigid() {
                continue;
            }
            if head.len() <= start as usize {
                head.resize(start as usize + 1, 0);
            }
            let mut cursor = head[start as usize];
            let mut present = false;
            while cursor != 0 {
                let (e, _, _) = rigid[cursor as usize - 1];
                if e == end {
                    present = true;
                    break;
                }
                cursor = next[cursor as usize - 1];
            }
            if present {
                continue;
            }
            next.push(head[start as usize]);
            head[start as usize] = rigid.len() as u32 + 1;
            rigid.push((end, start, atom));
        }
        let producer_of = |offset: u32, length: u32| -> Option<usize> {
            let mut cursor = head.get(offset as usize).copied().unwrap_or(0);
            while cursor != 0 {
                let (end, _, atom) = rigid[cursor as usize - 1];
                if end == offset + length {
                    return Some(atom);
                }
                cursor = next[cursor as usize - 1];
            }
            None
        };
        let mut rows: Vec<LeafRow> = leaves
            .into_iter()
            .map(|(slot, offset, length)| {
                let producer = producer_of(offset, length);
                LeafRow {
                    offset,
                    length,
                    slot,
                    cert: producer.map(&cert).unwrap_or(SlotCert::Unsafe),
                    producer: producer.unwrap_or(usize::MAX),
                    run: None,
                }
            })
            .collect();
        rows.sort_unstable_by_key(|row| row.offset);
        Self { rows }
    }

    /// The arena's span shift, applied to the rows: every leaf at or
    /// past `stale_start` moved by `delta` (the same rule as
    /// `AstArena::shift_input_refs`), so the rows stay the tree's.
    /// Monotonic: the rows below stay, the rest move by one delta, so
    /// the order stands -- no re-sort.
    pub fn shift(&mut self, stale_start: u32, delta: i64) {
        for row in &mut self.rows {
            if row.offset >= stale_start {
                row.offset = ((row.offset as i64) + delta).max(0) as u32;
            }
        }
    }

    /// Give a row its producer (the lazy kernel pairing at consult).
    pub fn set_producer_at(&mut self, index: usize, producer: usize, cert: SlotCert) {
        self.rows[index].producer = producer;
        self.rows[index].cert = cert;
    }

    /// The rows, sorted by offset.
    pub fn rows(&self) -> &[LeafRow] {
        &self.rows
    }

    /// The index of the row CONTAINING `offset` (the edit point's
    /// leaf): the last row starting at or before it, when that row's
    /// span covers it.
    pub fn row_index_at(&self, offset: u32) -> Option<usize> {
        let index = match self.rows.binary_search_by_key(&offset, |row| row.offset) {
            Ok(index) => index,
            Err(0) => return None,
            Err(insert) => insert - 1,
        };
        (offset < self.rows[index].offset + self.rows[index].length).then_some(index)
    }

    /// The row CONTAINING `offset` (the edit point's leaf).
    pub fn row_at(&self, offset: u32) -> Option<&LeafRow> {
        Some(&self.rows[self.row_index_at(offset)?])
    }

    /// The row after the one at `index` (the next boundary, sorted by
    /// offset; a dead-leaf twin at the same offset is skipped).
    pub fn row_after(&self, index: usize) -> Option<&LeafRow> {
        let end = self.rows[index].offset + self.rows[index].length;
        self.rows[index + 1..].iter().find(|row| row.offset >= end)
    }

    /// Rewrite one row's length in place (the fast path's step: the
    /// edit lay strictly inside the leaf, so its start and the sort
    /// order stand).
    pub fn set_length_at(&mut self, index: usize, length: u32) {
        self.rows[index].length = length;
    }

    /// Whether every row carries a certified producer (the fast path's
    /// per-leaf gate; the grammar-wide gate is `TokenCert::fastpath_ok`).
    pub fn all_certified(&self) -> bool {
        self.rows.iter().all(|row| row.cert.is_rigid())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Two atoms: 7 is a certified literal, 3 an unsafe wrapper.
    fn cert(atom: usize) -> SlotCert {
        match atom {
            7 => SlotCert::Lit,
            8 => SlotCert::Class,
            _ => SlotCert::Unsafe,
        }
    }

    #[test]
    fn seeds_rows_sorted_by_offset_with_the_innermost_certified_producer() {
        let leaves = [(4, 12, 3), (1, 0, 5), (2, 5, 7)];
        // For the leaf at 5..12 two frames pair the span: an unsafe one
        // records first and a certified literal follows. The pairing
        // skips the unsafe frame and takes the literal.
        let records = [(3usize, 5u32, 12u32), (7, 5, 12), (8, 0, 5)];
        let table = LeafTable::seed(leaves, &records, cert);
        let offsets: Vec<u32> = table.rows().iter().map(|row| row.offset).collect();
        assert_eq!(offsets, [0, 5, 12]);
        assert_eq!(table.rows()[0].cert, SlotCert::Class);
        assert_eq!(table.rows()[0].producer, 8);
        assert_eq!(
            table.rows()[1].producer,
            7,
            "the certified frame wins over the earlier unsafe one"
        );
        assert_eq!(table.rows()[1].cert, SlotCert::Lit);
        assert_eq!(table.row_at(5).map(|row| row.slot), Some(2));
        assert_eq!(table.row_at(6).map(|row| row.slot), Some(2));
        assert_eq!(table.row_at(11).map(|row| row.slot), Some(2));
        assert_eq!(table.row_at(15), None);
        assert!(!table.all_certified());
    }

    #[test]
    fn a_leaf_without_records_is_unsafe() {
        let table = LeafTable::seed([(9, 3, 2)], &[], cert);
        assert_eq!(table.rows()[0].cert, SlotCert::Unsafe);
        assert_eq!(table.rows()[0].producer, usize::MAX);
        assert_eq!(table.row_at(3).map(|row| row.length), Some(2));
    }

    #[test]
    fn a_span_mismatch_does_not_pair() {
        // The record ends one byte past the leaf: not the same leaf.
        let table = LeafTable::seed([(1, 4, 2)], &[(7usize, 4u32, 7u32)], cert);
        assert_eq!(table.rows()[0].cert, SlotCert::Unsafe);
        assert_eq!(table.rows()[0].producer, usize::MAX);
    }

    #[test]
    fn the_shift_moves_the_suffix_rows_and_keeps_the_order() {
        let table = LeafTable::seed(
            [(1, 0, 2), (2, 2, 2), (3, 4, 2)],
            &[(7, 0, 2), (8, 2, 4)],
            cert,
        );
        let mut table = table;
        table.shift(2, 3);
        let offsets: Vec<(u32, u32, u32)> = table
            .rows()
            .iter()
            .map(|r| (r.offset, r.length, r.slot))
            .collect();
        assert_eq!(offsets, vec![(0, 2, 1), (5, 2, 2), (7, 2, 3)]);
        assert_eq!(table.row_at(6).map(|r| r.slot), Some(2));
        // A deletion moves the suffix back.
        table.shift(5, -4);
        let offsets: Vec<(u32, u32)> = table.rows().iter().map(|r| (r.offset, r.slot)).collect();
        assert_eq!(offsets, vec![(0, 1), (1, 2), (3, 3)]);
    }

    #[test]
    fn a_fully_certified_table_reports_it() {
        let table = LeafTable::seed([(1, 0, 2), (2, 2, 2)], &[(7, 0, 2), (8, 2, 4)], cert);
        assert!(table.all_certified());
        assert!(table.rows().iter().all(|row| row.run.is_none()));
    }
}
