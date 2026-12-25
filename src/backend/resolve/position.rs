//! Position-target validation and canonicalization to a symbol target.

use super::super::{uri_to_path, BackendState, Ctx};
use crate::core::{canonical, path_to_file_uri, NResult, NavError, CODE_INVALID_TARGET};
use racli::client::Client;
use racli::proto::racli::{LspDocumentSymbol, LspLocation, LspRange};
use racli::symbol::{PositionJson, RangeJson, SymbolMatch, Target as RacliTarget};
use std::path::{Path, PathBuf};

pub(crate) const INVALID_POSITION_HINT: &str =
    "provide a 1-based line/character inside the target file, or use a symbol target";

pub(crate) fn resolve_position_path(root: &Path, path: &str) -> PathBuf {
    let p = Path::new(path);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        root.join(p)
    }
}

fn position_path_error(message: String) -> NavError {
    NavError::new(CODE_INVALID_TARGET, message, INVALID_POSITION_HINT)
}

pub(crate) fn validate_position_path(root: &Path, path: &str) -> NResult<PathBuf> {
    let resolved = resolve_position_path(root, path);
    if !resolved.exists() {
        return Err(position_path_error(format!(
            "position path does not exist: {path}"
        )));
    }
    if resolved.is_dir() {
        return Err(position_path_error(format!(
            "position path is a directory: {path}"
        )));
    }
    let root_c = canonical(root);
    let resolved_c = canonical(&resolved);
    if !resolved_c.starts_with(&root_c) {
        return Err(position_path_error(format!(
            "position path is outside the workspace: {path}"
        )));
    }
    Ok(resolved_c)
}

fn position_range_error(detail: String) -> NavError {
    NavError::new(
        CODE_INVALID_TARGET,
        format!("position is out of range: {detail}"),
        INVALID_POSITION_HINT,
    )
}

/// Number of logical lines: a trailing newline is not a phantom line, while an
/// empty file still has one empty line (line 1, column 1 is valid).
fn source_lines(source: &str) -> Vec<&str> {
    if source.is_empty() {
        return vec![""];
    }
    source.lines().collect()
}

/// Validate a 1-based line/character against source text using UTF-16 code
/// units for the character column. The end of a line (length + 1) is allowed.
pub(crate) fn validate_position_in_source(source: &str, line: u64, character: u64) -> NResult<()> {
    let lines = source_lines(source);
    let Some(text) = (line >= 1)
        .then(|| lines.get((line - 1) as usize))
        .flatten()
    else {
        return Err(position_range_error(format!(
            "line {} is beyond the file's {} line(s)",
            line,
            lines.len()
        )));
    };
    let line_len = text.encode_utf16().count();
    if character > line_len as u64 + 1 {
        return Err(position_range_error(format!(
            "character {} is beyond line {}'s length of {} UTF-16 code units (max {})",
            character,
            line,
            line_len,
            line_len + 1
        )));
    }
    Ok(())
}

pub(crate) fn validate_position_file(
    root: &Path,
    path: &str,
    line: u64,
    character: u64,
) -> NResult<PathBuf> {
    let resolved = validate_position_path(root, path)?;
    if let Ok(source) = std::fs::read_to_string(&resolved) {
        validate_position_in_source(&source, line, character)?;
    }
    Ok(resolved)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EnclosingSymbol {
    pub name: String,
    pub kind: String,
    pub container_name: Option<String>,
    pub selection_range: LspRange,
}

fn range_contains(range: &LspRange, line: u32, character: u32) -> bool {
    let Some(start) = &range.start else {
        return false;
    };
    let end = range.end.as_ref().unwrap_or(start);
    let after_start = start.line < line || (start.line == line && start.character <= character);
    let before_end = line < end.line || (line == end.line && character <= end.character);
    after_start && before_end
}

/// Normalize an impl-block wrapper name from document symbols into the
/// underlying type name: `impl EntropyStream` -> `EntropyStream`,
/// `impl<T> Measure<T>` -> `Measure<T>`, `impl Trait for Type` -> `Type`.
pub(crate) fn clean_container_name(name: &str) -> String {
    let mut s = name.trim();
    if let Some(rest) = s.strip_prefix("impl") {
        s = rest.trim_start();
    }
    if let Some((_, ty)) = s.rsplit_once(" for ") {
        s = ty.trim();
    }
    if s.starts_with('<') {
        if let Some(end) = s.find('>') {
            s = s[end + 1..].trim();
        }
    }
    s.to_string()
}

fn find_enclosing(
    symbols: &[LspDocumentSymbol],
    line: u32,
    character: u32,
    parents: &mut Vec<String>,
) -> Option<EnclosingSymbol> {
    for symbol in symbols {
        let Some(range) = &symbol.range else {
            continue;
        };
        if !range_contains(range, line, character) {
            continue;
        }
        parents.push(symbol.name.clone());
        if let Some(found) = find_enclosing(&symbol.children, line, character, parents) {
            parents.pop();
            return Some(found);
        }
        let container_name = if parents.len() >= 2 {
            Some(clean_container_name(&parents[parents.len() - 2]))
        } else {
            None
        };
        let selection_range = symbol.selection_range.or(symbol.range);
        parents.pop();
        if let Some(selection_range) = selection_range {
            return Some(EnclosingSymbol {
                name: symbol.name.clone(),
                kind: symbol.kind.clone(),
                container_name,
                selection_range,
            });
        }
    }
    None
}

/// Smallest enclosing symbol containing the position; children win over parents.
pub(crate) fn enclosing_symbol(
    symbols: &[LspDocumentSymbol],
    line: u32,
    character: u32,
) -> Option<EnclosingSymbol> {
    let mut parents: Vec<String> = Vec::new();
    find_enclosing(symbols, line, character, &mut parents)
}

fn raw_position_target(path: &Path, line: u32, character: u32) -> RacliTarget {
    RacliTarget {
        symbol: None,
        file_path: path.display().to_string(),
        line,
        character,
    }
}

fn location_parts(loc: &LspLocation) -> Option<(PathBuf, u32, u32)> {
    let path = uri_to_path(&loc.uri)?;
    let start = loc.range.as_ref().and_then(|r| r.start.as_ref());
    let (line, character) = start.map(|p| (p.line, p.character)).unwrap_or((0, 0));
    Some((path, line, character))
}

fn target_from_enclosing(path: &Path, sym: &EnclosingSymbol) -> Option<RacliTarget> {
    let path = canonical(path);
    let start = sym.selection_range.start.as_ref()?;
    let end = sym.selection_range.end.as_ref().unwrap_or(start);
    let range = RangeJson {
        start: PositionJson {
            line: start.line,
            character: start.character,
        },
        end: PositionJson {
            line: end.line,
            character: end.character,
        },
    };
    let source_line = crate::backend::source_line_at_path(&path, start.line);
    let kind = crate::core::effective_symbol_kind(&sym.kind, source_line.as_deref());
    let uri = path_to_file_uri(&path);
    Some(RacliTarget {
        symbol: Some(SymbolMatch {
            name: sym.name.clone(),
            kind,
            container_name: sym.container_name.clone(),
            uri,
            range,
        }),
        file_path: path.display().to_string(),
        line: start.line,
        character: start.character,
    })
}

async fn find_definition_location(
    state: &BackendState,
    ctx: &mut Ctx,
    path: &Path,
    line0: u32,
    char0: u32,
) -> NResult<Option<(PathBuf, u32, u32)>> {
    let file = path.display().to_string();
    let reply = state
        .run_rpc(ctx, move |c: Client| {
            let f = file.clone();
            async move { c.find_definition(f, line0, char0).await }
        })
        .await?;
    Ok(reply.value.locations.iter().find_map(location_parts))
}

async fn enclosing_at(
    state: &BackendState,
    ctx: &mut Ctx,
    path: &Path,
    line0: u32,
    char0: u32,
) -> NResult<Option<EnclosingSymbol>> {
    let file = path.display().to_string();
    let reply = state
        .run_rpc(ctx, move |c: Client| {
            let f = file.clone();
            async move { c.document_symbols(f).await }
        })
        .await?;
    Ok(enclosing_symbol(&reply.value.symbols, line0, char0))
}

/// Canonicalize a validated position to a symbol-labelled target:
/// definition location first, then enclosing document symbol, then raw position.
pub(crate) async fn canonicalize_position_target(
    state: &BackendState,
    ctx: &mut Ctx,
    path: &Path,
    line: u64,
    character: u64,
) -> NResult<RacliTarget> {
    let line0 = (line - 1) as u32;
    let char0 = (character - 1) as u32;
    let def = find_definition_location(state, ctx, path, line0, char0).await?;
    let same_as_input = def
        .as_ref()
        .is_some_and(|(p, l, c)| canonical(p) == canonical(path) && *l == line0 && *c == char0);
    let (target_path, target_line0, target_char0) = match def {
        Some((p, l, c)) if !same_as_input => (p, l, c),
        _ => (path.to_path_buf(), line0, char0),
    };
    if let Some(sym) = enclosing_at(state, ctx, &target_path, target_line0, target_char0).await? {
        if let Some(target) = target_from_enclosing(&target_path, &sym) {
            return Ok(target);
        }
    }
    Ok(raw_position_target(path, line0, char0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use racli::proto::racli::LspPosition;

    fn range(sl: u32, sc: u32, el: u32, ec: u32) -> Option<LspRange> {
        Some(LspRange {
            start: Some(LspPosition {
                line: sl,
                character: sc,
            }),
            end: Some(LspPosition {
                line: el,
                character: ec,
            }),
        })
    }

    fn doc_symbol(
        name: &str,
        kind: &str,
        r: (u32, u32, u32, u32),
        sel: (u32, u32, u32, u32),
        children: Vec<LspDocumentSymbol>,
    ) -> LspDocumentSymbol {
        LspDocumentSymbol {
            name: name.to_string(),
            detail: None,
            kind: kind.to_string(),
            range: range(r.0, r.1, r.2, r.3),
            selection_range: range(sel.0, sel.1, sel.2, sel.3),
            children,
        }
    }

    #[test]
    fn validation_rejects_phantom_trailing_line_and_accepts_end_of_line() {
        let src = "fn main() {}\n";
        assert!(validate_position_in_source(src, 1, 13).is_ok());
        let err = validate_position_in_source(src, 2, 1).unwrap_err();
        assert_eq!(err.code, CODE_INVALID_TARGET);
        assert!(err.message.contains("1 line(s)"), "{}", err.message);
    }

    #[test]
    fn trailing_newline_does_not_add_a_phantom_line_at_484_lines() {
        let src: String = (1..=484).map(|i| format!("let x{i} = {i};\n")).collect();
        assert!(validate_position_in_source(&src, 484, 1).is_ok());
        let err = validate_position_in_source(&src, 485, 1).unwrap_err();
        assert_eq!(err.code, CODE_INVALID_TARGET);
        assert!(err.message.contains("484 line(s)"), "{}", err.message);
    }

    #[test]
    fn validation_handles_empty_file_and_utf16_columns() {
        assert!(validate_position_in_source("", 1, 1).is_ok());
        assert!(validate_position_in_source("", 1, 2).is_err());
        assert!(validate_position_in_source("", 2, 1).is_err());
        // "a😀b" is 4 UTF-16 code units; character 5 is end-of-line.
        assert!(validate_position_in_source("a😀b", 1, 5).is_ok());
        assert!(validate_position_in_source("a😀b", 1, 6).is_err());
    }

    #[test]
    fn validation_checks_missing_directory_and_outside_paths() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/lib.rs"), "pub fn ok() {}\n").unwrap();
        assert!(validate_position_path(root, "src/lib.rs").is_ok());
        let missing = validate_position_path(root, "src/nope.rs").unwrap_err();
        assert!(missing.message.starts_with("position path does not exist:"));
        let directory = validate_position_path(root, "src").unwrap_err();
        assert!(directory
            .message
            .starts_with("position path is a directory:"));
        let outside = validate_position_path(root, "/etc/passwd").unwrap_err();
        assert!(outside
            .message
            .starts_with("position path is outside the workspace:"));
    }

    #[test]
    fn container_names_strip_impl_wrappers_and_traits() {
        assert_eq!(clean_container_name("impl EntropyStream"), "EntropyStream");
        assert_eq!(clean_container_name("impl<T> Measure<T>"), "Measure<T>");
        assert_eq!(clean_container_name("impl Display for Widget"), "Widget");
        assert_eq!(clean_container_name("Widget"), "Widget");
    }

    #[test]
    fn enclosing_symbol_prefers_children_and_builds_parent_container() {
        let symbols = vec![doc_symbol(
            "Alpha",
            "STRUCT",
            (0, 0, 20, 0),
            (0, 13, 0, 18),
            vec![doc_symbol(
                "value",
                "FUNCTION",
                (3, 4, 8, 5),
                (3, 15, 3, 20),
                vec![],
            )],
        )];
        let inner = enclosing_symbol(&symbols, 4, 8).unwrap();
        assert_eq!(inner.name, "value");
        assert_eq!(inner.kind, "FUNCTION");
        assert_eq!(inner.container_name.as_deref(), Some("Alpha"));
        let start = inner.selection_range.start.unwrap();
        assert_eq!((start.line, start.character), (3, 15));
        let outer = enclosing_symbol(&symbols, 1, 0).unwrap();
        assert_eq!(outer.name, "Alpha");
        assert_eq!(outer.container_name, None);
        assert!(enclosing_symbol(&symbols, 50, 0).is_none());
        let target =
            target_from_enclosing(Path::new("/tmp/definitely-not-real.rs"), &inner).unwrap();
        let sym = target.symbol.unwrap();
        assert_eq!(sym.name, "value");
        assert_eq!(sym.container_name.as_deref(), Some("Alpha"));
        assert!(sym.uri.starts_with("file://"));
    }
}
