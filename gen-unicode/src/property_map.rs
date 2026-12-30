//! Generate the classes and runs of the property and script maps. See
//! src/property_map.rs for the format.

use crate::GenUnicode;
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// A property's const name and its sorted, disjoint, non-abutting intervals.
pub(crate) type Property = (String, Vec<(u32, u32)>);

const CODE_POINT_COUNT: u32 = 0x110000;

struct PropertyMap {
    /// The length and class of each run.
    runs: Vec<(u32, u32)>,
    /// The sorted properties of each class, as indexes.
    classes: Vec<Vec<u32>>,
}

impl PropertyMap {
    fn new(properties: &[Property]) -> Self {
        // The properties which start or stop at each code point.
        let mut toggles: BTreeMap<u32, Vec<usize>> = BTreeMap::new();
        toggles.insert(0, Vec::new());
        for (index, (name, intervals)) in properties.iter().enumerate() {
            check_intervals(name, intervals);
            for &(first, last) in intervals {
                toggles.entry(first).or_default().push(index);
                toggles.entry(last + 1).or_default().push(index);
            }
        }
        toggles.entry(CODE_POINT_COUNT).or_default();

        // Number the distinct property sets by first appearance.
        let mut run_ids = Vec::new();
        let mut ids: HashMap<BTreeSet<usize>, usize> = HashMap::new();
        let mut sets: Vec<(BTreeSet<usize>, usize)> = Vec::new();
        let mut current = BTreeSet::new();
        let ends = toggles.keys().skip(1);
        for ((&start, changed), &end) in toggles.iter().zip(ends) {
            for &index in changed {
                if !current.remove(&index) {
                    current.insert(index);
                }
            }
            let id = *ids.entry(current.clone()).or_insert_with(|| {
                sets.push((current.clone(), 0));
                sets.len() - 1
            });
            sets[id].1 += 1;
            run_ids.push((end - start, id));
        }

        // Common classes get small numbers. The sort is stable, so ties keep
        // their order of first appearance.
        let mut order: Vec<usize> = (0..sets.len()).collect();
        order.sort_by_key(|&id| std::cmp::Reverse(sets[id].1));
        let mut class_of_id = vec![0; sets.len()];
        let mut classes = Vec::new();
        for (class, &id) in (0..).zip(&order) {
            class_of_id[id] = class;
            classes.push(sets[id].0.iter().map(|&index| index as u32).collect());
        }

        let runs = run_ids
            .into_iter()
            .map(|(length, id)| (length, class_of_id[id]))
            .collect();
        Self { runs, classes }
    }

    fn pack_classes(&self) -> Vec<u8> {
        let mut numbers = Vec::new();
        for properties in &self.classes {
            numbers.push(properties.len() as u32);
            numbers.extend(properties);
        }
        pack_numbers(&numbers)
    }

    fn pack_runs(&self) -> Vec<u8> {
        let mut numbers = Vec::new();
        for &(length, class) in &self.runs {
            numbers.extend([length - 1, class]);
        }
        pack_numbers(&numbers)
    }
}

fn check_intervals(name: &str, intervals: &[(u32, u32)]) {
    for &(first, last) in intervals {
        assert!(
            first <= last && last < CODE_POINT_COUNT,
            "{name}: invalid interval {first:#X}..={last:#X}"
        );
    }
    // CodePointSet requires a gap between consecutive intervals.
    assert!(
        intervals.windows(2).all(|w| w[0].1 + 1 < w[1].0),
        "{name}: intervals must be sorted, disjoint and non-abutting"
    );
}

fn pack_numbers(numbers: &[u32]) -> Vec<u8> {
    let mut digits = Vec::new();
    for &number in numbers {
        write_number(number, &mut digits);
    }
    // Fill the last byte by extending the last number with a 0 digit.
    if digits.len() % 2 == 1 {
        *digits.last_mut().unwrap() |= 8;
        digits.push(0);
    }
    digits
        .chunks(2)
        .map(|pair| pair[0] | pair[1] << 4)
        .collect()
}

/// Write 3 bits per digit, lowest first. The high bit means more digits follow.
fn write_number(mut value: u32, digits: &mut Vec<u8>) {
    while value >= 8 {
        digits.push((value & 7) as u8 | 8);
        value >>= 3;
    }
    digits.push(value as u8);
}

impl GenUnicode {
    /// Write one map to `{prefix}_classes.bin` and `{prefix}_runs.bin` in src,
    /// and emit it as the static `name`.
    /// The number of a property is its index in `properties`.
    pub(crate) fn write_property_map(&mut self, name: &str, prefix: &str, properties: &[Property]) {
        assert!(properties.len() <= u16::MAX as usize, "too many properties");
        let map = PropertyMap::new(properties);
        let (classes, runs) = (map.pack_classes(), map.pack_runs());

        // The fixed sizes check the files at compile time.
        self.scope.raw(format!(
            "pub(crate) static {name}: PropertyMap = PropertyMap {{
                classes: include_bytes!(\"{prefix}_classes.bin\") as &[u8; {}],
                runs: include_bytes!(\"{prefix}_runs.bin\") as &[u8; {}],
            }};",
            classes.len(),
            runs.len()
        ));

        // Generate a test comparing the FNV-1a hash of the files to the hash of
        // the bytes written here. This catches a stale file of the same size.
        const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
        const PRIME: u64 = 0x100_0000_01b3;
        let checksum = classes
            .iter()
            .chain(&runs)
            .fold(OFFSET_BASIS, |hash, &byte| {
                (hash ^ u64::from(byte)).wrapping_mul(PRIME)
            });
        self.scope
            .new_fn(format!("{}_matches_tables", name.to_lowercase()))
            .attr("test")
            .doc(format!(
                "Check that {prefix}_classes.bin and {prefix}_runs.bin come from the same run of\n\
                gen-unicode as this file, by comparing their FNV-1a hash to the one computed\n\
                when they were generated. The array lengths above catch a change in size at\n\
                compile time, and this catches a change in contents. If this fails, rerun\n\
                gen-unicode and commit all of its output together."
            ))
            .line(format!("let mut hash = {OFFSET_BASIS:#x}u64;"))
            .line(format!("for &byte in {name}.classes.iter().chain({name}.runs) {{"))
            .line(format!(
                "    hash = (hash ^ u64::from(byte)).wrapping_mul({PRIME:#x});"
            ))
            .line("}")
            .line(format!(
                "assert_eq!(hash, {checksum:#x}, \"{prefix}_*.bin and unicodetables.rs are out of sync\");"
            ));

        for (part, bytes) in [("classes", classes), ("runs", runs)] {
            std::fs::write(format!("../src/{prefix}_{part}.bin"), bytes)
                .expect("Failed to write property map");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(properties: &[&[(u32, u32)]]) -> PropertyMap {
        let properties: Vec<Property> = properties
            .iter()
            .map(|intervals| ("test".to_string(), intervals.to_vec()))
            .collect();
        PropertyMap::new(&properties)
    }

    #[test]
    fn packs_the_documented_example() {
        let map = map(&[&[(0x41, 0x5A)], &[(0x41, 0x5A), (0x61, 0x7A)]]);
        assert_eq!(map.runs, [(65, 0), (26, 1), (6, 0), (26, 2), (0x10FF85, 0)]);
        assert_eq!(map.classes, [vec![], vec![0, 1], vec![1]]);
        assert_eq!(map.pack_classes(), b"\x20\x10\x11");
        assert_eq!(map.pack_runs(), b"\x88\x01\x39\x51\x90\x23\x8C\xFE\x9F\x04");
    }

    #[test]
    fn maps_cover_every_code_point() {
        assert_eq!(map(&[&[]]).runs, [(0x110000, 0)]);
        assert_eq!(map(&[&[(0, 0x10FFFF)]]).runs, [(0x110000, 0)]);
        assert_eq!(
            map(&[&[(0, 0)], &[(0x10FFFF, 0x10FFFF)]]).runs,
            [(1, 0), (0x10FFFE, 1), (1, 2)]
        );
    }

    #[test]
    fn numbers_common_classes_first() {
        let map = map(&[&[(0, 0)], &[(1, 1), (3, 3), (5, 5)]]);
        assert_eq!(map.classes, [vec![1], vec![], vec![0]]);
    }

    #[test]
    fn packs_classes() {
        // One class with properties 0, 1 and 4.
        let mut map = map(&[&[]]);
        map.classes = vec![vec![0, 1, 4]];
        // The count of properties, then the properties.
        assert_eq!(map.pack_classes(), b"\x03\x41");
    }

    #[test]
    fn pads_the_last_number() {
        assert_eq!(pack_numbers(&[1, 2]), b"\x21");
        assert_eq!(pack_numbers(&[1, 2, 3]), b"\x21\x0B");
    }

    #[test]
    fn writes_numbers() {
        let cases: [(u32, &[u8]); 6] = [
            (0, &[0]),
            (7, &[7]),
            (8, &[8, 1]),
            (63, &[15, 7]),
            (64, &[8, 8, 1]),
            (0x10FFFF, &[15, 15, 15, 15, 15, 9, 4]),
        ];
        for (value, expected) in cases {
            let mut digits = Vec::new();
            write_number(value, &mut digits);
            assert_eq!(digits, expected, "{value}");
        }
    }

    #[test]
    #[should_panic(expected = "sorted")]
    fn rejects_unsorted_intervals() {
        map(&[&[(0x61, 0x7A), (0x41, 0x5A)]]);
    }

    #[test]
    #[should_panic(expected = "non-abutting")]
    fn rejects_abutting_intervals() {
        map(&[&[(0, 1), (2, 3)]]);
    }

    #[test]
    #[should_panic(expected = "invalid interval")]
    fn rejects_out_of_range_intervals() {
        map(&[&[(0, 0x110000)]]);
    }
}
