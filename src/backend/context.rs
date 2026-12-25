use crate::backend::{
    call_hierarchy_type_note, collect_call_walk, collect_hover_text,
    collect_implementations_for_site, collect_references_for_site, collect_source_lines,
    extract_hover_documentation, hover_signature_lines, is_type_like_kind, resolve_checked,
    BackendState, Ctx, ToolOutcome,
};
use crate::core::{NResult, NavError};
use serde_json::Value;
use std::collections::HashSet;

// ---------- context composite tool ----------
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextSection {
    Signature,
    Documentation,
    Source,
    Callers,
    Tests,
    Callees,
    References,
    Implementations,
}
pub const CONTEXT_DEFAULT_INCLUDE: [&str; 4] = ["signature", "documentation", "callers", "tests"];
pub const CONTEXT_SECTION_NAMES: &str =
    "signature, documentation, source, callers, tests, callees, references, implementations";
impl ContextSection {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Signature => "signature",
            Self::Documentation => "documentation",
            Self::Source => "source",
            Self::Callers => "callers",
            Self::Tests => "tests",
            Self::Callees => "callees",
            Self::References => "references",
            Self::Implementations => "implementations",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim() {
            "signature" => Some(Self::Signature),
            "documentation" | "docs" => Some(Self::Documentation),
            "source" => Some(Self::Source),
            "callers" => Some(Self::Callers),
            "tests" => Some(Self::Tests),
            "callees" => Some(Self::Callees),
            "references" => Some(Self::References),
            "implementations" => Some(Self::Implementations),
            _ => None,
        }
    }
    pub fn order(&self) -> usize {
        match self {
            Self::Signature => 0,
            Self::Documentation => 1,
            Self::Source => 2,
            Self::Callers => 3,
            Self::Tests => 4,
            Self::Callees => 5,
            Self::References => 6,
            Self::Implementations => 7,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextCall {
    pub name: String,
    pub path: String,
    pub line: u64,
    pub col: u64,
}
impl ContextCall {
    pub fn render(&self) -> String {
        format!("{} {}:{}:{}", self.name, self.path, self.line, self.col)
    }
}

#[derive(Debug, Clone, Default)]
pub struct ContextData {
    pub header: String,
    pub type_like: bool,
    pub signature: Vec<String>,
    pub documentation: Vec<String>,
    pub source_lines: Vec<String>,
    pub production_callers: Vec<ContextCall>,
    pub test_callers: Vec<ContextCall>,
    pub workspace_callees: Vec<ContextCall>,
    pub workspace_callee_tests: usize,
    pub external_callee_count: usize,
    pub reference_total: usize,
    pub reference_groups: Vec<(String, usize)>,
    pub implementation_lines: Vec<String>,
    pub implementation_total: usize,
    pub implementation_groups: Vec<(String, usize)>,
}

#[derive(Debug)]
pub struct ContextRendered {
    pub text: String,
    pub truncated: bool,
    pub raw_chars: usize,
}

pub(crate) fn group_count(groups: &[(String, usize)], name: &str) -> usize {
    groups
        .iter()
        .find(|(g, _)| g == name)
        .map(|(_, n)| *n)
        .unwrap_or(0)
}
pub(crate) fn groups_text(groups: &[(String, usize)]) -> String {
    format!(
        "src {}, tests {}, bench {}, other {}",
        group_count(groups, "src"),
        group_count(groups, "tests"),
        group_count(groups, "bench"),
        group_count(groups, "other"),
    )
}
pub(crate) fn unique_files(calls: &[ContextCall]) -> usize {
    let mut set: HashSet<&str> = HashSet::new();
    for c in calls {
        set.insert(c.path.as_str());
    }
    set.len()
}

#[derive(Debug, Clone)]
pub(crate) struct ContextBlock {
    kind: ContextSection,
    summary: Vec<String>,
    items: Vec<String>,
    available: usize,
    shown: usize,
}

pub(crate) const CONTEXT_HARD_CAP_DOCS: usize = 6;
pub(crate) const CONTEXT_HARD_CAP_SOURCE: usize = 12;
pub(crate) const CONTEXT_HARD_CAP_CALLEES: usize = 20;
pub(crate) const CONTEXT_HARD_CAP_IMPLS: usize = 5;

fn signature_block(data: &ContextData) -> ContextBlock {
    let items = data.signature.clone();
    let available = items.len();
    let summary = if available == 0 {
        vec!["(no signature available)".to_string()]
    } else {
        Vec::new()
    };
    ContextBlock {
        kind: ContextSection::Signature,
        summary,
        shown: available,
        items,
        available,
    }
}

fn documentation_block(data: &ContextData) -> ContextBlock {
    let items = data.documentation.clone();
    let available = items.len();
    let shown = available.min(CONTEXT_HARD_CAP_DOCS);
    let summary = if available == 0 {
        vec!["(no documentation found)".to_string()]
    } else {
        Vec::new()
    };
    ContextBlock {
        kind: ContextSection::Documentation,
        summary,
        shown,
        items,
        available,
    }
}

fn source_block(data: &ContextData) -> ContextBlock {
    let items = data.source_lines.clone();
    let available = items.len();
    let shown = available.min(CONTEXT_HARD_CAP_SOURCE);
    let summary = if available == 0 {
        vec!["(no source available)".to_string()]
    } else {
        Vec::new()
    };
    ContextBlock {
        kind: ContextSection::Source,
        summary,
        shown,
        items,
        available,
    }
}

fn callers_block(data: &ContextData) -> ContextBlock {
    let items: Vec<String> = data.production_callers.iter().map(|c| c.render()).collect();
    let available = items.len();
    let mut summary = vec![format!(
        "production: {} (files: {})",
        available,
        unique_files(&data.production_callers)
    )];
    if available == 0 {
        summary.push(
            call_hierarchy_type_note(data.type_like)
                .map(|n| format!("({n})"))
                .unwrap_or_else(|| "(none)".to_string()),
        );
    }
    ContextBlock {
        kind: ContextSection::Callers,
        summary,
        shown: available,
        items,
        available,
    }
}

fn tests_block(data: &ContextData) -> ContextBlock {
    // group test callers by test file, preserving first-seen file order
    let mut files: Vec<(String, Vec<String>)> = Vec::new();
    for c in &data.test_callers {
        if let Some((_, names)) = files.iter_mut().find(|(p, _)| p == &c.path) {
            names.push(c.name.clone());
        } else {
            files.push((c.path.clone(), vec![c.name.clone()]));
        }
    }
    let items: Vec<String> = files
        .iter()
        .map(|(p, names)| format!("{} ({}): {}", p, names.len(), names.join(", ")))
        .collect();
    let available = items.len();
    let mut summary = vec![format!(
        "tests: {} (files: {})",
        data.test_callers.len(),
        files.len()
    )];
    if data.test_callers.is_empty() {
        summary.push(
            call_hierarchy_type_note(data.type_like)
                .map(|n| format!("({n})"))
                .unwrap_or_else(|| "(none)".to_string()),
        );
    }
    ContextBlock {
        kind: ContextSection::Tests,
        summary,
        shown: available,
        items,
        available,
    }
}

fn callees_block(data: &ContextData) -> ContextBlock {
    let items: Vec<String> = data.workspace_callees.iter().map(|c| c.render()).collect();
    let available = items.len();
    let shown = available.min(CONTEXT_HARD_CAP_CALLEES);
    let tests_count = data.workspace_callee_tests.min(available);
    let prod = available.saturating_sub(tests_count);
    let mut summary = vec![
        format!(
            "workspace: {} (production: {}, tests: {})",
            available, prod, tests_count
        ),
        format!("external: {}", data.external_callee_count),
    ];
    if available == 0 {
        summary.push(
            call_hierarchy_type_note(data.type_like)
                .map(|n| format!("({n})"))
                .unwrap_or_else(|| "(none)".to_string()),
        );
    }
    ContextBlock {
        kind: ContextSection::Callees,
        summary,
        shown,
        items,
        available,
    }
}

fn references_block(data: &ContextData) -> ContextBlock {
    let summary = vec![format!(
        "total: {} ({})",
        data.reference_total,
        groups_text(&data.reference_groups)
    )];
    ContextBlock {
        kind: ContextSection::References,
        summary,
        shown: 0,
        items: Vec::new(),
        available: 0,
    }
}

fn implementations_block(data: &ContextData) -> ContextBlock {
    let items = data.implementation_lines.clone();
    let available = items.len();
    let shown = available.min(CONTEXT_HARD_CAP_IMPLS);
    let summary = vec![format!(
        "total: {} ({})",
        data.implementation_total,
        groups_text(&data.implementation_groups)
    )];
    ContextBlock {
        kind: ContextSection::Implementations,
        summary,
        shown,
        items,
        available,
    }
}

fn context_block_for(data: &ContextData, section: ContextSection) -> ContextBlock {
    match section {
        ContextSection::Signature => signature_block(data),
        ContextSection::Documentation => documentation_block(data),
        ContextSection::Source => source_block(data),
        ContextSection::Callers => callers_block(data),
        ContextSection::Tests => tests_block(data),
        ContextSection::Callees => callees_block(data),
        ContextSection::References => references_block(data),
        ContextSection::Implementations => implementations_block(data),
    }
}

pub(crate) fn context_blocks(data: &ContextData, include: &[ContextSection]) -> Vec<ContextBlock> {
    include
        .iter()
        .map(|section| context_block_for(data, *section))
        .collect()
}

fn push_continuation(data: &ContextData, b: &ContextBlock, out: &mut Vec<String>) {
    match b.kind {
        ContextSection::Signature if b.shown < b.available => out.push(format!(
            "signature clipped: {} of {} lines via definition",
            b.shown, b.available
        )),
        ContextSection::Documentation if b.shown < b.available => out.push(format!(
            "documentation clipped: {} of {} lines via definition",
            b.shown, b.available
        )),
        ContextSection::Source if b.shown < b.available => {
            out.push("source clipped — full source via symbol_source".to_string());
            out.push(format!(
                "source available ({} lines) via symbol_source",
                b.available
            ));
        }
        ContextSection::Callers if b.shown < b.available => out.push(format!(
            "callers detail clipped: {} of {} shown via callers",
            b.shown, b.available
        )),
        ContextSection::Tests if b.shown < b.available => out.push(format!(
            "tests detail clipped: {} of {} test files shown via callers",
            b.shown, b.available
        )),
        ContextSection::Callees if b.shown < b.available => out.push(format!(
            "callees detail clipped: {} of {} shown via callees (external: {})",
            b.shown, b.available, data.external_callee_count
        )),
        ContextSection::Implementations if b.shown < b.available => {
            out.push(format!(
                "implementations: {} ({}) via implementations",
                data.implementation_total,
                groups_text(&data.implementation_groups)
            ));
            out.push(format!(
                "implementations detail clipped: {} of {} shown via implementations",
                b.shown, b.available
            ));
        }
        _ => {}
    }
}

pub(crate) fn context_continuations(data: &ContextData, blocks: &[ContextBlock]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for b in blocks {
        push_continuation(data, b, &mut out);
    }
    out
}

pub(crate) fn build_context_text(
    data: &ContextData,
    blocks: &[ContextBlock],
    truncated: bool,
) -> String {
    let mut lines: Vec<String> = Vec::new();
    lines.push(format!("total: {}", blocks.len()));
    lines.push(format!("showing: {} of {}", blocks.len(), blocks.len()));
    lines.push(format!("truncated: {}", truncated));
    lines.push(data.header.clone());
    for b in blocks {
        lines.push(format!("{}:", b.kind.name()));
        lines.extend(b.summary.iter().cloned());
        for it in b.items.iter().take(b.shown) {
            lines.push(it.clone());
        }
    }
    let cont = context_continuations(data, blocks);
    if !cont.is_empty() {
        lines.push("continuation:".to_string());
        lines.extend(cont);
    }
    let mut s = lines.join("\n");
    s.push('\n');
    s
}

/// Pure context renderer: deterministic fair-share budget, header + signature
/// prioritized, every clipped/omitted section named in `continuation:`.
fn normalized_sections(include: &[ContextSection]) -> Vec<ContextSection> {
    let mut sections: Vec<ContextSection> = include.to_vec();
    sections.sort_by_key(|s| s.order());
    sections.dedup();
    sections
}

fn context_raw_chars(data: &ContextData, blocks: &[ContextBlock]) -> usize {
    let full_blocks: Vec<ContextBlock> = blocks
        .iter()
        .cloned()
        .map(|mut b| {
            b.shown = b.available;
            if b.kind == ContextSection::References {
                b.shown = 0;
            }
            b
        })
        .collect();
    build_context_text(data, &full_blocks, true).chars().count()
}

fn context_is_truncated(blocks: &[ContextBlock]) -> bool {
    blocks.iter().any(|b| b.shown < b.available)
}

fn pick_context_victim(blocks: &[ContextBlock]) -> Option<usize> {
    let mut victim: Option<usize> = None;
    let mut victim_cost: usize = 0;
    for (i, b) in blocks.iter().enumerate() {
        if b.kind == ContextSection::Signature || b.shown == 0 {
            continue;
        }
        let cost: usize = b
            .items
            .iter()
            .take(b.shown)
            .map(|s| s.chars().count() + 1)
            .sum();
        if cost > victim_cost {
            victim_cost = cost;
            victim = Some(i);
        }
    }
    if victim.is_none() {
        return blocks
            .iter()
            .position(|b| b.kind == ContextSection::Signature && b.shown > 0);
    }
    victim
}

/// Pure context renderer: deterministic fair-share budget, header + signature
/// prioritized, every clipped/omitted section named in `continuation:`.
pub fn render_context(
    data: &ContextData,
    include: &[ContextSection],
    max_chars: usize,
) -> ContextRendered {
    let sections = normalized_sections(include);
    let mut blocks = context_blocks(data, &sections);
    let raw_chars = context_raw_chars(data, &blocks);
    let mut text = build_context_text(data, &blocks, context_is_truncated(&blocks));
    while text.chars().count() > max_chars {
        if let Some(i) = pick_context_victim(&blocks) {
            if blocks[i].shown == 0 {
                break;
            }
            blocks[i].shown -= 1;
            text = build_context_text(data, &blocks, context_is_truncated(&blocks));
        } else {
            break;
        }
    }
    let truncated = context_is_truncated(&blocks);
    if text.chars().count() > max_chars {
        text = text.chars().take(max_chars).collect();
    }
    ContextRendered {
        text,
        truncated,
        raw_chars,
    }
}

fn parse_context_include(args: &Value) -> NResult<Vec<ContextSection>> {
    match args.get("include") {
        None | Some(Value::Null) => Ok(CONTEXT_DEFAULT_INCLUDE
            .iter()
            .filter_map(|s| ContextSection::parse(s))
            .collect()),
        Some(Value::Array(arr)) => parse_context_include_array(arr),
        Some(_) => Err(NavError::invalid_args(
            "include must be an array of section strings",
        )),
    }
}

fn parse_context_include_array(arr: &[Value]) -> NResult<Vec<ContextSection>> {
    let mut out: Vec<ContextSection> = Vec::new();
    for v in arr {
        let s = v
            .as_str()
            .ok_or_else(|| NavError::invalid_args("include must be an array of section strings"))?;
        let parsed = ContextSection::parse(s).ok_or_else(|| {
            let mut e = NavError::invalid_args(format!("unknown context section '{s}'"));
            e.hint = format!("valid sections: {}", CONTEXT_SECTION_NAMES);
            e
        })?;
        if !out.contains(&parsed) {
            out.push(parsed);
        }
    }
    Ok(out)
}

async fn collect_hover_sections(
    state: &BackendState,
    ctx: &mut Ctx,
    site: &crate::backend::TargetSite,
    include: &[ContextSection],
) -> NResult<(Vec<String>, Vec<String>)> {
    let need_hover = include.contains(&ContextSection::Signature)
        || include.contains(&ContextSection::Documentation);
    let hover = if need_hover {
        collect_hover_text(state, ctx, site).await?
    } else {
        None
    };
    let signature = match (&hover, include.contains(&ContextSection::Signature)) {
        (Some(h), true) => hover_signature_lines(h),
        _ => Vec::new(),
    };
    let documentation = match (&hover, include.contains(&ContextSection::Documentation)) {
        (Some(h), true) => extract_hover_documentation(h),
        _ => Vec::new(),
    };
    Ok((signature, documentation))
}

fn collect_caller_groups(walk: &crate::backend::CallWalk) -> (Vec<ContextCall>, Vec<ContextCall>) {
    let mut production_callers: Vec<ContextCall> = Vec::new();
    let mut test_callers: Vec<ContextCall> = Vec::new();
    for n in walk.nodes.iter().filter(|n| n.depth == 1) {
        let c = ContextCall {
            name: n.name.clone(),
            path: n.path.clone(),
            line: n.line,
            col: n.col,
        };
        match n.group.as_str() {
            "production" => production_callers.push(c),
            "tests" => test_callers.push(c),
            _ => {}
        }
    }
    (production_callers, test_callers)
}

async fn collect_caller_sections(
    state: &BackendState,
    ctx: &mut Ctx,
    site: &crate::backend::TargetSite,
    include: &[ContextSection],
) -> NResult<(Vec<ContextCall>, Vec<ContextCall>)> {
    if !(include.contains(&ContextSection::Callers) || include.contains(&ContextSection::Tests)) {
        return Ok((Vec::new(), Vec::new()));
    }
    let Some(walk) = collect_call_walk(state, ctx, site, true, 1).await? else {
        return Ok((Vec::new(), Vec::new()));
    };
    Ok(collect_caller_groups(&walk))
}

fn collect_callee_groups(walk: &crate::backend::CallWalk) -> (Vec<ContextCall>, usize, usize) {
    let mut workspace_callees: Vec<ContextCall> = Vec::new();
    let mut workspace_callee_tests = 0usize;
    let mut external_callee_count = 0usize;
    for n in walk.nodes.iter().filter(|n| n.depth == 1) {
        if n.group == "external" {
            external_callee_count += 1;
            continue;
        }
        if n.group == "tests" {
            workspace_callee_tests += 1;
        }
        workspace_callees.push(ContextCall {
            name: n.name.clone(),
            path: n.path.clone(),
            line: n.line,
            col: n.col,
        });
    }
    (
        workspace_callees,
        workspace_callee_tests,
        external_callee_count,
    )
}

async fn collect_callee_sections(
    state: &BackendState,
    ctx: &mut Ctx,
    site: &crate::backend::TargetSite,
    include: &[ContextSection],
) -> NResult<(Vec<ContextCall>, usize, usize)> {
    if !include.contains(&ContextSection::Callees) {
        return Ok((Vec::new(), 0, 0));
    }
    let Some(walk) = collect_call_walk(state, ctx, site, false, 1).await? else {
        return Ok((Vec::new(), 0, 0));
    };
    Ok(collect_callee_groups(&walk))
}

async fn collect_reference_sections(
    state: &BackendState,
    ctx: &mut Ctx,
    site: &crate::backend::TargetSite,
    include: &[ContextSection],
) -> NResult<(usize, Vec<(String, usize)>)> {
    if !include.contains(&ContextSection::References) {
        return Ok((0, Vec::new()));
    }
    match collect_references_for_site(state, ctx, site).await? {
        Some(asm) => Ok((asm.total, asm.group_summary)),
        None => Ok((0, Vec::new())),
    }
}

async fn collect_implementation_sections(
    state: &BackendState,
    ctx: &mut Ctx,
    site: &crate::backend::TargetSite,
    include: &[ContextSection],
) -> NResult<(Vec<String>, usize, Vec<(String, usize)>)> {
    if !include.contains(&ContextSection::Implementations) {
        return Ok((Vec::new(), 0, Vec::new()));
    }
    let ic = collect_implementations_for_site(state, ctx, site).await?;
    Ok((
        ic.rows.iter().map(|r| r.rendered.clone()).collect(),
        ic.rows.len(),
        ic.group_summary,
    ))
}

pub(crate) async fn tool_context(
    state: &BackendState,
    ctx: &mut Ctx,
    args: &Value,
) -> NResult<ToolOutcome> {
    let (_target, _kind, _glob, site) = resolve_checked(state, ctx, args).await?;
    let max = state.parse_max_chars(args)?;
    let include = parse_context_include(args)?;
    let (signature, documentation) = collect_hover_sections(state, ctx, &site, &include).await?;
    let source_lines = if include.contains(&ContextSection::Source) {
        let target = site.as_racli_target();
        collect_source_lines(state, ctx, &[target]).await?.lines
    } else {
        Vec::new()
    };
    let (production_callers, test_callers) =
        collect_caller_sections(state, ctx, &site, &include).await?;
    let (workspace_callees, workspace_callee_tests, external_callee_count) =
        collect_callee_sections(state, ctx, &site, &include).await?;
    let (reference_total, reference_groups) =
        collect_reference_sections(state, ctx, &site, &include).await?;
    let (implementation_lines, implementation_total, implementation_groups) =
        collect_implementation_sections(state, ctx, &site, &include).await?;
    let data = ContextData {
        header: site.header_line(),
        type_like: is_type_like_kind(&site.kind()),
        signature,
        documentation,
        source_lines,
        production_callers,
        test_callers,
        workspace_callees,
        workspace_callee_tests,
        external_callee_count,
        reference_total,
        reference_groups,
        implementation_lines,
        implementation_total,
        implementation_groups,
    };
    let rendered = render_context(&data, &include, max);
    Ok(ToolOutcome::fresh(
        rendered.text,
        rendered.truncated,
        rendered.raw_chars,
    ))
}
