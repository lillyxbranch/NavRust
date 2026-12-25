use super::protocol::handle_request_with_config;
use crate::config::{auto_start_enabled, LoadedConfig};
use crate::core::{socket_path_for, NResult, CODE_DAEMON_DOWN};
use crate::daemon::{daemon_call, probe_daemon, start_detached_with_config};
use crate::event_log;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader};

pub const MAX_MCP_LINE_BYTES: usize = 8 * 1024 * 1024;

enum BoundedLine {
    Line(String),
    TooLong,
    Eof,
    IoError,
}

/// Read one line without allowing an unbounded allocation. If the line exceeds
/// `max_bytes`, consume the rest of the line and return `TooLong`.
async fn read_bounded_line<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> BoundedLine {
    let mut buf: Vec<u8> = Vec::new();
    let mut too_long = false;
    loop {
        let available = match reader.fill_buf().await {
            Ok(b) => b,
            Err(_) => return BoundedLine::IoError,
        };
        if available.is_empty() {
            if buf.is_empty() && !too_long {
                return BoundedLine::Eof;
            }
            break;
        }
        let newline_pos = available.iter().position(|&b| b == b'\n');
        let len = newline_pos.map(|p| p + 1).unwrap_or(available.len());
        let done = newline_pos.is_some();
        if !too_long && buf.len() + len > max_bytes {
            too_long = true;
            buf.clear();
        } else if !too_long {
            buf.extend_from_slice(&available[..len]);
        }
        reader.consume(len);
        if done {
            break;
        }
    }
    if too_long {
        return BoundedLine::TooLong;
    }
    match String::from_utf8(buf) {
        Ok(line) => BoundedLine::Line(line),
        Err(_) => BoundedLine::IoError,
    }
}

async fn write_response_line(stdout: &mut tokio::io::Stdout, resp: &serde_json::Value) -> bool {
    if stdout
        .write_all(format!("{}\n", resp).as_bytes())
        .await
        .is_err()
    {
        return false;
    }
    stdout.flush().await.is_ok()
}

async fn flush_ready_responses(
    pending: &mut BTreeMap<u64, Option<Value>>,
    next_seq: &mut u64,
    stdout: &mut tokio::io::Stdout,
) -> bool {
    while let Some(resp) = pending.remove(next_seq) {
        if let Some(resp) = resp {
            if !write_response_line(stdout, &resp).await {
                return false;
            }
        }
        *next_seq += 1;
    }
    true
}

async fn write_responses(
    mut rx: tokio::sync::mpsc::UnboundedReceiver<(u64, Option<Value>)>,
) -> i32 {
    let mut stdout = tokio::io::stdout();
    let mut pending: BTreeMap<u64, Option<Value>> = BTreeMap::new();
    let mut next_seq = 0u64;
    while let Some((seq, resp)) = rx.recv().await {
        pending.insert(seq, resp);
        if !flush_ready_responses(&mut pending, &mut next_seq, &mut stdout).await {
            return 1;
        }
    }
    0
}

fn auto_start_daemon(
    root: &Path,
    socket: &Path,
    loaded: &LoadedConfig,
    auto_start_lock: &std::sync::Mutex<()>,
) -> Result<(), ()> {
    let _guard = auto_start_lock
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if probe_daemon(root, socket) {
        return Ok(());
    }
    match start_detached_with_config(root.to_path_buf(), &loaded.config) {
        Ok(_) => Ok(()),
        Err(start_err) => {
            event_log!("[navrust mcp] auto-start failed: {start_err}");
            Err(())
        }
    }
}

fn call_with_auto_start(
    root: &Path,
    socket: &Path,
    loaded: &LoadedConfig,
    auto_start_lock: &std::sync::Mutex<()>,
    tool: &str,
    args: &Value,
) -> NResult<String> {
    match daemon_call(root, socket, tool, args) {
        Err(e) if e.code == CODE_DAEMON_DOWN && auto_start_enabled(&loaded.config.daemon) => {
            if auto_start_daemon(root, socket, loaded, auto_start_lock).is_err() {
                return Err(e);
            }
            daemon_call(root, socket, tool, args)
        }
        other => other,
    }
}

fn oversize_response() -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": null,
        "error": {
            "code": -32600,
            "message": format!(
                "request line exceeds maximum size of {} bytes",
                MAX_MCP_LINE_BYTES
            )
        }
    })
}

fn parse_error_response() -> Value {
    json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"parse error"}})
}

fn dispatch_input_line(
    line: &str,
    seq: u64,
    tx: &tokio::sync::mpsc::UnboundedSender<(u64, Option<Value>)>,
    root: &Path,
    socket: &Path,
    loaded: &LoadedConfig,
    auto_start_lock: &Arc<std::sync::Mutex<()>>,
) {
    if line.trim().is_empty() {
        return;
    }
    let req: Value = match serde_json::from_str(line.trim()) {
        Ok(v) => v,
        Err(_) => {
            let _ = tx.send((seq, Some(parse_error_response())));
            return;
        }
    };
    let loaded_c = loaded.clone();
    let root_c = root.to_path_buf();
    let socket_c = socket.to_path_buf();
    let tx_c = tx.clone();
    let auto_start_c = auto_start_lock.clone();
    tokio::task::spawn_blocking(move || {
        let mut call = |tool: &str, args: &Value| {
            call_with_auto_start(&root_c, &socket_c, &loaded_c, &auto_start_c, tool, args)
        };
        let resp = handle_request_with_config(&req, &loaded_c, &mut call);
        let _ = tx_c.send((seq, resp));
    });
}

pub(super) async fn run(root: PathBuf) -> i32 {
    let socket = socket_path_for(&root);
    let loaded = match LoadedConfig::load_with_workspace_root(&root) {
        Ok(loaded) => loaded,
        Err(e) => {
            event_log!("[navrust mcp] {e}");
            return 1;
        }
    };
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<(u64, Option<Value>)>();
    let writer = tokio::spawn(write_responses(rx));
    let auto_start_lock = Arc::new(std::sync::Mutex::new(()));
    let stdin = tokio::io::stdin();
    let mut reader = BufReader::new(stdin);
    let mut seq = 0u64;
    loop {
        match read_bounded_line(&mut reader, MAX_MCP_LINE_BYTES).await {
            BoundedLine::Eof => break,
            BoundedLine::IoError => {
                drop(tx);
                let _ = writer.await;
                return 1;
            }
            BoundedLine::TooLong => {
                let _ = tx.send((seq, Some(oversize_response())));
                seq += 1;
            }
            BoundedLine::Line(line) => {
                dispatch_input_line(&line, seq, &tx, &root, &socket, &loaded, &auto_start_lock);
                seq += 1;
            }
        }
    }
    drop(tx);
    writer.await.unwrap_or(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn bounded_line_reader_rejects_oversize_and_recovers() {
        let data = b"short\n0123456789\nafter\n";
        let mut reader = BufReader::new(&data[..]);
        assert!(matches!(
            read_bounded_line(&mut reader, 8).await,
            BoundedLine::Line(l) if l == "short\n"
        ));
        assert!(matches!(
            read_bounded_line(&mut reader, 8).await,
            BoundedLine::TooLong
        ));
        assert!(matches!(
            read_bounded_line(&mut reader, 8).await,
            BoundedLine::Line(l) if l == "after\n"
        ));
        assert!(matches!(
            read_bounded_line(&mut reader, 8).await,
            BoundedLine::Eof
        ));
    }

    #[tokio::test]
    async fn bounded_line_reader_handles_eof_without_newline_and_invalid_utf8() {
        let data = b"no-newline";
        let mut reader = BufReader::new(&data[..]);
        assert!(matches!(
            read_bounded_line(&mut reader, 64).await,
            BoundedLine::Line(l) if l == "no-newline"
        ));
        let bad = [0xff, b'\n'];
        let mut reader = BufReader::new(&bad[..]);
        assert!(matches!(
            read_bounded_line(&mut reader, 64).await,
            BoundedLine::IoError
        ));
    }
}
