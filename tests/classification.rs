//! Path and test-scope classification behavior: default globs, `#[cfg(test)]`
//! line detection and AST-backed test ranges.

use navrust::backend::*;
use navrust::core::*;

#[test]
fn classifier_table() {
    let cases = [
        ("crates/demo/src/widget/tests.rs", "tests"),
        ("crates/sample/tests/x.rs", "tests"),
        ("crates/sample/src/engine.rs", "src"),
        ("crates/bench/tests/y.rs", "tests"),
        ("src/lib.rs", "src"),
        ("crates/demo/src/widget/mod.rs", "src"),
        ("src/test_helpers.rs", "tests"),
        ("src/foo_test.rs", "tests"),
        ("src/foo_tests.rs", "tests"),
        ("crates/bench/src/main.rs", "bench"),
        ("crates/sample/benches/alloc.rs", "bench"),
        ("examples/demo/main.rs", "other"),
        ("build.rs", "other"),
    ];
    let defaults = default_test_globs();
    for (p, expected) in cases {
        assert_eq!(classify_group_with_globs(p, defaults), expected, "path {p}");
    }

    let ranges = vec![TestRange {
        start_line: 7665,
        end_line: 7890,
    }];
    assert_eq!(
        classify_group_at_with_globs("crates/sample/src/engine.rs", 7701, &ranges, defaults),
        "tests"
    );
    assert_eq!(
        classify_group_at_with_globs("crates/sample/src/engine.rs", 2261, &ranges, defaults),
        "src"
    );
    assert_eq!(
        classify_group_at_with_globs("crates/bench/src/main.rs", 100, &ranges, defaults),
        "bench"
    );
    // tests wins over bench when the line is inside a test module
    assert_eq!(
        classify_group_at_with_globs("crates/bench/src/main.rs", 7670, &ranges, defaults),
        "tests"
    );
}

#[test]
fn test_ranges_detect_cfg_test_and_named_modules() {
    let source = r#"pub fn production() {}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests fail loudly"
)]
mod submission_tests {
    struct FaultRenderer;
    impl Renderer for FaultRenderer {}
}

mod integration_tests {
    fn helper() {}
}

#[cfg(test)]
fn helper_only_in_tests() {}"#;
    let cfg = cfg_test_decl_lines(source);
    // 0-based line indices: `mod submission_tests` is line 8 (index 7),
    // `fn helper_only_in_tests` is line 18 (index 17).
    assert!(cfg.contains(&7), "{:?}", cfg);
    assert!(cfg.contains(&17), "{:?}", cfg);
    assert!(!cfg.contains(&0), "{:?}", cfg);

    let ranges = test_ranges_from_source(source).unwrap();
    // FaultRenderer impl is line 10; helper inside integration_tests is line 14;
    // helper_only_in_tests is line 18.
    assert!(ranges.iter().any(|r| r.contains(10)), "{:?}", ranges);
    assert!(ranges.iter().any(|r| r.contains(14)), "{:?}", ranges);
    assert!(ranges.iter().any(|r| r.contains(18)), "{:?}", ranges);
    assert!(!ranges.iter().any(|r| r.contains(1)), "{:?}", ranges);
}

const CFG_IN_STRINGS_COMMENTS_SOURCE: &str = r##"pub fn real() {}

const IN_STRING: &str = "
#[cfg(test)]
pub fn in_string() {}
";

const IN_RAW: &str = r#"
#[cfg(test)]
pub fn in_raw() {}
"#;

/*
#[cfg(test)]
pub fn in_block_comment() {}
*/
// #[cfg(test)]
pub fn after_comment() {}

#[cfg(test)]
pub fn actual_test() {}

#[cfg(test)]
// comment between attr and item
fn after_comment_between() {}

#[cfg(test)] mod inline_tests {}
"##;

#[test]
fn cfg_test_inside_strings_and_comments_is_not_detected() {
    let source = CFG_IN_STRINGS_COMMENTS_SOURCE;
    let line_of = |needle: &str| source.lines().position(|l| l.contains(needle)).unwrap();
    let cfg = cfg_test_decl_lines(source);
    for fake in [
        "pub fn in_string",
        "pub fn in_raw",
        "pub fn in_block_comment",
        "pub fn after_comment",
    ] {
        assert!(
            !cfg.contains(&line_of(fake)),
            "false positive for {fake}: {cfg:?}"
        );
    }
    assert!(cfg.contains(&line_of("pub fn actual_test")), "{cfg:?}");
    assert!(
        cfg.contains(&line_of("fn after_comment_between")),
        "{cfg:?}"
    );
    assert!(cfg.contains(&line_of("mod inline_tests")), "{cfg:?}");
    assert!(!cfg.contains(&line_of("pub fn real")), "{cfg:?}");

    let ranges = test_ranges_from_source(source).unwrap();
    for fake in [
        "pub fn in_string",
        "pub fn in_raw",
        "pub fn in_block_comment",
        "pub fn after_comment",
    ] {
        let fake_line = line_of(fake) as u64 + 1;
        assert!(
            !ranges.iter().any(|r| r.contains(fake_line)),
            "false positive range for {fake}: {ranges:?}"
        );
    }
    for real in [
        "pub fn actual_test",
        "fn after_comment_between",
        "mod inline_tests",
    ] {
        let real_line = line_of(real) as u64 + 1;
        assert!(
            ranges.iter().any(|r| r.contains(real_line)),
            "missing range for {real}: {ranges:?}"
        );
    }
}
