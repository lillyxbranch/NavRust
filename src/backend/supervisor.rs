use super::{timeout_error, BackendPhase, BackendState, Ctx, NResult};
use crate::core::NavError;
use crate::logline;
use racli::backend_status::BackendStatus;
use racli::client::{Client, ClientError};
use std::time::Duration;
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
            .stderr(std::process::Stdio::inherit())
            .kill_on_drop(false);
        match cmd.spawn() {
            Ok(c) => Some(c),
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
            return Err(NavError::backend_failed(format!("racli rpc failed: {e}")));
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

fn snippet(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}
