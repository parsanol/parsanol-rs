//! The ByteDispatch cost gate (TODO.perf/11): compile-shape specs.
//!
//! Dispatch tables are a per-NODE win; inside a repetition the choice
//! runs per iteration — often per character (json's `ws = *( %x20 / ... )`)
//! — where the table lookup+jump measured 18x slower than the interleaved
//! charset probes on the rs#533 JSON receipt. The gate emits ByteDispatch
//! only OUTSIDE repetition bodies; these specs pin that shape.
//!
//! Also pins the singleton-class decode: regex-syntax folds `[ ]`-style
//! one-member classes into Literal HIR, which the class decode must
//! still accept (first_set provability and the VM's per-char class fast
//! path both depend on it).

use parsanol::parg::frontend::envelope;
use parsanol::portable::bytecode::compiler::compile;
use parsanol::portable::bytecode::instruction::Instruction;
use parsanol::portable::bytecode::program::Program;

fn compile_program(source: &str) -> Program {
    let envelope = envelope::compile_source(source).expect("grammar compiles");
    let text = serde_json::to_string(&envelope).expect("envelope serializes");
    let artifact = parsanol::PargArtifact::from_json(&text).expect("artifact loads");
    let grammar = artifact.grammar("main").expect("entry decodes");
    compile(grammar).expect("program compiles")
}

fn scan_class_count(program: &Program) -> usize {
    let mut n = 0;
    let mut i = 0;
    while let Some(instr) = program.get_instruction(i) {
        if let Instruction::ScanClass { .. } = instr {
            n += 1;
        }
        i += 1;
    }
    n
}

/// A repetition whose body is a multi-byte-capable class choice (the
/// json string-content shape: ranges, negated classes) lowers to ONE
/// ScanClass bulk run — no per-character choice machinery remains.
#[test]
fn scan_class_lowers_range_choice_repetitions() {
    let source = "grammar Shape version \"1.0.0\" edition 2 {
      ws = *( %x20 / %x09 / %x0A / %x0D )
      content = *( %x20-21 / %x23-5B / %x5D-10FFFF )
      str = %x22 content %x22
      doc = str ws
      entry main: doc
    }";
    let program = compile_program(source);
    assert_eq!(
        scan_class_count(&program),
        1,
        "the range-choice repetition must lower to ONE ScanClass (the bulk exact run)"
    );
    let mut choices = 0;
    let mut i = 0;
    while let Some(instr) = program.get_instruction(i) {
        if let Instruction::Choice { .. } = instr {
            choices += 1;
        }
        i += 1;
    }
    assert_eq!(
        choices, 0,
        "no per-character choice machinery may remain for the class run"
    );

    // Acceptance identical: quoted strings with mixed content parse,
    // non-ASCII rides through, quotes terminate the run.
    let artifact_text = {
        let envelope = envelope::compile_source(source).expect("grammar compiles");
        serde_json::to_string(&envelope).expect("envelope serializes")
    };
    let artifact = parsanol::PargArtifact::from_json(&artifact_text).expect("artifact loads");
    for (input, ok) in [
        ("\"hello\" ", true),
        ("\"a b  c\" ", true),
        ("\"montre\u{e9} \u{4e2d}\" ", true),
        ("\"\" ", true),
        ("\"unterminated ", false),
        ("hello ", false),
    ] {
        let parsed = artifact.parse_shape("main", input).is_ok();
        assert_eq!(
            parsed,
            ok,
            "{input:?} must {}parse",
            if ok { "" } else { "not " }
        );
    }
}

/// The quoted-string idiom `*(!delim terminal)` fuses to ONE
/// ScanUntil — no per-character choice machinery remains, and
/// acceptance/trees are identical (the lua/toml/csv string shape).
#[test]
fn scan_until_lowers_negated_delimiter_repetitions() {
    let source = "grammar Shape version \"1.0.0\" edition 2 {
      ws = *( %x20 / %x09 )
      str = %x22 *(!%x22 %x00-10FFFF) %x22
      doc = str ws
      entry main: doc
    }";
    let program = compile_program(source);
    let mut until = 0;
    let mut choices = 0;
    let mut i = 0;
    while let Some(instr) = program.get_instruction(i) {
        match instr {
            Instruction::ScanUntil { .. } => until += 1,
            Instruction::Choice { .. } => choices += 1,
            _ => {}
        }
        i += 1;
    }
    assert_eq!(
        until, 1,
        "the negated-delimiter repetition must lower to ONE ScanUntil"
    );
    assert_eq!(choices, 0, "no choice machinery may remain");

    // Acceptance identical: quoted runs parse, quotes terminate, an
    // unterminated string rejects.
    let artifact_text = {
        let envelope = envelope::compile_source(source).expect("grammar compiles");
        serde_json::to_string(&envelope).expect("envelope serializes")
    };
    let artifact = parsanol::PargArtifact::from_json(&artifact_text).expect("artifact loads");
    for (input, ok) in [
        ("\"hello\"  ", true),
        ("\"\"  ", true),
        ("\"montre\u{4e2d}\"  ", true),
        ("\"open ", false),
        ("bare  ", false),
    ] {
        let parsed = artifact.parse_shape("main", input).is_ok();
        assert_eq!(
            parsed,
            ok,
            "{input:?} must {}parse",
            if ok { "" } else { "not " }
        );
    }
}

fn dispatch_count(program: &Program) -> usize {
    let mut n = 0;
    let mut i = 0;
    while let Some(instr) = program.get_instruction(i) {
        if let Instruction::ByteDispatch { .. } = instr {
            n += 1;
        }
        i += 1;
    }
    n
}

fn deterministic_table_count(program: &Program) -> usize {
    let mut n = 0;
    let mut i = 0;
    while let Some(instr) = program.get_instruction(i) {
        if matches!(
            instr,
            Instruction::ByteDispatch { .. } | Instruction::LrRun { .. }
        ) {
            n += 1;
        }
        i += 1;
    }
    n
}

/// A disjoint multi-branch value-style choice dispatches — at statement
/// level AND inside a repetition (rs#574 slice 2: the single-byte
/// per-char shape that made in-rep dispatch 18x slower on json ws
/// merges to a charset before eligibility ever runs, so what dispatches
/// inside reps = exactly the multi-byte-branched choices the table
/// wins; re-measured -20.6% on the json corpus). Rules whose whole
/// graph lowers cleanly promote further to LrRun (deterministic table
/// dispatch over the full rule).
#[test]
fn dispatch_survives_repetition_depth() {
    let value = "grammar Shape version \"1.0.0\" edition 2 {
  value = ( %x7B / %x5B / %x22 / number / %i\"true\" / %i\"false\" / %i\"null\" ) as value
  number = ( [ %x2D ] 1*%x30-39 ) as number
  entry main: value
}";
    let program = compile_program(value);
    assert!(
        deterministic_table_count(&program) >= 1,
        "the statement-level disjoint choice must lower to deterministic table dispatch (ByteDispatch or LrRun)"
    );

    let repeated = "grammar Shape version \"1.0.0\" edition 2 {
  value = *( %x7B / %x5B / %x22 / %i\"true\" / %i\"false\" / %i\"null\" ) as value
  entry main: value
}";
    let program = compile_program(repeated);
    assert!(
        deterministic_table_count(&program) >= 1,
        "the multi-byte-branched choice inside a repetition dispatches (the charset merge absorbed the per-char shape)"
    );

    // The per-char single-byte shape stays a charset — never a table.
    let ws = "grammar Shape version \"1.0.0\" edition 2 {
  ws = *( %x20 / %x09 / %x0A / %x0D )
  entry main: ws
}";
    let program = compile_program(ws);
    assert_eq!(
        dispatch_count(&program),
        0,
        "the single-byte per-char choice merges to a charset, never dispatches (the rs#533 18x shape)"
    );
}

/// Case-insensitive literals (?i:... -> Concat of folded classes) are
/// provable first sets, so they participate in deterministic table
/// dispatch (ByteDispatch or promoted LrRun).
#[test]
fn case_folded_literals_are_provable_first_sets() {
    let source = "grammar Shape version \"1.0.0\" edition 2 {
  value = ( %i\"true\" / %i\"false\" / %i\"null\" ) as value
  entry main: value
}";
    let program = compile_program(source);
    assert!(
        deterministic_table_count(&program) >= 1,
        "case-folded literal branches are disjoint non-nullable and must dispatch"
    );
}

/// Singleton classes survive the class decode: regex-syntax lowers
/// one-member classes to Literal HIR, and the decode must still accept
/// them (the class fast path and first-set provability depend on it).
#[test]
fn singleton_classes_decode_to_ranges() {
    use parsanol::portable::char_class::CharRanges;
    for (pattern, expected) in [
        ("[ ]", 32u8),
        ("[\"]", 34),
        ("[+]", 43),
        ("[0]", 48),
        ("[e]", 101),
    ] {
        let class = CharRanges::from_pattern(pattern)
            .unwrap_or_else(|| panic!("{pattern} must decode as a class"));
        let first = class.first_bytes();
        assert_eq!(first, vec![expected], "{pattern} first bytes");
    }
}

/// An Entity-wrapped class inside a repetition (the fleet's paren-
/// group shapes, `0*( (%x61-7A) )`) is VALUE-TRANSPARENT: the group's
/// value IS the class's span (the v2 law), so the bulk run's tree is
/// identical to the bare loop's. The extraction resolves the Entity
/// chain — but refuses Named targets, whose per-iteration
/// {name: value} hashes ARE the tree — and the bulk form applies;
/// per-character choice machinery never remains.
#[test]
fn rule_ref_class_bodies_bulk_run_inside_repetitions() {
    // The paren group compiles as an ENTITY wrapping the bare class —
    // the fleet's e(...) shapes — so the loop body's extraction must
    // resolve the chain to fire the bulk run.
    let source = "grammar Shape version \"1.0.0\" edition 2 {
      doc = 0*( (%x61-7A) ) \"!\"
      entry main: doc
    }";
    let program = compile_program(source);
    let mut spans = 0;
    let mut choices = 0;
    let mut i = 0;
    while let Some(instr) = program.get_instruction(i) {
        match instr {
            Instruction::Span { .. } => spans += 1,
            Instruction::Choice { .. } => choices += 1,
            _ => {}
        }
        i += 1;
    }
    assert!(
        spans == 1 || program.has_iteration_accept_tables(),
        "the rule-ref class body must lower to ONE Span (the bulk run) or route to a DfaRun table; got {spans} spans and no table"
    );
    assert_eq!(
        choices, 0,
        "no per-character choice machinery may remain for a value-transparent rule-ref loop body"
    );

    // acceptance identical: the run consumes the letters, the bang
    // anchors the end, and non-letters refuse the run mid-stream.
    let artifact_text = {
        let envelope = envelope::compile_source(source).expect("grammar compiles");
        serde_json::to_string(&envelope).expect("envelope serializes")
    };
    let artifact = parsanol::PargArtifact::from_json(&artifact_text).expect("artifact loads");
    for (input, ok) in [
        ("abc!", true),
        ("!", true),
        ("a1!", false),
        ("xyzzy!", true),
    ] {
        let parsed = artifact.parse_shape("main", input).is_ok();
        assert_eq!(parsed, ok, "input {input:?} must be {ok}");
    }
}

/// A single-byte choice inside a repetition (json's ws shape) merges to
/// ONE charset — same bytes consumed, same span values, so it is sound
/// at any depth (unlike ByteDispatch). The ws rule compiles with no
/// Choice machinery and the merged grammar accepts exactly the same
/// inputs.
#[test]
fn single_byte_choices_merge_to_charsets_inside_repetitions() {
    let source = "grammar Shape version \"1.0.0\" edition 2 {
      ws = *( %x20 / %x09 / %x0A / %x0D )
      doc = ws \"a\" ws
      entry main: doc
    }";
    let program = compile_program(source);
    let mut spans = 0;
    let mut choices = 0;
    let mut i = 0;
    while let Some(instr) = program.get_instruction(i) {
        match instr {
            Instruction::Span { .. } => spans += 1,
            Instruction::Choice { .. } => choices += 1,
            _ => {}
        }
        i += 1;
    }
    // Tranche 8: the single-byte choice body now ROUTES to a DfaRun
    // table — the routing is the compile-path authority and supersedes
    // the charset merge (the DFA replaces BOTH the Span and the
    // per-char Choice). Either bulk form is correct; per-character
    // choice machinery never is.
    assert!(
        spans == 1 || program.has_iteration_accept_tables(),
        "the ws single-byte choice must lower to ONE Span (the bulk run) or route to a DfaRun table; got {spans} spans and no table"
    );
    assert_eq!(
        choices, 0,
        "no per-character choice machinery may remain (the loop's own iteration Choice included — the Span/DfaRun replaces it)"
    );

    // acceptance identical: the merged grammar still parses 'a' with
    // mixed whitespace and rejects non-whitespace around it
    let artifact_text = {
        let envelope = envelope::compile_source(source).expect("grammar compiles");
        serde_json::to_string(&envelope).expect("envelope serializes")
    };
    let artifact = parsanol::PargArtifact::from_json(&artifact_text).expect("artifact loads");
    for (input, ok) in [
        ("  a  ", true),
        ("\ta\n", true),
        ("b a", false),
        ("a", true),
    ] {
        let parsed = artifact.parse_shape("main", input).is_ok();
        assert_eq!(
            parsed,
            ok,
            "{input:?} must {}parse",
            if ok { "" } else { "not " }
        );
    }
}
