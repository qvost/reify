use axum::{Router, extract::State, http::StatusCode, routing::any};
use reify_core::{
    cache::http::CacheStatus,
    domain::{AuthContext, CompiledTool, Target, ToolKind, is_mutating_method},
    mcp::ContentBlock,
};
use reify_server::proxy::UpstreamProxy;
use serde_json::json;
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[derive(Clone)]
struct Fixture {
    calls: Arc<AtomicUsize>,
    times: Arc<Mutex<Vec<Instant>>>,
    statuses: Arc<Vec<StatusCode>>,
    retry_after: Option<&'static str>,
}
async fn fixture(
    statuses: &[StatusCode],
    retry_after: Option<&'static str>,
) -> (String, Fixture, tokio::task::JoinHandle<()>) {
    async fn handle(
        State(state): State<Fixture>,
    ) -> (StatusCode, axum::http::HeaderMap, &'static str) {
        let n = state.calls.fetch_add(1, Ordering::SeqCst);
        state.times.lock().unwrap().push(Instant::now());
        let mut headers = axum::http::HeaderMap::new();
        headers.insert("cache-control", "max-age=60".parse().unwrap());
        if let Some(value) = state.retry_after {
            headers.insert("retry-after", value.parse().unwrap());
        }
        (
            state.statuses[n.min(state.statuses.len() - 1)],
            headers,
            "<main><h1>Recovered</h1></main>",
        )
    }
    assert!(!statuses.is_empty());
    let state = Fixture {
        calls: Arc::new(AtomicUsize::new(0)),
        times: Arc::new(Mutex::new(Vec::new())),
        statuses: Arc::new(statuses.to_vec()),
        retry_after,
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let router = Router::new()
        .fallback(any(handle))
        .with_state(state.clone());
    let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (url, state, task)
}
fn tool(url: &str, method: &str) -> CompiledTool {
    let mut tool = reify_synth::SynthEngine::new()
        .synthesize(
            &Target::new(url, None).unwrap(),
            &[],
            &AuthContext::default(),
        )
        .unwrap()
        .tools
        .remove(0);
    tool.execution_mode = ToolKind::WireRpc;
    tool.execution.http_method = method.into();
    tool.is_mutation = is_mutating_method(method);
    tool
}
#[tokio::test]
async fn healthy_contention_completes_distinct_reads_at_one_eight_and_thirty_two_callers() {
    use futures_util::StreamExt;

    for concurrency in [1, 8, 32] {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&calls);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let origin = tokio::spawn(async move {
            axum::serve(
                listener,
                Router::new().fallback(any(move |uri: axum::http::Uri| {
                    seen.lock().unwrap().push(uri.path().to_owned());
                    async move {
                        (
                            [("cache-control", "no-store")],
                            axum::Json(json!({"id":uri.path(),"payload":"complete healthy admission fixture"})),
                        )
                    }
                })),
            )
            .await
            .unwrap();
        });
        // Each scope has its own resilience owner, as separate tenant proxies do.
        let proxies = [UpstreamProxy::new().unwrap(), UpstreamProxy::new().unwrap()];
        let read = tool(&url, "GET");
        let offered = futures_util::stream::iter(0..64).map(|id| {
            let proxy = proxies[id % 2].clone();
            let mut read = read.clone();
            read.execution.upstream_url_template = format!("{url}scope-{}/read-{id}", id % 2);
            async move {
                (
                    id,
                    proxy
                        .execute(&read, &json!({}), &AuthContext::default())
                        .await,
                )
            }
        });
        let results = tokio::time::timeout(
            Duration::from_secs(10),
            offered.buffer_unordered(concurrency).collect::<Vec<_>>(),
        )
        .await;
        origin.abort();
        assert!(origin.await.unwrap_err().is_cancelled());
        let results = results.unwrap();
        assert_eq!(results.len(), 64);
        for (id, response) in results {
            let response =
                response.unwrap_or_else(|error| panic!("c{concurrency} read{id}: {error}"));
            assert_eq!(response.status, 200);
            assert!(!response.result.is_error);
            assert_eq!(response.cache_status, CacheStatus::Miss);
            let expected = json!({"id":format!("/scope-{}/read-{id}", id % 2),"payload":"complete healthy admission fixture"});
            let actual = match &response.result.content[0] {
                ContentBlock::Json { json } => json.clone(),
                ContentBlock::Text { text } => serde_json::from_str(text).unwrap(),
                ContentBlock::Resource { .. } => panic!("unexpected resource content"),
            };
            assert_eq!(actual, expected);
        }
        let mut observed = calls.lock().unwrap().clone();
        let mut expected: Vec<_> = (0..64)
            .map(|id| format!("/scope-{}/read-{id}", id % 2))
            .collect();
        observed.sort();
        expected.sort();
        assert_eq!(
            observed, expected,
            "c{concurrency} complete origin multiset"
        );
        println!(
            "healthy_contention concurrency={concurrency} offered=64 useful=64 origin_calls=64 errors=0 scopes=2"
        );
    }
}

#[tokio::test]
async fn admission_turn_is_released_before_upstream_headers_and_body_complete() {
    use futures_util::StreamExt;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let arrivals = Arc::new(tokio::sync::Barrier::new(8));
    let origin = tokio::spawn(async move {
        axum::serve(
            listener,
            Router::new().fallback(any(move || {
                let arrivals = Arc::clone(&arrivals);
                async move {
                    arrivals.wait().await;
                    (
                        [("cache-control", "no-store")],
                        "all eight requests reached upstream",
                    )
                }
            })),
        )
        .await
        .unwrap();
    });
    let proxy = UpstreamProxy::new().unwrap();
    let read = tool(&url, "GET");
    let calls = futures_util::stream::iter(0..8).map(|_| {
        let proxy = proxy.clone();
        let read = read.clone();
        async move {
            proxy
                .execute(&read, &json!({}), &AuthContext::default())
                .await
        }
    });
    let results = tokio::time::timeout(
        Duration::from_secs(2),
        calls.buffer_unordered(8).collect::<Vec<_>>(),
    )
    .await;
    origin.abort();
    assert!(origin.await.unwrap_err().is_cancelled());
    let results =
        results.expect("all eight burst requests must run before any upstream response head");
    assert_eq!(results.len(), 8);
    for response in results {
        let response = response.unwrap();
        assert_eq!(response.status, 200);
        assert!(!response.result.is_error);
    }
}

#[tokio::test]
async fn oversized_credentials_fail_before_upstream_dispatch_and_do_not_poison_reuse() {
    let (url, state, task) = fixture(&[StatusCode::OK], None).await;
    let proxy = UpstreamProxy::new().unwrap();
    let read = tool(&url, "GET");
    for auth in [
        AuthContext {
            custom_headers: (0..40_000)
                .map(|n| (format!("x-{n}"), "v".into()))
                .collect(),
            ..Default::default()
        },
        AuthContext {
            authorization_header: Some("secret-value".repeat(6000)),
            ..Default::default()
        },
    ] {
        assert!(matches!(
            proxy.execute(&read, &json!({}), &auth).await,
            Err(reify_core::ReifyError::CapacityExceeded(_))
        ));
        assert_eq!(state.calls.load(Ordering::SeqCst), 0);
    }
    let response = proxy
        .execute(&read, &json!({}), &AuthContext::default())
        .await
        .unwrap();
    assert_eq!(response.status, 200);
    assert!(!response.result.is_error);
    assert_eq!(state.calls.load(Ordering::SeqCst), 1);
    task.abort();
}
#[tokio::test]
async fn transient_safe_requests_retry_with_exponential_jitter_and_recover() {
    let (url, state, task) = fixture(
        &[
            StatusCode::TOO_MANY_REQUESTS,
            StatusCode::SERVICE_UNAVAILABLE,
            StatusCode::OK,
        ],
        None,
    )
    .await;
    let proxy = UpstreamProxy::new().unwrap();
    let response = proxy
        .execute(&tool(&url, "GET"), &json!({}), &AuthContext::default())
        .await
        .unwrap();
    assert_eq!(response.status, 200);
    assert!(!response.result.is_error);
    assert_eq!(state.calls.load(Ordering::SeqCst), 3);
    let times = state.times.lock().unwrap();
    assert!(times[1].duration_since(times[0]) >= Duration::from_millis(50));
    assert!(times[2].duration_since(times[1]) >= Duration::from_millis(100));
    task.abort();
}
#[tokio::test]
async fn mutation_methods_and_bodyful_gets_are_never_replayed() {
    for method in ["POST", "PUT", "PATCH", "DELETE", "GET"] {
        for status in [
            StatusCode::TOO_MANY_REQUESTS,
            StatusCode::SERVICE_UNAVAILABLE,
        ] {
            let (url, state, task) = fixture(&[status, StatusCode::OK], None).await;
            let proxy = UpstreamProxy::new().unwrap();
            let mut tool = tool(&url, method);
            tool.execution.body_template = Some(json!({"operation":"explicit"}));
            let response = proxy
                .execute(&tool, &json!({}), &AuthContext::default())
                .await
                .unwrap();
            assert_eq!(response.status, status.as_u16(), "{method}");
            assert!(response.result.is_error);
            assert_eq!(state.calls.load(Ordering::SeqCst), 1, "{method}");
            task.abort();
        }
    }
}
#[tokio::test]
async fn retry_after_is_honored_and_long_deferrals_return_without_waiting() {
    let (url, state, task) =
        fixture(&[StatusCode::TOO_MANY_REQUESTS, StatusCode::OK], Some("1")).await;
    let proxy = UpstreamProxy::new().unwrap();
    assert_eq!(
        proxy
            .execute(&tool(&url, "GET"), &json!({}), &AuthContext::default())
            .await
            .unwrap()
            .status,
        200
    );
    {
        let times = state.times.lock().unwrap();
        assert!(times[1].duration_since(times[0]) >= Duration::from_secs(1));
    }
    task.abort();
    let (url, state, task) = fixture(&[StatusCode::SERVICE_UNAVAILABLE], Some("3600")).await;
    let proxy = UpstreamProxy::new().unwrap();
    let start = Instant::now();
    assert_eq!(
        proxy
            .execute(&tool(&url, "GET"), &json!({}), &AuthContext::default())
            .await
            .unwrap()
            .status,
        503
    );
    assert!(
        proxy
            .execute(&tool(&url, "GET"), &json!({}), &AuthContext::default())
            .await
            .is_err()
    );
    assert!(start.elapsed() < Duration::from_secs(5));
    assert_eq!(state.calls.load(Ordering::SeqCst), 1);
    task.abort();
}
#[tokio::test]
async fn failed_origins_open_the_circuit_but_cached_reads_and_other_origins_survive() {
    let (url, state, task) =
        fixture(&[StatusCode::OK, StatusCode::INTERNAL_SERVER_ERROR], None).await;
    let proxy = UpstreamProxy::new().unwrap();
    let read = tool(&url, "GET");
    assert_eq!(
        proxy
            .execute(&read, &json!({}), &AuthContext::default())
            .await
            .unwrap()
            .cache_status,
        CacheStatus::Miss
    );
    for _ in 0..5 {
        assert_eq!(
            proxy
                .execute(
                    &tool(&format!("{url}failing-read"), "GET"),
                    &json!({}),
                    &AuthContext::default()
                )
                .await
                .unwrap()
                .status,
            500
        );
    }
    assert!(
        proxy
            .clone()
            .execute(
                &tool(&format!("{url}other"), "GET"),
                &json!({}),
                &AuthContext::default()
            )
            .await
            .is_err()
    );
    assert_eq!(state.calls.load(Ordering::SeqCst), 6);
    assert_eq!(
        proxy
            .execute(&read, &json!({}), &AuthContext::default())
            .await
            .unwrap()
            .cache_status,
        CacheStatus::Hit
    );
    let (other, _, other_task) = fixture(&[StatusCode::OK], None).await;
    assert_eq!(
        proxy
            .execute(&tool(&other, "GET"), &json!({}), &AuthContext::default())
            .await
            .unwrap()
            .status,
        200
    );
    task.abort();
    other_task.abort();
}
#[tokio::test]
async fn truncated_bodies_count_as_failures_and_never_enter_the_cache() {
    let calls = Arc::new(AtomicUsize::new(0));
    let copy = Arc::clone(&calls);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            copy.fetch_add(1, Ordering::SeqCst);
            let mut request = Vec::new();
            let mut buffer = [0u8; 1024];
            while !request.windows(4).any(|part| part == b"\r\n\r\n") {
                let count = stream.read(&mut buffer).await.unwrap();
                assert!(count > 0 && request.len() < 8192);
                request.extend_from_slice(&buffer[..count]);
            }
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\nCache-Control: max-age=60\r\nConnection: close\r\n\r\nbad").await.unwrap();
            stream.shutdown().await.unwrap();
        }
    });
    let proxy = UpstreamProxy::new().unwrap();
    let read = tool(&url, "GET");
    for _ in 0..5 {
        let response = proxy
            .execute(&read, &json!({}), &AuthContext::default())
            .await
            .unwrap();
        assert_eq!(response.status, 200);
        assert!(response.result.is_error);
        assert_eq!(response.cache_status, CacheStatus::Miss);
    }
    assert!(
        proxy
            .execute(&read, &json!({}), &AuthContext::default())
            .await
            .is_err()
    );
    assert_eq!(calls.load(Ordering::SeqCst), 5);
    task.abort();
}
#[tokio::test]
async fn credential_expiry_bounds_retry_and_queue_deadlines() {
    let (url, state, task) = fixture(
        &[StatusCode::SERVICE_UNAVAILABLE, StatusCode::OK],
        Some("1"),
    )
    .await;
    let proxy = UpstreamProxy::new().unwrap();
    let auth = AuthContext {
        authorization_header: Some("Bearer temporary".into()),
        expires_at: Some(chrono::Utc::now() + chrono::Duration::milliseconds(500)),
        ..Default::default()
    };
    let result = proxy
        .execute(&tool(&url, "GET"), &json!({}), &auth)
        .await
        .unwrap();
    assert_eq!(result.status, 503);
    assert_eq!(state.calls.load(Ordering::SeqCst), 1);
    task.abort();
}

#[tokio::test]
#[ignore = "release-only real HTTP rate enforcement benchmark"]
async fn benchmark_rate_enforcement() {
    let (url, state, task) = fixture(&[StatusCode::OK], None).await;
    let proxy = UpstreamProxy::new().unwrap();
    let read = tool(&url, "GET");
    let mut auth = AuthContext::default();
    auth.custom_headers
        .insert("x-benchmark".into(), "uncached".into());
    let iterations = 100u32;
    let mut timings = Vec::with_capacity(iterations as usize);
    let start = Instant::now();
    for _ in 0..iterations {
        let started = Instant::now();
        let response = proxy.execute(&read, &json!({}), &auth).await.unwrap();
        assert_eq!(response.status, 200);
        assert!(!response.result.is_error);
        assert_eq!(response.cache_status, CacheStatus::Miss);
        std::hint::black_box(response);
        timings.push(started.elapsed().as_micros());
    }
    let elapsed = start.elapsed();
    assert_eq!(state.calls.load(Ordering::SeqCst), iterations as usize);
    assert!(elapsed >= Duration::from_millis(8900));
    timings.sort_unstable();
    println!(
        "rate_enforcement requests={iterations} upstream_calls={iterations} errors=0 elapsed_ms={} p50_us={} p95_us={} configured_rate_per_s=10 burst=10 scope=one_shot_proxy_validation_real_loopback_http_body excludes=mcp_envelope_browser",
        elapsed.as_millis(),
        timings[50],
        timings[95]
    );
    task.abort();
}

#[tokio::test]
async fn failed_and_unreachable_mutations_cannot_preserve_cached_reads() {
    let (url, state, task) = fixture(
        &[
            StatusCode::OK,
            StatusCode::INTERNAL_SERVER_ERROR,
            StatusCode::OK,
        ],
        None,
    )
    .await;
    let proxy = UpstreamProxy::new().unwrap();
    let read = tool(&url, "GET");
    let write = tool(&url, "POST");
    assert_eq!(
        proxy
            .execute(&read, &json!({}), &AuthContext::default())
            .await
            .unwrap()
            .cache_status,
        CacheStatus::Miss
    );
    assert_eq!(
        proxy
            .execute(&write, &json!({}), &AuthContext::default())
            .await
            .unwrap()
            .status,
        500
    );
    assert_eq!(
        proxy
            .execute(&read, &json!({}), &AuthContext::default())
            .await
            .unwrap()
            .cache_status,
        CacheStatus::Miss
    );
    assert_eq!(state.calls.load(Ordering::SeqCst), 3);
    task.abort();
    let _ = task.await;
    assert!(
        proxy
            .execute(&write, &json!({}), &AuthContext::default())
            .await
            .is_err()
    );
    assert!(
        proxy
            .execute(&read, &json!({}), &AuthContext::default())
            .await
            .is_err()
    );
}
