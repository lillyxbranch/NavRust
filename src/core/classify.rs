use super::{NavError, CODE_AMBIGUOUS};
use std::sync::OnceLock;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestRange {
    /// 1-based inclusive start line.
    pub start_line: u64,
    /// 1-based inclusive end line.
    pub end_line: u64,
}
impl TestRange {
    pub fn contains(&self, line: u64) -> bool {
        line >= self.start_line && line <= self.end_line
    }
}

fn path_segments(path: &str) -> Vec<&str> {
    path.split('/').filter(|s| !s.is_empty()).collect()
}
fn dir_segments(path: &str) -> Vec<&str> {
    let segs = path_segments(path);
    if segs.len() > 1 {
        segs[..segs.len() - 1].to_vec()
    } else {
        Vec::new()
    }
}

/// Default path globs for the test classifier. They encode the historical
/// segment/basename rules: a `tests`/`test` directory segment (`**/tests/**`,
/// `**/test/**`) or a test basename (`tests.rs`, `test_*.rs`, `*_test.rs`,
/// `*_tests.rs`).
pub const DEFAULT_TEST_GLOBS: [&str; 6] = [
    "**/tests/**",
    "**/test/**",
    "**/tests.rs",
    "**/test_*.rs",
    "**/*_test.rs",
    "**/*_tests.rs",
];

/// Compile a glob into a `globset::GlobMatcher`.
/// `literal_separator=false` makes `*` span path separators; `**` always spans
/// directory boundaries.
pub fn compile_glob(
    pattern: &str,
    literal_separator: bool,
) -> Result<globset::GlobMatcher, String> {
    globset::GlobBuilder::new(pattern)
        .literal_separator(literal_separator)
        .build()
        .map(|g| g.compile_matcher())
        .map_err(|e| e.to_string())
}

/// Compiled path-level test globs for `[grouping] test_globs`.
///
/// Paths are normalized to forward slashes and matched against each
/// `globset::GlobMatcher` built with `literal_separator(false)`: matching is
/// case-sensitive and `*` is not stopped by separators, while `**` spans
/// directory boundaries (e.g. `**/tests/**` matches nested
/// `crates/a/tests/it.rs`). Inline `#[cfg(test)]` / test-module line ranges
/// are handled separately and always apply as `tests`.
#[derive(Debug, Clone)]
pub struct TestGlobs {
    patterns: Vec<String>,
    matchers: Vec<globset::GlobMatcher>,
}

impl TestGlobs {
    pub fn from_patterns(patterns: &[String]) -> Result<Self, String> {
        if patterns.is_empty() {
            return Err("test_globs must contain at least one pattern".to_string());
        }
        let mut stored = Vec::with_capacity(patterns.len());
        let mut compiled = Vec::with_capacity(patterns.len());
        for (idx, raw) in patterns.iter().enumerate() {
            if raw.trim().is_empty() {
                return Err(format!("test_globs[{idx}] must be non-empty"));
            }
            let matcher = compile_glob(raw, false)
                .map_err(|e| format!("test_globs[{idx}] is not a valid glob '{raw}': {e}"))?;
            stored.push(raw.clone());
            compiled.push(matcher);
        }
        Ok(Self {
            patterns: stored,
            matchers: compiled,
        })
    }

    pub fn matches(&self, path: &str) -> bool {
        let normalized = path.replace('\\', "/");
        self.matchers.iter().any(|m| m.is_match(&normalized))
    }

    pub fn patterns(&self) -> Vec<String> {
        self.patterns.clone()
    }
}

impl Default for TestGlobs {
    fn default() -> Self {
        let patterns: Vec<String> = DEFAULT_TEST_GLOBS.iter().map(|s| s.to_string()).collect();
        let matchers: Vec<globset::GlobMatcher> = DEFAULT_TEST_GLOBS
            .iter()
            .filter_map(|p| compile_glob(p, false).ok())
            .collect();
        Self { patterns, matchers }
    }
}

/// Process-wide compiled default test globs.
pub fn default_test_globs() -> &'static TestGlobs {
    static DEFAULT: OnceLock<TestGlobs> = OnceLock::new();
    DEFAULT.get_or_init(TestGlobs::default)
}

/// Path-only test classification using the default globs.
pub fn is_bench_path(path: &str) -> bool {
    let p = path.replace('\\', "/");
    dir_segments(&p)
        .iter()
        .any(|d| *d == "benches" || *d == "bench")
}
pub fn module_name_is_test(name: &str) -> bool {
    let n = name.trim();
    n == "tests"
        || n == "test"
        || n.starts_with("test_")
        || n.ends_with("_tests")
        || n.ends_with("_test")
}

/// Path-only grouping with explicit test globs.
/// Explicit test globs win over bench; bench is checked before src.
pub fn classify_group_with_globs(path: &str, test_globs: &TestGlobs) -> &'static str {
    if test_globs.matches(path) {
        return "tests";
    }
    if is_bench_path(path) {
        return "bench";
    }
    if path_segments(path).contains(&"src") {
        return "src";
    }
    "other"
}

/// Full classification including module/`#[cfg(test)]` line ranges and
/// explicit path test globs. `line` is 1-based. tests wins over bench;
/// bench is checked before src.
pub fn classify_group_at_with_globs(
    path: &str,
    line: u64,
    test_ranges: &[TestRange],
    test_globs: &TestGlobs,
) -> &'static str {
    if test_globs.matches(path) {
        return "tests";
    }
    if test_ranges.iter().any(|r| r.contains(line)) {
        return "tests";
    }
    if is_bench_path(path) {
        return "bench";
    }
    if path_segments(path).contains(&"src") {
        return "src";
    }
    "other"
}

/// The 15 public tool names (membership list; tools/list schema order may
/// differ and is defined in `src/mcp.rs`).
pub const KNOWN_TOOL_NAMES: [&str; 15] = [
    "outline",
    "symbol_search",
    "definition",
    "references",
    "symbol_source",
    "callers",
    "callees",
    "implementations",
    "context",
    "impact",
    "module_tree",
    "dependencies",
    "diff_context",
    "text_search",
    "changes_since",
];
pub const GROUP_ORDER: [&str; 4] = ["src", "tests", "bench", "other"];

// ---------- ambiguity ----------
#[derive(Debug, Clone)]
pub struct Candidate {
    pub name: String,
    pub kind: String,
    pub path: String,
    pub line: u64, // 1-based
}
pub fn format_ambiguous(symbol: &str, candidates: &[Candidate]) -> NavError {
    let mut msg = format!(
        "symbol '{}' is ambiguous: {} distinct definitions",
        symbol,
        candidates.len()
    );
    for c in candidates.iter().take(10) {
        msg.push_str(&format!(
            "\n- {} [{}] {}:{}",
            c.name, c.kind, c.path, c.line
        ));
    }
    if candidates.len() > 10 {
        msg.push_str(&format!("\n- ... and {} more", candidates.len() - 10));
    }
    NavError::new(
        CODE_AMBIGUOUS,
        msg,
        "add a kind or glob filter, or use a position target (path/line/character) to disambiguate",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_and_range_classification() {
        let classify = |p: &str| classify_group_with_globs(p, default_test_globs());
        let classify_at = |p: &str, line: u64, ranges: &[TestRange]| {
            classify_group_at_with_globs(p, line, ranges, default_test_globs())
        };
        assert_eq!(classify("crates/a/src/lib.rs"), "src");
        assert_eq!(classify("crates/accounting/src/ledger/tests.rs"), "tests");
        assert_eq!(classify("crates/backtest/tests/x.rs"), "tests");
        assert_eq!(classify("crates/backtest/src/engine.rs"), "src");
        assert_eq!(classify("crates/bench/tests/y.rs"), "tests");
        assert_eq!(classify("crates/bench/src/main.rs"), "bench");
        assert_eq!(classify("crates/a/tests/it.rs"), "tests");
        assert_eq!(classify("crates/a/src/test_helpers.rs"), "tests");
        assert_eq!(classify("crates/a/src/foo_test.rs"), "tests");
        assert_eq!(classify("crates/a/src/foo_tests.rs"), "tests");
        assert_eq!(classify("crates/a/benches/b.rs"), "bench");
        assert_eq!(classify("examples/foo/main.rs"), "other");
        assert_eq!(classify("build.rs"), "other");
        assert_eq!(classify("xtask/src/main.rs"), "src");
        assert_eq!(classify("src/lib.rs"), "src");
        // test-range classification (line-based, tests wins over bench)
        let ranges = vec![TestRange {
            start_line: 7665,
            end_line: 7770,
        }];
        assert_eq!(
            classify_at("crates/backtest/src/engine.rs", 7701, &ranges),
            "tests"
        );
        assert_eq!(
            classify_at("crates/backtest/src/engine.rs", 1103, &ranges),
            "src"
        );
        assert_eq!(
            classify_at("crates/bench/src/main.rs", 10, &ranges),
            "bench"
        );
        assert_eq!(
            classify_at("crates/bench/src/main.rs", 7665, &ranges),
            "tests"
        );
    }

    #[test]
    fn ambiguous_symbol_error_lists_candidates() {
        let cands = vec![
            Candidate {
                name: "HoldoutGrant".into(),
                kind: "STRUCT".into(),
                path: "crates/store/src/runs.rs".into(),
                line: 807,
            },
            Candidate {
                name: "StoreError::HoldoutGrant".into(),
                kind: "ENUM_MEMBER".into(),
                path: "crates/store/src/error.rs".into(),
                line: 234,
            },
        ];
        let e = format_ambiguous("HoldoutGrant", &cands);
        assert_eq!(e.code, CODE_AMBIGUOUS);
        assert!(e.message.contains("runs.rs:807"));
        assert!(e.message.contains("error.rs:234"));
        assert!(e.message.contains("StoreError::HoldoutGrant"));
        assert!(e.hint.contains("kind") && e.hint.contains("glob"));
    }
}
