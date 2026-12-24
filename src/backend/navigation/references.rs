use crate::backend::{
    assemble_references, check_resolved, declaration_of_target, is_workspace_path, loc_start,
    raw_of_rendered, resolve_targets, row_from_location, BackendState, Ctx, LocationRow,
    ToolOutcome,
};
use crate::core::{
    classify_group_at_with_globs, get_cursor_arg, is_bench_path, normalize_symbol_kind,
    parse_target, query_hash, shape_page, NResult, NavError, OversizePolicy, ShapeRequest, Target,
    TestGlobs, TestRange,
};
use racli::client::Client;
use racli::text_position::SourceLines;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::Path;

async fn fetch_reference_locations(
    state: &BackendState,
    ctx: &mut Ctx,
    t: &racli::symbol::Target,
    target: &Target,
) -> NResult<Vec<racli::proto::racli::LspLocation>> {
    let file = t.file_path.clone();
    let (line, ch) = (t.line, t.character);
    let reply = state
        .run_rpc(ctx, move |c: Client| {
            let f = file.clone();
            async move { c.find_references(f, line, ch).await }
        })
        .await?;
    if reply.value.locations.is_empty() {
        return Err(NavError::not_found(format!(
            "no references found for {}",
            target.summary()
        )));
    }
    Ok(reply.value.locations)
}

async fn collect_reference_ranges(
    state: &BackendState,
    rows: &[LocationRow],
) -> HashMap<String, Vec<TestRange>> {
    let mut ranges_by_path: HashMap<String, Vec<TestRange>> = HashMap::new();
    for r in rows {
        if ranges_by_path.contains_key(&r.path) || !is_workspace_path(&state.root, &r.path) {
            continue;
        }
        let ranges = state.test_ranges_for_path(&r.path).await;
        ranges_by_path.insert(r.path.clone(), ranges);
    }
    ranges_by_path
}

fn classify_non_workspace_path(test_globs: &TestGlobs, path: &str) -> &'static str {
    if test_globs.matches(path) {
        return "tests";
    }
    if is_bench_path(path) {
        return "bench";
    }
    "other"
}

fn classify_reference_path(
    root: &Path,
    test_globs: &TestGlobs,
    ranges_by_path: &HashMap<String, Vec<TestRange>>,
    path: &str,
    line1: u64,
) -> &'static str {
    if !is_workspace_path(root, path) {
        return classify_non_workspace_path(test_globs, path);
    }
    let ranges = ranges_by_path.get(path).map(Vec::as_slice).unwrap_or(&[]);
    classify_group_at_with_globs(path, line1, ranges, test_globs)
}

pub(crate) async fn tool_references(
    state: &BackendState,
    ctx: &mut Ctx,
    args: &Value,
) -> NResult<ToolOutcome> {
    let (target, kind_raw, glob) = parse_target(args)?;
    let kind = kind_raw.as_ref().map(|k| normalize_symbol_kind(k));
    let max = state.parse_max_chars(args)?;
    let cursor = get_cursor_arg(args)?;
    let (resolved, errors) = resolve_targets(state, ctx, &target, &kind, &glob).await?;
    if let Target::Symbol(sym) = &target {
        check_resolved(Some(sym), &resolved, &errors)?;
    } else {
        check_resolved(None, &resolved, &errors)?;
    }
    let t = &resolved[0];
    let locations = fetch_reference_locations(state, ctx, t, &target).await?;
    let (decl, definition_header) = declaration_of_target(t);
    let mut sources = SourceLines::default();
    let mut rows: Vec<LocationRow> = Vec::new();
    for loc in &locations {
        let (l0, c0) = loc_start(loc);
        let rendered = sources.location(&loc.uri, l0, c0);
        rows.push(row_from_location(loc, rendered));
    }
    let ranges_by_path = collect_reference_ranges(state, &rows).await;
    let root = state.root.clone();
    let test_globs = &state.test_globs;
    let classify = |path: &str, line1: u64| {
        classify_reference_path(&root, test_globs, &ranges_by_path, path, line1)
    };
    let assembly = assemble_references(rows, &decl, definition_header, classify);
    let raw = raw_of_rendered(&assembly.items);
    let normalized = json!({"target": target.normalized_value(), "kind": kind, "glob": glob});
    let qh = query_hash("references", &normalized);
    let header_lines = vec![assembly.definition_header.clone()];
    let page = shape_page(ShapeRequest {
        items: &assembly.items,
        item_groups: Some(&assembly.groups),
        group_summary: Some(&assembly.group_summary),
        header_lines: &header_lines,
        max_chars: max,
        cursor_raw: cursor.as_deref(),
        qhash: &qh,
        fingerprint: &assembly.fingerprint,
        oversize: OversizePolicy::TruncateItem,
    })?;
    Ok(ToolOutcome::fresh(page.text, page.truncated, raw))
}
