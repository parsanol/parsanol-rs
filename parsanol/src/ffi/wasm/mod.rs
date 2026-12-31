//! WASM bindings for Parsanol
//!
//! This module provides JavaScript/Opal bindings for the portable parser.
//! When compiled with the `wasm` feature, this exposes a `WasmParser` class
//! that can be used from JavaScript.

use crate::parg::export::ExportTarget;
use crate::parg::PargArtifact;
use crate::portable::incremental::{Edit, IncrementalParser};
use crate::portable::parslet_transform::to_parslet_compatible_compact;
use crate::portable::{AstArena, AstNode, Grammar, PortableParser};
use js_sys::{Array, JsString, Object, Reflect};
use wasm_bindgen::prelude::*;

/// WASM parser instance
///
/// Create with `new WasmParser(grammarJson)` and parse with `parse(input)`.
#[wasm_bindgen]
pub struct WasmParser {
    grammar: Grammar,
    arena: AstArena,
}

#[wasm_bindgen]
impl WasmParser {
    /// Create a new parser from grammar JSON
    ///
    /// # Arguments
    /// * `grammar_json` - JSON string representing the grammar
    ///
    /// # Returns
    /// A new WasmParser instance
    ///
    /// # Throws
    /// If the grammar JSON is invalid
    #[wasm_bindgen(constructor)]
    pub fn new(grammar_json: &str) -> Result<WasmParser, JsValue> {
        let grammar: Grammar = Grammar::from_json(grammar_json)
            .map_err(|e| JsValue::from_str(&format!("Invalid grammar JSON: {}", e)))?;

        Ok(WasmParser {
            grammar,
            arena: AstArena::new(),
        })
    }

    /// Create a new parser from a PARG artifact envelope and entry name.
    ///
    /// The artifact's canonical checksum is verified before any parsing;
    /// a mismatched or corrupt artifact is rejected (PN 2).
    ///
    /// # Arguments
    /// * `artifact_json` - JSON text of the PARG artifact envelope
    /// * `entry` - entry point name declared in the artifact
    #[wasm_bindgen(js_name = fromArtifact)]
    pub fn from_artifact(artifact_json: &str, entry: &str) -> Result<WasmParser, JsValue> {
        let artifact = PargArtifact::from_json(artifact_json)
            .map_err(|e| JsValue::from_str(&e.to_string()))?;
        let grammar = artifact
            .grammar(entry)
            .map_err(|e| JsValue::from_str(&e.to_string()))?;

        Ok(WasmParser {
            grammar,
            arena: AstArena::new(),
        })
    }

    /// Create a new parser from a PACKED artifact (format v2) and an
    /// entry name: the JS door is `wasmParserFromPackedArtifact`.
    pub fn from_packed_artifact(bytes: &[u8], entry: &str) -> Result<WasmParser, JsValue> {
        let artifact =
            PargArtifact::from_bytes(bytes).map_err(|e| JsValue::from_str(&e.to_string()))?;
        let grammar = artifact
            .grammar(entry)
            .map_err(|e| JsValue::from_str(&e.to_string()))?;

        Ok(WasmParser {
            grammar,
            arena: AstArena::new(),
        })
    }

    /// Parse input and return JavaScript AST
    ///
    /// # Arguments
    /// * `input` - The input string to parse
    ///
    /// # Returns
    /// A JavaScript object representing the parsed AST
    ///
    /// # Throws
    /// If parsing fails
    #[wasm_bindgen]
    pub fn parse(&mut self, input: &str) -> Result<JsValue, JsValue> {
        // Reset arena, re-sizing if needed for significantly different input sizes
        let input_len = input.len();
        let current_capacity = self.arena.capacity();
        let optimal_capacity = (input_len / 10).clamp(64, 100_000) * 2;

        // Re-create arena if size difference is significant (> 4x)
        if current_capacity < optimal_capacity / 4 || current_capacity > optimal_capacity * 4 {
            self.arena = AstArena::for_input(input_len);
        } else {
            self.arena.reset();
        }

        let mut parser = PortableParser::new(&self.grammar, input, &mut self.arena);
        let ast = parser
            .parse()
            .map_err(|e| JsValue::from_str(&format!("Parse error: {}", e)))?;

        Ok(ast_to_js(&ast, &self.arena, input))
    }

    /// Parse and return flat array (for Opal compatibility)
    ///
    /// # Arguments
    /// * `input` - The input string to parse
    ///
    /// # Returns
    /// A Uint32Array containing the flattened AST
    ///
    /// # Throws
    /// If parsing fails
    #[wasm_bindgen]
    pub fn parse_flat(&mut self, input: &str) -> Result<Vec<u64>, JsValue> {
        self.arena.reset();

        let mut parser = PortableParser::new(&self.grammar, input, &mut self.arena);
        let ast = parser
            .parse()
            .map_err(|e| JsValue::from_str(&format!("Parse error: {}", e)))?;

        // Use the unified flatten implementation
        let mut result = Vec::new();
        crate::ffi::shared::flatten_ast_to_u64(&ast, &self.arena, input, &mut result);

        Ok(result)
    }

    /// Parse and return JSON string
    ///
    /// # Arguments
    /// * `input` - The input string to parse
    ///
    /// # Returns
    /// A JSON string representing the parsed AST
    ///
    /// # Throws
    /// If parsing fails
    #[wasm_bindgen]
    pub fn parse_json(&mut self, input: &str) -> Result<String, JsValue> {
        self.arena.reset();

        let mut parser = PortableParser::new(&self.grammar, input, &mut self.arena);
        let ast = parser
            .parse()
            .map_err(|e| JsValue::from_str(&format!("Parse error: {}", e)))?;

        let js_val = ast_to_js(&ast, &self.arena, input);
        let json = js_sys::JSON::stringify(&js_val)
            .map_err(|_| JsValue::from_str("Failed to serialize AST"))?;

        Ok(json.as_string().unwrap_or_default())
    }
}

/// Convert AST node to JavaScript value
fn ast_to_js(node: &AstNode, arena: &AstArena, input: &str) -> JsValue {
    match node {
        AstNode::Nil => JsValue::NULL,

        AstNode::Bool(b) => JsValue::from_bool(*b),

        AstNode::Int(n) => JsValue::from_f64(*n as f64),

        AstNode::Float(f) => JsValue::from_f64(*f),

        AstNode::StringRef { pool_index } => {
            let s = arena.get_string(*pool_index as usize);
            JsString::from(s).into()
        }

        AstNode::InputRef { offset, length } => {
            let s = &input[*offset as usize..*offset as usize + *length as usize];
            JsString::from(s).into()
        }

        AstNode::Array { pool_index, length } => {
            let items = arena.get_array(*pool_index as usize, *length as usize);
            let arr = Array::new();
            for item in items {
                arr.push(&ast_to_js(&item, arena, input));
            }
            arr.into()
        }

        AstNode::Hash { pool_index, length } => {
            let pairs = arena.get_hash_items(*pool_index as usize, *length as usize);
            let obj = Object::new();
            for (key, value) in pairs {
                let js_key = JsString::from(key.as_str());
                let js_val = ast_to_js(&value, arena, input);
                Reflect::set(&obj, &js_key.into(), &js_val)
                    .unwrap_or_else(|_| panic!("Failed to set hash key"));
            }
            obj.into()
        }
    }
}

/// Compile PARG source to a checksummed artifact — the playground's
/// compiler-in-the-browser (site#19). Single-file grammars: `use`
/// imports have no filesystem here and reject with the merge error.
#[wasm_bindgen(js_name = compileSource)]
pub fn compile_source(source: &str) -> Result<String, JsValue> {
    serde_json::to_string(
        &crate::parg::frontend::envelope::compile_source(source)
            .map_err(|e| JsValue::from_str(&e))?,
    )
    .map_err(|_| JsValue::from_str("Failed to serialize artifact"))
}

fn parg_error_to_js(error: crate::parg::PargError) -> JsValue {
    let resource = match &error {
        crate::parg::PargError::RecursionLimitExceeded { depth, max_depth } => Some((
            "recursion_limit",
            "RecursionLimitExceeded",
            *depth,
            *max_depth,
        )),
        crate::parg::PargError::CallDepthLimitExceeded { depth, max_depth } => Some((
            "call_depth_limit",
            "CallDepthLimitExceeded",
            *depth,
            *max_depth,
        )),
        _ => None,
    };
    if let Some((category, name, depth, max_depth)) = resource {
        let value = js_sys::Error::new(&error.to_string());
        value.set_name(name);
        for (key, data) in [
            ("category", JsValue::from_str(category)),
            ("depth", JsValue::from_f64(depth as f64)),
            ("max_depth", JsValue::from_f64(max_depth as f64)),
        ] {
            let _ = js_sys::Reflect::set(&value, &JsValue::from_str(key), &data);
        }
        value.into()
    } else {
        JsValue::from_str(&error.to_string())
    }
}

/// The wasm half of the shared bindings-shape decoder: the depth
/// budget surfaces as a js Error carrying the category fields, the
/// syntax errors as plain strings.
fn binding_shape_from_json(input: &str) -> Result<serde_json::Value, JsValue> {
    match crate::ffi::shared::decode_binding_shape(input) {
        Ok(shape) => Ok(shape),
        Err(crate::ffi::shared::ShapeDecodeError::DepthLimit { depth }) => {
            let error = js_sys::Error::new("Binding shape exceeds the JSON container depth budget");
            error.set_name("ShapeDepthLimitExceeded");
            for (key, value) in [
                ("category", JsValue::from_str("shape_depth_limit")),
                ("depth", JsValue::from_f64(depth as f64)),
                (
                    "max_depth",
                    JsValue::from_f64(crate::ffi::shared::MAX_SHAPE_JSON_DEPTH as f64),
                ),
            ] {
                let _ = js_sys::Reflect::set(&error, &JsValue::from_str(key), &value);
            }
            Err(error.into())
        }
        Err(crate::ffi::shared::ShapeDecodeError::Invalid(message)) => {
            Err(JsValue::from_str(&message))
        }
    }
}

/// The JSON-text argument of the canonical-gate exports: one value tree.
fn canonical_value_from_json(input: &str) -> Result<serde_json::Value, JsValue> {
    serde_json::from_str(input)
        .map_err(|error| JsValue::from_str(&format!("value is not valid JSON: {error}")))
}

/// RFC 8785 (JCS) canonical JSON of a value tree (JSON text in, canonical
/// text out): object keys sorted by UTF-16 code unit, no whitespace,
/// floats in the ECMAScript spelling — the cross-runtime canonical form
/// every runtime reproduces for the same value map.
#[wasm_bindgen(js_name = canonicalJson)]
pub fn canonical_json_wasm(value_json: &str) -> Result<String, JsValue> {
    let value = canonical_value_from_json(value_json)?;
    crate::parg::canonical::canonical_json(&value)
        .map_err(|error| JsValue::from_str(&error.to_string()))
}

/// The lowercase hex sha256 of `canonicalJson`: the canonical gate a
/// runtime checks its own value map against.
#[wasm_bindgen(js_name = canonicalSha256)]
pub fn canonical_sha256_wasm(value_json: &str) -> Result<String, JsValue> {
    let value = canonical_value_from_json(value_json)?;
    crate::parg::canonical::canonical_sha256(&value)
        .map_err(|error| JsValue::from_str(&error.to_string()))
}

/// The reverse writer: a value map (`values_json`) rendered through the
/// emission templates keyed by its attributes (`templates_json`, the
/// object `{"attribute": "{field} ..."`), in the map's own order. A value
/// with no template, or a template naming an absent field, throws — the
/// writer never drops a value silently.
#[wasm_bindgen(js_name = renderTemplates)]
pub fn render_templates_wasm(values_json: &str, templates_json: &str) -> Result<String, JsValue> {
    crate::parg::writer::render_templates_json(values_json, templates_json)
        .map_err(|error| JsValue::from_str(&error.to_string()))
}

/// The normative text export (parsanol-rs#902): an artifact envelope
/// (`envelope_json`) rendered in `format` ("abnf" | "ebnf") — RFC 5234
/// ABNF or W3C XML EBNF, the grammar document published beside the
/// artifact. A pure function of the envelope: the same artifact bytes render
/// the same text, the `##` doc comments and the checksum header included. A
/// construct no dialect spells throws naming it — never a silent drop.
#[wasm_bindgen(js_name = exportText)]
pub fn export_text_wasm(envelope_json: &str, format: &str) -> Result<String, JsValue> {
    crate::ffi::shared::export_text_json(envelope_json, format)
        .map_err(|error| JsValue::from_str(&error))
}

/// Verify a JSON artifact with the JSON load's own tiers, then pack it
/// (format v2). The bytes load through `packedArtifactFromBytes` and
/// `wasmParserFromPackedArtifact`.
#[wasm_bindgen(js_name = packArtifact)]
pub fn pack_artifact(artifact_json: &str) -> Result<Vec<u8>, JsValue> {
    PargArtifact::pack(artifact_json).map_err(|e| JsValue::from_str(&e.to_string()))
}

/// Load and digest-verify a PACKED artifact (format v2): the bytes
/// `packArtifact` produced. An entry's grammar decodes on its first use.
#[wasm_bindgen(js_name = packedArtifactFromBytes)]
pub fn packed_artifact_from_bytes(bytes: &[u8]) -> Result<PargArtifactJs, JsValue> {
    PargArtifactJs::from_bytes(bytes)
}

/// A parser over one entry of a PACKED artifact (format v2): the digest
/// over the bytes is verified before any parsing, and the entry's
/// grammar decodes here, once.
///
/// # Arguments
/// * `bytes` - the packed artifact (`packArtifact` produced it)
/// * `entry` - entry point name declared in the artifact
#[wasm_bindgen(js_name = wasmParserFromPackedArtifact)]
pub fn wasm_parser_from_packed_artifact(bytes: &[u8], entry: &str) -> Result<WasmParser, JsValue> {
    WasmParser::from_packed_artifact(bytes, entry)
}

/// A verified PARG artifact exposed to JavaScript: checksum-verified
/// load, native parse, bindings application, embedded-suite runs and
/// the binding-requirements schema (PN 2/4).
#[wasm_bindgen]
pub struct PargArtifactJs {
    artifact: PargArtifact,
}

#[wasm_bindgen]
impl PargArtifactJs {
    /// Load and checksum-verify an artifact envelope.
    #[wasm_bindgen(constructor)]
    pub fn new(artifact_json: &str) -> Result<PargArtifactJs, JsValue> {
        let artifact = PargArtifact::from_json(artifact_json)
            .map_err(|e| JsValue::from_str(&e.to_string()))?;
        Ok(PargArtifactJs { artifact })
    }

    /// Load and digest-verify a PACKED artifact (format v2). An entry's
    /// grammar decodes on its first use. The JS door is the free function
    /// `packedArtifactFromBytes`: wasm-bindgen places an associated
    /// function on the prototype, where a factory cannot be called.
    pub fn from_bytes(bytes: &[u8]) -> Result<PargArtifactJs, JsValue> {
        let artifact =
            PargArtifact::from_bytes(bytes).map_err(|e| JsValue::from_str(&e.to_string()))?;
        Ok(PargArtifactJs { artifact })
    }

    /// The envelope WITHOUT the entry grammar bodies, as JSON text (the
    /// whole envelope on a JSON load): what a caller needs at
    /// construction -- the scalars, the entries' roots and bindings, the
    /// preprocess steps and tables, the tests.
    #[wasm_bindgen(js_name = smallEnvelopeJson)]
    pub fn small_envelope_json(&self) -> String {
        self.artifact.small_envelope().to_string()
    }

    /// The WHOLE envelope as JSON text; on a packed artifact every
    /// entry's grammar body decodes here.
    #[wasm_bindgen(js_name = envelopeJson)]
    pub fn envelope_json(&self) -> String {
        self.artifact.envelope_value().to_string()
    }

    /// Declared entry point names, sorted.
    #[wasm_bindgen(js_name = entryNames)]
    pub fn entry_names(&self) -> Vec<JsString> {
        self.artifact
            .entry_names()
            .into_iter()
            .map(JsString::from)
            .collect()
    }

    /// Parse an entry with the native engine; returns the parsanol-shape
    /// tree as JSON text. The text is rendered directly from the shaped
    /// AST (`PargArtifact::parse_shape_json`, rs#1189) — byte-identical to
    /// `serde_json::to_string` of the `parse_shape` value, without
    /// materializing the intermediate `serde_json::Value` tree.
    #[wasm_bindgen(js_name = parseShape)]
    pub fn parse_shape(&self, entry: &str, input: &str) -> Result<JsString, JsValue> {
        self.parse_shape_json_string(entry, input)
            .map(JsString::from)
    }

    /// Parse an entry and return the `PSW1` binary shaped-tree wire
    /// (rs#1172's wire, rs#1189's wasm door) as a `Uint8Array`. The bytes
    /// decode (`parsanol::parg::binary_wire::decode`) to the same tree as
    /// `parseShape`'s JSON text, byte-identically.
    #[wasm_bindgen(js_name = parseShapeBinary)]
    pub fn parse_shape_binary(&self, entry: &str, input: &str) -> Result<Vec<u8>, JsValue> {
        self.parse_shape_binary_bytes(entry, input)
    }

    /// Open an edit-aware parse session over `entry` (parsanol-rs#1208).
    ///
    /// The session owns its current text (initially empty) and re-parses
    /// edits incrementally through the engine's retained walker session
    /// (`IncrementalParser`, the keystroke lane): `edit(offset,
    /// deleteLen, insert)` splices the text and re-parses only the region
    /// the edit touched, and `parseShape` / `parseShapeBinary` return the
    /// same shaped-tree wire a fresh parse of that text returns
    /// (byte-identical). The first edit — e.g. `edit(0, 0, document)` —
    /// is a cold parse.
    ///
    /// An entry with an ascii-state-match policy still opens a session:
    /// every edit is a full parse through the artifact's own path (the
    /// same tree and error surface, no reuse).
    #[wasm_bindgen(js_name = openSession)]
    pub fn open_session(&self, entry: &str) -> Result<PargSessionJs, JsValue> {
        PargSessionJs::open(&self.artifact, entry).map_err(SessionError::into_js)
    }

    /// Parse an entry and return the `PSW1` binary shaped-tree wire,
    /// taking the input as UTF-8 bytes (rs#1209). The JS runtime encodes
    /// its string with `TextEncoder.encodeInto` into a reusable buffer
    /// and passes the bytes: wasm-bindgen's `&str` ABI copies an ASCII
    /// string byte-by-byte in a JS loop (~3 ns/char), the `&[u8]` ABI a
    /// native `memcpy`. The bytes must be valid UTF-8; the result is
    /// byte-identical to `parseShapeBinary`. Returns the same
    /// `Uint8Array`.
    #[wasm_bindgen(js_name = parseShapeBinaryUtf8)]
    pub fn parse_shape_binary_utf8(&self, entry: &str, input: &[u8]) -> Result<Vec<u8>, JsValue> {
        self.artifact
            .parse_shape_binary_utf8(entry, input)
            .map_err(parg_error_to_js)
    }

    /// The runtime envelope as JSON text (rs#1209): the members a runtime
    /// needs at construction, WITHOUT the entry grammar bodies and
    /// WITHOUT the compile-time metadata (`lint`, `source`, `docs`,
    /// `tests`), which stay in their lazy blocks. Unlike
    /// `smallEnvelopeJson`, this never materializes metadata, so a packed
    /// load neither decodes those blocks nor serializes them.
    #[wasm_bindgen(js_name = runtimeEnvelopeJson)]
    pub fn runtime_envelope_json(&self) -> String {
        self.artifact.runtime_envelope().to_string()
    }

    /// The embedded PARG source text (compile-time metadata): decoded
    /// from its lazy block on this call. `undefined` when the artifact
    /// carries no source.
    #[wasm_bindgen(js_name = sourceText)]
    pub fn source_text(&self) -> Option<String> {
        self.artifact.source().map(str::to_owned)
    }

    /// Structured parse diagnostic (rs#1010): `{"ok": true, "shape": ...}`
    /// on acceptance, `{"ok": false, "diagnostic": {code, offset, line,
    /// column, expected, rule_path, message, severity}}` on a syntax
    /// rejection. Runtime aborts still throw.
    #[wasm_bindgen(js_name = parseShapeDiagnostic)]
    pub fn parse_shape_diagnostic(&self, entry: &str, input: &str) -> Result<JsString, JsValue> {
        let value = match self.artifact.parse_shape(entry, input) {
            Ok(shape) => serde_json::json!({"ok": true, "shape": shape}),
            Err(error) => match error.diagnostic() {
                Some(diagnostic) => serde_json::json!({
                    "ok": false,
                    "diagnostic": diagnostic.to_value(),
                }),
                None => return Err(parg_error_to_js(error)),
            },
        };
        serde_json::to_string(&value)
            .map(JsString::from)
            .map_err(|_| JsValue::from_str("Failed to serialize parse diagnostic"))
    }

    /// Explicit compatibility without changing parseShape defaults.
    /// The JSON envelope contains either shape or causal error diagnostics;
    /// it does not claim best-effort recovery captures.
    #[wasm_bindgen(js_name = parseShapeWithCompatibility)]
    pub fn parse_shape_with_compatibility(
        &self,
        entry: &str,
        input: &str,
        compatibility: &str,
    ) -> Result<JsString, JsValue> {
        self.parse_shape_with_reporter(entry, input, compatibility, "default")
    }

    /// Explicit reporter without changing existing parseShape defaults.
    /// Compatibility is "strict" or "parslet"; reporter is "default" or
    /// "deepest". The owned JSON result uses the existing shape/error envelope.
    #[wasm_bindgen(js_name = parseShapeWithReporter)]
    pub fn parse_shape_with_reporter(
        &self,
        entry: &str,
        input: &str,
        compatibility: &str,
        reporter: &str,
    ) -> Result<JsString, JsValue> {
        self.parse_shape_report(entry, input, compatibility, reporter, None)
    }

    /// Explicit finite VM atom-depth budget (1..=8192), local to this call.
    /// The default API keeps its 1024-call WASM guard. This does not change the
    /// rule-recursion or shape-JSON budgets, nor guarantee a host stack size.
    #[wasm_bindgen(js_name = parseShapeWithCallDepth)]
    pub fn parse_shape_with_call_depth(
        &self,
        entry: &str,
        input: &str,
        compatibility: &str,
        reporter: &str,
        max_call_depth: f64,
    ) -> Result<JsString, JsValue> {
        if !(1.0..=8192.0).contains(&max_call_depth) || max_call_depth.fract() != 0.0 {
            return Err(JsValue::from_str(
                "call depth must be an integer between 1 and 8192",
            ));
        }
        self.parse_shape_report(
            entry,
            input,
            compatibility,
            reporter,
            Some(max_call_depth as usize),
        )
    }
    /// Best-effort recovery (TODO.sota/1): success returns
    /// `{"ok": true, "shape": ...}`; failure returns
    /// `{"ok": false, "captures": ..., "error": ..., "consumed_upto"}`.
    #[wasm_bindgen(js_name = parseShapeRecovering)]
    pub fn parse_shape_recovering(&self, entry: &str, input: &str) -> Result<JsString, JsValue> {
        let recovered = self
            .artifact
            .parse_shape_recovering(entry, input)
            .map_err(parg_error_to_js)?;
        serde_json::to_string(&recovered)
            .map(JsString::from)
            .map_err(|_| JsValue::from_str("Failed to serialize recovery"))
    }

    /// Apply an entry's bindings to a parsanol-shape tree (JSON text).
    #[wasm_bindgen(js_name = applyBindings)]
    pub fn apply_bindings(&self, entry: &str, shape_json: &str) -> Result<JsString, JsValue> {
        self.apply_bindings_json(entry, shape_json)
            .map(JsString::from)
    }

    /// Apply an entry's DECLARED bindings artifact (parsanol-ruby#432)
    /// to a parsanol-shape tree. The bindings artifact is verified
    /// (kind, checksum, `ts` target, binding version) and pair-checked
    /// against this parse artifact by grammar source hash before the
    /// shared apply core runs.
    #[wasm_bindgen(js_name = applyBindingsArtifact)]
    pub fn apply_bindings_artifact(
        &self,
        bindings_json: &str,
        entry: &str,
        shape_json: &str,
    ) -> Result<JsString, JsValue> {
        let bindings = crate::parg::bindings_artifact::PargBindingsArtifact::from_json(
            bindings_json,
            Some("ts"),
        )
        .map_err(|e| JsValue::from_str(&e.to_string()))?;
        let shape = binding_shape_from_json(shape_json)?;
        let bound = bindings
            .apply(&self.artifact, entry, &shape)
            .map_err(|e| JsValue::from_str(&e.to_string()))?;
        serde_json::to_string(&bound)
            .map(JsString::from)
            .map_err(|_| JsValue::from_str("Failed to serialize bindings"))
    }

    /// Parse and bind in one step: the bound attribute hash as JSON.
    ///
    /// Returns `{}` when the entry declares no `bindings` block — the
    /// parse succeeded, there was simply nothing to bind.
    #[wasm_bindgen(js_name = parseAndBind)]
    pub fn parse_and_bind(&self, entry: &str, input: &str) -> Result<JsString, JsValue> {
        self.parse_and_bind_json(entry, input).map(JsString::from)
    }

    /// Run the artifact's embedded tests; returns the failure list as
    /// JSON (empty array means green).
    #[wasm_bindgen(js_name = runTests)]
    pub fn run_tests(&self) -> Result<JsString, JsValue> {
        let failures = self.artifact.run_tests();
        serde_json::to_string(&failures)
            .map(JsString::from)
            .map_err(|_| JsValue::from_str("Failed to serialize failures"))
    }

    /// The binding-requirements schema as JSON text.
    pub fn schema(&self) -> Result<JsString, JsValue> {
        let schema = crate::parg::schema::from_artifact(&self.artifact)
            .map_err(|e| JsValue::from_str(&e.to_string()))?;
        serde_json::to_string(&schema)
            .map(JsString::from)
            .map_err(|_| JsValue::from_str("Failed to serialize schema"))
    }

    /// The binding-requirements schema as TypeScript source.
    #[wasm_bindgen(js_name = schemaTypescript)]
    pub fn schema_typescript(&self) -> Result<JsString, JsValue> {
        let schema = crate::parg::schema::from_artifact(&self.artifact)
            .map_err(|e| JsValue::from_str(&e.to_string()))?;
        Ok(JsString::from(crate::parg::schema::to_typescript(&schema)))
    }

    /// The semantics hash (ruby#377): sha256 over the canonicalized
    /// envelope minus the producer set — byte-stable across re-bakes
    /// by a newer compiler when the grammar is unchanged. `undefined`
    /// on artifacts baked before the field existed.
    #[wasm_bindgen(js_name = semanticsHash)]
    pub fn semantics_hash(&self) -> Option<JsString> {
        self.artifact
            .semantics_hash()
            .map(|hash| JsString::from(hash.to_string()))
    }

    /// Lower the artifact to a constrained-decoder grammar form
    /// (`target`: "xgrammar" | "llguidance"); `recovery` lowers each
    /// declared resync pattern as an escape alternative at the
    /// repetition spine. Rust is the authoritative lowering — TS
    /// inherits it through this surface instead of a per-language port.
    #[wasm_bindgen(js_name = export)]
    pub fn export(&self, target: &str, recovery: bool) -> Result<JsString, JsValue> {
        let target = match target {
            "xgrammar" => ExportTarget::Xgrammar,
            "llguidance" => ExportTarget::Llguidance,
            other => {
                return Err(JsValue::from_str(&format!(
                    "unknown export target {other:?} (supported: xgrammar, llguidance)"
                )))
            }
        };
        self.artifact
            .export(target, recovery)
            .map(JsString::from)
            .map_err(|e| JsValue::from_str(&e.message))
    }

    /// Emit a render variant against a bound attribute map (rs#459
    /// slice 2 — the graduated generation path). `model_json` is the
    /// bound map as JSON text (what `parseAndBind` returns). Rust is
    /// the authoritative lowering; TS inherits it through this surface
    /// instead of a per-language renderer.
    #[wasm_bindgen(js_name = generate)]
    pub fn generate(&self, variant: &str, model_json: &str) -> Result<JsString, JsValue> {
        let model: serde_json::Value = serde_json::from_str(model_json)
            .map_err(|e| JsValue::from_str(&format!("model is not valid JSON: {e}")))?;
        self.artifact
            .generate(variant, &model)
            .map(JsString::from)
            .map_err(|e| JsValue::from_str(&e.to_string()))
    }
}

/// How a session derives its tree.
enum SessionEngine {
    /// The walker's retained incremental session — the keystroke lane
    /// (`IncrementalParser`, rs#1008/rs#1099): `parse_with_edit_retained`
    /// splices only the edited region (the token-width fast path on the
    /// JSON corpus, the deep splice elsewhere) and keeps the untouched
    /// subtrees and their memo entries.
    Retained(Box<RetainedSession>),
    /// Fallback for an entry grammar whose ascii-state-match policy the
    /// retained session does not carry: every edit is a full parse
    /// through the artifact's own parse path (same tree and error
    /// surface, no reuse).
    Fallback(Box<PargArtifact>, String),
}

/// The retained-session state: the engine session plus the raw root of
/// its most recent successful parse and whether it has been seeded.
struct RetainedSession {
    parser: IncrementalParser<'static>,
    /// The raw root of the most recent retained parse (indexes the
    /// parser's `retained_arena`); `None` after a failed parse.
    root: Option<AstNode>,
    /// A parse seeded the session (`parse_retained` ran at least once);
    /// later edits go through `parse_with_edit_retained`.
    seeded: bool,
    /// The most recent parse was a cold/seed parse (no previous tree).
    cold: bool,
}

/// A session error carried natively to the wasm boundary.
#[derive(Debug)]
enum SessionError {
    /// A plain message (syntax error, edit span out of range).
    Message(String),
    /// A fallback parse's `PargError`, mapped like the artifact's own
    /// parse doors (resource limits carry their category fields).
    Parg(crate::parg::PargError),
}

impl SessionError {
    fn into_js(self) -> JsValue {
        match self {
            SessionError::Message(message) => JsValue::from_str(&message),
            SessionError::Parg(error) => parg_error_to_js(error),
        }
    }
}

/// An edit-aware parse session over one entry of a PARG artifact
/// (parsanol-rs#1208).
///
/// Open with `artifact.openSession(entry)`. The session owns its current
/// text (initially empty): `edit(offset, deleteLen, insert)` replaces
/// the UTF-16 span `[offset, offset + deleteLen)` of that text with
/// `insert` and re-parses through the engine's retained walker session
/// (`IncrementalParser`, the keystroke lane), re-parsing only the region
/// the edit touched. The first edit — e.g. `edit(0, 0, document)` — is a
/// cold parse.
///
/// `parseShape()` / `parseShapeBinary()` return the shaped tree of the
/// session's current text in the same wires a fresh
/// `PargArtifactJs.parseShape` / `parseShapeBinary` of that text returns
/// (byte-identical). The retained tree is adopted into the session's
/// scratch arena and normalized there, so materializing the shape never
/// writes to the incremental session's arena.
#[wasm_bindgen]
pub struct PargSessionJs {
    engine: SessionEngine,
    /// The session's current text (the splice target of `edit`).
    text: String,
    /// The last parse succeeded. A failed edit clears it; the next shape
    /// call reports the stored failure error.
    has_tree: bool,
    /// The last parse's error message (cleared by a successful parse).
    last_error: Option<String>,
    /// Scratch arena and shaped root of the current tree: filled on the
    /// first shape call after an edit, invalidated by the edit.
    shape_arena: Option<AstArena>,
    shaped_root: Option<AstNode>,
}

#[wasm_bindgen]
impl PargSessionJs {
    /// Apply one edit and re-parse: replace the UTF-16 span
    /// `[offset, offset + delete_len)` of the session's current text with
    /// `insert`, then re-parse incrementally through the engine's retained
    /// session (a cold parse for the first edit, or after a failed
    /// parse). Offsets are JavaScript string indexes (UTF-16 code units,
    /// the coordinates `String.prototype.slice` and the edit traces use);
    /// ASCII text maps 1:1 to bytes.
    ///
    /// A syntax failure throws `Parse error: ...` and leaves the session
    /// without a tree; the next edit re-seeds from the edited text. The
    /// text is updated before the parse, so after a failed edit the
    /// session's text is the spliced one.
    #[wasm_bindgen]
    pub fn edit(&mut self, offset: u32, delete_len: u32, insert: &str) -> Result<(), JsValue> {
        self.edit_native(offset as usize, delete_len as usize, insert)
            .map_err(SessionError::into_js)
    }

    /// The shaped tree of the session's current text as shape JSON text
    /// (byte-identical to `PargArtifactJs.parseShape(entry, text)` of
    /// that text).
    #[wasm_bindgen(js_name = parseShape)]
    pub fn parse_shape(&mut self) -> Result<JsString, JsValue> {
        self.parse_shape_json_string()
            .map(JsString::from)
            .map_err(SessionError::into_js)
    }

    /// The shaped tree of the session's current text as the `PSW1`
    /// binary wire (byte-identical to
    /// `PargArtifactJs.parseShapeBinary(entry, text)` of that text).
    #[wasm_bindgen(js_name = parseShapeBinary)]
    pub fn parse_shape_binary(&mut self) -> Result<Vec<u8>, JsValue> {
        self.parse_shape_binary_bytes()
            .map_err(SessionError::into_js)
    }

    /// Session counters of the most recent parse, as JSON text: `mode`
    /// ("retained" | "fallback"), `reusable`, `input_len` (bytes), the
    /// walker's memo counters (`hits`, `misses`, `entries`, `max_entries`,
    /// `recycles`, `spliced_parses`, `spliced_deep`, `spliced_fastpath`)
    /// and `cold` (the most recent parse ran without a previous tree).
    #[wasm_bindgen]
    pub fn stats(&self) -> JsString {
        JsString::from(self.stats_value().to_string())
    }
}

impl PargSessionJs {
    /// Open a session over one artifact entry. The retained walker
    /// session carries every portable grammar (state atoms included;
    /// the session's dynamic filter keeps reuse sound); an entry with
    /// an ascii-state-match policy keeps the artifact's own parse path.
    fn open(artifact: &PargArtifact, entry: &str) -> Result<PargSessionJs, SessionError> {
        let decoded = artifact
            .decoded_entry(entry)
            .map_err(|error| SessionError::Message(error.to_string()))?;
        let engine = if decoded.ascii_matches.is_empty() {
            SessionEngine::Retained(Box::new(RetainedSession {
                parser: IncrementalParser::owned(decoded.grammar.clone()),
                root: None,
                seeded: false,
                cold: false,
            }))
        } else {
            SessionEngine::Fallback(Box::new(artifact.clone()), entry.to_string())
        };
        Ok(PargSessionJs {
            engine,
            text: String::new(),
            has_tree: false,
            last_error: None,
            shape_arena: None,
            shaped_root: None,
        })
    }

    fn edit_native(
        &mut self,
        offset: usize,
        delete_len: usize,
        insert: &str,
    ) -> Result<(), SessionError> {
        let Some((start, end)) = utf16_span_to_bytes(&self.text, offset, delete_len) else {
            return Err(SessionError::Message(format!(
                "edit span out of range: offset {offset} + deleteLen {delete_len} exceeds the session text ({} UTF-16 units)",
                self.text.encode_utf16().count()
            )));
        };
        self.text.replace_range(start..end, insert);
        self.shaped_root = None;
        match &mut self.engine {
            SessionEngine::Retained(session) => {
                let had_tree = self.has_tree;
                let edit = Edit::replace(start, end - start, insert.len());
                let outcome = if session.seeded {
                    session
                        .parser
                        .parse_with_edit_retained(&self.text, edit)
                        .map(|result| result.ast)
                } else {
                    session.parser.parse_retained(&self.text)
                };
                session.seeded = true;
                session.cold = !had_tree;
                match outcome {
                    Ok(root) => {
                        session.root = Some(root);
                        self.has_tree = true;
                        self.last_error = None;
                        Ok(())
                    }
                    Err(error) => {
                        session.root = None;
                        self.has_tree = false;
                        let message = format!("Parse error: {error}");
                        self.last_error = Some(message.clone());
                        Err(SessionError::Message(message))
                    }
                }
            }
            SessionEngine::Fallback(artifact, entry) => {
                // No incremental lane: validate through the artifact's own
                // parse path so the tree and error surface match a fresh
                // parse; the shape doors re-render from the session text.
                match artifact.parse_shape_json(entry, &self.text) {
                    Ok(_) => {
                        self.has_tree = true;
                        self.last_error = None;
                        Ok(())
                    }
                    Err(error) => {
                        self.has_tree = false;
                        Err(SessionError::Parg(error))
                    }
                }
            }
        }
    }

    /// Seed the retained session with the current text when it has not
    /// parsed yet (the virgin state). A recorded failure is reported
    /// without re-parsing.
    fn ensure_retained_tree(&mut self) -> Result<(), SessionError> {
        if self.has_tree {
            return Ok(());
        }
        if let Some(error) = &self.last_error {
            return Err(SessionError::Message(error.clone()));
        }
        match &mut self.engine {
            SessionEngine::Retained(session) => match session.parser.parse_retained(&self.text) {
                Ok(root) => {
                    session.root = Some(root);
                    session.seeded = true;
                    session.cold = true;
                    self.has_tree = true;
                    self.shaped_root = None;
                    Ok(())
                }
                Err(error) => {
                    let message = format!("Parse error: {error}");
                    self.last_error = Some(message.clone());
                    Err(SessionError::Message(message))
                }
            },
            SessionEngine::Fallback(..) => Err(SessionError::Message(
                "internal: fallback session has no retained tree".to_string(),
            )),
        }
    }

    /// The shaped tree of the session's current text: the retained raw
    /// tree is adopted into the scratch arena (resolved leaf offsets) and
    /// normalized there, so the incremental session's arena is untouched.
    fn normalized_root(&mut self) -> Result<AstNode, SessionError> {
        if let Some(root) = &self.shaped_root {
            return Ok(root.clone());
        }
        self.ensure_retained_tree()?;
        let SessionEngine::Retained(session) = &self.engine else {
            return Err(SessionError::Message(
                "internal: fallback session has no retained tree".to_string(),
            ));
        };
        let raw_root = session.root.clone().ok_or_else(|| {
            SessionError::Message("Parse error: session holds no tree".to_string())
        })?;
        let raw_arena = session.parser.retained_arena();
        let arena = match &mut self.shape_arena {
            Some(arena) => {
                arena.reset_with_options(true);
                arena
            }
            None => {
                self.shape_arena = Some(AstArena::for_input(self.text.len().max(1 << 16)));
                self.shape_arena.as_mut().expect("shape arena set")
            }
        };
        arena.set_input(self.text.clone());
        let copied = arena.adopt_node(raw_arena, &raw_root);
        let shaped = to_parslet_compatible_compact(&copied, arena, &self.text);
        self.shaped_root = Some(shaped.clone());
        Ok(shaped)
    }

    fn parse_shape_json_string(&mut self) -> Result<String, SessionError> {
        if let SessionEngine::Fallback(artifact, entry) = &self.engine {
            let json = artifact
                .parse_shape_json(entry, &self.text)
                .map_err(SessionError::Parg)?;
            self.has_tree = true;
            self.last_error = None;
            return Ok(json);
        }
        let root = self.normalized_root()?;
        let Some(arena) = self.shape_arena.as_ref() else {
            return Err(SessionError::Message(
                "internal: retained session has no shape arena".to_string(),
            ));
        };
        Ok(crate::parg::shape_json::shape_json(
            &root, arena, &self.text,
        ))
    }

    fn parse_shape_binary_bytes(&mut self) -> Result<Vec<u8>, SessionError> {
        if let SessionEngine::Fallback(artifact, entry) = &self.engine {
            let bytes = artifact
                .parse_shape_binary(entry, &self.text)
                .map_err(SessionError::Parg)?;
            self.has_tree = true;
            self.last_error = None;
            return Ok(bytes);
        }
        let root = self.normalized_root()?;
        let Some(arena) = self.shape_arena.as_ref() else {
            return Err(SessionError::Message(
                "internal: retained session has no shape arena".to_string(),
            ));
        };
        Ok(crate::parg::binary_wire::encode_ast(
            &root, arena, &self.text,
        ))
    }

    fn stats_value(&self) -> serde_json::Value {
        match &self.engine {
            SessionEngine::Retained(session) => {
                let (hits, misses, hit_rate) = session.parser.cache_stats();
                let (entries, max_entries, recycles) = session.parser.retained_cache_stats();
                serde_json::json!({
                    "mode": "retained",
                    "hits": hits,
                    "misses": misses,
                    "hit_rate": hit_rate,
                    "stores": 0,
                    "entries": entries,
                    "max_entries": max_entries,
                    "recycles": recycles,
                    "kept_prefix": 0,
                    "shifted_suffix": 0,
                    "dropped": 0,
                    "cold": session.cold,
                    "compacted": false,
                    "reusable": true,
                    "memo_len": entries,
                    "input_len": self.text.len(),
                    "compactions": 0,
                    "spliced_parses": session.parser.spliced_parses(),
                    "spliced_deep": session.parser.spliced_deep(),
                    "spliced_fastpath": session.parser.spliced_fastpath(),
                    "memory_bytes": session.parser.retained_arena().memory_usage(),
                })
            }
            SessionEngine::Fallback(..) => serde_json::json!({
                "mode": "fallback",
                "hits": 0,
                "misses": 0,
                "stores": 0,
                "entries": 0,
                "kept_prefix": 0,
                "shifted_suffix": 0,
                "dropped": 0,
                "cold": true,
                "compacted": false,
                "reusable": false,
                "memo_len": 0,
                "input_len": self.text.len(),
                "compactions": 0,
            }),
        }
    }
}

/// The UTF-8 byte span `[start, end)` a JavaScript string edit addresses:
/// `offset` and `offset + len` are UTF-16 code unit indexes into `text`
/// (the coordinates `String.prototype.slice` and the edit traces use).
/// Returns `None` when the span runs past the text or lands inside a
/// surrogate pair. ASCII text maps 1:1 without a scan.
fn utf16_span_to_bytes(text: &str, offset: usize, len: usize) -> Option<(usize, usize)> {
    let end = offset.checked_add(len)?;
    if text.is_ascii() {
        return (end <= text.len()).then_some((offset, end));
    }
    let mut start_byte = (offset == 0).then_some(0);
    let mut end_byte = (end == 0).then_some(0);
    let mut units = 0usize;
    for (byte, ch) in text.char_indices() {
        if units == offset && start_byte.is_none() {
            start_byte = Some(byte);
        }
        if units == end && end_byte.is_none() {
            end_byte = Some(byte);
        }
        units += ch.len_utf16();
        if units > end {
            break;
        }
    }
    if units == offset && start_byte.is_none() {
        start_byte = Some(text.len());
    }
    if units == end && end_byte.is_none() {
        end_byte = Some(text.len());
    }
    match (start_byte, end_byte) {
        (Some(start), Some(end)) if start <= end => Some((start, end)),
        _ => None,
    }
}

/// Initialize the WASM module
#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = console)]
    fn log(s: &str);
}

/// Install the panic hook (better panic messages in the console).
///
/// The glue's real bootstrap is the DEFAULT export —
/// `__wbg_init(module_or_path?)` / `initSync` — which calls this on
/// its way up; calling it directly is only needed outside the
/// bootstrap. It is deliberately NOT named `init`: that name in the
/// generated d.ts typed the bootstrap as `() => void` and hid the
/// real signatures (rs#308).
#[wasm_bindgen(js_name = setPanicHook)]
pub fn set_panic_hook() {
    // Set up panic hook for better error messages
    #[cfg(feature = "console_error_panic_hook")]
    console_error_panic_hook::set_once();
}

impl PargArtifactJs {
    /// The direct-JSON shape wire without the JS-value boundary (the JS
    /// stubs panic off-wasm, so the wasm-feature tests drive this).
    fn parse_shape_json_string(&self, entry: &str, input: &str) -> Result<String, JsValue> {
        self.artifact
            .parse_shape_json(entry, input)
            .map_err(parg_error_to_js)
    }

    /// The binary shape wire without the JS-value boundary.
    fn parse_shape_binary_bytes(&self, entry: &str, input: &str) -> Result<Vec<u8>, JsValue> {
        self.artifact
            .parse_shape_binary(entry, input)
            .map_err(parg_error_to_js)
    }

    /// The applyBindings wire without the JS-value boundary: shape JSON
    /// in, bound-map JSON out. The export wraps this in JsString; the
    /// wasm-feature tests run it natively (the JS stubs panic off-wasm).
    fn apply_bindings_json(&self, entry: &str, shape_json: &str) -> Result<String, JsValue> {
        let shape = binding_shape_from_json(shape_json)?;
        let bound = self
            .artifact
            .apply_bindings(entry, &shape)
            .map_err(|e| JsValue::from_str(&e.to_string()))?;
        serde_json::to_string(&bound).map_err(|_| JsValue::from_str("Failed to serialize bindings"))
    }

    /// The parseAndBind wire without the JS-value boundary.
    fn parse_and_bind_json(&self, entry: &str, input: &str) -> Result<String, JsValue> {
        let bound = self
            .artifact
            .parse_and_bind(entry, input)
            .map_err(|e| JsValue::from_str(&e.to_string()))?;
        serde_json::to_string(&bound).map_err(|_| JsValue::from_str("Failed to serialize bindings"))
    }

    fn parse_shape_report(
        &self,
        entry: &str,
        input: &str,
        compatibility: &str,
        reporter: &str,
        max_call_depth: Option<usize>,
    ) -> Result<JsString, JsValue> {
        use crate::portable::parser::{FailureReporter, ParserCompatibility};
        let reporter = match reporter {
            "default" => FailureReporter::Default,
            "deepest" => FailureReporter::Deepest,
            _ => return Err(JsValue::from_str("unknown failure reporter")),
        };
        let policy = match compatibility {
            "strict" => ParserCompatibility::Strict,
            "parslet" => ParserCompatibility::Parslet,
            _ => return Err(JsValue::from_str("unknown parsing compatibility policy")),
        };
        let value = match self.artifact.parse_shape_with_call_depth(
            entry,
            input,
            policy,
            reporter,
            max_call_depth,
        ) {
            Ok(shape) => serde_json::json!({"ok": true, "shape": shape}),
            Err(error @ crate::parg::PargError::ParseWire { .. }) => {
                let ranked = match &error {
                    crate::parg::PargError::ParseWire { ranked, .. } => ranked.clone(),
                    _ => Vec::new(),
                };
                let diagnostic = error
                    .diagnostic()
                    .expect("a ParseWire error carries a diagnostic");
                serde_json::json!({"ok": false, "error": {
                    "offset": diagnostic.offset,
                    "ranked": ranked,
                    "code": diagnostic.code,
                    "line": diagnostic.line,
                    "column": diagnostic.column,
                    "expected": diagnostic.expected,
                    "rule_path": diagnostic.rule_path,
                    "message": diagnostic.message,
                    "severity": diagnostic.severity,
                }})
            }
            Err(crate::parg::PargError::RecursionLimitExceeded { depth, max_depth }) => {
                serde_json::json!({"ok": false, "error": {"category": "recursion_limit", "offset": null, "depth": depth, "max_depth": max_depth}})
            }
            Err(crate::parg::PargError::CallDepthLimitExceeded { depth, max_depth }) => {
                serde_json::json!({"ok": false, "error": {"category": "call_depth_limit", "offset": null, "depth": depth, "max_depth": max_depth}})
            }
            Err(error) => return Err(parg_error_to_js(error)),
        };
        serde_json::to_string(&value)
            .map(JsString::from)
            .map_err(|_| JsValue::from_str("Failed to serialize parse result"))
    }
}

/// Lower a JSON Schema (JSON text) to a checksummed PARG artifact (JSON
/// text): the browser-side MaskBench front door (rs#1227). A construct
/// outside the exact subset rejects naming the construct.
#[wasm_bindgen(js_name = jsonschemaToParg)]
pub fn jsonschema_to_parg(schema_json: &str) -> Result<String, JsValue> {
    crate::jsonschema::lower_to_json(schema_json).map_err(|e| JsValue::from_str(&e.to_string()))
}

/// Lower a regex (full-match semantics) to a checksummed PARG artifact
/// (JSON text).
#[wasm_bindgen(js_name = regexToParg)]
pub fn regex_to_parg(pattern: &str) -> Result<String, JsValue> {
    crate::jsonschema::lower_regex_to_json(pattern).map_err(|e| JsValue::from_str(&e.to_string()))
}

#[cfg(test)]
mod bindings_tests {
    use super::*;

    fn fixture() -> serde_json::Value {
        let text = include_str!("../../../tests/fixtures/parg_bindings.json");
        serde_json::from_str(text).expect("fixture is valid JSON")
    }

    /// #906 leg 1: the wasm tier replays the SAME fixture the in-process
    /// runtime and the Ruby tier pin — every non-empty case's bound map
    /// equals the recorded Ruby output through both wire helpers the
    /// `applyBindings` / `parseAndBind` exports wrap (the JS stubs panic
    /// off-wasm, so the native wasm-feature tests drive these).
    #[test]
    fn bindings_wire_replays_the_ruby_fixture() {
        for case in fixture()["cases"].as_array().unwrap() {
            if case["bound"]
                .as_object()
                .is_none_or(|bound| bound.is_empty())
            {
                continue; // grammars without bindings have nothing to compare
            }
            let envelope_text = serde_json::to_string(&case["envelope"]).unwrap();
            let artifact =
                PargArtifactJs::new(&envelope_text).expect("the envelope checksum verifies");
            let entry = case["entry"].as_str().unwrap();
            let shape_json = serde_json::to_string(&case["shape"]).unwrap();

            let bound = artifact
                .apply_bindings_json(entry, &shape_json)
                .expect("applyBindings succeeds");
            let bound: serde_json::Value = serde_json::from_str(&bound).expect("wire is JSON");
            assert_eq!(
                &bound, &case["bound"],
                "applyBindings diverges from Ruby for {} / {:?}",
                case["grammar"], case["input"]
            );

            let bound = artifact
                .parse_and_bind_json(entry, case["input"].as_str().unwrap())
                .expect("parseAndBind succeeds");
            let bound: serde_json::Value = serde_json::from_str(&bound).expect("wire is JSON");
            assert_eq!(
                &bound, &case["bound"],
                "parseAndBind diverges from Ruby for {}",
                case["grammar"]
            );
        }
    }

    /// rs#1189: the wasm tier's direct-JSON `parseShape` wire and its
    /// `parseShapeBinary` PSW1 door both carry the exact tree the value
    /// API returns, and the JSON text is byte-identical to the value
    /// serializer's.
    #[test]
    fn parse_shape_json_and_binary_wires_match_the_value_tree() {
        let cases = fixture();
        let envelope = serde_json::to_string(&cases["cases"][0]["envelope"]).unwrap();
        let artifact = PargArtifactJs::new(&envelope).expect("the envelope checksum verifies");
        let entry = cases["cases"][0]["entry"].as_str().unwrap();
        let mut checked = 0;
        for case in cases["cases"].as_array().unwrap() {
            if case["envelope"] != cases["cases"][0]["envelope"] {
                continue;
            }
            let Some(input) = case["input"].as_str() else {
                continue;
            };
            let Ok(value) = artifact.artifact.parse_shape(entry, input) else {
                continue;
            };
            let expected = serde_json::to_string(&value).unwrap();
            let json = artifact
                .parse_shape_json_string(entry, input)
                .expect("the direct JSON wire succeeds whenever parse_shape does");
            assert_eq!(
                json, expected,
                "direct JSON diverges from the value serializer"
            );
            let bytes = artifact
                .parse_shape_binary_bytes(entry, input)
                .expect("the binary wire succeeds whenever parse_shape does");
            let decoded = crate::parg::binary_wire::decode(&bytes)
                .expect("the wasm binary door emits a valid PSW1 wire");
            assert_eq!(decoded, value, "PSW1 decode diverges from the value tree");
            assert_eq!(
                serde_json::to_string(&decoded).unwrap(),
                expected,
                "PSW1 decode serializes differently from the value tree"
            );
            checked += 1;
        }
        assert!(
            checked > 0,
            "the fixture pinned at least one accepted input"
        );
    }

    /// rs#1209: the runtime envelope carries the construction members
    /// without the compile-time metadata the small envelope materializes,
    /// and the UTF-8 byte door emits the same PSW1 wire as the string
    /// door (success paths only — the JS stubs panic off-wasm).
    #[test]
    fn runtime_envelope_and_utf8_door_match_the_packed_load() {
        let cases = fixture();
        let envelope = serde_json::to_string(&cases["cases"][0]["envelope"]).unwrap();
        let packed = pack_artifact(&envelope).expect("packs");
        let artifact = packed_artifact_from_bytes(&packed).expect("the packed artifact loads");
        let runtime: serde_json::Value =
            serde_json::from_str(&artifact.runtime_envelope_json()).expect("JSON");
        let small: serde_json::Value =
            serde_json::from_str(&artifact.small_envelope_json()).expect("JSON");
        for field in ["lint", "source", "docs", "tests"] {
            assert!(
                small.get(field).is_some(),
                "the small envelope materializes {field}"
            );
            assert!(
                runtime.get(field).is_none(),
                "the runtime envelope keeps {field} in its lazy block"
            );
        }
        assert_eq!(runtime["entries"], small["entries"]);
        assert_eq!(runtime["checksum"], small["checksum"]);
        assert_eq!(artifact.source_text().as_deref(), small["source"].as_str());
        for case in cases["cases"].as_array().unwrap() {
            if case["envelope"] != cases["cases"][0]["envelope"] {
                continue;
            }
            let Some(input) = case["input"].as_str() else {
                continue;
            };
            let entry = case["entry"].as_str().unwrap();
            let Ok(by_str) = artifact.parse_shape_binary_bytes(entry, input) else {
                continue;
            };
            let by_bytes = artifact
                .parse_shape_binary_utf8(entry, input.as_bytes())
                .expect("the byte door succeeds whenever the string door does");
            assert_eq!(by_bytes, by_str, "the byte door emits the same PSW1 wire");
        }
    }
}

#[cfg(test)]
mod canonical_writer_tests {
    use super::*;

    /// #906 legs 2 and 3: the wasm tier carries the same canonical gate
    /// and writer, so the lutaml/lutaml#1577 INI identity holds through
    /// the `canonicalJson` / `canonicalSha256` / `renderTemplates` exports
    /// (the JS stubs panic off-wasm, so only the success paths run here;
    /// the rejections are the C ABI tier's tests).
    #[test]
    fn canonical_gate_and_writer_carry_the_pinned_identity() {
        const CANONICAL: &str = r#"{"sections":[{"name":"core"},{"name":"extra"}],"settings":[{"key":"name","value":"x"},{"key":"debug","value":"true"}]}"#;
        const TEMPLATES: &str = r#"{"sections":"[{name}]\n","settings":"{key} = {value}\n"}"#;

        assert_eq!(canonical_json_wasm(CANONICAL).unwrap(), CANONICAL);
        assert_eq!(
            canonical_sha256_wasm(CANONICAL).unwrap(),
            "1ae756ad64921bd8b26a7dbaa237bae4c8a6329b02bb6f86334830f90006b307"
        );
        assert_eq!(
            render_templates_wasm(CANONICAL, TEMPLATES).unwrap(),
            "[core]\n[extra]\nname = x\ndebug = true\n"
        );
    }
}

#[cfg(test)]
mod export_text_tests {
    use super::*;
    use crate::parg::export_text::TextFormat;

    /// The golden export fixture of parsanol-rs#902, verbatim -- the
    /// grammar every runtime's door pins the same bytes for.
    const GOLDEN: &str = r##"## The golden export fixture: docs, classes, fold, bounded and
## open repetitions, an optional, a choice, and a skip declaration.
grammar GoldenExport version "2.3.1" edition "v2" {
  ## ws = whitespace between tokens.
  ws = 1*( %x20 / %x09 )
  ## word = lowercase letters and digits, at least two.
  word = 2*( %x61-7A / %x30-39 )
  ## item = a word or a quoted span.
  item = word / %x22 *%x20-21 %x22
  ## mode = the case-insensitive keyword, one of off/on.
  mode = %i"on" / %i"off"
  ## row = items joined by commas, optionally followed by a bang.
  row = item *( "," item ) [ "!" ] mode

  skip = ws

  entry row: row
}
"##;

    /// The normative text export rides the wasm tier through the
    /// `exportText` export: the Rust tier's own bytes in both dialects, the
    /// envelope arriving as the JSON text `compileSource` hands over (the JS
    /// stubs panic off-wasm, so only the success paths run here; the
    /// refusals are the C ABI tier's tests).
    #[test]
    fn text_export_carries_the_rust_tiers_bytes() {
        let envelope_json = compile_source(GOLDEN).expect("the golden grammar compiles");
        let artifact = PargArtifact::from_json(&envelope_json).expect("the artifact loads");

        let abnf = export_text_wasm(&envelope_json, "abnf").unwrap();
        assert_eq!(
            abnf,
            artifact.export_text(TextFormat::Abnf).unwrap(),
            "the wasm tier renders the Rust tier's ABNF"
        );
        assert!(abnf.contains("; grammar: GoldenExport\n; version: 2.3.1\n"));
        assert!(abnf.contains("; mode = the case-insensitive keyword, one of off/on.\n"));
        assert!(abnf.contains("mode = %i\"on\" / %i\"off\"\n"));

        let ebnf = export_text_wasm(&envelope_json, "ebnf").unwrap();
        assert_eq!(
            ebnf,
            artifact.export_text(TextFormat::Ebnf).unwrap(),
            "the wasm tier renders the Rust tier's EBNF"
        );
        assert!(
            ebnf.contains("mode ::= ( \"O\" / \"o\" ) ( \"N\" / \"n\" ) | ( \"O\" / \"o\" ) ( \"F\" / \"f\" ) ( \"F\" / \"f\" )\n")
        );
    }
}

#[cfg(test)]
mod session_tests {
    use super::*;

    const JSON_ARTIFACT: &str = include_str!("../../../../benchmarks/published/json-artifact.json");
    const DOC0: &str = include_str!("../../../../benchmarks/published/corpora/json/doc0.json");
    const DOC0_TRACE: &str =
        include_str!("../../../../benchmarks/published/corpora/traces/doc0-trace.json");
    const STATE_FIXTURE: &str =
        include_str!("../../../tests/fixtures/pg/state_copy_eq_switch.json");

    fn open_json() -> (PargArtifactJs, PargSessionJs) {
        let artifact = PargArtifactJs::new(JSON_ARTIFACT).expect("artifact loads");
        let session = PargSessionJs::open(&artifact.artifact, "main").expect("session opens");
        (artifact, session)
    }

    fn splice(text: &str, pos: usize, del: usize, insert: &str) -> String {
        let mut next = String::with_capacity(text.len() + insert.len());
        next.push_str(&text[..pos]);
        next.push_str(insert);
        next.push_str(&text[pos + del..]);
        next
    }

    /// rs#1208: the session's edit path returns byte-identical JSON and
    /// PSW1 shape wires to a fresh parse after every edit of the doc0
    /// trace (200 edits), and the memo is reused across them.
    #[test]
    fn session_edits_match_fresh_shape_wires_across_the_doc0_trace() {
        let (artifact, mut session) = open_json();
        session.edit_native(0, 0, DOC0).expect("cold parse");
        assert_eq!(
            session.parse_shape_json_string().unwrap(),
            artifact.parse_shape_json_string("main", DOC0).unwrap(),
            "cold session JSON wire"
        );
        assert_eq!(
            session.parse_shape_binary_bytes().unwrap(),
            artifact.parse_shape_binary_bytes("main", DOC0).unwrap(),
            "cold session PSW1 wire"
        );

        let trace: serde_json::Value = serde_json::from_str(DOC0_TRACE).expect("trace parses");
        let mut text = DOC0.to_string();
        for (step, edit) in trace["edits"].as_array().unwrap().iter().enumerate() {
            let pos = edit["pos"].as_u64().unwrap() as usize;
            let del = edit["del"].as_u64().unwrap() as usize;
            let insert = edit["text"].as_str().unwrap();
            text = splice(&text, pos, del, insert);
            session
                .edit_native(pos, del, insert)
                .unwrap_or_else(|_| panic!("edit step {step}"));
            let stats = session.stats_value();
            assert_eq!(stats["mode"], "retained");
            assert_eq!(stats["reusable"], true);
            assert_eq!(stats["cold"], false, "edit step {step} ran cold");
            assert_eq!(
                session.parse_shape_json_string().unwrap(),
                artifact.parse_shape_json_string("main", &text).unwrap(),
                "JSON wire diverged at step {step}"
            );
            assert_eq!(
                session.parse_shape_binary_bytes().unwrap(),
                artifact.parse_shape_binary_bytes("main", &text).unwrap(),
                "PSW1 wire diverged at step {step}"
            );
        }
        let final_stats = session.stats_value();
        assert_eq!(
            text.len(),
            final_stats["input_len"].as_u64().unwrap() as usize
        );
        let spliced = final_stats["spliced_fastpath"].as_u64().unwrap()
            + final_stats["spliced_parses"].as_u64().unwrap()
            + final_stats["spliced_deep"].as_u64().unwrap();
        assert!(spliced > 100, "the session spliced {spliced}/200 edits");
    }

    /// rs#1208: edit offsets are JavaScript string indexes (UTF-16 code
    /// units): non-ASCII text maps through char boundaries, a span inside
    /// a surrogate pair is refused, and post-edit trees match a fresh
    /// parse.
    #[test]
    fn session_utf16_edit_coordinates_on_non_ascii_text() {
        let (artifact, mut session) = open_json();
        let mut emoji_session =
            PargSessionJs::open(&artifact.artifact, "main").expect("session opens");
        let doc = r#"{"é": "😀x", "b": [1, 2]}"#;
        session.edit_native(0, 0, doc).expect("seed");
        // "😀" is at UTF-16 index 7, occupying two units: replace it.
        session.edit_native(7, 2, "z").expect("replace emoji");
        let after = r#"{"é": "zx", "b": [1, 2]}"#;
        assert_eq!(
            session.parse_shape_json_string().unwrap(),
            artifact.parse_shape_json_string("main", after).unwrap()
        );
        // "é" is one UTF-16 unit at index 2 (two UTF-8 bytes): replace it.
        session.edit_native(2, 1, "e").expect("replace e-acute");
        let after = r#"{"e": "zx", "b": [1, 2]}"#;
        assert_eq!(
            session.parse_shape_binary_bytes().unwrap(),
            artifact.parse_shape_binary_bytes("main", after).unwrap()
        );
        // A span inside the surrogate pair is refused and changes nothing.
        emoji_session
            .edit_native(0, 0, r#""😀""#)
            .expect("seed emoji");
        let err = emoji_session.edit_native(2, 1, "x").unwrap_err();
        assert!(matches!(&err, SessionError::Message(m) if m.contains("out of range")));
        assert_eq!(
            emoji_session.parse_shape_json_string().unwrap(),
            artifact.parse_shape_json_string("main", r#""😀""#).unwrap()
        );
        emoji_session.edit_native(1, 2, "z").expect("replace emoji");
        assert_eq!(
            emoji_session.parse_shape_json_string().unwrap(),
            artifact.parse_shape_json_string("main", r#""z""#).unwrap()
        );
    }

    /// rs#1208: an edit span past the text is refused without changing the
    /// session; a syntax failure throws and the next edit re-seeds from a
    /// cold parse.
    #[test]
    fn session_validation_and_recovery_after_invalid_text() {
        let (artifact, mut session) = open_json();
        let err = session.edit_native(5, 0, "x").unwrap_err();
        assert!(matches!(&err, SessionError::Message(m) if m.contains("out of range")));
        session.edit_native(0, 0, r#"{"a":1}"#).expect("seed");
        let first = session.stats_value();
        assert_eq!(first["mode"], "retained");
        assert_eq!(first["reusable"], true);
        assert_eq!(first["cold"], true);
        assert_eq!(first["input_len"], 7);

        // Insert before the closing brace: invalid JSON {"a":1x}.
        let err = session.edit_native(6, 0, "x").unwrap_err();
        assert!(matches!(&err, SessionError::Message(m) if m.starts_with("Parse error:")));
        assert_eq!(session.stats_value()["input_len"], 8);
        // Deleting the stray byte recovers.
        session.edit_native(6, 1, "").expect("recover");
        assert_eq!(
            session.parse_shape_json_string().unwrap(),
            artifact
                .parse_shape_json_string("main", r#"{"a":1}"#)
                .unwrap()
        );
        // A second edit after a tree is incremental (not cold).
        session.edit_native(5, 0, "2").expect("incremental edit");
        let stats = session.stats_value();
        assert_eq!(stats["cold"], false);
        assert_eq!(stats["input_len"], 8);
        assert_eq!(
            session.parse_shape_json_string().unwrap(),
            artifact
                .parse_shape_json_string("main", r#"{"a":21}"#)
                .unwrap()
        );
    }

    /// rs#1208: an entry grammar with state atoms opens a retained
    /// session too (the walker carries state atoms; the dynamic filter
    /// keeps reuse sound), and the shape doors match a fresh parse.
    #[test]
    fn session_serves_state_atom_grammars() {
        let artifact = PargArtifactJs::new(STATE_FIXTURE).expect("state fixture loads");
        let mut session =
            PargSessionJs::open(&artifact.artifact, "main").expect("state session opens");
        assert_eq!(session.stats_value()["mode"], "retained");
        assert_eq!(session.stats_value()["reusable"], true);
        session.edit_native(0, 0, "a").expect("seed");
        assert_eq!(
            session.parse_shape_json_string().unwrap(),
            artifact.parse_shape_json_string("main", "a").unwrap()
        );
        assert_eq!(
            session.parse_shape_binary_bytes().unwrap(),
            artifact.parse_shape_binary_bytes("main", "a").unwrap()
        );
        assert!(session.edit_native(0, 1, "b").is_err());
        session.edit_native(0, 1, "a").expect("recover");
        assert_eq!(
            session.parse_shape_json_string().unwrap(),
            artifact.parse_shape_json_string("main", "a").unwrap()
        );
    }

    /// The ascii-state-match artifact (the same tag grammar
    /// `tests/state_match_ascii.rs` builds): the retained walker does
    /// not carry the ascii policy, so the session keeps the artifact's
    /// own parse path with the same tree and error surface.
    fn ascii_state_artifact() -> String {
        use crate::portable::Atom;
        let mut g = Grammar::new();
        let root = g.add_atom(Atom::Str {
            pattern: String::new(),
        });
        let open = g.add_atom(Atom::Str {
            pattern: "<".into(),
        });
        let name = g.add_atom(Atom::Re {
            pattern: "[A-Za-z][A-Za-z0-9:._-]*".into(),
        });
        let capture = g.add_atom(Atom::Capture {
            name: "tag".into(),
            atom: name,
        });
        let end = g.add_atom(Atom::Str {
            pattern: ">".into(),
        });
        let text = g.add_atom(Atom::Str {
            pattern: "x".into(),
        });
        let child = g.add_atom(Atom::Alternative {
            atoms: vec![root, text],
        });
        let body = g.add_atom(Atom::Repetition {
            atom: child,
            min: 0,
            max: None,
            tag: Default::default(),
        });
        let close = g.add_atom(Atom::Str {
            pattern: "</".into(),
        });
        let compare = g.add_atom(Atom::StateMatch { slot: "tag".into() });
        let sequence = g.add_atom(Atom::Sequence {
            atoms: vec![open, capture, end, body, close, compare, end],
        });
        g.atoms[root] = Atom::Scope { atom: sequence };
        g.root = root;
        let mut grammar = serde_json::to_value(g).unwrap();
        let payload = grammar["atoms"][compare]["StateMatch"].take();
        grammar["atoms"][compare] = serde_json::json!({ "StateMatchAscii": payload });
        let mut value = serde_json::json!({
            "shape": "parsanol-tree/v2",
            "edition": 2,
            "grammar": "StateAsciiSourceProbe",
            "entries": { "main": { "root": "main", "grammar": grammar, "bindings": [] } },
            "tests": [],
        });
        value["checksum"] = crate::parg::checksum_hex(&value).unwrap().into();
        value.to_string()
    }

    #[test]
    fn session_falls_back_for_ascii_state_match_entries() {
        let text = ascii_state_artifact();
        let artifact = PargArtifactJs::new(&text).expect("ascii artifact loads");
        let mut session = PargSessionJs::open(&artifact.artifact, "main").expect("session opens");
        assert_eq!(session.stats_value()["mode"], "fallback");
        assert_eq!(session.stats_value()["reusable"], false);
        session.edit_native(0, 0, "<Tag>x</tAG>").expect("seed");
        assert_eq!(
            session.parse_shape_binary_bytes().unwrap(),
            artifact
                .parse_shape_binary_bytes("main", "<Tag>x</tAG>")
                .unwrap()
        );
        session.edit_native(6, 0, "x").expect("edit");
        assert_eq!(
            session.parse_shape_json_string().unwrap(),
            artifact
                .parse_shape_json_string("main", "<Tag>xx</tAG>")
                .unwrap()
        );
        assert!(session.edit_native(6, 0, "q").is_err());
        session.edit_native(6, 1, "").expect("recover");
        assert_eq!(
            session.parse_shape_json_string().unwrap(),
            artifact
                .parse_shape_json_string("main", "<Tag>xx</tAG>")
                .unwrap()
        );
    }

    #[test]
    fn utf16_span_maps_ascii_and_non_ascii() {
        assert_eq!(utf16_span_to_bytes("abc", 1, 1), Some((1, 2)));
        assert_eq!(utf16_span_to_bytes("abc", 3, 0), Some((3, 3)));
        assert_eq!(utf16_span_to_bytes("abc", 4, 0), None);
        assert_eq!(utf16_span_to_bytes("aé", 1, 1), Some((1, 3)));
        assert_eq!(utf16_span_to_bytes("a😀b", 1, 2), Some((1, 5)));
        assert_eq!(utf16_span_to_bytes("a😀b", 2, 1), None);
        assert_eq!(utf16_span_to_bytes("a😀b", 3, 1), Some((5, 6)));
        assert_eq!(utf16_span_to_bytes("", 0, 0), Some((0, 0)));
        assert_eq!(utf16_span_to_bytes("é", 0, 1), Some((0, 2)));
        assert_eq!(utf16_span_to_bytes("é", 1, 0), Some((2, 2)));
    }
}
