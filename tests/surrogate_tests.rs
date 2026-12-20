//! Tests for patterns and inputs which `&str` cannot express: lone surrogates
//! and split surrogate pairs. Expected results follow V8.

#![cfg(feature = "utf16")]

pub mod common;
use common::*;

/// Return pattern text, escaping each unit as `\uXXXX`.
fn esc(us: &[u16]) -> String {
    us.iter().map(|u| format!("\\u{u:04X}")).collect()
}

/// Return the range of the first match in `input`, if any.
fn find(re: &TestCompiledRegex, input: &[u16]) -> Option<regress::Range> {
    re.find_u16(input).map(|m| m.range())
}

/// U+1F996 T-REX, a surrogate pair in UTF-16.
const T_REX: [u16; 2] = [0xD83E, 0xDD96];

// Without u, an escaped surrogate pair is two separate units.

#[test]
#[ignore = "escaped surrogate pairs are joined without u"]
fn escaped_surrogate_pair_matches_units_without_u() {
    test_with_u16_configs(|tc| {
        for flags in ["", "i"] {
            let re = tc.compile_u16(&to_utf16(&esc(&T_REX)), flags);
            assert_eq!(find(&re, &T_REX), Some(0..2), "/{flags}");
        }
    });
}

#[test]
#[ignore = "escaped surrogate pairs are joined without u"]
fn quantifier_after_escaped_pair_repeats_low_surrogate_without_u() {
    test_with_u16_configs(|tc| {
        let re = tc.compile_u16(&to_utf16(&format!("{}+", esc(&T_REX))), "");
        assert_eq!(find(&re, &[0xD83E, 0xDD96, 0xDD96]), Some(0..3));
    });
}

#[test]
#[ignore = "escaped surrogate pairs are joined without u"]
fn escaped_pair_in_class_is_two_units_without_u() {
    test_with_u16_configs(|tc| {
        let re = tc.compile_u16(&to_utf16(&format!("^[{}]$", esc(&T_REX))), "");
        assert_eq!(find(&re, &[0xDD96]), Some(0..1));
        assert_eq!(find(&re, &T_REX), None);
    });
}

#[test]
fn raw_surrogate_pair_is_two_units_without_u() {
    test_with_u16_configs(|tc| {
        let re = tc.compile_u16(&[0xD83E, 0xDD96, u16::from(b'+')], "");
        assert_eq!(find(&re, &[0xD83E, 0xDD96, 0xDD96]), Some(0..3));
    });
}

#[test]
fn escaped_surrogate_pair_is_one_code_point_with_u() {
    test_with_u16_configs(|tc| {
        let re = tc.compile_u16(&to_utf16(&format!("^{}+$", esc(&T_REX))), "u");
        assert_eq!(find(&re, &[0xD83E, 0xDD96, 0xD83E, 0xDD96]), Some(0..4));
    });
}

// A high surrogate escape only pairs with a low one; any other escape after it
// stands alone.
#[test]
fn high_surrogate_escape_before_other_escape() {
    test_with_u16_configs(|tc| {
        for flags in ["", "u"] {
            let re = tc.compile_u16(&to_utf16(r"\uD83E\u0041"), flags);
            assert_eq!(find(&re, &[0xD83E, 0x41]), Some(0..2), "/{flags}");

            let re = tc.compile_u16(&to_utf16(r"^[\uD800-\uDBFF\uFFFF]$"), flags);
            assert_eq!(find(&re, &[0xD83E]), Some(0..1), "/{flags}");
            assert_eq!(find(&re, &[0xFFFF]), Some(0..1), "/{flags}");
            assert_eq!(find(&re, &to_utf16("F")), None, "/{flags}");
        }

        // \u{...} never pairs, so this is two lone surrogates.
        let re = tc.compile_u16(&to_utf16(r"\uD83E\u{DD96}"), "u");
        assert_eq!(find(&re, &T_REX), None);
    });
}

// UTF-16 input is matched by code point. A backreference to a lone surrogate
// can match another lone surrogate, but not half of a pair.
#[test]
fn backreference_does_not_split_pair_with_u() {
    test_with_u16_configs(|tc| {
        let re = tc.compile_u16(&to_utf16(r"(\uD83E)\1"), "u");
        // Two lone high surrogates.
        assert_eq!(find(&re, &[0xD83E, 0xD83E, 0x41]), Some(0..2));
        // A lone high surrogate, then T_REX.
        assert_eq!(find(&re, &[0xD83E, 0xD83E, 0xDD96]), None);

        // Lookbehinds match backwards, so here \1 ends at the low surrogate.
        let re = tc.compile_u16(&to_utf16(r"(?<=\1(\uDD96))$"), "u");
        // Two lone low surrogates.
        assert_eq!(find(&re, &[0x41, 0xDD96, 0xDD96]), Some(3..3));
        // T_REX, then a lone low surrogate.
        assert_eq!(find(&re, &[0xD83E, 0xDD96, 0xDD96]), None);
    });
}

#[test]
fn lone_surrogates_match_without_u() {
    test_with_u16_configs(|tc| {
        let low = tc.compile_u16(&to_utf16(&esc(&[0xDD96])), "");
        assert_eq!(find(&low, &T_REX), Some(1..2));
        let high = tc.compile_u16(&[0xD83E], "");
        assert_eq!(find(&high, &T_REX), Some(0..1));
    });
}

// A raw surrogate pair in a group name denotes one code point, in
// every mode.

/// `(?<𝒜>a)` with 𝒜 (U+1D49C) written as raw units.
fn named_group_with_raw_pair() -> Vec<u16> {
    let mut p = to_utf16("(?<");
    p.extend([0xD835, 0xDC9C]);
    p.extend(to_utf16(">a)"));
    p
}

#[test]
#[ignore = "raw surrogate pair in group name rejected without u"]
fn raw_pair_in_group_name_without_u() {
    test_with_u16_configs(|tc| raw_pair_in_group_name_tc(tc, ""))
}

#[test]
#[ignore = "no adapter joins raw surrogate pairs in u-mode patterns"]
fn raw_pair_in_group_name_with_u() {
    test_with_u16_configs(|tc| raw_pair_in_group_name_tc(tc, "u"))
}

fn raw_pair_in_group_name_tc(tc: TestConfig, flags: &str) {
    let re = tc.compile_u16(&named_group_with_raw_pair(), flags);
    let m = re.find_u16(&to_utf16("a")).unwrap();
    assert_eq!(m.named_group("𝒜"), Some(0..1));
}
