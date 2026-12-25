use crate::backend::{
    assemble_references, call_item_key, call_item_pos, check_resolved, classify_call_path,
    classify_location, dedup_rows, definition_header_for_position, definition_header_for_symbol,
    display_name_of, extract_hover_signature, fetch_calls, is_workspace_path, loc_start,
    lsp_symbol_kind_str, resolve_targets, row_from_location, timeout_error, trim_impl_suffix,
    BackendState, Ctx, DeclarationLocation, LocationRow, ReferenceAssembly,
};
use crate::core::{
    classify_group_at_with_globs, is_bench_path, parse_target, path_to_file_uri, NResult, Target,
    TestGlobs, TestRange, GROUP_ORDER,
};
use crate::event_log;
use racli::client::Client;
use racli::definition_details::{definition_details, hover_text};
use racli::racli_backend::RacliBackend;
use racli::symbol::Target as RacliTarget;
use racli::text_position::{display_path, SourceLines};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::Path;

// =====================================================================
// Shared semantic collectors and composite tools
// =====================================================================

/// A resolved definition position usable across awaits without borrowing
/// `racli::symbol::Target` (which is not `Clone`).
#[derive(Clone)]
pub struct TargetSite {
    pub file_path: String,
    pub line: u32,      // 0-based LSP
    pub character: u32, // 0-based LSP
    pub symbol: Option<racli::symbol::SymbolMatch>,
}
impl TargetSite {
    pub(crate) fn from_target(t: &RacliTarget) -> Self {
        Self {
            file_path: t.file_path.clone(),
            line: t.line,
            character: t.character,
            symbol: t.symbol.clone(),
        }
    }
    pub fn display_path(&self) -> String {
        match &self.symbol {
            Some(m) => display_path(&m.uri),
            None => display_path(&path_to_file_uri(Path::new(&self.file_path))),
        }
    }
    pub fn line1(&self) -> u64 {
        self.line as u64 + 1
    }
    pub fn col1(&self) -> u64 {
        self.character as u64 + 1
    }
    pub fn name(&self) -> String {
        match &self.symbol {
            Some(m) => display_name_of(m),
            None => "position".to_string(),
        }
    }
    pub fn kind(&self) -> String {
        match &self.symbol {
            Some(m) => m.kind.clone(),
            None => "POSITION".to_string(),
        }
    }
    /// `<symbol> [<KIND>] path:line:col`
    pub fn header_line(&self) -> String {
        format!(
            "{} [{}] {}:{}:{}",
            self.name(),
            self.kind(),
            self.display_path(),
            self.line1(),
            self.col1()
        )
    }
    pub(crate) fn as_racli_target(&self) -> RacliTarget {
        RacliTarget {
            file_path: self.file_path.clone(),
            line: self.line,
            character: self.character,
            symbol: self.symbol.clone(),
        }
    }
}

pub(crate) fn declaration_for_site(site: &TargetSite) -> (DeclarationLocation, String) {
    let path = site.display_path();
    let header = match &site.symbol {
        Some(m) => definition_header_for_symbol(
            &display_name_of(m),
            &m.kind,
            &path,
            site.line,
            site.character,
        ),
        None => definition_header_for_position(&path, site.line, site.character),
    };
    (
        DeclarationLocation {
            path,
            line0: site.line,
            char0: site.character,
        },
        header,
    )
}

pub(crate) async fn resolve_checked(
    state: &BackendState,
    ctx: &mut Ctx,
    args: &Value,
) -> NResult<(Target, Option<String>, Option<String>, TargetSite)> {
    let (target, kind, glob) = parse_target(args)?;
    let (resolved, errors) = resolve_targets(state, ctx, &target, &kind, &glob).await?;
    if let Target::Symbol(sym) = &target {
        check_resolved(Some(sym), &resolved, &errors)?;
    } else {
        check_resolved(None, &resolved, &errors)?;
    }
    let site = TargetSite::from_target(&resolved[0]);
    Ok((target, kind, glob, site))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallNodeInfo {
    pub name: String,
    pub path: String,
    pub line: u64,
    pub col: u64,
    pub kind: String,
    pub group: String, // production | tests | external
    pub depth: u32,
    pub parent: Option<String>, // immediate caller label for depth >= 2
}
impl CallNodeInfo {
    pub fn render(&self) -> String {
        format!("{} {}:{}:{}", self.name, self.path, self.line, self.col)
    }
}

#[derive(Debug, Clone)]
pub struct CallWalk {
    pub root_name: String,
    pub root_path: String,
    pub root_line: u64,
    pub root_col: u64,
    pub root_kind: String,
    pub nodes: Vec<CallNodeInfo>,
    pub recursive_sites: usize,
}

/// Runs prepareCallHierarchy at `site` and walks `depth` levels of incoming
/// (callers) or outgoing (callees) calls. Returns `None` when rust-analyzer has
/// no call-hierarchy item there.
async fn fetch_call_walk_root(
    state: &BackendState,
    ctx: &mut Ctx,
    site: &TargetSite,
) -> NResult<Option<racli::proto::racli::LspCallHierarchyItem>> {
    let file = site.file_path.clone();
    let (line, ch) = (site.line, site.character);
    let reply = state
        .run_rpc(ctx, move |c: Client| {
            let f = file.clone();
            async move { c.prepare_call_hierarchy(f, line, ch).await }
        })
        .await?;
    Ok(reply.value.items.into_iter().next())
}

type CallKey = (String, u32, u32, u32, u32);

struct CallWalkBuilder<'a> {
    state: &'a BackendState,
    incoming: bool,
    depth: u32,
    root_key: CallKey,
    seen_results: HashSet<CallKey>,
    visited: HashSet<CallKey>,
    nodes: Vec<CallNodeInfo>,
    recursive_sites: usize,
}

impl CallWalkBuilder<'_> {
    async fn process_item(
        &mut self,
        ctx: &mut Ctx,
        item: racli::proto::racli::LspCallHierarchyItem,
        item_label: &str,
        level: u32,
    ) -> NResult<Vec<(racli::proto::racli::LspCallHierarchyItem, String)>> {
        let calls = fetch_calls(self.state, ctx, self.incoming, item).await?;
        let mut next_frontier: Vec<(racli::proto::racli::LspCallHierarchyItem, String)> =
            Vec::new();
        for (other, site_count) in calls {
            let key = call_item_key(&other);
            if key == self.root_key {
                self.recursive_sites += site_count.max(1);
                continue;
            }
            if !self.seen_results.insert(key.clone()) {
                continue;
            }
            let (path, l1, c1) = call_item_pos(&other);
            let group = classify_call_path(self.state, &path, l1).await;
            let my_label = format!("{} {}:{}:{}", other.name, path, l1, c1);
            self.nodes.push(CallNodeInfo {
                name: other.name.clone(),
                path,
                line: l1,
                col: c1,
                kind: lsp_symbol_kind_str(other.kind).to_string(),
                group: group.to_string(),
                depth: level,
                parent: if level == 1 {
                    None
                } else {
                    Some(item_label.to_string())
                },
            });
            if level < self.depth && self.visited.insert(key) {
                next_frontier.push((other, my_label));
            }
        }
        Ok(next_frontier)
    }

    async fn walk_levels(
        &mut self,
        ctx: &mut Ctx,
        root: &racli::proto::racli::LspCallHierarchyItem,
        root_label: &str,
    ) -> NResult<()> {
        let mut frontier: Vec<(racli::proto::racli::LspCallHierarchyItem, String)> =
            vec![(root.clone(), root_label.to_string())];
        for level in 1..=self.depth {
            let mut next_frontier: Vec<(racli::proto::racli::LspCallHierarchyItem, String)> =
                Vec::new();
            for (item, item_label) in frontier {
                let mut next = self.process_item(ctx, item, &item_label, level).await?;
                next_frontier.append(&mut next);
            }
            frontier = next_frontier;
            if frontier.is_empty() {
                break;
            }
        }
        Ok(())
    }
}

/// Runs prepareCallHierarchy at `site` and walks `depth` levels of incoming
/// (callers) or outgoing (callees) calls. Returns `None` when rust-analyzer has
/// no call-hierarchy item there.
pub(crate) async fn collect_call_walk(
    state: &BackendState,
    ctx: &mut Ctx,
    site: &TargetSite,
    incoming: bool,
    depth: u32,
) -> NResult<Option<CallWalk>> {
    let Some(root) = fetch_call_walk_root(state, ctx, site).await? else {
        return Ok(None);
    };
    let root_key = call_item_key(&root);
    let (root_path, root_line, root_col) = call_item_pos(&root);
    let root_label = format!("{} {}:{}:{}", root.name, root_path, root_line, root_col);
    let mut builder = CallWalkBuilder {
        state,
        incoming,
        depth,
        root_key: root_key.clone(),
        seen_results: HashSet::new(),
        visited: HashSet::new(),
        nodes: Vec::new(),
        recursive_sites: 0,
    };
    builder.visited.insert(root_key);
    builder.walk_levels(ctx, &root, &root_label).await?;
    Ok(Some(CallWalk {
        root_name: root.name.clone(),
        root_path,
        root_line,
        root_col,
        root_kind: lsp_symbol_kind_str(root.kind).to_string(),
        nodes: builder.nodes,
        recursive_sites: builder.recursive_sites,
    }))
}

pub(crate) async fn collect_hover_text(
    state: &BackendState,
    ctx: &mut Ctx,
    site: &TargetSite,
) -> NResult<Option<String>> {
    let client = state.get_client().await?;
    let file = site.file_path.clone();
    let (line, ch) = (site.line, site.character);
    let reply = state
        .run_rpc(ctx, move |c: Client| {
            let f = file.clone();
            async move { c.find_definition(f, line, ch).await }
        })
        .await?;
    let mut sources = SourceLines::default();
    for loc in &reply.value.locations {
        let backend_dyn: &dyn RacliBackend = &client;
        let remaining = ctx.remaining();
        if remaining.is_zero() {
            return Err(timeout_error());
        }
        let (details, derrs) = tokio::time::timeout(
            remaining,
            definition_details(backend_dyn, loc, true, false, &mut sources),
        )
        .await
        .map_err(|_| timeout_error())?;
        for e in &derrs {
            event_log!("[navrust] definition_details: {e}");
        }
        if let Some(h) = details.hover {
            return Ok(Some(h));
        }
    }
    Ok(None)
}

/// Signature lines from hover markdown (same extraction as `definition`).
pub fn hover_signature_lines(hover: &str) -> Vec<String> {
    let sig = extract_hover_signature(hover);
    if !sig.is_empty() {
        sig
    } else {
        hover_text(hover).lines().map(|l| l.to_string()).collect()
    }
}

/// Documentation summary from hover markdown: the last prose segment after a
/// `---` separator that is not rust-analyzer's `size = ... align = ...`
/// layout note, then its first paragraph. Falls back to prose outside code
/// fences when there is no separator.
fn is_layout_segment(seg: &[String]) -> bool {
    let non_empty: Vec<&String> = seg.iter().filter(|l| !l.trim().is_empty()).collect();
    !non_empty.is_empty()
        && non_empty
            .iter()
            .all(|l| l.trim().starts_with("size = ") && l.contains("align = "))
}

fn hover_prose_after_separator(raw: &[&str]) -> Vec<String> {
    let mut segments: Vec<Vec<String>> = vec![Vec::new()];
    for l in raw {
        if l.trim() == "---" {
            segments.push(Vec::new());
            continue;
        }
        if let Some(last) = segments.last_mut() {
            last.push(l.trim_end().to_string());
        }
    }
    let mut chosen: Vec<String> = Vec::new();
    for seg in segments.into_iter().skip(1) {
        if seg.iter().all(|l| l.trim().is_empty()) || is_layout_segment(&seg) {
            continue;
        }
        chosen = seg;
    }
    chosen
}

fn hover_prose_without_separator(raw: &[&str]) -> Vec<String> {
    let mut prose: Vec<String> = Vec::new();
    let mut in_fence = false;
    for l in raw {
        if l.trim_start().starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if !in_fence {
            prose.push(l.trim_end().to_string());
        }
    }
    prose
}

fn first_hover_paragraph(prose_lines: Vec<String>) -> Vec<String> {
    let mut cleaned: Vec<String> = prose_lines;
    while cleaned
        .first()
        .map(|l| l.trim().is_empty())
        .unwrap_or(false)
    {
        cleaned.remove(0);
    }
    while cleaned.last().map(|l| l.trim().is_empty()).unwrap_or(false) {
        cleaned.pop();
    }
    let mut out: Vec<String> = Vec::new();
    for l in cleaned {
        if l.trim().is_empty() {
            if !out.is_empty() {
                break;
            }
            continue;
        }
        out.push(l);
    }
    out
}

pub fn extract_hover_documentation(hover: &str) -> Vec<String> {
    let raw: Vec<&str> = hover.lines().collect();
    let has_sep = raw.iter().any(|l| l.trim() == "---");
    let prose_lines = if has_sep {
        hover_prose_after_separator(&raw)
    } else {
        hover_prose_without_separator(&raw)
    };
    first_hover_paragraph(prose_lines)
}

pub(crate) struct ImplCollection {
    pub(crate) rows: Vec<LocationRow>,
    pub(crate) group_summary: Vec<(String, usize)>,
}

pub(crate) async fn collect_implementations_for_site(
    state: &BackendState,
    ctx: &mut Ctx,
    site: &TargetSite,
) -> NResult<ImplCollection> {
    let file = site.file_path.clone();
    let (line, ch) = (site.line, site.character);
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
    let deduped = crate::backend::filter_implementation_rows(deduped);
    let mut groups_by_row: Vec<&'static str> = Vec::new();
    for r in &deduped {
        groups_by_row.push(classify_location(state, &r.path, r.start_line as u64 + 1).await);
    }
    let mut group_summary: Vec<(String, usize)> = Vec::new();
    for g in GROUP_ORDER {
        let count = groups_by_row.iter().filter(|x| **x == g).count();
        if count > 0 {
            group_summary.push((g.to_string(), count));
        }
    }
    Ok(ImplCollection {
        rows: deduped,
        group_summary,
    })
}

async fn collect_reference_rows(
    locations: &[racli::proto::racli::LspLocation],
) -> Vec<LocationRow> {
    let mut sources = SourceLines::default();
    let mut rows: Vec<LocationRow> = Vec::new();
    for loc in locations {
        let (l0, c0) = loc_start(loc);
        let rendered = sources.location(&loc.uri, l0, c0);
        rows.push(row_from_location(loc, rendered));
    }
    rows
}

async fn collect_reference_ranges_by_path(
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

fn classify_reference_row(
    root: &Path,
    test_globs: &TestGlobs,
    ranges_by_path: &HashMap<String, Vec<TestRange>>,
    path: &str,
    line1: u64,
) -> &'static str {
    if !is_workspace_path(root, path) {
        if test_globs.matches(path) {
            return "tests";
        }
        if is_bench_path(path) {
            return "bench";
        }
        return "other";
    }
    let ranges = ranges_by_path.get(path).map(Vec::as_slice).unwrap_or(&[]);
    classify_group_at_with_globs(path, line1, ranges, test_globs)
}

pub(crate) async fn collect_references_for_site(
    state: &BackendState,
    ctx: &mut Ctx,
    site: &TargetSite,
) -> NResult<Option<ReferenceAssembly>> {
    let file = site.file_path.clone();
    let (line, ch) = (site.line, site.character);
    let reply = state
        .run_rpc(ctx, move |c: Client| {
            let f = file.clone();
            async move { c.find_references(f, line, ch).await }
        })
        .await?;
    if reply.value.locations.is_empty() {
        return Ok(None);
    }
    let (decl, definition_header) = declaration_for_site(site);
    let rows = collect_reference_rows(&reply.value.locations).await;
    let rows = if site.kind() == "TYPE_ALIAS" {
        crate::backend::filter_type_alias_self_rows(rows)
    } else {
        rows
    };
    let ranges_by_path = collect_reference_ranges_by_path(state, &rows).await;
    let root = state.root.clone();
    let test_globs = &state.test_globs;
    let classify = |path: &str, line1: u64| {
        classify_reference_row(&root, test_globs, &ranges_by_path, path, line1)
    };
    Ok(Some(assemble_references(
        rows,
        &decl,
        definition_header,
        classify,
    )))
}
