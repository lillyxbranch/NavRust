use super::{build_cursor, validate_cursor_offset, NResult};

#[derive(Debug)]
pub struct ShapedPage {
    pub text: String,
    pub truncated: bool,
    pub showing: usize,
    pub total: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OversizePolicy {
    /// A single item larger than the budget is hard-truncated to `max_chars`.
    TruncateItem,
    /// Never drop content: a single oversized line is emitted whole (budget is
    /// then a soft limit for that one line). Used for lossless source pages.
    AllowFull,
}

pub struct ShapeRequest<'a> {
    pub items: &'a [String],
    pub item_groups: Option<&'a [String]>,
    pub group_summary: Option<&'a [(String, usize)]>,
    pub header_lines: &'a [String],
    pub footer_lines: &'a [String],
    pub max_chars: usize,
    pub cursor_raw: Option<&'a str>,
    pub qhash: &'a str,
    pub fingerprint: &'a str,
    pub oversize: OversizePolicy,
}

/// Build the standard page header lines shared by shaped tools and
/// `text_search`: total, showing, truncated and optional cursor.
pub(crate) fn page_header_lines(
    total_line: &str,
    showing: usize,
    total: usize,
    truncated: bool,
    cursor: Option<&str>,
) -> Vec<String> {
    let mut lines = vec![
        total_line.to_string(),
        format!("showing: {} of {}", showing, total),
        format!("truncated: {}", if truncated { "true" } else { "false" }),
    ];
    if let Some(c) = cursor {
        lines.push(format!("cursor: {}", c));
    }
    lines
}

/// Character count (including trailing newlines) of [`page_header_lines`].
pub(crate) fn page_header_chars(
    total_line: &str,
    showing: usize,
    total: usize,
    truncated: bool,
    cursor: Option<&str>,
) -> usize {
    page_header_lines(total_line, showing, total, truncated, cursor)
        .iter()
        .map(|l| l.chars().count() + 1)
        .sum()
}

fn cursor_for_page(offset: usize, total: usize, qhash: &str, fingerprint: &str) -> Option<String> {
    (offset < total).then(|| build_cursor(offset, qhash, total, fingerprint))
}

struct PageLines<'a> {
    header: &'a [String],
    footer: &'a [String],
}

fn render_page(
    total: usize,
    slice: &[String],
    slice_groups: Option<&[String]>,
    group_summary: Option<&[(String, usize)]>,
    extra: PageLines<'_>,
    truncated: bool,
    cursor: Option<&str>,
) -> String {
    let total_line = format!("total: {}", total);
    let mut lines = page_header_lines(&total_line, slice.len(), total, truncated, cursor);
    for h in extra.header {
        lines.push(h.clone());
    }
    if let Some(gs) = group_summary {
        for (g, n) in gs {
            lines.push(format!("{}: {}", g, n));
        }
    }
    if let Some(groups) = slice_groups {
        let mut cur: Option<&str> = None;
        for (item, g) in slice.iter().zip(groups.iter()) {
            if cur != Some(g.as_str()) {
                lines.push(format!("{}:", g));
                cur = Some(g.as_str());
            }
            lines.push(item.clone());
        }
    } else {
        for item in slice {
            lines.push(item.clone());
        }
    }
    for f in extra.footer {
        lines.push(f.clone());
    }
    let mut s = lines.join("\n");
    s.push('\n');
    s
}

fn render_page_fixed_chars(
    total: usize,
    showing: usize,
    has_more: bool,
    cursor: Option<&str>,
    header_lines: &[String],
    footer_lines: &[String],
    group_summary: Option<&[(String, usize)]>,
) -> usize {
    let total_line = format!("total: {}", total);
    let mut chars = page_header_chars(&total_line, showing, total, has_more, cursor);
    for h in header_lines {
        chars += h.chars().count() + 1;
    }
    for f in footer_lines {
        chars += f.chars().count() + 1;
    }
    if let Some(gs) = group_summary {
        for (g, n) in gs {
            chars += format!("{}: {}", g, n).chars().count() + 1;
        }
    }
    chars
}

fn shape_oversized_page(req: &ShapeRequest<'_>, offset: usize) -> NResult<Option<ShapedPage>> {
    let ShapeRequest {
        items,
        item_groups,
        group_summary,
        header_lines,
        footer_lines,
        max_chars,
        qhash,
        fingerprint,
        oversize,
        ..
    } = *req;
    let total = items.len();
    match oversize {
        OversizePolicy::TruncateItem => {
            let cursor = cursor_for_page(offset + 1, total, qhash, fingerprint);
            let full = render_page(
                total,
                &items[offset..offset + 1],
                item_groups.map(|g| &g[offset..offset + 1]),
                group_summary,
                PageLines {
                    header: header_lines,
                    footer: footer_lines,
                },
                true,
                cursor.as_deref(),
            );
            let truncated_text: String = full.chars().take(max_chars).collect();
            Ok(Some(ShapedPage {
                text: truncated_text,
                truncated: true,
                showing: 1,
                total,
            }))
        }
        OversizePolicy::AllowFull => Ok(None),
    }
}

fn shape_normal_page(req: &ShapeRequest<'_>, offset: usize, end: usize) -> ShapedPage {
    let ShapeRequest {
        items,
        item_groups,
        group_summary,
        header_lines,
        footer_lines,
        qhash,
        fingerprint,
        ..
    } = *req;
    let total = items.len();
    let has_more = end < total;
    let cursor = cursor_for_page(end, total, qhash, fingerprint);
    let text = render_page(
        total,
        &items[offset..end],
        item_groups.map(|g| &g[offset..end]),
        group_summary,
        PageLines {
            header: header_lines,
            footer: footer_lines,
        },
        has_more,
        cursor.as_deref(),
    );
    ShapedPage {
        text,
        truncated: has_more,
        showing: end - offset,
        total,
    }
}

fn group_prefix_chars(groups: Option<&[String]>, idx: usize, offset: usize) -> usize {
    let Some(groups) = groups else {
        return 0;
    };
    let g = groups[idx].as_str();
    if idx == offset || groups[idx - 1].as_str() != g {
        g.chars().count() + 2
    } else {
        0
    }
}

fn greedy_page_end(req: &ShapeRequest<'_>, offset: usize) -> usize {
    let ShapeRequest {
        items,
        item_groups,
        group_summary,
        header_lines,
        footer_lines,
        max_chars,
        qhash,
        fingerprint,
        ..
    } = *req;
    let total = items.len();
    let mut end = offset;
    let mut body_chars = 0usize;
    while end < total {
        let idx = end;
        body_chars += group_prefix_chars(item_groups, idx, offset);
        body_chars += items[idx].chars().count() + 1;
        let trial_end = idx + 1;
        let has_more = trial_end < total;
        let cursor = cursor_for_page(trial_end, total, qhash, fingerprint);
        let fixed = render_page_fixed_chars(
            total,
            trial_end - offset,
            has_more,
            cursor.as_deref(),
            header_lines,
            footer_lines,
            group_summary,
        );
        if fixed + body_chars > max_chars {
            break;
        }
        end = trial_end;
    }
    end
}

pub fn shape_page(req: ShapeRequest<'_>) -> NResult<ShapedPage> {
    let total = req.items.len();
    let offset = validate_cursor_offset(req.cursor_raw, req.qhash, total, req.fingerprint)?;
    let end = greedy_page_end(&req, offset);
    if end == offset && end < total {
        if let Some(page) = shape_oversized_page(&req, offset)? {
            return Ok(page);
        }
        return Ok(shape_normal_page(&req, offset, offset + 1));
    }
    Ok(shape_normal_page(&req, offset, end))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn page_header_helpers_agree() {
        let lines = page_header_lines("total: 3 matches in 1 files", 2, 3, true, Some("abc"));
        assert_eq!(
            lines,
            vec![
                "total: 3 matches in 1 files",
                "showing: 2 of 3",
                "truncated: true",
                "cursor: abc",
            ]
        );
        let chars: usize = lines.iter().map(|l| l.chars().count() + 1).sum();
        assert_eq!(
            page_header_chars("total: 3 matches in 1 files", 2, 3, true, Some("abc")),
            chars
        );
    }

    #[test]
    fn shape_pagination_pages_are_disjoint_and_capped() {
        use crate::core::{fingerprint_lines, query_hash};
        let items: Vec<String> = (0..50)
            .map(|i| format!("path/file{}.rs:{}:1: snippet {}", i, i + 1, i))
            .collect();
        let qh = query_hash("references", &json!({"target":{"symbol":"Y"}}));
        let fp = fingerprint_lines(&items);
        let p1 = shape_page(ShapeRequest {
            items: &items,
            item_groups: None,
            group_summary: None,
            header_lines: &[],
            footer_lines: &[],
            max_chars: 1000,
            cursor_raw: None,
            qhash: &qh,
            fingerprint: &fp,
            oversize: OversizePolicy::TruncateItem,
        })
        .unwrap();
        assert!(
            p1.text.chars().count() <= 1000,
            "page1 too long: {}",
            p1.text.chars().count()
        );
        assert!(p1.truncated);
        assert!(p1.text.contains("total: 50"));
        let cursor_line = p1.text.lines().find(|l| l.starts_with("cursor: ")).unwrap();
        let cursor = cursor_line.trim_start_matches("cursor: ").to_string();
        let p2 = shape_page(ShapeRequest {
            items: &items,
            item_groups: None,
            group_summary: None,
            header_lines: &[],
            footer_lines: &[],
            max_chars: 1000,
            cursor_raw: Some(&cursor),
            qhash: &qh,
            fingerprint: &fp,
            oversize: OversizePolicy::TruncateItem,
        })
        .unwrap();
        let locs1: Vec<&str> = p1.text.lines().filter(|l| l.contains(".rs:")).collect();
        let locs2: Vec<&str> = p2.text.lines().filter(|l| l.contains(".rs:")).collect();
        assert!(!locs1.is_empty() && !locs2.is_empty());
        for l in &locs1 {
            assert!(!locs2.contains(l), "overlap: {}", l);
        }
        // walk to end
        let mut pages = 1;
        let mut last = p2;
        while last.truncated {
            let cur = last
                .text
                .lines()
                .find(|l| l.starts_with("cursor: "))
                .unwrap()
                .trim_start_matches("cursor: ")
                .to_string();
            last = shape_page(ShapeRequest {
                items: &items,
                item_groups: None,
                group_summary: None,
                header_lines: &[],
                footer_lines: &[],
                max_chars: 1000,
                cursor_raw: Some(&cur),
                qhash: &qh,
                fingerprint: &fp,
                oversize: OversizePolicy::TruncateItem,
            })
            .unwrap();
            pages += 1;
            assert!(pages < 20);
        }
        assert!(last.text.contains("showing:"));
    }

    #[test]
    fn shape_grouped_page_shows_group_counts_first() {
        use crate::core::{
            classify_group_with_globs, default_test_globs, fingerprint_lines, query_hash,
        };
        let items = vec![
            "crates/a/src/lib.rs:1:1: x".to_string(),
            "crates/a/tests/it.rs:2:1: y".to_string(),
        ];
        let groups: Vec<String> = items
            .iter()
            .map(|i| {
                classify_group_with_globs(i.split(':').next().unwrap(), default_test_globs())
                    .to_string()
            })
            .collect();
        let summary = vec![("src".to_string(), 1usize), ("tests".to_string(), 1usize)];
        let qh = query_hash("references", &json!({"target":{"symbol":"Z"}}));
        let fp = fingerprint_lines(&items);
        let page = shape_page(ShapeRequest {
            items: &items,
            item_groups: Some(&groups),
            group_summary: Some(&summary),
            header_lines: &["definition: a.rs:1:1 X [STRUCT]".to_string()],
            footer_lines: &[],
            max_chars: 8000,
            cursor_raw: None,
            qhash: &qh,
            fingerprint: &fp,
            oversize: OversizePolicy::TruncateItem,
        })
        .unwrap();
        assert!(page.text.contains("definition: a.rs:1:1 X [STRUCT]"));
        assert!(page.text.contains("src: 1"));
        assert!(page.text.contains("tests: 1"));
        assert!(page.text.contains("\nsrc:\n"));
        assert!(!page.truncated);
    }

    #[test]
    fn shape_large_input_paginates_within_budget() {
        use crate::core::{fingerprint_lines, query_hash};
        let items: Vec<String> = (0..1500)
            .map(|i| format!("item {i} — {} {}", "é".repeat(i % 5), "x".repeat(i % 37)))
            .collect();
        let groups: Vec<String> = (0..items.len())
            .map(|i| match (i / 7) % 3 {
                0 => "src".to_string(),
                1 => "tests".to_string(),
                _ => "other".to_string(),
            })
            .collect();
        let qh = query_hash("large", &json!({"n": items.len()}));
        let fp = fingerprint_lines(&items);
        let mut cursor: Option<String> = None;
        let mut collected: Vec<String> = Vec::new();
        let mut pages = 0usize;
        loop {
            let page = shape_page(ShapeRequest {
                items: &items,
                item_groups: Some(&groups),
                group_summary: Some(&[("src".to_string(), 500usize)]),
                header_lines: &["header line".to_string()],
                footer_lines: &[],
                max_chars: 1500,
                cursor_raw: cursor.as_deref(),
                qhash: &qh,
                fingerprint: &fp,
                oversize: OversizePolicy::TruncateItem,
            })
            .unwrap();
            assert!(page.text.chars().count() <= 1500, "page over budget");
            for line in page.text.lines() {
                if line.starts_with("item ") {
                    collected.push(line.to_string());
                }
            }
            cursor = page
                .text
                .lines()
                .find_map(|l| l.strip_prefix("cursor: ").map(str::to_string));
            pages += 1;
            assert!(pages < 1000, "too many pages");
            if cursor.is_none() {
                break;
            }
        }
        assert!(pages > 1);
        assert_eq!(collected, items);
    }

    #[test]
    fn footer_lines_render_after_items_and_are_not_counted() {
        use crate::core::{fingerprint_lines, query_hash};
        let items = vec!["item-1".to_string(), "item-2".to_string()];
        let headers = vec!["header".to_string()];
        let footers = vec!["functions: 1 (L1-L1)".to_string()];
        let qh = query_hash("outline", &json!({}));
        let fp = fingerprint_lines(&items);
        let page = shape_page(ShapeRequest {
            items: &items,
            item_groups: None,
            group_summary: None,
            header_lines: &headers,
            footer_lines: &footers,
            max_chars: 8000,
            cursor_raw: None,
            qhash: &qh,
            fingerprint: &fp,
            oversize: OversizePolicy::TruncateItem,
        })
        .unwrap();
        assert_eq!(page.total, 2);
        assert_eq!(page.showing, 2);
        assert!(page.text.starts_with("total: 2\nshowing: 2 of 2\n"));
        let lines: Vec<&str> = page.text.lines().collect();
        assert_eq!(lines[3], "header");
        assert_eq!(lines[4], "item-1");
        assert_eq!(lines[5], "item-2");
        assert_eq!(lines[6], "functions: 1 (L1-L1)");
    }
}
