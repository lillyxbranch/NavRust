use crate::backend::{
    check_resolved, dedup_rows, definition_header_for_position, definition_header_for_symbol,
    display_name_of, extract_hover_signature, fingerprint_rows, loc_range, raw_of_rendered,
    resolve_targets, row_from_location, timeout_error, BackendState, Ctx, DeclarationLocation,
    LocationRow, ToolOutcome,
};
use crate::core::{
    fingerprint_lines, get_bool_arg, get_cursor_arg, parse_target, path_to_file_uri, query_hash,
    sha256_hex, shape_page, NResult, NavError, OversizePolicy, ShapeRequest, Target,
};
use crate::event_log;
use racli::client::Client;
use racli::definition_details::{definition_details, hover_text, numbered_source};
use racli::racli_backend::RacliBackend;
use racli::symbol::Target as RacliTarget;
use racli::text_position::{display_path, position_text, SourceLines};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::path::Path;

pub(crate) struct SourceCollection {
    pub(crate) headers: Vec<String>,
    pub(crate) lines: Vec<String>,
    pub(crate) source_text_for_hash: String,
}

pub(crate) fn declaration_of_target(t: &RacliTarget) -> (DeclarationLocation, String) {
    let path = match &t.symbol {
        Some(m) => display_path(&m.uri),
        None => display_path(&path_to_file_uri(Path::new(&t.file_path))),
    };
    let header = match &t.symbol {
        Some(m) => {
            definition_header_for_symbol(&display_name_of(m), &m.kind, &path, t.line, t.character)
        }
        None => definition_header_for_position(&path, t.line, t.character),
    };
    (
        DeclarationLocation {
            path,
            line0: t.line,
            char0: t.character,
        },
        header,
    )
}

struct SourceCollector<'a> {
    state: &'a BackendState,
    ctx: &'a mut Ctx,
    client: Client,
    sources: SourceLines,
    seen: HashSet<(String, u32, u32, u32, u32)>,
    headers: Vec<String>,
    lines: Vec<String>,
    hash_input: String,
}

impl SourceCollector<'_> {
    async fn collect_target(&mut self, t: &RacliTarget) -> NResult<()> {
        let file = t.file_path.clone();
        let (line, ch) = (t.line, t.character);
        let reply = self
            .state
            .run_rpc(self.ctx, move |c: Client| {
                let f = file.clone();
                async move { c.find_definition(f, line, ch).await }
            })
            .await?;
        for loc in &reply.value.locations {
            self.collect_location(t, loc).await?;
        }
        Ok(())
    }

    async fn collect_location(
        &mut self,
        t: &RacliTarget,
        loc: &racli::proto::racli::LspLocation,
    ) -> NResult<()> {
        let (sl, sc, el, ec) = loc_range(loc);
        let path = display_path(&loc.uri);
        if !self.seen.insert((path, sl, sc, el, ec)) {
            return Ok(());
        }
        let mut header = position_text(&loc.uri, sl, sc);
        if let Some(m) = &t.symbol {
            header.push_str(&format!(" {} [{}]", display_name_of(m), m.kind));
        }
        self.headers.push(header);
        let backend_dyn: &dyn RacliBackend = &self.client;
        let remaining = self.ctx.remaining();
        if remaining.is_zero() {
            return Err(timeout_error());
        }
        let (details, derrs) = tokio::time::timeout(
            remaining,
            definition_details(backend_dyn, loc, false, true, &mut self.sources),
        )
        .await
        .map_err(|_| timeout_error())?;
        for e in &derrs {
            event_log!("[navrust] definition_details: {e}");
        }
        if let Some(src) = &details.source {
            self.hash_input.push_str(&src.text);
            self.hash_input.push('\n');
            for l in numbered_source(&src.text, src.range.start.line) {
                self.lines.push(l);
            }
        }
        Ok(())
    }
}

/// Resolve definitions and collect their location headers separately from the
/// numbered source lines. The line list is the pagination unit, so no source
/// line can be silently dropped and headers never inflate the source total.
pub(crate) async fn collect_source_lines(
    state: &BackendState,
    ctx: &mut Ctx,
    resolved: &[RacliTarget],
) -> NResult<SourceCollection> {
    let client = state.get_client().await?;
    let mut collector = SourceCollector {
        state,
        ctx,
        client,
        sources: SourceLines::default(),
        seen: HashSet::new(),
        headers: Vec::new(),
        lines: Vec::new(),
        hash_input: String::new(),
    };
    for t in resolved {
        collector.collect_target(t).await?;
    }
    Ok(SourceCollection {
        headers: collector.headers,
        lines: collector.lines,
        source_text_for_hash: collector.hash_input,
    })
}

pub(crate) fn source_page_fingerprint(lines: &[String], source_text_hash_input: &str) -> String {
    let source_hash = sha256_hex(source_text_hash_input);
    let rendered_hash = fingerprint_lines(lines);
    sha256_hex(&format!(
        "source_sha256:{}\nrendered_sha256:{}",
        source_hash, rendered_hash
    ))
}

fn shape_source_outcome(
    col: &SourceCollection,
    qh: &str,
    max: usize,
    cursor: Option<&str>,
) -> NResult<ToolOutcome> {
    let fp = source_page_fingerprint(&col.lines, &col.source_text_for_hash);
    let raw = raw_of_rendered(&col.lines);
    let mut header_lines = col.headers.clone();
    if col.lines.is_empty() && !col.headers.is_empty() {
        header_lines.push(
            "note: no source available for this definition (macro-generated symbols may have no source)"
                .to_string(),
        );
    }
    let page = shape_page(ShapeRequest {
        items: &col.lines,
        item_groups: None,
        group_summary: None,
        header_lines: &header_lines,
        footer_lines: &[],
        max_chars: max,
        cursor_raw: cursor,
        qhash: qh,
        fingerprint: &fp,
        oversize: OversizePolicy::AllowFull,
    })?;
    Ok(ToolOutcome::fresh(page.text, page.truncated, raw))
}

fn shape_resolved_source(
    col: &SourceCollection,
    target: &Target,
    qh: &str,
    max: usize,
    cursor: Option<&str>,
) -> NResult<ToolOutcome> {
    if col.headers.is_empty() {
        return Err(NavError::not_found(format!(
            "no source found for {}",
            target.summary()
        )));
    }
    shape_source_outcome(col, qh, max, cursor)
}

struct DefinitionArgs {
    target: Target,
    kind: Option<String>,
    glob: Option<String>,
    hover: bool,
    source: bool,
    max: usize,
    cursor: Option<String>,
}

async fn resolve_definition_request(
    state: &BackendState,
    ctx: &mut Ctx,
    args: &Value,
) -> NResult<(DefinitionArgs, Vec<RacliTarget>)> {
    let (target, kind, glob) = parse_target(args)?;
    let hover = get_bool_arg(args, "hover", true)?;
    let source = get_bool_arg(args, "source", false)?;
    let max = state.parse_max_chars(args)?;
    let cursor = get_cursor_arg(args)?;
    let (resolved, errors) = resolve_targets(state, ctx, &target, &kind, &glob).await?;
    if let Target::Symbol(sym) = &target {
        check_resolved(Some(sym), &resolved, &errors)?;
    } else {
        check_resolved(None, &resolved, &errors)?;
    }
    Ok((
        DefinitionArgs {
            target,
            kind,
            glob,
            hover,
            source,
            max,
            cursor,
        },
        resolved,
    ))
}

async fn append_hover_lines(
    client: &Client,
    ctx: &Ctx,
    sources: &mut SourceLines,
    loc: &racli::proto::racli::LspLocation,
    s: &mut String,
) -> NResult<()> {
    let backend_dyn: &dyn RacliBackend = client;
    let remaining = ctx.remaining();
    if remaining.is_zero() {
        return Err(timeout_error());
    }
    let (details, derrs) = tokio::time::timeout(
        remaining,
        definition_details(backend_dyn, loc, true, false, sources),
    )
    .await
    .map_err(|_| timeout_error())?;
    for e in &derrs {
        event_log!("[navrust] definition_details: {e}");
    }
    let Some(h) = &details.hover else {
        return Ok(());
    };
    let sig = extract_hover_signature(h);
    if sig.is_empty() {
        for l in hover_text(h).lines() {
            s.push_str(&format!("\n  {}", l));
        }
    } else {
        for l in &sig {
            s.push_str(&format!("\n  {}", l.trim_end()));
        }
    }
    Ok(())
}

async fn build_definition_row(
    client: &Client,
    ctx: &Ctx,
    sources: &mut SourceLines,
    seen: &mut HashSet<(String, u32, u32, u32, u32)>,
    t: &RacliTarget,
    loc: &racli::proto::racli::LspLocation,
    hover: bool,
) -> NResult<Option<LocationRow>> {
    let (sl, sc, el, ec) = loc_range(loc);
    let path = display_path(&loc.uri);
    if !seen.insert((path, sl, sc, el, ec)) {
        return Ok(None);
    }
    let mut s = position_text(&loc.uri, sl, sc);
    if let Some(m) = &t.symbol {
        s.push_str(&format!(" {} [{}]", display_name_of(m), m.kind));
    }
    if hover {
        append_hover_lines(client, ctx, sources, loc, &mut s).await?;
    }
    Ok(Some(row_from_location(loc, s)))
}

async fn collect_definition_rows(
    state: &BackendState,
    ctx: &mut Ctx,
    resolved: &[RacliTarget],
    hover: bool,
) -> NResult<Vec<LocationRow>> {
    let client = state.get_client().await?;
    let mut sources = SourceLines::default();
    let mut seen: HashSet<(String, u32, u32, u32, u32)> = HashSet::new();
    let mut rows: Vec<LocationRow> = Vec::new();
    for t in resolved {
        let file = t.file_path.clone();
        let (line, ch) = (t.line, t.character);
        let reply = state
            .run_rpc(ctx, move |c: Client| {
                let f = file.clone();
                async move { c.find_definition(f, line, ch).await }
            })
            .await?;
        for loc in &reply.value.locations {
            if let Some(row) =
                build_definition_row(&client, ctx, &mut sources, &mut seen, t, loc, hover).await?
            {
                rows.push(row);
            }
        }
    }
    Ok(rows)
}

async fn definition_source_outcome(
    state: &BackendState,
    ctx: &mut Ctx,
    resolved: &[RacliTarget],
    target: &Target,
    qh: &str,
    max: usize,
    cursor: Option<&str>,
) -> NResult<ToolOutcome> {
    let col = collect_source_lines(state, ctx, resolved).await?;
    shape_resolved_source(&col, target, qh, max, cursor)
}

async fn definition_rows_outcome(
    state: &BackendState,
    ctx: &mut Ctx,
    req: &DefinitionArgs,
    resolved: &[RacliTarget],
    qh: &str,
) -> NResult<ToolOutcome> {
    let rows = collect_definition_rows(state, ctx, resolved, req.hover).await?;
    let (deduped, _dups) = dedup_rows(rows);
    if deduped.is_empty() {
        return Err(NavError::not_found(format!(
            "no definition found for {}",
            req.target.summary()
        )));
    }
    let items: Vec<String> = deduped.iter().map(|r| r.rendered.clone()).collect();
    let row_refs: Vec<&LocationRow> = deduped.iter().collect();
    let fp = fingerprint_rows(&row_refs);
    let raw = raw_of_rendered(&items);
    let page = shape_page(ShapeRequest {
        items: &items,
        item_groups: None,
        group_summary: None,
        header_lines: &[],
        footer_lines: &[],
        max_chars: req.max,
        cursor_raw: req.cursor.as_deref(),
        qhash: qh,
        fingerprint: &fp,
        oversize: OversizePolicy::TruncateItem,
    })?;
    Ok(ToolOutcome::fresh(page.text, page.truncated, raw))
}

pub(crate) async fn tool_definition(
    state: &BackendState,
    ctx: &mut Ctx,
    args: &Value,
) -> NResult<ToolOutcome> {
    let (req, resolved) = resolve_definition_request(state, ctx, args).await?;
    let normalized = json!({
        "target": req.target.normalized_value(),
        "kind": req.kind,
        "glob": req.glob,
        "hover": req.hover,
        "source": req.source,
    });
    let qh = query_hash("definition", &normalized);
    if req.source {
        return definition_source_outcome(
            state,
            ctx,
            &resolved,
            &req.target,
            &qh,
            req.max,
            req.cursor.as_deref(),
        )
        .await;
    }
    definition_rows_outcome(state, ctx, &req, &resolved, &qh).await
}

pub(crate) async fn tool_symbol_source(
    state: &BackendState,
    ctx: &mut Ctx,
    args: &Value,
) -> NResult<ToolOutcome> {
    let (target, kind, glob) = parse_target(args)?;
    let max = state.parse_max_chars(args)?;
    let cursor = get_cursor_arg(args)?;
    let (resolved, errors) = resolve_targets(state, ctx, &target, &kind, &glob).await?;
    if let Target::Symbol(sym) = &target {
        check_resolved(Some(sym), &resolved, &errors)?;
    } else {
        check_resolved(None, &resolved, &errors)?;
    }
    let col = collect_source_lines(state, ctx, &resolved).await?;
    let normalized = json!({"target": target.normalized_value(), "kind": kind, "glob": glob});
    let qh = query_hash("symbol_source", &normalized);
    shape_resolved_source(&col, &target, &qh, max, cursor.as_deref())
}

#[cfg(test)]
mod tests {
    use super::{declaration_of_target, shape_source_outcome, SourceCollection};
    use crate::backend::raw_of_rendered;
    use racli::symbol::Target as RacliTarget;

    #[test]
    fn file_uri_targets_handle_spaces_and_hash() {
        let t = RacliTarget {
            symbol: None,
            file_path: "/tmp/a b#c.rs".to_string(),
            line: 0,
            character: 0,
        };
        let (_, header) = declaration_of_target(&t);
        assert!(header.contains("/tmp/a b#c.rs"), "{header}");
        let site = crate::backend::TargetSite::from_target(&t);
        assert_eq!(site.display_path(), "/tmp/a b#c.rs");
    }

    #[test]
    fn source_page_counts_only_numbered_lines_and_keeps_headers() {
        let col = SourceCollection {
            headers: vec![
                "src/widget.rs:10:1 Widget::render [METHOD]".to_string(),
                "src/widget.rs:20:1 Widget::other [METHOD]".to_string(),
            ],
            lines: vec![
                "   9  impl Widget {".to_string(),
                "  10  pub fn render(&self) {}".to_string(),
            ],
            source_text_for_hash: "fn render() {}".to_string(),
        };
        let out = shape_source_outcome(&col, "qh", 8000, None).unwrap();
        assert!(out.text.starts_with("total: 2\n"), "{}", out.text);
        assert!(out.text.contains("showing: 2 of 2\n"), "{}", out.text);
        assert!(out
            .text
            .contains("src/widget.rs:10:1 Widget::render [METHOD]"));
        assert!(out
            .text
            .contains("src/widget.rs:20:1 Widget::other [METHOD]"));
        assert_eq!(out.raw_chars, raw_of_rendered(&col.lines));
        assert!(!out.truncated);
    }

    #[test]
    fn source_page_with_no_source_lines_keeps_header_and_adds_note() {
        let col = SourceCollection {
            headers: vec!["src/widget.rs:167:5 Widget [STRUCT]".to_string()],
            lines: Vec::new(),
            source_text_for_hash: String::new(),
        };
        let out = shape_source_outcome(&col, "qh", 8000, None).unwrap();
        assert!(out.text.starts_with("total: 0\n"), "{}", out.text);
        assert!(out.text.contains("showing: 0 of 0\n"), "{}", out.text);
        assert!(
            out.text.contains("src/widget.rs:167:5 Widget [STRUCT]"),
            "{}",
            out.text
        );
        assert!(
            out.text.contains(
                "note: no source available for this definition (macro-generated symbols may have no source)"
            ),
            "{}",
            out.text
        );
        assert_eq!(out.raw_chars, 0);
    }
}
