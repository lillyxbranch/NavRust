//! `text_search`: in-process ripgrep-library text search.
//!
//! Uses `grep-searcher` (`SearcherBuilder` + a custom `Sink` that counts every
//! matching line in one full pass), `grep-regex` (`RegexMatcherBuilder`),
//! `ignore` (`WalkBuilder`, gitignore-aware, hidden/`.git`/`target` skipped)
//! and `globset` for the optional glob filter. No `rg` subprocess is used.
//!
//! `raw_chars` definition for this tool: the sum, over every matching line in
//! the full result set, of that line's character count excluding its line
//! terminator, measured before line-text trimming/capping and before budget
//! slicing.

use crate::core::page_header_lines;
use crate::core::*;
use globset::{GlobBuilder, GlobMatcher};
use grep_matcher::Matcher;
use grep_regex::{RegexMatcher, RegexMatcherBuilder};
use grep_searcher::{BinaryDetection, Searcher, SearcherBuilder, Sink, SinkMatch};
use serde_json::json;
use std::path::{Path, PathBuf};

/// Maximum displayed characters per matched line (lines longer than this are
/// capped and marked with ` [trimmed]`).
pub const LINE_TEXT_CAP: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaseMode {
    Smart,
    Sensitive,
    Insensitive,
}

impl CaseMode {
    pub fn parse(s: Option<&str>) -> NResult<Self> {
        match s {
            None | Some("smart") => Ok(CaseMode::Smart),
            Some("sensitive") => Ok(CaseMode::Sensitive),
            Some("insensitive") => Ok(CaseMode::Insensitive),
            Some(other) => Err(NavError::invalid_args(format!(
                "case must be smart, sensitive or insensitive (got '{other}')"
            ))),
        }
    }
    pub fn as_str(&self) -> &'static str {
        match self {
            CaseMode::Smart => "smart",
            CaseMode::Sensitive => "sensitive",
            CaseMode::Insensitive => "insensitive",
        }
    }
}

#[derive(Debug, Clone)]
pub struct TextSearchOptions {
    pub query: String,
    pub fixed_string: bool,
    pub case: CaseMode,
    pub glob: Option<String>,
    pub max_chars: usize,
    pub cursor: Option<String>,
    /// Path-level test globs from `[grouping] test_globs` (defaults match
    /// the built-in test path rules).
    pub test_globs: TestGlobs,
}

impl Default for TextSearchOptions {
    fn default() -> Self {
        Self {
            query: String::new(),
            fixed_string: false,
            case: CaseMode::Smart,
            glob: None,
            max_chars: DEFAULT_MAX_CHARS,
            cursor: None,
            test_globs: TestGlobs::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextSearchMatch {
    pub path: String,
    /// 1-based line number.
    pub line: u64,
    /// 1-based character column of the first match on the line (measured on the original line).
    pub col: u64,
    /// Trimmed/capped display text of the line.
    pub text: String,
}

#[derive(Debug, Clone)]
pub struct TextSearchResult {
    pub text: String,
    pub truncated: bool,
    /// Sum of matched line lengths in chars, pre-budget (see module docs).
    pub raw_chars: usize,
    pub total_matches: usize,
    pub total_files: usize,
    pub fingerprint: String,
    /// All matching lines in final grouped order.
    pub matches: Vec<TextSearchMatch>,
}

struct Collector<'a> {
    matcher: &'a RegexMatcher,
    file: String,
    lines: Vec<TextSearchMatch>,
    raw_chars: usize,
}

impl<'a> Sink for Collector<'a> {
    type Error = std::io::Error;

    fn matched(&mut self, _searcher: &Searcher, mat: &SinkMatch<'_>) -> Result<bool, Self::Error> {
        let mut bytes = mat.bytes();
        if bytes.ends_with(b"\n") {
            bytes = &bytes[..bytes.len() - 1];
        }
        if bytes.ends_with(b"\r") {
            bytes = &bytes[..bytes.len() - 1];
        }
        let line_str = String::from_utf8_lossy(bytes);
        self.raw_chars += line_str.chars().count();
        let line_no = mat.line_number().unwrap_or(0);
        let col = match self.matcher.find(bytes) {
            Ok(Some(m)) => char_column(&line_str, m.start()),
            _ => 1,
        };
        let text = display_line_text(&line_str);
        self.lines.push(TextSearchMatch {
            path: self.file.clone(),
            line: line_no,
            col,
            text,
        });
        Ok(true)
    }
}

fn char_column(line: &str, byte_offset: usize) -> u64 {
    line.char_indices()
        .take_while(|(i, _)| *i < byte_offset)
        .count() as u64
        + 1
}

/// Trim surrounding whitespace and cap display text at [`LINE_TEXT_CAP`]
/// chars, appending ` [trimmed]` when capped.
pub fn display_line_text(line: &str) -> String {
    let trimmed = line.trim();
    let mut chars = trimmed.chars();
    let prefix: String = chars.by_ref().take(LINE_TEXT_CAP).collect();
    if chars.next().is_some() {
        format!("{} [trimmed]", prefix)
    } else {
        prefix
    }
}

fn build_matcher(opts: &TextSearchOptions) -> NResult<RegexMatcher> {
    let mut b = RegexMatcherBuilder::new();
    b.fixed_strings(opts.fixed_string);
    match opts.case {
        CaseMode::Smart => {
            b.case_smart(true);
            b.case_insensitive(false);
        }
        CaseMode::Sensitive => {
            b.case_smart(false);
            b.case_insensitive(false);
        }
        CaseMode::Insensitive => {
            b.case_smart(false);
            b.case_insensitive(true);
        }
    }
    b.build(&opts.query).map_err(|e| {
        let mut err = NavError::invalid_args(format!("invalid query regex: {e}"));
        err.hint = "escape regex metacharacters or pass fixed_string=true".to_string();
        err
    })
}

fn build_glob(glob: &Option<String>) -> NResult<Option<GlobMatcher>> {
    let Some(pattern) = glob else {
        return Ok(None);
    };
    let glob = GlobBuilder::new(pattern)
        .literal_separator(false)
        .build()
        .map_err(|e| NavError::invalid_args(format!("invalid glob '{pattern}': {e}")))?;
    Ok(Some(glob.compile_matcher()))
}

fn walk_text_files(root: &Path, glob: &Option<GlobMatcher>) -> Vec<(String, PathBuf)> {
    let mut builder = ignore::WalkBuilder::new(root);
    builder
        .hidden(true)
        .parents(false)
        .require_git(false)
        .follow_links(false)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .filter_entry(|e| {
            let is_dir = e.file_type().map(|t| t.is_dir()).unwrap_or(false);
            if is_dir {
                let name = e.file_name().to_string_lossy();
                return name != ".git" && name != "target";
            }
            true
        });
    let mut files: Vec<(String, PathBuf)> = Vec::new();
    for dent in builder.build().flatten() {
        if !dent.file_type().map(|t| t.is_file()).unwrap_or(false) {
            continue;
        }
        let rel = dent
            .path()
            .strip_prefix(root)
            .unwrap_or(dent.path())
            .to_string_lossy()
            .replace('\\', "/");
        if let Some(g) = glob {
            if !g.is_match(&rel) {
                continue;
            }
        }
        files.push((rel, dent.path().to_path_buf()));
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    files
}

fn group_index(group: &str) -> usize {
    GROUP_ORDER
        .iter()
        .position(|g| *g == group)
        .unwrap_or(GROUP_ORDER.len())
}

struct PageView<'a> {
    matches: &'a [TextSearchMatch],
    groups: &'a [String],
    header_lines: &'a [String],
    group_summary: &'a [(String, usize)],
    total_files: usize,
    file_totals: &'a std::collections::BTreeMap<String, usize>,
}

fn render_page(view: &PageView<'_>, offset: usize, end: usize, cursor: Option<&str>) -> String {
    let total = view.matches.len();
    let total_line = format!("total: {} matches in {} files", total, view.total_files);
    let mut lines = page_header_lines(&total_line, end - offset, total, end < total, cursor);
    lines.extend(view.header_lines.iter().cloned());
    for (g, n) in view.group_summary {
        lines.push(format!("{}: {}", g, n));
    }
    let mut cur_group: Option<&str> = None;
    let mut cur_file: Option<&str> = None;
    for i in offset..end {
        let m = &view.matches[i];
        let g = view.groups[i].as_str();
        let file_total = view.file_totals.get(&m.path).copied().unwrap_or(0);
        if cur_group != Some(g) {
            lines.push(format!("{}:", g));
            cur_group = Some(g);
        }
        if cur_file != Some(m.path.as_str()) {
            lines.push(format!("{} ({}):", m.path, file_total));
            cur_file = Some(m.path.as_str());
        }
        lines.push(format!("{}:{}:{}: {}", m.path, m.line, m.col, m.text));
    }
    let mut s = lines.join("\n");
    s.push('\n');
    s
}

fn text_result(
    text: String,
    truncated: bool,
    raw_chars: usize,
    total_matches: usize,
    total_files: usize,
    fingerprint: String,
    matches: Vec<TextSearchMatch>,
) -> TextSearchResult {
    TextSearchResult {
        text,
        truncated,
        raw_chars,
        total_matches,
        total_files,
        fingerprint,
        matches,
    }
}

fn test_ranges_for_file(rel: &str, abs: &Path) -> Vec<crate::core::TestRange> {
    if !rel.ends_with(".rs") {
        return Vec::new();
    }
    std::fs::read_to_string(abs)
        .ok()
        .and_then(|source| crate::backend::test_ranges_from_source(&source).ok())
        .unwrap_or_default()
}

fn collect_file(
    searcher: &mut Searcher,
    matcher: &RegexMatcher,
    rel: &str,
    abs: &Path,
    test_globs: &TestGlobs,
) -> Option<(usize, Vec<(TextSearchMatch, String)>)> {
    let mut collector = Collector {
        matcher,
        file: rel.to_string(),
        lines: Vec::new(),
        raw_chars: 0,
    };
    if searcher.search_path(matcher, abs, &mut collector).is_err() {
        return None;
    }
    if collector.lines.is_empty() {
        return None;
    }
    let raw_chars = collector.raw_chars;
    let ranges = test_ranges_for_file(rel, abs);
    let out = collector
        .lines
        .into_iter()
        .map(|m| {
            let group = classify_group_at_with_globs(rel, m.line, &ranges, test_globs).to_string();
            (m, group)
        })
        .collect();
    Some((raw_chars, out))
}

fn collect_all_matches(
    searcher: &mut Searcher,
    matcher: &RegexMatcher,
    files: &[(String, PathBuf)],
    test_globs: &TestGlobs,
) -> (usize, Vec<(TextSearchMatch, String)>) {
    let mut raw_chars = 0usize;
    let mut all: Vec<(TextSearchMatch, String)> = Vec::new();
    for (rel, abs) in files {
        if let Some((file_raw, mut rows)) = collect_file(searcher, matcher, rel, abs, test_globs) {
            raw_chars += file_raw;
            all.append(&mut rows);
        }
    }
    (raw_chars, all)
}

fn sort_and_group(
    mut all: Vec<(TextSearchMatch, String)>,
) -> (Vec<String>, Vec<TextSearchMatch>, Vec<(String, usize)>) {
    all.sort_by(|(a, ga), (b, gb)| {
        group_index(ga)
            .cmp(&group_index(gb))
            .then_with(|| a.path.cmp(&b.path))
            .then_with(|| a.line.cmp(&b.line))
            .then_with(|| a.col.cmp(&b.col))
            .then_with(|| a.text.cmp(&b.text))
    });
    let mut group_summary: Vec<(String, usize)> = Vec::new();
    for g in GROUP_ORDER {
        let n = all.iter().filter(|(_, x)| x == g).count();
        if n > 0 {
            group_summary.push((g.to_string(), n));
        }
    }
    let mut groups: Vec<String> = Vec::with_capacity(all.len());
    let mut matches: Vec<TextSearchMatch> = Vec::with_capacity(all.len());
    for (m, g) in all {
        groups.push(g);
        matches.push(m);
    }
    (groups, matches, group_summary)
}

fn file_totals(matches: &[TextSearchMatch]) -> std::collections::BTreeMap<String, usize> {
    let mut totals: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    for m in matches {
        *totals.entry(m.path.clone()).or_insert(0) += 1;
    }
    totals
}

fn text_query_hash(query: &str, opts: &TextSearchOptions) -> String {
    let normalized = json!({
        "query": query,
        "fixed_string": opts.fixed_string,
        "case": opts.case.as_str(),
        "glob": opts.glob,
    });
    query_hash("text_search", &normalized)
}

fn text_fingerprint(matches: &[TextSearchMatch]) -> String {
    let render_lines: Vec<String> = matches
        .iter()
        .map(|m| format!("{}:{}:{}: {}", m.path, m.line, m.col, m.text))
        .collect();
    fingerprint_lines(&render_lines)
}

fn text_header_line(query: &str, opts: &TextSearchOptions) -> String {
    let glob_suffix = match &opts.glob {
        Some(g) => format!(" glob={:?}", g),
        None => String::new(),
    };
    format!(
        "text_search: query={:?} fixed_string={} case={}{}",
        query,
        opts.fixed_string,
        opts.case.as_str(),
        glob_suffix
    )
}

fn render_zero_page(header_lines: &[String]) -> String {
    let mut lines = page_header_lines("total: 0 matches in 0 files", 0, 0, false, None);
    lines.extend(header_lines.iter().cloned());
    lines.push("0 matches".to_string());
    let mut text = lines.join("\n");
    text.push('\n');
    text
}

fn greedy_text_end(
    view: &PageView<'_>,
    max_chars: usize,
    offset: usize,
    qhash: &str,
    fp: &str,
) -> usize {
    let total = view.matches.len();
    let mut end = offset;
    while end < total {
        let trial = end + 1;
        let has_more = trial < total;
        let cursor = has_more.then(|| build_cursor(trial, qhash, total, fp));
        let rendered = render_page(view, offset, trial, cursor.as_deref());
        if rendered.chars().count() <= max_chars {
            end = trial;
        } else {
            break;
        }
    }
    end
}

fn render_oversized_match(
    view: &PageView<'_>,
    max_chars: usize,
    offset: usize,
    qhash: &str,
    fp: &str,
) -> String {
    let total = view.matches.len();
    let has_more = offset + 1 < total;
    let cursor = has_more.then(|| build_cursor(offset + 1, qhash, total, fp));
    let full = render_page(view, offset, offset + 1, cursor.as_deref());
    full.chars().take(max_chars).collect()
}

/// Execute `text_search` in-process against `root` and return the shaped page.
fn render_text_search_page(
    view: &PageView<'_>,
    opts: &TextSearchOptions,
    qhash: &str,
    fp: &str,
) -> NResult<(String, bool)> {
    let total = view.matches.len();
    if total == 0 {
        return Ok((render_zero_page(view.header_lines), false));
    }
    let offset = validate_cursor_offset(opts.cursor.as_deref(), qhash, total, fp)?;
    let end = greedy_text_end(view, opts.max_chars, offset, qhash, fp);
    if end == offset && end < total {
        return Ok((
            render_oversized_match(view, opts.max_chars, offset, qhash, fp),
            true,
        ));
    }
    let has_more = end < total;
    let cursor = has_more.then(|| build_cursor(end, qhash, total, fp));
    let text = render_page(view, offset, end, cursor.as_deref());
    Ok((text, has_more))
}

/// Execute `text_search` in-process against `root` and return the shaped page.
pub fn run_text_search(root: &Path, opts: &TextSearchOptions) -> NResult<TextSearchResult> {
    let query = opts.query.trim();
    if query.is_empty() {
        return Err(NavError::invalid_args(
            "query is required and must be a non-empty string",
        ));
    }
    let matcher = build_matcher(opts)?;
    let glob = build_glob(&opts.glob)?;
    let files = walk_text_files(root, &glob);
    let mut searcher: Searcher = SearcherBuilder::new()
        .line_number(true)
        .binary_detection(BinaryDetection::quit(0))
        .build();
    let (raw_chars, all) = collect_all_matches(&mut searcher, &matcher, &files, &opts.test_globs);
    let (groups, matches, group_summary) = sort_and_group(all);
    let totals = file_totals(&matches);
    let total_files = totals.len();
    let total = matches.len();
    let qhash = text_query_hash(query, opts);
    let fp = text_fingerprint(&matches);
    let header_lines = vec![text_header_line(query, opts)];
    let view = PageView {
        matches: &matches,
        groups: &groups,
        header_lines: &header_lines,
        group_summary: &group_summary,
        total_files,
        file_totals: &totals,
    };
    let (text, truncated) = render_text_search_page(&view, opts, &qhash, &fp)?;
    Ok(text_result(
        text,
        truncated,
        raw_chars,
        total,
        total_files,
        fp,
        matches,
    ))
}
