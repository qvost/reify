//! Candidate checks only. The immutable MCP baseline fixture is separate.
use super::*;
use axum::{extract::State, response::IntoResponse};
use futures_util::future::join_all;
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use tokio::sync::{Semaphore, oneshot};

#[derive(Clone, Copy)]
enum Reply {
    Validated,
    NoStore,
    Private,
    Vary,
    Cookie,
    Mismatch,
    Error,
    Changed,
    Body,
    Search,
}
struct Origin {
    gets: AtomicUsize,
    conditional: AtomicUsize,
    authenticated: AtomicUsize,
    hold: AtomicBool,
    arrived: Semaphore,
    release: Semaphore,
    reply: std::sync::Mutex<Reply>,
    bridge_auth: AtomicBool,
    bridge_expired: AtomicBool,
    lookups: AtomicUsize,
    tenants: std::sync::Mutex<Vec<String>>,
    body_started: Semaphore,
    body_release: Semaphore,
}
struct Fixture {
    base: String,
    origin: Arc<Origin>,
    stop: Option<oneshot::Sender<()>>,
    task: Option<tokio::task::JoinHandle<()>>,
}
impl Fixture {
    async fn new(reply: Reply) -> Self {
        let origin = Arc::new(Origin {
            gets: AtomicUsize::new(0),
            conditional: AtomicUsize::new(0),
            authenticated: AtomicUsize::new(0),
            hold: AtomicBool::new(true),
            arrived: Semaphore::new(0),
            release: Semaphore::new(0),
            reply: std::sync::Mutex::new(reply),
            bridge_auth: AtomicBool::new(false),
            lookups: AtomicUsize::new(0),
            bridge_expired: AtomicBool::new(false),
            tenants: std::sync::Mutex::new(Vec::new()),
            body_started: Semaphore::new(0),
            body_release: Semaphore::new(0),
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (stop, stopped) = oneshot::channel();
        let router = axum::Router::new()
            .route("/{key}", axum::routing::get(read))
            .route("/session/auth", axum::routing::get(bridge))
            .route(
                "/throttle",
                axum::routing::post(|| async {
                    (
                        http::StatusCode::SERVICE_UNAVAILABLE,
                        [("retry-after", "2")],
                        "busy",
                    )
                }),
            )
            .with_state(origin.clone());
        let task = tokio::spawn(async move {
            axum::serve(listener, router)
                .with_graceful_shutdown(async {
                    let _ = stopped.await;
                })
                .await
                .unwrap();
        });
        Self {
            base,
            origin,
            stop: Some(stop),
            task: Some(task),
        }
    }
    async fn arrived_while(&self, mut drive: impl FnMut(&mut std::task::Context<'_>)) {
        let mut arrival = Box::pin(self.origin.arrived.acquire());
        tokio::time::timeout(
            Duration::from_secs(2),
            futures_util::future::poll_fn(|cx| {
                drive(cx);
                arrival
                    .as_mut()
                    .poll(cx)
                    .map(|permit| permit.unwrap().forget())
            }),
        )
        .await
        .unwrap();
    }
    fn release(&self) {
        self.origin.hold.store(false, Ordering::SeqCst);
        self.origin.release.add_permits(16);
    }
    async fn close(mut self) {
        self.release();
        self.origin.body_release.add_permits(16);
        self.stop.take().unwrap().send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(2), self.task.as_mut().unwrap())
            .await
            .unwrap()
            .unwrap();
        self.task.take();
    }
}
async fn bridge(State(origin): State<Arc<Origin>>, headers: http::HeaderMap) -> axum::Json<Value> {
    assert_eq!(
        headers[http::header::AUTHORIZATION],
        "Bearer bridge-token-00000"
    );
    origin.lookups.fetch_add(1, Ordering::SeqCst);
    origin.tenants.lock().unwrap().push(
        headers[reify_core::tenant::TENANT_HEADER]
            .to_str()
            .unwrap()
            .to_owned(),
    );
    axum::Json(
        json!({"auth": if origin.bridge_auth.load(Ordering::SeqCst) {
        json!(AuthContext {
            authorization_header: Some("Bearer private".into()),
            expires_at: origin.bridge_expired.load(Ordering::SeqCst).then(|| Utc::now()-chrono::Duration::seconds(1)),
            ..Default::default()
        })
    } else { Value::Null }}),
    )
}
impl Drop for Fixture {
    fn drop(&mut self) {
        // An assertion unwind cannot retain the listener task. Successful checks
        // explicitly join through close; this fallback is not a cleanup receipt.
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}
async fn read(
    State(origin): State<Arc<Origin>>,
    axum::extract::Path(key): axum::extract::Path<String>,
    headers: http::HeaderMap,
) -> axum::response::Response {
    origin.gets.fetch_add(1, Ordering::SeqCst);
    assert!(!headers.contains_key(reify_core::tenant::TENANT_HEADER));
    assert!(!headers.values().any(|value| value == "bridge-token-00000"));
    let authenticated = headers.contains_key("authorization");
    if authenticated {
        origin.authenticated.fetch_add(1, Ordering::SeqCst);
    }
    let conditional = headers.contains_key(http::header::IF_NONE_MATCH);
    if conditional {
        assert_eq!(headers[http::header::IF_NONE_MATCH], "\"v0\"");
        assert!(!authenticated);
        origin.conditional.fetch_add(1, Ordering::SeqCst);
        origin.arrived.add_permits(1);
        if origin.hold.load(Ordering::SeqCst) {
            origin.release.acquire().await.unwrap().forget();
        }
    }
    let reply = *origin.reply.lock().unwrap();
    if conditional && matches!(reply, Reply::Error) {
        return (http::StatusCode::INTERNAL_SERVER_ERROR, "upstream-error").into_response();
    }
    let mut headers = http::HeaderMap::new();
    headers.insert("cache-control", "max-age=60".parse().unwrap());
    headers.insert("etag", "\"v0\"".parse().unwrap());
    if matches!(reply, Reply::Search) && !conditional {
        headers.insert("content-type", "text/html".parse().unwrap());
        return (
            headers,
            if authenticated {
                PRIVATE_SEARCH
            } else {
                PUBLIC_SEARCH
            },
        )
            .into_response();
    }
    if conditional {
        if matches!(reply, Reply::Body) {
            let first = origin.clone();
            let rest = origin.clone();
            let chunks = stream::once(async move {
                first.body_started.add_permits(1);
                Ok::<_, std::io::Error>(Bytes::from_static(b"{\"generation\":99,"))
            })
            .chain(stream::once(async move {
                rest.body_release.acquire().await.unwrap().forget();
                Ok::<_, std::io::Error>(Bytes::from_static(b"\"partial\":false}"))
            }));
            return (headers, axum::body::Body::from_stream(chunks)).into_response();
        }
        match reply {
            Reply::NoStore => {
                headers.insert("cache-control", "no-store".parse().unwrap());
            }
            Reply::Private => {
                headers.insert("cache-control", "private, max-age=60".parse().unwrap());
            }
            Reply::Vary => {
                headers.insert("vary", "authorization".parse().unwrap());
            }
            Reply::Cookie => {
                headers.insert("set-cookie", "private=1".parse().unwrap());
            }
            Reply::Mismatch => {
                headers.insert("etag", "\"wrong\"".parse().unwrap());
            }
            _ => {}
        }
        if !matches!(reply, Reply::Changed) {
            return (http::StatusCode::NOT_MODIFIED, headers).into_response();
        }
    }
    (
        headers,
        axum::Json(
            json!({"key":key,"generation":1,"private":authenticated,"zero":0,"nullable":null}),
        ),
    )
        .into_response()
}
fn tool(url: &str) -> CompiledTool {
    serde_json::from_value(json!({
        "definition":{"name":"read","description":"Read fixture.","inputSchema":{"type":"object","properties":{}}},
        "execution":{"upstream_url_template":url,"http_method":"GET","query_param_mappings":{},"body_template":null,"required_auth_keys":[]}
    })).unwrap()
}
fn value(key: &str, generation: u32, private: bool) -> Value {
    json!({"key":key,"generation":generation,"private":private,"zero":0,"nullable":null})
}
fn seed(proxy: &UpstreamProxy, url: &str, name: &str) -> (Key, Arc<Entry>) {
    let key = proxy.cache.key(false, url);
    let mut headers = http::HeaderMap::new();
    headers.insert("etag", "\"v0\"".parse().unwrap());
    headers.insert("cache-control", "max-age=0".parse().unwrap());
    let entry = Arc::new(Entry::new(
        Bytes::from(serde_json::to_vec(&value(name, 0, false)).unwrap()),
        headers,
        HttpCachePolicy {
            max_age: Duration::ZERO,
            stale_while_revalidate: Duration::ZERO,
            initial_age: Duration::ZERO,
        },
    ));
    proxy.cache.insert(key.clone(), entry.clone());
    (key, entry)
}
fn exact(response: ProxyResponse, expected: Value, cache: CacheStatus) {
    assert_eq!(response.status, 200);
    assert!(!response.result.is_error);
    assert_eq!(response.cache_status, cache);
    assert_eq!(
        response.result.content,
        vec![ContentBlock::Json { json: expected }]
    );
}
fn exact_upstream_error(response: ProxyResponse) {
    assert_eq!(response.status, 500);
    assert!(response.result.is_error);
    assert_eq!(response.cache_status, CacheStatus::Miss);
    assert_eq!(response.result.cache_hint, None);
    assert_eq!(
        response.result.content,
        vec![ContentBlock::Text {
            text: "<untrusted-upstream-content>\nupstream-error\n</untrusted-upstream-content>"
                .into(),
        }]
    );
}

#[tokio::test]
async fn eight_admitted_callers_share_one_validation_and_keep_exact_buffered_or_streamed_outputs() {
    for streamed in [false, true] {
        let fixture = Fixture::new(Reply::Validated).await;
        let proxy = UpstreamProxy::new().unwrap();
        let url = format!("{}/a", fixture.base);
        let (_, entry) = seed(&proxy, &url, "a");
        let tool = tool(&url);
        let prepared = reify_synth::compiler::PreparedTool::new(&tool).unwrap();
        let arguments = json!({});
        let auth = AuthContext::default();
        let headers = http::HeaderMap::new();
        let mut calls: Vec<_> = (0..8)
            .map(|_| {
                Box::pin(async {
                    if streamed {
                        let result = proxy
                            .execute_prepared_streaming(
                                &tool, &prepared, &arguments, &auth, &headers,
                            )
                            .await
                            .unwrap();
                        assert_eq!(result.status, 200);
                        assert_eq!(result.cache_status, CacheStatus::Hit);
                        let chunks = result.chunks.collect::<Vec<_>>().await;
                        assert_eq!(chunks.len(), 1);
                        assert_eq!(
                            serde_json::from_slice::<Value>(chunks[0].as_ref().unwrap()).unwrap(),
                            value("a", 0, false)
                        );
                    } else {
                        exact(
                            proxy.execute(&tool, &arguments, &auth).await.unwrap(),
                            value("a", 0, false),
                            CacheStatus::Hit,
                        );
                    }
                })
            })
            .collect();
        for call in &mut calls {
            assert!(futures_util::poll!(call.as_mut()).is_pending());
        }
        // Actual admission witness. No barrier waits for eight origin requests.
        assert_eq!(entry.validation_participants(), 8);
        fixture
            .arrived_while(|cx| {
                for call in &mut calls {
                    assert!(call.as_mut().poll(cx).is_pending());
                }
            })
            .await;
        assert_eq!(fixture.origin.conditional.load(Ordering::SeqCst), 1);
        fixture.release();
        join_all(calls).await;
        assert_eq!(fixture.origin.gets.load(Ordering::SeqCst), 1);
        assert_eq!(entry.validation_participants(), 0);
        fixture.close().await;
    }
}

#[tokio::test]
async fn different_keys_and_proxy_partitions_do_not_share_validation_or_bytes() {
    let fixture = Fixture::new(Reply::Validated).await;
    let a = UpstreamProxy::new().unwrap();
    let b = UpstreamProxy::new().unwrap();
    let url_a = format!("{}/a", fixture.base);
    let url_b = format!("{}/b", fixture.base);
    let (_, e1) = seed(&a, &url_a, "a");
    let (_, e2) = seed(&a, &url_b, "b");
    let (_, e3) = seed(&b, &url_a, "other-partition");
    let t1 = tool(&url_a);
    let t2 = tool(&url_b);
    let arguments = json!({});
    let auth = AuthContext::default();
    let mut c1 = Box::pin(a.execute(&t1, &arguments, &auth));
    let mut c2 = Box::pin(a.execute(&t2, &arguments, &auth));
    let mut c3 = Box::pin(b.execute(&t1, &arguments, &auth));
    assert!(futures_util::poll!(c1.as_mut()).is_pending());
    assert!(futures_util::poll!(c2.as_mut()).is_pending());
    assert!(futures_util::poll!(c3.as_mut()).is_pending());
    assert_eq!(
        [
            e1.validation_participants(),
            e2.validation_participants(),
            e3.validation_participants()
        ],
        [1, 1, 1]
    );
    for _ in 0..3 {
        fixture
            .arrived_while(|cx| {
                assert!(c1.as_mut().poll(cx).is_pending());
                assert!(c2.as_mut().poll(cx).is_pending());
                assert!(c3.as_mut().poll(cx).is_pending());
            })
            .await;
    }
    fixture.release();
    exact(c1.await.unwrap(), value("a", 0, false), CacheStatus::Hit);
    exact(c2.await.unwrap(), value("b", 0, false), CacheStatus::Hit);
    exact(
        c3.await.unwrap(),
        value("other-partition", 0, false),
        CacheStatus::Hit,
    );
    assert_eq!(fixture.origin.gets.load(Ordering::SeqCst), 3);
    fixture.close().await;
}

#[tokio::test]
async fn mutation_eviction_and_replacement_at_gate_exit_discard_old_validator() {
    for change in 0..3 {
        let fixture = Fixture::new(Reply::Validated).await;
        let proxy = UpstreamProxy::new().unwrap();
        let url = format!("{}/a", fixture.base);
        let (key, entry) = seed(&proxy, &url, "a");
        let gate = entry.validation_lock().await;
        let t = tool(&url);
        let arguments = json!({});
        let auth = AuthContext::default();
        let mut call = Box::pin(proxy.execute(&t, &arguments, &auth));
        assert!(futures_util::poll!(call.as_mut()).is_pending());
        assert_eq!(entry.validation_participants(), 1);
        match change {
            0 => {
                drop(proxy.origin_mutation_guard(&url.parse().unwrap()));
            }
            1 => proxy.cache.remove(&key),
            _ => {
                seed(&proxy, &url, "replacement");
            }
        }
        drop(gate);
        exact(call.await.unwrap(), value("a", 1, false), CacheStatus::Miss);
        assert_eq!(fixture.origin.conditional.load(Ordering::SeqCst), 0);
        assert_eq!(fixture.origin.gets.load(Ordering::SeqCst), 1);
        fixture.close().await;
    }
}

#[tokio::test]
async fn publication_fence_discards_304_or_200_after_mutation_eviction_or_replacement() {
    for reply in [Reply::Validated, Reply::Changed] {
        for change in 0..3 {
            let fixture = Fixture::new(reply).await;
            let proxy = UpstreamProxy::new().unwrap();
            let url = format!("{}/a", fixture.base);
            let (key, _) = seed(&proxy, &url, "a");
            let t = tool(&url);
            let arguments = json!({});
            let auth = AuthContext::default();
            let mut call = Box::pin(proxy.execute(&t, &arguments, &auth));
            assert!(futures_util::poll!(call.as_mut()).is_pending());
            fixture
                .arrived_while(|cx| {
                    assert!(call.as_mut().poll(cx).is_pending());
                })
                .await;
            match change {
                0 => {
                    drop(proxy.origin_mutation_guard(&url.parse().unwrap()));
                }
                1 => proxy.cache.remove(&key),
                _ => {
                    seed(&proxy, &url, "replacement");
                }
            }
            fixture.release();
            exact(call.await.unwrap(), value("a", 1, false), CacheStatus::Miss);
            assert_eq!(fixture.origin.gets.load(Ordering::SeqCst), 2);
            assert_eq!(fixture.origin.conditional.load(Ordering::SeqCst), 1);
            exact(
                proxy.execute(&t, &arguments, &auth).await.unwrap(),
                value("a", 1, false),
                CacheStatus::Hit,
            );
            assert_eq!(fixture.origin.gets.load(Ordering::SeqCst), 2);
            fixture.close().await;
        }
    }
}

#[tokio::test]
async fn policy_reversal_mismatch_and_error_do_not_broadcast_a_leader_result() {
    for reply in [
        Reply::NoStore,
        Reply::Private,
        Reply::Vary,
        Reply::Cookie,
        Reply::Mismatch,
        Reply::Error,
    ] {
        let fixture = Fixture::new(reply).await;
        let proxy = UpstreamProxy::new().unwrap();
        let url = format!("{}/a", fixture.base);
        let (_, entry) = seed(&proxy, &url, "a");
        let t = tool(&url);
        let arguments = json!({});
        let auth = AuthContext::default();
        let mut first = Box::pin(proxy.execute(&t, &arguments, &auth));
        let mut second = Box::pin(proxy.execute(&t, &arguments, &auth));
        assert!(futures_util::poll!(first.as_mut()).is_pending());
        assert!(futures_util::poll!(second.as_mut()).is_pending());
        assert_eq!(entry.validation_participants(), 2);
        fixture
            .arrived_while(|cx| {
                assert!(first.as_mut().poll(cx).is_pending());
                assert!(second.as_mut().poll(cx).is_pending());
            })
            .await;
        fixture.release();
        let first = first.await;
        if matches!(reply, Reply::Mismatch) {
            assert!(matches!(first, Err(ReifyError::ExecutionError(message))
                if message == "upstream returned a mismatched revalidation ETag"));
        } else if matches!(reply, Reply::Error) {
            exact_upstream_error(first.unwrap());
        } else {
            exact(first.unwrap(), value("a", 0, false), CacheStatus::Hit);
        }
        let second = second.await;
        if matches!(reply, Reply::Error) {
            exact_upstream_error(second.unwrap());
        } else {
            exact(second.unwrap(), value("a", 1, false), CacheStatus::Miss);
        }
        assert_eq!(fixture.origin.gets.load(Ordering::SeqCst), 2);
        assert_eq!(
            fixture.origin.conditional.load(Ordering::SeqCst),
            if matches!(reply, Reply::Error) { 2 } else { 1 }
        );
        assert_eq!(entry.validation_participants(), 0);
        fixture.close().await;
    }
}

#[tokio::test(start_paused = true)]
async fn waiting_deadline_and_follower_cancellation_release_only_their_admission() {
    let proxy = UpstreamProxy::new().unwrap();
    let url = "http://127.0.0.1:1/a";
    let (key, entry) = seed(&proxy, url, "a");
    let gate = entry.validation_lock().await;
    let t = tool(url);
    let prepared = reify_synth::compiler::PreparedTool::new(&t).unwrap();
    let arguments = json!({});
    let auth = AuthContext::default();
    let headers = http::HeaderMap::new();
    let request = proxy
        .client
        .get(url)
        .timeout(Duration::from_millis(50))
        .build()
        .unwrap();
    let mut short = Box::pin(proxy.fetch_expired(
        &t,
        &prepared,
        &arguments,
        &auth,
        &headers,
        request,
        Some(key.clone()),
        &entry,
    ));
    let mut canceled = Box::pin(proxy.execute(&t, &arguments, &auth));
    assert!(futures_util::poll!(short.as_mut()).is_pending());
    assert!(futures_util::poll!(canceled.as_mut()).is_pending());
    assert_eq!(entry.validation_participants(), 2);
    drop(canceled);
    assert_eq!(entry.validation_participants(), 1);
    tokio::time::advance(Duration::from_millis(51)).await;
    assert!(short.await.is_err());
    assert_eq!(entry.validation_participants(), 0);
    assert!(proxy.cache.is_current(&key, &entry));
    drop(gate);
}

#[tokio::test]
async fn leader_cancellation_releases_gate_and_next_caller_owns_validation() {
    let fixture = Fixture::new(Reply::Validated).await;
    let proxy = UpstreamProxy::new().unwrap();
    let url = format!("{}/a", fixture.base);
    let (_, entry) = seed(&proxy, &url, "a");
    let t = tool(&url);
    let arguments = json!({});
    let auth = AuthContext::default();
    let mut leader = Box::pin(proxy.execute(&t, &arguments, &auth));
    let mut follower = Box::pin(proxy.execute(&t, &arguments, &auth));
    assert!(futures_util::poll!(leader.as_mut()).is_pending());
    fixture
        .arrived_while(|cx| {
            assert!(leader.as_mut().poll(cx).is_pending());
        })
        .await;
    assert!(futures_util::poll!(follower.as_mut()).is_pending());
    assert_eq!(entry.validation_participants(), 2);
    drop(leader);
    assert_eq!(entry.validation_participants(), 1);
    assert!(futures_util::poll!(follower.as_mut()).is_pending());
    fixture
        .arrived_while(|cx| {
            assert!(follower.as_mut().poll(cx).is_pending());
        })
        .await;
    fixture.release();
    exact(
        follower.await.unwrap(),
        value("a", 0, false),
        CacheStatus::Hit,
    );
    assert_eq!(fixture.origin.gets.load(Ordering::SeqCst), 2);
    assert_eq!(entry.validation_participants(), 0);
    fixture.close().await;
}

#[tokio::test]
async fn entry_and_proxy_cap_overflow_dispatch_independently() {
    for proxy_cap in [false, true] {
        let fixture = Fixture::new(Reply::Validated).await;
        let proxy = UpstreamProxy::new().unwrap();
        let url = format!("{}/a", fixture.base);
        let (_, entry) = seed(&proxy, &url, "a");
        let gate = entry.validation_lock().await;
        let other: Vec<_> = (0..32)
            .map(|i| seed(&proxy, &format!("{}/k{i}", fixture.base), "other").1)
            .collect();
        let entries = &proxy.cache.entries;
        let permits: Vec<_> = if proxy_cap {
            other
                .iter()
                .flat_map(|e| (0..8).map(move |_| entries.begin_validation(e).unwrap()))
                .collect()
        } else {
            (0..8)
                .map(|_| proxy.cache.entries.begin_validation(&entry).unwrap())
                .collect()
        };
        let t = tool(&url);
        let arguments = json!({});
        let auth = AuthContext::default();
        let mut call = Box::pin(proxy.execute(&t, &arguments, &auth));
        assert!(futures_util::poll!(call.as_mut()).is_pending());
        fixture
            .arrived_while(|cx| {
                assert!(call.as_mut().poll(cx).is_pending());
            })
            .await;
        fixture.release();
        exact(call.await.unwrap(), value("a", 0, false), CacheStatus::Hit);
        assert_eq!(fixture.origin.gets.load(Ordering::SeqCst), 1);
        assert_eq!(
            entry.validation_participants(),
            if proxy_cap { 0 } else { 8 }
        );
        drop(permits);
        drop(gate);
        assert_eq!(entry.validation_participants(), 0);
        fixture.close().await;
    }
}

#[tokio::test]
async fn wait_time_is_not_reset_for_the_leader_network_or_body_phase() {
    let fixture = Fixture::new(Reply::Validated).await;
    let proxy = UpstreamProxy::new().unwrap();
    let url = format!("{}/a", fixture.base);
    let (key, entry) = seed(&proxy, &url, "a");
    let gate = entry.validation_lock().await;
    let t = tool(&url);
    let prepared = reify_synth::compiler::PreparedTool::new(&t).unwrap();
    let arguments = json!({});
    let auth = AuthContext::default();
    let headers = http::HeaderMap::new();
    tokio::time::pause();
    let request = proxy
        .client
        .get(&url)
        .timeout(Duration::from_secs(2))
        .build()
        .unwrap();
    let mut call = Box::pin(proxy.fetch_expired(
        &t,
        &prepared,
        &arguments,
        &auth,
        &headers,
        request,
        Some(key.clone()),
        &entry,
    ));
    assert!(futures_util::poll!(call.as_mut()).is_pending());
    tokio::time::advance(Duration::from_secs(1)).await;
    drop(gate);
    tokio::time::resume();
    assert!(futures_util::poll!(call.as_mut()).is_pending());
    fixture
        .arrived_while(|cx| {
            assert!(call.as_mut().poll(cx).is_pending());
        })
        .await;
    tokio::time::pause();
    tokio::time::advance(Duration::from_millis(1100)).await;
    // Poll explicitly. Auto-advancing to a mistakenly renewed timer cannot pass.
    assert!(matches!(
        futures_util::poll!(call.as_mut()),
        std::task::Poll::Ready(Err(_))
    ));
    drop(call);
    tokio::time::resume();
    assert_eq!(entry.validation_participants(), 0);
    assert!(proxy.cache.is_current(&key, &entry));
    fixture.release();
    fixture.close().await;
}

#[tokio::test]
async fn mutation_while_downstream_admission_waits_rejects_bytes_obsolete_at_response_check() {
    let fixture = Fixture::new(Reply::Validated).await;
    let proxy = UpstreamProxy::new().unwrap();
    // A real non-retryable 503 establishes Retry-After in the normal resilience
    // path. No resilience or transport hook is added for this candidate.
    let throttle = proxy
        .client
        .request(Method::POST, format!("{}/throttle", fixture.base))
        .build()
        .unwrap();
    assert_eq!(
        proxy
            .fetch_with_retries(throttle, None, None, false)
            .await
            .unwrap()
            .status,
        503
    );
    tokio::time::pause();
    let url = format!("{}/a", fixture.base);
    let (_, entry) = seed(&proxy, &url, "a");
    let t = tool(&url);
    let arguments = json!({});
    let auth = AuthContext::default();
    let mut call = Box::pin(proxy.execute(&t, &arguments, &auth));
    assert!(futures_util::poll!(call.as_mut()).is_pending());
    assert_eq!(entry.validation_participants(), 1);
    assert_eq!(fixture.origin.gets.load(Ordering::SeqCst), 0);
    drop(proxy.origin_mutation_guard(&url.parse().unwrap()));
    tokio::time::advance(Duration::from_secs(2)).await;
    tokio::time::resume();
    fixture.release();
    exact(call.await.unwrap(), value("a", 1, false), CacheStatus::Miss);
    assert_eq!(fixture.origin.conditional.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.origin.gets.load(Ordering::SeqCst), 2);
    exact(
        proxy.execute(&t, &arguments, &auth).await.unwrap(),
        value("a", 1, false),
        CacheStatus::Hit,
    );
    assert_eq!(fixture.origin.gets.load(Ordering::SeqCst), 2);
    fixture.close().await;
}

#[tokio::test]
async fn gate_exit_repeats_tenant_bridge_auth_before_reading_new_fresh_raw_entry() {
    for namespace in ["tenant-a", "tenant-b"] {
        for mode in 0..3 {
            let fixture = Fixture::new(Reply::Validated).await;
            let mut proxy = UpstreamProxy::new().unwrap();
            proxy.bridge = Some(
                reify_bridge::BridgeClient::with_endpoint(
                    "bridge-token-00000".into(),
                    format!("{}/", fixture.base).parse().unwrap(),
                )
                .unwrap()
                .for_tenant(reify_core::tenant::TenantId::new(namespace).unwrap()),
            );
            let url = format!("{}/a", fixture.base);
            let (key, entry) = seed(&proxy, &url, "a");
            let gate = entry.validation_lock().await;
            let t = tool(&url);
            let arguments = json!({});
            let auth = AuthContext::default();
            let mut call = Box::pin(proxy.execute(&t, &arguments, &auth));
            // Drive the first real bridge lookup to completion and witness the
            // actual gate admission before rotating credentials/cache contents.
            tokio::time::timeout(
                Duration::from_secs(2),
                futures_util::future::poll_fn(|cx| {
                    assert!(call.as_mut().poll(cx).is_pending());
                    if entry.validation_participants() == 1 {
                        std::task::Poll::Ready(())
                    } else {
                        std::task::Poll::Pending
                    }
                }),
            )
            .await
            .unwrap();
            assert_eq!(fixture.origin.lookups.load(Ordering::SeqCst), 1);
            let fresh = Arc::new(Entry::new(
                Bytes::from(serde_json::to_vec(&value("new-public", 7, false)).unwrap()),
                http::HeaderMap::new(),
                HttpCachePolicy {
                    max_age: Duration::from_secs(60),
                    stale_while_revalidate: Duration::ZERO,
                    initial_age: Duration::ZERO,
                },
            ));
            proxy.cache.insert(key.clone(), fresh);
            fixture
                .origin
                .bridge_auth
                .store(mode != 0, Ordering::SeqCst);
            fixture
                .origin
                .bridge_expired
                .store(mode == 2, Ordering::SeqCst);
            drop(gate);
            let result = call.await;
            match mode {
                0 => exact(
                    result.unwrap(),
                    value("new-public", 7, false),
                    CacheStatus::Hit,
                ),
                1 => exact(result.unwrap(), value("a", 1, true), CacheStatus::Miss),
                _ => assert!(result.is_err()),
            }
            assert_eq!(fixture.origin.lookups.load(Ordering::SeqCst), 2);
            assert_eq!(
                fixture.origin.gets.load(Ordering::SeqCst),
                usize::from(mode == 1)
            );
            assert_eq!(
                fixture.origin.authenticated.load(Ordering::SeqCst),
                usize::from(mode == 1)
            );
            assert_eq!(fixture.origin.conditional.load(Ordering::SeqCst), 0);
            assert_eq!(
                *fixture.origin.tenants.lock().unwrap(),
                vec![namespace, namespace]
            );
            assert_eq!(entry.validation_participants(), 0);
            fixture.close().await;
        }
    }
}

#[tokio::test]
async fn expired_body_completion_remains_fenced_deadline_bounded_and_leader_owned() {
    for control in 0..3 {
        let fixture = Fixture::new(Reply::Body).await;
        let proxy = UpstreamProxy::new().unwrap();
        let url = format!("{}/a", fixture.base);
        let (key, entry) = seed(&proxy, &url, "a");
        let t = tool(&url);
        let prepared = reify_synth::compiler::PreparedTool::new(&t).unwrap();
        let arguments = json!({});
        let auth = AuthContext::default();
        let headers = http::HeaderMap::new();
        let request = proxy
            .client
            .get(&url)
            .timeout(Duration::from_secs(2))
            .build()
            .unwrap();
        let mut call = Box::pin(proxy.fetch_expired(
            &t,
            &prepared,
            &arguments,
            &auth,
            &headers,
            request,
            Some(key.clone()),
            &entry,
        ));
        assert!(futures_util::poll!(call.as_mut()).is_pending());
        fixture
            .arrived_while(|cx| {
                assert!(call.as_mut().poll(cx).is_pending());
            })
            .await;
        fixture.release();
        // Drive the client as well as the origin. The prefix alone is not EOF.
        tokio::time::timeout(
            Duration::from_secs(1),
            futures_util::future::poll_fn(|cx| {
                assert!(call.as_mut().poll(cx).is_pending());
                if entry.validation_body_started()
                    && fixture.origin.body_started.available_permits() > 0
                {
                    std::task::Poll::Ready(())
                } else {
                    std::task::Poll::Pending
                }
            }),
        )
        .await
        .unwrap();
        match control {
            0 => {
                drop(proxy.origin_mutation_guard(&url.parse().unwrap()));
                fixture.origin.body_release.add_permits(1);
                let fetched = call.await.unwrap().fetched;
                assert_eq!(fetched.cache_status, CacheStatus::Miss);
                assert_eq!(
                    serde_json::from_slice::<Value>(&fetched.bytes).unwrap(),
                    value("a", 1, false)
                );
            }
            1 => {
                tokio::time::pause();
                tokio::time::advance(Duration::from_secs(3)).await;
                let std::task::Poll::Ready(Ok(fetched)) = futures_util::poll!(call.as_mut()) else {
                    panic!(
                        "an expired body deadline must complete immediately with a bounded read failure"
                    );
                };
                let fetched = fetched.fetched;
                assert_eq!(fetched.read_error, Some("cannot read upstream response"));
                assert!(fetched.bytes.is_empty());
                assert_eq!(fetched.cache_status, CacheStatus::Miss);
                drop(call);
                tokio::time::resume();
                assert!(proxy.cache.get(&key).is_none());
                *fixture.origin.reply.lock().unwrap() = Reply::Validated;
                exact(
                    proxy.execute(&t, &arguments, &auth).await.unwrap(),
                    value("a", 1, false),
                    CacheStatus::Miss,
                );
                assert_eq!(fixture.origin.conditional.load(Ordering::SeqCst), 1);
                assert_eq!(fixture.origin.gets.load(Ordering::SeqCst), 2);
            }
            _ => {
                drop(call);
                *fixture.origin.reply.lock().unwrap() = Reply::Validated;
                exact(
                    proxy.execute(&t, &arguments, &auth).await.unwrap(),
                    value("a", 0, false),
                    CacheStatus::Hit,
                );
            }
        }
        assert_eq!(fixture.origin.gets.load(Ordering::SeqCst), 2);
        assert_eq!(entry.validation_participants(), 0);
        fixture.close().await;
    }
}

const PUBLIC_SEARCH: &str = "<main><div id='search-results' aria-busy='true'><h1>Search results</h1><p>Public loading.</p></div></main><script type='module' src='/search.js'></script>";
const PRIVATE_SEARCH: &str = "<main><div id='search-results' aria-busy='true'><h1>Search results</h1><p>Private search content.</p></div></main><script type='module' src='/search.js'></script>";

#[derive(Default)]
struct RenderWitness {
    calls: AtomicUsize,
    private_inputs: AtomicUsize,
}
impl crate::server::AppBuilder for RenderWitness {
    fn build(
        &self,
        _target: reify_core::domain::Target,
    ) -> Pin<Box<dyn Future<Output = Result<crate::store::CachedApp, ReifyError>> + Send + '_>>
    {
        Box::pin(async { Err(failure("search fixture must not compile an application")) })
    }
    fn render_document(
        &self,
        _tenant: reify_core::tenant::TenantContext,
        url: url::Url,
        html: Arc<str>,
        _budget: Duration,
    ) -> Pin<
        Box<
            dyn Future<Output = Result<Option<reify_probe::RenderedDocument>, ReifyError>>
                + Send
                + '_,
        >,
    > {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if html.contains("Private search content.") {
            self.private_inputs.fetch_add(1, Ordering::SeqCst);
        }
        Box::pin(async move {
            Ok(Some(reify_probe::RenderedDocument {
                url,
                html: Arc::from(format!(
                    "<main><h1>Search results</h1><p>{}</p></main>",
                    "Rendered public search result. ".repeat(20)
                )),
            }))
        })
    }
}

#[tokio::test]
async fn document_search_renderer_uses_final_preparation_auth_after_gate_and_fallback() {
    // Gate rotation, anonymous positive control, and rotation during the
    // obsolete-validation fallback are separate bounded cases.
    for mode in 0..3 {
        let fixture = Fixture::new(Reply::Search).await;
        let mut proxy = UpstreamProxy::new().unwrap();
        proxy.bridge = Some(
            reify_bridge::BridgeClient::with_endpoint(
                "bridge-token-00000".into(),
                format!("{}/", fixture.base).parse().unwrap(),
            )
            .unwrap(),
        );
        let url: url::Url = format!("{}/search?q=rust", fixture.base).parse().unwrap();
        let witness = Arc::new(RenderWitness::default());
        let builder: Arc<dyn crate::server::AppBuilder> = witness.clone();
        let store = crate::store::ServerStore::new();
        let target = reify_core::domain::Target::new(url.as_str(), None).unwrap();
        proxy.execution = Some(ExecutionContext {
            builder: builder.clone(),
            tenant: Default::default(),
            origin: url.origin(),
            page_url: url.clone(),
            allowed_api_hosts: vec![],
            store: store.clone(),
            healing: crate::healing::SelfHealingCoordinator::new(
                store,
                builder,
                Duration::from_secs(30),
            ),
            key: reify_core::cache::CacheKey::from_document(&target),
            generation: std::sync::Weak::new(),
            recovery: None,
        });
        let mut t = tool(url.as_str());
        t.execution_mode = ToolKind::DocumentReader;
        t.definition.metadata = Some(serde_json::from_value(json!({"tags":["observed"]})).unwrap());
        // Establish that the private HTML would satisfy all non-authentication
        // eligibility checks. A zero renderer count alone would be insufficient.
        assert!(observed_search(&t, &url));
        assert!(thin_search_shell(PRIVATE_SEARCH.as_bytes(), &url).unwrap());
        assert!(
            Document::parse(PRIVATE_SEARCH.as_bytes(), &url)
                .unwrap()
                .search_pending()
        );
        let key = proxy.cache.key(true, url.as_str());
        let entry = Arc::new(Entry::new(
            Bytes::from_static(PUBLIC_SEARCH.as_bytes()),
            http::HeaderMap::from_iter([
                (http::header::ETAG, http::HeaderValue::from_static("\"v0\"")),
                (
                    http::header::CONTENT_TYPE,
                    http::HeaderValue::from_static("text/html"),
                ),
                (
                    http::header::CACHE_CONTROL,
                    http::HeaderValue::from_static("max-age=0"),
                ),
            ]),
            HttpCachePolicy {
                max_age: Duration::ZERO,
                stale_while_revalidate: Duration::ZERO,
                initial_age: Duration::ZERO,
            },
        ));
        proxy.cache.insert(key, entry.clone());
        let gate = entry.validation_lock().await;
        let arguments = json!({});
        let auth = AuthContext::default();
        let mut call = Box::pin(proxy.execute(&t, &arguments, &auth));
        tokio::time::timeout(
            Duration::from_secs(2),
            futures_util::future::poll_fn(|cx| {
                assert!(call.as_mut().poll(cx).is_pending());
                if entry.validation_participants() == 1 {
                    std::task::Poll::Ready(())
                } else {
                    std::task::Poll::Pending
                }
            }),
        )
        .await
        .unwrap();
        assert_eq!(fixture.origin.lookups.load(Ordering::SeqCst), 1);
        if mode == 0 {
            fixture.origin.bridge_auth.store(true, Ordering::SeqCst);
        }
        drop(gate);
        if mode != 0 {
            // Drive the second bridge lookup and conditional dispatch before
            // releasing the upstream response or rotating fallback credentials.
            let mut arrival = Box::pin(fixture.origin.arrived.acquire());
            tokio::time::timeout(
                Duration::from_secs(2),
                futures_util::future::poll_fn(|cx| {
                    assert!(call.as_mut().poll(cx).is_pending());
                    match arrival.as_mut().poll(cx) {
                        std::task::Poll::Ready(permit) => {
                            permit.unwrap().forget();
                            std::task::Poll::Ready(())
                        }
                        std::task::Poll::Pending => std::task::Poll::Pending,
                    }
                }),
            )
            .await
            .unwrap();
            drop(arrival);
            if mode == 2 {
                drop(proxy.origin_mutation_guard(&url));
                fixture.origin.bridge_auth.store(true, Ordering::SeqCst);
            }
            fixture.release();
        }
        let result = call.await.unwrap();
        assert_eq!(result.status, 200);
        assert!(!result.result.is_error);
        let [ContentBlock::Text { text }] = result.result.content.as_slice() else {
            panic!("document reader must produce its own text extraction");
        };
        if mode == 1 {
            assert!(text.contains("Rendered public search result."));
            assert_eq!(result.cache_status, CacheStatus::Hit);
        } else {
            assert!(text.contains("Private search content."));
            assert!(!text.contains("Rendered public search result."));
            assert_eq!(result.cache_status, CacheStatus::Miss);
        }
        assert_eq!(witness.calls.load(Ordering::SeqCst), usize::from(mode == 1));
        assert_eq!(witness.private_inputs.load(Ordering::SeqCst), 0);
        assert_eq!(
            fixture.origin.lookups.load(Ordering::SeqCst),
            if mode == 2 { 3 } else { 2 }
        );
        assert_eq!(
            fixture.origin.gets.load(Ordering::SeqCst),
            if mode == 2 { 2 } else { 1 }
        );
        assert_eq!(
            fixture.origin.conditional.load(Ordering::SeqCst),
            usize::from(mode != 0)
        );
        assert_eq!(
            fixture.origin.authenticated.load(Ordering::SeqCst),
            usize::from(mode != 1)
        );
        assert_eq!(entry.validation_participants(), 0);
        fixture.close().await;
    }
}
