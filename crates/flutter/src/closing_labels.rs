//! Lightweight Dart closing labels for multi-line widget constructors.
//!
//! Dart Code displays the constructor name next to the closing parenthesis of
//! multi-line widget expressions (for example `),` after a long `Scaffold(`
//! call). This module computes those annotations in a string- and
//! comment-aware way, without a full Dart parser or language server.
//!
//! The core entry point is [`closing_labels`], which returns labels sorted by
//! line and column. The editor UI can render them as inline hints when
//! `flutter.show_closing_labels` is enabled.

use serde::{Deserialize, Serialize};

/// A closing label produced for a multi-line constructor call.
///
/// Line and column indices are zero-based. `column` is the byte offset (within
/// the line) of the closing `)`, matching editor point coordinates for ASCII
/// prefixes.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ClosingLabel {
    pub line: usize,
    pub column: usize,
    pub label: String,
    /// Zero-based line where the labelled constructor was opened.
    pub open_line: usize,
}

impl ClosingLabel {
    /// Render the label hint the way it appears after the closing parenthesis.
    pub fn hint_text(&self) -> String {
        self.label.clone()
    }
}

/// Compute closing labels for Dart source.
///
/// Only calls whose callee looks like a widget constructor (starts with an
/// uppercase letter, including named constructors such as `ListView.builder`)
/// and whose parentheses span more than one line are returned.
pub fn closing_labels(source: &str) -> Vec<ClosingLabel> {
    let code = mask_non_code(source.as_bytes());
    let mut labels = Vec::new();
    let mut stack: Vec<OpenParen> = Vec::new();

    let mut line = 0usize;
    let mut line_start = 0usize;
    let mut index = 0usize;
    while index < code.len() {
        let byte = code[index];
        match byte {
            b'\n' => {
                line += 1;
                index += 1;
                line_start = index;
            }
            b'(' => {
                let callee = callee_before(&code, index);
                let label = callee
                    .as_deref()
                    .and_then(widget_constructor_label);
                stack.push(OpenParen {
                    label,
                    open_line: line,
                    open_index: index,
                });
                index += 1;
            }
            b')' => {
                if let Some(open) = stack.pop() {
                    if let Some(label) = open.label {
                        if line > open.open_line {
                            labels.push(ClosingLabel {
                                line,
                                column: index - line_start,
                                label,
                                open_line: open.open_line,
                            });
                        }
                    }
                }
                index += 1;
            }
            _ => {
                index += 1;
            }
        }
    }

    labels.sort();
    labels
}

/// Find the label to show at `line` (zero-based).
///
/// When several labelled calls close on the same line, the innermost (last)
/// one wins.
pub fn closing_label_at(labels: &[ClosingLabel], line: usize) -> Option<&ClosingLabel> {
    labels
        .iter()
        .filter(|label| label.line == line)
        .max_by_key(|label| label.column)
}

/// Labels for a single line as `(column, label)` pairs in source order.
pub fn labels_on_line(labels: &[ClosingLabel], line: usize) -> Vec<(usize, &str)> {
    let mut on_line: Vec<&ClosingLabel> = labels.iter().filter(|l| l.line == line).collect();
    on_line.sort_by_key(|label| label.column);
    on_line
        .into_iter()
        .map(|label| (label.column, label.label.as_str()))
        .collect()
}

struct OpenParen {
    label: Option<String>,
    open_line: usize,
    #[allow(dead_code)]
    open_index: usize,
}

/// Extract the dotted identifier chain immediately preceding `(` in masked
/// code. Whitespace between the callee and `(` is skipped.
fn callee_before(code: &[u8], paren_index: usize) -> Option<String> {
    let mut end = paren_index;
    while end > 0 && code[end - 1].is_ascii_whitespace() {
        end -= 1;
    }
    let mut start = end;
    while start > 0 {
        let byte = code[start - 1];
        if byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$' || byte == b'.' {
            start -= 1;
        } else {
            break;
        }
    }
    if start == end {
        return None;
    }
    let chain = std::str::from_utf8(&code[start..end]).ok()?;
    let chain = chain.trim_matches('.');
    if chain.is_empty() {
        return None;
    }
    Some(chain.to_string())
}

/// Decide whether a callee chain names a widget constructor and return the
/// label text. `ListView.builder` -> `ListView.builder`,
/// `widgets.Text` -> `Text`, `setState` -> `None`.
pub fn widget_constructor_label(callee: &str) -> Option<String> {
    let segments: Vec<&str> = callee.split('.').filter(|s| !s.is_empty()).collect();
    if segments.is_empty() {
        return None;
    }
    let last = *segments.last()?;
    let starts_upper = |s: &str| {
        s.chars()
            .next()
            .is_some_and(|c| c.is_uppercase() && c.is_ascii_uppercase())
    };

    if starts_upper(last) {
        // Ignore all-caps identifiers that are constants rather than types
        // (e.g. `API_URL(` is not a call, but tolerate conventional constants).
        if last.len() > 1 && last.chars().all(|c| c.is_ascii_uppercase() || c == '_') {
            return None;
        }
        return Some(last.to_string());
    }

    // Named constructor: `Type.named(...)`.
    if segments.len() >= 2 {
        let owner = segments[segments.len() - 2];
        if starts_upper(owner) && is_lower_identifier(last) {
            return Some(format!("{owner}.{last}"));
        }
    }
    None
}

fn is_lower_identifier(segment: &str) -> bool {
    segment
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c == '_' || c == '$')
}

/// Replace string literals and comments with spaces so parentheses inside them
/// are ignored. The returned vector has the same length as the input and
/// preserves newlines (so line numbers stay aligned).
pub(crate) fn mask_non_code(source: &[u8]) -> Vec<u8> {
    let mut masked = source.to_vec();
    let mut index = 0usize;

    let mask_range = |masked: &mut Vec<u8>, from: usize, to: usize| {
        for byte in &mut masked[from..to] {
            if *byte != b'\n' && *byte != b'\r' {
                *byte = b' ';
            }
        }
    };

    while index < source.len() {
        let byte = source[index];

        // Line comment.
        if byte == b'/' && source.get(index + 1) == Some(&b'/') {
            let start = index;
            index += 2;
            while index < source.len() && source[index] != b'\n' {
                index += 1;
            }
            mask_range(&mut masked, start, index);
            continue;
        }

        // Nested block comment.
        if byte == b'/' && source.get(index + 1) == Some(&b'*') {
            let start = index;
            index += 2;
            let mut depth = 1usize;
            while index < source.len() && depth > 0 {
                if source[index] == b'/' && source.get(index + 1) == Some(&b'*') {
                    depth += 1;
                    index += 2;
                } else if source[index] == b'*' && source.get(index + 1) == Some(&b'/') {
                    depth -= 1;
                    index += 2;
                } else {
                    index += 1;
                }
            }
            mask_range(&mut masked, start, index.min(source.len()));
            continue;
        }

        // Raw string: `r'...'`, `r"..."`, `r'''...'''`, `r"""..."""`.
        let raw = byte == b'r'
            && matches!(source.get(index + 1), Some(b'\'') | Some(b'"'))
            && !(index > 0
                && (source[index - 1].is_ascii_alphanumeric()
                    || source[index - 1] == b'_'
                    || source[index - 1] == b'$'));
        if raw || byte == b'\'' || byte == b'"' {
            let start = index;
            let quote = if raw { source[index + 1] } else { byte };
            let content_start = if raw { index + 2 } else { index + 1 };
            let triple = source.get(content_start) == Some(&quote)
                && source.get(content_start + 1) == Some(&quote);
            let mut cursor = if triple { content_start + 2 } else { content_start };
            // Single-line strings stop at the closing quote, an unescaped
            // newline (malformed source) or EOF.
            while cursor < source.len() {
                let current = source[cursor];
                if triple {
                    if current == quote
                        && source.get(cursor + 1) == Some(&quote)
                        && source.get(cursor + 2) == Some(&quote)
                    {
                        cursor += 3;
                        break;
                    }
                    if !raw && current == b'\\' {
                        cursor += 2;
                        continue;
                    }
                    if !raw && current == b'$' && source.get(cursor + 1) == Some(&b'{') {
                        cursor = skip_interpolation(source, cursor + 2);
                        continue;
                    }
                    cursor += 1;
                } else {
                    if current == quote {
                        cursor += 1;
                        break;
                    }
                    if current == b'\n' {
                        break;
                    }
                    if !raw && current == b'\\' {
                        cursor += 2;
                        continue;
                    }
                    if !raw && current == b'$' && source.get(cursor + 1) == Some(&b'{') {
                        cursor = skip_interpolation(source, cursor + 2);
                        continue;
                    }
                    cursor += 1;
                }
            }
            index = cursor.min(source.len());
            mask_range(&mut masked, start, index);
            continue;
        }

        index += 1;
    }

    masked
}

/// Skip a `${ ... }` string interpolation body (starting after `${`),
/// accounting for nested braces. Returns the index just past the matching `}`.
fn skip_interpolation(source: &[u8], start: usize) -> usize {
    let mut index = start;
    let mut depth = 1usize;
    while index < source.len() && depth > 0 {
        match source[index] {
            b'{' => depth += 1,
            b'}' => depth -= 1,
            _ => {}
        }
        index += 1;
    }
    index
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"import 'package:flutter/material.dart';

class MyHomePage extends StatelessWidget {
  const MyHomePage({super.key});

  @override
  Widget build(BuildContext context) {
    return MaterialApp(
      title: 'Demo (with parens)',
      home: Scaffold(
        appBar: AppBar(title: const Text('Home')),
        body: Center(
          child: ElevatedButton(
            onPressed: () {
              setState(() {});
              // A comment with an unmatched ( parenthesis
            },
            child: const Text('Press'),
          ),
        ),
      ),
    );
  }
}
"#;

    #[test]
    fn finds_closing_labels_for_multiline_constructors() {
        let labels = closing_labels(SAMPLE);
        let by_line: Vec<(usize, &str)> = labels
            .iter()
            .map(|label| (label.line, label.label.as_str()))
            .collect();
        // Lines are zero-based:
        //  18: `          ),` closes ElevatedButton( (opened line 12)
        //  19: `        ),` closes Center( (opened line 11)
        //  20: `      ),` closes Scaffold( (opened line 9)
        //  21: `    );` closes MaterialApp( (opened line 7)
        assert_eq!(
            by_line,
            vec![
                (18, "ElevatedButton"),
                (19, "Center"),
                (20, "Scaffold"),
                (21, "MaterialApp"),
            ],
            "raw labels: {labels:#?}"
        );
        assert_eq!(labels.last().unwrap().line, 21);
        assert_eq!(labels.last().unwrap().column, 4);
        assert_eq!(labels.last().unwrap().open_line, 7);
        assert_eq!(labels.last().unwrap().hint_text(), "MaterialApp");

        // Single-line calls like `AppBar(title: const Text('Home'))` and
        // `const MyHomePage({super.key})` are ignored.
        assert!(labels.iter().all(|l| l.label != "AppBar" && l.label != "Text"));
    }

    #[test]
    fn resolves_named_constructors_and_prefixed_types() {
        let source = [
            "final route = MaterialPageRoute(",
            "  builder: (_) => MyPage(),",
            ");",
            "final list = ListView.builder(",
            "  itemCount: 3,",
            "  itemBuilder: (context, index) => widgets.Text(",
            "    '$index',",
            "  ),",
            ");",
            "final single = ListView.separated(itemBuilder: f());",
            "",
        ]
        .join("\n");
        let labels = closing_labels(&source);
        assert_eq!(
            labels,
            vec![
                ClosingLabel {
                    line: 2,
                    column: 0,
                    label: "MaterialPageRoute".into(),
                    open_line: 0,
                },
                ClosingLabel {
                    line: 7,
                    column: 2,
                    label: "Text".into(),
                    open_line: 5,
                },
                ClosingLabel {
                    line: 8,
                    column: 0,
                    label: "ListView.builder".into(),
                    open_line: 3,
                },
            ]
        );
        assert_eq!(closing_label_at(&labels, 7).unwrap().label, "Text");
        assert!(closing_label_at(&labels, 3).is_none());
        assert_eq!(labels_on_line(&labels, 8), vec![(0, "ListView.builder")]);
    }

    #[test]
    fn ignores_parentheses_in_strings_comments_and_interpolations() {
        let source = r#"
        // MaterialApp( in a line comment
        /* Scaffold(
             Center( /* nested comment ) */
           ) */
        final s = "Container( not a widget (";
        final t = '''
        Scaffold(
        ''';
        final raw = r'Center(';
        final interp = 'value: ${MaterialApp(
          home: null,
        )} tail )';
        final actual = Column(
          children: [Text('a'), Text('b')],
        );
"#;
        let labels = closing_labels(source);
        // Only the real `Column(` spanning lines counts. Strings/comments and
        // interpolated expressions are masked.
        assert_eq!(
            labels,
            vec![ClosingLabel {
                line: 15,
                column: 8,
                label: "Column".into(),
                open_line: 13,
            }],
            "labels: {labels:#?}"
        );
    }

    #[test]
    fn masks_source_without_changing_length_or_newlines() {
        let source = "final a = 'hi (there)'; // comment (\n/* block\n) */ final b = 1;\n";
        let masked = mask_non_code(source.as_bytes());
        assert_eq!(masked.len(), source.len());
        assert_eq!(
            masked.iter().filter(|b| **b == b'\n').count(),
            source.matches('\n').count()
        );
        let masked_text = String::from_utf8(masked).unwrap();
        assert!(!masked_text.contains("hi"));
        assert!(!masked_text.contains("comment"));
        assert!(masked_text.contains("final b = 1;"));
        assert!(masked_text.contains("final a ="));
    }

    #[test]
    fn excludes_non_widget_callees() {
        assert_eq!(widget_constructor_label("Scaffold"), Some("Scaffold".into()));
        assert_eq!(
            widget_constructor_label("ListView.builder"),
            Some("ListView.builder".into())
        );
        assert_eq!(
            widget_constructor_label("widgets.Text"),
            Some("Text".into())
        );
        assert_eq!(widget_constructor_label("setState"), None);
        assert_eq!(widget_constructor_label("if"), None);
        assert_eq!(widget_constructor_label("API_URL"), None);
        assert_eq!(widget_constructor_label("foo.bar"), None);
        assert_eq!(widget_constructor_label(""), None);
    }

    #[test]
    fn empty_and_single_line_sources_have_no_labels() {
        assert!(closing_labels("").is_empty());
        assert!(closing_labels("void main() { runApp(const MyApp()); }").is_empty());
        assert!(closing_labels("final x = Text(\n  'a',\n);\n").len() == 1);
        // Unbalanced close doesn't panic.
        assert!(closing_labels("))) (((").is_empty());
    }
}
