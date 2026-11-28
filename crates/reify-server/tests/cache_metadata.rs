//! Public regressions for response metadata accumulated by cache revalidation.
use axum::{
    Router,
    body::Body,
    extract::State,
    response::{IntoResponse, Response},
    routing::get,
};
use http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use reify_core::{
    ReifyError,
    cache::CacheKey,
    cache::http::CacheStatus,
    domain::{AuthContext, CompiledTool, Target, ToolKind},
    mcp::PROTOCOL_VERSION,
};
use reify_server::{ReifyServer, proxy::UpstreamProxy, store::CachedApp};
use serde_json::{Value, json};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tower::ServiceExt;

#[derive(Clone, Copy, Debug)]
enum Mode {
    FieldGrowth,
    StaleGrowth,
    ByteGrowth,
    OversizedInitial,
    Replace,
}

#[derive(Clone)]
struct StateData {
    mode: Mode,
    calls: Arc<AtomicUsize>,
    conditional: Arc<AtomicUsize>,
}

struct Fixture {
    url: String,
    state: StateData,
    job: tokio::task::JoinHandle<()>,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.job.abort();
    }
}
impl Fixture {
    async fn new(mode: Mode) -> Self {
        let state = StateData {
            mode,
            calls: Arc::new(AtomicUsize::new(0)),
            conditional: Arc::new(AtomicUsize::new(0)),
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let router = Router::new()
            .route("/", get(upstream))
            .with_state(state.clone());
        let job = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self { url, state, job }
    }

    fn tool(&self) -> CompiledTool {
        let mut tool = reify_synth::SynthEngine::new()
            .synthesize(
                &Target::new(&self.url, None).unwrap(),
                &[],
                &AuthContext::default(),
            )
            .unwrap()
            .tools
            .remove(0);
        tool.execution_mode = ToolKind::WireRpc;
        tool
    }

    fn check_calls(&self, calls: usize, conditional: usize) {
        assert_eq!(self.state.calls.load(Ordering::SeqCst), calls);
        assert_eq!(self.state.conditional.load(Ordering::SeqCst), conditional);
    }
}

async fn upstream(State(state): State<StateData>, headers: HeaderMap) -> Response {
    let n = state.calls.fetch_add(1, Ordering::SeqCst);
    let conditional = headers.get("if-none-match").is_some_and(|v| v == "\"v1\"");
    if conditional {
        state.conditional.fetch_add(1, Ordering::SeqCst);
    }
    let revalidate = !matches!(state.mode, Mode::OversizedInitial) && conditional;
    let mut response = if revalidate {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        axum::Json(json!({"version": n})).into_response()
    };
    let headers = response.headers_mut();
    headers.insert("etag", HeaderValue::from_static("\"v1\""));
    headers.insert(
        "cache-control",
        HeaderValue::from_static(if n == 0 && matches!(state.mode, Mode::StaleGrowth) {
            "max-age=0, stale-while-revalidate=60"
        } else if n == 0 && !matches!(state.mode, Mode::OversizedInitial) {
            "max-age=0"
        } else {
            "max-age=60"
        }),
    );
    if n < 2 {
        match state.mode {
            Mode::FieldGrowth | Mode::StaleGrowth | Mode::Replace => {
                let generation = if matches!(state.mode, Mode::Replace) {
                    0
                } else {
                    n
                };
                for i in 0..80 {
                    headers.append(
                        HeaderName::from_bytes(format!("x-secret-{generation}-{i}").as_bytes())
                            .unwrap(),
                        HeaderValue::from_static("private-upstream-value"),
                    );
                }
            }
            Mode::ByteGrowth | Mode::OversizedInitial => {
                let bytes = if matches!(state.mode, Mode::OversizedInitial) {
                    70_000
                } else if n == 0 {
                    30_000
                } else {
                    40_000
                };
                headers.insert(
                    HeaderName::from_bytes(format!("x-secret-{n}").as_bytes()).unwrap(),
                    HeaderValue::from_str(
                        &"private-upstream-value".repeat(bytes / 22 + 1)[..bytes],
                    )
                    .unwrap(),
                );
            }
        }
    }
    response
}

#[tokio::test]
async fn revalidation_growth_is_rejected_and_next_request_recovers_without_a_validator() {
    for mode in [Mode::FieldGrowth, Mode::ByteGrowth] {
        let fixture = Fixture::new(mode).await;
        let tool = fixture.tool();
        let proxy = UpstreamProxy::new().unwrap();
        let auth = AuthContext::default();
        let first = proxy.execute(&tool, &json!({}), &auth).await.unwrap();
        assert_eq!(first.cache_status, CacheStatus::Miss);
        let result = proxy.execute(&tool, &json!({}), &auth).await;
        let error = match result {
            Err(error @ ReifyError::ExecutionError(_)) => error.to_string(),
            _ => panic!("excessive merged cache metadata must be an upstream failure: {mode:?}"),
        };
        assert!(error.contains("cache metadata"), "{error}");
        assert!(!error.contains("private-upstream-value"), "{error}");
        assert!(!error.contains("x-secret"), "{error}");
        fixture.check_calls(2, 1);

        let recovered = proxy.execute(&tool, &json!({}), &auth).await.unwrap();
        assert_eq!(recovered.cache_status, CacheStatus::Miss);
        assert!(!recovered.result.is_error);
        let hit = proxy.execute(&tool, &json!({}), &auth).await.unwrap();
        assert_eq!(hit.cache_status, CacheStatus::Hit);
        assert_eq!(hit.result.content, recovered.result.content);
        fixture.check_calls(3, 1);
    }
}

#[tokio::test]
async fn oversized_initial_metadata_bypasses_cache_and_freshness_hints() {
    let fixture = Fixture::new(Mode::OversizedInitial).await;
    let tool = fixture.tool();
    let proxy = UpstreamProxy::new().unwrap();
    for _ in 0..2 {
        let result = proxy
            .execute(&tool, &json!({}), &AuthContext::default())
            .await
            .unwrap();
        assert_eq!(result.cache_status, CacheStatus::Miss);
        assert!(!result.result.is_error);
        assert!(result.result.cache_hint.is_none());
    }
    let recovered = proxy
        .execute(&tool, &json!({}), &AuthContext::default())
        .await
        .unwrap();
    assert_eq!(recovered.cache_status, CacheStatus::Miss);
    let hit = proxy
        .execute(&tool, &json!({}), &AuthContext::default())
        .await
        .unwrap();
    assert_eq!(hit.cache_status, CacheStatus::Hit);
    assert_eq!(hit.result.content, recovered.result.content);
    fixture.check_calls(3, 0);
}

#[tokio::test]
async fn replacing_headers_does_not_double_charge_the_metadata_budget() {
    let fixture = Fixture::new(Mode::Replace).await;
    let tool = fixture.tool();
    let proxy = UpstreamProxy::new().unwrap();
    let first = proxy
        .execute(&tool, &json!({}), &AuthContext::default())
        .await
        .unwrap();
    let second = proxy
        .execute(&tool, &json!({}), &AuthContext::default())
        .await
        .unwrap();
    assert_eq!(second.cache_status, CacheStatus::Hit);
    assert_eq!(second.result.content, first.result.content);
    let hit = proxy
        .execute(&tool, &json!({}), &AuthContext::default())
        .await
        .unwrap();
    assert_eq!(hit.cache_status, CacheStatus::Hit);
    fixture.check_calls(2, 1);
}

#[tokio::test]
async fn stale_metadata_growth_evicts_after_one_background_refresh_and_recovers() {
    let fixture = Fixture::new(Mode::StaleGrowth).await;
    let tool = fixture.tool();
    let proxy = UpstreamProxy::new().unwrap();
    let auth = AuthContext::default();
    let first = proxy.execute(&tool, &json!({}), &auth).await.unwrap();
    assert_eq!(first.cache_status, CacheStatus::Miss);
    let stale = proxy.execute(&tool, &json!({}), &auth).await.unwrap();
    assert_eq!(stale.cache_status, CacheStatus::Stale);
    assert_eq!(stale.result.content, first.result.content);
    let recovered = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let result = proxy.execute(&tool, &json!({}), &auth).await.unwrap();
            if result.cache_status == CacheStatus::Miss {
                break result;
            }
            assert_eq!(result.cache_status, CacheStatus::Stale);
            assert_eq!(result.result.content, first.result.content);
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(!recovered.result.is_error);
    let hit = proxy.execute(&tool, &json!({}), &auth).await.unwrap();
    assert_eq!(hit.cache_status, CacheStatus::Hit);
    assert_eq!(hit.result.content, recovered.result.content);
    fixture.check_calls(3, 1);
}

async fn mounted(fixture: &Fixture) -> (ReifyServer, String) {
    let server = ReifyServer::new(
        Arc::new(reify_probe::ProbeEngine::new()),
        Arc::new(reify_synth::SynthEngine::new()),
    );
    let target = Target::new(&fixture.url, None).unwrap();
    server
        .store()
        .insert(
            CacheKey::from_target(&target),
            CachedApp {
                target: target.clone(),
                tools: vec![fixture.tool()],
                auth: AuthContext::default(),
                created_at: Instant::now(),
                ttl: Duration::from_secs(60),
                rendered_document: None,
            },
        )
        .await
        .unwrap();
    let token = server.mount(target).await.unwrap().token;
    (server, token)
}

async fn call(server: &ReifyServer, token: &str, accept: &str) -> (Option<String>, Value) {
    let request = http::Request::post("/mcp")
        .header("content-type", "application/json")
        .header("accept", accept)
        .header("mcp-protocol-version", PROTOCOL_VERSION)
        .header("mcp-method", "tools/call")
        .header("mcp-name", "read_document")
        .body(Body::from(
            json!({"jsonrpc":"2.0", "id":1, "method":"tools/call", "params": {
                "name":"read_document", "arguments":{}, "_meta":{
                    "reify/mount":token, "io.modelcontextprotocol/protocolVersion":PROTOCOL_VERSION,
                    "io.modelcontextprotocol/clientCapabilities":{}
                }
            }})
            .to_string(),
        ))
        .unwrap();
    let response = server.router().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let cache = response
        .headers()
        .get("x-reify-cache")
        .map(|v| v.to_str().unwrap().to_owned());
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let result = if accept == "text/event-stream" {
        String::from_utf8(bytes.to_vec())
            .unwrap()
            .lines()
            .filter_map(|line| line.strip_prefix("data: "))
            .map(|data| serde_json::from_str::<Value>(data).unwrap())
            .find(|message| message.get("id") == Some(&json!(1)))
            .unwrap()
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    (cache, result)
}

#[tokio::test]
async fn mcp_json_and_sse_revalidation_growth_fails_cleanly_and_recovers() {
    for accept in ["application/json", "text/event-stream"] {
        let fixture = Fixture::new(Mode::FieldGrowth).await;
        let (server, token) = mounted(&fixture).await;
        let (cache, first) = call(&server, &token, accept).await;
        assert_eq!(cache.as_deref(), Some("MISS"));
        assert_eq!(first["result"]["isError"], false);
        let (_, failure) = call(&server, &token, accept).await;
        assert_eq!(failure["result"]["isError"], true, "{failure}");
        assert!(!failure.to_string().contains("private-upstream-value"));
        let (cache, recovered) = call(&server, &token, accept).await;
        assert_eq!(cache.as_deref(), Some("MISS"));
        assert_eq!(recovered["result"]["isError"], false);
        let (cache, hit) = call(&server, &token, accept).await;
        assert_eq!(cache.as_deref(), Some("HIT"));
        assert_eq!(hit["result"]["content"], recovered["result"]["content"]);
        fixture.check_calls(3, 1);
    }
}

#[tokio::test]
async fn mcp_streaming_oversized_initial_metadata_does_not_fill_cache() {
    let fixture = Fixture::new(Mode::OversizedInitial).await;
    let (server, token) = mounted(&fixture).await;
    for _ in 0..2 {
        let (cache, result) = call(&server, &token, "text/event-stream").await;
        assert_eq!(cache.as_deref(), Some("MISS"));
        assert_eq!(result["result"]["isError"], false);
        assert_eq!(result["result"]["_meta"]["reify/cacheHint"]["ttlMs"], 0);
    }
    let (cache, recovered) = call(&server, &token, "text/event-stream").await;
    assert_eq!(cache.as_deref(), Some("MISS"));
    let (cache, hit) = call(&server, &token, "application/json").await;
    assert_eq!(cache.as_deref(), Some("HIT"));
    assert_eq!(hit["result"]["content"], recovered["result"]["content"]);
    fixture.check_calls(3, 0);
}
