//! Execution engine bits.

use crate::api::Match;
use crate::insn::CompiledRegex;
use crate::position::PositionType;

/// Decides whether a checked search may go on; see
/// [`Regex::find_from_checked`](crate::Regex::find_from_checked).
///
/// A closure `FnMut() -> bool` is a checkpoint.
pub trait Checkpoint {
    /// Returns whether the search may go on. Once this returns false, the
    /// search gives up and does not call it again.
    fn proceed(&mut self) -> bool;
}

impl<F: FnMut() -> bool> Checkpoint for F {
    #[inline]
    fn proceed(&mut self) -> bool {
        self()
    }
}

/// The code units walked or compared that count as one step.
pub const UNITS_PER_STEP: usize = 16;

/// The characters a checked search walks or compares between two charges,
/// so that it is asked within a long one-character loop or backreference.
pub const WALK_CHUNK: usize = 1 << 12;

/// Counts the work a backtracking search does, so that a caller can stop it.
/// Work is counted in code units: each instruction run, including the one a
/// backtrack resumes at, is a step, which counts as [`UNITS_PER_STEP`], and a
/// one-character loop or a backreference counts the code units it walks or
/// compares.
pub trait StepCounter: core::fmt::Debug {
    /// Whether work is counted at all. A search whose counter counts none
    /// compiles the counting away.
    const COUNTS: bool;

    /// Charge `units` code units of work.
    /// \return true if the search must stop.
    fn charge(&mut self, units: usize) -> bool;

    /// \return true if the search was told to stop.
    fn stopped(&self) -> bool;
}

/// The step counter of an ordinary search, which counts nothing.
#[derive(Debug, Default, Clone, Copy)]
pub struct Unchecked;

impl StepCounter for Unchecked {
    const COUNTS: bool = false;

    #[inline(always)]
    fn charge(&mut self, _units: usize) -> bool {
        false
    }

    #[inline(always)]
    fn stopped(&self) -> bool {
        false
    }
}

/// The step counter of a checked search: it asks its checkpoint every
/// `every` steps whether the search may go on.
pub struct CheckedSteps<C: Checkpoint> {
    checkpoint: C,
    /// The code units between two questions to the checkpoint.
    every: usize,
    /// The code units left before the next question.
    left: usize,
    stopped: bool,
}

impl<C: Checkpoint> CheckedSteps<C> {
    pub fn new(checkpoint: C, every: usize) -> Self {
        let every = every.max(1).saturating_mul(UNITS_PER_STEP);
        Self {
            checkpoint,
            every,
            left: every,
            stopped: false,
        }
    }

    /// Ask the checkpoint, after `over` code units were charged past the last
    /// interval. They count against the next one.
    #[cold]
    #[inline(never)]
    fn ask(&mut self, over: usize) -> bool {
        if !self.stopped && self.checkpoint.proceed() {
            self.left = self.every - over % self.every;
        } else {
            self.stopped = true;
            self.left = 0;
        }
        self.stopped
    }
}

impl<C: Checkpoint> StepCounter for CheckedSteps<C> {
    const COUNTS: bool = true;

    #[inline(always)]
    fn charge(&mut self, units: usize) -> bool {
        if self.left > units {
            self.left -= units;
            return false;
        }
        self.ask(units - self.left)
    }

    #[inline(always)]
    fn stopped(&self) -> bool {
        self.stopped
    }
}

// The checkpoint is often a closure, which is not Debug.
impl<C: Checkpoint> core::fmt::Debug for CheckedSteps<C> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("CheckedSteps")
            .field("every", &self.every)
            .field("left", &self.left)
            .field("stopped", &self.stopped)
            .finish_non_exhaustive()
    }
}

/// A trait for finding the next match in a regex.
/// This is broken out from Executor to avoid needing to thread lifetimes
/// around.
pub trait MatchProducer: core::fmt::Debug {
    /// The position type of our indexer.
    type Position: PositionType;

    /// \return an initial position for the given start offset.
    fn initial_position(&self, offset: usize) -> Option<Self::Position>;

    /// Attempt to match at the given location.
    /// \return either the Match and the position to start looking for the next
    /// match, or None on failure.
    fn next_match(
        &mut self,
        pos: Self::Position,
        next_start: &mut Option<Self::Position>,
    ) -> Option<Match>;

    /// Attempt to match at exactly the given position without searching forward.
    /// \return the Match if a match begins at `pos`, or None otherwise.
    fn match_at(&mut self, pos: Self::Position) -> Option<Match>;
}

/// A trait for executing a regex.
pub trait Executor<'r, 't>: MatchProducer {
    /// The ASCII variant.
    type AsAscii: Executor<'r, 't>;

    /// Construct a new Executor.
    fn new(re: &'r CompiledRegex, text: &'t str) -> Self;
}

/// A struct which enables iteration over matches.
#[derive(Debug)]
pub struct Matches<Producer: MatchProducer> {
    mp: Producer,
    position: Option<Producer::Position>,
}

impl<Producer: MatchProducer> Matches<Producer> {
    pub fn new(mp: Producer, start: usize) -> Self {
        let position = mp.initial_position(start);
        Matches { mp, position }
    }
}

impl<Producer: MatchProducer> Iterator for Matches<Producer> {
    type Item = Match;
    fn next(&mut self) -> Option<Self::Item> {
        let pos = self.position?;
        self.mp.next_match(pos, &mut self.position)
    }
}
