use crate::backend::{
    call_hierarchy_type_note, check_resolved, classify_location, is_type_like_kind,
    is_workspace_path, raw_of_rendered, resolve_targets, BackendState, Ctx, ToolOutcome,
};
use crate::core::{
    fingerprint_locations, get_cursor_arg, parse_target, query_hash, shape_page, NResult, NavError,
    OversizePolicy, ShapeRequest, Target,
};
use racli::client::Client;
use racli::proto::racli::LspCallHierarchyItem;
use racli::text_position::display_path;
use serde_json::{json, Value};
use std::collections::HashSet;

type CallKey = (String, u32, u32, u32, u32);
type CallGroups = (
    Vec<String>,
    Vec<String>,
    Vec<(String, usize)>,
    Vec<(String, u64, u64)>,
);

pub fn lsp_symbol_kind_str(kind: i32) -> &'static str {
    match kind {
        1 => "FILE",
        2 => "MODULE",
        3 => "NAMESPACE",
        4 => "PACKAGE",
        5 => "CLASS",
        6 => "METHOD",
        7 => "PROPERTY",
        8 => "FIELD",
        9 => "CONSTRUCTOR",
        10 => "ENUM",
        11 => "INTERFACE",
        12 => "FUNCTION",
        13 => "VARIABLE",
        14 => "CONSTANT",
        15 => "STRING",
        16 => "NUMBER",
        17 => "BOOLEAN",
        18 => "ARRAY",
        19 => "OBJECT",
        20 => "KEY",
        21 => "NULL",
        22 => "ENUM_MEMBER",
        23 => "STRUCT",
        24 => "EVENT",
        25 => "OPERATOR",
        26 => "TYPE_PARAMETER",
        _ => "UNKNOWN",
    }
}

pub(crate) fn call_item_key(item: &LspCallHierarchyItem) -> (String, u32, u32, u32, u32) {
    let sr = item.selection_range.as_ref().or(item.range.as_ref());
    let (sl, sc) = sr
        .and_then(|r| r.start.as_ref())
        .map(|p| (p.line, p.character))
        .unwrap_or((0, 0));
    let (el, ec) = sr
        .and_then(|r| r.end.as_ref())
        .map(|p| (p.line, p.character))
        .unwrap_or((sl, sc));
    (item.uri.clone(), sl, sc, el, ec)
}

pub(crate) fn call_item_pos(item: &LspCallHierarchyItem) -> (String, u64, u64) {
    let start = item
        .selection_range
        .as_ref()
        .or(item.range.as_ref())
        .and_then(|r| r.start.as_ref());
    let (l, c) = start.map(|p| (p.line, p.character)).unwrap_or((0, 0));
    (display_path(&item.uri), l as u64 + 1, c as u64 + 1)
}

pub(crate) async fn fetch_calls(
    state: &BackendState,
    ctx: &mut Ctx,
    incoming: bool,
    item: LspCallHierarchyItem,
) -> NResult<Vec<(LspCallHierarchyItem, usize)>> {
    if incoming {
        let reply = state
            .run_rpc(ctx, move |c: Client| {
                let it = item.clone();
                async move { c.incoming_calls(it).await }
            })
            .await?;
        Ok(reply
            .value
            .calls
            .into_iter()
            .filter_map(|call| call.from.map(|from| (from, call.from_ranges.len())))
            .collect())
    } else {
        let reply = state
            .run_rpc(ctx, move |c: Client| {
                let it = item.clone();
                async move { c.outgoing_calls(it).await }
            })
            .await?;
        Ok(reply
            .value
            .calls
            .into_iter()
            .filter_map(|call| call.to.map(|to| (to, call.from_ranges.len())))
            .collect())
    }
}

pub(crate) async fn classify_call_path(
    state: &BackendState,
    path: &str,
    line: u64,
) -> &'static str {
    if !is_workspace_path(&state.root, path) {
        return "external";
    }
    let g = classify_location(state, path, line).await;
    if g == "tests" {
        "tests"
    } else {
        "production"
    }
}

struct CallSymbol {
    name: String,
    path: String,
    line: u64,
    col: u64,
}

struct CallEntry {
    name: String,
    path: String,
    line: u64,
    col: u64,
    group: &'static str,
}

fn parse_call_depth(args: &Value) -> NResult<u32> {
    match args.get("depth") {
        None | Some(Value::Null) => Ok(1),
        Some(v) => {
            let n = v.as_i64().ok_or_else(|| {
                NavError::invalid_args("depth must be an integer (clamped to [1,3])")
            })?;
            Ok(n.clamp(1, 3) as u32)
        }
    }
}

pub(crate) fn no_call_hierarchy_error(t: &racli::symbol::Target) -> NavError {
    let mut err = NavError::not_found(format!(
        "no call hierarchy item at {}:{}:{}",
        t.file_path,
        t.line + 1,
        t.character + 1
    ));
    let type_like = t
        .symbol
        .as_ref()
        .is_some_and(|m| is_type_like_kind(&m.kind));
    if let Some(note) = call_hierarchy_type_note(type_like) {
        err.hint = note.to_string();
    }
    err
}

async fn prepare_call_root(
    state: &BackendState,
    ctx: &mut Ctx,
    t: &racli::symbol::Target,
) -> NResult<LspCallHierarchyItem> {
    let file = t.file_path.clone();
    let (line, ch) = (t.line, t.character);
    let reply = state
        .run_rpc(ctx, move |c: Client| {
            let f = file.clone();
            async move { c.prepare_call_hierarchy(f, line, ch).await }
        })
        .await?;
    reply
        .value
        .items
        .into_iter()
        .next()
        .ok_or_else(|| no_call_hierarchy_error(t))
}

struct CallLevelState<'a> {
    state: &'a BackendState,
    incoming: bool,
    depth: u32,
    root_key: CallKey,
    seen_results: HashSet<CallKey>,
    visited: HashSet<CallKey>,
    collected: Vec<CallSymbol>,
}

impl CallLevelState<'_> {
    async fn collect_item(
        &mut self,
        ctx: &mut Ctx,
        item: LspCallHierarchyItem,
        level: u32,
    ) -> NResult<(Vec<LspCallHierarchyItem>, usize)> {
        let calls = fetch_calls(self.state, ctx, self.incoming, item).await?;
        let mut next_frontier: Vec<LspCallHierarchyItem> = Vec::new();
        let mut recursive_sites = 0usize;
        for (other, site_count) in calls {
            let key = call_item_key(&other);
            if key == self.root_key {
                recursive_sites += site_count.max(1);
                continue;
            }
            if !self.seen_results.insert(key.clone()) {
                continue;
            }
            let (path, l1, c1) = call_item_pos(&other);
            self.collected.push(CallSymbol {
                name: other.name.clone(),
                path,
                line: l1,
                col: c1,
            });
            if level < self.depth && self.visited.insert(key) {
                next_frontier.push(other);
            }
        }
        Ok((next_frontier, recursive_sites))
    }
}

async fn collect_call_levels(
    state: &BackendState,
    ctx: &mut Ctx,
    incoming: bool,
    depth: u32,
    root: &LspCallHierarchyItem,
    root_key: &CallKey,
) -> NResult<(Vec<CallSymbol>, usize)> {
    let mut frontier: Vec<LspCallHierarchyItem> = vec![root.clone()];
    let mut walk = CallLevelState {
        state,
        incoming,
        depth,
        root_key: root_key.clone(),
        seen_results: HashSet::new(),
        visited: HashSet::new(),
        collected: Vec::new(),
    };
    walk.visited.insert(root_key.clone());
    let mut recursive_sites = 0usize;
    for level in 1..=depth {
        let mut next_frontier: Vec<LspCallHierarchyItem> = Vec::new();
        for item in frontier {
            let (next, recursive) = walk.collect_item(ctx, item, level).await?;
            next_frontier.extend(next);
            recursive_sites += recursive;
        }
        frontier = next_frontier;
        if frontier.is_empty() {
            break;
        }
    }
    Ok((walk.collected, recursive_sites))
}

async fn classify_call_symbols(state: &BackendState, collected: Vec<CallSymbol>) -> Vec<CallEntry> {
    let mut entries: Vec<CallEntry> = Vec::new();
    for s in collected {
        let group = classify_call_path(state, &s.path, s.line).await;
        entries.push(CallEntry {
            name: s.name,
            path: s.path,
            line: s.line,
            col: s.col,
            group,
        });
    }
    entries
}

fn group_call_entries(entries: &[CallEntry]) -> CallGroups {
    let group_order = ["production", "tests", "external"];
    let mut items: Vec<String> = Vec::new();
    let mut groups: Vec<String> = Vec::new();
    let mut group_summary: Vec<(String, usize)> = Vec::new();
    let mut tuples: Vec<(String, u64, u64)> = Vec::new();
    for g in group_order {
        let mut count = 0usize;
        for e in entries {
            if e.group != g {
                continue;
            }
            items.push(format!("{} {}:{}:{}", e.name, e.path, e.line, e.col));
            groups.push(g.to_string());
            tuples.push((e.path.clone(), e.line, e.col));
            count += 1;
        }
        if count > 0 {
            group_summary.push((g.to_string(), count));
        }
    }
    (items, groups, group_summary, tuples)
}

fn call_header_lines(
    root: &LspCallHierarchyItem,
    root_path: &str,
    root_line: u64,
    root_col: u64,
    recursive_sites: usize,
    symbol_kind: Option<&str>,
) -> Vec<String> {
    let kind = symbol_kind.unwrap_or_else(|| lsp_symbol_kind_str(root.kind));
    let mut header_lines = vec![format!(
        "center: {} {}:{}:{} [{}]",
        root.name, root_path, root_line, root_col, kind
    )];
    if recursive_sites > 0 {
        header_lines.push(format!(
            "recursive: true ({} self-call sites)",
            recursive_sites
        ));
    }
    header_lines
}

fn call_query_hash(
    tool_name: &str,
    target: &Target,
    kind: &Option<String>,
    glob: &Option<String>,
    depth: u32,
) -> String {
    let normalized = json!({
        "target": target.normalized_value(),
        "kind": kind,
        "glob": glob,
        "depth": depth,
    });
    query_hash(tool_name, &normalized)
}

pub(crate) async fn tool_call_hierarchy(
    state: &BackendState,
    ctx: &mut Ctx,
    args: &Value,
    incoming: bool,
) -> NResult<ToolOutcome> {
    let tool_name = if incoming { "callers" } else { "callees" };
    let (target, kind, glob) = parse_target(args)?;
    let max = state.parse_max_chars(args)?;
    let cursor = get_cursor_arg(args)?;
    let depth = parse_call_depth(args)?;
    let (resolved, errors) = resolve_targets(state, ctx, &target, &kind, &glob).await?;
    if let Target::Symbol(sym) = &target {
        check_resolved(Some(sym), &resolved, &errors)?;
    } else {
        check_resolved(None, &resolved, &errors)?;
    }
    let root = prepare_call_root(state, ctx, &resolved[0]).await?;
    let root_key = call_item_key(&root);
    let (root_path, root_line, root_col) = call_item_pos(&root);
    let (collected, recursive_sites) =
        collect_call_levels(state, ctx, incoming, depth, &root, &root_key).await?;
    let entries = classify_call_symbols(state, collected).await;
    let (items, groups, group_summary, tuples) = group_call_entries(&entries);
    let fingerprint = fingerprint_locations(&tuples);
    let symbol_kind = resolved[0].symbol.as_ref().map(|m| m.kind.as_str());
    let header_lines = call_header_lines(
        &root,
        &root_path,
        root_line,
        root_col,
        recursive_sites,
        symbol_kind,
    );
    let raw = raw_of_rendered(&items);
    let qh = call_query_hash(tool_name, &target, &kind, &glob, depth);
    let page = shape_page(ShapeRequest {
        items: &items,
        item_groups: Some(&groups),
        group_summary: Some(&group_summary),
        header_lines: &header_lines,
        footer_lines: &[],
        max_chars: max,
        cursor_raw: cursor.as_deref(),
        qhash: &qh,
        fingerprint: &fingerprint,
        oversize: OversizePolicy::TruncateItem,
    })?;
    Ok(ToolOutcome::fresh(page.text, page.truncated, raw))
}

#[cfg(test)]
mod tests {
    use super::no_call_hierarchy_error;
    use racli::symbol::Target as RacliTarget;

    fn target_range() -> racli::symbol::RangeJson {
        racli::symbol::RangeJson {
            start: racli::symbol::PositionJson {
                line: 4,
                character: 4,
            },
            end: racli::symbol::PositionJson {
                line: 4,
                character: 10,
            },
        }
    }

    fn target(kind: &str) -> RacliTarget {
        let symbol = racli::symbol::SymbolMatch {
            name: "Widget".into(),
            kind: kind.into(),
            container_name: None,
            uri: "file:///workspace/src/lib.rs".into(),
            range: target_range(),
        };
        RacliTarget {
            symbol: Some(symbol),
            file_path: "/workspace/src/lib.rs".to_string(),
            line: 4,
            character: 4,
        }
    }

    #[test]
    fn type_like_no_call_hierarchy_hint_names_references_and_implementations() {
        let struct_err = no_call_hierarchy_error(&target("STRUCT"));
        assert!(struct_err
            .hint
            .contains("references/implementations for types"));
        let fn_err = no_call_hierarchy_error(&target("FUNCTION"));
        assert!(!fn_err.hint.contains("references/implementations for types"));
    }
}
