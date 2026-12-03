//! Deterministic compilation keys scoped to canonical host/port and normalized goal.
use crate::domain::{Target, normalize_goal};
use std::{borrow::Cow, fmt};
/// A BLAKE3 digest stored inline as exactly 32 bytes, without heap allocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CacheKey([u8; 32]);
impl CacheKey {
    /// Restore an exact compilation digest without hashing it again.
    /// This does not authenticate the key or establish a principal boundary.
    pub const fn from_bytes(digest: [u8; 32]) -> Self {
        Self(digest)
    }
    /// Hash a versioned, length-prefixed domain and goal tuple. Paths, queries,
    /// fragments, credentials, and scheme are deliberately excluded. Nondefault
    /// ports remain part of the authority. This is a compilation key, not an
    /// authenticated response-cache key; callers must partition private results.
    pub fn from_target(target: &Target) -> Self {
        let raw = target.url.host_str().unwrap_or("");
        let host = if raw.bytes().any(|b| b.is_ascii_uppercase()) {
            Cow::Owned(raw.to_ascii_lowercase())
        } else {
            Cow::Borrowed(raw)
        };
        let domain = match target.url.port() {
            Some(port) => Cow::Owned(format!("{host}:{port}")),
            None => host,
        };
        let goal = normalize_goal(target.goal.as_deref().unwrap_or(""));
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"reify:target:v1\0");
        for part in [domain.as_bytes(), goal.as_bytes()] {
            hasher.update(&(part.len() as u64).to_le_bytes());
            hasher.update(part);
        }
        for host in &target.allowed_api_hosts {
            hasher.update(&(host.len() as u64).to_le_bytes());
            hasher.update(host.as_bytes());
        }
        Self(*hasher.finalize().as_bytes())
    }
    /// Key a document plan by its page URL and goal so another document on the
    /// same host cannot reuse its GET destination.
    pub fn from_document(target: &Target) -> Self {
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"reify:document:v1\0");
        hasher.update(Self::from_target(target).as_bytes());
        hasher.update(target.url.as_str().as_bytes());
        Self(*hasher.finalize().as_bytes())
    }
    /// Lowercase, 64-character hexadecimal representation.
    pub fn to_hex(&self) -> String {
        blake3::Hash::from_bytes(self.0).to_hex().to_string()
    }
    /// Borrow the exact 256-bit digest.
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}
impl fmt::Display for CacheKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", blake3::Hash::from_bytes(self.0).to_hex())
    }
}

/// HTTP response cache policy and execution indicators.
pub mod http;
