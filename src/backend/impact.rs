use crate::backend::{
    collect_call_walk, collect_implementations_for_site, collect_references_for_site,
    display_name_of, groups_text, raw_of_rendered, resolve_checked, unique_files, BackendState,
    ContextCall, Ctx, ToolOutcome,
};
use crate::core::{
    fingerprint_lines, get_cursor_arg, query_hash, shape_page, NResult, NavError, OversizePolicy,
    ShapeRequest,
};
use serde_json::{json, Value};

// ---------- impact tool ----------
pub const CALL_HIERARCHY_TYPE_NOTE: &str =
    "call hierarchy tracks function calls only; use references/implementations for types";

pub fn call_hierarchy_type_note(type_like: bool) -> Option<&'static str> {
    type_like.then_some(CALL_HIERARCHY_TYPE_NOTE)
}

pub fn is_type_like_kind(kind: &str) -> bool {
    matches!(
        kind.to_ascii_uppercase().as_str(),
        "STRUCT"
            | "ENUM"
            | "INTERFACE"
            | "TRAIT"
            | "TYPE_ALIAS"
            | "TYPE"
            | "CLASS"
            | "UNION"
            | "ENUM_MEMBER"
            | "OBJECT"
    )
}

#[derive(Debug, Clone, Default)]
pub struct ImpactData {
    pub header: String,
    pub production_callers: Vec<ContextCall>,
    pub test_callers: Vec<ContextCall>,
    pub direct_files: Vec<(String, usize)>,
    pub type_target: bool,
    pub implementation_total: usize,
    pub implementation_groups: Vec<(String, usize)>,
    pub implementation_lines: Vec<String>,
    pub reference_total: usize,
    pub reference_groups: Vec<(String, usize)>,
    pub second_order: Vec<String>,
    pub continuation: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct ImpactPlan {
    pub header_lines: Vec<String>,
    pub items: Vec<String>,
    pub groups: Vec<String>,
}

fn impact_header_lines(data: &ImpactData) -> Vec<String> {
    let prod_files = unique_files(&data.production_callers);
    let test_files = unique_files(&data.test_callers);
    let mut header_lines = vec![
        data.header.clone(),
        format!(
            "production_callers: {} (files: {})",
            data.production_callers.len(),
            prod_files
        ),
        format!(
            "test_coverage: {} (files: {})",
            data.test_callers.len(),
            test_files
        ),
        format!("direct_files_affected: {}", data.direct_files.len()),
    ];
    if data.type_target {
        header_lines.push(format!(
            "implementations: {} ({})",
            data.implementation_total,
            groups_text(&data.implementation_groups)
        ));
        header_lines.push(format!(
            "references: {} ({})",
            data.reference_total,
            groups_text(&data.reference_groups)
        ));
    }
    header_lines
}

fn push_group_items(
    items: &mut Vec<String>,
    groups: &mut Vec<String>,
    group: &str,
    lines: Vec<String>,
) {
    for l in lines {
        groups.push(group.to_string());
        items.push(l);
    }
}

fn append_impact_groups(data: &ImpactData, items: &mut Vec<String>, groups: &mut Vec<String>) {
    push_group_items(
        items,
        groups,
        "production_callers",
        data.production_callers.iter().map(|c| c.render()).collect(),
    );
    push_group_items(
        items,
        groups,
        "tests",
        data.test_callers.iter().map(|c| c.render()).collect(),
    );
    push_group_items(
        items,
        groups,
        "files",
        data.direct_files
            .iter()
            .map(|(p, n)| format!("{} ({})", p, n))
            .collect(),
    );
    if data.type_target && !data.implementation_lines.is_empty() {
        push_group_items(
            items,
            groups,
            "implementations",
            data.implementation_lines.clone(),
        );
    }
    push_group_items(items, groups, "second_order", data.second_order.clone());
    push_group_items(items, groups, "continuation", data.continuation.clone());
}

pub fn render_impact_plan(data: &ImpactData) -> ImpactPlan {
    let header_lines = impact_header_lines(data);
    let mut items: Vec<String> = Vec::new();
    let mut groups: Vec<String> = Vec::new();
    append_impact_groups(data, &mut items, &mut groups);
    ImpactPlan {
        header_lines,
        items,
        groups,
    }
}

fn parse_impact_depth(args: &Value) -> NResult<u32> {
    match args.get("depth") {
        None | Some(Value::Null) => Ok(1),
        Some(v) => {
            let n = v
                .as_i64()
                .ok_or_else(|| NavError::invalid_args("depth must be 1 or 2"))?;
            if n != 1 && n != 2 {
                return Err(NavError::invalid_args(format!(
                    "depth must be 1 or 2 (got {n})"
                )));
            }
            Ok(n as u32)
        }
    }
}

fn context_call_from_node(n: &crate::backend::CallNodeInfo) -> ContextCall {
    ContextCall {
        name: n.name.clone(),
        path: n.path.clone(),
        line: n.line,
        col: n.col,
    }
}

fn collect_impact_node(
    n: &crate::backend::CallNodeInfo,
    production_callers: &mut Vec<ContextCall>,
    test_callers: &mut Vec<ContextCall>,
    second_order: &mut Vec<String>,
) {
    if n.depth == 1 {
        let c = context_call_from_node(n);
        match n.group.as_str() {
            "production" => production_callers.push(c),
            "tests" => test_callers.push(c),
            _ => {}
        }
    } else if n.depth == 2 {
        let parent = n.parent.clone().unwrap_or_else(|| "(caller)".to_string());
        second_order.push(format!("{} <- {}", parent, n.render()));
    }
}

fn collect_impact_callers(
    walk: Option<&crate::backend::CallWalk>,
) -> (Vec<ContextCall>, Vec<ContextCall>, Vec<String>) {
    let mut production_callers: Vec<ContextCall> = Vec::new();
    let mut test_callers: Vec<ContextCall> = Vec::new();
    let mut second_order: Vec<String> = Vec::new();
    let Some(w) = walk else {
        return (production_callers, test_callers, second_order);
    };
    for n in &w.nodes {
        collect_impact_node(
            n,
            &mut production_callers,
            &mut test_callers,
            &mut second_order,
        );
    }
    (production_callers, test_callers, second_order)
}

#[derive(Default)]
struct TypeImpactSections {
    implementation_lines: Vec<String>,
    implementation_total: usize,
    implementation_groups: Vec<(String, usize)>,
    impl_paths: Vec<String>,
    reference_total: usize,
    reference_groups: Vec<(String, usize)>,
}

async fn collect_type_impact_sections(
    state: &BackendState,
    ctx: &mut Ctx,
    site: &crate::backend::TargetSite,
    type_target: bool,
) -> NResult<TypeImpactSections> {
    let mut out = TypeImpactSections::default();
    if !type_target {
        return Ok(out);
    }
    let ic = collect_implementations_for_site(state, ctx, site).await?;
    out.implementation_total = ic.rows.len();
    out.implementation_groups = ic.group_summary;
    out.impl_paths = ic.rows.iter().map(|r| r.path.clone()).collect();
    out.implementation_lines = ic.rows.iter().map(|r| r.rendered.clone()).collect();
    if let Some(asm) = collect_references_for_site(state, ctx, site).await? {
        out.reference_total = asm.total;
        out.reference_groups = asm.group_summary;
    }
    Ok(out)
}

fn collect_direct_files(
    production_callers: &[ContextCall],
    test_callers: &[ContextCall],
    impl_paths: &[String],
) -> Vec<(String, usize)> {
    let mut file_counts: std::collections::BTreeMap<String, usize> =
        std::collections::BTreeMap::new();
    for c in production_callers.iter().chain(test_callers.iter()) {
        *file_counts.entry(c.path.clone()).or_insert(0) += 1;
    }
    for p in impl_paths {
        *file_counts.entry(p.clone()).or_insert(0) += 1;
    }
    let mut direct_files: Vec<(String, usize)> = file_counts.into_iter().collect();
    direct_files.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    direct_files
}

fn clip_second_order(second_order: &mut Vec<String>) -> Vec<String> {
    const IMPACT_SECOND_ORDER_CAP: usize = 20;
    let second_order_total = second_order.len();
    if second_order_total <= IMPACT_SECOND_ORDER_CAP {
        return Vec::new();
    }
    second_order.truncate(IMPACT_SECOND_ORDER_CAP);
    vec![format!(
        "second_order detail clipped: {} of {} shown via callers depth=2",
        second_order.len(),
        second_order_total
    )]
}

fn build_impact_header(site: &crate::backend::TargetSite) -> String {
    match &site.symbol {
        Some(m) => format!(
            "impact: {} [{}] {}:{}",
            display_name_of(m),
            m.kind,
            site.display_path(),
            site.line1()
        ),
        None => format!(
            "impact: position [POSITION] {}:{}",
            site.display_path(),
            site.line1()
        ),
    }
}

fn impact_type_target(site: &crate::backend::TargetSite) -> bool {
    site.symbol
        .as_ref()
        .map(|m| is_type_like_kind(&m.kind))
        .unwrap_or(false)
}

fn shape_impact_outcome(
    plan: &ImpactPlan,
    target: &crate::core::Target,
    kind: Option<String>,
    glob: Option<String>,
    depth: u32,
    max: usize,
    cursor: Option<&str>,
) -> NResult<ToolOutcome> {
    let raw = raw_of_rendered(&plan.items);
    let normalized = json!({
        "target": target.normalized_value(),
        "kind": kind,
        "glob": glob,
        "depth": depth,
    });
    let qh = query_hash("impact", &normalized);
    let fp = fingerprint_lines(&plan.items);
    let page = shape_page(ShapeRequest {
        items: &plan.items,
        item_groups: Some(&plan.groups),
        group_summary: None,
        header_lines: &plan.header_lines,
        footer_lines: &[],
        max_chars: max,
        cursor_raw: cursor,
        qhash: &qh,
        fingerprint: &fp,
        oversize: OversizePolicy::TruncateItem,
    })?;
    Ok(ToolOutcome::fresh(page.text, page.truncated, raw))
}

pub(crate) async fn tool_impact(
    state: &BackendState,
    ctx: &mut Ctx,
    args: &Value,
) -> NResult<ToolOutcome> {
    let (target, kind, glob, site) = resolve_checked(state, ctx, args).await?;
    let max = state.parse_max_chars(args)?;
    let cursor = get_cursor_arg(args)?;
    let depth = parse_impact_depth(args)?;
    let walk = collect_call_walk(state, ctx, &site, true, depth).await?;
    let (production_callers, test_callers, mut second_order) =
        collect_impact_callers(walk.as_ref());
    let type_target = impact_type_target(&site);
    let mut sections = collect_type_impact_sections(state, ctx, &site, type_target).await?;
    let direct_files =
        collect_direct_files(&production_callers, &test_callers, &sections.impl_paths);
    let continuation = clip_second_order(&mut second_order);
    let data = ImpactData {
        header: build_impact_header(&site),
        production_callers,
        test_callers,
        direct_files,
        type_target,
        implementation_total: sections.implementation_total,
        implementation_groups: sections.implementation_groups,
        implementation_lines: std::mem::take(&mut sections.implementation_lines),
        reference_total: sections.reference_total,
        reference_groups: sections.reference_groups,
        second_order,
        continuation,
    };
    let plan = render_impact_plan(&data);
    shape_impact_outcome(&plan, &target, kind, glob, depth, max, cursor.as_deref())
}
