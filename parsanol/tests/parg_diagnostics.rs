//! Cross-runtime structured-diagnostics parity (rs#1010 / parsanol-ruby#646).
//!
//! One shared fixture drives the Rust artifact path (PARG `ParseWire`),
//! the PARG `parse_diagnostic` API, the tree-walker parser, and the
//! bytecode VM. The Ruby spec
//! (`spec/parsanol/parg/structured_diagnostics_spec.rb`) reads the
//! identical mirrored fixture, so any divergence in code/offset/line/
//! column/expected/rule_path fails here or there.

use parsanol::parg::frontend::envelope::compile_source;
use parsanol::parg::PargArtifact;
use parsanol::portable::bytecode::{compile_bytecode, parse_with_vm_structured};
use parsanol::portable::diagnostic::ParseDiagnostic;
use parsanol::portable::{AstArena, PortableParser};
use serde_json::Value;

fn fixture() -> Value {
    serde_json::from_str(include_str!("fixtures/parg_diagnostics_parity.json"))
        .expect("the shared diagnostics fixture is valid JSON")
}

#[test]
fn rust_walker_artifact_and_vm_match_the_shared_diagnostics_fixture() {
    let fixture = fixture();
    let source = fixture["source"].as_str().expect("fixture source");
    let entry = fixture["entry"].as_str().expect("fixture entry");
    let envelope = compile_source(source).expect("the fixture grammar compiles");
    let artifact = PargArtifact::from_json(&serde_json::to_string(&envelope).unwrap())
        .expect("the compiled envelope verifies");
    let grammar = artifact.grammar(entry).expect("entry grammar");
    let table = artifact
        .rule_name_table(entry)
        .expect("the source recompile recovers rule names");
    let program = compile_bytecode(grammar.clone()).expect("the VM compiles the fixture grammar");

    for case in fixture["cases"].as_array().expect("cases") {
        let name = case["name"].as_str().unwrap_or("case");
        let input = case["input"].as_str().expect("input");
        let expected: ParseDiagnostic = serde_json::from_value(case["diagnostic"].clone())
            .expect("fixture diagnostic deserializes");

        // 1. The PARG artifact wire (`ParseWire` carries the diagnostic).
        let error = artifact
            .parse_shape(entry, input)
            .expect_err("fixture input is rejected");
        let wire_diag = error
            .diagnostic()
            .expect("ParseWire carries a structured diagnostic");
        assert_eq!(wire_diag, expected, "ParseWire diverged for {name}");

        // 2. The dedicated structured-diagnostics API.
        let api_diag = artifact
            .parse_diagnostic(entry, input)
            .expect("artifact is valid")
            .expect("parse fails");
        assert_eq!(api_diag, expected, "parse_diagnostic diverged for {name}");

        // 3. The tree-walker parser itself.
        let mut arena = AstArena::for_input(input.len().max(1 << 16));
        let mut parser = PortableParser::new(&grammar, input, &mut arena);
        parser.set_rule_names(table.clone());
        let outcome = parser.parse();
        assert!(outcome.is_err(), "walker accepted {name}");
        let walker_diag = parser.structured_diagnostic(outcome.as_ref().unwrap_err());
        assert_eq!(walker_diag, expected, "walker diverged for {name}");

        // 4. The bytecode VM (same fields, same rule path). The VM's
        // root can match a prefix, in which case its diagnostic comes
        // from the deepest failure wire (or trailing_input).
        let mut arena = AstArena::for_input(input.len().max(1 << 16));
        let (_vm_result, vm_diag) =
            parse_with_vm_structured(&program, input, &mut arena, Some(table.clone()));
        let vm_diag = vm_diag.expect("VM structured diagnostic");
        assert_eq!(vm_diag, expected, "VM diverged for {name}");
    }
}

#[test]
fn success_paths_have_no_diagnostic_and_parse_diagnostic_is_none() {
    let fixture = fixture();
    let envelope = compile_source(fixture["source"].as_str().unwrap()).unwrap();
    let artifact = PargArtifact::from_json(&serde_json::to_string(&envelope).unwrap()).unwrap();
    let entry = fixture["entry"].as_str().unwrap();
    assert!(artifact.parse_diagnostic(entry, "xy:;").unwrap().is_none());
}

#[test]
fn abort_and_trailing_codes_are_structured() {
    // Root matched a prefix: the trailing-input diagnostic carries the
    // dedicated code and the `end of input` expectation.
    let trailing = ParseDiagnostic::from_parse_error(
        &parsanol::portable::ParseError::Incomplete {
            expected: 2,
            actual: 1,
        },
        "aa",
        None,
        vec!["a".to_string()],
    );
    assert_eq!(trailing.code, "trailing_input");
    assert_eq!(trailing.offset, 1);
    assert_eq!(trailing.expected, vec!["end of input".to_string()]);
    assert_eq!(trailing.rule_path, vec!["a".to_string()]);

    // A parse abort is a typed diagnostic, never a syntax expectation.
    let abort = parsanol::PargError::RecursionLimitExceeded {
        depth: 3,
        max_depth: 2,
    };
    let diag = abort.diagnostic().expect("abort carries a diagnostic");
    assert_eq!(diag.code, "recursion_limit");
    assert_eq!(diag.severity, "error");
}

#[test]
fn structured_diagnostic_json_has_the_contract_fields() {
    let fixture = fixture();
    let envelope = compile_source(fixture["source"].as_str().unwrap()).unwrap();
    let artifact = PargArtifact::from_json(&serde_json::to_string(&envelope).unwrap()).unwrap();
    let case = &fixture["cases"][0];
    let diag = artifact
        .parse_diagnostic(
            fixture["entry"].as_str().unwrap(),
            case["input"].as_str().unwrap(),
        )
        .unwrap()
        .unwrap();
    let value: Value = serde_json::from_str(&diag.to_json()).unwrap();
    for key in [
        "code",
        "offset",
        "line",
        "column",
        "expected",
        "rule_path",
        "message",
        "severity",
    ] {
        assert!(value.get(key).is_some(), "missing {key} in {value}");
    }
}
