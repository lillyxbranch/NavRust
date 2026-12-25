//! References assembly and cursor pagination behavior: dedup, declaration
//! counting, result-set fingerprints and lossless source pagination.

use navrust::backend::*;
use navrust::core::*;
use serde_json::json;

fn row(path: &str, line: u32, ch: u32, rendered: &str) -> LocationRow {
    LocationRow {
        path: path.to_string(),
        start_line: line,
        start_char: ch,
        end_line: line,
        end_char: ch + 5,
        rendered: rendered.to_string(),
    }
}

#[test]
fn references_dedup_and_declaration_counting() {
    let decl = LocationRow {
        path: "crates/demo/src/widget/mod.rs".to_string(),
        start_line: 3155,
        start_char: 11,
        end_line: 3155,
        end_char: 24,
        rendered: "crates/demo/src/widget/mod.rs:3156:12: pub fn render(".to_string(),
    };
    let declaration = DeclarationLocation {
        path: decl.path.clone(),
        line0: decl.start_line,
        char0: decl.start_char,
    };
    let mut rows = vec![
        decl.clone(),
        decl.clone(), // duplicated declaration location
        row(
            "crates/sample/src/engine.rs",
            1129,
            17,
            "crates/sample/src/engine.rs:1130:18: .render(...)",
        ),
    ];
    for i in 0..21u32 {
        rows.push(row(
            "crates/sample/tests/widget_contract.rs",
            600 + i,
            15,
            &format!(
                "crates/sample/tests/widget_contract.rs:{}:16: widget.render(...)",
                601 + i
            ),
        ));
    }
    // one duplicate test location too
    rows.push(rows[3].clone());

    let asm = assemble_references(
        rows,
        &declaration,
        "definition: crates/demo/src/widget/mod.rs:3156:12 Widget::render [FUNCTION]".to_string(),
        |p, _line1| classify_group_with_globs(p, default_test_globs()),
    );
    assert_eq!(asm.total, 22);
    assert_eq!(asm.excluded_declaration, 1);
    assert_eq!(asm.duplicate_locations, 2);
    assert_eq!(
        asm.group_summary,
        vec![("src".to_string(), 1), ("tests".to_string(), 21)]
    );
    assert_eq!(asm.groups.iter().filter(|g| g.as_str() == "src").count(), 1);
    assert_eq!(
        asm.groups.iter().filter(|g| g.as_str() == "tests").count(),
        21
    );
    assert!(asm.definition_header.starts_with("definition: "));
    assert!(asm.definition_header.contains("Widget::render [FUNCTION]"));
    assert!(asm.items.iter().all(|i| !i.contains("pub fn render")));
    assert!(asm.items.iter().any(|i| i.contains("engine.rs:1130:18")));
    // every item is unique
    let mut uniq = asm.items.clone();
    uniq.sort();
    uniq.dedup();
    assert_eq!(uniq.len(), asm.items.len());
}

#[test]
fn cursor_v2_fingerprint_detects_same_count_changed_results() {
    let a: Vec<String> = (0..120)
        .map(|i| format!("src/a{}.rs:{}:1: some source line text here", i, i + 1))
        .collect();
    let b: Vec<String> = (0..120)
        .map(|i| format!("src/b{}.rs:{}:1: some source line text here", i, i + 1))
        .collect();
    let qh = query_hash("references", &json!({"target":{"symbol":"X"}}));
    let fpa = fingerprint_lines(&a);
    let fpb = fingerprint_lines(&b);

    let p1 = shape_page(ShapeRequest {
        items: &a,
        item_groups: None,
        group_summary: None,
        header_lines: &[],
        footer_lines: &[],
        max_chars: 1000,
        cursor_raw: None,
        qhash: &qh,
        fingerprint: &fpa,
        oversize: OversizePolicy::TruncateItem,
    })
    .unwrap();
    assert!(p1.truncated);
    let cursor = p1
        .text
        .lines()
        .find(|l| l.starts_with("cursor: "))
        .unwrap()
        .trim_start_matches("cursor: ")
        .to_string();

    // Same total (120), different locations, same query: must be STALE_CURSOR.
    let err = shape_page(ShapeRequest {
        items: &b,
        item_groups: None,
        group_summary: None,
        header_lines: &[],
        footer_lines: &[],
        max_chars: 1000,
        cursor_raw: Some(&cursor),
        qhash: &qh,
        fingerprint: &fpb,
        oversize: OversizePolicy::TruncateItem,
    })
    .unwrap_err();
    assert_eq!(err.code, CODE_STALE_CURSOR);
    assert!(
        err.message.contains(short_fingerprint(&fpa)),
        "{}",
        err.message
    );
    assert!(
        err.message.contains(short_fingerprint(&fpb)),
        "{}",
        err.message
    );

    // Same result set continues fine and stays disjoint.
    let p2 = shape_page(ShapeRequest {
        items: &a,
        item_groups: None,
        group_summary: None,
        header_lines: &[],
        footer_lines: &[],
        max_chars: 1000,
        cursor_raw: Some(&cursor),
        qhash: &qh,
        fingerprint: &fpa,
        oversize: OversizePolicy::TruncateItem,
    })
    .unwrap();
    let data = |t: &str| -> Vec<String> {
        t.lines()
            .filter(|l| {
                !l.starts_with("total: ")
                    && !l.starts_with("showing: ")
                    && !l.starts_with("truncated: ")
                    && !l.starts_with("cursor: ")
            })
            .map(String::from)
            .collect()
    };
    let d1 = data(&p1.text);
    let d2 = data(&p2.text);
    assert!(!d1.is_empty() && !d2.is_empty());
    for l in &d1 {
        assert!(!d2.contains(l), "overlap: {l}");
    }
}

fn parse_source_page(text: &str) -> (Vec<String>, Option<String>) {
    let mut data = Vec::new();
    let mut cursor = None;
    for line in text.lines() {
        if let Some(c) = line.strip_prefix("cursor: ") {
            cursor = Some(c.to_string());
            continue;
        }
        if line.starts_with("total: ")
            || line.starts_with("showing: ")
            || line.starts_with("truncated: ")
        {
            continue;
        }
        data.push(line.to_string());
    }
    (data, cursor)
}

fn combined_source_fingerprint(lines: &[String], source_text: &str) -> String {
    sha256_hex(&format!(
        "source_sha256:{}\nrendered_sha256:{}",
        sha256_hex(source_text),
        fingerprint_lines(lines)
    ))
}

#[test]
fn source_lines_paginate_losslessly_and_stale_on_change() {
    let text: String = (1..=140)
        .map(|i| format!("    let value_{i} = {i} + 1; // source line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let all = source_line_items(&text, 3142);
    assert_eq!(all.len(), 140);
    assert!(all[0].starts_with("3143"));
    let qh = query_hash(
        "definition",
        &json!({"target":{"symbol":"X"},"source":true}),
    );
    let fp = combined_source_fingerprint(&all, &text);

    let mut collected: Vec<String> = Vec::new();
    let mut cursor: Option<String> = None;
    let mut pages = 0usize;
    loop {
        let page = shape_page(ShapeRequest {
            items: &all,
            item_groups: None,
            group_summary: None,
            header_lines: &[],
            footer_lines: &[],
            max_chars: 1000,
            cursor_raw: cursor.as_deref(),
            qhash: &qh,
            fingerprint: &fp,
            oversize: OversizePolicy::AllowFull,
        })
        .unwrap();
        assert!(
            page.text.chars().count() <= 1000,
            "page {pages} too long: {}",
            page.text.chars().count()
        );
        let (data, next) = parse_source_page(&page.text);
        collected.extend(data);
        pages += 1;
        assert!(pages < 50, "too many pages");
        match next {
            Some(c) => cursor = Some(c),
            None => break,
        }
    }
    assert!(pages > 1, "fixture should span multiple pages");
    assert_eq!(collected.len(), all.len());
    assert_eq!(collected, all);
    assert_eq!(fingerprint_lines(&collected), fingerprint_lines(&all));

    // File changed mid-pagination (same line count!): STALE_CURSOR.
    let changed_text = format!("{text} // changed");
    let changed = source_line_items(&changed_text, 3142);
    assert_eq!(changed.len(), all.len());
    let changed_fp = combined_source_fingerprint(&changed, &changed_text);
    let first = shape_page(ShapeRequest {
        items: &all,
        item_groups: None,
        group_summary: None,
        header_lines: &[],
        footer_lines: &[],
        max_chars: 1000,
        cursor_raw: None,
        qhash: &qh,
        fingerprint: &fp,
        oversize: OversizePolicy::AllowFull,
    })
    .unwrap();
    let cur = first
        .text
        .lines()
        .find(|l| l.starts_with("cursor: "))
        .unwrap()
        .trim_start_matches("cursor: ")
        .to_string();
    let err = shape_page(ShapeRequest {
        items: &changed,
        item_groups: None,
        group_summary: None,
        header_lines: &[],
        footer_lines: &[],
        max_chars: 1000,
        cursor_raw: Some(&cur),
        qhash: &qh,
        fingerprint: &changed_fp,
        oversize: OversizePolicy::AllowFull,
    })
    .unwrap_err();
    assert_eq!(err.code, CODE_STALE_CURSOR);
    assert!(err.message.contains(short_fingerprint(&fp)));
    assert!(err.message.contains(short_fingerprint(&changed_fp)));
}

#[test]
fn oversized_single_source_line_is_never_dropped() {
    let long = format!("    let x = \"{}\";", "a".repeat(1500));
    let all = source_line_items(&long, 0);
    assert_eq!(all.len(), 1);
    let qh = query_hash("symbol_source", &json!({"target":{"symbol":"L"}}));
    let fp = fingerprint_lines(&all);
    let page = shape_page(ShapeRequest {
        items: &all,
        item_groups: None,
        group_summary: None,
        header_lines: &[],
        footer_lines: &[],
        max_chars: 1000,
        cursor_raw: None,
        qhash: &qh,
        fingerprint: &fp,
        oversize: OversizePolicy::AllowFull,
    })
    .unwrap();
    assert!(page.text.contains(&"a".repeat(1500)));
    assert!(!page.truncated);
}
