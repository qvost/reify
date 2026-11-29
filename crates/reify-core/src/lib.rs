//! Shared, transport-independent foundations for Reify.
//!
//! HTTP headers borrow their backing map; JSON domain values own their data.
//! No runtime, network connections, or session storage is required.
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
pub mod cache;
pub mod domain;
pub mod error;
pub mod html;
pub mod http_headers;
pub mod mcp;
pub mod profiles;
pub mod security;
pub mod tenant;
pub use error::ReifyError;
