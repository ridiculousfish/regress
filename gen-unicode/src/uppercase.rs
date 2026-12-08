use crate::{DeltaBlock, FoldPair, GenUnicode};
use std::collections::HashMap;
use ucd_parse::Codepoint;

impl GenUnicode {
    /// Generate `TO_UPPERCASE`, which `Canonicalize` uses in non-Unicode mode.
    ///
    /// Per the [spec], a code unit maps to its full uppercase (`toUppercase`)
    /// only when that is a single code unit, and a non-ASCII code unit never
    /// maps to an ASCII one. So U+1F80 (uppercase U+1F08 U+0399) and U+017F
    /// (uppercase `S`) map to themselves, and code points outside the BMP are
    /// never mapped.
    ///
    /// [spec]: https://tc39.es/ecma262/#sec-runtime-semantics-canonicalize-ch
    pub(crate) fn generate_uppercase(&mut self) {
        let mut fold_pairs = Vec::new();

        // The full uppercase of the code points listed in SpecialCasing.txt. Skip
        // the conditional entries, which apply only in a given language or context.
        let special_uppercase: HashMap<u32, &[Codepoint]> = self
            .special_case_mappings
            .iter()
            .filter(|m| m.conditions.is_empty())
            .map(|m| (m.codepoint.value(), m.uppercase.as_slice()))
            .collect();

        for data in &self.data {
            let orig = data.codepoint.value();
            let upper = match special_uppercase.get(&orig) {
                Some(&[upper]) => upper.value(),
                Some(_) => continue,
                None => match data.simple_uppercase_mapping {
                    Some(upper) => upper.value(),
                    None => continue,
                },
            };
            if upper == orig || orig > 0xFFFF || upper > 0xFFFF || (orig >= 0x80 && upper < 0x80) {
                continue;
            }
            fold_pairs.push(FoldPair {
                orig,
                folded: upper,
            });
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
                "FoldRange::from({start:#04X}, {length}, {delta}, {modulo}),",
                start = db.first().orig,
                length = db.length(),
                delta = db.delta(),
                modulo = db.stride().unwrap_or(1),
            ));
        }

        self.scope.raw(format!(
            "pub(crate) const TO_UPPERCASE: [FoldRange; {}] = [\n    {}\n];",
            delta_blocks.len(),
            lines.join("\n    ")
        ));
    }
}
