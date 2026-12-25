//! Stdio MCP frontend for the 2026-07-28 stateless protocol.

use crate::core::resolve_root;
use std::path::PathBuf;

pub const MCP_PROTOCOL_VERSION: &str = "2026-07-28";
pub const SUPPORTED_PROTOCOL_VERSIONS: [&str; 1] = [MCP_PROTOCOL_VERSION];
pub const CACHE_TTL_MS: u64 = 3_600_000;
pub const SERVER_NAME: &str = "navrust";
pub const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");

pub(crate) const PROTOCOL_VERSION_KEY: &str = "io.modelcontextprotocol/protocolVersion";
pub(crate) const CLIENT_CAPABILITIES_KEY: &str = "io.modelcontextprotocol/clientCapabilities";
pub(crate) const CLIENT_INFO_KEY: &str = "io.modelcontextprotocol/clientInfo";
pub(crate) const SERVER_INFO_KEY: &str = "io.modelcontextprotocol/serverInfo";
pub(crate) const INSTRUCTIONS: &str = include_str!("../../templates/mcp/instructions.md");

mod protocol;
mod schemas;
mod stdio;

pub use protocol::{
    discover_result, handle_request, handle_request_with_config, tools_list_for_config,
    tools_list_result_for, validate_request_meta, MetaError,
};
pub use schemas::tools_list;
pub use stdio::MAX_MCP_LINE_BYTES;

pub fn run_mcp() -> i32 {
    run_mcp_with_root(resolve_root())
}

pub fn run_mcp_with_root(root: PathBuf) -> i32 {
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            crate::event_log!("[navrust mcp] cannot build runtime: {e}");
            return 1;
        }
    };
    rt.block_on(stdio::run(root))
}
