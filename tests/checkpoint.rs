//! A checked search asks a checkpoint whether to go on, and stops when told.

use regress::{BudgetedMatch, Checkpoint, Regex};

/// Says yes `allowed` times, then no, and counts how often it was asked.
#[derive(Debug)]
struct Countdown {
    allowed: usize,
    asked: usize,
}

impl Countdown {
    fn new(allowed: usize) -> Self {
        Self { allowed, asked: 0 }
    }
}

impl Checkpoint for &mut Countdown {
    fn proceed(&mut self) -> bool {
        self.asked += 1;
        self.asked <= self.allowed
    }
}

#[cfg(feature = "utf16")]
fn units(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

/// Whether a checked search found what the unchecked iterator finds.
fn same(checked: &BudgetedMatch, expected: Option<regress::Match>) -> bool {
    match (checked, expected) {
        (BudgetedMatch::Match(m), Some(e)) => m.range() == e.range() && m.captures == e.captures,
        (BudgetedMatch::NoMatch, None) => true,
        _ => false,
    }
}

/// The canonical exponential shape stops as soon as the checkpoint says no,
/// and the checkpoint is not asked again.
#[test]
fn exponential_pattern_stops_when_the_checkpoint_says_no() {
    let re = Regex::new(r"^(a+)+$").unwrap();
    let hay = "a".repeat(40) + "!";
    let mut c = Countdown::new(3);
    assert!(matches!(
        re.find_from_checked(&hay, 0, 10_000, &mut c),
        BudgetedMatch::BudgetExhausted
    ));
    assert_eq!(c.asked, 4);
}

/// A closure is a checkpoint.
#[test]
fn a_closure_is_a_checkpoint() {
    let re = Regex::new(r"^(a+)+$").unwrap();
    let hay = "a".repeat(40) + "!";
    let mut asked = 0;
    let result = re.find_from_checked(&hay, 0, 10_000, || {
        asked += 1;
        asked < 5
    });
    assert!(matches!(result, BudgetedMatch::BudgetExhausted));
    assert_eq!(asked, 5);
}

/// A checkpoint that always says yes leaves the answer alone, even when asked
/// at every step: the match, its captures, and no match.
#[test]
fn a_checkpoint_that_says_yes_does_not_change_the_answer() {
    let cases: &[(&str, &str, &str, usize)] = &[
        (r"(\w+)@(\w+)\.com", "", "mail me at bob@example.com ok", 0),
        (r"(\d+)-(\d+)", "", "ab 12-345 x", 0),
        (r"(\w)\1", "", "Frankly, Miss Piggy", 0),
        (r"(\w)\1", "i", "Frankly, MiSs Piggy", 0),
        (r"(?<=x)y", "", "xyxy", 1),
        (r"(?<=x)y", "", "xyxy", 2),
        (r"(?<year>\d{4})", "", "Today is 2020-20-05", 3),
        (r"a|ab|abc", "", "zzabc", 0),
        (r"(a+)+$", "", "aaaa!", 0),
        (r"(?!.*-$)^a", "", "a--", 0),
        (r"b.", "u", "a😀b😀c", 0),
        (r"[\p{L}--[a-z]]+", "v", "abcDÉFghi", 0),
        (r"q", "", "abc", 0),
        (r"", "", "abc", 3),
        (r"x", "", "abc", 7),
    ];
    for &(pattern, flags, hay, start) in cases {
        let re = Regex::with_flags(pattern, flags).unwrap();
        let expected = re.find_from(hay, start).next();
        let mut asked = 0;
        let checked = re.find_from_checked(hay, start, 1, || {
            asked += 1;
            true
        });
        assert!(
            same(&checked, expected),
            "{pattern} on {hay:?}: {checked:?}"
        );
        let mut c = Countdown::new(usize::MAX);
        let checked = re.find_from_checked(hay, start, 1_000_000, &mut c);
        assert!(
            same(&checked, re.find_from(hay, start).next()),
            "{pattern} on {hay:?}: {checked:?}"
        );
    }
}

/// The UTF-16 and UCS-2 searches give the same answers as their unchecked
/// iterators, in code units: an astral character counts as two, and a lone
/// surrogate is matched as one unit.
#[cfg(feature = "utf16")]
#[test]
fn utf16_and_ucs2_checkpoints_do_not_change_the_answer() {
    let cases: &[(&str, &str, Vec<u16>, usize)] = &[
        (
            r"(\w+)@(\w+)\.com",
            "",
            units("mail me at bob@example.com ok"),
            0,
        ),
        (r"b.", "u", units("a😀b😀c"), 0),
        (r"\uD800.", "", vec![0x61, 0xD800, 0x62, 0x63], 0),
        (r"(?<=x)y", "", units("xyxy"), 2),
        (r"(\w)\1", "i", units("Frankly, MiSs Piggy"), 0),
        (r"[\p{L}--[a-z]]+", "v", units("abcDÉFghi"), 0),
        (r"z", "", units("xyxy"), 0),
    ];
    for (pattern, flags, hay, start) in cases {
        let re = Regex::with_flags(pattern, *flags).unwrap();
        let pairs = [
            (
                "UTF-16",
                re.find_from_utf16_checked(hay, *start, 1, || true),
                re.find_from_utf16(hay, *start).next(),
            ),
            (
                "UCS-2",
                re.find_from_ucs2_checked(hay, *start, 1, || true),
                re.find_from_ucs2(hay, *start).next(),
            ),
        ];
        for (encoding, checked, expected) in pairs {
            assert!(
                same(&checked, expected),
                "{encoding} {pattern}: {checked:?}"
            );
        }
    }
}

/// Stopping does not skip to a later start, where the answer would be wrong.
#[test]
fn stopping_does_not_skip_to_a_later_start() {
    // At 0, the middle branch explodes before `a*c` would match 0..31.
    // The `b` at 31 matches without backtracking.
    let re = Regex::new(r"b|(?:a+)+!|a*c").unwrap();
    let hay = "a".repeat(30) + "cb";
    let mut c = Countdown::new(2);
    assert!(matches!(
        re.find_from_checked(&hay, 0, 10_000, &mut c),
        BudgetedMatch::BudgetExhausted
    ));
    assert_eq!(c.asked, 3);
}

/// Stopping inside a lookaround, even a negative one, stops the search.
#[test]
fn stopping_in_a_lookaround_stops_the_search() {
    // The lookahead body matches via `a*c`, so the correct answer is no match.
    let re = Regex::new(r"^(?!(?:a+)+!|a*c)").unwrap();
    let hay = "a".repeat(30) + "c";
    let mut c = Countdown::new(2);
    assert!(matches!(
        re.find_from_checked(&hay, 0, 10_000, &mut c),
        BudgetedMatch::BudgetExhausted
    ));
    assert_eq!(c.asked, 3);
    // Same for a negative lookbehind, which runs backwards. The body matches
    // via `ax`, so the correct answer is again no match.
    let re = Regex::new(r"x(?<!!(?:a+)+x|ax)").unwrap();
    let hay = "c".to_string() + &"a".repeat(30) + "x";
    let mut c = Countdown::new(2);
    assert!(matches!(
        re.find_from_checked(&hay, 0, 10_000, &mut c),
        BudgetedMatch::BudgetExhausted
    ));
    assert_eq!(c.asked, 3);
}

/// The UTF-16 and UCS-2 searches stop the same way.
#[cfg(feature = "utf16")]
#[test]
fn utf16_and_ucs2_searches_stop_when_the_checkpoint_says_no() {
    let re = Regex::new(r"^(a+)+$").unwrap();
    let hay = units(&("a".repeat(40) + "!"));
    let mut c = Countdown::new(3);
    assert!(matches!(
        re.find_from_utf16_checked(&hay, 0, 10_000, &mut c),
        BudgetedMatch::BudgetExhausted
    ));
    assert_eq!(c.asked, 4);
    let mut c = Countdown::new(3);
    assert!(matches!(
        re.find_from_ucs2_checked(&hay, 0, 10_000, &mut c),
        BudgetedMatch::BudgetExhausted
    ));
    assert_eq!(c.asked, 4);
}

/// Work between backtracks counts too. At each start the lookahead walks to
/// the end of the text and backtracks only once, so a budget of backtracks
/// misses most of the work; a checked search counts the walks.
#[test]
fn a_lookahead_walking_the_text_counts_its_walks() {
    const N: usize = 1 << 12;
    const EVERY: usize = 1 << 10;
    let re = Regex::new(r"(?!.*-$)^a").unwrap();
    let hay = "-".repeat(N);
    let mut c = Countdown::new(usize::MAX);
    assert!(matches!(
        re.find_from_checked(&hay, 0, EVERY, &mut c),
        BudgetedMatch::NoMatch
    ));
    // The walks cover N * (N + 1) / 2 characters, 16 to a step. Each walk
    // rounds down by less than a step.
    let walked_steps = N * (N + 1) / 2 / 16 - N;
    assert!(
        c.asked >= walked_steps / EVERY,
        "asked {} times, expected at least {}",
        c.asked,
        walked_steps / EVERY
    );
    let mut c = Countdown::new(0);
    assert!(matches!(
        re.find_from_checked(&hay, 0, EVERY, &mut c),
        BudgetedMatch::BudgetExhausted
    ));
    assert_eq!(c.asked, 1);
}

/// A backreference's comparison counts by its length.
#[test]
fn a_backreference_counts_what_it_compares() {
    const N: usize = 1000;
    const EVERY: usize = 1000;
    // Few instructions per iteration, but each compares N characters.
    let re = Regex::new(r"^(a{1000})\1{1000}").unwrap();
    let hay = "a".repeat(N * (N + 1));
    let mut c = Countdown::new(usize::MAX);
    match re.find_from_checked(&hay, 0, EVERY, &mut c) {
        BudgetedMatch::Match(m) => assert_eq!(m.range(), 0..hay.len()),
        other => panic!("expected a match, got {other:?}"),
    }
    let compared_steps = N * N / 16;
    assert!(
        c.asked >= compared_steps / EVERY,
        "asked {} times, expected at least {}",
        c.asked,
        compared_steps / EVERY
    );
}

/// `start` behaves as it does for `find_from`: offsets are absolute and
/// lookbehind sees the text before them.
#[test]
fn checked_search_honours_the_start_offset() {
    let re = Regex::new(r"(?<=x)y").unwrap();
    match re.find_from_checked("xyxy", 2, 1, || true) {
        BudgetedMatch::Match(m) => assert_eq!(m.range(), 3..4),
        other => panic!("expected the second occurrence, got {other:?}"),
    }
    assert!(matches!(
        re.find_from_checked("xyxy", 10, 1, || true),
        BudgetedMatch::NoMatch
    ));
}

/// A `start` inside a UTF-8 character panics, as for `find_from`.
#[test]
#[should_panic(expected = "start index is not on a char boundary")]
fn str_start_inside_a_character_panics() {
    let re = Regex::with_flags(r".", "u").unwrap();
    let _ = re.find_from_checked("é!", 1, 1, || true);
}

/// A `start` on a low surrogate begins at the pair's high surrogate, as for
/// the unchecked UTF-16 iterator, and an out-of-range `start` is no match.
#[cfg(feature = "utf16")]
#[test]
fn utf16_start_handling_matches_the_iterator() {
    let hay = units("😀");
    let re = Regex::with_flags(r".", "u").unwrap();
    match re.find_from_utf16_checked(&hay, 1, 1, || true) {
        BudgetedMatch::Match(m) => assert_eq!(m.range(), 0..2),
        other => panic!("expected a match from the high surrogate, got {other:?}"),
    }
    let re = Regex::with_flags(r"\uDE00", "u").unwrap();
    assert!(matches!(
        re.find_from_utf16_checked(&hay, 1, 1, || true),
        BudgetedMatch::NoMatch
    ));
    let re = Regex::new("a").unwrap();
    let hay = units("aaa");
    assert!(matches!(
        re.find_from_utf16_checked(&hay, 10, 1, || true),
        BudgetedMatch::NoMatch
    ));
    assert!(matches!(
        re.find_from_ucs2_checked(&hay, 10, 1, || true),
        BudgetedMatch::NoMatch
    ));
}

/// A one-character loop is asked within its walk, not only after it: a long
/// walk asks once per interval, and stops partway once told to.
#[test]
fn a_long_walk_is_asked_as_it_goes() {
    const N: usize = 1 << 20;
    const EVERY: usize = 1 << 8;
    let hay = "a".repeat(N);
    for pattern in [format!("^(?=a{{{N}}}$)b"), "^(?=a*$)b".to_string()] {
        let re = Regex::new(&pattern).unwrap();
        let mut c = Countdown::new(usize::MAX);
        assert!(matches!(
            re.find_from_checked(&hay, 0, EVERY, &mut c),
            BudgetedMatch::NoMatch
        ));
        assert!(
            c.asked >= N / 16 / EVERY,
            "{pattern}: asked {} times, expected at least {}",
            c.asked,
            N / 16 / EVERY
        );
        let mut c = Countdown::new(10);
        assert!(matches!(
            re.find_from_checked(&hay, 0, EVERY, &mut c),
            BudgetedMatch::BudgetExhausted
        ));
        assert_eq!(c.asked, 11, "{pattern}");
    }
}

/// The UTF-16 and UCS-2 searches are asked within a walk too.
#[cfg(feature = "utf16")]
#[test]
fn a_long_utf16_walk_is_asked_as_it_goes() {
    const N: usize = 1 << 20;
    const EVERY: usize = 1 << 8;
    let hay = units(&"a".repeat(N));
    let re = Regex::new(&format!("^(?=a{{{N}}}$)b")).unwrap();
    let mut c = Countdown::new(10);
    assert!(matches!(
        re.find_from_utf16_checked(&hay, 0, EVERY, &mut c),
        BudgetedMatch::BudgetExhausted
    ));
    assert_eq!(c.asked, 11);
    let mut c = Countdown::new(10);
    assert!(matches!(
        re.find_from_ucs2_checked(&hay, 0, EVERY, &mut c),
        BudgetedMatch::BudgetExhausted
    ));
    assert_eq!(c.asked, 11);
}

/// A case-insensitive backreference, which compares a character at a time,
/// is asked within its comparison as well.
#[test]
fn a_long_case_insensitive_backreference_is_asked_as_it_goes() {
    const N: usize = 1 << 18;
    const EVERY: usize = 1 << 8;
    let re = Regex::with_flags(r"^(a*)x\1$", "i").unwrap();
    let hay = "a".repeat(N) + "x" + &"A".repeat(N);
    let mut c = Countdown::new(usize::MAX);
    match re.find_from_checked(&hay, 0, EVERY, &mut c) {
        BudgetedMatch::Match(m) => assert_eq!(m.range(), 0..hay.len()),
        other => panic!("expected a match, got {other:?}"),
    }
    // The loop walks N characters and the backreference compares N more.
    assert!(
        c.asked >= 2 * N / 16 / EVERY - 1,
        "asked {} times, expected at least {}",
        c.asked,
        2 * N / 16 / EVERY - 1
    );
    // Allowed to go on a little past the walk, it stops in the comparison.
    let allowed = N / 16 / EVERY + 10;
    let mut c = Countdown::new(allowed);
    assert!(matches!(
        re.find_from_checked(&hay, 0, EVERY, &mut c),
        BudgetedMatch::BudgetExhausted
    ));
    assert_eq!(c.asked, allowed + 1);
}
