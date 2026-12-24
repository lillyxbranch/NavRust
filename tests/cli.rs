//! CLI argument handling behavior for the built `navrust` binary.
//! These never start a real daemon (except invalid-arg paths that must not).

use std::path::Path;
use std::process::{Command, Output};
use std::time::Instant;

fn run_in(dir: &Path, socket: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_navrust"))
        .args(args)
        .current_dir(dir)
        .env("NAVRUST_ROOT", dir)
        .env("NAVRUST_SOCKET", socket)
        .env("NAVRUST_CONFIG", dir.join("missing-config.toml"))
        .output()
        .unwrap()
}

#[test]
fn serve_help_prints_usage_fast_and_does_not_create_socket() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("should-not-exist.sock");
    let start = Instant::now();
    let out = run_in(dir.path(), &socket, &["serve", "--help"]);
    let elapsed = start.elapsed();
    assert!(
        out.status.success(),
        "serve --help failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("USAGE:"), "{stdout}");
    assert!(stdout.contains("navrust serve"), "{stdout}");
    assert!(out.stderr.is_empty());
    assert!(!socket.exists(), "serve --help must not create a socket");
    assert!(
        elapsed.as_secs() < 10,
        "serve --help took too long: {:?}",
        elapsed
    );
    // -h behaves the same.
    let out = run_in(dir.path(), &socket, &["serve", "-h"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out.stdout).contains("USAGE:"));
    assert!(!socket.exists());
}

#[test]
fn serve_unknown_arg_errors_with_name_and_usage_without_socket() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("should-not-exist.sock");
    let out = run_in(dir.path(), &socket, &["serve", "--bogus"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("--bogus"), "{stderr}");
    assert!(stderr.contains("USAGE:"), "{stderr}");
    assert!(!socket.exists(), "serve --bogus must not create a socket");
}

#[test]
fn mcp_help_and_unknown_arg_behave_like_serve() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("should-not-exist.sock");
    let start = Instant::now();
    let out = run_in(dir.path(), &socket, &["mcp", "--help"]);
    assert_eq!(out.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("USAGE:"), "{stdout}");
    assert!(out.stderr.is_empty());
    assert!(!socket.exists());
    assert!(start.elapsed().as_secs() < 10);

    let out = run_in(dir.path(), &socket, &["mcp", "-h"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out.stdout).contains("USAGE:"));

    let out = run_in(dir.path(), &socket, &["mcp", "--bogus"]);
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("--bogus"), "{stderr}");
    assert!(stderr.contains("USAGE:"), "{stderr}");
    assert!(!socket.exists());
}

#[test]
fn call_rejects_more_than_two_args_with_invalid_args_json() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("should-not-exist.sock");
    let out = run_in(dir.path(), &socket, &["call", "outline", "{}", "extra"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("\"code\":\"INVALID_ARGS\""), "{stderr}");
    assert!(stderr.contains("at most 2"), "{stderr}");
    assert!(!socket.exists());
}

#[test]
fn init_and_gain_support_help_and_reject_unknown_flags() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("should-not-exist.sock");

    for args in [
        vec!["init", "--help"],
        vec!["init", "-h"],
        vec!["gain", "--help"],
        vec!["gain", "-h"],
    ] {
        let out = run_in(dir.path(), &socket, &args);
        assert_eq!(out.status.code(), Some(0), "{args:?}");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(stdout.contains("USAGE:"), "{args:?}: {stdout}");
        assert!(out.stderr.is_empty(), "{args:?}");
    }
    assert!(!dir.path().join("navrust.toml").exists());

    let out = run_in(dir.path(), &socket, &["init", "--bogus"]);
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("--bogus"), "{stderr}");
    assert!(stderr.contains("USAGE:"), "{stderr}");

    let out = run_in(dir.path(), &socket, &["gain", "--bogus"]);
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("--bogus"), "{stderr}");
    assert!(stderr.contains("USAGE:"), "{stderr}");

    let out = run_in(dir.path(), &socket, &["gain", "--session", "x"]);
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("--session"), "{stderr}");
}
