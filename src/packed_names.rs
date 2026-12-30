//! Compact lookup tables from Unicode property names to enum values.
//!
//! These exist to shrink the binary. A `match` over the names compiles to a
//! large amount of comparison code; packing them as data saves about 13 KiB.

/// The generator sorts the pairs by byte length, then alphabetically.
/// `counts[len]` gives the number of names of each length. Keep the pairs
/// together in the source, then split them into parallel arrays here.
macro_rules! lookup_name {
    ($key:expr, $counts:expr, $(($name:literal, $value:expr)),+ $(,)?) => {{
        const NAMES: &str = concat!($($name),+);
        let values = &[$($value),+];
        $crate::packed_names::find_name($key, NAMES, $counts)
            .and_then(|i| values.get(i).copied())
    }};
}
pub(crate) use lookup_name;

/// Return the position of `key` in a list of names, or None if it is absent.
///
/// `names` is the whole list joined into one string, shortest names first.
/// `counts[n]` is how many of the names are `n` bytes long, which is enough to
/// tell where each name starts. For example, the list `Yi`, `Arab`, `Armn`,
/// `Arabic` is passed as:
///
/// ```text
/// names:  "YiArabArmnArabic"
/// counts: [0, 0, 1, 0, 2, 0, 1]
/// ```
///
/// Here `Armn` is at position 2. The caller uses the position to look up the
/// name's enum value.
///
/// Defeat inlining to avoid binary size blowup.
#[inline(never)]
pub(crate) fn find_name(key: &str, names: &str, counts: &[u8]) -> Option<usize> {
    let mut rest = names.as_bytes();
    let mut position = 0;
    for (len, &count) in counts.iter().enumerate() {
        for _ in 0..count {
            let (name, tail) = rest.split_at(len);
            if name == key.as_bytes() {
                return Some(position);
            }
            rest = tail;
            position += 1;
        }
    }
    None
}

#[test]
fn lookup_requires_an_exact_match() {
    use crate::unicodetables::{
        UnicodePropertyValueScript::{Arabic, Armenian},
        unicode_property_value_script_from_str as lookup,
    };

    assert!(matches!(lookup("Arab"), Some(Arabic)));
    assert!(matches!(lookup("Arabic"), Some(Arabic)));
    assert!(matches!(lookup("Armenian"), Some(Armenian)));
    assert!(matches!(lookup("Armn"), Some(Armenian)));
    for s in [
        "",
        "Ara",
        "Arabi",
        "ArabArabic",
        "Armenian_",
        "arab",
        "Arma",
    ] {
        assert!(lookup(s).is_none(), "{s:?}");
    }
    assert!(lookup(&"a".repeat(100)).is_none());
}
