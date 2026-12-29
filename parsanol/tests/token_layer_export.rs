//! The constrained-decoding lowering of the lexer token layer (rs#1154):
//! a `tokens { … }` block's `Token`/`Tokens` atoms lower to the exact
//! language the engine accepts when the lexer's maximal-munch contest
//! cannot change what the parser sees, and reject naming the construct
//! otherwise (never a silent approximation).
//!
//! The language half is a differential test against the engine: the
//! exported EBNF/Lark body is parsed by a small evaluator for the
//! emitted dialect subset and matched over an exhaustive sample of
//! short strings, and its verdict is compared with `parse_shape` on
//! the same artifact. The mask half pins that a token-layer grammar's
//! constrained-decoding mask is not empty on valid prefixes and equals
//! the stateless oracle token-for-token.

use parsanol::constrain::{SessionOracle, Token, TokenOracle};
use parsanol::parg::export::{ExportTarget, MAX_EXPANSION};
use parsanol::parg::frontend::envelope::compile_source;
use parsanol::PargArtifact;

fn load(source: &str) -> PargArtifact {
    let wire = compile_source(source).expect("grammar compiles");
    let text = serde_json::to_string(&wire).expect("envelope serializes");
    PargArtifact::from_json(&text).expect("artifact loads")
}

const SIMPLE: &str = r#"grammar TokS version "1.0.0" edition 2 {
  tokens {
    WS = 1*( %x20 ) -> skip
    WORD = "ab"
    DIG = %x30-39
  }
  prog = DIG WORD EOF
  entry main: prog
}"#;

/// A variable-length token lowered only when no following token can
/// continue it (`NAME EOF`): the identifier language.
const WORD: &str = r#"grammar Word version "1.0.0" edition 2 {
  tokens {
    WS = 1*( %x20 ) -> skip
    NAME = %x41-5A 0*( %x41-5A )
  }
  prog = NAME EOF
  entry main: prog
}"#;

const TYPE: &str = r#"grammar TokT version "1.0.0" edition 2 {
  tokens {
    DIG = %x30-39 -> type(NUMBER)
  }
  prog = NUMBER EOF
  entry main: prog
}"#;

const HIDDEN: &str = r#"grammar TokH version "1.0.0" edition 2 {
  tokens {
    WS = 1*( %x20 ) -> skip
    C = ( "/" "/" 1*( %x61-7A ) ) -> channel(HIDDEN)
    W = "!"
  }
  prog = W EOF
  entry main: prog
}"#;

const NOHIDDEN: &str = r#"grammar TokN version "1.0.0" edition 2 {
  tokens {
    A = "a"
    B = "b"
  }
  prog = A B EOF
  entry main: prog
}"#;

const UNIONTYPE: &str = r#"grammar TokU version "1.0.0" edition 2 {
  tokens {
    D = %x30-39 -> type(N)
    E = %x41-42 -> type(N)
  }
  prog = N EOF
  entry main: prog
}"#;

const ROOTEOF: &str = r#"grammar TokE version "1.0.0" edition 2 {
  tokens {
    A = "a"
  }
  prog = EOF
  entry main: prog
}"#;

/// The token-contested layer from the follow-up report: NAME's
/// continuation characters overlap the rules the parser can accept
/// right after a NAME (including NAME itself: `1*` allows two adjacent
/// NAME tokens), so the longest-match lexer has no EBNF equivalent.
const CONTESTED: &str = r#"grammar Tok version "1.0.0" edition 2 {
  tokens {
    WS = 1*( %x20 ) -> skip
    NAME = %x41-5A 0*( %x41-5A / %x30-39 )
    NUM = %x30-39 -> type(NUMBER)
  }
  prog = 1*( NAME / NUMBER ) EOF
  entry main: prog
}"#;

const OVERLAP: &str = r#"grammar Ov version "1.0.0" edition 2 {
  tokens {
    WS = 1*( %x20 ) -> skip
    NAME = %x41-5A 0*( %x41-5A )
    KW = %x41-5A
  }
  prog = NAME EOF
  entry main: prog
}"#;

const MODE_SWITCH: &str = r#"grammar TokM version "1.0.0" edition 2 {
  tokens {
    OPEN = %x22 -> pushMode(S)
    mode S {
      CLOSE = %x22 -> popMode
    }
  }
  prog = OPEN EOF
  entry main: prog
}"#;

const MORE: &str = r#"grammar TokMo version "1.0.0" edition 2 {
  tokens {
    A = %x61 -> more
    B = %x62
  }
  prog = B EOF
  entry main: prog
}"#;

const NULLABLE: &str = r#"grammar TokNu version "1.0.0" edition 2 {
  tokens {
    A = 0*( %x61 )
  }
  prog = A EOF
  entry main: prog
}"#;

const EOF_MID: &str = r#"grammar TokEm version "1.0.0" edition 2 {
  tokens {
    A = "a"
  }
  prog = EOF A
  entry main: prog
}"#;

const MIXED: &str = r#"grammar TokMx version "1.0.0" edition 2 {
  tokens {
    A = "a"
  }
  prog = A "," A EOF
  entry main: prog
}"#;

/// `A` is overridden to emit `OTHER`, so the parser's `A` reference can
/// never match: the lowering rejects instead of dropping the edge.
const UNEMITTED: &str = r#"grammar TokUr version "1.0.0" edition 2 {
  tokens {
    A = "a" -> type(OTHER)
  }
  prog = A EOF
  entry main: prog
}"#;

fn body_of(exported: &str, target: ExportTarget) -> &str {
    match target {
        ExportTarget::Xgrammar => exported
            .lines()
            .next()
            .and_then(|line| line.split_once(" ::= "))
            .map(|(_, body)| body)
            .expect("xgrammar rule line"),
        ExportTarget::Llguidance => exported
            .lines()
            .nth(1)
            .and_then(|line| line.split_once(": "))
            .map(|(_, body)| body)
            .expect("llguidance rule line"),
    }
}

// ---------------------------------------------------------------------------
// A small evaluator for the emitted dialect subset: literals, classes,
// groups, alternation, sequence, `*` / `+` / `?` and XGrammar's `{m,n}`.
// The tests pin the legal-language equality against the engine, so the
// evaluator rejects any syntax it does not understand.
// ---------------------------------------------------------------------------

#[derive(Debug)]
enum Node {
    Lit(Vec<char>),
    Class(Vec<(char, char)>),
    Seq(Vec<Node>),
    Alt(Vec<Node>),
    Rep {
        child: Box<Node>,
        min: usize,
        max: Option<usize>,
    },
}

struct DialectParser<'a> {
    chars: Vec<char>,
    pos: usize,
    allow_bounds: bool,
    _marker: std::marker::PhantomData<&'a ()>,
}

impl<'a> DialectParser<'a> {
    fn new(text: &'a str, target: ExportTarget) -> Self {
        Self {
            chars: text.chars().collect(),
            pos: 0,
            allow_bounds: target == ExportTarget::Xgrammar,
            _marker: std::marker::PhantomData,
        }
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn skip_spaces(&mut self) {
        while self.peek() == Some(' ') {
            self.pos += 1;
        }
    }

    fn parse(mut self) -> Node {
        let node = self.parse_alt();
        self.skip_spaces();
        assert!(
            self.pos == self.chars.len(),
            "unconsumed exported syntax at {}: {:?}",
            self.pos,
            &self.chars[self.pos..]
        );
        node
    }

    fn parse_alt(&mut self) -> Node {
        let mut branches = vec![self.parse_seq()];
        loop {
            self.skip_spaces();
            if self.peek() != Some('|') {
                break;
            }
            self.pos += 1;
            branches.push(self.parse_seq());
        }
        if branches.len() == 1 {
            branches.pop().expect("one branch")
        } else {
            Node::Alt(branches)
        }
    }

    fn parse_seq(&mut self) -> Node {
        let mut items = Vec::new();
        loop {
            self.skip_spaces();
            match self.peek() {
                None | Some(')') | Some('|') => break,
                _ => items.push(self.parse_atom()),
            }
        }
        if items.len() == 1 {
            items.pop().expect("one item")
        } else {
            Node::Seq(items)
        }
    }

    fn parse_atom(&mut self) -> Node {
        self.skip_spaces();
        let mut node = match self.peek().expect("an atom") {
            '(' => {
                self.pos += 1;
                let inner = self.parse_alt();
                self.skip_spaces();
                assert_eq!(self.peek(), Some(')'), "closing paren");
                self.pos += 1;
                inner
            }
            '"' => {
                self.pos += 1;
                let mut lit = Vec::new();
                loop {
                    match self.peek().expect("closing quote") {
                        '"' => {
                            self.pos += 1;
                            break;
                        }
                        '\\' => panic!("escaped literals are outside the test subset"),
                        ch => {
                            lit.push(ch);
                            self.pos += 1;
                        }
                    }
                }
                Node::Lit(lit)
            }
            '[' => {
                self.pos += 1;
                let class = self.parse_class();
                Node::Class(class)
            }
            other => panic!("unexpected exported atom {other:?} at {}", self.pos),
        };
        loop {
            match self.peek() {
                Some('*') => {
                    self.pos += 1;
                    node = Node::Rep {
                        child: Box::new(node),
                        min: 0,
                        max: None,
                    };
                }
                Some('+') => {
                    self.pos += 1;
                    node = Node::Rep {
                        child: Box::new(node),
                        min: 1,
                        max: None,
                    };
                }
                Some('?') => {
                    self.pos += 1;
                    node = Node::Rep {
                        child: Box::new(node),
                        min: 0,
                        max: Some(1),
                    };
                }
                Some('{') if self.allow_bounds => {
                    let rest: String = self.chars[self.pos..].iter().collect();
                    let close = rest.find('}').expect("bound close");
                    let spec: String = rest[1..close].to_string();
                    self.pos += close + 1;
                    let (min, max) = match spec.split_once(',') {
                        Some((lo, "")) => (lo.parse().expect("min"), None),
                        Some((lo, hi)) => {
                            let hi: usize = hi.parse().expect("max");
                            assert!(hi <= MAX_EXPANSION);
                            (lo.parse().expect("min"), Some(hi))
                        }
                        None => {
                            let n: usize = spec.parse().expect("exact");
                            (n, Some(n))
                        }
                    };
                    node = Node::Rep {
                        child: Box::new(node),
                        min,
                        max,
                    };
                }
                _ => break,
            }
        }
        node
    }

    fn parse_class(&mut self) -> Vec<(char, char)> {
        let mut ranges = Vec::new();
        loop {
            match self.peek().expect("class close") {
                ']' => {
                    self.pos += 1;
                    break;
                }
                _ => {
                    let lo = self.parse_class_char();
                    if self.peek() == Some('-') && self.chars.get(self.pos + 1) != Some(&']') {
                        self.pos += 1;
                        let hi = self.parse_class_char();
                        ranges.push((lo, hi));
                    } else {
                        ranges.push((lo, lo));
                    }
                }
            }
        }
        ranges
    }

    fn parse_class_char(&mut self) -> char {
        match self.peek().expect("class char") {
            '\\' => {
                self.pos += 1;
                match self.peek().expect("escape") {
                    'x' => {
                        self.pos += 1;
                        let hex: String = self.chars[self.pos..self.pos + 2].iter().collect();
                        self.pos += 2;
                        char::from_u32(u32::from_str_radix(&hex, 16).expect("hex")).expect("char")
                    }
                    other => panic!("class escape \\{other} is outside the test subset"),
                }
            }
            ch => {
                self.pos += 1;
                ch
            }
        }
    }
}

fn ends(node: &Node, input: &[char], pos: usize) -> Vec<usize> {
    let mut out = match node {
        Node::Lit(lit) => {
            if input[pos..].len() >= lit.len() && input[pos..pos + lit.len()] == lit[..] {
                vec![pos + lit.len()]
            } else {
                Vec::new()
            }
        }
        Node::Class(ranges) => match input.get(pos) {
            Some(&ch) if ranges.iter().any(|&(lo, hi)| lo <= ch && ch <= hi) => vec![pos + 1],
            _ => Vec::new(),
        },
        Node::Seq(items) => {
            let mut positions = vec![pos];
            for item in items {
                let mut next = Vec::new();
                for p in positions {
                    next.extend(ends(item, input, p));
                }
                next.sort_unstable();
                next.dedup();
                positions = next;
                if positions.is_empty() {
                    break;
                }
            }
            positions
        }
        Node::Alt(branches) => {
            let mut all = Vec::new();
            for branch in branches {
                all.extend(ends(branch, input, pos));
            }
            all.sort_unstable();
            all.dedup();
            all
        }
        Node::Rep { child, min, max } => {
            let mut positions = vec![pos];
            let mut out = Vec::new();
            let mut count = 0usize;
            loop {
                if count >= *min {
                    out.extend(positions.iter().copied());
                }
                if max == &Some(count) {
                    break;
                }
                let mut next = Vec::new();
                for &p in &positions {
                    next.extend(ends(child, input, p).into_iter().filter(|&e| e > p));
                }
                next.sort_unstable();
                next.dedup();
                if next.is_empty() {
                    break;
                }
                positions = next;
                count += 1;
            }
            out.sort_unstable();
            out.dedup();
            out
        }
    };
    out.sort_unstable();
    out.dedup();
    out
}

fn accepts(node: &Node, input: &str) -> bool {
    let chars: Vec<char> = input.chars().collect();
    ends(node, &chars, 0).contains(&chars.len())
}

fn all_samples(alphabet: &[char], max_len: usize) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut frontier = vec![String::new()];
    for _ in 0..max_len {
        let mut next = Vec::new();
        for prefix in &frontier {
            for &ch in alphabet {
                let mut s = prefix.clone();
                s.push(ch);
                out.push(s.clone());
                next.push(s);
            }
        }
        frontier = next;
    }
    out
}

fn assert_language_matches(source: &str, alphabet: &[char], max_len: usize, expected_export: &str) {
    let artifact = load(source);
    let samples: Vec<(String, bool)> = all_samples(alphabet, max_len)
        .into_iter()
        .map(|input| {
            let engine = artifact.parse_shape("main", &input).is_ok();
            (input, engine)
        })
        .collect();
    let accepts_engine = samples.iter().filter(|(_, ok)| *ok).count();
    assert!(
        accepts_engine > 0 && accepts_engine < samples.len(),
        "the sample set must exercise both verdicts"
    );
    for target in [ExportTarget::Xgrammar, ExportTarget::Llguidance] {
        let exported = artifact
            .export(target, false)
            .unwrap_or_else(|e| panic!("{target:?}: the layer must lower: {e}"));
        assert_eq!(
            body_of(&exported, target),
            expected_export,
            "{target:?}: lowered body"
        );
        let node = DialectParser::new(body_of(&exported, target), target).parse();
        for (input, engine) in &samples {
            let lowered = accepts(&node, input);
            assert_eq!(
                lowered, *engine,
                "{target:?}: input {input:?} — the lowered grammar disagrees with the engine"
            );
        }
    }
}

#[test]
fn token_layer_export_lowers_to_the_engine_language() {
    assert_language_matches(
        SIMPLE,
        &['0', '1', 'a', 'b', ' '],
        4,
        r#"( [ ]+ )* [\x30-\x39] ( [ ]+ )* "ab" ( [ ]+ )*"#,
    );
    assert_language_matches(
        WORD,
        &[' ', 'A', 'B', '1'],
        4,
        r#"( [ ]+ )* [\x41-\x5a] [\x41-\x5a]* ( [ ]+ )*"#,
    );
    assert_language_matches(TYPE, &['0', '9', 'A'], 3, r#"[\x30-\x39]"#);
    assert_language_matches(
        HIDDEN,
        &[' ', '/', 'a', '!'],
        4,
        r#"( ( [ ]+ | "/" "/" [\x61-\x7a]+ ) )* "!" ( ( [ ]+ | "/" "/" [\x61-\x7a]+ ) )*"#,
    );
    assert_language_matches(NOHIDDEN, &['a', 'b', 'c'], 3, r#""a" "b""#);
    assert_language_matches(UNIONTYPE, &['0', 'A', 'B'], 2, r#"( [\x30-\x39] | [AB] )"#);
    assert_language_matches(ROOTEOF, &['a'], 2, r#""""#);
}

#[test]
fn llguidance_prologue_precedes_the_token_layer_body() {
    let artifact = load(SIMPLE);
    let exported = artifact.export(ExportTarget::Llguidance, false).unwrap();
    assert!(
        exported.starts_with("start: main_entry\nmain_entry: "),
        "{exported:?}"
    );
}

#[test]
fn token_layer_export_rejects_the_contest_naming_the_construct() {
    let cases: [(&str, &str, &str); 8] = [
        (
            CONTESTED,
            "can be split mid-token before token rule",
            "NAME",
        ),
        (OVERLAP, "overlapping lexer token rules", "KW"),
        (MODE_SWITCH, "lexer mode switch", "pushMode"),
        (MORE, "-> more lexer token rule", "A"),
        (NULLABLE, "can match the empty string", "A"),
        (EOF_MID, "only lowers in tail position", "EOF"),
        (
            MIXED,
            "character-level atom (Str) in a lexer token-layer parser",
            "Str",
        ),
        (UNEMITTED, "no lexer rule of the active mode emits", "\"A\""),
    ];
    for (source, expected, detail) in cases {
        let artifact = load(source);
        for target in [ExportTarget::Xgrammar, ExportTarget::Llguidance] {
            let error = artifact
                .export(target, false)
                .expect_err("the layer must reject")
                .message;
            let prefix = match target {
                ExportTarget::Xgrammar => "xgrammar export: ",
                ExportTarget::Llguidance => "llguidance export: ",
            };
            assert!(
                error.starts_with(prefix),
                "{target:?}: the rejection carries the dialect prefix: {error}"
            );
            assert!(
                error.contains(expected),
                "{target:?}: the rejection names the construct ({expected}): {error}"
            );
            assert!(
                error.contains(detail),
                "{target:?}: the rejection names the rule ({detail}): {error}"
            );
            assert!(
                error.contains("has no") && error.contains("equivalent"),
                "{target:?}: the rejection keeps the shared message form: {error}"
            );
        }
    }
}

fn vocab() -> Vec<Token> {
    ["0", "ab", " ", "a", "b", "0ab", "x", "1", "4", "A", "AB"]
        .iter()
        .enumerate()
        .map(|(i, text)| Token {
            id: i as u64,
            text: text.to_string(),
        })
        .collect()
}

#[test]
fn token_layer_mask_is_not_empty_and_matches_the_stateless_oracle() {
    for (label, source) in [("SIMPLE", SIMPLE), ("WORD", WORD), ("CONTESTED", CONTESTED)] {
        for prefix in ["", "0", "0a", "0ab", " ", " 0ab", "A", "AB", "0 ", "4"] {
            let stateless_art = load(source);
            let stateless = TokenOracle::new(&stateless_art, "main", vocab());
            let want = stateless.valid_tokens(prefix);
            let live = prefix.is_empty() || !want.is_empty();
            let mut session =
                SessionOracle::new(load(source), "main", vocab()).expect("session oracle");
            let mask = session.mask_for(prefix);
            let got: Vec<u64> = vocab()
                .iter()
                .filter(|t| mask.is_allowed(t.id))
                .map(|t| t.id)
                .collect();
            assert_eq!(
                got, want,
                "{label}: the session mask diverges from the stateless oracle at {prefix:?}"
            );
            if live {
                assert!(
                    !mask.words.iter().all(|&w| w == 0),
                    "{label}: the mask at a live prefix {prefix:?} is empty"
                );
            }
        }
    }
}

#[test]
fn token_layer_mask_accepts_valid_next_tokens() {
    let id = |text: &str| vocab().iter().find(|t| t.text == text).expect("token").id;

    let mut oracle = SessionOracle::new(load(SIMPLE), "main", vocab()).expect("session");
    let mask = oracle.mask_for("");
    assert!(mask.is_allowed(id("0")), "a DIG token starts the language");
    assert!(
        mask.is_allowed(id("0ab")),
        "a valid multi-character prefix is allowed"
    );
    assert!(!mask.is_allowed(id("x")), "an unlexable byte is rejected");
    let mask = oracle.mask_for("0");
    assert!(mask.is_allowed(id("ab")), "WORD follows DIG");
    assert!(
        !mask.is_allowed(id("0")),
        "two DIG tokens cannot follow each other"
    );

    let mut word = SessionOracle::new(load(WORD), "main", vocab()).expect("session");
    let mask = word.mask_for("A");
    assert!(
        mask.is_allowed(id("AB")),
        "a NAME continuation token is alive past the prefix"
    );
    assert!(
        !mask.is_allowed(id("0")),
        "a token outside NAME is not allowed mid-token"
    );
    let mask = word.mask_for(" ");
    assert!(
        mask.is_allowed(id("A")),
        "leading hidden spans walk to NAME"
    );

    let mut contested = SessionOracle::new(load(CONTESTED), "main", vocab()).expect("session");
    let mask = contested.mask_for("");
    assert!(mask.is_allowed(id("A")), "NAME/NUMBER layer starts");
    assert!(mask.is_allowed(id("4")), "NUMBER (type override) starts");
}
