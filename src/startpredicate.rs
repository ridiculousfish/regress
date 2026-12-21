//! Support for quickly finding potential match locations.
use crate::bytesearch::ByteBitmap;
use crate::codepointset;
use crate::insn::StartPredicate;
use crate::ir;
use crate::ir::Node;
use crate::util::{add_utf8_first_bytes_to_bitmap, utf8_first_byte};
#[cfg(not(feature = "std"))]
use alloc::{boxed::Box, vec::Vec};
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

/// Convert the code point set to a first-byte bitmap.
/// That is, make a list of all of the possible first bytes of every contained
/// code point, and store that in a bitmap.
fn cps_to_first_byte_bitmap(input: &codepointset::CodePointSet) -> Box<ByteBitmap> {
    let mut bitmap = Box::<ByteBitmap>::default();
    for iv in input.intervals() {
        add_utf8_first_bytes_to_bitmap(*iv, &mut bitmap);
    }
    bitmap
}

/// The "IR" for a start predicate.
enum AbstractStartPredicate {
    /// No predicate.
    Arbitrary,

    /// Sequence of non-empty bytes.
    Sequence(Vec<u8>),

    /// Set of bytes.
    Set(Box<ByteBitmap>),
}

impl AbstractStartPredicate {
    /// \return the disjunction of two predicates.
    /// That is, a predicate that matches x OR y.
    fn disjunction(x: Self, y: Self) -> Self {
        match (x, y) {
            (Self::Arbitrary, _) => Self::Arbitrary,
            (_, Self::Arbitrary) => Self::Arbitrary,

            (Self::Sequence(s1), Self::Sequence(s2)) => {
                // Compute the length of the shared prefix.
                let shared_len = s1.iter().zip(s2.iter()).take_while(|(a, b)| a == b).count();
                debug_assert!(s1[..shared_len] == s2[..shared_len]);
                if shared_len > 0 {
                    // Use the shared prefix.
                    Self::Sequence(s1[..shared_len].to_vec())
                } else {
                    // Use a set of their first byte.
                    Self::Set(Box::new(ByteBitmap::new(&[s1[0], s2[0]])))
                }
            }

            (Self::Set(mut s1), Self::Set(s2)) => {
                s1.bitor(s2.as_ref());
                Self::Set(s1)
            }

            (Self::Set(mut s1), Self::Sequence(s2)) => {
                // Add first byte to set.
                s1.set(s2[0]);
                Self::Set(s1)
            }

            (Self::Sequence(s1), Self::Set(mut s2)) => {
                s2.set(s1[0]);
                Self::Set(s2)
            }
        }
    }

    /// Resolve ourselves to a concrete start predicate.
    fn resolve_to_insn(self) -> StartPredicate {
        match self {
            Self::Arbitrary => StartPredicate::Arbitrary,
            Self::Sequence(vals) => match vals.len() {
                0 => StartPredicate::Arbitrary,
                1 => StartPredicate::ByteSet1([vals[0]]),
                _ => StartPredicate::ByteSeq(Box::new(memmem::Finder::new(&vals).into_owned())),
            },
            Self::Set(bm) => match bm.count_bits() {
                0 => StartPredicate::Arbitrary,
                1 => StartPredicate::ByteSet1(bm.as_array()),
                2 => StartPredicate::ByteSet2(bm.as_array()),
                3 => StartPredicate::ByteSet3(bm.as_array()),
                _ => StartPredicate::ByteBracket(*bm),
            },
        }
    }
}

/// What a node can consume first.
struct First {
    /// The predicate for the first byte a match of the node consumes, or None if the node never
    /// consumes anything.
    pred: Option<AbstractStartPredicate>,

    /// Whether the node can match without consuming anything, so that what follows it may
    /// supply the first byte.
    nullable: bool,
}

impl First {
    fn consumes(pred: AbstractStartPredicate) -> Self {
        First {
            pred: Some(pred),
            nullable: false,
        }
    }

    fn zero_width() -> Self {
        First {
            pred: None,
            nullable: true,
        }
    }

    fn arbitrary() -> Self {
        Self::consumes(AbstractStartPredicate::Arbitrary)
    }

    /// \return what an alternation of self and other can consume first.
    fn or(self, other: First) -> First {
        First {
            pred: union(self.pred, other.pred),
            nullable: self.nullable || other.nullable,
        }
    }
}

/// \return the disjunction of two optional predicates, where None contributes nothing.
fn union(
    x: Option<AbstractStartPredicate>,
    y: Option<AbstractStartPredicate>,
) -> Option<AbstractStartPredicate> {
    match (x, y) {
        (None, y) => y,
        (x, None) => x,
        (Some(x), Some(y)) => Some(AbstractStartPredicate::disjunction(x, y)),
    }
}

/// Compute what a node can begin by consuming.
/// Zero-width assertions consume nothing, so the nodes after them decide. A node that may match
/// the empty string contributes its own first bytes and lets the nodes after it add theirs.
fn compute_first(n: &Node) -> First {
    match n {
        Node::ByteSequence(bytevec) if bytevec.is_empty() => First::zero_width(),
        Node::ByteSequence(bytevec) => {
            First::consumes(AbstractStartPredicate::Sequence(bytevec.clone()))
        }
        Node::ByteSet(bytes) => First::consumes(AbstractStartPredicate::Set(Box::new(
            ByteBitmap::new(bytes),
        ))),

        Node::Empty => First::zero_width(),
        Node::Goal => First::arbitrary(),
        Node::BackRef { .. } => First::arbitrary(),

        Node::Char { c } => {
            First::consumes(AbstractStartPredicate::Set(Box::new(ByteBitmap::new(&[
                utf8_first_byte(*c),
            ]))))
        }

        Node::CharSet(chars) => {
            // Pick the first bytes out.
            let bytes = chars
                .iter()
                .map(|&c| utf8_first_byte(c))
                .collect::<Vec<_>>();
            First::consumes(AbstractStartPredicate::Set(Box::new(ByteBitmap::new(
                &bytes,
            ))))
        }

        // StringSets come from TC39 "sequence properties" and are very rare - not worth optimizing.
        Node::StringSet { .. } => First::arbitrary(),

        // MatchAny (aka .) is too common to do a fast prefix search for.
        Node::MatchAny => First::arbitrary(),
        Node::MatchAnyExceptLineTerminator => First::arbitrary(),

        // Assertions consume nothing.
        Node::Anchor { .. } => First::zero_width(),
        Node::WordBoundary { .. } => First::zero_width(),
        Node::LookaroundAssertion { .. } => First::zero_width(),

        // A Cat collects the first bytes of its nodes up to and including the first one that
        // must consume.
        Node::Cat(nodes) => {
            let mut pred = None;
            for node in nodes {
                let first = compute_first(node);
                pred = union(pred, first.pred);
                if !first.nullable {
                    return First {
                        pred,
                        nullable: false,
                    };
                }
            }
            First {
                pred,
                nullable: true,
            }
        }

        // Capture groups delegate to their contents.
        Node::CaptureGroup { contents, .. } => compute_first(contents),

        Node::Loop { loopee, quant, .. } | Node::Loop1CharBody { loopee, quant } => {
            let first = compute_first(loopee);
            First {
                pred: first.pred,
                nullable: first.nullable || quant.min == 0,
            }
        }

        // This one is interesting - we compute the disjunction of the predicates of our two arms.
        // A list of alternatives is a chain leaning right, and can be thousands deep: walk it
        // rather than recurse down it.
        Node::Alt(left, right) => {
            let mut first = compute_first(left);
            let mut rest = right.as_ref();
            while let Node::Alt(left, right) = rest {
                first = first.or(compute_first(left));
                rest = right.as_ref();
            }
            first.or(compute_first(rest))
        }

        // Brackets get a bitmap.
        Node::Bracket(bc) => {
            // If our bracket is inverted, construct the set of code points not contained.
            let storage;
            let cps = if bc.invert {
                storage = bc.cps.inverted();
                &storage
            } else {
                &bc.cps
            };
            First::consumes(AbstractStartPredicate::Set(cps_to_first_byte_bitmap(cps)))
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
    let first = compute_first(&re.node);
    if first.nullable {
        return StartPredicate::Arbitrary;
    }
    first
        .pred
        .unwrap_or(AbstractStartPredicate::Arbitrary)
        .resolve_to_insn()
}

/// \return the bytes every match of `n` must begin with, if they are fewer than all of them.
/// The match must consume at least one byte: a node that may match the empty string has none.
pub fn first_bytes(n: &Node) -> Option<ByteBitmap> {
    let bitmap = match compute_start_predicate(n)? {
        AbstractStartPredicate::Arbitrary => return None,
        AbstractStartPredicate::Sequence(bytes) => ByteBitmap::new(&bytes[..1.min(bytes.len())]),
        AbstractStartPredicate::Set(bitmap) => *bitmap,
    };
    (bitmap.count_bits() > 0 && bitmap.count_bits() < 256).then_some(bitmap)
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

    /// Compute any start predicate for a node, as `compute_first`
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

    /// \return the code unit start predicate for a Regex.
    pub fn predicate_for_re(re: &ir::Regex) -> UnitStartPredicate {
        match compute(&re.node).unwrap_or(Units::Arbitrary) {
            Units::Arbitrary => UnitStartPredicate::Arbitrary,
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
                "[\\uDC00-\\uDFFF]",
                "[\\uD800-\\uDBFF]a",
                "\\u{1F600}",
            ];
            let alphabet: [u16; 16] = [
                0x61, 0x62, 0x63, 0x6B, 0x4B, 0x73, 0x78, 0x27, 0x20, 0xE9, 0xDF, 0x212A, 0xD83D,
                0xDE00, 0xDE02, 0xDC00,
            ];
            let mut texts: Vec<Vec<u16>> = ["", "abc", "a😀b😃", "xxabdabc kK\u{212A}"]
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
