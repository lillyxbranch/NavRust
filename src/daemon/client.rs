use super::protocol::{
    DaemonRequest, DaemonResponse, HandshakeReq, HandshakeResp, PROTOCOL_VERSION,
};
use crate::core::{canonical, NResult, NavError, CODE_PROTOCOL_ERROR, CODE_ROOT_MISMATCH};
use serde_json::Value;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

fn connect_stream(root: &Path, socket: &Path) -> NResult<UnixStream> {
    let stream = UnixStream::connect(socket).map_err(|_| NavError::daemon_down(root))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(300)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
    Ok(stream)
}

fn clone_reader(stream: &UnixStream, socket: &Path) -> NResult<BufReader<UnixStream>> {
    stream
        .try_clone()
        .map(BufReader::new)
        .map_err(|_| NavError::daemon_no_response(socket))
}

fn read_response_line(reader: &mut BufReader<UnixStream>, socket: &Path) -> NResult<String> {
    let mut line = String::new();
    reader
        .read_line(&mut line)
        .map_err(|_| NavError::daemon_no_response(socket))?;
    if line.trim().is_empty() {
        return Err(NavError::daemon_no_response(socket));
    }
    Ok(line)
}

fn protocol_error(message: impl Into<String>, hint: &str) -> NavError {
    NavError::new(CODE_PROTOCOL_ERROR, message, hint)
}

fn check_handshake(hs_resp: HandshakeResp, root: &Path, socket: &Path) -> NResult<()> {
    if hs_resp.version != PROTOCOL_VERSION {
        return Err(protocol_error(
            format!(
                "daemon protocol version {} does not match client version {}",
                hs_resp.version, PROTOCOL_VERSION
            ),
            "restart `navrust serve` in the workspace root",
        ));
    }
    let daemon_root = canonical(Path::new(&hs_resp.root));
    if daemon_root != canonical(root) {
        return Err(NavError::new(
            CODE_ROOT_MISMATCH,
            format!(
                "workspace root mismatch: this process resolved {} but the daemon serves {}",
                root.display(),
                hs_resp.root
            ),
            format!(
                "start `navrust serve` in the workspace root ({})",
                root.display()
            ),
        ));
    }
    if !hs_resp.ok {
        if let Some(e) = hs_resp.error {
            return Err(e);
        }
        return Err(NavError::daemon_no_response(socket));
    }
    Ok(())
}

fn daemon_handshake(
    stream: &mut UnixStream,
    reader: &mut BufReader<UnixStream>,
    root: &Path,
    socket: &Path,
) -> NResult<()> {
    let hs = HandshakeReq {
        version: PROTOCOL_VERSION,
        root: root.to_string_lossy().into_owned(),
    };
    let hs_line = serde_json::to_string(&hs).map_err(|e| {
        NavError::new(
            CODE_PROTOCOL_ERROR,
            e.to_string(),
            "internal protocol error",
        )
    })?;
    writeln!(stream, "{}", hs_line).map_err(|_| NavError::daemon_no_response(socket))?;
    let resp_line = read_response_line(reader, socket)?;
    let hs_resp: HandshakeResp = serde_json::from_str(resp_line.trim()).map_err(|_| {
        protocol_error(
            "daemon handshake was not valid JSON",
            "restart `navrust serve` in the workspace root",
        )
    })?;
    check_handshake(hs_resp, root, socket)
}

fn daemon_request(
    stream: &mut UnixStream,
    reader: &mut BufReader<UnixStream>,
    socket: &Path,
    tool: &str,
    args: &Value,
) -> NResult<DaemonResponse> {
    let req = DaemonRequest {
        id: 1,
        tool: tool.to_string(),
        args: args.clone(),
    };
    let req_line = serde_json::to_string(&req).unwrap_or_default();
    writeln!(stream, "{}", req_line).map_err(|_| NavError::daemon_no_response(socket))?;
    let line = read_response_line(reader, socket)?;
    serde_json::from_str(line.trim()).map_err(|_| {
        protocol_error(
            "daemon response was not valid JSON",
            "restart `navrust serve` in the workspace root",
        )
    })
}

fn response_text(resp: DaemonResponse) -> NResult<String> {
    if resp.ok {
        Ok(resp.text.unwrap_or_default())
    } else {
        Err(resp
            .error
            .unwrap_or_else(|| NavError::backend_failed("daemon returned an unspecified error")))
    }
}

/// Send one tool call to the daemon over its unix socket.
pub fn daemon_call(root: &Path, socket: &Path, tool: &str, args: &Value) -> NResult<String> {
    let mut stream = connect_stream(root, socket)?;
    let mut reader = clone_reader(&stream, socket)?;
    daemon_handshake(&mut stream, &mut reader, root, socket)?;
    let resp = daemon_request(&mut stream, &mut reader, socket, tool, args)?;
    response_text(resp)
}
