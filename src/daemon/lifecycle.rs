use super::protocol::{HandshakeReq, HandshakeResp, PROTOCOL_VERSION};
use crate::config::{state_dir_for_config, LoadedConfig, NavConfig};
use crate::core::{canonical, send_sigterm, socket_path_for};
use crate::logline;
use crate::outln;

use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub const DAEMON_START_TIMEOUT: Duration = Duration::from_secs(15);
pub const DAEMON_STOP_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone)]
pub struct DetachedStartInfo {
    pub root: PathBuf,
    pub socket: PathBuf,
    pub pid: u32,
    pub log_path: PathBuf,
}

pub fn daemon_log_path(root: &Path, config: &NavConfig) -> PathBuf {
    state_dir_for_config(root, config).join("daemon.log")
}

pub fn daemon_pid_path(root: &Path, config: &NavConfig) -> PathBuf {
    state_dir_for_config(root, config).join("daemon.pid")
}

pub(super) fn write_pid_file(path: &Path, pid: u32) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, format!("{pid}\n"))
}

fn read_pid_file(path: &Path) -> Option<u32> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

pub(super) fn remove_pid_file_if_current(path: &Path, pid: u32) {
    if let Ok(text) = std::fs::read_to_string(path) {
        if text.trim() == pid.to_string() {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Probe a daemon socket with a real handshake. Returns true only when the
/// server responds with a valid handshake for this workspace root.
pub fn probe_daemon(root: &Path, socket: &Path) -> bool {
    let Ok(mut stream) = UnixStream::connect(socket) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    let Ok(read_stream) = stream.try_clone() else {
        return false;
    };
    let mut reader = BufReader::new(read_stream);
    let hs = HandshakeReq {
        version: PROTOCOL_VERSION,
        root: root.to_string_lossy().into_owned(),
    };
    let Ok(line) = serde_json::to_string(&hs) else {
        return false;
    };
    if writeln!(stream, "{}", line).is_err() || stream.flush().is_err() {
        return false;
    }
    let mut resp_line = String::new();
    if reader.read_line(&mut resp_line).is_err() {
        return false;
    }
    let Ok(resp) = serde_json::from_str::<HandshakeResp>(resp_line.trim()) else {
        return false;
    };
    resp.ok
        && resp.version == PROTOCOL_VERSION
        && canonical(Path::new(&resp.root)) == canonical(root)
}

fn setup_detached_log(root: &Path, config: &NavConfig) -> Result<(PathBuf, File, File), String> {
    let log_path = daemon_log_path(root, config);
    if let Some(parent) = log_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create log dir {}: {e}", parent.display()))?;
    }
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .map_err(|e| format!("cannot open daemon log {}: {e}", log_path.display()))?;
    let log_err = log
        .try_clone()
        .map_err(|e| format!("cannot clone daemon log handle: {e}"))?;
    Ok((log_path, log, log_err))
}

fn spawn_detached_child(
    root: &Path,
    log: File,
    log_err: File,
) -> Result<std::process::Child, String> {
    let exe =
        std::env::current_exe().map_err(|e| format!("cannot determine current executable: {e}"))?;
    let mut cmd = std::process::Command::new(&exe);
    cmd.arg("serve")
        .env("NAVRUST_ROOT", root)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::from(log))
        .stderr(std::process::Stdio::from(log_err));
    // Ignore SIGPIPE semantics are already Rust's default; create a new session
    // so the daemon is detached from the caller's terminal/process group.
    unsafe {
        use std::os::unix::process::CommandExt;
        cmd.pre_exec(|| {
            rustix::process::setsid()
                .map(|_| ())
                .map_err(std::io::Error::from)
        });
    }
    cmd.spawn()
        .map_err(|e| format!("cannot spawn detached daemon: {e}"))
}

fn wait_for_detached(
    root: &Path,
    config: &NavConfig,
    socket: &Path,
    log_path: &Path,
    pid: u32,
    child: &mut std::process::Child,
) -> Result<(), String> {
    let start = Instant::now();
    loop {
        if let Ok(Some(status)) = child.try_wait() {
            remove_pid_file_if_current(&daemon_pid_path(root, config), pid);
            return Err(format!(
                "detached daemon exited early with {status}; see {}",
                log_path.display()
            ));
        }
        if probe_daemon(root, socket) {
            return Ok(());
        }
        if start.elapsed() >= DAEMON_START_TIMEOUT {
            let _ = send_sigterm(pid);
            let _ = child.wait();
            remove_pid_file_if_current(&daemon_pid_path(root, config), pid);
            return Err(format!(
                "timed out after {}s waiting for daemon at {}; see {}",
                DAEMON_START_TIMEOUT.as_secs(),
                socket.display(),
                log_path.display()
            ));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Hand the live detached daemon child to a background thread so a long-lived
/// parent (e.g. the MCP frontend) reaps it when it exits instead of leaving a
/// zombie. Short-lived CLI parents exit immediately and are not blocked.
fn reap_detached_child(mut child: std::process::Child) {
    let spawned = std::thread::Builder::new()
        .name("navrust-daemon-reaper".to_string())
        .spawn(move || {
            let _ = child.wait();
        });
    if spawned.is_err() {
        // Dropping the closure dropped the child, matching the old behavior.
    }
}

/// Spawn the current executable as a detached `serve` in a new session, with
/// output appended to `<state_dir>/daemon.log`, and wait until the socket
/// answers a handshake.
pub fn start_detached_with_config(
    root: PathBuf,
    config: &NavConfig,
) -> Result<DetachedStartInfo, String> {
    let socket = socket_path_for(&root);
    if probe_daemon(&root, &socket) {
        return Err(format!(
            "a daemon is already running at {} for {}",
            socket.display(),
            root.display()
        ));
    }
    let (log_path, log, log_err) = setup_detached_log(&root, config)?;
    let mut child = spawn_detached_child(&root, log, log_err)?;
    let pid = child.id();
    wait_for_detached(&root, config, &socket, &log_path, pid, &mut child)?;
    reap_detached_child(child);
    Ok(DetachedStartInfo {
        root,
        socket,
        pid,
        log_path,
    })
}

fn print_daemon_info(info: &DetachedStartInfo) {
    outln!("root: {}", info.root.display());
    outln!("socket: {}", info.socket.display());
    outln!("pid: {}", info.pid);
    outln!("log: {}", info.log_path.display());
}

pub fn start_detached_with_root(root: PathBuf) -> i32 {
    let loaded = match LoadedConfig::load_with_workspace_root(&root) {
        Ok(loaded) => loaded,
        Err(e) => {
            logline!("[navrust] {e}");
            return 1;
        }
    };
    match start_detached_with_config(root, &loaded.config) {
        Ok(info) => {
            outln!("daemon started");
            print_daemon_info(&info);
            0
        }
        Err(e) => {
            logline!("[navrust] {e}");
            1
        }
    }
}

#[cfg(target_os = "linux")]
fn proc_exists(pid: u32) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
}

#[cfg(not(target_os = "linux"))]
fn proc_exists(pid: u32) -> bool {
    let _ = pid;
    false
}

#[cfg(target_os = "linux")]
fn process_looks_like_navrust(pid: u32) -> bool {
    let Ok(bytes) = std::fs::read(format!("/proc/{pid}/cmdline")) else {
        return false;
    };
    bytes
        .split(|b| *b == 0)
        .filter(|arg| !arg.is_empty())
        .any(|arg| String::from_utf8_lossy(arg).contains("navrust"))
}

#[cfg(not(target_os = "linux"))]
fn process_looks_like_navrust(_pid: u32) -> bool {
    true
}

pub fn stop_with_root(root: PathBuf) -> i32 {
    let loaded = match LoadedConfig::load_with_workspace_root(&root) {
        Ok(loaded) => loaded,
        Err(e) => {
            logline!("[navrust] {e}");
            return 1;
        }
    };
    let socket = socket_path_for(&root);
    let pid_path = daemon_pid_path(&root, &loaded.config);
    let Some(pid) = read_pid_file(&pid_path) else {
        outln!("daemon not running (no pid file at {})", pid_path.display());
        return 1;
    };
    if !process_looks_like_navrust(pid) {
        logline!(
            "[navrust] daemon stop: pid {} does not look like navrust; refusing to signal",
            pid
        );
        return 1;
    }
    if !send_sigterm(pid) {
        remove_pid_file_if_current(&pid_path, pid);
        outln!("daemon not running (pid {} not found)", pid);
        return 1;
    }
    let start = Instant::now();
    loop {
        let socket_gone = !socket.exists();
        let pidfile_gone = !pid_path.exists();
        let process_gone = !proc_exists(pid);
        if (socket_gone && pidfile_gone) || process_gone {
            remove_pid_file_if_current(&pid_path, pid);
            outln!("daemon stopped (pid {})", pid);
            return 0;
        }
        if start.elapsed() >= DAEMON_STOP_TIMEOUT {
            logline!(
                "[navrust] timed out after {}s waiting for daemon pid {} to stop",
                DAEMON_STOP_TIMEOUT.as_secs(),
                pid
            );
            return 1;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

pub fn status_with_root(root: PathBuf) -> i32 {
    let loaded = match LoadedConfig::load_with_workspace_root(&root) {
        Ok(loaded) => loaded,
        Err(e) => {
            logline!("[navrust] {e}");
            return 1;
        }
    };
    let socket = socket_path_for(&root);
    let pid_path = daemon_pid_path(&root, &loaded.config);
    let log_path = daemon_log_path(&root, &loaded.config);
    let running = probe_daemon(&root, &socket);
    let pid = read_pid_file(&pid_path);
    if running {
        outln!("daemon running");
        outln!("root: {}", root.display());
        outln!("socket: {}", socket.display());
        match pid {
            Some(pid) => outln!("pid: {}", pid),
            None => outln!("pid: unknown"),
        }
        outln!("log: {}", log_path.display());
        0
    } else {
        outln!("daemon not running");
        outln!("root: {}", root.display());
        outln!("socket: {}", socket.display());
        match pid {
            Some(pid) => outln!("pid: {} (stale pid file)", pid),
            None => outln!("pid: none"),
        }
        outln!("log: {}", log_path.display());
        1
    }
}
