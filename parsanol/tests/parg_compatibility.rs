//! Exercise the existing causal-policy fixture through the public artifact/C ABI.
//! Grammar mirrors portable/parser/compatibility_tests.rs's successful-negative-
//! lookahead regression; UTF-8 byte offsets must not be adjusted arithmetically.
use parsanol::parg::{PargArtifact, PargError};
use parsanol::portable::parser::ParserCompatibility;
use serde_json::{json, Value};
use std::ffi::{CStr, CString};

fn artifact(prefix: &str) -> String {
    let mut value = json!({
    "shape":"parsanol-tree/v2", "grammar":"DiagnosticPolicy", "version":"1.0.0",
    "default_entry":"main", "entries":{"main":{"root":"main","grammar":{
        "root":7,"atoms":[
            {"Str":{"pattern":format!("{prefix}b")}},
            {"Str":{"pattern":"c"}}, {"Sequence":{"atoms":[0,1]}},
            {"Lookahead":{"atom":2,"positive":false}},
            {"Str":{"pattern":prefix}}, {"Str":{"pattern":"!"}},
            {"Str":{"pattern":"unused"}}, {"Sequence":{"atoms":[3,4,5]}}
        ]
    }}}});
    value["checksum"] = Value::String(parsanol::parg::checksum_hex(&value).unwrap());
    value.to_string()
}

#[test]
fn artifact_policy_preserves_strict_default_and_selects_causal_diagnostics() {
    for (prefix, input, causal) in [("a", "ab?", 1), ("α", "αb?", 2)] {
        let artifact = PargArtifact::from_json(&artifact(prefix)).unwrap();
        for (policy, expected) in [
            (ParserCompatibility::Strict, causal + 1),
            (ParserCompatibility::Parslet, causal),
        ] {
            assert!(
                matches!(artifact.parse_shape_with_compatibility("main",input,policy),
                Err(PargError::ParseWire {offset,..}) if offset == expected)
            );
        }
        assert!(matches!(artifact.parse_shape("main",input),
            Err(PargError::ParseWire {offset,..}) if offset == causal+1));
        assert!(artifact
            .parse_shape_with_compatibility(
                "main",
                &format!("{prefix}!"),
                ParserCompatibility::Parslet
            )
            .is_ok());
    }
}

#[test]
fn c_policy_returns_owned_envelopes_and_rejects_invalid_parameters() {
    use parsanol::ffi::c::{parsanol_parg_free, parsanol_parg_parse_with_compatibility};
    let artifact = CString::new(artifact("α")).unwrap();
    let entry = CString::new("main").unwrap();
    let input = CString::new("αb?").unwrap();
    for (policy, expected) in [(0, 3), (1, 2)] {
        unsafe {
            let ptr = parsanol_parg_parse_with_compatibility(
                artifact.as_ptr(),
                entry.as_ptr(),
                input.as_ptr(),
                policy,
            );
            assert!(!ptr.is_null());
            let value: Value = serde_json::from_str(CStr::from_ptr(ptr).to_str().unwrap()).unwrap();
            parsanol_parg_free(ptr);
            assert_eq!(value["ok"], false);
            assert_eq!(value["error"]["offset"], expected);
        }
    }
    unsafe {
        assert!(parsanol_parg_parse_with_compatibility(
            artifact.as_ptr(),
            entry.as_ptr(),
            input.as_ptr(),
            99
        )
        .is_null());
        assert!(parsanol_parg_parse_with_compatibility(
            std::ptr::null(),
            entry.as_ptr(),
            input.as_ptr(),
            1
        )
        .is_null());
    }
}

#[test]
fn recursion_abort_is_not_syntax_or_recovery_captures() {
    std::thread::Builder::new().stack_size(64*1024*1024).spawn(|| {
        let mut value=json!({"shape":"parsanol-tree/v2","grammar":"Recursive","version":"1.0.0",
            "default_entry":"main","entries":{"main":{"root":"main","grammar":{"root":0,"atoms":[
                {"Entity":{"atom":1}},{"Alternative":{"atoms":[2,5]}},
                {"Sequence":{"atoms":[3,0,4]}},{"Str":{"pattern":"("}},
                {"Str":{"pattern":")"}},{"Str":{"pattern":"x"}}]}}}});
        value["checksum"]=Value::String(parsanol::parg::checksum_hex(&value).unwrap());
        let text=value.to_string();let artifact=PargArtifact::from_json(&text).unwrap();
        let nested=format!("{}x{}","(".repeat(1200),")".repeat(1200));
        for result in [artifact.parse_shape("main",&nested),artifact.parse_shape_recovering("main",&nested)] {
            assert!(matches!(result,Err(PargError::RecursionLimitExceeded { max_depth:1000,.. })));
        }
        assert!(artifact.parse_shape("main","x").is_ok());
        let text=CString::new(text).unwrap();let input=CString::new(nested).unwrap();let entry=CString::new("main").unwrap();
        unsafe {
            use parsanol::ffi::c::{parsanol_parg_parse_with_compatibility,parsanol_parg_free};
            let ptr=parsanol_parg_parse_with_compatibility(text.as_ptr(),entry.as_ptr(),input.as_ptr(),0);
            assert!(!ptr.is_null());let response:Value=serde_json::from_str(CStr::from_ptr(ptr).to_str().unwrap()).unwrap();parsanol_parg_free(ptr);
            assert_eq!(response["error"]["category"],"recursion_limit");
            assert_eq!(response["error"]["max_depth"],1000);assert!(response["error"]["offset"].is_null());
        }
    }).unwrap().join().unwrap();
}

/// The artifact-handle compatibility door returns BYTE-IDENTICAL envelopes
/// to `parsanol_parg_parse_with_compatibility` — on accepted input, on
/// rejected input under both policies (where the two disagree about the
/// reported offset), on a typed abort, and with a NULL `entry` (the
/// default) and a NULL `compatibility` (the default policy). The handle
/// only moves the checksum verification and the envelope decode out of the
/// per-call path.
#[test]
fn artifact_compatibility_door_is_byte_identical_to_the_envelope_door() {
    use parsanol::ffi::c::{
        parsanol_c_last_error, parsanol_parg_artifact_free, parsanol_parg_artifact_load,
        parsanol_parg_artifact_parse_with_compatibility, parsanol_parg_pack,
        parsanol_parg_pack_free, parsanol_parg_parse_with_compatibility,
    };
    fn take(ptr: *mut std::os::raw::c_char) -> String {
        assert!(!ptr.is_null(), "the call returned NULL: {}", unsafe {
            CStr::from_ptr(parsanol_c_last_error()).to_string_lossy()
        });
        let text = unsafe { CStr::from_ptr(ptr) }
            .to_string_lossy()
            .into_owned();
        unsafe { parsanol::ffi::c::parsanol_parg_free(ptr) };
        text
    }

    // (policy wire name, policy wire number, what a rejection reports)
    for (prefix, rejected, causal) in [("a", "ab?", 1), ("α", "αb?", 2)] {
        let text = artifact(prefix);
        let envelope = CString::new(text.as_str()).unwrap();
        let entry = CString::new("main").unwrap();
        let mut len = 0usize;
        let packed = unsafe { parsanol_parg_pack(envelope.as_ptr(), &mut len) };
        assert!(!packed.is_null(), "pack: {}", unsafe {
            CStr::from_ptr(parsanol_c_last_error()).to_string_lossy()
        });
        let bytes = unsafe { std::slice::from_raw_parts(packed, len) }.to_vec();
        unsafe { parsanol_parg_pack_free(packed, len) };
        let artifact = unsafe { parsanol_parg_artifact_load(bytes.as_ptr(), bytes.len()) };
        assert!(!artifact.is_null(), "load: {}", unsafe {
            CStr::from_ptr(parsanol_c_last_error()).to_string_lossy()
        });

        for (name, number, expected_offset) in [("strict", 0, causal + 1), ("parslet", 1, causal)] {
            let name = CString::new(name).unwrap();
            // Rejected input: the envelope both policies answer with.
            let bad = CString::new(rejected).unwrap();
            let by_handle = take(unsafe {
                parsanol_parg_artifact_parse_with_compatibility(
                    artifact,
                    entry.as_ptr(),
                    bad.as_ptr(),
                    name.as_ptr(),
                )
            });
            let by_envelope = take(unsafe {
                parsanol_parg_parse_with_compatibility(
                    envelope.as_ptr(),
                    entry.as_ptr(),
                    bad.as_ptr(),
                    number,
                )
            });
            assert_eq!(
                by_handle, by_envelope,
                "{name:?} rejection envelopes diverge"
            );
            let wire: Value = serde_json::from_str(&by_handle).unwrap();
            assert_eq!(wire["ok"], false);
            assert_eq!(
                wire["error"]["offset"], expected_offset,
                "{name:?} reports its own policy's offset"
            );

            // Accepted input (the parslet-only tag alternative).
            let good = CString::new(format!("{prefix}!")).unwrap();
            let by_handle = take(unsafe {
                parsanol_parg_artifact_parse_with_compatibility(
                    artifact,
                    entry.as_ptr(),
                    good.as_ptr(),
                    name.as_ptr(),
                )
            });
            let by_envelope = take(unsafe {
                parsanol_parg_parse_with_compatibility(
                    envelope.as_ptr(),
                    entry.as_ptr(),
                    good.as_ptr(),
                    number,
                )
            });
            assert_eq!(by_handle, by_envelope, "{name:?} shapes diverge");
            assert_eq!(
                serde_json::from_str::<Value>(&by_handle).unwrap()["ok"],
                true
            );
        }

        // A NULL `compatibility` is the default policy (Strict), and a
        // NULL `entry` is the default entry: both spell the same envelope.
        let bad = CString::new(rejected).unwrap();
        let strict = CString::new("strict").unwrap();
        let defaulted = take(unsafe {
            parsanol_parg_artifact_parse_with_compatibility(
                artifact,
                std::ptr::null(),
                bad.as_ptr(),
                std::ptr::null(),
            )
        });
        let explicit = take(unsafe {
            parsanol_parg_artifact_parse_with_compatibility(
                artifact,
                entry.as_ptr(),
                bad.as_ptr(),
                strict.as_ptr(),
            )
        });
        assert_eq!(
            defaulted, explicit,
            "NULL entry and NULL compatibility are the defaults"
        );

        // The contracts: an unknown policy and a NULL handle are named
        // rejections with a clean last error on the successful calls.
        let unknown = CString::new("parslet-ish").unwrap();
        assert!(unsafe {
            parsanol_parg_artifact_parse_with_compatibility(
                artifact,
                entry.as_ptr(),
                bad.as_ptr(),
                unknown.as_ptr(),
            )
        }
        .is_null());
        assert!(
            unsafe { CStr::from_ptr(parsanol_c_last_error()) }
                .to_string_lossy()
                .contains("unknown parsing compatibility policy"),
            "an unknown policy names itself"
        );
        unsafe { parsanol_parg_artifact_free(artifact) };
        assert!(unsafe {
            parsanol_parg_artifact_parse_with_compatibility(
                std::ptr::null(),
                entry.as_ptr(),
                bad.as_ptr(),
                strict.as_ptr(),
            )
        }
        .is_null());
        assert!(
            unsafe { CStr::from_ptr(parsanol_c_last_error()) }
                .to_string_lossy()
                .contains("non-NULL"),
            "a NULL artifact names the contract"
        );
    }
}

/// The third envelope arm through the artifact handle: a typed abort (the
/// rule-recursion budget) renders the same `{ok:false, error:{category}}`
/// envelope the envelope door renders — not a syntax diagnosis and not a
/// recovery capture.
#[test]
fn artifact_compatibility_door_carries_the_typed_abort_envelope() {
    use parsanol::ffi::c::{
        parsanol_c_last_error, parsanol_parg_artifact_free, parsanol_parg_artifact_load,
        parsanol_parg_artifact_parse_with_compatibility, parsanol_parg_pack,
        parsanol_parg_pack_free, parsanol_parg_parse_with_compatibility,
    };
    fn take(ptr: *mut std::os::raw::c_char) -> String {
        assert!(!ptr.is_null(), "the call returned NULL: {}", unsafe {
            CStr::from_ptr(parsanol_c_last_error()).to_string_lossy()
        });
        let text = unsafe { CStr::from_ptr(ptr) }
            .to_string_lossy()
            .into_owned();
        unsafe { parsanol::ffi::c::parsanol_parg_free(ptr) };
        text
    }

    let mut value = json!({"shape":"parsanol-tree/v2","grammar":"Recursive","version":"1.0.0",
        "default_entry":"main","entries":{"main":{"root":"main","grammar":{"root":0,"atoms":[
            {"Entity":{"atom":1}},{"Alternative":{"atoms":[2,5]}},
            {"Sequence":{"atoms":[3,0,4]}},{"Str":{"pattern":"("}},
            {"Str":{"pattern":")"}},{"Str":{"pattern":"x"}}]}}}});
    value["checksum"] = Value::String(parsanol::parg::checksum_hex(&value).unwrap());
    let envelope = CString::new(value.to_string()).unwrap();
    let entry = CString::new("main").unwrap();
    let input = CString::new(format!("{}x{}", "(".repeat(1200), ")".repeat(1200))).unwrap();
    let strict = CString::new("strict").unwrap();

    let mut len = 0usize;
    let packed = unsafe { parsanol_parg_pack(envelope.as_ptr(), &mut len) };
    assert!(!packed.is_null());
    let bytes = unsafe { std::slice::from_raw_parts(packed, len) }.to_vec();
    unsafe { parsanol_parg_pack_free(packed, len) };
    let artifact = unsafe { parsanol_parg_artifact_load(bytes.as_ptr(), bytes.len()) };
    assert!(!artifact.is_null());

    let by_handle = take(unsafe {
        parsanol_parg_artifact_parse_with_compatibility(
            artifact,
            entry.as_ptr(),
            input.as_ptr(),
            strict.as_ptr(),
        )
    });
    let by_envelope = take(unsafe {
        parsanol_parg_parse_with_compatibility(envelope.as_ptr(), entry.as_ptr(), input.as_ptr(), 0)
    });
    assert_eq!(
        by_handle, by_envelope,
        "the typed abort envelope diverges between the two doors"
    );
    let wire: Value = serde_json::from_str(&by_handle).unwrap();
    assert_eq!(wire["error"]["category"], "recursion_limit");
    assert_eq!(wire["error"]["max_depth"], 1000);
    assert!(wire["error"]["offset"].is_null());
    unsafe { parsanol_parg_artifact_free(artifact) };
}

#[test]
fn scoped_workers_join_and_caller_errors_remain_thread_local() {
    use std::sync::{Arc, Barrier};
    let barrier = Arc::new(Barrier::new(4));
    let handles: Vec<_> = (0..4)
        .map(|index| {
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                use parsanol::ffi::c::{
                    parsanol_c_last_error, parsanol_parg_free,
                    parsanol_parg_parse_with_compatibility,
                };
                let invalid = index % 2 == 0;
                let pointer = unsafe {
                    // Drop all borrowed input buffers immediately after the call.
                    let text = CString::new(artifact("α")).unwrap();
                    let entry = CString::new("main").unwrap();
                    let input = CString::new("αb?").unwrap();
                    parsanol_parg_parse_with_compatibility(
                        text.as_ptr(),
                        entry.as_ptr(),
                        input.as_ptr(),
                        if invalid { 99 } else { 1 },
                    )
                };
                barrier.wait();
                unsafe {
                    let last = CStr::from_ptr(parsanol_c_last_error()).to_str().unwrap();
                    if invalid {
                        assert!(pointer.is_null());
                        assert!(last.contains("unknown parsing compatibility"));
                    } else {
                        assert!(last.is_empty());
                        assert!(!pointer.is_null());
                        let response: Value =
                            serde_json::from_str(CStr::from_ptr(pointer).to_str().unwrap())
                                .unwrap();
                        parsanol_parg_free(pointer);
                        assert_eq!(response["error"]["offset"], 2);
                    }
                }
            })
        })
        .collect();
    for handle in handles {
        handle.join().unwrap();
    }
}

#[test]
fn vm_call_budget_is_a_typed_abort_and_does_not_poison_reuse() {
    use parsanol::portable::ast::ParseError;
    use parsanol::portable::{AstArena, Grammar, PortableParser};
    let grammar=Grammar::from_json(r#"{"root":0,"atoms":[{"Entity":{"atom":1}},{"Alternative":{"atoms":[2,5]}},{"Sequence":{"atoms":[3,0,4]}},{"Str":{"pattern":"("}},{"Str":{"pattern":")"}},{"Str":{"pattern":"x"}}]}"#).unwrap();
    let input = format!("{}x{}", "(".repeat(10), ")".repeat(10));
    for mode in [ParserCompatibility::Strict, ParserCompatibility::Parslet] {
        let mut arena = AstArena::for_input(1 << 16);
        let mut parser = PortableParser::new(&grammar, &input, &mut arena);
        parser.set_compatibility(mode).unwrap();
        parser.set_max_call_depth(16);
        let error = parser.parse().unwrap_err();
        assert!(error.is_abort());
        assert!(matches!(
            error,
            ParseError::RecursionLimitExceeded {
                depth: 17,
                max_depth: 16
            }
        ));
        let rich = parser.parse_with_rich_error().unwrap_err();
        assert_eq!(
            rich.message,
            "VM call depth exceeded: depth 17 exceeds limit of 16"
        );
        parser.set_max_call_depth(0);
        assert!(parser.parse().is_ok());
    }
}

#[test]
fn c_deepest_reporter_is_additive_and_validates_reporter() {
    use parsanol::ffi::c::{parsanol_parg_free, parsanol_parg_parse_with_reporter};
    for prefix in ["a", "α"] {
        let artifact = CString::new(artifact(prefix)).unwrap();
        let entry = CString::new("main").unwrap();
        let input = CString::new(format!("{prefix}b?")).unwrap();
        for (policy, reporter, expected) in [
            (0, 0, prefix.len() + 1),
            (1, 0, prefix.len()),
            (1, 1, prefix.len() + 1),
        ] {
            unsafe {
                let ptr = parsanol_parg_parse_with_reporter(
                    artifact.as_ptr(),
                    entry.as_ptr(),
                    input.as_ptr(),
                    policy,
                    reporter,
                );
                assert!(!ptr.is_null());
                let value: Value =
                    serde_json::from_str(CStr::from_ptr(ptr).to_str().unwrap()).unwrap();
                parsanol_parg_free(ptr);
                assert_eq!(value["ok"], false);
                assert_eq!(value["error"]["offset"], expected);
            }
        }
        unsafe {
            assert!(parsanol_parg_parse_with_reporter(
                artifact.as_ptr(),
                entry.as_ptr(),
                input.as_ptr(),
                1,
                99
            )
            .is_null());
        }
    }
}

#[test]
fn explicit_call_budget_is_finite_typed_and_local_to_one_parse() {
    use parsanol::portable::parser::FailureReporter;
    let artifact = PargArtifact::from_json(&artifact("a")).unwrap();
    #[allow(clippy::result_large_err)]
    let parse = |depth| {
        artifact.parse_shape_with_call_depth(
            "main",
            "a!",
            ParserCompatibility::Strict,
            FailureReporter::Default,
            Some(depth),
        )
    };
    for depth in [0, 8193, usize::MAX] {
        assert!(matches!(parse(depth), Err(PargError::InvalidEnvelope(_))));
    }
    assert!(matches!(
        parse(1),
        Err(PargError::CallDepthLimitExceeded { max_depth: 1, .. })
    ));
    assert_eq!(
        parse(256).unwrap(),
        artifact.parse_shape("main", "a!").unwrap()
    );
    assert!(artifact.parse_shape("main", "a!").is_ok());
    assert!(matches!(
        artifact.parse_shape_with_call_depth(
            "main",
            "ab?",
            ParserCompatibility::Strict,
            FailureReporter::Default,
            Some(256),
        ),
        Err(PargError::ParseWire { offset: 2, .. })
    ));
}
