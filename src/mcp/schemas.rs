//! Embedded MCP tool schema loader.
//!
//! The 15 tool definitions live in `templates/mcp/tools.json` and are parsed
//! once into a `OnceLock<Value>`.

use serde_json::Value;
use std::sync::OnceLock;

const TOOLS_JSON: &str = include_str!("../../templates/mcp/tools.json");

fn parse_tools() -> Value {
    match serde_json::from_str(TOOLS_JSON) {
        Ok(value) => value,
        Err(_) => serde_json::json!({"tools": []}),
    }
}

/// Tool definitions in deterministic protocol order.
pub fn tools_list() -> Value {
    static TOOLS: OnceLock<Value> = OnceLock::new();
    TOOLS.get_or_init(parse_tools).clone()
}
