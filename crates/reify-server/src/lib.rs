//! Scoped, stateless MCP mounts with shared compilation and passive drift recovery.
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
mod admission;
mod exports;
mod graphql;
pub mod handler;
pub mod healing;
mod listener;
mod metrics;
mod mount_token;
mod parameter_headers;
pub mod proxy;
mod request_body;
mod resilience;
mod response_cache;
pub mod server;
pub mod store;
pub use reify_telemetry::{ReifyTelemetry, validate_endpoint};
mod websocket;
mod wire;
use reify_core::ReifyError;
pub use server::{
    AppBuilder, BrowserAppBuilder, MountedApp, ReifyServer, community_app, prewarmed_app,
};
pub use store::warm_profiles;
fn failure(message: impl Into<String>) -> ReifyError {
    ReifyError::ExecutionError(message.into())
}
