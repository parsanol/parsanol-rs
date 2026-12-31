//! The normalized value-language algebra behind the JSON Schema
//! lowering (rs#1227): one [`Node`] per schema node, partitioned by JSON
//! value kind. The partition makes conjunction (`allOf`), disjunction
//! (`anyOf`) and negation (`not` on scalar domains) exact operations:
//! strings and numbers are deterministic automata (closed under union,
//! intersection, complement), booleans and null are flags, and objects
//! and arrays are unions of structural languages that intersect
//! pointwise.

use std::collections::BTreeSet;
use std::sync::Arc;

use super::automaton::{Dfa, DfaState};
use super::number::{any_number_dfa, any_number_shared, integer_number_shared};
use super::regex::{DirectPattern, MAX_DFA_STATES};

/// State budget for number-DfA products (bounds and integrality
/// automata are larger than the string DFAs; the product is minimized
/// immediately after construction).
const MAX_NUMBER_PRODUCT_STATES: usize = 100_000;

/// A regex-lowered string language: a union of length-bounded
/// automaton alternatives. Lengths count Unicode scalar values (the
/// JSON Schema `minLength`/`maxLength` unit, matching Python `len`).
#[derive(Debug, Clone)]
pub(crate) struct StringAlt {
    /// Decoded-character language.
    pub(crate) dfa: Arc<Dfa>,
    /// Minimum decoded length.
    pub(crate) min: u32,
    /// Maximum decoded length (`None` = unbounded).
    pub(crate) max: Option<u32>,
    /// When the automaton is exactly a direct-lowerable regex pattern,
    /// its syntax-tree form: the emitter renders it directly (keeping
    /// counted repetitions and avoiding long reset chains).
    pub(crate) direct: Option<Arc<DirectPattern>>,
}

impl StringAlt {
    /// Whether the alternative is structurally empty.
    pub(crate) fn is_empty(&self) -> bool {
        self.dfa.is_empty() || self.max.is_some_and(|max| self.min > max)
    }

    /// Whether this alternative imposes no constraint at all.
    pub(crate) fn is_universe(&self) -> bool {
        self.min == 0 && self.max.is_none() && self.dfa_is_universe()
    }

    fn dfa_is_universe(&self) -> bool {
        self.dfa.states.len() == 1
            && self.dfa.states[self.dfa.start].accept
            && self.dfa.states[self.dfa.start].trans.len() == 2
            && self.dfa.states[self.dfa.start].trans[0].2 == self.dfa.start
            && self.dfa.states[self.dfa.start].trans[1].2 == self.dfa.start
    }
}

/// The string-kind language of a node: a union of alternatives.
#[derive(Debug, Clone)]
pub(crate) struct StringLang {
    /// The alternatives (a non-empty list when the kind is enabled).
    pub(crate) alts: Vec<StringAlt>,
}

/// The shared Σ* automaton, so intersecting with the unconstrained
/// string language keeps the other side's automaton (and its emitted
/// rule set) by pointer identity.
fn universe_shared() -> Arc<Dfa> {
    static UNIVERSE: std::sync::OnceLock<Arc<Dfa>> = std::sync::OnceLock::new();
    UNIVERSE.get_or_init(|| Arc::new(Dfa::universe())).clone()
}

impl StringLang {
    /// The unconstrained string language Σ*.
    pub(crate) fn any() -> StringLang {
        StringLang {
            alts: vec![StringAlt {
                dfa: universe_shared(),
                min: 0,
                max: None,
                direct: None,
            }],
        }
    }

    /// The exact-string language for one value.
    pub(crate) fn exact(text: &str) -> StringLang {
        let dfa = exact_string_dfa(text);
        let len = text.chars().count() as u32;
        StringLang {
            alts: vec![StringAlt {
                dfa: Arc::new(dfa),
                min: len,
                max: Some(len),
                direct: None,
            }],
        }
    }

    /// Empty check.
    pub(crate) fn is_empty(&self) -> bool {
        self.alts.iter().all(StringAlt::is_empty)
    }

    /// Intersection (cross product of alternatives).
    pub(crate) fn intersect(&self, other: &StringLang) -> Result<StringLang, ()> {
        let mut alts = Vec::new();
        for a in &self.alts {
            if a.is_empty() {
                continue;
            }
            for b in &other.alts {
                if b.is_empty() {
                    continue;
                }
                let min = a.min.max(b.min);
                let max = match (a.max, b.max) {
                    (Some(x), Some(y)) => Some(x.min(y)),
                    (Some(x), None) => Some(x),
                    (None, Some(y)) => Some(y),
                    (None, None) => None,
                };
                if max.is_some_and(|m| min > m) {
                    continue;
                }
                let universe = universe_shared();
                let (dfa, direct) = if Arc::ptr_eq(&a.dfa, &b.dfa) {
                    (a.dfa.clone(), a.direct.clone().or_else(|| b.direct.clone()))
                } else if Arc::ptr_eq(&a.dfa, &universe) {
                    (b.dfa.clone(), b.direct.clone())
                } else if Arc::ptr_eq(&b.dfa, &universe) {
                    (a.dfa.clone(), a.direct.clone())
                } else {
                    let d = a.dfa.intersect(&b.dfa, MAX_DFA_STATES).map_err(|_| ())?;
                    if d.is_empty() {
                        continue;
                    }
                    (Arc::new(d), None)
                };
                alts.push(StringAlt {
                    dfa,
                    min,
                    max,
                    direct,
                });
            }
        }
        Ok(StringLang { alts })
    }

    /// Union.
    pub(crate) fn union(&self, other: &StringLang) -> StringLang {
        let mut alts: Vec<StringAlt> = self
            .alts
            .iter()
            .filter(|a| !a.is_empty())
            .cloned()
            .collect();
        alts.extend(other.alts.iter().filter(|a| !a.is_empty()).cloned());
        StringLang { alts }
    }

    /// Complement (exact only when no length bounds are involved).
    pub(crate) fn complement(&self) -> Result<StringLang, ()> {
        if self.alts.iter().any(|a| a.min != 0 || a.max.is_some()) {
            return Err(());
        }
        let mut union: Option<Dfa> = None;
        for alt in &self.alts {
            if alt.is_empty() {
                continue;
            }
            union = Some(match union {
                None => (*alt.dfa).clone(),
                Some(u) => u.union(&alt.dfa, MAX_DFA_STATES).map_err(|_| ())?,
            });
        }
        let dfa = match union {
            Some(u) => u.complement(),
            None => (*universe_shared()).clone(),
        };
        Ok(StringLang {
            alts: vec![StringAlt {
                dfa: Arc::new(dfa),
                min: 0,
                max: None,
                direct: None,
            }],
        })
    }
}

/// Build the DFA accepting exactly the decoded string `text`.
pub(crate) fn exact_string_dfa(text: &str) -> Dfa {
    let chars: Vec<char> = text.chars().collect();
    let mut states: Vec<DfaState> = Vec::with_capacity(chars.len() + 1);
    for (i, ch) in chars.iter().enumerate() {
        let c = *ch as u32;
        states.push(DfaState {
            trans: vec![(c, c, i + 1)],
            accept: false,
        });
    }
    states.push(DfaState {
        trans: Vec::new(),
        accept: true,
    });
    Dfa { states, start: 0 }
}

/// An object-kind language.
#[derive(Debug, Clone)]
pub(crate) struct ObjLang {
    /// Named properties: exact key (decoded name) → value language.
    pub(crate) props: Vec<(String, Node)>,
    /// `patternProperties`: decoded-key search DFA and value language.
    pub(crate) patterns: Vec<(Arc<Dfa>, Node)>,
    /// `additionalProperties`: `None` = forbidden (`false`).
    pub(crate) additional: Option<Node>,
    /// `propertyNames`: decoded-key language every key must satisfy.
    pub(crate) key_filter: Option<Arc<Dfa>>,
    /// `required` names.
    pub(crate) required: BTreeSet<String>,
    /// `dependentRequired` / draft `dependencies` array form.
    pub(crate) dependent_required: Vec<(String, Vec<String>)>,
    /// `minProperties`.
    pub(crate) min_props: u32,
    /// `maxProperties`.
    pub(crate) max_props: Option<u32>,
}

impl ObjLang {
    /// The unconstrained object language.
    pub(crate) fn any() -> ObjLang {
        ObjLang {
            props: Vec::new(),
            patterns: Vec::new(),
            additional: Some(Node::universal()),
            key_filter: None,
            required: BTreeSet::new(),
            dependent_required: Vec::new(),
            min_props: 0,
            max_props: None,
        }
    }

    /// Whether this language constrains nothing (any object).
    pub(crate) fn is_any(&self) -> bool {
        self.is_any_at(3)
    }

    fn is_any_at(&self, depth: u32) -> bool {
        self.props.is_empty()
            && self.patterns.is_empty()
            && self.key_filter.is_none()
            && self.required.is_empty()
            && self.dependent_required.is_empty()
            && self.min_props == 0
            && self.max_props.is_none()
            && match &self.additional {
                Some(node) => node.is_any_at(depth),
                None => false,
            }
    }

    /// The value language for a concrete decoded key (`None` =
    /// forbidden). An `Err` means two constraints on the same key
    /// could not be intersected (a recursive-`$ref` intersection or a
    /// DFA budget); callers must fail the lowering loudly instead of
    /// dropping the constraint.
    pub(crate) fn key_value(&self, key: &str) -> Result<Option<Node>, String> {
        if let Some(filter) = &self.key_filter {
            if !filter.accepts(key) {
                return Ok(None);
            }
        }
        let mut parts: Vec<&Node> = Vec::new();
        let mut matched = false;
        for (name, node) in &self.props {
            if name == key {
                parts.push(node);
                matched = true;
            }
        }
        for (dfa, node) in &self.patterns {
            if dfa.accepts(key) {
                parts.push(node);
                matched = true;
            }
        }
        if !matched {
            match &self.additional {
                Some(node) => parts.push(node),
                None => return Ok(None),
            }
        }
        let mut iter = parts.into_iter();
        let Some(first) = iter.next().cloned() else {
            return Ok(None);
        };
        let mut acc = first;
        for part in iter {
            acc = acc.intersect(part)?;
        }
        Ok(Some(acc))
    }

    /// Whether the language is structurally empty, propagating an
    /// intersection error from a required property's language.
    fn try_is_empty(&self) -> Result<bool, String> {
        if self.max_props.is_some_and(|m| self.min_props > m) {
            return Ok(true);
        }
        for name in &self.required {
            match self.key_value(name)? {
                Some(node) if !node.is_empty() => {}
                _ => return Ok(true),
            }
        }
        // A required set larger than maxProperties cannot be satisfied
        // when names repeat-free; duplicates are not modelled, so a
        // required count above the max is unsatisfiable.
        if self
            .max_props
            .is_some_and(|m| self.required.len() as u32 > m)
        {
            return Ok(true);
        }
        Ok(false)
    }

    /// Whether the language is structurally empty (an unsupported
    /// nested intersection is conservatively treated as non-empty so
    /// the error surfaces during emission).
    pub(crate) fn is_empty(&self) -> bool {
        self.try_is_empty().unwrap_or(false)
    }

    /// Intersection of two object languages: `Ok(None)` is the empty
    /// language, `Err` an unsupported nested intersection.
    pub(crate) fn intersect(&self, other: &ObjLang) -> Result<Option<ObjLang>, String> {
        let mut names: Vec<String> = Vec::new();
        for (name, _) in self.props.iter().chain(other.props.iter()) {
            if !names.contains(name) {
                names.push(name.clone());
            }
        }
        let mut props = Vec::new();
        for name in names {
            let a = self.key_value(&name)?;
            let b = other.key_value(&name)?;
            let value = match (a, b) {
                (Some(a), Some(b)) => a.intersect(&b)?,
                // Forbidden by one side: the key stays a named class
                // with the empty language (excluded from the object).
                _ => Node::never(),
            };
            props.push((name, value));
        }
        let mut patterns = self.patterns.clone();
        patterns.extend(other.patterns.iter().cloned());
        let additional = match (&self.additional, &other.additional) {
            (Some(a), Some(b)) => Some(a.intersect(b)?),
            _ => None,
        };
        let key_filter = match (&self.key_filter, &other.key_filter) {
            (Some(a), Some(b)) => Some(Arc::new(
                a.intersect(b, MAX_DFA_STATES)
                    .map_err(|_| "string DFA limit".to_string())?,
            )),
            (Some(a), None) => Some(a.clone()),
            (None, Some(b)) => Some(b.clone()),
            (None, None) => None,
        };
        let mut required = self.required.clone();
        required.extend(other.required.iter().cloned());
        let mut dependent_required = self.dependent_required.clone();
        for (trigger, targets) in &other.dependent_required {
            if let Some(existing) = dependent_required.iter_mut().find(|(t, _)| t == trigger) {
                for target in targets {
                    if !existing.1.contains(target) {
                        existing.1.push(target.clone());
                    }
                }
            } else {
                dependent_required.push((trigger.clone(), targets.clone()));
            }
        }
        let min_props = self.min_props.max(other.min_props);
        let max_props = match (self.max_props, other.max_props) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        let merged = ObjLang {
            props,
            patterns,
            additional,
            key_filter,
            required,
            dependent_required,
            min_props,
            max_props,
        };
        if merged.try_is_empty()? {
            Ok(None)
        } else {
            Ok(Some(merged))
        }
    }
}

/// An array-kind language.
#[derive(Debug, Clone)]
pub(crate) struct ArrLang {
    /// `prefixItems` (or the draft tuple form of `items`).
    pub(crate) prefix: Vec<Node>,
    /// `items` beyond the prefix (`None` = forbidden).
    pub(crate) items: Option<Node>,
    /// `minItems`.
    pub(crate) min_items: u32,
    /// `maxItems`.
    pub(crate) max_items: Option<u32>,
}

impl ArrLang {
    /// The unconstrained array language.
    pub(crate) fn any() -> ArrLang {
        ArrLang {
            prefix: Vec::new(),
            items: Some(Node::universal()),
            min_items: 0,
            max_items: None,
        }
    }

    /// Whether this language constrains nothing.
    pub(crate) fn is_any(&self) -> bool {
        self.is_any_at(3)
    }

    fn is_any_at(&self, depth: u32) -> bool {
        self.prefix.is_empty()
            && self.min_items == 0
            && self.max_items.is_none()
            && match &self.items {
                Some(node) => node.is_any_at(depth),
                None => false,
            }
    }

    /// The schema for position `i` (`None` = forbidden).
    pub(crate) fn position(&self, i: usize) -> Option<&Node> {
        if i < self.prefix.len() {
            Some(&self.prefix[i])
        } else {
            self.items.as_ref()
        }
    }

    /// Whether the language is structurally empty.
    pub(crate) fn is_empty(&self) -> bool {
        if self.max_items.is_some_and(|m| self.min_items > m) {
            return true;
        }
        for i in 0..self.min_items as usize {
            match self.position(i) {
                Some(node) if !node.is_empty() => {}
                _ => return true,
            }
        }
        false
    }

    /// Intersection of two array languages: `Ok(None)` is the empty
    /// language, `Err` an unsupported nested intersection.
    pub(crate) fn intersect(&self, other: &ArrLang) -> Result<Option<ArrLang>, String> {
        let max_prefix = self.prefix.len().max(other.prefix.len());
        let mut prefix = Vec::new();
        for i in 0..max_prefix {
            let a = self.position(i);
            let b = other.position(i);
            let node = match (a, b) {
                (Some(a), Some(b)) => a.intersect(b)?,
                _ => Node::never(),
            };
            prefix.push(node);
        }
        let items = match (&self.items, &other.items) {
            (Some(a), Some(b)) => Some(a.intersect(b)?),
            _ => None,
        };
        let min_items = self.min_items.max(other.min_items);
        let max_items = match (self.max_items, other.max_items) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        let merged = ArrLang {
            prefix,
            items,
            min_items,
            max_items,
        };
        if merged.is_empty() {
            Ok(None)
        } else {
            Ok(Some(merged))
        }
    }
}

/// A normalized value language.
#[derive(Debug, Clone)]
pub(crate) struct Node {
    /// The universal value language (the flag short-circuits the
    /// intersection/union algebra; the fields are filled too so direct
    /// readers see the unconstrained kinds).
    pub(crate) any_value: bool,
    /// `null` accepted.
    pub(crate) null: bool,
    /// `true` accepted.
    pub(crate) true_: bool,
    /// `false` accepted.
    pub(crate) false_: bool,
    /// String-kind language (`None` = strings rejected).
    pub(crate) string: Option<Arc<StringLang>>,
    /// Number-kind language over the number text (`None` = rejected).
    pub(crate) number: Option<Arc<Dfa>>,
    /// Object-kind alternatives (`None` = rejected).
    pub(crate) object: Option<Vec<ObjLang>>,
    /// Array-kind alternatives (`None` = rejected).
    pub(crate) array: Option<Vec<ArrLang>>,
    /// Recursive rule references unioned with this language (at most
    /// one, and only when nothing else is in the node).
    pub(crate) refs: Vec<String>,
}

impl Node {
    /// The lightweight universal marker embedded in unconstrained
    /// object/array payloads (no object/array alternatives: `any_value`
    /// carries the meaning).
    pub(crate) fn universal() -> Node {
        Node {
            any_value: true,
            null: true,
            true_: true,
            false_: true,
            string: Some(Arc::new(StringLang::any())),
            number: Some(any_number_shared()),
            object: None,
            array: None,
            refs: Vec::new(),
        }
    }

    /// A kind-conditional node for the constraint builders: every kind
    /// starts unconstrained, and the builder replaces the one kind its
    /// keyword constrains. Never carries the universal `any_value` flag
    /// (which would short-circuit intersections).
    pub(crate) fn unconstrained() -> Node {
        Node {
            any_value: false,
            ..Node::any()
        }
    }

    /// The unconstrained value language (any JSON value).
    pub(crate) fn any() -> Node {
        Node {
            any_value: true,
            null: true,
            true_: true,
            false_: true,
            string: Some(Arc::new(StringLang::any())),
            number: Some(any_number_shared()),
            object: Some(vec![ObjLang::any()]),
            array: Some(vec![ArrLang::any()]),
            refs: Vec::new(),
        }
    }

    /// Whether this node accepts every JSON value (used to detect
    /// "any" for structural fast paths).
    pub(crate) fn is_any_object_value(&self) -> bool {
        if self.any_value {
            return true;
        }
        self.is_any_at(3)
    }

    fn is_any_at(&self, depth: u32) -> bool {
        if self.any_value {
            return true;
        }
        // Conservative at the depth cut: a node whose payloads are not
        // inspected is never assumed unconstrained.
        if depth == 0 {
            return false;
        }
        self.null
            && self.true_
            && self.false_
            && self.refs.is_empty()
            && self
                .string
                .as_ref()
                .is_some_and(|s| s.alts.len() == 1 && s.alts[0].is_universe())
            && self
                .number
                .as_ref()
                .is_some_and(|n| is_unconstrained_number_dfa(n))
            && self
                .object
                .as_ref()
                .is_some_and(|alts| alts.len() == 1 && alts[0].is_any_at(depth - 1))
            && self
                .array
                .as_ref()
                .is_some_and(|alts| alts.len() == 1 && alts[0].is_any_at(depth - 1))
    }

    /// The empty language.
    pub(crate) fn never() -> Node {
        Node {
            any_value: false,
            null: false,
            true_: false,
            false_: false,
            string: None,
            number: None,
            object: None,
            array: None,
            refs: Vec::new(),
        }
    }

    /// A node that is only a reference to a (recursive) rule.
    pub(crate) fn rule_ref(name: String) -> Node {
        Node {
            any_value: false,
            null: false,
            true_: false,
            false_: false,
            string: None,
            number: None,
            object: None,
            array: None,
            refs: vec![name],
        }
    }

    /// Whether the node accepts nothing.
    pub(crate) fn is_empty(&self) -> bool {
        if self.any_value {
            return false;
        }
        !self.null
            && !self.true_
            && !self.false_
            && self.string.as_ref().is_none_or(|s| s.is_empty())
            && self.number.as_ref().is_none_or(|n| n.is_empty())
            && self.object.as_ref().is_none_or(|o| o.is_empty())
            && self.array.as_ref().is_none_or(|a| a.is_empty())
            && self.refs.is_empty()
    }

    pub(crate) fn is_bare_ref(&self) -> bool {
        !self.null
            && !self.true_
            && !self.false_
            && self.string.is_none()
            && self.number.is_none()
            && self.object.is_none()
            && self.array.is_none()
            && !self.refs.is_empty()
    }

    /// Intersection of two languages.
    pub(crate) fn intersect(&self, other: &Node) -> Result<Node, String> {
        if self.any_value {
            return Ok(other.clone());
        }
        if other.any_value {
            return Ok(self.clone());
        }
        // Rule-reference placeholders: intersection with "any" is the
        // reference; anything else is outside the recursive subset.
        if self.is_bare_ref() || other.is_bare_ref() {
            let (r, o) = if self.is_bare_ref() {
                (self, other)
            } else {
                (other, self)
            };
            if o.is_any_object_value() {
                return Ok(r.clone());
            }
            if o.is_empty() {
                return Ok(Node::never());
            }
            return Err("allOf over a recursive $ref".to_string());
        }
        let string = match (&self.string, &other.string) {
            (Some(a), Some(b)) => {
                let merged = a.intersect(b).map_err(|_| "string DFA limit".to_string())?;
                if merged.is_empty() {
                    None
                } else {
                    Some(Arc::new(merged))
                }
            }
            _ => None,
        };
        let number = match (&self.number, &other.number) {
            (Some(a), Some(b)) => {
                let any = any_number_shared();
                let merged = if Arc::ptr_eq(a, b) {
                    a.clone()
                } else if Arc::ptr_eq(a, &any) || **a == *any {
                    b.clone()
                } else if Arc::ptr_eq(b, &any) || **b == *any {
                    a.clone()
                } else {
                    Arc::new(
                        a.intersect(b, MAX_NUMBER_PRODUCT_STATES)
                            .map_err(|_| "number DFA limit".to_string())?,
                    )
                };
                if merged.is_empty() {
                    None
                } else {
                    Some(merged)
                }
            }
            _ => None,
        };
        let object = match (&self.object, &other.object) {
            (Some(a), Some(b)) => {
                let mut out = Vec::new();
                for x in a {
                    for y in b {
                        if let Some(m) = x.intersect(y)? {
                            out.push(m);
                        }
                    }
                }
                if out.is_empty() {
                    None
                } else {
                    Some(out)
                }
            }
            _ => None,
        };
        let array = match (&self.array, &other.array) {
            (Some(a), Some(b)) => {
                let mut out = Vec::new();
                for x in a {
                    for y in b {
                        if let Some(m) = x.intersect(y)? {
                            out.push(m);
                        }
                    }
                }
                if out.is_empty() {
                    None
                } else {
                    Some(out)
                }
            }
            _ => None,
        };
        Ok(Node {
            any_value: false,
            null: self.null && other.null,
            true_: self.true_ && other.true_,
            false_: self.false_ && other.false_,
            string,
            number,
            object,
            array,
            refs: Vec::new(),
        })
    }

    /// Union of two languages.
    pub(crate) fn union(&self, other: &Node) -> Result<Node, String> {
        if self.any_value || other.any_value {
            return Ok(Node::any());
        }
        if self.is_bare_ref() && other.is_bare_ref() && self.refs == other.refs {
            return Ok(self.clone());
        }
        if self.is_empty() {
            return Ok(other.clone());
        }
        if other.is_empty() {
            return Ok(self.clone());
        }
        if self.is_bare_ref() || other.is_bare_ref() {
            let o = if self.is_bare_ref() { other } else { self };
            if o.is_empty() || o.is_any_object_value() {
                return Ok(o.clone());
            }
            return Err("anyOf of a recursive $ref with another schema".to_string());
        }
        let string = match (&self.string, &other.string) {
            (Some(a), Some(b)) => Some(Arc::new(a.union(b))),
            (Some(a), None) => Some(a.clone()),
            (None, Some(b)) => Some(b.clone()),
            (None, None) => None,
        };
        let number = match (&self.number, &other.number) {
            (Some(a), Some(b)) => {
                let any = any_number_shared();
                let merged = if Arc::ptr_eq(a, b) {
                    a.clone()
                } else if Arc::ptr_eq(a, &any) || **a == *any || Arc::ptr_eq(b, &any) || **b == *any
                {
                    any.clone()
                } else {
                    Arc::new(
                        a.union(b, MAX_NUMBER_PRODUCT_STATES)
                            .map_err(|_| "number DFA limit".to_string())?,
                    )
                };
                if merged.is_empty() {
                    None
                } else {
                    Some(merged)
                }
            }
            (Some(a), None) => Some(a.clone()),
            (None, Some(b)) => Some(b.clone()),
            (None, None) => None,
        };
        let mut object = self.object.clone();
        match (&mut object, &other.object) {
            (Some(list), Some(other_list)) => list.extend(other_list.iter().cloned()),
            (None, Some(other_list)) => object = Some(other_list.clone()),
            _ => {}
        }
        let mut array = self.array.clone();
        match (&mut array, &other.array) {
            (Some(list), Some(other_list)) => list.extend(other_list.iter().cloned()),
            (None, Some(other_list)) => array = Some(other_list.clone()),
            _ => {}
        }
        Ok(Node {
            any_value: false,
            null: self.null || other.null,
            true_: self.true_ || other.true_,
            false_: self.false_ || other.false_,
            string,
            number,
            object,
            array,
            refs: Vec::new(),
        })
    }

    /// Complement of the language (exact for scalar-domained nodes).
    pub(crate) fn complement(&self) -> Result<Node, String> {
        if self.any_value {
            return Ok(Node::never());
        }
        if !self.refs.is_empty() {
            return Err("not over a recursive $ref".to_string());
        }
        let object = match &self.object {
            None => Some(vec![ObjLang::any()]),
            Some(alts) if alts.len() == 1 && alts[0].is_any() => None,
            Some(_) => return Err("not over an object schema".to_string()),
        };
        let array = match &self.array {
            None => Some(vec![ArrLang::any()]),
            Some(alts) if alts.len() == 1 && alts[0].is_any() => None,
            Some(_) => return Err("not over an array schema".to_string()),
        };
        let string = match &self.string {
            None => Some(Arc::new(StringLang::any())),
            Some(lang) => {
                let comp = lang
                    .complement()
                    .map_err(|_| "not over length-bounded strings".to_string())?;
                Some(Arc::new(comp))
            }
        };
        let number = match &self.number {
            None => Some(any_number_shared()),
            Some(dfa) => {
                // The complement of a number-text language must stay
                // inside the number texts (an invariant every other
                // number-DFA operation preserves).
                let complemented = dfa.complement();
                let restricted = complemented
                    .intersect(any_number_shared().as_ref(), MAX_NUMBER_PRODUCT_STATES)
                    .map_err(|_| "number DFA limit".to_string())?;
                Some(Arc::new(restricted))
            }
        };
        Ok(Node {
            any_value: false,
            null: !self.null,
            true_: !self.true_,
            false_: !self.false_,
            string,
            number,
            object,
            array,
            refs: Vec::new(),
        })
    }

    /// The node of one exact JSON value (for `enum` / `const`).
    pub(crate) fn exact_value(value: &serde_json::Value) -> Result<Node, String> {
        match value {
            serde_json::Value::Null => Ok(Node {
                null: true,
                ..Node::never()
            }),
            serde_json::Value::Bool(true) => Ok(Node {
                true_: true,
                ..Node::never()
            }),
            serde_json::Value::Bool(false) => Ok(Node {
                false_: true,
                ..Node::never()
            }),
            serde_json::Value::String(text) => Ok(Node {
                string: Some(Arc::new(StringLang::exact(text))),
                ..Node::never()
            }),
            serde_json::Value::Number(number) => {
                let decimal =
                    super::number::parse_decimal(&number.to_string()).ok_or_else(|| {
                        format!("numeric enum value {number} is outside the lowering range")
                    })?;
                Ok(Node {
                    number: Some(
                        super::number::exact_number_dfa(&decimal)
                            .map_err(|_| "number DFA limit".to_string())?,
                    ),
                    ..Node::never()
                })
            }
            serde_json::Value::Array(items) => {
                let mut prefix = Vec::new();
                for item in items {
                    prefix.push(Node::exact_value(item)?);
                }
                let len = prefix.len() as u32;
                Ok(Node {
                    array: Some(vec![ArrLang {
                        prefix,
                        items: None,
                        min_items: len,
                        max_items: Some(len),
                    }]),
                    ..Node::never()
                })
            }
            serde_json::Value::Object(map) => {
                let mut props = Vec::new();
                let mut required = BTreeSet::new();
                for (key, value) in map {
                    props.push((key.clone(), Node::exact_value(value)?));
                    required.insert(key.clone());
                }
                let len = props.len() as u32;
                Ok(Node {
                    object: Some(vec![ObjLang {
                        props,
                        patterns: Vec::new(),
                        additional: None,
                        key_filter: None,
                        required,
                        dependent_required: Vec::new(),
                        min_props: len,
                        max_props: Some(len),
                    }]),
                    ..Node::never()
                })
            }
        }
    }

    /// The node for a schema `type` list.
    pub(crate) fn from_types(types: &[String]) -> Result<Node, String> {
        let mut node = Node::never();
        let mut want_number = false;
        let mut want_integer = false;
        for ty in types {
            match ty.as_str() {
                "null" => node.null = true,
                "boolean" => {
                    node.true_ = true;
                    node.false_ = true;
                }
                "string" => node.string = Some(Arc::new(StringLang::any())),
                "number" => want_number = true,
                "integer" => want_integer = true,
                "object" => node.object = Some(vec![ObjLang::any()]),
                "array" => node.array = Some(vec![ArrLang::any()]),
                other => return Err(other.to_string()),
            }
        }
        if want_number && want_integer {
            node.number = Some(any_number_shared());
        } else if want_integer {
            node.number = Some(integer_number_shared());
        } else if want_number {
            node.number = Some(any_number_shared());
        }
        Ok(node)
    }
}

fn is_unconstrained_number_dfa(dfa: &Dfa) -> bool {
    // A cheap structural equality against the cached unconstrained DFA.
    dfa == &any_number_dfa()
}

/// Intersection of a node's number language with the syntax DFA (keeps
/// complements of numeric languages inside the number texts).
/// The node's number-text language. Every number DFA this module builds
/// is already a subset of the RFC 8259 number syntax (the complement
/// restricts itself), so the stored automaton is returned as is — the
/// shared `Arc` keeps the emitted-rule cache keyed by pointer.
pub(crate) fn number_language(node: &Node) -> Option<Arc<Dfa>> {
    node.number.clone()
}
