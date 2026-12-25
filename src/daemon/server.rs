use super::lifecycle::{daemon_pid_path, remove_pid_file_if_current, write_pid_file};
use super::log::{append_log_with_config, build_success_log_record, prune_logs_for_config};
use super::protocol::{
    DaemonRequest, DaemonResponse, HandshakeReq, HandshakeResp, PROTOCOL_VERSION,
};
use crate::backend::{execute_tool, BackendState, ToolOutcome};
use crate::config::LoadedConfig;
use crate::core::{resolve_root, socket_path_for, target_summary, NavError, CODE_PROTOCOL_ERROR};
use crate::event_log;
use serde_json::{json, Value};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::unix::SocketAddr;
use tokio::net::UnixListener as TokioUnixListener;
use tokio::net::UnixStream as TokioUnixStream;

async fn read_protocol_line<R: AsyncBufRead + Unpin>(reader: &mut R) -> Option<String> {
    let mut line = String::new();
    match reader.read_line(&mut line).await {
        Ok(0) | Err(_) => None,
        _ => Some(line),
    }
}

async fn write_json_line<W: AsyncWrite + Unpin, T: serde::Serialize>(writer: &mut W, value: &T) {
    let text = format!("{}\n", serde_json::to_string(value).unwrap_or_default());
    let _ = writer.write_all(text.as_bytes()).await;
    let _ = writer.flush().await;
}

fn handshake_error(root: &Path, message: impl Into<String>, hint: &str) -> HandshakeResp {
    HandshakeResp {
        version: PROTOCOL_VERSION,
        root: root.to_string_lossy().into_owned(),
        ok: false,
        error: Some(NavError::new(CODE_PROTOCOL_ERROR, message, hint)),
    }
}

async fn negotiate_handshake<R: AsyncBufRead + Unpin, W: AsyncWrite + Unpin>(
    reader: &mut R,
    writer: &mut W,
    root: &Path,
) -> bool {
    let Some(hs_line) = read_protocol_line(reader).await else {
        return false;
    };
    let hs: HandshakeReq = match serde_json::from_str(hs_line.trim()) {
        Ok(h) => h,
        Err(_) => {
            let resp = handshake_error(
                root,
                "invalid handshake",
                "send {\"version\":1,\"root\":\"...\"} first",
            );
            write_json_line(writer, &resp).await;
            return false;
        }
    };
    if hs.version != PROTOCOL_VERSION {
        let resp = handshake_error(
            root,
            format!("unsupported protocol version {}", hs.version),
            "restart both processes",
        );
        write_json_line(writer, &resp).await;
        return false;
    }
    let resp = HandshakeResp {
        version: PROTOCOL_VERSION,
        root: root.to_string_lossy().into_owned(),
        ok: true,
        error: None,
    };
    write_json_line(writer, &resp).await;
    true
}

enum RequestRead {
    Request(DaemonRequest),
    Closed,
    Invalid(String),
}

async fn read_request<R: AsyncBufRead + Unpin>(reader: &mut R) -> RequestRead {
    let Some(line) = read_protocol_line(reader).await else {
        return RequestRead::Closed;
    };
    if line.trim().is_empty() {
        return RequestRead::Closed;
    }
    match serde_json::from_str(line.trim()) {
        Ok(req) => RequestRead::Request(req),
        Err(e) => RequestRead::Invalid(e.to_string()),
    }
}

async fn write_invalid_request<W: AsyncWrite + Unpin>(writer: &mut W, detail: &str) {
    let dresp = DaemonResponse {
        id: 0,
        ok: false,
        text: None,
        error: Some(NavError::new(
            CODE_PROTOCOL_ERROR,
            format!("invalid request JSON: {detail}"),
            "send a DaemonRequest JSON object",
        )),
    };
    write_json_line(writer, &dresp).await;
}

fn success_response_and_record(
    req: &DaemonRequest,
    summary: &str,
    outcome: &ToolOutcome,
    latency_ms: u64,
) -> (DaemonResponse, Value) {
    let rec = build_success_log_record(&req.tool, summary, outcome, latency_ms);
    let dresp = DaemonResponse {
        id: req.id,
        ok: true,
        text: Some(outcome.text.clone()),
        error: None,
    };
    (dresp, rec)
}

fn error_response_and_record(
    req: &DaemonRequest,
    summary: &str,
    err: NavError,
    raw: usize,
    latency_ms: u64,
) -> (DaemonResponse, Value) {
    let rec = json!({
        "ts": chrono::Utc::now().to_rfc3339(),
        "tool": req.tool,
        "target": summary,
        "raw_chars": raw,
        "returned_chars": 0,
        "truncated": false,
        "latency_ms": latency_ms,
        "error_code": err.code,
    });
    let dresp = DaemonResponse {
        id: req.id,
        ok: false,
        text: None,
        error: Some(err),
    };
    (dresp, rec)
}

async fn execute_request(state: &BackendState, req: &DaemonRequest) -> (DaemonResponse, Value) {
    let start = Instant::now();
    let summary = target_summary(&req.tool, &req.args);
    let result = execute_tool(state, &req.tool, &req.args).await;
    let latency_ms = start.elapsed().as_millis() as u64;
    match result {
        Ok(outcome) => success_response_and_record(req, &summary, &outcome, latency_ms),
        Err((err, raw)) => error_response_and_record(req, &summary, err, raw, latency_ms),
    }
}

async fn handle_connection(stream: TokioUnixStream, state: Arc<BackendState>, root: PathBuf) {
    let (read_half, mut writer) = stream.into_split();
    let mut reader = BufReader::new(read_half);
    if !negotiate_handshake(&mut reader, &mut writer, &root).await {
        return;
    }
    let req = match read_request(&mut reader).await {
        RequestRead::Request(req) => req,
        RequestRead::Closed => return,
        RequestRead::Invalid(e) => {
            write_invalid_request(&mut writer, &e).await;
            return;
        }
    };
    let (dresp, record) = execute_request(&state, &req).await;
    append_log_with_config(&root, state.config.as_ref(), &record);
    write_json_line(&mut writer, &dresp).await;
}

struct ServeSetup {
    root: PathBuf,
    socket: PathBuf,
    pid_path: PathBuf,
    state: Arc<BackendState>,
    listener: TokioUnixListener,
}

async fn prepare_serve(root: PathBuf, loaded: LoadedConfig) -> Result<ServeSetup, String> {
    if let Err(e) = std::env::set_current_dir(&root) {
        return Err(format!(
            "[navrust] cannot chdir to workspace root {}: {e}",
            root.display()
        ));
    }
    let socket = socket_path_for(&root);
    if socket.exists() {
        if UnixStream::connect(&socket).is_ok() {
            return Err(format!(
                "[navrust] a daemon is already running at {} for {}",
                socket.display(),
                root.display()
            ));
        }
        let _ = std::fs::remove_file(&socket);
    }
    prune_logs_for_config(&root, &loaded.config);
    let state = match BackendState::with_config(root.clone(), Arc::new(loaded.config), loaded.path)
    {
        Ok(s) => Arc::new(s),
        Err(e) => return Err(format!("[navrust] {e}")),
    };
    state.ensure_child().await;
    let listener = match TokioUnixListener::bind(&socket) {
        Ok(l) => l,
        Err(e) => {
            return Err(format!(
                "[navrust] cannot bind socket {}: {e}",
                socket.display()
            ))
        }
    };
    event_log!(
        "[navrust] serving root={} socket={} pid={}",
        root.display(),
        socket.display(),
        std::process::id()
    );
    let pid_path = daemon_pid_path(&root, &state.config);
    Ok(ServeSetup {
        root,
        socket,
        pid_path,
        state,
        listener,
    })
}

fn install_signal(
    kind: tokio::signal::unix::SignalKind,
    name: &str,
) -> Result<tokio::signal::unix::Signal, String> {
    tokio::signal::unix::signal(kind)
        .map_err(|e| format!("[navrust] cannot install {name} handler: {e}"))
}

async fn handle_accept(
    accepted: std::io::Result<(TokioUnixStream, SocketAddr)>,
    state: &Arc<BackendState>,
    root: &Path,
) {
    match accepted {
        Ok((stream, _)) => {
            let st = state.clone();
            let r = root.to_path_buf();
            tokio::spawn(async move {
                handle_connection(stream, st, r).await;
            });
        }
        Err(e) => {
            event_log!("[navrust] accept error: {e}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

async fn run_accept_loop(
    listener: TokioUnixListener,
    state: Arc<BackendState>,
    root: PathBuf,
    sigterm: &mut tokio::signal::unix::Signal,
    sigint: &mut tokio::signal::unix::Signal,
) {
    loop {
        tokio::select! {
            _ = sigterm.recv() => { event_log!("[navrust] SIGTERM received"); break; }
            _ = sigint.recv() => { event_log!("[navrust] SIGINT received"); break; }
            accepted = listener.accept() => handle_accept(accepted, &state, &root).await,
        }
    }
}

async fn serve_async(root: PathBuf, loaded: LoadedConfig) -> i32 {
    let setup = match prepare_serve(root, loaded).await {
        Ok(s) => s,
        Err(e) => {
            event_log!("{e}");
            return 1;
        }
    };
    let ServeSetup {
        root,
        socket,
        pid_path,
        state,
        listener,
    } = setup;
    let mut sigterm = match install_signal(tokio::signal::unix::SignalKind::terminate(), "SIGTERM")
    {
        Ok(s) => s,
        Err(e) => {
            event_log!("{e}");
            return 1;
        }
    };
    let mut sigint = match install_signal(tokio::signal::unix::SignalKind::interrupt(), "SIGINT") {
        Ok(s) => s,
        Err(e) => {
            event_log!("{e}");
            return 1;
        }
    };
    if let Err(e) = write_pid_file(&pid_path, std::process::id()) {
        event_log!(
            "[navrust] cannot write pid file {}: {e}",
            pid_path.display()
        );
        return 1;
    }
    run_accept_loop(listener, state.clone(), root, &mut sigterm, &mut sigint).await;
    state.shutdown_child().await;
    let _ = std::fs::remove_file(&socket);
    remove_pid_file_if_current(&pid_path, std::process::id());
    event_log!("[navrust] stopped");
    0
}

pub fn serve() -> i32 {
    serve_with_root(resolve_root())
}

pub fn serve_with_root(root: PathBuf) -> i32 {
    let loaded = match LoadedConfig::load_with_workspace_root(&root) {
        Ok(loaded) => loaded,
        Err(e) => {
            event_log!("[navrust] {e}");
            return 1;
        }
    };
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            event_log!("[navrust] cannot build runtime: {e}");
            return 1;
        }
    };
    rt.block_on(serve_async(root, loaded))
}
