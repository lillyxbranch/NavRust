use crate::backend::{snippet, timeout_error, BackendState, Ctx};
use crate::core::{
    canonical, classify_group_at_with_globs, classify_group_with_globs, compile_glob,
    fingerprint_locations, format_ambiguous, is_bench_path, normalize_symbol_kind, Candidate,
    NResult, NavError, Target, GROUP_ORDER,
};
use racli::proto::racli::LspLocation;
use racli::racli_backend::RacliBackend;
use racli::symbol::{targets, SymbolArgs, Target as RacliTarget, TargetSpec};
use racli::text_position::display_path;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

// ---------- symbol resolution via racli::symbol::targets ----------
pub(crate) fn display_name_of(m: &racli::symbol::SymbolMatch) -> String {
    match &m.container_name {
        Some(c) if !c.is_empty() => format!("{}::{}", c, m.name),
        _ => m.name.clone(),
    }
}
pub(crate) fn candidates_of(targets: &[RacliTarget], symbol: &str) -> Vec<Candidate> {
    targets
        .iter()
        .map(|t| match &t.symbol {
            Some(m) => Candidate {
                name: display_name_of(m),
                kind: m.kind.clone(),
                path: display_path(&m.uri),
                line: m.range.start.line as u64 + 1,
            },
            None => Candidate {
                name: symbol.to_string(),
                kind: String::new(),
                path: t.file_path.clone(),
                line: t.line as u64 + 1,
            },
        })
        .collect()
}

fn build_symbol_args(kind: &Option<String>, glob: &Option<String>) -> NResult<SymbolArgs> {
    let normalized_kind = kind.as_ref().map(|k| normalize_symbol_kind(k));
    let glob = match glob {
        Some(g) => {
            let _ = compile_glob(g, true)
                .map_err(|e| NavError::invalid_args(format!("invalid glob '{g}': {e}")))?;
            Some(
                g.as_str()
                    .parse()
                    .map_err(|e| NavError::invalid_args(format!("invalid glob '{g}': {e}")))?,
            )
        }
        None => None,
    };
    Ok(SymbolArgs {
        kind: normalized_kind,
        glob,
    })
}

fn target_specs(target: &Target) -> Vec<TargetSpec> {
    match target {
        Target::Symbol(sym) => vec![TargetSpec::Name(sym.clone())],
        // API is 1-based; the library's TargetSpec::Position is LSP 0-based
        Target::Position {
            path,
            line,
            character,
        } => vec![TargetSpec::Position {
            path: PathBuf::from(path),
            line: (line - 1) as u32,
            character: (character - 1) as u32,
        }],
    }
}

fn map_symbol_resolution_error(e: String) -> NavError {
    if e.contains("timed out") || e.contains("deadline") || e.contains("Deadline") {
        timeout_error()
    } else {
        NavError::backend_failed(format!(
            "racli symbol resolution failed: {}",
            snippet(&e, 400)
        ))
    }
}

pub(crate) async fn resolve_targets(
    state: &BackendState,
    ctx: &Ctx,
    target: &Target,
    kind: &Option<String>,
    glob: &Option<String>,
) -> NResult<(Vec<RacliTarget>, Vec<String>)> {
    state.wait_ready(ctx).await?;
    let client = state.get_client().await?;
    let symbol_args = build_symbol_args(kind, glob)?;
    let specs = target_specs(target);
    let remaining = ctx.remaining();
    if remaining.is_zero() {
        return Err(timeout_error());
    }
    let backend_dyn: &dyn RacliBackend = &client;
    let resolved = tokio::time::timeout(remaining, targets(backend_dyn, &symbol_args, specs))
        .await
        .map_err(|_| timeout_error())?
        .map_err(map_symbol_resolution_error)?;
    Ok((resolved.targets, resolved.errors))
}

fn empty_resolved_detail(symbol: Option<&str>, errors: &[String]) -> String {
    if symbol.is_some() {
        if errors.is_empty() {
            format!(
                "no definition found for symbol '{}'",
                symbol.unwrap_or_default()
            )
        } else {
            snippet(&errors.join("; "), 600)
        }
    } else if errors.is_empty() {
        "no symbol/definition found at the given position".to_string()
    } else {
        snippet(&errors.join("; "), 600)
    }
}

pub(crate) fn check_resolved(
    symbol: Option<&str>,
    resolved: &[RacliTarget],
    errors: &[String],
) -> NResult<()> {
    // distinct definition locations (targets are already deduped by uri+range upstream)
    let mut keys = std::collections::BTreeSet::new();
    for t in resolved {
        keys.insert((t.file_path.clone(), t.line, t.character));
    }
    if keys.is_empty() {
        return Err(NavError::not_found(empty_resolved_detail(symbol, errors)));
    }
    if let Some(sym) = symbol {
        if keys.len() > 1 {
            return Err(format_ambiguous(sym, &candidates_of(resolved, sym)));
        }
    }
    Ok(())
}

// ---------- location rows / dedup / references assembly ----------
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocationRow {
    /// Display path (relative to the workspace root when under it).
    pub path: String,
    /// 0-based LSP start line.
    pub start_line: u32,
    /// 0-based LSP start character.
    pub start_char: u32,
    pub end_line: u32,
    pub end_char: u32,
    pub rendered: String,
}
impl LocationRow {
    pub fn key(&self) -> (String, u32, u32, u32, u32) {
        (
            self.path.clone(),
            self.start_line,
            self.start_char,
            self.end_line,
            self.end_char,
        )
    }
}

pub(crate) fn loc_range(loc: &LspLocation) -> (u32, u32, u32, u32) {
    let (sl, sc) = loc
        .range
        .as_ref()
        .and_then(|r| r.start.as_ref())
        .map(|p| (p.line, p.character))
        .unwrap_or((0, 0));
    let (el, ec) = loc
        .range
        .as_ref()
        .and_then(|r| r.end.as_ref())
        .map(|p| (p.line, p.character))
        .unwrap_or((sl, sc));
    (sl, sc, el, ec)
}
pub(crate) fn loc_start(loc: &LspLocation) -> (u32, u32) {
    let (sl, sc, _, _) = loc_range(loc);
    (sl, sc)
}
pub(crate) fn row_from_location(loc: &LspLocation, rendered: String) -> LocationRow {
    let (sl, sc, el, ec) = loc_range(loc);
    LocationRow {
        path: display_path(&loc.uri),
        start_line: sl,
        start_char: sc,
        end_line: el,
        end_char: ec,
        rendered,
    }
}

/// Dedup a location list by `(uri/path, start, end)` before counting,
/// grouping or pagination. Preserves first-occurrence order.
pub fn dedup_rows(rows: Vec<LocationRow>) -> (Vec<LocationRow>, usize) {
    let mut seen: HashSet<(String, u32, u32, u32, u32)> = HashSet::new();
    let mut out = Vec::new();
    let mut dups = 0usize;
    for r in rows {
        if seen.insert(r.key()) {
            out.push(r);
        } else {
            dups += 1;
        }
    }
    (out, dups)
}

/// Fingerprint of ordered location rows as 1-based `(path, line, col)` tuples.
pub fn fingerprint_rows(rows: &[&LocationRow]) -> String {
    let tuples: Vec<(String, u64, u64)> = rows
        .iter()
        .map(|r| {
            (
                r.path.clone(),
                r.start_line as u64 + 1,
                r.start_char as u64 + 1,
            )
        })
        .collect();
    fingerprint_locations(&tuples)
}

pub fn definition_header_for_symbol(
    name: &str,
    kind: &str,
    path: &str,
    line0: u32,
    char0: u32,
) -> String {
    format!(
        "definition: {}:{}:{} {} [{}]",
        path,
        line0 + 1,
        char0 + 1,
        name,
        kind
    )
}
pub fn definition_header_for_position(path: &str, line0: u32, char0: u32) -> String {
    format!("definition: {}:{}:{}", path, line0 + 1, char0 + 1)
}

/// Declaration location used to separate the definition header from references.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeclarationLocation {
    pub path: String,
    pub line0: u32,
    pub char0: u32,
}
impl DeclarationLocation {
    pub fn matches(&self, r: &LocationRow) -> bool {
        r.path == self.path && r.start_line == self.line0 && r.start_char == self.char0
    }
}

#[derive(Debug, Clone)]
pub struct ReferenceAssembly {
    pub definition_header: String,
    pub items: Vec<String>,
    pub groups: Vec<String>,
    pub group_summary: Vec<(String, usize)>,
    pub total: usize,
    pub excluded_declaration: usize,
    pub duplicate_locations: usize,
    pub fingerprint: String,
}

/// Reference assembly, independent of rust-analyzer: dedup by
/// `(path,start,end)`, exclude the declaration from items and total, keep the
/// declaration as a separate header line, then group in GROUP_ORDER.
/// `classify(path, 1_based_line)` returns one of GROUP_ORDER.
fn filter_declaration_rows(
    deduped: Vec<LocationRow>,
    declaration: &DeclarationLocation,
) -> (Vec<LocationRow>, usize) {
    let mut excluded = 0usize;
    let refs = deduped
        .into_iter()
        .filter(|r| {
            if declaration.matches(r) {
                excluded += 1;
                false
            } else {
                true
            }
        })
        .collect();
    (refs, excluded)
}

fn collect_group_rows<'a>(
    group: &str,
    refs: &'a [LocationRow],
    classify: &impl Fn(&str, u64) -> &'static str,
    items: &mut Vec<String>,
    groups: &mut Vec<String>,
    ordered_rows: &mut Vec<&'a LocationRow>,
) -> usize {
    let mut count = 0usize;
    for r in refs {
        let line1 = r.start_line as u64 + 1;
        if classify(&r.path, line1) == group {
            items.push(r.rendered.clone());
            groups.push(group.to_string());
            ordered_rows.push(r);
            count += 1;
        }
    }
    count
}

/// Reference assembly, independent of rust-analyzer: dedup by
/// `(path,start,end)`, exclude the declaration from items and total, keep the
/// declaration as a separate header line, then group in GROUP_ORDER.
/// `classify(path, 1_based_line)` returns one of GROUP_ORDER.
pub fn assemble_references(
    rows: Vec<LocationRow>,
    declaration: &DeclarationLocation,
    definition_header: String,
    classify: impl Fn(&str, u64) -> &'static str,
) -> ReferenceAssembly {
    let (deduped, duplicates) = dedup_rows(rows);
    let (refs, excluded) = filter_declaration_rows(deduped, declaration);
    let mut items = Vec::new();
    let mut groups = Vec::new();
    let mut summary = Vec::new();
    let mut ordered_rows: Vec<&LocationRow> = Vec::new();
    for g in GROUP_ORDER {
        let count = collect_group_rows(
            g,
            &refs,
            &classify,
            &mut items,
            &mut groups,
            &mut ordered_rows,
        );
        if count > 0 {
            summary.push((g.to_string(), count));
        }
    }
    let fingerprint = fingerprint_rows(&ordered_rows);
    let total = items.len();
    ReferenceAssembly {
        definition_header,
        items,
        groups,
        group_summary: summary,
        total,
        excluded_declaration: excluded,
        duplicate_locations: duplicates,
        fingerprint,
    }
}

// ---------- workspace path / classification ----------
pub fn is_workspace_path(root: &Path, display: &str) -> bool {
    if display.contains("://") {
        return false;
    }
    let p = Path::new(display);
    if !p.is_absolute() {
        return true;
    }
    let root_c = canonical(root);
    let p_c = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    p_c.starts_with(&root_c)
}

/// Async classification for a display path + 1-based line: path rules first,
/// then cached test-module / `#[cfg(test)]` ranges. Non-workspace files are
/// classified by path only (outer tools group them as external).
pub async fn classify_location(state: &BackendState, path: &str, line: u64) -> &'static str {
    if !is_workspace_path(&state.root, path) {
        return if state.test_globs.matches(path) {
            "tests"
        } else if is_bench_path(path) {
            "bench"
        } else {
            "other"
        };
    }
    let base = classify_group_with_globs(path, &state.test_globs);
    if base == "tests" {
        return "tests";
    }
    let ranges = state.test_ranges_for_path(path).await;
    classify_group_at_with_globs(path, line, &ranges, &state.test_globs)
}

#[cfg(test)]
mod tests {
    use super::check_resolved;
    use crate::core::{CODE_AMBIGUOUS, CODE_NOT_FOUND};
    use racli::symbol::Target as RacliTarget;

    fn mk_target(name: &str, kind: &str, uri: &str, line: u32) -> RacliTarget {
        RacliTarget {
            symbol: Some(racli::symbol::SymbolMatch {
                name: name.into(),
                kind: kind.into(),
                container_name: None,
                uri: uri.into(),
                range: racli::symbol::RangeJson {
                    start: racli::symbol::PositionJson { line, character: 0 },
                    end: racli::symbol::PositionJson { line, character: 1 },
                },
            }),
            file_path: uri.trim_start_matches("file://").to_string(),
            line,
            character: 0,
        }
    }

    #[test]
    fn check_resolved_ambiguity_and_notfound() {
        let one = vec![mk_target(
            "HoldoutGrant",
            "STRUCT",
            "file:///x/runs.rs",
            806,
        )];
        assert!(check_resolved(Some("HoldoutGrant"), &one, &[]).is_ok());
        let mut two = vec![
            mk_target("HoldoutGrant", "STRUCT", "file:///x/runs.rs", 806),
            mk_target("HoldoutGrant", "ENUM_MEMBER", "file:///x/error.rs", 233),
        ];
        two[1].file_path = "/x/error.rs".into();
        let e = check_resolved(Some("HoldoutGrant"), &two, &[]).unwrap_err();
        assert_eq!(e.code, CODE_AMBIGUOUS);
        assert!(e.message.contains("807") || e.message.contains("runs.rs"));
        let e2 = check_resolved(Some("Nope"), &[], &["no symbol named Nope".into()]).unwrap_err();
        assert_eq!(e2.code, CODE_NOT_FOUND);
    }
}
