//! A single-codepoint terminal (`%x5E`, `%xA0`, `(%x0B / %x0C)`,
//! `(%x3C %x3C)`) compiles to a regex atom whose HIR is a literal, so
//! it never reached the class fast path and was matched by an
//! unanchored search. A failed attempt then scanned to the end of the
//! input whenever the character did not occur later: quadratic under
//! `*(!(r) ANY)`. The atom must be matched anchored at the position.

use parsanol::parg::frontend::envelope;
use parsanol::parg::PargArtifact;
use std::time::{Duration, Instant};

fn load(source: &str) -> PargArtifact {
    let envelope = envelope::compile_source(source).expect("grammar compiles");
    let text = serde_json::to_string(&envelope).expect("envelope serializes");
    PargArtifact::from_json(&text).expect("artifact loads")
}

fn grammar(terminal: &str) -> String {
    format!(
        "grammar G version \"1.0.0\" edition \"v2\" {{\n  r = {terminal} \"x\"\n  \
         doc = *(!(r) ANY)\n  hit = r\n  entry doc: doc\n  entry hit: hit\n}}\n"
    )
}

fn best_of_three(artifact: &PargArtifact, input: &str) -> Duration {
    (0..3)
        .map(|_| {
            let start = Instant::now();
            let _ = artifact.parse_shape("doc", input);
            start.elapsed()
        })
        .min()
        .expect("three runs")
}

#[test]
fn single_codepoint_terminals_scale_linearly_when_absent_from_the_input() {
    // `&` is a single codepoint spelled in hex; none occurs in the input.
    // The exponent of the cost over three doublings, not one ratio: a
    // linear scan reads ~1 (cache transitions push a single 4x ratio to
    // 5-7x on a slow runner -- the macOS-intel CI leg read 6.5x), a
    // quadratic one ~2. Each size takes its best of three, so a runner's
    // absolute speed does not enter the slope.
    for terminal in ["%x26", "(%x26 / %x27)", "(%x26 %x26)", "%xA0", "%x2028"] {
        let artifact = load(&grammar(terminal));
        let sizes = [60_000usize, 120_000, 240_000];
        let times: Vec<f64> = sizes
            .iter()
            .map(|&n| best_of_three(&artifact, &"a".repeat(n)).as_secs_f64())
            .collect();
        let (mx, my) = (
            sizes.iter().map(|n| (*n as f64).log2()).sum::<f64>() / 3.0,
            times.iter().map(|t| t.max(1e-6).log2()).sum::<f64>() / 3.0,
        );
        let slope = sizes
            .iter()
            .zip(&times)
            .map(|(n, t)| ((*n as f64).log2() - mx) * (t.max(1e-6).log2() - my))
            .sum::<f64>()
            / sizes
                .iter()
                .map(|n| ((*n as f64).log2() - mx).powi(2))
                .sum::<f64>();
        assert!(
            slope <= 1.6,
            "{terminal}: 60K/120K/240K took {times:?} (exponent {slope:.2}, not linear)"
        );
    }
}

#[test]
fn hex_terminals_match_exactly_like_their_quoted_forms() {
    let cases = [
        ("%x5E", "\"^\"", "^x", "a^x^x"),
        ("%x26", "\"&\"", "&x", "&&x&x"),
        ("%xA0", "\"\u{a0}\"", "\u{a0}x", "a\u{a0}x"),
        ("%x2028", "\"\u{2028}\"", "\u{2028}x", "\u{2028}x\u{2028}"),
        ("(%x3C %x3C)", "\"<<\"", "<<x", "<<x<<x"),
        (
            "(%x0B / %x0C)",
            "(\"\u{b}\" / \"\u{c}\")",
            "\u{c}x",
            "\u{b}x\u{c}x",
        ),
    ];
    let inputs = ["", "x", "ax", "^", "\u{a0}", "<x", "<<", "ab&x&"];
    for (hex, quoted, hit, run) in cases {
        let by_hex = load(&grammar(hex));
        let by_quote = load(&grammar(quoted));
        for input in inputs.iter().copied().chain([hit, run]) {
            for entry in ["doc", "hit"] {
                let a = by_hex.parse_shape(entry, input);
                let b = by_quote.parse_shape(entry, input);
                assert_eq!(
                    a.is_ok(),
                    b.is_ok(),
                    "{hex} vs {quoted} on {input:?} entry {entry}"
                );
                if let (Ok(a), Ok(b)) = (a, b) {
                    assert_eq!(a, b, "{hex} vs {quoted} on {input:?} entry {entry}");
                }
            }
        }
        assert!(
            by_hex.parse_shape("hit", hit).is_ok(),
            "{hex} must match {hit:?}"
        );
        assert!(
            by_hex.parse_shape("hit", "ab").is_err(),
            "{hex} must not match \"ab\""
        );
        // Present only later in the input: not a match at position 0.
        assert!(
            by_hex.parse_shape("hit", &format!("a{hit}")).is_err(),
            "{hex} must not match a later occurrence"
        );
    }
}
