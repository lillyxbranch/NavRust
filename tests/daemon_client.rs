//! Daemon client response and error classification behavior against fake
//! daemon sockets. No rust-analyzer or real daemon needed.

mod common;

use common::{read_handshake, write_handshake_ok};
use navrust::core::*;
use navrust::daemon::daemon_call;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;

#[test]
fn fake_daemon_responds_to_handshake_then_closes_without_response() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("d.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let server = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut writer = stream.try_clone().unwrap();
        let mut reader = BufReader::new(stream);
        let hs = read_handshake(&mut reader);
        write_handshake_ok(&mut writer, &hs);
        // Read the tool request, then close without sending a response.
        let mut line = String::new();
        let _ = reader.read_line(&mut line);
    });

    let root = canonical(dir.path());
    let err = daemon_call(
        &root,
        &socket,
        "symbol_search",
        &json!({"query": "RunConfig"}),
    )
    .unwrap_err();
    assert_eq!(err.code, CODE_DAEMON_NO_RESPONSE);
    assert_ne!(err.code, CODE_DAEMON_DOWN);
    assert!(
        err.message.contains(socket.to_string_lossy().as_ref()),
        "{err}"
    );
    assert!(err.hint.contains("navrust serve"), "{err}");
    assert!(err.hint.contains("stderr"), "{err}");
    server.join().unwrap();
}

#[test]
fn fake_daemon_closes_right_after_reading_handshake() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("d.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let server = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream);
        let _hs = read_handshake(&mut reader);
        // Drop the stream without any handshake response.
    });

    let root = canonical(dir.path());
    let err = daemon_call(
        &root,
        &socket,
        "symbol_search",
        &json!({"query": "RunConfig"}),
    )
    .unwrap_err();
    assert_eq!(err.code, CODE_DAEMON_NO_RESPONSE);
    assert_ne!(err.code, CODE_DAEMON_DOWN);
    assert!(
        err.message.contains(socket.to_string_lossy().as_ref()),
        "{err}"
    );
    server.join().unwrap();
}

#[test]
fn missing_listener_is_daemon_down() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("missing.sock");
    let root = canonical(dir.path());
    let err = daemon_call(
        &root,
        &socket,
        "symbol_search",
        &json!({"query": "RunConfig"}),
    )
    .unwrap_err();
    assert_eq!(err.code, CODE_DAEMON_DOWN);
    assert!(
        err.message.contains(root.to_string_lossy().as_ref()),
        "{err}"
    );
}

#[test]
fn fake_daemon_returns_normal_response_text() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("d.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let server = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut writer = stream.try_clone().unwrap();
        let mut reader = BufReader::new(stream);
        let hs = read_handshake(&mut reader);
        write_handshake_ok(&mut writer, &hs);
        let mut line = String::new();
        assert!(reader.read_line(&mut line).unwrap() > 0);
        let req: Value = serde_json::from_str(line.trim()).unwrap();
        let resp = json!({
            "id": req["id"],
            "ok": true,
            "text": "FAKE_DAEMON_TEXT"
        });
        writeln!(writer, "{}", resp).unwrap();
        writer.flush().unwrap();
    });

    let root = canonical(dir.path());
    let text = daemon_call(
        &root,
        &socket,
        "symbol_search",
        &json!({"query": "RunConfig"}),
    )
    .unwrap();
    assert_eq!(text, "FAKE_DAEMON_TEXT");
    server.join().unwrap();
}
