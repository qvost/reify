//! Per-session bounded freshness and output validation. Raw transport is untouched.
use crate::{HttpResponse, MAX_JSON_BYTES, PendingRequest};
use http::{HeaderMap, HeaderName, HeaderValue};
use reify_core::{
    ReifyError,
    cache::{CacheKey, http::HttpCachePolicy},
    domain::BodyEncoding,
};
use reify_synth::compiler::PreparedTool;
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::time::Instant;

struct Entry {
    key: CacheKey,
    response: HttpResponse,
    stored: Instant,
    policy: HttpCachePolicy,
    size: usize,
}

/// Isolated HTTP response cache, bounded to 64 entries and 4 MiB per session.
/// Only anonymous GETs without caller headers and explicit freshness are eligible.
#[derive(Default)]
pub struct ResponseCache {
    entries: VecDeque<Entry>,
    bytes: usize,
    closed: bool,
}

impl ResponseCache {
    fn get(&mut self, key: CacheKey) -> Option<HttpResponse> {
        let now = Instant::now();
        self.entries.retain(|entry| {
            if entry
                .policy
                .remaining(now.saturating_duration_since(entry.stored))
                .is_zero()
            {
                self.bytes = self.bytes.saturating_sub(entry.size);
                false
            } else {
                true
            }
        });
        self.entries
            .iter()
            .find(|entry| entry.key == key)
            .map(|entry| entry.response.clone())
    }

    fn insert(&mut self, key: CacheKey, response: &HttpResponse, delay: Duration) {
        if self.closed || !(200..300).contains(&response.status) {
            return;
        }
        let Some(headers) = response_headers(response) else {
            return;
        };
        let Some(policy) = HttpCachePolicy::from_headers(&headers, delay) else {
            return;
        };
        if policy.remaining(Duration::ZERO).is_zero() {
            return;
        }
        let size = response.body.len()
            + response.protocol.len()
            + response
                .headers
                .iter()
                .map(|(name, value)| name.len() + value.len())
                .sum::<usize>();
        if size > MAX_JSON_BYTES {
            return;
        }
        if let Some(index) = self.entries.iter().position(|entry| entry.key == key)
            && let Some(entry) = self.entries.remove(index)
        {
            self.bytes -= entry.size;
        }
        while self.entries.len() >= 64 || self.bytes + size > MAX_JSON_BYTES {
            let Some(entry) = self.entries.pop_front() else {
                return;
            };
            self.bytes -= entry.size;
        }
        self.bytes += size;
        self.entries.push_back(Entry {
            key,
            response: response.clone(),
            stored: Instant::now(),
            policy,
            size,
        });
    }

    pub(crate) fn close(&mut self) {
        self.entries.clear();
        self.bytes = 0;
        self.closed = true;
    }
}

/// An admitted prepared call. Validation and cache policy are shared by both FFIs.
pub struct PendingCall {
    request: PendingRequest,
    renderer: PreparedTool,
    encoding: BodyEncoding,
    cache: Arc<Mutex<ResponseCache>>,
    key: Option<CacheKey>,
}

impl PendingCall {
    pub(crate) fn new(
        request: PendingRequest,
        renderer: PreparedTool,
        encoding: BodyEncoding,
        cache: Arc<Mutex<ResponseCache>>,
        key: Option<CacheKey>,
    ) -> Self {
        Self {
            request,
            renderer,
            encoding,
            cache,
            key,
        }
    }

    /// Execute once, validate successful declared output, then retain eligible data.
    /// Accepted work may finish after close; it cannot refill a closed cache.
    pub async fn execute(self) -> Result<HttpResponse, ReifyError> {
        let deadline = self.request.deadline();
        if Instant::now() >= deadline {
            return Err(unavailable());
        }
        if let Some(key) = self.key
            && let Some(response) = self.cache.lock().map_err(|_| unavailable())?.get(key)
        {
            return Ok(response);
        }
        let started = Instant::now();
        let response = self.request.execute().await?;
        if (200..300).contains(&response.status) {
            let value = if let Some(format) = self.encoding.grpc_web() {
                let status = response
                    .headers
                    .iter()
                    .find(|(name, _)| name == "grpc-status")
                    .and_then(|(_, value)| std::str::from_utf8(value).ok());
                Some(format.decode_response(&response.body, status)?)
            } else {
                serde_json::from_slice(&response.body).ok()
            };
            self.renderer.validate_output(value.as_ref())?;
            if Instant::now() >= deadline {
                return Err(unavailable());
            }
            if let Some(key) = self.key {
                self.cache.lock().map_err(|_| unavailable())?.insert(
                    key,
                    &response,
                    started.elapsed(),
                );
            }
        }
        Ok(response)
    }
}

fn response_headers(response: &HttpResponse) -> Option<HeaderMap> {
    let mut headers = HeaderMap::new();
    for (name, value) in &response.headers {
        headers.append(
            HeaderName::from_bytes(name.as_bytes()).ok()?,
            HeaderValue::from_bytes(value).ok()?,
        );
    }
    Some(headers)
}

pub(crate) fn unavailable() -> ReifyError {
    ReifyError::ExecutionError("binding session unavailable or deadline exceeded".into())
}

#[cfg(test)]
mod tests {
    use crate::{PreparedSession, TransportOptions, synthesize_json};
    use reify_core::domain::CompiledTool;
    use serde_json::{Value, json};

    #[test]
    fn url_only_cache_admits_bodyless_gets_and_rejects_body_variants()
    -> Result<(), Box<dyn std::error::Error>> {
        let catalog: Value = serde_json::from_str(&synthesize_json(
            "http://127.0.0.1:1",
            include_str!("../../fixtures/captures.json"),
            None,
            None,
        )?)?;
        let mut tool: CompiledTool = serde_json::from_value(catalog["tools"][0].clone())?;
        tool.execution.query_param_mappings.clear();
        tool.execution.upstream_url_template = "http://127.0.0.1:1/items".into();
        for body in [None, Some(json!({"q":"{q}"}))] {
            tool.execution.body_template = body.clone();
            let session =
                PreparedSession::new(&serde_json::to_string(&tool)?, TransportOptions::default())?;
            for q in ["one", "two"] {
                let arguments = json!({"q":q}).to_string();
                let rendered = session.plan.render(&arguments)?;
                assert_eq!(rendered.url.as_str(), "http://127.0.0.1:1/items");
                if body.is_some() {
                    assert_eq!(rendered.body, Some(json!({"q":q}).to_string()));
                }
                let call = session.prepare_call(&arguments, "[]")?;
                assert_eq!(call.key.is_some(), body.is_none());
            }
        }
        Ok(())
    }
}
