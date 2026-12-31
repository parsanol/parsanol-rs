//! JSON Schema (Draft 2020-12 subset, with the draft-04/06/07
//! spellings the JSONSchemaBench / MaskBench corpus uses) → PARG
//! lowering (rs#1227).
//!
//! The compiler runs in two halves: the schema is first normalized into
//! the kind-partitioned [`Node`] algebra (where `allOf`/`anyOf`/
//! `oneOf`/`not`/`if` are exact language operations), then the node is
//! rendered to PARG rules and the PARG source is compiled by the
//! engine's own compiler into a checksummed artifact.
//!
//! Every construct outside the supported subset fails loudly
//! (naming the construct and the schema path): a known JSON Schema
//! keyword the lowering cannot express exactly is an error, never a
//! silent approximation. Keywords unknown to JSON Schema itself are
//! annotations (the validator ignores them, and so does the lowering).

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::Arc;

use serde_json::Value;

use super::automaton::{dfa_to_expr, minimize, Dfa, DfaState};
use super::expr::{Expr, Grammar, Range};
use super::format::format_lang;
use super::node::{number_language, ArrLang, Node, ObjLang, StringAlt, StringLang};
use super::number::{
    any_number_shared, lexical_integer_shared, number_dfa_shared, parse_decimal, Bound, NumberSpec,
};
use super::regex::{
    encode_class_shared, json_string_content_expr, pattern_search_dfa, MAX_DFA_STATES,
};
use super::LowerError;

/// The schema dialect, selected by `$schema` (mirroring the validator
/// class the corpus's oracle picks via `validator_for`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Dialect {
    Draft4,
    Draft6,
    Draft7,
    Draft2019,
    Draft2020,
}

impl Dialect {
    fn from_schema(value: &Value) -> Dialect {
        let Some(uri) = value.get("$schema").and_then(Value::as_str) else {
            return Dialect::Draft2020;
        };
        if uri.contains("draft-04") || uri.contains("draft-03") {
            Dialect::Draft4
        } else if uri.contains("draft-06") {
            Dialect::Draft6
        } else if uri.contains("draft-07") {
            Dialect::Draft7
        } else if uri.contains("2019-09") {
            Dialect::Draft2019
        } else {
            Dialect::Draft2020
        }
    }

    /// Whether `$ref` ignores sibling keywords (draft-04/06/07).
    fn ref_ignores_siblings(self) -> bool {
        matches!(self, Dialect::Draft4 | Dialect::Draft6 | Dialect::Draft7)
    }

    /// Whether the boolean `exclusiveMinimum`/`exclusiveMaximum` form
    /// applies (draft-04).
    fn boolean_exclusive(self) -> bool {
        matches!(self, Dialect::Draft4)
    }

    fn at_least_2019(self) -> bool {
        matches!(self, Dialect::Draft2019 | Dialect::Draft2020)
    }
}

/// The upper bound on tracked property names (required ∪ dependency
/// names) in the state-machine object lowering: 2^N body states.
const MAX_TRACKED_KEYS: usize = 10;
/// The rule budget for one object body.
const OBJECT_RULE_BUDGET: usize = 4096;
/// The cap on the object key-classifier product automaton.
const KEY_CLASSIFIER_CAP: usize = 4096;
/// The schema JSON byte budget: past it the schema graph's expansion
/// (refs, unions, object state machines) stops being bounded work.
const MAX_SCHEMA_BYTES: usize = 128 * 1024;
/// The grammar rule budget across one lowering.
const MAX_GRAMMAR_RULES: usize = 8192;
/// The PARG source byte budget across one lowering.
const MAX_SOURCE_BYTES: usize = 2_000_000;

#[derive(Debug, Clone)]
struct DefEntry {
    node: Node,
}

/// The result of a lowering run.
pub(crate) struct Lowered {
    /// The produced PARG source text.
    pub(crate) source: String,
    /// sha256 (hex) of the canonical schema JSON — provenance.
    pub(crate) schema_sha256: String,
}

/// The schema-to-grammar compiler state.
pub(crate) struct Lowerer<'a> {
    root: &'a Value,
    dialect: Dialect,
    defs: HashMap<String, DefEntry>,
    active: HashMap<String, String>,
    def_rules: Vec<(String, Node)>,
    grammar: Grammar,
    ws_rule: String,
    any_rule: Option<String>,
    number_expr_cache: Vec<(Arc<Dfa>, Expr)>,
    string_expr_cache: Vec<(Arc<Dfa>, u32, Option<u32>, Expr)>,
}

/// Lower a JSON Schema value to PARG source text.
pub(crate) fn lower_schema_value(root: &Value) -> Result<Lowered, LowerError> {
    let schema_text = serde_json::to_string(root).unwrap_or_default();
    if schema_text.len() > MAX_SCHEMA_BYTES {
        return Err(limit(
            "#",
            "schema size",
            format!(
                "schema JSON is {} bytes; the lowering budget is {MAX_SCHEMA_BYTES} bytes",
                schema_text.len()
            ),
        ));
    }
    let dialect = Dialect::from_schema(root);
    let mut grammar = Grammar::new();
    let ws_expr = Expr::Rep {
        inner: Box::new(Expr::class(&[
            (0x20, 0x20),
            (0x09, 0x09),
            (0x0A, 0x0A),
            (0x0D, 0x0D),
        ])),
        min: 0,
        max: None,
    };
    let ws_rule = grammar.fresh("ws");
    grammar.define(&ws_rule, ws_expr);
    let mut lowerer = Lowerer {
        root,
        dialect,
        defs: HashMap::new(),
        active: HashMap::new(),
        def_rules: Vec::new(),
        grammar,
        ws_rule,
        any_rule: None,
        number_expr_cache: Vec::new(),
        string_expr_cache: Vec::new(),
    };
    lowerer.active.insert(String::new(), "main".to_string());
    let node = lowerer.build(root, "#")?;
    let value_expr = lowerer.emit_node(&node, "#")?;
    // A root that only refers to itself is the degenerate non-terminating
    // schema: no value can satisfy it under the validator either.
    let value_expr = if value_expr == Expr::Ref("main".to_string()) {
        Expr::never()
    } else {
        value_expr
    };
    let ws_ref = Expr::Ref(lowerer.ws_rule.clone());
    let main_body = Expr::seq(vec![ws_ref.clone(), value_expr, ws_ref]);
    lowerer.grammar.define("main", main_body);
    let defs = std::mem::take(&mut lowerer.def_rules);
    let mut raw: Vec<(String, Expr)> = Vec::with_capacity(defs.len());
    for (rule_name, node) in defs {
        let expr = lowerer.emit_node(&node, "#")?;
        raw.push((rule_name, expr));
    }
    // Resolve chains of bare `$ref` definitions and break reference cycles:
    // a definition whose body only refers (transitively) back to itself
    // denotes no value.
    let bare: HashMap<String, String> = raw
        .iter()
        .filter_map(|(name, expr)| match expr {
            Expr::Ref(target) => Some((name.clone(), target.clone())),
            _ => None,
        })
        .collect();
    for (rule_name, expr) in raw {
        let mut final_expr = expr;
        let mut guard = 0usize;
        while let Expr::Ref(target) = &final_expr {
            let target = target.clone();
            if target == rule_name {
                final_expr = Expr::never();
                break;
            }
            match bare.get(&target) {
                Some(next) if next != &target => {
                    final_expr = Expr::Ref(next.clone());
                }
                _ => break,
            }
            guard += 1;
            if guard > bare.len() + 1 {
                final_expr = Expr::never();
                break;
            }
        }
        lowerer.grammar.define(&rule_name, final_expr);
    }
    let source = lowerer.grammar.source("JsonSchema", "main");
    if source.len() > MAX_SOURCE_BYTES {
        return Err(limit(
            "#",
            "grammar size",
            format!(
                "lowered PARG source is {} bytes; the budget is {MAX_SOURCE_BYTES} bytes",
                source.len()
            ),
        ));
    }
    let schema_sha256 = sha256_hex(&schema_text);
    Ok(Lowered {
        source,
        schema_sha256,
    })
}

fn sha256_hex(text: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(text.as_bytes());
    let mut out = String::with_capacity(64);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn annotate(path: &str, child: &str) -> String {
    if child.is_empty() {
        path.to_string()
    } else if child.starts_with('/') {
        format!("{path}{child}")
    } else {
        format!("{path}/{child}")
    }
}

fn escape_pointer_token(token: &str) -> String {
    token.replace('~', "~0").replace('/', "~1")
}

fn invalid(path: &str, message: impl Into<String>) -> LowerError {
    LowerError::InvalidSchema {
        path: path.to_string(),
        message: message.into(),
    }
}

fn unsupported(path: &str, construct: impl Into<String>) -> LowerError {
    LowerError::Unsupported {
        construct: construct.into(),
        path: path.to_string(),
    }
}

fn limit(path: &str, construct: impl Into<String>, detail: impl Into<String>) -> LowerError {
    LowerError::Limit {
        construct: construct.into(),
        path: path.to_string(),
        detail: detail.into(),
    }
}

impl<'a> Lowerer<'a> {
    // ---- schema → node --------------------------------------------------

    fn build(&mut self, value: &Value, path: &str) -> Result<Node, LowerError> {
        match value {
            Value::Bool(true) => Ok(Node::any()),
            Value::Bool(false) => Ok(Node::never()),
            Value::Object(map) => self.build_object(map, path),
            _ => Err(invalid(path, "a schema must be an object or a boolean")),
        }
    }

    fn build_object(
        &mut self,
        map: &serde_json::Map<String, Value>,
        path: &str,
    ) -> Result<Node, LowerError> {
        let mut current = Node::any();
        let mut saw_any_constraint = false;

        // `$ref` first: in draft-04/06/07 siblings are ignored; in
        // 2019-09/2020-12 they apply conjunctively.
        if let Some(reference) = map.get("$ref") {
            let Some(reference) = reference.as_str() else {
                return Err(invalid(&annotate(path, "$ref"), "$ref must be a string"));
            };
            let target_node = self.resolve_ref(reference, &annotate(path, "$ref"))?;
            current = target_node;
            saw_any_constraint = true;
            if self.dialect.ref_ignores_siblings() {
                // draft-04/06/07: every sibling keyword is ignored by the
                // validator, so nothing else in the map constrains the
                // value (unknown keywords are annotations, not errors).
                return Ok(current);
            }
        }

        // `type`
        if let Some(type_value) = map.get("type") {
            let types: Vec<String> = match type_value {
                Value::String(s) => vec![s.clone()],
                Value::Array(items) => {
                    let mut out = Vec::new();
                    for item in items {
                        let Some(s) = item.as_str() else {
                            return Err(invalid(
                                &annotate(path, "type"),
                                "type entries must be strings",
                            ));
                        };
                        out.push(s.to_string());
                    }
                    out
                }
                _ => {
                    return Err(invalid(
                        &annotate(path, "type"),
                        "type must be a string or array",
                    ))
                }
            };
            let mut types_node = Node::from_types(&types)
                .map_err(|name| unsupported(&annotate(path, "type"), format!("type {name:?}")))?;
            // `type: integer` with numeric bounds: the bound automaton
            // carries the integrality flag itself (one automaton, no
            // integer × bounds product).
            let has_number_keywords = map.contains_key("minimum")
                || map.contains_key("maximum")
                || map.contains_key("exclusiveMinimum")
                || map.contains_key("exclusiveMaximum")
                || map.contains_key("multipleOf");
            let wants_integer = type_requires_integer(&types);
            if self.dialect == Dialect::Draft4 && wants_integer {
                // python-jsonschema's draft-04 `integer` is `int`: a
                // fraction or exponent token is rejected lexically.
                types_node.number = Some(lexical_integer_shared());
            }
            if has_number_keywords && wants_integer {
                types_node.number = Some(any_number_shared());
            }
            current = current
                .intersect(&types_node)
                .map_err(|e| unsupported(path, e))?;
            saw_any_constraint = true;
        }

        // `enum` / `const`
        if let Some(enum_value) = map.get("enum") {
            let Some(items) = enum_value.as_array() else {
                return Err(invalid(&annotate(path, "enum"), "enum must be an array"));
            };
            let mut union: Option<Node> = None;
            for item in items {
                let candidate =
                    Node::exact_value(item).map_err(|e| unsupported(&annotate(path, "enum"), e))?;
                union = Some(match union {
                    None => candidate,
                    Some(acc) => acc.union(&candidate).map_err(|e| unsupported(path, e))?,
                });
            }
            let enum_node = union.unwrap_or_else(Node::never);
            current = current
                .intersect(&enum_node)
                .map_err(|e| unsupported(path, e))?;
            saw_any_constraint = true;
        }
        if map.contains_key("const") && self.dialect != Dialect::Draft4 {
            let const_node = Node::exact_value(&map["const"])
                .map_err(|e| unsupported(&annotate(path, "const"), e))?;
            current = current
                .intersect(&const_node)
                .map_err(|e| unsupported(path, e))?;
            saw_any_constraint = true;
        }

        // String keywords.
        if map.contains_key("minLength")
            || map.contains_key("maxLength")
            || map.contains_key("pattern")
            || map.contains_key("format")
        {
            let string_node = self.build_string_constraint(map, path)?;
            current = current
                .intersect(&string_node)
                .map_err(|e| unsupported(path, e))?;
            saw_any_constraint = true;
        }

        // Number keywords.
        if map.contains_key("minimum")
            || map.contains_key("maximum")
            || map.contains_key("exclusiveMinimum")
            || map.contains_key("exclusiveMaximum")
            || map.contains_key("multipleOf")
        {
            let number_node = self.build_number_constraint(map, path)?;
            current = current
                .intersect(&number_node)
                .map_err(|e| unsupported(path, e))?;
            saw_any_constraint = true;
        }

        // Object keywords.
        let has_object_keyword = map.contains_key("properties")
            || map.contains_key("patternProperties")
            || map.contains_key("additionalProperties")
            || map.contains_key("required")
            || (map.contains_key("propertyNames") && self.dialect != Dialect::Draft4)
            || map.contains_key("minProperties")
            || map.contains_key("maxProperties")
            || map.contains_key("dependentRequired")
            || (!self.dialect.at_least_2019() && map.contains_key("dependencies"))
            || (self.dialect.at_least_2019()
                && (map.contains_key("dependentSchemas")
                    || map.contains_key("unevaluatedProperties")));
        if has_object_keyword {
            let object_node = self.build_object_constraint(map, path)?;
            current = current
                .intersect(&object_node)
                .map_err(|e| unsupported(path, e))?;
            saw_any_constraint = true;
        }

        // Array keywords.
        if map.contains_key("items")
            || map.contains_key("prefixItems")
            || map.contains_key("additionalItems")
            || map.contains_key("minItems")
            || map.contains_key("maxItems")
            || (self.dialect != Dialect::Draft4 && map.contains_key("contains"))
            || map.contains_key("uniqueItems")
        {
            let array_node = self.build_array_constraint(map, path)?;
            current = current
                .intersect(&array_node)
                .map_err(|e| unsupported(path, e))?;
            saw_any_constraint = true;
        }

        // `not`
        if let Some(not_value) = map.get("not") {
            let inner = self.build(not_value, &annotate(path, "not"))?;
            let complement = inner
                .complement()
                .map_err(|e| unsupported(&annotate(path, "not"), e))?;
            current = current
                .intersect(&complement)
                .map_err(|e| unsupported(&annotate(path, "not"), e))?;
            saw_any_constraint = true;
        }

        // `allOf`
        if let Some(all_of) = map.get("allOf") {
            let Some(branches) = all_of.as_array() else {
                return Err(invalid(&annotate(path, "allOf"), "allOf must be an array"));
            };
            for (index, branch) in branches.iter().enumerate() {
                let branch_node = self.build(branch, &annotate(path, &format!("allOf/{index}")))?;
                current = current
                    .intersect(&branch_node)
                    .map_err(|e| unsupported(&annotate(path, "allOf"), e))?;
            }
            saw_any_constraint = true;
        }

        // `anyOf`
        if let Some(any_of) = map.get("anyOf") {
            let Some(branches) = any_of.as_array() else {
                return Err(invalid(&annotate(path, "anyOf"), "anyOf must be an array"));
            };
            let union = self.build_union(branches, path, "anyOf")?;
            current = current
                .intersect(&union)
                .map_err(|e| unsupported(&annotate(path, "anyOf"), e))?;
            saw_any_constraint = true;
        }

        // `oneOf`: exactly one branch — only when the branches are
        // provably pairwise disjoint (never over-accept).
        if let Some(one_of) = map.get("oneOf") {
            let Some(branches) = one_of.as_array() else {
                return Err(invalid(&annotate(path, "oneOf"), "oneOf must be an array"));
            };
            let mut nodes: Vec<Node> = Vec::with_capacity(branches.len());
            for (index, branch) in branches.iter().enumerate() {
                nodes.push(self.build(branch, &annotate(path, &format!("oneOf/{index}")))?);
            }
            for i in 0..nodes.len() {
                for j in (i + 1)..nodes.len() {
                    if nodes_may_overlap(&nodes[i], &nodes[j]) {
                        return Err(unsupported(
                            &annotate(path, "oneOf"),
                            "oneOf with overlapping branches",
                        ));
                    }
                }
            }
            let mut union = Node::never();
            for node in nodes {
                union = union.union(&node).map_err(|e| unsupported(path, e))?;
            }
            current = current
                .intersect(&union)
                .map_err(|e| unsupported(&annotate(path, "oneOf"), e))?;
            saw_any_constraint = true;
        }

        // `if` / `then` / `else`.
        if let Some(if_value) = map.get("if").filter(|_| {
            matches!(
                self.dialect,
                Dialect::Draft7 | Dialect::Draft2019 | Dialect::Draft2020
            )
        }) {
            let if_node = self.build(if_value, &annotate(path, "if"))?;
            let then_node = match map.get("then") {
                Some(v) => self.build(v, &annotate(path, "then"))?,
                None => Node::any(),
            };
            let else_node = match map.get("else") {
                Some(v) => self.build(v, &annotate(path, "else"))?,
                None => Node::any(),
            };
            let negated = if_node
                .complement()
                .map_err(|e| unsupported(&annotate(path, "if"), e))?;
            let a = if_node
                .intersect(&then_node)
                .map_err(|e| unsupported(&annotate(path, "if"), e))?;
            let b = negated
                .intersect(&else_node)
                .map_err(|e| unsupported(&annotate(path, "else"), e))?;
            let combined = a.union(&b).map_err(|e| unsupported(path, e))?;
            current = current
                .intersect(&combined)
                .map_err(|e| unsupported(&annotate(path, "if"), e))?;
            saw_any_constraint = true;
        }

        self.reject_unsupported_keywords(map, path)?;

        if !saw_any_constraint {
            return Ok(Node::any());
        }
        Ok(current)
    }

    fn build_union(
        &mut self,
        branches: &[Value],
        path: &str,
        keyword: &str,
    ) -> Result<Node, LowerError> {
        let mut acc: Option<Node> = None;
        for (index, branch) in branches.iter().enumerate() {
            let node = self.build(branch, &annotate(path, &format!("{keyword}/{index}")))?;
            acc = Some(match acc {
                None => node,
                Some(a) => a
                    .union(&node)
                    .map_err(|e| unsupported(&annotate(path, keyword), e))?,
            });
        }
        Ok(acc.unwrap_or_else(Node::never))
    }

    fn reject_unsupported_keywords(
        &self,
        map: &serde_json::Map<String, Value>,
        path: &str,
    ) -> Result<(), LowerError> {
        let at = |key: &str| annotate(path, key);
        if let Some(unique) = map.get("uniqueItems") {
            if unique.as_bool().unwrap_or(false) {
                return Err(unsupported(
                    &at("uniqueItems"),
                    "keyword `uniqueItems: true`",
                ));
            }
        }
        if map.contains_key("contains") && self.dialect != Dialect::Draft4 {
            return Err(unsupported(&at("contains"), "keyword `contains`"));
        }
        if (map.contains_key("minContains") || map.contains_key("maxContains"))
            && self.dialect.at_least_2019()
        {
            return Err(unsupported(
                &at("minContains"),
                "keyword `minContains`/`maxContains`",
            ));
        }
        if map.contains_key("dependentSchemas") && self.dialect.at_least_2019() {
            return Err(unsupported(
                &at("dependentSchemas"),
                "keyword `dependentSchemas`",
            ));
        }
        if map.contains_key("unevaluatedProperties") && self.dialect.at_least_2019() {
            return Err(unsupported(
                &at("unevaluatedProperties"),
                "keyword `unevaluatedProperties`",
            ));
        }
        if map.contains_key("unevaluatedItems") && self.dialect.at_least_2019() {
            return Err(unsupported(
                &at("unevaluatedItems"),
                "keyword `unevaluatedItems`",
            ));
        }
        if map.contains_key("$dynamicRef") || map.contains_key("$recursiveRef") {
            return Err(unsupported(path, "dynamic/recursive $ref"));
        }
        if map.contains_key("prefixItems") && self.dialect != Dialect::Draft2020 {
            // In older drafts `prefixItems` is an unknown keyword: the
            // validator ignores it, and so do we.
        }
        if let Some(multiple) = map.get("multipleOf") {
            let is_one = matches!(multiple, Value::Number(n) if n.as_f64() == Some(1.0));
            if !is_one {
                return Err(unsupported(
                    &at("multipleOf"),
                    format!("keyword `multipleOf` ({multiple} != 1)"),
                ));
            }
        }
        Ok(())
    }

    // ---- string constraints --------------------------------------------

    fn build_string_constraint(
        &mut self,
        map: &serde_json::Map<String, Value>,
        path: &str,
    ) -> Result<Node, LowerError> {
        let mut lang = StringLang::any();
        if let Some(min_value) = map.get("minLength") {
            let min = json_u32(min_value).ok_or_else(|| {
                invalid(
                    &annotate(path, "minLength"),
                    "minLength must be a non-negative integer",
                )
            })?;
            for alt in &mut lang.alts {
                alt.min = alt.min.max(min);
            }
        }
        if let Some(max_value) = map.get("maxLength") {
            let max = json_u32(max_value).ok_or_else(|| {
                invalid(
                    &annotate(path, "maxLength"),
                    "maxLength must be a non-negative integer",
                )
            })?;
            for alt in &mut lang.alts {
                alt.max = Some(match alt.max {
                    Some(existing) => existing.min(max),
                    None => max,
                });
            }
        }
        if lang.alts.iter().all(|a| a.max.is_some_and(|m| a.min > m)) {
            lang.alts.clear();
        }
        if let Some(pattern_value) = map.get("pattern") {
            let Some(pattern) = pattern_value.as_str() else {
                return Err(invalid(
                    &annotate(path, "pattern"),
                    "pattern must be a string",
                ));
            };
            let dfa = pattern_search_dfa(pattern).map_err(|error| {
                let construct = match &error {
                    super::regex::RegexError::Unsupported(what) => format!("pattern: {what}"),
                    super::regex::RegexError::TooLarge(_) => {
                        "pattern: automaton over the state cap".to_string()
                    }
                    super::regex::RegexError::Syntax(_) => "pattern: does not parse".to_string(),
                };
                unsupported(&annotate(path, "pattern"), construct)
            })?;
            let direct = super::regex::direct_pattern(pattern)
                .ok()
                .flatten()
                .map(std::sync::Arc::new);
            let pattern_lang = StringLang {
                alts: vec![StringAlt {
                    dfa,
                    min: 0,
                    max: None,
                    direct,
                }],
            };
            lang = lang
                .intersect(&pattern_lang)
                .map_err(|_| limit(&annotate(path, "pattern"), "string DFA", "union limit"))?;
        }
        if let Some(format_value) = map.get("format") {
            let Some(format) = format_value.as_str() else {
                return Err(invalid(
                    &annotate(path, "format"),
                    "format must be a string",
                ));
            };
            match format_lang(format) {
                Ok(Some(format_lang)) => {
                    lang = lang.intersect(&format_lang).map_err(|_| {
                        limit(&annotate(path, "format"), "string DFA", "union limit")
                    })?;
                }
                Ok(None) => {}
                Err(name) => return Err(unsupported(&annotate(path, "format"), name)),
            }
        }
        if lang.alts.len() == 1 && lang.alts[0].is_universe() {
            return Ok(Node::any());
        }
        let mut node = Node::unconstrained();
        node.string = if lang.is_empty() {
            None
        } else {
            Some(Arc::new(lang))
        };
        Ok(node)
    }

    fn build_number_constraint(
        &mut self,
        map: &serde_json::Map<String, Value>,
        path: &str,
    ) -> Result<Node, LowerError> {
        let mut spec = NumberSpec::default();
        let mut minimum: Option<Bound> = None;
        let mut maximum: Option<Bound> = None;
        if let Some(min_value) = map.get("minimum") {
            let decimal = number_decimal(min_value)
                .ok_or_else(|| invalid(&annotate(path, "minimum"), "minimum must be a number"))?;
            minimum = Some(Bound {
                value: decimal,
                strict: false,
            });
        }
        if let Some(max_value) = map.get("maximum") {
            let decimal = number_decimal(max_value)
                .ok_or_else(|| invalid(&annotate(path, "maximum"), "maximum must be a number"))?;
            maximum = Some(Bound {
                value: decimal,
                strict: false,
            });
        }
        if self.dialect.boolean_exclusive() {
            if let Some(ex) = map.get("exclusiveMinimum") {
                let flag = ex.as_bool().ok_or_else(|| {
                    invalid(
                        &annotate(path, "exclusiveMinimum"),
                        "draft-04 exclusiveMinimum must be a boolean",
                    )
                })?;
                if flag {
                    if let Some(bound) = &mut minimum {
                        bound.strict = true;
                    }
                }
            }
            if let Some(ex) = map.get("exclusiveMaximum") {
                let flag = ex.as_bool().ok_or_else(|| {
                    invalid(
                        &annotate(path, "exclusiveMaximum"),
                        "draft-04 exclusiveMaximum must be a boolean",
                    )
                })?;
                if flag {
                    if let Some(bound) = &mut maximum {
                        bound.strict = true;
                    }
                }
            }
        } else {
            if let Some(ex) = map.get("exclusiveMinimum") {
                let decimal = number_decimal(ex).ok_or_else(|| {
                    invalid(
                        &annotate(path, "exclusiveMinimum"),
                        "exclusiveMinimum must be a number",
                    )
                })?;
                let bound = Bound {
                    value: decimal,
                    strict: true,
                };
                minimum = Some(match minimum {
                    Some(existing) => tighter_lower(existing, bound),
                    None => bound,
                });
            }
            if let Some(ex) = map.get("exclusiveMaximum") {
                let decimal = number_decimal(ex).ok_or_else(|| {
                    invalid(
                        &annotate(path, "exclusiveMaximum"),
                        "exclusiveMaximum must be a number",
                    )
                })?;
                let bound = Bound {
                    value: decimal,
                    strict: true,
                };
                maximum = Some(match maximum {
                    Some(existing) => tighter_upper(existing, bound),
                    None => bound,
                });
            }
        }
        spec.lo = minimum;
        spec.hi = maximum;
        if let Some(type_value) = map.get("type") {
            let types: Vec<String> = match type_value {
                Value::String(text) => vec![text.clone()],
                Value::Array(items) => items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect(),
                _ => Vec::new(),
            };
            if type_requires_integer(&types) {
                spec.integer = true;
                if self.dialect == Dialect::Draft4 {
                    spec.lexical_integer = true;
                }
            }
        }
        if let Some(multiple) = map.get("multipleOf") {
            let is_one = matches!(multiple, Value::Number(n) if n.as_f64() == Some(1.0));
            if is_one {
                spec.integer = true;
            }
        }
        let dfa = number_dfa_shared(&spec).map_err(|_| {
            limit(
                &annotate(path, "minimum"),
                "numeric bounds",
                "number automaton exceeds its state budget",
            )
        })?;
        let mut node = Node::unconstrained();
        node.number = if dfa.is_empty() { None } else { Some(dfa) };
        Ok(node)
    }

    // ---- object constraints ---------------------------------------------

    fn build_object_constraint(
        &mut self,
        map: &serde_json::Map<String, Value>,
        path: &str,
    ) -> Result<Node, LowerError> {
        if !self.dialect.at_least_2019() {
            if let Some(deps) = map.get("dependencies") {
                let Some(obj) = deps.as_object() else {
                    return Err(invalid(
                        &annotate(path, "dependencies"),
                        "dependencies must be an object",
                    ));
                };
                for (key, value) in obj {
                    if !value.is_array() {
                        return Err(unsupported(
                            &annotate(path, &format!("dependencies/{key}")),
                            "keyword `dependencies` (schema form)",
                        ));
                    }
                }
            }
        }
        if self.dialect.at_least_2019() {
            if let Some(deps) = map.get("dependentSchemas") {
                if !deps.as_object().is_some_and(|o| o.is_empty()) {
                    return Err(unsupported(
                        &annotate(path, "dependentSchemas"),
                        "keyword `dependentSchemas`",
                    ));
                }
            }
        }
        let mut lang = ObjLang::any();
        if let Some(props_value) = map.get("properties") {
            let Some(props) = props_value.as_object() else {
                return Err(invalid(
                    &annotate(path, "properties"),
                    "properties must be an object",
                ));
            };
            lang.props.clear();
            for (name, schema) in props {
                let value_node = self.build(
                    schema,
                    &annotate(path, &format!("properties/{}", escape_pointer_token(name))),
                )?;
                lang.props.push((name.clone(), value_node));
            }
        }
        if let Some(patterns_value) = map.get("patternProperties") {
            let Some(patterns) = patterns_value.as_object() else {
                return Err(invalid(
                    &annotate(path, "patternProperties"),
                    "patternProperties must be an object",
                ));
            };
            for (pattern, schema) in patterns {
                let dfa = pattern_search_dfa(pattern).map_err(|error| {
                    unsupported(
                        &annotate(
                            path,
                            &format!("patternProperties/{}", escape_pointer_token(pattern)),
                        ),
                        format!("patternProperties regex: {error}"),
                    )
                })?;
                let value_node = self.build(
                    schema,
                    &annotate(
                        path,
                        &format!("patternProperties/{}", escape_pointer_token(pattern)),
                    ),
                )?;
                lang.patterns.push((dfa, value_node));
            }
        }
        if let Some(additional) = map.get("additionalProperties") {
            lang.additional = match additional {
                Value::Bool(true) => Some(Node::any()),
                Value::Bool(false) => None,
                Value::Object(_) => {
                    Some(self.build(additional, &annotate(path, "additionalProperties"))?)
                }
                _ => {
                    return Err(invalid(
                        &annotate(path, "additionalProperties"),
                        "additionalProperties must be a boolean or schema",
                    ))
                }
            };
        }
        if let Some(required_value) = map.get("required") {
            let Some(items) = required_value.as_array() else {
                return Err(invalid(
                    &annotate(path, "required"),
                    "required must be an array",
                ));
            };
            for item in items {
                let Some(name) = item.as_str() else {
                    return Err(invalid(
                        &annotate(path, "required"),
                        "required entries must be strings",
                    ));
                };
                lang.required.insert(name.to_string());
            }
        }
        if let Some(names_value) = map.get("propertyNames").filter(|_| {
            matches!(
                self.dialect,
                Dialect::Draft6 | Dialect::Draft7 | Dialect::Draft2019 | Dialect::Draft2020
            )
        }) {
            let names_node = self.build(names_value, &annotate(path, "propertyNames"))?;
            let dfa = match &names_node.string {
                Some(string_lang) => string_lang_to_key_dfa(string_lang)
                    .map_err(|e| unsupported(&annotate(path, "propertyNames"), e))?,
                None => Dfa::empty(),
            };
            lang.key_filter = Some(Arc::new(dfa));
        }
        if let Some(min_value) = map.get("minProperties") {
            lang.min_props = json_u32(min_value).ok_or_else(|| {
                invalid(
                    &annotate(path, "minProperties"),
                    "minProperties must be a non-negative integer",
                )
            })?;
        }
        if let Some(max_value) = map.get("maxProperties") {
            lang.max_props = Some(json_u32(max_value).ok_or_else(|| {
                invalid(
                    &annotate(path, "maxProperties"),
                    "maxProperties must be a non-negative integer",
                )
            })?);
        }
        if self.dialect.at_least_2019() {
            if let Some(dep_value) = map.get("dependentRequired") {
                read_dependent_required(dep_value, &mut lang, path, "dependentRequired")?;
            }
        } else if let Some(deps) = map.get("dependencies").and_then(Value::as_object) {
            for (key, value) in deps {
                if let Some(items) = value.as_array() {
                    let mut targets = Vec::new();
                    for item in items {
                        if let Some(name) = item.as_str() {
                            targets.push(name.to_string());
                        }
                    }
                    lang.dependent_required.push((key.clone(), targets));
                }
            }
        }
        if lang.is_any() {
            return Ok(Node::any());
        }
        if lang.is_empty() {
            let mut node = Node::unconstrained();
            node.object = None;
            return Ok(node);
        }
        let mut node = Node::unconstrained();
        node.object = Some(vec![lang]);
        Ok(node)
    }

    // ---- array constraints ----------------------------------------------

    fn build_array_constraint(
        &mut self,
        map: &serde_json::Map<String, Value>,
        path: &str,
    ) -> Result<Node, LowerError> {
        let mut lang = ArrLang::any();
        let is_2020 = self.dialect == Dialect::Draft2020;
        if let Some(unique) = map.get("uniqueItems") {
            if unique.as_bool().unwrap_or(false) {
                return Err(unsupported(
                    &annotate(path, "uniqueItems"),
                    "keyword `uniqueItems: true`",
                ));
            }
        }
        if self.dialect != Dialect::Draft4 && map.contains_key("contains") {
            return Err(unsupported(
                &annotate(path, "contains"),
                "keyword `contains`",
            ));
        }
        if is_2020 {
            if let Some(prefix) = map.get("prefixItems") {
                let Some(items) = prefix.as_array() else {
                    return Err(invalid(
                        &annotate(path, "prefixItems"),
                        "prefixItems must be an array",
                    ));
                };
                let mut prefix_nodes = Vec::new();
                for (index, schema) in items.iter().enumerate() {
                    prefix_nodes.push(
                        self.build(schema, &annotate(path, &format!("prefixItems/{index}")))?,
                    );
                }
                lang.prefix = prefix_nodes;
            }
            if let Some(items) = map.get("items") {
                lang.items = match items {
                    Value::Bool(true) => Some(Node::any()),
                    Value::Bool(false) => None,
                    Value::Object(_) => Some(self.build(items, &annotate(path, "items"))?),
                    _ => {
                        return Err(invalid(
                            &annotate(path, "items"),
                            "items must be a schema or boolean",
                        ))
                    }
                };
            }
        } else {
            if let Some(items) = map.get("items") {
                match items {
                    Value::Bool(true) => lang.items = Some(Node::any()),
                    Value::Bool(false) => lang.items = None,
                    Value::Array(tuple) => {
                        let mut prefix_nodes = Vec::new();
                        for (index, schema) in tuple.iter().enumerate() {
                            prefix_nodes.push(
                                self.build(schema, &annotate(path, &format!("items/{index}")))?,
                            );
                        }
                        lang.prefix = prefix_nodes;
                        lang.items = Some(Node::any());
                    }
                    Value::Object(_) => {
                        lang.items = Some(self.build(items, &annotate(path, "items"))?);
                    }
                    _ => {
                        return Err(invalid(
                            &annotate(path, "items"),
                            "items must be a schema, array, or boolean",
                        ))
                    }
                }
            }
            if let Some(additional) = map.get("additionalItems") {
                if map.get("items").is_some_and(Value::is_array) {
                    lang.items = match additional {
                        Value::Bool(true) => Some(Node::any()),
                        Value::Bool(false) => None,
                        Value::Object(_) => {
                            Some(self.build(additional, &annotate(path, "additionalItems"))?)
                        }
                        _ => {
                            return Err(invalid(
                                &annotate(path, "additionalItems"),
                                "additionalItems must be a boolean or schema",
                            ))
                        }
                    };
                }
            }
        }
        if let Some(min_value) = map.get("minItems") {
            lang.min_items = json_u32(min_value).ok_or_else(|| {
                invalid(
                    &annotate(path, "minItems"),
                    "minItems must be a non-negative integer",
                )
            })?;
        }
        if let Some(max_value) = map.get("maxItems") {
            lang.max_items = Some(json_u32(max_value).ok_or_else(|| {
                invalid(
                    &annotate(path, "maxItems"),
                    "maxItems must be a non-negative integer",
                )
            })?);
        }
        if lang.is_any() {
            return Ok(Node::any());
        }
        if lang.is_empty() {
            let mut node = Node::unconstrained();
            node.array = None;
            return Ok(node);
        }
        let mut node = Node::unconstrained();
        node.array = Some(vec![lang]);
        Ok(node)
    }

    // ---- $ref resolution ------------------------------------------------

    fn resolve_ref(&mut self, reference: &str, path: &str) -> Result<Node, LowerError> {
        if !reference.starts_with('#') {
            return Err(unsupported(
                path,
                format!("$ref external reference {reference:?}"),
            ));
        }
        let pointer = self
            .reference_pointer(reference)
            .ok_or_else(|| unsupported(path, format!("$ref {reference:?} does not resolve")))?;
        if let Some(entry) = self.defs.get(&pointer) {
            return Ok(entry.node.clone());
        }
        if let Some(rule) = self.active.get(&pointer) {
            return Ok(Node::rule_ref(rule.clone()));
        }
        let target = self
            .pointer_value(&pointer)
            .cloned()
            .ok_or_else(|| unsupported(path, format!("$ref {reference:?} does not resolve")))?;
        let rule = self.grammar.fresh("def");
        self.active.insert(pointer.clone(), rule.clone());
        let node = self.build(&target, &format!("#{pointer}"))?;
        self.active.remove(&pointer);
        self.defs
            .insert(pointer.clone(), DefEntry { node: node.clone() });
        self.def_rules.push((rule, node.clone()));
        Ok(node)
    }

    fn reference_pointer(&self, reference: &str) -> Option<String> {
        let fragment = reference.strip_prefix('#').unwrap_or(reference);
        if fragment.is_empty() {
            return Some(String::new());
        }
        if fragment.starts_with('/') {
            let decoded = percent_decode(fragment)?;
            let segments = pointer_segments(&decoded)?;
            let mut current = self.root;
            for segment in &segments {
                current = match current {
                    Value::Object(map) => map.get(segment)?,
                    Value::Array(items) => items.get(segment.parse::<usize>().ok()?)?,
                    _ => return None,
                };
            }
            return Some(decoded);
        }
        let name = percent_decode(fragment)?;
        self.find_anchor(&name)
    }

    fn find_anchor(&self, name: &str) -> Option<String> {
        let legacy_ids = !self.dialect.at_least_2019();
        fn walk(value: &Value, pointer: &str, name: &str, legacy_ids: bool) -> Option<String> {
            match value {
                Value::Object(map) => {
                    if map.get("$anchor").and_then(Value::as_str) == Some(name) {
                        return Some(pointer.to_string());
                    }
                    if legacy_ids {
                        for id_key in ["id", "$id"] {
                            if let Some(id) = map.get(id_key).and_then(Value::as_str) {
                                if id == format!("#{name}") || id.ends_with(&format!("#{name}")) {
                                    return Some(pointer.to_string());
                                }
                            }
                        }
                    }
                    for (key, child) in map {
                        let child_pointer = format!("{pointer}/{}", escape_pointer_token(key));
                        if let Some(found) = walk(child, &child_pointer, name, legacy_ids) {
                            return Some(found);
                        }
                    }
                    None
                }
                Value::Array(items) => {
                    for (index, child) in items.iter().enumerate() {
                        let child_pointer = format!("{pointer}/{index}");
                        if let Some(found) = walk(child, &child_pointer, name, legacy_ids) {
                            return Some(found);
                        }
                    }
                    None
                }
                _ => None,
            }
        }
        walk(self.root, "", name, legacy_ids)
    }

    fn pointer_value(&self, pointer: &str) -> Option<&Value> {
        if pointer.is_empty() {
            return Some(self.root);
        }
        let segments = pointer_segments(pointer)?;
        let mut current = self.root;
        for segment in segments {
            current = match current {
                Value::Object(map) => map.get(&segment)?,
                Value::Array(items) => items.get(segment.parse::<usize>().ok()?)?,
                _ => return None,
            };
        }
        Some(current)
    }

    // ---- node → expression ----------------------------------------------

    fn ws_ref(&self) -> Expr {
        Expr::Ref(self.ws_rule.clone())
    }

    fn jchar_ref(&mut self) -> Expr {
        super::regex::json_char_ref(&mut self.grammar)
    }

    /// The shared rule for the unconstrained JSON value (`any`):
    /// object/array payloads of the unconstrained languages refer back
    /// to it, so the grammar is recursive where the node tree is not.
    fn any_value_ref(&mut self) -> Expr {
        if let Some(name) = &self.any_rule {
            return Expr::Ref(name.clone());
        }
        let name = self.grammar.fresh("any");
        self.any_rule = Some(name.clone());
        let expr = self
            .emit_node_inner(&Node::any(), "#")
            .unwrap_or_else(|_| Expr::never());
        self.grammar.define(&name, expr);
        Expr::Ref(name)
    }

    fn emit_node(&mut self, node: &Node, path: &str) -> Result<Expr, LowerError> {
        if self.grammar.rule_count() > MAX_GRAMMAR_RULES {
            return Err(limit(
                path,
                "grammar size",
                format!("more than {MAX_GRAMMAR_RULES} grammar rules"),
            ));
        }
        if node.is_any_object_value() {
            return Ok(self.any_value_ref());
        }
        self.emit_node_inner(node, path)
    }

    fn emit_node_inner(&mut self, node: &Node, path: &str) -> Result<Expr, LowerError> {
        if !node.refs.is_empty() {
            if node.is_bare_ref() && node.refs.len() == 1 {
                return Ok(Expr::Ref(node.refs[0].clone()));
            }
            return Err(unsupported(path, "union of recursive $ref with a schema"));
        }
        let mut parts: Vec<Expr> = Vec::new();
        if node.null {
            parts.push(Expr::lit("null"));
        }
        if node.true_ {
            parts.push(Expr::lit("true"));
        }
        if node.false_ {
            parts.push(Expr::lit("false"));
        }
        if let Some(number) = number_language(node) {
            let expr = if let Some((_, cached)) = self
                .number_expr_cache
                .iter()
                .find(|(dfa, _)| Arc::ptr_eq(dfa, &number))
            {
                cached.clone()
            } else {
                let emitted =
                    dfa_to_expr(&number, &mut self.grammar, "n").unwrap_or_else(Expr::never);
                self.number_expr_cache.push((number, emitted.clone()));
                emitted
            };
            parts.push(expr);
        }
        if let Some(string_lang) = node.string.clone() {
            for alt in &string_lang.alts {
                if alt.is_empty() {
                    continue;
                }
                parts.push(self.string_alt_expr(alt)?);
            }
        }
        if let Some(arrays) = node.array.clone() {
            for lang in &arrays {
                if lang.is_empty() {
                    continue;
                }
                parts.push(self.arr_expr(lang, path)?);
            }
        }
        if let Some(objects) = node.object.clone() {
            for lang in &objects {
                if lang.is_empty() {
                    continue;
                }
                parts.push(self.obj_expr(lang, path)?);
            }
        }
        if parts.is_empty() {
            return Ok(Expr::never());
        }
        let expr = Expr::alt(parts);
        Ok(self.grammar.intern("v", expr))
    }

    fn string_alt_expr(&mut self, alt: &StringAlt) -> Result<Expr, LowerError> {
        if let Some((_, _, _, cached)) = self.string_expr_cache.iter().find(|(dfa, min, max, _)| {
            Arc::ptr_eq(dfa, &alt.dfa) && *min == alt.min && *max == alt.max
        }) {
            return Ok(cached.clone());
        }
        let expr = self.string_alt_expr_inner(alt)?;
        self.string_expr_cache
            .push((alt.dfa.clone(), alt.min, alt.max, expr.clone()));
        Ok(expr)
    }

    fn string_alt_expr_inner(&mut self, alt: &StringAlt) -> Result<Expr, LowerError> {
        let quote = Expr::Class(vec![(0x22, 0x22)]);
        let length_constrained = alt.min > 0 || alt.max.is_some();
        if dfa_is_universe(&alt.dfa) {
            let jchar = self.jchar_ref();
            let rep = Expr::Rep {
                inner: Box::new(jchar),
                min: alt.min,
                max: alt.max,
            };
            return Ok(self
                .grammar
                .intern("str", Expr::seq(vec![quote.clone(), rep, quote])));
        }
        if let Some(direct) = &alt.direct {
            if let Some(content) = super::regex::direct_search_expr(direct, &mut self.grammar) {
                let string_body = Expr::seq(vec![quote.clone(), content, quote.clone()]);
                if !length_constrained {
                    return Ok(self.grammar.intern("str", string_body));
                }
                let jchar = self.jchar_ref();
                let length_check = Expr::Pred {
                    positive: true,
                    inner: Box::new(Expr::seq(vec![
                        quote.clone(),
                        Expr::Rep {
                            inner: Box::new(jchar),
                            min: alt.min,
                            max: alt.max,
                        },
                        quote,
                    ])),
                };
                let combined = Expr::seq(vec![length_check, string_body]);
                return Ok(self.grammar.intern("sr", combined));
            }
        }
        if !length_constrained {
            let content = json_string_content_expr(&alt.dfa, &mut self.grammar, "sc");
            let string_body = Expr::seq(vec![quote.clone(), content, quote.clone()]);
            return Ok(self.grammar.intern("str", string_body));
        }
        // Length bounds with a pattern: for small bounds fold the length
        // counter into the automaton (a deterministic product, no
        // lookahead — the mask session keeps its fast paths); for large
        // bounds assert the decoded length with a lookahead over
        // decoded characters, then match the pattern.
        let bound_small = match alt.max {
            Some(max) => max <= 64,
            None => alt.min <= 64,
        };
        if bound_small {
            let length = length_dfa(alt.min, alt.max);
            if let Ok(product) = alt.dfa.intersect(&length, MAX_DFA_STATES) {
                if !product.is_empty() && product.states.len() <= 256 {
                    let content = json_string_content_expr(&product, &mut self.grammar, "sc");
                    let string_body = Expr::seq(vec![quote.clone(), content, quote.clone()]);
                    return Ok(self.grammar.intern("str", string_body));
                }
            }
        }
        let content = json_string_content_expr(&alt.dfa, &mut self.grammar, "sc");
        let string_body = Expr::seq(vec![quote.clone(), content, quote.clone()]);
        let jchar = self.jchar_ref();
        let length_check = Expr::Pred {
            positive: true,
            inner: Box::new(Expr::seq(vec![
                quote.clone(),
                Expr::Rep {
                    inner: Box::new(jchar),
                    min: alt.min,
                    max: alt.max,
                },
                quote,
            ])),
        };
        let combined = Expr::seq(vec![length_check, string_body]);
        Ok(self.grammar.intern("sr", combined))
    }

    fn arr_expr(&mut self, lang: &ArrLang, path: &str) -> Result<Expr, LowerError> {
        if lang.is_empty() {
            return Ok(Expr::never());
        }
        let ws = self.ws_ref();
        let sep = Expr::seq(vec![self.ws_ref(), Expr::lit(","), self.ws_ref()]);
        // The effective maximum position count.
        let max_positions: Option<u64> = match (lang.max_items, &lang.items) {
            (Some(m), _) => Some(m as u64),
            (None, None) => Some(lang.prefix.len() as u64),
            (None, Some(_)) => None,
        };
        let min_items = lang.min_items as u64;
        if let Some(m) = max_positions {
            if min_items > m {
                return Ok(Expr::never());
            }
        }
        // The prefix chain: positions 0..prefix.len() with non-empty
        // schemas, limited by the max position count.
        let mut chain_nodes: Vec<Node> = Vec::new();
        for (index, node) in lang.prefix.iter().enumerate() {
            if max_positions.is_some_and(|m| index as u64 >= m) {
                break;
            }
            if node.is_empty() {
                break;
            }
            chain_nodes.push(node.clone());
        }
        let chain_len = chain_nodes.len();
        let tail_node: Option<Node> = match &lang.items {
            Some(node) if !node.is_empty() => Some(node.clone()),
            _ => None,
        };
        if tail_node.is_none() && min_items > chain_len as u64 {
            return Ok(Expr::never());
        }
        let mut prefix_exprs: Vec<Expr> = Vec::with_capacity(chain_len);
        for node in &chain_nodes {
            prefix_exprs.push(self.emit_node(node, path)?);
        }
        // Tail: elements at positions chain_len.. with one schema.
        let tail_min = min_items.saturating_sub(chain_len as u64) as u32;
        let max_tail: Option<u64> = max_positions.map(|m| m.saturating_sub(chain_len as u64));
        // `tail_from_first`: a non-empty run of tail elements starting
        // with the first tail element (no leading separator).
        let tail_from_first: Option<Expr> = match (&tail_node, max_tail) {
            (Some(node), max) => {
                if max == Some(0) {
                    None
                } else {
                    let tail_expr = self.emit_node(node, path)?;
                    let sep_tail = Expr::seq(vec![sep.clone(), tail_expr.clone()]);
                    let extra_min = tail_min.saturating_sub(1);
                    let extra_max: Option<u32> = max.map(|m| m.saturating_sub(1) as u32);
                    let mut parts = vec![tail_expr];
                    match extra_max {
                        Some(em) => {
                            if em > 0 {
                                parts.push(Expr::Rep {
                                    inner: Box::new(sep_tail),
                                    min: extra_min,
                                    max: Some(em),
                                });
                            }
                        }
                        None => parts.push(Expr::Rep {
                            inner: Box::new(sep_tail),
                            min: extra_min,
                            max: None,
                        }),
                    }
                    Some(Expr::seq(parts))
                }
            }
            _ => None,
        };
        let body = if chain_len == 0 {
            match tail_from_first {
                Some(tail) => {
                    if tail_min == 0 {
                        Expr::optional(tail)
                    } else {
                        tail
                    }
                }
                None => Expr::Empty,
            }
        } else {
            let mut cont_after: Vec<Expr> = vec![Expr::Empty; chain_len];
            // Continuation after the last chain element: the tail.
            cont_after[chain_len - 1] = match tail_from_first {
                Some(tail) => {
                    let piece = Expr::seq(vec![sep.clone(), tail]);
                    if tail_min == 0 {
                        Expr::optional(piece)
                    } else {
                        piece
                    }
                }
                None => Expr::Empty,
            };
            for i in (1..chain_len).rev() {
                let required_i = (i as u64) < min_items;
                let mut parts = vec![sep.clone(), prefix_exprs[i].clone()];
                if cont_after[i] != Expr::Empty {
                    parts.push(cont_after[i].clone());
                }
                let piece = Expr::seq(parts);
                cont_after[i - 1] = if required_i {
                    piece
                } else {
                    Expr::optional(piece)
                };
            }
            let mut inner_parts = vec![prefix_exprs[0].clone()];
            if cont_after[0] != Expr::Empty {
                inner_parts.push(cont_after[0].clone());
            }
            let inner = Expr::seq(inner_parts);
            if min_items == 0 {
                Expr::optional(inner)
            } else {
                inner
            }
        };
        let open = Expr::Class(vec![(0x5B, 0x5B)]);
        let close = Expr::Class(vec![(0x5D, 0x5D)]);
        let full = Expr::seq(vec![open, ws.clone(), body, ws, close]);
        Ok(self.grammar.intern("arr", full))
    }

    // ---- object emission -------------------------------------------------

    fn obj_expr(&mut self, lang: &ObjLang, path: &str) -> Result<Expr, LowerError> {
        let lang = lang.clone();
        let quote = Expr::Class(vec![(0x22, 0x22)]);
        let mut tracked: Vec<String> = Vec::new();
        let push_unique = |tracked: &mut Vec<String>, name: &str| {
            if !tracked.iter().any(|n| n == name) {
                tracked.push(name.to_string());
            }
        };
        for name in &lang.required {
            push_unique(&mut tracked, name);
        }
        for (trigger, targets) in &lang.dependent_required {
            push_unique(&mut tracked, trigger);
            for target in targets {
                push_unique(&mut tracked, target);
            }
        }
        if tracked.len() > MAX_TRACKED_KEYS {
            return Err(limit(
                path,
                "object with many required/dependent property names",
                format!(
                    "{} tracked property names exceed the {}-name state budget",
                    tracked.len(),
                    MAX_TRACKED_KEYS
                ),
            ));
        }
        // Named keys: declared properties ∪ tracked names.
        let mut named: Vec<String> = Vec::new();
        for (name, _) in &lang.props {
            if !named.contains(name) {
                named.push(name.clone());
            }
        }
        for name in &tracked {
            if !named.contains(name) {
                named.push(name.clone());
            }
        }
        let bit_of = |name: &str| -> Option<u32> {
            tracked.iter().position(|n| n == name).map(|i| i as u32)
        };
        struct Entry {
            expr: Expr,
            bit: Option<u32>,
        }
        let mut entries: Vec<Entry> = Vec::new();
        for name in &named {
            let value = lang.key_value(name).map_err(|e| unsupported(path, e))?;
            let expr = match value {
                Some(node) if !node.is_empty() => {
                    let value_expr = self.emit_node(&node, path)?;
                    let mut key_parts = vec![quote.clone()];
                    for ch in name.chars() {
                        key_parts.push(encode_class_shared(
                            &[(ch as u32, ch as u32)],
                            &mut self.grammar,
                        ));
                    }
                    key_parts.push(quote.clone());
                    key_parts.push(self.ws_ref());
                    key_parts.push(Expr::lit(":"));
                    key_parts.push(self.ws_ref());
                    key_parts.push(value_expr);
                    self.grammar.intern("en", Expr::seq(key_parts))
                }
                _ => Expr::never(),
            };
            entries.push(Entry {
                expr,
                bit: bit_of(name),
            });
        }
        let other_entry = if lang.patterns.is_empty() && lang.key_filter.is_none() {
            self.emit_plain_other_entry(&named, &lang, path)?
        } else {
            let classifier = self.build_key_classifier(&lang, &named, path)?;
            self.emit_other_entry(&classifier, &lang, path)?
        };
        if other_entry != Expr::never() {
            entries.push(Entry {
                expr: self.grammar.intern("eo", other_entry),
                bit: None,
            });
        }
        // An object without dependent requirements or property-count
        // bounds is order-free: one entry repetition instead of a
        // recursive state machine. A recursive per-entry body costs one
        // parser call frame per key, so a 160-property schema would
        // exceed the parser's call-depth limit; the repetition keeps the
        // depth independent of the key count. Required property names
        // become positive lookaheads (one two-state scanner per name)
        // instead of a 2^N seen-bits state machine.
        if lang.dependent_required.is_empty() && lang.min_props == 0 && lang.max_props.is_none() {
            let entry_exprs: Vec<Expr> = entries
                .iter()
                .filter(|entry| entry.expr != Expr::never())
                .map(|entry| entry.expr.clone())
                .collect();
            let open = Expr::Class(vec![(0x7B, 0x7B)]);
            let ws = self.ws_ref();
            let close = Expr::lit("}");
            let menu = if entry_exprs.is_empty() {
                None
            } else {
                Some(self.grammar.intern("em", Expr::alt(entry_exprs)))
            };
            let base = if let Some(menu) = &menu {
                let tail = Expr::Rep {
                    inner: Box::new(Expr::seq(vec![
                        ws.clone(),
                        Expr::lit(","),
                        ws.clone(),
                        menu.clone(),
                    ])),
                    min: 0,
                    max: None,
                };
                let nonempty = Expr::seq(vec![menu.clone(), tail, ws.clone(), close.clone()]);
                let body = Expr::alt(vec![close, nonempty]);
                Expr::seq(vec![open, ws, body])
            } else {
                Expr::seq(vec![open, ws, close])
            };
            let full = if lang.required.is_empty() {
                base
            } else {
                let Some(menu) = menu else {
                    // No entry can be admitted, so a required member can
                    // never be present: the object language is empty.
                    return Ok(self.grammar.intern("obj", Expr::never()));
                };
                let mut parts = Vec::new();
                for name in &lang.required {
                    let entry_expr = named
                        .iter()
                        .position(|n| n == name)
                        .and_then(|index| entries.get(index))
                        .map(|entry| entry.expr.clone())
                        .unwrap_or_else(Expr::never);
                    parts.push(self.required_presence_lookahead(entry_expr, &menu, path)?);
                }
                parts.push(base);
                Expr::seq(parts)
            };
            return Ok(self.grammar.intern("obj", full));
        }
        let required_mask: u32 = lang
            .required
            .iter()
            .filter_map(|n| bit_of(n))
            .fold(0u32, |acc, b| acc | (1 << b));
        let deps: Vec<(u32, u32)> = lang
            .dependent_required
            .iter()
            .filter_map(|(trigger, targets)| {
                let t = bit_of(trigger)?;
                let mut mask = 0u32;
                for target in targets {
                    if let Some(b) = bit_of(target) {
                        mask |= 1 << b;
                    }
                }
                Some((t, mask))
            })
            .collect();
        let count_cap: u32 = match lang.max_props {
            Some(max) => max,
            None => lang.min_props,
        };
        let count_saturates = lang.max_props.is_none();
        let accept_state = |seen: u32, count: u32| -> bool {
            if seen & required_mask != required_mask {
                return false;
            }
            for &(trigger, mask) in &deps {
                if seen & (1 << trigger) != 0 && (seen & mask) != mask {
                    return false;
                }
            }
            if count < lang.min_props {
                return false;
            }
            if let Some(max) = lang.max_props {
                if count > max {
                    return false;
                }
            }
            true
        };
        let mut state_index: HashMap<(u32, u32), usize> = HashMap::new();
        let mut states: Vec<(u32, u32)> = Vec::new();
        let mut queue: VecDeque<usize> = VecDeque::new();
        state_index.insert((0, 0), 0);
        states.push((0, 0));
        queue.push_back(0usize);
        let mut transitions: Vec<Vec<Option<usize>>> = Vec::new();
        while let Some(id) = queue.pop_front() {
            if self.grammar.rule_count() > MAX_GRAMMAR_RULES {
                return Err(limit(
                    path,
                    "grammar size",
                    format!("more than {MAX_GRAMMAR_RULES} grammar rules"),
                ));
            }
            let (seen, count) = states[id];
            let mut row: Vec<Option<usize>> = Vec::with_capacity(entries.len());
            for entry in &entries {
                if entry.expr == Expr::never() {
                    row.push(None);
                    continue;
                }
                if !count_saturates && count >= count_cap {
                    row.push(None);
                    continue;
                }
                let new_seen = seen | entry.bit.map(|b| 1u32 << b).unwrap_or(0);
                let new_count = if count_saturates {
                    (count + 1).min(count_cap)
                } else {
                    count + 1
                };
                let key = (new_seen, new_count);
                let target = match state_index.get(&key) {
                    Some(&t) => t,
                    None => {
                        if states.len() >= OBJECT_RULE_BUDGET {
                            return Err(limit(
                                path,
                                "object state machine",
                                format!(
                                    "more than {OBJECT_RULE_BUDGET} object body states ({} tracked names)",
                                    tracked.len()
                                ),
                            ));
                        }
                        let t = states.len();
                        state_index.insert(key, t);
                        states.push(key);
                        queue.push_back(t);
                        t
                    }
                };
                row.push(Some(target));
            }
            if transitions.len() <= id {
                transitions.resize(id + 1, Vec::new());
            }
            transitions[id] = row;
        }
        let mut names: Vec<(String, String)> = Vec::with_capacity(states.len());
        for _ in 0..states.len() {
            names.push((self.grammar.fresh("ob"), self.grammar.fresh("oc")));
        }
        for (id, &(seen, count)) in states.iter().enumerate() {
            if self.grammar.rule_count() > MAX_GRAMMAR_RULES {
                return Err(limit(
                    path,
                    "grammar size",
                    format!("more than {MAX_GRAMMAR_RULES} grammar rules"),
                ));
            }
            let accepting = accept_state(seen, count);
            let mut begin_branches: Vec<Expr> = Vec::new();
            if accepting {
                begin_branches.push(Expr::lit("}"));
            }
            for (e_index, entry) in entries.iter().enumerate() {
                if entry.expr == Expr::never() {
                    continue;
                }
                let Some(target) = transitions[id][e_index] else {
                    continue;
                };
                begin_branches.push(Expr::seq(vec![
                    entry.expr.clone(),
                    Expr::Ref(names[target].1.clone()),
                ]));
            }
            let begin_body = Expr::seq(vec![self.ws_ref(), Expr::alt(begin_branches)]);
            self.grammar.define(&names[id].0, begin_body);
            let mut cont_branches: Vec<Expr> = Vec::new();
            if accepting {
                cont_branches.push(Expr::lit("}"));
            }
            cont_branches.push(Expr::seq(vec![
                Expr::lit(","),
                Expr::Ref(names[id].0.clone()),
            ]));
            let cont_body = Expr::seq(vec![self.ws_ref(), Expr::alt(cont_branches)]);
            self.grammar.define(&names[id].1, cont_body);
        }
        let open = Expr::Class(vec![(0x7B, 0x7B)]);
        let full = Expr::seq(vec![open, Expr::Ref(names[0].0.clone())]);
        Ok(self.grammar.intern("obj", full))
    }

    /// The JSON-text spellings of one exact decoded key name (opening and
    /// closing quotes included), with each character's spelling rule
    /// shared across every key in the grammar.
    fn key_string_ref(&mut self, name: &str) -> Expr {
        let quote = Expr::Class(vec![(0x22, 0x22)]);
        let mut parts = vec![quote.clone()];
        for ch in name.chars() {
            parts.push(encode_class_shared(
                &[(ch as u32, ch as u32)],
                &mut self.grammar,
            ));
        }
        parts.push(quote);
        self.grammar.intern("kw", Expr::seq(parts))
    }

    /// A chunked disjunction of rule references (keeps every rule's
    /// top-level branch count small for the PARG alternatives lint).
    fn disjunction_ref(&mut self, mut parts: Vec<Expr>) -> Expr {
        if parts.len() == 1 {
            return parts.pop().expect("one branch");
        }
        if parts.is_empty() {
            return Expr::never();
        }
        if parts.len() <= 8 {
            return self.grammar.intern("oj", Expr::alt(parts));
        }
        let right = parts.split_off(parts.len() / 2);
        let left = self.disjunction_ref(parts);
        let right = self.disjunction_ref(right);
        self.grammar.intern("oj", Expr::alt(vec![left, right]))
    }

    /// The additional-properties entry for an object with neither
    /// patternProperties nor propertyNames: any JSON key spelling not
    /// equal to a declared property name, mapped to `additional`. Named
    /// keys are excluded by a negative lookahead over the exact key
    /// spellings (a per-key-char classifier trie would make a 160-key
    /// object tens of thousands of atoms).
    fn emit_plain_other_entry(
        &mut self,
        named: &[String],
        lang: &ObjLang,
        path: &str,
    ) -> Result<Expr, LowerError> {
        let Some(payload) = lang.additional.clone() else {
            return Ok(Expr::never());
        };
        if payload.is_empty() {
            return Ok(Expr::never());
        }
        let value_expr = self.emit_node(&payload, path)?;
        let quote = Expr::Class(vec![(0x22, 0x22)]);
        let jc = self.jchar_ref();
        let ws = self.ws_ref();
        let member = Expr::seq(vec![
            quote.clone(),
            Expr::Rep {
                inner: Box::new(jc),
                min: 0,
                max: None,
            },
            quote,
            ws.clone(),
            Expr::lit(":"),
            ws,
            value_expr,
        ]);
        if named.is_empty() {
            return Ok(member);
        }
        let mut keys = Vec::with_capacity(named.len());
        for name in named {
            keys.push(self.key_string_ref(name));
        }
        let named_disjunction = self.disjunction_ref(keys);
        Ok(Expr::seq(vec![
            Expr::Pred {
                positive: false,
                inner: Box::new(named_disjunction),
            },
            member,
        ]))
    }

    /// A positive lookahead asserting that the object at the current
    /// position has a top-level member matching the required key's own
    /// entry expression. Entries skipped while scanning use the base
    /// object's entry menu (`menu`), so every path the lookahead walks
    /// is also a valid base object entry: the lookahead never introduces
    /// a token the base mask would not allow (a generic JSON scanner
    /// here would leak arbitrary value/key bytes into the mask).
    fn required_presence_lookahead(
        &mut self,
        key_entry: Expr,
        menu: &Expr,
        path: &str,
    ) -> Result<Expr, LowerError> {
        if self.grammar.rule_count() > MAX_GRAMMAR_RULES {
            return Err(limit(
                path,
                "grammar size",
                format!("more than {MAX_GRAMMAR_RULES} grammar rules"),
            ));
        }
        let hk_ws = self.ws_ref();
        let hk_name = self.grammar.fresh("hk");
        let hk_body = Expr::seq(vec![
            hk_ws,
            Expr::alt(vec![
                key_entry,
                Expr::seq(vec![
                    menu.clone(),
                    self.ws_ref(),
                    Expr::lit(","),
                    self.ws_ref(),
                    Expr::Ref(hk_name.clone()),
                ]),
            ]),
        ]);
        self.grammar.define(&hk_name, hk_body);
        let open = Expr::Class(vec![(0x7B, 0x7B)]);
        let la_ws = self.ws_ref();
        Ok(Expr::Pred {
            positive: true,
            inner: Box::new(Expr::seq(vec![open, la_ws, Expr::Ref(hk_name)])),
        })
    }

    fn emit_other_entry(
        &mut self,
        classifier: &KeyClassifier,
        lang: &ObjLang,
        path: &str,
    ) -> Result<Expr, LowerError> {
        let quote = Expr::Class(vec![(0x22, 0x22)]);
        let n = classifier.states.len();
        let mut end_live = vec![false; n];
        for (i, state) in classifier.states.iter().enumerate() {
            if let KeyPayload::Other(node) = &state.payload {
                if !node.is_empty() {
                    end_live[i] = true;
                }
            }
        }
        let mut live = end_live.clone();
        loop {
            let mut changed = false;
            for i in 0..n {
                if live[i] {
                    continue;
                }
                if classifier.states[i].trans.iter().any(|&(_, _, t)| live[t]) {
                    live[i] = true;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        if !live[classifier.start] {
            return Ok(Expr::never());
        }
        let mut names: Vec<Option<String>> = vec![None; n];
        for i in 0..n {
            if live[i] {
                names[i] = Some(self.grammar.fresh("ko"));
            }
        }
        for i in 0..n {
            if !live[i] {
                continue;
            }
            if self.grammar.rule_count() > MAX_GRAMMAR_RULES {
                return Err(limit(
                    path,
                    "grammar size",
                    format!("more than {MAX_GRAMMAR_RULES} grammar rules"),
                ));
            }
            let state = &classifier.states[i];
            let mut branches: Vec<Expr> = Vec::new();
            let mut order: Vec<usize> = Vec::new();
            let mut grouped: HashMap<usize, Vec<Range>> = HashMap::new();
            for &(lo, hi, t) in &state.trans {
                if !live[t] {
                    continue;
                }
                grouped.entry(t).or_default().push((lo, hi));
                if !order.contains(&t) {
                    order.push(t);
                }
            }
            for t in order {
                let ranges = super::expr::normalize_ranges(&grouped[&t]);
                let enc = super::regex::transition_char_expr(&ranges, &mut self.grammar);
                let target = Expr::Ref(names[t].clone().expect("live state has a rule"));
                branches.push(Expr::seq(vec![enc, target]));
            }
            if end_live[i] {
                if let KeyPayload::Other(node) = &state.payload {
                    let value_expr = self.emit_node(node, path)?;
                    branches.push(Expr::seq(vec![
                        quote.clone(),
                        self.ws_ref(),
                        Expr::lit(":"),
                        self.ws_ref(),
                        value_expr,
                    ]));
                }
            }
            let body = Expr::alt(branches);
            let name = names[i].clone().expect("live state has a rule");
            self.grammar.define(&name, body);
        }
        let _ = lang;
        let start_rule = names[classifier.start].clone().expect("start is live");
        Ok(Expr::seq(vec![quote, Expr::Ref(start_rule)]))
    }

    fn build_key_classifier(
        &mut self,
        lang: &ObjLang,
        named: &[String],
        path: &str,
    ) -> Result<KeyClassifier, LowerError> {
        let names: Vec<&str> = named.iter().map(|n| n.as_str()).collect();
        let mut trie: Vec<HashMap<char, usize>> = vec![HashMap::new()];
        let mut trie_accept: Vec<Option<usize>> = vec![None];
        for (name_index, name) in names.iter().enumerate() {
            let mut state = 0usize;
            for ch in name.chars() {
                let next = if let Some(&existing) = trie[state].get(&ch) {
                    existing
                } else {
                    let id = trie.len();
                    trie.push(HashMap::new());
                    trie_accept.push(None);
                    trie[state].insert(ch, id);
                    id
                };
                state = next;
            }
            trie_accept[state] = Some(name_index);
        }
        const DEAD: u32 = u32::MAX;
        let trie_start: u32 = if names.is_empty() { DEAD } else { 0 };
        let pattern_dfas: Vec<Arc<Dfa>> = lang.patterns.iter().map(|(d, _)| d.clone()).collect();
        let filter = lang.key_filter.clone();
        let n_patterns = pattern_dfas.len();

        let mut boundaries: BTreeSet<u32> = BTreeSet::new();
        for state in pattern_dfas.iter().flat_map(|d| d.states.iter()) {
            for &(lo, hi, _) in &state.trans {
                boundaries.insert(lo);
                boundaries.insert(hi.saturating_add(1));
            }
        }
        if let Some(f) = &filter {
            for state in &f.states {
                for &(lo, hi, _) in &state.trans {
                    boundaries.insert(lo);
                    boundaries.insert(hi.saturating_add(1));
                }
            }
        }
        for name in &names {
            for ch in name.chars() {
                let c = ch as u32;
                boundaries.insert(c);
                boundaries.insert(c + 1);
            }
        }
        // The universe ends bracket the boundary set so the intervals
        // cover every character (a boundary set alone would omit the
        // ranges before the first and after the last boundary).
        let mut points: Vec<u32> = vec![0, 0x110000];
        points.extend(boundaries.into_iter().filter(|&b| b <= 0x10FFFF));
        points.sort_unstable();
        points.dedup();
        let mut intervals: Vec<(u32, u32)> = Vec::new();
        for pair in points.windows(2) {
            let lo = pair[0];
            let hi = pair[1] - 1;
            if lo > hi {
                continue;
            }
            for &(ulo, uhi) in &super::expr::UNIVERSE {
                let l = lo.max(ulo);
                let h = hi.min(uhi);
                if l <= h {
                    intervals.push((l, h));
                }
            }
        }
        type Key = (u32, Vec<u32>, u32);
        let start_key: Key = (
            trie_start,
            pattern_dfas.iter().map(|d| d.start as u32).collect(),
            filter.as_ref().map(|f| f.start as u32).unwrap_or(0),
        );
        let mut index: HashMap<Key, usize> = HashMap::new();
        let mut keys: Vec<Key> = vec![start_key.clone()];
        index.insert(start_key, 0);
        let mut states: Vec<KeyState> = vec![KeyState {
            trans: Vec::new(),
            payload: KeyPayload::Other(Node::never()),
        }];
        let mut queue: VecDeque<usize> = VecDeque::new();
        queue.push_back(0usize);
        while let Some(id) = queue.pop_front() {
            if self.grammar.rule_count() > MAX_GRAMMAR_RULES {
                return Err(limit(
                    path,
                    "grammar size",
                    format!("more than {MAX_GRAMMAR_RULES} grammar rules"),
                ));
            }
            let (trie_state, pat_states, filter_state) = keys[id].clone();
            states[id].payload = classify_key_state(
                trie_state,
                &pat_states,
                filter_state,
                &trie_accept,
                &pattern_dfas,
                filter.as_deref(),
                lang,
            )
            .map_err(|e| unsupported(path, e))?;
            let mut trans: Vec<(u32, u32, usize)> = Vec::new();
            for &(lo, hi) in &intervals {
                let c = lo;
                let ch = char::from_u32(c).unwrap_or('\u{fffd}');
                let next_trie: u32 = if trie_state == DEAD {
                    DEAD
                } else {
                    match trie[trie_state as usize].get(&ch) {
                        Some(&t) => t as u32,
                        None => DEAD,
                    }
                };
                let mut next_pats: Vec<u32> = Vec::with_capacity(n_patterns);
                let mut any_pattern_alive = next_trie != DEAD;
                for (p_index, dfa) in pattern_dfas.iter().enumerate() {
                    let ps = pat_states[p_index];
                    let next = if ps == DEAD {
                        DEAD
                    } else {
                        match dfa.states[ps as usize]
                            .trans
                            .iter()
                            .find(|&&(tlo, t_hi, _)| (tlo..=t_hi).contains(&c))
                        {
                            Some(&(_, _, t)) => t as u32,
                            None => DEAD,
                        }
                    };
                    if next != DEAD {
                        any_pattern_alive = true;
                    }
                    next_pats.push(next);
                }
                let next_filter = match &filter {
                    Some(f) => {
                        if filter_state == DEAD {
                            DEAD
                        } else {
                            match f.states[filter_state as usize]
                                .trans
                                .iter()
                                .find(|&&(tlo, t_hi, _)| (tlo..=t_hi).contains(&c))
                            {
                                Some(&(_, _, t)) => t as u32,
                                None => DEAD,
                            }
                        }
                    }
                    None => 0,
                };
                let other_ok = lang.additional.is_some();
                if !any_pattern_alive && !other_ok && (filter.is_none() || next_filter == DEAD) {
                    continue;
                }
                let next_key: Key = (next_trie, next_pats, next_filter);
                let target = match index.get(&next_key) {
                    Some(&t) => t,
                    None => {
                        if keys.len() >= KEY_CLASSIFIER_CAP {
                            return Err(limit(
                                path,
                                "object key classification",
                                format!(
                                    "the key-classifier product exceeds {KEY_CLASSIFIER_CAP} states"
                                ),
                            ));
                        }
                        let t = keys.len();
                        index.insert(next_key.clone(), t);
                        keys.push(next_key);
                        states.push(KeyState {
                            trans: Vec::new(),
                            payload: KeyPayload::Other(Node::never()),
                        });
                        queue.push_back(t);
                        t
                    }
                };
                match trans.last_mut() {
                    Some(last) if last.2 == target && last.1 + 1 == lo => last.1 = hi,
                    _ => trans.push((lo, hi, target)),
                }
            }
            states[id].trans = trans;
        }
        Ok(KeyClassifier { states, start: 0 })
    }
}

fn classify_key_state(
    trie_state: u32,
    pat_states: &[u32],
    filter_state: u32,
    trie_accept: &[Option<usize>],
    pattern_dfas: &[Arc<Dfa>],
    filter: Option<&Dfa>,
    lang: &ObjLang,
) -> Result<KeyPayload, String> {
    if let Some(f) = filter {
        if filter_state == u32::MAX || !f.states[filter_state as usize].accept {
            return Ok(KeyPayload::Other(Node::never()));
        }
    }
    if trie_state != u32::MAX {
        if let Some(name_index) = trie_accept[trie_state as usize] {
            let _ = name_index;
            return Ok(KeyPayload::Named);
        }
    }
    let mut parts: Vec<Node> = Vec::new();
    let mut matched = false;
    for (p_index, dfa) in pattern_dfas.iter().enumerate() {
        let ps = pat_states[p_index];
        if ps != u32::MAX && dfa.states[ps as usize].accept {
            parts.push(lang.patterns[p_index].1.clone());
            matched = true;
        }
    }
    if !matched {
        match &lang.additional {
            Some(node) => parts.push(node.clone()),
            None => return Ok(KeyPayload::Other(Node::never())),
        }
    }
    let mut iter = parts.into_iter();
    let Some(first) = iter.next() else {
        return Ok(KeyPayload::Other(Node::never()));
    };
    let mut acc = first;
    for part in iter {
        acc = acc.intersect(&part)?;
    }
    Ok(KeyPayload::Other(acc))
}

/// The key classifier over decoded key strings.
struct KeyClassifier {
    states: Vec<KeyState>,
    start: usize,
}

struct KeyState {
    trans: Vec<(u32, u32, usize)>,
    payload: KeyPayload,
}

enum KeyPayload {
    Named,
    Other(Node),
}

/// Whether a `type` list allows integers but not general numbers.
fn type_requires_integer(types: &[String]) -> bool {
    types.iter().any(|t| t == "integer") && !types.iter().any(|t| t == "number")
}

fn read_dependent_required(
    dep_value: &Value,
    lang: &mut ObjLang,
    path: &str,
    keyword: &str,
) -> Result<(), LowerError> {
    let Some(obj) = dep_value.as_object() else {
        return Err(invalid(
            &annotate(path, keyword),
            format!("{keyword} must be an object"),
        ));
    };
    for (key, value) in obj {
        let Some(items) = value.as_array() else {
            return Err(invalid(
                &annotate(path, keyword),
                format!("{keyword} values must be arrays"),
            ));
        };
        let mut targets = Vec::new();
        for item in items {
            let Some(name) = item.as_str() else {
                return Err(invalid(
                    &annotate(path, keyword),
                    format!("{keyword} entries must be strings"),
                ));
            };
            targets.push(name.to_string());
        }
        lang.dependent_required.push((key.clone(), targets));
    }
    Ok(())
}

/// Whether two nodes' languages may share a value (used for `oneOf`
/// disjointness; `true` when overlap cannot be excluded).
fn nodes_may_overlap(a: &Node, b: &Node) -> bool {
    if a.any_value || b.any_value {
        return true;
    }
    if !a.refs.is_empty() || !b.refs.is_empty() {
        return true;
    }
    if a.null && b.null {
        return true;
    }
    if a.true_ && b.true_ {
        return true;
    }
    if a.false_ && b.false_ {
        return true;
    }
    if let (Some(sa), Some(sb)) = (&a.string, &b.string) {
        match sa.intersect(sb) {
            Ok(merged) if merged.is_empty() => {}
            Ok(_) => return true,
            Err(_) => return true,
        }
    }
    if let (Some(na), Some(nb)) = (&a.number, &b.number) {
        match na.intersect(nb, MAX_DFA_STATES) {
            Ok(merged) if merged.is_empty() => {}
            Ok(_) => return true,
            Err(_) => return true,
        }
    }
    if a.object.is_some() && b.object.is_some() {
        return true;
    }
    if a.array.is_some() && b.array.is_some() {
        return true;
    }
    false
}

fn dfa_is_universe(dfa: &Dfa) -> bool {
    if dfa.states.len() != 1 || !dfa.states[dfa.start].accept {
        return false;
    }
    let trans = &dfa.states[dfa.start].trans;
    trans.len() == 2
        && trans[0] == (0, 0xD7FF, dfa.start)
        && trans[1] == (0xE000, 0x10FFFF, dfa.start)
}

fn json_u32(value: &Value) -> Option<u32> {
    match value {
        Value::Number(n) => {
            if let Some(u) = n.as_u64() {
                if u <= u32::MAX as u64 {
                    return Some(u as u32);
                }
                return None;
            }
            if let Some(f) = n.as_f64() {
                if f >= 0.0 && f.fract() == 0.0 && f <= u32::MAX as f64 {
                    return Some(f as u32);
                }
            }
            None
        }
        _ => None,
    }
}

fn number_decimal(value: &Value) -> Option<super::number::Decimal> {
    match value {
        Value::Number(n) => parse_decimal(&n.to_string()),
        _ => None,
    }
}

fn compare_decimals(a: &super::number::Decimal, b: &super::number::Decimal) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    if a.is_zero() && b.is_zero() {
        return Ordering::Equal;
    }
    if a.is_zero() {
        return if b.neg {
            Ordering::Greater
        } else {
            Ordering::Less
        };
    }
    if b.is_zero() {
        return if a.neg {
            Ordering::Less
        } else {
            Ordering::Greater
        };
    }
    if a.neg != b.neg {
        return if a.neg {
            Ordering::Less
        } else {
            Ordering::Greater
        };
    }
    let abs = if a.q != b.q {
        a.q.cmp(&b.q)
    } else {
        a.digits.cmp(&b.digits)
    };
    if a.neg {
        abs.reverse()
    } else {
        abs
    }
}

fn tighter_lower(a: Bound, b: Bound) -> Bound {
    match compare_decimals(&a.value, &b.value) {
        std::cmp::Ordering::Less => b,
        std::cmp::Ordering::Greater => a,
        std::cmp::Ordering::Equal => Bound {
            value: a.value,
            strict: a.strict || b.strict,
        },
    }
}

fn tighter_upper(a: Bound, b: Bound) -> Bound {
    match compare_decimals(&a.value, &b.value) {
        std::cmp::Ordering::Less => a,
        std::cmp::Ordering::Greater => b,
        std::cmp::Ordering::Equal => Bound {
            value: a.value,
            strict: a.strict || b.strict,
        },
    }
}

/// Convert a propertyNames string language to a key DFA (keys equal to
/// a string matching the language). Length bounds are folded when small.
fn string_lang_to_key_dfa(lang: &StringLang) -> Result<Dfa, String> {
    let mut union: Option<Dfa> = None;
    for alt in &lang.alts {
        if alt.is_empty() {
            continue;
        }
        let dfa = if alt.min == 0 && alt.max.is_none() {
            (*alt.dfa).clone()
        } else {
            let too_large = match alt.max {
                Some(max) => max > 512,
                None => alt.min > 512,
            };
            if too_large {
                return Err("propertyNames length bound too large".to_string());
            }
            let len_dfa = length_dfa(alt.min, alt.max);
            alt.dfa
                .intersect(&len_dfa, MAX_DFA_STATES)
                .map_err(|_| "propertyNames DFA limit".to_string())?
        };
        union = Some(match union {
            None => dfa,
            Some(u) => u
                .union(&dfa, MAX_DFA_STATES)
                .map_err(|_| "propertyNames DFA limit".to_string())?,
        });
    }
    Ok(union.unwrap_or_else(Dfa::empty))
}

/// A DFA accepting exactly the strings whose length is in `[min, max]`.
fn length_dfa(min: u32, max: Option<u32>) -> Dfa {
    match max {
        Some(max) => {
            let m = max as usize;
            let mut states = Vec::with_capacity(m + 1);
            for i in 0..m {
                states.push(DfaState {
                    trans: vec![(0, 0xD7FF, i + 1), (0xE000, 0x10FFFF, i + 1)],
                    accept: (i as u32) >= min,
                });
            }
            states.push(DfaState {
                trans: Vec::new(),
                accept: (m as u32) >= min,
            });
            minimize(&Dfa { states, start: 0 })
        }
        None => {
            let m = min as usize;
            let mut states = Vec::with_capacity(m + 1);
            for i in 0..m {
                states.push(DfaState {
                    trans: vec![(0, 0xD7FF, i + 1), (0xE000, 0x10FFFF, i + 1)],
                    accept: false,
                });
            }
            states.push(DfaState {
                trans: vec![(0, 0xD7FF, m), (0xE000, 0x10FFFF, m)],
                accept: true,
            });
            minimize(&Dfa { states, start: 0 })
        }
    }
}

fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok()?;
            let value = u8::from_str_radix(hex, 16).ok()?;
            out.push(value);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn pointer_segments(pointer: &str) -> Option<Vec<String>> {
    if pointer.is_empty() {
        return Some(Vec::new());
    }
    if !pointer.starts_with('/') {
        return None;
    }
    let mut out = Vec::new();
    for raw in pointer[1..].split('/') {
        let mut token = String::new();
        let mut chars = raw.chars();
        while let Some(ch) = chars.next() {
            if ch == '~' {
                match chars.next() {
                    Some('0') => token.push('~'),
                    Some('1') => token.push('/'),
                    _ => return None,
                }
            } else {
                token.push(ch);
            }
        }
        out.push(token);
    }
    Some(out)
}
