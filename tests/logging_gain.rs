//! JSONL logging and gain aggregation behavior: record schema, configured
//! logging directory and the `gain` CLI.

mod common;

use common::write;
use navrust::backend::*;
use navrust::config::*;
use navrust::core::*;
use navrust::daemon::{append_log_with_config, build_success_log_record, log_path_for_config};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::process::Command;

struct LogFixture {
    _root_tmp: tempfile::TempDir,
    _custom_base_tmp: tempfile::TempDir,
    root_c: PathBuf,
    cfg_path: PathBuf,
    config: NavConfig,
}

fn log_fixture() -> LogFixture {
    let root_tmp = tempfile::tempdir().unwrap();
    let root_c = canonical(root_tmp.path());
    let custom_base_tmp = tempfile::tempdir().unwrap();
    let custom_base = custom_base_tmp.path().to_path_buf();
    let config = NavConfig {
        logging: LoggingConfig {
            dir: Some(custom_base.to_string_lossy().to_string()),
            ..Default::default()
        },
        ..Default::default()
    };
    let cfg_path = write(
        &root_c,
        "navrust.toml",
        &format!(
            "version = 1\n[logging]\ndir = {:?}\n",
            custom_base.to_string_lossy()
        ),
    );
    LogFixture {
        _root_tmp: root_tmp,
        _custom_base_tmp: custom_base_tmp,
        root_c,
        cfg_path,
        config,
    }
}

fn append_sample_log(fx: &LogFixture) {
    append_log_with_config(
        &fx.root_c,
        &fx.config,
        &json!({
            "ts": "2026-12-24T00:00:00+00:00",
            "tool": "outline",
            "returned_chars": 42,
            "raw_chars": 50,
            "latency_ms": 5
        }),
    );
}

#[test]
fn success_log_record_has_no_session_or_stub_fields() {
    let outcome = ToolOutcome::fresh("total: 1\n".to_string(), false, 9);
    let rec = build_success_log_record("text_search", "needle", &outcome, 7);
    assert_eq!(rec["tool"], "text_search");
    assert_eq!(rec["target"], "needle");
    assert_eq!(rec["raw_chars"], 9);
    assert_eq!(rec["returned_chars"], 9);
    assert_eq!(rec["latency_ms"], 7);
    assert_eq!(rec["truncated"], false);
    assert!(rec.get("session").is_none());
    assert!(rec.get("session_source").is_none());
    assert!(rec.get("stubbed").is_none());
    assert!(rec.get("original_returned_chars").is_none());
    assert!(rec.get("original_raw_chars").is_none());
    assert!(rec.get("changed_since_last_delivery").is_none());
    assert!(rec.get("cache_hit").is_none());
}

#[test]
fn logging_dir_config_is_used_by_daemon() {
    let fx = log_fixture();
    let dir = state_dir_for_config(&fx.root_c, &fx.config);
    assert_eq!(dir, fx._custom_base_tmp.path().join(root_hash(&fx.root_c)));
    assert_eq!(
        log_path_for_config(&fx.root_c, &fx.config).parent(),
        Some(dir.as_path())
    );
    append_sample_log(&fx);
    assert!(log_path_for_config(&fx.root_c, &fx.config).is_file());
}

#[test]
fn gain_binary_reads_logs_and_reports_metrics_and_rejects_session() {
    let fx = log_fixture();
    append_sample_log(&fx);
    let bin = env!("CARGO_BIN_EXE_navrust");
    let output = Command::new(bin)
        .args(["gain", "--format", "json"])
        .current_dir(&fx.root_c)
        .env("NAVRUST_CONFIG", &fx.cfg_path)
        .env("NAVRUST_ROOT", &fx.root_c)
        .env_remove("NAVRUST_SOCKET")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "gain failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let got: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(got["tools"]["outline"]["calls"], 1);
    assert_eq!(got["tools"]["outline"]["returned_chars"], 42);
    assert_eq!(got["root"], json!(fx.root_c.to_string_lossy()));
    for section in [&got["total"], &got["tools"]["outline"]] {
        for removed in [
            "session",
            "session_source",
            "stub_hits",
            "stub_chars_saved",
            "replay_weighted_tokens",
            "replay_weighted_stubbed_tokens",
            "cache_hits",
        ] {
            assert!(
                section.get(removed).is_none(),
                "unexpected {removed}: {got}"
            );
        }
        for kept in [
            "calls",
            "raw_chars",
            "returned_chars",
            "saved_pct",
            "truncations",
            "errors",
            "latency_p50_ms",
            "latency_p95_ms",
        ] {
            assert!(section.get(kept).is_some(), "missing {kept}: {got}");
        }
    }

    // --session is no longer accepted.
    let rejected = Command::new(bin)
        .args(["gain", "--session", "s1"])
        .current_dir(&fx.root_c)
        .env("NAVRUST_CONFIG", &fx.cfg_path)
        .env("NAVRUST_ROOT", &fx.root_c)
        .env_remove("NAVRUST_SOCKET")
        .output()
        .unwrap();
    assert!(!rejected.status.success());
    assert_eq!(rejected.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&rejected.stderr);
    assert!(stderr.contains("--session"), "{stderr}");
    assert!(stderr.contains("USAGE:"), "{stderr}");
}
