use super::{NResult, NavError};

pub const ACCEPTED_KIND_TOKENS: &str = "function/fn, method, struct, enum, enum_member/variant, trait/interface, const/constant, static/variable, module/mod, type/type_alias, type_parameter, field, class, namespace, object, constructor, property, macro, file, package, event, operator";

const KNOWN_KINDS: &[&str] = &[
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KindFilter {
    tokens: Vec<String>,
}

impl KindFilter {
    /// Match an already source-normalized symbol kind. `method` also matches
    /// associated functions in impls (RA reports them as `FUNCTION`).
    pub fn matches(&self, kind: &str, container_name: Option<&str>) -> bool {
        let kind = kind.trim().to_ascii_uppercase();
        self.tokens.iter().any(|token| match token.as_str() {
            "METHOD" => {
                kind == "METHOD"
                    || (kind == "FUNCTION" && container_name.is_some_and(|c| !c.trim().is_empty()))
            }
            "TYPE_ALIAS" | "TYPE_PARAMETER" => kind == "TYPE_ALIAS" || kind == "TYPE_PARAMETER",
            _ => kind == *token,
        })
    }
}

pub fn accepted_kinds_hint() -> String {
    format!("accepted kinds: {}", ACCEPTED_KIND_TOKENS)
}

pub fn canonical_kind_token(token: &str) -> Option<&'static str> {
    let k = token.trim().to_ascii_lowercase().replace(['-', ' '], "_");
    let normalized = match k.as_str() {
        "trait" | "interface" => "INTERFACE",
        "struct" => "STRUCT",
        "enum" => "ENUM",
        "enum_member" | "enummember" | "variant" => "ENUM_MEMBER",
        "function" | "fn" => "FUNCTION",
        "method" => "METHOD",
        "const" | "constant" => "CONSTANT",
        "static" | "variable" | "var" => "VARIABLE",
        "module" | "mod" => "MODULE",
        "type" | "typealias" | "type_alias" => "TYPE_ALIAS",
        "type_parameter" | "typeparameter" => "TYPE_PARAMETER",
        "field" => "FIELD",
        "class" => "CLASS",
        "namespace" => "NAMESPACE",
        "object" => "OBJECT",
        "constructor" => "CONSTRUCTOR",
        "property" => "PROPERTY",
        "macro" | "macro_rules" => "MACRO",
        "file" => "FILE",
        "package" => "PACKAGE",
        "event" => "EVENT",
        "operator" => "OPERATOR",
        _ => return None,
    };
    KNOWN_KINDS
        .iter()
        .find(|known| **known == normalized)
        .copied()
}

pub fn parse_kind_filter(kind: Option<&str>) -> NResult<Option<KindFilter>> {
    let Some(raw) = kind else {
        return Ok(None);
    };
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(None);
    }
    let mut tokens: Vec<String> = Vec::new();
    for token in raw.split(',') {
        let token = token.trim();
        if token.is_empty() {
            continue;
        }
        let Some(canonical) = canonical_kind_token(token) else {
            let mut err = NavError::invalid_args(format!("unknown kind '{token}'"));
            err.hint = accepted_kinds_hint();
            return Err(err);
        };
        if !tokens.iter().any(|t| t == canonical) {
            tokens.push(canonical.to_string());
        }
    }
    if tokens.is_empty() {
        return Ok(None);
    }
    Ok(Some(KindFilter { tokens }))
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
        "macro" | "macro_rules" => "MACRO".to_string(),
        other => other.to_ascii_uppercase(),
    }
}

pub fn looks_like_type_alias_line(line: &str) -> bool {
    let mut s = line.trim_start();
    if let Some(rest) = s.strip_prefix("pub") {
        let rest = rest.trim_start();
        if let Some(after_paren) = rest.strip_prefix('(') {
            let Some(end) = after_paren.find(')') else {
                return false;
            };
            s = after_paren[end + 1..].trim_start();
        } else {
            s = rest;
        }
    }
    let Some(rest) = s.strip_prefix("type") else {
        return false;
    };
    rest.is_empty() || rest.starts_with(|c: char| c.is_whitespace())
}

pub fn looks_like_macro_rules_line(line: &str) -> bool {
    line.trim_start().starts_with("macro_rules!")
}

/// Source-aware display/filter kind. RA reports type aliases as
/// `TYPE_PARAMETER` and macro_rules definitions as `FUNCTION`.
pub fn effective_symbol_kind(raw_kind: &str, source_line: Option<&str>) -> String {
    let upper = raw_kind.trim().to_ascii_uppercase();
    let Some(line) = source_line else {
        return upper;
    };
    if looks_like_macro_rules_line(line) {
        return "MACRO".to_string();
    }
    if upper == "TYPE_PARAMETER" && looks_like_type_alias_line(line) {
        return "TYPE_ALIAS".to_string();
    }
    upper
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_tokens_and_aliases_cover_every_kind() {
        assert_eq!(canonical_kind_token("fn"), Some("FUNCTION"));
        assert_eq!(canonical_kind_token("interface"), Some("INTERFACE"));
        assert_eq!(canonical_kind_token("variant"), Some("ENUM_MEMBER"));
        assert_eq!(canonical_kind_token("enum-member"), Some("ENUM_MEMBER"));
        assert_eq!(canonical_kind_token("type"), Some("TYPE_ALIAS"));
        assert_eq!(
            canonical_kind_token("type_parameter"),
            Some("TYPE_PARAMETER")
        );
        assert_eq!(canonical_kind_token("macro_rules"), Some("MACRO"));
        assert_eq!(canonical_kind_token("boguskind"), None);
    }

    #[test]
    fn parse_filter_validates_and_ignores_empty() {
        assert_eq!(parse_kind_filter(None).unwrap(), None);
        assert_eq!(parse_kind_filter(Some("   ")).unwrap(), None);
        assert_eq!(parse_kind_filter(Some(" , ")).unwrap(), None);
        let filter = parse_kind_filter(Some("function, fn, method"))
            .unwrap()
            .unwrap();
        assert!(filter.matches("FUNCTION", None));
        assert!(filter.matches("METHOD", Some("Alpha")));
        assert!(!filter.matches("STRUCT", None));
        let err = parse_kind_filter(Some("boguskind")).unwrap_err();
        assert_eq!(err.code, "INVALID_ARGS");
        assert!(err.message.contains("boguskind"));
        assert!(err.hint.contains("accepted kinds:"));
    }

    #[test]
    fn method_filter_matches_associated_functions_with_container() {
        let filter = parse_kind_filter(Some("method")).unwrap().unwrap();
        assert!(filter.matches("METHOD", None));
        assert!(filter.matches("FUNCTION", Some("Widget")));
        assert!(!filter.matches("FUNCTION", None));
        assert!(!filter.matches("STRUCT", Some("Widget")));
    }

    #[test]
    fn type_alias_and_type_parameter_lines_are_distinguished() {
        assert!(looks_like_type_alias_line("pub type Alias = Option<f64>;"));
        assert!(looks_like_type_alias_line("pub(crate) type Alias = i64;"));
        assert!(looks_like_type_alias_line("type Local = u32;"));
        assert!(!looks_like_type_alias_line("pub struct Type;"));
        assert!(!looks_like_type_alias_line("let type_name = 1;"));
        assert_eq!(
            effective_symbol_kind("TYPE_PARAMETER", Some("pub type Alias = Option<f64>;")),
            "TYPE_ALIAS"
        );
        assert_eq!(
            effective_symbol_kind("TYPE_PARAMETER", Some("pub struct Foo<T>(T);")),
            "TYPE_PARAMETER"
        );
        assert_eq!(
            effective_symbol_kind("FUNCTION", Some("macro_rules! make_widget {")),
            "MACRO"
        );
        assert_eq!(effective_symbol_kind("function", None), "FUNCTION");
    }

    #[test]
    fn type_and_type_parameter_filters_match_aliases_and_parameters() {
        for token in ["type", "type_alias", "type_parameter"] {
            let filter = parse_kind_filter(Some(token)).unwrap().unwrap();
            assert!(filter.matches("TYPE_ALIAS", None), "{token}");
            assert!(filter.matches("TYPE_PARAMETER", None), "{token}");
        }
    }
}
