//! Regex compiler back-end: transforms IR into a CompiledRegex

use crate::bytesearch::{ByteArraySet, TruncatedAsciiBitmap};
use crate::codepointset::CodePointString;
use crate::insn::{
    CompiledRegex, InlineLoopBounds, Insn, LoopBounds, MAX_CHAR_SET_LENGTH,
    MAX_INLINE_BYTE_SEQ_LENGTH, pack_char_set,
};
use crate::ir;
use crate::ir::Node;
#[cfg(not(feature = "utf16"))]
use crate::literal::lower_code_point_sequence;
use crate::parse::Error;
use crate::startpredicate;
use crate::types::{BracketContents, CaptureGroupID, LoopID};
#[cfg(feature = "utf16")]
use crate::unicode;
#[cfg(not(feature = "std"))]
use alloc::{boxed::Box, string::ToString, vec::Vec};
use core::convert::TryInto;
use core::ops::Range;

/// \return the bounds of a loop with the given quantifier.
fn loop_bounds(quant: &ir::Quantifier) -> LoopBounds {
    // If the loop is unbounded, just use usize::MAX, as we cannot match more
    // characters than that.
    LoopBounds {
        min: quant.min,
        max: quant.max.unwrap_or(usize::MAX),
    }
}

/// \return an anchor instruction for a given IR anchor.
fn make_anchor(anchor_type: ir::AnchorType, multiline: bool) -> Insn {
    match anchor_type {
        ir::AnchorType::StartOfLine => Insn::StartOfLine { multiline },
        ir::AnchorType::EndOfLine => Insn::EndOfLine { multiline },
    }
}

/// Return an inline bitmap if every member of the bracket fits.
fn bracket_as_ascii(bc: &BracketContents) -> Option<TruncatedAsciiBitmap> {
    let mut result = TruncatedAsciiBitmap::default();
    // We just assume that inverted brackets contain non-ASCII characters.
    if bc.invert {
        return None;
    }
    for r in bc.cps.intervals() {
        debug_assert!(r.first <= r.last);
        let valid = TruncatedAsciiBitmap::VALID_RANGE;
        if r.first < u32::from(*valid.start()) || r.last > u32::from(*valid.end()) {
            return None;
        }
        for bit in r.first..=r.last {
            result.set(bit as u8)
        }
    }
    Some(result)
}

/// Return an instruction holding the bracket's ranges inline, if they fit.
fn bracket_as_ranges(bc: &BracketContents) -> Option<Insn> {
    // Inline ranges have no invert flag.
    if bc.invert {
        return None;
    }
    let ivs = bc.cps.intervals();
    if ivs.iter().all(|iv| iv.last <= 0x7F) {
        // All ASCII, so every bound fits in a byte.
        let ascii = |i: usize| [ivs[i].first as u8, (ivs[i].last - ivs[i].first) as u8];
        return match ivs.len() {
            1 => Some(Insn::AsciiRanges1(core::array::from_fn(ascii))),
            2 => Some(Insn::AsciiRanges2(core::array::from_fn(ascii))),
            3 => Some(Insn::AsciiRanges3(core::array::from_fn(ascii))),
            _ => None,
        };
    }
    match ivs {
        [iv] => Some(Insn::CodePointRange([iv.first, iv.last - iv.first])),
        _ => None,
    }
}

/// Type which wraps up the context needed to emit a CompiledRegex.
struct Emitter {
    result: CompiledRegex,

    // Number of loops seen so far.
    next_loop_id: LoopID,

    // List of group names, in order, with empties for unnamed groups.
    group_names: Vec<Box<str>>,
}

impl Emitter {
    /// Emit a ByteSet instruction.
    /// We awkwardly optimize it like so.
    fn emit_byte_set_insn(&mut self, bytes: &[u8]) {
        let insn = match bytes.len() {
            0 => Insn::JustFail,
            1 => Insn::ByteSeq1(bytes.try_into().unwrap()),
            2 => Insn::ByteSet2(ByteArraySet(bytes.try_into().unwrap())),
            3 => Insn::ByteSet3(ByteArraySet(bytes.try_into().unwrap())),
            4 => Insn::ByteSet4(ByteArraySet(bytes.try_into().unwrap())),
            _ => panic!("Byte set is too long"),
        };
        self.emit_insn(insn);
    }

    /// Emit a nonempty byte sequence instruction.
    /// Sequences longer than MAX_INLINE_BYTE_SEQ_LENGTH are stored out-of-line.
    /// Bytes are stored in forward order even in a lookbehind, so they can be compared with memcmp.
    fn emit_byte_sequence_insn(&mut self, seq: &[u8]) -> Result<(), Error> {
        debug_assert!(!seq.is_empty(), "Byte sequence should not be empty");
        if seq.len() > MAX_INLINE_BYTE_SEQ_LENGTH {
            // Out-of-line. Reuse an existing occurrence in the buffer if any.
            let buffer = &mut self.result.byte_literal_buffer;
            let start = match memchr::memmem::find(buffer, seq) {
                Some(start) => start,
                None => {
                    let start = buffer.len();
                    buffer.extend_from_slice(seq);
                    start
                }
            };
            let end = start + seq.len();
            let range = (start.try_into(), end.try_into());
            let (Ok(start), Ok(end)) = range else {
                return Err(Error {
                    text: "Byte literals too long".to_string(),
                });
            };
            self.emit_insn(Insn::ByteSeqN((start, end)));
            return Ok(());
        }

        // Inline.
        const {
            assert!(
                MAX_INLINE_BYTE_SEQ_LENGTH == 15,
                "Need to update our emitting logic"
            );
        };
        let insn = match seq.len() {
            1 => Insn::ByteSeq1(seq.try_into().unwrap()),
            2 => Insn::ByteSeq2(seq.try_into().unwrap()),
            3 => Insn::ByteSeq3(seq.try_into().unwrap()),
            4 => Insn::ByteSeq4(seq.try_into().unwrap()),
            5 => Insn::ByteSeq5(seq.try_into().unwrap()),
            6 => Insn::ByteSeq6(seq.try_into().unwrap()),
            7 => Insn::ByteSeq7(seq.try_into().unwrap()),
            8 => Insn::ByteSeq8(seq.try_into().unwrap()),
            9 => Insn::ByteSeq9(seq.try_into().unwrap()),
            10 => Insn::ByteSeq10(seq.try_into().unwrap()),
            11 => Insn::ByteSeq11(seq.try_into().unwrap()),
            12 => Insn::ByteSeq12(seq.try_into().unwrap()),
            13 => Insn::ByteSeq13(seq.try_into().unwrap()),
            14 => Insn::ByteSeq14(seq.try_into().unwrap()),
            15 => Insn::ByteSeq15(seq.try_into().unwrap()),
            _ => panic!("Unexpected byte length"),
        };
        self.emit_insn(insn);
        Ok(())
    }

    // Emit a sequence of code points, lowering to literal bytes (UTF-8).
    #[cfg(not(feature = "utf16"))]
    fn emit_code_point_sequence(&mut self, cps: &[u32], icase: bool) -> Result<(), Error> {
        let pieces =
            lower_code_point_sequence(cps, icase, self.result.flags.unicode_or_unicode_sets());
        for piece in pieces {
            self.emit_node(&Node::from(piece))?;
        }
        Ok(())
    }

    // Emit a sequence of code points, in a UTF-16 friendly way.
    #[cfg(feature = "utf16")]
    fn emit_code_point_sequence(&mut self, cps: &[u32], icase: bool) -> Result<(), Error> {
        let unicode = self.result.flags.unicode_or_unicode_sets();
        for &cp in cps {
            let chars = unicode::expand_code_point(cp, icase, unicode);
            let node = match chars.len() {
                0 => panic!("Char should always unfold to at least itself"),
                1 => Node::Char { c: chars[0] },
                2..=MAX_CHAR_SET_LENGTH => Node::CharSet(chars),
                _ => panic!("Unicode case fold exceeded maximum expansion"),
            };
            self.emit_node(&node)?;
        }
        Ok(())
    }

    /// Lower a `Node::StringSet` to a right-leaning chain of `Insn::Alt` over the
    /// alternatives.
    fn emit_string_set(
        &mut self,
        alternatives: &[CodePointString],
        icase: bool,
    ) -> Result<(), Error> {
        let Some((last, priors)) = alternatives.split_last() else {
            // Empty string sets always fail.
            self.emit_insn(Insn::JustFail);
            return Ok(());
        };
        // Instruction offsets to fix up with jumps to the string set end.
        let mut jump_fixups: Vec<u32> = Vec::new();
        // Iterate over all alternatives but the last.
        for cps in priors.iter() {
            // Start with an alt jumping to the next string.
            let alt_idx = self.emit_insn_offset(Insn::Alt { secondary: 0 });
            self.emit_code_point_sequence(cps, icase)?;
            // On success, jump past the remaining alternatives.
            // On failure, the Alt resumes at the next alternative.
            jump_fixups.push(self.emit_insn_offset(Insn::Jump { target: 0 }));
            let next = self.next_offset(); // where the next alternative starts
            match self.get_insn(alt_idx) {
                Insn::Alt { secondary } => *secondary = next,
                _ => unreachable!("Instruction should be Alt"),
            }
        }
        // Emit the last alternative.
        // Note this naturally falls through to the end of the string set.
        self.emit_code_point_sequence(last, icase)?;
        // Fix up any "on success" jumps.
        let end = self.next_offset();
        for jump_idx in jump_fixups {
            match self.get_insn(jump_idx) {
                Insn::Jump { target } => *target = end,
                _ => unreachable!("Instruction should be Jump"),
            }
        }
        Ok(())
    }

    /// Emit an instruction.
    /// Return the "instruction" as an index.
    fn emit_insn(&mut self, insn: Insn) {
        self.result.insns.push(insn);
    }

    /// Get an instruction at a given index.
    fn get_insn(&mut self, idx: u32) -> &mut Insn {
        &mut self.result.insns[idx as usize]
    }

    /// \return the offset of the next instruction emitted.
    fn next_offset(&self) -> u32 {
        self.result.insns.len() as u32
    }

    fn emit_insn_offset(&mut self, insn: Insn) -> u32 {
        let ret = self.next_offset();
        self.emit_insn(insn);
        ret
    }

    /// Emit the `EnterLoop` or `EnterLoopLarge` instruction for a loop,
    /// followed by resets for the capture groups it contains.
    /// \return the offset of the loop instruction.
    fn emit_enter_loop(&mut self, quant: &ir::Quantifier, enclosed_groups: Range<u16>) -> u32 {
        let loop_id = self.next_loop_id;
        self.next_loop_id += 1;
        self.result.loops += 1;
        let greedy = quant.greedy;
        let bounds = loop_bounds(quant);
        let insn = match InlineLoopBounds::try_from(bounds) {
            Ok(bounds) => Insn::EnterLoop {
                loop_id,
                greedy,
                bounds,
                exit: 0,
            },
            Err(()) => {
                let large = &mut self.result.large_loop_bounds;
                let id = large.len().try_into().expect("Too many loop bounds");
                large.push(bounds);
                Insn::EnterLoopLarge {
                    loop_id,
                    greedy,
                    bounds: id,
                    exit: 0,
                }
            }
        };
        let loop_insn = self.emit_insn_offset(insn);
        for gid in enclosed_groups {
            self.emit_insn(Insn::ResetCaptureGroup(gid))
        }
        loop_insn
    }

    /// Emit instructions corresponding to a given node.
    fn emit_node(&mut self, node: &Node) -> Result<(), Error> {
        enum Emitter<'a> {
            Node(&'a Node),
            NodeLoopFinish {
                loop_instruction_index: u32,
            },
            NodeLookaroundAssertionFinish {
                lookaround_instruction_index: u32,
            },
            NodeAltMiddle {
                alt_instruction_index: u32,
                right_node: &'a Node,
            },
            NodeAltFinish {
                alt_instruction_index: u32,
                jump_instruction_index: u32,
                right_branch_index: u32,
            },
            EndCaptureGroup {
                group: CaptureGroupID,
            },
        }

        let mut stack = vec![Emitter::Node(node)];

        while let Some(inst) = stack.pop() {
            match inst {
                Emitter::NodeLoopFinish {
                    loop_instruction_index,
                } => {
                    self.emit_insn(Insn::LoopAgain {
                        begin: loop_instruction_index,
                    });
                    // Fix up our loop exit.
                    let exit = self.next_offset();
                    match self.get_insn(loop_instruction_index) {
                        Insn::EnterLoop { exit: e, .. } | Insn::EnterLoopLarge { exit: e, .. } => {
                            *e = exit
                        }
                        _ => panic!("Should be an EnterLoop instruction"),
                    }
                }
                Emitter::NodeLookaroundAssertionFinish {
                    lookaround_instruction_index,
                } => {
                    self.emit_insn(Insn::Goal);
                    // Fix up the continuation.
                    let next_insn = self.next_offset();
                    match self.get_insn(lookaround_instruction_index) {
                        Insn::Lookbehind { continuation, .. } => *continuation = next_insn,
                        Insn::Lookahead { continuation, .. } => *continuation = next_insn,
                        _ => panic!("Should be a Lookaround instruction"),
                    }
                }
                Emitter::NodeAltMiddle {
                    alt_instruction_index,
                    right_node,
                } => {
                    let jump_insn = self.emit_insn_offset(Insn::Jump { target: 0 });
                    let right_branch = self.next_offset();
                    stack.push(Emitter::NodeAltFinish {
                        alt_instruction_index,
                        jump_instruction_index: jump_insn,
                        right_branch_index: right_branch,
                    });
                    stack.push(Emitter::Node(right_node));
                }
                Emitter::NodeAltFinish {
                    alt_instruction_index,
                    jump_instruction_index,
                    right_branch_index,
                } => {
                    let exit = self.next_offset();
                    // Fix up our jump targets.
                    match self.get_insn(alt_instruction_index) {
                        Insn::Alt { secondary } | Insn::AltFirst { secondary, .. } => {
                            *secondary = right_branch_index
                        }
                        _ => panic!("Should be an Alt instruction"),
                    }
                    match self.get_insn(jump_instruction_index) {
                        Insn::Jump { target } => *target = exit,
                        _ => panic!("Should be a Jump instruction"),
                    }
                }
                Emitter::EndCaptureGroup { group } => self.emit_insn(Insn::EndCaptureGroup(group)),
                Emitter::Node(node) => match node {
                    Node::Empty => {}
                    Node::Goal => self.emit_insn(Insn::Goal),
                    Node::Char { c } => self.emit_insn(Insn::CodePointRange([*c, 0])),
                    Node::Cat(children) => {
                        for nn in children.iter().rev() {
                            stack.push(Emitter::Node(nn));
                        }
                    }
                    Node::Alt(left, right) => {
                        // Alternation is followed by the primary branch and has a jump to secondary
                        // branch. After primary branch, jump to the continuation.
                        // When the primary branch must begin with one of a set of
                        // bytes, the Alt carries them so a forward match can skip
                        // the branch, as for each arm of a long list of keywords.
                        let alt_insn = match startpredicate::first_bytes(left) {
                            Some(bytes) => {
                                let first = self.result.alt_first_bytes.len() as u32;
                                self.result.alt_first_bytes.push(bytes);
                                self.emit_insn_offset(Insn::AltFirst {
                                    secondary: 0,
                                    first,
                                })
                            }
                            None => self.emit_insn_offset(Insn::Alt { secondary: 0 }),
                        };
                        stack.push(Emitter::NodeAltMiddle {
                            alt_instruction_index: alt_insn,
                            right_node: right,
                        });
                        stack.push(Emitter::Node(left));
                    }
                    Node::Bracket(contents) => {
                        if let Some(insn) = bracket_as_ranges(contents) {
                            self.emit_insn(insn)
                        } else if let Some(ascii_contents) = bracket_as_ascii(contents) {
                            self.emit_insn(Insn::AsciiBracket(ascii_contents))
                        } else {
                            let idx = self.result.brackets.len();
                            self.result.brackets.push(contents.clone());
                            let Ok(idx) = idx.try_into() else {
                                return Err(Error {
                                    text: "Too many brackets".to_string(),
                                });
                            };
                            self.emit_insn(Insn::Bracket(idx))
                        }
                    }
                    Node::StringSet {
                        alternatives,
                        icase,
                    } => self.emit_string_set(alternatives, *icase)?,
                    Node::MatchAny => self.emit_insn(Insn::MatchAny),
                    Node::MatchAnyExceptLineTerminator => {
                        self.emit_insn(Insn::MatchAnyExceptLineTerminator)
                    }
                    Node::Anchor {
                        anchor_type,
                        multiline,
                    } => self.emit_insn(make_anchor(*anchor_type, *multiline)),
                    Node::Loop {
                        loopee,
                        quant,
                        enclosed_groups,
                    } => {
                        let loop_insn = self.emit_enter_loop(quant, enclosed_groups.clone());
                        stack.push(Emitter::NodeLoopFinish {
                            loop_instruction_index: loop_insn,
                        });
                        stack.push(Emitter::Node(loopee));
                    }
                    Node::Loop1CharBody { loopee, quant } => {
                        match InlineLoopBounds::try_from(loop_bounds(quant)) {
                            Ok(bounds) => {
                                let id = self.result.loop1char_ips.len();
                                self.result.loop1char_ips.push(self.next_offset());
                                self.emit_insn(Insn::Loop1CharBody {
                                    id: id.try_into().expect("Too many 1-char loops"),
                                    bounds,
                                    greedy: quant.greedy,
                                });
                            }
                            Err(()) => {
                                // Too large for a 1-char loop: emit an ordinary
                                // loop. It contains no capture groups.
                                let loop_insn = self.emit_enter_loop(quant, 0..0);
                                stack.push(Emitter::NodeLoopFinish {
                                    loop_instruction_index: loop_insn,
                                });
                            }
                        }
                        stack.push(Emitter::Node(loopee));
                    }
                    Node::CaptureGroup { id, contents, name } => {
                        let group = *id;
                        self.result.groups += 1;
                        self.group_names.push(name.as_deref().unwrap_or("").into());
                        self.emit_insn(Insn::BeginCaptureGroup(group));
                        stack.push(Emitter::EndCaptureGroup { group });
                        stack.push(Emitter::Node(contents));
                    }
                    Node::LookaroundAssertion {
                        negate,
                        backwards,
                        start_group,
                        end_group,
                        contents,
                    } => {
                        let lookaround = if *backwards {
                            self.emit_insn_offset(Insn::Lookbehind {
                                negate: *negate,
                                start_group: *start_group,
                                end_group: *end_group,
                                continuation: 0,
                            })
                        } else {
                            self.emit_insn_offset(Insn::Lookahead {
                                negate: *negate,
                                start_group: *start_group,
                                end_group: *end_group,
                                continuation: 0,
                            })
                        };
                        stack.push(Emitter::NodeLookaroundAssertionFinish {
                            lookaround_instruction_index: lookaround,
                        });
                        stack.push(Emitter::Node(contents));
                    }
                    &Node::WordBoundary {
                        invert,
                        unicode_icase,
                    } => {
                        if unicode_icase {
                            self.emit_insn(Insn::WordBoundaryUnicodeICase { invert })
                        } else {
                            self.emit_insn(Insn::WordBoundary { invert })
                        }
                    }
                    &Node::BackRef { group, icase } => {
                        debug_assert!(group >= 1, "Group should not be zero");
                        // -1 because \1 matches the first capture group, which has index 0.
                        self.emit_insn(Insn::BackRef {
                            group: group - 1,
                            icase,
                        })
                    }

                    Node::ByteSet(bytes) => self.emit_byte_set_insn(bytes),

                    Node::CharSet(chars) => {
                        debug_assert!(chars.len() <= MAX_CHAR_SET_LENGTH);
                        if chars.is_empty() {
                            self.emit_insn(Insn::JustFail);
                        } else {
                            let mut arr = [chars[0]; MAX_CHAR_SET_LENGTH];
                            arr[..chars.len()].copy_from_slice(chars.as_slice());
                            self.emit_insn(pack_char_set(arr))
                        }
                    }

                    Node::ByteSequence(seq) => self.emit_byte_sequence_insn(seq)?,
                },
            }
        }
        Ok(())
    }
}

/// Compile the given IR to a CompiledRegex, or fail if it is too large.
pub fn emit(n: &ir::Regex) -> Result<CompiledRegex, Error> {
    let mut emitter = Emitter {
        next_loop_id: 0,
        group_names: Vec::new(),
        result: CompiledRegex {
            insns: Vec::new(),
            brackets: Vec::new(),
            loop1char_ips: Vec::new(),
            large_loop_bounds: Vec::new(),
            byte_literal_buffer: Vec::new(),
            loops: 0,
            groups: 0,
            group_names: Box::new([]),
            flags: n.flags,
            start_pred: startpredicate::predicate_for_re(n),
            alt_first_bytes: Vec::new(),
            #[cfg(feature = "utf16")]
            unit_start_pred: startpredicate::unit_predicate_for_re(n),
        },
    };
    emitter.emit_node(&n.node)?;
    // Jump targets are u32.
    if emitter.result.insns.len() > u32::MAX as usize {
        return Err(Error {
            text: "Too many instructions".to_string(),
        });
    }
    let mut result = emitter.result;
    // Populate group names, unless all are empty.
    debug_assert!(
        result.group_names.is_empty(),
        "Group names should not be set"
    );
    if emitter.group_names.iter().any(|s| !s.is_empty()) {
        result.group_names = emitter.group_names.into_boxed_slice();
    }
    debug_assert!(
        result.group_names.is_empty() || result.group_names.len() == result.groups as usize
    );
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::emit;
    use crate::api::{Flags, Regex};
    use crate::insn::{CompiledRegex, Insn};
    use crate::{optimizer, parse};
    #[cfg(not(feature = "std"))]
    use alloc::{string::String, vec::Vec};

    fn compile(pattern: &str, flags: &str) -> Option<CompiledRegex> {
        let flags = Flags::from(flags);
        let mut ire = parse::try_parse(pattern.chars().map(u32::from), flags).ok()?;
        if !flags.no_opt {
            optimizer::optimize(&mut ire);
        }
        emit(&ire).ok()
    }

    #[cfg(not(feature = "utf16"))]
    fn alt_firsts(cr: &CompiledRegex) -> usize {
        cr.insns
            .iter()
            .filter(|insn| matches!(insn, Insn::AltFirst { .. }))
            .count()
    }

    // With UTF-16 support, literals stay chars, whose first bytes are not computed.
    #[cfg(not(feature = "utf16"))]
    #[test]
    fn alternatives_carry_their_first_bytes() {
        let keywords = compile(r"\b(?:abs|accTime|acos|action|ab)\b", "").unwrap();
        assert_eq!(alt_firsts(&keywords), 4);
        assert_eq!(alt_firsts(&compile("(?:abs|acos)", "i").unwrap()), 1);
        // A branch that may match the empty string can begin with anything.
        assert_eq!(alt_firsts(&compile("(?:a?|b)", "").unwrap()), 0);
        assert_eq!(alt_firsts(&compile("(?:(?=a)|b)", "").unwrap()), 0);
        assert_eq!(alt_firsts(&compile("(?:.|b)", "s").unwrap()), 0);
    }

    /// Search every start offset with each AltFirst and with it as a plain Alt.
    fn assert_same_matches(pattern: &str, flags: &str, texts: &[String]) {
        let Some(cr) = compile(pattern, flags) else {
            return;
        };
        let mut plain = cr.clone();
        for insn in plain.insns.iter_mut() {
            if let &mut Insn::AltFirst { secondary, .. } = insn {
                *insn = Insn::Alt { secondary };
            }
        }
        let (assisted, plain) = (Regex::from(cr), Regex::from(plain));
        let spans = |m: crate::Match| (m.range, m.captures);

        for text in texts {
            for start in (0..=text.len()).filter(|&i| text.is_char_boundary(i)) {
                assert_eq!(
                    assisted
                        .find_from(text, start)
                        .map(spans)
                        .collect::<Vec<_>>(),
                    plain.find_from(text, start).map(spans).collect::<Vec<_>>(),
                    "/{pattern}/{flags} from {start} over {text:?}"
                );
            }
        }
    }

    #[test]
    fn first_bytes_never_hide_a_match() {
        let patterns = [
            r"\b(?:ab|abc|b|ca)\b",
            r"(^|[\s.])(?:ab|ba|c)",
            r"(?:ab|ba|c)+",
            r"(?:ab|ba)*c",
            r"(a|b)\1",
            r"(?:a|é|😀)b",
            r"(?:é|e)",
            r"(?:k|x)",
            r"(?<=(?:ab|b))c",
            r"(?<!(?:ab|c))b",
            r"(?=(?:ab|c))a",
            r"(?:(?:a|b)|c)",
            r"(?:a\b|b)",
            r"(?:[^a]|a)b",
            r"(?:\s|\.)ab",
        ];
        let alphabet = ['a', 'b', 'c', 'k', 'K', 'x', ' ', '.', '\n', 'é', 'E', '😀'];
        let mut texts: Vec<String> = ["", "ab", " abc", "ba.ab", "é😀ab", "Kk"]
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
            for flags in ["", "i", "m", "iu"] {
                assert_same_matches(pattern, flags, &texts);
            }
        }
    }
}
