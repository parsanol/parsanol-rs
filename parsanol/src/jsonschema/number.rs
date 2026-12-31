//! Numeric constraint automata for the JSON Schema lowering (rs#1227):
//! exact decimal comparison against bounds, integrality, and the RFC
//! 8259 number syntax, compiled to a deterministic automaton over the
//! number text.
//!
//! Value semantics are the JSON Schema mathematical model: a number
//! text is an exact decimal rational (sign × digits × 10^exponent),
//! bounds are exact decimals parsed from the schema's JSON, `integer`
//! accepts any number whose value is integral (so `1.0` and `1e2` are
//! integers, matching JSON Schema 2020-12). The automaton is exact
//! within explicit budgets (exponent magnitude, significand length,
//! bound scale); a text whose verdict would need information beyond a
//! budget is rejected — an under-accept, never an over-accept.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use super::automaton::{minimize, Dfa, DfaState};

/// Exact exponent magnitude handled digit-by-digit; larger exponents
/// are compared by interval (decided when the interval excludes the
/// bound's exponent, otherwise rejected).
const E_CAP: i64 = 10;
/// Integrality threshold cap: `H = E` needed; `H` beyond the cap is an
/// unbounded interval.
const H_CAP: u32 = (E_CAP + 1) as u32;
/// Fraction digit count cap (must exceed `H_CAP` so `contrib` can reach
/// it).
const FRAC_CAP: u32 = H_CAP + 1;
/// The bound's canonical exponent and digit-length limits.
pub(crate) const MAX_BOUND_DIGITS: usize = 48;
pub(crate) const MAX_BOUND_Q: i64 = 64;
/// The DFA state budget (before minimization; the minimized automata
/// are two orders of magnitude smaller).
const MAX_STATES: usize = 200_000;
const INF: i64 = 1 << 40;

/// An exact decimal rational: `(−1)^neg × 0.digits × 10^q`; `digits`
/// is canonical (no leading or trailing zeros); empty digits = zero.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Decimal {
    /// Negative sign (always `false` for zero).
    pub(crate) neg: bool,
    /// Canonical significant digits, each `0..=9`.
    pub(crate) digits: Vec<u8>,
    /// Scientific exponent.
    pub(crate) q: i64,
}

impl Decimal {
    /// The zero value.
    pub(crate) fn zero() -> Decimal {
        Decimal {
            neg: false,
            digits: Vec::new(),
            q: 0,
        }
    }

    /// Whether the value is zero.
    pub(crate) fn is_zero(&self) -> bool {
        self.digits.is_empty()
    }
}

/// Parse a JSON number lexeme into an exact decimal. Returns `None`
/// when the lexeme is not a JSON number, or its canonical form is
/// outside the lowering budgets.
pub(crate) fn parse_decimal(text: &str) -> Option<Decimal> {
    let bytes = text.as_bytes();
    let mut i = 0usize;
    let mut neg = false;
    if i < bytes.len() && bytes[i] == b'-' {
        neg = true;
        i += 1;
    }
    let int_start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == int_start {
        return None;
    }
    let int_end = i;
    let mut frac_digits: Vec<u8> = Vec::new();
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        let frac_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            frac_digits.push(bytes[i] - b'0');
            i += 1;
        }
        if i == frac_start {
            return None;
        }
    }
    let f = frac_digits.len() as i64;
    let mut exp: i64 = 0;
    if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
        i += 1;
        let mut exp_neg = false;
        if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
            exp_neg = bytes[i] == b'-';
            i += 1;
        }
        let exp_start = i;
        let mut value: i64 = 0;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            if value < 1_000_000 {
                value = value * 10 + (bytes[i] - b'0') as i64;
            }
            i += 1;
        }
        if i == exp_start {
            return None;
        }
        exp = if exp_neg { -value } else { value };
    }
    if i != bytes.len() {
        return None;
    }
    // Raw digit string: int digits followed by fraction digits.
    let mut all_digits: Vec<u8> = Vec::new();
    for &b in &bytes[int_start..int_end] {
        all_digits.push(b - b'0');
    }
    all_digits.extend_from_slice(&frac_digits);
    let leading_zeros = all_digits.iter().take_while(|&&d| d == 0).count();
    if leading_zeros == all_digits.len() {
        return Some(Decimal::zero());
    }
    let trailing_zeros = all_digits.iter().rev().take_while(|&&d| d == 0).count();
    let rest = &all_digits[leading_zeros..all_digits.len() - trailing_zeros];
    let m = rest.len() as i64;
    // q = m + t + e − f where t = trailing zeros of the digit string.
    let t = trailing_zeros as i64;
    let q = m + t + exp - f;
    if q.abs() > MAX_BOUND_Q || rest.len() > MAX_BOUND_DIGITS {
        return None;
    }
    Some(Decimal {
        neg,
        digits: rest.to_vec(),
        q,
    })
}

/// A numeric bound: the value and whether it is strict (exclusive).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Bound {
    /// The bound value.
    pub(crate) value: Decimal,
    /// `true` for exclusive bounds.
    pub(crate) strict: bool,
}

/// The numeric constraint of one value-language node.
#[derive(Debug, Clone, Default)]
pub(crate) struct NumberSpec {
    /// Inclusive-or-strict lower bound.
    pub(crate) lo: Option<Bound>,
    /// Inclusive-or-strict upper bound.
    pub(crate) hi: Option<Bound>,
    /// The value must be integral (`type: integer`, `multipleOf: 1`).
    pub(crate) integer: bool,
    /// Draft-04 `type: integer` is Python `int` (the JSON token has no
    /// fraction or exponent): a fraction or exponent is rejected
    /// lexically, not by value.
    pub(crate) lexical_integer: bool,
}

/// A signed integer interval (for budget-exceeded saturation).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Iv {
    lo: i64,
    hi: i64,
}

impl Iv {
    fn point(v: i64) -> Iv {
        Iv { lo: v, hi: v }
    }
    fn add(a: Iv, b: Iv) -> Iv {
        Iv {
            lo: (a.lo + b.lo).clamp(-INF, INF),
            hi: (a.hi + b.hi).clamp(-INF, INF),
        }
    }
    fn sub(a: Iv, b: Iv) -> Iv {
        Iv {
            lo: (a.lo - b.hi).clamp(-INF, INF),
            hi: (a.hi - b.lo).clamp(-INF, INF),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Phase {
    Start,
    Neg,
    IntZero,
    Int,
    FracStart,
    Frac,
    ExpStart,
    ExpSign,
    Exp,
}

impl Phase {
    fn accepting(self) -> bool {
        matches!(self, Phase::IntZero | Phase::Int | Phase::Frac | Phase::Exp)
    }
}

/// A digit-stream comparison against one bound: `(idx, cmp)`.
/// `cmp` is `0` while equal, `1` when the value's digits are greater,
/// `-1` when less; once frozen nonzero `idx` is normalized to 0.
type Stream = (u8, i8);

fn update_stream(stream: Stream, d: u8, digits: &[u8]) -> Stream {
    let (idx, cmp) = stream;
    if cmp != 0 {
        return (0, cmp);
    }
    let m = digits.len();
    let i = idx as usize;
    if i < m {
        let bd = digits[i];
        let new_cmp = if d > bd {
            1
        } else if d < bd {
            -1
        } else {
            0
        };
        if new_cmp != 0 {
            (0, new_cmp)
        } else if i + 1 >= m {
            (m as u8, 0)
        } else {
            ((i + 1) as u8, 0)
        }
    } else if d != 0 {
        (0, 1)
    } else {
        (idx, 0)
    }
}

fn finalize_stream(stream: Stream, digits: &[u8]) -> i8 {
    let (idx, cmp) = stream;
    if cmp != 0 {
        return cmp;
    }
    if (idx as usize) < digits.len() {
        -1
    } else {
        0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct NState {
    phase: Phase,
    neg: bool,
    /// Integer-part digit count (non-zero int part only); saturating.
    int_len: u32,
    /// Trailing zeros of the integer part; saturating at `H_CAP`.
    int_tz: u32,
    /// Leading zeros after the decimal point when the int part is `0`;
    /// saturating at `LEN_CAP`.
    lz: u32,
    /// A significant digit has been seen (the value is non-zero).
    first_sig: bool,
    /// Digit-stream comparison against the lower bound magnitude.
    s_lo: Stream,
    /// Digit-stream comparison against the upper bound magnitude.
    s_hi: Stream,
    /// Fraction digit count; saturating at `FRAC_CAP`.
    frac_len: u32,
    /// `frac_len` at the last non-zero fraction digit (the significant
    /// fraction count `frac_len − frac_tz`); saturating at `H_CAP`.
    contrib: u32,
    /// A non-zero fraction digit has been seen.
    frac_nonzero: bool,
    /// Exponent negative.
    exp_neg: bool,
    /// Exponent magnitude; saturating at `E_CAP + 1`.
    exp_val: u32,
    /// Settled verdict in the exponent phase: `0` = normal, `1` =
    /// accept, `2` = reject. Set once no further exponent digit can
    /// change the verdict, collapsing the state to its verdict.
    settled: u8,
}

fn len_cap(spec: &NumberSpec) -> u32 {
    let mut q = 0i64;
    for bound in [spec.lo.as_ref(), spec.hi.as_ref()].into_iter().flatten() {
        q = q.max(bound.value.q.abs());
        q = q.max(bound.value.digits.len() as i64);
    }
    ((q + E_CAP + 4).min(96)) as u32
}

impl NState {
    fn initial() -> NState {
        NState {
            phase: Phase::Start,
            neg: false,
            int_len: 0,
            int_tz: 0,
            lz: 0,
            first_sig: false,
            s_lo: (0, 0),
            s_hi: (0, 0),
            frac_len: 0,
            contrib: 0,
            frac_nonzero: false,
            exp_neg: false,
            exp_val: 0,
            settled: 0,
        }
    }

    fn exp_interval(&self) -> Iv {
        if self.phase != Phase::Exp {
            return Iv::point(0);
        }
        let v = self.exp_val as i64;
        if v <= E_CAP {
            Iv::point(if self.exp_neg { -v } else { v })
        } else if self.exp_neg {
            Iv {
                lo: -INF,
                hi: -(E_CAP + 1),
            }
        } else {
            Iv {
                lo: E_CAP + 1,
                hi: INF,
            }
        }
    }

    fn qm_interval(&self, cap: u32) -> Iv {
        if self.int_len > 0 {
            if self.int_len < cap {
                Iv::point(self.int_len as i64)
            } else {
                Iv {
                    lo: cap as i64,
                    hi: INF,
                }
            }
        } else if self.lz < cap {
            Iv::point(-(self.lz as i64))
        } else {
            Iv {
                lo: -INF,
                hi: -(cap as i64),
            }
        }
    }

    fn compare_bound_stream(&self, bound: &Bound, stream: Stream, qv: Iv) -> Option<i8> {
        let b = &bound.value;
        if b.is_zero() {
            return Some(if self.neg { -1 } else { 1 });
        }
        if self.neg != b.neg {
            return Some(if self.neg { -1 } else { 1 });
        }
        let abs = if qv.lo > b.q {
            1
        } else if qv.hi < b.q {
            -1
        } else if qv.lo == b.q && qv.hi == b.q {
            finalize_stream(stream, &b.digits)
        } else {
            return None;
        };
        Some(if self.neg { -abs } else { abs })
    }

    fn accepts(&self, spec: &NumberSpec) -> bool {
        if !self.phase.accepting() {
            return false;
        }
        if self.settled != 0 {
            return self.settled == 1;
        }
        if !self.first_sig {
            // The value is zero.
            for (bound, is_lo) in [(spec.lo.as_ref(), true), (spec.hi.as_ref(), false)] {
                let Some(bound) = bound else { continue };
                let cmp = if bound.value.is_zero() {
                    0
                } else if bound.value.neg {
                    1
                } else {
                    -1
                };
                if is_lo {
                    if bound.strict {
                        if cmp <= 0 {
                            return false;
                        }
                    } else if cmp < 0 {
                        return false;
                    }
                } else if bound.strict {
                    if cmp >= 0 {
                        return false;
                    }
                } else if cmp > 0 {
                    return false;
                }
            }
            return true;
        }
        let exp = self.exp_interval();
        if spec.integer {
            let h = if self.frac_nonzero {
                if self.contrib >= H_CAP {
                    Iv {
                        lo: H_CAP as i64,
                        hi: INF,
                    }
                } else {
                    Iv::point(self.contrib as i64)
                }
            } else if self.int_tz >= H_CAP {
                Iv {
                    lo: -INF,
                    hi: -(H_CAP as i64),
                }
            } else {
                Iv::point(-(self.int_tz as i64))
            };
            let diff = Iv::sub(exp, h);
            if diff.lo < 0 {
                // Not integral, or ambiguous (also rejected).
                return false;
            }
        }
        let cap = len_cap(spec);
        let qv = Iv::add(self.qm_interval(cap), exp);
        if let Some(lo) = &spec.lo {
            match self.compare_bound_stream(lo, self.s_lo, qv) {
                Some(cmp) => {
                    if lo.strict {
                        if cmp <= 0 {
                            return false;
                        }
                    } else if cmp < 0 {
                        return false;
                    }
                }
                None => return false,
            }
        }
        if let Some(hi) = &spec.hi {
            match self.compare_bound_stream(hi, self.s_hi, qv) {
                Some(cmp) => {
                    if hi.strict {
                        if cmp >= 0 {
                            return false;
                        }
                    } else if cmp > 0 {
                        return false;
                    }
                }
                None => return false,
            }
        }
        true
    }

    /// Fold state components that cannot affect a future verdict for
    /// `spec` to a single value, keeping the explored state space finite
    /// and small (the counter dimensions only exist for the constraints
    /// that read them).
    fn canonicalize(&mut self, spec: &NumberSpec) {
        if self.settled != 0 {
            return;
        }
        let bounds = spec.lo.is_some() || spec.hi.is_some();
        // An exact value (lo == hi, both inclusive): once the digit
        // stream differs from the bound's digits no continuation can
        // equal the value.
        if let (Some(lo_b), Some(hi_b)) = (&spec.lo, &spec.hi) {
            if !lo_b.strict
                && !hi_b.strict
                && lo_b.value == hi_b.value
                && (self.s_lo.1 != 0 || self.s_hi.1 != 0)
            {
                *self = NState {
                    phase: Phase::Exp,
                    neg: false,
                    int_len: 0,
                    int_tz: 0,
                    lz: 0,
                    first_sig: false,
                    s_lo: (0, 0),
                    s_hi: (0, 0),
                    frac_len: 0,
                    contrib: 0,
                    frac_nonzero: false,
                    exp_neg: false,
                    exp_val: (E_CAP + 1) as u32,
                    settled: 2,
                };
                return;
            }
        }
        if !bounds {
            self.int_len = 0;
            self.lz = 0;
        }
        if spec.lo.is_none() {
            self.s_lo = (0, 0);
        }
        if spec.hi.is_none() {
            self.s_hi = (0, 0);
        }
        if spec.integer {
            self.frac_len = self.frac_len.min(H_CAP);
            if self.frac_nonzero {
                self.int_tz = 0;
            } else {
                self.contrib = 0;
            }
            if matches!(self.phase, Phase::ExpStart | Phase::ExpSign | Phase::Exp) {
                // Once the exponent starts the fraction is final:
                // `contrib` (or `int_tz`) already carries the threshold.
                self.frac_len = 0;
            }
        } else {
            self.int_tz = 0;
            self.contrib = 0;
            self.frac_len = 0;
            self.frac_nonzero = false;
        }
        if !bounds && !spec.integer {
            self.first_sig = false;
            self.exp_neg = false;
            self.exp_val = 0;
        }
        if self.phase == Phase::Exp {
            let cap = (E_CAP + 1) as u32;
            let settle: Option<bool> = if self.exp_val >= cap {
                // Saturated: further exponent digits leave the state
                // exactly here, so the verdict is fixed.
                Some(self.accepts(spec))
            } else if bounds && self.first_sig {
                // Monotone movement: `value_up` is the direction the
                // signed value moves as more exponent digits arrive. A
                // comparison already strictly on that side stays there;
                // when every bound is stable the verdict is fixed.
                let value_up = self.exp_neg == self.neg;
                let dir: i8 = if value_up { 1 } else { -1 };
                let cap_len = len_cap(spec);
                let qv = Iv::add(self.qm_interval(cap_len), self.exp_interval());
                let mut all_stable = true;
                for (bound, stream) in
                    [(spec.lo.as_ref(), self.s_lo), (spec.hi.as_ref(), self.s_hi)]
                {
                    let Some(bound) = bound else { continue };
                    let Some(cmp) = self.compare_bound_stream(bound, stream, qv) else {
                        all_stable = false;
                        break;
                    };
                    // A zero bound is decided by the sign alone.
                    let stable = bound.value.is_zero() || (cmp != 0 && cmp.signum() == dir);
                    if !stable {
                        all_stable = false;
                        break;
                    }
                }
                if all_stable {
                    Some(self.accepts(spec))
                } else {
                    None
                }
            } else {
                None
            };
            if let Some(verdict) = settle {
                *self = NState {
                    phase: Phase::Exp,
                    neg: false,
                    int_len: 0,
                    int_tz: 0,
                    lz: 0,
                    first_sig: false,
                    s_lo: (0, 0),
                    s_hi: (0, 0),
                    frac_len: 0,
                    contrib: 0,
                    frac_nonzero: false,
                    exp_neg: false,
                    exp_val: cap,
                    settled: if verdict { 1 } else { 2 },
                };
            }
        }
    }

    fn step(&self, ch: u8, spec: &NumberSpec, cap: u32) -> Option<NState> {
        if self.settled != 0 {
            if ch.is_ascii_digit() {
                return Some(self.clone());
            }
            return None;
        }
        let mut next = self.clone();
        let lo_digits: &[u8] = spec
            .lo
            .as_ref()
            .map(|b| b.value.digits.as_slice())
            .unwrap_or(&[]);
        let hi_digits: &[u8] = spec
            .hi
            .as_ref()
            .map(|b| b.value.digits.as_slice())
            .unwrap_or(&[]);
        // Update the digit streams for a significant digit.
        let update_digit = |state: &mut NState, d: u8| {
            let _ = cap;
            if spec.lo.is_some() {
                state.s_lo = update_stream(state.s_lo, d, lo_digits);
            }
            if spec.hi.is_some() {
                state.s_hi = update_stream(state.s_hi, d, hi_digits);
            }
        };
        match self.phase {
            Phase::Start => match ch {
                b'-' => {
                    next.phase = Phase::Neg;
                    next.neg = true;
                }
                b'0' => next.phase = Phase::IntZero,
                b'1'..=b'9' => {
                    next.phase = Phase::Int;
                    next.int_len = 1;
                    next.first_sig = true;
                    update_digit(&mut next, ch - b'0');
                }
                _ => return None,
            },
            Phase::Neg => match ch {
                b'0' => next.phase = Phase::IntZero,
                b'1'..=b'9' => {
                    next.phase = Phase::Int;
                    next.int_len = 1;
                    next.first_sig = true;
                    update_digit(&mut next, ch - b'0');
                }
                _ => return None,
            },
            Phase::IntZero => match ch {
                b'.' if !spec.lexical_integer => next.phase = Phase::FracStart,
                b'e' | b'E' if !spec.lexical_integer => next.phase = Phase::ExpStart,
                _ => return None,
            },
            Phase::Int => match ch {
                b'.' if !spec.lexical_integer => next.phase = Phase::FracStart,
                b'e' | b'E' if !spec.lexical_integer => next.phase = Phase::ExpStart,
                b'0'..=b'9' => {
                    let d = ch - b'0';
                    next.int_len = (next.int_len + 1).min(cap);
                    next.int_tz = if d == 0 {
                        (next.int_tz + 1).min(H_CAP)
                    } else {
                        0
                    };
                    update_digit(&mut next, d);
                }
                _ => return None,
            },
            Phase::FracStart => match ch {
                b'0'..=b'9' => {
                    let d = ch - b'0';
                    next.phase = Phase::Frac;
                    next.frac_len = 1;
                    if d == 0 {
                        next.contrib = 0;
                    } else {
                        next.frac_nonzero = true;
                        next.contrib = 1.min(H_CAP);
                    }
                    if !next.first_sig {
                        if d == 0 {
                            next.lz = (next.lz + 1).min(cap);
                        } else {
                            next.first_sig = true;
                            update_digit(&mut next, d);
                        }
                    } else {
                        update_digit(&mut next, d);
                    }
                }
                _ => return None,
            },
            Phase::Frac => match ch {
                b'e' | b'E' => next.phase = Phase::ExpStart,
                b'0'..=b'9' => {
                    let d = ch - b'0';
                    next.frac_len = (next.frac_len + 1).min(FRAC_CAP);
                    if d == 0 {
                        // contrib unchanged
                    } else {
                        next.frac_nonzero = true;
                        next.contrib = next.frac_len.min(H_CAP);
                    }
                    if !next.first_sig {
                        if d == 0 {
                            next.lz = (next.lz + 1).min(cap);
                        } else {
                            next.first_sig = true;
                            update_digit(&mut next, d);
                        }
                    } else {
                        update_digit(&mut next, d);
                    }
                }
                _ => return None,
            },
            Phase::ExpStart => match ch {
                b'+' => {
                    next.phase = Phase::ExpSign;
                    next.exp_neg = false;
                }
                b'-' => {
                    next.phase = Phase::ExpSign;
                    next.exp_neg = true;
                }
                b'0'..=b'9' => {
                    next.phase = Phase::Exp;
                    next.exp_neg = false;
                    next.exp_val = (ch - b'0') as u32;
                }
                _ => return None,
            },
            Phase::ExpSign => match ch {
                b'0'..=b'9' => {
                    next.phase = Phase::Exp;
                    next.exp_val = (ch - b'0') as u32;
                }
                _ => return None,
            },
            Phase::Exp => match ch {
                b'0'..=b'9' => {
                    let d = (ch - b'0') as u32;
                    next.exp_val =
                        (next.exp_val.saturating_mul(10).saturating_add(d)).min((E_CAP + 1) as u32);
                }
                _ => return None,
            },
        }
        next.canonicalize(spec);
        Some(next)
    }
}

/// A numeric lowering failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NumberError {
    /// The automaton exceeded its state budget.
    TooLarge,
}

/// Build the number-text DFA for `spec`.
pub(crate) fn number_dfa(spec: &NumberSpec) -> Result<Dfa, NumberError> {
    let cap = len_cap(spec);
    // Candidate characters of the JSON number syntax, in code point
    // order so the grouping below merges adjacent ranges.
    let alphabet: Vec<u8> = b"+-.0123456789Ee".to_vec();
    let mut index: std::collections::HashMap<NState, usize> = std::collections::HashMap::new();
    let mut states: Vec<DfaState> = Vec::new();
    let mut queue: std::collections::VecDeque<usize> = std::collections::VecDeque::new();
    let start = NState::initial();
    index.insert(start.clone(), 0);
    states.push(DfaState {
        trans: Vec::new(),
        accept: false,
    });
    queue.push_back(0usize);
    let mut keys: Vec<NState> = vec![start];
    while let Some(id) = queue.pop_front() {
        let state = keys[id].clone();
        states[id].accept = state.accepts(spec);
        let mut trans: Vec<(u32, u32, usize)> = Vec::new();
        for &ch in &alphabet {
            let Some(next) = state.step(ch, spec, cap) else {
                continue;
            };
            let target = match index.get(&next) {
                Some(&t) => t,
                None => {
                    let t = keys.len();
                    if t >= MAX_STATES {
                        return Err(NumberError::TooLarge);
                    }
                    index.insert(next.clone(), t);
                    keys.push(next);
                    states.push(DfaState {
                        trans: Vec::new(),
                        accept: false,
                    });
                    queue.push_back(t);
                    t
                }
            };
            let c = ch as u32;
            match trans.last_mut() {
                Some(last) if last.2 == target && last.1 + 1 == c => last.1 = c,
                _ => trans.push((c, c, target)),
            }
        }
        states[id].trans = trans;
    }
    Ok(minimize(&Dfa { states, start: 0 }))
}

/// The number DFA for `spec`, memoized by the spec's canonical debug
/// form: repeated bounds across schemas reuse one automaton.
pub(crate) fn number_dfa_shared(spec: &NumberSpec) -> Result<Arc<Dfa>, NumberError> {
    static CACHE: OnceLock<Mutex<HashMap<String, Arc<Dfa>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let key = format!("{spec:?}");
    if let Ok(map) = cache.lock() {
        if let Some(dfa) = map.get(&key) {
            return Ok(dfa.clone());
        }
    }
    let dfa = Arc::new(number_dfa(spec)?);
    if let Ok(mut map) = cache.lock() {
        if map.len() >= 1024 {
            map.clear();
        }
        map.insert(key, dfa.clone());
    }
    Ok(dfa)
}

/// The DFA accepting every RFC 8259 number (no constraints).
pub(crate) fn any_number_dfa() -> Dfa {
    any_number_shared().as_ref().clone()
}

/// Shared handle on the unconstrained number DFA.
pub(crate) fn any_number_shared() -> std::sync::Arc<Dfa> {
    static SHARED: std::sync::OnceLock<std::sync::Arc<Dfa>> = std::sync::OnceLock::new();
    SHARED
        .get_or_init(|| {
            std::sync::Arc::new(
                number_dfa(&NumberSpec::default()).expect("the unconstrained number DFA is small"),
            )
        })
        .clone()
}

/// The DFA of numbers whose value is integral (test handle; the
/// lowering shares [`integer_number_shared`]).
#[cfg(test)]
pub(crate) fn integer_number_dfa() -> Dfa {
    integer_number_shared().as_ref().clone()
}

/// Shared handle on the integrality DFA.
pub(crate) fn integer_number_shared() -> std::sync::Arc<Dfa> {
    static SHARED: std::sync::OnceLock<std::sync::Arc<Dfa>> = std::sync::OnceLock::new();
    SHARED
        .get_or_init(|| {
            std::sync::Arc::new(
                number_dfa(&NumberSpec {
                    integer: true,
                    ..NumberSpec::default()
                })
                .expect("the integrality DFA is small"),
            )
        })
        .clone()
}

/// The draft-04 `type: integer` DFA: a JSON number token with no
/// fraction and no exponent (Python's `json` decodes those as `int`).
/// The bounds, when present, are folded into the same automaton.
pub(crate) fn lexical_integer_shared() -> std::sync::Arc<Dfa> {
    static SHARED: std::sync::OnceLock<std::sync::Arc<Dfa>> = std::sync::OnceLock::new();
    SHARED
        .get_or_init(|| {
            std::sync::Arc::new(
                number_dfa(&NumberSpec {
                    integer: true,
                    lexical_integer: true,
                    ..NumberSpec::default()
                })
                .expect("the lexical integer DFA is small"),
            )
        })
        .clone()
}

/// The DFA of numbers equal to exactly `value` (shared through the
/// number-DfA cache: enum/const values repeat across schemas).
pub(crate) fn exact_number_dfa(value: &Decimal) -> Result<Arc<Dfa>, NumberError> {
    number_dfa_shared(&NumberSpec {
        lo: Some(Bound {
            value: value.clone(),
            strict: false,
        }),
        hi: Some(Bound {
            value: value.clone(),
            strict: false,
        }),
        integer: false,
        lexical_integer: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dfa_for(spec: &NumberSpec) -> Dfa {
        number_dfa(spec).expect("number DFA builds")
    }

    #[test]
    fn decimal_parsing() {
        let d = parse_decimal("100").unwrap();
        assert_eq!((d.neg, d.digits.clone(), d.q), (false, vec![1], 3));
        let d = parse_decimal("-0.5").unwrap();
        assert_eq!((d.neg, d.digits.clone(), d.q), (true, vec![5], 0));
        let d = parse_decimal("0.01").unwrap();
        assert_eq!((d.neg, d.digits.clone(), d.q), (false, vec![1], -1));
        let d = parse_decimal("99999999999.99").unwrap();
        assert_eq!(d.digits.len(), 13);
        assert_eq!(d.q, 11);
        assert!(parse_decimal("0.0").unwrap().is_zero());
        assert_eq!(parse_decimal("1e2").unwrap().q, 3);
    }

    #[test]
    fn unconstrained_matches_json_number_syntax() {
        let dfa = any_number_dfa();
        for good in [
            "0",
            "-0",
            "1",
            "-12",
            "1.5",
            "0.001",
            "1e5",
            "1E+5",
            "1.5e-3",
            "123456789012345678901234567890",
        ] {
            assert!(dfa.accepts(good), "{good}");
        }
        for bad in [
            "", "-", "01", "+1", ".5", "1.", "1e", "1e+", "1.2.3", "0x10", "NaN", "inf", "1 ",
            " 1", "--1",
        ] {
            assert!(!dfa.accepts(bad), "{bad}");
        }
    }

    #[test]
    fn integer_semantics_match_json_schema() {
        let dfa = integer_number_dfa();
        for good in [
            "0", "-0", "1", "15", "-42", "1.0", "1.00", "1.5e1", "1.50e1", "1e2", "1e+2", "1e-0",
            "100.0e-2", "1.05e2", "0.5e1", "0.0", "0e5",
        ] {
            assert!(dfa.accepts(good), "{good} should be integral");
        }
        for bad in ["1.5", "0.1", "1e-1", "1.05e1", "0.5e0", "1.23", "3e-2"] {
            assert!(!dfa.accepts(bad), "{bad} should not be integral");
        }
    }

    #[test]
    fn draft04_integer_is_lexical() {
        let dfa = lexical_integer_shared();
        for good in ["0", "-0", "1", "15", "-42", "12345"] {
            assert!(dfa.accepts(good), "{good} should be a draft-04 integer");
        }
        for bad in ["1.0", "1.00", "1e2", "1e+2", "0.0", "12345.0", "1.5"] {
            assert!(!dfa.accepts(bad), "{bad} is not a draft-04 integer");
        }
        let bounded = number_dfa(&NumberSpec {
            lo: Some(Bound {
                value: parse_decimal("1").unwrap(),
                strict: false,
            }),
            hi: Some(Bound {
                value: parse_decimal("31").unwrap(),
                strict: false,
            }),
            integer: true,
            lexical_integer: true,
        })
        .unwrap();
        for good in ["1", "31", "15"] {
            assert!(bounded.accepts(good), "{good}");
        }
        for bad in ["1.0", "31.0", "0", "-0", "32", "1e1", "15.5"] {
            assert!(!bounded.accepts(bad), "{bad}");
        }
    }

    #[test]
    fn inclusive_and_exclusive_bounds() {
        let lo = parse_decimal("0").unwrap();
        let hi = parse_decimal("100").unwrap();
        let spec = NumberSpec {
            lo: Some(Bound {
                value: lo.clone(),
                strict: false,
            }),
            hi: Some(Bound {
                value: hi.clone(),
                strict: false,
            }),
            integer: false,
            lexical_integer: false,
        };
        let dfa = dfa_for(&spec);
        for good in [
            "0", "100", "50", "99.999", "1e2", "0.0", "-0", "100.000", "1e-1000",
        ] {
            assert!(dfa.accepts(good), "{good}");
        }
        for bad in ["-1", "100.001", "101", "1e3", "-0.1", "100e1"] {
            assert!(!dfa.accepts(bad), "{bad}");
        }
        let spec_excl = NumberSpec {
            lo: Some(Bound {
                value: lo,
                strict: true,
            }),
            hi: Some(Bound {
                value: parse_decimal("11").unwrap(),
                strict: true,
            }),
            integer: true,
            lexical_integer: false,
        };
        let dfa = dfa_for(&spec_excl);
        for good in ["1", "10", "5"] {
            assert!(dfa.accepts(good), "{good}");
        }
        for bad in ["0", "11", "10.5", "12", "0.0"] {
            assert!(!dfa.accepts(bad), "{bad}");
        }
    }

    #[test]
    fn exact_value_equality() {
        let dfa = exact_number_dfa(&parse_decimal("1").unwrap()).unwrap();
        for good in [
            "1", "1.0", "1.00", "10e-1", "0.1e1", "1e0", "0.01e2", "100e-2",
        ] {
            assert!(dfa.accepts(good), "{good}");
        }
        for bad in ["2", "0.999", "1.0000000000000001", "11", "-1", "1e1", "0.1"] {
            assert!(!dfa.accepts(bad), "{bad}");
        }
    }

    #[test]
    fn bound_state_counts_stay_modest() {
        for b in [
            "65535",
            "2147483647",
            "9223372036854776000",
            "99999999999.99",
            "0.5",
            "100",
        ] {
            let v = parse_decimal(b).unwrap();
            let dfa = number_dfa(&NumberSpec {
                lo: Some(Bound {
                    value: parse_decimal("0").unwrap(),
                    strict: false,
                }),
                hi: Some(Bound {
                    value: v,
                    strict: false,
                }),
                integer: false,
                lexical_integer: false,
            })
            .unwrap();
            assert!(dfa.states.len() <= 400, "{b}: {} states", dfa.states.len());
        }
    }
}
