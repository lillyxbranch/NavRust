use crate::backend::snippet;
use crate::core::{NResult, NavError};
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangedHunk {
    pub path: String,
    /// 1-based inclusive new-file line range.
    pub start_line: u64,
    pub end_line: u64,
}

/// Parse the new-side range from a unified-diff hunk header like
/// `@@ -35,3 +35,3 @@`.
pub fn parse_hunk_new_range(header: &str) -> Option<(u64, u64)> {
    let rest = header.strip_prefix("@@")?;
    let plus = rest.find('+')?;
    let after = &rest[plus + 1..];
    let token = after.split([' ', '@']).next()?;
    let (start_s, count_s) = token.split_once(',').unwrap_or((token, "1"));
    let start: u64 = start_s.parse().ok()?;
    let count: u64 = count_s.parse().ok()?;
    if count == 0 {
        let l = start.max(1);
        Some((l, l))
    } else {
        Some((start.max(1), start + count - 1))
    }
}

/// Decode a git C-style quoted path (e.g. `"b/caf\303\251.rs"`).
/// Unquoted paths are returned unchanged.
fn simple_git_escape(c: u8) -> Option<u8> {
    let val = match c {
        b'a' => 7,
        b'b' => 8,
        b'f' => 12,
        b'n' => b'\n',
        b'r' => b'\r',
        b't' => b'\t',
        b'v' => 11,
        b'\\' => b'\\',
        b'"' => b'"',
        _ => return None,
    };
    Some(val)
}

fn decode_git_octal(bytes: &[u8], i: &mut usize) -> u8 {
    let mut val: u32 = 0;
    let mut count = 0usize;
    while *i + 1 < bytes.len() && count < 3 && (b'0'..=b'7').contains(&bytes[*i + 1]) {
        val = val * 8 + (bytes[*i + 1] - b'0') as u32;
        *i += 1;
        count += 1;
    }
    *i += 1;
    val as u8
}

/// Decode a git C-style quoted path (e.g. `"b/caf\303\251.rs"`).
/// Unquoted paths are returned unchanged.
pub fn unquote_git_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() < 2 || !trimmed.starts_with('"') || !trimmed.ends_with('"') {
        return trimmed.to_string();
    }
    let inner = &trimmed[1..trimmed.len() - 1];
    let bytes = inner.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] != b'\\' || i + 1 >= bytes.len() {
            out.push(bytes[i]);
            i += 1;
            continue;
        }
        let c = bytes[i + 1];
        if (b'0'..=b'7').contains(&c) {
            out.push(decode_git_octal(bytes, &mut i));
            continue;
        }
        out.push(simple_git_escape(c).unwrap_or(c));
        i += 2;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Parse `git diff -U0` text into changed new-side line ranges per file.
fn diff_target_path(rest: &str) -> Option<String> {
    let unquoted = unquote_git_path(rest.trim());
    if unquoted == "/dev/null" {
        return None;
    }
    Some(unquoted.strip_prefix("b/").unwrap_or(&unquoted).to_string())
}

/// Parse `git diff -U0` text into changed new-side line ranges per file.
pub fn parse_git_diff_u0(diff_text: &str) -> Vec<ChangedHunk> {
    let mut out: Vec<ChangedHunk> = Vec::new();
    let mut current: Option<String> = None;
    for line in diff_text.lines() {
        if let Some(rest) = line.strip_prefix("+++ ") {
            current = diff_target_path(rest);
            continue;
        }
        let Some(path) = &current else {
            continue;
        };
        if !line.starts_with("@@ ") {
            continue;
        }
        if let Some((s, e)) = parse_hunk_new_range(line) {
            out.push(ChangedHunk {
                path: path.clone(),
                start_line: s,
                end_line: e,
            });
        }
    }
    out
}

pub fn git_diff_hunks(root: &Path, base: &str) -> NResult<Vec<ChangedHunk>> {
    let check = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["rev-parse", "--is-inside-work-tree"])
        .output()
        .map_err(|e| NavError::backend_failed(format!("cannot run git: {e}")))?;
    if !check.status.success() || String::from_utf8_lossy(&check.stdout).trim() != "true" {
        return Err(NavError::backend_failed(format!(
            "not a git repository (or git unavailable): {}",
            root.display()
        )));
    }
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args([
            "-c",
            "core.quotePath=false",
            "diff",
            "-U0",
            "--no-color",
            "--no-ext-diff",
            base,
            "--",
            "*.rs",
        ])
        .output()
        .map_err(|e| NavError::backend_failed(format!("cannot run git diff: {e}")))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(NavError::invalid_args(format!(
            "git diff -U0 {} failed: {}",
            base,
            snippet(stderr.trim(), 400)
        )));
    }
    Ok(parse_git_diff_u0(&String::from_utf8_lossy(&out.stdout)))
}

pub fn git_untracked_rs(root: &Path) -> NResult<Vec<String>> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["ls-files", "--others", "--exclude-standard", "--", "*.rs"])
        .output()
        .map_err(|e| NavError::backend_failed(format!("cannot run git ls-files: {e}")))?;
    if !out.status.success() {
        return Err(NavError::backend_failed(format!(
            "git ls-files failed: {}",
            snippet(String::from_utf8_lossy(&out.stderr).trim(), 400)
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect())
}

pub(crate) fn path_matches_filters(path: &str, filters: &[String]) -> bool {
    if filters.is_empty() {
        return true;
    }
    filters.iter().any(|f| {
        let f = f.trim().trim_end_matches('/');
        path == f || path.starts_with(&format!("{f}/")) || path.starts_with(f)
    })
}

#[cfg(test)]
mod tests {
    use super::{parse_git_diff_u0, unquote_git_path, ChangedHunk};

    #[test]
    fn quoted_non_ascii_git_path_is_decoded() {
        let diff = concat!(
            "diff --git \"a/caf\\303\\251 file.rs\" \"b/caf\\303\\251 file.rs\"\n",
            "--- \"a/caf\\303\\251 file.rs\"\n",
            "+++ \"b/caf\\303\\251 file.rs\"\n",
            "@@ -1 +1 @@\n",
            "-old\n",
            "+new\n"
        );
        assert_eq!(
            parse_git_diff_u0(diff),
            vec![ChangedHunk {
                path: "café file.rs".to_string(),
                start_line: 1,
                end_line: 1,
            }]
        );
        assert_eq!(unquote_git_path("\"b/with space.rs\""), "b/with space.rs");
        assert_eq!(unquote_git_path("b/plain.rs"), "b/plain.rs");
    }
}
