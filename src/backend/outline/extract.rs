use crate::core::{module_name_is_test, NResult, NavError, TestRange};
use ast_grep_core::tree_sitter::LanguageExt;
use ast_grep_language::SupportLang;
use ast_grep_outline::combined_extractor::CombinedExtractors;
use ast_grep_outline::extractor::parse_outline_rules;
use ast_grep_outline::model::{OutlineItem, SourceRange, SymbolType};
use ast_grep_outline::DEFAULT_OUTLINE_RULES;
use std::collections::HashSet;

pub(crate) static OUTLINE_EXTRACTORS: std::sync::OnceLock<
    Result<CombinedExtractors<SupportLang>, String>,
> = std::sync::OnceLock::new();

/// Keep only the Rust YAML documents from the bundled outline rules before
/// deserializing: navrust compiles only the Rust tree-sitter grammar
/// (`ast-grep-language` with `default-features = false`,
/// `features = ["tree-sitter-rust"]`), so deserializing other languages'
/// `SupportLang` variants would fail with "is not supported".
fn rust_outline_rules_yaml() -> String {
    DEFAULT_OUTLINE_RULES
        .split("\n---\n")
        .filter(|doc| doc.lines().any(|l| l.trim() == "language: Rust"))
        .collect::<Vec<_>>()
        .join("\n---\n")
}

pub(crate) fn outline_extractors() -> NResult<&'static CombinedExtractors<SupportLang>> {
    let cell = OUTLINE_EXTRACTORS.get_or_init(|| {
        let yaml = rust_outline_rules_yaml();
        let rules = parse_outline_rules::<SupportLang>(&yaml).map_err(|e| e.to_string())?;
        if !rules
            .iter()
            .all(|rule| rule.common().language == SupportLang::Rust)
        {
            return Err("outline rules must be Rust-only".to_string());
        }
        CombinedExtractors::try_from(rules, &Default::default()).map_err(|e| e.to_string())
    });
    match cell {
        Ok(c) => Ok(c),
        Err(e) => Err(NavError::backend_failed(format!(
            "cannot compile ast-grep outline rules: {e}"
        ))),
    }
}

pub fn inclusive_end_line_0(range: &SourceRange) -> usize {
    // LSP-ish end ranges may point at column 0 of the next line.
    if range.end.column == 0 && range.end.line > range.start.line {
        range.end.line - 1
    } else {
        range.end.line
    }
}

pub fn line_range_text(start: u64, end: u64) -> String {
    format!("L{}-{}", start, end.max(start))
}

fn cfg_test_attribute_text(text: &str) -> bool {
    let normalized: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    normalized == "#[cfg(test)]" || normalized.starts_with("#[cfg(test,")
}

fn first_item_line_after<D: ast_grep_core::Doc>(
    node: &ast_grep_core::Node<'_, D>,
) -> Option<usize> {
    let mut sibling = node.next();
    while let Some(next) = sibling {
        match next.kind().as_ref() {
            "attribute_item" | "inner_attribute_item" | "line_comment" | "block_comment" => {
                sibling = next.next();
            }
            _ => return Some(next.start_pos().line()),
        }
    }
    None
}

fn collect_cfg_test_decl_lines<D: ast_grep_core::Doc>(
    node: ast_grep_core::Node<'_, D>,
    out: &mut HashSet<usize>,
) {
    for child in node.children() {
        if child.kind() == "attribute_item" && cfg_test_attribute_text(&child.text()) {
            if let Some(line) = first_item_line_after(&child) {
                out.insert(line);
            }
        }
        collect_cfg_test_decl_lines(child, out);
    }
}

/// 0-based line indices of items annotated by a `#[cfg(test)]` attribute.
/// Detection uses the tree-sitter AST (so `#[cfg(test)]` text inside string
/// literals or comments is ignored); the reported line is the first
/// non-attribute/non-comment item line after the attribute (same line works).
pub fn cfg_test_decl_lines(source: &str) -> HashSet<usize> {
    let grep = SupportLang::Rust.ast_grep(source);
    let mut out = HashSet::new();
    collect_cfg_test_decl_lines(grep.root(), &mut out);
    out
}

/// Test-scope ranges for an ast-grep outline of `source`: modules named
/// `tests`/`test`/`test_*`/`*_tests`/`*_test` and `#[cfg(test)]` items
/// (items and members). Lines are 1-based inclusive.
fn test_range_for_entry(e: &ast_grep_outline::model::OutlineEntry<'_>) -> TestRange {
    let start = e.range.start.line as u64 + 1;
    let end = (inclusive_end_line_0(&e.range) as u64 + 1).max(start);
    TestRange {
        start_line: start,
        end_line: end,
    }
}

fn push_unique_range(ranges: &mut Vec<TestRange>, r: TestRange) {
    if !ranges.contains(&r) {
        ranges.push(r);
    }
}

pub fn collect_test_ranges(source: &str, items: &[OutlineItem<'_>]) -> Vec<TestRange> {
    let cfg_lines = cfg_test_decl_lines(source);
    let mut ranges: Vec<TestRange> = Vec::new();
    for item in items {
        let e = &item.entry;
        let is_test_mod = e.symbol_type == SymbolType::Module && module_name_is_test(&e.name);
        if is_test_mod || cfg_lines.contains(&e.range.start.line) {
            push_unique_range(&mut ranges, test_range_for_entry(e));
        }
        for m in &item.members {
            if cfg_lines.contains(&m.entry.range.start.line) {
                push_unique_range(&mut ranges, test_range_for_entry(&m.entry));
            }
        }
    }
    ranges
}

/// Test-scope ranges for a source string (in-process ast-grep outline).
pub fn test_ranges_from_source(source: &str) -> NResult<Vec<TestRange>> {
    let extractors = outline_extractors()?;
    let grep = SupportLang::Rust.ast_grep(source);
    let items: Vec<OutlineItem<'_>> = extractors.extract(grep.root()).collect();
    Ok(collect_test_ranges(source, &items))
}
