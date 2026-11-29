//! A backtracking budget bounds the work one search may do.

use regress::{BudgetedMatch, Regex};

/// The canonical exponential shape. Unbudgeted this takes minutes at n = 40;
/// with a budget it returns immediately and says so.
#[test]
fn exponential_pattern_reports_exhaustion_instead_of_running_away() {
    let re = Regex::new(r"^(a+)+$").unwrap();
    let hay = "a".repeat(40) + "!";
    assert!(matches!(
        re.find_from_budgeted(&hay, 0, 100_000),
        BudgetedMatch::BudgetExhausted
    ));
}

/// A budget generous enough for the search leaves the answer alone — both the
/// match and the no-match case, and the capture spans with them.
#[test]
fn a_sufficient_budget_does_not_change_the_answer() {
    let re = Regex::new(r"(\w+)@(\w+)\.com").unwrap();
    match re.find_from_budgeted("mail me at bob@example.com ok", 0, 1_000_000) {
        BudgetedMatch::Match(m) => {
            assert_eq!(m.range(), 11..26);
            assert_eq!(m.group(1), Some(11..14));
            assert_eq!(m.group(2), Some(15..22));
        }
        other => panic!(
            "expected a match, got {:?}",
            matches!(other, BudgetedMatch::NoMatch)
        ),
    }
    assert!(matches!(
        re.find_from_budgeted("nothing here", 0, 1_000_000),
        BudgetedMatch::NoMatch
    ));
}

/// The budget is per search, not per process: an exhausted search does not
/// poison a later one, and `find` itself stays unbudgeted.
#[test]
fn the_budget_is_per_search() {
    let re = Regex::new(r"^(a+)+$").unwrap();
    let hay = "a".repeat(40) + "!";
    assert!(matches!(
        re.find_from_budgeted(&hay, 0, 1_000),
        BudgetedMatch::BudgetExhausted
    ));
    assert!(matches!(
        re.find_from_budgeted("aaaa", 0, 1_000),
        BudgetedMatch::Match(_)
    ));
    assert!(Regex::new("ab").unwrap().find("xxabxx").is_some());
}

/// `start` behaves as it does for `find_from` — offsets are absolute and
/// lookbehind sees the text before them.
#[test]
fn budgeted_search_honours_the_start_offset() {
    let re = Regex::new(r"(?<=x)y").unwrap();
    assert!(matches!(
        re.find_from_budgeted("xyxy", 1, 1_000_000),
        BudgetedMatch::Match(_)
    ));
    match re.find_from_budgeted("xyxy", 2, 1_000_000) {
        BudgetedMatch::Match(m) => assert_eq!(m.range(), 3..4),
        _ => panic!("expected the second occurrence"),
    }
}

/// Abort the entire match if we exhaust the budget at a start position.
#[test]
fn exhaustion_does_not_skip_to_a_later_start() {
    // At 0, the middle branch explodes before `a*c` would match 0..31.
    // The `b` at 31 matches without backtracking.
    let re = Regex::new(r"b|(?:a+)+!|a*c").unwrap();
    let hay = "a".repeat(30) + "cb";
    assert!(matches!(
        re.find_from_budgeted(&hay, 0, 100_000),
        BudgetedMatch::BudgetExhausted
    ));
}

/// Abort the entire match if we exhaust the budget inside a lookaround, even a
/// negative one.
#[test]
fn exhaustion_in_a_lookaround_aborts_the_search() {
    // The lookahead body matches via `a*c`, so the correct answer is no match.
    let re = Regex::new(r"^(?!(?:a+)+!|a*c)").unwrap();
    let hay = "a".repeat(30) + "c";
    assert!(matches!(
        re.find_from_budgeted(&hay, 0, 100_000),
        BudgetedMatch::BudgetExhausted
    ));
    // Same for a negative lookbehind, which runs backwards. The body matches
    // via `ax`, so the correct answer is again no match.
    let re = Regex::new(r"x(?<!!(?:a+)+x|ax)").unwrap();
    let hay = "c".to_string() + &"a".repeat(30) + "x";
    assert!(matches!(
        re.find_from_budgeted(&hay, 0, 100_000),
        BudgetedMatch::BudgetExhausted
    ));
}

/// The UTF-16 and UCS-2 searches take the same budget and report exhaustion
/// the same way.
#[cfg(feature = "utf16")]
#[test]
fn utf16_and_ucs2_searches_report_exhaustion() {
    let re = Regex::new(r"^(a+)+$").unwrap();
    let hay: Vec<u16> = ("a".repeat(40) + "!").encode_utf16().collect();
    assert!(matches!(
        re.find_from_utf16_budgeted(&hay, 0, 100_000),
        BudgetedMatch::BudgetExhausted
    ));
    assert!(matches!(
        re.find_from_ucs2_budgeted(&hay, 0, 100_000),
        BudgetedMatch::BudgetExhausted
    ));
    let ok: Vec<u16> = "aaaa".encode_utf16().collect();
    assert!(matches!(
        re.find_from_utf16_budgeted(&ok, 0, 1_000),
        BudgetedMatch::Match(_)
    ));
}

/// The caller's budget is the one applied: a search that only matches after
/// tens of thousands of backtracks gives up under a small budget and matches
/// under a large one.
#[cfg(feature = "utf16")]
#[test]
fn utf16_and_ucs2_searches_honour_the_given_budget() {
    // The first branch explodes before the second matches the whole input.
    let re = Regex::new(r"^(?:(?:a+)+!|a*c)").unwrap();
    let hay: Vec<u16> = ("a".repeat(16) + "c").encode_utf16().collect();
    assert!(matches!(
        re.find_from_utf16_budgeted(&hay, 0, 1_000),
        BudgetedMatch::BudgetExhausted
    ));
    assert!(matches!(
        re.find_from_ucs2_budgeted(&hay, 0, 1_000),
        BudgetedMatch::BudgetExhausted
    ));
    match re.find_from_utf16_budgeted(&hay, 0, 10_000_000) {
        BudgetedMatch::Match(m) => assert_eq!(m.range(), 0..17),
        _ => panic!("expected a match with a large budget"),
    }
    match re.find_from_ucs2_budgeted(&hay, 0, 10_000_000) {
        BudgetedMatch::Match(m) => assert_eq!(m.range(), 0..17),
        _ => panic!("expected a match with a large budget"),
    }
}

/// With a sufficient budget, the UTF-16 and UCS-2 searches give the same
/// answer as their unbudgeted iterators, in code units: an astral character
/// counts as two, and a lone surrogate is matched as one unit.
#[cfg(feature = "utf16")]
#[test]
fn utf16_and_ucs2_budget_does_not_change_the_answer() {
    let cases: &[(&str, &str, Vec<u16>, usize)] = &[
        (
            r"(\w+)@(\w+)\.com",
            "",
            "mail me at bob@example.com ok".encode_utf16().collect(),
            0,
        ),
        (r"b.", "u", "a😀b😀c".encode_utf16().collect(), 0),
        (r"\uD800.", "", vec![0x61, 0xD800, 0x62, 0x63], 0),
        (r"(?<=x)y", "", "xyxy".encode_utf16().collect(), 2),
        (r"z", "", "xyxy".encode_utf16().collect(), 0),
    ];
    for (pattern, flags, hay, start) in cases {
        let re = Regex::with_flags(pattern, *flags).unwrap();
        let pairs = [
            (
                "UTF-16",
                re.find_from_utf16_budgeted(hay, *start, 1_000_000),
                re.find_from_utf16(hay, *start).next(),
            ),
            (
                "UCS-2",
                re.find_from_ucs2_budgeted(hay, *start, 1_000_000),
                re.find_from_ucs2(hay, *start).next(),
            ),
        ];
        for (encoding, budgeted, expected) in pairs {
            match (budgeted, expected) {
                (BudgetedMatch::Match(m), Some(e)) => {
                    assert_eq!(m.range(), e.range(), "{encoding} {pattern}");
                    assert_eq!(m.captures, e.captures, "{encoding} {pattern}");
                }
                (BudgetedMatch::NoMatch, None) => {}
                _ => panic!("budgeted and unbudgeted {encoding} searches disagree for {pattern}"),
            }
        }
    }
}

/// An out-of-range `start` is no match, as for the unbudgeted iterator.
#[cfg(feature = "utf16")]
#[test]
fn utf16_start_past_the_end_is_no_match() {
    let re = Regex::new("a").unwrap();
    let hay: Vec<u16> = "aaa".encode_utf16().collect();
    assert!(re.find_from_utf16(&hay, 10).next().is_none());
    assert!(matches!(
        re.find_from_utf16_budgeted(&hay, 10, 1_000),
        BudgetedMatch::NoMatch
    ));
}

/// The budget counts the work between backtracks too, not only backtracks:
/// each of these does all of its work in a handful of them, in time that
/// grows with the subject. Unbudgeted they finish (no match, or a match);
/// counted by backtracks alone, a budget of 10,000 would let each run on.
#[test]
fn forward_work_counts_against_the_budget() {
    let long = "a".repeat(200_000);
    for (what, pattern, hay) in [
        // A million loop iterations, then one backtrack.
        (
            "loop iterations",
            r"^(?:a{100}){2000}b".to_string(),
            long.clone(),
        ),
        // One scan of the subject by a one-character loop, and no backtrack.
        (
            "a one-character loop's run",
            r"^a*$".to_string(),
            long.clone(),
        ),
        // A lookahead that scans to the end at every position.
        (
            "scans inside a lookahead",
            r"^(?:(?=a*$)a)*b".to_string(),
            "a".repeat(2_000),
        ),
        // 199 comparisons of 1,000 code units, then one backtrack.
        (
            "backreferences",
            r"^(a{1000})\1{199}b".to_string(),
            long.clone(),
        ),
        // One comparison of 199,999 bytes.
        (
            "a long literal",
            format!("^(?:x|{}b)", "a".repeat(199_999)),
            long.clone(),
        ),
    ] {
        let re = Regex::new(&pattern).unwrap();
        assert!(
            matches!(
                re.find_from_budgeted(&hay, 0, 10_000),
                BudgetedMatch::BudgetExhausted
            ),
            "{what}"
        );
        assert!(
            !matches!(
                re.find_from_budgeted(&hay, 0, 10_000_000),
                BudgetedMatch::BudgetExhausted
            ),
            "{what}"
        );
    }
}

/// A checkpoint is asked every `steps` steps: while it says to go on the
/// search gives the answer an unbudgeted one gives, captures included, however
/// often it is asked; once it says stop, the search is over.
#[test]
fn a_checkpoint_decides_when_a_search_stops() {
    let hay = "x".repeat(600) + " mail bob@example.com ok";
    for (pattern, flags) in [
        (r"(\w+)@(\w+)\.com", ""),
        (r"(?:(?=x*\s)x)*\smail (\w+)", ""),
        (r"(x+?)\1 mail", ""),
        (r"(?<=((?:xx)+)\s)MAIL", "i"),
        (r"^(?:x{3}){200}y", ""),
    ] {
        let re = Regex::with_flags(pattern, flags).unwrap();
        let plain = re.find(&hay).map(|m| (m.range(), m.captures));
        let mut asked = 0;
        let checked = re.find_from_checked(&hay, 0, 7, &mut || {
            asked += 1;
            true
        });
        let checked = match checked {
            BudgetedMatch::Match(m) => Some((m.range(), m.captures)),
            BudgetedMatch::NoMatch => None,
            BudgetedMatch::BudgetExhausted => panic!("{pattern}: gave up"),
        };
        assert_eq!(checked, plain, "{pattern}");
        assert!(asked > 10, "{pattern}: asked {asked} times");

        let mut asked = 0;
        let stopped = re.find_from_checked(&hay, 0, 7, &mut || {
            asked += 1;
            asked < 3
        });
        assert!(
            matches!(stopped, BudgetedMatch::BudgetExhausted),
            "{pattern}"
        );
        assert_eq!(asked, 3, "{pattern}");
    }
}

/// A `start` on a low surrogate begins at the pair's high surrogate, as for
/// the unbudgeted UTF-16 iterator, so half a pair is never matched alone.
#[cfg(feature = "utf16")]
#[test]
fn utf16_start_inside_a_surrogate_pair_moves_back() {
    let hay: Vec<u16> = "😀".encode_utf16().collect();
    let re = Regex::with_flags(r".", "u").unwrap();
    assert_eq!(re.find_from_utf16(&hay, 1).next().unwrap().range(), 0..2);
    match re.find_from_utf16_budgeted(&hay, 1, 1_000) {
        BudgetedMatch::Match(m) => assert_eq!(m.range(), 0..2),
        _ => panic!("expected a match from the high surrogate"),
    }
    let re = Regex::with_flags(r"\uDE00", "u").unwrap();
    assert!(re.find_from_utf16(&hay, 1).next().is_none());
    assert!(matches!(
        re.find_from_utf16_budgeted(&hay, 1, 1_000),
        BudgetedMatch::NoMatch
    ));
}

/// A `start` inside a UTF-8 character panics, as for `find_from`.
#[test]
#[should_panic(expected = "start index is not on a char boundary")]
fn str_start_inside_a_character_panics() {
    let re = Regex::with_flags(r".", "u").unwrap();
    let _ = re.find_from_budgeted("é!", 1, 1_000);
}
