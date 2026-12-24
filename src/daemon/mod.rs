//! Daemon protocol, JSONL logging/retention, client, server and detached
//! lifecycle management.

mod client;
mod lifecycle;
mod log;
mod protocol;
mod server;

pub use client::daemon_call;
pub use lifecycle::{
    daemon_log_path, daemon_pid_path, probe_daemon, start_detached_with_config,
    start_detached_with_root, status_with_root, stop_with_root, DetachedStartInfo,
    DAEMON_START_TIMEOUT, DAEMON_STOP_TIMEOUT,
};
pub use log::{
    append_log_with_config, build_success_log_record, log_path_for_config, prune_logs_for_config,
    prune_old_logs,
};
pub use protocol::{DaemonRequest, DaemonResponse, HandshakeReq, HandshakeResp, PROTOCOL_VERSION};
pub use server::{serve, serve_with_root};
