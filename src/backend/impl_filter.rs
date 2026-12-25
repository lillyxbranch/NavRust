//! Row filters shared by implementation and reference collectors: drop
//! derive-generated attribute rows, macro-invocation argument rows, duplicate
//! snippets, and synthetic `Self` lines for type aliases.

use crate::backend::LocationRow;
use std::collections::HashSet;

pub(crate) fn rendered_source_snippet(rendered: &str) -> &str {
    match rendered.split_once(": ") {
        Some((_, snippet)) => snippet,
        None => rendered,
    }
}

pub(crate) fn is_derive_snippet(snippet: &str) -> bool {
    snippet.trim_start().starts_with("#[derive")
}

/// Identifier followed by optional comma / parenthesized content, with no
/// `impl` keyword: the shape of a macro invocation argument such as `Volume,`.
pub(crate) fn is_macro_argument_snippet(snippet: &str) -> bool {
    let t = snippet.trim();
    if t.is_empty() || t.contains("impl") {
        return false;
    }
    let ident_len = t
        .char_indices()
        .find(|(_, c)| !(c.is_alphanumeric() || *c == '_'))
        .map(|(i, _)| i)
        .unwrap_or(t.len());
    if ident_len == 0 {
        return false;
    }
    let rest = t[ident_len..].trim_start();
    rest.is_empty() || rest.starts_with(',') || rest.starts_with('(') || rest.starts_with('!')
}

/// Filter implementation rows and dedupe identical `(path, line, source line)`
/// text (derive attributes at the same line repeat with different columns).
pub(crate) fn filter_implementation_rows(rows: Vec<LocationRow>) -> Vec<LocationRow> {
    let mut seen: HashSet<(String, u32, String)> = HashSet::new();
    let mut out: Vec<LocationRow> = Vec::new();
    for row in rows {
        let snippet = rendered_source_snippet(&row.rendered);
        let trimmed = snippet.trim();
        if is_derive_snippet(trimmed) || is_macro_argument_snippet(trimmed) {
            continue;
        }
        let key = (row.path.clone(), row.start_line, snippet.to_string());
        if !seen.insert(key) {
            continue;
        }
        out.push(row);
    }
    out
}

/// A type alias cannot have impls; drop the synthetic `Self` lines RA reports
/// inside unrelated generic impls.
pub(crate) fn filter_type_alias_self_rows(rows: Vec<LocationRow>) -> Vec<LocationRow> {
    rows.into_iter()
        .filter(|row| {
            let t = rendered_source_snippet(&row.rendered).trim();
            !(t.starts_with("Self") || t.contains("-> Self"))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{
        filter_implementation_rows, filter_type_alias_self_rows, is_macro_argument_snippet,
    };
    use crate::backend::LocationRow;

    fn row(path: &str, line: u32, snippet: &str) -> LocationRow {
        LocationRow {
            path: path.to_string(),
            start_line: line,
            start_char: 0,
            end_line: line,
            end_char: 1,
            rendered: format!("{path}:{}:1: {}", line + 1, snippet),
        }
    }

    #[test]
    fn derive_rows_are_filtered_and_duplicates_removed() {
        let rows = vec![
            row("crates/demo/src/widget.rs", 156, "impl Widget"),
            row(
                "crates/demo/src/widget.rs",
                150,
                "#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]",
            ),
            row(
                "crates/demo/src/widget.rs",
                150,
                "#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]",
            ),
            row("crates/demo/src/widget.rs", 58, "impl Gadget"),
            row(
                "crates/demo/src/widget.rs",
                57,
                "#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]",
            ),
            row("crates/demo/src/widget.rs", 70, "impl Iterator for Gadget"),
        ];
        let kept = filter_implementation_rows(rows);
        let lines: Vec<&str> = kept.iter().map(|r| r.rendered.as_str()).collect();
        assert_eq!(
            lines,
            vec![
                "crates/demo/src/widget.rs:157:1: impl Widget",
                "crates/demo/src/widget.rs:59:1: impl Gadget",
                "crates/demo/src/widget.rs:71:1: impl Iterator for Gadget",
            ]
        );
    }

    #[test]
    fn identical_snippets_on_different_lines_are_both_kept() {
        let rows = vec![
            row(
                "crates/demo/src/widget.rs",
                113,
                "fn update(&mut self, buffer: &mut [u8]) -> Result<(), DemoError> {",
            ),
            row(
                "crates/demo/src/widget.rs",
                273,
                "fn update(&mut self, buffer: &mut [u8]) -> Result<(), DemoError> {",
            ),
        ];
        let kept = filter_implementation_rows(rows);
        assert_eq!(kept.len(), 2);
    }

    #[test]
    fn macro_argument_rows_are_filtered() {
        assert!(is_macro_argument_snippet("Alpha,"));
        assert!(is_macro_argument_snippet("Widget"));
        assert!(is_macro_argument_snippet("Beta(value)"));
        assert!(is_macro_argument_snippet(
            "make_widget!(Beta, beta, \"demo.beta\", \"A demo beta value.\");"
        ));
        assert!(!is_macro_argument_snippet("impl Marker for Gadget"));
        assert!(!is_macro_argument_snippet("pub struct Widget;"));
        let rows = vec![
            row("crates/demo/src/types.rs", 166, "Alpha,"),
            row("crates/demo/src/types.rs", 172, "Beta,"),
            row("crates/demo/src/types.rs", 258, "impl Marker for Gadget"),
        ];
        let kept = filter_implementation_rows(rows);
        assert_eq!(kept.len(), 1);
        assert_eq!(
            kept[0].rendered,
            "crates/demo/src/types.rs:259:1: impl Marker for Gadget"
        );
    }

    #[test]
    fn type_alias_self_rows_are_filtered_but_real_references_kept() {
        let rows = vec![
            row("crates/demo/src/types.rs", 372, "pub items: Vec<Marker>,"),
            row("crates/demo/src/types.rs", 298, "Self {"),
            row("crates/demo/src/types.rs", 299, "Self"),
            row("crates/demo/src/types.rs", 326, ") -> Self {"),
        ];
        let kept = filter_type_alias_self_rows(rows);
        let lines: Vec<&str> = kept.iter().map(|r| r.rendered.as_str()).collect();
        assert_eq!(
            lines,
            vec!["crates/demo/src/types.rs:373:1: pub items: Vec<Marker>,"]
        );
    }
}
