use crate::backend::{
    container_last_segment, is_use_declaration_in_lines, raw_of_rendered, source_lines_at_uri,
    BackendState, Ctx, ToolOutcome,
};
use crate::core::{
    compile_glob, effective_symbol_kind, fingerprint_locations, get_bool_arg, get_cursor_arg,
    parse_kind_filter, query_hash, req_string_arg, shape_page, KindFilter, NResult, NavError,
    OversizePolicy, ShapeRequest,
};
use globset::GlobMatcher;
use racli::client::Client;
use racli::proto::racli::lsp_workspace_symbol_response::Payload;
use racli::proto::racli::{
    LspRange, LspSymbolInformation, LspWorkspaceSymbol, LspWorkspaceSymbolResponse,
};
use racli::rust_analyzer::{SymbolSearchKind, SymbolSearchOptions, SymbolSearchScope};
use racli::text_position::{display_path, position_text};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, PartialEq)]
struct SearchSymbol {
    name: String,
    kind: String,
    container_name: Option<String>,
    uri: String,
    range: Option<LspRange>,
    is_reexport: bool,
}

fn parse_symbol_scope(args: &Value) -> NResult<(String, SymbolSearchScope)> {
    let scope_str = match args.get("scope") {
        None | Some(Value::Null) => "workspace".to_string(),
        Some(Value::String(s)) => s.clone(),
        Some(_) => {
            return Err(NavError::invalid_args(
                "scope must be a string: workspace or workspace-and-dependencies",
            ))
        }
    };
    let scope = match scope_str.as_str() {
        "workspace" => SymbolSearchScope::Workspace,
        "workspace-and-dependencies" => SymbolSearchScope::WorkspaceAndDependencies,
        other => {
            let mut e = NavError::invalid_args(format!("unknown scope '{other}'"));
            e.hint = "scope must be \"workspace\" (default) or \"workspace-and-dependencies\""
                .to_string();
            return Err(e);
        }
    };
    Ok((scope_str, scope))
}

fn parse_search_kind_arg(args: &Value) -> NResult<(Option<String>, Option<KindFilter>)> {
    let raw = match args.get("kind") {
        None | Some(Value::Null) => return Ok((None, None)),
        Some(Value::String(s)) => s.clone(),
        Some(_) => {
            return Err(NavError::invalid_args(
                "kind must be a comma-separated string",
            ))
        }
    };
    let filter = parse_kind_filter(Some(&raw))?;
    let trimmed = raw.trim();
    let raw_opt = if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    };
    Ok((raw_opt, filter))
}

fn parse_search_glob(args: &Value) -> NResult<(Option<String>, Option<GlobMatcher>)> {
    let pattern = match args.get("glob") {
        None | Some(Value::Null) => return Ok((None, None)),
        Some(Value::String(s)) if !s.trim().is_empty() => s.clone(),
        Some(_) => return Err(NavError::invalid_args("glob must be a non-empty string")),
    };
    let matcher = compile_glob(&pattern, false)
        .map_err(|e| NavError::invalid_args(format!("invalid glob '{pattern}': {e}")))?;
    Ok((Some(pattern), Some(matcher)))
}

fn symbol_from_flat(item: &LspSymbolInformation) -> SearchSymbol {
    SearchSymbol {
        name: item.name.clone(),
        kind: item.kind.clone(),
        container_name: item.container_name.clone(),
        uri: item.uri.clone(),
        range: item.range,
        is_reexport: false,
    }
}

fn symbol_from_nested(item: &LspWorkspaceSymbol) -> SearchSymbol {
    SearchSymbol {
        name: item.name.clone(),
        kind: item.kind.clone(),
        container_name: item.container_name.clone(),
        uri: item.uri.clone(),
        range: item.range,
        is_reexport: false,
    }
}

fn extract_search_symbols(ws: Option<&LspWorkspaceSymbolResponse>) -> Vec<SearchSymbol> {
    let Some(payload) = ws.and_then(|ws| ws.payload.as_ref()) else {
        return Vec::new();
    };
    match payload {
        Payload::Flat(list) => list.items.iter().map(symbol_from_flat).collect(),
        Payload::Nested(list) => list.items.iter().map(symbol_from_nested).collect(),
    }
}

fn split_qualified_query(query: &str) -> (Option<&str>, &str) {
    match query.rsplit_once("::") {
        Some((qualifier, leaf)) => (qualifier.rsplit("::").next(), leaf),
        None => (None, query),
    }
}

fn search_symbol_key(symbol: &SearchSymbol) -> (String, String, String, u32, u32) {
    let (sl, sc) = symbol
        .range
        .as_ref()
        .and_then(|r| r.start.as_ref())
        .map(|p| (p.line, p.character))
        .unwrap_or((0, 0));
    (
        symbol.name.clone(),
        symbol.kind.clone(),
        symbol.uri.clone(),
        sl,
        sc,
    )
}

fn merge_search_symbols(
    workspace: Vec<SearchSymbol>,
    dependencies: Vec<SearchSymbol>,
) -> Vec<SearchSymbol> {
    let mut seen: HashSet<(String, String, String, u32, u32)> = HashSet::new();
    let mut out: Vec<SearchSymbol> = Vec::with_capacity(workspace.len() + dependencies.len());
    for symbol in workspace.into_iter().chain(dependencies) {
        if seen.insert(search_symbol_key(&symbol)) {
            out.push(symbol);
        }
    }
    out
}

fn normalize_search_symbols(symbols: &mut [SearchSymbol]) {
    let mut cache: HashMap<String, Option<Vec<String>>> = HashMap::new();
    for symbol in symbols.iter_mut() {
        let line0 = symbol
            .range
            .as_ref()
            .and_then(|r| r.start.as_ref())
            .map(|p| p.line);
        let lines = cache
            .entry(symbol.uri.clone())
            .or_insert_with(|| source_lines_at_uri(&symbol.uri));
        let source_line = line0.and_then(|line| {
            lines
                .as_ref()
                .and_then(|ls| ls.get(line as usize))
                .map(String::as_str)
        });
        symbol.kind = effective_symbol_kind(&symbol.kind, source_line);
        symbol.is_reexport = match (line0, lines.as_deref()) {
            (Some(line), Some(ls)) => is_use_declaration_in_lines(ls, line),
            _ => false,
        };
    }
}

fn rank_search_symbol(name: &str, query: &str) -> u8 {
    if name == query {
        0
    } else {
        let name_lower = name.to_lowercase();
        let query_lower = query.to_lowercase();
        if name_lower == query_lower {
            1
        } else if name_lower.starts_with(&query_lower) {
            2
        } else {
            3
        }
    }
}

fn search_glob_path(symbol: &SearchSymbol) -> String {
    display_path(&symbol.uri).replace('\\', "/")
}

fn keep_search_symbol(
    symbol: &SearchSymbol,
    expected_container: Option<&str>,
    leaf: &str,
    kind_filter: Option<&KindFilter>,
    glob: Option<&GlobMatcher>,
) -> bool {
    if symbol.is_reexport {
        return false;
    }
    if let Some(expected) = expected_container {
        if container_last_segment(symbol.container_name.as_deref()) != Some(expected) {
            return false;
        }
        if symbol.name != leaf {
            return false;
        }
    }
    if let Some(glob) = glob {
        if !glob.is_match(search_glob_path(symbol)) {
            return false;
        }
    }
    if let Some(filter) = kind_filter {
        if !filter.matches(&symbol.kind, symbol.container_name.as_deref()) {
            return false;
        }
    }
    true
}

fn process_search_symbols(
    symbols: Vec<SearchSymbol>,
    query: &str,
    kind_filter: Option<&KindFilter>,
    glob: Option<&GlobMatcher>,
) -> Vec<SearchSymbol> {
    let (expected_container, leaf) = split_qualified_query(query);
    let expected_container = expected_container.map(|q| {
        let seg = q.rsplit("::").next().unwrap_or(q);
        seg.split('<').next().unwrap_or(seg).trim()
    });
    let mut seen: HashSet<(String, String, String, u32, u32)> = HashSet::new();
    let mut out: Vec<SearchSymbol> = Vec::new();
    for symbol in symbols {
        if !keep_search_symbol(&symbol, expected_container, leaf, kind_filter, glob) {
            continue;
        }
        if !seen.insert(search_symbol_key(&symbol)) {
            continue;
        }
        out.push(symbol);
    }
    out.sort_by_key(|symbol| rank_search_symbol(&symbol.name, leaf));
    out
}

fn search_tuples(symbols: &[SearchSymbol]) -> Vec<(String, u64, u64)> {
    symbols
        .iter()
        .map(|symbol| {
            let (sl, sc) = symbol
                .range
                .as_ref()
                .and_then(|r| r.start.as_ref())
                .map(|p| (p.line, p.character))
                .unwrap_or((0, 0));
            (display_path(&symbol.uri), sl as u64 + 1, sc as u64 + 1)
        })
        .collect()
}

async fn query_search_symbols(
    state: &BackendState,
    ctx: &mut Ctx,
    leaf: &str,
    scope: SymbolSearchScope,
) -> NResult<Vec<SearchSymbol>> {
    let options = SymbolSearchOptions {
        kind: Some(SymbolSearchKind::AllSymbols),
        scope: Some(scope),
    };
    let leaf = leaf.to_string();
    let reply = state
        .run_rpc(ctx, move |c: Client| {
            let q = leaf.clone();
            async move { c.search_with_options(q, options).await }
        })
        .await?;
    Ok(extract_search_symbols(
        reply.value.workspace_symbol_response.as_ref(),
    ))
}

async fn fetch_search_symbols(
    state: &BackendState,
    ctx: &mut Ctx,
    query: &str,
    scope_str: &str,
) -> NResult<Vec<SearchSymbol>> {
    let (_, leaf) = split_qualified_query(query);
    let workspace = query_search_symbols(state, ctx, leaf, SymbolSearchScope::Workspace).await?;
    if scope_str != "workspace-and-dependencies" {
        return Ok(workspace);
    }
    let dependencies = query_search_symbols(
        state,
        ctx,
        leaf,
        SymbolSearchScope::WorkspaceAndDependencies,
    )
    .await?;
    Ok(merge_search_symbols(workspace, dependencies))
}

pub(crate) async fn tool_search(
    state: &BackendState,
    ctx: &mut Ctx,
    args: &Value,
) -> NResult<ToolOutcome> {
    let query = req_string_arg(args, "query")?;
    let (kind_raw, kind_filter) = parse_search_kind_arg(args)?;
    let (glob_raw, glob) = parse_search_glob(args)?;
    let max = state.parse_max_chars(args)?;
    let cursor = get_cursor_arg(args)?;
    let (scope_str, _scope) = parse_symbol_scope(args)?;
    let mut symbols = fetch_search_symbols(state, ctx, &query, &scope_str).await?;
    normalize_search_symbols(&mut symbols);
    let symbols = process_search_symbols(symbols, &query, kind_filter.as_ref(), glob.as_ref());
    let items: Vec<String> = symbols.iter().map(render_search_symbol).collect();
    let tuples = search_tuples(&symbols);
    let raw = raw_of_rendered(&items);
    let normalized = json!({
        "query": query,
        "scope": scope_str,
        "kind": kind_raw,
        "glob": glob_raw,
    });
    let qh = query_hash("symbol_search", &normalized);
    let fp = fingerprint_locations(&tuples);
    let page = shape_page(ShapeRequest {
        items: &items,
        item_groups: None,
        group_summary: None,
        header_lines: &[],
        footer_lines: &[],
        max_chars: max,
        cursor_raw: cursor.as_deref(),
        qhash: &qh,
        fingerprint: &fp,
        oversize: OversizePolicy::TruncateItem,
    })?;
    Ok(ToolOutcome::fresh(page.text, page.truncated, raw))
}

fn render_search_symbol(symbol: &SearchSymbol) -> String {
    render_search_item(
        &symbol.name,
        &symbol.kind,
        &symbol.uri,
        symbol.range.as_ref(),
    )
}

pub(crate) async fn tool_text_search(state: &BackendState, args: &Value) -> NResult<ToolOutcome> {
    let query = req_string_arg(args, "query")?;
    let fixed_string = get_bool_arg(args, "fixed_string", false)?;
    let case_raw = match args.get("case") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.as_str()),
        Some(_) => {
            return Err(NavError::invalid_args(
                "case must be smart, sensitive or insensitive",
            ))
        }
    };
    let case = crate::text_search::CaseMode::parse(case_raw)?;
    let glob = match args.get("glob") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s.clone()),
        Some(_) => return Err(NavError::invalid_args("glob must be a non-empty string")),
    };
    let max_chars = state.parse_max_chars(args)?;
    let cursor = get_cursor_arg(args)?;
    let root = state.root.clone();
    let opts = crate::text_search::TextSearchOptions {
        query,
        fixed_string,
        case,
        glob,
        max_chars,
        cursor,
        test_globs: state.test_globs.clone(),
    };
    let result =
        tokio::task::spawn_blocking(move || crate::text_search::run_text_search(&root, &opts))
            .await
            .map_err(|e| NavError::backend_failed(format!("text_search task failed: {e}")))??;
    Ok(ToolOutcome::fresh(
        result.text,
        result.truncated,
        result.raw_chars,
    ))
}

pub(crate) fn render_search_item(
    name: &str,
    kind: &str,
    uri: &str,
    range: Option<&racli::proto::racli::LspRange>,
) -> String {
    match range.and_then(|r| r.start.as_ref()) {
        Some(start) => format!(
            "{} [{}] {}",
            name,
            kind,
            position_text(uri, start.line, start.character)
        ),
        None => format!("{} [{}] {}", name, kind, display_path(uri)),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        extract_search_symbols, merge_search_symbols, normalize_search_symbols, parse_search_glob,
        parse_search_kind_arg, process_search_symbols, rank_search_symbol, SearchSymbol,
    };
    use crate::core::{compile_glob, parse_kind_filter, CODE_INVALID_ARGS};
    use racli::proto::racli::lsp_workspace_symbol_response::Payload;
    use racli::proto::racli::{
        LspPosition, LspRange, LspSymbolInformation, LspSymbolInformationList, LspWorkspaceSymbol,
        LspWorkspaceSymbolList, LspWorkspaceSymbolResponse,
    };
    use serde_json::json;

    fn range(line: u32) -> Option<LspRange> {
        Some(LspRange {
            start: Some(LspPosition { line, character: 0 }),
            end: Some(LspPosition { line, character: 1 }),
        })
    }

    fn flat(name: &str, kind: &str, container: Option<&str>, line: u32) -> LspSymbolInformation {
        LspSymbolInformation {
            name: name.to_string(),
            kind: kind.to_string(),
            uri: "file:///workspace/src/lib.rs".to_string(),
            range: range(line),
            container_name: container.map(str::to_string),
        }
    }

    fn nested(name: &str, kind: &str, container: Option<&str>, line: u32) -> LspWorkspaceSymbol {
        LspWorkspaceSymbol {
            name: name.to_string(),
            kind: kind.to_string(),
            uri: "file:///workspace/src/lib.rs".to_string(),
            range: range(line),
            container_name: container.map(str::to_string),
        }
    }

    fn flat_response(items: Vec<LspSymbolInformation>) -> LspWorkspaceSymbolResponse {
        LspWorkspaceSymbolResponse {
            payload: Some(Payload::Flat(LspSymbolInformationList { items })),
        }
    }

    fn nested_response(items: Vec<LspWorkspaceSymbol>) -> LspWorkspaceSymbolResponse {
        LspWorkspaceSymbolResponse {
            payload: Some(Payload::Nested(LspWorkspaceSymbolList { items })),
        }
    }

    #[test]
    fn exact_name_matches_rank_first_and_preserve_ra_order_within_tier() {
        let items = vec![
            nested("unrelated", "FUNCTION", None, 0),
            nested("MarkExtra", "FUNCTION", None, 1),
            nested("mark", "FUNCTION", None, 2),
            nested("Mark", "STRUCT", None, 3),
            nested("mark_extra", "FUNCTION", None, 4),
        ];
        let symbols = extract_search_symbols(Some(&nested_response(items)));
        let ordered = process_search_symbols(symbols, "mark", None, None);
        let names: Vec<&str> = ordered.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["mark", "Mark", "MarkExtra", "mark_extra", "unrelated"]
        );
        assert_eq!(rank_search_symbol("mark", "mark"), 0);
        assert_eq!(rank_search_symbol("Mark", "mark"), 1);
        assert_eq!(rank_search_symbol("MarkExtra", "mark"), 2);
        assert_eq!(rank_search_symbol("unrelated", "mark"), 3);
    }

    #[test]
    fn qualified_query_filters_container_and_exact_leaf_with_generics() {
        let flat_items = vec![
            flat("value", "METHOD", Some("Beta"), 0),
            flat("value", "METHOD", Some("Alpha"), 1),
            flat("value", "METHOD", Some("ComponentRegistration<T>"), 2),
            flat("value", "FUNCTION", None, 3),
            flat("value_extra", "METHOD", Some("Alpha"), 4),
        ];
        let symbols = extract_search_symbols(Some(&flat_response(flat_items)));
        let ordered = process_search_symbols(symbols, "Alpha::value", None, None);
        let containers: Vec<Option<&str>> = ordered
            .iter()
            .map(|s| s.container_name.as_deref())
            .collect();
        assert_eq!(containers, vec![Some("Alpha")]);

        let symbols = extract_search_symbols(Some(&flat_response(vec![flat(
            "value",
            "METHOD",
            Some("ComponentRegistration<T>"),
            5,
        )])));
        let ordered = process_search_symbols(symbols, "ComponentRegistration::value", None, None);
        assert_eq!(ordered.len(), 1);

        let symbols = extract_search_symbols(Some(&nested_response(vec![nested(
            "value",
            "METHOD",
            Some("Beta"),
            6,
        )])));
        assert!(process_search_symbols(symbols, "Gamma::value", None, None).is_empty());
    }

    #[test]
    fn unqualified_query_does_not_filter_by_container() {
        let items = vec![
            flat("value", "METHOD", Some("Alpha"), 0),
            flat("value", "FUNCTION", None, 1),
            flat("value", "METHOD", Some("Beta"), 2),
        ];
        let symbols = extract_search_symbols(Some(&flat_response(items)));
        let ordered = process_search_symbols(symbols, "value", None, None);
        assert_eq!(ordered.len(), 3);
    }

    #[test]
    fn kind_filter_keeps_matching_kinds_and_aliases() {
        let items = vec![
            flat("value", "METHOD", Some("Alpha"), 0),
            flat("value", "FUNCTION", None, 1),
            flat("value", "FUNCTION", Some("Alpha"), 2),
            flat("T", "TYPE_PARAMETER", None, 3),
            flat("Alias", "TYPE_ALIAS", None, 4),
        ];
        let symbols = extract_search_symbols(Some(&flat_response(items)));
        let methods = parse_kind_filter(Some("method")).unwrap();
        let kept = process_search_symbols(symbols.clone(), "value", methods.as_ref(), None);
        assert_eq!(kept.len(), 2);
        assert_eq!(kept[0].kind, "METHOD");

        let functions = parse_kind_filter(Some("function")).unwrap();
        let fn_kept = process_search_symbols(symbols.clone(), "value", functions.as_ref(), None);
        assert_eq!(fn_kept.len(), 2);

        let types = parse_kind_filter(Some("type")).unwrap();
        let type_kept = process_search_symbols(symbols.clone(), "value", types.as_ref(), None);
        assert_eq!(type_kept.len(), 2);

        let type_params = parse_kind_filter(Some("type_parameter")).unwrap();
        let tp_kept = process_search_symbols(symbols.clone(), "value", type_params.as_ref(), None);
        assert_eq!(tp_kept.len(), 2);
        assert!(tp_kept.iter().any(|s| s.kind == "TYPE_PARAMETER"));
        assert!(tp_kept.iter().any(|s| s.kind == "TYPE_ALIAS"));

        let traits = parse_kind_filter(Some("trait")).unwrap();
        assert!(traits.is_some());
    }

    #[test]
    fn kind_argument_validation_and_empty_handling() {
        assert_eq!(parse_search_kind_arg(&json!({})).unwrap(), (None, None));
        assert_eq!(
            parse_search_kind_arg(&json!({"kind": "   "})).unwrap(),
            (None, None)
        );
        assert_eq!(
            parse_search_kind_arg(&json!({"kind": null})).unwrap(),
            (None, None)
        );
        let (raw, filter) = parse_search_kind_arg(&json!({"kind": "function,method"})).unwrap();
        assert_eq!(raw.as_deref(), Some("function,method"));
        assert!(filter.is_some());

        let non_string = parse_search_kind_arg(&json!({"kind": 7})).unwrap_err();
        assert_eq!(non_string.code, CODE_INVALID_ARGS);
        let unknown = parse_search_kind_arg(&json!({"kind": "not_a_kind"})).unwrap_err();
        assert_eq!(unknown.code, CODE_INVALID_ARGS);
        assert!(unknown.message.contains("not_a_kind"));
        assert!(unknown.hint.contains("accepted kinds"));
    }

    #[test]
    fn scope_merge_keeps_workspace_results_first_and_dedupes() {
        let mk = |name: &str, line: u32| SearchSymbol {
            name: name.to_string(),
            kind: "FUNCTION".to_string(),
            container_name: None,
            uri: "file:///workspace/src/lib.rs".to_string(),
            range: LspRange {
                start: Some(LspPosition { line, character: 0 }),
                end: Some(LspPosition { line, character: 1 }),
            }
            .into(),
            is_reexport: false,
        };
        let workspace = vec![mk("ws_only", 0), mk("shared", 1)];
        let deps = vec![mk("shared", 1), mk("dep_only", 2)];
        let merged = merge_search_symbols(workspace, deps);
        let names: Vec<&str> = merged.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, vec!["ws_only", "shared", "dep_only"]);
    }

    #[test]
    fn glob_filter_matches_workspace_relative_display_path() {
        let items = vec![
            flat("value", "FUNCTION", None, 0),
            flat("other", "FUNCTION", None, 1),
        ];
        let symbols = extract_search_symbols(Some(&flat_response(items)));
        let matcher = compile_glob("/workspace/src/lib.rs", false).unwrap();
        let ordered = process_search_symbols(symbols, "value", None, Some(&matcher));
        assert_eq!(ordered.len(), 2);
        assert_eq!(ordered[0].name, "value");
    }

    #[test]
    fn reexport_rows_are_excluded_from_symbol_search() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lib.rs");
        std::fs::write(
            &path,
            "pub use foo::Bar;\npub use foo::{\n    Baz,\n};\npub struct Bar;\n",
        )
        .unwrap();
        let uri = url::Url::from_file_path(&path).unwrap().to_string();
        let items = vec![
            LspSymbolInformation {
                name: "Bar".into(),
                kind: "STRUCT".into(),
                uri: uri.clone(),
                range: range(0),
                container_name: None,
            },
            LspSymbolInformation {
                name: "Bar".into(),
                kind: "STRUCT".into(),
                uri: uri.clone(),
                range: range(3),
                container_name: None,
            },
        ];
        let mut symbols = extract_search_symbols(Some(&flat_response(items)));
        normalize_search_symbols(&mut symbols);
        let processed = process_search_symbols(symbols, "Bar", None, None);
        assert_eq!(processed.len(), 1);
        let line = processed[0]
            .range
            .as_ref()
            .unwrap()
            .start
            .as_ref()
            .unwrap()
            .line;
        assert_eq!(line, 3);
    }

    #[test]
    fn search_glob_argument_parses_and_rejects_invalid() {
        assert_eq!(parse_search_glob(&json!({})).unwrap().0, None);
        assert_eq!(parse_search_glob(&json!({"glob": null})).unwrap().0, None);
        let (raw, matcher) = parse_search_glob(&json!({"glob": "src/**/*.rs"})).unwrap();
        assert_eq!(raw.as_deref(), Some("src/**/*.rs"));
        assert!(matcher.unwrap().is_match("src/lib.rs"));
        assert_eq!(
            parse_search_glob(&json!({"glob": "  "})).unwrap_err().code,
            CODE_INVALID_ARGS
        );
        assert_eq!(
            parse_search_glob(&json!({"glob": "["})).unwrap_err().code,
            CODE_INVALID_ARGS
        );
        assert_eq!(
            parse_search_glob(&json!({"glob": 5})).unwrap_err().code,
            CODE_INVALID_ARGS
        );
    }
}
