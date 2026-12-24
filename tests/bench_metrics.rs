//! Benchmark metric, scoring and budget behavior over synthetic step outputs.
//! No daemon or target workspace checkout needed.

use navrust::bench::metrics::*;
use navrust::bench::runner::{load_task_file, parse_options};
use std::collections::BTreeMap;
use std::path::PathBuf;

fn step(
    index: usize,
    kind: StepKind,
    stdout: &str,
    stderr: &str,
    exit: i32,
    latency: u64,
    cold: bool,
) -> StepResult {
    StepResult {
        index,
        kind,
        command: format!("cmd-{index}"),
        stdout: stdout.to_string(),
        stderr: stderr.to_string(),
        exit_code: exit,
        latency_ms: latency,
        cold,
    }
}

fn item(label: &str, needle: &str, alternatives: &[&str]) -> ExpectedItem {
    ExpectedItem {
        label: label.to_string(),
        needle: needle.to_string(),
        alternatives: alternatives.iter().map(|s| s.to_string()).collect(),
    }
}

#[test]
fn expected_item_matching_and_missing_labels() {
    let steps = vec![
        step(
            0,
            StepKind::Shell,
            "total: 7 matches in 2 files\ncrates/a/src/lib.rs:10:1: found\n",
            "",
            0,
            5,
            false,
        ),
        step(
            1,
            StepKind::Navrust,
            "src file ok",
            "warning: alternate-format\n",
            0,
            7,
            false,
        ),
    ];
    let expected = vec![
        item("total line", "total: 7 matches", &[]),
        item("path line", "crates/a/src/lib.rs:10", &[]),
        item("alternate in stderr", "never", &["alternate-format"]),
        item("missing item", "does-not-exist", &["also-not-here"]),
    ];
    let m = compute_arm_metrics(&steps, &expected);
    assert_eq!(m.missing_expected, 1);
    assert_eq!(m.missing_items, vec!["missing item".to_string()]);
}

#[test]
fn retrieved_chars_and_estimated_tokens_include_stdout_and_stderr() {
    let steps = vec![step(0, StepKind::Shell, "abcd", "é", 0, 1, false)];
    assert_eq!(steps[0].stdout_chars(), 4);
    assert_eq!(steps[0].stderr_chars(), 1); // chars, not bytes (é is 2 bytes)
    assert_eq!(steps[0].returned_chars(), 5);
    assert_eq!(steps[0].estimated_tokens(), 1.25);
    let m = compute_arm_metrics(&steps, &[]);
    assert_eq!(m.retrieved_chars, 5);
    assert_eq!(m.estimated_tokens, 1.25);
}

#[test]
fn duplicate_chars_normalizes_whitespace_and_counts_repeats() {
    let steps = vec![
        step(
            0,
            StepKind::Shell,
            "  hello   world \nfoo\tbar\n\n",
            "",
            0,
            1,
            false,
        ),
        step(
            1,
            StepKind::Shell,
            "hello world\nextra line\n",
            "",
            0,
            1,
            false,
        ),
        step(2, StepKind::Shell, "foo bar\n", "", 0, 1, false),
    ];
    // "hello world" (11) repeats in step 1, "foo bar" (7) repeats in step 2.
    assert_eq!(duplicate_chars(&steps), 11 + 7);
    assert_eq!(normalize_whitespace("  a\t b  "), "a b");
    let m = compute_arm_metrics(&steps, &[]);
    assert_eq!(m.duplicate_chars, 18);
}

#[test]
fn replay_weighted_tokens_weights_by_subsequent_steps() {
    let steps = vec![
        step(0, StepKind::Shell, &"a".repeat(100), "", 0, 1, false),
        step(1, StepKind::Navrust, &"b".repeat(40), "", 0, 1, false),
        step(2, StepKind::Navrust, &"c".repeat(200), "", 0, 1, false),
    ];
    // est tokens: 25, 10, 50; weights: 3, 2, 1 => 75 + 20 + 50 = 145
    assert_eq!(replay_weighted_tokens(&steps), 145.0);
    let m = compute_arm_metrics(&steps, &[]);
    assert_eq!(m.replay_weighted_tokens, 145.0);
    assert_eq!(m.calls, 3);
    assert_eq!(m.retrieved_chars, 340);
    assert_eq!(m.total_latency_ms, 3);
}

#[test]
fn compute_arm_metrics_reports_warm_latency_excluding_cold_step() {
    let steps = vec![
        step(0, StepKind::Navrust, "cold", "", 0, 9000, true),
        step(1, StepKind::Navrust, "warm", "", 0, 400, false),
        step(2, StepKind::Shell, "shell", "", 0, 250, false),
    ];
    let m = compute_arm_metrics(&steps, &[]);
    assert_eq!(m.max_warm_latency_ms, 400);
    assert_eq!(steps[0].estimated_tokens(), 1.0);
}

#[test]
fn budget_evaluation_is_data_driven_and_reports_failures() {
    let steps = vec![
        step(0, StepKind::Navrust, &"a".repeat(1000), "", 0, 9000, true),
        step(1, StepKind::Navrust, &"b".repeat(500), "", 0, 1500, false),
    ];
    let expected = vec![item("needed", "missing", &[])];
    let m = compute_arm_metrics(&steps, &expected);
    let budget = BudgetSpec {
        require_zero_missing_arms: vec!["navrust_context".to_string()],
        max_chars_ratio_vs_shell: BTreeMap::from([("navrust_context".to_string(), 0.4)]),
        max_warm_latency_ms: Some(1000),
        max_warm_latency_arms: vec!["navrust_context".to_string()],
    };
    // 1500 chars vs shell 1000 => ratio 1.5; missing 1; warm latency 1500 > 1000
    let failures = evaluate_arm_budget("navrust_context", &m, &steps, &budget, Some(1000));
    assert_eq!(failures.len(), 3, "{:?}", failures);
    assert!(failures.iter().any(|f| f.contains("missing_expected=1")));
    assert!(failures.iter().any(|f| f.contains("ratio 1.5000")));
    assert!(failures.iter().any(|f| f.contains("warm latency 1500 ms")));

    // shell ratio only checked for navrust_context; shell arm itself passes
    // (no missing requirement, no ratio entry, no latency arm match, exit 0).
    let shell_steps = vec![step(0, StepKind::Shell, "shell output", "", 0, 50, false)];
    let shell_metrics = compute_arm_metrics(&shell_steps, &expected);
    let shell_failures =
        evaluate_arm_budget("shell", &shell_metrics, &shell_steps, &budget, Some(1000));
    assert!(shell_failures.is_empty(), "{:?}", shell_failures);

    // Non-zero exit code is a budget failure.
    let bad = vec![step(0, StepKind::Shell, "", "boom", 1, 5, false)];
    let bad_metrics = compute_arm_metrics(&bad, &[]);
    let failures = evaluate_arm_budget("shell", &bad_metrics, &bad, &budget, Some(1000));
    assert!(
        failures.iter().any(|f| f.contains("exited with code 1")),
        "{:?}",
        failures
    );
}

#[test]
fn budget_config_merges_defaults_with_task_override() {
    let defaults = BudgetSpec {
        require_zero_missing_arms: vec!["navrust_tools".into(), "navrust_context".into()],
        max_chars_ratio_vs_shell: BTreeMap::from([("navrust_context".into(), 0.4)]),
        max_warm_latency_ms: Some(1000),
        max_warm_latency_arms: vec!["navrust_tools".into(), "navrust_context".into()],
    };
    let cfg = BudgetConfig {
        defaults: defaults.clone(),
        tasks: BTreeMap::from([(
            "special".to_string(),
            BudgetSpec {
                max_chars_ratio_vs_shell: BTreeMap::from([("navrust_context".into(), 0.6)]),
                ..Default::default()
            },
        )]),
    };
    let normal = cfg.for_task("normal");
    assert_eq!(normal, defaults);
    let special = cfg.for_task("special");
    assert_eq!(
        special.require_zero_missing_arms,
        defaults.require_zero_missing_arms
    );
    assert_eq!(special.max_warm_latency_ms, Some(1000));
    assert_eq!(special.max_chars_ratio_vs_shell["navrust_context"], 0.6);
}

#[test]
fn task_file_loading_validates_arms_and_steps() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tasks.json");
    let arm = r#"[{"shell":"echo ok"}]"#;
    let good = format!(
        r#"{{"workspace_head":"abc","tasks":[{{"id":"t","title":"T","question":"Q","expected":[],"arms":{{"shell":{},"navrust_tools":{},"navrust_context":{}}}}}]}}"#,
        arm, arm, arm
    );
    std::fs::write(&path, &good).unwrap();
    let loaded = load_task_file(&path).unwrap();
    assert_eq!(loaded.tasks.len(), 1);
    assert_eq!(loaded.workspace_head, "abc");

    let bad = good.replace(
        r#""navrust_context":[{"shell":"echo ok"}]"#,
        r#""navrust_context":[{"shell":"echo ok","navrust":{"tool":"outline","args":{}}}]"#,
    );
    std::fs::write(&path, bad).unwrap();
    let err = load_task_file(&path).unwrap_err();
    assert!(err.contains("exactly one of `shell` or `navrust`"), "{err}");

    let missing = good.replace(
        r#""navrust_context":[{"shell":"echo ok"}]"#,
        r#""navrust_context":[]"#,
    );
    std::fs::write(&path, missing).unwrap();
    let err = load_task_file(&path).unwrap_err();
    assert!(err.contains("has no steps"), "{err}");
}

#[test]
fn committed_example_tasks_load() {
    let path = std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/bench/tasks.json"));
    let loaded = load_task_file(path).unwrap();
    assert!(!loaded.tasks.is_empty());
    assert!(!loaded.workspace_head.trim().is_empty());
}

#[test]
fn cli_option_parsing() {
    let opts = parse_options(&[
        "--root".into(),
        "/tmp/workspace".into(),
        "--tasks=bench/tasks.json".into(),
        "--reports-dir".into(),
        "/tmp/reports".into(),
        "--navrust-bin".into(),
        "/bin/navrust".into(),
        "--date".into(),
        "2026-12-24".into(),
    ])
    .unwrap();
    assert_eq!(opts.workspace_root, PathBuf::from("/tmp/workspace"));
    assert_eq!(opts.tasks_path, PathBuf::from("bench/tasks.json"));
    assert_eq!(opts.reports_dir, PathBuf::from("/tmp/reports"));
    assert_eq!(opts.navrust_bin, "/bin/navrust");
    assert_eq!(opts.date.as_deref(), Some("2026-12-24"));
    let defaults = parse_options(&[]).unwrap();
    assert_eq!(defaults.workspace_root, PathBuf::from("."));
    assert!(parse_options(&["--bogus".into()]).is_err());
}
