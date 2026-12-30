use std::collections::HashSet;

use crate::{DeltaBlock, FoldPair, GenUnicode, hex};

impl GenUnicode {
    /// Generate the table for [Canonicalize] without the u or v flags.
    ///
    /// [Canonicalize]: https://tc39.es/ecma262/#sec-runtime-semantics-canonicalize-ch
    pub(crate) fn generate_legacy_canonicalize(&mut self) {
        // Skip multi-character uppercases, like ß -> SS.
        let multi_char_uppercase: HashSet<u32> = self
            .special_casing
            .iter()
            .filter(|sc| sc.conditions.is_empty() && sc.uppercase.len() > 1)
            .map(|sc| sc.codepoint.value())
            .collect();

        let mut fold_pairs = Vec::new();
        for data in &self.data {
            let Some(uppercase) = data.simple_uppercase_mapping else {
                continue;
            };
            let orig = data.codepoint.value();
            let folded = uppercase.value();
            // Only UTF-16 code units are canonicalized.
            if orig > 0xFFFF || folded > 0xFFFF {
                continue;
            }
            if multi_char_uppercase.contains(&orig) {
                continue;
            }
            // Non-ASCII must not canonicalize to ASCII.
            if orig >= 128 && folded < 128 {
                continue;
            }
            fold_pairs.push(FoldPair { orig, folded });
        }

        let mut delta_blocks: Vec<DeltaBlock> = Vec::new();
        for fp in &fold_pairs {
            match delta_blocks.last_mut() {
                Some(ref mut db) if db.can_append(*fp) => db.append(*fp),
                _ => delta_blocks.push(DeltaBlock::create(*fp)),
            }
        }

        let mut lines = Vec::new();
        for db in &delta_blocks {
            lines.push(format!(
                "FoldRange::from({start}, {length}, {delta}, {modulo}),",
                start = hex(db.first().orig),
                length = db.length(),
                delta = db.delta(),
                modulo = db.stride().unwrap_or(1),
            ));
        }

        self.scope.raw(format!(
            "pub(crate) const LEGACY_CANONICALIZE: [FoldRange; {}] = [\n    {}\n];",
            delta_blocks.len(),
            lines.join("\n    ")
        ));
    }
}
