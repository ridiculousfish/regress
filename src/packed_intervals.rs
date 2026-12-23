//! Compact storage for sorted lists of code point intervals, like the Unicode
//! property tables.
//!
//! Each interval is stored as two numbers:
//!
//! - the gap: how many code points lie between the previous interval and this one
//! - the length of the interval, minus 1
//!
//! For example, these are the first intervals of `ID_Start`:
//!
//! ```text
//! interval     gap  length - 1  bytes
//! 0041-005A     65          25  41 19
//! 0061-007A      6          25  06 19
//! 00AA          47           0  2F 00
//! ```
//!
//! Numbers are in ULEB128, the variable-length encoding used by DWARF and
//! WebAssembly: 7 bits per byte, lowest bits first, with the high bit set on
//! every byte except the last. Most gaps and lengths fit in one byte.

use crate::codepointset::{CodePoint, Interval};

/// A sorted list of disjoint intervals, constructed by the `packed_intervals!` macro.
#[derive(Copy, Clone)]
pub(crate) struct PackedIntervals(pub(crate) &'static [u8]);

impl PackedIntervals {
    /// Unpack the intervals, in order.
    pub(crate) fn iter(self) -> impl Iterator<Item = Interval> {
        let mut bytes = self.0.iter().copied();
        // The first code point after the previous interval.
        let mut next = 0;
        core::iter::from_fn(move || {
            let first = next + read_uleb128(&mut bytes)?;
            let last = first + read_uleb128(&mut bytes)?;
            next = last + 1;
            Some(Interval::new(first, last))
        })
    }

    /// Return whether any interval contains `cp`, by scanning from the start.
    pub(crate) fn contains(self, cp: CodePoint) -> bool {
        self.iter()
            .take_while(|iv| iv.first <= cp)
            .any(|iv| iv.contains(cp))
    }
}

/// Construct a `PackedIntervals` at compile time, from `(first, last)` pairs.
macro_rules! packed_intervals {
    ($($interval:expr),*) => {{
        use $crate::packed_intervals::{PackedIntervals, pack, packed_len};
        const INTERVALS: &[(u32, u32)] = &[$($interval),*];
        const BYTES: [u8; packed_len(INTERVALS)] = pack(INTERVALS);
        PackedIntervals(&BYTES)
    }};
}
pub(crate) use packed_intervals;

/// Return the number of bytes that `pack` needs.
pub(crate) const fn packed_len(intervals: &[(CodePoint, CodePoint)]) -> usize {
    let mut len = 0;
    let mut i = 0;
    while i < intervals.len() {
        let (gap, extra) = gap_and_extra(intervals, i);
        len += uleb128_len(gap) + uleb128_len(extra);
        i += 1;
    }
    len
}

/// Pack intervals into an array, whose size is given by `packed_len`.
pub(crate) const fn pack<const N: usize>(intervals: &[(CodePoint, CodePoint)]) -> [u8; N] {
    let mut bytes = [0; N];
    let mut at = 0;
    let mut i = 0;
    while i < intervals.len() {
        let (gap, extra) = gap_and_extra(intervals, i);
        at = write_uleb128(gap, &mut bytes, at);
        at = write_uleb128(extra, &mut bytes, at);
        i += 1;
    }
    assert!(at == N, "size must come from packed_len");
    bytes
}

/// Return the two numbers stored for an interval: its gap, and its length minus 1.
const fn gap_and_extra(intervals: &[(CodePoint, CodePoint)], i: usize) -> (u32, u32) {
    let (first, last) = intervals[i];
    // The first code point after the previous interval.
    let next = if i == 0 { 0 } else { intervals[i - 1].1 + 1 };
    assert!(
        next <= first && first <= last,
        "intervals must be sorted and disjoint"
    );
    (first - next, last - first)
}

/// Return the number of bytes a number takes in ULEB128.
const fn uleb128_len(mut value: u32) -> usize {
    let mut len = 1;
    while value >= 0x80 {
        value >>= 7;
        len += 1;
    }
    len
}

/// Write a number at `bytes[at..]`. Return the index just past it.
const fn write_uleb128(mut value: u32, bytes: &mut [u8], mut at: usize) -> usize {
    while value >= 0x80 {
        bytes[at] = value as u8 | 0x80;
        value >>= 7;
        at += 1;
    }
    bytes[at] = value as u8;
    at + 1
}

/// Read the next number, or return None at the end of the bytes.
fn read_uleb128(bytes: &mut impl Iterator<Item = u8>) -> Option<u32> {
    let mut value = 0;
    let mut shift = 0;
    loop {
        let byte = bytes.next()?;
        value |= u32::from(byte & 0x7F) << shift;
        if byte < 0x80 {
            return Some(value);
        }
        shift += 7;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codepointset::{CODE_POINT_MAX, CodePointSet};
    use crate::unicodetables::{id_continue_ranges, id_start_ranges};
    #[cfg(not(feature = "std"))]
    use alloc::vec::Vec;

    fn unpack(packed: PackedIntervals) -> Vec<(CodePoint, CodePoint)> {
        packed.iter().map(|iv| (iv.first, iv.last)).collect()
    }

    #[test]
    fn packs_the_documented_example() {
        let packed = packed_intervals![(0x41, 0x5A), (0x61, 0x7A), (0xAA, 0xAA)];
        assert_eq!(packed.0, [0x41, 0x19, 0x06, 0x19, 0x2F, 0x00]);
        assert_eq!(unpack(packed), [(0x41, 0x5A), (0x61, 0x7A), (0xAA, 0xAA)]);
    }

    #[test]
    fn uleb128_round_trips() {
        let cases: [(u32, &[u8]); 8] = [
            (0, &[0x00]),
            (0x7F, &[0x7F]),
            (0x80, &[0x80, 0x01]),
            (300, &[0xAC, 0x02]),
            (0x3FFF, &[0xFF, 0x7F]),
            (0x4000, &[0x80, 0x80, 0x01]),
            (CODE_POINT_MAX, &[0xFF, 0xFF, 0x43]),
            (0x1F_FFFF, &[0xFF, 0xFF, 0x7F]),
        ];
        for (value, expected) in cases {
            let mut bytes = [0; 3];
            let len = write_uleb128(value, &mut bytes, 0);
            assert_eq!(&bytes[..len], expected);
            assert_eq!(uleb128_len(value), len);
            let mut iter = expected.iter().copied();
            assert_eq!(read_uleb128(&mut iter), Some(value));
            assert_eq!(read_uleb128(&mut iter), None);
        }
    }

    #[test]
    fn round_trips_extremes() {
        assert_eq!(unpack(packed_intervals![]), []);
        assert_eq!(unpack(packed_intervals![(0, 0)]), [(0, 0)]);
        assert_eq!(
            unpack(packed_intervals![(0, 0x10FFFF)]),
            [(0, CODE_POINT_MAX)]
        );
        assert_eq!(
            unpack(packed_intervals![(0x10FFFF, 0x10FFFF)]),
            [(CODE_POINT_MAX, CODE_POINT_MAX)]
        );
        assert_eq!(
            unpack(packed_intervals![
                (0, 0x7F),
                (0x100, 0x4100),
                (0x10FFFE, 0x10FFFF)
            ]),
            [(0, 0x7F), (0x100, 0x4100), (0x10FFFE, CODE_POINT_MAX)]
        );
    }

    #[test]
    fn contains_matches_code_point_set() {
        for table in [id_start_ranges(), id_continue_ranges()] {
            let set = CodePointSet::from_sorted_disjoint_intervals(table.iter().collect());
            for iv in table.iter() {
                for cp in [iv.first - 1, iv.first, iv.last, iv.last + 1] {
                    assert_eq!(table.contains(cp), set.contains(cp), "U+{cp:04X}");
                }
            }
            assert!(!table.contains(0));
            assert!(!table.contains(CODE_POINT_MAX));
        }
    }

    #[test]
    #[should_panic(expected = "sorted and disjoint")]
    fn rejects_unsorted_intervals() {
        packed_len(&[(0x61, 0x7A), (0x41, 0x5A)]);
    }
}
