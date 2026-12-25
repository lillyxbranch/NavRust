//! Runtime configuration behavior: disabled tools, custom grouping globs,
//! outline defaults, max_chars budgets, git-base changes_since and the init CLI.

mod common;

use common::{request, run_git, valid_meta, write};
use navrust::backend::*;
use navrust::config::*;
use navrust::core::*;
use navrust::mcp::*;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;

fn loaded(config: NavConfig, path: Option<PathBuf>) -> LoadedConfig {
    LoadedConfig { config, path }
}

async fn outline_text(state: &BackendState, args: Value) -> String {
    execute_tool(state, "outline", &args).await.unwrap().text
}

#[tokio::test]
async fn repeated_tool_calls_always_return_fresh_content() {
    let root_tmp = tempfile::tempdir().unwrap();
    let root = root_tmp.path().to_path_buf();
    write(&root, "src/lib.rs", "pub fn needle() {}\n");
    let state = BackendState::new(root).unwrap();
    let args = json!({"query": "needle"});

    let first = execute_tool(&state, "text_search", &args).await.unwrap();
    let second = execute_tool(&state, "text_search", &args).await.unwrap();
    assert!(first.text.starts_with("total: 1 matches in 1 files"));
    assert!(!first.truncated);
    assert_eq!(second.text, first.text);
    assert!(!second.truncated);
    assert_eq!(second.raw_chars, first.raw_chars);
}

fn assert_tools_list_hides_disabled(resp: &Value) {
    let names: Vec<&str> = resp["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(names.len(), 13, "{names:?}");
    assert!(!names.contains(&"impact"));
    assert!(!names.contains(&"diff_context"));
    assert!(names.contains(&"outline"));
}

fn assert_disabled_call_rejected(resp: &Value, cfg_path: &std::path::Path) {
    let result = &resp["result"];
    assert_eq!(result["resultType"], "complete");
    assert_eq!(result["isError"], true);
    let text = result["content"][0]["text"].as_str().unwrap();
    let err: Value = serde_json::from_str(text).unwrap();
    assert_eq!(err["error"]["code"], CODE_TOOL_DISABLED);
    let msg = err["error"]["message"].as_str().unwrap();
    assert!(msg.contains("impact"), "{msg}");
    assert!(msg.contains("disabled in navrust.toml"), "{msg}");
    let hint = err["error"]["hint"].as_str().unwrap();
    assert!(hint.contains(cfg_path.to_string_lossy().as_ref()), "{hint}");
}

async fn assert_daemon_rejects_disabled(root: PathBuf, config: NavConfig, cfg_path: PathBuf) {
    let state = BackendState::with_config(root, Arc::new(config), Some(cfg_path)).unwrap();
    let (err, raw) = match execute_tool(&state, "impact", &json!({"target": {"symbol": "x"}})).await
    {
        Ok(_) => panic!("expected disabled tool error"),
        Err(e) => e,
    };
    assert_eq!(raw, 0);
    assert_eq!(err.code, CODE_TOOL_DISABLED);
    assert!(err.message.contains("impact"));
    assert!(err.message.contains("disabled in navrust.toml"));
}

#[tokio::test]
async fn disabled_tool_hidden_from_tools_list_and_rejected() {
    let root_tmp = tempfile::tempdir().unwrap();
    let root = root_tmp.path().to_path_buf();
    let cfg_path = root.join("navrust.toml");
    write(
        &root,
        "navrust.toml",
        "version = 1\n[tools]\ndisabled = [\"impact\", \"diff_context\"]\n",
    );
    let mut config = NavConfig::default();
    config.tools.disabled = vec!["impact".to_string(), "diff_context".to_string()];
    let loaded_cfg = loaded(config.clone(), Some(cfg_path.clone()));

    let mut called = false;
    let mut call = |_tool: &str, _args: &Value| {
        called = true;
        Ok("should not be called".to_string())
    };

    let resp = handle_request_with_config(
        &request(1, "tools/list", json!({"_meta": valid_meta()})),
        &loaded_cfg,
        &mut call,
    )
    .unwrap();
    assert_tools_list_hides_disabled(&resp);

    let resp = handle_request_with_config(
        &request(
            2,
            "tools/call",
            json!({
                "name": "impact",
                "arguments": {"target": {"symbol": "x"}},
                "_meta": valid_meta()
            }),
        ),
        &loaded_cfg,
        &mut call,
    )
    .unwrap();
    assert!(!called);
    assert_disabled_call_rejected(&resp, &cfg_path);
    assert_daemon_rejects_disabled(root, config, cfg_path).await;
}

fn many_function_source() -> String {
    (0..300)
        .map(|i| format!("pub fn f{i}() {{}}"))
        .collect::<Vec<_>>()
        .join("\n")
        + "\n"
}

#[tokio::test]
async fn custom_max_chars_default_and_cap_apply_to_shaped_output() {
    let root_tmp = tempfile::tempdir().unwrap();
    let root = root_tmp.path().to_path_buf();
    write(&root, "src/lib.rs", &many_function_source());
    let mut config = NavConfig::default();
    config.budgets.max_chars = 1500;
    config.budgets.max_chars_cap = 2500;
    let state = BackendState::with_config(root, Arc::new(config), None).unwrap();
    assert_eq!(state.parse_max_chars(&json!({})).unwrap(), 1500);
    assert_eq!(
        state.parse_max_chars(&json!({"max_chars": 5})).unwrap(),
        1000
    );
    assert_eq!(
        state
            .parse_max_chars(&json!({"max_chars": 999999}))
            .unwrap(),
        2500
    );
    assert_eq!(
        state.parse_max_chars(&json!({"max_chars": 2000})).unwrap(),
        2000
    );
    let out_default = execute_tool(&state, "outline", &json!({"path": "src/lib.rs"}))
        .await
        .unwrap();
    let n_default = out_default.text.chars().count();
    assert!(n_default <= 1500, "default outline chars {n_default}");
    assert!(out_default.text.contains("truncated: true"));
    assert!(out_default.text.contains("cursor: "));
    let out_cap = execute_tool(
        &state,
        "outline",
        &json!({"path": "src/lib.rs", "max_chars": 999999}),
    )
    .await
    .unwrap();
    let n_cap = out_cap.text.chars().count();
    assert!(n_cap <= 2500, "capped outline chars {n_cap}");
    assert!(
        n_cap > n_default,
        "cap should allow more than default: {n_cap} vs {n_default}"
    );
}

const OUTLINE_DEFAULTS_SOURCE: &str = "use std::fmt;\n\
pub struct PublicThing { pub x: i64 }\n\
struct PrivateThing;\n\
pub fn public_fn() {}\n\
#[cfg(test)]\n\
pub mod tests { pub fn t() {} }\n";

#[tokio::test]
async fn outline_config_defaults_apply_when_args_omit() {
    let root_tmp = tempfile::tempdir().unwrap();
    let root = root_tmp.path().to_path_buf();
    write(&root, "src/lib.rs", OUTLINE_DEFAULTS_SOURCE);
    let mut config = NavConfig::default();
    config.outline.depth = 3;
    config.outline.imports = true;
    config.outline.tests = true;
    config.outline.visibility = "public".to_string();
    let state = BackendState::with_config(root, Arc::new(config), None).unwrap();

    let text = outline_text(&state, json!({"path": "src/lib.rs"})).await;
    assert!(text.contains("PublicThing"), "{}", text);
    assert!(text.contains("pub fn public_fn"), "{}", text);
    assert!(text.contains("mod tests"), "{}", text);
    assert!(!text.contains("PrivateThing"), "{}", text);
    // Keeping depth/imports/tests defaults from config while overriding
    // visibility shows the configured imports=true and tests=true.
    let text = outline_text(&state, json!({"path": "src/lib.rs", "visibility": "all"})).await;
    assert!(text.contains("use std::fmt;"), "{}", text);
    assert!(text.contains("PrivateThing"), "{}", text);
    assert!(text.contains("pub fn public_fn"), "{}", text);
    assert!(text.contains("mod tests"), "{}", text);
    // Explicit args override every config default.
    let text = outline_text(
        &state,
        json!({
            "path": "src/lib.rs",
            "depth": 2,
            "imports": false,
            "tests": false,
            "visibility": "all"
        }),
    )
    .await;
    assert!(!text.contains("use std::fmt;"), "{}", text);
    assert!(text.contains("PrivateThing"), "{}", text);
    assert!(!text.contains("pub fn public_fn"), "{}", text);
    assert!(!text.contains("mod tests"), "{}", text);
}

const DEFAULT_TEST_GLOB_CASES: &[(&str, &str)] = &[
    ("crates/demo/src/widget/tests.rs", "tests"),
    ("crates/sample/tests/x.rs", "tests"),
    ("tests/top_level.rs", "tests"),
    ("test/top_level.rs", "tests"),
    ("crates/a/tests.rs", "tests"),
    ("crates/a/src/test_helpers.rs", "tests"),
    ("crates/a/src/foo_test.rs", "tests"),
    ("crates/a/src/foo_tests.rs", "tests"),
    ("crates/sample/src/engine.rs", "src"),
    ("crates/bench/tests/y.rs", "tests"),
    ("crates/bench/src/main.rs", "bench"),
    ("crates/sample/benches/alloc.rs", "bench"),
    ("examples/demo/main.rs", "other"),
    ("build.rs", "other"),
    ("src/lib.rs", "src"),
];

#[test]
fn custom_test_globs_reclassify_paths_in_classifier() {
    for &(p, expected) in DEFAULT_TEST_GLOB_CASES {
        assert_eq!(
            classify_group_with_globs(p, default_test_globs()),
            expected,
            "default path {p}"
        );
    }

    let custom =
        TestGlobs::from_patterns(&["**/generated/**".to_string(), "**/*.spec.rs".to_string()])
            .unwrap();
    assert_eq!(
        classify_group_with_globs("crates/a/src/generated/x.rs", &custom),
        "tests"
    );
    assert_eq!(
        classify_group_with_globs("crates/a/src/generated/deep/y.rs", &custom),
        "tests"
    );
    assert_eq!(
        classify_group_with_globs("crates/a/benches/b.spec.rs", &custom),
        "tests",
        "explicit tests globs win over bench"
    );
    assert_eq!(
        classify_group_with_globs("crates/a/benches/b.rs", &custom),
        "bench"
    );
    let ranges = vec![TestRange {
        start_line: 5,
        end_line: 6,
    }];
    assert_eq!(
        classify_group_at_with_globs("crates/a/src/lib.rs", 5, &ranges, &custom),
        "tests",
        "inline ranges still classify as tests"
    );
    assert_eq!(
        classify_group_at_with_globs("crates/a/src/lib.rs", 7, &ranges, &custom),
        "src"
    );
}

#[tokio::test]
async fn custom_test_globs_apply_to_text_search() {
    // BackendState applies config grouping.test_globs to text_search.
    let root_tmp = tempfile::tempdir().unwrap();
    let root = root_tmp.path().to_path_buf();
    write(&root, "src/generated/x.rs", "needle\n");
    write(&root, "src/lib.rs", "needle\n");
    let default_state = BackendState::new(root.clone()).unwrap();
    let out = execute_tool(&default_state, "text_search", &json!({"query": "needle"}))
        .await
        .unwrap();
    assert!(out.text.contains("src: 2"), "{}", out.text);
    assert!(!out.text.contains("tests: 1"), "{}", out.text);

    let mut config = NavConfig::default();
    config.grouping.test_globs = vec!["**/generated/**".to_string()];
    let custom_state = BackendState::with_config(root, Arc::new(config), None).unwrap();
    let out = execute_tool(&custom_state, "text_search", &json!({"query": "needle"}))
        .await
        .unwrap();
    assert!(out.text.contains("src: 1"), "{}", out.text);
    assert!(out.text.contains("tests: 1"), "{}", out.text);
    assert!(out.text.contains("src/generated/x.rs"), "{}", out.text);
}

fn changed_git_repo() -> tempfile::TempDir {
    let repo_tmp = tempfile::tempdir().unwrap();
    let repo = repo_tmp.path();
    write(
        repo,
        "src/lib.rs",
        r#"pub struct Widget { pub total: i64 }
impl Widget {
    pub fn alpha(&mut self, n: i64) -> i64 {
        self.total += n;
        self.total
    }
    pub fn beta(&self) -> i64 { self.total }
}
"#,
    );
    run_git(repo, &["init", "-q"]);
    run_git(repo, &["config", "user.email", "test@example.com"]);
    run_git(repo, &["config", "user.name", "Test"]);
    run_git(repo, &["add", "src/lib.rs"]);
    run_git(repo, &["commit", "-q", "-m", "initial"]);
    let new_source = std::fs::read_to_string(repo.join("src/lib.rs"))
        .unwrap()
        .replace(
            "        self.total += n;\n",
            "        self.total += n;\n        let _debug = self.total;\n",
        );
    write(repo, "src/lib.rs", &new_source);
    repo_tmp
}

#[test]
fn changes_since_maps_changed_symbol() {
    let repo_tmp = changed_git_repo();
    let repo = repo_tmp.path();
    let entries = collect_diff_entries_local(repo, "HEAD", &[]).unwrap();
    let symbols: Vec<&DiffEntry> = entries
        .iter()
        .filter(|e| matches!(e, DiffEntry::Symbol { .. }))
        .collect();
    assert_eq!(symbols.len(), 1, "{:?}", entries);
    match symbols[0] {
        DiffEntry::Symbol {
            path,
            name,
            kind,
            start_line,
            end_line,
            ..
        } => {
            assert_eq!(path, "src/lib.rs");
            assert_eq!(name, "Widget::alpha");
            assert_eq!(kind, "METHOD");
            assert!(*start_line >= 3 && *end_line >= *start_line);
        }
        _ => unreachable!(),
    }
    let (items, groups, count) = render_changes_since_base(&entries);
    assert_eq!(count, 1);
    assert_eq!(groups[0], "src/lib.rs");
    assert!(items[0].contains("Widget::alpha [METHOD]"), "{:?}", items);
    assert!(
        items[0].contains("callers: production=0 tests=0"),
        "{:?}",
        items
    );
}

async fn assert_invalid_changes_since_args(state: &BackendState) {
    for args in [
        json!({"base": 7}),
        json!({"base": "   "}),
        json!({"paths": ["src"]}),
    ] {
        let (err, _) = execute_tool(state, "changes_since", &args)
            .await
            .err()
            .expect("invalid args must fail");
        assert_eq!(err.code, CODE_INVALID_ARGS, "{args}: {err}");
    }
}

#[tokio::test]
async fn changes_since_path_filters_validation_and_default_head() {
    let repo_tmp = changed_git_repo();
    let repo = repo_tmp.path();
    let filtered = collect_diff_entries_local(repo, "HEAD", &["src".to_string()]).unwrap();
    assert_eq!(filtered.len(), 1, "{:?}", filtered);
    let none = collect_diff_entries_local(repo, "HEAD", &["other".to_string()]).unwrap();
    assert!(none.is_empty(), "{:?}", none);
    let state = BackendState::new(repo.to_path_buf()).unwrap();
    assert_invalid_changes_since_args(&state).await;
    // A non-matching path filter reports no changes without needing RA.
    let none = execute_tool(
        &state,
        "changes_since",
        &json!({"base": "HEAD", "paths": "other"}),
    )
    .await
    .unwrap();
    assert!(none.text.contains("changed_symbols: 0"), "{}", none.text);
    assert!(none.text.contains("no changes since HEAD"), "{}", none.text);

    // Once committed, the default HEAD comparison reports no changes.
    run_git(repo, &["add", "src/lib.rs"]);
    run_git(repo, &["commit", "-q", "-m", "edit"]);
    let clean = execute_tool(&state, "changes_since", &json!({}))
        .await
        .unwrap();
    assert!(
        clean.text.contains("changes_since: base HEAD"),
        "{}",
        clean.text
    );
    assert!(clean.text.contains("changed_symbols: 0"), "{}", clean.text);
    assert!(
        clean.text.contains("no changes since HEAD"),
        "{}",
        clean.text
    );
}

#[test]
fn binary_init_cli_writes_and_protects_template() {
    let root_tmp = tempfile::tempdir().unwrap();
    let root = root_tmp.path().to_path_buf();
    let root_c = canonical(&root);
    let bin = env!("CARGO_BIN_EXE_navrust");

    let run = |args: &[&str]| {
        Command::new(bin)
            .args(args)
            .current_dir(&root_c)
            .env("NAVRUST_ROOT", &root_c)
            .env_remove("NAVRUST_CONFIG")
            .env_remove("NAVRUST_SOCKET")
            .stdin(Stdio::null())
            .output()
            .unwrap()
    };

    let out = run(&["init"]);
    assert!(
        out.status.success(),
        "init failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("navrust.toml"), "{stdout}");
    assert!(stdout.contains("navrust serve"), "{stdout}");
    let cfg_path = root_c.join("navrust.toml");
    assert_eq!(std::fs::read_to_string(&cfg_path).unwrap(), CONFIG_TEMPLATE);

    let out = run(&["init"]);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("already exists"), "{stderr}");
    assert!(stderr.contains("--force"), "{stderr}");
    assert!(stderr.contains("navrust.toml"), "{stderr}");

    let out = run(&["init", "--force"]);
    assert!(
        out.status.success(),
        "init --force failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let out = run(&["--help"]);
    let help = String::from_utf8_lossy(&out.stdout);
    assert!(help.contains("navrust init [--force]"), "{help}");
}

#[test]
fn invalid_config_rejected_at_startup_by_serve_mcp_and_call() {
    let root_tmp = tempfile::tempdir().unwrap();
    let root = root_tmp.path().to_path_buf();
    let root_c = canonical(&root);
    let bin = env!("CARGO_BIN_EXE_navrust");

    // Invalid config is rejected at startup by serve, mcp and call with the
    // path and offending key; none of these spawn a daemon/rust-analyzer.
    let bad = write(&root_c, "bad.toml", "version = 2\n");
    let bad_str = bad.to_string_lossy().to_string();
    for args in [
        vec!["serve"],
        vec!["mcp"],
        vec!["call", "outline", "{\"path\":\"src/lib.rs\"}"],
    ] {
        let out = Command::new(bin)
            .args(&args)
            .current_dir(&root_c)
            .env("NAVRUST_ROOT", &root_c)
            .env("NAVRUST_CONFIG", &bad_str)
            .env_remove("NAVRUST_SOCKET")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(
            !out.status.success(),
            "{args:?} should reject invalid config"
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("bad.toml"), "{args:?}: {stderr}");
        assert!(stderr.contains("version"), "{args:?}: {stderr}");
    }
}

#[tokio::test]
async fn unknown_arguments_are_rejected_with_structured_invalid_args() {
    let root_tmp = tempfile::tempdir().unwrap();
    let root = root_tmp.path().to_path_buf();
    write(&root, "src/lib.rs", "pub fn needle() {}\n");
    let state = BackendState::new(root).unwrap();
    let cases = [
        (
            "text_search",
            json!({"query": "needle", "path": "src/lib.rs"}),
            "use glob",
        ),
        (
            "text_search",
            json!({"query": "needle", "paths": "src"}),
            "use glob",
        ),
        ("diff_context", json!({"path": "src/lib.rs"}), "use paths"),
        ("changes_since", json!({"path": "src/lib.rs"}), "use paths"),
        ("module_tree", json!({"package": "demo"}), "use crate"),
        (
            "symbol_search",
            json!({"query": "needle", "path": "src/lib.rs"}),
            "accepted arguments",
        ),
    ];
    for (tool, args, hint_needle) in cases {
        let (err, raw) = match execute_tool(&state, tool, &args).await {
            Ok(out) => panic!("{tool} should reject {args}: {}", out.text),
            Err(e) => e,
        };
        assert_eq!(err.code, CODE_INVALID_ARGS, "{tool}: {err}");
        assert!(
            err.message.starts_with("unknown argument '"),
            "{tool}: {}",
            err.message
        );
        assert!(err.message.contains(tool), "{tool}: {}", err.message);
        assert!(err.hint.contains(hint_needle), "{tool}: {}", err.hint);
        assert_eq!(raw, 0);
    }
}
