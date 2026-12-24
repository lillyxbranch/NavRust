//! Shared integration-test fixtures and helpers.
//!
//! Each test binary compiles this module separately, so not every helper is
//! used by every test crate.
#![allow(dead_code)]

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Command;

pub fn write(root: &Path, rel: &str, content: &str) -> PathBuf {
    let p = root.join(rel);
    if let Some(parent) = p.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(&p, content).unwrap();
    p
}

pub fn valid_meta() -> Value {
    json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientInfo": {"name": "opencode", "version": "2.5.1"},
        "io.modelcontextprotocol/clientCapabilities": {}
    })
}

pub fn meta_with(key: &str, value: &str) -> Value {
    let mut meta = valid_meta();
    meta[key] = json!(value);
    meta
}

pub fn request(id: i64, method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
}

pub fn run_git(repo: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
}

pub fn read_handshake(reader: &mut BufReader<UnixStream>) -> Value {
    let mut line = String::new();
    assert!(reader.read_line(&mut line).unwrap() > 0);
    serde_json::from_str(line.trim()).unwrap()
}

pub fn write_handshake_ok(writer: &mut UnixStream, handshake: &Value) {
    let resp = json!({
        "version": handshake["version"],
        "root": handshake["root"],
        "ok": true
    });
    writeln!(writer, "{}", resp).unwrap();
    writer.flush().unwrap();
}
