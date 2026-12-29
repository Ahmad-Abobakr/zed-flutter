//! Material icon name lookup and Dart source scanning.
//!
//! Flutter's `Icons.<name>` constants map to glyphs in the bundled
//! `MaterialIcons-Regular.otf` font. This module keeps that mapping and the
//! source scanning logic UI-independent so it can be unit-tested without GPUI.

use crate::closing_labels::mask_non_code;
use crate::material_icons_data::MATERIAL_ICONS;

/// Font family name exposed by `MaterialIcons-Regular.otf`.
pub const MATERIAL_ICONS_FONT_FAMILY: &str = "Material Icons";

/// A `Icons.<name>` reference found in Dart source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IconReference<'a> {
    /// Byte offset of `Icons` in the source text.
    pub start: usize,
    /// Byte offset just past the icon name.
    pub end: usize,
    /// Icon constant name, for example `add` or `home_outlined`.
    pub name: &'a str,
    /// Glyph rendered by the bundled Material Icons font.
    pub glyph: char,
}

/// Returns the Unicode codepoint for a Flutter `Icons.<name>` constant.
pub fn codepoint(name: &str) -> Option<u32> {
    MATERIAL_ICONS
        .binary_search_by_key(&name, |(icon_name, _)| *icon_name)
        .ok()
        .map(|index| MATERIAL_ICONS[index].1)
}

/// Returns the glyph character for a Flutter `Icons.<name>` constant.
pub fn glyph(name: &str) -> Option<char> {
    char::from_u32(codepoint(name)?)
}

/// Finds `Icons.<name>` references in Dart source, ignoring comments and
/// string literals. Offsets are byte offsets into `source`.
pub fn find_icon_references(source: &str) -> Vec<IconReference<'_>> {
    if !source.contains("Icons.") {
        return Vec::new();
    }

    let bytes = source.as_bytes();
    let masked = mask_non_code(bytes);
    let mut references = Vec::new();
    let mut index = 0usize;

    while index + 6 <= bytes.len() {
        let is_icons = masked[index..].starts_with(b"Icons")
            && masked.get(index + 5) == Some(&b'.')
            && (index == 0 || !is_identifier_continue(bytes[index - 1]));

        if !is_icons {
            index += 1;
            continue;
        }

        let name_start = index + 6;
        let mut name_end = name_start;
        while name_end < bytes.len() && is_identifier_continue(bytes[name_end]) {
            name_end += 1;
        }

        if name_end > name_start {
            let name = &source[name_start..name_end];
            if let Some(glyph) = glyph(name) {
                references.push(IconReference {
                    start: index,
                    end: name_end,
                    name,
                    glyph,
                });
            }
            index = name_end;
        } else {
            index += 1;
        }
    }

    references
}

fn is_identifier_continue(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$'
}

/// Maps a Material icon HTML tag (`<i class="material-icons-outlined">today</i>`)
/// found in Dart LSP documentation/hover text to a glyph.
///
/// The element's inner text is the base icon name, and the class carries the
/// style variant (`material-icons`, `material-icons-outlined`, `-rounded`, or
/// `-sharp`), so `today` + `outlined` resolves to the `today_outlined` glyph.
pub fn glyph_for_html_icon(class_attr: &str, name: &str) -> Option<char> {
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    let variant = class_attr.split_whitespace().find_map(|token| {
        token
            .strip_prefix("material-icons-")
            .filter(|variant| !variant.is_empty())
    });
    if let Some(variant) = variant {
        let suffix = format!("_{variant}");
        if !name.ends_with(&suffix) {
            let candidate = format!("{name}{suffix}");
            if let Some(glyph) = glyph(&candidate) {
                return Some(glyph);
            }
        }
    }
    glyph(name)
}

/// Maps a Dart analysis server completion item to a Material icon glyph.
///
/// Flutter reports Material icon completions with `detail == "IconData"` and a
/// `data.ref` pointing at the `Icons` constants in
/// `package:flutter/src/material/icons.dart`.
pub fn glyph_for_completion(
    label: &str,
    detail: Option<&str>,
    data_ref: Option<&str>,
) -> Option<char> {
    if detail != Some("IconData") {
        return None;
    }
    let data_ref = data_ref?;
    if !data_ref.contains("material/icons.dart;Icons;") {
        return None;
    }
    let label = label.strip_prefix("Icons.").unwrap_or(label);
    glyph(label).or_else(|| data_ref.rsplit(';').next().and_then(glyph))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_is_sorted_and_contains_common_icons() {
        assert!(MATERIAL_ICONS.windows(2).all(|pair| pair[0].0 < pair[1].0));
        assert_eq!(codepoint("add"), Some(0xe047));
        assert_eq!(codepoint("home"), Some(0xe318));
        assert_eq!(codepoint("zoom_out_map_rounded"), Some(0xf02cf));
        assert!(glyph("not_a_real_material_icon").is_none());
    }

    #[test]
    fn finds_icon_references_in_code_only() {
        let source = r#"import 'package:flutter/material.dart';

class Example extends StatelessWidget {
  Widget build(BuildContext context) {
    // Icons.comment_should_not_render
    const label = "Icons.also_not_in_a_string";
    return Row(children: [
      Icon(Icons.add),
      Icon(Icons.home_outlined),
      Text('prefix Icons.ignored'),
    ]);
  }
}
"#;
        let references = find_icon_references(source);
        let found: Vec<_> = references
            .iter()
            .map(|reference| (reference.name, reference.glyph))
            .collect();
        assert_eq!(
            found,
            vec![
                ("add", glyph("add").unwrap()),
                ("home_outlined", glyph("home_outlined").unwrap()),
            ]
        );

        let first = &references[0];
        assert_eq!(&source[first.start..first.end], "Icons.add");
    }

    #[test]
    fn resolves_completion_icons_from_flutter_metadata() {
        let data_ref = "package:flutter/src/material/icons.dart;Icons;home_outlined";
        assert_eq!(
            glyph_for_completion("home_outlined", Some("IconData"), Some(data_ref)),
            glyph("home_outlined")
        );
        assert_eq!(
            glyph_for_completion(
                "Icons.add",
                Some("IconData"),
                Some("package:flutter/src/material/icons.dart;Icons;add")
            ),
            glyph("add")
        );
        assert_eq!(
            glyph_for_completion(
                "zoom_out_map_rounded",
                Some("IconData"),
                Some("package:flutter/src/material/icons.dart;Icons;zoom_out_map_rounded")
            ),
            glyph("zoom_out_map_rounded")
        );
        assert_eq!(
            glyph_for_completion("home_outlined", Some("Function"), Some(data_ref)),
            None
        );
        assert_eq!(
            glyph_for_completion(
                "home_outlined",
                Some("IconData"),
                Some("package:other/icons.dart;Icons;home_outlined")
            ),
            None
        );
        assert_eq!(
            glyph_for_completion("not_an_icon", Some("IconData"), Some(data_ref)),
            glyph("home_outlined")
        );
    }

    #[test]
    fn resolves_html_icon_tags_with_variant_classes() {
        // The exact shape Dart emits in hover/completion documentation.
        assert_eq!(
            glyph_for_html_icon("material-icons-outlined md-36", "today"),
            glyph("today_outlined")
        );
        assert_eq!(glyph_for_html_icon("material-icons", "home"), glyph("home"));
        assert_eq!(
            glyph_for_html_icon("material-icons-rounded", "home"),
            glyph("home_rounded")
        );
        assert_eq!(
            glyph_for_html_icon("material-icons-sharp", "home"),
            glyph("home_sharp")
        );
        // Already-suffixed names are not double-suffixed.
        assert_eq!(
            glyph_for_html_icon("material-icons-outlined", "home_outlined"),
            glyph("home_outlined")
        );
        assert_eq!(glyph_for_html_icon("material-icons", "not_an_icon"), None);
        assert_eq!(glyph_for_html_icon("material-icons", "  "), None);
    }

    #[test]
    fn ignores_unknown_names_and_longer_identifiers() {
        let source = "MyIcons.add; Icons.unknown_icon; Icons.add_bogus; Icons.add;";
        let references = find_icon_references(source);
        assert_eq!(references.len(), 1);
        assert_eq!(references[0].name, "add");
    }

    #[test]
    fn handles_multiple_icons_unicode_offsets_and_escaped_strings() {
        let source = "// 😀 Icons.comment\r\nconst a = 'it\\'s Icons.hidden';\r\nIcon(Icons.add), Icon(Icons.home_outlined) Icons.zoom_out_map_rounded";
        let references = find_icon_references(source);
        assert_eq!(references.len(), 3);
        for reference in &references {
            assert_eq!(
                &source[reference.start..reference.end],
                format!("Icons.{}", reference.name)
            );
            assert_eq!(&source[reference.start + 6..reference.end], reference.name);
            assert_eq!(reference.glyph, glyph(reference.name).unwrap());
        }
        assert_eq!(references[0].name, "add");
        assert_eq!(references[1].name, "home_outlined");
        assert_eq!(references[2].name, "zoom_out_map_rounded");

        // Comments, block comments and string interpolation are all masked.
        let masked =
            "/* Icons.add */\nfinal s = \"${Icons.home} Icons.add\";\nIcon(Icons.home_outlined);";
        let refs = find_icon_references(masked);
        let names: Vec<_> = refs.iter().map(|r| r.name).collect();
        assert_eq!(names, vec!["home_outlined"]);
    }

    #[test]
    fn empty_source_and_sources_without_icons_are_fast() {
        assert!(find_icon_references("").is_empty());
        assert!(find_icon_references("class Plain {}").is_empty());
        assert!(find_icon_references("Icons.add").len() == 1);
    }

    #[test]
    fn bundled_material_icons_font_is_present() {
        let font = include_bytes!("../../../assets/fonts/material-icons/MaterialIcons-Regular.otf");
        assert!(font.len() > 1_000_000);
        assert_eq!(&font[..4], b"OTTO");
        let license =
            include_str!("../../../assets/fonts/material-icons/MaterialIcons_LICENSE.txt");
        assert!(license.contains("Attribution 4.0 International"));
    }
}
