//! #1104: a not/and predicate (`!( X )` / `&( X )`) evaluates `X` and
//! discards the result — nothing `X` did may survive, including its
//! state-slot writes. A `StateSwitch` reached from inside a guard writes
//! its slot through its arm (the ANTLR converter lowers lexer modes into
//! PARG state slots, parsanol/grammars#57), so every lowered grammar
//! guarding a mode dispatcher with `!( dispatcher )` depends on this.
//!
//! These specs run the converter's own lowering shape through the PARG
//! frontend (the `state` declaration, the `switch` dispatcher, the
//! per-mode producer helpers whose `set` follows the match) so the
//! contract is pinned on the grammar text a re-bake produces, not only on
//! hand-built atoms (the `--lib` `state_tests` carry those).

use parsanol::parg::frontend::compile::{self, Tables};
use parsanol::parg::frontend::parser;
use parsanol::portable::parser::ParserCompatibility;
use parsanol::portable::{AstArena, Grammar, PortableParser};

fn compile_entry(source: &str, entry: &str) -> Grammar {
    let (parsed, mode, glue_rules, state_decls) =
        parser::parse_grammar_with_state(source).expect("the grammar parses");
    compile::compile_entry_mode_glue_state(
        &parsed.document,
        entry,
        &Tables::default(),
        &parsed.atomic_rules,
        mode.as_deref(),
        &glue_rules,
        &state_decls,
    )
    .expect("the entry compiles")
}

fn parse(
    g: &Grammar,
    input: &str,
) -> Result<parsanol::portable::AstNode, parsanol::portable::ParseError> {
    let mut arena = AstArena::new();
    PortableParser::new(g, input, &mut arena).parse()
}

/// Parse and read one state slot as the parse left it.
fn parse_and_read_slot(
    g: &Grammar,
    input: &str,
    slot: &str,
) -> (
    Result<parsanol::portable::AstNode, parsanol::portable::ParseError>,
    Option<String>,
) {
    let mut arena = AstArena::new();
    let mut p = PortableParser::new(g, input, &mut arena);
    let result = p.parse();
    let value = p
        .capture_state()
        .get(slot)
        .and_then(|v| v.state_text(input))
        .map(|t| t.into_owned());
    (result, value)
}

// The converter's lowering, in miniature (the yara `alt` loop shape): a
// mode dispatcher with two arms (`RP`) whose producers write the mode
// slot after matching, and the loop-exit guard `!( RP )` ahead of the
// real `RP` reference.
//
// On `)` the guard's probe of `RP` matches through the DEFAULT_MODE arm
// (writing the slot); the real `RP` call that follows must still
// dispatch on the pre-guard mode. With the leak it takes the STR arm
// (`"!"`) and the parse fails.
const MODE_DISPATCHER_GUARD: &str = concat!(
    "grammar GuardedDispatcher version \"1.0.0\" edition 2 {\n",
    "  state __antlr_mode: string\n",
    "  entry main: main\n",
    "  main = ( set __antlr_mode = \"DEFAULT_MODE\" ) *( !( RP ) WORD ) RP\n",
    "  atomic RP__raw = \")\"\n",
    "  atomic RP__m0 = ( RP__raw ) set __antlr_mode = \"STR\"\n",
    "  atomic RP__m1 = ( \"!\" ) set __antlr_mode = \"DEFAULT_MODE\"\n",
    "  atomic WORD__raw = \"w\"\n",
    "  atomic WORD__m0 = ( WORD__raw )\n",
    "  WORD = switch __antlr_mode { \"DEFAULT_MODE\" -> WORD__m0 }\n",
    "  RP = switch __antlr_mode { \"DEFAULT_MODE\" -> RP__m0 \"STR\" -> RP__m1 }\n",
    "}\n",
);

#[test]
fn converter_lowered_mode_dispatcher_guard_keeps_the_pre_guard_mode() {
    let g = compile_entry(MODE_DISPATCHER_GUARD, "main");
    // No iteration: the guard probes `RP` at the close itself.
    parse(&g, ")").expect("the real RP must dispatch on the pre-guard mode");
    // Several guarded iterations, then the close.
    let (result, mode) = parse_and_read_slot(&g, "www)", "__antlr_mode");
    result.expect("every iteration's guard must leave the mode alone");
    assert_eq!(
        mode.as_deref(),
        Some("STR"),
        "the real close's transition is the only surviving mode write"
    );

    // The same contract under the packrat compatibility policy.
    let mut arena = AstArena::new();
    let mut p = PortableParser::new(&g, "www)", &mut arena);
    p.set_compatibility(ParserCompatibility::Parslet)
        .expect("parslet compatibility applies");
    assert!(
        p.parse().is_ok(),
        "the guard must not leak the dispatcher's slot under Parslet memo ordering"
    );
}

// The probe matches (`X` succeeds, so `!( X )` fails): the slot must
// read back the pre-guard value on the failure exit too. The guard's
// failure is recovered by an alternative that reads the slot.
#[test]
fn not_predicate_restores_the_slot_when_the_probe_matches() {
    let source = concat!(
        "grammar ProbeMatches version \"1.0.0\" edition 2 {\n",
        "  state m: string\n",
        "  entry main: main\n",
        "  main = ( set m = \"A\" ) ( ( !( D ) \"a\" ) / ( ( eq m = \"A\" ) \"a\" ) )\n",
        "  atomic D__m0 = ( \"a\" ) set m = \"B\"\n",
        "  D = switch m { \"A\" -> D__m0 }\n",
        "}\n",
    );
    let g = compile_entry(source, "main");
    let (result, slot) = parse_and_read_slot(&g, "a", "m");
    result.expect("the recovery branch must find the pre-guard slot value");
    assert_eq!(
        slot.as_deref(),
        Some("A"),
        "the guard's arm write (m:=B) must not survive !(dispatcher)"
    );
}

// The probe writes and then fails (`X` fails, so `!( X )` succeeds):
// the guard's success exit restores the slot as well.
#[test]
fn not_predicate_restores_the_slot_when_the_probe_fails() {
    let source = concat!(
        "grammar ProbeFails version \"1.0.0\" edition 2 {\n",
        "  state m: string\n",
        "  entry main: main\n",
        "  main = ( set m = \"A\" ) !( D ) \"b\" ( eq m = \"A\" )\n",
        "  atomic D__m0 = ( set m = \"B\" ) ( \"a\" )\n",
        "  D = switch m { \"A\" -> D__m0 }\n",
        "}\n",
    );
    let g = compile_entry(source, "main");
    let (result, slot) = parse_and_read_slot(&g, "b", "m");
    result.expect("X fails -> !(X) succeeds; the slot must still be A");
    assert_eq!(slot.as_deref(), Some("A"));
}

// The and-predicate has the same contract on its success path.
#[test]
fn and_predicate_restores_the_slot() {
    let source = concat!(
        "grammar AndProbe version \"1.0.0\" edition 2 {\n",
        "  state m: string\n",
        "  entry main: main\n",
        "  main = ( set m = \"A\" ) &( D ) \"a\" ( eq m = \"A\" )\n",
        "  atomic D__m0 = ( \"a\" ) set m = \"B\"\n",
        "  D = switch m { \"A\" -> D__m0 }\n",
        "}\n",
    );
    let g = compile_entry(source, "main");
    let (result, slot) = parse_and_read_slot(&g, "a", "m");
    result.expect("&(X) succeeds; the slot must still be A");
    assert_eq!(slot.as_deref(), Some("A"));
}

// The artifact tier runs the same contract: a compiled envelope loaded
// through `PargArtifact` parses the guarded dispatcher identically.
#[test]
fn artifact_tier_parses_the_guarded_dispatcher() {
    let envelope = parsanol::parg::frontend::envelope::compile_source(MODE_DISPATCHER_GUARD)
        .unwrap_or_else(|err| panic!("grammar compiles: {err}"));
    let json = serde_json::to_string(&envelope).expect("serializes");
    let artifact = parsanol::PargArtifact::from_json(&json).expect("the envelope loads");
    artifact
        .parse_shape("main", ")")
        .expect("the real RP must dispatch on the pre-guard mode");
    artifact
        .parse_shape("main", "www)")
        .expect("every iteration's guard must leave the mode alone");
}
