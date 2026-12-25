//! Context assembly and impact rendering behavior over in-memory data
//! structures, with no rust-analyzer or daemon required.

use navrust::backend::*;

fn sample_test_callers() -> Vec<ContextCall> {
    vec![
        ContextCall {
            name: "test_a".into(),
            path: "tests/a.rs".into(),
            line: 5,
            col: 1,
        },
        ContextCall {
            name: "test_b".into(),
            path: "tests/a.rs".into(),
            line: 20,
            col: 1,
        },
        ContextCall {
            name: "test_c".into(),
            path: "tests/b.rs".into(),
            line: 7,
            col: 1,
        },
    ]
}

fn sample_context_data() -> ContextData {
    ContextData {
        header: "demo [FUNCTION] src/lib.rs:10:1".to_string(),
        type_like: false,
        signature: vec!["pub fn demo(x: i64) -> i64".to_string()],
        documentation: vec![
            "First doc line.".to_string(),
            "Second doc line.".to_string(),
        ],
        source_lines: (0..30)
            .map(|i| format!("{:>4}  let x{} = {};", 10 + i, i, i))
            .collect(),
        production_callers: vec![ContextCall {
            name: "prod_caller".into(),
            path: "src/engine.rs".into(),
            line: 100,
            col: 5,
        }],
        test_callers: sample_test_callers(),
        workspace_callees: (0..25)
            .map(|i| ContextCall {
                name: format!("callee_{i}"),
                path: "src/lib.rs".into(),
                line: 100 + i,
                col: 3,
            })
            .collect(),
        workspace_callee_tests: 0,
        external_callee_count: 7,
        reference_total: 22,
        reference_groups: vec![("src".into(), 1), ("tests".into(), 21)],
        implementation_lines: (0..8)
            .map(|i| format!("src/x.rs:{}:1: impl T{i} for X", 10 + i))
            .collect(),
        implementation_total: 8,
        implementation_groups: vec![("src".into(), 2), ("tests".into(), 6)],
    }
}

#[test]
fn context_section_ordering_and_defaults() {
    let data = sample_context_data();
    let include = vec![
        ContextSection::Tests,
        ContextSection::Callers,
        ContextSection::Documentation,
        ContextSection::Signature,
    ];
    let r = render_context(&data, &include, 8000);
    let pos = |label: &str| {
        r.text
            .find(&format!("\n{}:\n", label))
            .unwrap_or_else(|| panic!("missing {label} in {}", r.text))
    };
    assert!(pos("signature") < pos("documentation"));
    assert!(pos("documentation") < pos("callers"));
    assert!(pos("callers") < pos("tests"));
    assert!(r.text.contains("production: 1 (files: 1)"), "{}", r.text);
    assert!(
        r.text.contains("prod_caller src/engine.rs:100:5"),
        "{}",
        r.text
    );
    assert!(r.text.contains("tests: 3 (files: 2)"), "{}", r.text);
    assert!(
        r.text.contains("tests/a.rs (2): test_a, test_b"),
        "{}",
        r.text
    );
    assert!(!r.text.contains("source:"), "{}", r.text);
    assert_eq!(
        CONTEXT_DEFAULT_INCLUDE,
        ["signature", "documentation", "callers", "tests"]
    );
}

fn inflated_context_data() -> ContextData {
    let mut data = sample_context_data();
    data.signature = (0..40)
        .map(|i| format!("pub fn demo_line_{i}(x: i64) -> i64"))
        .collect();
    data.documentation = (0..40).map(|i| format!("doc line {i}")).collect();
    data.production_callers = (0..40)
        .map(|i| ContextCall {
            name: format!("prod_{i}"),
            path: "src/engine.rs".into(),
            line: 100 + i,
            col: 5,
        })
        .collect();
    data.test_callers = (0..40)
        .map(|i| ContextCall {
            name: format!("test_{i}"),
            path: format!("tests/t{}.rs", i % 20),
            line: 5 + i,
            col: 1,
        })
        .collect();
    data
}

#[test]
fn context_budget_clipping_has_continuation_for_every_requested_section() {
    let data = inflated_context_data();
    let include = vec![
        ContextSection::Signature,
        ContextSection::Documentation,
        ContextSection::Source,
        ContextSection::Callers,
        ContextSection::Tests,
        ContextSection::Callees,
        ContextSection::References,
        ContextSection::Implementations,
    ];
    let r = render_context(&data, &include, 1000);
    assert!(
        r.text.chars().count() <= 1000,
        "len={}\n{}",
        r.text.chars().count(),
        r.text
    );
    assert!(r.truncated, "{}", r.text);
    for needle in [
        "truncated: true",
        "signature clipped:",
        "documentation clipped:",
        "source clipped — full source via symbol_source",
        "source available (30 lines) via symbol_source",
        "callers detail clipped:",
        "tests detail clipped:",
        "callees detail clipped:",
        "implementations: 8 (src 2, tests 6, bench 0, other 0) via implementations",
        "implementations detail clipped:",
    ] {
        assert!(
            r.text.contains(needle),
            "missing '{needle}' in:\n{}",
            r.text
        );
    }
}

#[test]
fn context_default_include_does_not_request_source_or_references() {
    let data = sample_context_data();
    let include: Vec<ContextSection> = CONTEXT_DEFAULT_INCLUDE
        .iter()
        .map(|s| ContextSection::parse(s).unwrap())
        .collect();
    let r = render_context(&data, &include, 8000);
    assert!(r.text.contains("\nsignature:\n"));
    assert!(r.text.contains("\ndocumentation:\n"));
    assert!(r.text.contains("\ncallers:\n"));
    assert!(r.text.contains("\ntests:\n"));
    assert!(!r.text.contains("\nsource:\n"));
    assert!(!r.text.contains("\nreferences:\n"));
    assert!(!r.text.contains("\ncontinuation:\n"));
}

#[test]
fn hover_documentation_extraction() {
    let hover = "\n```rust\nexample_crate::widget::Widget\n```\n\n```rust\npub fn render(&mut self) -> i64\n```\n\n---\n\nRender one widget interval.\n\nSecond paragraph.\n";
    let docs = extract_hover_documentation(hover);
    assert_eq!(docs, vec!["Render one widget interval."]);
}

fn sample_impact_test_callers() -> Vec<ContextCall> {
    vec![
        ContextCall {
            name: "t1".into(),
            path: "tests/a.rs".into(),
            line: 5,
            col: 1,
        },
        ContextCall {
            name: "t2".into(),
            path: "tests/a.rs".into(),
            line: 9,
            col: 1,
        },
        ContextCall {
            name: "t3".into(),
            path: "tests/b.rs".into(),
            line: 7,
            col: 1,
        },
    ]
}

fn sample_impact_data() -> ImpactData {
    ImpactData {
        header: "impact: demo [FUNCTION] src/lib.rs:10".into(),
        production_callers: vec![
            ContextCall {
                name: "p1".into(),
                path: "src/a.rs".into(),
                line: 10,
                col: 1,
            },
            ContextCall {
                name: "p2".into(),
                path: "src/a.rs".into(),
                line: 20,
                col: 1,
            },
        ],
        test_callers: sample_impact_test_callers(),
        direct_files: vec![
            ("src/a.rs".into(), 2),
            ("tests/a.rs".into(), 2),
            ("tests/b.rs".into(), 1),
        ],
        type_target: true,
        implementation_total: 11,
        implementation_groups: vec![("src".into(), 1), ("tests".into(), 10)],
        implementation_lines: vec![
            "crates/x/src/ports.rs:1457:16: impl Renderer for NextBarRenderer".into(),
        ],
        reference_total: 26,
        reference_groups: vec![("src".into(), 17), ("tests".into(), 9)],
        second_order: vec!["p1 src/a.rs:10:1 <- q1 src/b.rs:30:1".into()],
        continuation: vec!["second_order detail clipped: 1 of 2 shown via callers depth=2".into()],
    }
}

#[test]
fn impact_grouping_and_headers() {
    let plan = render_impact_plan(&sample_impact_data());
    assert!(plan
        .header_lines
        .iter()
        .any(|l| l == "impact: demo [FUNCTION] src/lib.rs:10"));
    assert!(plan
        .header_lines
        .iter()
        .any(|l| l == "production_callers: 2 (files: 1)"));
    assert!(plan
        .header_lines
        .iter()
        .any(|l| l == "test_coverage: 3 (files: 2)"));
    assert!(plan
        .header_lines
        .iter()
        .any(|l| l == "direct_files_affected: 3"));
    assert!(plan
        .header_lines
        .iter()
        .any(|l| l.contains("implementations: 11 (src 1, tests 10")));
    assert!(plan
        .header_lines
        .iter()
        .any(|l| l.contains("references: 26 (src 17, tests 9")));
    let groups: Vec<&str> = plan.groups.iter().map(|s| s.as_str()).collect();
    assert_eq!(groups[0], "production_callers");
    assert_eq!(groups[1], "production_callers");
    assert_eq!(groups[2], "tests");
    assert!(groups.contains(&"files"));
    assert!(groups.contains(&"implementations"));
    assert!(groups.contains(&"second_order"));
    assert!(groups.contains(&"continuation"));
    assert!(plan.items.iter().any(|l| l == "p1 src/a.rs:10:1"));
    assert!(plan.items.iter().any(|l| l == "t3 tests/b.rs:7:1"));
    assert!(plan.items.iter().any(|l| l == "src/a.rs (2)"));
}

#[test]
fn context_references_only_is_not_truncated_and_has_no_continuation() {
    let data = sample_context_data();
    let r = render_context(&data, &[ContextSection::References], 8000);
    assert!(!r.truncated, "{}", r.text);
    assert!(!r.text.contains("continuation:"), "{}", r.text);
    assert!(
        r.text
            .contains("total: 22 (src 1, tests 21, bench 0, other 0)"),
        "{}",
        r.text
    );
}

#[test]
fn context_zero_or_fully_shown_implementations_have_no_continuation() {
    let mut data = sample_context_data();
    data.implementation_lines.clear();
    data.implementation_total = 0;
    data.implementation_groups.clear();
    let r = render_context(&data, &[ContextSection::Implementations], 8000);
    assert!(!r.truncated, "{}", r.text);
    assert!(!r.text.contains("continuation:"), "{}", r.text);

    let mut data = sample_context_data();
    data.implementation_lines.truncate(2);
    data.implementation_total = 2;
    data.implementation_groups = vec![("src".into(), 2)];
    let r = render_context(&data, &[ContextSection::Implementations], 8000);
    assert!(!r.truncated, "{}", r.text);
    assert!(!r.text.contains("continuation:"), "{}", r.text);
}

#[test]
fn context_clipped_source_and_implementations_set_truncated_and_continuations() {
    let data = sample_context_data();
    let r = render_context(
        &data,
        &[ContextSection::Source, ContextSection::Implementations],
        8000,
    );
    assert!(r.truncated, "{}", r.text);
    assert!(r.text.contains("source clipped"), "{}", r.text);
    assert!(
        r.text.contains("implementations detail clipped: 5 of 8"),
        "{}",
        r.text
    );
    assert!(r.text.contains("continuation:"), "{}", r.text);
}

#[test]
fn type_like_context_notes_empty_call_hierarchy_sections() {
    let mut data = sample_context_data();
    data.type_like = true;
    data.production_callers.clear();
    data.test_callers.clear();
    data.workspace_callees.clear();
    data.workspace_callee_tests = 0;
    let r = render_context(
        &data,
        &[
            ContextSection::Callers,
            ContextSection::Tests,
            ContextSection::Callees,
        ],
        8000,
    );
    let note =
        "(call hierarchy tracks function calls only; use references/implementations for types)";
    assert_eq!(r.text.matches(note).count(), 3, "{}", r.text);
    assert!(!r.truncated, "{}", r.text);
}
