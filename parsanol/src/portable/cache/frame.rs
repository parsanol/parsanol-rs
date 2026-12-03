//! The lazy edit frame of `DenseCache`.
//!
//! A position-keyed memo under edits pays, per keystroke, one pass over
//! every entry to classify it against the edit and one re-slot of every
//! entry above it — because the slot hash is over the position, and the
//! edit moved the positions. The frame removes both passes: the table's
//! keys stay in the coordinates of the frame's first document, an edit
//! only registers what changed, lookups translate current -> frame,
//! hits translate back, and the entries the edit invalidated are masked
//! on hit instead of being dropped. The full re-key (the eager prune's
//! pass and rebuild) runs at a budget instead of every keystroke.
//!
//! The translation is piecewise-constant over four kinds of region:
//! the plain areas (original bytes: one running offset), each edit's
//! replaced span (its old frame interval, linearly), each edit's
//! overflow (an insertion wider than the span it replaced gets fresh
//! frame coordinates beyond the frame's end — no live entry sits
//! there), and the suffix. An edit whose replaced span touches bytes an
//! earlier edit of this frame inserted would split a region in two; the
//! caller compacts first in that case, so no region is ever partially
//! replaced and every record stays exact.

use super::{CacheEntry, NodeTag};

/// Positions per bucket of a [`PieceShift`].
const BUCKET_SHIFT: u32 = 8;
const BUCKET: u32 = 1 << BUCKET_SHIFT;

/// A piecewise-constant offset `delta(p)` over a position axis: the
/// value at each bucket's start is the base; the breakpoints strictly
/// inside the buckets live in one flat array as running differences,
/// `off[b]..off[b + 1]` being bucket `b`'s — a rebuild is two
/// allocations, whatever the bucket count (one Vec per bucket was a
/// hundred mallocs per keystroke).
#[derive(Debug, Clone)]
struct PieceShift {
    base: Vec<i32>,
    off: Vec<u32>,
    splits: Vec<(u32, i32)>,
}

impl PieceShift {
    fn buckets(axis_len: u32) -> usize {
        (axis_len >> BUCKET_SHIFT) as usize + 2
    }

    /// Build from the breakpoints `(pos, value)` — the absolute value
    /// that holds from `pos` on — sorted by position; the later of two
    /// breakpoints at one position wins.
    fn build(points: &[(u32, i32)], axis_len: u32) -> Self {
        let mut shift = Self {
            base: Vec::new(),
            off: Vec::new(),
            splits: Vec::new(),
        };
        shift.relayout(points, axis_len);
        shift
    }

    /// Lay the table out again over its own storage: cleared and
    /// refilled in place, so the per-edit rebuild allocates nothing once
    /// warm (two tables every edit).
    fn relayout(&mut self, points: &[(u32, i32)], axis_len: u32) {
        let n = Self::buckets(axis_len).max(2);
        let (base, off, splits) = (&mut self.base, &mut self.off, &mut self.splits);
        base.clear();
        off.clear();
        splits.clear();
        base.reserve(n);
        off.reserve(n + 1);
        splits.reserve(points.len());
        // The value holding at a bucket's start is the last breakpoint
        // at or before it — carried across buckets that hold none.
        let mut current = 0i32;
        let mut pi = 0usize;
        for b in 0..n {
            let start = (b as u32) * BUCKET;
            while pi < points.len() && points[pi].0 <= start {
                current = points[pi].1;
                pi += 1;
            }
            base.push(current);
            off.push(splits.len() as u32);
            let mut prev = current;
            while pi < points.len() && points[pi].0 < start + BUCKET {
                splits.push((points[pi].0, points[pi].1 - prev));
                prev = points[pi].1;
                pi += 1;
            }
            current = prev;
        }
        off.push(splits.len() as u32);
    }

    #[inline]
    fn at(&self, p: u32) -> i32 {
        let b = ((p >> BUCKET_SHIFT) as usize).min(self.base.len() - 1);
        let mut d = self.base[b];
        for &(s, add) in &self.splits[self.off[b] as usize..self.off[b + 1] as usize] {
            if p >= s {
                d += add;
            } else {
                break;
            }
        }
        d
    }

    /// The breakpoints `(pos, absolute value)` in position order.
    fn points(&self) -> Vec<(u32, i32)> {
        let mut out = Vec::new();
        for b in 0..self.base.len() {
            let start = (b as u32) * BUCKET;
            out.push((start, self.base[b]));
            let mut prev = self.base[b];
            for &(s, add) in &self.splits[self.off[b] as usize..self.off[b + 1] as usize] {
                prev += add;
                out.push((s, prev));
            }
        }
        out
    }
}

/// One edit of the frame: its replaced span in frame coordinates, its
/// overflow arena (if any), and the span's live extent in current
/// coordinates (maintained under later edits below it).
#[derive(Debug, Clone, Copy)]
struct EditRec {
    c_f: u32,
    e_f: u32,
    ov: u32,
    c: u32,
    e_new: u32,
}

impl EditRec {
    fn l_old(&self) -> u32 {
        self.e_f - self.c_f
    }
    fn l_new(&self) -> u32 {
        self.e_new - self.c
    }
}

/// The edits since the frame opened.
pub(super) const FRAME_EDITS: usize = 32;

/// The edit a registration describes: the old input's span
/// `[cutoff, end_old)` (current coordinates) is replaced by one
/// `delta` bytes longer; `input_len` is the new input's length;
/// `kill_to_end` is the no-shift prune's rule (every entry ending at or
/// after the cutoff dies, the suffix included).
#[derive(Debug, Clone, Copy)]
pub struct FrameEdit {
    /// The replaced span's start in the old input.
    pub cutoff: u32,
    /// The replaced span's end in the old input.
    pub end_old: u32,
    /// The new span's length minus the old's.
    pub delta: i64,
    /// The new input's length.
    pub input_len: usize,
    /// Whether the input's length changed.
    pub input_len_changed: bool,
    /// The no-shift rule: every entry ending at or after the cutoff dies.
    pub kill_to_end: bool,
}

/// Merge `[lo, hi)` into a sorted disjoint list of intervals.
fn merge_in(list: &mut Vec<(u32, u32)>, lo: u32, hi: u32) {
    let mut lo = lo;
    let mut hi = hi;
    let mut i = 0;
    while i < list.len() {
        let (a, b) = list[i];
        if b < lo || a > hi {
            i += 1;
            continue;
        }
        lo = lo.min(a);
        hi = hi.max(b);
        list.remove(i);
    }
    let at = list.partition_point(|p| p.0 < lo);
    list.insert(at, (lo, hi));
}

/// Whether the half-open span `[p, e)` meets a sorted disjoint list
/// under the eager rule (`end >= lo && pos < hi`; a zero-width span at
/// `p` dies inside an interval and on its lower bound).
#[inline]
fn meets(list: &[(u32, u32)], p: u32, e: u32) -> bool {
    let i = list.partition_point(|&(_, hi)| hi <= p);
    i < list.len() && list[i].0 <= e
}

/// Whether the point `p` lies in a sorted disjoint list's half-open
/// interval.
#[inline]
fn contains_point(list: &[(u32, u32)], p: u32) -> bool {
    let i = list.partition_point(|&(lo, _)| lo <= p);
    i > 0 && list[i - 1].1 > p
}

/// One edit's straddler kill. Two views of the eager rule, because
/// neither alone is exact under the frame: an entry whose span contains
/// an inserted byte has no faithful frame interval (its frame span is
/// compressed around the overflow arena), so live entries are judged on
/// their CURRENT span against the bytes the edit replaced; and a
/// deletion's dead byte has no current position at all, so an entry
/// that STARTS inside the old interval is dead on that alone. Neither
/// view ever over-kills: an arena-compressed span never starts inside
/// an old interval it does not occupy, and a current span meets the
/// replaced bytes exactly when the eager prune dropped it.
#[derive(Debug, Clone, Copy)]
struct Kill {
    c_f: u32,
    e_f: u32,
    /// The edit's entry bound: entries at index >= it are its own.
    before: usize,
    /// The replaced bytes' extent in current coordinates — the image
    /// of the span under every later edit (clamped into a range a later
    /// edit replaced, shifted above one, hulled across one).
    c_cur: u32,
    e_cur: u32,
    /// The no-shift prune: everything ending at or after `c_cur` dies.
    to_end: bool,
}

#[derive(Debug, Clone, Default)]
struct FrameScratch {
    by_cur: Vec<EditRec>,
    by_frame: Vec<EditRec>,
    points_a: Vec<(u32, i32)>,
    points_b: Vec<(u32, i32)>,
    flat_cur: Vec<(u32, u32)>,
    flat_fr: Vec<(u32, u32)>,
    off_cur: Vec<u32>,
    off_fr: Vec<u32>,
    cur: Vec<(u32, u32)>,
    fr: Vec<(u32, u32)>,
}

#[derive(Debug, Clone)]
pub(super) struct EditFrame {
    to_frame: PieceShift,
    to_cur: PieceShift,
    edits: Vec<EditRec>,
    /// The straddler kills in edit order. An entry is subject to the
    /// kills it is older than (`idx < before`), and `before` never
    /// decreases along the edit order — so the applicable kills are a
    /// SUFFIX, and each view is an interval stab over that suffix:
    /// `unions_cur[s]` is the merged, disjoint union of the current
    /// extents of the kills `s..`, `unions_frame[s]` the same of their
    /// old frame intervals, both flat with `off[s]` the start of
    /// suffix `s` (an entry dies on a view iff its span meets the
    /// union). The unions are short: edits cluster.
    kills: Vec<Kill>,
    unions_cur: Vec<(u32, u32)>,
    unions_frame: Vec<(u32, u32)>,
    off_cur: Vec<u32>,
    off_frame: Vec<u32>,
    /// The per-edit relayouts' working storage (the record copies, the
    /// two point lists, the stab vectors): cleared and refilled in
    /// place, so an edit allocates nothing once warm.
    scratch: FrameScratch,
    /// Whether `before` is non-decreasing along the edit order (the
    /// suffix premise); when a removal broke it, the predicate scans.
    before_monotone: bool,
    /// Entries before this index that are the root at position 0 are
    /// dead (an input-length change invalidates the root's match
    /// boundary).
    root_kill_before: Option<usize>,
    /// The overflow arena's high-water mark (frame coordinates).
    high_water: u32,
    /// The frame document's length: frame positions past it are arena.
    frame_len: u32,
    /// The grammar's root atom — the root at position 0 dies on an
    /// input-length change.
    root_atom: u16,
    opened_len: usize,
}

impl EditFrame {
    pub(super) fn new(input_len: usize, entries_len: usize) -> Self {
        let frame_len = input_len as u32;
        Self {
            to_frame: PieceShift::build(&[(0, 0)], frame_len),
            to_cur: PieceShift::build(&[(0, 0)], frame_len),
            edits: Vec::new(),
            kills: Vec::new(),
            unions_cur: Vec::new(),
            unions_frame: Vec::new(),
            off_cur: vec![0],
            off_frame: vec![0],
            before_monotone: true,
            root_kill_before: None,
            high_water: frame_len.saturating_add(1),
            frame_len,
            root_atom: 0,
            opened_len: entries_len,
            scratch: FrameScratch::default(),
        }
    }

    /// Whether the replaced span touches bytes an edit of this frame
    /// inserted (the interior of a live region): the caller compacts
    /// before registering such an edit.
    pub(super) fn touches(&self, cutoff: u32, edit_end_old: u32) -> bool {
        self.edits
            .iter()
            .any(|r| cutoff < r.e_new && r.c < edit_end_old)
    }

    pub(super) fn at_budget(&self, entries_len: usize) -> bool {
        self.edits.len() >= FRAME_EDITS || entries_len > self.opened_len.saturating_mul(2) + 256
    }

    /// Register an edit: the span `[cutoff, edit_end_old)` of the old
    /// input (current coordinates) is replaced by one of length
    /// `edit_end_old - cutoff + delta`. `before` is the entry count at
    /// the edit — entries at index >= it are this edit's own. Returns
    /// false when the edit's frame start is an inserted byte's arena
    /// position (a second record would claim that interval): the
    /// caller re-keys and registers again.
    pub(super) fn register(&mut self, edit: FrameEdit, before: usize, root_atom: u16) -> bool {
        let FrameEdit {
            cutoff,
            end_old: edit_end_old,
            delta,
            input_len,
            input_len_changed,
            kill_to_end,
        } = edit;
        let e_new = (edit_end_old as i64 + delta).max(0) as u32;
        let c_f0 = (cutoff as i64 + self.to_frame.at(cutoff) as i64) as u32;
        if c_f0 > self.frame_len {
            return false;
        }
        self.root_atom = root_atom;
        // Existing records wholly above the edit move with it; no
        // record intersects the replaced span (the caller compacted).
        for r in &mut self.edits {
            if r.c >= edit_end_old {
                r.c = (r.c as i64 + delta).max(0) as u32;
                r.e_new = (r.e_new as i64 + delta).max(0) as u32;
            }
        }
        let (x, y) = (cutoff, edit_end_old);
        let shift = |p: u32| (p as i64 + delta).max(0) as u32;
        for k in &mut self.kills {
            let c = k.c_cur;
            let e = k.e_cur;
            k.c_cur = if c >= y {
                shift(c)
            } else if c >= x {
                x
            } else {
                c
            };
            k.e_cur = if e <= x {
                e
            } else if e >= y {
                shift(e)
            } else {
                x
            };
        }
        let c_f = (cutoff as i64 + self.to_frame.at(cutoff) as i64) as u32;
        let e_f = c_f + (edit_end_old - cutoff);
        let mut overflow = false;
        let mut ov = 0u32;
        if delta > 0 {
            // A guard position after every arena: an entry ending at the
            // arena's end must keep mapping past it, never into the
            // next arena.
            ov = self.high_water;
            self.high_water += delta as u32 + 1;
            overflow = true;
        }
        let l_old = edit_end_old - cutoff;
        if e_new != cutoff || l_old > 0 || overflow {
            self.edits.push(EditRec {
                c_f,
                e_f,
                ov,
                c: cutoff,
                e_new,
            });
        }
        self.kills.push(Kill {
            c_f,
            e_f,
            before,
            c_cur: cutoff,
            e_cur: e_new,
            to_end: kill_to_end,
        });
        if self.kills.last().is_some_and(|k| k.before > before) {
            self.before_monotone = false;
        }
        self.rebuild_stabs();
        if input_len_changed {
            self.root_kill_before = Some(before);
        }
        self.rebuild(input_len as u32);
        true
    }

    /// Lay both axes out from the records, over the frame's own storage.
    fn rebuild(&mut self, input_len: u32) {
        // Records at one current start lay out with the empty region
        // first (a deletion whose new span is empty): a live region that
        // begins at that position must win it, and the deletion's
        // suffix resumes after the region. (Deleting the byte before an
        // inserted one puts the insertion's start at the deletion's
        // end.)
        let (scratch, edits) = (&mut self.scratch, &self.edits);
        scratch.by_cur.clear();
        scratch.by_cur.extend_from_slice(edits);
        scratch.by_cur.sort_by_key(|r| (r.c, r.e_new));
        scratch.points_a.clear();
        scratch.points_a.reserve(3 * scratch.by_cur.len() + 1);
        scratch.points_a.push((0, 0));
        for r in &scratch.by_cur {
            let (l_old, l_new) = (r.l_old(), r.l_new());
            // A replaced span (never a pure insertion: its frame
            // interval is empty) maps linearly over its old interval.
            if l_old > 0 && l_new > 0 {
                scratch.points_a.push((r.c, r.c_f as i32 - r.c as i32));
            }
            if l_new > l_old {
                // The insertion's excess lives in the overflow arena.
                scratch
                    .points_a
                    .push((r.c + l_old, r.ov as i32 - (r.c + l_old) as i32));
            }
            // The plain area after the region resumes at the old end.
            scratch
                .points_a
                .push((r.e_new, r.e_f as i32 - r.e_new as i32));
        }
        scratch.points_a.sort_by_key(|p| p.0);
        let scratch = &*scratch;
        self.to_frame
            .relayout(&scratch.points_a, (input_len + 1).max(self.high_water));

        let scratch = &mut self.scratch;
        scratch.by_frame.clear();
        scratch.by_frame.extend_from_slice(edits);
        scratch.by_frame.sort_by_key(|r| (r.c_f, r.e_f));
        scratch.points_b.clear();
        scratch.points_b.reserve(3 * scratch.by_frame.len() + 1);
        scratch.points_b.push((0, 0));
        for r in &scratch.by_frame {
            let (l_old, l_new) = (r.l_old(), r.l_new());
            // The old interval's live prefix maps into the new span.
            if l_old > 0 && l_new > 0 {
                scratch.points_b.push((r.c_f, r.c as i32 - r.c_f as i32));
            }
            if l_new > l_old {
                scratch
                    .points_b
                    .push((r.ov, (r.c + l_old) as i32 - r.ov as i32));
            }
            scratch
                .points_b
                .push((r.e_f, r.e_new as i32 - r.e_f as i32));
        }
        scratch.points_b.sort_by_key(|p| p.0);
        let scratch = &*scratch;
        self.to_cur.relayout(&scratch.points_b, self.high_water + 1);
    }

    /// Current -> frame.
    #[inline]
    pub(super) fn to_frame(&self, p: u32) -> u32 {
        (p as i64 + self.to_frame.at(p) as i64).max(0) as u32
    }

    /// Frame -> current (alive entries only: dead frame regions have
    /// no current position).
    #[inline]
    pub(super) fn to_cur(&self, q: u32) -> u32 {
        (q as i64 + self.to_cur.at(q) as i64).max(0) as u32
    }

    /// A frame-coordinate entry as the parser sees it: positions (and
    /// an InputRef's offset) in current coordinates.
    #[inline]
    pub(super) fn cur_entry(&self, entry: CacheEntry) -> CacheEntry {
        let mut e = entry;
        e.pos = self.to_cur(e.pos);
        e.end_pos = self.to_cur(e.end_pos);
        if e.node_tag == NodeTag::InputRef {
            e.node_data_a = self.to_cur(e.node_data_a);
        }
        e
    }

    /// A parser entry (current coordinates) as the table stores it.
    #[inline]
    pub(super) fn frame_entry(&self, entry: CacheEntry) -> CacheEntry {
        let mut e = entry;
        e.pos = self.to_frame(e.pos);
        e.end_pos = self.to_frame(e.end_pos);
        if e.node_tag == NodeTag::InputRef {
            e.node_data_a = self.to_frame(e.node_data_a);
        }
        e
    }

    /// The lowest current start and the lowest frame start among the
    /// kills: an entry whose current end and frame start fall below them
    /// is alive without a view.
    pub(super) fn lowest_kill_starts(&self) -> (u32, u32) {
        let lo_cur = self.kills.iter().map(|k| k.c_cur).min().unwrap_or(u32::MAX);
        let lo_frame = self.kills.iter().map(|k| k.c_f).min().unwrap_or(u32::MAX);
        (lo_cur, lo_frame)
    }

    pub(super) fn kills_len(&self) -> usize {
        self.kills.len()
    }

    pub(super) fn kill_before(&self, i: usize) -> usize {
        self.kills[i].before
    }

    /// The root at 0 after an input-length change, for an entry older
    /// than that change.
    pub(super) fn root_killed(&self, idx: usize, pos: u32, atom: u16) -> bool {
        self.root_kill_before
            .is_some_and(|before| idx < before && pos == 0 && atom == self.root_atom)
    }

    /// The scan form of the predicate (a removal broke the `before`
    /// order), for an entry with its current span translated.
    pub(super) fn killed_scan_entry(
        &self,
        idx: usize,
        pos: u32,
        pos_cur: u32,
        end_cur: u32,
        atom: u16,
    ) -> bool {
        if pos == 0 && atom == self.root_atom {
            if let Some(before) = self.root_kill_before {
                if idx < before {
                    return true;
                }
            }
        }
        self.killed_scan(idx, pos, pos_cur, end_cur)
    }

    /// Whether `before` is non-decreasing along the edit order.
    pub(super) fn before_monotone(&self) -> bool {
        self.before_monotone
    }

    /// The two views over suffix region `r` for an entry with frame
    /// start `pos` and current span `[pos_cur, end_cur)`.
    #[inline]
    pub(super) fn killed_in(&self, r: usize, pos: u32, pos_cur: u32, end_cur: u32) -> bool {
        let fr = &self.unions_frame[self.off_frame[r] as usize..self.off_frame[r + 1] as usize];
        contains_point(fr, pos) || {
            let cu = &self.unions_cur[self.off_cur[r] as usize..self.off_cur[r + 1] as usize];
            meets(cu, pos_cur, end_cur)
        }
    }

    /// The entry bound of the latest edit: entries at index >= it are
    /// younger than every kill and alive by construction.
    pub(super) fn first_fresh(&self) -> usize {
        self.kills
            .iter()
            .map(|k| k.before)
            .chain(self.root_kill_before)
            .max()
            .unwrap_or(0)
    }

    /// The per-suffix merged unions: region `r` of the flat arrays
    /// holds the kills `n - r..` (region 0 is the empty suffix, region
    /// n the whole set), grown one kill at a time.
    fn rebuild_stabs(&mut self) {
        let n = self.kills.len();
        let (s, kills) = (&mut self.scratch, &self.kills);
        s.flat_cur.clear();
        s.flat_fr.clear();
        s.off_cur.clear();
        s.off_fr.clear();
        s.cur.clear();
        s.fr.clear();
        s.off_cur.reserve(n + 2);
        s.off_fr.reserve(n + 2);
        for r in 0..=n {
            s.off_cur.push(s.flat_cur.len() as u32);
            s.off_fr.push(s.flat_fr.len() as u32);
            if r > 0 {
                let k = &kills[n - r];
                merge_in(
                    &mut s.cur,
                    k.c_cur,
                    if k.to_end { u32::MAX } else { k.e_cur },
                );
                merge_in(&mut s.fr, k.c_f, k.e_f);
            }
            s.flat_cur.extend_from_slice(&s.cur);
            s.flat_fr.extend_from_slice(&s.fr);
        }
        s.off_cur.push(s.flat_cur.len() as u32);
        s.off_fr.push(s.flat_fr.len() as u32);
        // The finished tables become the frame's; the ones they replace
        // (their capacity intact) become the next edit's scratch.
        std::mem::swap(&mut self.unions_cur, &mut s.flat_cur);
        std::mem::swap(&mut self.unions_frame, &mut s.flat_fr);
        std::mem::swap(&mut self.off_cur, &mut s.off_cur);
        std::mem::swap(&mut self.off_frame, &mut s.off_fr);
    }

    /// Whether an entry (frame coordinates, with its current span
    /// already translated) that existed before some edit of the frame
    /// is dead: it starts inside that edit's old interval (a deletion's
    /// dead byte has no current position), or its current span meets the
    /// bytes the edit replaced — the no-shift rule: ends at or after the
    /// cutoff — or it is the root at 0 after an input-length change.
    #[inline]
    pub(super) fn killed(
        &self,
        idx: usize,
        pos: u32,
        end: u32,
        pos_cur: u32,
        end_cur: u32,
        atom: u16,
    ) -> bool {
        let _ = end;
        if idx >= self.first_fresh() {
            return false;
        }
        let root = self.root_atom;
        if let Some(before) = self.root_kill_before {
            if idx < before && pos == 0 && atom == root {
                return true;
            }
        }
        if !self.before_monotone {
            return self.killed_scan(idx, pos, pos_cur, end_cur);
        }
        let s = self.kills.partition_point(|k| k.before <= idx);
        let r = self.kills.len() - s;
        let fr = &self.unions_frame[self.off_frame[r] as usize..self.off_frame[r + 1] as usize];
        if contains_point(fr, pos) {
            return true;
        }
        let cu = &self.unions_cur[self.off_cur[r] as usize..self.off_cur[r + 1] as usize];
        meets(cu, pos_cur, end_cur)
    }

    /// The scan form of the predicate (a removal broke the `before`
    /// order): every kill the entry is older than, both views.
    fn killed_scan(&self, idx: usize, pos: u32, pos_cur: u32, end_cur: u32) -> bool {
        for k in &self.kills {
            if idx >= k.before {
                continue;
            }
            if pos >= k.c_f && pos < k.e_f {
                return true;
            }
            if k.c_cur <= end_cur && (k.to_end || pos_cur < k.e_cur) {
                return true;
            }
        }
        false
    }

    /// A dense current-coordinate delta table over the frame axis, for
    /// the compaction's bulk translation: one load per position instead
    /// of a piecewise lookup. Positions past the table translate by
    /// `to_cur`.
    pub(super) fn dense_to_cur(&self) -> Vec<i32> {
        let n = self.high_water.saturating_add(2) as usize;
        let mut dense = vec![0i32; n];
        let mut cur = 0i32;
        let mut pi = 0usize;
        // The frame axis's breakpoints, ascending.
        let mut points = self.to_cur.points();
        points.sort_by_key(|p| p.0);
        for (q, d) in dense.iter_mut().enumerate() {
            let q = q as u32;
            while pi < points.len() && points[pi].0 <= q {
                cur = points[pi].1;
                pi += 1;
            }
            *d = cur;
        }
        dense
    }

    pub(super) fn edits(&self) -> usize {
        self.edits.len()
    }

    #[cfg(test)]
    pub(super) fn kills_debug(&self) -> String {
        format!("{:?}", self.kills)
    }

    #[cfg(test)]
    pub(super) fn records_debug(&self) -> String {
        format!("{:?}", self.edits)
    }

    #[cfg(test)]
    pub(super) fn high_water(&self) -> u32 {
        self.high_water
    }

    pub(super) fn memory_usage(&self) -> usize {
        let shift_mem =
            |p: &PieceShift| p.base.capacity() * 4 + p.off.capacity() * 4 + p.splits.capacity() * 8;
        shift_mem(&self.to_frame)
            + shift_mem(&self.to_cur)
            + self.edits.capacity() * std::mem::size_of::<EditRec>()
            + self.kills.capacity() * std::mem::size_of::<Kill>()
            + self.unions_cur.capacity() * 8
            + self.unions_frame.capacity() * 8
            + self.off_cur.capacity() * 4
            + self.off_frame.capacity() * 4
            + self.scratch.by_cur.capacity() * std::mem::size_of::<EditRec>()
            + self.scratch.by_frame.capacity() * std::mem::size_of::<EditRec>()
            + self.scratch.points_a.capacity() * 8
            + self.scratch.points_b.capacity() * 8
            + self.scratch.flat_cur.capacity() * 8
            + self.scratch.flat_fr.capacity() * 8
            + self.scratch.off_cur.capacity() * 4
            + self.scratch.off_fr.capacity() * 4
            + self.scratch.cur.capacity() * 8
            + self.scratch.fr.capacity() * 8
    }
}

/// The frame's own regression specs run the map against hand-derived
/// coordinates: every position on an edited document carries exactly
/// one frame position, and the map must reproduce it.
#[cfg(test)]
mod tests {
    use super::*;

    fn frame_edit(
        cutoff: u32,
        end_old: u32,
        delta: i64,
        len: usize,
        ilc: bool,
        to_end: bool,
    ) -> FrameEdit {
        FrameEdit {
            cutoff,
            end_old,
            delta,
            input_len: len,
            input_len_changed: ilc,
            kill_to_end: to_end,
        }
    }

    #[test]
    fn piece_shift_reproduces_its_breakpoints() {
        let ps = PieceShift::build(&[(0, 0), (300, 5), (520, -2), (600, 9)], 700);
        assert_eq!(ps.at(0), 0);
        assert_eq!(ps.at(299), 0);
        assert_eq!(ps.at(300), 5);
        assert_eq!(ps.at(519), 5);
        assert_eq!(ps.at(520), -2);
        assert_eq!(ps.at(599), -2);
        assert_eq!(ps.at(600), 9);
        assert_eq!(ps.at(700), 9);
    }

    #[test]
    fn an_insertion_splits_the_axis_and_keeps_the_suffix() {
        let mut f = EditFrame::new(10, 0);
        f.register(frame_edit(4, 4, 2, 12, true, false), 0, 0);
        // Prefix unchanged.
        assert_eq!(f.to_frame(0), 0);
        assert_eq!(f.to_frame(3), 3);
        // The inserted bytes land in the overflow arena (beyond 10).
        assert_eq!(f.to_frame(4), 11);
        assert_eq!(f.to_frame(5), 12);
        // The suffix shifts back by two.
        assert_eq!(f.to_frame(6), 4);
        assert_eq!(f.to_frame(12), 10);
        // And back.
        assert_eq!(f.to_cur(11), 4);
        assert_eq!(f.to_cur(12), 5);
        assert_eq!(f.to_cur(4), 6);
        assert_eq!(f.to_cur(10), 12);
    }

    #[test]
    fn a_replacement_maps_its_new_span_over_the_old_interval() {
        let mut f = EditFrame::new(10, 0);
        // "cd" -> "xyz"
        f.register(frame_edit(2, 4, 1, 11, true, false), 0, 0);
        assert_eq!(f.to_frame(2), 2);
        assert_eq!(f.to_frame(3), 3);
        // The wider insertion's excess overflows.
        assert_eq!(f.to_frame(4), 11);
        assert_eq!(f.to_frame(5), 4);
        assert_eq!(f.to_cur(3), 3);
        assert_eq!(f.to_cur(11), 4);
        // The old EOF sits after everything inserted before it.
        assert_eq!(f.to_cur(10), 11);
        // Shrinking "xyz" -> "q" replaces the inserted bytes: refused
        // (the caller re-keys first).
        assert!(f.touches(2, 5));
    }

    #[test]
    fn the_kills_judge_the_frame_interval_and_the_current_span() {
        let mut f = EditFrame::new(10, 0);
        f.register(frame_edit(4, 6, 0, 10, false, false), 7, 0);
        let k = |f: &EditFrame, idx: usize, pos: u32, end: u32| {
            f.killed(idx, pos, end, f.to_cur(pos), f.to_cur(end), 1)
        };
        // Pre-existing straddlers die on both sides of the interval,
        // and so does the span ending exactly at its start (its match
        // boundary was the byte there).
        assert!(k(&f, 0, 2, 5));
        assert!(k(&f, 0, 5, 9));
        assert!(k(&f, 0, 4, 4));
        assert!(k(&f, 0, 2, 4));
        // Wholly below or wholly above survive.
        assert!(!k(&f, 0, 2, 3));
        assert!(!k(&f, 0, 6, 9));
        // The edit's own entries survive even when they straddle.
        assert!(!k(&f, 7, 2, 9));
        // A pure insertion at 8 kills the span that crosses 8 and the
        // one ending exactly there, not the one below.
        f.register(frame_edit(8, 8, 1, 11, false, false), 9, 0);
        assert!(k(&f, 0, 2, 9));
        assert!(k(&f, 0, 6, 8));
        assert!(!k(&f, 0, 6, 7));
        assert_eq!(f.to_frame(8), 11);
        assert_eq!(f.to_frame(9), 8);
        // The kill interval moves with a later edit below it.
        f.register(frame_edit(1, 1, 2, 13, false, false), 9, 0);
        assert!(k(&f, 0, 4, 6));
        // The entry starting at that edit's cutoff is shiftable there
        // (the eager prune kept it); the one straddling the first
        // replacement is dead wherever it sits now.
        assert!(!k(&f, 0, 1, 2));
        assert!(k(&f, 0, 3, 5));
        // A deletion's dead byte: the new span is empty, the frame
        // interval still kills it.
        let mut d = EditFrame::new(10, 0);
        d.register(frame_edit(4, 5, -1, 9, false, false), 3, 0);
        assert!(d.killed(0, 4, 5, d.to_cur(4), d.to_cur(5), 1));
        assert!(d.killed(0, 2, 4, d.to_cur(2), d.to_cur(4), 1));
        assert!(!d.killed(0, 2, 3, d.to_cur(2), d.to_cur(3), 1));
        assert!(!d.killed(0, 5, 8, d.to_cur(5), d.to_cur(8), 1));
        assert_eq!(d.to_frame(4), 5);
        // An entry in an arena below a no-shift kill survives it; one
        // at or after the cutoff dies.
        let mut g = EditFrame::new(10, 0);
        g.register(frame_edit(2, 2, 1, 11, false, false), 0, 0);
        g.register(frame_edit(6, 6, 0, 11, false, true), 5, 0);
        assert!(!g.killed(0, 11, 12, g.to_cur(11), g.to_cur(12), 1));
        assert!(g.killed(0, 7, 8, g.to_cur(7), g.to_cur(8), 1));
        assert!(g.killed(0, 4, 6, g.to_cur(4), g.to_cur(6), 1));
        assert!(g.killed(0, 4, 5, g.to_cur(4), g.to_cur(5), 1));
        assert!(!g.killed(0, 3, 4, g.to_cur(3), g.to_cur(4), 1));
        // An entry whose span holds the inserted byte has no faithful
        // frame interval (it compresses around the arena); an edit made
        // right at that byte is judged on the current span.
        let mut h = EditFrame::new(10, 0);
        assert!(h.register(frame_edit(4, 4, 1, 11, false, false), 0, 0));
        assert!(!h.register(frame_edit(4, 4, 1, 12, false, false), 3, 0));
        assert!(h.register(frame_edit(5, 5, 1, 12, false, false), 3, 0));
        // An edit right at an inserted byte is refused: its frame start
        // would be that byte's arena position.
        assert_eq!(h.to_frame(4), 11);
        assert_eq!(h.to_frame(5), 13);
        assert_eq!(h.to_frame(6), 4);
        assert_eq!(h.to_frame(7), 5);
        assert_eq!(h.to_cur(11), 4);
        assert_eq!(h.to_cur(13), 5);
        assert_eq!(h.to_cur(4), 6);
        assert!(h.killed(0, 2, 6, h.to_cur(2), h.to_cur(6), 1));
        assert!(h.killed(0, 1, 7, h.to_cur(1), h.to_cur(7), 1));
        assert!(!h.killed(0, 5, 7, h.to_cur(5), h.to_cur(7), 1));
    }

    #[test]
    fn a_deletion_before_an_insertion_keeps_the_inserted_byte_distinct() {
        // "abccz": the inserted byte sits at 1; deleting the byte before
        // it moves the insertion's start onto the deletion's (empty)
        // new span. The two bytes at current 0 and 1 must stay distinct.
        let mut f = EditFrame::new(5, 0);
        assert!(f.register(frame_edit(1, 2, 0, 5, false, false), 0, 0));
        assert!(f.register(frame_edit(1, 1, 1, 6, false, false), 0, 0));
        assert!(f.register(frame_edit(0, 1, -1, 5, false, false), 0, 0));
        let a = f.to_frame(0);
        let b = f.to_frame(1);
        assert_ne!(a, b);
        assert_eq!(f.to_cur(a), 0);
        assert_eq!(f.to_cur(b), 1);
        assert!(f.to_frame(2) != a && f.to_frame(2) != b);
    }

    #[test]
    fn an_edit_on_inserted_bytes_is_refused() {
        let mut f = EditFrame::new(10, 0);
        f.register(frame_edit(4, 4, 3, 13, false, false), 0, 0);
        assert!(f.touches(5, 6));
        assert!(f.touches(5, 5));
        assert!(f.touches(6, 9));
        // Adjacent is fine: typing goes on at either end of the run
        // (the region shifts wholesale when the edit is at its start).
        assert!(!f.touches(4, 4));
        assert!(!f.touches(7, 7));
        assert!(!f.touches(2, 4));
        assert!(!f.touches(8, 9));
    }
}
