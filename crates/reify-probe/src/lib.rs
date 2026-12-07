//! Bounded SSR state extraction, with isolated browser traffic capture as fallback.
#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::todo,
        clippy::unimplemented,
        clippy::unreachable
    )
)]
#![warn(missing_docs)]
pub mod action;
pub mod auth;
pub mod cdp;
mod crawl;
mod discovery;
pub mod engine;
pub mod filter;
mod metadata;
mod mutation;
pub mod process;
/// Browser body decoding for JSON, forms, GraphQL and gRPC-Web.
pub mod protocol;
pub mod ssr;
mod websocket;
pub use engine::{ProbeDiagnostics, ProbeEngine, ProbeOutput, RenderedDocument};
pub use process::{ChromiumLaunchOptions, ChromiumSandbox};
use reify_core::ReifyError;
fn failure(context: &str, error: impl std::fmt::Display) -> ReifyError {
    ReifyError::ExecutionError(format!("{context}: {error}"))
}
