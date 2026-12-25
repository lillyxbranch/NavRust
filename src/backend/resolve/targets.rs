//! Symbol-target resolution: re-export filtering, kind normalization/filtering,
//! qualified-container enforcement with leaf fallback, and position
//! canonicalization.

use super::position::{canonicalize_position_target, validate_position_file};
use super::{
    candidates_of, map_symbol_resolution_error, timeout_error, KIND_GLOB_NOT_FOUND_HINT,
    QUALIFIED_NOT_FOUND_HINT,
};
use crate::backend::{
    is_use_declaration_at_path, is_use_declaration_at_uri, target_source_line, BackendState, Ctx,
};
use crate::core::{
    compile_glob, effective_symbol_kind, parse_kind_filter, KindFilter, NResult, NavError, Target,
    CODE_NOT_FOUND,
};
use racli::racli_backend::RacliBackend;
use racli::symbol::{targets, SymbolArgs, Target as RacliTarget, TargetSpec};
use std::path::Path;

pub(crate) fn strip_generic_args(segment: &str) -> &str {
    segment.split('<').next().unwrap_or(segment).trim()
}

/// Last segment of a `Type::member` / `a::b::Type::member` qualifier, with
/// generic arguments removed (`ComponentRegistration<T>` -> `ComponentRegistration`).
pub(crate) fn qualifier_last_segment(symbol: &str) -> Option<&str> {
    let (qualifier, _leaf) = symbol.rsplit_once("::")?;
    let segment = qualifier.rsplit("::").next()?;
    Some(strip_generic_args(segment))
}

pub(crate) fn container_last_segment(container: Option<&str>) -> Option<&str> {
    container
        .and_then(|c| c.rsplit("::").next())
        .map(strip_generic_args)
}

pub(crate) fn symbol_leaf(symbol: &str) -> &str {
    strip_generic_args(symbol.rsplit("::").next().unwrap_or(symbol))
}

fn qualified_not_found_error(symbol: &str, expected: &str, rejected: &[RacliTarget]) -> NavError {
    let candidates = candidates_of(rejected, symbol);
    let mut message = format!(
        "no definition for '{}' matches container '{}': {} candidate(s) rejected",
        symbol,
        expected,
        candidates.len()
    );
    for c in candidates.iter().take(10) {
        message.push_str(&format!(
            "\n- {} [{}] {}:{}",
            c.name, c.kind, c.path, c.line
        ));
    }
    if candidates.len() > 10 {
        message.push_str(&format!("\n- ... and {} more", candidates.len() - 10));
    }
    NavError::new(CODE_NOT_FOUND, message, QUALIFIED_NOT_FOUND_HINT)
}

fn kind_filter_not_found_error(symbol: &str, rejected: &[RacliTarget]) -> NavError {
    let candidates = candidates_of(rejected, symbol);
    let mut message = format!(
        "no symbol named {} passes --kind and --glob; found:",
        symbol
    );
    for c in candidates.iter().take(10) {
        message.push_str(&format!(
            "\n  {} [{}] {}:{}",
            c.name, c.kind, c.path, c.line
        ));
    }
    if candidates.len() > 10 {
        message.push_str(&format!("\n  ... and {} more", candidates.len() - 10));
    }
    NavError::new(CODE_NOT_FOUND, message, KIND_GLOB_NOT_FOUND_HINT)
}

fn partition_qualified(
    targets: Vec<RacliTarget>,
    symbol: &str,
) -> (Vec<RacliTarget>, Vec<RacliTarget>) {
    let Some(expected) = qualifier_last_segment(symbol) else {
        return (targets, Vec::new());
    };
    let mut kept = Vec::new();
    let mut rejected = Vec::new();
    for target in targets {
        let matches = target
            .symbol
            .as_ref()
            .and_then(|m| container_last_segment(m.container_name.as_deref()))
            == Some(expected);
        if matches {
            kept.push(target);
        } else {
            rejected.push(target);
        }
    }
    (kept, rejected)
}

/// Keep only targets whose `container_name` last segment matches the
/// qualifier's last segment. Only applies to qualified `Target::Symbol`s.
#[cfg(test)]
pub(crate) fn filter_qualified_targets(
    targets: Vec<RacliTarget>,
    symbol: &str,
) -> NResult<Vec<RacliTarget>> {
    let expected = qualifier_last_segment(symbol);
    let (kept, rejected) = partition_qualified(targets, symbol);
    if kept.is_empty() && !rejected.is_empty() {
        return Err(qualified_not_found_error(
            symbol,
            expected.unwrap_or_default(),
            &rejected,
        ));
    }
    Ok(kept)
}

fn is_reexport_target(t: &RacliTarget) -> bool {
    if let Some(sym) = &t.symbol {
        if is_use_declaration_at_uri(&sym.uri, t.line) {
            return true;
        }
    }
    is_use_declaration_at_path(Path::new(&t.file_path), t.line)
}

fn filter_reexports(targets: Vec<RacliTarget>) -> Vec<RacliTarget> {
    targets
        .into_iter()
        .filter(|t| !is_reexport_target(t))
        .collect()
}

fn normalize_target_kinds(targets: &mut [RacliTarget]) {
    for target in targets.iter_mut() {
        let source_line = target_source_line(target);
        if let Some(sym) = &mut target.symbol {
            sym.kind = effective_symbol_kind(&sym.kind, source_line.as_deref());
        }
    }
}

fn apply_kind_filter(
    targets: Vec<RacliTarget>,
    filter: Option<&KindFilter>,
    symbol: &str,
) -> NResult<Vec<RacliTarget>> {
    let Some(filter) = filter else {
        return Ok(targets);
    };
    let mut kept = Vec::new();
    let mut rejected = Vec::new();
    for target in targets {
        let matches = target
            .symbol
            .as_ref()
            .is_none_or(|m| filter.matches(&m.kind, m.container_name.as_deref()));
        if matches {
            kept.push(target);
        } else {
            rejected.push(target);
        }
    }
    if kept.is_empty() && !rejected.is_empty() {
        return Err(kind_filter_not_found_error(symbol, &rejected));
    }
    Ok(kept)
}

fn build_symbol_args(glob: &Option<String>) -> NResult<SymbolArgs> {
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
    Ok(SymbolArgs { kind: None, glob })
}

async fn fetch_symbol_targets(
    state: &BackendState,
    ctx: &mut Ctx,
    name: &str,
    glob: &Option<String>,
) -> NResult<(Vec<RacliTarget>, Vec<String>)> {
    state.wait_ready(ctx).await?;
    let client = state.get_client().await?;
    let args = build_symbol_args(glob)?;
    let remaining = ctx.remaining();
    if remaining.is_zero() {
        return Err(timeout_error());
    }
    let backend_dyn: &dyn RacliBackend = &client;
    let resolved = tokio::time::timeout(
        remaining,
        targets(backend_dyn, &args, vec![TargetSpec::Name(name.to_string())]),
    )
    .await
    .map_err(|_| timeout_error())?
    .map_err(map_symbol_resolution_error)?;
    Ok((resolved.targets, resolved.errors))
}

fn merge_errors(mut first: Vec<String>, second: Vec<String>) -> Vec<String> {
    first.extend(second);
    first
}

async fn resolve_symbol_targets(
    state: &BackendState,
    ctx: &mut Ctx,
    symbol: &str,
    kind_filter: Option<&KindFilter>,
    glob: &Option<String>,
) -> NResult<(Vec<RacliTarget>, Vec<String>)> {
    let (raw, errors) = fetch_symbol_targets(state, ctx, symbol, glob).await?;
    let mut candidates = filter_reexports(raw);
    normalize_target_kinds(&mut candidates);
    let (kept, rejected) = partition_qualified(candidates, symbol);
    let qualified = qualifier_last_segment(symbol).is_some();
    if !kept.is_empty() || !qualified {
        let filtered = apply_kind_filter(kept, kind_filter, symbol)?;
        return Ok((filtered, errors));
    }
    let leaf = symbol_leaf(symbol);
    let (raw2, errors2) = fetch_symbol_targets(state, ctx, leaf, glob).await?;
    let mut candidates2 = filter_reexports(raw2);
    normalize_target_kinds(&mut candidates2);
    let (retry_kept, retry_rejected) = partition_qualified(candidates2, symbol);
    if !retry_kept.is_empty() {
        let filtered = apply_kind_filter(retry_kept, kind_filter, symbol)?;
        return Ok((filtered, merge_errors(errors, errors2)));
    }
    if !retry_rejected.is_empty() {
        let expected = qualifier_last_segment(symbol).unwrap_or_default();
        return Err(qualified_not_found_error(symbol, expected, &retry_rejected));
    }
    if !rejected.is_empty() {
        let expected = qualifier_last_segment(symbol).unwrap_or_default();
        return Err(qualified_not_found_error(symbol, expected, &rejected));
    }
    Ok((Vec::new(), merge_errors(errors, errors2)))
}

pub(crate) async fn resolve_targets(
    state: &BackendState,
    ctx: &mut Ctx,
    target: &Target,
    kind: &Option<String>,
    glob: &Option<String>,
) -> NResult<(Vec<RacliTarget>, Vec<String>)> {
    let kind_filter = parse_kind_filter(kind.as_deref())?;
    match target {
        Target::Position {
            path,
            line,
            character,
        } => {
            let resolved_path = validate_position_file(&state.root, path, *line, *character)?;
            let resolved =
                canonicalize_position_target(state, ctx, &resolved_path, *line, *character).await?;
            Ok((vec![resolved], Vec::new()))
        }
        Target::Symbol(sym) => {
            resolve_symbol_targets(state, ctx, sym, kind_filter.as_ref(), glob).await
        }
    }
}
