//! Cross-backend throughput benchmark ported from [rebar], BurntSushi's
//! cross-language regex benchmark suite (Unlicense / public domain).
//!
//! Same basic approach as `realistic_bench.rs` — a self-contained, hand-rolled
//! (no criterion, no config files) harness that runs literal Rust arrays of
//! cases through all four regress backends (backtrack/pikevm/nfa/tdfa, plus
//! tdfa-jit when that feature is enabled) and the vendored `regex` crate as a
//! reference, with a cross-backend agreement canary. What's new here: each
//! case also carries an *expected* match count taken from rebar's own
//! independently cross-checked oracle, so beyond "do regress's backends agree
//! with each other" this also asks "does regress agree with an external
//! source of truth" — printed as a second, distinct marker when it doesn't.
//!
//! Three groups, each a hand-port of one rebar TOML file:
//!
//! - **Sherlock** (`benchmarks/definitions/imported/sherlock.toml`): rebar's
//!   own port of the classic rust-regex "Sherlock" battery, run over the
//!   already-vendored `data/sherlock.txt` corpus. All cases use rebar's
//!   `count-spans` model (sum of matched byte lengths), not a plain match
//!   count. Excludes `holmes-coword-watson`
//!   (`Holmes(?:\s*.+\s*){0,10}Watson|Watson(?:\s*.+\s*){0,10}Holmes`): rebar's
//!   own TOML excludes `regress` from that case with the comment
//!   `# regress, timeout`.
//! - **Cloudflare ReDoS** (`curated/06-cloud-flare-redos.toml`): the regex
//!   that contributed to a 2019 Cloudflare outage, plus a simplified variant
//!   at two haystack sizes (~100 bytes and ~10,000 bytes). rebar's own
//!   analysis: automata-oriented engines hold throughput roughly constant
//!   across the size jump while backtrackers slow down non-linearly — a
//!   contrast regress's own backend lineup can demonstrate on itself. All
//!   haystacks here are synthetic (`"x=" + "x"*N`) and generated at runtime,
//!   so nothing new needed vendoring.
//! - **Quadratic blowup** (`curated/14-quadratic.toml`): `.*[^A-Z]|[A-Z]`
//!   over `"A"` repeated 100/200/1000 times. Leftmost-first match semantics
//!   force a full rescan to the end of the haystack on every single-character
//!   match, which is quadratic in haystack length regardless of whether the
//!   engine backtracks or not. Unlike the other two groups this one measures
//!   plain match count (rebar's `count` model), and the point of the 3-row
//!   ladder is the *relative* throughput drop as the haystack grows, not
//!   corpus realism.
//!
//! Run with: `cargo run --release --example rebar_bench`
//!
//! [rebar]: https://github.com/BurntSushi/rebar

use regress::backends::{
    self, BacktrackExecutor, CompiledRegex, Nfa, NfaExecutor, PikeVMExecutor, TdfaExecutor,
    TdfaProgram,
};
#[cfg(feature = "tdfa-jit")]
use regress::backends::{TdfaJitExecutor, TdfaJitProgram};
use std::hint::black_box;
use std::time::{Duration, Instant};

/// Median MB/s over `RUNS` runs of `ITERS` scans each.
fn throughput(input_len: usize, mut scan: impl FnMut() -> usize) -> f64 {
    const ITERS: usize = 5;
    const RUNS: usize = 5;
    let mut times: Vec<Duration> = (0..RUNS)
        .map(|_| {
            let start = Instant::now();
            let mut n = 0;
            for _ in 0..ITERS {
                n += scan();
            }
            black_box(n);
            start.elapsed()
        })
        .collect();
    times.sort();
    let dt = times[RUNS / 2];
    (input_len * ITERS) as f64 / dt.as_secs_f64() / 1e6
}

fn cell(mbps: Option<f64>) -> String {
    match mbps {
        Some(v) => format!("{:.0}", v),
        None => "-".to_string(),
    }
}

/// The `tdfa-jit` column header segment (`" {:>10}"`), or empty when the feature
/// is off. Keeps the table layout identical when the JIT isn't compiled in.
fn jit_header_seg() -> String {
    #[cfg(feature = "tdfa-jit")]
    {
        format!(" {:>10}", "tdfa-jit")
    }
    #[cfg(not(feature = "tdfa-jit"))]
    {
        String::new()
    }
}

/// Width of the separator rule, widened for the extra JIT column when present.
fn rule_width() -> usize {
    110 + jit_header_seg().len()
}

/// Format a `tdfa-jit` cell. A trailing `*` marks that native code actually ran
/// (vs. an interpreter fallback for a pattern outside the JIT's supported tier).
#[cfg(feature = "tdfa-jit")]
fn jit_cell(mbps: Option<f64>, active: bool) -> String {
    match mbps {
        Some(v) if active => format!("{:.0}*", v),
        Some(v) => format!("{:.0}", v),
        None => "-".to_string(),
    }
}

/// Score a stream of matches the way rebar's `count` / `count-spans` models
/// do: either a plain match count, or the sum of matched byte lengths.
fn score(iter: impl Iterator<Item = regress::Match>, spans: bool) -> usize {
    if spans {
        iter.map(|m| m.range.end - m.range.start).sum()
    } else {
        iter.count()
    }
}

fn print_header(title: &str) {
    println!("{}\n", title);
    println!(
        "{:<32} {:>7} {:>6} {:>10} {:>10} {:>10} {:>10}{} {:>10}",
        "case", "states", "marks", "backtrack", "pikevm", "nfa", "tdfa", jit_header_seg(), "regex"
    );
    println!("{}", "-".repeat(rule_width()));
}

/// Run and print one benchmark row: parses/optimizes/emits `pattern`, times
/// every regress backend plus the reference `regex` crate over `haystack`,
/// and checks two independent things — that all regress backends agree with
/// each other (the internal canary `realistic_bench.rs` also has), and that
/// the backtrack oracle's own result matches `expected`, rebar's
/// independently cross-checked count (an external oracle `realistic_bench.rs`
/// doesn't have, since its cases aren't sourced from anywhere else).
fn run_case(name: &str, pattern: &str, flags_str: &str, haystack: &str, expected: usize, spans: bool) {
    let flags = regress::Flags::from(flags_str);
    let mut ire = match backends::try_parse(pattern.chars().map(u32::from), flags) {
        Ok(ire) => ire,
        Err(e) => {
            println!("{:<32} parse failed: {:?}", name, e);
            return;
        }
    };
    backends::optimize(&mut ire);
    let cr: CompiledRegex = backends::emit(&ire).expect("emit failed");
    let nfa = Nfa::try_from_unanchored(&ire).ok();
    let tdfa = TdfaProgram::try_from_ir(&ire).ok();
    let rx = regex::RegexBuilder::new(pattern)
        .case_insensitive(flags_str.contains('i'))
        .multi_line(flags_str.contains('m'))
        .dot_matches_new_line(flags_str.contains('s'))
        .build()
        .ok();

    // Cross-backend agreement canary (backtrack is the oracle).
    let bt_score = score(backends::find::<BacktrackExecutor>(&cr, haystack, 0), spans);
    let mut agree = true;
    let mut check = |c: usize| {
        if c != bt_score {
            agree = false;
        }
    };
    check(score(backends::find::<PikeVMExecutor>(&cr, haystack, 0), spans));
    if let Some(n) = &nfa {
        check(score(backends::find::<NfaExecutor>(n, haystack, 0), spans));
    }
    if let Some(t) = &tdfa {
        check(score(backends::find::<TdfaExecutor>(t, haystack, 0), spans));
    }

    // External oracle check against rebar's own verified count.
    let oracle_ok = bt_score == expected;

    let (states, marks) = match &tdfa {
        Some(t) => {
            let s = t.stats();
            (s.num_states.to_string(), s.num_marks.to_string())
        }
        None => ("-".to_string(), "-".to_string()),
    };

    let bt = throughput(haystack.len(), || {
        score(backends::find::<BacktrackExecutor>(&cr, haystack, 0), spans)
    });
    let pike = throughput(haystack.len(), || {
        score(backends::find::<PikeVMExecutor>(&cr, haystack, 0), spans)
    });
    let nfa_mbps = nfa.as_ref().map(|n| {
        throughput(haystack.len(), || score(backends::find::<NfaExecutor>(n, haystack, 0), spans))
    });
    let tdfa_mbps = tdfa.as_ref().map(|t| {
        throughput(haystack.len(), || score(backends::find::<TdfaExecutor>(t, haystack, 0), spans))
    });
    let rx_mbps = rx.as_ref().map(|r| {
        throughput(haystack.len(), || {
            if spans {
                r.find_iter(haystack).map(|m| m.end() - m.start()).sum()
            } else {
                r.find_iter(haystack).count()
            }
        })
    });

    #[cfg(feature = "tdfa-jit")]
    let jit_seg = {
        let prog = TdfaJitProgram::try_from_ir(&ire).ok();
        if let Some(p) = &prog {
            check(score(backends::find::<TdfaJitExecutor>(p, haystack, 0), spans));
        }
        let mbps = prog.as_ref().map(|p| {
            throughput(haystack.len(), || {
                score(backends::find::<TdfaJitExecutor>(p, haystack, 0), spans)
            })
        });
        let active = prog.as_ref().is_some_and(|p| p.jit_active());
        format!(" {:>10}", jit_cell(mbps, active))
    };
    #[cfg(not(feature = "tdfa-jit"))]
    let jit_seg = String::new();

    let mut marker = String::new();
    if !agree {
        marker.push_str("   ! backends disagree");
    }
    if !oracle_ok {
        marker.push_str(&format!("   ! rebar mismatch (want {} got {})", expected, bt_score));
    }

    println!(
        "{:<32} {:>7} {:>6} {:>10} {:>10} {:>10} {:>10}{} {:>10}{}",
        name,
        states,
        marks,
        cell(Some(bt)),
        cell(Some(pike)),
        cell(nfa_mbps),
        cell(tdfa_mbps),
        jit_seg,
        cell(rx_mbps),
        marker,
    );
}

fn main() {
    let filters: Vec<String> = std::env::args().skip(1).collect();
    let selected = |name: &str| filters.is_empty() || filters.iter().any(|f| name.contains(f));

    sherlock_suite(&selected);
    cloud_flare_redos_suite(&selected);
    quadratic_suite(&selected);
}

/// Ported from rebar's `benchmarks/definitions/imported/sherlock.toml`, which
/// is itself rebar's own re-port of the classic rust-regex "Sherlock" bench
/// battery. (name, pattern, flags, expected span-sum.)
fn sherlock_suite(selected: &impl Fn(&str) -> bool) {
    // Vendored from the rust `regex` clone (regex-capi/examples/sherlock.txt);
    // public domain. Shared with `realistic_bench.rs`.
    let haystack: &str = include_str!("data/sherlock.txt");

    let suite: &[(&str, &str, &str, usize)] = &[
        ("name-sherlock", r"Sherlock", "", 776),
        ("name-holmes", r"Holmes", "", 2766),
        ("name-sherlock-holmes", r"Sherlock Holmes", "", 1365),
        ("name-sherlock-casei", r"Sherlock", "i", 816),
        ("name-holmes-casei", r"Holmes", "i", 2802),
        ("name-sherlock-holmes-casei", r"Sherlock Holmes", "i", 1440),
        ("name-whitespace", r"Sherlock\s+Holmes", "", 1461),
        ("name-alt1", r"Sherlock|Street", "", 1142),
        ("name-alt2", r"Sherlock|Holmes", "", 3542),
        ("name-alt3", r"Sherlock|Holmes|Watson|Irene|Adler|John|Baker", "", 4507),
        ("name-alt3-casei", r"Sherlock|Holmes|Watson|Irene|Adler|John|Baker", "i", 4593),
        ("name-alt4", r"Sher[a-z]+|Hol[a-z]+", "", 3686),
        ("name-alt4-casei", r"Sher[a-z]+|Hol[a-z]+", "i", 4254),
        ("name-alt5", r"Sherlock|Holmes|Watson", "", 4028),
        ("name-alt5-casei", r"Sherlock|Holmes|Watson", "i", 4104),
        ("no-match-uncommon", r"zqj", "", 0),
        ("no-match-common", r"aqj", "", 0),
        ("no-match-really-common", r"aei", "", 0),
        ("the-lower", r"the", "", 21654),
        ("the-upper", r"The", "", 2223),
        ("the-casei", r"the", "i", 23961),
        // rebar's `regress`-specific override count (differs from the
        // generic bucket, which is calibrated to UTF-16-counting engines).
        ("everything-greedy", r".*", "u", 568_829),
        // Inline `(?s)` lifted into the flag string (ECMAScript has none).
        ("everything-greedy-nl", r".*", "su", 594_933),
        // Not in rebar's own `regress` engine list upstream (never
        // validated there) — ported anyway; the point of carrying rebar's
        // count is that it's an independent oracle, so a mismatch here is
        // informative rather than assumed to be a bug.
        ("letters", r"\p{L}", "u", 447_175),
        ("letters-upper", r"\p{Lu}", "u", 14_180),
        ("letters-lower", r"\p{Ll}", "u", 432_995),
        ("words", r"\w+", "", 447_639),
        ("before-holmes", r"\w+\s+Holmes", "", 4073),
        ("before-after-holmes", r"\w+\s+Holmes\s+\w+", "", 2593),
        ("holmes-cochar-watson", r"Holmes.{0,25}Watson|Watson.{0,25}Holmes", "", 150),
        // `holmes-coword-watson` intentionally excluded: rebar's own TOML
        // excludes `regress` from this case with the comment
        // `# regress, timeout`.
        ("quotes", r#"["'][^"']{0,30}[?!.]["']"#, "", 14_437),
        // rebar splits this into a `d/.*/std-regex` bucket (555) and a
        // generic `.*` bucket (510); empirically regress lands in the former
        // (measured, not assumed) — plausibly a shared ECMAScript-family `$`
        // semantics rather than a regress-specific bug.
        ("line-boundary-sherlock-holmes", r"^Sherlock Holmes|Sherlock Holmes$", "m", 555),
        ("word-ending-n", r"\b\w+n\b", "", 35_297),
        ("repeated-class-negation", r"[a-q][^u-z]{13}x", "", 2130),
        ("ing-suffix", r"[a-zA-Z]+ing", "", 20_547),
        ("ing-suffix-limited-space", r"\s[a-zA-Z]{0,12}ing\s", "", 19_658),
    ];

    print_header(&format!(
        "Sherlock corpus ({} bytes, rebar imported/sherlock.toml port), throughput (MB/s), higher is better:",
        haystack.len()
    ));
    for &(name, pattern, flags, expected) in suite {
        if selected(name) {
            run_case(name, pattern, flags, haystack, expected, true);
        }
    }
}

/// Ported from rebar's `benchmarks/definitions/curated/06-cloud-flare-redos.toml`.
/// All haystacks are synthetic (`"x=" + "x"*N`) and generated here at
/// runtime, matching rebar's own vendored `cloud-flare-redos.txt`, which is
/// exactly that: `"x=" + "x"*9999` (10,001 bytes).
fn cloud_flare_redos_suite(selected: &impl Fn(&str) -> bool) {
    // The regex that contributed to a 2019 Cloudflare outage.
    let original_pattern = r#"(?:(?:"|'|\]|\}|\\|\d|(?:nan|infinity|true|false|null|undefined|symbol|math)|`|-|\+)+[)]*;?((?:\s|-|~|!|\{\}|\|\||\+)*.*(?:.*=.*)))"#;
    let simplified_pattern = r".*.*=.*";

    let original_haystack = format!("math x={}", "x".repeat(100));
    let short_haystack = format!("x={}", "x".repeat(100));
    // Matches rebar's actual vendored `cloud-flare-redos.txt` exactly: 10,000
    // bytes of content plus a trailing newline (`.*` without dotall stops
    // before it, hence the expected span-sum below is 10,000, not 10,001).
    let long_haystack = format!("x={}\n", "x".repeat(9998));

    println!();
    print_header(
        "Cloudflare ReDoS (rebar curated/06-cloud-flare-redos.toml port), throughput (MB/s), \
         higher is better — automata backends should hold steady from short to long, \
         backtrack should not:",
    );
    if selected("original") {
        run_case("original", original_pattern, "", &original_haystack, 107, true);
    }
    if selected("simplified-short") {
        run_case("simplified-short", simplified_pattern, "", &short_haystack, 102, true);
    }
    if selected("simplified-long") {
        run_case("simplified-long", simplified_pattern, "", &long_haystack, 10_000, true);
    }
}

/// Ported from rebar's `benchmarks/definitions/curated/14-quadratic.toml`.
/// Leftmost-first match semantics force a full rescan to the end of the
/// haystack on every single-character match here, which is quadratic in
/// haystack length. The point of the 1x/2x/10x ladder is the *relative*
/// throughput drop as the haystack grows (a real linear engine should stay
/// flat), not corpus realism — so this measures plain match count (rebar's
/// `count` model), unlike the other two groups.
fn quadratic_suite(selected: &impl Fn(&str) -> bool) {
    let pattern = r".*[^A-Z]|[A-Z]";
    let cases: &[(&str, usize)] = &[("1x", 100), ("2x", 200), ("10x", 1000)];

    println!();
    print_header(
        "Quadratic blowup (rebar curated/14-quadratic.toml port), throughput (MB/s), higher is \
         better — a linear engine's MB/s should stay flat across rows; a quadratic one halves \
         roughly every doubling:",
    );
    for &(name, repeat) in cases {
        if selected(name) {
            let haystack = "A".repeat(repeat);
            run_case(name, pattern, "", &haystack, repeat, false);
        }
    }
}
