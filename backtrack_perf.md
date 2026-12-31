# Backtrack stack performance

Handoff notes, 2026-12-30. The branch is `backtrack-stack`, based on `618e20d`. These notes are kept out of it. Commit hashes below refer to the history on `backtrack-shared-entry` and `backtrack-experiments`, where the work was done. It makes two changes to the matcher's backtrack stack (`bts`):

1. **Lookarounds share the stack** (`838d213`). Each one pushes its own `Exhausted` and truncates afterwards, in place of allocating a new stack.
2. **The stack is addressed by a pointer to its top** (`dda57a2`), in place of `Vec`'s pointer and length. See `src/backtrackstack.rs`.

It is 11-24% faster than `618e20d` on push/pop-heavy backtracking, on arm64 and x86-64. The shortest searches are 2-8% slower (0.3-2.5 ns).

The alternatives were PR #229 (SyMind), which removes the `Exhausted` sentinel, and three attempts at avoiding the stack's allocation, which are on `backtrack-experiments` and `backtrack-shared-entry`.

## Design

`BacktrackStack` holds `end`, `start` and `top` pointers, and the `Vec` that owns the memory.

- The bottom entry is always `Exhausted`, so reading the top entry needs no emptiness check. Popping moves `top` down by one entry.
- A push compares `top` with `end`, and calls a cold `grow` when they are equal.
- `run_lookaround` saves its place as a length, since growing moves the entries.
- The caller of `try_at_pos` truncates: `run_lookaround`, or `try_match` for top-level attempts. A match, or running out of budget, leaves untried choices on the stack. A failed lookaround leaves its `Exhausted`, which would stop the outer match early.
- Under `prohibit-unsafe`, the same interface wraps a `Vec`.

With `index-positions`, the raw pointers make the match iterator no longer `Send`. It already is not in the default build.

`test_lookaround_backtrack_scope` (from the PR) and `test_backtrack_stack_growth` cover this. A copy of the growth test passes under Miri.

## Results

Median ns per search, all versions on `618e20d`, rustc 1.101.0, release profile, default features, UTF-8 input. "Inline" is `096e1c0`, described below. Percentages are relative to `618e20d`. Treat differences under about 3% as noise.

Apple M5 Max, macOS 27.0.1, 15 rounds:

| Case | `618e20d` | This branch | PR #229 | Inline |
|---|---:|---:|---:|---:|
| `vendor` (miss) | 12.5 | 12.8 (+2%) | 8.7 (-31%) | 9.3 (-26%) |
| `file` (hit) | 16.7 | 17.1 (+2%) | 13.2 (-21%) | 14.5 (-13%) |
| `(\w+)\.ts` | 265.3 | 233.3 (-12%) | 256.1 (-3%) | 212.2 (-20%) |
| `/(?!vendor/)[^/]+$` | 163.5 | 120.0 (-27%) | 114.4 (-30%) | 106.0 (-35%) |
| `^(?:[a-z/]+\|[a-z0-9/]+)\.js$` (miss) | 142.5 | 139.3 (-2%) | 127.2 (-11%) | 121.7 (-15%) |
| `find_iter`, `\w+` | 7,499 | 7,218 (-4%) | 7,436 (-1%) | 7,685 (+2%) |
| `^(?:a\|a)*b` | 62,553 | 53,616 (-14%) | 57,516 (-8%) | 55,020 (-12%) |
| `^(?:a+)+b` | 119,301 | 105,560 (-12%) | 115,382 (-3%) | 108,043 (-9%) |
| `(?:foo\|bar\|baz\|quux\| )*!` | 66,055 | 56,937 (-14%) | 63,550 (-4%) | 57,402 (-13%) |
| `(?:(\w)(\w)\|(\w))*!` | 30,253 | 24,422 (-19%) | 29,107 (-4%) | 25,189 (-17%) |
| `[a-z ]*[a-z ]*!` | 218,956 | 219,456 (0%) | 227,021 (+4%) | 227,232 (+4%) |

Intel i7-12700K, Linux in a KVM guest, pinned to one CPU, 20 rounds:

| Case | `618e20d` | This branch | PR #229 | Inline |
|---|---:|---:|---:|---:|
| `vendor` (miss) | 20.7 | 22.1 (+7%) | 16.0 (-23%) | 15.3 (-26%) |
| `file` (hit) | 30.2 | 32.7 (+8%) | 27.5 (-9%) | 27.8 (-8%) |
| `(\w+)\.ts` | 391.7 | 343.7 (-12%) | 377.9 (-4%) | 336.7 (-14%) |
| `/(?!vendor/)[^/]+$` | 205.9 | 165.2 (-20%) | 154.2 (-25%) | 150.2 (-27%) |
| `^(?:[a-z/]+\|[a-z0-9/]+)\.js$` (miss) | 215.8 | 179.8 (-17%) | 204.3 (-5%) | 170.0 (-21%) |
| `find_iter`, `\w+` | 12,050 | 12,014 (0%) | 12,237 (+2%) | 12,415 (+3%) |
| `^(?:a\|a)*b` | 97,910 | 74,928 (-23%) | 94,708 (-3%) | 86,352 (-12%) |
| `^(?:a+)+b` | 171,608 | 139,684 (-19%) | 165,117 (-4%) | 156,516 (-9%) |
| `(?:foo\|bar\|baz\|quux\| )*!` | 103,158 | 81,273 (-21%) | 99,127 (-4%) | 89,874 (-13%) |
| `(?:(\w)(\w)\|(\w))*!` | 44,345 | 33,666 (-24%) | 45,196 (+2%) | 35,535 (-20%) |
| `[a-z ]*[a-z ]*!` | 274,781 | 257,284 (-6%) | 329,260 (+20%) | 290,980 (+6%) |

## Why the pointer helps

- **Less work per entry.** Finding the top entry is one load, where pointer and length take two loads and an address computation.
- **It avoids a stall on Apple Silicon.** With a `Vec`, LLVM loaded the pointer and length with one 16-byte `ldp` on entry to `try_backtrack`, usually just after a push or pop had stored the 8-byte length. The likely mechanism is that such a store does not forward quickly to a wider load.

The stall was confirmed by patching only those loads in built binaries, leaving the layout unchanged. This was on sentinel and PR builds based on `c325e65`, relative to the sentinel build:

| Pattern | Sentinel, loads split | PR | PR, loads merged |
|---|---:|---:|---:|
| `^(?:a\|a)*b` | -6.5% | -5.4% | +3.7% |
| `^(?:a+)+b` | -2.3% | -2.5% | +2.6% |
| `(?:foo\|bar\|baz\|quux\| )*!` | -2.0% | -1.4% | +2.0% |
| `[a-z ]*[a-z ]*!` | -0.1% | +3.0% | +3.3% |

The stall can come back if `top` sits next to a field that is loaded along with it. That is why `BacktrackStack` is `repr(C)` with `top` between `start` and `heap`. In this branch's arm64 build, no `ldp` in `try_at_pos` touches `top`. The x86-64 builds have no 16-byte loads there, so the gains on x86-64 do not come from this.

## What else was tried

**PR #229: no sentinel.** `try_at_pos` records the starting length and stops when it is back there. It is the smallest change, removes some `unsafe`, and allocates nothing until the first push, so it wins on the shortest searches. As written, it makes three length checks per backtrack where one is needed, and keeps the starting length in a register. It gains much less on backtracking.

**Sentinel on a shared `Vec`** (`838d213` alone). A stepping stone: it speeds up lookarounds, and is behind this branch on heavy backtracking on both machines.

**Inline buffer** (`096e1c0`, on `backtrack-experiments`). The stack starts in a 16-entry local variable of `next_match` and moves to the heap when outgrown. Short searches improve a lot. The stack has to be passed to `try_at_pos` as a separate argument, because the matcher outlives the buffer. Backtracking is 6-15% slower than this branch on x86-64, and up to 5% slower on arm64.

**Short-lived matcher** (`26c1646` and `686b71f`, on `backtrack-experiments`). This was meant to fix the inline buffer's backtracking by removing the extra argument: a matcher made for each `next_match` holds the stack and borrows its memory from a `Scratch`. Stack-memory references in x86-64 `try_at_pos` fell from 270 to 198, but backtracking was still 6-12% slower than this branch. Rebuilding the matcher cost `find_iter` about 1.2 ns per match. Aligning the inline buffer to 16 bytes made no difference.

**Shared bottom entry** (`backtrack-shared-entry`). A new stack points at a read-only `Exhausted` constant, and the first push moves to the heap, so creating a stack allocates nothing. `vendor` and `file` get 3-5 ns faster, within 1-2 ns of the PR. But push/pop-heavy backtracking gets 5-13% slower on x86-64, and on arm64 captures get up to 17% slower. The entry must never be borrowed as `&mut`, so `try_backtrack` cannot match on a mutable reference as it does here; on x86-64 the changed code spills two more values per backtrack, which is the likely cause. Matching through a raw pointer might avoid that. Not tried.

**A correction.** Earlier notes reported that the PR slows `find_iter` by 4-8%. That was on `c325e65`. On `618e20d` the difference is within noise, so it was probably code layout.

## Open questions

1. The stack starts with room for one entry, so the first push always reallocates. Growing to 16 entries on that first push, in place of 4, made no difference on x86-64. Starting with 16 has not been measured.
2. Why does backtracking slow down on x86-64 with the inline buffer? The extra argument is not the main cause, and neither are the growth steps. If this is solved, the inline buffer is worth another look.
3. `top` could be a local variable of `try_at_pos`, so that it stays in a register. Helpers that push would have to be inlined or return the new `top`. Not tried.
4. 16-bit input has not been measured.

## How to measure

Get the PR with `git fetch origin pull/229/head`, then cherry-pick `e288491` onto `618e20d`. Put every version on the same base: `618e20d` itself speeds up successful matches. Build each version in its own directory.

**Timing.** Save this as `examples/btq.rs` in each worktree and build with `cargo build --release --example btq`:

```rust
use std::{hint::black_box, time::Instant};
fn main() {
    let path = "/root/src/lib/util/file.ts".to_string();
    let words = "foo bar baz quux ".repeat(200);
    // name, pattern, text, use find_iter
    let cases: [(&str, &str, String, bool); 11] = [
        ("find_miss", "vendor", path.clone(), false),
        ("find_hit", "file", path.clone(), false),
        ("find_capture", r"(\w+)\.ts", path.clone(), false),
        ("neg_lookahead", r"/(?!vendor/)[^/]+$", path.clone(), false),
        ("alt_miss", r"^(?:[a-z/]+|[a-z0-9/]+)\.js$", path.clone(), false),
        ("find_iter", r"\w+", words.clone(), true),
        ("bt_nested", r"^(?:a|a)*b", "a".repeat(12), false),
        ("bt_nested_plus", r"^(?:a+)+b", "a".repeat(14), false),
        ("bt_alt_loop", r"(?:foo|bar|baz|quux| )*!", words[..200].to_string(), false),
        ("bt_captures", r"(?:(\w)(\w)|(\w))*!", words[..400].to_string(), false),
        ("bt_greedy1char", r"[a-z ]*[a-z ]*!", words[..80].to_string(), false),
    ];
    for (name, p, t, iter) in cases {
        let re = regress::Regex::new(p).unwrap();
        let run = |n: u64| {
            let s = Instant::now();
            for _ in 0..n {
                if iter { black_box(re.find_iter(black_box(&t)).count()); }
                else { black_box(re.find(black_box(&t)).is_some()); }
            }
            s.elapsed().as_nanos() as f64
        };
        // Size each sample to a couple of ms.
        let mut n = 1u64;
        while run(n) < 1e6 { n *= 2; }
        n *= 2;
        let mut best = f64::MAX;
        for _ in 0..20 { best = best.min(run(n) / n as f64); }
        println!("{name} {best:.3}");
    }
}
```

Run the binaries in turn, one at a time, rotating which goes first, for about 50 seconds. Compare medians, and check that the minimums agree. Include `618e20d` as a control. On a CPU with mixed core types, pin to one core (`taskset -c 4`). Running each version once is not enough: on a busy machine the same binary varied by up to 40%.

Treat differences under about 3% as code layout unless a patch test says otherwise.

**Counters.** `/usr/bin/time -l <binary>` reports instructions retired and cycles. Use a binary that runs a single pattern, with enough iterations to hide startup.

**Hot instructions.** Build with `CARGO_PROFILE_RELEASE_DEBUG=1`, record with `samply record --save-only --unstable-presymbolicate -r 4000`, and match the leaf addresses to `xcrun objdump -d --no-show-raw-insn`. Samples land on or just after the slow instruction, so use them to find suspects, then test those by patching.

**Patch test.** Copy the binary and overwrite the instructions in place with the same number of new ones. In these binaries the file offset is the address minus `0x100000000`. Check the old bytes first, then re-sign with `codesign -f -s -`. For the merged load in a sentinel build:

```asm
; before                        ; after
ldp x13, x8,  [x19, #0x8]       ldr x13, [x19, #0x8]
ldp x12, x10, [x19, #0x18]      ldr x8,  [x19, #0x10]
ldr x14, [x19, #0x40]           ldp x12, x10, [x19, #0x18]
ldr x11, [x19, #0x30]           ldr x11, [x19, #0x30]
```

This drops the load of `x14`, the capture-group pointer, so use it only on patterns without captures. Registers and addresses change from build to build.

## Tests

The branch passes `cargo test` on arm64 with default features, `utf16,index-positions` and `utf16,prohibit-unsafe`. Clippy and the `no_std` build are clean.
