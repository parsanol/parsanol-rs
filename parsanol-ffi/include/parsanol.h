/*
 * parsanol — the C ABI for PARG artifacts.
 *
 * One cdylib (`libparsanol.{so,dylib,dll}`), every consumer: this is the
 * same binary the Ruby ffi tier ships, and the same wire every runtime
 * parses with. All strings are UTF-8; returned strings are owned by the
 * caller and released with `parsanol_parg_free` unless marked static.
 *
 * See examples/parg_parse.c for a working consumer.
 */
#ifndef PARSANOL_H
#define PARSANOL_H

#include <stddef.h>

#ifdef __cplusplus
extern "C" {
#endif

/* Static version string (e.g. "0.18.19"). Never freed. */
const char *parsanol_version(void);

/* Static error text for the last failing call. Never freed. */
const char *parsanol_c_last_error(void);

/* -------------------------------------------------------------------------
 * PARG artifact ABI: strict parse, failure wire, recovery.
 *
 * `envelope_json` is a full parsanol-tree/v2 artifact (checksum-verified
 * here). `entry` selects the entry point (NULL = the artifact's default).
 * ------------------------------------------------------------------------- */

/* Shaped tree JSON on success (owned; parsanol_parg_free), NULL when the
 * input is rejected — call parsanol_parg_error for the failure wire. */
char *parsanol_parg_parse(const char *grammar_or_envelope_json,
                          const char *input);

/* Failure-wire JSON (owned; parsanol_parg_free): {offset, ranked}. */
char *parsanol_parg_error(const char *grammar_or_envelope_json,
                          const char *input);

/* Recovery envelope JSON (owned; parsanol_parg_free), never fails hard:
 *   success  -> {ok: true, shape: <tree>}
 *   failure  -> {ok: false, partial, error, resyncs, captures,
 *                consumed_upto}
 * Byte-identical to the wasm `parseShapeRecovering` wire, including the
 * spans of declared `resync` policies. */
char *parsanol_parg_parse_recovering(const char *envelope_json,
                                     const char *entry,
                                     const char *input);

/* -------------------------------------------------------------------------
 * Bindings ABI (issue #906, leg 1): parse AND apply an entry's bindings.
 * The bound attribute map crosses as owned JSON text -- the same wire the
 * shaped tree uses, and the same map the wasm `parseAndBind` /
 * `applyBindings` exports render -- so every runtime turns a parse into
 * its attribute model from one artifact. NULL and sets the last error on
 * rejection or error; free a non-NULL result with parsanol_parg_free.
 * `entry` may be NULL for the artifact's default entry.
 * ------------------------------------------------------------------------- */

/* Parses `input` against `envelope_json` (checksum-verified here) and
 * applies the entry's bindings: the bound map as JSON text (owned;
 * parsanol_parg_free). */
char *parsanol_parg_parse_and_bind(const char *envelope_json,
                                   const char *entry,
                                   const char *input);

/* Applies the entry's bindings to an ALREADY parsed parsanol-shape
 * tree (`shape_json`, what parsanol_parg_parse returns): the bound map
 * as JSON text (owned; parsanol_parg_free). The shape may be deep: the
 * decoder carries the same explicit structural budget (512 containers)
 * as the wasm `applyBindings` export. */
char *parsanol_parg_apply_bindings(const char *envelope_json,
                                   const char *entry,
                                   const char *shape_json);

/* The parse-and-bind of a LOADED packed artifact (the
 * parsanol_parg_artifact_load handle): the prepared-artifact path of
 * the bindings ABI. Same wire and ownership as
 * parsanol_parg_parse_and_bind. */
char *parsanol_parg_artifact_parse_and_bind(const void *artifact,
                                            const char *entry,
                                            const char *input);

/* The recovery door of a LOADED packed artifact: the prepared-artifact
 * path of parsanol_parg_parse_recovering — the artifact's checksum ran at
 * load, so recovering many inputs re-verifies nothing. Byte-identical
 * envelope and same ownership; `entry` may be NULL for the default. NULL and
 * sets the last error only on an artifact or entry error (bad input is the
 * {ok: false, ...} wire, never NULL). */
char *parsanol_parg_artifact_parse_recovering(const void *artifact,
                                              const char *entry,
                                              const char *input);

/* The compatibility door of a LOADED packed artifact: the prepared-artifact
 * path of parsanol_parg_parse_with_reporter. `compatibility` names the
 * policy — "strict" (the default, and what NULL selects) or "parslet" — and
 * the envelope is byte-identical to parsanol_parg_parse_with_compatibility
 * for the same policy: {ok: true, shape} on acceptance, {ok: false, error}
 * on a rejection or a typed abort. `entry` may be NULL for the default. An
 * unknown policy, or an artifact/entry error, is NULL with the reason in the
 * last error. */
char *parsanol_parg_artifact_parse_with_compatibility(const void *artifact,
                                                     const char *entry,
                                                     const char *input,
                                                     const char *compatibility);

/* -------------------------------------------------------------------------
 * Canonical gate and reverse writer (issue #906, legs 2 and 3). A value
 * map crosses as JSON text, so a runtime needs no port of either half.
 * NULL and sets the last error on error; free a non-NULL result with
 * parsanol_parg_free.
 * ------------------------------------------------------------------------- */

/* RFC 8785 (JCS) canonical JSON of one JSON value: object keys sorted by
 * UTF-16 code unit at every depth, no whitespace, floats in the
 * ECMAScript spelling. The cross-runtime canonical form -- NOT the
 * artifact checksum's canonicalization. */
char *parsanol_parg_canonical_json(const char *value_json);

/* Lowercase hex sha256 of parsanol_parg_canonical_json: the canonical
 * gate a runtime checks its own value map against. */
char *parsanol_parg_canonical_sha256(const char *value_json);

/* The reverse writer: `values_json` (a JSON object) rendered through the
 * emission templates keyed by its attributes (`templates_json`, the
 * object {"attribute": "{field} ..."}), in the value map's own order. A
 * value with no template, or a template naming an absent field, is NULL
 * with the reason in the last error -- a value is never dropped
 * silently. */
char *parsanol_parg_render_templates(const char *values_json,
                                     const char *templates_json);

/* -------------------------------------------------------------------------
 * Normative text export (parsanol-rs#902). NULL and sets the last error on
 * error; free a non-NULL result with parsanol_parg_free.
 * ------------------------------------------------------------------------- */

/* The normative grammar text of an artifact envelope: `format` is "abnf"
 * (RFC 5234 with RFC 7405 %i/%s strings) or "ebnf" (the W3C XML notation) --
 * the document published beside the artifact, carrying its "##" doc comments
 * and a header pinning the artifact checksum. A pure function of the envelope
 * as given (no checksum verification here). A construct no dialect spells is
 * NULL with the construct named in the last error -- never silently
 * dropped. */
char *parsanol_parg_export_text(const char *envelope_json, const char *format);

/* Frees any string returned by the parsanol_parg_* functions. */
void parsanol_parg_free(char *ptr);

/* Prepared-grammar ABI (decode once, parse many): a caller that parses
 * many inputs against one grammar hands the grammar wire to
 * parsanol_parg_parse on every call, so the engine decodes and analyzes
 * it every time. `grammar_json` is a portable grammar (an artifact
 * entry's `grammar` object), not an artifact envelope. Returns an owned
 * handle, or NULL and sets the last error. The handle is read-only and
 * may be shared between threads. */
void *parsanol_parg_grammar_prepare(const char *grammar_json);

/* Same results and ownership as parsanol_parg_parse. `prepared` must
 * come from parsanol_parg_grammar_prepare and stay alive. */
char *parsanol_parg_parse_prepared(const void *prepared, const char *input);

/* Same results and ownership as parsanol_parg_error. */
char *parsanol_parg_error_prepared(const void *prepared, const char *input);

/* The binary shaped-tree wire (PSW1, rs#1172): the same shaped tree as
 * parsanol_parg_parse / parsanol_parg_parse_prepared, as typed tokens
 * with per-wire key/string/shape tables (layout documented in
 * parsanol/src/parg/binary_wire.rs). Returns an owned buffer of *out_len
 * bytes (free with parsanol_parg_binary_free), or NULL when the input is
 * rejected or the call errors (the latter sets the last error). The JSON
 * wire stays the default for existing callers. */
unsigned char *parsanol_parg_parse_binary(const char *grammar_or_envelope_json,
                                          const char *input, size_t *out_len);
unsigned char *parsanol_parg_parse_prepared_binary(const void *prepared,
                                                   const char *input,
                                                   size_t *out_len);

/* Frees a buffer from parsanol_parg_parse_binary or
 * parsanol_parg_parse_prepared_binary, exactly once, with the length it
 * reported. */
void parsanol_parg_binary_free(unsigned char *bytes, size_t len);

/* Frees a handle from parsanol_parg_grammar_prepare, exactly once. */
void parsanol_parg_grammar_free(void *prepared);

/* -------------------------------------------------------------------------
 * Packed artifacts (format v2). A JSON artifact is NUL-free text and
 * travels through the functions above; a packed artifact is bytes with
 * one digest over them. A load verifies the digest and decodes only the
 * small envelope -- an entry's grammar decodes when it is prepared.
 * ------------------------------------------------------------------------- */

/* Load a packed artifact once (verified): an owned handle, or NULL and
 * sets the last error. */
void *parsanol_parg_artifact_load(const unsigned char *bytes, size_t len);

/* Frees a handle from parsanol_parg_artifact_load, exactly once. */
void parsanol_parg_artifact_free(void *artifact);

/* Prepares one entry of a loaded packed artifact: an owned handle for
 * the prepared ABI above, or NULL and sets the last error. */
void *parsanol_parg_artifact_prepare(const void *artifact, const char *entry);

/* The envelope WITHOUT the entry grammar bodies, as JSON text (owned;
 * parsanol_parg_free): the scalars, the entries' roots and bindings, the
 * preprocess steps and tables, the tests -- what a runtime needs at
 * construction. NULL and sets the last error on failure. */
char *parsanol_parg_artifact_small_envelope_json(const void *artifact);

/* The WHOLE envelope as JSON text (owned; parsanol_parg_free); on a
 * packed artifact every entry's grammar body decodes here. NULL and sets
 * the last error on failure. */
char *parsanol_parg_artifact_envelope_json(const void *artifact);

/* Verifies `artifact_json` (a JSON artifact) with the JSON load's own
 * tiers, then packs it. Returns an owned buffer of *out_len bytes, or
 * NULL and sets the last error. */
unsigned char *parsanol_parg_pack(const char *artifact_json, size_t *out_len);

/* Frees a buffer from parsanol_parg_pack, exactly once, with the length
 * it reported. */
void parsanol_parg_pack_free(unsigned char *bytes, size_t len);

/* -------------------------------------------------------------------------
 * Batch ABI (register once, parse many): results cross the boundary as a
 * flat u64 array decoded by the caller (the Ruby ffi tier's format).
 * ------------------------------------------------------------------------- */

unsigned long long parsanol_c_register(const char *grammar_json);
int parsanol_c_release(unsigned long long handle);
long long parsanol_c_parse(unsigned long long handle, const char *input,
                           long long *out, long long out_len);
long long parsanol_c_parse_len(unsigned long long handle, const char *input,
                               size_t input_len, long long *out,
                               long long out_len);

/* -------------------------------------------------------------------------
 * Edit-aware bytecode-VM parse sessions (parsanol-ruby#809, rs#1155): the
 * session carries the VM's rule-call memo and arena across edits. The
 * grammar must compile to a static VM program that makes no host
 * callbacks; otherwise parsanol_c_vm_session_new returns 0 with the
 * last error "grammar has no static VM program". A compiled program
 * outside the reusable class (lookbehind, LR-table runs) still opens a
 * session whose edits cold-parse (stats cell 9 `reusable` is 0).
 * ------------------------------------------------------------------------- */

/* 0 on failure with the last error set. */
unsigned long long parsanol_c_vm_session_new(const char *grammar_json);

/* edit_offset < 0: cold parse (first call); otherwise the edit
 * (offset, old_length, new_length) since the previous call. Same return
 * contract as parsanol_c_parse_len; a `-needed` retry copies the held
 * batch out without re-parsing or re-applying the edit. */
long long parsanol_c_vm_session_parse(unsigned long long handle,
                                      const char *input, size_t input_len,
                                      long long edit_offset,
                                      long long old_length,
                                      long long new_length, long long *out,
                                      size_t out_cap);

/* 1 when a handle was removed, 0 otherwise. */
int parsanol_c_vm_session_release(unsigned long long handle);

/* Counters of the most recent parse: [hits, misses, stores, entries,
 * kept_prefix, shifted_suffix, dropped, cold, compacted, reusable,
 * memo_len, input_len, compactions, last_derive_us].
 * Returns 14, 0 for an unknown handle, or -14 when out_cap < 14. */
long long parsanol_c_vm_session_stats(unsigned long long handle,
                                      long long *out, size_t out_cap);

/* JSON Schema (JSON text) to a checksummed PARG artifact (JSON text):
 * the MaskBench front door (rs#1227). The returned artifact loads with
 * parsanol_mask_open (entry NULL) or parsanol_parg_artifact_load and
 * parses in every runtime; release with parsanol_parg_free. A construct
 * outside the exact lowering subset returns NULL with
 * parsanol_c_last_error naming the construct and schema path. */
char *parsanol_jsonschema_to_parg(const char *schema_json);

/* Regex (full-match semantics) to a checksummed PARG artifact (JSON
 * text) whose main entry matches the pattern's whole-string language.
 * Same ownership and error contract as parsanol_jsonschema_to_parg. */
char *parsanol_regex_to_parg(const char *pattern);

#ifdef __cplusplus
} /* extern "C" */
#endif

#endif /* PARSANOL_H */
