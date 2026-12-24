//! Configuration schema behavior: `navrust.toml` parsing, defaults,
//! validation, discovery precedence, logging-dir resolution and `navrust init`.
//! No rust-analyzer or daemon needed.

mod common;

use common::write;
use navrust::config::*;
use navrust::core::{root_hash, state_dir_for, TestGlobs, DEFAULT_TEST_GLOBS, MIN_MAX_CHARS};
use std::path::Path;

#[test]
fn default_config_matches_schema_and_current_behavior() {
    let c = NavConfig::default();
    assert_eq!(c.version, 1);
    assert_eq!(c.budgets.max_chars, 8000);
    assert_eq!(c.budgets.max_chars_cap, 32000);
    assert_eq!(c.outline.depth, 2);
    assert!(!c.outline.imports);
    assert!(!c.outline.tests);
    assert_eq!(c.outline.visibility, "all");
    assert!(c.daemon.auto_start);
    assert!(resolve_auto_start(true, None));
    assert!(!resolve_auto_start(true, Some("0")));
    assert!(resolve_auto_start(false, Some("1")));
    assert!(!resolve_auto_start(false, Some("0")));
    assert!(!resolve_auto_start(false, Some("bogus")));
    assert_eq!(
        c.grouping.test_globs,
        DEFAULT_TEST_GLOBS.map(|s| s.to_string()).to_vec()
    );
    assert!(c.tools.disabled.is_empty());
    assert_eq!(c.logging.dir, None);
    assert_eq!(c.logging.retention_days, 30);
    c.validate(Path::new("/tmp/navrust.toml")).unwrap();

    // Missing sections default; version is required.
    let minimal = parse_config_text("version = 1\n", Path::new("/tmp/navrust.toml")).unwrap();
    assert_eq!(minimal, c);

    // Budget resolution reproduces the old 1000-floor / 8000-default /
    // 32000-cap behavior.
    assert_eq!(MIN_MAX_CHARS, 1000);
    assert_eq!(c.budgets.resolve(None), 8000);
    assert_eq!(c.budgets.resolve(Some(10)), 1000);
    assert_eq!(c.budgets.resolve(Some(999_999)), 32000);
    assert_eq!(c.budgets.resolve(Some(5000)), 5000);
}

#[test]
fn template_parses_to_defaults() {
    let path = Path::new("/tmp/fixture/navrust.toml");
    let parsed = parse_config_text(CONFIG_TEMPLATE, path).unwrap();
    assert_eq!(parsed, NavConfig::default());
    assert!(CONFIG_TEMPLATE.contains("version = 1"));
    assert!(CONFIG_TEMPLATE.contains("# dir = \"~/.local/state/navrust\""));
}

#[test]
fn parses_full_config() {
    let text = r#"
version = 1

[budgets]
max_chars = 5000
max_chars_cap = 10000

[outline]
depth = 3
imports = true
tests = true
visibility = "private"

[daemon]
auto_start = false

[grouping]
test_globs = ["**/fixtures/**", "**/*.spec.rs"]

[tools]
disabled = ["impact", "diff_context"]

[logging]
dir = "/tmp/navrust-custom-logs"
retention_days = 14
"#;
    let c = parse_config_text(text, Path::new("/tmp/navrust.toml")).unwrap();
    assert_eq!(c.budgets.max_chars, 5000);
    assert_eq!(c.budgets.max_chars_cap, 10000);
    assert_eq!(c.outline.depth, 3);
    assert!(c.outline.imports);
    assert!(c.outline.tests);
    assert_eq!(c.outline.visibility, "private");
    assert!(!c.daemon.auto_start);
    assert_eq!(
        c.grouping.test_globs,
        vec!["**/fixtures/**".to_string(), "**/*.spec.rs".to_string()]
    );
    assert_eq!(c.tools.disabled, vec!["impact", "diff_context"]);
    assert_eq!(c.logging.dir.as_deref(), Some("/tmp/navrust-custom-logs"));
    assert_eq!(c.logging.retention_days, 14);
}

#[test]
fn unknown_keys_are_errors_naming_path_and_key() {
    let path = Path::new("/tmp/fixture/navrust.toml");
    for (label, text, key) in [
        ("top-level", "version = 1\nsurprise = true\n", "surprise"),
        (
            "budgets",
            "version = 1\n[budgets]\nmax_chars = 8000\nmystery = 1\n",
            "mystery",
        ),
        ("outline", "version = 1\n[outline]\nextra = true\n", "extra"),
    ] {
        let err = parse_config_text(text, path).unwrap_err();
        assert!(
            err.message.contains("/tmp/fixture/navrust.toml"),
            "{label}: {err}"
        );
        assert!(err.message.contains(key), "{label}: {err}");
    }
}

#[test]
fn removed_session_and_delivery_sections_are_rejected() {
    let path = Path::new("/tmp/fixture/navrust.toml");
    for (label, text, key) in [
        (
            "delivery section",
            "version = 1\n[delivery]\nenabled = true\n",
            "delivery",
        ),
        (
            "session section",
            "version = 1\n[session]\nmeta_key = \"ai.opencode/sessionID\"\n",
            "session",
        ),
        (
            "delivery key",
            "version = 1\n[delivery]\nmax_sessions = 4\n",
            "delivery",
        ),
    ] {
        let err = parse_config_text(text, path).unwrap_err();
        assert!(
            err.message.contains("/tmp/fixture/navrust.toml"),
            "{label}: {err}"
        );
        assert!(err.message.contains(key), "{label}: {err}");
        assert!(err.message.contains("unknown field"), "{label}: {err}");
    }
}

#[test]
fn validation_errors_name_key_and_path() {
    let path = Path::new("/tmp/fixture/navrust.toml");
    let cases: Vec<(&str, &str, &str)> = vec![
        ("bad version", "version = 2\n", "version"),
        (
            "missing version",
            "[budgets]\nmax_chars = 8000\n",
            "version",
        ),
        (
            "max_chars zero",
            "version = 1\n[budgets]\nmax_chars = 0\n",
            "budgets.max_chars",
        ),
        (
            "cap below default",
            "version = 1\n[budgets]\nmax_chars = 9000\nmax_chars_cap = 8000\n",
            "budgets.max_chars_cap",
        ),
        (
            "depth low",
            "version = 1\n[outline]\ndepth = 0\n",
            "outline.depth",
        ),
        (
            "depth high",
            "version = 1\n[outline]\ndepth = 4\n",
            "outline.depth",
        ),
        (
            "visibility",
            "version = 1\n[outline]\nvisibility = \"internal\"\n",
            "outline.visibility",
        ),
        (
            "empty globs",
            "version = 1\n[grouping]\ntest_globs = []\n",
            "grouping.test_globs",
        ),
        (
            "empty glob entry",
            "version = 1\n[grouping]\ntest_globs = [\"\"]\n",
            "grouping.test_globs[0]",
        ),
        (
            "invalid glob",
            "version = 1\n[grouping]\ntest_globs = [\"[\"]\n",
            "grouping.test_globs[0]",
        ),
        (
            "unknown disabled tool",
            "version = 1\n[tools]\ndisabled = [\"not_a_tool\"]\n",
            "tools.disabled",
        ),
        (
            "empty logging dir",
            "version = 1\n[logging]\ndir = \"\"\n",
            "logging.dir",
        ),
        (
            "negative retention",
            "version = 1\n[logging]\nretention_days = -1\n",
            "logging.retention_days",
        ),
    ];
    for (label, text, key) in cases {
        let err = parse_config_text(text, path).unwrap_err();
        assert!(
            err.message.contains("/tmp/fixture/navrust.toml"),
            "{label}: {err}"
        );
        assert!(err.message.contains(key), "{label}: {err}");
    }
}

#[test]
fn discovery_env_exact_path_and_missing_error() {
    let root_tmp = tempfile::tempdir().unwrap();
    let root = root_tmp.path().to_path_buf();
    let other_tmp = tempfile::tempdir().unwrap();
    let other = other_tmp.path().to_path_buf();
    write(
        &root,
        "navrust.toml",
        "version = 1\n[budgets]\nmax_chars = 5000\n",
    );
    let exact = write(
        &other,
        "custom-config.toml",
        "version = 1\n[budgets]\nmax_chars = 7000\n",
    );
    let root_env = root.to_string_lossy().to_string();

    // NAVRUST_CONFIG exact path wins over discovered workspace config.
    let loaded = LoadedConfig::load_from(
        &root,
        Some(exact.to_string_lossy().as_ref()),
        Some(&root_env),
    )
    .unwrap();
    assert_eq!(loaded.config.budgets.max_chars, 7000);
    assert_eq!(loaded.path.as_deref(), Some(exact.as_path()));

    // Missing exact path errors, never silently falls back to root config.
    let missing = other.join("does-not-exist.toml");
    let err = LoadedConfig::load_from(
        &root,
        Some(missing.to_string_lossy().as_ref()),
        Some(&root_env),
    )
    .unwrap_err();
    assert!(err.message.contains("does-not-exist.toml"), "{err}");
    assert!(err.message.contains("cannot read config"), "{err}");

    // Empty NAVRUST_CONFIG is an error, not an unset fallback.
    let err = LoadedConfig::load_from(&root, Some("  "), Some(&root_env)).unwrap_err();
    assert!(err.message.contains("NAVRUST_CONFIG"), "{err}");

    // Invalid exact file reports path + key.
    let bad = write(&other, "bad.toml", "version = 2\n");
    let err = LoadedConfig::load_from(&root, Some(bad.to_string_lossy().as_ref()), Some(&root_env))
        .unwrap_err();
    assert!(err.message.contains("bad.toml"), "{err}");
    assert!(err.message.contains("version"), "{err}");
}

#[test]
fn config_discovery_uses_provided_workspace_root() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    let cwd = ws.join("a/b/c");
    std::fs::create_dir_all(&cwd).unwrap();
    // Config above the hinted workspace root would be found by an unbounded walk.
    write(
        tmp.path(),
        "navrust.toml",
        "version = 1\n[budgets]\nmax_chars = 1111\n",
    );
    let loaded = LoadedConfig::load_from_with_workspace_root(&cwd, None, None, Some(&ws)).unwrap();
    assert_eq!(loaded.config, NavConfig::default());
    assert!(loaded.path.is_none());

    write(
        &ws,
        "navrust.toml",
        "version = 1\n[budgets]\nmax_chars = 6000\n",
    );
    let loaded = LoadedConfig::load_from_with_workspace_root(&cwd, None, None, Some(&ws)).unwrap();
    assert_eq!(loaded.config.budgets.max_chars, 6000);
    assert_eq!(loaded.path, Some(ws.join("navrust.toml")));

    std::fs::remove_file(ws.join("navrust.toml")).unwrap();
    let loaded = LoadedConfig::load_from_with_workspace_root(&cwd, None, None, None).unwrap();
    assert_eq!(loaded.config.budgets.max_chars, 1111);
}

#[test]
fn discovery_walks_cwd_up_to_workspace_root() {
    // Temp Cargo workspace so cargo metadata resolves its workspace root.
    let outer_tmp = tempfile::tempdir().unwrap();
    let outer = outer_tmp.path().to_path_buf();
    let ws = outer.join("ws");
    write(
        &ws,
        "Cargo.toml",
        "[workspace]\nmembers = [\"crates/app\"]\nresolver = \"2\"\n",
    );
    write(
        &ws,
        "crates/app/Cargo.toml",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write(&ws, "crates/app/src/lib.rs", "pub fn f() {}\n");
    write(&ws, "crates/app/src/deep/mod.rs", "pub fn deep() {}\n");
    let cwd = ws.join("crates/app/src/deep");
    let ws_str = ws.to_string_lossy().to_string();

    // No config anywhere -> defaults.
    let loaded = LoadedConfig::load_from(&cwd, None, None).unwrap();
    assert_eq!(loaded.config, NavConfig::default());
    assert!(loaded.path.is_none());

    // Config at workspace root is found from a nested cwd without env.
    write(
        &ws,
        "navrust.toml",
        "version = 1\n[budgets]\nmax_chars = 6000\n",
    );
    let loaded = LoadedConfig::load_from(&cwd, None, None).unwrap();
    assert_eq!(loaded.config.budgets.max_chars, 6000);
    assert_eq!(
        loaded.path.as_deref(),
        Some(ws.join("navrust.toml").as_path())
    );

    // First file walking up from cwd wins (subdir beats workspace root).
    write(
        &ws,
        "crates/app/src/navrust.toml",
        "version = 1\n[budgets]\nmax_chars = 4000\n",
    );
    let loaded = LoadedConfig::load_from(&cwd, None, None).unwrap();
    assert_eq!(loaded.config.budgets.max_chars, 4000);
    assert_eq!(
        loaded.path.as_deref(),
        Some(ws.join("crates/app/src/navrust.toml").as_path())
    );

    // Config above the workspace root is never used.
    std::fs::remove_file(ws.join("crates/app/src/navrust.toml")).unwrap();
    std::fs::remove_file(ws.join("navrust.toml")).unwrap();
    write(
        &outer,
        "navrust.toml",
        "version = 1\n[budgets]\nmax_chars = 3000\n",
    );
    // Without NAVRUST_ROOT this relies on cargo metadata resolving `ws`;
    // the config above the workspace root must not be picked up.
    let loaded = LoadedConfig::load_from(&cwd, None, None).unwrap();
    assert_eq!(loaded.config, NavConfig::default());
    assert!(loaded.path.is_none());
    let loaded = LoadedConfig::load_from(&cwd, None, Some(&ws_str)).unwrap();
    assert_eq!(loaded.config, NavConfig::default());
    assert!(loaded.path.is_none());

    // NAVRUST_ROOT bounds discovery even without cargo metadata.
    write(
        &ws,
        "navrust.toml",
        "version = 1\n[budgets]\nmax_chars = 5500\n",
    );
    let loaded = LoadedConfig::load_from(&cwd, None, Some(&ws_str)).unwrap();
    assert_eq!(loaded.config.budgets.max_chars, 5500);
}

#[test]
fn discovery_without_cargo_workspace_walks_to_filesystem_root() {
    let outer_tmp = tempfile::tempdir().unwrap();
    let outer = outer_tmp.path().to_path_buf();
    let cwd = outer.join("a/b/c");
    std::fs::create_dir_all(&cwd).unwrap();
    write(
        &outer,
        "navrust.toml",
        "version = 1\n[budgets]\nmax_chars = 4500\n",
    );
    let loaded = LoadedConfig::load_from(&cwd, None, None).unwrap();
    assert_eq!(loaded.config.budgets.max_chars, 4500);
    assert_eq!(
        loaded.path.as_deref(),
        Some(outer.join("navrust.toml").as_path())
    );
}

#[test]
fn logging_dir_resolution_matches_daemon_and_default_state_dir() {
    let root_tmp = tempfile::tempdir().unwrap();
    let root = root_tmp.path().to_path_buf();
    let root_c = navrust::core::canonical(&root);
    let default_cfg = NavConfig::default();
    assert_eq!(
        state_dir_for_config(&root_c, &default_cfg),
        state_dir_for(&root_c)
    );

    let mut cfg = NavConfig::default();
    cfg.logging.dir = Some("custom/state".to_string());
    assert_eq!(
        state_dir_for_config(&root_c, &cfg),
        root_c.join("custom/state").join(root_hash(&root_c))
    );

    let abs_tmp = tempfile::tempdir().unwrap();
    let abs = abs_tmp.path().to_path_buf();
    cfg.logging.dir = Some(abs.to_string_lossy().to_string());
    assert_eq!(
        state_dir_for_config(&root_c, &cfg),
        abs.join(root_hash(&root_c))
    );
}

#[test]
fn init_writes_template_refuses_overwrite_and_force() {
    let root_tmp = tempfile::tempdir().unwrap();
    let root = root_tmp.path().to_path_buf();
    let path = init_config(&root, false).unwrap();
    assert_eq!(path, root.join("navrust.toml"));
    let text = std::fs::read_to_string(&path).unwrap();
    assert_eq!(text, CONFIG_TEMPLATE);
    assert_eq!(
        parse_config_text(&text, &path).unwrap(),
        NavConfig::default()
    );

    std::fs::write(&path, "custom = true\n").unwrap();
    let err = init_config(&root, false).unwrap_err();
    assert!(err.message.contains("already exists"), "{err}");
    assert!(err.message.contains("navrust init --force"), "{err}");
    assert!(err.message.contains("navrust.toml"), "{err}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "custom = true\n");

    let path = init_config(&root, true).unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), CONFIG_TEMPLATE);
}

#[test]
fn custom_test_globs_match_with_globset_crate() {
    let globs =
        TestGlobs::from_patterns(&["**/fixtures/**".to_string(), "**/*.spec.rs".to_string()])
            .unwrap();
    assert!(globs.matches("crates/a/src/fixtures/data.rs"));
    assert!(globs.matches("fixtures/data.rs"));
    assert!(globs.matches("crates/a/benches/b.spec.rs"));
    assert!(!globs.matches("crates/a/src/lib.rs"));
    assert!(TestGlobs::from_patterns(&[]).is_err());
    assert!(TestGlobs::from_patterns(&["".to_string()]).is_err());
    assert!(TestGlobs::from_patterns(&["[".to_string()]).is_err());
}

#[test]
fn logging_retention_defaults_and_template() {
    let parsed = parse_config_text("version = 1\n", Path::new("/tmp/navrust.toml")).unwrap();
    assert_eq!(parsed.logging.retention_days, 30);
    let parsed = parse_config_text(
        "version = 1\n[logging]\nretention_days = 0\n",
        Path::new("/tmp/navrust.toml"),
    )
    .unwrap();
    assert_eq!(parsed.logging.retention_days, 0);
    assert!(
        CONFIG_TEMPLATE.contains("retention_days = 30"),
        "{}",
        CONFIG_TEMPLATE
    );
    assert!(
        CONFIG_TEMPLATE.contains("XDG_STATE_HOME"),
        "{}",
        CONFIG_TEMPLATE
    );
}
