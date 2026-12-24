use crate::backend::{
    check_resolved, classify_location, declaration_of_target, dedup_rows, loc_start,
    raw_of_rendered, resolve_targets, row_from_location, BackendState, Ctx, LocationRow,
    ToolOutcome,
};
use crate::core::{
    fingerprint_locations, get_cursor_arg, normalize_symbol_kind, parse_target, query_hash,
    shape_page, NResult, NavError, OversizePolicy, ShapeRequest, Target, GROUP_ORDER,
};
use racli::client::Client;
use racli::symbol::Target as RacliTarget;
use racli::text_position::SourceLines;
use serde_json::{json, Value};

type ImplGroups = (
    Vec<String>,
    Vec<String>,
    Vec<(String, usize)>,
    Vec<(String, u64, u64)>,
);

pub(crate) fn trim_impl_suffix(s: String) -> String {
    let (prefix, rest) = match s.split_once(": ") {
        Some((p, r)) => (format!("{p}: "), r.trim_start().to_string()),
        None => (String::new(), s),
    };
    let trimmed = rest.trim_end();
    let cleaned = trimmed.strip_suffix('{').unwrap_or(trimmed).trim_end();
    format!("{prefix}{cleaned}")
}

async fn fetch_implementation_rows(
    state: &BackendState,
    ctx: &mut Ctx,
    t: &RacliTarget,
) -> NResult<Vec<LocationRow>> {
    let file = t.file_path.clone();
    let (line, ch) = (t.line, t.character);
    let reply = state
        .run_rpc(ctx, move |c: Client| {
            let f = file.clone();
            async move { c.find_implementations(f, line, ch).await }
        })
        .await?;
    let mut sources = SourceLines::default();
    let mut rows: Vec<LocationRow> = Vec::new();
    for loc in &reply.value.locations {
        let (l0, c0) = loc_start(loc);
        let rendered = trim_impl_suffix(sources.location(&loc.uri, l0, c0));
        rows.push(row_from_location(loc, rendered));
    }
    let (deduped, _dups) = dedup_rows(rows);
    Ok(deduped)
}

async fn classify_implementation_rows(
    state: &BackendState,
    rows: &[LocationRow],
) -> Vec<&'static str> {
    let mut groups_by_row: Vec<&'static str> = Vec::new();
    for r in rows {
        let line1 = r.start_line as u64 + 1;
        groups_by_row.push(classify_location(state, &r.path, line1).await);
    }
    groups_by_row
}

fn group_implementation_rows(rows: &[LocationRow], groups_by_row: &[&'static str]) -> ImplGroups {
    let mut items: Vec<String> = Vec::new();
    let mut groups: Vec<String> = Vec::new();
    let mut group_summary: Vec<(String, usize)> = Vec::new();
    let mut tuples: Vec<(String, u64, u64)> = Vec::new();
    for g in GROUP_ORDER {
        let mut count = 0usize;
        for (r, rg) in rows.iter().zip(groups_by_row.iter()) {
            if *rg != g {
                continue;
            }
            items.push(r.rendered.clone());
            groups.push(g.to_string());
            tuples.push((
                r.path.clone(),
                r.start_line as u64 + 1,
                r.start_char as u64 + 1,
            ));
            count += 1;
        }
        if count > 0 {
            group_summary.push((g.to_string(), count));
        }
    }
    (items, groups, group_summary, tuples)
}

pub(crate) async fn tool_implementations(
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
    let deduped = fetch_implementation_rows(state, ctx, t).await?;
    if deduped.is_empty() {
        return Err(NavError::not_found(format!(
            "no implementations found for {}",
            target.summary()
        )));
    }
    let groups_by_row = classify_implementation_rows(state, &deduped).await;
    let (items, groups, group_summary, tuples) =
        group_implementation_rows(&deduped, &groups_by_row);
    let fingerprint = fingerprint_locations(&tuples);
    let (_decl, definition_header) = declaration_of_target(t);
    let header_lines = vec![definition_header];
    let raw = raw_of_rendered(&items);
    let normalized = json!({"target": target.normalized_value(), "kind": kind, "glob": glob});
    let qh = query_hash("implementations", &normalized);
    let page = shape_page(ShapeRequest {
        items: &items,
        item_groups: Some(&groups),
        group_summary: Some(&group_summary),
        header_lines: &header_lines,
        max_chars: max,
        cursor_raw: cursor.as_deref(),
        qhash: &qh,
        fingerprint: &fingerprint,
        oversize: OversizePolicy::TruncateItem,
    })?;
    Ok(ToolOutcome::fresh(page.text, page.truncated, raw))
}
