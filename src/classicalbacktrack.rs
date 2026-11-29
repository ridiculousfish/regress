//! Classical backtracking execution engine

use crate::api::Match;
use crate::bytesearch;
use crate::cursor;
use crate::cursor::{Backward, Direction, Forward};
use crate::exec;
use crate::indexing::{AsciiInput, InputIndexer, Utf8Input};
use crate::insn::StartPredicate;
#[cfg(feature = "utf16")]
use crate::insn::UnitStartPredicate;
use crate::insn::{CompiledRegex, Insn, LoopBounds, LoopFields, unpack_char_set};
use crate::matchers;
use crate::matchers::CharProperties;
use crate::position::PositionType;
use crate::scm;
use crate::scm::SingleCharMatcher;
use crate::types::{
    CaptureGroupID, GroupData, IP, Loop1CharID, LoopData, LoopID, MAX_CAPTURE_GROUPS,
};
use crate::util::DebugCheckIndex;
#[cfg(not(feature = "std"))]
use alloc::{boxed::Box, vec::Vec};
use core::ops::Range;

/// BacktrackInsn::SetLoopData is used to restore a position and iteration count.
/// For size reasons, the iteration count is stored as a u32; should the iterations
/// exceed that then we fall back to a more expensive path.
///
/// Lower the limit in debug builds so that we can exercise the more expensive path
/// without needing to overflow a u32.
const MAX_ITERS_STORED_IN_SET_LOOP_DATA: usize = if cfg!(debug_assertions) {
    300
} else {
    u32::MAX as usize
};

/// The most iterations of a greedy 1-char loop that one GreedyLoop1Char entry
/// covers; a longer run pushes an entry per chunk. A character is at most four
/// code units, so an entry's count of code units always fits in its u32.
///
/// As with MAX_ITERS_STORED_IN_SET_LOOP_DATA, debug builds lower the limit so
/// that tests reach that path.
const LOOP1CHAR_CHUNK_ITERS: usize = if cfg!(debug_assertions) {
    75
} else {
    u32::MAX as usize / 4
};

/// How many code units an instruction reads for one step of the budget: a
/// scan or a comparison goes through this many in about the time one
/// instruction takes.
const UNITS_PER_STEP: usize = 16;

/// The code units from `from` to `to`, travelling in direction `Dir`.
#[inline(always)]
fn distance<Dir: Direction, P: PositionType>(from: P, to: P) -> usize {
    if Dir::FORWARD { to - from } else { from - to }
}

// Note we work hard to ensure this stays 16 bytes with pointer positions.
#[derive(Clone, Debug)]
enum BacktrackInsn<Input: InputIndexer> {
    /// Nothing more to backtrack.
    /// This "backstops" our stack.
    Exhausted,

    /// Restore the IP and position.
    /// IPs here are u32, matching JumpTarget, to keep this enum small.
    SetPosition { ip: u32, pos: Input::Position },

    /// Undo one LoopAgain: decrement the loop's iteration count and restore
    /// the position its previous iteration started at.
    PrevLoopIteration { id: LoopID, entry: Input::Position },

    /// Undo an EnterLoop: restore the loop's state from before this run of it.
    /// For a loop nested in another loop, that is the state an earlier run
    /// left behind, which backtracking into that run still needs.
    SetLoopData {
        id: LoopID,
        iters: u32,
        entry: Input::Position,
    },

    /// Restore only a loop's iteration count. Undoes an EnterLoop whose old
    /// count is too large for SetLoopData, together with a PrevLoopIteration
    /// pushed above it.
    SetLoopIters { id: LoopID, iters: usize },

    /// Set the start (or end, if is_start is false) of a capture group to a position.
    /// This is the value the bound held before it was overwritten.
    SetCaptureGroup {
        id: CaptureGroupID,
        pos: Option<Input::Position>,
        is_start: bool,
    },

    /// Resume by entering a non-greedy loop whose body was skipped.
    EnterNonGreedyLoop {
        // The IP of the loop.
        // This is guaranteed to point to an EnterLoopInsn.
        ip: u32,
        // True if EnterLoop skipped the body, so resuming starts a fresh run of
        // the loop. False if LoopAgain did, so resuming continues the current
        // run, whose count unwinding has already restored.
        entering: bool,
        // The position to enter the body at.
        entry: Input::Position,
    },

    /// Retry a greedy 1-char loop stopping one character earlier than `pos`,
    /// where it last stopped. `remaining` is how far back, in code units, the
    /// earlier stopping points go; at least one character's worth. `id`
    /// locates the loop's instruction through `CompiledRegex::loop1char_ips`.
    GreedyLoop1Char {
        id: Loop1CharID,
        remaining: u32,
        pos: Input::Position,
    },

    /// Retry a non-greedy 1-char loop stopping one character later than `pos`,
    /// where it last stopped, if its body matches there. `remaining` is how
    /// many more iterations the quantifier allows, or 0 if it is unbounded.
    /// `id` as for GreedyLoop1Char.
    NonGreedyLoop1Char {
        id: Loop1CharID,
        remaining: u32,
        pos: Input::Position,
    },
}

#[derive(Debug)]
struct State<Position: PositionType> {
    loops: Box<[LoopData<Position>]>,
    groups: Box<[GroupData<Position>]>,
}

/// What a search asks when its budget is spent: whether to go on.
struct Checkpoint<'a>(&'a mut dyn FnMut() -> bool);

impl core::fmt::Debug for Checkpoint<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("Checkpoint")
    }
}

#[derive(Debug)]
pub(crate) struct MatchAttempter<'a, Input: InputIndexer> {
    re: &'a CompiledRegex,
    /// `re.loop1char_ips`, held directly to save a pointer hop on every 1-char
    /// loop retry.
    loop1char_ips: &'a [u32],
    bts: Vec<BacktrackInsn<Input>>,
    s: State<Input::Position>,
    /// Steps left before this attempter gives up, or `u64::MAX` for
    /// "unlimited" — the default, and the historical behaviour. A step is an
    /// instruction run or a backtrack taken; an instruction that reads many
    /// code units at once is charged for them (see `charge_units`).
    budget: u64,
    /// Whether a budget was set. An unbudgeted search charges no instruction:
    /// that keeps a store out of its dispatch loop.
    budgeted: bool,
    /// What to ask when the budget is spent, and the budget a "go on" gives.
    checkpoint: Option<(u64, Checkpoint<'a>)>,
    /// Set when [`Self::budget`] ran out during the last attempt, so a caller
    /// can tell "gave up" apart from "no match".
    pub(crate) budget_exhausted: bool,
}

impl<'a, Input: InputIndexer> MatchAttempter<'a, Input> {
    pub(crate) fn new(re: &'a CompiledRegex, entry: Input::Position) -> Self {
        Self {
            re,
            loop1char_ips: &re.loop1char_ips,
            bts: vec![BacktrackInsn::Exhausted],
            s: State {
                loops: vec![LoopData::new(entry); re.loops as usize].into_boxed_slice(),
                groups: vec![GroupData::new(); re.groups as usize].into_boxed_slice(),
            },
            budget: u64::MAX,
            budgeted: false,
            checkpoint: None,
            budget_exhausted: false,
        }
    }

    /// Limit how many steps one match attempt may take. `u64::MAX` (the
    /// default) is unlimited.
    pub(crate) fn set_backtrack_budget(&mut self, budget: u64) {
        self.budget = budget;
        self.budgeted = budget != u64::MAX;
    }

    /// Ask `check` every `steps` steps whether the attempt goes on.
    pub(crate) fn set_checkpoint(&mut self, steps: u64, check: &'a mut dyn FnMut() -> bool) {
        let steps = steps.clamp(1, u64::MAX - 1);
        self.set_backtrack_budget(steps);
        self.checkpoint = Some((steps, Checkpoint(check)));
    }

    /// The budget is spent. An attempt with a checkpoint asks it whether to go
    /// on, and does with a fresh budget; any other is over, and so is one
    /// whose checkpoint says so.
    #[cold]
    #[inline(never)]
    fn spent(&mut self) -> bool {
        if !self.budget_exhausted
            && let Some((steps, check)) = &mut self.checkpoint
            && (check.0)()
        {
            self.budget = *steps;
            return true;
        }
        self.budget_exhausted = true;
        false
    }

    #[inline(always)]
    fn push_backtrack(&mut self, bt: BacktrackInsn<Input>) {
        self.bts.push(bt)
    }

    /// Set the end (or start, if `is_start`) of a capture group to `pos`, first
    /// saving the old value so that backtracking restores it.
    ///
    /// A write that leaves the value unchanged needs nothing restored, so it
    /// pushes nothing.
    #[inline(always)]
    fn set_capture_bound_with_bt(
        &mut self,
        id: CaptureGroupID,
        is_start: bool,
        pos: Option<Input::Position>,
    ) {
        let cg = self.s.groups.mat(id as usize);
        let bound = if is_start { &mut cg.start } else { &mut cg.end };
        if *bound != pos {
            self.bts.push(BacktrackInsn::SetCaptureGroup {
                id,
                pos: *bound,
                is_start,
            });
            *bound = pos;
        }
    }

    /// Charge one backtrack against the budget.
    ///
    /// `false` means the budget is spent and the attempt must unwind.
    #[inline(always)]
    fn charge_backtrack(&mut self) -> bool {
        if self.budget == 0 && !self.spent() {
            return false;
        }
        self.budget -= 1;
        true
    }

    /// Charge one instruction against the budget; `false` means it is spent,
    /// and the caller backtracks, which reports it.
    ///
    /// Backtracks alone don't bound a search: the work between two of them
    /// grows with the subject. `(?:(?=a*$)a)*b` on a run of `a`s scans to
    /// the end at each position and backtracks once per position, and
    /// `(?:a{1000}){1000}b` runs a million iterations before its one
    /// backtrack per start.
    #[inline(always)]
    fn charge_insn(&mut self) -> bool {
        if !self.budgeted {
            return true;
        }
        if self.budget == 0 && !self.spent() {
            return false;
        }
        self.budget -= 1;
        true
    }

    /// Charge an instruction that reads `units` code units at once (a run of
    /// a 1-char loop, a backreference, a long literal): a step per
    /// `UNITS_PER_STEP` of them, on top of the instruction's own.
    #[inline(always)]
    fn charge_units(&mut self, units: usize) {
        self.budget = self.budget.saturating_sub((units / UNITS_PER_STEP) as u64);
    }

    /// The code units a budgeted search may still read at once, so that one
    /// instruction can't outrun the budget: all of them when it is unlimited.
    #[inline(always)]
    fn affordable_units(&self) -> usize {
        usize::try_from(self.budget)
            .unwrap_or(usize::MAX)
            .saturating_mul(UNITS_PER_STEP)
    }

    #[inline(always)]
    fn pop_backtrack(&mut self) {
        // Note we never pop the last instruction so this will never be empty.
        debug_assert!(!self.bts.is_empty());
        if cfg!(feature = "prohibit-unsafe") {
            self.bts.pop();
        } else {
            unsafe { self.bts.set_len(self.bts.len() - 1) }
        }
    }

    /// Start an iteration of a loop at `pos`, first pushing what undoes it.
    ///
    /// `entering` is true for the first iteration of a fresh run of the loop
    /// (EnterLoop). The loop's slot may then hold an earlier run's state, so
    /// that whole state is saved. Otherwise (LoopAgain) the count simply goes
    /// up by one, so undoing it is a decrement and only the entry position is
    /// saved.
    fn prepare_to_enter_loop(
        bts: &mut Vec<BacktrackInsn<Input>>,
        pos: Input::Position,
        id: LoopID,
        loop_data: &mut LoopData<Input::Position>,
        entering: bool,
    ) {
        if !entering {
            bts.push(BacktrackInsn::PrevLoopIteration {
                id,
                entry: loop_data.entry,
            });
            loop_data.iters += 1;
        } else {
            if loop_data.iters <= MAX_ITERS_STORED_IN_SET_LOOP_DATA {
                bts.push(BacktrackInsn::SetLoopData {
                    id,
                    iters: loop_data.iters as u32,
                    entry: loop_data.entry,
                });
            } else {
                core::hint::cold_path();
                // Unwinding pops the PrevLoopIteration first (count 1 -> 0,
                // entry restored), then restores the old count.
                bts.push(BacktrackInsn::SetLoopIters {
                    id,
                    iters: loop_data.iters,
                });
                bts.push(BacktrackInsn::PrevLoopIteration {
                    id,
                    entry: loop_data.entry,
                });
            }
            loop_data.iters = 1;
        }
        loop_data.entry = pos;
    }

    /// Executes a loop starting at the given instruction pointer.
    ///
    /// # Arguments
    ///
    /// * `loop_fields` - Metadata describing the loop.
    /// * `pos` - The current position in the input.
    /// * `ip` - The instruction pointer of the loop itself.
    /// * `entering` - True for the `EnterLoop` instruction, which starts a fresh
    ///   run of the loop at iteration 0. False for `LoopAgain`, which continues
    ///   the current run from the loop's recorded iteration count.
    ///
    /// # Returns
    ///
    /// The next instruction pointer, or `None` if execution cannot continue.
    //
    // This runs for every EnterLoop and LoopAgain, so at least once per loop
    // iteration. Inlining it into those two call sites keeps the loop fields
    // in registers and makes `entering` a constant.
    #[inline(always)]
    fn run_loop(
        &mut self,
        loop_fields: &LoopFields,
        pos: Input::Position,
        ip: IP,
        entering: bool,
    ) -> Option<IP> {
        let loop_data = self.s.loops.mat(loop_fields.loop_id as usize);
        let iteration = if entering { 0 } else { loop_data.iters };

        let do_taken = iteration < loop_fields.bounds.max;
        let do_not_taken = iteration >= loop_fields.bounds.min;

        let loop_taken_ip = ip + 1;
        let loop_not_taken_ip = loop_fields.exit as IP;

        // If we have looped more than the minimum number of iterations, reject empty
        // matches. ES6 21.2.2.5.1 Note 4: "once the minimum number of
        // repetitions has been satisfied, any more expansions of Atom that match the
        // empty character sequence are not considered for further repetitions."
        if loop_data.entry == pos && iteration > loop_fields.bounds.min {
            return None;
        }

        match (do_taken, do_not_taken) {
            (false, false) => {
                // No arms viable.
                None
            }
            (false, true) => {
                // Only skipping is viable.
                Some(loop_not_taken_ip)
            }
            (true, false) => {
                // Only entering is viable.
                MatchAttempter::prepare_to_enter_loop(
                    &mut self.bts,
                    pos,
                    loop_fields.loop_id,
                    loop_data,
                    entering,
                );
                Some(loop_taken_ip)
            }
            (true, true) if !loop_fields.greedy => {
                // Both arms are viable; backtrack into the loop.
                self.bts.push(BacktrackInsn::EnterNonGreedyLoop {
                    ip: ip as u32,
                    entering,
                    entry: pos,
                });
                Some(loop_not_taken_ip)
            }
            (true, true) => {
                debug_assert!(loop_fields.greedy, "Should be greedy");
                // Both arms are viable; backtrack out of the loop.
                self.bts.push(BacktrackInsn::SetPosition {
                    ip: loop_not_taken_ip as u32,
                    pos,
                });
                MatchAttempter::prepare_to_enter_loop(
                    &mut self.bts,
                    pos,
                    loop_fields.loop_id,
                    loop_data,
                    entering,
                );
                Some(loop_taken_ip)
            }
        }
    }

    // Drive the loop up to \p max times.
    // \return the position (min, max), or None on failure.
    #[inline(always)]
    fn run_scm_loop_impl<Dir: Direction, Scm: SingleCharMatcher<Input, Dir>>(
        input: &Input,
        mut pos: Input::Position,
        min: usize,
        max: usize,
        dir: Dir,
        matcher: Scm,
    ) -> Option<(Input::Position, Input::Position)> {
        debug_assert!(min <= max, "min should be <= max");
        // Drive the iteration min times.
        // That tells us the min position.
        for _ in 0..min {
            if !matcher.matches(input, dir, &mut pos) {
                return None;
            }
        }
        let min_pos = pos;

        // Drive it up to the max.
        for _ in 0..(max - min) {
            let saved = pos;
            if !matcher.matches(input, dir, &mut pos) {
                pos = saved;
                break;
            }
        }
        Some((min_pos, pos))
    }

    // Run the loop at \p ip, whose body matches one character, between \p min
    // and \p max times from \p pos. This is always inlined, so that a caller
    // passing constant counts gets a loop specialized to them; callers that
    // walk use with_scm_loop_impl instead, sharing one copy.
    // \return the positions after min and after the last iteration, or None if
    // fewer than min iterations match.
    #[inline(always)]
    fn with_scm_loop_inline<Dir: Direction>(
        re: &CompiledRegex,
        input: &Input,
        pos: Input::Position,
        min: usize,
        max: usize,
        dir: Dir,
        ip: IP,
    ) -> Option<(Input::Position, Input::Position)> {
        match re.insns.iat(ip + 1) {
            &Insn::Bracket(idx) => {
                let bc = re.brackets.iat(idx as usize);
                Self::run_scm_loop_impl(input, pos, min, max, dir, scm::Bracket { bc })
            }
            Insn::AsciiBracket(bytes) => {
                // A single iteration isn't worth unpacking for. This is the common
                // case for lazy loops like `[a-z]+?`: on each backtrack they try
                // just one more iteration, calling us with min = max = 1.
                // Note max==1 is often known at compile time due to inlining.
                if max == 1 {
                    Self::run_scm_loop_impl(input, pos, min, max, dir, scm::MatchByteSet { bytes })
                } else {
                    let bytes = &bytes.unpack();
                    Self::run_scm_loop_impl(input, pos, min, max, dir, scm::MatchByteSet { bytes })
                }
            }
            Insn::AsciiRanges1(bytes) => {
                Self::run_scm_loop_impl(input, pos, min, max, dir, scm::MatchByteSet { bytes })
            }
            Insn::AsciiRanges2(bytes) => {
                Self::run_scm_loop_impl(input, pos, min, max, dir, scm::MatchByteSet { bytes })
            }
            Insn::AsciiRanges3(bytes) => {
                Self::run_scm_loop_impl(input, pos, min, max, dir, scm::MatchByteSet { bytes })
            }
            &Insn::CodePointRange(range) => {
                Self::run_scm_loop_impl(input, pos, min, max, dir, scm::CodePointRange { range })
            }
            Insn::MatchAny => {
                Self::run_scm_loop_impl(input, pos, min, max, dir, scm::MatchAny::new())
            }
            Insn::MatchAnyExceptLineTerminator => Self::run_scm_loop_impl(
                input,
                pos,
                min,
                max,
                dir,
                scm::MatchAnyExceptLineTerminator::new(),
            ),
            &Insn::CharSet { lo, hi } => {
                let chars = unpack_char_set(lo, hi);
                Self::run_scm_loop_impl(input, pos, min, max, dir, scm::CharSet { chars })
            }
            &Insn::ByteSet2(bytes) => {
                Self::run_scm_loop_impl(input, pos, min, max, dir, scm::MatchByteArraySet(bytes))
            }
            &Insn::ByteSet3(bytes) => {
                Self::run_scm_loop_impl(input, pos, min, max, dir, scm::MatchByteArraySet(bytes))
            }
            &Insn::ByteSet4(bytes) => {
                Self::run_scm_loop_impl(input, pos, min, max, dir, scm::MatchByteArraySet(bytes))
            }
            Insn::ByteSeq1(bytes) => {
                Self::run_scm_loop_impl(input, pos, min, max, dir, scm::MatchByteSeq(bytes))
            }
            Insn::ByteSeq2(bytes) => {
                Self::run_scm_loop_impl(input, pos, min, max, dir, scm::MatchByteSeq(bytes))
            }
            Insn::ByteSeq3(bytes) => {
                Self::run_scm_loop_impl(input, pos, min, max, dir, scm::MatchByteSeq(bytes))
            }
            Insn::ByteSeq4(bytes) => {
                Self::run_scm_loop_impl(input, pos, min, max, dir, scm::MatchByteSeq(bytes))
            }
            Insn::ByteSeq5(bytes) => {
                Self::run_scm_loop_impl(input, pos, min, max, dir, scm::MatchByteSeq(bytes))
            }
            Insn::ByteSeq6(bytes) => {
                Self::run_scm_loop_impl(input, pos, min, max, dir, scm::MatchByteSeq(bytes))
            }
            _ => {
                unreachable!("Missing SCM: {:?}", re.insns.iat(ip + 1));
            }
        }
    }

    // with_scm_loop_inline, not inlined, for the loop walks: they share this one
    // copy of the dispatch instead of each getting their own. Left to itself,
    // LLVM inlines this small wrapper, and with it the dispatch, into
    // try_at_pos, doubling its size and slowing every match that backtracks.
    #[inline(never)]
    fn with_scm_loop_impl<Dir: Direction>(
        re: &CompiledRegex,
        input: &Input,
        pos: Input::Position,
        min: usize,
        max: usize,
        dir: Dir,
        ip: IP,
    ) -> Option<(Input::Position, Input::Position)> {
        Self::with_scm_loop_inline(re, input, pos, min, max, dir, ip)
    }

    // Run the greedy 1-char loop at \p ip from \p pos. The big idea here is that
    // we don't need to save our position every iteration: we know that our loop
    // body matches a single character so we can backtrack by matching a
    // character backwards.
    // \return where the loop stops, or None if it failed.
    #[allow(clippy::too_many_arguments)]
    fn run_greedy_loop1char<Dir: Direction>(
        &mut self,
        input: &Input,
        dir: Dir,
        pos: Input::Position,
        id: Loop1CharID,
        min: usize,
        max: usize,
        ip: IP,
    ) -> Option<Input::Position> {
        // Take as many iterations as possible. Each other stopping point, back
        // to the end of the minimum iterations, is a retry. An entry counts how
        // far back its stopping points go in code units, which costs one
        // subtraction here; counting iterations would slow the walk. The walk
        // goes in chunks so that each entry's count fits.
        let mut left = max - min;
        // A chunk is also no longer than the budget affords, so that a
        // budgeted search regains control within it.
        let chunk = LOOP1CHAR_CHUNK_ITERS.min(self.affordable_units().max(1));
        let mut n = left.min(chunk);
        let (mut start, mut end) =
            Self::with_scm_loop_impl(self.re, input, pos, min, min + n, dir, ip)?;
        self.charge_units(distance::<Dir, _>(pos, end));
        loop {
            let span = distance::<Dir, _>(start, end);
            debug_assert!(span <= 4 * LOOP1CHAR_CHUNK_ITERS, "Chunk too long");
            if span > 0 {
                self.bts.push(BacktrackInsn::GreedyLoop1Char {
                    id,
                    remaining: span as u32,
                    pos: end,
                });
            }
            left -= n;
            // Fewer than n code units means fewer than n iterations: the body
            // stopped matching.
            if left == 0 || span < n {
                return Some(end);
            }
            core::hint::cold_path();
            if self.budget == 0 && !self.spent() {
                // Spent mid-run: fail, and the backtrack reports it.
                return None;
            }
            n = left
                .min(LOOP1CHAR_CHUNK_ITERS)
                .min(self.affordable_units().max(1));
            start = end;
            (_, end) = Self::with_scm_loop_impl(self.re, input, start, 0, n, dir, ip)?;
            self.charge_units(distance::<Dir, _>(start, end));
        }
    }

    // Run the non-greedy 1-char loop at \p ip from \p pos. It takes only the
    // minimum; each retry then tries one more iteration, so the loop never
    // looks further ahead than it has to.
    // \return where the loop stops, or None if it failed.
    #[allow(clippy::too_many_arguments)]
    fn run_nongreedy_loop1char<Dir: Direction>(
        &mut self,
        input: &Input,
        dir: Dir,
        pos: Input::Position,
        id: Loop1CharID,
        min: usize,
        max: usize,
        ip: IP,
    ) -> Option<Input::Position> {
        let (min_pos, _) = Self::with_scm_loop_impl(self.re, input, pos, min, min, dir, ip)?;
        self.charge_units(distance::<Dir, _>(pos, min_pos));
        if min < max {
            // Count the iterations the quantifier still allows, or 0 if it is
            // unbounded. The optimizer keeps bounded counts within a u32.
            let remaining = if max == usize::MAX { 0 } else { max - min };
            debug_assert!(remaining <= u32::MAX as usize, "Count should fit in u32");
            self.bts.push(BacktrackInsn::NonGreedyLoop1Char {
                id,
                remaining: remaining as u32,
                pos: min_pos,
            });
        }
        Some(min_pos)
    }

    // Run a lookaround instruction, which is either forwards or backwards
    // (according to Direction). The half-open range
    // start_group..end_group is the range of contained capture groups.
    // \return whether we matched and negate was false, or did not match but negate
    // is true.
    fn run_lookaround<Dir: Direction>(
        &mut self,
        input: &Input,
        ip: IP,
        pos: Input::Position,
        start_group: CaptureGroupID,
        end_group: CaptureGroupID,
        negate: bool,
    ) -> bool {
        // Copy capture groups, because if the match fails (or if we are inverted)
        // we need to restore these.
        let range = (start_group as usize)..(end_group as usize);
        // Saving the groups is work beyond an instruction's.
        self.charge_units(range.len() * UNITS_PER_STEP);
        // TODO: consider retaining storage here?
        // Temporarily defeat backtracking.
        let saved_groups = self.s.groups.iat(range.clone()).to_vec();

        // Start with an "empty" backtrack stack.
        // TODO: consider using a stack-allocated array.
        let mut saved_bts = vec![BacktrackInsn::Exhausted];
        core::mem::swap(&mut self.bts, &mut saved_bts);

        // Enter into the lookaround's instruction stream.
        let matched = self.try_at_pos(*input, ip, pos, Dir::new()).is_some();

        // Put back our bts.
        core::mem::swap(&mut self.bts, &mut saved_bts);

        // If the budget ran out, the lookaround's result is unknown. Fail it
        // regardless of negation; the caller's backtrack then finds the budget
        // spent and abandons the whole attempt.
        if self.budget_exhausted {
            self.s.groups.mat(range).copy_from_slice(&saved_groups);
            return false;
        }

        // If we are a positive lookahead that successfully matched, retain the
        // capture groups (but we need to set up backtracking). Otherwise restore
        // them.
        if matched && !negate {
            // Save each bound the lookaround changed. A bound it left alone
            // needs nothing restored.
            for (idx, old) in saved_groups.iter().enumerate() {
                debug_assert!(idx + (start_group as usize) < MAX_CAPTURE_GROUPS);
                let id = (idx as CaptureGroupID) + start_group;
                let cur = *self.s.groups.iat(id as usize);
                if cur.start != old.start {
                    self.push_backtrack(BacktrackInsn::SetCaptureGroup {
                        id,
                        pos: old.start,
                        is_start: true,
                    });
                }
                if cur.end != old.end {
                    self.push_backtrack(BacktrackInsn::SetCaptureGroup {
                        id,
                        pos: old.end,
                        is_start: false,
                    });
                }
            }
        } else {
            self.s.groups.mat(range).copy_from_slice(&saved_groups);
        }
        matched != negate
    }

    /// Attempt to backtrack.
    /// \return true if we backtracked, false if we exhaust the backtrack stack.
    fn try_backtrack<Dir: Direction>(
        &mut self,
        input: &Input,
        ip: &mut IP,
        pos: &mut Input::Position,
        dir: Dir,
    ) -> bool {
        loop {
            // We always have a single Exhausted instruction backstopping our stack,
            // so we do not need to check for empty bts.
            debug_assert!(!self.bts.is_empty(), "Backtrack stack should not be empty");
            let bt = match self.bts.last_mut() {
                Some(bt) => bt,
                None => rs_unreachable!("BT stack should never be empty"),
            };
            match bt {
                BacktrackInsn::Exhausted => return false,

                BacktrackInsn::SetPosition {
                    ip: saved_ip,
                    pos: saved_pos,
                } => {
                    *ip = *saved_ip as IP;
                    *pos = *saved_pos;
                    self.pop_backtrack();
                    return true;
                }
                &mut BacktrackInsn::PrevLoopIteration { id, entry } => {
                    let loop_data = self.s.loops.mat(id as usize);
                    debug_assert!(loop_data.iters >= 1, "No iteration to undo");
                    loop_data.iters -= 1;
                    loop_data.entry = entry;
                    self.pop_backtrack();
                }
                &mut BacktrackInsn::SetLoopData { id, iters, entry } => {
                    let loop_data = self.s.loops.mat(id as usize);
                    loop_data.iters = iters as usize;
                    loop_data.entry = entry;
                    self.pop_backtrack();
                }
                &mut BacktrackInsn::SetLoopIters { id, iters } => {
                    self.s.loops.mat(id as usize).iters = iters;
                    self.pop_backtrack();
                }
                &mut BacktrackInsn::SetCaptureGroup {
                    id,
                    pos: saved_pos,
                    is_start,
                } => {
                    let cg = self.s.groups.mat(id as usize);
                    if is_start {
                        cg.start = saved_pos;
                    } else {
                        cg.end = saved_pos;
                    }
                    self.pop_backtrack();
                }

                &mut BacktrackInsn::EnterNonGreedyLoop {
                    ip: loop_ip,
                    entering,
                    entry,
                } => {
                    self.pop_backtrack();
                    let loop_ip = loop_ip as IP;
                    *ip = loop_ip + 1;
                    *pos = entry;
                    let loop_id = match self.re.insns.iat(loop_ip) {
                        &Insn::EnterLoop { loop_id, .. }
                        | &Insn::EnterLoopLarge { loop_id, .. } => loop_id,
                        _ => rs_unreachable!("EnterNonGreedyLoop must point at a loop instruction"),
                    };
                    let loop_data = self.s.loops.mat(loop_id as usize);
                    debug_assert!(
                        entering || loop_data.iters >= 1,
                        "Continuing a run of a loop that has not been entered"
                    );
                    MatchAttempter::prepare_to_enter_loop(
                        &mut self.bts,
                        *pos,
                        loop_id,
                        loop_data,
                        entering,
                    );
                    return true;
                }

                BacktrackInsn::GreedyLoop1Char {
                    id,
                    remaining,
                    pos: stop,
                } => {
                    // The match failed with the loop stopped at `stop`; stop one
                    // character earlier, against the direction of travel.
                    let loop_ip = *self.loop1char_ips.iat(*id as usize) as IP;
                    let earlier = if Dir::FORWARD {
                        input.next_left_pos(*stop)
                    } else {
                        input.next_right_pos(*stop)
                    };
                    let Some(earlier) = earlier else {
                        rs_unreachable!("Should be able to step back since retries remain")
                    };
                    // In debug builds, this panics if the step went past the
                    // loop's minimum.
                    *remaining -= distance::<Dir, _>(earlier, *stop) as u32;
                    *pos = earlier;
                    *ip = loop_ip + 2;
                    if *remaining == 0 {
                        // That was the last retry.
                        self.pop_backtrack();
                    } else {
                        *stop = earlier;
                    }
                    return true;
                }

                BacktrackInsn::NonGreedyLoop1Char {
                    id,
                    remaining,
                    pos: stop,
                } => {
                    // The match failed with the loop stopped at `stop`; try one
                    // more iteration there. If the body does not match, no later
                    // stopping point exists either.
                    let loop_ip = *self.loop1char_ips.iat(*id as usize) as IP;
                    // With constant counts, this inlines to a single match.
                    let Some((later, _)) =
                        Self::with_scm_loop_inline(self.re, input, *stop, 1, 1, dir, loop_ip)
                    else {
                        self.pop_backtrack();
                        continue;
                    };
                    *pos = later;
                    *ip = loop_ip + 2;
                    if *remaining == 1 {
                        // That was the last iteration the quantifier allows.
                        self.pop_backtrack();
                    } else {
                        // An unbounded loop's 0 stays 0.
                        *remaining = remaining.saturating_sub(1);
                        *stop = later;
                    }
                    return true;
                }
            }
        }
    }

    /// Attempt to match at a given IP and position.
    fn try_at_pos<Dir: Direction>(
        &mut self,
        inp: Input,
        mut ip: IP,
        mut pos: Input::Position,
        dir: Dir,
    ) -> Option<Input::Position> {
        debug_assert!(
            self.bts.len() == 1,
            "Should be only initial exhausted backtrack insn"
        );
        // TODO: we are inconsistent about passing Input by reference or value.
        let input = &inp;
        let re = self.re;
        // These are not really loops, they are just labels that we effectively 'goto'
        // to.
        #[allow(clippy::never_loop)]
        'nextinsn: loop {
            'backtrack: loop {
                // Helper macro to either increment ip and go to the next insn, or backtrack.
                macro_rules! next_or_bt {
                    ($e:expr) => {
                        if $e {
                            ip += 1;
                            continue 'nextinsn;
                        } else {
                            break 'backtrack;
                        }
                    };
                }

                if !self.charge_insn() {
                    break 'backtrack;
                }
                match re.insns.iat(ip) {
                    &Insn::CharSet { lo, hi } => {
                        let chars = unpack_char_set(lo, hi);
                        let m = scm::CharSet { chars }.matches(input, dir, &mut pos);
                        next_or_bt!(m);
                    }

                    &Insn::ByteSet2(bytes) => {
                        next_or_bt!(scm::MatchByteArraySet(bytes).matches(input, dir, &mut pos))
                    }
                    &Insn::ByteSet3(bytes) => {
                        next_or_bt!(scm::MatchByteArraySet(bytes).matches(input, dir, &mut pos))
                    }
                    &Insn::ByteSet4(bytes) => {
                        next_or_bt!(scm::MatchByteArraySet(bytes).matches(input, dir, &mut pos))
                    }

                    Insn::ByteSeq1(v) => {
                        next_or_bt!(cursor::try_match_lit(input, dir, &mut pos, v))
                    }
                    Insn::ByteSeq2(v) => {
                        next_or_bt!(cursor::try_match_lit(input, dir, &mut pos, v))
                    }
                    Insn::ByteSeq3(v) => {
                        next_or_bt!(cursor::try_match_lit(input, dir, &mut pos, v))
                    }
                    Insn::ByteSeq4(v) => {
                        next_or_bt!(cursor::try_match_lit(input, dir, &mut pos, v))
                    }
                    Insn::ByteSeq5(v) => {
                        next_or_bt!(cursor::try_match_lit(input, dir, &mut pos, v))
                    }
                    Insn::ByteSeq6(v) => {
                        next_or_bt!(cursor::try_match_lit(input, dir, &mut pos, v))
                    }
                    Insn::ByteSeq7(v) => {
                        next_or_bt!(cursor::try_match_lit(input, dir, &mut pos, v))
                    }
                    Insn::ByteSeq8(v) => {
                        next_or_bt!(cursor::try_match_lit(input, dir, &mut pos, v))
                    }
                    Insn::ByteSeq9(v) => {
                        next_or_bt!(cursor::try_match_lit(input, dir, &mut pos, v))
                    }
                    Insn::ByteSeq10(v) => {
                        next_or_bt!(cursor::try_match_lit(input, dir, &mut pos, v))
                    }
                    Insn::ByteSeq11(v) => {
                        next_or_bt!(cursor::try_match_lit(input, dir, &mut pos, v))
                    }
                    Insn::ByteSeq12(v) => {
                        next_or_bt!(cursor::try_match_lit(input, dir, &mut pos, v))
                    }
                    Insn::ByteSeq13(v) => {
                        next_or_bt!(cursor::try_match_lit(input, dir, &mut pos, v))
                    }
                    Insn::ByteSeq14(v) => {
                        next_or_bt!(cursor::try_match_lit(input, dir, &mut pos, v))
                    }
                    Insn::ByteSeq15(v) => {
                        next_or_bt!(cursor::try_match_lit(input, dir, &mut pos, v))
                    }
                    &Insn::ByteSeqN((start, end)) => {
                        let v = re.byte_literal_buffer.iat(start as usize..end as usize);
                        self.charge_units(v.len());
                        next_or_bt!(input.match_byte_slice(dir, &mut pos, v))
                    }

                    Insn::AsciiBracket(bitmap) => next_or_bt!(
                        scm::MatchByteSet { bytes: bitmap }.matches(input, dir, &mut pos)
                    ),

                    Insn::AsciiRanges1(bytes) => {
                        next_or_bt!(scm::MatchByteSet { bytes }.matches(input, dir, &mut pos))
                    }
                    Insn::AsciiRanges2(bytes) => {
                        next_or_bt!(scm::MatchByteSet { bytes }.matches(input, dir, &mut pos))
                    }
                    Insn::AsciiRanges3(bytes) => {
                        next_or_bt!(scm::MatchByteSet { bytes }.matches(input, dir, &mut pos))
                    }
                    &Insn::CodePointRange(range) => {
                        next_or_bt!(scm::CodePointRange { range }.matches(input, dir, &mut pos))
                    }

                    &Insn::Bracket(idx) => {
                        next_or_bt!(
                            scm::Bracket {
                                bc: re.brackets.iat(idx as usize)
                            }
                            .matches(input, dir, &mut pos)
                        )
                    }

                    Insn::MatchAny => {
                        next_or_bt!(scm::MatchAny::new().matches(input, dir, &mut pos))
                    }

                    Insn::MatchAnyExceptLineTerminator => {
                        next_or_bt!(
                            scm::MatchAnyExceptLineTerminator::new().matches(input, dir, &mut pos)
                        )
                    }

                    &Insn::WordBoundary { invert } => {
                        // Copy the positions since these destructively move them.
                        let prev_wordchar = input
                            .peek_left(pos)
                            .is_some_and(Input::CharProps::is_word_char);
                        let curr_wordchar = input
                            .peek_right(pos)
                            .is_some_and(Input::CharProps::is_word_char);
                        let is_boundary = prev_wordchar != curr_wordchar;
                        next_or_bt!(is_boundary != invert)
                    }

                    &Insn::WordBoundaryUnicodeICase { invert } => {
                        let prev_wordchar = input
                            .peek_left(pos)
                            .is_some_and(Input::CharProps::is_word_char_unicode_icase);
                        let curr_wordchar = input
                            .peek_right(pos)
                            .is_some_and(Input::CharProps::is_word_char_unicode_icase);
                        let is_boundary = prev_wordchar != curr_wordchar;
                        next_or_bt!(is_boundary != invert)
                    }

                    Insn::StartOfLine { multiline } => {
                        let multiline = *multiline;
                        let matches = match input.peek_left(pos) {
                            None => true,
                            Some(c) if multiline && Input::CharProps::is_line_terminator(c) => true,
                            _ => false,
                        };
                        next_or_bt!(matches)
                    }
                    Insn::EndOfLine { multiline } => {
                        let multiline = *multiline;
                        let matches = match input.peek_right(pos) {
                            None => true, // we're at the right of the string
                            Some(c) if multiline && Input::CharProps::is_line_terminator(c) => true,
                            _ => false,
                        };
                        next_or_bt!(matches)
                    }

                    &Insn::Jump { target } => {
                        ip = target as usize;
                        continue 'nextinsn;
                    }

                    &Insn::BeginCaptureGroup(cg_idx) => {
                        // Forwards we enter at the start; backwards, at the end.
                        debug_assert!(
                            if Dir::FORWARD {
                                self.s.groups.iat(cg_idx as usize).end.is_none()
                            } else {
                                self.s.groups.iat(cg_idx as usize).start.is_none()
                            },
                            "Should not have already exited capture group we are entering"
                        );
                        self.set_capture_bound_with_bt(cg_idx, Dir::FORWARD, Some(pos));
                        next_or_bt!(true)
                    }

                    &Insn::EndCaptureGroup(cg_idx) => {
                        // Forwards we exit at the end; backwards, at the start.
                        debug_assert!(
                            if Dir::FORWARD {
                                self.s.groups.iat(cg_idx as usize).start_matched()
                            } else {
                                self.s.groups.iat(cg_idx as usize).end_matched()
                            },
                            "Capture group should have been entered"
                        );
                        self.set_capture_bound_with_bt(cg_idx, !Dir::FORWARD, Some(pos));
                        next_or_bt!(true)
                    }

                    &Insn::ResetCaptureGroup(cg_idx) => {
                        self.set_capture_bound_with_bt(cg_idx, true, None);
                        self.set_capture_bound_with_bt(cg_idx, false, None);
                        next_or_bt!(true)
                    }

                    &Insn::BackRef {
                        group: cg_idx,
                        icase,
                    } => {
                        let cg = self.s.groups.mat(cg_idx as usize);
                        // Backreferences to a capture group that did not match always succeed (ES5
                        // 15.10.2.9).
                        // Note we may be in the capture group we are examining, e.g. /(abc\1)/.
                        let matched;
                        if let Some(orig_range) = cg.as_range() {
                            self.charge_units(orig_range.end - orig_range.start);
                            if icase {
                                matched = matchers::backref_icase(input, dir, orig_range, &mut pos);
                            } else {
                                matched = matchers::backref(input, dir, orig_range, &mut pos);
                            }
                        } else {
                            // This group has not been exited and so the match succeeds (ES6
                            // 21.2.2.9).
                            matched = true;
                        }
                        next_or_bt!(matched)
                    }

                    &Insn::Lookahead {
                        negate,
                        start_group,
                        end_group,
                        continuation,
                    } => {
                        if self.run_lookaround::<Forward>(
                            input,
                            ip + 1,
                            pos,
                            start_group,
                            end_group,
                            negate,
                        ) {
                            ip = continuation as IP;
                            continue 'nextinsn;
                        } else {
                            break 'backtrack;
                        }
                    }

                    &Insn::Lookbehind {
                        negate,
                        start_group,
                        end_group,
                        continuation,
                    } => {
                        if self.run_lookaround::<Backward>(
                            input,
                            ip + 1,
                            pos,
                            start_group,
                            end_group,
                            negate,
                        ) {
                            ip = continuation as IP;
                            continue 'nextinsn;
                        } else {
                            break 'backtrack;
                        }
                    }

                    &Insn::Alt { secondary } => {
                        self.push_backtrack(BacktrackInsn::SetPosition { ip: secondary, pos });
                        next_or_bt!(true);
                    }

                    Insn::EnterLoop { .. } | Insn::EnterLoopLarge { .. } => {
                        // Entering a loop, not re-entering it.
                        match self.run_loop(&re.loop_fields(ip), pos, ip, true) {
                            Some(next_ip) => {
                                ip = next_ip;
                                continue 'nextinsn;
                            }
                            None => {
                                break 'backtrack;
                            }
                        }
                    }

                    &Insn::LoopAgain { begin } => {
                        let begin = begin as IP;
                        match self.run_loop(&re.loop_fields(begin), pos, begin, false) {
                            Some(next_ip) => {
                                ip = next_ip;
                                continue 'nextinsn;
                            }
                            None => break 'backtrack,
                        }
                    }

                    &Insn::Loop1CharBody { id, bounds, greedy } => {
                        let LoopBounds {
                            min: min_iters,
                            max: max_iters,
                        } = bounds.into();
                        let stop = if greedy {
                            self.run_greedy_loop1char(input, dir, pos, id, min_iters, max_iters, ip)
                        } else {
                            self.run_nongreedy_loop1char(
                                input, dir, pos, id, min_iters, max_iters, ip,
                            )
                        };
                        let Some(stop) = stop else {
                            break 'backtrack;
                        };
                        pos = stop;
                        // Oh no where is the continuation? It's one past the loop
                        // body, which is one past the loop. Strap in!
                        ip += 2;
                        continue 'nextinsn;
                    }

                    Insn::Goal => {
                        // Keep all but the initial give-up bts.
                        self.bts.truncate(1);
                        return Some(pos);
                    }

                    Insn::JustFail => {
                        break 'backtrack;
                    }
                }
            }

            // This after the backtrack loop.
            // A break 'backtrack will jump here.
            //
            // The one place a backtrack is taken, so the one place to charge
            // the budget. Running out unwinds to the sentinel and reports no
            // match, with `budget_exhausted` set.
            if !self.charge_backtrack() {
                self.bts.truncate(1);
                return None;
            }
            if self.try_backtrack(input, &mut ip, &mut pos, dir) {
                continue 'nextinsn;
            } else {
                // We have exhausted the backtracking stack.
                debug_assert!(self.bts.len() == 1, "Should have exhausted backtrack stack");
                return None;
            }
        }

        // This is outside the nextinsn loop.
        // It is an error to get here.
        // Every instruction should either continue 'nextinsn, or break 'backtrack.
        {
            #![allow(unreachable_code)]
            rs_unreachable!("Should not fall to end of nextinsn loop")
        }
    }
}

#[derive(Debug)]
pub struct BacktrackExecutor<'r, Input: InputIndexer> {
    input: Input,
    matcher: MatchAttempter<'r, Input>,
}

#[cfg(feature = "utf16")]
impl<'r, Input: InputIndexer> BacktrackExecutor<'r, Input> {
    pub(crate) fn new(input: Input, matcher: MatchAttempter<'r, Input>) -> Self {
        Self { input, matcher }
    }
}

impl<'r, Input: InputIndexer> BacktrackExecutor<'r, Input> {
    /// Ask `check` every `steps` steps whether the search goes on.
    pub fn set_checkpoint(&mut self, steps: u64, check: &'r mut dyn FnMut() -> bool) {
        self.matcher.set_checkpoint(steps, check);
    }
}

impl<Input: InputIndexer> BacktrackExecutor<'_, Input> {
    fn successful_match(&mut self, start: Input::Position, end: Input::Position) -> Match {
        // We want to simultaneously map our groups to offsets, and clear the groups.
        // A for loop is the easiest way to do this while satisfying the borrow checker.
        // TODO: avoid allocating so much.
        let mut captures = Vec::new();
        captures.reserve_exact(self.matcher.s.groups.len());
        for gd in self.matcher.s.groups.iter_mut() {
            captures.push(match gd.as_range() {
                Some(r) => Some(Range {
                    start: self.input.pos_to_offset(r.start),
                    end: self.input.pos_to_offset(r.end),
                }),
                None => None,
            });
            gd.start = None;
            gd.end = None;
        }
        Match {
            range: self.input.pos_to_offset(start)..self.input.pos_to_offset(end),
            captures,
            group_names: self.matcher.re.group_names.clone(),
        }
    }

    /// \return the next match for an anchored regex that only matches at the start.
    /// This avoids any string searching and only tries matching at the given position.
    fn next_match_anchored(
        &mut self,
        pos: Input::Position,
        next_start: &mut Option<Input::Position>,
    ) -> Option<Match> {
        let inp = self.input;
        // For anchored regexes, only try matching at the current position
        if let Some(end) = self.matcher.try_at_pos(inp, 0, pos, Forward::new()) {
            // If we matched the empty string, we have to increment.
            if end != pos {
                *next_start = Some(end)
            } else {
                *next_start = inp.next_right_pos(end);
            }
            Some(self.successful_match(pos, end))
        } else {
            // Anchored regex failed to match at this position, no more matches
            None
        }
    }

    /// \return the next match, searching the remaining bytes using the given
    /// prefix searcher to quickly find the first potential match location.
    fn next_match_with_prefix_search<PrefixSearch: bytesearch::ByteSearcher>(
        &mut self,
        mut pos: Input::Position,
        next_start: &mut Option<Input::Position>,
        prefix_search: &PrefixSearch,
    ) -> Option<Match> {
        let inp = self.input;
        loop {
            // Find the next start location, or None if none.
            // Don't try this unless CODE_UNITS_ARE_BYTES - i.e. don't do byte searches
            // on UTF-16 or UCS2.
            if Input::CODE_UNITS_ARE_BYTES {
                pos = inp.find_bytes(pos, prefix_search)?;
            }
            if let Some(end) = self.matcher.try_at_pos(inp, 0, pos, Forward::new()) {
                // If we matched the empty string, we have to increment.
                if end != pos {
                    *next_start = Some(end)
                } else {
                    *next_start = inp.next_right_pos(end);
                }
                return Some(self.successful_match(pos, end));
            }
            // Abort the match if the budget was exhausted, as we don't know if
            // this position may have matched.
            if self.matcher.budget_exhausted {
                return None;
            }
            // Didn't find it at this position, try the next one.
            pos = inp.next_right_pos(pos)?;
        }
    }

    /// \return the next match, searching the remaining code units using the
    /// given searcher to quickly find the first potential match location.
    #[cfg(feature = "utf16")]
    fn next_match_with_unit_search<UnitSearch: bytesearch::UnitSearcher>(
        &mut self,
        mut pos: Input::Position,
        next_start: &mut Option<Input::Position>,
        unit_search: &UnitSearch,
    ) -> Option<Match> {
        let inp = self.input;
        loop {
            // Find the next start location, or None if none.
            pos = inp.find_units(pos, unit_search)?;
            if let Some(end) = self.matcher.try_at_pos(inp, 0, pos, Forward::new()) {
                // If we matched the empty string, we have to increment.
                if end != pos {
                    *next_start = Some(end)
                } else {
                    *next_start = inp.next_right_pos(end);
                }
                return Some(self.successful_match(pos, end));
            }
            // Abort the match if the budget was exhausted, as we don't know if
            // this position may have matched.
            if self.matcher.budget_exhausted {
                return None;
            }
            // Didn't find it at this position, try the next one.
            pos = inp.next_right_pos(pos)?;
        }
    }

    /// Limit how many steps one search may take. `u64::MAX` (the default) is
    /// unlimited.
    pub fn set_backtrack_budget(&mut self, budget: u64) {
        self.matcher.set_backtrack_budget(budget);
    }

    /// Did the last search stop because the budget ran out rather than because
    /// there is no match?
    pub fn budget_exhausted(&self) -> bool {
        self.matcher.budget_exhausted
    }
}

impl<Input: InputIndexer> exec::MatchProducer for BacktrackExecutor<'_, Input> {
    type Position = Input::Position;

    fn initial_position(&self, offset: usize) -> Option<Self::Position> {
        self.input.try_move_right(self.input.left_end(), offset)
    }

    fn next_match(
        &mut self,
        pos: Input::Position,
        next_start: &mut Option<Input::Position>,
    ) -> Option<Match> {
        // UTF-16 and UCS-2 input cannot be searched for bytes, so it is searched
        // for the predicate's code units instead.
        #[cfg(feature = "utf16")]
        if !Input::CODE_UNITS_ARE_BYTES
            && !matches!(self.matcher.re.start_pred, StartPredicate::StartAnchored)
        {
            return match &self.matcher.re.unit_start_pred {
                UnitStartPredicate::Arbitrary => {
                    self.next_match_with_prefix_search(pos, next_start, &bytesearch::EmptyString {})
                }
                UnitStartPredicate::UnitSet1(units) => {
                    self.next_match_with_unit_search(pos, next_start, units)
                }
                UnitStartPredicate::UnitSet2(units) => {
                    self.next_match_with_unit_search(pos, next_start, units)
                }
                UnitStartPredicate::UnitSet3(units) => {
                    self.next_match_with_unit_search(pos, next_start, units)
                }
                UnitStartPredicate::UnitSeq(units) => self.next_match_with_unit_search(
                    pos,
                    next_start,
                    &bytesearch::UnitSequence::new(units),
                ),
                UnitStartPredicate::Latin1Bracket(bitmap) => {
                    self.next_match_with_unit_search(pos, next_start, bitmap)
                }
            };
        }

        match &self.matcher.re.start_pred {
            StartPredicate::Arbitrary => {
                self.next_match_with_prefix_search(pos, next_start, &bytesearch::EmptyString {})
            }
            StartPredicate::StartAnchored => self.next_match_anchored(pos, next_start),
            StartPredicate::ByteSet1(bytes) => {
                self.next_match_with_prefix_search(pos, next_start, bytes)
            }
            StartPredicate::ByteSet2(bytes) => {
                self.next_match_with_prefix_search(pos, next_start, bytes)
            }
            StartPredicate::ByteSet3(bytes) => {
                self.next_match_with_prefix_search(pos, next_start, bytes)
            }
            StartPredicate::ByteSeq(bytes) => {
                self.next_match_with_prefix_search(pos, next_start, bytes.as_ref())
            }
            StartPredicate::ByteBracket(bitmap) => {
                self.next_match_with_prefix_search(pos, next_start, bitmap)
            }
        }
    }

    fn match_at(&mut self, pos: Self::Position) -> Option<Match> {
        let inp = self.input;
        self.matcher
            .try_at_pos(inp, 0, pos, Forward::new())
            .map(|end| self.successful_match(pos, end))
    }
}

impl<'r, 't> exec::Executor<'r, 't> for BacktrackExecutor<'r, Utf8Input<'t>> {
    type AsAscii = BacktrackExecutor<'r, AsciiInput<'t>>;

    fn new(re: &'r CompiledRegex, text: &'t str) -> Self {
        let input = Utf8Input::new(text, re.flags.unicode_or_unicode_sets());
        Self {
            input,
            matcher: MatchAttempter::new(re, input.left_end()),
        }
    }
}

impl<'r, 't> exec::Executor<'r, 't> for BacktrackExecutor<'r, AsciiInput<'t>> {
    type AsAscii = BacktrackExecutor<'r, AsciiInput<'t>>;

    fn new(re: &'r CompiledRegex, text: &'t str) -> Self {
        let input = AsciiInput::new(text, re.flags.unicode_or_unicode_sets());
        Self {
            input,
            matcher: MatchAttempter::new(re, input.left_end()),
        }
    }
}
