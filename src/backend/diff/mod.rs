//! Git diff context tool: git diff/untracked collection, hunk-to-symbol
//! mapping, caller enrichment and rendering.

mod entries;
mod git;
mod tool;

pub(crate) use entries::has_unmapped_entries;
pub use entries::{
    lsp_kind_for_symbol_type, map_changed_hunks_to_symbols, outline_symbol_spans_from_source,
    DiffCallerInfo, DiffEntry, OutlineSymbolSpan,
};
pub use git::{git_diff_hunks, git_untracked_rs, parse_hunk_new_range, unquote_git_path};
pub use git::{parse_git_diff_u0, ChangedHunk};
pub use tool::collect_diff_entries_local;
pub(crate) use tool::{collect_diff_entries, tool_diff_context};
