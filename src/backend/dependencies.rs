use crate::backend::{raw_of_rendered, BackendState, Ctx, ToolOutcome};
use crate::core::{
    fingerprint_lines, get_bool_arg, get_cursor_arg, query_hash, shape_page, NResult, NavError,
    OversizePolicy, ShapeRequest,
};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

// ---------- dependencies tool ----------
#[derive(Debug, Clone, Default)]
pub struct DepGraph {
    pub workspace: std::collections::BTreeSet<String>,
    /// `dependent -> dependency` edges (workspace + external nodes).
    pub edges: Vec<(String, String)>,
}
impl DepGraph {
    pub fn new(
        workspace: std::collections::BTreeSet<String>,
        mut edges: Vec<(String, String)>,
    ) -> Self {
        edges.sort();
        edges.dedup();
        Self { workspace, edges }
    }
    pub fn dependencies_of(&self, name: &str) -> Vec<String> {
        let mut v: Vec<String> = self
            .edges
            .iter()
            .filter(|(a, _)| a == name)
            .map(|(_, b)| b.clone())
            .collect();
        v.sort();
        v.dedup();
        v
    }
    pub fn dependents_of(&self, name: &str) -> Vec<String> {
        let mut v: Vec<String> = self
            .edges
            .iter()
            .filter(|(_, b)| b == name)
            .map(|(a, _)| a.clone())
            .collect();
        v.sort();
        v.dedup();
        v
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DepPath {
    pub edges: Vec<(String, String)>,
    pub external_count: usize,
}

/// Pure BFS over the dependency graph, clamped depth already applied by caller.
fn extend_frontier(
    graph: &DepGraph,
    frontier: &[String],
    reverse: bool,
    visited: &mut HashSet<String>,
    edges: &mut Vec<(String, String)>,
    external: &mut HashSet<String>,
    next_frontier: &mut Vec<String>,
) {
    for node in frontier {
        let neighbours = if reverse {
            graph.dependents_of(node)
        } else {
            graph.dependencies_of(node)
        };
        for nb in neighbours {
            if !graph.workspace.contains(&nb) {
                external.insert(nb);
                continue;
            }
            let (dependent, dependency) = if reverse {
                (nb.clone(), node.clone())
            } else {
                (node.clone(), nb.clone())
            };
            edges.push((dependent, dependency));
            if visited.insert(nb.clone()) {
                next_frontier.push(nb);
            }
        }
    }
}

/// Pure BFS over the dependency graph, clamped depth already applied by caller.
pub fn compute_dep_path(graph: &DepGraph, crate_name: &str, reverse: bool, depth: u32) -> DepPath {
    let mut visited: HashSet<String> = HashSet::new();
    let mut frontier: Vec<String> = vec![crate_name.to_string()];
    visited.insert(crate_name.to_string());
    let mut edges: Vec<(String, String)> = Vec::new();
    let mut external: HashSet<String> = HashSet::new();
    for _level in 0..depth {
        if frontier.is_empty() {
            break;
        }
        let mut next_frontier: Vec<String> = Vec::new();
        extend_frontier(
            graph,
            &frontier,
            reverse,
            &mut visited,
            &mut edges,
            &mut external,
            &mut next_frontier,
        );
        frontier = next_frontier;
    }
    edges.sort();
    edges.dedup();
    DepPath {
        edges,
        external_count: external.len(),
    }
}

pub fn render_dep_summary(graph: &DepGraph, reverse: bool) -> Vec<String> {
    let mut names: Vec<String> = graph.workspace.iter().cloned().collect();
    names.sort();
    let mut out = Vec::new();
    for name in names {
        let (internal_deps, external): (Vec<String>, usize) = if reverse {
            let deps = graph.dependents_of(&name);
            let internal: Vec<String> = deps
                .iter()
                .filter(|d| graph.workspace.contains(*d))
                .cloned()
                .collect();
            let ext = deps
                .iter()
                .filter(|d| !graph.workspace.contains(*d))
                .count();
            (internal, ext)
        } else {
            let deps = graph.dependencies_of(&name);
            let internal: Vec<String> = deps
                .iter()
                .filter(|d| graph.workspace.contains(*d))
                .cloned()
                .collect();
            let ext = deps
                .iter()
                .filter(|d| !graph.workspace.contains(*d))
                .count();
            (internal, ext)
        };
        if internal_deps.is_empty() {
            out.push(format!("{}: internal=0 external={}", name, external));
        } else {
            out.push(format!(
                "{}: internal={} external={} ({})",
                name,
                internal_deps.len(),
                external,
                internal_deps.join(", ")
            ));
        }
    }
    out
}

fn edges_for_node(
    id_to_name: &HashMap<String, String>,
    node: &cargo_metadata::Node,
) -> Vec<(String, String)> {
    let Some(name) = id_to_name.get(&node.id.repr) else {
        return Vec::new();
    };
    node.dependencies
        .iter()
        .filter_map(|dep| {
            id_to_name
                .get(&dep.repr)
                .map(|dname| (name.clone(), dname.clone()))
        })
        .collect()
}

pub(crate) fn dependency_graph_from_metadata(meta: &cargo_metadata::Metadata) -> DepGraph {
    let mut id_to_name: HashMap<String, String> = HashMap::new();
    for p in &meta.packages {
        id_to_name.insert(p.id.repr.clone(), p.name.to_string());
    }
    let workspace: std::collections::BTreeSet<String> = meta
        .workspace_members
        .iter()
        .filter_map(|id| id_to_name.get(&id.repr).cloned())
        .collect();
    let mut edges: Vec<(String, String)> = Vec::new();
    if let Some(resolve) = &meta.resolve {
        for node in &resolve.nodes {
            edges.extend(edges_for_node(&id_to_name, node));
        }
    }
    DepGraph::new(workspace, edges)
}

struct DependenciesQuery {
    crate_name: Option<String>,
    reverse: bool,
    depth: u32,
    max: usize,
    cursor: Option<String>,
}

fn parse_dependencies_query(state: &BackendState, args: &Value) -> NResult<DependenciesQuery> {
    let crate_name = match args.get("crate") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s.clone()),
        Some(_) => return Err(NavError::invalid_args("crate must be a non-empty string")),
    };
    let reverse = get_bool_arg(args, "reverse", false)?;
    let depth: u32 = match args.get("depth") {
        None | Some(Value::Null) => 1,
        Some(v) => {
            let n = v
                .as_i64()
                .ok_or_else(|| NavError::invalid_args("depth must be an integer"))?;
            n.clamp(1, 4) as u32
        }
    };
    let max = state.parse_max_chars(args)?;
    let cursor = get_cursor_arg(args)?;
    Ok(DependenciesQuery {
        crate_name,
        reverse,
        depth,
        max,
        cursor,
    })
}

fn render_dependency_path(
    graph: &DepGraph,
    cname: &str,
    reverse: bool,
    depth: u32,
) -> NResult<Vec<String>> {
    if !graph.workspace.contains(cname) {
        let mut names: Vec<String> = graph.workspace.iter().cloned().collect();
        names.sort();
        let mut e = NavError::not_found(format!("workspace crate '{cname}' not found"));
        e.hint = format!("workspace crates: {}", names.join(", "));
        return Err(e);
    }
    let result = compute_dep_path(graph, cname, reverse, depth);
    let mut lines = vec![format!("external: {}", result.external_count)];
    for (a, b) in &result.edges {
        lines.push(format!("{} -> {}", a, b));
    }
    if result.edges.is_empty() {
        lines.push("(no workspace dependency edges)".to_string());
    }
    Ok(lines)
}

fn compute_dependencies_items(
    root: PathBuf,
    crate_name: Option<String>,
    reverse: bool,
    depth: u32,
) -> NResult<Vec<String>> {
    let mut cmd = cargo_metadata::MetadataCommand::new();
    cmd.current_dir(&root);
    let meta = cmd
        .exec()
        .map_err(|e| NavError::backend_failed(format!("cargo metadata failed: {e}")))?;
    let graph = dependency_graph_from_metadata(&meta);
    match crate_name {
        None => Ok(render_dep_summary(&graph, reverse)),
        Some(cname) => render_dependency_path(&graph, &cname, reverse, depth),
    }
}

pub(crate) async fn tool_dependencies(
    state: &BackendState,
    _ctx: &mut Ctx,
    args: &Value,
) -> NResult<ToolOutcome> {
    let q = parse_dependencies_query(state, args)?;
    let root = state.root.clone();
    let crate_c = q.crate_name.clone();
    let reverse = q.reverse;
    let depth = q.depth;
    let items = tokio::task::spawn_blocking(move || {
        compute_dependencies_items(root, crate_c, reverse, depth)
    })
    .await
    .map_err(|e| NavError::backend_failed(format!("dependencies task failed: {e}")))??;
    let raw = raw_of_rendered(&items);
    let normalized = json!({"crate": q.crate_name, "reverse": reverse, "depth": depth});
    let qh = query_hash("dependencies", &normalized);
    let fp = fingerprint_lines(&items);
    let header = match &q.crate_name {
        Some(c) => format!(
            "dependencies: {} (reverse: {}, depth: {})",
            c, reverse, depth
        ),
        None => format!("dependencies: workspace summary (reverse: {})", reverse),
    };
    let headers = vec![header];
    let page = shape_page(ShapeRequest {
        items: &items,
        item_groups: None,
        group_summary: None,
        header_lines: &headers,
        max_chars: q.max,
        cursor_raw: q.cursor.as_deref(),
        qhash: &qh,
        fingerprint: &fp,
        oversize: OversizePolicy::TruncateItem,
    })?;
    Ok(ToolOutcome::fresh(page.text, page.truncated, raw))
}
