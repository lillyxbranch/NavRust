use super::schemas::tools_list;
use super::{
    CACHE_TTL_MS, CLIENT_CAPABILITIES_KEY, CLIENT_INFO_KEY, INSTRUCTIONS, MCP_PROTOCOL_VERSION,
    PROTOCOL_VERSION_KEY, SERVER_INFO_KEY, SERVER_NAME, SERVER_VERSION,
    SUPPORTED_PROTOCOL_VERSIONS,
};
use crate::config::{disabled_tool_error, LoadedConfig, NavConfig};
use crate::core::{NResult, NavError, CODE_INVALID_ARGS, KNOWN_TOOL_NAMES};
use serde_json::{json, Value};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MetaError {
    InvalidParams(String),
    UnsupportedProtocolVersion(String),
}

impl MetaError {
    pub fn code(&self) -> i64 {
        match self {
            MetaError::InvalidParams(_) => -32602,
            MetaError::UnsupportedProtocolVersion(_) => -32022,
        }
    }

    fn message(&self) -> String {
        match self {
            MetaError::InvalidParams(detail) => format!("Invalid params: {detail}"),
            MetaError::UnsupportedProtocolVersion(requested) => {
                format!("Unsupported protocol version: {requested}")
            }
        }
    }

    fn data(&self) -> Option<Value> {
        match self {
            MetaError::InvalidParams(_) => None,
            MetaError::UnsupportedProtocolVersion(requested) => Some(json!({
                "supported": SUPPORTED_PROTOCOL_VERSIONS,
                "requested": requested
            })),
        }
    }
}

/// Validates the mandatory per-request `_meta` fields of the 2026-07-28
/// stateless protocol and returns the `_meta` object on success.
fn validate_meta_version(meta: &Value) -> Result<&str, MetaError> {
    meta.get(PROTOCOL_VERSION_KEY)
        .ok_or_else(|| {
            MetaError::InvalidParams(format!(
                "missing required _meta field {PROTOCOL_VERSION_KEY}"
            ))
        })?
        .as_str()
        .ok_or_else(|| {
            MetaError::InvalidParams(format!(
                "_meta field {PROTOCOL_VERSION_KEY} must be a string"
            ))
        })
}

fn validate_meta_capabilities(meta: &Value) -> Result<(), MetaError> {
    let capabilities = meta.get(CLIENT_CAPABILITIES_KEY).ok_or_else(|| {
        MetaError::InvalidParams(format!(
            "missing required _meta field {CLIENT_CAPABILITIES_KEY}"
        ))
    })?;
    if !capabilities.is_object() {
        return Err(MetaError::InvalidParams(format!(
            "_meta field {CLIENT_CAPABILITIES_KEY} must be an object"
        )));
    }
    Ok(())
}

fn validate_meta_client_info(meta: &Value) -> Result<(), MetaError> {
    let Some(info) = meta.get(CLIENT_INFO_KEY) else {
        return Ok(());
    };
    let Some(obj) = info.as_object() else {
        return Err(MetaError::InvalidParams(format!(
            "_meta field {CLIENT_INFO_KEY} must be an object"
        )));
    };
    for field in ["name", "version"] {
        let valid = obj.get(field).is_some_and(Value::is_string);
        if !valid {
            return Err(MetaError::InvalidParams(format!(
                "_meta field {CLIENT_INFO_KEY}.{field} must be a string"
            )));
        }
    }
    Ok(())
}

/// Validates the mandatory per-request `_meta` fields of the 2026-07-28
/// stateless protocol and returns the `_meta` object on success.
pub fn validate_request_meta(params: &Value) -> Result<&Value, MetaError> {
    let meta = params
        .get("_meta")
        .ok_or_else(|| MetaError::InvalidParams("missing required params._meta".to_string()))?;
    if !meta.is_object() {
        return Err(MetaError::InvalidParams(
            "params._meta must be an object".to_string(),
        ));
    }
    let version = validate_meta_version(meta)?;
    validate_meta_capabilities(meta)?;
    validate_meta_client_info(meta)?;
    if version != MCP_PROTOCOL_VERSION {
        return Err(MetaError::UnsupportedProtocolVersion(version.to_string()));
    }
    Ok(meta)
}

fn server_info() -> Value {
    json!({"name": SERVER_NAME, "version": SERVER_VERSION})
}

fn result_meta() -> Value {
    let mut meta = serde_json::Map::new();
    meta.insert(SERVER_INFO_KEY.to_string(), server_info());
    Value::Object(meta)
}

/// `DiscoverResult` for `server/discover` in protocol 2026-07-28.
pub fn discover_result() -> Value {
    json!({
        "resultType": "complete",
        "supportedVersions": SUPPORTED_PROTOCOL_VERSIONS,
        "capabilities": {"tools": {"listChanged": false}},
        "_meta": result_meta(),
        "instructions": INSTRUCTIONS,
        "ttlMs": CACHE_TTL_MS,
        "cacheScope": "public"
    })
}

/// Tool definitions with `[tools] disabled` entries filtered out.
pub fn tools_list_for_config(config: &NavConfig) -> Value {
    let mut tools = tools_list();
    if let Some(arr) = tools.get_mut("tools").and_then(Value::as_array_mut) {
        arr.retain(|tool| {
            let name = tool.get("name").and_then(Value::as_str).unwrap_or("");
            !config.tools.disabled.iter().any(|d| d == name)
        });
    }
    tools
}

/// `ListToolsResult` for `tools/list`, including caching hints and serverInfo,
/// with `[tools] disabled` entries hidden.
pub fn tools_list_result_for(config: &NavConfig) -> Value {
    let mut result = tools_list_for_config(config);
    if let Some(obj) = result.as_object_mut() {
        obj.insert("resultType".to_string(), json!("complete"));
        obj.insert("ttlMs".to_string(), json!(CACHE_TTL_MS));
        obj.insert("cacheScope".to_string(), json!("public"));
        obj.insert("_meta".to_string(), result_meta());
    }
    result
}

fn error_response(id: Value, code: i64, message: String, data: Option<Value>) -> Value {
    let mut err = json!({"code": code, "message": message});
    if let Some(data) = data {
        err["data"] = data;
    }
    json!({"jsonrpc": "2.0", "id": id, "error": err})
}

fn call_tool_result(
    call: &mut dyn FnMut(&str, &Value) -> NResult<String>,
    loaded: &LoadedConfig,
    name: &str,
    mut arguments: Value,
) -> Value {
    if let Value::Object(ref mut map) = arguments {
        map.remove("_meta");
    }
    let (text, is_error) = if loaded.config.tools.disabled.iter().any(|d| d == name) {
        let err = disabled_tool_error(name, loaded.path.as_deref());
        (
            serde_json::to_string(&err.to_value()).unwrap_or_default(),
            true,
        )
    } else if !KNOWN_TOOL_NAMES.contains(&name) {
        let err = NavError::new(
            CODE_INVALID_ARGS,
            format!("unknown tool '{name}'"),
            format!("available tools: {}", crate::backend::TOOL_NAMES),
        );
        (
            serde_json::to_string(&err.to_value()).unwrap_or_default(),
            true,
        )
    } else {
        match call(name, &arguments) {
            Ok(text) => (text, false),
            Err(e) => (
                serde_json::to_string(&e.to_value()).unwrap_or_default(),
                true,
            ),
        }
    };
    json!({
        "resultType": "complete",
        "content": [{"type": "text", "text": text}],
        "isError": is_error,
        "_meta": result_meta()
    })
}

/// Handles one parsed JSON-RPC message with the built-in default config.
/// Returns `None` for notifications (messages without an `id`), which must
/// not receive a response.
pub fn handle_request(
    req: &Value,
    call: &mut dyn FnMut(&str, &Value) -> NResult<String>,
) -> Option<Value> {
    let loaded = LoadedConfig::default();
    handle_request_with_config(req, &loaded, call)
}

/// Handles one parsed JSON-RPC message using the loaded project config.
/// The callback receives `(tool, arguments)`.
/// Returns `None` for notifications (messages without an `id`), which must
/// not receive a response.
fn tool_call_params(params: &Value) -> (&str, Value) {
    let name = params.get("name").and_then(Value::as_str).unwrap_or("");
    let arguments = params.get("arguments").cloned().unwrap_or(Value::Null);
    let arguments = if arguments.is_object() {
        arguments
    } else {
        json!({})
    };
    (name, arguments)
}

pub fn handle_request_with_config(
    req: &Value,
    loaded: &LoadedConfig,
    call: &mut dyn FnMut(&str, &Value) -> NResult<String>,
) -> Option<Value> {
    let method = req.get("method").and_then(Value::as_str).unwrap_or("");
    let id = req.get("id")?.clone();
    let params = req.get("params").cloned().unwrap_or(Value::Null);
    if let Err(err) = validate_request_meta(&params) {
        return Some(error_response(id, err.code(), err.message(), err.data()));
    }
    let result = match method {
        "server/discover" => discover_result(),
        "tools/list" => tools_list_result_for(&loaded.config),
        "tools/call" => {
            let (name, arguments) = tool_call_params(&params);
            call_tool_result(call, loaded, name, arguments)
        }
        _ => {
            return Some(error_response(
                id,
                -32601,
                format!("method not found: {method}"),
                None,
            ));
        }
    };
    Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}
