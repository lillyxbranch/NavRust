use crate::backend::ToolOutcome;
use crate::config::{state_dir_for_config, NavConfig};
use crate::event_log;
use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

static LOG_APPEND_LOCK: Mutex<()> = Mutex::new(());
static LAST_PRUNE: Mutex<Option<(PathBuf, chrono::NaiveDate)>> = Mutex::new(None);

/// Delete `YYYY-MM-DD.jsonl` files older than `retention_days` from `state_dir`.
/// `retention_days <= 0` keeps everything. Other files and directories are
/// never touched. Returns the number of deleted files.
pub fn prune_old_logs(state_dir: &Path, retention_days: i64, today: chrono::NaiveDate) -> usize {
    if retention_days <= 0 {
        return 0;
    }
    let cutoff = today - chrono::Duration::days(retention_days);
    let entries = match std::fs::read_dir(state_dir) {
        Ok(e) => e,
        Err(_) => return 0,
    };
    let mut deleted = 0usize;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Some(stem) = name.strip_suffix(".jsonl") else {
            continue;
        };
        let Ok(date) = chrono::NaiveDate::parse_from_str(stem, "%Y-%m-%d") else {
            continue;
        };
        if date.format("%Y-%m-%d").to_string() != stem {
            continue;
        }
        if date < cutoff && std::fs::remove_file(&path).is_ok() {
            deleted += 1;
        }
    }
    deleted
}

/// Prune logs for a workspace config at daemon startup and mark today pruned.
pub fn prune_logs_for_config(root: &Path, config: &NavConfig) -> usize {
    let state_dir = state_dir_for_config(root, config);
    let today = chrono::Local::now().date_naive();
    let deleted = prune_old_logs(&state_dir, config.logging.retention_days, today);
    let mut guard = LAST_PRUNE.lock().unwrap_or_else(|e| e.into_inner());
    *guard = Some((state_dir, today));
    deleted
}

fn maybe_prune_logs_on_rollover(state_dir: &Path, retention_days: i64) {
    let today = chrono::Local::now().date_naive();
    let mut guard = LAST_PRUNE.lock().unwrap_or_else(|e| e.into_inner());
    if guard
        .as_ref()
        .is_some_and(|(dir, day)| dir == state_dir && *day == today)
    {
        return;
    }
    let _ = prune_old_logs(state_dir, retention_days, today);
    *guard = Some((state_dir.to_path_buf(), today));
}

pub fn log_path_for_config(root: &Path, config: &NavConfig) -> PathBuf {
    let date = chrono::Local::now().format("%Y-%m-%d").to_string();
    state_dir_for_config(root, config).join(format!("{}.jsonl", date))
}
pub fn append_log_with_config(root: &Path, config: &NavConfig, record: &Value) {
    let state_dir = state_dir_for_config(root, config);
    let date = chrono::Local::now().format("%Y-%m-%d").to_string();
    let path = state_dir.join(format!("{}.jsonl", date));
    if let Err(e) = std::fs::create_dir_all(&state_dir) {
        event_log!("[navrust] cannot create log dir: {e}");
        return;
    }
    let mut line = match serde_json::to_string(record) {
        Ok(s) => s,
        Err(_) => return,
    };
    line.push('\n');
    let write_result = {
        let _guard = LOG_APPEND_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .and_then(|mut f| f.write_all(line.as_bytes()))
    };
    match write_result {
        Ok(()) => maybe_prune_logs_on_rollover(&state_dir, config.logging.retention_days),
        Err(e) => event_log!("[navrust] cannot write log {}: {e}", path.display()),
    }
}

/// Build the JSONL record for a successful tool call with per-call
/// navigation/logging fields.
pub fn build_success_log_record(
    tool: &str,
    summary: &str,
    outcome: &ToolOutcome,
    latency_ms: u64,
) -> Value {
    let returned = outcome.text.chars().count() as u64;
    json!({
        "ts": chrono::Utc::now().to_rfc3339(),
        "tool": tool,
        "target": summary,
        "raw_chars": outcome.raw_chars,
        "returned_chars": returned,
        "truncated": outcome.truncated,
        "latency_ms": latency_ms,
        "error_code": Value::Null,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::canonical;

    #[test]
    fn prune_old_logs_removes_only_expired_dated_jsonl_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for name in [
            "2026-11-23.jsonl",
            "2026-11-24.jsonl",
            "2026-12-24.jsonl",
            "daemon.log",
            "daemon.pid",
            "notes.txt",
            "2026-1-1.jsonl",
            "2026-13-99.jsonl",
        ] {
            std::fs::write(root.join(name), "x\n").unwrap();
        }
        std::fs::create_dir(root.join("2020-01-01.jsonl")).unwrap();
        let today = chrono::NaiveDate::from_ymd_opt(2026, 12, 24).unwrap();
        let deleted = prune_old_logs(root, 30, today);
        assert_eq!(deleted, 1);
        assert!(!root.join("2026-11-23.jsonl").exists());
        for name in [
            "2026-11-24.jsonl",
            "2026-12-24.jsonl",
            "daemon.log",
            "daemon.pid",
            "notes.txt",
            "2026-1-1.jsonl",
            "2026-13-99.jsonl",
        ] {
            assert!(root.join(name).exists(), "should keep {name}");
        }
        assert!(root.join("2020-01-01.jsonl").is_dir());
    }

    fn append_worker(root: &std::path::Path, config: &std::sync::Arc<NavConfig>, t: i32) {
        for i in 0..25 {
            let rec = json!({
                "ts": "2026-12-24T00:00:00+00:00",
                "tool": format!("tool_{t}"),
                "target": format!("target_{i}"),
                "returned_chars": 10 + i,
                "raw_chars": 20 + i,
                "latency_ms": 1
            });
            append_log_with_config(root, config, &rec);
        }
    }

    #[test]
    fn concurrent_append_writes_complete_jsonl_lines() {
        let root_dir = tempfile::tempdir().unwrap();
        let log_dir = tempfile::tempdir().unwrap();
        let root = canonical(root_dir.path());
        let mut config = NavConfig::default();
        config.logging.dir = Some(log_dir.path().to_string_lossy().to_string());
        let config = std::sync::Arc::new(config);
        let mut handles = Vec::new();
        for t in 0..8 {
            let root = root.clone();
            let config = config.clone();
            handles.push(std::thread::spawn(move || append_worker(&root, &config, t)));
        }
        for h in handles {
            h.join().unwrap();
        }
        let path = log_path_for_config(&root, &config);
        let content = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = content.lines().collect();
        assert_eq!(lines.len(), 200);
        for line in lines {
            let parsed: Value = serde_json::from_str(line).unwrap();
            assert!(parsed["tool"].as_str().unwrap().starts_with("tool_"));
        }
    }

    #[test]
    fn prune_retention_zero_keeps_everything() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("2000-01-01.jsonl"), "x\n").unwrap();
        let today = chrono::NaiveDate::from_ymd_opt(2026, 12, 24).unwrap();
        assert_eq!(prune_old_logs(root, 0, today), 0);
        assert!(root.join("2000-01-01.jsonl").exists());
    }
}
