//! Server-side top-level argument allowlists for every tool.
//!
//! The MCP JSON schema is advisory; the daemon rejects unknown keys before a
//! tool parser can silently ignore them.

use crate::core::{NResult, NavError};

const OUTLINE_ARGS: &[&str] = &[
    "cursor",
    "depth",
    "imports",
    "kind",
    "max_chars",
    "path",
    "pattern",
    "tests",
    "visibility",
];
const SYMBOL_SEARCH_ARGS: &[&str] = &["cursor", "glob", "kind", "max_chars", "query", "scope"];
const DEFINITION_ARGS: &[&str] = &[
    "cursor",
    "glob",
    "hover",
    "kind",
    "max_chars",
    "source",
    "target",
];
const REFERENCES_ARGS: &[&str] = &["cursor", "glob", "kind", "max_chars", "target"];
const CALL_ARGS: &[&str] = &["cursor", "depth", "glob", "kind", "max_chars", "target"];
const IMPLEMENTATIONS_ARGS: &[&str] = &["cursor", "glob", "kind", "max_chars", "target"];
const CONTEXT_ARGS: &[&str] = &["glob", "include", "kind", "max_chars", "target"];
const MODULE_TREE_ARGS: &[&str] = &["crate", "cursor", "depth", "max_chars", "path"];
const DEPENDENCIES_ARGS: &[&str] = &["crate", "cursor", "depth", "max_chars", "reverse"];
const DIFF_ARGS: &[&str] = &["base", "cursor", "max_chars", "paths"];
const TEXT_SEARCH_ARGS: &[&str] = &[
    "case",
    "cursor",
    "fixed_string",
    "glob",
    "max_chars",
    "query",
];

fn tool_args(tool: &str) -> Option<&'static [&'static str]> {
    match tool {
        "outline" => Some(OUTLINE_ARGS),
        "symbol_search" => Some(SYMBOL_SEARCH_ARGS),
        "definition" => Some(DEFINITION_ARGS),
        "references" => Some(REFERENCES_ARGS),
        "symbol_source" => Some(REFERENCES_ARGS),
        "callers" | "callees" => Some(CALL_ARGS),
        "implementations" => Some(IMPLEMENTATIONS_ARGS),
        "context" => Some(CONTEXT_ARGS),
        "impact" => Some(CALL_ARGS),
        "module_tree" => Some(MODULE_TREE_ARGS),
        "dependencies" => Some(DEPENDENCIES_ARGS),
        "diff_context" | "changes_since" => Some(DIFF_ARGS),
        "text_search" => Some(TEXT_SEARCH_ARGS),
        _ => None,
    }
}

fn accepted_list(allowed: &[&str]) -> String {
    allowed.join(", ")
}

fn unknown_arg_hint(tool: &str, key: &str, allowed: &[&str]) -> String {
    let accepted = accepted_list(allowed);
    match (tool, key) {
        ("text_search", "path") | ("text_search", "paths") => format!(
            "use glob (workspace-relative pattern, e.g. crates/demo/**/*.rs); accepted arguments: {accepted}"
        ),
        ("diff_context", "path") | ("changes_since", "path") => format!(
            "use paths (comma-separated path prefixes); accepted arguments: {accepted}"
        ),
        ("module_tree", "package") => format!("use crate; accepted arguments: {accepted}"),
        _ => format!("accepted arguments for {tool}: {accepted}"),
    }
}

/// Reject unknown top-level arguments for a known tool. Unknown tool names are
/// left to the dispatcher's existing `unknown tool` error.
pub(crate) fn validate_tool_args(tool: &str, args: &serde_json::Value) -> NResult<()> {
    let Some(allowed) = tool_args(tool) else {
        return Ok(());
    };
    let Some(obj) = args.as_object() else {
        return Err(NavError::invalid_args("arguments must be a JSON object"));
    };
    for key in obj.keys() {
        if allowed.contains(&key.as_str()) {
            continue;
        }
        let mut err = NavError::invalid_args(format!("unknown argument '{key}' for {tool}"));
        err.hint = unknown_arg_hint(tool, key, allowed);
        return Err(err);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{tool_args, validate_tool_args};
    use crate::backend::TOOL_NAMES;
    use crate::core::{NavError, CODE_INVALID_ARGS};
    use serde_json::{json, Map, Value};

    fn tools() -> Vec<&'static str> {
        TOOL_NAMES.split(',').map(str::trim).collect()
    }

    #[test]
    fn every_tool_accepts_its_allowlist_and_rejects_unknown_keys() {
        let tools = tools();
        assert_eq!(tools.len(), 15);
        for tool in tools {
            let allowed = tool_args(tool).unwrap_or_else(|| panic!("no allowlist for {tool}"));
            let mut obj = Map::new();
            for key in allowed {
                obj.insert((*key).to_string(), Value::Null);
            }
            assert!(
                validate_tool_args(tool, &Value::Object(obj)).is_ok(),
                "{tool} should accept its allowlist"
            );
            let err: NavError =
                validate_tool_args(tool, &json!({"__unknown_arg__": true})).unwrap_err();
            assert_eq!(err.code, CODE_INVALID_ARGS, "{tool}");
            assert_eq!(
                err.message,
                format!("unknown argument '__unknown_arg__' for {tool}")
            );
            assert!(
                err.hint.contains("accepted arguments"),
                "{tool}: {}",
                err.hint
            );
        }
    }

    #[test]
    fn targeted_unknown_argument_hints() {
        let text =
            validate_tool_args("text_search", &json!({"query": "x", "path": "src"})).unwrap_err();
        assert!(text.hint.contains("use glob"), "{}", text.hint);
        let text_plural =
            validate_tool_args("text_search", &json!({"query": "x", "paths": "src"})).unwrap_err();
        assert!(
            text_plural.hint.contains("use glob"),
            "{}",
            text_plural.hint
        );
        for tool in ["diff_context", "changes_since"] {
            let err = validate_tool_args(tool, &json!({"path": "src"})).unwrap_err();
            assert!(err.hint.contains("use paths"), "{tool}: {}", err.hint);
        }
        let module = validate_tool_args("module_tree", &json!({"package": "demo"})).unwrap_err();
        assert!(module.hint.contains("use crate"), "{}", module.hint);
    }

    #[test]
    fn target_tools_accept_kind_and_glob_and_symbol_search_accepts_glob() {
        for tool in [
            "definition",
            "references",
            "symbol_source",
            "callers",
            "callees",
            "implementations",
            "context",
            "impact",
        ] {
            assert!(
                validate_tool_args(
                    tool,
                    &json!({"target":{"symbol":"X"}, "kind":"struct", "glob":"src/**"})
                )
                .is_ok(),
                "{tool}"
            );
        }
        assert!(validate_tool_args(
            "symbol_search",
            &json!({"query":"X", "kind":"method", "glob":"src/**"})
        )
        .is_ok());
    }
}
