//! MCP stdio frontend behavior against scripted fake daemon sockets: legacy
//! and invalid input, tool proxying, concurrent ordered responses and bounded
//! input lines.

mod common;

use common::{read_handshake, request, valid_meta, write_handshake_ok};
use navrust::core::*;
use navrust::mcp::*;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

fn result_of(resp: &Value) -> &Value {
    resp.get("result")
        .unwrap_or_else(|| panic!("expected result, got {resp}"))
}

#[test]
fn binary_stdio_rejects_legacy_and_invalid_json_but_serves_discover() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let bin = env!("CARGO_BIN_EXE_navrust");
    let mut child = Command::new(bin)
        .arg("mcp")
        .env("NAVRUST_ROOT", root)
        .env("NAVRUST_AUTO_START", "0")
        .env_remove("NAVRUST_SOCKET")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);

    writeln!(stdin, "not json").unwrap();
    writeln!(
        stdin,
        "{}",
        request(1, "server/discover", json!({"_meta": valid_meta()}))
    )
    .unwrap();
    writeln!(
        stdin,
        "{}",
        request(2, "initialize", json!({"_meta": valid_meta()}))
    )
    .unwrap();
    writeln!(
        stdin,
        "{}",
        request(3, "ping", json!({"_meta": valid_meta()}))
    )
    .unwrap();
    stdin.flush().unwrap();

    let mut lines = Vec::new();
    for _ in 0..4 {
        let mut line = String::new();
        assert!(reader.read_line(&mut line).unwrap() > 0);
        lines.push(serde_json::from_str::<Value>(line.trim()).unwrap());
    }
    drop(stdin);
    let status = child.wait().unwrap();
    assert!(status.success(), "{status}");

    assert_eq!(lines[0]["error"]["code"], -32700);
    assert_eq!(
        lines[1]["result"]["supportedVersions"],
        json!(["2026-07-28"])
    );
    assert_eq!(lines[2]["error"]["code"], -32601);
    assert_eq!(lines[3]["error"]["code"], -32601);
}

fn spawn_fake_daemon(
    socket: PathBuf,
    expected_calls: usize,
) -> (JoinHandle<()>, Arc<Mutex<Vec<Value>>>) {
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let rec = recorded.clone();
    let handle = std::thread::spawn(move || {
        let listener = UnixListener::bind(&socket).unwrap();
        let mut remaining = expected_calls;
        while remaining > 0 {
            let (stream, _) = listener.accept().unwrap();
            let mut writer = stream.try_clone().unwrap();
            let mut reader = BufReader::new(stream);
            let hs = read_handshake(&mut reader);
            write_handshake_ok(&mut writer, &hs);

            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let req: Value = serde_json::from_str(line.trim()).unwrap();
            rec.lock().unwrap().push(req.clone());
            let dresp = json!({
                "id": req["id"],
                "ok": true,
                "text": format!("FAKE_DAEMON_TEXT call={}", recorded_len(&rec))
            });
            writeln!(writer, "{}", dresp).unwrap();
            writer.flush().unwrap();
            remaining -= 1;
        }
    });
    (handle, recorded)
}

fn recorded_len(rec: &Arc<Mutex<Vec<Value>>>) -> usize {
    rec.lock().unwrap().len()
}

fn call_request(id: i64) -> Value {
    request(
        id,
        "tools/call",
        json!({
            "name": "symbol_search",
            "arguments": {"query": "RunConfig", "_meta": {"strip": "me"}},
            "_meta": valid_meta()
        }),
    )
}

#[test]
fn binary_stdio_proxies_tools_call_to_fake_daemon_without_session_fields() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let socket = socket_path_with_env(&canonical(root), None);
    let _ = std::fs::remove_file(&socket);
    let (daemon, recorded) = spawn_fake_daemon(socket.clone(), 3);

    let bin = env!("CARGO_BIN_EXE_navrust");
    let mut child = Command::new(bin)
        .arg("mcp")
        .env("NAVRUST_ROOT", root)
        .env("NAVRUST_AUTO_START", "0")
        .env_remove("NAVRUST_SOCKET")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);

    let requests = [call_request(1), call_request(2), call_request(3)];
    let mut responses = Vec::new();
    for req in requests {
        writeln!(stdin, "{}", req).unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        assert!(reader.read_line(&mut line).unwrap() > 0);
        responses.push(serde_json::from_str::<Value>(line.trim()).unwrap());
    }
    drop(stdin);
    let status = child.wait().unwrap();
    assert!(status.success(), "{status}");
    daemon.join().unwrap();

    let recorded = recorded.lock().unwrap().clone();
    assert_eq!(recorded.len(), 3);
    for req in &recorded {
        assert_eq!(req["tool"], "symbol_search");
        assert_eq!(req["args"], json!({"query": "RunConfig"}));
        assert!(req.get("session").is_none());
        assert!(req.get("session_source").is_none());
        assert!(req.get("session_explicit").is_none());
    }

    for (i, resp) in responses.iter().enumerate() {
        let result = result_of(resp);
        assert_eq!(result["resultType"], "complete");
        assert_eq!(result["isError"], false);
        assert_eq!(
            result["content"][0]["text"],
            json!(format!("FAKE_DAEMON_TEXT call={}", i + 1))
        );
        assert_eq!(
            result["_meta"]["io.modelcontextprotocol/serverInfo"],
            json!({"name": "navrust", "version": env!("CARGO_PKG_VERSION")})
        );
    }

    let _ = std::fs::remove_file(&socket);
}

#[test]
fn binary_stdio_processes_tools_calls_concurrently_in_order() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let socket = socket_path_with_env(&canonical(root), None);
    let _ = std::fs::remove_file(&socket);
    let listener = UnixListener::bind(&socket).unwrap();
    let barrier = Arc::new(std::sync::Barrier::new(2));
    let server = std::thread::spawn(move || {
        let mut handles = Vec::new();
        for _ in 0..2 {
            let (stream, _) = listener.accept().unwrap();
            let barrier = barrier.clone();
            handles.push(std::thread::spawn(move || {
                let mut writer = stream.try_clone().unwrap();
                let mut reader = BufReader::new(stream);
                let hs = read_handshake(&mut reader);
                write_handshake_ok(&mut writer, &hs);
                let mut line = String::new();
                assert!(reader.read_line(&mut line).unwrap() > 0);
                let req: Value = serde_json::from_str(line.trim()).unwrap();
                let query = req["args"]["query"].as_str().unwrap().to_string();
                // Both requests must be in flight before either is answered.
                barrier.wait();
                if query == "first" {
                    std::thread::sleep(std::time::Duration::from_millis(200));
                } else {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                let resp = json!({
                    "id": req["id"],
                    "ok": true,
                    "text": format!("RESP_{query}")
                });
                writeln!(writer, "{}", resp).unwrap();
                writer.flush().unwrap();
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
    });

    let bin = env!("CARGO_BIN_EXE_navrust");
    let mut child = Command::new(bin)
        .arg("mcp")
        .env("NAVRUST_ROOT", root)
        .env("NAVRUST_AUTO_START", "0")
        .env_remove("NAVRUST_SOCKET")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);
    let req = |id: i64, query: &str| {
        request(
            id,
            "tools/call",
            json!({
                "name": "symbol_search",
                "arguments": {"query": query},
                "_meta": valid_meta()
            }),
        )
    };
    writeln!(stdin, "{}", req(1, "first")).unwrap();
    writeln!(stdin, "{}", req(2, "second")).unwrap();
    stdin.flush().unwrap();

    let mut responses = Vec::new();
    for _ in 0..2 {
        let mut line = String::new();
        assert!(reader.read_line(&mut line).unwrap() > 0);
        responses.push(serde_json::from_str::<Value>(line.trim()).unwrap());
    }
    drop(stdin);
    let status = child.wait().unwrap();
    assert!(status.success(), "{status}");
    server.join().unwrap();

    // Responses stay in request order even when the second finishes first.
    assert_eq!(responses[0]["id"], 1);
    assert_eq!(responses[0]["result"]["content"][0]["text"], "RESP_first");
    assert_eq!(responses[1]["id"], 2);
    assert_eq!(responses[1]["result"]["content"][0]["text"], "RESP_second");
    let _ = std::fs::remove_file(&socket);
}

#[test]
fn binary_stdio_rejects_oversized_line_and_keeps_serving() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let bin = env!("CARGO_BIN_EXE_navrust");
    let mut child = Command::new(bin)
        .arg("mcp")
        .env("NAVRUST_ROOT", root)
        .env("NAVRUST_AUTO_START", "0")
        .env_remove("NAVRUST_SOCKET")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);

    let huge = "x".repeat(MAX_MCP_LINE_BYTES + 16);
    writeln!(stdin, "{}", huge).unwrap();
    stdin.flush().unwrap();
    let mut line = String::new();
    assert!(reader.read_line(&mut line).unwrap() > 0);
    let err: Value = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(err["error"]["code"], -32600);
    assert!(
        err["error"]["message"]
            .as_str()
            .unwrap()
            .contains("exceeds maximum size"),
        "{err}"
    );

    // The frontend stays usable for the next request.
    writeln!(
        stdin,
        "{}",
        request(2, "server/discover", json!({"_meta": valid_meta()}))
    )
    .unwrap();
    stdin.flush().unwrap();
    line.clear();
    assert!(reader.read_line(&mut line).unwrap() > 0);
    let ok: Value = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(ok["result"]["supportedVersions"], json!(["2026-07-28"]));

    drop(stdin);
    let status = child.wait().unwrap();
    assert!(status.success(), "{status}");
}
