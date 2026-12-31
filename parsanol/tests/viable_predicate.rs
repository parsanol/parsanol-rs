//! Continuation-viability predicate (`~`, `Atom::Viable`, rs#1210): the
//! engine construct that closes the ANTLR ALL(*) adaptive-prediction
//! class — PEG commits possessively to a loop iteration, optional match
//! or ordered-choice branch, while ANTLR decides using the caller's
//! continuation.
//!
//! Semantics: zero-width, consumes nothing, yields nil. Succeeds iff the
//! continuation frames enclosing the predicate (the remaining sequence
//! elements, the enclosing repetition's exit or next iteration) can
//! complete to a successful parse from the current position. A predicate
//! outside any continuation frame (bare top-level rule) succeeds.
//!
//! These specs pin the four shapes the converter emits and the engine
//! halves must agree on: the walker enforces the predicate, the bytecode
//! VM declines the grammar (`UnsupportedFeature`, so the front door
//! falls back to the walker), and the export lowerings reject it with a
//! named message.

use parsanol::parg::export::{export_envelope, ExportTarget};
use parsanol::portable::arena::AstArena;
use parsanol::portable::bytecode::compile_bytecode;
use parsanol::portable::grammar::{Atom, Grammar, RepetitionTag};
use parsanol::portable::parser::PortableParser;

fn full(grammar: &Grammar, input: &str) -> bool {
    let mut arena = AstArena::new();
    PortableParser::new(grammar, input, &mut arena)
        .parse()
        .is_ok()
}

fn entity(id: usize) -> Atom {
    Atom::Entity { atom: id }
}

fn rep(body: usize, min: usize, max: Option<usize>) -> Atom {
    Atom::Repetition {
        atom: body,
        min,
        max,
        tag: RepetitionTag::Repetition,
    }
}

/// `digits = ("[0-9]" digits ~) / ("[0-9]" ~) / ("[0-9]" digits) / "[0-9]"`
/// with `root = "+" digits digits` (the scotty shape: the first operand's
/// trailing digits must not swallow the second operand's first digit).
fn scotty_grammar(with_viable: bool) -> Grammar {
    let mut g = Grammar::new();
    let digit = g.add_atom(Atom::Re {
        pattern: "[0-9]".to_string(),
    });
    let viable = g.add_atom(Atom::Viable {});
    let digits_ref = g.add_atom(entity(0));
    let plus = g.add_atom(Atom::Str {
        pattern: "+".to_string(),
    });
    let root_refs = g.add_atom(Atom::Sequence {
        atoms: vec![plus, 0, 0],
    });
    let recursive = g.add_atom(Atom::Sequence {
        atoms: vec![digit, digits_ref],
    });
    let single = digit;
    let alt_unguarded = g.add_atom(Atom::Alternative {
        atoms: vec![recursive, single],
    });
    let digits = if with_viable {
        let guarded_recursive = g.add_atom(Atom::Sequence {
            atoms: vec![digit, digits_ref, viable],
        });
        let guarded_single = g.add_atom(Atom::Sequence {
            atoms: vec![digit, viable],
        });
        g.add_atom(Atom::Alternative {
            atoms: vec![guarded_recursive, guarded_single, recursive, single],
        })
    } else {
        alt_unguarded
    };
    if let Some(Atom::Entity { atom }) = g.get_atom_mut(digits_ref) {
        *atom = digits;
    }
    g.add_atom(Atom::Sequence {
        atoms: vec![plus, digits, digits],
    });
    if let Some(Atom::Sequence { atoms }) = g.get_atom_mut(root_refs) {
        atoms[1] = digits;
        atoms[2] = digits;
    }
    g.root = root_refs;
    g
}

#[test]
fn alternative_guard_rejects_a_branch_whose_continuation_cannot_complete() {
    // "+11": the first operand is one digit, the second is the other one.
    // Without the predicate the greedy recursive branch takes both digits
    // and the second operand fails.
    assert!(full(&scotty_grammar(true), "+11"));
    assert!(!full(&scotty_grammar(false), "+11"));
    // "+111": the first operand must be one digit (two would leave a
    // one-digit operand that consumes "11" fine — either split accepts).
    assert!(full(&scotty_grammar(true), "+111"));
    // Three operands' worth: "+1+1" is not in the language.
    assert!(!full(&scotty_grammar(true), "+1+1"));
    assert!(!full(&scotty_grammar(true), "+"));
    assert!(!full(&scotty_grammar(true), "+1"));
}

/// `keyvalue = word (atomicvalue+ | listvalue+)`,
/// `atomicvalue = word ~` in its repetition,
/// `listvalue = "{" keyvalue* "}"`, `root = keyvalue+`
/// (the vmf shape: a possessive loop over words must stop before the
/// word that owns a following `{ ... }` list).
fn vmf_grammar(with_viable: bool) -> Grammar {
    let mut g = Grammar::new();
    let word = g.add_atom(Atom::Re {
        pattern: "[a-z]".to_string(),
    });
    let viable = g.add_atom(Atom::Viable {});
    let lbrace = g.add_atom(Atom::Str {
        pattern: "{".to_string(),
    });
    let rbrace = g.add_atom(Atom::Str {
        pattern: "}".to_string(),
    });
    let kv_ref = g.add_atom(entity(0));
    let loop_body = if with_viable {
        g.add_atom(Atom::Sequence {
            atoms: vec![word, viable],
        })
    } else {
        word
    };
    let atomic_loop = g.add_atom(rep(loop_body, 1, None));
    let list_rep = g.add_atom(rep(kv_ref, 0, None));
    let listvalue = g.add_atom(Atom::Sequence {
        atoms: vec![lbrace, list_rep, rbrace],
    });
    let list_loop = g.add_atom(rep(listvalue, 1, None));
    let kv_alt = g.add_atom(Atom::Alternative {
        atoms: vec![atomic_loop, list_loop],
    });
    let kv_body = g.add_atom(Atom::Sequence {
        atoms: vec![word, kv_alt],
    });
    if let Some(Atom::Entity { atom }) = g.get_atom_mut(kv_ref) {
        *atom = kv_body;
    }
    let root_rep = g.add_atom(rep(kv_body, 1, None));
    g.root = root_rep;
    g
}

#[test]
fn loop_body_guard_stops_a_possessive_loop_before_the_following_items_key() {
    // "abc{de}": the atomic loop after key `a` must stop before `c`,
    // because `c` owns the following `{de}` list.
    assert!(full(&vmf_grammar(true), "abc{de}"));
    assert!(!full(&vmf_grammar(false), "abc{de}"));
    // Plain word lists still work.
    assert!(full(&vmf_grammar(true), "ab"));
    assert!(full(&vmf_grammar(true), "abc"));
    assert!(full(&vmf_grammar(false), "abc"));
    assert!(full(&vmf_grammar(true), "a{bc}"));
    assert!(full(&vmf_grammar(true), "a{bc}d{ef}"));
    assert!(!full(&vmf_grammar(true), "a{b"));
    assert!(!full(&vmf_grammar(true), "{a}"));
    assert!(!full(&vmf_grammar(true), ""));
}

#[test]
fn optional_body_guard_declines_when_the_continuation_needs_the_optional_text() {
    // lcc shape: `x (y ~)? y z` — the optional `y` must decline on "xyz"
    // because the continuation starts with `y`; on "yyz" it takes it.
    let build = |with_viable: bool| {
        let mut g = Grammar::new();
        let y = g.add_atom(Atom::Str {
            pattern: "y".to_string(),
        });
        let z = g.add_atom(Atom::Str {
            pattern: "z".to_string(),
        });
        let x = g.add_atom(Atom::Str {
            pattern: "x".to_string(),
        });
        let body = if with_viable {
            let viable = g.add_atom(Atom::Viable {});
            g.add_atom(Atom::Sequence {
                atoms: vec![y, viable],
            })
        } else {
            y
        };
        let opt = g.add_atom(rep(body, 0, Some(1)));
        let root = g.add_atom(Atom::Sequence {
            atoms: vec![x, opt, y, z],
        });
        g.root = root;
        g
    };
    assert!(full(&build(true), "xyz"));
    assert!(!full(&build(false), "xyz"));
    assert!(full(&build(true), "xyyz"));
    assert!(full(&build(false), "xyyz"));
    assert!(!full(&build(true), "xy"));
}

#[test]
fn predicate_at_the_top_level_requires_the_parse_to_complete() {
    // With no enclosing sequence or repetition, the continuation is the
    // root's own consume-all contract: the predicate holds only at EOF.
    let mut g = Grammar::new();
    let viable = g.add_atom(Atom::Viable {});
    g.root = viable;
    assert!(full(&g, ""));
    assert!(!full(&g, "anything"));
}

#[test]
fn parg_frontend_compiles_the_tilde_predicate_and_the_artifact_enforces_it() {
    use parsanol::parg::frontend::envelope;
    use parsanol::parg::PargArtifact;

    let source = r#"grammar G version "1.0.0" edition "v2" {
  digits = ( %x30-39 ~ digits ) / ( %x30-39 ~ ) / ( %x30-39 digits ) / %x30-39
  main = "+" digits digits
  entry main: main
}"#;
    let envelope = envelope::compile_source(source).expect("grammar compiles");
    let text = serde_json::to_string(&envelope).expect("envelope serializes");
    assert!(
        text.contains("\"Viable\""),
        "the compiled envelope carries the Viable atom: {text}"
    );
    let artifact = PargArtifact::from_json(&text).expect("artifact loads");
    assert!(artifact.parse_shape("main", "+11").is_ok());
    assert!(artifact.parse_shape("main", "+").is_err());
    assert!(artifact.parse_shape("main", "+1+1").is_err());
}

#[test]
fn bytecode_vm_declines_grammars_with_the_predicate() {
    let err = compile_bytecode(scotty_grammar(true))
        .expect_err("the VM declines continuation viability and falls back to the walker");
    let msg = format!("{err}");
    assert!(
        msg.contains("continuation viability"),
        "decline names the feature: {msg}"
    );
    // The unguarded grammar still compiles for the VM.
    assert!(compile_bytecode(scotty_grammar(false)).is_ok());
}

#[test]
fn export_rejects_the_predicate_by_name() {
    let envelope = serde_json::json!({
        "shape": "parsanol-tree/v2",
        "default_entry": "main",
        "entries": {
            "main": {
                "grammar": {
                    "atoms": [
                        {"Str": {"pattern": "x"}},
                        {"Viable": {}},
                        {"Sequence": {"atoms": [0, 1]}}
                    ],
                    "root": 2
                }
            }
        }
    });
    for target in [ExportTarget::Xgrammar, ExportTarget::Llguidance] {
        let err = export_envelope(&envelope, target, false)
            .expect_err("export must reject the viability guard");
        assert!(
            err.message.contains("continuation viability guard (~)"),
            "named rejection: {}",
            err.message
        );
    }
}
