//! Outline rendering behavior over a temporary Rust fixture file, using the
//! in-process ast-grep-outline extractor (no rust-analyzer needed).

use navrust::backend::*;

const FIXTURE: &str = r#"use std::fmt;
use crate::secret::Thing;

pub const MAX_POS: i64 = 10;
const PRIVATE_LIMIT: i64 = 5;

pub struct Widget {
    pub total: i64,
    secret: i64,
}

impl Widget {
    pub fn new() -> Self { Self { total: 0, secret: 0 } }
    pub fn render(&mut self, amount: i64) -> i64 { self.total += amount; self.total }
    fn secret_recalc(&mut self) { self.secret = 0; }
}

pub enum Mode { Fast, Slow }

pub trait Renderer {
    fn submit(&mut self);
}

impl Renderer for Widget {
    fn submit(&mut self) {}
}

pub fn top_level(x: i64) -> i64 { x + 1 }

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod submission_tests {
    use super::*;
    struct FaultRenderer;
    impl Renderer for FaultRenderer {
        fn submit(&mut self) {}
    }
}
"#;

struct TempFixture {
    dir: tempfile::TempDir,
}
impl TempFixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fixture.rs");
        std::fs::write(&path, FIXTURE).unwrap();
        Self { dir }
    }
}

fn render_fixture(fx: &TempFixture, opts: OutlineOptions) -> Vec<String> {
    render_outline_at(fx.dir.path(), "fixture.rs", &opts).unwrap()
}

fn outline_flags(depth: u8, imports: bool, tests: bool) -> OutlineOptions {
    OutlineOptions {
        depth,
        imports,
        tests,
        ..Default::default()
    }
}

#[test]
fn outline_default_depth2_excludes_imports_and_tests_but_has_member_names() {
    let fx = TempFixture::new();
    let opts = OutlineOptions::default();
    assert_eq!(opts.depth, 2);
    assert!(!opts.imports);
    assert!(!opts.tests);
    let out = render_outline_at(fx.dir.path(), "fixture.rs", &opts).unwrap();
    assert!(out.iter().any(|l| l.contains("struct Widget")), "{:?}", out);
    assert!(
        out.iter()
            .any(|l| l.contains("Widget.render") && l.contains("L")),
        "{:?}",
        out
    );
    assert!(!out.iter().any(|l| l.contains("use std::fmt")), "{:?}", out);
    assert!(
        !out.iter().any(|l| l.contains("FaultRenderer")),
        "{:?}",
        out
    );
    assert!(
        !out.iter().any(|l| l.contains("submission_tests")),
        "{:?}",
        out
    );
    // depth 2 has member names but no signatures
    assert!(
        !out.iter().any(|l| l.contains("pub fn render")),
        "{:?}",
        out
    );
}

#[test]
fn outline_depth1_is_progressive_with_impl_summaries() {
    let fx = TempFixture::new();
    let opts = OutlineOptions {
        depth: 1,
        ..Default::default()
    };
    let out = render_outline_at(fx.dir.path(), "fixture.rs", &opts).unwrap();
    let widget = out
        .iter()
        .find(|l| l.contains("struct Widget"))
        .unwrap_or_else(|| panic!("no Widget line in {:?}", out));
    assert!(
        widget.contains("impl Widget: 4 methods"),
        "widget line: {widget}"
    );
    assert!(
        out.iter().any(|l| l.contains("trait Renderer")),
        "{:?}",
        out
    );
    assert!(
        out.iter().any(|l| l.starts_with("functions: 1")),
        "{:?}",
        out
    );
    assert!(out.iter().any(|l| l.starts_with("consts: 2")), "{:?}", out);
    // no individual top-level function/member lines, no import/test flood
    assert!(!out.iter().any(|l| l.contains("top_level")), "{:?}", out);
    assert!(
        !out.iter().any(|l| l.contains("Widget.render")),
        "{:?}",
        out
    );
    assert!(!out.iter().any(|l| l.contains("use std::fmt")), "{:?}", out);
    assert!(
        !out.iter().any(|l| l.contains("FaultRenderer")),
        "{:?}",
        out
    );
    // ranges always shown
    assert!(out.iter().all(|l| l.contains("L")), "{:?}", out);
}

#[test]
fn outline_depth3_adds_signatures() {
    let fx = TempFixture::new();
    let opts = OutlineOptions {
        depth: 3,
        ..Default::default()
    };
    let out = render_outline_at(fx.dir.path(), "fixture.rs", &opts).unwrap();
    assert!(
        out.iter().any(|l| l.contains("Widget.render")
            && l.contains("pub fn render(&mut self, amount: i64) -> i64")),
        "{:?}",
        out
    );
}

#[test]
fn outline_imports_and_tests_toggles() {
    let fx = TempFixture::new();
    let with_imports = render_fixture(&fx, outline_flags(3, true, false));
    assert!(
        with_imports.iter().any(|l| l.contains("use std::fmt;")),
        "{:?}",
        with_imports
    );
    let with_tests = render_fixture(&fx, outline_flags(2, false, true));
    assert!(
        with_tests.iter().any(|l| l.contains("submission_tests")),
        "{:?}",
        with_tests
    );
    assert!(
        with_tests.iter().any(|l| l.contains("FaultRenderer")),
        "{:?}",
        with_tests
    );
    assert!(
        !with_tests.iter().any(|l| l.contains("use std::fmt")),
        "{:?}",
        with_tests
    );
    let depth1_imports = render_fixture(&fx, outline_flags(1, true, false));
    assert!(
        depth1_imports.iter().any(|l| l.starts_with("imports: 2")),
        "{:?}",
        depth1_imports
    );
}

fn outline_with_visibility(fx: &TempFixture, visibility: VisibilityFilter) -> Vec<String> {
    render_fixture(
        fx,
        OutlineOptions {
            depth: 2,
            visibility,
            ..Default::default()
        },
    )
}

fn assert_public_outline(public: &[String]) {
    assert!(
        public.iter().any(|l| l.contains("Widget.render")),
        "{:?}",
        public
    );
    assert!(
        public.iter().any(|l| l.contains("Widget.total")),
        "{:?}",
        public
    );
    assert!(
        !public.iter().any(|l| l.contains("Widget.secret_recalc")),
        "{:?}",
        public
    );
    assert!(
        !public.iter().any(|l| l.contains("Widget.secret ")),
        "{:?}",
        public
    );
    assert!(
        !public.iter().any(|l| l.contains("PRIVATE_LIMIT")),
        "{:?}",
        public
    );
}

fn assert_private_outline(private: &[String]) {
    assert!(
        private.iter().any(|l| l.contains("Widget.secret_recalc")),
        "{:?}",
        private
    );
    assert!(
        private.iter().any(|l| l.contains("Widget.secret ")),
        "{:?}",
        private
    );
    assert!(
        !private.iter().any(|l| l.contains("Widget.render")),
        "{:?}",
        private
    );
    assert!(
        !private.iter().any(|l| l.contains("Widget.total")),
        "{:?}",
        private
    );
    assert!(
        private.iter().any(|l| l.contains("PRIVATE_LIMIT")),
        "{:?}",
        private
    );
}

#[test]
fn outline_visibility_filter_public_and_private() {
    let fx = TempFixture::new();
    let public = outline_with_visibility(&fx, VisibilityFilter::Public);
    assert_public_outline(&public);
    let private = outline_with_visibility(&fx, VisibilityFilter::Private);
    assert_private_outline(&private);
}

fn outline_with_kinds(fx: &TempFixture, kinds: Vec<&'static str>) -> Vec<String> {
    render_fixture(
        fx,
        OutlineOptions {
            depth: 2,
            kinds: Some(kinds),
            ..Default::default()
        },
    )
}

fn assert_struct_filter(structs: &[String]) {
    assert!(
        structs.iter().any(|l| l.contains("struct Widget")),
        "{:?}",
        structs
    );
    assert!(
        structs.iter().any(|l| l.contains("Widget.total")),
        "{:?}",
        structs
    );
    assert!(
        !structs.iter().any(|l| l.contains("trait Renderer")),
        "{:?}",
        structs
    );
}

fn assert_method_filter(methods: &[String]) {
    assert!(
        methods.iter().any(|l| l.contains("Widget.render")),
        "{:?}",
        methods
    );
    assert!(
        !methods.iter().any(|l| l.contains("struct Widget")),
        "{:?}",
        methods
    );
    assert!(
        !methods.iter().any(|l| l.contains("enum Mode")),
        "{:?}",
        methods
    );
    // trait Renderer stays as a container because it declares `submit`, a method
    assert!(
        methods.iter().any(|l| l.contains("Renderer.submit")),
        "{:?}",
        methods
    );
}

fn assert_pattern_filter(fx: &TempFixture) {
    let pattern = render_fixture(
        fx,
        OutlineOptions {
            depth: 2,
            pattern: Some(regex::Regex::new("^render$").unwrap()),
            ..Default::default()
        },
    );
    assert_eq!(pattern.len(), 2, "{:?}", pattern);
    assert!(
        pattern.iter().any(|l| l.contains("Widget.render")),
        "{:?}",
        pattern
    );
    assert!(
        pattern.iter().any(|l| l.contains("impl Widget")),
        "{:?}",
        pattern
    );
    let bad = render_outline_from_source(
        FIXTURE,
        "fixture.rs",
        &OutlineOptions {
            depth: 1,
            kinds: Some(vec!["method"]),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        bad.iter().any(|l| l.contains("impl Widget: 4 methods")),
        "{:?}",
        bad
    );
}

#[test]
fn outline_kind_and_pattern_filters() {
    let fx = TempFixture::new();
    let structs = outline_with_kinds(&fx, vec!["struct"]);
    assert_struct_filter(&structs);
    let methods = outline_with_kinds(&fx, vec!["method"]);
    assert_method_filter(&methods);
    assert_pattern_filter(&fx);
}

#[test]
fn outline_directory_path_returns_invalid_args() {
    let dir = tempfile::tempdir().unwrap();
    let err = render_outline_at(dir.path(), ".", &OutlineOptions::default()).unwrap_err();
    assert_eq!(err.code, navrust::core::CODE_INVALID_ARGS);
    assert!(
        err.message.contains("outline target is a directory"),
        "{}",
        err.message
    );
    assert!(err.hint.contains("Rust source file"), "{}", err.hint);
}

fn outline_tool_state() -> (tempfile::TempDir, navrust::backend::BackendState) {
    use navrust::backend::BackendState;
    use navrust::core::canonical;
    let dir = tempfile::tempdir().unwrap();
    let root = canonical(dir.path());
    std::fs::write(root.join("README.md"), "# docs\n").unwrap();
    std::fs::write(
        root.join("tests_only.rs"),
        "#[cfg(test)]\nmod tests { #[test] fn t() {} }\n",
    )
    .unwrap();
    std::fs::create_dir_all(root.join("src")).unwrap();
    let state = BackendState::new(root).unwrap();
    (dir, state)
}

async fn assert_outline_empty_and_tests_only(state: &navrust::backend::BackendState) {
    use navrust::backend::execute_tool;
    use serde_json::json;
    let non_rust = execute_tool(state, "outline", &json!({"path": "README.md"}))
        .await
        .unwrap();
    assert!(non_rust.text.starts_with("total: 0\n"), "{}", non_rust.text);
    assert!(non_rust.text.contains("showing: 0 of 0\n"));
    assert!(non_rust.text.contains("truncated: false\n"));
    assert!(
        non_rust
            .text
            .contains("note: no outline items found (outline supports Rust source files)"),
        "{}",
        non_rust.text
    );
    let tests_only = execute_tool(state, "outline", &json!({"path": "tests_only.rs"}))
        .await
        .unwrap();
    assert!(
        tests_only.text.starts_with("total: 0\n"),
        "{}",
        tests_only.text
    );
    assert!(
        tests_only
            .text
            .contains("note: all outline items are in test code; pass tests:true to include them"),
        "{}",
        tests_only.text
    );
}

async fn assert_outline_tests_true_and_errors(state: &navrust::backend::BackendState) {
    use navrust::backend::execute_tool;
    use navrust::core::{CODE_INVALID_ARGS, CODE_NOT_FOUND};
    use serde_json::json;
    let with_tests = execute_tool(
        state,
        "outline",
        &json!({"path": "tests_only.rs", "tests": true}),
    )
    .await
    .unwrap();
    assert!(
        !with_tests.text.starts_with("total: 0\n"),
        "{}",
        with_tests.text
    );
    assert!(!with_tests
        .text
        .contains("note: all outline items are in test code"));
    let missing = execute_tool(state, "outline", &json!({"path": "missing.rs"}))
        .await
        .err()
        .unwrap()
        .0;
    assert_eq!(missing.code, CODE_NOT_FOUND);
    assert_eq!(missing.message, "outline target file not found: missing.rs");
    let directory = execute_tool(state, "outline", &json!({"path": "src"}))
        .await
        .err()
        .unwrap()
        .0;
    assert_eq!(directory.code, CODE_INVALID_ARGS);
    assert!(directory
        .message
        .contains("outline target is a directory: src"));
}

#[tokio::test]
async fn outline_tool_empty_success_and_error_semantics() {
    let (_dir, state) = outline_tool_state();
    assert_outline_empty_and_tests_only(&state).await;
    assert_outline_tests_true_and_errors(&state).await;
}

async fn assert_outline_depth1_tool(fx: &TempFixture, items: &[String]) {
    use navrust::backend::{execute_tool, BackendState};
    use serde_json::json;
    let state = BackendState::new(navrust::core::canonical(fx.dir.path())).unwrap();
    let out = execute_tool(
        &state,
        "outline",
        &json!({"path": "fixture.rs", "depth": 1}),
    )
    .await
    .unwrap();
    assert!(
        out.text.starts_with(&format!("total: {}\n", items.len())),
        "items={:?}\n{}",
        items,
        out.text
    );
    assert!(out
        .text
        .lines()
        .last()
        .is_some_and(|l| l.starts_with("functions: 1")));
}

#[tokio::test]
async fn outline_depth1_parts_exclude_category_summary_from_total() {
    use navrust::core::default_test_globs;
    let fx = TempFixture::new();
    let opts = OutlineOptions {
        depth: 1,
        ..Default::default()
    };
    let (items, footers) = render_outline_at_parts_with_globs(
        fx.dir.path(),
        "fixture.rs",
        &opts,
        default_test_globs(),
    )
    .unwrap();
    assert!(items
        .iter()
        .all(|l| !l.starts_with("functions:") && !l.starts_with("consts:")));
    assert!(
        footers.iter().any(|l| l.starts_with("functions: 1")),
        "{:?}",
        footers
    );
    assert!(
        footers.iter().any(|l| l.starts_with("consts: 2")),
        "{:?}",
        footers
    );
    let combined = {
        let mut v = items.clone();
        v.extend(footers.clone());
        v
    };
    assert_eq!(render_fixture(&fx, opts), combined);
    assert_outline_depth1_tool(&fx, &items).await;
}

#[test]
fn outline_macro_rules_source_adds_non_counted_note() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::write(
        root.join("macros.rs"),
        "macro_rules! make_widget { ($name:ident) => {}; }\npub struct Widget;\n",
    )
    .unwrap();
    let opts = OutlineOptions::default();
    let (items, footers) = render_outline_at_parts_with_globs(
        root,
        "macros.rs",
        &opts,
        navrust::core::default_test_globs(),
    )
    .unwrap();
    assert!(!items.is_empty(), "{items:?}");
    assert!(
        footers
            .iter()
            .any(|l| l == "note: macro_rules!-generated items may be omitted"),
        "{footers:?}"
    );
    assert!(!items
        .iter()
        .any(|l| l.contains("macro_rules!-generated items may be omitted")));
}
