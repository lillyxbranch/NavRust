//! MCP 2026-07-28 protocol handler behavior: discovery, tool listing,
//! tools/call results and per-request `_meta` validation.

mod common;

use common::{meta_with, request, valid_meta};
use navrust::core::*;
use navrust::mcp::*;
use serde_json::{json, Value};
use std::cell::RefCell;

const TOOL_NAMES: [&str; 15] = [
    "outline",
    "symbol_search",
    "definition",
    "references",
    "symbol_source",
    "callers",
    "callees",
    "implementations",
    "context",
    "impact",
    "module_tree",
    "dependencies",
    "diff_context",
    "text_search",
    "changes_since",
];

fn ok_call() -> impl FnMut(&str, &Value) -> NResult<String> {
    |_, _| Ok("TOOL_OUTPUT".to_string())
}

fn result_of(resp: &Value) -> &Value {
    resp.get("result")
        .unwrap_or_else(|| panic!("expected result, got {resp}"))
}

#[test]
fn discover_returns_2026_07_28_discover_result() {
    let mut call = ok_call();
    let resp = handle_request(
        &request(1, "server/discover", json!({"_meta": valid_meta()})),
        &mut call,
    )
    .unwrap();
    assert_eq!(resp["jsonrpc"], "2.0");
    assert_eq!(resp["id"], 1);
    let result = result_of(&resp);
    assert_eq!(result["resultType"], "complete");
    assert_eq!(result["supportedVersions"], json!(["2026-07-28"]));
    assert!(
        result.get("supportedProtocolVersions").is_none(),
        "field must be named supportedVersions: {result}"
    );
    assert_eq!(
        result["capabilities"],
        json!({"tools": {"listChanged": false}})
    );
    assert_eq!(
        result["_meta"]["io.modelcontextprotocol/serverInfo"],
        json!({"name": "navrust", "version": env!("CARGO_PKG_VERSION")})
    );
    assert!(result["instructions"]
        .as_str()
        .is_some_and(|s| !s.is_empty()));
    assert_eq!(result["ttlMs"], json!(CACHE_TTL_MS));
    assert!(result["ttlMs"].as_i64().unwrap() >= 0);
    assert_eq!(result["cacheScope"], "public");
}

#[test]
fn tools_list_returns_15_deterministic_tools_with_cache_hints() {
    let mut call = ok_call();
    let resp = handle_request(
        &request(2, "tools/list", json!({"_meta": valid_meta()})),
        &mut call,
    )
    .unwrap();
    let result = result_of(&resp);
    assert_eq!(result["resultType"], "complete");
    let tools = result["tools"].as_array().unwrap();
    let names: Vec<&str> = tools
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, TOOL_NAMES);
    assert_eq!(tools.len(), 15);
    assert!(!names.contains(&"session_summary"));
    for tool in tools {
        let props = tool["inputSchema"]["properties"].as_object().unwrap();
        assert!(
            !props.contains_key("refresh"),
            "{} must not have a refresh property",
            tool["name"]
        );
    }
    assert_eq!(result["ttlMs"], json!(CACHE_TTL_MS));
    assert_eq!(result["cacheScope"], "public");
    assert_eq!(
        result["_meta"]["io.modelcontextprotocol/serverInfo"],
        json!({"name": "navrust", "version": env!("CARGO_PKG_VERSION")})
    );

    // Deterministic across calls.
    let resp2 = handle_request(
        &request(3, "tools/list", json!({"_meta": valid_meta()})),
        &mut call,
    )
    .unwrap();
    assert_eq!(result, result_of(&resp2));
}

#[test]
fn tools_call_strips_arguments_meta_and_returns_fresh_content_every_time() {
    let calls: RefCell<Vec<(String, Value)>> = RefCell::new(Vec::new());
    let mut call = |tool: &str, args: &Value| {
        calls.borrow_mut().push((tool.to_string(), args.clone()));
        Ok("FAKE_OUTPUT".to_string())
    };

    let resp = handle_request(
        &request(
            4,
            "tools/call",
            json!({
                "name": "symbol_search",
                "arguments": {
                    "query": "RunConfig",
                    "_meta": {"ai.opencode/sessionID": "arguments-meta-is-stripped"}
                },
                "_meta": valid_meta()
            }),
        ),
        &mut call,
    )
    .unwrap();
    let result = result_of(&resp);
    assert_eq!(result["resultType"], "complete");
    assert_eq!(
        result["content"],
        json!([{"type": "text", "text": "FAKE_OUTPUT"}])
    );
    assert_eq!(result["isError"], false);
    assert_eq!(
        result["_meta"]["io.modelcontextprotocol/serverInfo"],
        json!({"name": "navrust", "version": env!("CARGO_PKG_VERSION")})
    );
    assert_eq!(calls.borrow()[0].0, "symbol_search");
    assert_eq!(calls.borrow()[0].1, json!({"query": "RunConfig"}));

    // Identical repeated calls both reach the backend and return fresh content.
    let repeated = |id: i64| {
        request(
            id,
            "tools/call",
            json!({
                "name": "symbol_search",
                "arguments": {"query": "RunConfig"},
                "_meta": valid_meta()
            }),
        )
    };
    let first = handle_request(&repeated(5), &mut call).unwrap();
    let second = handle_request(&repeated(6), &mut call).unwrap();
    assert_eq!(calls.borrow().len(), 3);
    assert_eq!(
        result_of(&first)["content"][0]["text"],
        json!("FAKE_OUTPUT")
    );
    assert_eq!(
        result_of(&second)["content"][0]["text"],
        json!("FAKE_OUTPUT")
    );

    // Unknown _meta keys are ignored.
    let resp = handle_request(
        &request(
            7,
            "tools/call",
            json!({
                "name": "symbol_search",
                "arguments": {"query": "RunConfig"},
                "_meta": meta_with("navrust/sessionID", "not-supported")
            }),
        ),
        &mut call,
    )
    .unwrap();
    assert_eq!(result_of(&resp)["isError"], false);
    assert_eq!(calls.borrow().len(), 4);

    // Non-object arguments are treated as empty arguments.
    handle_request(
        &request(
            8,
            "tools/call",
            json!({"name": "symbol_search", "arguments": "not-an-object", "_meta": valid_meta()}),
        ),
        &mut call,
    )
    .unwrap();
    assert_eq!(calls.borrow()[4].1, json!({}));
}

#[test]
fn tools_call_reports_tool_errors_and_unknown_tools_as_is_error_results() {
    let mut call = |_: &str, _: &Value| -> NResult<String> {
        Err(NavError::new("BOOM", "tool failed", "fix the input"))
    };
    let resp = handle_request(
        &request(
            11,
            "tools/call",
            json!({"name": "symbol_search", "arguments": {"query": "x"}, "_meta": valid_meta()}),
        ),
        &mut call,
    )
    .unwrap();
    let result = result_of(&resp);
    assert_eq!(result["resultType"], "complete");
    assert_eq!(result["isError"], true);
    let text = result["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("\"code\":\"BOOM\""), "{text}");
    assert!(result["_meta"]["io.modelcontextprotocol/serverInfo"].is_object());

    let mut called = false;
    let mut should_not_call = |_: &str, _: &Value| -> NResult<String> {
        called = true;
        Ok("unexpected".to_string())
    };
    let resp = handle_request(
        &request(
            12,
            "tools/call",
            json!({"name": "not_a_tool", "arguments": {}, "_meta": valid_meta()}),
        ),
        &mut should_not_call,
    )
    .unwrap();
    let result = result_of(&resp);
    assert!(!called);
    assert_eq!(result["resultType"], "complete");
    assert_eq!(result["isError"], true);
    assert!(result["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("unknown tool 'not_a_tool'"));
}

#[test]
fn request_meta_validation_errors_match_2026_07_28() {
    let mut call = ok_call();

    // Every method rejects a missing _meta with -32602.
    for method in ["server/discover", "tools/list", "tools/call"] {
        let resp = handle_request(&request(20, method, json!({})), &mut call).unwrap();
        assert_eq!(resp["error"]["code"], -32602, "{method}: {resp}");
        assert!(resp.get("result").is_none());
    }

    let missing_version = {
        let mut meta = valid_meta();
        meta.as_object_mut()
            .unwrap()
            .remove("io.modelcontextprotocol/protocolVersion");
        meta
    };
    let missing_caps = {
        let mut meta = valid_meta();
        meta.as_object_mut()
            .unwrap()
            .remove("io.modelcontextprotocol/clientCapabilities");
        meta
    };
    let bad_version = {
        let mut meta = valid_meta();
        meta["io.modelcontextprotocol/protocolVersion"] = json!(20260728);
        meta
    };
    let bad_caps = {
        let mut meta = valid_meta();
        meta["io.modelcontextprotocol/clientCapabilities"] = json!(["tools"]);
        meta
    };
    let bad_info = {
        let mut meta = valid_meta();
        meta["io.modelcontextprotocol/clientInfo"] = json!({"name": "opencode"});
        meta
    };
    let non_object_meta = json!({"_meta": "2026-07-28"});

    for (label, params) in [
        ("missing protocolVersion", json!({"_meta": missing_version})),
        ("missing clientCapabilities", json!({"_meta": missing_caps})),
        ("non-string protocolVersion", json!({"_meta": bad_version})),
        ("non-object clientCapabilities", json!({"_meta": bad_caps})),
        ("clientInfo missing version", json!({"_meta": bad_info})),
        ("non-object _meta", non_object_meta),
    ] {
        let resp = handle_request(&request(21, "tools/list", params), &mut call).unwrap();
        assert_eq!(resp["error"]["code"], -32602, "{label}: {resp}");
        assert!(resp["error"]["data"].is_null(), "{label}: {resp}");
    }

    // Missing required field is malformed (-32602) even if the version is unsupported.
    let unsupported_missing_caps = json!({
        "io.modelcontextprotocol/protocolVersion": "2025-11-25"
    });
    let resp = handle_request(
        &request(22, "tools/list", json!({"_meta": unsupported_missing_caps})),
        &mut call,
    )
    .unwrap();
    assert_eq!(resp["error"]["code"], -32602, "{resp}");

    // Unsupported version returns -32022 with data.supported/requested.
    let mut unsupported = valid_meta();
    unsupported["io.modelcontextprotocol/protocolVersion"] = json!("2025-11-25");
    for method in ["server/discover", "tools/list", "tools/call"] {
        let resp = handle_request(
            &request(23, method, json!({"_meta": unsupported})),
            &mut call,
        )
        .unwrap();
        assert_eq!(resp["error"]["code"], -32022, "{method}: {resp}");
        assert_eq!(
            resp["error"]["data"],
            json!({"supported": ["2026-07-28"], "requested": "2025-11-25"})
        );
        assert!(resp.get("result").is_none());
    }
}

#[test]
fn legacy_and_unknown_methods_return_method_not_found() {
    let mut call = ok_call();
    let cases = [
        (
            "initialize",
            json!({
                "_meta": valid_meta(),
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": {"name": "legacy", "version": "1.0"}
            }),
        ),
        ("ping", json!({"_meta": valid_meta()})),
        ("notifications/initialized", json!({"_meta": valid_meta()})),
        (
            "notifications/roots/list_changed",
            json!({"_meta": valid_meta()}),
        ),
        (
            "logging/setLevel",
            json!({"_meta": valid_meta(), "level": "debug"}),
        ),
        ("subscriptions/listen", json!({"_meta": valid_meta()})),
        ("unknown/method", json!({"_meta": valid_meta()})),
    ];
    for (method, params) in cases {
        let resp = handle_request(&request(30, method, params), &mut call).unwrap();
        assert_eq!(resp["error"]["code"], -32601, "{method}: {resp}");
        assert_eq!(
            resp["error"]["message"],
            json!(format!("method not found: {method}"))
        );
        assert!(resp.get("result").is_none());
    }

    // Notifications (no id) must not produce a response.
    let notification = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
    assert!(handle_request(&notification, &mut call).is_none());
}
