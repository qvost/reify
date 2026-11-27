//! Bound retained metadata, including amplification across small 304 responses.
use crate::failure;
use http::{HeaderMap, HeaderName, HeaderValue, header};
use reify_core::{ReifyError, cache::http::HttpCachePolicy, http_headers::check_header_limits};
use std::time::Duration;

pub(super) fn within_limits(headers: &HeaderMap) -> bool {
    check_fields(headers.iter()).is_ok()
}

pub(crate) fn cache_policy(headers: &HeaderMap, delay: Duration) -> Option<HttpCachePolicy> {
    if !within_limits(headers) {
        return None;
    }
    HttpCachePolicy::from_headers(headers, delay)
}

fn metadata_error() -> ReifyError {
    // This describes peer metadata, not local pre-dispatch capacity. Never put
    // arbitrary upstream header names or values into a diagnostic.
    failure("upstream cache metadata exceeds 128 fields or 64 KiB")
}

fn check_fields<'a>(
    fields: impl Iterator<Item = (&'a HeaderName, &'a HeaderValue)>,
) -> Result<(), ReifyError> {
    check_header_limits(fields.map(|(name, value)| (name.as_str(), value.as_bytes())))
        .map_err(|_| metadata_error())
}

fn effective_fields<'a>(
    previous: &'a HeaderMap,
    updates: &'a HeaderMap,
) -> impl Iterator<Item = (&'a HeaderName, &'a HeaderValue)> {
    previous
        .iter()
        .filter(|(name, _)| {
            *name != header::AGE && *name != header::DATE && !updates.contains_key(*name)
        })
        .chain(updates.iter())
}

/// Admit the effective representation before allocating its destination map.
/// Replaced names count only their new values; every repeated value counts.
pub(crate) fn revalidated_headers(
    previous: &HeaderMap,
    updates: &HeaderMap,
) -> Result<HeaderMap, ReifyError> {
    check_fields(effective_fields(previous, updates))?;
    let mut merged = HeaderMap::new();
    for (name, value) in effective_fields(previous, updates) {
        merged
            .try_append(name.clone(), value.clone())
            .map_err(|_| metadata_error())?;
    }
    Ok(merged)
}

#[cfg(test)]
mod tests;
