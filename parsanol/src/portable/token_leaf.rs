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
    /// The arena's span shifts not yet applied to the rows (the step's
    /// O(rows) pass deferred: a shift is monotonic, so the rows stay
    /// sorted under it and lookups apply the pending shifts to a key).
    /// Materialized when a few accumulate.
    pending: Vec<(u32, i64)>,
}

/// Pending shifts kept before a materialization (each lookup applies
/// them per probe; a materialization is one O(rows) pass).
const PENDING_MAX: usize = 4;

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
        Self {
            rows,
            pending: Vec::new(),
        }
    }

    /// A row's offset in the CURRENT coordinates: the pending shifts
    /// applied in order (each cutoff is in the coordinates the earlier
    /// shifts produced).
    #[inline]
    fn key(&self, row: &LeafRow) -> u32 {
        let mut offset = row.offset as i64;
        for &(cutoff, delta) in &self.pending {
            if offset >= cutoff as i64 {
                offset += delta;
            }
        }
        offset.max(0) as u32
    }

    /// The row as the current coordinates see it.
    #[inline]
    fn effective(&self, row: &LeafRow) -> LeafRow {
        let mut row = *row;
        row.offset = self.key(&row);
        row
    }

    /// The arena's span shift (the same rule as `AstArena::shift_input_refs`):
    /// every leaf at or past `stale_start` moved by `delta`. Monotonic --
    /// the rows below stay, the rest move by one delta, so the order
    /// stands. Deferred: the rows are not walked until a few shifts
    /// accumulate; lookups apply the pending shifts to their key.
    pub fn shift(&mut self, stale_start: u32, delta: i64) {
        if self.pending.len() >= PENDING_MAX {
            self.materialize();
        }
        self.pending.push((stale_start, delta));
    }

    /// Apply the pending shifts to the rows (one O(rows) pass).
    fn materialize(&mut self) {
        if self.pending.is_empty() {
            return;
        }
        let pending = std::mem::take(&mut self.pending);
        for row in &mut self.rows {
            let mut offset = row.offset as i64;
            for &(cutoff, delta) in &pending {
                if offset >= cutoff as i64 {
                    offset += delta;
                }
            }
            row.offset = offset.max(0) as u32;
        }
    }

    /// Force the pending shifts into the stored coordinates (the
    /// item-scoped repair works on stored offsets; the incumbent step
    /// pays one O(rows) pass either way).
    pub fn materialize_now(&mut self) {
        self.materialize();
    }

    /// Remove the rows whose offset lies inside one of `drop_spans`
    /// (the item the step re-derived, and the fresh sibling tails) and
    /// return them (the caller restores the memo-hit survivors by
    /// slot). `drop_spans` must be SORTED by start (the repair sorts
    /// the fresh leaves' spans); rows keep their order.
    pub fn drop_spans(&mut self, drop_spans: &[(u32, u32)]) -> Vec<LeafRow> {
        self.materialize();
        if drop_spans.is_empty() {
            return Vec::new();
        }
        let mut rows = std::mem::take(&mut self.rows);
        let mut dropped = Vec::new();
        let mut kept = Vec::with_capacity(rows.len());
        for row in rows.drain(..) {
            // The spans are sorted by start and leaf-sized: the
            // containing one, if any, is among the last two starting
            // at or before this offset.
            let idx = drop_spans.partition_point(|&(lo, _)| lo <= row.offset);
            let dead = drop_spans[..idx]
                .iter()
                .rev()
                .take(2)
                .any(|&(lo, hi)| row.offset >= lo && row.offset < hi);
            if dead {
                dropped.push(row);
            } else {
                kept.push(row);
            }
        }
        self.rows = kept;
        dropped
    }

    /// Insert rows (already sorted by offset) keeping the table's
    /// order: the item-scoped repair's adds, merged with the survivors.
    pub fn insert_sorted(&mut self, mut add: Vec<LeafRow>) {
        if add.is_empty() {
            return;
        }
        add.sort_unstable_by_key(|row| row.offset);
        let mut rows = std::mem::take(&mut self.rows);
        let mut out = Vec::with_capacity(rows.len() + add.len());
        let mut ai = 0usize;
        for row in rows.drain(..) {
            while ai < add.len() && add[ai].offset < row.offset {
                out.push(add[ai]);
                ai += 1;
            }
            out.push(row);
        }
        out.extend_from_slice(&add[ai..]);
        self.rows = out;
    }

    /// Give a row its producer (the lazy kernel pairing at consult).
    pub fn set_producer_at(&mut self, index: usize, producer: usize, cert: SlotCert) {
        self.rows[index].producer = producer;
        self.rows[index].cert = cert;
    }

    /// The rows, sorted by offset, in the table's STORED coordinates --
    /// before any pending shift (the step defers shifts; the engine reads
    /// the current coordinates through the `effective_` readers).
    pub fn rows(&self) -> &[LeafRow] {
        &self.rows
    }

    /// The rows, sorted by offset, in the current coordinates (the
    /// pending shifts applied; tests and diagnostics).
    pub fn effective_rows(&self) -> Vec<LeafRow> {
        self.rows.iter().map(|row| self.effective(row)).collect()
    }

    /// The row at `index` in the current coordinates.
    pub fn row_at_index(&self, index: usize) -> LeafRow {
        self.effective(&self.rows[index])
    }

    /// The index of the row CONTAINING `offset` (the edit point's
    /// leaf): the last row starting at or before it, when that row's
    /// span covers it.
    pub fn row_index_at(&self, offset: u32) -> Option<usize> {
        // The last row whose (current) offset is at or before `offset`.
        let index = self.rows.partition_point(|row| self.key(row) <= offset);
        if index == 0 {
            return None;
        }
        let last = index - 1;
        let row = &self.rows[last];
        (offset < self.key(row) + row.length).then_some(last)
    }

    /// The row CONTAINING `offset` in the table's stored coordinates
    /// (before any pending shift).
    pub fn row_at(&self, offset: u32) -> Option<&LeafRow> {
        let index = self.rows.binary_search_by_key(&offset, |row| row.offset);
        let index = match index {
            Ok(index) => index,
            Err(0) => return None,
            Err(insert) => insert - 1,
        };
        let row = &self.rows[index];
        (offset < row.offset + row.length).then_some(row)
    }

    /// The row CONTAINING `offset` (the edit point's leaf) in the CURRENT
    /// coordinates -- what the fast path consults.
    pub fn effective_row_at(&self, offset: u32) -> Option<LeafRow> {
        Some(self.row_at_index(self.row_index_at(offset)?))
    }

    /// The row after the one at `index` (the next boundary, sorted by
    /// offset) in the table's stored coordinates.
    pub fn row_after(&self, index: usize) -> Option<&LeafRow> {
        let end = self.rows[index].offset + self.rows[index].length;
        self.rows[index + 1..].iter().find(|row| row.offset >= end)
    }

    /// The row after the one at `index` (the next boundary, sorted by
    /// offset) in the CURRENT coordinates -- what the fast path's
    /// boundary check reads.
    pub fn effective_row_after(&self, index: usize) -> Option<LeafRow> {
        let end = self.key(&self.rows[index]) + self.rows[index].length;
        self.rows[index + 1..]
            .iter()
            .map(|row| self.effective(row))
            .find(|row| row.offset >= end)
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
        let offsets: Vec<u32> = table
            .effective_rows()
            .iter()
            .map(|row| row.offset)
            .collect();
        assert_eq!(offsets, [0, 5, 12]);
        assert_eq!(table.effective_rows()[0].cert, SlotCert::Class);
        assert_eq!(table.effective_rows()[0].producer, 8);
        assert_eq!(
            table.effective_rows()[1].producer,
            7,
            "the certified frame wins over the earlier unsafe one"
        );
        assert_eq!(table.effective_rows()[1].cert, SlotCert::Lit);
        assert_eq!(table.effective_row_at(5).map(|row| row.slot), Some(2));
        assert_eq!(table.effective_row_at(6).map(|row| row.slot), Some(2));
        assert_eq!(table.effective_row_at(11).map(|row| row.slot), Some(2));
        assert_eq!(table.effective_row_at(15), None);
        assert!(!table.all_certified());
    }

    #[test]
    fn a_leaf_without_records_is_unsafe() {
        let table = LeafTable::seed([(9, 3, 2)], &[], cert);
        assert_eq!(table.effective_rows()[0].cert, SlotCert::Unsafe);
        assert_eq!(table.effective_rows()[0].producer, usize::MAX);
        assert_eq!(table.effective_row_at(3).map(|row| row.length), Some(2));
    }

    #[test]
    fn a_span_mismatch_does_not_pair() {
        // The record ends one byte past the leaf: not the same leaf.
        let table = LeafTable::seed([(1, 4, 2)], &[(7usize, 4u32, 7u32)], cert);
        assert_eq!(table.effective_rows()[0].cert, SlotCert::Unsafe);
        assert_eq!(table.effective_rows()[0].producer, usize::MAX);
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
            .effective_rows()
            .iter()
            .map(|r| (r.offset, r.length, r.slot))
            .collect();
        assert_eq!(offsets, vec![(0, 2, 1), (5, 2, 2), (7, 2, 3)]);
        assert_eq!(table.effective_row_at(6).map(|r| r.slot), Some(2));
        // A deletion moves the suffix back.
        table.shift(5, -4);
        let offsets: Vec<(u32, u32)> = table
            .effective_rows()
            .iter()
            .map(|r| (r.offset, r.slot))
            .collect();
        assert_eq!(offsets, vec![(0, 1), (1, 2), (3, 3)]);
        // Lookups see the current coordinates while the shifts pend.
        assert_eq!(table.effective_row_at(1).map(|r| r.slot), Some(2));
        assert_eq!(
            table.effective_row_at(0).map(|r| (r.slot, r.offset)),
            Some((1, 0))
        );
        // (The two artificial shifts made the rows overlap: the next row
        // starting at or after row 0's end [0, 2) is slot 3's at 3.)
        assert_eq!(table.effective_row_after(0).map(|r| r.offset), Some(3));
        // Many shifts materialize once and agree with the lookups.
        for i in 0..10 {
            table.shift(100 + i, 1);
        }
        let materialized: Vec<u32> = table.effective_rows().iter().map(|r| r.offset).collect();
        let by_lookup: Vec<u32> = (0..materialized.len())
            .map(|i| table.row_at_index(i).offset)
            .collect();
        assert_eq!(materialized, by_lookup);
    }

    #[test]
    fn a_fully_certified_table_reports_it() {
        let table = LeafTable::seed([(1, 0, 2), (2, 2, 2)], &[(7, 0, 2), (8, 2, 4)], cert);
        assert!(table.all_certified());
        assert!(table.effective_rows().iter().all(|row| row.run.is_none()));
    }

    fn row(offset: u32, length: u32, slot: u32) -> LeafRow {
        LeafRow {
            offset,
            length,
            slot,
            cert: SlotCert::Lit,
            producer: 7,
            run: None,
        }
    }

    // The item-scoped repair's table ops: the re-derived region drops
    // its rows and the re-paired rows splice in, one O(rows) pass
    // each, with pending shifts materialized first.
    #[test]
    fn the_region_edits_drop_and_splice_in_order() {
        let mut table = LeafTable::seed(
            [(1, 0, 4), (2, 4, 4), (3, 8, 4), (4, 12, 4)],
            &[(7, 0, 4), (8, 4, 8), (7, 8, 4), (8, 12, 4)],
            cert,
        );
        // Pending shifts apply to the drop test: the rows at 8 and 12
        // moved +3 by an arena shift before the edit lands.
        table.shift(8, 3);
        let dropped = table.drop_spans(&[(9, 14)]);
        let survivors: Vec<u32> = table.effective_rows().iter().map(|r| r.slot).collect();
        assert_eq!(survivors, vec![1, 2, 4], "only the rows in the span go");
        assert_eq!(
            dropped.iter().map(|r| r.slot).collect::<Vec<_>>(),
            vec![3],
            "the dropped row comes back in CURRENT coordinates"
        );
        assert_eq!(dropped[0].offset, 11, "8 + the pending shift 3");
        // The re-paired rows splice in sorted.
        table.insert_sorted(vec![row(9, 2, 9), row(11, 4, 10)]);
        let offsets: Vec<u32> = table.effective_rows().iter().map(|r| r.offset).collect();
        assert_eq!(offsets, vec![0, 4, 9, 11, 15]);
        assert_eq!(table.effective_row_at(12).map(|r| r.slot), Some(10));
    }

    #[test]
    fn a_drop_outside_every_row_is_a_no_op() {
        let mut table = LeafTable::seed([(1, 0, 4)], &[(7, 0, 4)], cert);
        let dropped = table.drop_spans(&[(100, 200)]);
        assert!(dropped.is_empty());
        assert_eq!(table.effective_rows().len(), 1);
        table.insert_sorted(vec![]);
        assert_eq!(table.effective_rows().len(), 1);
    }

    #[test]
    fn the_repair_row_of_a_region_carries_the_recorded_producer() {
        // (the pairing itself is exercised through the engine; here the
        // table only carries the row it is given)
        let mut table = LeafTable::seed([(1, 0, 4)], &[(7, 0, 4)], cert);
        table.drop_spans(&[(0, 5)]);
        table.insert_sorted(vec![row(0, 4, 1)]);
        let only = table.row_at_index(0);
        assert_eq!(only.producer, 7);
        assert_eq!(only.cert, SlotCert::Lit);
    }
}
