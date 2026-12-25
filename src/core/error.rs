use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::Path;

pub const CODE_AMBIGUOUS: &str = "AMBIGUOUS";
pub const CODE_NOT_FOUND: &str = "NOT_FOUND";
pub const CODE_INVALID_TARGET: &str = "INVALID_TARGET";
pub const CODE_INVALID_ARGS: &str = "INVALID_ARGS";
pub const CODE_INVALID_CURSOR: &str = "INVALID_CURSOR";
pub const CODE_STALE_CURSOR: &str = "STALE_CURSOR";
pub const CODE_DAEMON_DOWN: &str = "DAEMON_DOWN";
pub const CODE_DAEMON_NO_RESPONSE: &str = "DAEMON_NO_RESPONSE";
pub const CODE_ROOT_MISMATCH: &str = "ROOT_MISMATCH";
pub const CODE_BACKEND_FAILED: &str = "BACKEND_FAILED";
pub const CODE_INDEXING_TIMEOUT: &str = "INDEXING_TIMEOUT";
pub const CODE_PROTOCOL_ERROR: &str = "PROTOCOL_ERROR";
pub const CODE_TOOL_DISABLED: &str = "TOOL_DISABLED";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NavError {
    pub code: String,
    pub message: String,
    pub hint: String,
}
impl NavError {
    pub fn new(code: &str, message: impl Into<String>, hint: impl Into<String>) -> Self {
        Self {
            code: code.to_string(),
            message: message.into(),
            hint: hint.into(),
        }
    }
    pub fn invalid_target(msg: impl Into<String>) -> Self {
        Self::new(CODE_INVALID_TARGET, msg, "target must be {\"symbol\":\"...\"} xor {\"path\":\"...\",\"line\":1,\"character\":1} (1-based line/character); kind/glob may accompany either form")
    }
    pub fn invalid_args(msg: impl Into<String>) -> Self {
        Self::new(
            CODE_INVALID_ARGS,
            msg,
            "check the tool arguments against the tool schema",
        )
    }
    pub fn not_found(msg: impl Into<String>) -> Self {
        Self::new(
            CODE_NOT_FOUND,
            msg,
            "check the spelling, or use symbol_search to find candidates",
        )
    }
    pub fn backend_failed(msg: impl Into<String>) -> Self {
        Self::new(
            CODE_BACKEND_FAILED,
            msg,
            "the backend (racli/ast-grep) failed; retry, or check it runs in the workspace root",
        )
    }
    pub fn daemon_down(root: &Path) -> Self {
        Self::new(
            CODE_DAEMON_DOWN,
            format!(
                "navrust daemon is not reachable for workspace {}",
                root.display()
            ),
            format!(
                "start it with `navrust serve` in the workspace root ({})",
                root.display()
            ),
        )
    }
    pub fn daemon_no_response(socket: &Path) -> Self {
        Self::new(
            CODE_DAEMON_NO_RESPONSE,
            format!(
                "navrust daemon accepted the connection at {} but closed it without a response",
                socket.display()
            ),
            format!(
                "check the daemon's stderr/log; a closed stdout/stderr pipe can break a running daemon. Restart it with `navrust serve` (for socket {})",
                socket.display()
            ),
        )
    }
    pub fn stale_cursor(msg: impl Into<String>) -> Self {
        Self::new(CODE_STALE_CURSOR, msg, "re-run the query without a cursor")
    }
    pub fn to_value(&self) -> Value {
        json!({"error": {"code": self.code, "message": self.message, "hint": self.hint}})
    }
}
impl std::fmt::Display for NavError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}
impl std::error::Error for NavError {}
pub type NResult<T> = Result<T, NavError>;

#[cfg(test)]
mod tests {
    use super::NavError;

    #[test]
    fn invalid_target_hint_uses_generic_example() {
        let err = NavError::invalid_target("bad target");
        assert!(err.hint.contains("\"line\":1,\"character\":1"));
        assert!(!err.hint.contains("3156"));
    }
}
