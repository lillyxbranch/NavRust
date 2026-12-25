//! Detached daemon lifecycle and MCP auto-start behavior using a fake racli
//! script, so no rust-analyzer is needed.

mod common;

use navrust::core::{canonical, root_hash, send_sigterm};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Duration;
use tempfile::TempDir;

struct Scratch {
    _root_dir: TempDir,
    state_home: TempDir,
    root: PathBuf,
    socket: PathBuf,
    state_dir: PathBuf,
    pid_path: PathBuf,
    log_path: PathBuf,
    fake_racli: PathBuf,
}

impl Scratch {
    fn new() -> Self {
        Self::with_fake_racli("#!/bin/sh\nexec sleep 60\n")
    }

    fn with_fake_racli(script: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let state_home = tempfile::tempdir().unwrap();
        let root = canonical(dir.path());
        common::write(&root, "src/lib.rs", "pub fn needle() {}\n");
        let fake_racli = dir.path().join("fake-racli.sh");
        std::fs::write(&fake_racli, script).unwrap();
        let mut perms = std::fs::metadata(&fake_racli).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&fake_racli, perms).unwrap();
        let socket = dir.path().join("daemon.sock");
        let state_dir = state_home.path().join("navrust").join(root_hash(&root));
        let pid_path = state_dir.join("daemon.pid");
        let log_path = state_dir.join("daemon.log");
        Self {
            _root_dir: dir,
            state_home,
            root,
            socket,
            state_dir,
            pid_path,
            log_path,
            fake_racli,
        }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_navrust"));
        cmd.args(args)
            .current_dir(&self.root)
            .env("NAVRUST_ROOT", &self.root)
            .env("NAVRUST_SOCKET", &self.socket)
            .env("NAVRUST_RACLI_BIN", &self.fake_racli)
            .env("XDG_STATE_HOME", self.state_home.path())
            .env("HOME", self.state_home.path())
            .env_remove("NAVRUST_CONFIG")
            .env_remove("NAVRUST_AUTO_START");
        cmd
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    fn mcp(&self, auto_start: Option<&str>) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_navrust"));
        cmd.arg("mcp")
            .current_dir(&self.root)
            .env("NAVRUST_ROOT", &self.root)
            .env("NAVRUST_SOCKET", &self.socket)
            .env("NAVRUST_RACLI_BIN", &self.fake_racli)
            .env("XDG_STATE_HOME", self.state_home.path())
            .env("HOME", self.state_home.path())
            .env_remove("NAVRUST_CONFIG")
            .env_remove("NAVRUST_AUTO_START");
        if let Some(v) = auto_start {
            cmd.env("NAVRUST_AUTO_START", v);
        }
        cmd
    }
}

struct KillGuard(PathBuf);

fn stop_pid(pid: u32) {
    let _ = send_sigterm(pid);
    for _ in 0..50 {
        if !Path::new(&format!("/proc/{pid}")).exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

impl Drop for KillGuard {
    fn drop(&mut self) {
        let Ok(text) = std::fs::read_to_string(&self.0) else {
            return;
        };
        let Ok(pid) = text.trim().parse::<u32>() else {
            return;
        };
        stop_pid(pid);
    }
}

fn tool_call(id: i64, tool: &str, args: Value) -> Value {
    common::request(
        id,
        "tools/call",
        json!({"name": tool, "arguments": args, "_meta": common::valid_meta()}),
    )
}

fn wait_proc_gone(pid: u32) -> bool {
    for _ in 0..100 {
        if !Path::new(&format!("/proc/{pid}")).exists() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

struct McpSession {
    child: std::process::Child,
    stdin: std::process::ChildStdin,
    reader: BufReader<std::process::ChildStdout>,
}

fn spawn_mcp_session(s: &Scratch) -> McpSession {
    let mut child = s
        .mcp(None)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    McpSession {
        child,
        stdin,
        reader: BufReader::new(stdout),
    }
}

fn read_json_line(reader: &mut BufReader<std::process::ChildStdout>) -> Value {
    let mut line = String::new();
    assert!(reader.read_line(&mut line).unwrap() > 0);
    serde_json::from_str(line.trim()).unwrap()
}

fn read_pid(s: &Scratch) -> u32 {
    std::fs::read_to_string(&s.pid_path)
        .unwrap()
        .trim()
        .parse()
        .unwrap()
}

fn assert_serve_detach_started(s: &Scratch) -> u32 {
    let out = s.run(&["serve", "--detach"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("daemon started"), "{stdout}");
    assert!(
        stdout.contains(&format!("root: {}", s.root.display())),
        "{stdout}"
    );
    assert!(
        stdout.contains(&format!("socket: {}", s.socket.display())),
        "{stdout}"
    );
    assert!(stdout.contains("pid: "), "{stdout}");
    assert!(
        stdout.contains(&format!("log: {}", s.log_path.display())),
        "{stdout}"
    );
    assert!(s.socket.exists());
    assert!(s.pid_path.exists());
    assert!(s.log_path.exists());
    read_pid(s)
}

fn assert_daemon_status_running(s: &Scratch, pid: u32) {
    let status = s.run(&["daemon", "status"]);
    assert_eq!(status.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&status.stdout);
    assert!(stdout.contains("daemon running"), "{stdout}");
    assert!(stdout.contains(&format!("pid: {pid}")), "{stdout}");
    assert!(
        stdout.contains(&format!("socket: {}", s.socket.display())),
        "{stdout}"
    );
    assert!(
        stdout.contains(&format!("log: {}", s.log_path.display())),
        "{stdout}"
    );
}

#[test]
fn serve_detach_status_stop_roundtrip() {
    let s = Scratch::new();
    let _guard = KillGuard(s.pid_path.clone());
    let pid = assert_serve_detach_started(&s);
    assert_daemon_status_running(&s, pid);
    let stop = s.run(&["daemon", "stop"]);
    assert_eq!(stop.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&stop.stdout).contains("daemon stopped"));
    assert!(!s.socket.exists());
    assert!(!s.pid_path.exists());
    assert!(wait_proc_gone(pid));
    assert!(!Path::new(&format!("/proc/{pid}")).exists());
    // Stopping when nothing is running reports not running.
    let stop_again = s.run(&["daemon", "stop"]);
    assert_eq!(stop_again.status.code(), Some(1));
    let status = s.run(&["daemon", "status"]);
    assert_eq!(status.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&status.stdout).contains("daemon not running"));
}

#[test]
fn daemon_start_status_stop_roundtrip() {
    let s = Scratch::new();
    let _guard = KillGuard(s.pid_path.clone());

    let start = s.run(&["daemon", "start"]);
    assert_eq!(
        start.status.code(),
        Some(0),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&start.stdout),
        String::from_utf8_lossy(&start.stderr)
    );
    assert!(s.socket.exists());
    assert!(s.pid_path.exists());
    let pid: u32 = std::fs::read_to_string(&s.pid_path)
        .unwrap()
        .trim()
        .parse()
        .unwrap();

    // Starting again while running must fail with the existing message.
    let again = s.run(&["daemon", "start"]);
    assert_eq!(again.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&again.stderr).contains("a daemon is already running"),
        "{}",
        String::from_utf8_lossy(&again.stderr)
    );

    let status = s.run(&["daemon", "status"]);
    assert_eq!(status.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&status.stdout).contains("daemon running"));

    let stop = s.run(&["daemon", "stop"]);
    assert_eq!(stop.status.code(), Some(0));
    assert!(!s.socket.exists());
    assert!(!s.pid_path.exists());
    assert!(wait_proc_gone(pid));
}

#[test]
fn mcp_auto_starts_daemon_once_for_parallel_calls_and_succeeds() {
    let s = Scratch::new();
    let _guard = KillGuard(s.pid_path.clone());
    let mut session = spawn_mcp_session(&s);
    let req1 = tool_call(1, "text_search", json!({"query": "needle"}));
    let req2 = tool_call(2, "text_search", json!({"query": "needle"}));
    writeln!(session.stdin, "{}", req1).unwrap();
    writeln!(session.stdin, "{}", req2).unwrap();
    session.stdin.flush().unwrap();
    let mut responses = Vec::new();
    for _ in 0..2 {
        responses.push(read_json_line(&mut session.reader));
    }
    drop(session.stdin);
    let status = session.child.wait().unwrap();
    assert!(status.success(), "{status}");
    assert_eq!(responses[0]["id"], 1);
    assert_eq!(responses[1]["id"], 2);
    for resp in &responses {
        assert_eq!(resp["result"]["isError"], false, "{resp}");
        let text = resp["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.starts_with("total: 1 matches in 1 files"), "{text}");
    }
    let log = std::fs::read_to_string(&s.log_path).unwrap();
    assert_eq!(
        log.lines()
            .filter(|l| l.contains("[navrust] serving root="))
            .count(),
        1,
        "parallel calls must spawn at most one daemon: {log}"
    );
    assert!(s.socket.exists());
    let stop = s.run(&["daemon", "stop"]);
    assert_eq!(stop.status.code(), Some(0));
    assert!(!s.socket.exists());
}

#[test]
fn mcp_auto_started_daemon_is_reaped_while_mcp_stays_alive() {
    let s = Scratch::new();
    let _guard = KillGuard(s.pid_path.clone());
    let mut session = spawn_mcp_session(&s);
    writeln!(
        session.stdin,
        "{}",
        tool_call(1, "text_search", json!({"query": "needle"}))
    )
    .unwrap();
    session.stdin.flush().unwrap();
    let resp = read_json_line(&mut session.reader);
    assert_eq!(resp["result"]["isError"], false, "{resp}");
    let pid = read_pid(&s);
    assert!(Path::new(&format!("/proc/{pid}")).exists());
    let stop = s.run(&["daemon", "stop"]);
    assert_eq!(
        stop.status.code(),
        Some(0),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&stop.stdout),
        String::from_utf8_lossy(&stop.stderr)
    );
    // The MCP frontend is still alive; the reaper thread must reap the daemon
    // so /proc/<pid> disappears instead of remaining as a zombie.
    assert!(
        wait_proc_gone(pid),
        "daemon pid {pid} remained after stop while MCP was alive"
    );
    assert!(!Path::new(&format!("/proc/{pid}")).exists());
    drop(session.stdin);
    let status = session.child.wait().unwrap();
    assert!(status.success(), "{status}");
}

#[test]
fn mcp_auto_start_disabled_returns_daemon_down_and_creates_nothing() {
    let s = Scratch::new();
    let _guard = KillGuard(s.pid_path.clone());
    let mut child = s
        .mcp(Some("0"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);
    writeln!(
        stdin,
        "{}",
        tool_call(1, "text_search", json!({"query": "needle"}))
    )
    .unwrap();
    stdin.flush().unwrap();
    let mut line = String::new();
    assert!(reader.read_line(&mut line).unwrap() > 0);
    let resp: Value = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(resp["result"]["isError"], true, "{resp}");
    let text = resp["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("DAEMON_DOWN"), "{text}");
    drop(stdin);
    child.wait().unwrap();
    assert!(!s.socket.exists());
    assert!(!s.pid_path.exists());
    assert!(!s.state_dir.join("daemon.log").exists());
}

fn wait_for_log_contains(path: &Path, needle: &str) -> String {
    for _ in 0..100 {
        if let Ok(text) = std::fs::read_to_string(path) {
            if text.contains(needle) {
                return text;
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    std::fs::read_to_string(path).unwrap_or_default()
}

fn is_utc_micros_timestamp(ts: &str) -> bool {
    ts.len() == 27
        && ts.ends_with('Z')
        && ts.as_bytes().get(19) == Some(&b'.')
        && ts[20..26].chars().all(|c| c.is_ascii_digit())
        && chrono::DateTime::parse_from_rfc3339(ts).is_ok()
}

#[test]
fn detached_daemon_log_timestamps_events_and_cleans_racli_stderr() {
    let s = Scratch::with_fake_racli(
        "#!/bin/sh\nprintf '\\033[31mracli hello\\033[0m\\n' >&2\nprintf '2026-12-25T03:50:07.431350Z  WARN notify error: No path was found.\\n' >&2\nexec sleep 60\n",
    );
    let _guard = KillGuard(s.pid_path.clone());

    let out = s.run(&["serve", "--detach"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let _ = wait_for_log_contains(&s.log_path, "[racli] racli hello");

    let stop = s.run(&["daemon", "stop"]);
    assert_eq!(
        stop.status.code(),
        Some(0),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&stop.stdout),
        String::from_utf8_lossy(&stop.stderr)
    );
    assert!(!s.socket.exists());

    let log = std::fs::read_to_string(&s.log_path).unwrap();
    assert!(log.contains("[racli] racli hello"), "{log}");
    assert!(!log.contains('\u{1b}'), "ANSI escape leaked: {log:?}");
    assert!(
        !log.contains("notify error: No path was found."),
        "noise line was not filtered: {log}"
    );
    let serving = log
        .lines()
        .find(|l| l.contains("[navrust] serving root="))
        .unwrap_or_else(|| panic!("missing serving line: {log}"));
    let (ts, _) = serving.split_once(' ').unwrap();
    assert!(
        is_utc_micros_timestamp(ts),
        "serving line must start with UTC microsecond timestamp: {serving}"
    );
}

#[test]
fn mcp_unknown_argument_returns_structured_invalid_args() {
    let s = Scratch::new();
    let _guard = KillGuard(s.pid_path.clone());
    let mut child = s
        .mcp(None)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);
    writeln!(
        stdin,
        "{}",
        tool_call(
            1,
            "text_search",
            json!({"query": "needle", "path": "src/lib.rs"})
        )
    )
    .unwrap();
    stdin.flush().unwrap();
    let mut line = String::new();
    assert!(reader.read_line(&mut line).unwrap() > 0);
    let resp: Value = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(resp["result"]["isError"], true, "{resp}");
    let text = resp["result"]["content"][0]["text"].as_str().unwrap();
    let err: Value = serde_json::from_str(text).unwrap();
    assert_eq!(err["error"]["code"], "INVALID_ARGS", "{err}");
    assert!(
        err["error"]["message"]
            .as_str()
            .unwrap()
            .contains("unknown argument 'path' for text_search"),
        "{err}"
    );
    assert!(
        err["error"]["hint"].as_str().unwrap().contains("use glob"),
        "{err}"
    );
    drop(stdin);
    let status = child.wait().unwrap();
    assert!(status.success(), "{status}");
    let stop = s.run(&["daemon", "stop"]);
    assert_eq!(stop.status.code(), Some(0));
}
