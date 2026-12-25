//! Backend layer: talks to the supervised `racli server` through the typed
//! `racli` library client (pinned `racli = "=0.4.0"`), holding ONE persistent
//! `racli::client::Client` (gRPC channel) reused across queries.
//! `outline` parses the target file in-process with the pinned
//! `ast-grep-outline = "=0.51.4"` library (aligned with the installed
//! ast-grep CLI 0.51.4): default Rust rules compiled via
//! `CombinedExtractors`, items rendered from the typed `model` types.
//! No CLI subprocess is used for outline.
//!
//! raw_chars accounting (documented choice): length of the rendered
//! pre-budget text (all item lines joined, before pagination/budget
//! shaping), uniformly for all tools.

mod changes_since;
mod context;
mod dependencies;
mod diff;
mod impact;
mod impl_filter;
mod module_tree;
mod navigation;
mod outline;
mod resolve;
mod semantic;
mod source_scan;
mod state;
mod supervisor;
mod tool_args;

pub use changes_since::render_changes_since_base;
pub(crate) use changes_since::tool_changes_since;
pub(crate) use context::{groups_text, tool_context, unique_files};
pub use context::{
    render_context, ContextCall, ContextData, ContextRendered, ContextSection,
    CONTEXT_DEFAULT_INCLUDE, CONTEXT_SECTION_NAMES,
};
pub(crate) use dependencies::tool_dependencies;
pub use dependencies::{compute_dep_path, render_dep_summary, DepGraph, DepPath};
pub use diff::collect_diff_entries_local;
pub(crate) use diff::{collect_diff_entries, has_unmapped_entries, tool_diff_context};
pub use diff::{
    git_diff_hunks, git_untracked_rs, lsp_kind_for_symbol_type, map_changed_hunks_to_symbols,
    outline_symbol_spans_from_source, parse_git_diff_u0, parse_hunk_new_range, unquote_git_path,
    ChangedHunk, DiffCallerInfo, DiffEntry, OutlineSymbolSpan,
};
pub(crate) use impact::tool_impact;
pub use impact::{
    call_hierarchy_type_note, is_type_like_kind, render_impact_plan, ImpactData, ImpactPlan,
    CALL_HIERARCHY_TYPE_NOTE,
};
pub(crate) use impl_filter::{filter_implementation_rows, filter_type_alias_self_rows};
pub(crate) use module_tree::tool_module_tree;
pub use module_tree::{
    render_module_tree_at, render_module_tree_at_parts_with_globs,
    render_module_tree_at_with_globs, summarize_rust_source_with_globs, ModuleFileSummary,
};
pub(crate) use navigation::{
    call_item_key, call_item_pos, classify_call_path, collect_source_lines, declaration_of_target,
    fetch_calls, tool_call_hierarchy, tool_definition, tool_implementations, tool_references,
    tool_search, tool_symbol_source, tool_text_search, trim_impl_suffix,
};
pub use navigation::{extract_hover_signature, lsp_symbol_kind_str};
pub use outline::{
    canonical_outline_kind, render_outline_at, render_outline_at_parts_with_globs,
    render_outline_at_with_globs, render_outline_from_source,
    render_outline_from_source_parts_with_globs, render_outline_from_source_with_globs,
    render_outline_views, render_outline_views_with_globs, source_line_items, symbol_type_kind,
    OutlineOptions, VisibilityFilter, OUTLINE_KIND_NAMES,
};
pub use outline::{cfg_test_decl_lines, collect_test_ranges, test_ranges_from_source};
pub use outline::{inclusive_end_line_0, line_range_text};
pub(crate) use outline::{member_count_text, outline_extractors, tool_outline};
pub use resolve::{
    assemble_references, classify_location, dedup_rows, definition_header_for_position,
    definition_header_for_symbol, fingerprint_rows, is_workspace_path, DeclarationLocation,
    LocationRow, ReferenceAssembly,
};
pub(crate) use resolve::{
    check_resolved, container_last_segment, display_name_of, loc_range, loc_start, resolve_targets,
    row_from_location,
};
pub(crate) use semantic::{
    collect_call_walk, collect_hover_text, collect_implementations_for_site,
    collect_references_for_site, resolve_checked,
};
pub use semantic::{
    extract_hover_documentation, hover_signature_lines, CallNodeInfo, CallWalk, TargetSite,
};
pub(crate) use source_scan::{
    is_use_declaration_at_path, is_use_declaration_at_uri, is_use_declaration_in_lines,
    source_line_at_path, source_lines_at_uri, target_source_line, uri_to_path,
};
pub use state::{resolve_racli_bin, BackendPhase, BackendState, StatusLog, BACKEND_CACHE_CAP};
pub(crate) use state::{timeout_error, Ctx};

use crate::config::disabled_tool_error;
use crate::core::{NResult, NavError, CODE_INVALID_ARGS};
use serde_json::Value;
use std::time::Duration;
use tool_args::validate_tool_args;

pub const QUERY_TIMEOUT: Duration = Duration::from_secs(120);

pub struct ToolOutcome {
    pub text: String,
    pub truncated: bool,
    pub raw_chars: usize,
}

impl ToolOutcome {
    pub fn fresh(text: String, truncated: bool, raw_chars: usize) -> Self {
        Self {
            text,
            truncated,
            raw_chars,
        }
    }
}

/// Execute one tool in the daemon/core path. Tools listed in `[tools]
/// disabled` are rejected before any backend work.
pub async fn execute_tool(
    state: &BackendState,
    tool: &str,
    args: &Value,
) -> Result<ToolOutcome, (NavError, usize)> {
    if state.config.tools.disabled.iter().any(|t| t == tool) {
        return Err((disabled_tool_error(tool, state.config_path.as_deref()), 0));
    }
    let mut ctx = Ctx {
        deadline: tokio::time::Instant::now() + QUERY_TIMEOUT,
        restarted: false,
    };
    execute_tool_inner(state, &mut ctx, tool, args)
        .await
        .map_err(|e| (e, 0))
}

pub const TOOL_NAMES: &str = "outline, symbol_search, definition, references, symbol_source, callers, callees, implementations, context, impact, module_tree, dependencies, diff_context, text_search, changes_since";

async fn execute_tool_inner(
    state: &BackendState,
    ctx: &mut Ctx,
    tool: &str,
    args: &Value,
) -> NResult<ToolOutcome> {
    validate_tool_args(tool, args)?;
    match tool {
        "outline" => tool_outline(state, ctx, args).await,
        "symbol_search" => tool_search(state, ctx, args).await,
        "definition" => tool_definition(state, ctx, args).await,
        "references" => tool_references(state, ctx, args).await,
        "symbol_source" => tool_symbol_source(state, ctx, args).await,
        "callers" => tool_call_hierarchy(state, ctx, args, true).await,
        "callees" => tool_call_hierarchy(state, ctx, args, false).await,
        "implementations" => tool_implementations(state, ctx, args).await,
        "context" => tool_context(state, ctx, args).await,
        "impact" => tool_impact(state, ctx, args).await,
        "module_tree" => tool_module_tree(state, ctx, args).await,
        "dependencies" => tool_dependencies(state, ctx, args).await,
        "diff_context" => tool_diff_context(state, ctx, args).await,
        "text_search" => tool_text_search(state, args).await,
        "changes_since" => tool_changes_since(state, ctx, args).await,
        _ => Err(NavError::new(
            CODE_INVALID_ARGS,
            format!("unknown tool '{tool}'"),
            format!("available tools: {}", TOOL_NAMES),
        )),
    }
}

pub(crate) fn raw_of_rendered(items: &[String]) -> usize {
    items.iter().map(|s| s.chars().count() + 1).sum()
}

pub(crate) fn snippet(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}
