//! Workspace tool rendering behavior: module tree, dependency graph and
//! git-backed diff context over temporary fixtures.

mod common;

use navrust::backend::*;

#[test]
fn module_tree_renders_temp_multi_file_fixture() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_path_buf();
    let src = dir.join("src");
    std::fs::create_dir_all(src.join("ledger")).unwrap();
    std::fs::write(
        src.join("lib.rs"),
        "mod ledger;\npub mod helper;\npub fn top_level() -> i64 { 1 }\n",
    )
    .unwrap();
    std::fs::write(src.join("helper.rs"), "pub fn helper() {}\n").unwrap();
    std::fs::write(
        src.join("ledger/mod.rs"),
        r#"pub struct Ledger {
    pub total: i64,
}

impl Ledger {
    pub fn new() -> Self { Self { total: 0 } }
    pub fn apply_funding(&mut self, amount: i64) {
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
        src.join("ledger/tests.rs"),
        "#[test]\nfn ledger_test() {}\n",
    )
    .unwrap();

    // depth 1 shows directories as summaries only
    let d1 = render_module_tree_at(&dir, "src", 1).unwrap();
    assert!(d1[0].starts_with("path src (4 files,"), "{:?}", d1);
    assert!(
        d1.iter().any(|l| l.contains("ledger/ (2 files,")),
        "{:?}",
        d1
    );
    assert!(!d1.iter().any(|l| l.contains("mod.rs")), "{:?}", d1);

    // depth 2 descends into ledger/, mod.rs summary includes Ledger + impl summary,
    // tests.rs is marked [tests]
    let d2 = render_module_tree_at(&dir, "src", 2).unwrap();
    let joined = d2.join("\n");
    assert!(
        joined.contains("ledger/ (2 files,"),
        "{}\n{}",
        d2[0],
        joined
    );
    let modline = d2.iter().find(|l| l.contains("mod.rs")).unwrap();
    assert!(modline.contains("Ledger struct"), "{}", modline);
    assert!(modline.contains("impl Ledger: 2 methods"), "{}", modline);
    assert!(modline.contains("tests mod [tests]"), "{}", modline);
    let testline = d2.iter().find(|l| l.contains("tests.rs")).unwrap();
    assert!(testline.contains("[tests]"), "{}", testline);

    // single-file path mode
    let file = render_module_tree_at(&dir, "src/ledger/mod.rs", 2).unwrap();
    assert_eq!(file.len(), 1);
    assert!(file[0].contains("Ledger struct"));
    assert!(file[0].contains("impl Ledger: 2 methods"));
}

#[test]
fn dependencies_renderer_forward_reverse_and_summary() {
    let workspace: std::collections::BTreeSet<String> = ["app", "core", "util"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let graph = DepGraph::new(
        workspace,
        vec![
            ("app".into(), "core".into()),
            ("app".into(), "util".into()),
            ("app".into(), "serde".into()),
            ("core".into(), "util".into()),
            ("core".into(), "serde_json".into()),
            ("util".into(), "serde".into()),
        ],
    );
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

#[test]
fn diff_context_hunk_to_symbol_mapping_over_temp_git_repo() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().to_path_buf();
    std::fs::create_dir_all(repo.join("src")).unwrap();
    let file = repo.join("src/lib.rs");
    std::fs::write(
        &file,
        r#"pub struct Ledger { pub total: i64 }
impl Ledger {
    pub fn apply_funding(&mut self, amount: i64) -> i64 {
        self.total += amount;
        self.total
    }
    pub fn other(&self) -> i64 { self.total }
}
pub fn caller() -> i64 {
    let mut l = Ledger { total: 0 };
    l.apply_funding(1)
}
"#,
    )
    .unwrap();
    common::run_git(&repo, &["init", "-q"]);
    common::run_git(&repo, &["config", "user.email", "test@example.com"]);
    common::run_git(&repo, &["config", "user.name", "Test"]);
    common::run_git(&repo, &["add", "src/lib.rs"]);
    common::run_git(&repo, &["commit", "-q", "-m", "initial"]);

    // modify inside apply_funding
    let new_source = std::fs::read_to_string(&file).unwrap().replace(
        "        self.total += amount;\n",
        "        self.total += amount;\n        let _debug = self.total;\n",
    );
    std::fs::write(&file, &new_source).unwrap();

    let hunks = git_diff_hunks(&repo, "HEAD").unwrap();
    assert_eq!(hunks.len(), 1, "{:?}", hunks);
    assert_eq!(hunks[0].path, "src/lib.rs");
    assert!(
        hunks[0].start_line >= 4 && hunks[0].end_line <= 5,
        "{:?}",
        hunks
    );

    let spans = outline_symbol_spans_from_source(&new_source, "src/lib.rs").unwrap();
    assert!(
        spans
            .iter()
            .any(|s| s.name == "Ledger" && s.kind == "STRUCT"),
        "{:?}",
        spans
    );
    assert!(
        spans
            .iter()
            .any(|s| s.name == "Ledger::apply_funding" && s.kind == "METHOD"),
        "{:?}",
        spans
    );
    let mapped = map_changed_hunks_to_symbols(&spans, &hunks);
    assert_eq!(mapped.len(), 1, "{:?}", mapped);
    assert_eq!(mapped[0].name, "Ledger::apply_funding");
    assert_eq!(mapped[0].kind, "METHOD");

    // untracked .rs file is reported
    std::fs::write(repo.join("src/new_file.rs"), "pub fn brand_new() {}\n").unwrap();
    let untracked = git_untracked_rs(&repo).unwrap();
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
