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

/// One pending splice: the stored array had `marks[start..start +
/// old_len]` replaced by `new_len` copies of `fill`. The same
/// deferred-shift rule the arena and leaf table use (rs#1080): the
/// array stays in the frame of the last materialization and every
/// reader resolves through the list.
#[derive(Debug, Clone, Copy)]
struct Splice {
    start: usize,
    old_len: usize,
    new_len: usize,
    fill: u8,
}

/// The failed-attempt read extents of one session, per input byte.
#[derive(Debug, Default)]
pub(crate) struct ReadMarks {
    /// Per byte: 0 unmarked, 1 marked (unexplained), or `body + 2` when
    /// every failed attempt that read the byte was a first-byte failure
    /// inside a repetition-body iteration of `body` that started AT that
    /// byte. The boundary splice's U check accepts a marked edited byte
    /// when the repeated body it re-simulated is the only source.
    ///
    /// Stored in the coordinates of the last materialization: a splice
    /// is a push onto `pending` (rs#1099 -- the per-step splice pass
    /// was an O(tail) memmove of the whole array: 0.8 us on doc0, 2.8
    /// us on doc3), and every reader below resolves through it.
    marks: Vec<u8>,
    /// The splices since the last materialization, in edit order.
    /// Bounded by [`ReadMarks::PENDING_MAX`]: the O(document) pass
    /// runs once that many accumulate or before a record writes.
    pending: Vec<Splice>,
    /// The array's length in CURRENT coordinates.
    cur_len: usize,
    /// Whether the last splice's replaced span carried a mark (a
    /// deletion leaves no span to inherit into, so the fact rides here).
    last_splice_read: bool,
    /// The raw provenance tag of the last splice's replaced span: 0
    /// unread, `body + 2` explained by one repetition body at that
    /// span's start, [`UNEXPLAINED`] otherwise.
    last_splice_origin: u16,
    /// The raw record tuples of the session, in order (test audit:
    /// the differential spec replays them through an independent
    /// set-transform and compares against the array).
    #[cfg(test)]
    log: Vec<(usize, usize)>,
}

/// Origin marker for a mark not explained by a repetition-body attempt
/// starting at that byte.
pub(crate) const UNEXPLAINED: u16 = u16::MAX;

impl ReadMarks {
    /// Splices kept pending before the O(document) materialization: a
    /// mark query walks the pending list and splits its range through
    /// it on two fixed stack arrays (`2 * PENDING_MAX + 1` pieces), so
    /// the batch stays small enough to keep that walk and those arrays
    /// short while the materialization stays amortized out of the step
    /// (doc3's splice was 2.8 us per step; at 16 it is ~0.1 us amortized).
    const PENDING_MAX: usize = 16;

    pub(crate) fn new(input_len: usize) -> Self {
        Self {
            marks: vec![0; input_len],
            pending: Vec::new(),
            cur_len: input_len,
            last_splice_read: false,
            last_splice_origin: 0,
            #[cfg(test)]
            log: Vec::new(),
        }
    }

    /// Map a current-coordinate position back through the pending
    /// splices: `(stored position, Some(fill))` when it lands inside a
    /// splice's new span, `(stored position, None)` when it maps to a
    /// stored byte (possibly past `marks`, which reads as unmarked).
    #[inline]
    fn map_current(&self, mut pos: usize) -> (usize, Option<u8>) {
        for s in self.pending.iter().rev() {
            if pos < s.start {
                continue;
            }
            if pos < s.start + s.new_len {
                return (0, Some(s.fill));
            }
            pos = pos - s.new_len + s.old_len;
        }
        (pos, None)
    }

    /// The raw mark byte at a current-coordinate position (0 when past
    /// the array).
    #[inline]
    fn raw_at(&self, pos: usize) -> u8 {
        let (stored, fill) = self.map_current(pos);
        match fill {
            Some(f) => f,
            None => self.marks.get(stored).copied().unwrap_or(0),
        }
    }

    /// Whether any byte in the current-coordinate range `[start, end)`
    /// carries a mark: the range is decomposed through the pending
    /// splices (a piece inside a splice's new span tests its fill). The
    /// pieces are the intervals between the splices' boundaries, so at
    /// most `2 * pending + 1` of them -- two stack arrays, no
    /// allocation (this runs on every fast-path step).
    fn any_mark_current(&self, start: usize, end: usize) -> bool {
        if start >= end {
            return false;
        }
        // A keystroke's edit span is a byte or three: resolve it byte by
        // byte through the pending list. The interval decomposition
        // below zeroes two `2 * PENDING_MAX + 1`-pair stack arrays (~1 KB)
        // before walking the pending list; at one byte the per-byte walk
        // is one reverse pass and one array read (rs#1099: the splice
        // measured ~250 ns per step for exactly this).
        const SMALL: usize = 8;
        if end - start <= SMALL {
            return (start..end).any(|p| self.raw_at(p) != 0);
        }
        const CAP: usize = 2 * ReadMarks::PENDING_MAX + 1;
        let mut cur = [(0usize, 0usize); CAP];
        let mut scratch = [(0usize, 0usize); CAP];
        let mut n = 1usize;
        cur[0] = (start, end);
        for s in self.pending.iter().rev() {
            let mut m = 0usize;
            for &(a, b) in &cur[..n] {
                if b <= s.start {
                    scratch[m] = (a, b);
                    m += 1;
                    continue;
                }
                if a < s.start {
                    scratch[m] = (a, s.start);
                    m += 1;
                }
                let lo = a.max(s.start);
                let hi = b.min(s.start + s.new_len);
                if lo < hi && s.fill != 0 {
                    return true;
                }
                if b > s.start + s.new_len {
                    let na = lo.max(s.start + s.new_len) - s.new_len + s.old_len;
                    let nb = b - s.new_len + s.old_len;
                    scratch[m] = (na, nb);
                    m += 1;
                }
            }
            debug_assert!(m <= CAP);
            cur[..m].copy_from_slice(&scratch[..m]);
            n = m;
        }
        for &(a, b) in &cur[..n] {
            let b = b.min(self.marks.len());
            if a < b && self.marks[a..b].iter().any(|&byte| byte != 0) {
                return true;
            }
        }
        false
    }

    /// Write the pending splices into the array (the O(document) pass
    /// the fast path's splice used to pay every step).
    fn materialize(&mut self) {
        if self.pending.is_empty() {
            return;
        }
        for s in std::mem::take(&mut self.pending) {
            let end = (s.start + s.old_len).min(self.marks.len());
            let start = s.start.min(end);
            self.marks
                .splice(start..end, std::iter::repeat_n(s.fill, s.new_len));
        }
    }

    /// Mark `[start, end)` as read by a failed attempt. Clamped to the
    /// array; empty ranges record nothing (a failure at end-of-input
    /// read no bytes). Writes the pending splices first: the records
    /// come from a parse, which is not a fast-path step.
    pub(crate) fn record(&mut self, start: usize, end: usize) {
        self.materialize();
        let end = end.min(self.marks.len());
        if start >= end {
            return;
        }
        for mark in &mut self.marks[start..end] {
            *mark = 1;
        }
        #[cfg(test)]
        self.log.push((start, end));
    }

    /// Mark a failed attempt whose read began at the start of a
    /// repetition-body iteration: its first byte is explained by
    /// `body`, any byte past the start is not (the iteration started
    /// before it).
    pub(crate) fn record_body(&mut self, start: usize, end: usize, body: usize) {
        self.materialize();
        let end = end.min(self.marks.len());
        if start >= end {
            return;
        }
        for mark in &mut self.marks[(start + 1)..end] {
            *mark = 1;
        }
        let tag = body
            .checked_add(2)
            .filter(|&t| t <= u8::MAX as usize)
            .map(|t| t as u8);
        self.marks[start] = match (self.marks[start], tag) {
            (0, Some(t)) => t,
            (b, Some(t)) if b == t => b,
            _ => 1,
        };
        #[cfg(test)]
        self.log.push((start, end));
    }

    /// The decoded origin code at `pos`: 0 unmarked, `body + 1` when
    /// explained, or [`UNEXPLAINED`].
    #[cfg(test)]
    #[inline]
    pub(crate) fn origin_at(&self, pos: usize) -> u16 {
        match self.raw_at(pos) {
            0 => 0,
            1 => UNEXPLAINED,
            b => b as u16 - 1,
        }
    }

    /// Whether the mark at `pos` was recorded only by failed attempts
    /// of the repetition body `body` starting at that byte.
    #[inline]
    pub(crate) fn byte_explained_by(&self, pos: usize, body: usize) -> bool {
        body.checked_add(2)
            .filter(|&t| t <= u8::MAX as usize)
            .is_some_and(|t| self.raw_at(pos) == t as u8)
    }

    /// Whether the last splice's deleted span was marked only by failed
    /// attempts of the repetition body `body` starting at its first
    /// byte.
    #[inline]
    pub(crate) fn last_splice_explained_by(&self, body: usize) -> bool {
        body.checked_add(2)
            .filter(|&t| t <= u8::MAX as usize)
            .is_some_and(|t| self.last_splice_origin == t as u16)
    }

    /// Whether any mark lies strictly inside `(start, end)` — the
    /// contested-leaf query: a mark at a leaf's start (the common
    /// first-byte failure) does not contest it, a mark in its interior
    /// does.
    /// (Stage 4's contested-leaf query reads this.)
    #[allow(dead_code)] // wired by the fast path in stage 4
    pub(crate) fn contested(&self, start: usize, end: usize) -> bool {
        let end = end.min(self.cur_len);
        let from = start.saturating_add(1);
        if from >= end {
            return false;
        }
        self.any_mark_current(from, end)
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
    ///
    /// The splice is a PUSH onto the pending list (rs#1099): the
    /// materialization pass runs at [`Self::PENDING_MAX`] or before a
    /// record writes.
    pub(crate) fn splice(&mut self, edit_start: usize, edit_end_old: usize, delta: i64) {
        let end = edit_end_old.min(self.cur_len);
        let start = edit_start.min(end);
        let read_before = self.any_mark_current(start, end);
        self.last_splice_read = read_before;
        let mut origin_tag = 0u16;
        if read_before {
            let mut seen = 0u8;
            let mut ok = true;
            for p in start..end {
                let b = self.raw_at(p);
                if b == 0 {
                    continue;
                }
                if b < 2 || (seen != 0 && seen != b) {
                    ok = false;
                    break;
                }
                seen = b;
            }
            origin_tag = if ok && seen >= 2 {
                seen as u16
            } else {
                UNEXPLAINED
            };
        }
        self.last_splice_origin = origin_tag;
        let fill = u8::from(read_before);
        // The replaced span becomes the NEW bytes' span: its length is
        // the old one plus the delta (a same-length replacement keeps
        // it, a deletion empties it, an insertion fills it).
        let new_len = ((end - start) as i64 + delta).max(0) as usize;
        self.pending.push(Splice {
            start,
            old_len: end - start,
            new_len,
            fill,
        });
        self.cur_len = self.cur_len - (end - start) + new_len;
        if self.pending.len() >= Self::PENDING_MAX {
            self.materialize();
        }
    }

    /// A cold full parse: the document history starts over. The audit
    /// log records a reset sentinel so the differential spec sees the
    /// history break.
    #[allow(dead_code)] // wired by the fast path in stage 4
    pub(crate) fn reset(&mut self, input_len: usize) {
        self.marks.clear();
        self.marks.resize(input_len, 0);
        self.pending.clear();
        self.cur_len = input_len;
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
        self.raw_at(pos) != 0
    }

    /// Whether any byte in `[start, end)` carries a mark (clamped).
    pub(crate) fn any_mark_in(&self, start: usize, end: usize) -> bool {
        let end = end.min(self.cur_len);
        start < end && self.any_mark_current(start, end)
    }

    /// The first marked byte strictly inside `(start, end)` (the
    /// refusal diagnostic).
    #[allow(dead_code)] // read under PARG_FASTPATH_DIAG
    pub(crate) fn first_mark_inside(&self, start: usize, end: usize) -> Option<usize> {
        let end = end.min(self.cur_len);
        ((start + 1)..end).find(|&i| self.raw_at(i) != 0)
    }

    pub(crate) fn len(&self) -> usize {
        self.cur_len
    }

    /// The marked positions (test and diagnostics).
    #[cfg(test)]
    pub(crate) fn positions(&self) -> Vec<usize> {
        (0..self.cur_len).filter(|&i| self.raw_at(i) != 0).collect()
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
    #[test]
    fn a_repetition_body_mark_carries_its_provenance() {
        let mut marks = ReadMarks::new(12);
        marks.record_body(4, 5, 2);
        assert!(marks.byte_explained_by(4, 2));
        assert!(!marks.byte_explained_by(4, 1));
        // An unexplained mark on the same byte taints it.
        marks.record(4, 5);
        assert_eq!(marks.origin_at(4), UNEXPLAINED);
        assert!(!marks.byte_explained_by(4, 2));
        // A deletion remembers the source of the deleted span's mark.
        let mut marks = ReadMarks::new(12);
        marks.record_body(4, 5, 2);
        marks.splice(4, 5, -1);
        assert!(marks.edit_read(4, 1, 0));
        assert!(marks.last_splice_explained_by(2));
        assert!(!marks.last_splice_explained_by(3));
        // An unexplained deleted mark is not explained by any body.
        let mut marks = ReadMarks::new(12);
        marks.record(4, 5);
        marks.splice(4, 5, -1);
        assert!(!marks.last_splice_explained_by(2));
        // An insertion shifts the old byte's provenance past the new span.
        let mut marks = ReadMarks::new(12);
        marks.record_body(4, 5, 2);
        marks.splice(4, 4, 1);
        assert!(marks.byte_explained_by(5, 2));
        // A multi-byte failure inside a body explains only its start byte.
        let mut marks = ReadMarks::new(12);
        marks.record_body(4, 8, 2);
        assert!(marks.byte_explained_by(4, 2));
        assert!(!marks.byte_explained_by(5, 2));
    }
}
