use crate::{CodePoint, GenUnicode, UCD_PATH, hex, merge_sorted_ranges};
use codegen::{Block, Enum, Function};
use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write;
use std::fs::File;
use std::io::{self, BufRead};
use std::str::FromStr;
use ucd_parse::{Codepoint, CodepointRange};

const UCD_PATH_EMOJI_SEQUENCES: &str = "/emoji-sequences.txt";
const UCD_PATH_EMOJI_ZWJ_SEQUENCES: &str = "/emoji-zwj-sequences.txt";

/// The properties whose union is RGI_Emoji, in sorted order.
const RGI_EMOJI_PARTS: [&str; 6] = [
    "Basic_Emoji",
    "Emoji_Keycap_Sequence",
    "RGI_Emoji_Flag_Sequence",
    "RGI_Emoji_Modifier_Sequence",
    "RGI_Emoji_Tag_Sequence",
    "RGI_Emoji_ZWJ_Sequence",
];

/// A set of strings, each a list of code points.
type Strings = BTreeSet<Vec<CodePoint>>;

/// The code points allowed at one position of a sequence, sorted.
type Alternatives = Vec<CodePoint>;

/// A list of alternatives. Choosing one code point from each, in order, gives a string.
/// See sequences.rs for how these are stored.
type Sequence = Vec<Alternatives>;

/// Combine strings into patterns that allow a set of code points at each position.
///
/// Start with one pattern per string and work from right to left. At each
/// position, merge patterns only if they have the same prefix to the left
/// and the same already-compressed suffix to the right. Combine the code
/// points at the current position into one set for the next pass.
///
/// For example, given `ax`, `ay`, and `bx`, the first pass merges `ax` and `ay`
/// into `a[xy]`. The next pass keeps `a[xy]` and `bx` separate because their
/// second positions differ. Merging them into `[ab][xy]` would also produce `by`.
/// If `by` is in the input too, the first pass gives `a[xy]` and `b[xy]`, so the
/// second pass can merge them into `[ab][xy]`.
fn to_sequences(strings: &Strings) -> BTreeSet<Sequence> {
    // We're going to construct `sequences` as a naive set and merge as we go, right to left.
    // For example, abc starts as [a][b][c].
    let mut sequences: BTreeSet<Sequence> = strings
        .iter()
        .map(|string| string.iter().map(|&cp| vec![cp]).collect())
        .collect();

    // abc, abd, aec, aed become ab[cd] and ae[cd] after the first pass.
    let longest = strings.iter().map(Vec::len).max().unwrap_or(0);
    for position in (0..longest).rev() {
        // 1. Only sequences with a code point in this column participate.
        // Carry the rest over to the next pass unchanged.
        let (longer, shorter) = sequences.into_iter().partition(|s| s.len() > position);
        sequences = shorter;

        // 2. Group sequences that agree everywhere except this column.
        // The key is everything we keep. The value collects the alternatives
        // for the column we removed.
        //
        //     sequence    key      removed
        //     ab[cd]      a[cd]    b
        //     ae[cd]      a[cd]    e
        //
        // Both keys have the same prefix a and the same compressed suffix [cd].
        // A sequence like ab[c] would have a different key and stay separate.
        let mut merged: BTreeMap<Sequence, Alternatives> = BTreeMap::new();
        for mut sequence in longer {
            let set = sequence.remove(position);

            // We haven't visited this column yet, so each set holds one
            // code point. For a fixed key, BTreeSet yields these in sorted
            // order without duplicates, so we can simply append them.
            merged.entry(sequence).or_default().extend(set);
        }

        // 3. Put the combined set back into the gap in each key.
        // Inserting [be] at position 1 in a[cd] gives a[be][cd].
        // On the next pass, the entire suffix [be][cd] must match.
        for (mut sequence, set) in merged {
            sequence.insert(position, set);
            sequences.insert(sequence);
        }
    }
    sequences
}

/// Return every string a sequence describes: all the ways to choose one code
/// point from each set, in order. This reverses `to_sequences`.
/// For example, `[ab][x][12]` gives `ax1`, `ax2`, `bx1`, and `bx2`.
fn expand(sequence: &Sequence) -> Vec<Vec<CodePoint>> {
    // Start with the empty string, and extend by each set in turn.
    // For [ab][x][12], the strings are a, b, then ax, bx, then ax1, ax2, bx1, bx2.
    let mut strings = vec![vec![]];
    for set in sequence {
        let mut extended = Vec::new();
        for prefix in &strings {
            for &cp in set {
                let mut string = prefix.clone();
                string.push(cp);
                extended.push(string);
            }
        }
        strings = extended;
    }
    strings
}

/// What ends with a range. Printed by name into the table, as `Ends` in sequences.rs.
#[derive(Clone, Copy, Debug)]
enum Ends {
    Nothing,
    Set,
    Sequence,
}

/// Return the first and last code points of each range in a sequence, and what ends with it.
fn sequence_ranges(sequence: &Sequence) -> Vec<(CodePoint, CodePoint, Ends)> {
    let mut result = Vec::new();
    for set in sequence {
        let mut ranges = set.iter().map(|&cp| (cp, cp)).collect();
        merge_sorted_ranges(&mut ranges);
        result.extend(
            ranges
                .iter()
                .map(|&(first, last)| (first, last, Ends::Nothing)),
        );
        result.last_mut().unwrap().2 = Ends::Set;
    }
    result.last_mut().unwrap().2 = Ends::Sequence;
    result
}

fn parse_file(path: &str, properties: &mut HashMap<String, Vec<Vec<Codepoint>>>) {
    let file = File::open(path).unwrap();
    for line in io::BufReader::new(file).lines() {
        let line = line.unwrap();
        if line.starts_with('#') || line.is_empty() {
            continue;
        }
        let mut fields = line.split(';');
        let codepoints = fields.next().unwrap().trim();
        let property = fields.next().unwrap().trim().to_string();

        let property_codepoints = match properties.entry(property) {
            Entry::Occupied(o) => o.into_mut(),
            Entry::Vacant(v) => v.insert(Vec::new()),
        };

        if codepoints.contains("..") {
            for cp in CodepointRange::from_str(codepoints).unwrap() {
                property_codepoints.push(vec![cp]);
            }
        } else if codepoints.contains(' ') {
            property_codepoints.push(
                codepoints
                    .split_whitespace()
                    .map(|s| Codepoint::from_str(s).unwrap())
                    .collect(),
            );
        } else {
            property_codepoints.push(vec![Codepoint::from_str(codepoints).unwrap()]);
        }
    }
}

impl GenUnicode {
    pub(crate) fn generate_string_properties(&mut self) {
        let mut properties: HashMap<String, Vec<Vec<Codepoint>>> = HashMap::new();

        parse_file(
            &(UCD_PATH.to_string() + UCD_PATH_EMOJI_SEQUENCES),
            &mut properties,
        );
        parse_file(
            &(UCD_PATH.to_string() + UCD_PATH_EMOJI_ZWJ_SEQUENCES),
            &mut properties,
        );

        let mut property_sets = Vec::new();
        for (name, sets) in properties {
            property_sets.push((name.clone(), name.replace('_', ""), sets));
        }
        property_sets.sort_by(|(name_a, _, _), (name_b, _, _)| name_a.cmp(name_b));

        let mut property_enum = Enum::new("UnicodeStringProperty");
        property_enum
            .vis("pub")
            .derive("Debug")
            .derive("Clone")
            .derive("Copy");

        let mut as_ranges_fn = Function::new("string_property_sequences");
        as_ranges_fn
            .vis("pub(crate)")
            .arg("value", "&UnicodeStringProperty")
            .ret("&'static [SequenceRange]")
            .doc("Return the sequences which describe the strings of a property.")
            .line("use UnicodeStringProperty::*;");
        let mut as_ranges_fn_match_block = Block::new("match value");

        let mut property_from_str_fn = Function::new("unicode_string_property_from_str");
        property_from_str_fn
            .arg("s", "&str")
            .ret("Option<UnicodeStringProperty>")
            .vis("pub")
            .line("use UnicodeStringProperty::*;");
        let mut property_from_str_fn_match_block = Block::new("match s");

        // RGI_Emoji is the union of the other properties, so it is the whole table.
        assert!(
            property_sets
                .iter()
                .map(|(name, _, _)| name)
                .eq(&RGI_EMOJI_PARTS),
            "the emoji data must have exactly the parts of RGI_Emoji"
        );

        let mut table = String::new();
        let mut table_len = 0;
        for (name, name_enum, sets) in &property_sets {
            let strings: Strings = sets
                .iter()
                .map(|codepoints| codepoints.iter().map(|cp| cp.value()).collect())
                .collect();
            let sequences = to_sequences(&strings);
            let expanded: Strings = sequences.iter().flat_map(expand).collect();
            assert!(
                expanded == strings,
                "{name}: the sequences must describe exactly the property's strings"
            );

            let start = table_len;
            writeln!(table, "// {name}").unwrap();
            for (first, last, ends) in sequences.iter().flat_map(sequence_ranges) {
                let (first, last) = (hex(first), hex(last));
                writeln!(
                    table,
                    "SequenceRange::new({first}, {last}, Ends::{ends:?}),"
                )
                .unwrap();
                table_len += 1;
            }

            property_enum.new_variant(name_enum);
            as_ranges_fn_match_block.line(format!(
                "{name_enum} => &EMOJI_SEQUENCES[{start}..{table_len}],"
            ));
            property_from_str_fn_match_block.line(format!("\"{}\" => Some({}),", name, name_enum));
        }

        self.scope.raw(format!(
            "static EMOJI_SEQUENCES: [SequenceRange; {table_len}] = [\n{table}];"
        ));

        property_enum.new_variant("RGIEmoji");
        as_ranges_fn_match_block.line("RGIEmoji => &EMOJI_SEQUENCES,");
        property_from_str_fn_match_block.line("\"RGI_Emoji\" => Some(RGIEmoji),");

        as_ranges_fn.push_block(as_ranges_fn_match_block);
        property_from_str_fn_match_block.line("_ => None,");
        property_from_str_fn.push_block(property_from_str_fn_match_block);

        self.scope.push_enum(property_enum);
        self.scope.push_fn(as_ranges_fn);
        self.scope.push_fn(property_from_str_fn);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn code_points(s: &str) -> Vec<CodePoint> {
        s.chars().map(CodePoint::from).collect()
    }

    // Each string in an expected pattern lists the choices at one position.
    // For example, &["ab", "xy"] represents [ab][xy].
    #[track_caller]
    fn check_sequences(input: &[&str], expected: &[&[&str]]) {
        let strings: Strings = input.iter().map(|s| code_points(s)).collect();
        let sequences = to_sequences(&strings);
        let patterns: BTreeSet<Sequence> = expected
            .iter()
            .map(|pattern| pattern.iter().map(|s| code_points(s)).collect())
            .collect();
        assert_eq!(sequences, patterns);
        assert_eq!(
            sequences.iter().flat_map(expand).collect::<Strings>(),
            strings
        );
    }

    #[test]
    fn test_to_sequences() {
        check_sequences(
            &["abc", "abd", "aec", "aed", "xbc", "xbd", "xec", "xed"],
            &[&["ax", "be", "cd"]],
        );
        check_sequences(&["ax", "ay", "bx"], &[&["a", "xy"], &["b", "x"]]);
        check_sequences(
            &["abc", "aec", "xbc"],
            &[&["a", "be", "c"], &["x", "b", "c"]],
        );
        check_sequences(&["", "a", "b", "ax", "bx"], &[&[], &["ab"], &["ab", "x"]]);
        check_sequences(&[], &[]);
    }
}
