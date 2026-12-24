use super::{NResult, NavError};
use serde_json::{json, Value};

#[derive(Debug, Clone, PartialEq)]
pub enum Target {
    Symbol(String),
    Position {
        path: String,
        line: u64,
        character: u64,
    },
}
impl Target {
    pub fn summary(&self) -> String {
        match self {
            Target::Symbol(s) => s.clone(),
            Target::Position { path, line, .. } => format!("{}:{}", path, line),
        }
    }
    pub fn normalized_value(&self) -> Value {
        match self {
            Target::Symbol(s) => json!({"symbol": s}),
            Target::Position {
                path,
                line,
                character,
            } => json!({"path": path, "line": line, "character": character}),
        }
    }
}
fn opt_string(v: &Value, field: &str) -> NResult<Option<String>> {
    match v.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if !s.trim().is_empty() => Ok(Some(s.clone())),
        Some(_) => Err(NavError::invalid_args(format!(
            "{field} must be a non-empty string"
        ))),
    }
}
fn parse_target_kind_glob(
    args: &Value,
    target_v: &Value,
) -> NResult<(Option<String>, Option<String>)> {
    // kind/glob may sit beside target (top-level) or inside target; top-level wins
    let kind = match opt_string(args, "kind")? {
        Some(k) => Some(k),
        None => opt_string(target_v, "kind")?,
    };
    let glob = match opt_string(args, "glob")? {
        Some(g) => Some(g),
        None => opt_string(target_v, "glob")?,
    };
    Ok((kind, glob))
}

fn validate_target_keys(t: &serde_json::Map<String, Value>) -> NResult<()> {
    let allowed = ["symbol", "path", "line", "character", "kind", "glob"];
    for k in t.keys() {
        if !allowed.contains(&k.as_str()) {
            return Err(NavError::invalid_target(format!(
                "unknown field '{k}' in target"
            )));
        }
    }
    Ok(())
}

fn parse_symbol_target(t: &serde_json::Map<String, Value>) -> NResult<Target> {
    let s = t
        .get("symbol")
        .and_then(|v| v.as_str())
        .ok_or_else(|| NavError::invalid_target("target.symbol must be a non-empty string"))?;
    if s.trim().is_empty() {
        return Err(NavError::invalid_target(
            "target.symbol must be a non-empty string",
        ));
    }
    Ok(Target::Symbol(s.to_string()))
}

fn parse_position_target(t: &serde_json::Map<String, Value>) -> NResult<Target> {
    let path = t
        .get("path")
        .and_then(|v| v.as_str())
        .ok_or_else(|| NavError::invalid_target("position target requires path"))?;
    if path.trim().is_empty() {
        return Err(NavError::invalid_target(
            "position target requires a non-empty path",
        ));
    }
    let line = t
        .get("line")
        .and_then(|v| v.as_u64())
        .ok_or_else(|| NavError::invalid_target("position target requires integer line >= 1"))?;
    let character = t.get("character").and_then(|v| v.as_u64()).ok_or_else(|| {
        NavError::invalid_target("position target requires integer character >= 1")
    })?;
    if line == 0 || character == 0 {
        return Err(NavError::invalid_target(
            "position line and character are 1-based and must be >= 1",
        ));
    }
    Ok(Target::Position {
        path: path.to_string(),
        line,
        character,
    })
}

pub fn parse_target(args: &Value) -> NResult<(Target, Option<String>, Option<String>)> {
    let obj = args.as_object().ok_or_else(|| {
        NavError::invalid_target("arguments must be a JSON object containing target")
    })?;
    let target_v = obj
        .get("target")
        .ok_or_else(|| NavError::invalid_target("missing target"))?;
    let t = target_v
        .as_object()
        .ok_or_else(|| NavError::invalid_target("target must be an object"))?;
    let (kind, glob) = parse_target_kind_glob(args, target_v)?;
    validate_target_keys(t)?;
    let has_symbol =
        t.contains_key("symbol") && !t.get("symbol").map(|v| v.is_null()).unwrap_or(false);
    let has_pos = t.contains_key("path") || t.contains_key("line") || t.contains_key("character");
    if has_symbol && has_pos {
        return Err(NavError::invalid_target(
            "target mixes symbol and position forms; use exactly one",
        ));
    }
    if has_symbol {
        return Ok((parse_symbol_target(t)?, kind, glob));
    }
    if has_pos {
        return Ok((parse_position_target(t)?, kind, glob));
    }
    Err(NavError::invalid_target(
        "target must contain either symbol, or path+line+character",
    ))
}

/// Normalize friendly symbol kind names to the strings racli's symbol filter
/// compares against (`SymbolKind` display names, e.g. `trait` -> `INTERFACE`).
pub fn normalize_symbol_kind(kind: &str) -> String {
    let k = kind.trim().to_ascii_lowercase();
    match k.as_str() {
        "trait" | "interface" => "INTERFACE".to_string(),
        "struct" => "STRUCT".to_string(),
        "enum" => "ENUM".to_string(),
        "enum_member" | "enummember" | "variant" => "ENUM_MEMBER".to_string(),
        "function" | "fn" => "FUNCTION".to_string(),
        "method" => "METHOD".to_string(),
        "const" | "constant" => "CONSTANT".to_string(),
        "static" | "variable" | "var" => "VARIABLE".to_string(),
        "module" | "mod" => "MODULE".to_string(),
        "type" | "typealias" | "type_alias" | "type_parameter" | "typeparameter" => {
            "TYPE_ALIAS".to_string()
        }
        "field" => "FIELD".to_string(),
        "class" => "CLASS".to_string(),
        "namespace" => "NAMESPACE".to_string(),
        "object" => "OBJECT".to_string(),
        "constructor" => "CONSTRUCTOR".to_string(),
        "property" => "PROPERTY".to_string(),
        "macro" => "MACRO".to_string(),
        other => other.to_ascii_uppercase(),
    }
}

/// Best-effort summary for logging (never includes code bodies).
pub fn target_summary(tool: &str, args: &Value) -> String {
    if tool == "symbol_search" || tool == "text_search" {
        if let Some(q) = args.get("query").and_then(|v| v.as_str()) {
            return q.to_string();
        }
    }
    if tool == "outline" {
        if let Some(p) = args.get("path").and_then(|v| v.as_str()) {
            return p.to_string();
        }
    }
    if tool == "module_tree" {
        if let Some(p) = args.get("path").and_then(|v| v.as_str()) {
            return p.to_string();
        }
        if let Some(c) = args.get("crate").and_then(|v| v.as_str()) {
            return c.to_string();
        }
        return "workspace".to_string();
    }
    if tool == "dependencies" {
        if let Some(c) = args.get("crate").and_then(|v| v.as_str()) {
            return c.to_string();
        }
        return "workspace".to_string();
    }
    if tool == "diff_context" || tool == "changes_since" {
        let base = args.get("base").and_then(|v| v.as_str()).unwrap_or("HEAD");
        return format!("base={}", base);
    }
    if let Ok((t, _, _)) = parse_target(args) {
        return t.summary();
    }
    // lenient fallback for invalid targets
    if let Some(t) = args.get("target") {
        if let Some(s) = t.get("symbol").and_then(|v| v.as_str()) {
            return s.to_string();
        }
        if let Some(p) = t.get("path").and_then(|v| v.as_str()) {
            let l = t.get("line").and_then(|v| v.as_u64()).unwrap_or(0);
            return format!("{}:{}", p, l);
        }
    }
    tool.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::CODE_INVALID_TARGET;

    #[test]
    fn parse_target_validates_symbol_position_and_fields() {
        let (t, k, g) =
            parse_target(&json!({"target":{"symbol":"Ledger::apply_funding"}})).unwrap();
        assert_eq!(t, Target::Symbol("Ledger::apply_funding".into()));
        assert!(k.is_none() && g.is_none());
        let (t2, k2, _) = parse_target(
            &json!({"target":{"path":"a.rs","line":3156,"character":12},"kind":"struct"}),
        )
        .unwrap();
        assert_eq!(
            t2,
            Target::Position {
                path: "a.rs".into(),
                line: 3156,
                character: 12
            }
        );
        assert_eq!(k2.as_deref(), Some("struct"));
        // both forms
        let e =
            parse_target(&json!({"target":{"symbol":"X","path":"a.rs","line":1,"character":1}}))
                .unwrap_err();
        assert_eq!(e.code, CODE_INVALID_TARGET);
        // neither
        assert_eq!(
            parse_target(&json!({"target":{}})).unwrap_err().code,
            CODE_INVALID_TARGET
        );
        // partial position
        assert_eq!(
            parse_target(&json!({"target":{"path":"a.rs","line":1}}))
                .unwrap_err()
                .code,
            CODE_INVALID_TARGET
        );
        // 0 line
        assert_eq!(
            parse_target(&json!({"target":{"path":"a.rs","line":0,"character":1}}))
                .unwrap_err()
                .code,
            CODE_INVALID_TARGET
        );
        // empty symbol
        assert_eq!(
            parse_target(&json!({"target":{"symbol":"  "}}))
                .unwrap_err()
                .code,
            CODE_INVALID_TARGET
        );
        // missing target
        assert_eq!(
            parse_target(&json!({})).unwrap_err().code,
            CODE_INVALID_TARGET
        );
        // unknown key
        assert_eq!(
            parse_target(&json!({"target":{"symbol":"X","bogus":1}}))
                .unwrap_err()
                .code,
            CODE_INVALID_TARGET
        );
        // kind inside target tolerated
        let (_, k3, _) = parse_target(&json!({"target":{"symbol":"X","kind":"struct"}})).unwrap();
        assert_eq!(k3.as_deref(), Some("struct"));
    }

    #[test]
    fn symbol_kind_normalization() {
        assert_eq!(normalize_symbol_kind("trait"), "INTERFACE");
        assert_eq!(normalize_symbol_kind("trait"), "INTERFACE");
        assert_eq!(normalize_symbol_kind("struct"), "STRUCT");
        assert_eq!(normalize_symbol_kind("ENUM_MEMBER"), "ENUM_MEMBER");
        assert_eq!(normalize_symbol_kind("function"), "FUNCTION");
    }
}
