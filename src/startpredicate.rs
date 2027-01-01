//! Support for quickly finding potential match locations.
use crate::bytesearch::ByteBitmap;
use crate::insn::StartPredicate;
use crate::ir;
use crate::ir::Node;
use crate::util::{add_utf8_first_bytes_to_bitmap, utf8_first_byte};
#[cfg(not(feature = "std"))]
use alloc::boxed::Box;
use memchr::memmem;

/// Check if a node is anchored to the start of the line/string.
/// Returns true if the node begins with a StartOfLine anchor.
fn is_start_anchored(n: &Node) -> bool {
    match n {
        Node::Anchor {
            anchor_type: ir::AnchorType::StartOfLine,
            multiline,
        } => !multiline,
        Node::Cat(nodes) => {
            // For concatenation, check if the first node is start-anchored
            nodes.first().is_some_and(is_start_anchored)
        }
        Node::CaptureGroup { contents, .. } => is_start_anchored(contents),
        // For alternation, both arms must be start-anchored
        Node::Alt(left, right) => is_start_anchored(left) && is_start_anchored(right),
        // Other nodes are not anchored
        _ => false,
    }
}

/// What a match can begin with, accumulated over a walk of the tree.
/// Tracks both a set of first bytes and a shared literal prefix. The prefix
/// makes a better search, and the set is the fallback once the prefix is lost.
#[derive(Default)]
struct First<'a> {
    bytes: ByteBitmap,
    /// None until the first consuming node. An empty slice means no shared prefix.
    prefix: Option<&'a [u8]>,
    /// No predicate.
    arbitrary: bool,
}

impl<'a> First<'a> {
    /// Add what this node can consume first. Return whether the node can
    /// match the empty string, so what follows may also contribute first bytes.
    /// Zero-width assertions consume nothing, so the nodes after them decide. A node that may match
    /// the empty string contributes its own first bytes and lets the nodes after it add theirs.
    fn add(&mut self, node: &'a Node) -> bool {
        match node {
            Node::ByteSequence(bytes) => {
                let Some(&b) = bytes.first() else { return true };
                self.bytes.set(b);
                self.prefix = Some(match self.prefix {
                    None => bytes,
                    Some(prev) => {
                        // Compute the length of the shared prefix.
                        let shared = prev.iter().zip(bytes).take_while(|(a, b)| a == b).count();
                        &prev[..shared]
                    }
                });
                return false;
            }
            Node::ByteSet(bytes) => {
                for &b in bytes {
                    self.bytes.set(b);
                }
            }
            Node::Char { c } => self.bytes.set(utf8_first_byte(*c)),
            Node::CharSet(chars) => {
                // Pick the first bytes out.
                for &c in chars {
                    self.bytes.set(utf8_first_byte(c));
                }
            }
            // Brackets get a bitmap: add the possible first bytes of every contained code point.
            Node::Bracket(bc) => {
                // If our bracket is inverted, construct the set of code points not contained.
                let storage;
                let cps = if bc.invert {
                    storage = bc.cps.inverted();
                    &storage
                } else {
                    &bc.cps
                };
                for iv in cps.intervals() {
                    add_utf8_first_bytes_to_bitmap(*iv, &mut self.bytes);
                }
            }
            // StringSets come from TC39 "sequence properties" and are very rare - not worth optimizing.
            // MatchAny (aka .) is too common to do a fast prefix search for.
            Node::Goal
            | Node::BackRef { .. }
            | Node::StringSet { .. }
            | Node::MatchAny
            | Node::MatchAnyExceptLineTerminator => self.arbitrary = true,

            // Assertions consume nothing.
            Node::Empty
            | Node::Anchor { .. }
            | Node::WordBoundary { .. }
            | Node::LookaroundAssertion { .. } => return true,

            // A Cat collects the first bytes of its nodes up to and including the first one that
            // must consume.
            Node::Cat(nodes) => return nodes.iter().all(|n| self.add(n)),
            // Capture groups delegate to their contents.
            Node::CaptureGroup { contents, .. } => return self.add(contents),
            Node::Loop { loopee, quant, .. } | Node::Loop1CharBody { loopee, quant } => {
                return self.add(loopee) || quant.min == 0;
            }
            // This one is interesting - we compute the disjunction of the predicates of our arms.
            // Visit every arm, even if one can match empty. Walk the
            // right-leaning chain iteratively as it can be thousands deep.
            Node::Alt(..) => {
                let mut rest = node;
                let mut nullable = false;
                while let Node::Alt(left, right) = rest {
                    nullable |= self.add(left);
                    rest = right;
                }
                return self.add(rest) || nullable;
            }
        }
        // These nodes contribute first bytes but no literal prefix.
        self.prefix = Some(&[]);
        false
    }

    /// Resolve ourselves to a concrete start predicate.
    fn resolve(self) -> StartPredicate {
        match self.prefix {
            Some(&[b]) => return StartPredicate::ByteSet1([b]),
            Some(bytes) if !bytes.is_empty() => {
                return StartPredicate::ByteSeq(Box::new(memmem::Finder::new(bytes).into_owned()));
            }
            _ => {}
        }

        // Use the same array for all three small set sizes.
        let count = self.bytes.count_bits();
        if count > 3 {
            return StartPredicate::ByteBracket(self.bytes);
        }
        let [a, b, c] = self.bytes.as_array();
        match count {
            1 => StartPredicate::ByteSet1([a]),
            2 => StartPredicate::ByteSet2([a, b]),
            3 => StartPredicate::ByteSet3([a, b, c]),
            _ => StartPredicate::Arbitrary,
        }
    }
}

/// \return the start predicate for a Regex.
pub fn predicate_for_re(re: &ir::Regex) -> StartPredicate {
    // Check if the regex is anchored to the start - if so, we can optimize
    // by avoiding string searching entirely. However, only do this when
    // multiline mode is disabled, since in multiline mode ^ can match
    // at the beginning of any line, not just the string start.
    if is_start_anchored(&re.node) && !re.flags.multiline {
        return StartPredicate::StartAnchored;
    }

    // A regex that can match the empty string can match at any position.
    let mut first = First::default();
    if first.add(&re.node) || first.arbitrary {
        StartPredicate::Arbitrary
    } else {
        first.resolve()
    }
}

#[cfg(feature = "utf16")]
pub use units::predicate_for_re as unit_predicate_for_re;

/// The start predicate in UTF-16 code units, for UTF-16 and UCS-2 input.
///
/// Every code point a match can begin with is resolved to the code unit it
/// begins with in UTF-16: itself below U+10000, its high surrogate above. That
/// holds for both inputs: UCS-2 never matches a code point above U+FFFF, and a
/// lone surrogate in UTF-16 input is its own code point.
#[cfg(feature = "utf16")]
mod units {
    use crate::bytesearch::ByteBitmap;
    use crate::codepointset::CodePointSet;
    use crate::insn::UnitStartPredicate;
    use crate::ir;
    use crate::ir::Node;
    #[cfg(not(feature = "std"))]
    use alloc::{vec, vec::Vec};

    /// Larger sets fall back to an arbitrary predicate.
    const MAX_SET_UNITS: usize = 256;

    /// The "IR" for a start predicate.
    enum Units {
        /// No predicate.
        Arbitrary,

        /// Non-empty sequence of code units.
        Sequence(Vec<u16>),

        /// Sorted, deduplicated, non-empty set of code units.
        Set(Vec<u16>),
    }

    fn set(mut units: Vec<u16>) -> Units {
        units.sort_unstable();
        units.dedup();
        if units.is_empty() || units.len() > MAX_SET_UNITS {
            Units::Arbitrary
        } else {
            Units::Set(units)
        }
    }

    /// \return the code unit a code point begins with in UTF-16.
    fn first_unit(cp: u32) -> u16 {
        if cp <= 0xFFFF {
            cp as u16
        } else {
            0xD800 | ((cp - 0x1_0000) >> 10).min(0x3FF) as u16
        }
    }

    fn push_units(cp: u32, out: &mut Vec<u16>) {
        if cp <= 0xFFFF {
            out.push(cp as u16);
        } else {
            out.push(first_unit(cp));
            out.push(0xDC00 | ((cp - 0x1_0000) & 0x3FF) as u16);
        }
    }

    /// Convert the code point set to the set of code units its code points
    /// begin with.
    fn first_units_of_set(cps: &CodePointSet) -> Units {
        let mut units = Vec::new();
        for iv in cps.intervals() {
            let ranges = [
                (iv.first, iv.last.min(0xFFFF)),   // BMP range
                (iv.first.max(0x1_0000), iv.last), // Supplementary range
            ];
            for (first, last) in ranges {
                if first <= last {
                    let (first, last) = (first_unit(first), first_unit(last));
                    if units.len() + usize::from(last - first) >= MAX_SET_UNITS {
                        return Units::Arbitrary;
                    }
                    units.extend(first..=last);
                }
            }
        }
        set(units)
    }

    /// \return the disjunction of two predicates.
    fn disjunction(x: Units, y: Units) -> Units {
        match (x, y) {
            (Units::Arbitrary, _) | (_, Units::Arbitrary) => Units::Arbitrary,
            (Units::Sequence(s1), Units::Sequence(s2)) => {
                let shared_len = s1.iter().zip(s2.iter()).take_while(|(a, b)| a == b).count();
                if shared_len > 0 {
                    Units::Sequence(s1[..shared_len].to_vec())
                } else {
                    set(vec![s1[0], s2[0]])
                }
            }
            (Units::Set(mut s1), Units::Set(s2)) => {
                s1.extend(s2);
                set(s1)
            }
            (Units::Set(mut s), Units::Sequence(q)) | (Units::Sequence(q), Units::Set(mut s)) => {
                s.push(q[0]);
                set(s)
            }
        }
    }

    /// Compute any start predicate for a node, as `First::add`
    /// does for bytes. None means the node is zero-width.
    fn compute(n: &Node) -> Option<Units> {
        let arbitrary = Some(Units::Arbitrary);
        match n {
            Node::Char { c } => {
                let mut units = Vec::new();
                push_units(*c, &mut units);
                Some(Units::Sequence(units))
            }

            Node::CharSet(chars) => Some(set(chars.iter().map(|&c| first_unit(c)).collect())),

            Node::Bracket(bc) => {
                let storage;
                let cps = if bc.invert {
                    storage = bc.cps.inverted();
                    &storage
                } else {
                    &bc.cps
                };
                Some(first_units_of_set(cps))
            }

            // Literal bytes are only formed without UTF-16 support.
            Node::ByteSequence(..)
            | Node::ByteSet(..)
            | Node::Empty
            | Node::Goal
            | Node::BackRef { .. }
            | Node::StringSet { .. }
            | Node::MatchAny
            | Node::MatchAnyExceptLineTerminator
            | Node::Anchor { .. }
            | Node::WordBoundary { .. } => arbitrary,

            Node::CaptureGroup { contents, .. } => compute(contents),

            Node::LookaroundAssertion { .. } => None,

            Node::Loop { loopee, quant, .. } | Node::Loop1CharBody { loopee, quant } => {
                if quant.min > 0 {
                    compute(loopee)
                } else {
                    arbitrary
                }
            }

            Node::Alt(left, right) => match (compute(left), compute(right)) {
                (Some(x), Some(y)) => Some(disjunction(x, y)),
                _ => arbitrary,
            },

            // Cats return the first non-None value, as for bytes. A run of chars
            // is taken whole, as it would form literal bytes without UTF-16 support.
            Node::Cat(nodes) => {
                let mut seq = Vec::new();
                for node in nodes {
                    match node {
                        Node::Char { c } => push_units(*c, &mut seq),
                        _ if !seq.is_empty() => break,
                        _ => {
                            if let Some(units) = compute(node) {
                                return Some(units);
                            }
                        }
                    }
                }
                (!seq.is_empty()).then_some(Units::Sequence(seq))
            }
        }
    }

    /// The literal runs of code units that every match of a regex contains.
    #[derive(Default)]
    struct NeededUnits {
        /// The run being collected, which the next char extends.
        run: Vec<u16>,

        /// The longest finished run.
        longest: Vec<u16>,
    }

    impl NeededUnits {
        /// End the run: other characters may follow it.
        fn finish_run(&mut self) {
            if self.run.len() > self.longest.len() {
                core::mem::swap(&mut self.run, &mut self.longest);
            }
            self.run.clear();
        }

        /// Add the units that \p n always consumes.
        fn add(&mut self, n: &Node) {
            match n {
                // A case-insensitive char with variants is a CharSet instead.
                Node::Char { c } => push_units(*c, &mut self.run),

                Node::Cat(nodes) => nodes.iter().for_each(|n| self.add(n)),

                Node::CaptureGroup { contents, .. } => self.add(contents),

                // These consume nothing, so the run goes on. What a lookaround
                // reads may lie outside of the match.
                Node::Empty
                | Node::Goal
                | Node::Anchor { .. }
                | Node::WordBoundary { .. }
                | Node::LookaroundAssertion { .. } => {}

                // The body matches once at least, next to other iterations.
                Node::Loop { loopee, quant, .. } | Node::Loop1CharBody { loopee, quant } => {
                    self.finish_run();
                    if quant.min > 0 {
                        self.add(loopee);
                        self.finish_run();
                    }
                }

                Node::ByteSequence(..)
                | Node::ByteSet(..)
                | Node::CharSet(..)
                | Node::Bracket(..)
                | Node::MatchAny
                | Node::MatchAnyExceptLineTerminator
                | Node::BackRef { .. }
                | Node::StringSet { .. }
                | Node::Alt(..) => self.finish_run(),
            }
        }
    }

    /// \return the longest run of code units found to be in every match of \p n.
    fn needed_units(n: &Node) -> Vec<u16> {
        let mut needed = NeededUnits::default();
        needed.add(n);
        needed.finish_run();
        needed.longest
    }

    /// \return the code unit start predicate for a Regex.
    pub fn predicate_for_re(re: &ir::Regex) -> UnitStartPredicate {
        match compute(&re.node).unwrap_or(Units::Arbitrary) {
            Units::Arbitrary => match needed_units(&re.node) {
                units if units.is_empty() => UnitStartPredicate::Arbitrary,
                units => UnitStartPredicate::Contains(units.into_boxed_slice()),
            },
            Units::Sequence(seq) if seq.len() == 1 => UnitStartPredicate::UnitSet1([seq[0]]),
            Units::Sequence(seq) => UnitStartPredicate::UnitSeq(seq.into_boxed_slice()),
            Units::Set(units) => match *units.as_slice() {
                [a] => UnitStartPredicate::UnitSet1([a]),
                [a, b] => UnitStartPredicate::UnitSet2([a, b]),
                [a, b, c] => UnitStartPredicate::UnitSet3([a, b, c]),
                _ if units.iter().all(|&u| u <= 0xFF) => {
                    let bytes: Vec<u8> = units.iter().map(|&u| u as u8).collect();
                    UnitStartPredicate::Latin1Bracket(ByteBitmap::new(&bytes))
                }
                _ => UnitStartPredicate::Arbitrary,
            },
        }
    }

    #[cfg(test)]
    mod tests {
        use crate::api::{Flags, Regex};
        use crate::bytesearch::ByteBitmap;
        use crate::insn::{CompiledRegex, UnitStartPredicate};
        use crate::{emit, optimizer, parse};
        #[cfg(not(feature = "std"))]
        use alloc::vec::Vec;

        fn compile(pattern: &str, flags: &str) -> Option<CompiledRegex> {
            let flags = Flags::from(flags);
            let mut ire = parse::try_parse(pattern.chars().map(u32::from), flags).ok()?;
            if !flags.no_opt {
                optimizer::optimize(&mut ire);
            }
            emit::emit(&ire).ok()
        }

        fn predicate(pattern: &str, flags: &str) -> UnitStartPredicate {
            compile(pattern, flags).unwrap().unit_start_pred
        }

        fn seq(s: &str) -> UnitStartPredicate {
            UnitStartPredicate::UnitSeq(s.encode_utf16().collect())
        }

        #[test]
        fn predicates() {
            use UnitStartPredicate::*;
            assert_eq!(predicate("abc", ""), seq("abc"));
            assert_eq!(predicate("abc", "u"), seq("abc"));
            assert_eq!(
                predicate(
                    r"(?<![\p{L}\p{N}])(?:needle)(?:'s|’s|s'|s)?(?![\p{L}\p{N}])",
                    "u"
                ),
                seq("needle")
            );
            assert_eq!(predicate(r"the\s+harbor", "u"), seq("the"));
            assert_eq!(predicate(r"a(?=b)bc+d", ""), UnitSet1([0x61]));
            assert_eq!(predicate("😀x", "u"), seq("😀x"));
            assert_eq!(predicate("😀|😃", "u"), UnitSet1([0xD83D]));
            assert_eq!(predicate("abc|abd", ""), seq("ab"));
            assert_eq!(predicate("a|b", ""), UnitSet2([0x61, 0x62]));
            assert_eq!(predicate("k", "i"), UnitSet2([0x4B, 0x6B]));
            assert_eq!(predicate("k", "iu"), UnitSet3([0x4B, 0x6B, 0x212A]));
            assert_eq!(predicate("(x)+y", ""), UnitSet1([0x78]));
            assert_eq!(
                predicate("[A-Za-z]x", ""),
                Latin1Bracket(ByteBitmap::new(
                    &(b'A'..=b'Z').chain(b'a'..=b'z').collect::<Vec<_>>()
                ))
            );
            assert_eq!(predicate("[\u{10000}-\u{10FFFF}]", "u"), Arbitrary);
            assert_eq!(predicate("[😀-😂]", "u"), UnitSet1([0xD83D]));
            assert_eq!(predicate("x*", ""), Arbitrary);
            assert_eq!(predicate("x|", ""), Arbitrary);
            assert_eq!(predicate("[^a]", ""), Arbitrary);
            assert_eq!(predicate(r"\p{L}", "u"), Arbitrary);
            assert_eq!(predicate(".", ""), Arbitrary);
            assert_eq!(predicate(r"(?=a)", ""), Arbitrary);
        }

        /// Search every start offset with and without the predicate.
        fn assert_same_matches(pattern: &str, flags: &str, texts: &[Vec<u16>]) {
            let Some(cr) = compile(pattern, flags) else {
                return;
            };
            let mut unassisted = cr.clone();
            unassisted.unit_start_pred = UnitStartPredicate::Arbitrary;
            let (assisted, unassisted) = (Regex::from(cr), Regex::from(unassisted));
            let spans = |m: crate::Match| (m.range, m.captures);

            for text in texts {
                for start in 0..=text.len() {
                    assert_eq!(
                        assisted
                            .find_from_utf16(text, start)
                            .map(spans)
                            .collect::<Vec<_>>(),
                        unassisted
                            .find_from_utf16(text, start)
                            .map(spans)
                            .collect::<Vec<_>>(),
                        "utf16 /{pattern}/{flags} from {start} over {text:x?}"
                    );
                    assert_eq!(
                        assisted
                            .find_from_ucs2(text, start)
                            .map(spans)
                            .collect::<Vec<_>>(),
                        unassisted
                            .find_from_ucs2(text, start)
                            .map(spans)
                            .collect::<Vec<_>>(),
                        "ucs2 /{pattern}/{flags} from {start} over {text:x?}"
                    );
                }
            }
        }

        #[test]
        fn needed_units() {
            use UnitStartPredicate::*;
            let contains = |s: &str| Contains(s.encode_utf16().collect());
            assert_eq!(predicate(r"\S+\.csv", ""), contains(".csv"));
            assert_eq!(predicate(r"(?:x|)(ab)(c)", ""), contains("abc"));
            assert_eq!(predicate(r"[^a]*b\bc$d", ""), contains("bcd"));
            assert_eq!(predicate(r"\p{L}a😀", "u"), contains("a😀"));
            // The optimizer unrolls the first loop, but not the second.
            assert_eq!(predicate(r".ab(?:cde)+f", ""), contains("abcde"));
            assert_eq!(predicate(r".a(?:b[^c]de){9,}f", ""), contains("de"));
            assert_eq!(predicate(r".a(?=xyz)b", ""), contains("ab"));
            assert_eq!(predicate(r"(?<=xyz).a", ""), contains("a"));
            assert_eq!(predicate(r".(?:a-1|b)", "i"), Arbitrary);
            assert_eq!(predicate(r".a-1b", "i"), contains("-1"));

            // Text that only some matches contain.
            assert_eq!(predicate(r".abc|d", ""), Arbitrary);
            assert_eq!(predicate(r".(?:abc|d)", ""), Arbitrary);
            assert_eq!(predicate(r".(?:abc)?", ""), Arbitrary);
            assert_eq!(predicate(r".(?:abc)*", ""), Arbitrary);
            assert_eq!(predicate(r".(?:abc){0}", ""), Arbitrary);
            assert_eq!(predicate(r".a(?:x)?b", ""), contains("a"));
            assert_eq!(predicate(r".a(?:x|y)b", ""), contains("a"));
            assert_eq!(predicate(r"(.)a\1b", ""), contains("a"));

            // Text around a match, or that must be absent.
            assert_eq!(predicate(r".(?=abc)", ""), Arbitrary);
            assert_eq!(predicate(r".(?!abc)", ""), Arbitrary);
            assert_eq!(predicate(r"(?<=abc).", ""), Arbitrary);
            assert_eq!(predicate(r"(?<!abc).", ""), Arbitrary);

            // Text with case variants.
            assert_eq!(predicate(r".abc", "i"), Arbitrary);
        }

        #[test]
        fn predicates_never_hide_a_match() {
            let patterns = [
                "abc",
                "a|b",
                "abc|abd",
                "k",
                "s",
                "ß",
                "é",
                "\u{212A}",
                "[A-Za-z]c",
                "[^a]b",
                "x*",
                "x+",
                "(a)\\1",
                "(?<=a)b",
                "a(?=b)b",
                "(?<![\\p{L}\\p{N}])(?:ab)(?:'s|s)?(?![\\p{L}\\p{N}])",
                "^a",
                "a$",
                "\\bab",
                ".b",
                "(?:ab)+c",
                "😀",
                "😀a",
                "a😀",
                "[😀-😂]",
                "\\uD83D",
                "\\uDE00",
                "\\uD83D\\uDE00",
                "a\\uDE00",
                ".ab",
                "[^a]*b",
                "[^b]b(?:ab|c)?",
                ".?a(?:b|c)x",
                "[^a](?:ab)+",
                "[^a](?:ab)*",
                "(.)a\\1b",
                ".(?:ab|c)x",
                "(?<=ab)[^a]b",
                "(?<!b).*?c",
                "(?<=(.b)).\\1",
                ".(?=ab)",
                "(?:|a)😀",
                "[^a]\\uD83D",
                "[^a]\\uDE00",
                "[^a]\\uD83D(?:)\\uDE00",
                "[\\uDC00-\\uDFFF]",
                "[\\uD800-\\uDBFF]a",
                "\\u{1F600}",
            ];
            let alphabet: [u16; 16] = [
                0x61, 0x62, 0x63, 0x6B, 0x4B, 0x73, 0x78, 0x27, 0x20, 0xE9, 0xDF, 0x212A, 0xD83D,
                0xDE00, 0xDE02, 0xDC00,
            ];
            let mut texts: Vec<Vec<u16>> = ["", "abc", "a😀b😃", "xxabdabc kK\u{212A}", "cacb xcx"]
                .iter()
                .map(|s| s.encode_utf16().collect())
                .collect();
            let mut seed = 0x2545_f491_4f6c_dd1d_u64;
            for len in 0..200 {
                let text = (0..len % 12)
                    .map(|_| {
                        seed = seed
                            .wrapping_mul(6_364_136_223_846_793_005)
                            .wrapping_add(1_442_695_040_888_963_407);
                        alphabet[(seed >> 33) as usize % alphabet.len()]
                    })
                    .collect();
                texts.push(text);
            }
            for pattern in patterns {
                for flags in ["", "i", "u", "iu"] {
                    assert_same_matches(pattern, flags, &texts);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::api::{Flags, Regex};
    use crate::insn::{CompiledRegex, StartPredicate};
    use crate::{emit, optimizer, parse};
    #[cfg(not(feature = "std"))]
    use alloc::{string::String, vec::Vec};

    fn compile(pattern: &str, flags: &str) -> Option<CompiledRegex> {
        let flags = Flags::from(flags);
        let mut ire = parse::try_parse(pattern.chars().map(u32::from), flags).ok()?;
        if !flags.no_opt {
            optimizer::optimize(&mut ire);
        }
        emit::emit(&ire).ok()
    }

    /// \return the start predicate for \p pattern as a string: "any", "anchored", or "set" or
    /// "seq" and then its bytes, escaped as by escape_ascii. A set lists its bytes in order.
    fn pred(pattern: &str, flags: &str) -> String {
        let (kind, mut bytes): (&str, Vec<u8>) = match compile(pattern, flags).unwrap().start_pred {
            StartPredicate::Arbitrary => return String::from("any"),
            StartPredicate::StartAnchored => return String::from("anchored"),
            StartPredicate::ByteSeq(finder) => ("seq ", finder.needle().to_vec()),
            StartPredicate::ByteSet1(bytes) => ("set ", bytes.to_vec()),
            StartPredicate::ByteSet2(bytes) => ("set ", bytes.to_vec()),
            StartPredicate::ByteSet3(bytes) => ("set ", bytes.to_vec()),
            StartPredicate::ByteBracket(bitmap) => {
                ("set ", (0..=255).filter(|&b| bitmap.contains(b)).collect())
            }
        };
        if kind == "set " {
            bytes.sort_unstable();
        }
        let mut result = String::from(kind);
        result.extend(bytes.escape_ascii().map(char::from));
        result
    }

    /// \return what pred gives for a set of \p bytes, in order.
    fn set(bytes: &[u8]) -> String {
        let mut result = String::from("set ");
        result.extend(bytes.escape_ascii().map(char::from));
        result
    }

    /// \return what pred gives for the literal \p s.
    /// With the utf16 feature, literals stay chars rather than becoming byte sequences, so only
    /// their first byte is used.
    fn seq(s: &str) -> String {
        if cfg!(feature = "utf16") {
            return set(&s.as_bytes()[..1]);
        }
        let mut result = String::from("seq ");
        result.extend(s.as_bytes().escape_ascii().map(char::from));
        result
    }

    #[test]
    fn assertions_do_not_hide_what_follows() {
        // Zero-width nodes consume nothing, so the nodes after them decide.
        assert_eq!(pred(r"\bfn", ""), seq("fn"));
        assert_eq!(pred(r"\bfn\s+\w+", ""), seq("fn"));
        assert_eq!(pred(r"(?<=x)\bfoo", ""), seq("foo"));
        assert_eq!(pred(r"(\b)ab", ""), seq("ab"));
        assert_eq!(pred(r"\B\.\d", ""), set(b"."));
        assert_eq!(pred(r"\b(?:abs|acos|action)\b", ""), set(b"a"));
        assert_eq!(pred("é", ""), seq("é"));
        assert_eq!(pred(r"^foo", ""), "anchored");

        // ^ is zero-width, so (?:^|\s) adds the first bytes of \s to those of foo.
        let space_or_f = set(b"\t\n\x0b\x0c\r f\xc2\xe1\xe2\xe3\xef");
        assert_eq!(pred(r"(?:^|\s)foo", ""), space_or_f);
        assert_eq!(pred(r"(^|\s)foo", "m"), space_or_f);

        // A node that may match empty adds its first bytes to those of the nodes after it.
        assert_eq!(pred(r"(?:x)?abc", ""), set(b"ax"));
        assert_eq!(pred(r"(?:x|)ab", ""), set(b"ax"));
        assert_eq!(pred(r"x*ab", ""), set(b"ax"));
        assert_eq!(pred(r"a?b", ""), set(b"ab"));
        assert_eq!(pred(r"(?:x)?ab", "i"), set(b"AXax"));

        // Two sequences give their shared prefix.
        assert_eq!(pred(r"(?:abc)?abd", ""), seq("ab"));
        assert_eq!(pred(r"(?:ab)*abc", ""), seq("ab"));
        assert_eq!(pred(r"(?:ab)?ac", ""), set(b"a"));

        // A nullable arm lets the next node contribute, but every other arm
        // must still participate, even after the shared prefix is lost.
        assert_eq!(pred(r"(?:|abc|abd)abe", ""), seq("ab"));
        assert_eq!(pred(r"(?:|abc|[bc]|def)egg", ""), set(b"abcde"));
        assert_eq!(pred(r"(?:[bc]|ab|ac)", ""), set(b"abc"));

        // An arbitrary first byte absorbs the rest.
        assert_eq!(pred(r".?a", ""), "any");
        assert_eq!(pred(r"(a)?\1b", ""), "any");

        // These can match the empty string, so they can match anywhere.
        assert_eq!(pred(r"\b", ""), "any");
        assert_eq!(pred(r"a?", ""), "any");
        assert_eq!(pred(r"a?b?", ""), "any");
        assert_eq!(pred(r"$|a", ""), "any");
        assert_eq!(pred(r"(?:^|x)", ""), "any");
        assert_eq!(pred(r"(?=a)", ""), "any");
    }

    /// Search every start offset with and without the predicate.
    fn assert_same_matches(pattern: &str, flags: &str, texts: &[String]) {
        let Some(cr) = compile(pattern, flags) else {
            return;
        };
        let mut unassisted = cr.clone();
        unassisted.start_pred = StartPredicate::Arbitrary;
        let (assisted, unassisted) = (Regex::from(cr), Regex::from(unassisted));
        let spans = |m: crate::Match| (m.range, m.captures);

        for text in texts {
            for start in (0..=text.len()).filter(|&i| text.is_char_boundary(i)) {
                assert_eq!(
                    assisted
                        .find_from(text, start)
                        .map(spans)
                        .collect::<Vec<_>>(),
                    unassisted
                        .find_from(text, start)
                        .map(spans)
                        .collect::<Vec<_>>(),
                    "/{pattern}/{flags} from {start} over {text:?}"
                );
            }
        }
    }

    #[test]
    fn predicates_never_hide_a_match() {
        let patterns = [
            r"\bab",
            r"\Bab",
            r"\b(?:ab|ba|c)\b",
            r"(?:^|\s)ab",
            r"(^|[\s;|&])(?:ab|c)",
            r"(\s|\.|^)(?:ab|c)",
            r"^ab|c",
            r"ab$|c",
            r"(?=a)ab",
            r"(?!a)b",
            r"(?<=a)b",
            r"(?<!a)b",
            r"(?:x)?ab",
            r"x*ab",
            r"(?:x|)ab",
            r"(?:ab)?ac",
            r"(?:abc)?abd",
            r"(?:ab)*abc",
            r"(\b)ab",
            r"(a)?\1b",
            r".?a",
            r"a?b?c",
            r"(?:\b|\s)k",
            r"é|b",
            r"\bé",
            r"😀|a",
            // These can match the empty string.
            r"\b",
            r"a?",
            r"a?b?",
            r"$|a",
            r"(?:^|x)",
        ];
        let alphabet = [
            'a', 'b', 'c', 'd', 'k', 'K', 'x', ' ', '.', ';', '\n', 'é', '😀',
        ];
        let mut texts: Vec<String> = ["", "ab", " ab", "xab.c", "ba ab\nab", "é😀ab"]
            .iter()
            .map(|s| String::from(*s))
            .collect();
        let mut seed = 0x2545_f491_4f6c_dd1d_u64;
        for len in 0..200 {
            let text = (0..len % 12)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    alphabet[(seed % alphabet.len() as u64) as usize]
                })
                .collect();
            texts.push(text);
        }
        for pattern in patterns {
            for flags in ["", "i", "m"] {
                assert_same_matches(pattern, flags, &texts);
            }
        }
    }
}
