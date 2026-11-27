//! Loopback HTTP forwarding with explicit, domain-scoped developer credentials.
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
pub mod client;
pub mod server;
pub use client::BridgeClient;
mod session;
pub mod store;
pub use server::{
    BridgeServer, ForwardRequest, ForwardResponse, ForwardTransport, HttpTransport, ResponseBody,
};
