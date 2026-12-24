//! Navigation tools: symbol search, definitions/source pages, references,
//! call hierarchy, implementations and hover signature extraction.

mod call_hierarchy;
mod definition;
mod hover;
mod implementations;
mod references;
mod search;

pub use call_hierarchy::lsp_symbol_kind_str;
pub(crate) use call_hierarchy::{
    call_item_key, call_item_pos, classify_call_path, fetch_calls, tool_call_hierarchy,
};
pub(crate) use definition::{
    collect_source_lines, declaration_of_target, tool_definition, tool_symbol_source,
};
pub use hover::extract_hover_signature;
pub(crate) use implementations::{tool_implementations, trim_impl_suffix};
pub(crate) use references::tool_references;
pub(crate) use search::{tool_search, tool_text_search};
