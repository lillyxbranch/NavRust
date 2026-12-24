use crate::backend::{raw_of_rendered, BackendState, Ctx, ToolOutcome};
use crate::core::{
    fingerprint_locations, get_bool_arg, get_cursor_arg, query_hash, req_string_arg, shape_page,
    NResult, NavError, OversizePolicy, ShapeRequest,
};
use racli::client::Client;
use racli::proto::racli::LspRange;
use racli::rust_analyzer::{SymbolSearchOptions, SymbolSearchScope};
use racli::text_position::{display_path, position_text};
use serde_json::{json, Value};
use std::collections::HashSet;

fn parse_symbol_scope(args: &Value) -> NResult<(String, SymbolSearchScope)> {
    let scope_str = match args.get("scope") {
        None | Some(Value::Null) => "workspace".to_string(),
        Some(Value::String(s)) => s.clone(),
        Some(_) => {
            return Err(NavError::invalid_args(
                "scope must be a string: workspace or workspace-and-dependencies",
            ))
        }
    };
    let scope = match scope_str.as_str() {
        "workspace" => SymbolSearchScope::Workspace,
        "workspace-and-dependencies" => SymbolSearchScope::WorkspaceAndDependencies,
        other => {
            let mut e = NavError::invalid_args(format!("unknown scope '{other}'"));
            e.hint = "scope must be \"workspace\" (default) or \"workspace-and-dependencies\""
                .to_string();
            return Err(e);
        }
    };
    Ok((scope_str, scope))
}

fn push_search_symbol(
    items: &mut Vec<String>,
    seen: &mut HashSet<(String, String, String, u32, u32)>,
    tuples: &mut Vec<(String, u64, u64)>,
    name: &str,
    kind: &str,
    uri: &str,
    range: Option<&LspRange>,
) {
    let (sl, sc) = range
        .and_then(|r| r.start.as_ref())
        .map(|p| (p.line, p.character))
        .unwrap_or((0, 0));
    let key = (name.to_string(), kind.to_string(), uri.to_string(), sl, sc);
    if !seen.insert(key) {
        return;
    }
    items.push(render_search_item(name, kind, uri, range));
    tuples.push((display_path(uri), sl as u64 + 1, sc as u64 + 1));
}

fn collect_search_items(
    ws: Option<&racli::proto::racli::LspWorkspaceSymbolResponse>,
) -> (Vec<String>, Vec<(String, u64, u64)>) {
    use racli::proto::racli::lsp_workspace_symbol_response::Payload;
    let mut items: Vec<String> = Vec::new();
    let mut seen: HashSet<(String, String, String, u32, u32)> = HashSet::new();
    let mut tuples: Vec<(String, u64, u64)> = Vec::new();
    let Some(ws) = ws else {
        return (items, tuples);
    };
    let Some(payload) = &ws.payload else {
        return (items, tuples);
    };
    match payload {
        Payload::Flat(list) => {
            for it in &list.items {
                push_search_symbol(
                    &mut items,
                    &mut seen,
                    &mut tuples,
                    &it.name,
                    &it.kind,
                    &it.uri,
                    it.range.as_ref(),
                );
            }
        }
        Payload::Nested(list) => {
            for it in &list.items {
                push_search_symbol(
                    &mut items,
                    &mut seen,
                    &mut tuples,
                    &it.name,
                    &it.kind,
                    &it.uri,
                    it.range.as_ref(),
                );
            }
        }
    }
    (items, tuples)
}

pub(crate) async fn tool_search(
    state: &BackendState,
    ctx: &mut Ctx,
    args: &Value,
) -> NResult<ToolOutcome> {
    let query = req_string_arg(args, "query")?;
    let max = state.parse_max_chars(args)?;
    let cursor = get_cursor_arg(args)?;
    let (scope_str, scope) = parse_symbol_scope(args)?;
    let options = SymbolSearchOptions {
        kind: None,
        scope: Some(scope),
    };
    let q = query.clone();
    let reply = state
        .run_rpc(ctx, move |c: Client| {
            let q2 = q.clone();
            async move { c.search_with_options(q2, options).await }
        })
        .await?;
    let (items, tuples) = collect_search_items(reply.value.workspace_symbol_response.as_ref());
    let raw = raw_of_rendered(&items);
    let normalized = json!({"query": query, "scope": scope_str});
    let qh = query_hash("symbol_search", &normalized);
    let fp = fingerprint_locations(&tuples);
    let page = shape_page(ShapeRequest {
        items: &items,
        item_groups: None,
        group_summary: None,
        header_lines: &[],
        max_chars: max,
        cursor_raw: cursor.as_deref(),
        qhash: &qh,
        fingerprint: &fp,
        oversize: OversizePolicy::TruncateItem,
    })?;
    Ok(ToolOutcome::fresh(page.text, page.truncated, raw))
}

pub(crate) async fn tool_text_search(state: &BackendState, args: &Value) -> NResult<ToolOutcome> {
    let query = req_string_arg(args, "query")?;
    let fixed_string = get_bool_arg(args, "fixed_string", false)?;
    let case_raw = match args.get("case") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.as_str()),
        Some(_) => {
            return Err(NavError::invalid_args(
                "case must be smart, sensitive or insensitive",
            ))
        }
    };
    let case = crate::text_search::CaseMode::parse(case_raw)?;
    let glob = match args.get("glob") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s.clone()),
        Some(_) => return Err(NavError::invalid_args("glob must be a non-empty string")),
    };
    let max_chars = state.parse_max_chars(args)?;
    let cursor = get_cursor_arg(args)?;
    let root = state.root.clone();
    let opts = crate::text_search::TextSearchOptions {
        query,
        fixed_string,
        case,
        glob,
        max_chars,
        cursor,
        test_globs: state.test_globs.clone(),
    };
    let result =
        tokio::task::spawn_blocking(move || crate::text_search::run_text_search(&root, &opts))
            .await
            .map_err(|e| NavError::backend_failed(format!("text_search task failed: {e}")))??;
    Ok(ToolOutcome::fresh(
        result.text,
        result.truncated,
        result.raw_chars,
    ))
}

pub(crate) fn render_search_item(
    name: &str,
    kind: &str,
    uri: &str,
    range: Option<&racli::proto::racli::LspRange>,
) -> String {
    match range.and_then(|r| r.start.as_ref()) {
        Some(start) => format!(
            "{} [{}] {}",
            name,
            kind,
            position_text(uri, start.line, start.character)
        ),
        None => format!("{} [{}] {}", name, kind, display_path(uri)),
    }
}
