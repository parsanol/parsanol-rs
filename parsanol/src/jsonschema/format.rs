//! The JSON Schema `format` assertions the lowering enforces (rs#1227):
//! exactly the format names Python `jsonschema`'s 2020-12
//! `FORMAT_CHECKER` asserts, with their semantics.
//!
//! A `format` name outside the checker's set is an annotation — the
//! validator accepts any string, and so does the lowered grammar. A
//! checker-known format whose language is not lowered here fails loudly
//! naming the format.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use super::automaton::Dfa;
use super::node::{StringAlt, StringLang};
use super::regex::hir_to_full_dfa;

/// Build a full-match DFA from a regex pattern (explicit ASCII classes
/// keep the Python `re.ASCII` semantics the checker regexes use).
fn regex_dfa(pattern: &str) -> Result<Dfa, String> {
    let hir = regex_syntax::parse(pattern)
        .map_err(|error| format!("format regex does not parse: {error}"))?;
    hir_to_full_dfa(&hir).map_err(|error| format!("format automaton: {error}"))
}

fn lang(dfa: Dfa) -> StringLang {
    StringLang {
        alts: vec![StringAlt {
            dfa: Arc::new(dfa),
            min: 0,
            max: None,
            direct: None,
        }],
    }
}

/// The checker-known format names (the 2020-12 `FORMAT_CHECKER` with
/// its optional dependencies installed).
const CHECKER_FORMATS: [&str; 19] = [
    "date",
    "date-time",
    "duration",
    "email",
    "hostname",
    "idn-email",
    "idn-hostname",
    "ipv4",
    "ipv6",
    "iri",
    "iri-reference",
    "json-pointer",
    "regex",
    "relative-json-pointer",
    "time",
    "uri",
    "uri-reference",
    "uri-template",
    "uuid",
];

/// Build the string language for `format`. `Ok(None)` means the format
/// is an annotation (not asserted by the validator); `Err` names a
/// format the lowering does not implement.
pub(crate) fn format_lang(format: &str) -> Result<Option<StringLang>, String> {
    type FormatCache = Mutex<HashMap<String, Result<Option<StringLang>, String>>>;
    static CACHE: OnceLock<FormatCache> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(map) = cache.lock() {
        if let Some(hit) = map.get(format) {
            return hit.clone();
        }
    }
    let built = format_lang_build(format);
    if let Ok(mut map) = cache.lock() {
        map.insert(format.to_string(), built.clone());
    }
    built
}

fn format_lang_build(format: &str) -> Result<Option<StringLang>, String> {
    if !CHECKER_FORMATS.contains(&format) {
        return Ok(None);
    }
    let lang = match format {
        "email" | "idn-email" => lang(contains_at_dfa()),
        "date" => lang(date_dfa()?),
        "date-time" => lang(date_time_dfa()?),
        "time" => lang(time_dfa()?),
        "ipv4" => lang(regex_dfa(&format!("^{}$", ipv4_regex()))?),
        "ipv6" => lang(ipv6_dfa()?),
        "hostname" => hostname_lang()?,
        "uuid" => lang(regex_dfa(
            "^[0-9A-Fa-f]{8}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{12}$",
        )?),
        "json-pointer" => lang(regex_dfa("^(/([^/~]|~[01])*)*$")?),
        "uri" => lang(uri_dfa(false)?),
        "uri-reference" => lang(uri_dfa(true)?),
        other => return Err(format!("format {other:?}")),
    };
    Ok(Some(lang))
}

/// `"," in instance` (Python's email checker).
fn contains_at_dfa() -> Dfa {
    Dfa {
        states: vec![
            super::automaton::DfaState {
                trans: vec![
                    (0, 0x3F, 0),
                    (0x40, 0x40, 1),
                    (0x41, 0xD7FF, 0),
                    (0xE000, 0x10FFFF, 0),
                ],
                accept: false,
            },
            super::automaton::DfaState {
                trans: vec![(0, 0xD7FF, 1), (0xE000, 0x10FFFF, 1)],
                accept: true,
            },
        ],
        start: 0,
    }
}

/// The calendar-valid date regex body (year 0001–9999, month/day
/// including the leap-year rule) — `^DATE$` matches exactly Python's
/// `date.fromisoformat` over `\d{4}-\d{2}-\d{2}`.
fn date_regex_body() -> String {
    // Year 0001-9999 (0000 rejected: `not year`).
    let year = "([0-9]{3}[1-9]|[0-9]{2}[1-9][0-9]|[0-9][1-9][0-9]{2}|[1-9][0-9]{3})";
    // Leap year: divisible by 4, and if a century divisible by 400.
    let leap = "((0[48]|[2468][048]|[13579][26])00|[0-9]{2}(0[48]|[2468][048]|[13579][26]))";
    let day31 = "(0[1-9]|[12][0-9]|3[01])";
    let day30 = "(0[1-9]|[12][0-9]|30)";
    let day28 = "(0[1-9]|1[0-9]|2[0-8])";
    format!(
        "(?:{year}-(?:0[13578]|1[02])-{day31}|{year}-(?:0[469]|11)-{day30}|{year}-02-{day28}|{leap}-02-29)"
    )
}

fn date_dfa() -> Result<Dfa, String> {
    regex_dfa(&format!("^{}$", date_regex_body()))
}

fn time_regex_body() -> &'static str {
    "(?:[01][0-9]|2[0-3]):[0-5][0-9]:[0-5][0-9](?:\\.[0-9]+)?(?:[Zz]|[+-](?:[01][0-9]|2[0-3]):[0-5][0-9])"
}

fn date_time_dfa() -> Result<Dfa, String> {
    regex_dfa(&format!("^{}[Tt]{}$", date_regex_body(), time_regex_body()))
}

fn time_dfa() -> Result<Dfa, String> {
    regex_dfa(&format!("^{}$", time_regex_body()))
}

/// One IPv4 octet (`0`-`255`, no leading zeros).
fn octet_regex() -> &'static str {
    "(?:25[0-5]|2[0-4][0-9]|1[0-9][0-9]|[1-9][0-9]|[0-9])"
}

fn ipv4_regex() -> String {
    format!("(?:{0}\\.){{3}}{0}", octet_regex())
}

/// Python's `ipaddress.IPv6Address(s)` text forms without a scope id:
/// the RFC 4291/5952 forms with at most one `::` compression and the
/// IPv4-mapped tail forms.
fn ipv6_dfa() -> Result<Dfa, String> {
    let h = "[0-9A-Fa-f]{1,4}";
    let ipv4 = ipv4_regex();
    let mut alternatives: Vec<String> = Vec::new();
    // No compression: 8 hex groups, or 6 hex groups + IPv4 tail.
    alternatives.push(format!("(?:{h}:){{7}}{h}"));
    alternatives.push(format!("(?:{h}:){{6}}{ipv4}"));
    // Compression `left :: right` (k >= 1 groups elided).
    // Hex-only tail: l groups left, r groups right, l + r <= 7.
    for l in 0..=7usize {
        for r in 0..=(7 - l) {
            let left = if l == 0 {
                String::new()
            } else {
                format!("(?:{h}:){{{l}}}")
            };
            let right = match r {
                0 => String::new(),
                1 => h.to_string(),
                n => format!("{h}(?::{h}){{{}}}", n - 1),
            };
            alternatives.push(format!("{left}::{right}"));
        }
    }
    // IPv4 tail: l hex groups left, r hex groups right, l + r <= 5
    // (the IPv4 address occupies the last two 16-bit groups).
    for l in 0..=5usize {
        for r in 0..=(5 - l) {
            let left = if l == 0 {
                String::new()
            } else {
                format!("(?:{h}:){{{l}}}")
            };
            let body = if r == 0 {
                format!("{left}::{ipv4}")
            } else {
                format!("{left}::(?:{h}:){{{r}}}{ipv4}")
            };
            alternatives.push(body);
        }
    }
    regex_dfa(&format!("^(?:{})$", alternatives.join("|")))
}

/// `fqdn.FQDN(instance, min_labels=1).is_valid`: labels of
/// `[A-Za-z0-9]` with internal hyphens (1–63 chars), optional trailing
/// dot, total length (excluding a trailing dot) at most 253.
fn hostname_lang() -> Result<StringLang, String> {
    let label = "[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?";
    let no_dot = regex_dfa(&format!("^(?:{label})(?:\\.{label})*$"))?;
    let with_dot = regex_dfa(&format!("^(?:{label})(?:\\.{label})*\\.$"))?;
    Ok(StringLang {
        alts: vec![
            StringAlt {
                dfa: Arc::new(no_dot),
                min: 0,
                max: Some(253),
                direct: None,
            },
            StringAlt {
                dfa: Arc::new(with_dot),
                min: 0,
                max: Some(254),
                direct: None,
            },
        ],
    })
}

/// RFC 3986 URI / URI-reference as a full-match DFA (the rfc3987
/// grammar's ASCII rules). `with_relative` selects URI-reference.
fn uri_dfa(with_relative: bool) -> Result<Dfa, String> {
    let unreserved = "A-Za-z0-9\\-._~";
    let pct = "%[0-9A-Fa-f]{2}";
    let sub_delims = "!$&'()*+,;=";
    let pchar = format!("(?:[{unreserved}]|{pct}|[{sub_delims}:@])");
    let scheme = "[A-Za-z][A-Za-z0-9+\\-.]*";
    let userinfo = format!("(?:[{unreserved}]|{pct}|[{sub_delims}:])*");
    let reg_name = format!("(?:[{unreserved}]|{pct}|[{sub_delims}])*");
    let h = "[0-9A-Fa-f]{1,4}";
    let ipv4 = ipv4_regex();
    // IPv6address in RFC 3986 production form.
    let ipv6 = format!(
        "(?:(?:{h}:){{6}}(?:{h}:{h}|{ipv4})|::(?:{h}:){{5}}(?:{h}:{h}|{ipv4})|(?:{h})?::(?:{h}:){{4}}(?:{h}:{h}|{ipv4})|(?:(?:{h}:){{0,1}}{h})?::(?:{h}:){{3}}(?:{h}:{h}|{ipv4})|(?:(?:{h}:){{0,2}}{h})?::(?:{h}:){{2}}(?:{h}:{h}|{ipv4})|(?:(?:{h}:){{0,3}}{h})?::{h}:(?:{h}:{h}|{ipv4})|(?:(?:{h}:){{0,4}}{h})?::(?:{h}:{h}|{ipv4})|(?:(?:{h}:){{0,5}}{h})?::{h}|(?:(?:{h}:){{0,6}}{h})?::)"
    );
    let ipvfuture = format!("v[0-9A-Fa-f]+\\.[{unreserved}{sub_delims}:]+");
    let ip_literal = format!("(?:\\[(?:{ipv6}|{ipvfuture})\\])");
    let host = format!("(?:{ip_literal}|{ipv4}|{reg_name})");
    let authority = format!("(?:{userinfo}@)?{host}(?::[0-9]*)?");
    let segment = format!("(?:{pchar})*");
    let segment_nz = format!("(?:{pchar})+");
    let segment_nz_nc = format!("(?:[{unreserved}]|{pct}|[{sub_delims}@])+");
    let path_abempty = format!("(?:/{segment})*");
    let path_absolute = format!("/(?:{segment_nz}(?:/{segment})*)?");
    let path_noscheme = format!("{segment_nz_nc}(?:/{segment})*");
    let path_rootless = format!("{segment_nz}(?:/{segment})*");
    let path_empty = String::new();
    let hier_part =
        format!("(?://{authority}{path_abempty}|{path_absolute}|{path_rootless}|{path_empty})");
    let query = format!("(?:{pchar}|[/?])*");
    let fragment = query.clone();
    let uri = format!("{scheme}:{hier_part}(?:\\?{query})?(?:#{fragment})?");
    if !with_relative {
        return regex_dfa(&format!("^{uri}$"));
    }
    let relative_part =
        format!("(?://{authority}{path_abempty}|{path_absolute}|{path_noscheme}|{path_empty})");
    let relative_ref = format!("{relative_part}(?:\\?{query})?(?:#{fragment})?");
    regex_dfa(&format!("^(?:{uri}|{relative_ref})$"))
}
