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

use crate::codepointset::CodePoint;
use crate::unicode::CodePointRange;
#[cfg(not(feature = "std"))]
use alloc::{boxed::Box, vec::Vec};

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

    fn ends_set(self) -> bool {
        self.0.client_bits() != Ends::Nothing as u32
    }

    fn ends_sequence(self) -> bool {
        self.0.client_bits() == Ends::Sequence as u32
    }

    fn code_points(self) -> core::ops::RangeInclusive<CodePoint> {
        self.0.first()..=self.0.last()
    }
}

/// Return the strings described by a table.
pub(crate) fn strings(table: &[SequenceRange]) -> Vec<Box<[CodePoint]>> {
    let mut result = Vec::new();
    for sequence in table.split_inclusive(|range| range.ends_sequence()) {
        // Start with the empty string, and extend by each set in turn.
        let mut strings: Vec<Box<[CodePoint]>> = vec![Box::default()];
        for set in sequence.split_inclusive(|range| range.ends_set()) {
            let mut extended = Vec::new();
            for string in &strings {
                for cp in set.iter().flat_map(|range| range.code_points()) {
                    extended.push(string.iter().copied().chain([cp]).collect());
                }
            }
            strings = extended;
        }
        result.append(&mut strings);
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
