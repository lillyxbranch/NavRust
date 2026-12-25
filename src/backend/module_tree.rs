//! `module_tree` tool: module tree and responsibility summaries.

use crate::backend::{
    collect_test_ranges, member_count_text, outline_extractors, raw_of_rendered, BackendState, Ctx,
    ToolOutcome,
};
use crate::core::{
    canonical, classify_group_at_with_globs, default_test_globs, fingerprint_lines, get_cursor_arg,
    module_name_is_test, query_hash, shape_page, NResult, NavError, OversizePolicy, ShapeRequest,
    TestGlobs, TestRange,
};
use ast_grep_core::tree_sitter::LanguageExt;
use ast_grep_language::SupportLang;
use ast_grep_outline::model::{OutlineItem, SymbolType};
use cargo_metadata::{Metadata, Package, Target, TargetKind};
use serde_json::{json, Value};
use std::cell::Cell;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleFileSummary {
    pub path: String,
    pub lines: usize,
    pub is_test: bool,
    pub symbols: Vec<String>,
}

pub(crate) fn module_symbol_kind(ty: SymbolType) -> &'static str {
    match ty {
        SymbolType::Struct => "struct",
        SymbolType::Enum => "enum",
        SymbolType::Interface => "trait",
        SymbolType::Module => "mod",
        SymbolType::TypeParameter => "type",
        SymbolType::Function => "function",
        SymbolType::Constant => "const",
        SymbolType::Variable => "static",
        SymbolType::Class => "class",
        _ => crate::backend::symbol_type_kind(ty),
    }
}

fn collect_impl_groups(items: &[OutlineItem<'_>]) -> Vec<(String, usize, usize)> {
    let mut impl_groups: Vec<(String, usize, usize)> = Vec::new();
    for item in items {
        if item.entry.symbol_type != SymbolType::Object {
            continue;
        }
        let methods = item
            .members
            .iter()
            .filter(|m| m.entry.symbol_type == SymbolType::Method)
            .count();
        let total = item.members.len();
        if let Some(g) = impl_groups.iter_mut().find(|g| g.0 == item.entry.name) {
            g.1 += methods;
            g.2 += total - methods;
        } else {
            impl_groups.push((item.entry.name.to_string(), methods, total - methods));
        }
    }
    impl_groups
}

struct SymbolCollector<'a> {
    display_path: &'a str,
    test_ranges: &'a [TestRange],
    test_globs: &'a TestGlobs,
    file_is_test: bool,
    attached: Vec<usize>,
    symbols: Vec<String>,
    function_count: usize,
}

impl SymbolCollector<'_> {
    fn in_tests(&self, line0: usize) -> bool {
        classify_group_at_with_globs(
            self.display_path,
            line0 as u64 + 1,
            self.test_ranges,
            self.test_globs,
        ) == "tests"
    }

    fn push_module(&mut self, name: &str, in_tests: bool) {
        let is_tmod = module_name_is_test(name) || in_tests;
        self.symbols.push(if is_tmod {
            format!("{} mod [tests]", name)
        } else {
            format!("{} mod", name)
        });
    }

    fn push_function(&mut self, name: &str, in_tests: bool) {
        self.function_count += 1;
        if self.file_is_test {
            return;
        }
        let suffix = if in_tests { " [tests]" } else { "" };
        self.symbols.push(format!("{} function{}", name, suffix));
    }

    fn push_typed(
        &mut self,
        e: &ast_grep_outline::model::OutlineEntry<'_>,
        in_tests: bool,
        impl_groups: &[(String, usize, usize)],
    ) {
        let kind = module_symbol_kind(e.symbol_type);
        let mut token = format!("{} {}", e.name, kind);
        if in_tests {
            token.push_str(" [tests]");
        }
        let found = impl_groups
            .iter()
            .enumerate()
            .find(|(i, g)| !self.attached.contains(i) && g.0 == e.name);
        if let Some((idx, g)) = found {
            self.attached.push(idx);
            token.push_str(&format!(" · impl {}: {}", g.0, member_count_text(g.1, g.2)));
        }
        self.symbols.push(token);
    }

    fn push_item(&mut self, item: &OutlineItem<'_>, impl_groups: &[(String, usize, usize)]) {
        let e = &item.entry;
        if item.is_import || e.symbol_type == SymbolType::Object {
            return;
        }
        let in_tests = self.in_tests(e.range.start.line);
        match e.symbol_type {
            SymbolType::Module => self.push_module(&e.name, in_tests),
            SymbolType::Function => self.push_function(&e.name, in_tests),
            _ => self.push_typed(e, in_tests, impl_groups),
        }
    }

    fn finish(mut self, impl_groups: &[(String, usize, usize)]) -> Vec<String> {
        for (idx, g) in impl_groups.iter().enumerate() {
            if self.attached.contains(&idx) {
                continue;
            }
            self.symbols
                .push(format!("impl {}: {}", g.0, member_count_text(g.1, g.2)));
        }
        let needs_functions = self.function_count > 0
            && (self.file_is_test || self.symbols.len() >= 40)
            && !self.symbols.iter().any(|s| s.starts_with("functions:"));
        if needs_functions {
            self.symbols
                .push(format!("functions: {}", self.function_count));
        }
        self.symbols
    }
}

/// Summarize one Rust file for `module_tree` with explicit `[grouping]
/// test_globs`.
pub fn summarize_rust_source_with_globs(
    source: &str,
    display_path: &str,
    test_globs: &TestGlobs,
) -> NResult<ModuleFileSummary> {
    let extractors = outline_extractors()?;
    let grep = SupportLang::Rust.ast_grep(source);
    let items: Vec<OutlineItem<'_>> = extractors.extract(grep.root()).collect();
    let test_ranges = collect_test_ranges(source, &items);
    let impl_groups = collect_impl_groups(&items);
    let file_is_test = test_globs.matches(display_path);
    let mut collector = SymbolCollector {
        display_path,
        test_ranges: &test_ranges,
        test_globs,
        file_is_test,
        attached: Vec::new(),
        symbols: Vec::new(),
        function_count: 0,
    };
    for item in &items {
        collector.push_item(item, &impl_groups);
    }
    let symbols = collector.finish(&impl_groups);
    Ok(ModuleFileSummary {
        path: display_path.to_string(),
        lines: source.lines().count(),
        is_test: file_is_test,
        symbols,
    })
}

pub(crate) fn cap_module_symbols(symbols: &[String]) -> String {
    const CAP: usize = 40;
    if symbols.len() <= CAP {
        symbols.join(", ")
    } else {
        format!(
            "{}, +{} more",
            symbols[..CAP].join(", "),
            symbols.len() - CAP
        )
    }
}

pub(crate) fn display_relative(root: &Path, path: &Path) -> String {
    let root_c = canonical(root);
    let path_c = canonical(path);
    match path_c.strip_prefix(&root_c) {
        Ok(rel) => rel.display().to_string(),
        Err(_) => path.display().to_string(),
    }
}

fn rs_walk_builder(dir: &Path) -> ignore::WalkBuilder {
    let mut builder = ignore::WalkBuilder::new(dir);
    builder
        .hidden(false)
        .parents(false)
        .require_git(false)
        .follow_links(false)
        .git_ignore(false)
        .git_global(false)
        .git_exclude(false)
        .ignore(false)
        .filter_entry(|e| {
            let is_dir = e.file_type().map(|t| t.is_dir()).unwrap_or(false);
            if is_dir {
                let name = e.file_name().to_string_lossy();
                return name != ".git" && name != "target";
            }
            true
        });
    builder
}

/// Direct children of `dir` via `ignore::WalkBuilder`, skipping `.git` and
/// `target`, in deterministic sorted order.
pub(crate) fn direct_children(dir: &Path) -> NResult<Vec<PathBuf>> {
    let mut builder = rs_walk_builder(dir);
    builder.max_depth(Some(1));
    let mut entries: Vec<PathBuf> = Vec::new();
    for entry in builder.build() {
        let dent = entry.map_err(|e| {
            NavError::backend_failed(format!("cannot read directory {}: {e}", dir.display()))
        })?;
        if dent.path() != dir {
            entries.push(dent.path().to_path_buf());
        }
    }
    entries.sort();
    Ok(entries)
}

pub(crate) fn count_rs_tree(dir: &Path) -> NResult<(usize, usize)> {
    let mut files = 0usize;
    let mut lines = 0usize;
    for entry in rs_walk_builder(dir).build() {
        let dent = entry.map_err(|e| {
            NavError::backend_failed(format!("cannot read directory {}: {e}", dir.display()))
        })?;
        if !dent.file_type().map(|t| t.is_file()).unwrap_or(false) {
            continue;
        }
        if !dent.file_name().to_string_lossy().ends_with(".rs") {
            continue;
        }
        if let Ok(src) = std::fs::read_to_string(dent.path()) {
            files += 1;
            lines += src.lines().count();
        }
    }
    Ok((files, lines))
}

struct ModuleWalk<'a> {
    workspace_root: &'a Path,
    max_depth: u32,
    test_globs: &'a TestGlobs,
    saw_macro_rules: Cell<bool>,
}

impl ModuleWalk<'_> {
    fn append_dir(
        &self,
        path: &Path,
        name: &str,
        indent: usize,
        level: u32,
        out: &mut Vec<String>,
    ) -> NResult<Option<(usize, usize)>> {
        if level > self.max_depth {
            return Ok(None);
        }
        let mut child_lines: Vec<String> = Vec::new();
        let (f, l) = if level < self.max_depth {
            self.walk(path, indent + 2, level + 1, &mut child_lines)?
        } else {
            count_rs_tree(path)?
        };
        if f == 0 && l == 0 {
            return Ok(None);
        }
        out.push(format!(
            "{}{}/ ({} files, {} lines)",
            " ".repeat(indent),
            name,
            f,
            l
        ));
        out.extend(child_lines);
        Ok(Some((f, l)))
    }

    fn append_file(
        &self,
        path: &Path,
        name: &str,
        indent: usize,
        out: &mut Vec<String>,
    ) -> NResult<Option<(usize, usize)>> {
        let source = std::fs::read_to_string(path).map_err(|e| {
            NavError::backend_failed(format!("cannot read {}: {e}", path.display()))
        })?;
        if source.contains("macro_rules!") {
            self.saw_macro_rules.set(true);
        }
        let rel = display_relative(self.workspace_root, path);
        let sum = summarize_rust_source_with_globs(&source, &rel, self.test_globs)?;
        let mut line = format!(
            "{}{} lines={}{}",
            " ".repeat(indent),
            name,
            sum.lines,
            if sum.is_test { " [tests]" } else { "" }
        );
        if !sum.symbols.is_empty() {
            line.push_str(&format!(" · {}", cap_module_symbols(&sum.symbols)));
        }
        out.push(line);
        Ok(Some((1, sum.lines)))
    }

    fn walk(
        &self,
        current: &Path,
        indent: usize,
        level: u32,
        out: &mut Vec<String>,
    ) -> NResult<(usize, usize)> {
        let entries = direct_children(current)?;
        let mut files_total = 0usize;
        let mut lines_total = 0usize;
        for path in entries {
            let name = path
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default();
            let counts = if path.is_dir() {
                self.append_dir(&path, &name, indent, level, out)?
            } else if path.is_file() && name.ends_with(".rs") && level <= self.max_depth {
                self.append_file(&path, &name, indent, out)?
            } else {
                None
            };
            if let Some((f, l)) = counts {
                files_total += f;
                lines_total += l;
            }
        }
        Ok((files_total, lines_total))
    }
}

/// Render a module tree or single-file summary rooted at `path_arg` using
/// default test globs. Pure local filesystem + in-process outline.
pub fn render_module_tree_at(
    workspace_root: &Path,
    path_arg: &str,
    depth: u32,
) -> NResult<Vec<String>> {
    render_module_tree_at_with_globs(workspace_root, path_arg, depth, default_test_globs())
}

fn summarize_tree_file_summary(sum: &ModuleFileSummary, display: &str) -> String {
    let mut line = format!(
        "{} lines={}{}",
        display,
        sum.lines,
        if sum.is_test { " [tests]" } else { "" }
    );
    if !sum.symbols.is_empty() {
        line.push_str(&format!(" · {}", cap_module_symbols(&sum.symbols)));
    }
    line
}

/// Render a module tree or single-file summary parts (items, footer notes)
/// rooted at `path_arg` with explicit `[grouping] test_globs`.
pub fn render_module_tree_at_parts_with_globs(
    workspace_root: &Path,
    path_arg: &str,
    depth: u32,
    test_globs: &TestGlobs,
) -> NResult<(Vec<String>, Vec<String>)> {
    let raw = Path::new(path_arg);
    let resolved = if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        workspace_root.join(raw)
    };
    if !resolved.exists() {
        return Err(NavError::not_found(format!(
            "module_tree path not found: {path_arg}"
        )));
    }
    let display = display_relative(workspace_root, &resolved);
    if resolved.is_file() {
        let source = std::fs::read_to_string(&resolved).map_err(|e| {
            NavError::backend_failed(format!("cannot read {}: {e}", resolved.display()))
        })?;
        let sum = summarize_rust_source_with_globs(&source, &display, test_globs)?;
        let footers = if source.contains("macro_rules!") {
            vec!["note: macro_rules!-generated items may be omitted".to_string()]
        } else {
            Vec::new()
        };
        return Ok((vec![summarize_tree_file_summary(&sum, &display)], footers));
    }
    let mut out: Vec<String> = Vec::new();
    let walker = ModuleWalk {
        workspace_root,
        max_depth: depth,
        test_globs,
        saw_macro_rules: Cell::new(false),
    };
    let (files, lines) = walker.walk(&resolved, 2, 1, &mut out)?;
    let mut result = vec![format!(
        "path {} ({} files, {} lines)",
        display, files, lines
    )];
    result.extend(out);
    let footers = if walker.saw_macro_rules.get() {
        vec!["note: macro_rules!-generated items may be omitted".to_string()]
    } else {
        Vec::new()
    };
    Ok((result, footers))
}

/// Render a module tree or single-file summary rooted at `path_arg` with
/// explicit `[grouping] test_globs`.
pub fn render_module_tree_at_with_globs(
    workspace_root: &Path,
    path_arg: &str,
    depth: u32,
    test_globs: &TestGlobs,
) -> NResult<Vec<String>> {
    let (mut items, footers) =
        render_module_tree_at_parts_with_globs(workspace_root, path_arg, depth, test_globs)?;
    items.extend(footers);
    Ok(items)
}

fn is_library_target_kind(kind: &TargetKind) -> bool {
    matches!(
        kind,
        TargetKind::Lib
            | TargetKind::RLib
            | TargetKind::ProcMacro
            | TargetKind::CDyLib
            | TargetKind::DyLib
            | TargetKind::StaticLib
    )
}

fn is_workspace_summary_lib_kind(kind: &TargetKind) -> bool {
    matches!(
        kind,
        TargetKind::Lib
            | TargetKind::RLib
            | TargetKind::CDyLib
            | TargetKind::DyLib
            | TargetKind::StaticLib
    )
}

fn is_bin_target_kind(kind: &TargetKind) -> bool {
    matches!(kind, TargetKind::Bin)
}

fn find_crate_target(pkg: &Package) -> Option<&Target> {
    let is_lib = |t: &&Target| t.kind.iter().any(is_library_target_kind);
    let is_bin = |t: &&Target| t.kind.iter().any(is_bin_target_kind);
    pkg.targets
        .iter()
        .find(is_lib)
        .or_else(|| pkg.targets.iter().find(is_bin))
        .or_else(|| pkg.targets.first())
}

fn find_workspace_summary_target(pkg: &Package) -> Option<&Target> {
    let is_lib = |t: &&Target| t.kind.iter().any(is_workspace_summary_lib_kind);
    pkg.targets
        .iter()
        .find(is_lib)
        .or_else(|| pkg.targets.first())
}

fn target_src_dir(target: &Target) -> PathBuf {
    target
        .src_path
        .parent()
        .map(|p| p.as_std_path().to_path_buf())
        .unwrap_or_else(|| target.src_path.as_std_path().to_path_buf())
}

fn workspace_package<'a>(meta: &'a Metadata, cname: &str) -> NResult<&'a Package> {
    meta.workspace_packages()
        .into_iter()
        .find(|p| p.name.as_str() == cname)
        .ok_or_else(|| {
            let names: Vec<String> = meta
                .workspace_packages()
                .into_iter()
                .map(|p| p.name.to_string())
                .collect();
            let mut e = NavError::not_found(format!("workspace crate '{cname}' not found"));
            e.hint = format!("workspace crates: {}", names.join(", "));
            e
        })
}

fn render_crate_tree_parts(
    root: &Path,
    cname: &str,
    depth: u32,
    test_globs: &TestGlobs,
) -> NResult<(Vec<String>, Vec<String>)> {
    let mut cmd = cargo_metadata::MetadataCommand::new();
    cmd.current_dir(root).no_deps();
    let meta = cmd
        .exec()
        .map_err(|e| NavError::backend_failed(format!("cargo metadata failed: {e}")))?;
    let pkg = workspace_package(&meta, cname)?;
    let src = find_crate_target(pkg)
        .ok_or_else(|| NavError::not_found(format!("no target found for crate '{cname}'")))?;
    let src_dir = target_src_dir(src);
    let (mut items, footers) = render_module_tree_at_parts_with_globs(
        root,
        &src_dir.to_string_lossy(),
        depth,
        test_globs,
    )?;
    if let Some(first) = items.first_mut() {
        let display = display_relative(root, &src_dir);
        let (f, l) = count_rs_tree(&src_dir).unwrap_or((0, 0));
        *first = format!("crate {}: {} ({} files, {} lines)", cname, display, f, l);
    }
    Ok((items, footers))
}

fn render_workspace_summary(root: &Path) -> NResult<Vec<String>> {
    let mut cmd = cargo_metadata::MetadataCommand::new();
    cmd.current_dir(root).no_deps();
    let meta = cmd
        .exec()
        .map_err(|e| NavError::backend_failed(format!("cargo metadata failed: {e}")))?;
    let mut pkgs = meta.workspace_packages();
    pkgs.sort_by(|a, b| a.name.as_str().cmp(b.name.as_str()));
    let mut lines = Vec::new();
    for pkg in pkgs {
        let Some(src) = find_workspace_summary_target(pkg) else {
            continue;
        };
        let dir = target_src_dir(src);
        let (f, l) = count_rs_tree(&dir).unwrap_or((0, 0));
        lines.push(format!(
            "{}: {} files={} lines={}",
            pkg.name,
            display_relative(root, &dir),
            f,
            l
        ));
    }
    Ok(lines)
}

fn compute_module_tree_parts(
    root: PathBuf,
    crate_name: Option<String>,
    path_arg: Option<String>,
    depth: u32,
    test_globs: TestGlobs,
) -> NResult<(Vec<String>, Vec<String>)> {
    if let Some(cname) = crate_name {
        return render_crate_tree_parts(&root, &cname, depth, &test_globs);
    }
    if let Some(p) = path_arg {
        return render_module_tree_at_parts_with_globs(&root, &p, depth, &test_globs);
    }
    Ok((render_workspace_summary(&root)?, Vec::new()))
}

struct ModuleTreeQuery {
    crate_name: Option<String>,
    path_arg: Option<String>,
    depth: u32,
    max: usize,
    cursor: Option<String>,
}

fn parse_module_tree_query(state: &BackendState, args: &Value) -> NResult<ModuleTreeQuery> {
    let crate_name = match args.get("crate") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s.clone()),
        Some(_) => return Err(NavError::invalid_args("crate must be a non-empty string")),
    };
    let path_arg = match args.get("path") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s.clone()),
        Some(_) => return Err(NavError::invalid_args("path must be a non-empty string")),
    };
    if crate_name.is_some() && path_arg.is_some() {
        return Err(NavError::invalid_args(
            "module_tree takes crate OR path, not both",
        ));
    }
    let depth: u32 = match args.get("depth") {
        None | Some(Value::Null) => 2,
        Some(v) => {
            let n = v
                .as_i64()
                .ok_or_else(|| NavError::invalid_args("depth must be an integer"))?;
            n.clamp(1, 6) as u32
        }
    };
    let max = state.parse_max_chars(args)?;
    let cursor = get_cursor_arg(args)?;
    Ok(ModuleTreeQuery {
        crate_name,
        path_arg,
        depth,
        max,
        cursor,
    })
}

pub(crate) async fn tool_module_tree(
    state: &BackendState,
    _ctx: &mut Ctx,
    args: &Value,
) -> NResult<ToolOutcome> {
    let q = parse_module_tree_query(state, args)?;
    let root = state.root.clone();
    let crate_c = q.crate_name.clone();
    let path_c = q.path_arg.clone();
    let test_globs = state.test_globs.clone();
    let depth = q.depth;
    let (items, footer_lines) = tokio::task::spawn_blocking(move || {
        compute_module_tree_parts(root, crate_c, path_c, depth, test_globs)
    })
    .await
    .map_err(|e| NavError::backend_failed(format!("module_tree task failed: {e}")))??;
    if items.is_empty() && footer_lines.is_empty() {
        return Err(NavError::not_found("no module tree entries found"));
    }
    let (header_lines, item_lines) = if q.crate_name.is_some() || q.path_arg.is_some() {
        if items.is_empty() {
            (Vec::new(), items)
        } else {
            (vec![items[0].clone()], items[1..].to_vec())
        }
    } else {
        (Vec::new(), items)
    };
    let raw = raw_of_rendered(&item_lines);
    let normalized = json!({"crate": q.crate_name, "path": q.path_arg, "depth": depth});
    let qh = query_hash("module_tree", &normalized);
    let fp = fingerprint_lines(&item_lines);
    let page = shape_page(ShapeRequest {
        items: &item_lines,
        item_groups: None,
        group_summary: None,
        header_lines: &header_lines,
        footer_lines: &footer_lines,
        max_chars: q.max,
        cursor_raw: q.cursor.as_deref(),
        qhash: &qh,
        fingerprint: &fp,
        oversize: OversizePolicy::AllowFull,
    })?;
    Ok(ToolOutcome::fresh(page.text, page.truncated, raw))
}
