use super::{raw_of_rendered, BackendState, Ctx, ToolOutcome};
use crate::core::{
    fingerprint_lines, get_bool_arg, get_cursor_arg, query_hash, req_string_arg, shape_page,
    NResult, NavError, OversizePolicy, ShapeRequest,
};
use regex::Regex;
use serde_json::{json, Value};

mod extract;
mod render;

pub(crate) use extract::outline_extractors;
pub use extract::{
    cfg_test_decl_lines, collect_test_ranges, inclusive_end_line_0, line_range_text,
    test_ranges_from_source,
};
pub use render::{
    canonical_outline_kind, render_outline_at, render_outline_at_parts_with_globs,
    render_outline_at_with_globs, render_outline_from_source,
    render_outline_from_source_parts_with_globs, render_outline_from_source_with_globs,
    render_outline_views, render_outline_views_with_globs, source_line_items, symbol_type_kind,
    OutlineOptions, VisibilityFilter, OUTLINE_KIND_NAMES,
};

pub(crate) use render::member_count_text;

fn parse_outline_depth(args: &Value, defaults: &crate::config::OutlineConfig) -> NResult<u8> {
    match args.get("depth") {
        None | Some(Value::Null) => Ok(defaults.depth),
        Some(v) => {
            let n = v
                .as_i64()
                .ok_or_else(|| NavError::invalid_args("depth must be an integer 1, 2 or 3"))?;
            if !(1..=3).contains(&n) {
                return Err(NavError::invalid_args(format!(
                    "depth must be 1, 2 or 3 (got {n})"
                )));
            }
            Ok(n as u8)
        }
    }
}

fn parse_outline_visibility(
    args: &Value,
    defaults: &crate::config::OutlineConfig,
) -> NResult<VisibilityFilter> {
    let default_visibility = match defaults.visibility.as_str() {
        "public" => VisibilityFilter::Public,
        "private" => VisibilityFilter::Private,
        _ => VisibilityFilter::All,
    };
    match args.get("visibility") {
        None | Some(Value::Null) => Ok(default_visibility),
        Some(Value::String(s)) => VisibilityFilter::parse(s),
        Some(_) => Err(NavError::invalid_args(
            "visibility must be all, public or private",
        )),
    }
}

fn parse_kind_tokens(s: &str) -> NResult<Option<Vec<&'static str>>> {
    if s.trim().is_empty() {
        return Ok(None);
    }
    let mut ks: Vec<&'static str> = Vec::new();
    for tok in s.split(',') {
        let tok = tok.trim();
        if tok.is_empty() {
            continue;
        }
        let Some(k) = canonical_outline_kind(tok) else {
            let mut e = NavError::invalid_args(format!("unknown outline kind '{tok}'"));
            e.hint = format!("accepted kinds: {}", OUTLINE_KIND_NAMES);
            return Err(e);
        };
        if !ks.contains(&k) {
            ks.push(k);
        }
    }
    Ok(if ks.is_empty() { None } else { Some(ks) })
}

fn parse_outline_kinds(args: &Value) -> NResult<(Option<String>, Option<Vec<&'static str>>)> {
    let kind_raw = match args.get("kind") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => {
            return Err(NavError::invalid_args(
                "kind must be a comma-separated string",
            ))
        }
    };
    let kinds = match &kind_raw {
        None => None,
        Some(s) => parse_kind_tokens(s)?,
    };
    Ok((kind_raw, kinds))
}

fn parse_outline_pattern(args: &Value) -> NResult<(Option<String>, Option<Regex>)> {
    let pattern_raw = match args.get("pattern") {
        None | Some(Value::Null) => None,
        Some(Value::String(p)) => Some(p.clone()),
        Some(_) => return Err(NavError::invalid_args("pattern must be a regex string")),
    };
    let pattern = match &pattern_raw {
        None => None,
        Some(p) => Some(
            Regex::new(p)
                .map_err(|e| NavError::invalid_args(format!("invalid pattern regex: {e}")))?,
        ),
    };
    Ok((pattern_raw, pattern))
}

fn outline_options_from_args(
    state: &BackendState,
    args: &Value,
) -> NResult<(OutlineOptions, Option<String>, Option<String>)> {
    let outline_defaults = &state.config.outline;
    let depth = parse_outline_depth(args, outline_defaults)?;
    let imports = get_bool_arg(args, "imports", outline_defaults.imports)?;
    let tests = get_bool_arg(args, "tests", outline_defaults.tests)?;
    let visibility = parse_outline_visibility(args, outline_defaults)?;
    let (kind_raw, kinds) = parse_outline_kinds(args)?;
    let (pattern_raw, pattern) = parse_outline_pattern(args)?;
    Ok((
        OutlineOptions {
            depth,
            imports,
            tests,
            visibility,
            kinds,
            pattern,
        },
        kind_raw,
        pattern_raw,
    ))
}

async fn render_parts_for_query(
    root: std::path::PathBuf,
    path: String,
    opts: OutlineOptions,
    test_globs: crate::core::TestGlobs,
) -> NResult<(Vec<String>, Vec<String>)> {
    tokio::task::spawn_blocking(move || {
        render_outline_at_parts_with_globs(&root, &path, &opts, &test_globs)
    })
    .await
    .map_err(|e| NavError::backend_failed(format!("outline task failed: {e}")))?
}

async fn outline_empty_note(state: &BackendState, path: &str, opts: &OutlineOptions) -> String {
    if !opts.tests {
        let mut with_tests = opts.clone();
        with_tests.tests = true;
        if let Ok((items, _footers)) = render_parts_for_query(
            state.root.clone(),
            path.to_string(),
            with_tests,
            state.test_globs.clone(),
        )
        .await
        {
            if !items.is_empty() {
                return "note: all outline items are in test code; pass tests:true to include them"
                    .to_string();
            }
        }
    }
    "note: no outline items found (outline supports Rust source files)".to_string()
}

pub(crate) async fn tool_outline(
    state: &BackendState,
    _ctx: &mut Ctx,
    args: &Value,
) -> NResult<ToolOutcome> {
    let path = req_string_arg(args, "path")?;
    let max = state.parse_max_chars(args)?;
    let cursor = get_cursor_arg(args)?;
    let (opts, kind_raw, pattern_raw) = outline_options_from_args(state, args)?;
    let (items, footer_lines) = render_parts_for_query(
        state.root.clone(),
        path.clone(),
        opts.clone(),
        state.test_globs.clone(),
    )
    .await?;
    let header_lines = if items.is_empty() && footer_lines.is_empty() {
        vec![outline_empty_note(state, &path, &opts).await]
    } else {
        Vec::new()
    };
    let raw = raw_of_rendered(&items);
    let normalized = json!({
        "path": path,
        "depth": opts.depth,
        "imports": opts.imports,
        "tests": opts.tests,
        "visibility": opts.visibility.as_str(),
        "kind": kind_raw,
        "pattern": pattern_raw,
    });
    let qh = query_hash("outline", &normalized);
    let fp = fingerprint_lines(&items);
    let page = shape_page(ShapeRequest {
        items: &items,
        item_groups: None,
        group_summary: None,
        header_lines: &header_lines,
        footer_lines: &footer_lines,
        max_chars: max,
        cursor_raw: cursor.as_deref(),
        qhash: &qh,
        fingerprint: &fp,
        oversize: OversizePolicy::TruncateItem,
    })?;
    Ok(ToolOutcome::fresh(page.text, page.truncated, raw))
}
