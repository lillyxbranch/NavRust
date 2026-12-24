//! Outline rendering behavior over a temporary Rust fixture file, using the
//! in-process ast-grep-outline extractor (no rust-analyzer needed).

use navrust::backend::*;

const FIXTURE: &str = r#"use std::fmt;
use crate::secret::Thing;

pub const MAX_POS: i64 = 10;
const PRIVATE_LIMIT: i64 = 5;

pub struct Ledger {
    pub total: i64,
    secret: i64,
}

impl Ledger {
    pub fn new() -> Self { Self { total: 0, secret: 0 } }
    pub fn apply_funding(&mut self, amount: i64) -> i64 { self.total += amount; self.total }
    fn secret_recalc(&mut self) { self.secret = 0; }
}

pub enum Mode { Fast, Slow }

pub trait Venue {
    fn submit(&mut self);
}

impl Venue for Ledger {
    fn submit(&mut self) {}
}

pub fn top_level(x: i64) -> i64 { x + 1 }

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod submission_tests {
    use super::*;
    struct FaultVenue;
    impl Venue for FaultVenue {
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

#[test]
fn outline_default_depth2_excludes_imports_and_tests_but_has_member_names() {
    let fx = TempFixture::new();
    let opts = OutlineOptions::default();
    assert_eq!(opts.depth, 2);
    assert!(!opts.imports);
    assert!(!opts.tests);
    let out = render_outline_at(fx.dir.path(), "fixture.rs", &opts).unwrap();
    assert!(out.iter().any(|l| l.contains("struct Ledger")), "{:?}", out);
    assert!(
        out.iter()
            .any(|l| l.contains("Ledger.apply_funding") && l.contains("L")),
        "{:?}",
        out
    );
    assert!(!out.iter().any(|l| l.contains("use std::fmt")), "{:?}", out);
    assert!(!out.iter().any(|l| l.contains("FaultVenue")), "{:?}", out);
    assert!(
        !out.iter().any(|l| l.contains("submission_tests")),
        "{:?}",
        out
    );
    // depth 2 has member names but no signatures
    assert!(
        !out.iter().any(|l| l.contains("pub fn apply_funding")),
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
    let ledger = out
        .iter()
        .find(|l| l.contains("struct Ledger"))
        .unwrap_or_else(|| panic!("no Ledger line in {:?}", out));
    assert!(
        ledger.contains("impl Ledger: 4 methods"),
        "ledger line: {ledger}"
    );
    assert!(out.iter().any(|l| l.contains("trait Venue")), "{:?}", out);
    assert!(
        out.iter().any(|l| l.starts_with("functions: 1")),
        "{:?}",
        out
    );
    assert!(out.iter().any(|l| l.starts_with("consts: 2")), "{:?}", out);
    // no individual top-level function/member lines, no import/test flood
    assert!(!out.iter().any(|l| l.contains("top_level")), "{:?}", out);
    assert!(
        !out.iter().any(|l| l.contains("Ledger.apply_funding")),
        "{:?}",
        out
    );
    assert!(!out.iter().any(|l| l.contains("use std::fmt")), "{:?}", out);
    assert!(!out.iter().any(|l| l.contains("FaultVenue")), "{:?}", out);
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
        out.iter().any(|l| l.contains("Ledger.apply_funding")
            && l.contains("pub fn apply_funding(&mut self, amount: i64) -> i64")),
        "{:?}",
        out
    );
}

#[test]
fn outline_imports_and_tests_toggles() {
    let fx = TempFixture::new();
    let with_imports = render_outline_at(
        fx.dir.path(),
        "fixture.rs",
        &OutlineOptions {
            depth: 3,
            imports: true,
            tests: false,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        with_imports.iter().any(|l| l.contains("use std::fmt;")),
        "{:?}",
        with_imports
    );

    let with_tests = render_outline_at(
        fx.dir.path(),
        "fixture.rs",
        &OutlineOptions {
            depth: 2,
            imports: false,
            tests: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        with_tests.iter().any(|l| l.contains("submission_tests")),
        "{:?}",
        with_tests
    );
    assert!(
        with_tests.iter().any(|l| l.contains("FaultVenue")),
        "{:?}",
        with_tests
    );
    assert!(
        !with_tests.iter().any(|l| l.contains("use std::fmt")),
        "{:?}",
        with_tests
    );

    let depth1_imports = render_outline_at(
        fx.dir.path(),
        "fixture.rs",
        &OutlineOptions {
            depth: 1,
            imports: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        depth1_imports.iter().any(|l| l.starts_with("imports: 2")),
        "{:?}",
        depth1_imports
    );
}

#[test]
fn outline_visibility_filter_public_and_private() {
    let fx = TempFixture::new();
    let public = render_outline_at(
        fx.dir.path(),
        "fixture.rs",
        &OutlineOptions {
            depth: 2,
            visibility: VisibilityFilter::Public,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        public.iter().any(|l| l.contains("Ledger.apply_funding")),
        "{:?}",
        public
    );
    assert!(
        public.iter().any(|l| l.contains("Ledger.total")),
        "{:?}",
        public
    );
    assert!(
        !public.iter().any(|l| l.contains("Ledger.secret_recalc")),
        "{:?}",
        public
    );
    assert!(
        !public.iter().any(|l| l.contains("Ledger.secret ")),
        "{:?}",
        public
    );
    assert!(
        !public.iter().any(|l| l.contains("PRIVATE_LIMIT")),
        "{:?}",
        public
    );

    let private = render_outline_at(
        fx.dir.path(),
        "fixture.rs",
        &OutlineOptions {
            depth: 2,
            visibility: VisibilityFilter::Private,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        private.iter().any(|l| l.contains("Ledger.secret_recalc")),
        "{:?}",
        private
    );
    assert!(
        private.iter().any(|l| l.contains("Ledger.secret ")),
        "{:?}",
        private
    );
    assert!(
        !private.iter().any(|l| l.contains("Ledger.apply_funding")),
        "{:?}",
        private
    );
    assert!(
        !private.iter().any(|l| l.contains("Ledger.total")),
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
fn outline_kind_and_pattern_filters() {
    let fx = TempFixture::new();
    let structs = render_outline_at(
        fx.dir.path(),
        "fixture.rs",
        &OutlineOptions {
            depth: 2,
            kinds: Some(vec!["struct"]),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        structs.iter().any(|l| l.contains("struct Ledger")),
        "{:?}",
        structs
    );
    assert!(
        structs.iter().any(|l| l.contains("Ledger.total")),
        "{:?}",
        structs
    );
    assert!(
        !structs.iter().any(|l| l.contains("trait Venue")),
        "{:?}",
        structs
    );

    let methods = render_outline_at(
        fx.dir.path(),
        "fixture.rs",
        &OutlineOptions {
            depth: 2,
            kinds: Some(vec!["method"]),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        methods.iter().any(|l| l.contains("Ledger.apply_funding")),
        "{:?}",
        methods
    );
    assert!(
        !methods.iter().any(|l| l.contains("struct Ledger")),
        "{:?}",
        methods
    );
    assert!(
        !methods.iter().any(|l| l.contains("enum Mode")),
        "{:?}",
        methods
    );
    // trait Venue stays as a container because it declares `submit`, a method
    assert!(
        methods.iter().any(|l| l.contains("Venue.submit")),
        "{:?}",
        methods
    );

    let pattern = render_outline_at(
        fx.dir.path(),
        "fixture.rs",
        &OutlineOptions {
            depth: 2,
            pattern: Some(regex::Regex::new("^apply_funding$").unwrap()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(pattern.len(), 2, "{:?}", pattern);
    assert!(
        pattern.iter().any(|l| l.contains("Ledger.apply_funding")),
        "{:?}",
        pattern
    );
    assert!(
        pattern.iter().any(|l| l.contains("impl Ledger")),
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
        bad.iter().any(|l| l.contains("impl Ledger: 4 methods")),
        "{:?}",
        bad
    );
}
