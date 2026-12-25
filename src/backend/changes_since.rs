use crate::backend::{
    collect_diff_entries, has_unmapped_entries, raw_of_rendered, BackendState, Ctx, DiffEntry,
    ToolOutcome,
};
use crate::core::{
    fingerprint_lines, get_cursor_arg, query_hash, shape_page, NResult, NavError, OversizePolicy,
    ShapeRequest,
};
use serde_json::{json, Value};

// ---------- changes_since (git-base only) ----------
/// Render the git-base `changes_since` item list grouped by file. Returns
/// `(items, groups, symbol_count)`; each item is the symbol/line text and
/// `groups[i]` is the file path used as the shaped group label.
fn render_changes_since_entry(entry: &DiffEntry) -> (String, String, usize) {
    match entry {
        DiffEntry::Special { path, line_text } => (line_text.clone(), path.clone(), 0),
        DiffEntry::Symbol {
            path,
            start_line,
            end_line,
            name,
            kind,
            untracked,
            production_callers,
            test_callers,
            ..
        } => {
            let untracked_suffix = if *untracked { " [untracked]" } else { "" };
            let line = format!(
                "{}-{} {} [{}]{} callers: production={} tests={}",
                start_line,
                end_line,
                name,
                kind,
                untracked_suffix,
                production_callers,
                test_callers
            );
            (line, path.clone(), 1)
        }
    }
}

pub fn render_changes_since_base(entries: &[DiffEntry]) -> (Vec<String>, Vec<String>, usize) {
    let mut items: Vec<String> = Vec::new();
    let mut groups: Vec<String> = Vec::new();
    let mut symbol_count = 0usize;
    for entry in entries {
        let (item, group, count) = render_changes_since_entry(entry);
        items.push(item);
        groups.push(group);
        symbol_count += count;
    }
    (items, groups, symbol_count)
}

/// `changes_since`: changed symbols for a git base (default `"HEAD"`, same as
/// `diff_context`), optional comma-separated `paths` prefix filter, shaped
/// with cursor pagination.
struct ChangesSinceQuery {
    base: String,
    path_filters: Vec<String>,
    max: usize,
    cursor: Option<String>,
}

fn parse_changes_since_query(state: &BackendState, args: &Value) -> NResult<ChangesSinceQuery> {
    let base = match args.get("base") {
        None | Some(Value::Null) => "HEAD".to_string(),
        Some(Value::String(s)) if !s.trim().is_empty() => s.clone(),
        Some(_) => return Err(NavError::invalid_args("base must be a non-empty git rev")),
    };
    let path_filters: Vec<String> = match args.get("paths") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::String(s)) => s
            .split(',')
            .map(|x| x.trim().to_string())
            .filter(|x| !x.is_empty())
            .collect(),
        Some(_) => {
            return Err(NavError::invalid_args(
                "paths must be a comma-separated string",
            ))
        }
    };
    let max = state.parse_max_chars(args)?;
    let cursor = get_cursor_arg(args)?;
    Ok(ChangesSinceQuery {
        base,
        path_filters,
        max,
        cursor,
    })
}

fn changes_since_headers(
    base: &str,
    symbol_count: usize,
    path_filters: &[String],
    items_empty: bool,
    has_unmapped: bool,
) -> Vec<String> {
    let mut headers = vec![
        format!("changes_since: base {}", base),
        format!("changed_symbols: {}", symbol_count),
    ];
    if !path_filters.is_empty() {
        headers.push(format!("paths: {}", path_filters.join(", ")));
    }
    if items_empty {
        headers.push(format!("no changes since {}", base));
    }
    if has_unmapped {
        headers
            .push("note: <unmapped> [NONE] = changed lines outside any outline symbol".to_string());
    }
    headers
}

/// `changes_since`: changed symbols for a git base (default `"HEAD"`, same as
/// `diff_context`), optional comma-separated `paths` prefix filter, shaped
/// with cursor pagination.
pub(crate) async fn tool_changes_since(
    state: &BackendState,
    ctx: &mut Ctx,
    args: &Value,
) -> NResult<ToolOutcome> {
    let q = parse_changes_since_query(state, args)?;
    let entries = collect_diff_entries(state, ctx, &q.base, &q.path_filters).await?;
    let (items, groups, symbol_count) = render_changes_since_base(&entries);
    let has_unmapped = has_unmapped_entries(&entries);
    let headers = changes_since_headers(
        &q.base,
        symbol_count,
        &q.path_filters,
        items.is_empty(),
        has_unmapped,
    );
    let raw = raw_of_rendered(&items);
    let normalized = json!({"base": q.base, "paths": q.path_filters});
    let qh = query_hash("changes_since", &normalized);
    let combined: Vec<String> = items
        .iter()
        .zip(groups.iter())
        .map(|(i, g)| format!("{}|{}", g, i))
        .collect();
    let fp = fingerprint_lines(&combined);
    let page = shape_page(ShapeRequest {
        items: &items,
        item_groups: Some(&groups),
        group_summary: None,
        header_lines: &headers,
        footer_lines: &[],
        max_chars: q.max,
        cursor_raw: q.cursor.as_deref(),
        qhash: &qh,
        fingerprint: &fp,
        oversize: OversizePolicy::TruncateItem,
    })?;
    Ok(ToolOutcome::fresh(page.text, page.truncated, raw))
}

#[cfg(test)]
mod tests {
    use super::changes_since_headers;
    use crate::backend::{has_unmapped_entries, DiffEntry};

    const UNMAPPED_NOTE: &str =
        "note: <unmapped> [NONE] = changed lines outside any outline symbol";

    #[test]
    fn changes_since_headers_add_unmapped_note_only_when_present() {
        let entries = vec![DiffEntry::Special {
            path: "src/lib.rs".to_string(),
            line_text: "src/lib.rs:1-1 <unmapped> [NONE]".to_string(),
        }];
        assert!(has_unmapped_entries(&entries));
        let headers = changes_since_headers("HEAD", 0, &[], false, true);
        assert!(headers.contains(&UNMAPPED_NOTE.to_string()));

        let clean = changes_since_headers("HEAD", 1, &["src".to_string()], false, false);
        assert_eq!(
            clean,
            vec![
                "changes_since: base HEAD".to_string(),
                "changed_symbols: 1".to_string(),
                "paths: src".to_string(),
            ]
        );
        assert!(!clean.iter().any(|h| h == UNMAPPED_NOTE));
    }
}
