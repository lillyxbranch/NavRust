use crate::backend::{raw_of_rendered, BackendState, Ctx, ToolOutcome};
use crate::core::{
    fingerprint_locations, get_bool_arg, get_cursor_arg, normalize_symbol_kind, query_hash,
    req_string_arg, shape_page, NResult, NavError, OversizePolicy, ShapeRequest,
};
use racli::client::Client;
use racli::proto::racli::lsp_workspace_symbol_response::Payload;
use racli::proto::racli::{
    LspRange, LspSymbolInformation, LspWorkspaceSymbol, LspWorkspaceSymbolResponse,
};
use racli::rust_analyzer::{SymbolSearchKind, SymbolSearchOptions, SymbolSearchScope};
use racli::text_position::{display_path, position_text};
use serde_json::{json, Value};
use std::collections::HashSet;

const ACCEPTED_SEARCH_KINDS: &str = "function/fn, method, struct, enum, enum_member/variant, trait/interface, const/constant, static/variable, module/mod, type, type_parameter, field, class, namespace, object, constructor, property, macro";

const KNOWN_SEARCH_KINDS: &[&str] = &[
    "FILE",
    "MODULE",
    "NAMESPACE",
    "PACKAGE",
    "CLASS",
    "METHOD",
    "PROPERTY",
    "FIELD",
    "CONSTRUCTOR",
    "ENUM",
    "INTERFACE",
    "FUNCTION",
    "VARIABLE",
    "CONSTANT",
    "STRING",
    "NUMBER",
    "BOOLEAN",
    "ARRAY",
    "OBJECT",
    "KEY",
    "NULL",
    "ENUM_MEMBER",
    "STRUCT",
    "EVENT",
    "OPERATOR",
    "TYPE_PARAMETER",
    "TYPE_ALIAS",
    "MACRO",
];

#[derive(Debug, Clone, PartialEq)]
struct SearchSymbol {
    name: String,
    kind: String,
    container_name: Option<String>,
    uri: String,
    range: Option<LspRange>,
}

impl SearchSymbol {
    /// rust-analyzer reports associated functions in impls with kind
    /// `FUNCTION`; treat a container-qualified `FUNCTION` as a method so the
    /// `kind: "method"` result filter still works.
    fn is_impl_function(&self) -> bool {
        self.kind.eq_ignore_ascii_case("FUNCTION")
            && self
                .container_name
                .as_deref()
                .is_some_and(|c| !c.trim().is_empty())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SearchKindFilter {
    ra_kinds: Vec<String>,
}

impl SearchKindFilter {
    fn matches(&self, symbol: &SearchSymbol) -> bool {
        self.ra_kinds.iter().any(|k| {
            if k.eq_ignore_ascii_case("METHOD") && symbol.is_impl_function() {
                return true;
            }
            symbol.kind.eq_ignore_ascii_case(k)
        })
    }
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

fn search_kinds_for_token(token: &str) -> Option<Vec<String>> {
    let lower = token.trim().to_ascii_lowercase().replace(['-', ' '], "_");
    if lower == "type" {
        return Some(vec!["TYPE_ALIAS".to_string(), "TYPE_PARAMETER".to_string()]);
    }
    if lower == "type_parameter" || lower == "typeparameter" {
        return Some(vec!["TYPE_PARAMETER".to_string()]);
    }
    let normalized = normalize_symbol_kind(&lower);
    KNOWN_SEARCH_KINDS
        .contains(&normalized.as_str())
        .then(|| vec![normalized])
}

fn parse_search_kinds(args: &Value) -> NResult<(Option<String>, Option<SearchKindFilter>)> {
    let raw = match args.get("kind") {
        None | Some(Value::Null) => return Ok((None, None)),
        Some(Value::String(s)) => s.trim().to_string(),
        Some(_) => {
            return Err(NavError::invalid_args(
                "kind must be a comma-separated string",
            ))
        }
    };
    if raw.is_empty() {
        return Ok((None, None));
    }
    let mut ra_kinds: Vec<String> = Vec::new();
    for token in raw.split(',') {
        let token = token.trim();
        if token.is_empty() {
            continue;
        }
        let Some(mapped) = search_kinds_for_token(token) else {
            let mut err = NavError::invalid_args(format!("unknown kind '{token}'"));
            err.hint = format!("accepted kinds: {}", ACCEPTED_SEARCH_KINDS);
            return Err(err);
        };
        for kind in mapped {
            if !ra_kinds.contains(&kind) {
                ra_kinds.push(kind);
            }
        }
    }
    if ra_kinds.is_empty() {
        return Ok((None, None));
    }
    Ok((Some(raw), Some(SearchKindFilter { ra_kinds })))
}

fn symbol_from_flat(item: &LspSymbolInformation) -> SearchSymbol {
    SearchSymbol {
        name: item.name.clone(),
        kind: item.kind.clone(),
        container_name: item.container_name.clone(),
        uri: item.uri.clone(),
        range: item.range,
    }
}

fn symbol_from_nested(item: &LspWorkspaceSymbol) -> SearchSymbol {
    SearchSymbol {
        name: item.name.clone(),
        kind: item.kind.clone(),
        container_name: item.container_name.clone(),
        uri: item.uri.clone(),
        range: item.range,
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

fn container_last_segment(container: Option<&str>) -> Option<&str> {
    container.and_then(|c| c.rsplit("::").next())
}

fn matches_container(symbol: &SearchSymbol, expected: Option<&str>) -> bool {
    let Some(expected) = expected else {
        return true;
    };
    container_last_segment(symbol.container_name.as_deref()) == Some(expected)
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

fn process_search_symbols(
    symbols: Vec<SearchSymbol>,
    query: &str,
    kind_filter: Option<&SearchKindFilter>,
) -> Vec<SearchSymbol> {
    let (expected_container, leaf) = split_qualified_query(query);
    let mut seen: HashSet<(String, String, String, u32, u32)> = HashSet::new();
    let mut out: Vec<SearchSymbol> = Vec::new();
    for symbol in symbols {
        if !matches_container(&symbol, expected_container) {
            continue;
        }
        if let Some(filter) = kind_filter {
            if !filter.matches(&symbol) {
                continue;
            }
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

pub(crate) async fn tool_search(
    state: &BackendState,
    ctx: &mut Ctx,
    args: &Value,
) -> NResult<ToolOutcome> {
    let query = req_string_arg(args, "query")?;
    let (kind_raw, kind_filter) = parse_search_kinds(args)?;
    let max = state.parse_max_chars(args)?;
    let cursor = get_cursor_arg(args)?;
    let (scope_str, scope) = parse_symbol_scope(args)?;
    let options = SymbolSearchOptions {
        kind: Some(SymbolSearchKind::AllSymbols),
        scope: Some(scope),
    };
    let (_, leaf) = split_qualified_query(&query);
    let leaf_query = leaf.to_string();
    let reply = state
        .run_rpc(ctx, move |c: Client| {
            let q = leaf_query.clone();
            async move { c.search_with_options(q, options).await }
        })
        .await?;
    let symbols = extract_search_symbols(reply.value.workspace_symbol_response.as_ref());
    let symbols = process_search_symbols(symbols, &query, kind_filter.as_ref());
    let items: Vec<String> = symbols.iter().map(render_search_symbol).collect();
    let tuples = search_tuples(&symbols);
    let raw = raw_of_rendered(&items);
    let normalized = json!({"query": query, "scope": scope_str, "kind": kind_raw});
    let qh = query_hash("symbol_search", &normalized);
    let fp = fingerprint_locations(&tuples);
    let page = shape_page(ShapeRequest {
        items: &items,
        item_groups: None,
        group_summary: None,
        header_lines: &[],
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
        extract_search_symbols, parse_search_kinds, process_search_symbols, rank_search_symbol,
    };
    use crate::core::CODE_INVALID_ARGS;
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
        let ordered = process_search_symbols(symbols, "mark", None);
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
    fn qualified_query_filters_by_container_last_segment_in_flat_and_nested() {
        let flat_items = vec![
            flat("value", "METHOD", Some("Beta"), 0),
            flat("value", "METHOD", Some("Alpha"), 1),
            flat("value", "FUNCTION", None, 2),
            flat("value", "METHOD", Some("crate::Alpha"), 3),
        ];
        let symbols = extract_search_symbols(Some(&flat_response(flat_items)));
        let ordered = process_search_symbols(symbols, "Alpha::value", None);
        let containers: Vec<Option<&str>> = ordered
            .iter()
            .map(|s| s.container_name.as_deref())
            .collect();
        assert_eq!(containers, vec![Some("Alpha"), Some("crate::Alpha")]);

        let nested_items = vec![
            nested("value", "METHOD", Some("Beta"), 4),
            nested("value", "METHOD", Some("Alpha"), 5),
        ];
        let symbols = extract_search_symbols(Some(&nested_response(nested_items)));
        let ordered = process_search_symbols(symbols, "a::b::Alpha::value", None);
        assert_eq!(ordered.len(), 1);
        assert_eq!(ordered[0].container_name.as_deref(), Some("Alpha"));

        let symbols = extract_search_symbols(Some(&flat_response(vec![flat(
            "value",
            "METHOD",
            Some("Beta"),
            6,
        )])));
        assert!(process_search_symbols(symbols, "Gamma::value", None).is_empty());
    }

    #[test]
    fn unqualified_query_does_not_filter_by_container() {
        let items = vec![
            flat("value", "METHOD", Some("Alpha"), 0),
            flat("value", "FUNCTION", None, 1),
            flat("value", "METHOD", Some("Beta"), 2),
        ];
        let symbols = extract_search_symbols(Some(&flat_response(items)));
        let ordered = process_search_symbols(symbols, "value", None);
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
        let (_, methods) = parse_search_kinds(&json!({"kind": "method"})).unwrap();
        let kept = process_search_symbols(symbols.clone(), "value", methods.as_ref());
        assert_eq!(kept.len(), 2);
        assert_eq!(kept[0].kind, "METHOD");
        assert_eq!(kept[1].container_name.as_deref(), Some("Alpha"));

        let (_, functions) = parse_search_kinds(&json!({"kind": "function"})).unwrap();
        let fn_kept = process_search_symbols(symbols.clone(), "value", functions.as_ref());
        assert_eq!(fn_kept.len(), 2);

        let (_, types) = parse_search_kinds(&json!({"kind": "type"})).unwrap();
        let type_kept = process_search_symbols(symbols.clone(), "value", types.as_ref());
        assert_eq!(type_kept.len(), 2);

        let (_, type_params) = parse_search_kinds(&json!({"kind": "type_parameter"})).unwrap();
        let tp_kept = process_search_symbols(symbols.clone(), "value", type_params.as_ref());
        assert_eq!(tp_kept.len(), 1);
        assert_eq!(tp_kept[0].kind, "TYPE_PARAMETER");

        let (_, traits) = parse_search_kinds(&json!({"kind": "trait"})).unwrap();
        assert!(traits.is_some());
    }

    #[test]
    fn kind_argument_validation_and_empty_handling() {
        assert_eq!(parse_search_kinds(&json!({})).unwrap(), (None, None));
        assert_eq!(
            parse_search_kinds(&json!({"kind": "   "})).unwrap(),
            (None, None)
        );
        assert_eq!(
            parse_search_kinds(&json!({"kind": null})).unwrap(),
            (None, None)
        );
        let (raw, filter) = parse_search_kinds(&json!({"kind": "function,method"})).unwrap();
        assert_eq!(raw.as_deref(), Some("function,method"));
        assert!(filter.is_some());

        let non_string = parse_search_kinds(&json!({"kind": 7})).unwrap_err();
        assert_eq!(non_string.code, CODE_INVALID_ARGS);
        let unknown = parse_search_kinds(&json!({"kind": "not_a_kind"})).unwrap_err();
        assert_eq!(unknown.code, CODE_INVALID_ARGS);
        assert!(unknown.message.contains("not_a_kind"));
        assert!(unknown.hint.contains("accepted kinds"));
    }
}
