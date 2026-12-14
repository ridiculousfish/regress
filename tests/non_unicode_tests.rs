//! Raw code unit tests for non-`u` mode, against UCS-2 input.
//!
//! Patterns and inputs are written as `u16` units so lone surrogates and
//! split pairs can be expressed, which `&str`-based tests cannot do. Expected
//! results follow V8. Tests marked `#[ignore]` are known failures.

#![cfg(feature = "utf16")]

use regress::{Range, Regex};

fn units(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

/// `\u` escapes for each unit, built at runtime so the escape text never
/// appears in this file.
fn esc(us: &[u16]) -> String {
    us.iter().map(|u| format!("\\u{u:04X}")).collect()
}

/// The escaped surrogate pair for U+1F600.
fn esc_pair() -> String {
    esc(&PAIR)
}

/// Compile a pattern given as UTF-16 units, passing each unit through
/// unjoined.
fn compile(pattern: &[u16], flags: &str) -> Result<Regex, regress::Error> {
    Regex::from_unicode(pattern.iter().map(|&u| u32::from(u)), flags)
}

fn re(pattern: &[u16], flags: &str) -> Regex {
    compile(pattern, flags).unwrap_or_else(|e| panic!("{pattern:x?} /{flags}: {e:?}"))
}

/// First match of `pattern` in `input`. Without `u` the input is UCS-2,
/// with `u` UTF-16.
fn find(pattern: &[u16], flags: &str, input: &[u16]) -> Option<Range> {
    let r = re(pattern, flags);
    if flags.contains('u') {
        r.find_from_utf16(input, 0).next().map(|m| m.range())
    } else {
        r.find_from_ucs2(input, 0).next().map(|m| m.range())
    }
}

/// U+1F600 as UTF-16 units.
const PAIR: [u16; 2] = [0xD83D, 0xDE00];

const KELVIN: u16 = 0x212A;
const LONG_S: u16 = 0x017F;

// /i classes must use the non-u Canonicalize, under which U+212A and
// U+017F fold to nothing in ASCII.

#[test]
fn icase_class_does_not_fold_kelvin_or_long_s_without_u() {
    for pat in [r"[a-z]", r"[k]", r"[s]", r"\w"] {
        for c in [KELVIN, LONG_S] {
            assert_eq!(find(&units(pat), "i", &[c]), None, "/{pat}/i on {c:#x}");
        }
    }
}

#[test]
fn icase_non_word_matches_kelvin_and_long_s_without_u() {
    for c in [KELVIN, LONG_S] {
        assert_eq!(find(&units(r"\W"), "i", &[c]), Some(0..1), "on {c:#x}");
    }
}

/// Class case folding with and without u, as V8 (Node 26) answers
/// `/^class$/i.test(text)` and `/^class$/iu.test(text)`.
#[test]
fn icase_class_folding_matches_v8() {
    // (class, text, with i, with iu)
    let cases = [
        ("[k]", "K", true, true),
        ("[k]", "\u{212A}", false, true),
        ("[s]", "\u{17F}", false, true),
        ("[ß]", "\u{1E9E}", false, true),
        ("[\u{1E9E}]", "ß", false, true),
        ("[ÿ]", "\u{178}", true, true),
        ("[µ]", "\u{39C}", true, true),
        ("[µ]", "\u{3BC}", true, true),
        ("[é]", "É", true, true),
        ("[a-z]", "\u{212A}", false, true),
        (r"\w", "\u{17F}", false, true),
        (r"\W", "\u{212A}", true, false),
        ("[^k]", "\u{212A}", true, false),
        ("[^k]", "K", false, false),
        ("[\u{390}]", "\u{1FD3}", false, true),
        ("[ǅ]", "ǆ", true, true),
        ("[ǅ]", "Ǆ", true, true),
    ];
    for (class, text, with_i, with_iu) in cases {
        let pattern = format!("^{class}$");
        for (flags, expected) in [("i", with_i), ("iu", with_iu)] {
            assert_eq!(
                find(&units(&pattern), flags, &units(text)).is_some(),
                expected,
                "UTF-16 or UCS-2 /{pattern}/{flags} on {text:?}"
            );
            let r = Regex::with_flags(&pattern, flags).unwrap();
            assert_eq!(
                r.find(text).is_some(),
                expected,
                "UTF-8 /{pattern}/{flags} on {text:?}"
            );
        }
    }
}

#[test]
fn icase_class_folds_kelvin_and_long_s_with_u() {
    assert_eq!(find(&units(r"[k]"), "iu", &[KELVIN]), Some(0..1));
    assert_eq!(find(&units(r"[s]"), "iu", &[LONG_S]), Some(0..1));
    assert_eq!(find(&units(r"\w"), "iu", &[KELVIN]), Some(0..1));
    assert_eq!(find(&units(r"\W"), "iu", &[KELVIN]), None);
}

#[test]
fn icase_single_char_does_not_fold_kelvin_without_u() {
    assert_eq!(find(&units("k"), "i", &[KELVIN]), None);
    assert_eq!(find(&units("s"), "i", &[LONG_S]), None);
}

// Without u, \u{...} is the identity escape `u` plus a quantifier.

#[test]
fn brace_escape_is_quantified_u_without_u() {
    for flags in ["", "i"] {
        let p = units(r"^\u{2}$");
        assert_eq!(find(&p, flags, &units("uu")), Some(0..2), "/{flags}");
        assert_eq!(find(&p, flags, &[0x2]), None, "/{flags}");
    }
}

#[test]
fn brace_escape_without_u_in_utf8() {
    // UTF-8 input follows the same syntax: a quantified `u`, or a literal `{` when
    // the braces are not a quantifier.
    let r = Regex::with_flags(r"^\u{2}$", "").unwrap();
    assert!(r.find("uu").is_some());
    let r = Regex::with_flags(r"\u{1F600}", "").unwrap();
    assert_eq!(r.find("u{1F600}").map(|m| m.range()), Some(0..8));
    assert!(r.find("😀").is_none());
}

#[test]
fn brace_escape_in_group_name_without_u() {
    // Group names use Unicode-mode escapes in every mode.
    let r = re(&units(r"(?<\u{1D49C}>a)"), "");
    assert_eq!(
        r.find_from_ucs2(&units("a"), 0)
            .next()
            .unwrap()
            .named_group("𝒜"),
        Some(0..1)
    );
}

#[test]
fn brace_escape_is_code_point_with_u() {
    assert_eq!(find(&units(r"^\u{2}$"), "u", &[0x2]), Some(0..1));
    assert_eq!(find(&units(r"^\u{1F600}$"), "u", &PAIR), Some(0..2));
}

// Without u, an escaped surrogate pair is two separate units.

#[test]
#[ignore = "escaped surrogate pairs are joined without u"]
fn escaped_surrogate_pair_matches_units_without_u() {
    for flags in ["", "i"] {
        let p = units(&esc_pair());
        assert_eq!(find(&p, flags, &PAIR), Some(0..2), "/{flags}");
    }
}

#[test]
#[ignore = "escaped surrogate pairs are joined without u"]
fn quantifier_after_escaped_pair_repeats_low_surrogate_without_u() {
    let p = units(&format!("{}+", esc_pair()));
    assert_eq!(find(&p, "", &[0xD83D, 0xDE00, 0xDE00]), Some(0..3));
}

#[test]
#[ignore = "escaped surrogate pairs are joined without u"]
fn escaped_pair_in_class_is_two_units_without_u() {
    let p = units(&format!("^[{}]$", esc_pair()));
    assert_eq!(find(&p, "", &[0xDE00]), Some(0..1));
    assert_eq!(find(&p, "", &PAIR), None);
}

#[test]
fn raw_surrogate_pair_is_two_units_without_u() {
    let p = [0xD83D, 0xDE00, u16::from(b'+')];
    assert_eq!(find(&p, "", &[0xD83D, 0xDE00, 0xDE00]), Some(0..3));
}

#[test]
fn escaped_surrogate_pair_is_one_code_point_with_u() {
    let p = units(&format!("^{}+$", esc_pair()));
    assert_eq!(find(&p, "u", &[0xD83D, 0xDE00, 0xD83D, 0xDE00]), Some(0..4));
}

#[test]
fn lone_surrogates_match_without_u() {
    assert_eq!(find(&units(&esc(&[0xDE00])), "", &PAIR), Some(1..2));
    assert_eq!(find(&[0xD83D], "", &PAIR), Some(0..1));
}

// A raw surrogate pair in a group name denotes one code point, in
// every mode.

/// `(?<𝒜>a)` with 𝒜 (U+1D49C) written as raw units.
fn named_group_with_raw_pair() -> Vec<u16> {
    let mut p = units("(?<");
    p.extend([0xD835, 0xDC9C]);
    p.extend(units(">a)"));
    p
}

#[test]
#[ignore = "raw surrogate pair in group name rejected without u"]
fn raw_pair_in_group_name_without_u() {
    let r = re(&named_group_with_raw_pair(), "");
    let m = r.find_from_ucs2(&units("a"), 0).next().unwrap();
    assert_eq!(m.named_group("𝒜"), Some(0..1));
}

#[test]
#[ignore = "no adapter joins raw surrogate pairs in u-mode patterns"]
fn raw_pair_in_group_name_with_u() {
    let r = re(&named_group_with_raw_pair(), "u");
    let m = r.find_from_utf16(&units("a"), 0).next().unwrap();
    assert_eq!(m.named_group("𝒜"), Some(0..1));
}

#[test]
fn astral_code_point_in_group_name_with_u() {
    let r = Regex::from_unicode("(?<𝒜>a)".chars().map(u32::from), "u").unwrap();
    let m = r.find_from_utf16(&units("a"), 0).next().unwrap();
    assert_eq!(m.named_group("𝒜"), Some(0..1));
}

// Only lookaheads are quantifiable; \b and \B are not.

#[test]
fn quantified_word_boundary_is_error_without_u() {
    for pat in [r"\b+", r"\b{2}", r"\B+", r"\B*", r"a\b?"] {
        assert!(compile(&units(pat), "").is_err(), "/{pat}/ compiled");
    }
}

#[test]
fn quantified_word_boundary_is_error_with_u() {
    for pat in [r"\b+", r"\b{2}", r"\B+", r"\B*", r"a\b?"] {
        assert!(compile(&units(pat), "u").is_err(), "/{pat}/u compiled");
    }
}

#[test]
fn quantified_lookahead_is_allowed_without_u() {
    assert_eq!(find(&units(r"(?=a)+a"), "", &units("a")), Some(0..1));
    assert!(compile(&units(r"(?=a)+"), "u").is_err());
}

// Values above U+10FFFF are not code points, wherever they appear.
#[test]
fn out_of_range_code_point_is_error() {
    const BIG: u32 = 0x11_0000;
    let lit = |s: &str| s.chars().map(u32::from).collect::<Vec<_>>();
    let mut cases = Vec::new();
    for big in [BIG, u32::MAX] {
        // A literal, an identity escape, a class range, a group name.
        cases.push(vec![big]);
        cases.push([lit("\\"), vec![big]].concat());
        cases.push([lit("[a-"), vec![big], lit("]")].concat());
        cases.push([lit("(?<a"), vec![big], lit(">x)")].concat());
    }
    for pattern in &cases {
        for flags in ["", "u", "i", "ui"] {
            let cps = pattern.iter().copied();
            let e = Regex::from_unicode(cps, flags).unwrap_err();
            assert!(
                e.text.contains("above the maximum code point"),
                "{pattern:x?} /{flags}: {e}"
            );
        }
    }
}
