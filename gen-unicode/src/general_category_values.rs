use crate::{GenUnicode, codepoints_to_range, merge_sorted_ranges};
use codegen::{Block, Enum, Function};
use std::collections::HashMap;

impl GenUnicode {
    pub(crate) fn generate_general_category(&mut self) {
        let mut property_enum = Enum::new("UnicodePropertyValueGeneralCategory");
        property_enum
            .vis("pub")
            .derive("Debug")
            .derive("Clone")
            .derive("Copy");

        let mut property_from_str_fn =
            Function::new("unicode_property_value_general_category_from_str");
        property_from_str_fn
            .arg("s", "&str")
            .ret("Option<UnicodePropertyValueGeneralCategory>")
            .vis("pub")
            .line("use UnicodePropertyValueGeneralCategory::*;");
        let mut property_from_str_fn_match_block = Block::new("match s");

        // PROPERTY_MAP numbers the binary properties first, then the general
        // categories in enum order. This is the number of the first category, so
        // a category's number is `first_number + category as u16`.
        let first_number = self.property_intervals.len();
        property_enum.doc(format!(
            "The number of a stored category in PROPERTY_MAP is {first_number} plus its enum value."
        ));

        for (alias0, alias1, orig_name, name) in GENERAL_CATEGORY_VALUES {
            let mut codepoints = Vec::new();

            for row in &self.derived_general_category {
                if row.general_category == *alias1 {
                    codepoints.push(codepoints_to_range(&row.codepoints));
                }
            }

            codepoints.sort();
            merge_sorted_ranges(&mut codepoints);

            self.property_intervals
                .push((orig_name.to_uppercase(), codepoints));

            property_enum.new_variant(*name);

            property_from_str_fn_match_block.line(if alias0.is_empty() {
                format!("\"{}\" | \"{}\" => Some({}),", alias1, orig_name, name)
            } else {
                format!(
                    "\"{}\" | \"{}\" | \"{}\" => Some({}),",
                    alias0, alias1, orig_name, name
                )
            });
        }

        let mut code_points_fn = Function::new("general_category_property_value_code_points");
        code_points_fn
            .vis("pub(crate)")
            .arg("value", "UnicodePropertyValueGeneralCategory")
            .ret("CodePointSet")
            .line("use UnicodePropertyValueGeneralCategory::*;");
        let mut match_block =
            Block::new("let members: &[UnicodePropertyValueGeneralCategory] = match value");

        // These are unions of the categories above, so they are left out of the map.
        for (alias0, alias1, orig_name, name, _, alias1_names) in GENERAL_CATEGORY_VALUES_DERIVED {
            let members: Vec<&str> = alias1_names
                .split(',')
                .map(|member| {
                    let (_, _, _, name) = GENERAL_CATEGORY_VALUES
                        .iter()
                        .find(|(_, alias1, _, _)| *alias1 == member)
                        .expect("unknown general category");
                    *name
                })
                .collect();

            property_enum.new_variant(*name);

            match_block.line(format!("{} => &[{}],", name, members.join(", ")));

            property_from_str_fn_match_block.line(if alias0.is_empty() {
                format!("\"{}\" | \"{}\" => Some({}),", alias1, orig_name, name)
            } else {
                format!(
                    "\"{}\" | \"{}\" | \"{}\" => Some({}),",
                    alias0, alias1, orig_name, name
                )
            });
        }

        match_block
            .line(format!(
                "_ => return PROPERTY_MAP.code_points({first_number} + value as u16),"
            ))
            .after(";");
        let mut members_block = Block::new("for &member in members");
        members_block.line("set.add_set(general_category_property_value_code_points(member));");
        code_points_fn
            .push_block(match_block)
            .line("let mut set = CodePointSet::new();")
            .push_block(members_block)
            .line("set");

        property_from_str_fn_match_block.line("_ => None,");
        property_from_str_fn.push_block(property_from_str_fn_match_block);

        self.scope
            .push_fn(code_points_fn)
            .push_enum(property_enum)
            .push_fn(property_from_str_fn);
    }

    pub(crate) fn generate_general_category_tests(&mut self) {
        let mut char_map: HashMap<&str, Vec<(u32, u32)>> = HashMap::new();

        for (alias0, alias1, orig_name, name) in GENERAL_CATEGORY_VALUES {
            // We skip surrogates, as rust does not allow them as chars.
            if *name == "Surrogate" {
                continue;
            }

            let mut chars = Vec::new();

            for row in &self.derived_general_category {
                if row.general_category == *alias1 {
                    chars.push(codepoints_to_range(&row.codepoints));
                }
            }

            char_map.insert(orig_name, chars.clone());

            self.scope_tests
                .new_fn(format!(
                    "unicode_escape_property_gc_{}",
                    name.to_lowercase()
                ))
                .attr("test")
                .line(format!(
                    "test_with_configs(unicode_escape_property_gc_{}_tc)",
                    name.to_lowercase()
                ));

            let f = self.scope_tests.new_fn(format!(
                "unicode_escape_property_gc_{}_tc",
                name.to_lowercase()
            ));

            f.arg("tc", "TestConfig");

            let code_points: Vec<String> = chars
                .iter()
                .map(|c| format!("\"\\u{{{:x}}}\"", c.0))
                .collect();

            f.line(format!(
                "static CODE_POINTS: [&str; {}] = [\n    {},\n];",
                code_points.len(),
                code_points.join(",\n    ")
            ));

            let mut regexes = vec![
                format!(r#""^\\p{{General_Category={}}}+$""#, orig_name),
                format!(r#""^\\p{{gc={}}}+$""#, orig_name),
                format!(r#""^\\p{{{}}}+$""#, orig_name),
            ];

            if !alias0.is_empty() {
                regexes.push(format!(r#""^\\p{{General_Category={}}}+$""#, alias0));
                regexes.push(format!(r#""^\\p{{gc={}}}+$""#, alias0));
                regexes.push(format!(r#""^\\p{{{}}}+$""#, alias0));
            }

            if !alias1.is_empty() {
                regexes.push(format!(r#""^\\p{{General_Category={}}}+$""#, alias1));
                regexes.push(format!(r#""^\\p{{gc={}}}+$""#, alias1));
                regexes.push(format!(r#""^\\p{{{}}}+$""#, alias1));
            }

            f.line(format!(
                "const REGEXES: [&str; {}] = [\n    {},\n];",
                regexes.len(),
                regexes.join(",\n    ")
            ));

            let mut b = Block::new("for regex in REGEXES");
            b.line(r#"let regex = tc.compilef(regex, "u");"#);

            let mut bb = Block::new("for code_point in CODE_POINTS");
            bb.line("regex.test_succeeds(code_point);");

            b.push_block(bb);

            f.push_block(b);
        }

        for (alias0, alias1, orig_name, name, value_names_str, _) in GENERAL_CATEGORY_VALUES_DERIVED
        {
            let mut chars = Vec::new();

            for value_name in value_names_str.split(',') {
                if let Some(cs) = char_map.get(value_name) {
                    chars.append(&mut cs.clone());
                }
            }

            self.scope_tests
                .new_fn(format!(
                    "unicode_escape_property_gc_{}",
                    name.to_lowercase()
                ))
                .attr("test")
                .line(format!(
                    "test_with_configs(unicode_escape_property_gc_{}_tc)",
                    name.to_lowercase()
                ));

            let f = self.scope_tests.new_fn(format!(
                "unicode_escape_property_gc_{}_tc",
                name.to_lowercase()
            ));

            f.arg("tc", "TestConfig");

            let code_points: Vec<String> = chars
                .iter()
                .map(|c| format!("\"\\u{{{:x}}}\"", c.0))
                .collect();

            f.line(format!(
                "static CODE_POINTS: [&str; {}] = [\n    {},\n];",
                code_points.len(),
                code_points.join(",\n    ")
            ));

            let mut regexes = vec![
                format!(r#""^\\p{{General_Category={}}}+$""#, orig_name),
                format!(r#""^\\p{{gc={}}}+$""#, orig_name),
                format!(r#""^\\p{{{}}}+$""#, orig_name),
            ];

            if !alias0.is_empty() {
                regexes.push(format!(r#""^\\p{{General_Category={}}}+$""#, alias0));
                regexes.push(format!(r#""^\\p{{gc={}}}+$""#, alias0));
                regexes.push(format!(r#""^\\p{{{}}}+$""#, alias0));
            }

            if !alias1.is_empty() {
                regexes.push(format!(r#""^\\p{{General_Category={}}}+$""#, alias1));
                regexes.push(format!(r#""^\\p{{gc={}}}+$""#, alias1));
                regexes.push(format!(r#""^\\p{{{}}}+$""#, alias1));
            }

            f.line(format!(
                "const REGEXES: [&str; {}] = [\n    {},\n];",
                regexes.len(),
                regexes.join(",\n    ")
            ));

            let mut b = Block::new("for regex in REGEXES");
            b.line(r#"let regex = tc.compilef(regex, "u");"#);

            let mut bb = Block::new("for code_point in CODE_POINTS");
            bb.line("regex.test_succeeds(code_point);");

            b.push_block(bb);

            f.push_block(b);
        }
    }
}

// Structure: (Alias, Alias, Name, CamelCaseName, CommaSeparatedValueNames)
const GENERAL_CATEGORY_VALUES_DERIVED: &[(&str, &str, &str, &str, &str, &str); 8] = &[
    (
        "",
        "LC",
        "Cased_Letter",
        "CasedLetter",
        "Lowercase_Letter,Titlecase_Letter,Uppercase_Letter",
        "Ll,Lt,Lu",
    ),
    (
        "",
        "C",
        "Other",
        "Other",
        "Control,Format,Surrogate,Unassigned,Private_Use",
        "Cc,Cf,Cs,Cn,Co",
    ),
    (
        "",
        "L",
        "Letter",
        "Letter",
        "Lowercase_Letter,Modifier_Letter,Other_Letter,Titlecase_Letter,Uppercase_Letter",
        "Ll,Lm,Lo,Lt,Lu",
    ),
    (
        "Combining_Mark",
        "M",
        "Mark",
        "Mark",
        "Spacing_Mark,Enclosing_Mark,Nonspacing_Mark",
        "Mc,Me,Mn",
    ),
    (
        "",
        "N",
        "Number",
        "Number",
        "Decimal_Number,Letter_Number,Other_Number",
        "Nd,Nl,No",
    ),
    (
        "punct",
        "P",
        "Punctuation",
        "Punctuation",
        "Connector_Punctuation,Dash_Punctuation,Close_Punctuation,Final_Punctuation,Initial_Punctuation,Other_Punctuation,Open_Punctuation",
        "Pc,Pd,Pe,Pf,Pi,Po,Ps",
    ),
    (
        "",
        "S",
        "Symbol",
        "Symbol",
        "Currency_Symbol,Modifier_Symbol,Math_Symbol,Other_Symbol",
        "Sc,Sk,Sm,So",
    ),
    (
        "",
        "Z",
        "Separator",
        "Separator",
        "Line_Separator,Paragraph_Separator,Space_Separator",
        "Zl,Zp,Zs",
    ),
];

// Structure: (Alias, Alias, Name, CamelCaseName)
const GENERAL_CATEGORY_VALUES: &[(&str, &str, &str, &str); 30] = &[
    ("", "Pe", "Close_Punctuation", "ClosePunctuation"),
    ("", "Pc", "Connector_Punctuation", "ConnectorPunctuation"),
    ("cntrl", "Cc", "Control", "Control"),
    ("", "Sc", "Currency_Symbol", "CurrencySymbol"),
    ("", "Pd", "Dash_Punctuation", "DashPunctuation"),
    ("digit", "Nd", "Decimal_Number", "DecimalNumber"),
    ("", "Me", "Enclosing_Mark", "EnclosingMark"),
    ("", "Pf", "Final_Punctuation", "FinalPunctuation"),
    ("", "Cf", "Format", "Format"),
    ("", "Pi", "Initial_Punctuation", "InitialPunctuation"),
    ("", "Nl", "Letter_Number", "LetterNumber"),
    ("", "Zl", "Line_Separator", "LineSeparator"),
    ("", "Ll", "Lowercase_Letter", "LowercaseLetter"),
    ("", "Sm", "Math_Symbol", "MathSymbol"),
    ("", "Lm", "Modifier_Letter", "ModifierLetter"),
    ("", "Sk", "Modifier_Symbol", "ModifierSymbol"),
    ("", "Mn", "Nonspacing_Mark", "NonspacingMark"),
    ("", "Ps", "Open_Punctuation", "OpenPunctuation"),
    ("", "Lo", "Other_Letter", "OtherLetter"),
    ("", "No", "Other_Number", "OtherNumber"),
    ("", "Po", "Other_Punctuation", "OtherPunctuation"),
    ("", "So", "Other_Symbol", "OtherSymbol"),
    ("", "Zp", "Paragraph_Separator", "ParagraphSeparator"),
    ("", "Co", "Private_Use", "PrivateUse"),
    ("", "Zs", "Space_Separator", "SpaceSeparator"),
    ("", "Mc", "Spacing_Mark", "SpacingMark"),
    ("", "Cs", "Surrogate", "Surrogate"),
    ("", "Lt", "Titlecase_Letter", "TitlecaseLetter"),
    ("", "Cn", "Unassigned", "Unassigned"),
    ("", "Lu", "Uppercase_Letter", "UppercaseLetter"),
];
