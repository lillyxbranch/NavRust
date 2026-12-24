use super::{
    collect_test_ranges, is_workspace_path, outline_extractors, outline_symbol_spans_from_source,
};
use crate::config::{parse_max_chars_with, NavConfig};
use crate::core::{sha256_hex, NResult, NavError, TestGlobs, TestRange, CODE_INDEXING_TIMEOUT};
use ast_grep_core::tree_sitter::LanguageExt;
use ast_grep_language::SupportLang;
use ast_grep_outline::model::OutlineItem;
use racli::client::Client;
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Mutex as TMutex;

pub const BACKEND_CACHE_CAP: usize = 4096;

type TestRangesCache = Arc<TMutex<HashMap<PathBuf, (String, Vec<TestRange>)>>>;
type OutlineSpansCache = Arc<TMutex<HashMap<(String, String), Vec<super::OutlineSymbolSpan>>>>;

/// Daemon-global backend phase, used to log transitions only when the phase
/// changes from the last logged phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendPhase {
    Ready,
    Indexing,
    Connecting,
}

/// Daemon-global backend status transition tracker: logs each phase only
/// when it changes from the last logged phase. Shared across connections.
pub struct StatusLog {
    last: Mutex<Option<BackendPhase>>,
}

impl StatusLog {
    pub fn new() -> Self {
        Self {
            last: Mutex::new(None),
        }
    }

    /// Returns true when `phase` differs from the last logged phase (and
    /// records it). The lock is released before returning; no await is held.
    pub fn should_log(&self, phase: BackendPhase) -> bool {
        let mut guard = self.last.lock().unwrap_or_else(|e| e.into_inner());
        if *guard == Some(phase) {
            false
        } else {
            *guard = Some(phase);
            true
        }
    }
}

impl Default for StatusLog {
    fn default() -> Self {
        Self::new()
    }
}

pub struct BackendState {
    pub root: PathBuf,
    pub config: Arc<NavConfig>,
    pub config_path: Option<PathBuf>,
    pub test_globs: TestGlobs,
    pub racli_bin: PathBuf,
    pub racli_socket: PathBuf,
    pub(crate) child: Arc<TMutex<Option<tokio::process::Child>>>,
    pub(crate) client: Arc<TMutex<Option<Client>>>,
    pub(crate) test_ranges_cache: TestRangesCache,
    pub(crate) outline_spans_cache: OutlineSpansCache,
    pub(crate) status_log: StatusLog,
}

pub(crate) struct Ctx {
    pub(crate) deadline: tokio::time::Instant,
    pub(crate) restarted: bool,
}

impl Ctx {
    pub(crate) fn remaining(&self) -> Duration {
        self.deadline
            .saturating_duration_since(tokio::time::Instant::now())
    }
}

pub(crate) fn timeout_error() -> NavError {
    NavError::new(
        CODE_INDEXING_TIMEOUT,
        "backend was not ready / query timed out within 120s (rust-analyzer may still be indexing)",
        "retry the query; if it persists, check that racli/rust-analyzer is healthy in the workspace root",
    )
}

/// Resolve the racli binary: explicit `NAVRUST_RACLI_BIN` wins, then `racli`
/// found on `PATH`, then the bare `"racli"` fallback.
pub fn resolve_racli_bin(override_value: Option<&str>) -> PathBuf {
    match override_value {
        Some(v) if !v.trim().is_empty() => PathBuf::from(v.trim()),
        _ => which::which("racli").unwrap_or_else(|_| PathBuf::from("racli")),
    }
}

impl BackendState {
    /// Default-config state used by tests and callers that do not load a file.
    pub fn new(root: PathBuf) -> NResult<Self> {
        Self::with_config(root, Arc::new(NavConfig::default()), None)
    }

    /// Build state with a validated config loaded from `navrust.toml`.
    pub fn with_config(
        root: PathBuf,
        config: Arc<NavConfig>,
        config_path: Option<PathBuf>,
    ) -> NResult<Self> {
        let bin = resolve_racli_bin(std::env::var("NAVRUST_RACLI_BIN").ok().as_deref());
        let racli_socket = racli::utils::unix_socket_path_for_dir(&root);
        let test_globs = TestGlobs::from_patterns(&config.grouping.test_globs)
            .map_err(|e| NavError::invalid_args(format!("invalid grouping.test_globs: {e}")))?;
        Ok(Self {
            root,
            config,
            config_path,
            test_globs,
            racli_bin: bin,
            racli_socket,
            child: Arc::new(TMutex::new(None)),
            client: Arc::new(TMutex::new(None)),
            test_ranges_cache: Arc::new(TMutex::new(HashMap::new())),
            outline_spans_cache: Arc::new(TMutex::new(HashMap::new())),
            status_log: StatusLog::new(),
        })
    }

    /// Resolve a tool call's `max_chars` using this workspace's configured
    /// `[budgets] max_chars` / `max_chars_cap` and the 1000-char floor.
    pub fn parse_max_chars(&self, args: &Value) -> NResult<usize> {
        parse_max_chars_with(args, &self.config.budgets)
    }

    /// Content-keyed cache: outline symbol spans per (path, file SHA-256),
    /// daemon-global and reused by diff_context / changes_since. Bounded to
    /// [`BACKEND_CACHE_CAP`] entries (cleared when exceeded).
    pub async fn outline_spans_cached(
        &self,
        path: &str,
        source: &str,
    ) -> NResult<Vec<super::OutlineSymbolSpan>> {
        let key = (path.to_string(), sha256_hex(source));
        {
            let guard = self.outline_spans_cache.lock().await;
            if let Some(spans) = guard.get(&key) {
                return Ok(spans.clone());
            }
        }
        let source_c = source.to_string();
        let path_c = path.to_string();
        let spans = tokio::task::spawn_blocking(move || {
            outline_symbol_spans_from_source(&source_c, &path_c)
        })
        .await
        .map_err(|e| NavError::backend_failed(format!("outline task failed: {e}")))??;
        {
            let mut guard = self.outline_spans_cache.lock().await;
            if guard.len() >= BACKEND_CACHE_CAP {
                guard.clear();
            }
            guard.insert(key, spans.clone());
        }
        Ok(spans)
    }

    /// Test-scope line ranges for one file, cached by file content hash.
    /// Daemon-global; files outside the workspace are never read.
    pub async fn test_ranges_for_path(&self, path: &str) -> Vec<TestRange> {
        if !is_workspace_path(&self.root, path) {
            return Vec::new();
        }
        let abs = {
            let p = Path::new(path);
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                self.root.join(p)
            }
        };
        let abs_read = abs.clone();
        let source = tokio::task::spawn_blocking(move || std::fs::read_to_string(&abs_read).ok())
            .await
            .ok()
            .flatten();
        let Some(source) = source else {
            return Vec::new();
        };
        let hash = sha256_hex(&source);
        {
            let guard = self.test_ranges_cache.lock().await;
            if let Some((cached_hash, ranges)) = guard.get(&abs) {
                if *cached_hash == hash {
                    return ranges.clone();
                }
            }
        }
        let parsed = parse_test_ranges(source).await;
        {
            let mut guard = self.test_ranges_cache.lock().await;
            if guard.len() >= BACKEND_CACHE_CAP {
                guard.clear();
            }
            guard.insert(abs, (hash, parsed.clone()));
        }
        parsed
    }
}

async fn parse_test_ranges(source: String) -> Vec<TestRange> {
    tokio::task::spawn_blocking(move || -> Vec<TestRange> {
        let extractors = match outline_extractors() {
            Ok(e) => e,
            Err(_) => return Vec::new(),
        };
        let grep = SupportLang::Rust.ast_grep(&source);
        let items: Vec<OutlineItem<'_>> = extractors.extract(grep.root()).collect();
        collect_test_ranges(&source, &items)
    })
    .await
    .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::{BackendPhase, BackendState, StatusLog, BACKEND_CACHE_CAP};
    use crate::core::canonical;
    use std::path::PathBuf;

    #[test]
    fn status_log_emits_only_on_transition() {
        let log = StatusLog::new();
        assert!(log.should_log(BackendPhase::Ready), "first ready logs");
        assert!(
            !log.should_log(BackendPhase::Ready),
            "repeat ready is suppressed"
        );
        assert!(
            log.should_log(BackendPhase::Indexing),
            "ready -> indexing logs"
        );
        assert!(
            !log.should_log(BackendPhase::Indexing),
            "repeat indexing is suppressed"
        );
        assert!(
            log.should_log(BackendPhase::Connecting),
            "indexing -> connecting logs"
        );
        assert!(
            !log.should_log(BackendPhase::Connecting),
            "repeat connecting is suppressed"
        );
        assert!(
            log.should_log(BackendPhase::Ready),
            "connecting -> ready logs"
        );
        assert!(
            log.should_log(BackendPhase::Indexing),
            "ready -> indexing logs again"
        );
        assert!(
            log.should_log(BackendPhase::Ready),
            "indexing -> ready logs again"
        );
    }

    #[test]
    fn status_log_is_shared_across_callers() {
        let log = std::sync::Arc::new(StatusLog::new());
        let a = log.clone();
        assert!(a.should_log(BackendPhase::Indexing));
        let b = log.clone();
        assert!(!b.should_log(BackendPhase::Indexing));
    }

    #[tokio::test]
    async fn test_ranges_cache_is_bounded() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("src")).unwrap();
        std::fs::write(
            tmp.path().join("src/lib.rs"),
            "#[cfg(test)]\nmod tests { #[test] fn t() {} }\n",
        )
        .unwrap();
        let state = BackendState::new(canonical(tmp.path())).unwrap();
        {
            let mut cache = state.test_ranges_cache.lock().await;
            for i in 0..BACKEND_CACHE_CAP {
                cache.insert(
                    PathBuf::from(format!("/dummy/{i}.rs")),
                    (String::new(), Vec::new()),
                );
            }
            assert_eq!(cache.len(), BACKEND_CACHE_CAP);
        }
        let ranges = state.test_ranges_for_path("src/lib.rs").await;
        assert!(!ranges.is_empty(), "{ranges:?}");
        let cache = state.test_ranges_cache.lock().await;
        assert!(cache.len() <= BACKEND_CACHE_CAP, "len={}", cache.len());
        assert_eq!(cache.len(), 1);
    }
}

#[cfg(test)]
mod resolve_racli_bin_tests {
    use super::resolve_racli_bin;

    #[test]
    fn racli_bin_override_and_path_fallback() {
        assert_eq!(
            resolve_racli_bin(Some(" /tmp/custom-racli ")),
            std::path::PathBuf::from("/tmp/custom-racli")
        );
        let fallback = resolve_racli_bin(Some("   "));
        assert!(
            fallback.ends_with("racli"),
            "fallback should resolve racli: {}",
            fallback.display()
        );
        assert_eq!(fallback.file_name().and_then(|s| s.to_str()), Some("racli"));
    }
}
