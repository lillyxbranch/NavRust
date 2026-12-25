use super::extract::{
    collect_test_ranges, inclusive_end_line_0, line_range_text, outline_extractors,
};
use crate::core::{
    classify_group_at_with_globs, default_test_globs, NResult, NavError, TestGlobs, TestRange,
};
use ast_grep_core::tree_sitter::LanguageExt;
use ast_grep_language::SupportLang;
use ast_grep_outline::model::{OutlineItem, SymbolType};
use racli::definition_details::numbered_source;
use regex::Regex;
use std::path::Path;

pub const OUTLINE_KIND_NAMES: &str =
    "struct, enum, trait, impl, function, method, type, const, static, mod, field, enumMember";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VisibilityFilter {
    All,
    Public,
    Private,
}
impl VisibilityFilter {
    pub fn parse(s: &str) -> NResult<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "all" => Ok(Self::All),
            "public" | "pub" => Ok(Self::Public),
            "private" | "priv" => Ok(Self::Private),
            other => Err(NavError::invalid_args(format!(
                "unknown visibility '{other}'; expected all, public or private"
            ))),
        }
    }
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Public => "public",
            Self::Private => "private",
        }
    }
}

/// Canonical outline kind for a `ast_grep_outline::model::SymbolType`.
pub fn symbol_type_kind(ty: SymbolType) -> &'static str {
    match ty {
        SymbolType::File => "file",
        SymbolType::Module => "mod",
        SymbolType::Namespace => "namespace",
        SymbolType::Package => "package",
        SymbolType::Class => "class",
        SymbolType::Method => "method",
        SymbolType::Property => "property",
        SymbolType::Field => "field",
        SymbolType::Constructor => "constructor",
        SymbolType::Enum => "enum",
        SymbolType::Interface => "trait",
        SymbolType::Function => "function",
        SymbolType::Variable => "static",
        SymbolType::Constant => "const",
        SymbolType::String => "string",
        SymbolType::Number => "number",
        SymbolType::Boolean => "boolean",
        SymbolType::Array => "array",
        SymbolType::Object => "impl",
        SymbolType::Key => "key",
        SymbolType::Null => "null",
        SymbolType::EnumMember => "enumMember",
        SymbolType::Struct => "struct",
        SymbolType::Event => "event",
        SymbolType::Operator => "operator",
        SymbolType::TypeParameter => "type",
    }
}

/// Friendly/alias kind filter token -> canonical outline kind.
pub fn canonical_outline_kind(token: &str) -> Option<&'static str> {
    let t = token.trim().to_ascii_lowercase().replace(['-', '_'], "");
    match t.as_str() {
        "mod" | "module" => Some("mod"),
        "struct" => Some("struct"),
        "enum" => Some("enum"),
        "trait" | "interface" => Some("trait"),
        "impl" | "object" => Some("impl"),
        "function" | "fn" => Some("function"),
        "method" => Some("method"),
        "type" | "typeparameter" | "typealias" => Some("type"),
        "const" | "constant" => Some("const"),
        "static" | "variable" => Some("static"),
        "field" => Some("field"),
        "enummember" | "variant" => Some("enumMember"),
        _ => None,
    }
}

#[derive(Debug, Clone)]
pub struct OutlineOptions {
    pub depth: u8,
    pub imports: bool,
    pub tests: bool,
    pub visibility: VisibilityFilter,
    pub kinds: Option<Vec<&'static str>>,
    pub pattern: Option<Regex>,
}
impl Default for OutlineOptions {
    fn default() -> Self {
        Self {
            depth: 2,
            imports: false,
            tests: false,
            visibility: VisibilityFilter::All,
            kinds: None,
            pattern: None,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct OutlineMemberView {
    name: String,
    kind: SymbolType,
    kind_str: &'static str,
    start_line: u64,
    end_line: u64,
    signature: String,
}
#[derive(Debug, Clone)]
pub(crate) struct OutlineItemView {
    name: String,
    kind: SymbolType,
    kind_str: &'static str,
    start_line: u64,
    end_line: u64,
    signature: String,
    is_import: bool,
    members: Vec<OutlineMemberView>,
}

pub(crate) fn is_type_or_module_kind(k: SymbolType) -> bool {
    matches!(
        k,
        SymbolType::Struct
            | SymbolType::Enum
            | SymbolType::Interface
            | SymbolType::Module
            | SymbolType::TypeParameter
            | SymbolType::Class
            | SymbolType::Namespace
            | SymbolType::Package
    )
}

pub(crate) fn plural_kind(kind: &str) -> String {
    match kind {
        "function" => "functions".to_string(),
        "const" => "consts".to_string(),
        "static" => "statics".to_string(),
        "type" => "types".to_string(),
        "enumMember" => "enumMembers".to_string(),
        "mod" => "modules".to_string(),
        "enum" => "enums".to_string(),
        other => format!("{}s", other),
    }
}

pub(crate) fn member_count_text(methods: usize, other: usize) -> String {
    if other == 0 {
        format!("{} methods", methods)
    } else if methods == 0 {
        format!("{} members", other)
    } else {
        format!("{} methods, {} other members", methods, other)
    }
}

struct ImplGroup {
    self_type: String,
    start: u64,
    end: u64,
    methods: usize,
    other: usize,
}

struct Depth1Parts<'a> {
    impl_groups: Vec<ImplGroup>,
    type_items: Vec<&'a OutlineItemView>,
    remaining: Vec<&'a OutlineItemView>,
    import_count: usize,
    import_start: u64,
    import_end: u64,
}

fn add_impl_group(impl_groups: &mut Vec<ImplGroup>, v: &OutlineItemView) {
    let methods = v
        .members
        .iter()
        .filter(|m| m.kind == SymbolType::Method)
        .count();
    let total_members = v.members.len();
    if let Some(g) = impl_groups.iter_mut().find(|g| g.self_type == v.name) {
        g.start = g.start.min(v.start_line);
        g.end = g.end.max(v.end_line);
        g.methods += methods;
        g.other += total_members - methods;
        return;
    }
    impl_groups.push(ImplGroup {
        self_type: v.name.clone(),
        start: v.start_line,
        end: v.end_line,
        methods,
        other: total_members - methods,
    });
}

fn collect_depth1_parts(views: &[OutlineItemView]) -> Depth1Parts<'_> {
    let mut impl_groups: Vec<ImplGroup> = Vec::new();
    let mut type_items: Vec<&OutlineItemView> = Vec::new();
    let mut remaining: Vec<&OutlineItemView> = Vec::new();
    let mut import_count = 0usize;
    let mut import_start = u64::MAX;
    let mut import_end = 0u64;
    for v in views {
        if v.is_import {
            import_count += 1;
            import_start = import_start.min(v.start_line);
            import_end = import_end.max(v.end_line);
            continue;
        }
        if v.kind == SymbolType::Object {
            add_impl_group(&mut impl_groups, v);
        } else if is_type_or_module_kind(v.kind) {
            type_items.push(v);
        } else {
            remaining.push(v);
        }
    }
    Depth1Parts {
        impl_groups,
        type_items,
        remaining,
        import_count,
        import_start,
        import_end,
    }
}

fn render_depth1_types(
    type_items: &[&OutlineItemView],
    impl_groups: &[ImplGroup],
    attached: &mut Vec<usize>,
) -> Vec<String> {
    let mut out = Vec::new();
    for v in type_items {
        let mut line = format!(
            "{} {} {}",
            line_range_text(v.start_line, v.end_line),
            v.kind_str,
            v.name
        );
        let found = impl_groups
            .iter()
            .enumerate()
            .find(|(i, g)| !attached.contains(i) && g.self_type == v.name);
        if let Some((idx, g)) = found {
            attached.push(idx);
            line.push_str(&format!(
                " · impl {}: {}",
                g.self_type,
                member_count_text(g.methods, g.other)
            ));
        }
        out.push(line);
    }
    out
}

fn render_depth1_impls(impl_groups: &[ImplGroup], attached: &[usize]) -> Vec<String> {
    let mut out = Vec::new();
    for (idx, g) in impl_groups.iter().enumerate() {
        if attached.contains(&idx) {
            continue;
        }
        out.push(format!(
            "{} impl {}: {}",
            line_range_text(g.start, g.end),
            g.self_type,
            member_count_text(g.methods, g.other)
        ));
    }
    out
}

fn render_depth1_categories(remaining: &[&OutlineItemView]) -> Vec<String> {
    let mut categories: Vec<(&'static str, usize, u64, u64)> = Vec::new();
    for v in remaining {
        if let Some(c) = categories.iter_mut().find(|c| c.0 == v.kind_str) {
            c.1 += 1;
            c.2 = c.2.min(v.start_line);
            c.3 = c.3.max(v.end_line);
        } else {
            categories.push((v.kind_str, 1, v.start_line, v.end_line));
        }
    }
    categories
        .into_iter()
        .map(|(kind, count, s, e)| {
            format!(
                "{}: {} ({})",
                plural_kind(kind),
                count,
                line_range_text(s, e)
            )
        })
        .collect()
}

fn render_outline_depth1_parts(views: &[OutlineItemView]) -> (Vec<String>, Vec<String>) {
    let parts = collect_depth1_parts(views);
    let mut attached: Vec<usize> = Vec::new();
    let mut items = render_depth1_types(&parts.type_items, &parts.impl_groups, &mut attached);
    items.extend(render_depth1_impls(&parts.impl_groups, &attached));
    let mut footers = render_depth1_categories(&parts.remaining);
    if parts.import_count > 0 {
        footers.push(format!(
            "imports: {} ({})",
            parts.import_count,
            line_range_text(parts.import_start, parts.import_end)
        ));
    }
    (items, footers)
}

pub(crate) fn render_outline_flat(views: &[OutlineItemView], depth: u8) -> Vec<String> {
    let mut out = Vec::new();
    for v in views {
        let mut head = format!(
            "{} {} {}",
            line_range_text(v.start_line, v.end_line),
            v.kind_str,
            v.name
        );
        if depth >= 3 && !v.signature.is_empty() {
            head.push_str(&format!(": {}", v.signature));
        }
        out.push(head);
        for m in &v.members {
            let mut ml = format!(
                "  {}.{} {} {}",
                v.name,
                m.name,
                line_range_text(m.start_line, m.end_line),
                m.kind_str
            );
            if depth >= 3 && !m.signature.is_empty() {
                ml.push_str(&format!(": {}", m.signature));
            }
            out.push(ml);
        }
    }
    out
}

/// Pure outline rendering over already-extracted items using the default
/// test globs. Exposed for tests.
pub fn render_outline_views(
    source: &str,
    items: &[OutlineItem<'_>],
    path: &str,
    opts: &OutlineOptions,
) -> Vec<String> {
    render_outline_views_with_globs(source, items, path, opts, default_test_globs())
}

struct ViewFilter<'a> {
    opts: &'a OutlineOptions,
    test_ranges: &'a [TestRange],
    path: &'a str,
    test_globs: &'a TestGlobs,
}

impl ViewFilter<'_> {
    fn kind_ok(&self, ty: SymbolType) -> bool {
        match &self.opts.kinds {
            None => true,
            Some(ks) => ks.contains(&symbol_type_kind(ty)),
        }
    }

    fn pat_ok(&self, name: &str) -> bool {
        match &self.opts.pattern {
            None => true,
            Some(re) => re.is_match(name),
        }
    }

    fn member_vis_ok(&self, is_public: bool) -> bool {
        match self.opts.visibility {
            VisibilityFilter::All => true,
            VisibilityFilter::Public => is_public,
            VisibilityFilter::Private => !is_public,
        }
    }

    fn is_test_line(&self, line: u64) -> bool {
        classify_group_at_with_globs(self.path, line, self.test_ranges, self.test_globs) == "tests"
    }

    fn top_vis_ok(
        &self,
        item: &OutlineItem<'_>,
        e: &ast_grep_outline::model::OutlineEntry<'_>,
    ) -> bool {
        match self.opts.visibility {
            VisibilityFilter::All => true,
            VisibilityFilter::Public => item.is_exported || e.symbol_type == SymbolType::Object,
            VisibilityFilter::Private => e.symbol_type == SymbolType::Object || !item.is_exported,
        }
    }

    fn member_view(
        &self,
        m: &ast_grep_outline::model::OutlineMember<'_>,
    ) -> Option<OutlineMemberView> {
        let me = &m.entry;
        let ms = me.range.start.line as u64 + 1;
        let mend = (inclusive_end_line_0(&me.range) as u64 + 1).max(ms);
        if !self.opts.tests && self.is_test_line(ms) {
            return None;
        }
        if !self.member_vis_ok(m.is_public) {
            return None;
        }
        let sig: String = me
            .signature
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        Some(OutlineMemberView {
            name: me.name.to_string(),
            kind: me.symbol_type,
            kind_str: symbol_type_kind(me.symbol_type),
            start_line: ms,
            end_line: mend,
            signature: sig,
        })
    }

    fn item_view(&self, item: &OutlineItem<'_>) -> Option<OutlineItemView> {
        let e = &item.entry;
        let start = e.range.start.line as u64 + 1;
        let end = (inclusive_end_line_0(&e.range) as u64 + 1).max(start);
        if !self.opts.imports && item.is_import {
            return None;
        }
        if !self.opts.tests && self.is_test_line(start) {
            return None;
        }
        let members: Vec<OutlineMemberView> = item
            .members
            .iter()
            .filter_map(|m| self.member_view(m))
            .collect();
        let self_matches =
            self.top_vis_ok(item, e) && self.kind_ok(e.symbol_type) && self.pat_ok(&e.name);
        let kept_members: Vec<OutlineMemberView> = if self_matches {
            members
        } else {
            members
                .into_iter()
                .filter(|m| self.kind_ok(m.kind) && self.pat_ok(&m.name))
                .collect()
        };
        if !self_matches && kept_members.is_empty() {
            return None;
        }
        if e.symbol_type == SymbolType::Object && kept_members.is_empty() {
            return None;
        }
        let sig: String = e.signature.split_whitespace().collect::<Vec<_>>().join(" ");
        Some(OutlineItemView {
            name: e.name.to_string(),
            kind: e.symbol_type,
            kind_str: symbol_type_kind(e.symbol_type),
            start_line: start,
            end_line: end,
            signature: sig,
            is_import: item.is_import,
            members: kept_members,
        })
    }
}

/// Pure outline rendering over already-extracted items with explicit test
/// globs, split into result items and non-counted footer summary lines.
pub(crate) fn render_outline_views_parts_with_globs(
    source: &str,
    items: &[OutlineItem<'_>],
    path: &str,
    opts: &OutlineOptions,
    test_globs: &TestGlobs,
) -> (Vec<String>, Vec<String>) {
    let test_ranges = collect_test_ranges(source, items);
    let filter = ViewFilter {
        opts,
        test_ranges: &test_ranges,
        path,
        test_globs,
    };
    let views: Vec<OutlineItemView> = items.iter().filter_map(|i| filter.item_view(i)).collect();
    match opts.depth {
        1 => render_outline_depth1_parts(&views),
        d => (render_outline_flat(&views, d), Vec::new()),
    }
}

/// Pure outline rendering over already-extracted items with explicit test
/// globs from `[grouping] test_globs`.
pub fn render_outline_views_with_globs(
    source: &str,
    items: &[OutlineItem<'_>],
    path: &str,
    opts: &OutlineOptions,
    test_globs: &TestGlobs,
) -> Vec<String> {
    let (mut items, footers) =
        render_outline_views_parts_with_globs(source, items, path, opts, test_globs);
    items.extend(footers);
    items
}

/// Numbered source lines (one output line per source line), the pagination
/// unit used by `definition source=true` and `symbol_source`.
pub fn source_line_items(text: &str, first_line0: u32) -> Vec<String> {
    numbered_source(text, first_line0)
}

/// Extract and render outline from source text with default test globs.
/// Pure/in-process (no RA).
pub fn render_outline_from_source(
    source: &str,
    path: &str,
    opts: &OutlineOptions,
) -> NResult<Vec<String>> {
    render_outline_from_source_with_globs(source, path, opts, default_test_globs())
}

/// Extract and render outline parts (items, footer summary lines) from source
/// with explicit test globs.
pub fn render_outline_from_source_parts_with_globs(
    source: &str,
    path: &str,
    opts: &OutlineOptions,
    test_globs: &TestGlobs,
) -> NResult<(Vec<String>, Vec<String>)> {
    let extractors = outline_extractors()?;
    let grep = SupportLang::Rust.ast_grep(source);
    let items: Vec<OutlineItem<'_>> = extractors.extract(grep.root()).collect();
    let (items, mut footers) =
        render_outline_views_parts_with_globs(source, &items, path, opts, test_globs);
    if source.contains("macro_rules!") {
        footers.push("note: macro_rules!-generated items may be omitted".to_string());
    }
    Ok((items, footers))
}

/// Extract and render outline from source text with explicit test globs.
pub fn render_outline_from_source_with_globs(
    source: &str,
    path: &str,
    opts: &OutlineOptions,
    test_globs: &TestGlobs,
) -> NResult<Vec<String>> {
    let (mut items, footers) =
        render_outline_from_source_parts_with_globs(source, path, opts, test_globs)?;
    items.extend(footers);
    Ok(items)
}

/// Read a file (relative to `root`) and render outline with default globs.
pub fn render_outline_at(root: &Path, path: &str, opts: &OutlineOptions) -> NResult<Vec<String>> {
    render_outline_at_with_globs(root, path, opts, default_test_globs())
}

fn read_outline_source(root: &Path, path: &str) -> NResult<String> {
    let resolved = {
        let p = Path::new(path);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            root.join(p)
        }
    };
    if resolved.is_dir() {
        let mut err = NavError::invalid_args(format!("outline target is a directory: {path}"));
        err.hint = "pass a Rust source file path (e.g. src/lib.rs)".to_string();
        return Err(err);
    }
    std::fs::read_to_string(&resolved).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            NavError::not_found(format!("outline target file not found: {path}"))
        } else {
            NavError::backend_failed(format!("cannot read outline target {path}: {e}"))
        }
    })
}

/// Read a file (relative to `root`) and render outline parts (items, footers).
pub fn render_outline_at_parts_with_globs(
    root: &Path,
    path: &str,
    opts: &OutlineOptions,
    test_globs: &TestGlobs,
) -> NResult<(Vec<String>, Vec<String>)> {
    let source = read_outline_source(root, path)?;
    render_outline_from_source_parts_with_globs(&source, path, opts, test_globs)
}

/// Read a file (relative to `root`) and render outline with explicit test
/// globs.
pub fn render_outline_at_with_globs(
    root: &Path,
    path: &str,
    opts: &OutlineOptions,
    test_globs: &TestGlobs,
) -> NResult<Vec<String>> {
    let source = read_outline_source(root, path)?;
    render_outline_from_source_with_globs(&source, path, opts, test_globs)
}

#[cfg(test)]
mod tests {
    use super::{render_outline_views, OutlineOptions};
    use ast_grep_outline::model::{
        EntryRole, OutlineEntry, OutlineItem, OutlineMember, SourcePosition, SourceRange,
        SymbolType,
    };

    fn make_entry(
        role: EntryRole,
        ty: SymbolType,
        name: &'static str,
        sig: &'static str,
        line: usize,
    ) -> OutlineEntry<'static> {
        OutlineEntry {
            role,
            symbol_type: ty,
            name: std::borrow::Cow::Borrowed(name),
            range: SourceRange {
                byte_offset: 0..0,
                start: SourcePosition { line, column: 0 },
                end: SourcePosition { line, column: 0 },
            },
            signature: std::borrow::Cow::Borrowed(sig),
            ast_kind: std::borrow::Cow::Borrowed("x"),
        }
    }

    fn outline_sample_doc() -> Vec<OutlineItem<'static>> {
        let struct_item = OutlineItem {
            entry: make_entry(
                EntryRole::Item,
                SymbolType::Struct,
                "Widget",
                "pub struct Widget",
                2182,
            ),
            is_import: false,
            is_exported: true,
            members: vec![OutlineMember {
                entry: make_entry(EntryRole::Member, SymbolType::Field, "base", "", 2183),
                is_public: false,
            }],
        };
        let impl_item = OutlineItem {
            entry: make_entry(
                EntryRole::Item,
                SymbolType::Object,
                "Widget",
                "impl Widget",
                2219,
            ),
            is_import: false,
            is_exported: false,
            members: vec![OutlineMember {
                entry: make_entry(EntryRole::Member, SymbolType::Method, "render", "", 3155),
                is_public: true,
            }],
        };
        vec![struct_item, impl_item]
    }

    #[test]
    fn outline_rendering_contains_member_and_ranges() {
        let doc = outline_sample_doc();
        let opts = OutlineOptions {
            depth: 2,
            ..Default::default()
        };
        let out = render_outline_views("", &doc, "crates/a/src/lib.rs", &opts);
        assert!(out.iter().any(|l| l.contains("Widget.render")), "{:?}", out);
        assert!(out.iter().any(|l| l.contains("L3156-3156")), "{:?}", out);
        assert!(out.iter().any(|l| l.contains("Widget.base")), "{:?}", out);
        let d1 = render_outline_views(
            "",
            &doc,
            "crates/a/src/lib.rs",
            &OutlineOptions {
                depth: 1,
                ..Default::default()
            },
        );
        assert!(
            d1.iter()
                .any(|l| l.contains("struct Widget") && l.contains("impl Widget: 1 methods")),
            "{:?}",
            d1
        );
        assert!(!d1.iter().any(|l| l.contains("base")), "{:?}", d1);
    }
}
