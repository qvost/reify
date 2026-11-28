//! Deterministic induction of task-scoped MCP tools from captured HTTP exchanges.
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
#![forbid(unsafe_code)]
#![warn(missing_docs)]
pub mod cluster;
pub mod compiler;
pub mod engine;
mod graphql;
mod openapi;
pub mod prune;
pub mod schema;
mod words;
/// Explicit sequential workflow compilation and data binding.
pub mod workflow;
pub use engine::{SynthEngine, SynthOutput};
