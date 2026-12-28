//! The wire-atom vocabulary contract: every Atom variant's serde tag
//! and field names, pinned. These strings ARE the compatibility
//! contract — old engines reject unknown tags loudly, but a RENAME
//! would make new engines reject old artifacts' grammars (and
//! vice versa) silently-by-design. A change here must be a conscious
//! shape decision (PARSANOL-SHAPE-v2.md's grammar twin).

use parsanol::portable::grammar::{
    Atom, LookSpec, RepetitionTag, TokenCommand, TokenLayer, TokenRule,
};
use serde_json::json;

#[test]
fn atom_wire_tags_are_pinned() {
    let cases: Vec<(Atom, serde_json::Value)> = vec![
        (
            Atom::Str {
                pattern: "a".into(),
            },
            json!({"Str": {"pattern": "a"}}),
        ),
        (
            Atom::Re {
                pattern: "[a]".into(),
            },
            json!({"Re": {"pattern": "[a]"}}),
        ),
        (
            Atom::Sequence { atoms: vec![0, 1] },
            json!({"Sequence": {"atoms": [0, 1]}}),
        ),
        (
            Atom::Alternative { atoms: vec![2] },
            json!({"Alternative": {"atoms": [2]}}),
        ),
        (
            Atom::Repetition {
                atom: 3,
                min: 0,
                max: Some(1),
                tag: RepetitionTag::Maybe,
            },
            json!({"Repetition": {"atom": 3, "min": 0, "max": 1, "tag": "Maybe"}}),
        ),
        (
            Atom::Named {
                name: "x".into(),
                atom: 4,
            },
            json!({"Named": {"name": "x", "atom": 4}}),
        ),
        (Atom::Entity { atom: 5 }, json!({"Entity": {"atom": 5}})),
        (
            Atom::Lookahead {
                atom: 6,
                positive: false,
            },
            json!({"Lookahead": {"atom": 6, "positive": false}}),
        ),
        (Atom::Cut, json!("Cut")),
        (Atom::Ignore { atom: 7 }, json!({"Ignore": {"atom": 7}})),
        (Atom::Trivia { atom: 8 }, json!({"Trivia": {"atom": 8}})),
        (
            Atom::TriviaCapture {
                atom: 9,
                rules: vec![("--".to_string(), "line".to_string())],
                whitespace: Some("space".to_string()),
            },
            json!({"TriviaCapture": {"atom": 9,
                     "rules": [["--", "line"]], "whitespace": "space"}}),
        ),
        (
            Atom::Constant {
                value: parsanol::portable::grammar::ConstantValue::Int(7),
            },
            json!({"Constant": {"value": {"Int": 7}}}),
        ),
        (
            Atom::Lookbehind {
                look: LookSpec::Regex {
                    source: "[a]".into(),
                },
                positive: true,
            },
            json!({"Lookbehind": {"look": {"Regex": {"source": "[a]"}}, "positive": true}}),
        ),
        (
            Atom::Lookbehind {
                look: LookSpec::Literal {
                    count: 2,
                    pattern: "ab".into(),
                },
                positive: false,
            },
            json!({"Lookbehind": {"look": {"Literal": {"count": 2, "pattern": "ab"}},
                     "positive": false}}),
        ),
        (
            Atom::WordBoundary { positive: true },
            json!({"WordBoundary": {"positive": true}}),
        ),
        (
            Atom::WordBoundary { positive: false },
            json!({"WordBoundary": {"positive": false}}),
        ),
        // rs#1105: the lexer token layer's wrapper and reference.
        (
            Atom::Token {
                name: "NAME".into(),
            },
            json!({"Token": {"name": "NAME"}}),
        ),
        (
            Atom::Tokens {
                layer: Box::new(TokenLayer {
                    default_mode: "DEFAULT_MODE".into(),
                    modes: [(
                        "DEFAULT_MODE".to_string(),
                        vec![TokenRule {
                            name: "WS".into(),
                            atom: 3,
                            commands: vec![
                                TokenCommand::Skip,
                                TokenCommand::Type("X".into()),
                                TokenCommand::Channel("HIDDEN".into()),
                                TokenCommand::Mode("M".into()),
                                TokenCommand::PushMode("M".into()),
                                TokenCommand::PopMode,
                                TokenCommand::More,
                            ],
                        }],
                    )]
                    .into_iter()
                    .collect(),
                }),
                atom: 4,
            },
            json!({"Tokens": {"layer": {
                "default_mode": "DEFAULT_MODE",
                "modes": {"DEFAULT_MODE": [
                    {"name": "WS", "atom": 3, "commands": [
                        "Skip", {"Type": "X"}, {"Channel": "HIDDEN"},
                        {"Mode": "M"}, {"PushMode": "M"}, "PopMode", "More"
                    ]}
                ]}
            }, "atom": 4}}),
        ),
    ];

    for (atom, expected) in cases {
        let wire = serde_json::to_value(&atom).expect("serializes");
        assert_eq!(wire, expected, "wire shape drifted for {atom:?}");
        // and the round trip restores the same atom
        let back: Atom = serde_json::from_value(expected.clone()).expect("deserializes");
        assert_eq!(back, atom, "round trip drifted for {atom:?}");
    }
}

// The dynamic/state family rides the same vocabulary; pin their tags
// too — StateSwitch arms and the Custom/CustomRef pair are the
// Ruby-tier contract (#129).
#[test]
fn dynamic_atom_wire_tags_are_pinned() {
    let dynamic = Atom::Dynamic { callback_id: 11 };
    assert_eq!(
        serde_json::to_value(&dynamic).unwrap(),
        json!({"Dynamic": {"callback_id": 11}})
    );
    let set = Atom::StateSet {
        slot: "fence".into(),
        value: Some("1".into()),
        expr: None,
    };
    assert_eq!(
        serde_json::to_value(&set).unwrap(),
        json!({"StateSet": {"slot": "fence", "value": "1", "expr": null}})
    );
    let sm = Atom::StateMatch {
        slot: "fence".into(),
    };
    assert_eq!(
        serde_json::to_value(&sm).unwrap(),
        json!({"StateMatch": {"slot": "fence"}})
    );
    let sw = Atom::StateSwitch {
        slot: "fence".into(),
        arms: [("1".to_string(), "rule_a".to_string())]
            .into_iter()
            .collect(),
        default: None,
        arm_targets: Default::default(),
        default_target: None,
    };
    let wire = serde_json::to_value(&sw).unwrap();
    assert_eq!(wire["StateSwitch"]["slot"], json!("fence"));
    assert_eq!(wire["StateSwitch"]["arm_targets"], json!({}));
    assert_eq!(wire["StateSwitch"]["default_target"], json!(null));
    // #1001: resolved target atom ids ride the wire.
    let sw_targets = Atom::StateSwitch {
        slot: "fence".into(),
        arms: [
            ("1".to_string(), "rule_a".to_string()),
            ("_".to_string(), "rule_b".to_string()),
        ]
        .into_iter()
        .collect(),
        default: Some("rule_b".into()),
        arm_targets: [("rule_a".to_string(), 7usize)].into_iter().collect(),
        default_target: Some(9),
    };
    assert_eq!(
        serde_json::to_value(&sw_targets).unwrap(),
        json!({"StateSwitch": {
            "slot": "fence",
            "arms": {"1": "rule_a", "_": "rule_b"},
            "default": "rule_b",
            "arm_targets": {"rule_a": 7},
            "default_target": 9
        }})
    );
    // Old artifacts (fields absent) still deserialize: the parser falls
    // back to the Named-atom name index.
    let old: Atom = serde_json::from_value(json!(
        {"StateSwitch": {"slot": "fence", "arms": {"1": "rule_a"}, "default": null}}
    ))
    .unwrap();
    assert_eq!(old, sw);
    // #1002: slot copy and text-equality predicate.
    let copy = Atom::StateCopy {
        src: "a".into(),
        dst: "b".into(),
    };
    assert_eq!(
        serde_json::to_value(&copy).unwrap(),
        json!({"StateCopy": {"src": "a", "dst": "b"}})
    );
    let eq = Atom::StateEq {
        slot: "s".into(),
        value: "x".into(),
    };
    assert_eq!(
        serde_json::to_value(&eq).unwrap(),
        json!({"StateEq": {"slot": "s", "value": "x"}})
    );
    let (copy_back, eq_back): (Atom, Atom) = (
        serde_json::from_value(json!({"StateCopy": {"src": "a", "dst": "b"}})).unwrap(),
        serde_json::from_value(json!({"StateEq": {"slot": "s", "value": "x"}})).unwrap(),
    );
    assert_eq!(copy_back, copy);
    assert_eq!(eq_back, eq);
    let cr = Atom::CustomRef { name: "c".into() };
    assert_eq!(
        serde_json::to_value(&cr).unwrap(),
        json!({"CustomRef": {"name": "c"}})
    );

    // #994 stack/queue + counter family.
    let push = Atom::StatePush {
        slot: "q".into(),
        value: Some("A".into()),
        expr: None,
    };
    assert_eq!(
        serde_json::to_value(&push).unwrap(),
        json!({"StatePush": {"slot": "q", "value": "A", "expr": null}})
    );
    let push_expr = Atom::StatePush {
        slot: "q".into(),
        value: None,
        expr: Some(3),
    };
    assert_eq!(
        serde_json::to_value(&push_expr).unwrap(),
        json!({"StatePush": {"slot": "q", "value": null, "expr": 3}})
    );
    let back: Atom = serde_json::from_value(json!(
        {"StatePush": {"slot": "q", "value": null, "expr": 3}}
    ))
    .unwrap();
    assert_eq!(back, push_expr);
    for (atom, expected) in [
        (
            Atom::StatePop { slot: "q".into() },
            json!({"StatePop": {"slot": "q"}}),
        ),
        (
            Atom::StatePeek { slot: "q".into() },
            json!({"StatePeek": {"slot": "q"}}),
        ),
        (
            Atom::StateShift { slot: "q".into() },
            json!({"StateShift": {"slot": "q"}}),
        ),
        (
            Atom::StateInc { slot: "c".into() },
            json!({"StateInc": {"slot": "c"}}),
        ),
        (
            Atom::StateDec { slot: "c".into() },
            json!({"StateDec": {"slot": "c"}}),
        ),
        (
            Atom::StateCount {
                slot: "c".into(),
                value: -2,
            },
            json!({"StateCount": {"slot": "c", "value": -2}}),
        ),
    ] {
        assert_eq!(serde_json::to_value(&atom).unwrap(), expected);
        let back: Atom = serde_json::from_value(expected).unwrap();
        assert_eq!(back, atom);
    }
}
