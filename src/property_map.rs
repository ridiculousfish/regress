//! Compact storage for the Unicode property tables.
//!
//! Unicode property tables stored naively can be quite large.
//! It's worth squeezing this hard to keep the size reasonable.
//!
//! Within Unicode, many properties change at the same code points,
//! so the boundaries are stored once and shared.
//! The idea is to assign each code point a class, where a class is a
//! set of properties. Two code points in the same class have exactly the
//! same properties. As consecutive code points often have the same class,
//! class assignments are by runs (ranges) of code points.
//!
//! # Classes
//!
//! Every code point belongs to a class. For example, with just two properties,
//! `Upper` (A-Z) and `Alpha` (A-Z and a-z), there are three classes:
//!
//! ```text
//! class  properties    code points
//! 0      none          everything else
//! 1      Upper, Alpha  A-Z
//! 2      Alpha         a-z
//! ```
//!
//! Classes are numbered from 0, starting with the class with the most
//! runs, as we're using variable-width integers.
//!
//! There is one map for scripts and one for all other properties. This is
//! smaller than a single combined map, which would need a class for each
//! combination, such as lowercase Latin and lowercase Greek. Each map numbers
//! its own classes and its own properties, both from 0.
//!
//! A property's number comes from its enum value; see unicodetables.rs.
//! Some properties which are unions of others, such as `Letter`, are left out
//! of the maps and built from their members.
//!
//! # Layout of a map
//!
//! A map has two parts, its classes and its runs. Each is a list of numbers.
//!
//! A class is stored as its count of properties, then the properties in
//! ascending order. With `Upper` as property 0 and `Alpha` as property 1:
//!
//! ```text
//! class  properties  stored
//! 0      none        0
//! 1      0, 1        2 0 1
//! 2      1           1 1
//! ```
//!
//! The runs divide all code points, where each run has a single class.
//! A run is stored as a pair: its length minus 1, and its class. It starts where
//! the previous run ended, and the last run ends at U+10FFFF.
//!
//! ```text
//! run          length - 1  class
//! 0000-0040            64      0
//! 0041-005A            25      1
//! 005B-0060             5      0
//! 0061-007A            25      2
//! 007B-10FFFF    0x10FF84      0
//! ```
//!
//! The code points of a property are the runs whose class has that property.
//!
//! # Number encoding
//!
//! Numbers are stored in 4-bit digits: 3 bits of the value, lowest first, with
//! the high bit set on every digit except the last. The low half of each byte
//! comes first. An odd number of digits is made even by adding a 0 digit to the
//! last number.

use crate::codepointset::{CodePoint, CodePointSet, Interval};
#[cfg(not(feature = "std"))]
use alloc::vec::Vec;

/// The classes and the runs of a map, as packed numbers.
pub(crate) struct PropertyMap {
    pub(crate) classes: &'static [u8],
    pub(crate) runs: &'static [u8],
}

impl PropertyMap {
    /// Return the code points which have any of `properties`.
    pub(crate) fn code_points(&self, properties: &[u16]) -> CodePointSet {
        CodePointSet::from_sorted_intervals(self.runs_with(properties))
    }

    /// Return whether `cp` has `property`.
    pub(crate) fn contains(&self, property: u16, cp: CodePoint) -> bool {
        // Runs are disjoint and in ascending order. Find the first run which ends
        // at or after cp, and then check that it starts at or before cp.
        self.runs_with(&[property])
            .find(|run| cp <= run.last)
            .is_some_and(|run| run.first <= cp)
    }

    // Return the runs which have any of `properties`.
    fn runs_with(&self, properties: &[u16]) -> impl Iterator<Item = Interval> {
        // Construct a Vec, indexed by class; the value is whether the class has any of the properties.
        let included = self.read_classes(properties);
        self.read_runs()
            .filter(move |&(_, class)| included[class as usize])
            .map(|(run, _)| run)
    }

    // Return whether each class has any of `properties`, indexed by class.
    fn read_classes(&self, properties: &[u16]) -> Vec<bool> {
        let mut numbers = unpack_numbers(self.classes);
        let mut included = Vec::new();
        while let Some(property_count) = numbers.next() {
            let mut has_property = false;
            for number in numbers.by_ref().take(property_count as usize) {
                has_property |= properties.iter().any(|&p| number == u32::from(p));
            }
            included.push(has_property);
        }
        included
    }

    // Return all runs, as code points and their class.
    fn read_runs(&self) -> impl Iterator<Item = (Interval, u32)> {
        let mut numbers = unpack_numbers(self.runs);
        let mut next = 0;
        core::iter::from_fn(move || {
            let length_minus_1 = numbers.next()?;
            let class = numbers.next()?;
            let run = Interval::new(next, next + length_minus_1);
            next = run.last + 1;
            Some((run, class))
        })
    }
}

// Return the numbers packed in `bytes`.
fn unpack_numbers(bytes: &[u8]) -> impl Iterator<Item = u32> {
    // The next digit is in the byte at `pos`, in its high or low half.
    let mut pos = 0;
    let mut high = false;
    core::iter::from_fn(move || {
        let mut value = 0;
        let mut shift = 0;
        // Loop over digits to decode a number.
        loop {
            // Each byte holds two digits, the low half first.
            let byte = *bytes.get(pos)?;
            let digit = if high { byte >> 4 } else { byte & 0xF };
            pos += usize::from(high);
            high = !high;
            // The low 3 bits are part of the value, lowest digit first.
            value |= u32::from(digit & 0x7) << shift;
            // The high bit is clear on the last digit.
            if digit & 0x8 == 0 {
                return Some(value);
            }
            shift += 3;
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codepointset::CODE_POINT_MAX;
    use crate::unicode::{is_id_continue, is_id_start};
    use crate::unicodetables::*;

    /// The map in the module documentation.
    const EXAMPLE: PropertyMap = PropertyMap {
        classes: b"\x20\x10\x11",
        runs: b"\x88\x01\x39\x51\x90\x23\x8C\xFE\x9F\x04",
    };
    const UPPER: u16 = 0;
    const ALPHA: u16 = 1;

    fn intervals(map: &PropertyMap, property: u16) -> Vec<(u32, u32)> {
        let set = map.code_points(&[property]);
        set.intervals()
            .iter()
            .map(|iv| (iv.first, iv.last))
            .collect()
    }

    #[test]
    fn unpacks_the_documented_example() {
        assert_eq!(intervals(&EXAMPLE, UPPER), [(0x41, 0x5A)]);
        assert_eq!(intervals(&EXAMPLE, ALPHA), [(0x41, 0x5A), (0x61, 0x7A)]);
        // A property which is absent from every class.
        assert_eq!(intervals(&EXAMPLE, 2), []);

        let included = EXAMPLE.read_classes(&[ALPHA]);
        assert_eq!(included, [false, true, true]);
    }

    #[test]
    fn unites_properties() {
        use UnicodePropertyBinary::{ASCIIHexDigit, IDStart, WhiteSpace};
        let properties = [IDStart as u16, ASCIIHexDigit as u16, WhiteSpace as u16];
        let mut expected = CodePointSet::new();
        for property in properties {
            expected.add_set(PROPERTY_MAP.code_points(&[property]));
        }
        assert_eq!(PROPERTY_MAP.code_points(&properties), expected);
        assert!(PROPERTY_MAP.code_points(&[]).is_empty());
    }

    #[test]
    fn joins_abutting_runs() {
        // One property in classes 0 and 1. Runs: 0-0 class 0, 1-1 class 1,
        // and the rest class 2.
        let map = &PropertyMap {
            classes: b"\x01\x01\x08",
            runs: b"\x00\x10\xFD\xFF\x9F\x24",
        };
        assert_eq!(intervals(map, 0), [(0, 1)]);
        // The last number has a second digit, which fills the last byte.
        assert_eq!(map.read_classes(&[0]), [true, true, false]);
        assert!(map.contains(0, 1));
        assert!(!map.contains(0, 2));
        assert!(!map.contains(0, CODE_POINT_MAX));
    }

    #[test]
    fn reads_numbers() {
        // Each number and its bytes.
        let cases: [(u32, &[u8]); 6] = [
            (0, b"\x08"),
            (7, b"\x0F"),
            (8, b"\x18"),
            (63, b"\x7F"),
            (64, b"\x88\x09"),
            (CODE_POINT_MAX, b"\xFF\xFF\x9F\x0C"),
        ];
        for (value, bytes) in cases {
            assert_eq!(unpack_numbers(bytes).collect::<Vec<_>>(), [value]);
        }
        assert_eq!(unpack_numbers(b"\x10\x18").collect::<Vec<_>>(), [0, 1, 8]);
    }

    #[test]
    fn maps_end_at_the_last_code_point() {
        for map in [&PROPERTY_MAP, &SCRIPT_MAP] {
            let last = map.read_runs().last().unwrap().0.last;
            assert_eq!(last, CODE_POINT_MAX);
        }
    }

    #[test]
    fn general_categories_cover_every_code_point() {
        use UnicodePropertyValueGeneralCategory::*;
        let mut set = CodePointSet::new();
        let mut count = 0;
        for group in [Other, Letter, Mark, Number, Punctuation, Symbol, Separator] {
            let group = general_category_property_value_code_points(group);
            count += group
                .intervals()
                .iter()
                .map(|iv| iv.count_codepoints())
                .sum::<usize>();
            set.add_set(group);
        }
        assert!(set.contains_all_codepoints());
        assert_eq!(count, CODE_POINT_MAX as usize + 1);
    }

    #[test]
    fn id_checks_match_code_points() {
        use UnicodePropertyBinary::{IDContinue, IDStart};
        let checks =
            [IDStart as u16, IDContinue as u16]
                .into_iter()
                .zip([is_id_start, is_id_continue] as [fn(char) -> bool; 2]);
        for (property, check) in checks {
            let set = PROPERTY_MAP.code_points(&[property]);
            let edges = set
                .intervals()
                .iter()
                .flat_map(|iv| [iv.first - 1, iv.first, iv.last, iv.last + 1]);
            for cp in (0..0x80).chain(edges).chain([CODE_POINT_MAX]) {
                assert_eq!(
                    PROPERTY_MAP.contains(property, cp),
                    set.contains(cp),
                    "U+{cp:04X}"
                );
                if let Some(c) = char::from_u32(cp) {
                    assert_eq!(check(c), set.contains(cp), "U+{cp:04X}");
                }
            }
        }
    }
}
