//! Read-extent marks (token-width fast path, stage 3).
//!
//! Design obligation O5: a FAILED terminal attempt that read bytes
//! inside a leaf's span can FLIP to success after an edit that leaves
//! the leaf's span alone, changing the chosen branch (the design's
//! `A = Str "{\"aX"` construct: the attempt fails at the leaf's kernel
//! byte; the edit changes that byte; the leaf still matches but the
//! attempt now succeeds). A leaf a failed attempt ever read strictly
//! inside its span is CONTESTED, and the fast path refuses to re-lex
//! it. Position-only failure tracking cannot see this: the failure
//! position sits at the leaf's start.
//!
//! During a session's parses, every failed terminal records the bytes
//! its attempt read on a per-byte array:
//!
//! - a `Str` mismatch reads its whole pattern span; a pattern that
//!   overruns the input reads to the input's end;
//! - a character-class mismatch reads one codepoint;
//! - a general anchored regex reads to the input's end (the lazy-DFA
//!   scan may touch anywhere; the over-mark only refuses, which is the
//!   safe direction, and stage 1's certificate already refuses general
//!   regex leaves);
//! - a failure at end-of-input reads nothing and records nothing.
//!
//! Marks are session state, held by the incremental parser and handed
//! to the portable parser for each parse (the same in/out discipline
//! as the memo cache). They are never cleared between steps — a stale
//! mark only refuses, which is safe — they splice at the edit exactly
//! as the memo keys do (the replaced span resets to zeros: the new
//! bytes have not been read; the suffix shifts with the array), and a
//! cold full parse starts a fresh document history, so it resets them.

/// The failed-attempt read extents of one session, per input byte.
#[derive(Debug, Default)]
pub(crate) struct ReadMarks {
    marks: Vec<u8>,
    /// Whether the last splice's replaced span carried a mark (a
    /// deletion leaves no span to inherit into, so the fact rides here).
    last_splice_read: bool,
    /// The raw record tuples of the session, in order (test audit:
    /// the differential spec replays them through an independent
    /// set-transform and compares against the array).
    #[cfg(test)]
    log: Vec<(usize, usize)>,
}

impl ReadMarks {
    pub(crate) fn new(input_len: usize) -> Self {
        Self {
            marks: vec![0; input_len],
            last_splice_read: false,
            #[cfg(test)]
            log: Vec::new(),
        }
    }

    /// Mark `[start, end)` as read by a failed attempt. Clamped to the
    /// array; empty ranges record nothing (a failure at end-of-input
    /// read no bytes).
    pub(crate) fn record(&mut self, start: usize, end: usize) {
        let end = end.min(self.marks.len());
        if start >= end {
            return;
        }
        for byte in &mut self.marks[start..end] {
            *byte = 1;
        }
        #[cfg(test)]
        self.log.push((start, end));
    }

    /// Whether any mark lies strictly inside `(start, end)` — the
    /// contested-leaf query: a mark at a leaf's start (the common
    /// first-byte failure) does not contest it, a mark in its interior
    /// does.
    /// (Stage 4's contested-leaf query reads this.)
    #[allow(dead_code)] // wired by the fast path in stage 4
    pub(crate) fn contested(&self, start: usize, end: usize) -> bool {
        let end = end.min(self.marks.len());
        let from = start.saturating_add(1);
        if from >= end {
            return false;
        }
        self.marks[from..end].iter().any(|&byte| byte != 0)
    }

    /// The edit's splice. The suffix — byte-identical, like the memo
    /// keys — shifts with the array. The replaced span
    /// `[edit_start, edit_end_old)` becomes the new bytes' span, and
    /// that span INHERITS the old span's history: a failed attempt
    /// that read inside the replaced span could flip to success on the
    /// new bytes (obligation O5 -- THE case the marks exist for), so
    /// when any old byte there was marked the whole new span is. A
    /// stale mark only refuses, which is the safe direction; zeroing
    /// the span would forget the attempt ever read there. An insertion
    /// (an empty old span) brings no history: its bytes start unread.
    /// `delta` is the edit's NET length change (new length minus old),
    /// negative for a deletion; the array's length follows the input's.
    pub(crate) fn splice(&mut self, edit_start: usize, edit_end_old: usize, delta: i64) {
        let end = edit_end_old.min(self.marks.len());
        let start = edit_start.min(end);
        let read_before = self.marks[start..end].iter().any(|&byte| byte != 0);
        self.last_splice_read = read_before;
        let fill = u8::from(read_before);
        // The replaced span becomes the NEW bytes' span: its length is
        // the old one plus the delta (a same-length replacement keeps
        // it, a deletion empties it, an insertion fills it).
        let new_len = ((end - start) as i64 + delta).max(0) as usize;
        self.marks
            .splice(start..end, std::iter::repeat_n(fill, new_len));
    }

    /// A cold full parse: the document history starts over. The audit
    /// log records a reset sentinel so the differential spec sees the
    /// history break.
    #[allow(dead_code)] // wired by the fast path in stage 4
    pub(crate) fn reset(&mut self, input_len: usize) {
        self.marks.clear();
        self.marks.resize(input_len, 0);
        #[cfg(test)]
        self.log.push((usize::MAX, usize::MAX));
    }

    #[allow(dead_code)] // wired by the fast path in stage 4
    /// Whether a failed attempt read a byte the edit changed -- the
    /// precise obligation O5: an attempt's outcome is a function of the
    /// bytes it read, so it can flip only if one of THEM changed. A
    /// replacement's new span carries the old span's marks (the splice
    /// inherits them); a deletion has no span, so the splice remembers;
    /// an insertion changes no existing byte, but an extent that read
    /// ACROSS the insertion point read the byte at the old position.
    /// Called in the coordinates AFTER the splice.
    pub(crate) fn edit_read(&self, start: usize, old_length: usize, new_length: usize) -> bool {
        if old_length == 0 {
            return self.marked(start + new_length);
        }
        if new_length == 0 {
            return self.last_splice_read;
        }
        self.any_mark_in(start, start + new_length)
    }

    /// Whether `pos` carries a mark (clamped).
    #[inline]
    pub(crate) fn marked(&self, pos: usize) -> bool {
        self.marks.get(pos).is_some_and(|&byte| byte != 0)
    }

    /// Whether any byte in `[start, end)` carries a mark (clamped).
    pub(crate) fn any_mark_in(&self, start: usize, end: usize) -> bool {
        let end = end.min(self.marks.len());
        start < end && self.marks[start..end].iter().any(|&byte| byte != 0)
    }

    /// The first marked byte strictly inside `(start, end)` (the
    /// refusal diagnostic).
    #[allow(dead_code)] // read under PARG_FASTPATH_DIAG
    pub(crate) fn first_mark_inside(&self, start: usize, end: usize) -> Option<usize> {
        let end = end.min(self.marks.len());
        ((start + 1)..end).find(|&i| self.marks[i] != 0)
    }

    pub(crate) fn len(&self) -> usize {
        self.marks.len()
    }

    /// The marked positions (test and diagnostics).
    #[cfg(test)]
    pub(crate) fn positions(&self) -> Vec<usize> {
        self.marks
            .iter()
            .enumerate()
            .filter(|(_, &byte)| byte != 0)
            .map(|(i, _)| i)
            .collect()
    }

    /// The session's raw record tuples after index `n` (test audit).
    #[cfg(test)]
    pub(crate) fn log_since(&self, n: usize) -> &[(usize, usize)] {
        &self.log[n..]
    }

    /// The log's length so far (test audit).
    #[cfg(test)]
    pub(crate) fn log_len(&self) -> usize {
        self.log.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_and_clamps_to_the_input() {
        let mut marks = ReadMarks::new(8);
        marks.record(2, 5);
        assert_eq!(marks.positions(), vec![2, 3, 4]);
        // A span overrunning the input clamps to the array's end.
        marks.record(6, 20);
        assert_eq!(marks.positions(), vec![2, 3, 4, 6, 7]);
        // Empty and reversed ranges record nothing.
        marks.record(3, 3);
        marks.record(5, 5);
        assert_eq!(marks.positions(), vec![2, 3, 4, 6, 7]);
    }

    #[test]
    fn a_mark_at_a_leaf_start_does_not_contest_it_an_interior_one_does() {
        let mut marks = ReadMarks::new(16);
        // The leaf [4, 9): a failed attempt that read only its first
        // byte (a mark at 4) leaves it uncontested ...
        marks.record(4, 5);
        assert!(!marks.contested(4, 9));
        // ... one that read strictly inside it contests it ...
        marks.record(5, 7);
        assert!(marks.contested(4, 9));
        // ... and so does one that reached its end from inside (a mark
        // at 8, the last interior byte).
        let mut marks = ReadMarks::new(16);
        marks.record(8, 12);
        assert!(marks.contested(4, 9));
        // Degenerate spans: nothing strictly inside.
        assert!(!ReadMarks::new(4).contested(1, 2));
        assert!(!ReadMarks::new(4).contested(2, 2));
    }

    #[test]
    fn the_splice_shifts_the_suffix_and_the_replaced_span_inherits_its_marks() {
        let seed = || {
            let mut marks = ReadMarks::new(10);
            marks.record(1, 2); // prefix
            marks.record(5, 6); // INSIDE the edit span [4, 6): a failed attempt read byte 5
            marks.record(8, 9); // suffix
            marks
        };
        // An insertion of 3 bytes at 3 (an empty old span: no history
        // to inherit): everything at or past 3 shifts by 3, the new
        // bytes start unread.
        let mut marks = seed();
        marks.splice(3, 3, 3);
        assert_eq!(marks.positions(), vec![1, 8, 11]);
        assert_eq!(marks.len(), 13);
        // A replace of [4, 6) by 3 bytes (net +1): a failed attempt
        // read byte 5, so the leaf stays contested -- the whole new
        // span carries the mark. The suffix shifts by the net delta.
        let mut marks = seed();
        marks.splice(4, 6, 1);
        assert_eq!(marks.positions(), vec![1, 4, 5, 6, 9]);
        assert_eq!(marks.len(), 11);
        // A same-length replacement of a read span keeps the array's
        // length and the inherited marks.
        let mut marks = seed();
        marks.splice(4, 6, 0);
        assert_eq!(marks.positions(), vec![1, 4, 5, 8]);
        assert_eq!(marks.len(), 10);
        // A replace of an UNREAD span by 1 byte (net -1): nothing to
        // inherit, the new byte is unread; the suffix shifts back.
        let mut marks = ReadMarks::new(10);
        marks.record(1, 2);
        marks.record(8, 9);
        marks.splice(4, 6, -1);
        assert_eq!(marks.positions(), vec![1, 7]);
        assert_eq!(marks.len(), 9);
        // A deletion of the read span [4, 6) (net -2): the leaf lost
        // its interior; the suffix shifts back and nothing resurfaces.
        let mut marks = seed();
        marks.splice(4, 6, -2);
        assert_eq!(marks.positions(), vec![1, 6]);
        assert_eq!(marks.len(), 8);
        assert!(
            marks.edit_read(4, 2, 0),
            "the deletion of a read span is remembered"
        );
    }

    /// The precise rule: only an edit at bytes some attempt READ
    /// refuses. A first-byte failure elsewhere in the leaf, or beside
    /// an insertion, does not.
    #[test]
    fn only_an_edit_at_a_read_byte_is_contested() {
        // The leaf [3, 12); a failed attempt read [7, 9).
        let mut marks = ReadMarks::new(16);
        marks.record(7, 9);
        // Replace byte 4 (unread), same length: fine.
        marks.splice(4, 5, 0);
        assert!(!marks.edit_read(4, 1, 1));
        // Replace byte 8 (read), same length: refused -- the new byte
        // inherits the read.
        marks.splice(8, 9, 0);
        assert!(marks.edit_read(8, 1, 1));
        assert_eq!(
            marks.len(),
            16,
            "a same-length edit keeps the array's length"
        );
        // A deletion of a read byte: the span is gone, the fact stays.
        marks.splice(8, 9, -1);
        assert!(marks.edit_read(8, 1, 0));
        // A deletion of unread bytes: fine.
        let mut marks = ReadMarks::new(16);
        marks.record(7, 9);
        marks.splice(10, 12, -2);
        assert!(!marks.edit_read(10, 2, 0));
        // An insertion at a byte some attempt read (an extent that
        // crossed the point): refused; beside a first-byte mark: fine.
        let mut marks = ReadMarks::new(16);
        marks.record(5, 8);
        marks.splice(7, 7, 2);
        assert!(
            marks.edit_read(7, 0, 2),
            "the extent read across the insertion point"
        );
        let mut marks = ReadMarks::new(16);
        marks.record(5, 6);
        marks.splice(7, 7, 2);
        assert!(!marks.edit_read(7, 0, 2));
    }

    /// The O5 construct end to end on the array: the leaf [3, 9) with
    /// a failed attempt that read its byte 5; an edit strictly inside
    /// the leaf at [5, 6) keeps the leaf contested on the new bytes.
    #[test]
    fn an_edit_inside_a_leaf_the_attempts_read_keeps_it_contested() {
        let mut marks = ReadMarks::new(12);
        marks.record(3, 9); // the design's `Str "{\"aX"` reading into the kernel
        assert!(marks.contested(3, 9));
        // Replace byte 5 (one byte for three): the leaf is now [3, 11).
        marks.splice(5, 6, 3);
        assert!(marks.contested(3, 11));
        // The common case stays clear: a first-byte failure at a leaf's
        // start never contests it, before or after an edit inside.
        let mut marks = ReadMarks::new(12);
        marks.record(3, 4);
        assert!(!marks.contested(3, 9));
        marks.splice(5, 6, 0);
        assert!(!marks.contested(3, 8));
    }

    #[test]
    fn a_cold_reset_clears_everything_and_resizes() {
        let mut marks = ReadMarks::new(10);
        marks.record(0, 10);
        marks.reset(4);
        assert_eq!(marks.positions(), Vec::<usize>::new());
        assert_eq!(marks.len(), 4);
        // The audit log names the reset explicitly (the pre-reset
        // records stay: the log is the session's history).
        assert_eq!(marks.log_since(0).last(), Some(&(usize::MAX, usize::MAX)));
    }
}
