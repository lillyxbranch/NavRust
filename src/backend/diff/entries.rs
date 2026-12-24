use crate::backend::{
    check_resolved, collect_call_walk, inclusive_end_line_0, outline_extractors, resolve_targets,
    symbol_type_kind, BackendState, CallNodeInfo, Ctx, TargetSite,
};
use crate::core::{
    normalize_symbol_kind, NResult, NavError, Target, CODE_AMBIGUOUS, CODE_NOT_FOUND,
};
use ast_grep_core::tree_sitter::LanguageExt;
use ast_grep_language::SupportLang;
use ast_grep_outline::model::{OutlineItem, SymbolType};
use std::collections::HashSet;
use std::path::Path;

use super::git::ChangedHunk;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutlineSymbolSpan {
    pub name: String,
    pub kind: String,
    pub start_line: u64,
    pub end_line: u64,
}

pub fn lsp_kind_for_symbol_type(ty: SymbolType) -> &'static str {
    match ty {
        SymbolType::Struct => "STRUCT",
        SymbolType::Enum => "ENUM",
        SymbolType::Interface => "INTERFACE",
        SymbolType::Object => "IMPL",
        SymbolType::Function => "FUNCTION",
        SymbolType::Method => "METHOD",
        SymbolType::Module => "MODULE",
        SymbolType::Constant => "CONSTANT",
        SymbolType::Variable => "STATIC",
        SymbolType::Field => "FIELD",
        SymbolType::EnumMember => "ENUM_MEMBER",
        SymbolType::TypeParameter => "TYPE_ALIAS",
        SymbolType::Class => "CLASS",
        other => match symbol_type_kind(other) {
            "mod" => "MODULE",
            "type" => "TYPE_ALIAS",
            "const" => "CONSTANT",
            "static" => "STATIC",
            "trait" => "INTERFACE",
            "impl" => "IMPL",
            _ => "UNKNOWN",
        },
    }
}

/// Extract all non-import outline spans (items and members) with 1-based
/// inclusive line ranges, qualified member names `Parent::member`.
pub fn outline_symbol_spans_from_source(
    source: &str,
    _path: &str,
) -> NResult<Vec<OutlineSymbolSpan>> {
    let extractors = outline_extractors()?;
    let grep = SupportLang::Rust.ast_grep(source);
    let items: Vec<OutlineItem<'_>> = extractors.extract(grep.root()).collect();
    let mut out: Vec<OutlineSymbolSpan> = Vec::new();
    for item in &items {
        if item.is_import {
            continue;
        }
        let e = &item.entry;
        let start = e.range.start.line as u64 + 1;
        let end = (inclusive_end_line_0(&e.range) as u64 + 1).max(start);
        out.push(OutlineSymbolSpan {
            name: e.name.to_string(),
            kind: lsp_kind_for_symbol_type(e.symbol_type).to_string(),
            start_line: start,
            end_line: end,
        });
        for m in &item.members {
            let me = &m.entry;
            let ms = me.range.start.line as u64 + 1;
            let me_end = (inclusive_end_line_0(&me.range) as u64 + 1).max(ms);
            out.push(OutlineSymbolSpan {
                name: format!("{}::{}", e.name, me.name),
                kind: lsp_kind_for_symbol_type(me.symbol_type).to_string(),
                start_line: ms,
                end_line: me_end,
            });
        }
    }
    Ok(out)
}

/// Map changed hunks to the most specific enclosing outline symbols: a span
/// is kept when it intersects a hunk and does not strictly contain another
/// intersecting span (so a method beats its enclosing impl block).
pub fn map_changed_hunks_to_symbols(
    spans: &[OutlineSymbolSpan],
    hunks: &[ChangedHunk],
) -> Vec<OutlineSymbolSpan> {
    let mut out: Vec<OutlineSymbolSpan> = Vec::new();
    for h in hunks {
        if h.path.is_empty() {
            continue;
        }
        let candidates: Vec<&OutlineSymbolSpan> = spans
            .iter()
            .filter(|s| s.start_line <= h.end_line && s.end_line >= h.start_line)
            .collect();
        for s in &candidates {
            let contains = candidates.iter().any(|o| {
                o.start_line >= s.start_line
                    && o.end_line <= s.end_line
                    && (o.start_line > s.start_line || o.end_line < s.end_line)
            });
            if !contains && !out.iter().any(|x| x == *s) {
                out.push((*s).clone());
            }
        }
    }
    out.sort_by(|a, b| {
        a.start_line
            .cmp(&b.start_line)
            .then_with(|| a.end_line.cmp(&b.end_line))
            .then_with(|| a.name.cmp(&b.name))
    });
    out
}

fn is_missing_target_error(e: &NavError) -> bool {
    e.code == CODE_NOT_FOUND || e.code == CODE_AMBIGUOUS
}

async fn try_resolve_one(
    state: &BackendState,
    ctx: &mut Ctx,
    name: &str,
    kind_opt: Option<String>,
) -> NResult<Option<TargetSite>> {
    let res = resolve_targets(
        state,
        ctx,
        &Target::Symbol(name.to_string()),
        &kind_opt,
        &None,
    )
    .await;
    let (resolved, errors) = match res {
        Ok(v) => v,
        Err(e) if is_missing_target_error(&e) => return Ok(None),
        Err(e) => return Err(e),
    };
    match check_resolved(Some(name), &resolved, &errors) {
        Ok(()) => Ok(resolved.first().map(TargetSite::from_target)),
        Err(e) if is_missing_target_error(&e) => Ok(None),
        Err(e) => Err(e),
    }
}

pub(crate) async fn try_resolve_site_lenient(
    state: &BackendState,
    ctx: &mut Ctx,
    name: &str,
    kind_hint: &str,
) -> NResult<Option<TargetSite>> {
    let attempts: Vec<Option<String>> = {
        let n = normalize_symbol_kind(kind_hint);
        if n.is_empty() {
            vec![None]
        } else {
            vec![Some(n), None]
        }
    };
    for kind_opt in attempts {
        if let Some(site) = try_resolve_one(state, ctx, name, kind_opt).await? {
            return Ok(Some(site));
        }
    }
    Ok(None)
}

/// One caller of a changed symbol in diff-based tools.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffCallerInfo {
    pub group: String,
    pub name: String,
    pub path: String,
    pub line: u64,
    pub col: u64,
}

/// A file level entry produced by `diff_context` / `changes_since`:
/// either a special line (unreadable/deleted file, untracked file with no
/// symbols, unmapped hunk) or a changed outline symbol with caller counts.
#[derive(Debug, Clone)]
pub enum DiffEntry {
    Special {
        path: String,
        line_text: String,
    },
    Symbol {
        path: String,
        start_line: u64,
        end_line: u64,
        name: String,
        kind: String,
        untracked: bool,
        production_callers: usize,
        test_callers: usize,
        callers_status: Option<String>,
        callers: Vec<DiffCallerInfo>,
    },
}

pub(crate) const DIFF_CALLERS_PER_SYMBOL_CAP: usize = 5;

/// Whether any diff entry is a hunk that mapped to no outline symbol.
pub(crate) fn has_unmapped_entries(entries: &[DiffEntry]) -> bool {
    entries.iter().any(|entry| match entry {
        DiffEntry::Special { line_text, .. } => line_text.contains("<unmapped> [NONE]"),
        DiffEntry::Symbol { .. } => false,
    })
}

pub(crate) type HunksByPath = std::collections::BTreeMap<String, Vec<ChangedHunk>>;

fn collect_tracked_diff_entries(
    path: &str,
    path_hunks: Option<&Vec<ChangedHunk>>,
    spans: &[OutlineSymbolSpan],
    out: &mut Vec<DiffEntry>,
    symbol_entries: &mut Vec<(OutlineSymbolSpan, bool)>,
) {
    let Some(path_hunks) = path_hunks else {
        return;
    };
    for s in map_changed_hunks_to_symbols(spans, path_hunks) {
        symbol_entries.push((s, false));
    }
    // report hunks that map to no symbol (e.g. import-only changes)
    for h in path_hunks {
        let any = spans
            .iter()
            .any(|s| s.start_line <= h.end_line && s.end_line >= h.start_line);
        if !any {
            out.push(DiffEntry::Special {
                path: path.to_string(),
                line_text: format!("{}:{}-{} <unmapped> [NONE]", path, h.start_line, h.end_line),
            });
        }
    }
}

fn push_diff_symbol_entries(
    path: &str,
    symbol_entries: Vec<(OutlineSymbolSpan, bool)>,
    out: &mut Vec<DiffEntry>,
) {
    for (span, is_new) in symbol_entries {
        out.push(DiffEntry::Symbol {
            path: path.to_string(),
            start_line: span.start_line,
            end_line: span.end_line,
            name: span.name,
            kind: span.kind,
            untracked: is_new,
            production_callers: 0,
            test_callers: 0,
            callers_status: None,
            callers: Vec::new(),
        });
    }
}

/// Assemble the entries for one path from already-extracted outline spans.
pub(crate) fn assemble_diff_entries(
    root: &Path,
    path: &str,
    hunks_by_path: &HunksByPath,
    untracked_set: &HashSet<String>,
    spans: Option<Vec<OutlineSymbolSpan>>,
) -> Vec<DiffEntry> {
    let abs = root.join(path);
    let source = match std::fs::read_to_string(&abs) {
        Ok(s) => s,
        Err(_) => {
            return vec![DiffEntry::Special {
                path: path.to_string(),
                line_text: format!("{} [deleted or unreadable]", path),
            }];
        }
    };
    let spans = spans.unwrap_or_default();
    let mut out: Vec<DiffEntry> = Vec::new();
    let mut symbol_entries: Vec<(OutlineSymbolSpan, bool)> = Vec::new();
    if untracked_set.contains(path) {
        let top: Vec<OutlineSymbolSpan> = spans
            .iter()
            .filter(|s| !s.name.contains("::"))
            .cloned()
            .collect();
        if top.is_empty() {
            out.push(DiffEntry::Special {
                path: path.to_string(),
                line_text: format!("{} lines={} [untracked]", path, source.lines().count()),
            });
        } else {
            symbol_entries = top.into_iter().map(|s| (s, true)).collect();
        }
    } else {
        collect_tracked_diff_entries(
            path,
            hunks_by_path.get(path),
            &spans,
            &mut out,
            &mut symbol_entries,
        );
    }
    push_diff_symbol_entries(path, symbol_entries, &mut out);
    out
}

async fn collect_depth1_callers(
    state: &BackendState,
    ctx: &mut Ctx,
    site: &TargetSite,
) -> NResult<Option<Vec<CallNodeInfo>>> {
    let Some(walk) = collect_call_walk(state, ctx, site, true, 1).await? else {
        return Ok(None);
    };
    let mut nodes: Vec<CallNodeInfo> = walk.nodes.into_iter().filter(|n| n.depth == 1).collect();
    nodes.sort_by_key(|n| match n.group.as_str() {
        "production" => 0,
        "tests" => 1,
        _ => 2,
    });
    Ok(Some(nodes))
}

async fn enrich_symbol_entry(
    state: &BackendState,
    ctx: &mut Ctx,
    entry: &mut DiffEntry,
) -> NResult<()> {
    let DiffEntry::Symbol {
        name,
        kind,
        production_callers,
        test_callers,
        callers_status,
        callers,
        ..
    } = entry
    else {
        return Ok(());
    };
    let site = try_resolve_site_lenient(state, ctx, name, kind).await?;
    let Some(site) = site else {
        *callers_status = Some("(symbol not resolved)".to_string());
        return Ok(());
    };
    let Some(nodes) = collect_depth1_callers(state, ctx, &site).await? else {
        *callers_status = Some("(no call hierarchy item)".to_string());
        return Ok(());
    };
    *production_callers = nodes.iter().filter(|n| n.group == "production").count();
    *test_callers = nodes.iter().filter(|n| n.group == "tests").count();
    *callers = nodes
        .iter()
        .map(|n| DiffCallerInfo {
            group: n.group.clone(),
            name: n.name.clone(),
            path: n.path.clone(),
            line: n.line,
            col: n.col,
        })
        .collect();
    Ok(())
}

pub(crate) async fn enrich_diff_callers(
    state: &BackendState,
    ctx: &mut Ctx,
    entries: &mut [DiffEntry],
) -> NResult<()> {
    for entry in entries.iter_mut() {
        enrich_symbol_entry(state, ctx, entry).await?;
    }
    Ok(())
}
