//! JSON-RPC envelopes, Streamable HTTP routing, and Reify tool models.
mod envelope;
mod exports;
mod headers;
mod tools;
pub use envelope::*;
pub use exports::*;
pub use headers::*;
pub use tools::*;
/// Core protocol failures use the shared descriptive boundary error.
pub type McpError = crate::ReifyError;
/// Default MCP protocol revision used for new clients.
pub const PROTOCOL_VERSION: &str = "2026-07-28";
/// MCP protocol revisions accepted by this server, newest first.
pub const SUPPORTED_PROTOCOL_VERSIONS: &[&str] =
    &["2026-07-28", "2025-11-25", "2025-06-18", "2025-03-26"];

/// Whether a client requested a supported MCP protocol revision.
pub fn is_supported_protocol_version(version: &str) -> bool {
    SUPPORTED_PROTOCOL_VERSIONS.contains(&version)
}
