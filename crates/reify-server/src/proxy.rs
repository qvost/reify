//! Bounded upstream invocation. Redirects are disabled to prevent credential forwarding.
use crate::{
    failure,
    response_cache::{Entry, Key, ResponseCache},
};
use bytes::Bytes;
use chrono::Utc;
use futures_util::{Stream, stream};
use http::Method;
use reify_core::{
    ReifyError,
    cache::http::{CacheStatus, HttpCachePolicy, valid_etag},
    domain::{AuthContext, CompiledTool, ToolKind},
    html::Document,
    mcp::{CacheHint, CacheScope, ContentBlock, ToolCallResult},
};
use serde_json::{Value, json};
use std::{
    pin::Pin,
    sync::Arc,
    time::{Duration, Instant},
};

struct Fetched {
    status: u16,
    bytes: Bytes,
    cache_status: CacheStatus,
    policy: Option<(HttpCachePolicy, Duration)>,
    read_error: Option<&'static str>,
}
impl Fetched {
    fn stored(entry: &Entry, cache_status: CacheStatus, age: Duration) -> Self {
        Self {
            status: 200,
            bytes: entry.bytes.clone(),
            cache_status,
            policy: Some((entry.policy, age)),
            read_error: None,
        }
    }
    fn failed(status: u16, message: &'static str) -> Self {
        Self {
            status,
            bytes: Bytes::new(),
            cache_status: CacheStatus::Miss,
            policy: None,
            read_error: Some(message),
        }
    }
}

const MAX_RESPONSE: usize = 4 * 1024 * 1024;
pub(crate) type UpstreamChunks = Pin<Box<dyn Stream<Item = Result<Bytes, &'static str>> + Send>>;

struct StreamFill {
    cache: ResponseCache,
    key: Key,
    headers: http::HeaderMap,
    policy: HttpCachePolicy,
    bytes: Vec<u8>,
    started: Instant,
}

/// Upstream status and a bounded stream of response body chunks.
pub(crate) struct StreamingProxyResponse {
    /// Upstream HTTP status, including non-success statuses.
    pub status: u16,
    /// Body chunks, or one terminal bounded-read error.
    pub chunks: UpstreamChunks,
    pub cache_status: CacheStatus,
}
/// One invocation plus status for drift classification.
pub struct ProxyResponse {
    /// Upstream HTTP status, including non-success statuses.
    pub status: u16,
    /// Portable content plus a tool-level failure flag.
    pub result: ToolCallResult,
    /// Whether an upstream representation was reused.
    pub cache_status: CacheStatus,
}
/// Connection-pooled upstream client with bounded timeouts and TLS support.
#[derive(Clone)]
pub struct UpstreamProxy {
    client: reqwest::Client,
    bridge: Option<reify_bridge::BridgeClient>,
    cache: ResponseCache,
}
impl UpstreamProxy {
    /// Configure a pooled client; no automatic retries of mutation methods.
    pub fn new() -> Result<Self, ReifyError> {
        let client = reqwest::Client::builder()
            .no_proxy()
            .user_agent(concat!("reify/", env!("CARGO_PKG_VERSION")))
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(20))
            .build()
            .map_err(|_| failure("cannot construct upstream client"))?;
        Ok(Self {
            client,
            cache: ResponseCache::new(),
            bridge: reify_bridge::BridgeClient::from_env()?,
        })
    }
    /// Render and invoke a synthesized tool, preserving JSON and HTTP failures.
    pub async fn execute(
        &self,
        tool: &CompiledTool,
        arguments: &Value,
        auth: &AuthContext,
    ) -> Result<ProxyResponse, ReifyError> {
        let prepared = reify_synth::compiler::PreparedTool::new(tool)?;
        let headers = auth.to_headers()?;
        self.execute_prepared(tool, &prepared, arguments, auth, &headers)
            .await
    }
    pub(crate) async fn execute_prepared(
        &self,
        tool: &CompiledTool,
        prepared: &reify_synth::compiler::PreparedTool,
        arguments: &Value,
        auth: &AuthContext,
        headers: &http::HeaderMap,
    ) -> Result<ProxyResponse, ReifyError> {
        let request = self
            .prepare_request(tool, prepared, arguments, auth, headers)
            .await?;
        let document = tool.execution_mode != ToolKind::WireRpc;
        let document_url = document.then(|| request.url().clone());
        // Bridge credentials may rotate independently. Never bypass bridge/auth checks.
        let key = self.cache_key(&request, tool, headers);
        let stored = key.as_ref().and_then(|key| self.cache.get(key));
        let fetched = if let Some(entry) = &stored {
            let age = entry.stored.elapsed();
            if !entry.policy.remaining(age).is_zero() {
                Fetched::stored(entry, CacheStatus::Hit, age)
            } else if entry.policy.allows_stale(age) {
                if let Some(guard) = entry.begin_refresh() {
                    let proxy = self.clone();
                    let key = key.clone();
                    let entry = Arc::clone(entry);
                    tokio::spawn(async move {
                        let _guard = guard;
                        if proxy.fetch(request, key, Some(entry)).await.is_err() {
                            tracing::debug!("background response revalidation failed");
                        }
                    });
                }
                Fetched::stored(entry, CacheStatus::Stale, age)
            } else {
                self.fetch(request, key, stored).await?
            }
        } else {
            self.fetch(request, key, None).await?
        };
        let Fetched {
            status,
            bytes,
            cache_status,
            policy,
            read_error,
        } = fetched;
        if let Some(message) = read_error {
            return Ok(body_failure(status, message));
        }
        let document_url = document_url.filter(|_| (200..300).contains(&status));
        let cache_hint = policy.map(|(policy, age)| CacheHint {
            ttl_ms: policy.remaining(age).as_millis().min(u64::MAX as u128) as u64,
            cache_scope: CacheScope::Domain,
            revalidate_in_background: cache_status == CacheStatus::Stale,
        });
        let mut result = if let Some(url) = document_url {
            let kind = tool.execution_mode;
            let section = arguments
                .get("section")
                .and_then(Value::as_str)
                .map(str::to_owned);
            tokio::task::spawn_blocking(move || {
                let document = Document::parse(&bytes, &url);
                let block = match kind {
                    ToolKind::DocumentReader => ContentBlock::Text {
                        text: document.markdown(section.as_deref()),
                    },
                    ToolKind::LinkExtractor => ContentBlock::Json {
                        json: json!({"links": document.links()}),
                    },
                    ToolKind::ContactExtractor => ContentBlock::Json {
                        json: json!(document.contact_points()),
                    },
                    ToolKind::WireRpc => unreachable!("wire responses use body_result"),
                };
                result_with_content(status, block)
            })
            .await
            .map_err(|_| failure("document extraction failed"))?
        } else {
            body_result(status, bytes.to_vec())
        };
        result.cache_status = cache_status;
        result.result.cache_hint = cache_hint;
        Ok(result)
    }

    /// Invoke a prepared tool and expose its body as bounded upstream chunks.
    pub(crate) async fn execute_prepared_streaming(
        &self,
        tool: &CompiledTool,
        prepared: &reify_synth::compiler::PreparedTool,
        arguments: &Value,
        auth: &AuthContext,
        headers: &http::HeaderMap,
    ) -> Result<StreamingProxyResponse, ReifyError> {
        let request = self
            .prepare_request(tool, prepared, arguments, auth, headers)
            .await?;
        let key = self.cache_key(&request, tool, headers);
        let previous = key.as_ref().and_then(|key| self.cache.get(key));
        if let Some(entry) = &previous {
            let age = entry.stored.elapsed();
            let status = if !entry.policy.remaining(age).is_zero() {
                CacheStatus::Hit
            } else {
                CacheStatus::Stale
            };
            if status == CacheStatus::Hit || entry.policy.allows_stale(age) {
                if status == CacheStatus::Stale
                    && let Some(guard) = entry.begin_refresh()
                {
                    let proxy = self.clone();
                    let entry = Arc::clone(entry);
                    tokio::spawn(async move {
                        let _guard = guard;
                        let _ = proxy.fetch(request, key, Some(entry)).await;
                    });
                }
                let bytes = entry.bytes.clone();
                return Ok(StreamingProxyResponse {
                    status: 200,
                    cache_status: status,
                    chunks: Box::pin(stream::once(async move { Ok(bytes) })),
                });
            }
            // Synchronous validation of an expired representation still uses the
            // common 304 merge logic; ordinary cold streams remain incremental.
            let fetched = self.fetch(request, key, previous).await?;
            let chunk = fetched.read_error.map_or_else(|| Ok(fetched.bytes), Err);
            return Ok(StreamingProxyResponse {
                status: fetched.status,
                cache_status: fetched.cache_status,
                chunks: Box::pin(stream::once(async move { chunk })),
            });
        }
        let mutation = request.method() != Method::GET && request.method() != Method::HEAD;
        let start = Instant::now();
        let response = self
            .client
            .execute(request)
            .await
            .map_err(|_| failure("upstream request failed or timed out"))?;
        if mutation && response.status().is_success() {
            self.cache.invalidate_all();
        }
        let status = response.status().as_u16();
        let response_headers = response.headers().clone();
        let policy = if status == 200 && key.is_some() {
            HttpCachePolicy::from_headers(&response_headers, start.elapsed())
        } else {
            None
        };
        let oversized = response
            .content_length()
            .is_some_and(|n| n > MAX_RESPONSE as u64);
        let chunks = if oversized {
            Box::pin(stream::once(async {
                Err("upstream response exceeds 4 MiB")
            })) as UpstreamChunks
        } else {
            let fill = key.zip(policy).map(|(key, policy)| StreamFill {
                cache: self.cache.clone(),
                key,
                headers: response_headers,
                policy,
                bytes: Vec::new(),
                started: Instant::now(),
            });
            Box::pin(stream::unfold(
                (response, 0usize, false, fill),
                |(mut response, mut size, done, mut fill)| async move {
                    if done {
                        return None;
                    }
                    match response.chunk().await {
                        Ok(Some(chunk)) => {
                            if size.saturating_add(chunk.len()) > MAX_RESPONSE {
                                Some((
                                    Err("upstream response exceeds 4 MiB"),
                                    (response, size, true, None),
                                ))
                            } else {
                                size += chunk.len();
                                if let Some(fill) = &mut fill {
                                    fill.bytes.extend_from_slice(&chunk);
                                }
                                Some((Ok(chunk), (response, size, false, fill)))
                            }
                        }
                        Ok(None) => {
                            if let Some(mut fill) = fill {
                                fill.policy.initial_age = fill
                                    .policy
                                    .initial_age
                                    .saturating_add(fill.started.elapsed());
                                fill.cache.insert(
                                    fill.key,
                                    Arc::new(Entry::new(
                                        Bytes::from(fill.bytes),
                                        fill.headers,
                                        fill.policy,
                                    )),
                                );
                            }
                            None
                        }
                        Err(_) => Some((
                            Err("cannot read upstream response"),
                            (response, size, true, None),
                        )),
                    }
                },
            )) as UpstreamChunks
        };
        Ok(StreamingProxyResponse {
            status,
            chunks,
            cache_status: CacheStatus::Miss,
        })
    }

    fn cache_key(
        &self,
        request: &reqwest::Request,
        tool: &CompiledTool,
        headers: &http::HeaderMap,
    ) -> Option<Key> {
        (self.bridge.is_none()
            && headers.is_empty()
            && tool.execution.required_auth_keys.is_empty()
            && request.method() == Method::GET
            && request.body().is_none()
            && request.url().username().is_empty()
            && request.url().password().is_none())
        .then(|| {
            self.cache.key(
                tool.execution_mode != ToolKind::WireRpc,
                request.url().as_str(),
            )
        })
    }

    async fn fetch(
        &self,
        mut request: reqwest::Request,
        key: Option<Key>,
        previous: Option<Arc<Entry>>,
    ) -> Result<Fetched, ReifyError> {
        let conditional = previous
            .as_ref()
            .and_then(|entry| entry.headers.get(http::header::ETAG))
            .filter(|tag| tag.to_str().is_ok_and(valid_etag))
            .cloned();
        if let Some(etag) = &conditional {
            request
                .headers_mut()
                .insert(http::header::IF_NONE_MATCH, etag.clone());
        }
        let mutation = request.method() != Method::GET && request.method() != Method::HEAD;
        let start = Instant::now();
        let mut response = self
            .client
            .execute(request)
            .await
            .map_err(|_| failure("upstream request failed or timed out"))?;
        let delay = start.elapsed();
        let status = response.status().as_u16();
        if mutation && (200..400).contains(&status) {
            self.cache.invalidate_all();
        }
        let mut headers = response.headers().clone();
        if status == 304
            && conditional.is_some()
            && let Some(previous) = previous
        {
            // A validator mismatch cannot validate the stored representation.
            if headers
                .get(http::header::ETAG)
                .is_some_and(|tag| Some(tag) != conditional.as_ref())
            {
                if let Some(key) = &key {
                    self.cache.remove(key);
                }
                return Err(failure("upstream returned a mismatched revalidation ETag"));
            }
            let updates = headers;
            headers = previous.headers.clone();
            headers.remove(http::header::AGE);
            headers.remove(http::header::DATE);
            for name in updates.keys() {
                headers.remove(name);
                for value in updates.get_all(name) {
                    headers.append(name.clone(), value.clone());
                }
            }
            let policy = HttpCachePolicy::from_headers(&headers, delay);
            if let Some(key) = key {
                self.cache.remove(&key);
                if let Some(policy) = policy {
                    self.cache.insert(
                        key,
                        Arc::new(Entry::new(previous.bytes.clone(), headers.clone(), policy)),
                    );
                }
            }
            return Ok(Fetched {
                status: 200,
                bytes: previous.bytes.clone(),
                cache_status: CacheStatus::Hit,
                policy: policy.map(|p| (p, Duration::ZERO)),
                read_error: None,
            });
        }
        if response
            .content_length()
            .is_some_and(|n| n > MAX_RESPONSE as u64)
        {
            if let Some(key) = &key {
                self.cache.remove(key);
            }
            return Ok(Fetched::failed(status, "upstream response exceeds 4 MiB"));
        }
        let mut bytes = Vec::with_capacity(
            response
                .content_length()
                .unwrap_or(0)
                .min(MAX_RESPONSE as u64) as usize,
        );
        loop {
            let chunk = match response.chunk().await {
                Ok(Some(chunk)) => chunk,
                Ok(None) => break,
                Err(_) => return Ok(Fetched::failed(status, "cannot read upstream response")),
            };
            if bytes.len().saturating_add(chunk.len()) > MAX_RESPONSE {
                return Ok(Fetched::failed(status, "upstream response exceeds 4 MiB"));
            }
            bytes.extend_from_slice(&chunk);
        }
        let bytes = Bytes::from(bytes);
        let policy = (status == 200 && key.is_some())
            .then(|| HttpCachePolicy::from_headers(&headers, start.elapsed()))
            .flatten();
        if let Some(key) = key {
            if status < 500 {
                self.cache.remove(&key);
            }
            if let Some(policy) = policy {
                self.cache.insert(
                    key,
                    Arc::new(Entry::new(bytes.clone(), headers.clone(), policy)),
                );
            }
        }
        Ok(Fetched {
            status,
            bytes,
            cache_status: CacheStatus::Miss,
            policy: policy.map(|p| (p, Duration::ZERO)),
            read_error: None,
        })
    }

    async fn prepare_request(
        &self,
        tool: &CompiledTool,
        prepared: &reify_synth::compiler::PreparedTool,
        arguments: &Value,
        auth: &AuthContext,
        headers: &http::HeaderMap,
    ) -> Result<reqwest::Request, ReifyError> {
        let rendered = prepared.render(arguments)?;
        let current = match &self.bridge {
            Some(bridge) => Some(bridge.auth_for(&rendered.url).await?.unwrap_or_default()),
            None => None,
        };
        let current_headers = current.as_ref().map(AuthContext::to_headers).transpose()?;
        let auth = current.as_ref().unwrap_or(auth);
        let headers = current_headers.as_ref().unwrap_or(headers);
        if auth.expires_at.is_some_and(|expiry| expiry <= Utc::now()) {
            return Err(failure(
                "upstream credentials have expired; reify the target again",
            ));
        }
        for key in &tool.execution.required_auth_keys {
            let lower = key.as_str();
            let present = headers.contains_key(lower)
                || auth
                    .csrf_tokens
                    .keys()
                    .any(|k| k.eq_ignore_ascii_case(lower))
                || (lower.eq_ignore_ascii_case("cookie") && !auth.cookies.is_empty());
            if !present {
                return Err(failure(format!(
                    "missing required upstream credential key: {key}"
                )));
            }
        }
        let mut request = if tool.execution_mode == ToolKind::WireRpc {
            let method = Method::from_bytes(rendered.method.as_bytes())
                .map_err(|_| failure("invalid upstream HTTP method"))?;
            self.client
                .request(method, rendered.url)
                .headers(headers.clone())
        } else {
            self.client
                .get(rendered.url)
                .headers(headers.clone())
                .header(
                    http::header::ACCEPT,
                    "text/html, application/xhtml+xml, text/plain;q=0.8, */*;q=0.1",
                )
        };
        if let Some(body) = rendered.body {
            request = match tool.execution.body_encoding {
                reify_core::domain::BodyEncoding::Json => request.json(body.as_ref()),
                reify_core::domain::BodyEncoding::FormUrlEncoded => request
                    .header(
                        http::header::CONTENT_TYPE,
                        "application/x-www-form-urlencoded",
                    )
                    .body(reify_core::domain::encode_form(body.as_ref())?),
            };
        }
        request
            .build()
            .map_err(|_| failure("cannot construct upstream request"))
    }
}
pub(crate) fn body_result(status: u16, bytes: Vec<u8>) -> ProxyResponse {
    let block = match serde_json::from_slice(&bytes) {
        Ok(json) => ContentBlock::Json { json },
        Err(_) => ContentBlock::Text {
            text: String::from_utf8(bytes)
                .unwrap_or_else(|error| String::from_utf8_lossy(&error.into_bytes()).into_owned()),
        },
    };
    result_with_content(status, block)
}

fn result_with_content(status: u16, block: ContentBlock) -> ProxyResponse {
    ProxyResponse {
        status,
        cache_status: CacheStatus::Miss,
        result: ToolCallResult {
            content: vec![block],
            is_error: !(200..300).contains(&status),
            cache_hint: None,
        },
    }
}
pub(crate) fn body_failure(status: u16, message: &str) -> ProxyResponse {
    // Preserve status evidence for drift even when the body is unavailable.
    ProxyResponse {
        status,
        cache_status: CacheStatus::Miss,
        result: ToolCallResult {
            content: vec![ContentBlock::Text {
                text: message.into(),
            }],
            is_error: true,
            cache_hint: None,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn credentials_are_canonical_sensitive_and_deterministic() {
        let auth = AuthContext {
            cookies: std::collections::HashMap::from([
                ("b".into(), "2".into()),
                ("a".into(), "1".into()),
            ]),
            authorization_header: Some("Bearer secret".into()),
            csrf_tokens: std::collections::HashMap::from([("csrftoken".into(), "csrf".into())]),
            ..Default::default()
        };
        let headers = auth.to_headers().unwrap();
        assert_eq!(headers["cookie"], "a=1; b=2");
        assert_eq!(headers["x-csrf-token"], "csrf");
        assert!(headers["authorization"].is_sensitive());
    }
    #[test]
    fn rejects_header_injection_cookie_separators_and_reserved_headers() {
        let mut auth = AuthContext {
            authorization_header: Some("Bearer x\r\nx-evil: 1".into()),
            ..Default::default()
        };
        assert!(auth.to_headers().is_err());
        auth.authorization_header = None;
        auth.cookies.insert("session".into(), "a; evil=b".into());
        assert!(auth.to_headers().is_err());
        auth.cookies.clear();
        auth.custom_headers
            .insert("Host".into(), "evil.test".into());
        assert!(auth.to_headers().is_err());
    }
    #[tokio::test]
    async fn upstream_deadline_cannot_populate_the_cache() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            axum::serve(
                listener,
                axum::Router::new().route(
                    "/",
                    axum::routing::get(|| async { std::future::pending::<String>().await }),
                ),
            )
            .await
            .unwrap();
        });
        let mut proxy = UpstreamProxy::new().unwrap();
        proxy.client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_millis(20))
            .build()
            .unwrap();
        let target = reify_core::domain::Target::new(&url, None).unwrap();
        let tool = reify_synth::SynthEngine::new()
            .synthesize(&target, &[], &AuthContext::default())
            .unwrap()
            .tools
            .remove(0);
        let failure = proxy
            .execute(&tool, &json!({}), &AuthContext::default())
            .await;
        assert!(matches!(failure, Err(ReifyError::ExecutionError(_))));
        assert!(proxy.cache.get(&proxy.cache.key(true, &url)).is_none());
        task.abort();
    }

    #[tokio::test]
    async fn failed_background_refresh_preserves_stale_entry_and_releases_guard() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            axum::serve(
                listener,
                axum::Router::new().route(
                    "/",
                    axum::routing::get(|| async {
                        (http::StatusCode::SERVICE_UNAVAILABLE, "busy")
                    }),
                ),
            )
            .await
            .unwrap()
        });
        let proxy = UpstreamProxy::new().unwrap();
        let key = proxy.cache.key(true, &url);
        let entry = Arc::new(Entry::new(
            Bytes::from_static(b"old"),
            http::HeaderMap::new(),
            HttpCachePolicy {
                max_age: Duration::ZERO,
                stale_while_revalidate: Duration::from_secs(60),
                initial_age: Duration::ZERO,
            },
        ));
        proxy.cache.insert(key.clone(), Arc::clone(&entry));
        let guard = entry.begin_refresh().unwrap();
        let response = proxy
            .fetch(
                proxy.client.get(&url).build().unwrap(),
                Some(key.clone()),
                Some(Arc::clone(&entry)),
            )
            .await
            .unwrap();
        assert_eq!(response.status, 503);
        drop(guard);
        let retained = proxy.cache.get(&key).unwrap();
        assert_eq!(retained.bytes, "old");
        assert!(retained.begin_refresh().is_some());
        task.abort();
    }
}
