use super::resolve::{invalid_position_error, is_invalid_position_error};
use super::{timeout_error, BackendPhase, BackendState, Ctx, NResult};
use crate::core::NavError;
use crate::logline;
use racli::backend_status::BackendStatus;
use racli::client::{Client, ClientError};
use std::io::Write;
use std::time::Duration;
use tokio::io::AsyncBufReadExt;
use tokio::process::{Child, Command as TCommand};

enum ReadyState {
    Ready,
    Retry,
}

impl BackendState {
    async fn spawn_child(&self) -> Option<Child> {
        let mut cmd = TCommand::new(&self.racli_bin);
        cmd.arg("server")
            .current_dir(&self.root)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(false);
        match cmd.spawn() {
            Ok(mut c) => {
                if let Some(stderr) = c.stderr.take() {
                    tokio::spawn(forward_racli_stderr(stderr));
                }
                Some(c)
            }
            Err(e) => {
                logline!("[navrust] failed to spawn racli server: {e}");
                None
            }
        }
    }

    pub async fn ensure_child(&self) {
        let mut guard = self.child.lock().await;
        let need = match guard.as_mut() {
            None => true,
            Some(c) => matches!(c.try_wait(), Ok(Some(_)) | Err(_)),
        };
        if !need {
            return;
        }
        *guard = self.spawn_child().await;
        drop(guard);
        *self.client.lock().await = None;
    }

    async fn restart_child(&self) {
        self.shutdown_child().await;
        let spawned = self.spawn_child().await;
        *self.child.lock().await = spawned;
        *self.client.lock().await = None;
    }

    pub async fn shutdown_child(&self) {
        let mut guard = self.child.lock().await;
        let Some(mut child) = guard.take() else {
            return;
        };
        if let Some(pid) = child.id() {
            let _ = crate::core::send_sigterm(pid);
        }
        match tokio::time::timeout(Duration::from_secs(5), child.wait()).await {
            Ok(_) => {}
            Err(_) => {
                let _ = child.kill().await;
                let _ = child.wait().await;
            }
        }
    }

    pub(crate) async fn get_client(&self) -> NResult<Client> {
        let mut guard = self.client.lock().await;
        if let Some(c) = guard.as_ref() {
            return Ok(c.clone());
        }
        let c = Client::new(&self.racli_socket).map_err(|e| {
            NavError::backend_failed(format!(
                "cannot build racli client for {}: {e}",
                self.racli_socket.display()
            ))
        })?;
        *guard = Some(c.clone());
        Ok(c)
    }

    async fn ready_state(&self, client: &Client) -> NResult<ReadyState> {
        let reply = match client.get_version().await {
            Ok(reply) => reply,
            Err(_) => {
                if self.status_log.should_log(BackendPhase::Connecting) {
                    logline!(
                        "[navrust] waiting for racli server at {}",
                        self.racli_socket.display()
                    );
                }
                return Ok(ReadyState::Retry);
            }
        };
        match &reply.backend {
            BackendStatus::Ready => {
                if self.status_log.should_log(BackendPhase::Ready) {
                    logline!("[navrust] racli backend ready");
                }
                Ok(ReadyState::Ready)
            }
            BackendStatus::Unknown => Ok(ReadyState::Ready),
            BackendStatus::Indexing => {
                if self.status_log.should_log(BackendPhase::Indexing) {
                    logline!("[navrust] racli backend indexing; waiting for ready (up to 120s)");
                }
                Ok(ReadyState::Retry)
            }
            BackendStatus::Error(msg) => Err(NavError::backend_failed(format!(
                "rust-analyzer backend reported an error: {}",
                snippet(msg, 400)
            ))),
        }
    }

    /// Poll `GetVersion` until the backend reports Ready (or Unknown from a
    /// server without status metadata), logging status transitions.
    /// Errors only on deadline expiry (INDEXING_TIMEOUT) or BackendStatus::Error.
    pub(crate) async fn wait_ready(&self, ctx: &Ctx) -> NResult<()> {
        let client = self.get_client().await?;
        loop {
            if tokio::time::Instant::now() >= ctx.deadline {
                return Err(timeout_error());
            }
            match self.ready_state(&client).await? {
                ReadyState::Ready => return Ok(()),
                ReadyState::Retry => {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            }
        }
    }

    async fn recover_rpc_error(&self, ctx: &mut Ctx, e: ClientError) -> NResult<()> {
        let deadline_exceeded =
            matches!(&e, ClientError::Status(s) if s.code() == tonic::Code::DeadlineExceeded);
        if deadline_exceeded {
            return Err(timeout_error());
        }
        let transient = matches!(e, ClientError::Transport(_))
            || matches!(&e, ClientError::Status(s) if s.code() == tonic::Code::Unavailable);
        if !transient || ctx.restarted {
            return Err(map_rpc_error(&e));
        }
        ctx.restarted = true;
        logline!("[navrust] racli rpc unavailable ({e}); restarting server once");
        self.restart_child().await;
        Ok(())
    }

    /// One status-aware RPC: wait-ready, call with the query deadline, re-wait
    /// and retry once if the reply still says Indexing; restart the supervised
    /// server once on transport/unavailable failures, then retry once.
    pub(crate) async fn run_rpc<T, Fut, F>(
        &self,
        ctx: &mut Ctx,
        make: F,
    ) -> NResult<racli::client::Reply<T>>
    where
        F: Fn(Client) -> Fut,
        Fut: std::future::Future<Output = Result<racli::client::Reply<T>, ClientError>>,
    {
        for attempt in 0..2 {
            self.wait_ready(ctx).await?;
            let client = self.get_client().await?;
            let remaining = ctx.remaining();
            if remaining.is_zero() {
                return Err(timeout_error());
            }
            let reply = match tokio::time::timeout(remaining, make(client)).await {
                Ok(Ok(reply)) => reply,
                Ok(Err(e)) => {
                    self.recover_rpc_error(ctx, e).await?;
                    continue;
                }
                Err(_) => return Err(timeout_error()),
            };
            match &reply.backend {
                BackendStatus::Error(msg) => {
                    return Err(NavError::backend_failed(format!(
                        "rust-analyzer backend reported an error: {}",
                        snippet(msg, 400)
                    )));
                }
                BackendStatus::Indexing if attempt == 0 => {
                    logline!("[navrust] reply arrived while backend still indexing; re-waiting");
                    continue;
                }
                _ => return Ok(reply),
            }
        }
        Err(timeout_error())
    }
}

pub(crate) fn should_forward_racli_stderr_line(line: &str) -> bool {
    !line
        .trim_end()
        .ends_with("WARN notify error: No path was found.")
}

async fn forward_racli_stderr(stderr: tokio::process::ChildStderr) {
    let mut reader = tokio::io::BufReader::new(stderr);
    let mut buf: Vec<u8> = Vec::new();
    loop {
        buf.clear();
        match reader.read_until(b'\n', &mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                if !should_forward_racli_stderr_line(&String::from_utf8_lossy(&buf)) {
                    continue;
                }
                let stderr = std::io::stderr();
                let mut lock = stderr.lock();
                let _ = lock.write_all(&buf);
                let _ = lock.flush();
            }
        }
    }
}

pub(crate) fn map_rpc_error(e: &ClientError) -> NavError {
    if let ClientError::Status(status) = e {
        if status.code() == tonic::Code::Internal && is_invalid_position_error(status.message()) {
            return invalid_position_error(status.message());
        }
    }
    NavError::backend_failed(format!(
        "racli rpc failed: {}",
        snippet(&e.to_string(), 400)
    ))
}

fn snippet(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

#[cfg(test)]
mod tests {
    use super::{map_rpc_error, should_forward_racli_stderr_line};
    use crate::core::{CODE_BACKEND_FAILED, CODE_INVALID_TARGET};
    use racli::client::ClientError;

    #[test]
    fn racli_stderr_filter_drops_only_benign_notify_noise() {
        assert!(!should_forward_racli_stderr_line(
            "2026-12-25T02:46:26.859228263+05:30  WARN notify error: No path was found."
        ));
        assert!(!should_forward_racli_stderr_line(
            "WARN notify error: No path was found.\n"
        ));
        assert!(should_forward_racli_stderr_line(
            "2026-12-25T02:46:26+05:30  WARN notify error: No path was found. about [/tmp/x]"
        ));
        assert!(should_forward_racli_stderr_line(
            "2026-12-25T02:46:26+05:30 ERROR notify error: No path was found."
        ));
        assert!(should_forward_racli_stderr_line(
            "2026-12-25T02:46:26+05:30  WARN something else"
        ));
    }

    #[test]
    fn invalid_offset_status_maps_to_invalid_target() {
        let status = tonic::Status::internal(
            "jsonrpsee error: ErrorObject { code: InternalError, message: \"Invalid offset LineCol { line: 999998, col: 0 } (line index length: 303606)\", data: None }",
        );
        let err = map_rpc_error(&ClientError::Status(status));
        assert_eq!(err.code, CODE_INVALID_TARGET);
        assert!(err.message.starts_with("position is out of range: "));
        assert!(err.message.contains("Invalid offset"));
        assert!(!err.message.to_lowercase().contains("jsonrpsee"));
        assert!(!err.message.to_lowercase().contains("errorobject"));
        assert!(err.hint.contains("symbol target"));
    }

    #[test]
    fn invalid_position_status_is_detected_case_insensitively() {
        for msg in ["Invalid Position at line 4", "LINE INDEX LENGTH: 10"] {
            let err = map_rpc_error(&ClientError::Status(tonic::Status::internal(msg)));
            assert_eq!(err.code, CODE_INVALID_TARGET);
        }
    }

    #[test]
    fn generic_rpc_error_is_bounded() {
        let status = tonic::Status::internal(format!("backend exploded: {}", "y".repeat(900)));
        let err = map_rpc_error(&ClientError::Status(status));
        assert_eq!(err.code, CODE_BACKEND_FAILED);
        assert!(err.message.starts_with("racli rpc failed: "));
        assert_eq!(
            err.message.chars().count(),
            "racli rpc failed: ".len() + 400
        );
    }
}
