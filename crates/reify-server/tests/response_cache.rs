use axum::{
    Router,
    body::Body,
    extract::{Path, State},
    response::{IntoResponse, Response},
    routing::any,
};
use bytes::Bytes;
use http::{HeaderMap, StatusCode};
use reify_core::{
    cache::http::CacheStatus,
    domain::{AuthContext, Target},
};
use reify_server::ReifyTelemetry;
use reify_server::proxy::UpstreamProxy;
use serde_json::json;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tokio::sync::{Notify, Semaphore};

#[derive(Clone)]
struct Fixture {
    calls: Arc<AtomicUsize>,
    conditional: Arc<AtomicUsize>,
    entered: Arc<Notify>,
    release: Arc<Semaphore>,
}
async fn upstream(
    State(state): State<Fixture>,
    Path(mode): Path<String>,
    headers: HeaderMap,
) -> Response {
    let n = state.calls.fetch_add(1, Ordering::SeqCst);
    let conditional = headers.get("if-none-match").is_some_and(|h| h == "\"v1\"");
    if conditional {
        state.conditional.fetch_add(1, Ordering::SeqCst);
    }
    let policy = match mode.as_str() {
        "stale" | "error" => "max-age=0, stale-while-revalidate=60",
        "validate" | "mismatch" | "restrict" => "max-age=0",
        "no-store" => "no-store, max-age=60",
        "private" => "private, max-age=60",
        "no-cache" => "no-cache, max-age=60, stale-while-revalidate=60",
        "malformed" => "max-age=oops",
        "age" => "max-age=1",
        _ => "max-age=60",
    };
    if (mode == "stale" || mode == "error") && n > 0 {
        state.entered.notify_one();
        state.release.acquire().await.unwrap().forget();
    }
    let mut response = if conditional && mode == "mismatch" {
        (
            StatusCode::NOT_MODIFIED,
            [("etag", "\"wrong\"")],
            Body::empty(),
        )
            .into_response()
    } else if conditional && mode == "validate" {
        (
            StatusCode::NOT_MODIFIED,
            [("cache-control", "max-age=60"), ("etag", "\"v1\"")],
            Body::empty(),
        )
            .into_response()
    } else if n > 0 && mode == "error" {
        (StatusCode::SERVICE_UNAVAILABLE, "unavailable").into_response()
    } else {
        (
            [("cache-control", policy), ("etag", "\"v1\"")],
            format!("<main><h1>version {n}</h1><a href='/other'>Other</a></main>"),
        )
            .into_response()
    };
    if mode == "restrict" && conditional {
        response
            .headers_mut()
            .insert("cache-control", "no-store".parse().unwrap());
    }
    for (mode_name, name, value) in [
        ("vary", "vary", "accept-language"),
        ("cookie", "set-cookie", "session=x"),
        ("age", "age", "10"),
    ] {
        if mode == mode_name {
            response.headers_mut().insert(
                http::header::HeaderName::from_static(name),
                value.parse().unwrap(),
            );
        }
    }
    response
}
async fn fixture(mode: &str) -> (String, Fixture, tokio::task::JoinHandle<()>) {
    let state = Fixture {
        calls: Arc::new(AtomicUsize::new(0)),
        conditional: Arc::new(AtomicUsize::new(0)),
        entered: Arc::new(Notify::new()),
        release: Arc::new(Semaphore::new(0)),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/{mode}", listener.local_addr().unwrap());
    let router = Router::new()
        .route("/{mode}", any(upstream))
        .with_state(state.clone());
    let job = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (url, state, job)
}
async fn telemetry_fixture() -> (ReifyTelemetry, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let exporter = tokio::spawn(async move {
        let router = Router::new().route(
            "/v1/{signal}",
            axum::routing::post(|| async { StatusCode::OK }),
        );
        let _ = axum::serve(listener, router).await;
    });
    (ReifyTelemetry::new(&endpoint).unwrap(), exporter)
}
fn tools(url: &str) -> Vec<reify_core::domain::CompiledTool> {
    reify_synth::SynthEngine::new()
        .synthesize(
            &Target::new(url, None).unwrap(),
            &[],
            &AuthContext::default(),
        )
        .unwrap()
        .tools
}

#[tokio::test]
async fn fresh_documents_share_raw_bytes_across_extractors_but_not_queries_or_auth() {
    let (url, state, job) = fixture("fresh").await;
    let tools = tools(&url);
    let proxy = UpstreamProxy::new().unwrap();
    let auth = AuthContext::default();
    assert_eq!(
        proxy
            .execute(&tools[0], &json!({}), &auth)
            .await
            .unwrap()
            .cache_status,
        CacheStatus::Miss
    );
    let hit = proxy
        .execute(&tools[0], &json!({"section":"version 0"}), &auth)
        .await
        .unwrap();
    assert_eq!(hit.cache_status, CacheStatus::Hit);
    assert!(hit.result.cache_hint.unwrap().ttl_ms > 0);
    assert_eq!(
        proxy
            .execute(&tools[1], &json!({}), &auth)
            .await
            .unwrap()
            .cache_status,
        CacheStatus::Hit
    );
    assert_eq!(state.calls.load(Ordering::SeqCst), 1);
    let private = AuthContext {
        authorization_header: Some("Bearer secret".into()),
        ..Default::default()
    };
    assert_eq!(
        proxy
            .execute(&tools[0], &json!({}), &private)
            .await
            .unwrap()
            .cache_status,
        CacheStatus::Miss
    );
    let query_tools = self::tools(&format!("{url}?variant=2"));
    assert_eq!(
        proxy
            .execute(&query_tools[0], &json!({}), &auth)
            .await
            .unwrap()
            .cache_status,
        CacheStatus::Miss
    );
    assert_eq!(state.calls.load(Ordering::SeqCst), 3);
    job.abort();
}
#[tokio::test]
async fn noncacheable_policies_and_variants_never_hit() {
    for mode in [
        "no-store",
        "private",
        "cookie",
        "vary",
        "malformed",
        "age",
        "no-cache",
    ] {
        let (url, state, job) = fixture(mode).await;
        let proxy = UpstreamProxy::new().unwrap();
        let tools = tools(&url);
        for _ in 0..2 {
            assert_eq!(
                proxy
                    .execute(&tools[0], &json!({}), &AuthContext::default())
                    .await
                    .unwrap()
                    .cache_status,
                CacheStatus::Miss,
                "{mode}"
            );
        }
        assert_eq!(state.calls.load(Ordering::SeqCst), 2, "{mode}");
        job.abort();
    }
}
#[tokio::test]
async fn etag_304_reuses_content_and_updates_freshness() {
    let (url, state, job) = fixture("validate").await;
    let proxy = UpstreamProxy::new().unwrap();
    let tools = tools(&url);
    let first = proxy
        .execute(&tools[0], &json!({}), &AuthContext::default())
        .await
        .unwrap();
    let second = proxy
        .execute(&tools[0], &json!({}), &AuthContext::default())
        .await
        .unwrap();
    assert_eq!(first.result.content, second.result.content);
    assert_eq!(second.cache_status, CacheStatus::Hit);
    assert_eq!(second.status, 200);
    assert!(!second.result.is_error);
    assert_eq!(
        proxy
            .execute(&tools[0], &json!({}), &AuthContext::default())
            .await
            .unwrap()
            .cache_status,
        CacheStatus::Hit
    );
    assert_eq!(state.calls.load(Ordering::SeqCst), 2);
    assert_eq!(state.conditional.load(Ordering::SeqCst), 1);
    job.abort();
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stale_reads_return_immediately_and_refresh_once() {
    let (url, state, job) = fixture("stale").await;
    let (telemetry, exporter) = telemetry_fixture().await;
    let proxy = UpstreamProxy::new_with_telemetry(Some(telemetry.clone())).unwrap();
    let tool = &tools(&url)[0];
    let auth = AuthContext::default();
    let first = proxy.execute(tool, &json!({}), &auth).await.unwrap();
    for _ in 0..16 {
        let stale = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            proxy.execute(tool, &json!({}), &auth),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(stale.cache_status, CacheStatus::Stale);
        assert!(stale.result.cache_hint.unwrap().revalidate_in_background);
        assert_eq!(stale.result.content, first.result.content);
    }
    tokio::time::timeout(std::time::Duration::from_secs(2), state.entered.notified())
        .await
        .unwrap();
    assert_eq!(state.calls.load(Ordering::SeqCst), 2);
    state.release.add_permits(1);
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            let metrics = telemetry.prometheus_text().unwrap();
            if metrics.lines().any(|line| {
                line.starts_with("reify_response_revalidation_total{")
                    && line.contains("outcome=\"success\"")
                    && line.ends_with(" 1")
            }) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    let metrics = telemetry.prometheus_text().unwrap();
    for (outcome, count) in [("miss", "1"), ("stale", "16")] {
        assert!(
            metrics.lines().any(|line| {
                line.starts_with("reify_response_cache_total{")
                    && line.contains(&format!("outcome=\"{outcome}\""))
                    && line.ends_with(&format!(" {count}"))
            }),
            "missing {outcome} cache count: {metrics}"
        );
    }
    telemetry.shutdown().unwrap();
    exporter.abort();
    job.abort();
}
#[tokio::test]
async fn mismatched_304_is_rejected_and_not_reused() {
    let (url, state, job) = fixture("mismatch").await;
    let proxy = UpstreamProxy::new().unwrap();
    let tool = &tools(&url)[0];
    proxy
        .execute(tool, &json!({}), &AuthContext::default())
        .await
        .unwrap();
    assert!(
        proxy
            .execute(tool, &json!({}), &AuthContext::default())
            .await
            .is_err()
    );
    assert_eq!(
        proxy
            .execute(tool, &json!({}), &AuthContext::default())
            .await
            .unwrap()
            .cache_status,
        CacheStatus::Miss
    );
    assert_eq!(state.calls.load(Ordering::SeqCst), 3);
    job.abort();
}
#[tokio::test]
async fn wire_gets_cache_and_mutations_invalidate_document_entries() {
    let (url, state, job) = fixture("fresh").await;
    let proxy = UpstreamProxy::new().unwrap();
    let mut tool = tools(&url).remove(0);
    tool.execution_mode = reify_core::domain::ToolKind::WireRpc;
    proxy
        .execute(&tool, &json!({}), &AuthContext::default())
        .await
        .unwrap();
    assert_eq!(
        proxy
            .execute(&tool, &json!({}), &AuthContext::default())
            .await
            .unwrap()
            .cache_status,
        CacheStatus::Hit
    );
    tool.execution.http_method = "POST".into();
    tool.is_mutation = true;
    assert_eq!(
        proxy
            .execute(&tool, &json!({}), &AuthContext::default())
            .await
            .unwrap()
            .cache_status,
        CacheStatus::Miss
    );
    tool.execution.http_method = "GET".into();
    tool.is_mutation = false;
    assert_eq!(
        proxy
            .execute(&tool, &json!({}), &AuthContext::default())
            .await
            .unwrap()
            .cache_status,
        CacheStatus::Miss
    );
    assert_eq!(state.calls.load(Ordering::SeqCst), 3);
    job.abort();
}
#[tokio::test]
async fn mcp_json_and_sse_publish_execution_cache_status() {
    use axum::body::to_bytes;
    use reify_core::{cache::CacheKey, mcp::PROTOCOL_VERSION};
    use reify_server::{ReifyServer, store::CachedApp};
    use std::time::{Duration, Instant};
    use tower::ServiceExt;
    let (url, _, job) = fixture("fresh").await;
    let server = ReifyServer::new(
        Arc::new(reify_probe::ProbeEngine::new()),
        Arc::new(reify_synth::SynthEngine::new()),
    );
    let target = Target::new(&url, None).unwrap();
    server
        .store()
        .insert(
            CacheKey::from_target(&target),
            CachedApp {
                target: target.clone(),
                tools: tools(&url),
                auth: AuthContext::default(),
                created_at: Instant::now(),
                ttl: Duration::from_secs(60),
                rendered_document: None,
            },
        )
        .await
        .unwrap();
    let mounted = server.mount(target).await.unwrap();
    for (accept, expected) in [("application/json", "MISS"), ("text/event-stream", "HIT")] {
        let request = http::Request::post("/mcp").header("content-type", "application/json").header("accept", accept).header("mcp-protocol-version", PROTOCOL_VERSION).header("mcp-method", "tools/call").header("mcp-name", "read_document").body(Body::from(json!({"jsonrpc":"2.0", "id":1, "method":"tools/call", "params":{"name":"read_document", "arguments":{}, "_meta":{"reify/mount":mounted.token,"io.modelcontextprotocol/protocolVersion":PROTOCOL_VERSION,"io.modelcontextprotocol/clientCapabilities":{}}}}).to_string())).unwrap();
        let response = server.router().oneshot(request).await.unwrap();
        assert_eq!(response.headers()["x-reify-cache"], expected);
        let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        let text = String::from_utf8(bytes.to_vec()).unwrap();
        assert!(
            text.contains(&format!("\"reify/cache\":\"{expected}\"")),
            "{text}"
        );
    }
    job.abort();
}

#[tokio::test]
async fn oversized_responses_are_never_cached() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/large", listener.local_addr().unwrap());
    let job = tokio::spawn(async move {
        axum::serve(
            listener,
            Router::new().route(
                "/large",
                any(|| async {
                    (
                        [("cache-control", "max-age=60")],
                        Bytes::from(vec![b'x'; 4 * 1024 * 1024 + 1]),
                    )
                }),
            ),
        )
        .await
        .unwrap()
    });
    let tool = &tools(&url)[0];
    let proxy = UpstreamProxy::new().unwrap();
    let response = proxy
        .execute(tool, &json!({}), &AuthContext::default())
        .await
        .unwrap();
    assert!(response.result.is_error);
    assert_eq!(response.cache_status, CacheStatus::Miss);
    job.abort();
}
