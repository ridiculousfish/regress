//! Storage for the emoji sequences behind properties of strings, like `\p{RGI_Emoji}`.
//!
//! Many sequences differ only in one place, for example in skin tone. So they are
//! stored as products of sets of code points. A table is a list of sequences, a
//! sequence is a list of sets, and a set is a list of ranges:
//!
//! ```text
//! 1F468-1F469
//! 1F9D1        ends a set
//! 1F3FB-1F3FF  ends a set
//! 200D         ends a set
//! 1F33E        ends a sequence
//! ```
//!
//! Choosing one code point from each set, in order, gives a string. The sequence
//! above has sets of 3, 5, 1 and 1 code points, so it describes 15 strings.

use crate::codepointset::{CodePoint, CodePointString};
use crate::unicode::CodePointRange;
#[cfg(not(feature = "std"))]
use alloc::{boxed::Box, vec::Vec};
use core::ops::RangeInclusive;

/// The outermost thing that ends with a range. Ending a sequence also ends its last set.
#[derive(Copy, Clone)]
pub(crate) enum Ends {
    Nothing,
    Set,
    Sequence,
}

/// A range of code points in a set, and what ends with it.
#[derive(Copy, Clone)]
pub(crate) struct SequenceRange(CodePointRange);

impl SequenceRange {
    /// Construct from the first and last code points of the range.
    pub(crate) const fn new(first: CodePoint, last: CodePoint, ends: Ends) -> Self {
        SequenceRange(CodePointRange::from(first, last - first + 1, ends as u8))
    }

    /// Return whether this ends a set. A set is a collection of code points
    /// (possibly from different ranges) that constitute an alternative within a code point string.
    fn ends_set(self) -> bool {
        self.0.client_bits() != Ends::Nothing as u32
    }

    /// Return whether this ends a sequence. A sequence is a list of sets.
    /// A code point string is constructed by choosing one code point from
    /// each set in the sequence, and concatenating them.
    fn ends_sequence(self) -> bool {
        self.0.client_bits() == Ends::Sequence as u32
    }

    /// Return the inclusive range of code points in this range.
    fn code_points(self) -> RangeInclusive<CodePoint> {
        self.0.first()..=self.0.last()
    }
}

/// Return the strings described by a table.
pub(crate) fn strings(table: &[SequenceRange]) -> Vec<CodePointString> {
    // Given a SequenceRange, recursively construct all possible strings, adding the final ones to `result`.
    // 'prefix' is the code points added so far.
    fn expand_seq(
        seq: &[SequenceRange],
        prefix: &mut Vec<CodePoint>,
        result: &mut Vec<CodePointString>,
    ) {
        if seq.is_empty() {
            // Exhausted the sequence: the prefix is now the code point string.
            result.push(CodePointString::from(prefix.as_slice()));
            return;
        }

        let end = seq
            .iter()
            .position(|r| r.ends_set())
            .expect("Unterminated set");
        let (set, remainder) = seq.split_at(end + 1); // +1 so set end is included
        for cp in set.iter().flat_map(|r| r.code_points()) {
            prefix.push(cp);
            expand_seq(remainder, prefix, result);
            let _cp = prefix.pop();
            debug_assert_eq!(_cp, Some(cp));
        }
    }

    let mut result = Vec::new();
    let mut prefix = Vec::new();

    // Split by sequence ends. Within each sequence, construct the cartesian product of each set.
    for seq in table.split_inclusive(|range| range.ends_sequence()) {
        expand_seq(seq, &mut prefix, &mut result);
        // prefix should be left empty
        debug_assert!(prefix.is_empty());
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_products() {
        let table = [
            SequenceRange::new(0x10, 0x11, Ends::Nothing),
            SequenceRange::new(0x20, 0x20, Ends::Set),
            SequenceRange::new(0x30, 0x30, Ends::Set),
            SequenceRange::new(0x40, 0x41, Ends::Sequence),
            SequenceRange::new(0x50, 0x50, Ends::Nothing),
            SequenceRange::new(0x60, 0x60, Ends::Sequence),
        ];
        let expected: [&[CodePoint]; 8] = [
            &[0x10, 0x30, 0x40],
            &[0x10, 0x30, 0x41],
            &[0x11, 0x30, 0x40],
            &[0x11, 0x30, 0x41],
            &[0x20, 0x30, 0x40],
            &[0x20, 0x30, 0x41],
            &[0x50],
            &[0x60],
        ];
        assert!(strings(&table).iter().map(|s| &**s).eq(expected));
        assert!(strings(&[]).is_empty());
    }

    #[test]
    fn ending_a_sequence_ends_its_set() {
        let ends = |ends| {
            let range = SequenceRange::new(0x10, 0x10, ends);
            (range.ends_set(), range.ends_sequence())
        };
        assert_eq!(ends(Ends::Nothing), (false, false));
        assert_eq!(ends(Ends::Set), (true, false));
        assert_eq!(ends(Ends::Sequence), (true, true));
    }
}
