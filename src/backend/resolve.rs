use crate::backend::{snippet, timeout_error, BackendState, Ctx};
use crate::core::{
    canonical, classify_group_at_with_globs, classify_group_with_globs, compile_glob,
    fingerprint_locations, format_ambiguous, is_bench_path, normalize_symbol_kind, Candidate,
    NResult, NavError, Target, CODE_INVALID_TARGET, CODE_NOT_FOUND, GROUP_ORDER,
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

pub(crate) const QUALIFIED_NOT_FOUND_HINT: &str = "qualified names must match the definition's container (e.g. Type::member); check the qualifier or use symbol_search/a position target";

/// Last segment of a `Type::member` / `a::b::Type::member` qualifier, or
/// `None` for an unqualified symbol.
pub(crate) fn qualifier_last_segment(symbol: &str) -> Option<&str> {
    let (qualifier, _leaf) = symbol.rsplit_once("::")?;
    qualifier.rsplit("::").next()
}

fn container_last_segment(container: Option<&str>) -> Option<&str> {
    container.and_then(|c| c.rsplit("::").next())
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

/// Keep only targets whose `container_name` last segment matches the
/// qualifier's last segment. Only applies to qualified `Target::Symbol`s.
pub(crate) fn filter_qualified_targets(
    targets: Vec<RacliTarget>,
    symbol: &str,
) -> NResult<Vec<RacliTarget>> {
    let Some(expected) = qualifier_last_segment(symbol) else {
        return Ok(targets);
    };
    let before = targets.len();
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
    if kept.is_empty() && before > 0 {
        return Err(qualified_not_found_error(symbol, expected, &rejected));
    }
    Ok(kept)
}

fn resolve_position_path(root: &Path, path: &str) -> PathBuf {
    let p = Path::new(path);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        root.join(p)
    }
}

/// Validate a 1-based line/character against source text using UTF-16 code
/// units for the character column. The end of a line (length + 1) is allowed.
pub(crate) fn validate_position_in_source(source: &str, line: u64, character: u64) -> NResult<()> {
    let lines: Vec<&str> = source
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect();
    let Some(text) = (line >= 1)
        .then(|| lines.get((line - 1) as usize))
        .flatten()
    else {
        return Err(position_range_error(format!(
            "line {} is beyond the file's {} line(s)",
            line,
            lines.len()
        )));
    };
    let line_len = text.encode_utf16().count();
    if character > line_len as u64 + 1 {
        return Err(position_range_error(format!(
            "character {} is beyond line {}'s length of {} UTF-16 code units (max {})",
            character,
            line,
            line_len,
            line_len + 1
        )));
    }
    Ok(())
}

fn position_range_error(detail: String) -> NavError {
    NavError::new(
        CODE_INVALID_TARGET,
        format!("position is out of range: {}", detail),
        INVALID_POSITION_HINT,
    )
}

fn validate_position_file(root: &Path, path: &str, line: u64, character: u64) -> NResult<()> {
    let resolved = resolve_position_path(root, path);
    let Ok(source) = std::fs::read_to_string(&resolved) else {
        return Ok(());
    };
    validate_position_in_source(&source, line, character)
}

pub(crate) const INVALID_POSITION_HINT: &str =
    "provide a 1-based line/character inside the target file, or use a symbol target";

pub(crate) fn is_invalid_position_error(msg: &str) -> bool {
    let lower = msg.to_lowercase();
    lower.contains("invalid offset")
        || lower.contains("invalid position")
        || lower.contains("line index length")
}

fn quoted_error_message(raw: &str) -> Option<String> {
    let idx = raw.find("message:")?;
    let rest = raw[idx + "message:".len()..].trim_start();
    let rest = rest.strip_prefix('\\').unwrap_or(rest);
    let rest = rest.strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = rest.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' && chars.peek() == Some(&'"') {
            chars.next();
            out.push('"');
            continue;
        }
        if c == '"' {
            return Some(out);
        }
        out.push(c);
    }
    Some(out)
}

fn scrub_position_detail(raw: &str) -> String {
    raw.replace("jsonrpsee error:", "")
        .replace("jsonrpsee", "")
        .replace("ErrorObject", "")
        .replace("errorobject", "")
        .trim()
        .to_string()
}

fn clean_position_detail(raw: &str) -> String {
    if let Some(msg) = quoted_error_message(raw) {
        return snippet(&scrub_position_detail(&msg), 200);
    }
    let lower = raw.to_lowercase();
    let needles = ["invalid offset", "invalid position", "line index length"];
    let start = needles
        .iter()
        .filter_map(|n| lower.find(n))
        .min()
        .unwrap_or(0);
    let tail = &raw[start..];
    let tail = tail.split("\", data:").next().unwrap_or(tail);
    snippet(&scrub_position_detail(tail), 200)
}

pub(crate) fn invalid_position_error(raw: &str) -> NavError {
    NavError::new(
        CODE_INVALID_TARGET,
        format!("position is out of range: {}", clean_position_detail(raw)),
        INVALID_POSITION_HINT,
    )
}

pub(crate) fn map_symbol_resolution_error(e: String) -> NavError {
    if e.contains("timed out") || e.contains("deadline") || e.contains("Deadline") {
        timeout_error()
    } else if is_invalid_position_error(&e) {
        invalid_position_error(&e)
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
    if let Target::Position {
        path,
        line,
        character,
    } = target
    {
        validate_position_file(&state.root, path, *line, *character)?;
    }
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
    let filtered = match target {
        Target::Symbol(sym) => filter_qualified_targets(resolved.targets, sym)?,
        Target::Position { .. } => resolved.targets,
    };
    Ok((filtered, resolved.errors))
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

const KIND_GLOB_NOT_FOUND_HINT: &str = "kind/glob filter the resolved symbol definition, not the returned result sites; omit or adjust them (the symbol exists with a different kind/glob)";
const POSITION_NOT_FOUND_HINT: &str =
    "place the position on a symbol identifier (1-based line/character), or use a symbol target";

fn not_found_error(symbol: Option<&str>, errors: &[String]) -> NavError {
    let message = empty_resolved_detail(symbol, errors);
    let Some(sym) = symbol else {
        return NavError::new(CODE_NOT_FOUND, message, POSITION_NOT_FOUND_HINT);
    };
    if errors
        .iter()
        .any(|e| e.contains("passes --kind and --glob"))
    {
        return NavError::new(CODE_NOT_FOUND, message, KIND_GLOB_NOT_FOUND_HINT);
    }
    if sym.contains("::") {
        return NavError::new(CODE_NOT_FOUND, message, QUALIFIED_NOT_FOUND_HINT);
    }
    NavError::not_found(message)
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
        return Err(not_found_error(symbol, errors));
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
    use super::{
        check_resolved, display_name_of, filter_qualified_targets, map_symbol_resolution_error,
        validate_position_in_source,
    };
    use crate::core::{CODE_AMBIGUOUS, CODE_BACKEND_FAILED, CODE_INVALID_TARGET, CODE_NOT_FOUND};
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

    fn mk_container_target(
        name: &str,
        kind: &str,
        container: Option<&str>,
        uri: &str,
        line: u32,
    ) -> RacliTarget {
        let mut t = mk_target(name, kind, uri, line);
        if let Some(sym) = &mut t.symbol {
            sym.container_name = container.map(str::to_string);
        }
        t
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

    #[test]
    fn not_found_hints_for_kind_glob_and_position() {
        let filtered = check_resolved(
            Some("Widget"),
            &[],
            &["no symbol named Widget passes --kind and --glob filters".into()],
        )
        .unwrap_err();
        assert_eq!(filtered.code, CODE_NOT_FOUND);
        assert!(filtered.hint.contains("not the returned result sites"));
        assert!(filtered.hint.contains("omit or adjust them"));
        assert!(filtered.message.contains("passes --kind and --glob"));

        let position =
            check_resolved(None, &[], &["no symbol found at position".into()]).unwrap_err();
        assert_eq!(position.code, CODE_NOT_FOUND);
        assert!(position
            .hint
            .contains("place the position on a symbol identifier"));
        assert!(position.hint.contains("use a symbol target"));

        let qualified = check_resolved(
            Some("Widget::missing"),
            &[],
            &["no symbol named Widget::missing".into()],
        )
        .unwrap_err();
        assert_eq!(qualified.code, CODE_NOT_FOUND);
        assert!(qualified.hint.contains("definition's container"));
        assert!(qualified.hint.contains("Type::member"));
    }

    #[test]
    fn qualified_targets_require_matching_container() {
        // (a) Widget::new selects only Widget::new among same-named constructors.
        let targets = vec![
            mk_container_target("new", "CONSTRUCTOR", Some("Gadget"), "file:///x/a.rs", 1),
            mk_container_target("new", "CONSTRUCTOR", Some("Widget"), "file:///x/b.rs", 2),
        ];
        let kept = filter_qualified_targets(targets, "Widget::new").unwrap();
        assert_eq!(kept.len(), 1);
        assert_eq!(
            display_name_of(kept[0].symbol.as_ref().unwrap()),
            "Widget::new"
        );

        // (b) Widget::total rejects Gadget::total and reports the candidate.
        let targets = vec![mk_container_target(
            "total",
            "STRUCT",
            Some("Gadget"),
            "file:///x/v.rs",
            9,
        )];
        let err = filter_qualified_targets(targets, "Widget::total")
            .err()
            .expect("expected qualified container error");
        assert_eq!(err.code, CODE_NOT_FOUND);
        assert!(err.message.contains("Widget::total"), "{}", err.message);
        assert!(
            err.message.contains("Gadget::total [STRUCT]"),
            "{}",
            err.message
        );
        assert!(err.hint.contains("container"), "{}", err.hint);
        assert!(err.hint.contains("Type::member"), "{}", err.hint);

        // (c) Container-less free function is rejected for a qualified target.
        let targets = vec![mk_container_target(
            "measure_of",
            "FUNCTION",
            None,
            "file:///x/f.rs",
            3,
        )];
        let err = filter_qualified_targets(targets, "Widget::measure_of")
            .err()
            .expect("expected qualified container error");
        assert_eq!(err.code, CODE_NOT_FOUND);
        assert!(
            err.message.contains("measure_of [FUNCTION]"),
            "{}",
            err.message
        );

        // (d) A full path uses the last qualifier segment.
        let targets = vec![
            mk_container_target("new", "CONSTRUCTOR", Some("Other"), "file:///x/a.rs", 1),
            mk_container_target("new", "CONSTRUCTOR", Some("Widget"), "file:///x/b.rs", 2),
        ];
        let kept = filter_qualified_targets(targets, "a::b::Widget::new").unwrap();
        assert_eq!(kept.len(), 1);
        assert_eq!(
            display_name_of(kept[0].symbol.as_ref().unwrap()),
            "Widget::new"
        );

        // (e) Unqualified names are unchanged.
        let targets = vec![
            mk_container_target("new", "CONSTRUCTOR", Some("Gadget"), "file:///x/a.rs", 1),
            mk_container_target("new", "CONSTRUCTOR", Some("Widget"), "file:///x/b.rs", 2),
        ];
        let kept = filter_qualified_targets(targets, "new").unwrap();
        assert_eq!(kept.len(), 2);
    }

    #[test]
    fn position_validation_checks_line_and_utf16_character() {
        let src = "fn main() {}\nlet x = 1;";
        assert!(validate_position_in_source(src, 1, 1).is_ok());
        assert!(validate_position_in_source(src, 1, 13).is_ok());
        let line_err = validate_position_in_source(src, 3, 1).unwrap_err();
        assert_eq!(line_err.code, CODE_INVALID_TARGET);
        assert!(line_err.message.starts_with("position is out of range:"));
        assert!(line_err.hint.contains("1-based line/character"));
        let char_err = validate_position_in_source(src, 1, 14).unwrap_err();
        assert_eq!(char_err.code, CODE_INVALID_TARGET);
        assert!(char_err.message.starts_with("position is out of range:"));
        // Emoji is 2 UTF-16 code units: "a😀b" has length 4, so character 5 is allowed.
        assert!(validate_position_in_source("a😀b", 1, 5).is_ok());
        let emoji_err = validate_position_in_source("a😀b", 1, 6).unwrap_err();
        assert_eq!(emoji_err.code, CODE_INVALID_TARGET);
        assert!(emoji_err.message.contains("4 UTF-16"));
    }

    #[test]
    fn position_validation_handles_empty_file() {
        assert!(validate_position_in_source("", 1, 1).is_ok());
        assert_eq!(
            validate_position_in_source("", 1, 2).unwrap_err().code,
            CODE_INVALID_TARGET
        );
        assert_eq!(
            validate_position_in_source("", 2, 1).unwrap_err().code,
            CODE_INVALID_TARGET
        );
    }

    #[test]
    fn symbol_resolution_error_maps_invalid_position_to_invalid_target() {
        let raw = r#"jsonrpsee error: ErrorObject { code: InternalError, message: "Invalid offset LineCol { line: 999998, col: 0 } (line index length: 303606)", data: None }"#.to_string();
        let err = map_symbol_resolution_error(raw);
        assert_eq!(err.code, CODE_INVALID_TARGET);
        assert!(err.message.starts_with("position is out of range: "));
        assert!(err.message.contains("Invalid offset"));
        assert!(!err.message.to_lowercase().contains("jsonrpsee"));
        assert!(!err.message.to_lowercase().contains("errorobject"));
        assert!(err.hint.contains("symbol target"));
    }

    #[test]
    fn symbol_resolution_error_bounds_generic_failure() {
        let raw = format!("racli backend exploded: {}", "x".repeat(900));
        let err = map_symbol_resolution_error(raw);
        assert_eq!(err.code, CODE_BACKEND_FAILED);
        assert!(err.message.starts_with("racli symbol resolution failed: "));
        assert_eq!(
            err.message.chars().count(),
            "racli symbol resolution failed: ".len() + 400
        );
    }
}
