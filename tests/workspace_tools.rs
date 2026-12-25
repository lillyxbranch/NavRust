//! Workspace tool rendering behavior: module tree, dependency graph and
//! git-backed diff context over temporary fixtures.

mod common;

use navrust::backend::*;
use std::path::{Path, PathBuf};

fn create_module_tree_fixture() -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_path_buf();
    let src = dir.join("src");
    std::fs::create_dir_all(src.join("widget")).unwrap();
    std::fs::write(
        src.join("lib.rs"),
        "mod widget;\npub mod helper;\npub fn top_level() -> i64 { 1 }\n",
    )
    .unwrap();
    std::fs::write(src.join("helper.rs"), "pub fn helper() {}\n").unwrap();
    std::fs::write(
        src.join("widget/mod.rs"),
        r#"pub struct Widget {
    pub total: i64,
}

impl Widget {
    pub fn new() -> Self { Self { total: 0 } }
    pub fn render(&mut self, amount: i64) {
        self.total += amount;
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn works() {}
}
"#,
    )
    .unwrap();
    std::fs::write(
        src.join("widget/tests.rs"),
        "#[test]\nfn widget_test() {}\n",
    )
    .unwrap();
    (tmp, dir)
}

#[test]
fn module_tree_renders_temp_multi_file_fixture() {
    let (_tmp, dir) = create_module_tree_fixture();
    // depth 1 shows directories as summaries only
    let d1 = render_module_tree_at(&dir, "src", 1).unwrap();
    assert!(d1[0].starts_with("path src (4 files,"), "{:?}", d1);
    assert!(
        d1.iter().any(|l| l.contains("widget/ (2 files,")),
        "{:?}",
        d1
    );
    assert!(!d1.iter().any(|l| l.contains("mod.rs")), "{:?}", d1);
    // depth 2 descends into widget/, mod.rs summary includes Widget + impl summary,
    // tests.rs is marked [tests]
    let d2 = render_module_tree_at(&dir, "src", 2).unwrap();
    let joined = d2.join("\n");
    assert!(
        joined.contains("widget/ (2 files,"),
        "{}\n{}",
        d2[0],
        joined
    );
    let modline = d2.iter().find(|l| l.contains("mod.rs")).unwrap();
    assert!(modline.contains("Widget struct"), "{}", modline);
    assert!(modline.contains("impl Widget: 2 methods"), "{}", modline);
    assert!(modline.contains("tests mod [tests]"), "{}", modline);
    let testline = d2.iter().find(|l| l.contains("tests.rs")).unwrap();
    assert!(testline.contains("[tests]"), "{}", testline);
    // single-file path mode
    let file = render_module_tree_at(&dir, "src/widget/mod.rs", 2).unwrap();
    assert_eq!(file.len(), 1);
    assert!(file[0].contains("Widget struct"));
    assert!(file[0].contains("impl Widget: 2 methods"));
}

fn sample_dep_graph() -> DepGraph {
    let workspace: std::collections::BTreeSet<String> = ["app", "core", "util"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    DepGraph::new(
        workspace,
        vec![
            ("app".into(), "core".into()),
            ("app".into(), "util".into()),
            ("app".into(), "serde".into()),
            ("core".into(), "util".into()),
            ("core".into(), "serde_json".into()),
            ("util".into(), "serde".into()),
        ],
    )
}

#[test]
fn dependencies_renderer_forward_reverse_and_summary() {
    let graph = sample_dep_graph();
    let fwd1 = compute_dep_path(&graph, "app", false, 1);
    assert_eq!(fwd1.external_count, 1);
    assert_eq!(
        fwd1.edges,
        vec![
            ("app".to_string(), "core".to_string()),
            ("app".to_string(), "util".to_string())
        ]
    );
    let fwd2 = compute_dep_path(&graph, "app", false, 2);
    assert_eq!(fwd2.external_count, 2);
    assert!(fwd2
        .edges
        .contains(&("core".to_string(), "util".to_string())));
    assert_eq!(fwd2.edges.len(), 3);
    assert_eq!(fwd2.external_count, 2);
    let rev = compute_dep_path(&graph, "util", true, 1);
    assert_eq!(
        rev.edges,
        vec![
            ("app".to_string(), "util".to_string()),
            ("core".to_string(), "util".to_string()),
        ]
    );
    let summary = render_dep_summary(&graph, false);
    assert!(
        summary
            .iter()
            .any(|l| l == "app: internal=2 external=1 (core, util)"),
        "{:?}",
        summary
    );
    assert!(
        summary
            .iter()
            .any(|l| l == "core: internal=1 external=1 (util)"),
        "{:?}",
        summary
    );
    let rev_summary = render_dep_summary(&graph, true);
    assert!(
        rev_summary
            .iter()
            .any(|l| l == "util: internal=2 external=0 (app, core)"),
        "{:?}",
        rev_summary
    );
}

fn create_diff_repo() -> (tempfile::TempDir, PathBuf, String) {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().to_path_buf();
    std::fs::create_dir_all(repo.join("src")).unwrap();
    let file = repo.join("src/lib.rs");
    std::fs::write(
        &file,
        r#"pub struct Widget { pub total: i64 }
impl Widget {
    pub fn render(&mut self, amount: i64) -> i64 {
        self.total += amount;
        self.total
    }
    pub fn other(&self) -> i64 { self.total }
}
pub fn caller() -> i64 {
    let mut l = Widget { total: 0 };
    l.render(1)
}
"#,
    )
    .unwrap();
    common::run_git(&repo, &["init", "-q"]);
    common::run_git(&repo, &["config", "user.email", "test@example.com"]);
    common::run_git(&repo, &["config", "user.name", "Test"]);
    common::run_git(&repo, &["add", "src/lib.rs"]);
    common::run_git(&repo, &["commit", "-q", "-m", "initial"]);
    let new_source = std::fs::read_to_string(&file).unwrap().replace(
        "        self.total += amount;\n",
        "        self.total += amount;\n        let _debug = self.total;\n",
    );
    std::fs::write(&file, &new_source).unwrap();
    (tmp, repo, new_source)
}

fn assert_hunks_and_symbols(repo: &Path, new_source: &str) {
    let hunks = git_diff_hunks(repo, "HEAD").unwrap();
    assert_eq!(hunks.len(), 1, "{:?}", hunks);
    assert_eq!(hunks[0].path, "src/lib.rs");
    assert!(
        hunks[0].start_line >= 4 && hunks[0].end_line <= 5,
        "{:?}",
        hunks
    );
    let spans = outline_symbol_spans_from_source(new_source, "src/lib.rs").unwrap();
    assert!(
        spans
            .iter()
            .any(|s| s.name == "Widget" && s.kind == "STRUCT"),
        "{:?}",
        spans
    );
    assert!(
        spans
            .iter()
            .any(|s| s.name == "Widget::render" && s.kind == "METHOD"),
        "{:?}",
        spans
    );
    let mapped = map_changed_hunks_to_symbols(&spans, &hunks);
    assert_eq!(mapped.len(), 1, "{:?}", mapped);
    assert_eq!(mapped[0].name, "Widget::render");
    assert_eq!(mapped[0].kind, "METHOD");
}

fn assert_untracked_and_parsing(repo: &Path) {
    // untracked .rs file is reported
    std::fs::write(repo.join("src/new_file.rs"), "pub fn brand_new() {}\n").unwrap();
    let untracked = git_untracked_rs(repo).unwrap();
    assert!(
        untracked.iter().any(|p| p == "src/new_file.rs"),
        "{:?}",
        untracked
    );
    // pure hunk parsing
    assert_eq!(
        parse_hunk_new_range("@@ -35,3 +1355,5 @@ fn x()"),
        Some((1355, 1359))
    );
    assert_eq!(parse_hunk_new_range("@@ -35,3 +35 @@"), Some((35, 35)));
    let parsed = parse_git_diff_u0(
        "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1 +2,2 @@\n+x\n+y\n",
    );
    assert_eq!(
        parsed,
        vec![ChangedHunk {
            path: "src/a.rs".into(),
            start_line: 2,
            end_line: 3
        }]
    );
}

#[test]
fn diff_context_hunk_to_symbol_mapping_over_temp_git_repo() {
    let (_tmp, repo, new_source) = create_diff_repo();
    assert_hunks_and_symbols(&repo, &new_source);
    assert_untracked_and_parsing(&repo);
}

#[tokio::test]
async fn module_tree_tool_total_excludes_root_header() {
    use navrust::backend::{execute_tool, BackendState};
    use navrust::core::canonical;
    use serde_json::json;

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("src/a.rs"), "pub fn a() {}\n").unwrap();
    std::fs::write(root.join("src/b.rs"), "pub fn b() {}\n").unwrap();
    let state = BackendState::new(canonical(&root)).unwrap();
    let out = execute_tool(&state, "module_tree", &json!({"path": "src", "depth": 2}))
        .await
        .unwrap();
    assert!(out.text.starts_with("total: 2\n"), "{}", out.text);
    assert!(out.text.contains("showing: 2 of 2\n"), "{}", out.text);
    assert!(
        out.text.contains("path src (2 files, 2 lines)"),
        "{}",
        out.text
    );
    assert!(out.text.contains("a.rs lines=1"), "{}", out.text);
    assert!(out.text.contains("b.rs lines=1"), "{}", out.text);
}
