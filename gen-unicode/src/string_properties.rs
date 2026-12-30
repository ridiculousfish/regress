use crate::{CodePoint, GenUnicode, UCD_PATH, hex, merge_sorted_ranges};
use codegen::{Block, Function};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::fs;
use std::str::FromStr;
use ucd_parse::{Codepoint, CodepointRange};

const UCD_EMOJI_FILES: [&str; 2] = ["emoji-sequences.txt", "emoji-zwj-sequences.txt"];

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
fn expand(sequence: &Sequence) -> Strings {
    // Start with the empty string, and extend by each set in turn.
    // For [ab][x][12], the strings are a, b, then ax, bx, then ax1, ax2, bx1, bx2.
    let mut strings = Strings::from([vec![]]);
    for set in sequence {
        let mut extended = Strings::new();
        for prefix in &strings {
            for &cp in set {
                let mut string = prefix.clone();
                string.push(cp);
                extended.insert(string);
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

/// Return the strings of each property in the emoji data files.
fn parse_properties() -> BTreeMap<String, Strings> {
    let mut properties: BTreeMap<String, Strings> = BTreeMap::new();
    for file in UCD_EMOJI_FILES {
        let contents = fs::read_to_string(format!("{UCD_PATH}/{file}")).unwrap();
        for line in contents.lines() {
            if line.starts_with('#') || line.is_empty() {
                continue;
            }
            // Either a range of single code points, or a string of them.
            let mut fields = line.split(';').map(str::trim);
            let codepoints = fields.next().unwrap();
            let property = fields.next().unwrap();
            let strings = properties.entry(property.to_string()).or_default();
            if codepoints.contains("..") {
                let range = CodepointRange::from_str(codepoints).unwrap();
                strings.extend(range.into_iter().map(|cp| vec![cp.value()]));
            } else {
                let string = codepoints.split_whitespace();
                strings.insert(
                    string
                        .map(|s| Codepoint::from_str(s).unwrap().value())
                        .collect(),
                );
            }
        }
    }
    properties
}

impl GenUnicode {
    pub(crate) fn generate_string_properties(&mut self) {
        let properties = parse_properties();
        assert!(
            properties.keys().eq(&RGI_EMOJI_PARTS),
            "the emoji data must have exactly the parts of RGI_Emoji"
        );

        let mut table = String::new();
        let mut table_len = 0;
        let mut match_block = Block::new("Some(match name");
        for (name, strings) in &properties {
            let sequences = to_sequences(strings);
            assert!(
                sequences.iter().flat_map(expand).collect::<Strings>() == *strings,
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
            match_block.line(format!(
                "\"{name}\" => &EMOJI_SEQUENCES[{start}..{table_len}],"
            ));
        }
        // RGI_Emoji is the union of the other properties, so it is the whole table.
        match_block.line("\"RGI_Emoji\" => &EMOJI_SEQUENCES,");
        match_block.line("_ => return None,");
        match_block.after(")");

        self.scope.raw(format!(
            "static EMOJI_SEQUENCES: [SequenceRange; {table_len}] = [\n{table}];"
        ));

        let mut sequences_fn = Function::new("string_property_sequences");
        sequences_fn
            .vis("pub(crate)")
            .arg("name", "&str")
            .ret("Option<&'static [SequenceRange]>")
            .doc("Return the sequences which describe the strings of the named property.")
            .push_block(match_block);
        self.scope.push_fn(sequences_fn);
    }

    pub(crate) fn generate_string_properties_tests(&mut self) {
        for (name, strings) in parse_properties() {
            let test_name = format!("unicode_property_of_strings_{}", name.to_lowercase());
            self.scope_tests
                .new_fn(&test_name)
                .attr("test")
                .line(format!("test_with_configs({test_name}_tc)"));

            let literals: Vec<String> = strings
                .iter()
                .map(|string| {
                    let escapes: String =
                        string.iter().map(|cp| format!("\\u{{{cp:X}}}")).collect();
                    format!("\"{escapes}\"")
                })
                .collect();
            let f = self.scope_tests.new_fn(format!("{test_name}_tc"));
            f.arg("tc", "TestConfig");
            f.line(format!(
                "static STRINGS: [&str; {}] = [{}];",
                literals.len(),
                literals.join(", ")
            ));
            f.line(format!(
                "let regex = tc.compilef(r\"^\\p{{{name}}}$\", \"v\");"
            ));
            let mut string_loop = Block::new("for string in STRINGS");
            string_loop.line("regex.test_succeeds(string);");
            f.push_block(string_loop);
            // RGI_Emoji is the union of the properties, so a few strings of each suffice.
            f.line("let rgi_emoji = tc.compilef(r\"^\\p{RGI_Emoji}$\", \"v\");");
            f.line("rgi_emoji.test_succeeds(STRINGS[0]);");
            f.line("rgi_emoji.test_succeeds(STRINGS[STRINGS.len() - 1]);");
        }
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
