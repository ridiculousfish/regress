//! Store sorted Unicode property names back to back. Each name needs
//! just its end offset and its enum value.

use core::cmp::Ordering;

pub(crate) struct PackedNames<T, const N: usize, const BYTES: usize> {
    names: [u8; BYTES],
    ends: [u16; N],
    values: [T; N],
}

impl<T: Copy, const N: usize, const BYTES: usize> PackedNames<T, N, BYTES> {
    /// The generator supplies a nonempty table sorted by name, without duplicates.
    pub(crate) const fn new(table: [(&str, T); N]) -> Self {
        assert!(BYTES <= u16::MAX as usize);
        let mut names = [0; BYTES];
        let mut ends = [0; N];
        let mut values = [table[0].1; N];
        let mut remaining = names.as_mut_slice();
        let mut i = 0;
        while i < N {
            let (name, value) = table[i];
            let (dest, rest) = remaining.split_at_mut(name.len());
            dest.copy_from_slice(name.as_bytes());
            remaining = rest;
            ends[i] = (BYTES - remaining.len()) as u16;
            values[i] = value;
            i += 1;
        }
        assert!(remaining.is_empty());
        Self {
            names,
            ends,
            values,
        }
    }

    pub(crate) fn lookup(&self, s: &str) -> Option<T> {
        let i = find_name(s.as_bytes(), &self.names, &self.ends)?;
        self.values.get(i).copied()
    }
}

// Share the search across all table sizes and enum types.
#[inline(never)]
fn find_name(key: &[u8], names: &[u8], ends: &[u16]) -> Option<usize> {
    let mut lo = 0;
    let mut hi = ends.len();
    while lo < hi {
        let mid = (lo + hi) / 2;
        let start = if mid == 0 { 0 } else { ends[mid - 1] as usize };
        let end = ends[mid] as usize;
        match names.get(start..end)?.cmp(key) {
            Ordering::Less => lo = mid + 1,
            Ordering::Greater => hi = mid,
            Ordering::Equal => return Some(mid),
        }
    }
    None
}

#[test]
fn lookup_requires_an_exact_match() {
    const TABLE: PackedNames<u8, 3, 18> =
        PackedNames::new([("Arab", 1), ("Arabic", 1), ("Armenian", 2)]);
    assert_eq!(TABLE.lookup("Arab"), Some(1));
    assert_eq!(TABLE.lookup("Arabic"), Some(1));
    assert_eq!(TABLE.lookup("Armenian"), Some(2));
    for s in ["", "Ara", "Arabi", "ArabArabic", "Armenian_", "arab"] {
        assert_eq!(TABLE.lookup(s), None);
    }
}
