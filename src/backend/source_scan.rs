//! Source-aware helpers for symbol locations: read the defining source line,
//! detect `use`/`pub use` (re-export) statements including multi-line trees,
//! and resolve file URIs.

use racli::symbol::Target as RacliTarget;
use std::path::{Path, PathBuf};

pub(crate) fn uri_to_path(uri: &str) -> Option<PathBuf> {
    url::Url::parse(uri).ok()?.to_file_path().ok()
}

pub(crate) fn source_lines_at_path(path: &Path) -> Option<Vec<String>> {
    std::fs::read_to_string(path)
        .ok()
        .map(|s| s.lines().map(str::to_string).collect())
}

pub(crate) fn source_lines_at_uri(uri: &str) -> Option<Vec<String>> {
    let path = uri_to_path(uri)?;
    source_lines_at_path(&path)
}

pub(crate) fn source_line_at_path(path: &Path, line0: u32) -> Option<String> {
    let lines = source_lines_at_path(path)?;
    lines.get(line0 as usize).cloned()
}

pub(crate) fn target_source_line(target: &RacliTarget) -> Option<String> {
    if let Some(sym) = &target.symbol {
        if let Some(lines) = source_lines_at_uri(&sym.uri) {
            if let Some(line) = lines.get(target.line as usize) {
                return Some(line.clone());
            }
        }
    }
    source_line_at_path(Path::new(&target.file_path), target.line)
}

fn line_starts_use(line: &str) -> bool {
    let mut s = line.trim_start();
    if let Some(rest) = s.strip_prefix("pub") {
        let rest = rest.trim_start();
        if let Some(after) = rest.strip_prefix('(') {
            let Some(end) = after.find(')') else {
                return false;
            };
            s = after[end + 1..].trim_start();
        } else {
            s = rest;
        }
    }
    let Some(rest) = s.strip_prefix("use") else {
        return false;
    };
    rest.is_empty() || rest.starts_with(|c: char| c.is_whitespace() || c == '{')
}

fn starts_with_item_keyword(line: &str) -> bool {
    let t = line.trim_start();
    let first: String = t
        .chars()
        .take_while(|c| c.is_alphanumeric() || *c == '_' || *c == '!')
        .collect();
    matches!(
        first.as_str(),
        "pub"
            | "fn"
            | "struct"
            | "enum"
            | "trait"
            | "impl"
            | "type"
            | "const"
            | "static"
            | "mod"
            | "let"
            | "if"
            | "match"
            | "for"
            | "while"
            | "loop"
            | "return"
            | "unsafe"
            | "async"
            | "extern"
            | "macro_rules!"
    ) || t.starts_with("#[")
}

fn looks_like_use_tree_line(line: &str) -> bool {
    let t = line.trim();
    if t.is_empty() || t.starts_with("//") {
        return true;
    }
    if line_starts_use(t) {
        return true;
    }
    if starts_with_item_keyword(t) {
        return false;
    }
    t.chars()
        .all(|c| c.is_alphanumeric() || matches!(c, '_' | ':' | ',' | '{' | '}' | '*' | ' '))
}

fn lines_for_path(path: &Path) -> Option<Vec<String>> {
    std::fs::read_to_string(path)
        .ok()
        .map(|s| s.lines().map(str::to_string).collect())
}

/// True when the 0-based `line0` belongs to a `use` / `pub use` declaration,
/// including a name inside a multi-line use tree.
pub(crate) fn is_use_declaration_in_lines(lines: &[String], line0: u32) -> bool {
    let idx = line0 as usize;
    let Some(target_line) = lines.get(idx) else {
        return false;
    };
    if line_starts_use(target_line) {
        return true;
    }
    if !looks_like_use_tree_line(target_line) {
        return false;
    }
    let mut i = idx;
    while i > 0 {
        i -= 1;
        let line = lines[i].trim();
        if line.is_empty() || line.starts_with("//") {
            continue;
        }
        if line.ends_with(';') || line.ends_with('}') {
            return false;
        }
        if line_starts_use(line) {
            return true;
        }
        if !looks_like_use_tree_line(line) {
            return false;
        }
    }
    false
}

pub(crate) fn is_use_declaration_at_path(path: &Path, line0: u32) -> bool {
    let Some(lines) = lines_for_path(path) else {
        return false;
    };
    is_use_declaration_in_lines(&lines, line0)
}

pub(crate) fn is_use_declaration_at_uri(uri: &str, line0: u32) -> bool {
    let Some(path) = uri_to_path(uri) else {
        return false;
    };
    is_use_declaration_at_path(&path, line0)
}

#[cfg(test)]
mod tests {
    use super::{is_use_declaration_at_path, source_line_at_path};

    fn write_file(text: &str) -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lib.rs");
        std::fs::write(&path, text).unwrap();
        (dir, path)
    }

    #[test]
    fn detects_single_line_and_multiline_use_declarations() {
        let text = "use std::fmt;\npub use foo::{Bar, Baz};\npub(crate) use a::b;\n";
        let (_dir, path) = write_file(text);
        assert!(is_use_declaration_at_path(&path, 0));
        assert!(is_use_declaration_at_path(&path, 1));
        assert!(is_use_declaration_at_path(&path, 2));
        assert_eq!(
            source_line_at_path(&path, 1).as_deref(),
            Some("pub use foo::{Bar, Baz};")
        );
    }

    #[test]
    fn detects_names_inside_multiline_use_trees_and_not_later_items() {
        let text = "use old::X;\npub use foo::{\n    bar::{\n        Baz,\n        Qux,\n    },\n};\n\npub enum E {\n    One,\n    Two,\n}\n";
        let (_dir, path) = write_file(text);
        for line in [2, 3, 4, 5] {
            assert!(is_use_declaration_at_path(&path, line), "line {line}");
        }
        assert!(is_use_declaration_at_path(&path, 0));
        for line in [6, 7, 8, 9, 10, 11] {
            assert!(!is_use_declaration_at_path(&path, line), "line {line}");
        }
    }

    #[test]
    fn ordinary_lines_after_a_use_are_not_mistaken_for_reexports() {
        let text = "use foo::Bar;\nfn f() {\n    let x = 1;\n}\n";
        let (_dir, path) = write_file(text);
        assert!(is_use_declaration_at_path(&path, 0));
        assert!(!is_use_declaration_at_path(&path, 1));
        assert!(!is_use_declaration_at_path(&path, 2));
        assert!(!is_use_declaration_at_path(&path, 3));
    }
}
