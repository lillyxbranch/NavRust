use super::{NResult, NavError};
use serde_json::Value;

pub fn get_cursor_arg(args: &Value) -> NResult<Option<String>> {
    match args.get("cursor") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if !s.is_empty() => Ok(Some(s.clone())),
        Some(_) => Err(NavError::invalid_args("cursor must be a string")),
    }
}
pub fn get_bool_arg(args: &Value, field: &str, default: bool) -> NResult<bool> {
    match args.get(field) {
        None | Some(Value::Null) => Ok(default),
        Some(v) => v
            .as_bool()
            .ok_or_else(|| NavError::invalid_args(format!("{field} must be a boolean"))),
    }
}
pub fn req_string_arg(args: &Value, field: &str) -> NResult<String> {
    let s = args.get(field).and_then(|v| v.as_str()).ok_or_else(|| {
        NavError::invalid_args(format!(
            "{field} is required and must be a non-empty string"
        ))
    })?;
    if s.trim().is_empty() {
        return Err(NavError::invalid_args(format!(
            "{field} must be a non-empty string"
        )));
    }
    Ok(s.to_string())
}
