//! text_search behavior: in-process ripgrep-library search over a temporary
//! fixture tree. No rust-analyzer or daemon needed.

mod common;

use common::write;
use navrust::core::CODE_STALE_CURSOR;
use navrust::text_search::*;

fn fixture() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(root, ".gitignore", "ignored.txt\ntarget/\n");
    write(
        root,
        "crates/a/src/lib.rs",
        r#"pub fn needle() {}
pub const PATTERN: &str = "a.b";
pub const ALSO: &str = "axb";
pub fn mixed_case() -> &'static str { "Needle" }
#[cfg(test)]
mod tests {
    #[test]
    fn needle_in_inline_tests() {}
}
"#,
    );
    write(
        root,
        "crates/a/tests/it.rs",
        "#[test]\nfn needle_test() {}\n",
    );
    write(root, "crates/a/benches/bench.rs", "fn bench_needle() {}\n");
    write(root, "notes/note.md", "needle in docs\n");
    write(root, "ignored.txt", "needle in ignored file\n");
    write(root, "target/skip.rs", "pub fn needle_skipped() {}\n");
    let long_line = format!("needle {}", "x".repeat(260));
    write(root, "notes/long.md", &format!("{}\n", long_line));
    dir
}

fn opts(query: &str) -> TextSearchOptions {
    TextSearchOptions {
        query: query.to_string(),
        ..Default::default()
    }
}

fn assert_needle_counts(r: &TextSearchResult) {
    // src: needle + mixed_case (smart-case matches "Needle"),
    // tests: needle_in_inline_tests (#[cfg(test)] -> tests!) + tests/it.rs,
    // bench: bench_needle; other: notes/note.md + notes/long.md
    assert_eq!(r.total_matches, 7, "{}", r.text);
    assert_eq!(r.total_files, 5, "{}", r.text);
    assert!(
        r.text.starts_with("total: 7 matches in 5 files\n"),
        "{}",
        r.text
    );
    assert!(r.text.contains("showing: 7 of 7"), "{}", r.text);
    assert!(r.text.contains("truncated: false"), "{}", r.text);
    assert!(r.text.contains("src: 2"), "{}", r.text);
    assert!(r.text.contains("tests: 2"), "{}", r.text);
    assert!(r.text.contains("bench: 1"), "{}", r.text);
    assert!(r.text.contains("other: 2"), "{}", r.text);
    assert!(r.text.contains("crates/a/src/lib.rs (3):"), "{}", r.text);
    assert!(
        r.text
            .contains("crates/a/src/lib.rs:1:8: pub fn needle() {}"),
        "{}",
        r.text
    );
    assert!(r.text.contains("crates/a/tests/it.rs (1):"), "{}", r.text);
    assert!(
        r.text.contains("crates/a/benches/bench.rs (1):"),
        "{}",
        r.text
    );
    assert!(r.text.contains("notes/note.md (1):"), "{}", r.text);
    assert!(
        r.text
            .contains("crates/a/src/lib.rs:8:8: fn needle_in_inline_tests() {}"),
        "{}",
        r.text
    );
    // gitignored and target skipped
    assert!(!r.text.contains("ignored.txt"), "{}", r.text);
    assert!(!r.text.contains("target/skip.rs"), "{}", r.text);
}

#[test]
fn text_search_counts_groups_and_respects_gitignore() {
    let fixture = fixture();
    let root = fixture.path();
    let r = run_text_search(root, &opts("needle")).unwrap();
    assert_needle_counts(&r);
    let none = run_text_search(root, &opts("definitely_not_here_xyz")).unwrap();
    assert_eq!(none.total_matches, 0);
    assert!(
        none.text.contains("total: 0 matches in 0 files"),
        "{}",
        none.text
    );
    assert!(none.text.contains("0 matches"), "{}", none.text);
}

#[test]
fn text_search_glob_filter() {
    let fixture = fixture();
    let root = fixture.path();
    let mut o = opts("needle");
    o.glob = Some("crates/a/**".to_string());
    let r = run_text_search(root, &o).unwrap();
    assert_eq!(r.total_matches, 5, "{}", r.text);
    assert!(
        r.matches.iter().all(|m| m.path.starts_with("crates/a/")),
        "{:?}",
        r.matches
    );
    assert!(!r.text.contains("notes/note.md"), "{}", r.text);

    let mut md = opts("needle");
    md.glob = Some("*.md".to_string());
    let r2 = run_text_search(root, &md).unwrap();
    assert_eq!(r2.total_matches, 2, "{}", r2.text);
    assert!(
        r2.matches.iter().all(|m| m.path.ends_with(".md")),
        "{:?}",
        r2.matches
    );

    let mut bad = opts("needle");
    bad.glob = Some("crates/[".to_string());
    assert!(run_text_search(root, &bad).is_err());
}

#[test]
fn text_search_fixed_string_and_case_modes() {
    let fixture = fixture();
    let root = fixture.path();
    // regex a.b matches both a.b and axb; fixed_string only the literal a.b
    let regex = run_text_search(root, &opts("a\\.b")).unwrap();
    assert_eq!(regex.total_matches, 1, "{}", regex.text);
    let regex_dot = run_text_search(root, &opts("a.b")).unwrap();
    assert_eq!(regex_dot.total_matches, 2, "{}", regex_dot.text);
    let mut fixed = opts("a.b");
    fixed.fixed_string = true;
    let fixed = run_text_search(root, &fixed).unwrap();
    assert_eq!(fixed.total_matches, 1, "{}", fixed.text); // literal "a.b" only in the PATTERN line

    // smart case: lowercase query is case-insensitive -> matches "Needle"
    let smart = run_text_search(root, &opts("needle")).unwrap();
    assert!(
        smart.matches.iter().any(|m| m.text.contains("Needle")),
        "{:?}",
        smart.matches
    );
    // sensitive: lowercase does not match "Needle"
    let mut sensitive = opts("needle");
    sensitive.case = CaseMode::Sensitive;
    let sensitive = run_text_search(root, &sensitive).unwrap();
    assert!(
        !sensitive.matches.iter().any(|m| m.text.contains("Needle")),
        "{:?}",
        sensitive.matches
    );
    // smart case with uppercase pattern stays sensitive
    let smart_upper = run_text_search(root, &opts("Needle")).unwrap();
    assert_eq!(smart_upper.total_matches, 1, "{}", smart_upper.text);
    // insensitive matches both needle and Needle
    let mut insensitive = opts("needle");
    insensitive.case = CaseMode::Insensitive;
    let insensitive = run_text_search(root, &insensitive).unwrap();
    assert!(
        insensitive
            .matches
            .iter()
            .any(|m| m.text.contains("Needle")),
        "{:?}",
        insensitive.matches
    );

    assert!(CaseMode::parse(Some("smart")).is_ok());
    assert!(CaseMode::parse(Some("bogus")).is_err());
}

fn collect_search_page_lines(
    page: &TextSearchResult,
    pages: usize,
    collected: &mut Vec<(u64, String)>,
) {
    for line in page.text.lines() {
        let Some(rest) = line.strip_prefix("crates/p/src/lib.rs:") else {
            continue;
        };
        let Some((ln, _)) = rest.split_once(':') else {
            continue;
        };
        let ln: u64 = ln.parse().unwrap();
        assert!(
            !collected.iter().any(|(l, _)| *l == ln),
            "duplicate line {} on page {}",
            ln,
            pages
        );
        collected.push((ln, line.to_string()));
    }
}

fn collect_search_pages(root: &std::path::Path) -> (usize, Vec<(u64, String)>) {
    let mut collected: Vec<(u64, String)> = Vec::new();
    let mut cursor: Option<String> = None;
    let mut pages = 0;
    loop {
        let mut o = opts("needle");
        o.max_chars = 1000;
        o.cursor = cursor.clone();
        let page = run_text_search(root, &o).unwrap();
        assert!(page.text.chars().count() <= 1000, "page {} too long", pages);
        assert!(
            page.text.contains("total: 40 matches in 1 files"),
            "{}",
            page.text
        );
        collect_search_page_lines(&page, pages, &mut collected);
        pages += 1;
        assert!(pages < 30, "too many pages");
        match page.text.lines().find_map(|l| l.strip_prefix("cursor: ")) {
            Some(c) => cursor = Some(c.to_string()),
            None => break,
        }
    }
    (pages, collected)
}

#[test]
fn text_search_budget_slicing_cursor_pages_and_stale_cursor() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut content = String::new();
    for i in 1..=40 {
        content.push_str(&format!("needle line {} with some padding text\n", i));
    }
    write(root, "crates/p/src/lib.rs", &content);
    let mut o = opts("needle");
    o.max_chars = 1000;
    let first = run_text_search(root, &o).unwrap();
    assert!(first.truncated, "{}", first.text);
    assert!(
        first.text.chars().count() <= 1000,
        "{}",
        first.text.chars().count()
    );
    assert!(
        first.text.contains("total: 40 matches in 1 files"),
        "{}",
        first.text
    );
    let (pages, collected) = collect_search_pages(root);
    assert!(pages > 1, "expected multiple pages");
    assert_eq!(collected.len(), 40);
    let lines: Vec<u64> = collected.iter().map(|(l, _)| *l).collect();
    let mut sorted = lines.clone();
    sorted.sort_unstable();
    assert_eq!(lines, sorted);
    // stale cursor: change line text while keeping 40 matches
    let changed: String = content.replace("padding text", "padding text CHANGED");
    write(root, "crates/p/src/lib.rs", &changed);
    let mut o = opts("needle");
    o.max_chars = 1000;
    o.cursor = Some(
        first
            .text
            .lines()
            .find_map(|l| l.strip_prefix("cursor: "))
            .unwrap()
            .to_string(),
    );
    let err = run_text_search(root, &o).unwrap_err();
    assert_eq!(err.code, CODE_STALE_CURSOR, "{}", err.message);
}

#[test]
fn text_search_raw_chars_and_line_trimming() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let long_line = format!("   needle {}", "y".repeat(260));
    let short_line = "needle short";
    write(
        root,
        "src/lib.rs",
        &format!("{}\n{}\n", long_line, short_line),
    );
    let r = run_text_search(root, &opts("needle")).unwrap();
    // raw_chars = sum of original matched line lengths (chars, excluding newline)
    let expected = long_line.chars().count() + short_line.chars().count();
    assert_eq!(r.raw_chars, expected);
    assert_eq!(r.total_matches, 2);
    let long_match = r.matches.iter().find(|m| m.line == 1).unwrap();
    assert!(
        long_match.text.ends_with(" [trimmed]"),
        "{}",
        long_match.text
    );
    // 200 chars + " [trimmed]"
    assert_eq!(
        long_match.text.chars().count(),
        200 + " [trimmed]".chars().count()
    );
    assert_eq!(
        r.matches.iter().find(|m| m.line == 2).unwrap().text,
        "needle short"
    );
    assert!(
        r.text.contains("src/lib.rs:2:1: needle short"),
        "{}",
        r.text
    );
}
