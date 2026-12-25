use super::entries::{
    assemble_diff_entries, enrich_diff_callers, has_unmapped_entries, DiffCallerInfo, DiffEntry,
    HunksByPath,
};
use super::git::{git_diff_hunks, git_untracked_rs, path_matches_filters};
use crate::backend::{
    outline_symbol_spans_from_source, raw_of_rendered, BackendState, Ctx, ToolOutcome,
};
use crate::core::{
    fingerprint_lines, get_cursor_arg, query_hash, sha256_hex, shape_page, NResult, NavError,
    OversizePolicy, ShapeRequest,
};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

type DiffInputs = (
    HunksByPath,
    HashSet<String>,
    std::collections::BTreeSet<String>,
);

fn diff_inputs(root: &Path, base: &str, path_filters: &[String]) -> NResult<DiffInputs> {
    let mut hunks = git_diff_hunks(root, base)?;
    let mut untracked = git_untracked_rs(root)?;
    hunks.retain(|h| path_matches_filters(&h.path, path_filters));
    untracked.retain(|p| path_matches_filters(p, path_filters));
    let mut hunks_by_path: HunksByPath = std::collections::BTreeMap::new();
    for h in hunks {
        hunks_by_path.entry(h.path.clone()).or_default().push(h);
    }
    let untracked_set: HashSet<String> = untracked.into_iter().collect();
    let mut all_paths: std::collections::BTreeSet<String> = hunks_by_path.keys().cloned().collect();
    all_paths.extend(untracked_set.iter().cloned());
    Ok((hunks_by_path, untracked_set, all_paths))
}

/// Local (rust-analyzer-free) diff -> symbol entries. Used by tests and as
/// the structural half of the async collector.
pub fn collect_diff_entries_local(
    root: &Path,
    base: &str,
    path_filters: &[String],
) -> NResult<Vec<DiffEntry>> {
    let (hunks_by_path, untracked_set, all_paths) = diff_inputs(root, base, path_filters)?;
    let mut out = Vec::new();
    for path in all_paths {
        let abs = root.join(&path);
        let spans = std::fs::read_to_string(&abs)
            .ok()
            .and_then(|src| outline_symbol_spans_from_source(&src, &path).ok());
        out.extend(assemble_diff_entries(
            root,
            &path,
            &hunks_by_path,
            &untracked_set,
            spans,
        ));
    }
    Ok(out)
}

const DIFF_CACHE_CAP: usize = 8;
const DIFF_CACHE_TTL: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct DiffCacheKey {
    root: String,
    base: String,
    path_filters: Vec<String>,
    git_signature: String,
}

struct DiffCacheEntry {
    stored_at: Instant,
    entries: Vec<DiffEntry>,
}

static DIFF_CACHE: OnceLock<Mutex<HashMap<DiffCacheKey, DiffCacheEntry>>> = OnceLock::new();

fn diff_cache() -> &'static Mutex<HashMap<DiffCacheKey, DiffCacheEntry>> {
    DIFF_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn git_state_signature(root: &Path, base: &str) -> Option<String> {
    let run = |args: &[&str]| -> Option<Vec<u8>> {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .output()
            .ok()?;
        out.status.success().then_some(out.stdout)
    };
    let head = run(&["rev-parse", "HEAD"])?;
    let diff = run(&[
        "-c",
        "core.quotePath=false",
        "diff",
        "-U0",
        "--no-color",
        "--no-ext-diff",
        base,
        "--",
        "*.rs",
    ])?;
    let untracked = run(&["ls-files", "--others", "--exclude-standard", "--", "*.rs"])?;
    let mut material = String::new();
    material.push_str(&String::from_utf8_lossy(&head));
    material.push_str(&String::from_utf8_lossy(&diff));
    for raw in String::from_utf8_lossy(&untracked).lines() {
        let path = root.join(raw.trim());
        let body = std::fs::read_to_string(&path).unwrap_or_default();
        material.push_str(raw);
        material.push('\0');
        material.push_str(&body);
        material.push('\0');
    }
    Some(sha256_hex(&material))
}

fn make_diff_cache_key(root: &Path, base: &str, path_filters: &[String]) -> Option<DiffCacheKey> {
    let signature = git_state_signature(root, base)?;
    Some(DiffCacheKey {
        root: crate::core::canonical(root).display().to_string(),
        base: base.to_string(),
        path_filters: path_filters.to_vec(),
        git_signature: signature,
    })
}

fn diff_cache_get(key: &DiffCacheKey) -> Option<Vec<DiffEntry>> {
    let mut guard = diff_cache().lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    guard.retain(|_, entry| now.duration_since(entry.stored_at) < DIFF_CACHE_TTL);
    guard.get(key).map(|entry| entry.entries.clone())
}

fn diff_cache_put(key: DiffCacheKey, entries: Vec<DiffEntry>) {
    let mut guard = diff_cache().lock().unwrap_or_else(|e| e.into_inner());
    if guard.len() >= DIFF_CACHE_CAP {
        if let Some(oldest) = guard
            .iter()
            .min_by_key(|(_, entry)| entry.stored_at)
            .map(|(k, _)| k.clone())
        {
            guard.remove(&oldest);
        }
    }
    guard.insert(
        key,
        DiffCacheEntry {
            stored_at: Instant::now(),
            entries,
        },
    );
}

async fn compute_diff_entries(
    state: &BackendState,
    ctx: &mut Ctx,
    base: &str,
    path_filters: &[String],
) -> NResult<Vec<DiffEntry>> {
    let diff_root = state.root.clone();
    let base_owned = base.to_string();
    let filters_owned = path_filters.to_vec();
    let (hunks_by_path, untracked_set, all_paths) =
        tokio::task::spawn_blocking(move || diff_inputs(&diff_root, &base_owned, &filters_owned))
            .await
            .map_err(|e| NavError::backend_failed(format!("diff task failed: {e}")))??;
    let mut out = Vec::new();
    for path in all_paths {
        let abs = state.root.join(&path);
        let spans = match tokio::task::spawn_blocking(move || std::fs::read_to_string(&abs)).await {
            Ok(Ok(src)) => Some(state.outline_spans_cached(&path, &src).await?),
            Ok(Err(_)) => None,
            Err(e) => {
                return Err(NavError::backend_failed(format!(
                    "diff read task failed: {e}"
                )))
            }
        };
        out.extend(assemble_diff_entries(
            &state.root,
            &path,
            &hunks_by_path,
            &untracked_set,
            spans,
        ));
    }
    enrich_diff_callers(state, ctx, &mut out).await?;
    Ok(out)
}

/// Full async collector: git diff + content-keyed outline cache + caller
/// resolution via racli, with a bounded daemon-global cache for cursor pages.
pub(crate) async fn collect_diff_entries(
    state: &BackendState,
    ctx: &mut Ctx,
    base: &str,
    path_filters: &[String],
) -> NResult<Vec<DiffEntry>> {
    let key = {
        let root = state.root.clone();
        let base_owned = base.to_string();
        let filters_owned = path_filters.to_vec();
        tokio::task::spawn_blocking(move || make_diff_cache_key(&root, &base_owned, &filters_owned))
            .await
            .map_err(|e| NavError::backend_failed(format!("diff cache task failed: {e}")))?
    };
    if let Some(key) = &key {
        if let Some(hit) = diff_cache_get(key) {
            return Ok(hit);
        }
    }
    let out = compute_diff_entries(state, ctx, base, path_filters).await?;
    if let Some(key) = key {
        diff_cache_put(key, out.clone());
    }
    Ok(out)
}

struct DiffQuery {
    base: String,
    path_filters: Vec<String>,
    max: usize,
    cursor: Option<String>,
}

fn parse_diff_query(state: &BackendState, args: &Value) -> NResult<DiffQuery> {
    let base = match args.get("base") {
        None | Some(Value::Null) => "HEAD".to_string(),
        Some(Value::String(s)) if !s.trim().is_empty() => s.clone(),
        Some(_) => return Err(NavError::invalid_args("base must be a non-empty git rev")),
    };
    let path_filters: Vec<String> = match args.get("paths") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::String(s)) => s
            .split(',')
            .map(|x| x.trim().to_string())
            .filter(|x| !x.is_empty())
            .collect(),
        Some(_) => {
            return Err(NavError::invalid_args(
                "paths must be a comma-separated string",
            ))
        }
    };
    let max = state.parse_max_chars(args)?;
    let cursor = get_cursor_arg(args)?;
    Ok(DiffQuery {
        base,
        path_filters,
        max,
        cursor,
    })
}

fn push_diff_symbol_callers(
    items: &mut Vec<String>,
    production_callers: usize,
    test_callers: usize,
    callers_status: Option<&str>,
    callers: &[DiffCallerInfo],
) {
    if let Some(status) = callers_status {
        items.push(format!(
            "  callers: production={} tests={} {}",
            production_callers, test_callers, status
        ));
        return;
    }
    items.push(format!(
        "  callers: production={} tests={}",
        production_callers, test_callers
    ));
    for c in callers
        .iter()
        .take(super::entries::DIFF_CALLERS_PER_SYMBOL_CAP)
    {
        items.push(format!(
            "  {}: {} {}:{}:{}",
            c.group, c.name, c.path, c.line, c.col
        ));
    }
    if callers.len() > super::entries::DIFF_CALLERS_PER_SYMBOL_CAP {
        items.push(format!(
            "  continuation: {} of {} callers shown via callers",
            super::entries::DIFF_CALLERS_PER_SYMBOL_CAP,
            callers.len()
        ));
    }
}

fn push_diff_symbol(items: &mut Vec<String>, entry: &DiffEntry) {
    let DiffEntry::Symbol {
        path,
        start_line,
        end_line,
        name,
        kind,
        untracked,
        production_callers,
        test_callers,
        callers_status,
        callers,
    } = entry
    else {
        return;
    };
    items.push(format!(
        "{}:{}-{} {} [{}]{}",
        path,
        start_line,
        end_line,
        name,
        kind,
        if *untracked { " [untracked]" } else { "" }
    ));
    push_diff_symbol_callers(
        items,
        *production_callers,
        *test_callers,
        callers_status.as_deref(),
        callers,
    );
}

fn render_diff_items(entries: &[DiffEntry]) -> (Vec<String>, usize) {
    let mut items: Vec<String> = Vec::new();
    let mut changed_symbol_count = 0usize;
    for entry in entries {
        match entry {
            DiffEntry::Special { line_text, .. } => items.push(line_text.clone()),
            DiffEntry::Symbol { .. } => {
                changed_symbol_count += 1;
                push_diff_symbol(&mut items, entry);
            }
        }
    }
    (items, changed_symbol_count)
}

fn diff_headers(
    base: &str,
    path_filters: &[String],
    changed_symbol_count: usize,
    has_unmapped: bool,
) -> Vec<String> {
    let mut headers = vec![
        format!("diff_context: base {}", base),
        format!("changed_symbols: {}", changed_symbol_count),
    ];
    if !path_filters.is_empty() {
        headers.push(format!("paths: {}", path_filters.join(", ")));
    }
    if has_unmapped {
        headers
            .push("note: <unmapped> [NONE] = changed lines outside any outline symbol".to_string());
    }
    headers
}

pub(crate) async fn tool_diff_context(
    state: &BackendState,
    ctx: &mut Ctx,
    args: &Value,
) -> NResult<ToolOutcome> {
    let q = parse_diff_query(state, args)?;
    let entries = collect_diff_entries(state, ctx, &q.base, &q.path_filters).await?;
    if entries.is_empty() {
        let text = format!(
            "total: 0\nshowing: 0 of 0\ntruncated: false\ndiff_context: base {}\nno changes\n",
            q.base
        );
        return Ok(ToolOutcome::fresh(text, false, 0));
    }
    let (mut items, changed_symbol_count) = render_diff_items(&entries);
    if items.is_empty() {
        items.push("no changes".to_string());
    }
    let raw = raw_of_rendered(&items);
    let normalized = json!({"base": q.base, "paths": q.path_filters});
    let qh = query_hash("diff_context", &normalized);
    let fp = fingerprint_lines(&items);
    let has_unmapped = has_unmapped_entries(&entries);
    let headers = diff_headers(&q.base, &q.path_filters, changed_symbol_count, has_unmapped);
    let page = shape_page(ShapeRequest {
        items: &items,
        item_groups: None,
        group_summary: None,
        header_lines: &headers,
        footer_lines: &[],
        max_chars: q.max,
        cursor_raw: q.cursor.as_deref(),
        qhash: &qh,
        fingerprint: &fp,
        oversize: OversizePolicy::TruncateItem,
    })?;
    Ok(ToolOutcome::fresh(page.text, page.truncated, raw))
}

#[cfg(test)]
mod tests {
    use super::{diff_headers, has_unmapped_entries};
    use crate::backend::DiffEntry;

    const UNMAPPED_NOTE: &str =
        "note: <unmapped> [NONE] = changed lines outside any outline symbol";

    #[test]
    fn unmapped_note_only_when_unmapped_entry_present() {
        let unmapped = vec![DiffEntry::Special {
            path: "src/lib.rs".to_string(),
            line_text: "src/lib.rs:1-2 <unmapped> [NONE]".to_string(),
        }];
        assert!(has_unmapped_entries(&unmapped));
        let headers = diff_headers("HEAD", &[], 0, true);
        assert_eq!(headers[0], "diff_context: base HEAD");
        assert_eq!(headers[1], "changed_symbols: 0");
        assert_eq!(headers[2], UNMAPPED_NOTE);

        let mapped = vec![DiffEntry::Special {
            path: "src/lib.rs".to_string(),
            line_text: "src/lib.rs [deleted or unreadable]".to_string(),
        }];
        assert!(!has_unmapped_entries(&mapped));
        let clean = diff_headers("main", &["src".to_string()], 1, false);
        assert_eq!(
            clean,
            vec![
                "diff_context: base main".to_string(),
                "changed_symbols: 1".to_string(),
                "paths: src".to_string(),
            ]
        );
        assert!(!clean.iter().any(|h| h == UNMAPPED_NOTE));
    }

    #[test]
    fn diff_cache_key_changes_when_repo_state_or_query_changes() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path();
        std::fs::create_dir_all(repo.join("src")).unwrap();
        let file = repo.join("src/lib.rs");
        std::fs::write(&file, "pub fn a() {}\n").unwrap();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(repo)
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?} failed");
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "T"]);
        git(&["add", "src/lib.rs"]);
        git(&["commit", "-q", "-m", "initial"]);

        let key1 = super::make_diff_cache_key(repo, "HEAD", &[]).unwrap();
        let key1_again = super::make_diff_cache_key(repo, "HEAD", &[]).unwrap();
        assert_eq!(key1, key1_again);
        let key_filtered = super::make_diff_cache_key(repo, "HEAD", &["src".into()]).unwrap();
        assert_ne!(key1, key_filtered);

        std::fs::write(&file, "pub fn a() { let x = 1; }\n").unwrap();
        let key_changed = super::make_diff_cache_key(repo, "HEAD", &[]).unwrap();
        assert_ne!(key1, key_changed);

        let non_git = tempfile::tempdir().unwrap();
        assert!(super::make_diff_cache_key(non_git.path(), "HEAD", &[]).is_none());
    }

    #[test]
    fn diff_cache_hits_and_evicts_bounded_entries() {
        let mk = |i: usize| super::DiffCacheKey {
            root: "/tmp/root".into(),
            base: "HEAD".into(),
            path_filters: vec![],
            git_signature: format!("sig-{i}"),
        };
        for i in 0..super::DIFF_CACHE_CAP + 2 {
            super::diff_cache_put(
                mk(i),
                vec![crate::backend::DiffEntry::Special {
                    path: "src/lib.rs".into(),
                    line_text: format!("line-{i}"),
                }],
            );
        }
        let guard = super::diff_cache().lock().unwrap();
        assert!(guard.len() <= super::DIFF_CACHE_CAP);
        assert!(guard.contains_key(&mk(super::DIFF_CACHE_CAP + 1)));
        drop(guard);
        assert!(super::diff_cache_get(&mk(super::DIFF_CACHE_CAP + 1)).is_some());
    }
}
