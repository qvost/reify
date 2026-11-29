use axum::body::{Body, to_bytes};
use http::{Request, StatusCode};
use reify_core::{ReifyError, cache::CacheKey, domain::Target, mcp::PROTOCOL_VERSION};
use reify_server::{AppBuilder, MountedApp, ReifyServer, prewarmed_app, store::CachedApp};
use serde_json::{Value, json};
use std::{
    future::Future,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{
    sync::{Semaphore, mpsc},
    task::JoinHandle,
};
use tower::ServiceExt;

const LIMIT: usize = 32;
const WARM: usize = 1_000_000;
type MountTask = JoinHandle<Result<MountedApp, ReifyError>>;

fn target(index: usize) -> Target {
    Target::new(
        "https://news.ycombinator.com",
        Some(format!("search stories {index}")),
    )
    .unwrap()
}
fn profile(target: Target) -> Result<CachedApp, ReifyError> {
    prewarmed_app(target)?
        .map(|(_, app)| app)
        .ok_or_else(|| ReifyError::ExecutionError("fixture profile missing".into()))
}
struct HeldBuilder {
    entered: mpsc::UnboundedSender<CacheKey>,
    release: Semaphore,
    calls: AtomicUsize,
}
impl AppBuilder for HeldBuilder {
    fn build(
        &self,
        target: Target,
    ) -> Pin<Box<dyn Future<Output = Result<CachedApp, ReifyError>> + Send + '_>> {
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.entered
                .send(CacheKey::from_target(&target))
                .map_err(|_| ReifyError::ExecutionError("fixture receiver closed".into()))?;
            self.release
                .acquire()
                .await
                .map_err(|_| ReifyError::ExecutionError("fixture closed".into()))?
                .forget();
            profile(target)
        })
    }
}
fn fixture() -> (
    ReifyServer,
    Arc<HeldBuilder>,
    mpsc::UnboundedReceiver<CacheKey>,
) {
    let (entered, receiver) = mpsc::unbounded_channel();
    let builder = Arc::new(HeldBuilder {
        entered,
        release: Semaphore::new(0),
        calls: AtomicUsize::new(0),
    });
    (
        ReifyServer::with_builder(builder.clone()),
        builder,
        receiver,
    )
}
async fn saturate(
    server: &ReifyServer,
    entered: &mut mpsc::UnboundedReceiver<CacheKey>,
) -> Vec<MountTask> {
    let mut tasks = Vec::new();
    for index in 0..LIMIT {
        let server = server.clone();
        tasks.push(tokio::spawn(
            async move { server.mount(target(index)).await },
        ));
    }
    for _ in 0..LIMIT {
        tokio::time::timeout(Duration::from_secs(2), entered.recv())
            .await
            .unwrap()
            .unwrap();
    }
    tasks
}
async fn finish(builder: &HeldBuilder, tasks: Vec<MountTask>) {
    builder.release.add_permits(tasks.len());
    for task in tasks {
        let mounted = task.await.unwrap().unwrap();
        assert!(!mounted.cache_hit);
        assert_eq!(mounted.app.tools[0].definition.name, "search_stories");
    }
}
fn bootstrap(index: usize, id: usize) -> Request<Body> {
    let target = target(index);
    Request::post("/mcp")
        .header("content-type", "application/json")
        .header("accept", "application/json")
        .header("mcp-method", "tools/call")
        .header("mcp-name", "reify")
        .header("mcp-protocol-version", PROTOCOL_VERSION)
        .body(Body::from(
            json!({
                "jsonrpc":"2.0", "id":id, "method":"tools/call",
                "params":{"name":"reify","arguments":{"url":target.url,"goal":target.goal},"_meta":{
                    "io.modelcontextprotocol/protocolVersion":PROTOCOL_VERSION,
                    "io.modelcontextprotocol/clientCapabilities":{}
                }}
            })
            .to_string(),
        ))
        .unwrap()
}
async fn response(server: &ReifyServer, index: usize) -> Value {
    let response = server.router().oneshot(bootstrap(index, 1)).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

async fn bootstrap_arguments(server: &ReifyServer, arguments: Value) -> (StatusCode, Value) {
    let mut request = bootstrap(0, 7);
    let mut body: Value = serde_json::from_slice(
        &to_bytes(std::mem::take(request.body_mut()), 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    body["params"]["arguments"] = arguments;
    *request.body_mut() = Body::from(body.to_string());
    let response = server.router().oneshot(request).await.unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    (status, serde_json::from_slice(&body).unwrap())
}

#[tokio::test]
async fn invalid_bootstrap_arguments_identify_fields_without_echoing_values() {
    let (server, builder, _) = fixture();
    for (arguments, field, constraint) in [
        (json!({}), "url", "required"),
        (json!({"url":{"secret":"private-input"}}), "url", "string"),
        (
            json!({"url":"https://example.test/", "goal":["private-input"]}),
            "goal",
            "string",
        ),
        (
            json!({"url":"https://example.test/", "fresh":"private-input"}),
            "fresh",
            "boolean",
        ),
        (
            json!({"url":"https://example.test/", "workflow":{"name":"private-input"}}),
            "workflow",
            "recipe",
        ),
        (
            json!({"url":"https://example.test/", "private-input":"secret"}),
            "argument",
            "allowed",
        ),
    ] {
        let (status, result) = bootstrap_arguments(&server, arguments).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(result["error"]["code"], -32602);
        let message = result["error"]["message"].as_str().unwrap();
        assert!(
            message.contains(field) && message.contains(constraint),
            "{message}"
        );
        assert!(!result.to_string().contains("private-input"));
    }
    assert_eq!(builder.calls.load(Ordering::SeqCst), 0);
}

struct DiagnosticBuilder(fn() -> ReifyError);
impl AppBuilder for DiagnosticBuilder {
    fn build(
        &self,
        _: Target,
    ) -> Pin<Box<dyn Future<Output = Result<CachedApp, ReifyError>> + Send + '_>> {
        Box::pin(async move { Err((self.0)()) })
    }
}

#[tokio::test]
async fn bootstrap_failure_categories_redact_builder_details() {
    type FailureCase = (fn() -> ReifyError, &'static str);
    let cases: [FailureCase; 8] = [
        (
            || {
                ReifyError::ExecutionError(
                    "request timed out: https://user:secret@example.test/?token=private".into(),
                )
            },
            "timed out",
        ),
        (
            || ReifyError::ExecutionError("upstream HTTP error response: 502".into()),
            "HTTP error response",
        ),
        (
            || ReifyError::ExecutionError("DNS connection failed: token=private".into()),
            "network connection",
        ),
        (
            || ReifyError::ExecutionError("TLS certificate rejected: token=private".into()),
            "TLS",
        ),
        (
            || ReifyError::CapacityExceeded("website compilation admission"),
            "busy",
        ),
        (
            || {
                ReifyError::ExecutionError(
                    "missing required upstream credential key: private".into(),
                )
            },
            "authentication",
        ),
        (
            || ReifyError::ExecutionError("upstream circuit is open: private".into()),
            "circuit is open",
        ),
        (
            || {
                ReifyError::InvalidTargetUrl(
                    "https://user:secret@example.test/?token=private".into(),
                )
            },
            "Invalid target URL",
        ),
    ];
    for (error, category) in cases {
        let server = ReifyServer::with_builder(Arc::new(DiagnosticBuilder(error)));
        let result = response(&server, 0).await;
        assert_eq!(result["result"]["isError"], true);
        assert!(
            result["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains(category),
            "{result}"
        );
        for secret in [
            "private",
            "secret",
            "token=",
            "user:",
            "website compilation admission",
        ] {
            assert!(!result.to_string().contains(secret), "{result}");
        }
    }
}

#[tokio::test]
async fn gateway_failures_retry_only_safe_bodyless_requests() {
    use axum::{Router, extract::State, routing::any};
    use reify_core::domain::{AuthContext, CompiledTool, ToolKind};
    use reify_server::proxy::UpstreamProxy;
    for status in [StatusCode::BAD_GATEWAY, StatusCode::GATEWAY_TIMEOUT] {
        for (method, body, expected) in [
            ("GET", false, 2),
            ("HEAD", false, 2),
            ("OPTIONS", false, 2),
            ("GET", true, 1),
            ("POST", false, 1),
            ("PUT", false, 1),
            ("DELETE", false, 1),
        ] {
            let calls = Arc::new(AtomicUsize::new(0));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/", listener.local_addr().unwrap());
            let upstream = tokio::spawn(
                axum::serve(
                    listener,
                    Router::new()
                        .fallback(any(
                            move |State(calls): State<Arc<AtomicUsize>>| async move {
                                (
                                    if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                                        status
                                    } else {
                                        StatusCode::OK
                                    },
                                    "{}",
                                )
                            },
                        ))
                        .with_state(calls.clone()),
                )
                .into_future(),
            );
            let tool: CompiledTool = serde_json::from_value(json!({
                "is_mutation":ToolKind::WireRpc.is_mutating(method),
                "definition":{"name":"items","description":"List items.","inputSchema":{"type":"object","properties":{}}},
                "execution":{"upstream_url_template":url,"http_method":method,"query_param_mappings":{},"body_template":if body { Some("{}") } else { None },"required_auth_keys":[]}
            })).unwrap();
            let response = UpstreamProxy::new()
                .unwrap()
                .execute(&tool, &json!({}), &AuthContext::default())
                .await
                .unwrap();
            assert_eq!(
                calls.load(Ordering::SeqCst),
                expected,
                "{status} {method} body={body}"
            );
            assert_eq!(
                response.status,
                if expected == 2 { 200 } else { status.as_u16() }
            );
            upstream.abort();
            let _ = upstream.await;
        }
    }
}

#[tokio::test]
async fn preheader_resets_retry_safe_reads_and_never_replay_writes_or_bodies() {
    use reify_core::domain::{AuthContext, CompiledTool, ToolKind};
    use reify_server::proxy::UpstreamProxy;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    for (method, body, expected) in [
        ("GET", false, 2),
        ("HEAD", false, 2),
        ("OPTIONS", false, 2),
        ("POST", false, 1),
        ("GET", true, 1),
    ] {
        let calls = Arc::new(AtomicUsize::new(0));
        let observed = calls.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let upstream = tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut bytes = [0; 4096];
                assert!(socket.read(&mut bytes).await.unwrap() > 0);
                if observed.fetch_add(1, Ordering::SeqCst) == 0 {
                    // A reset is a proven connection failure. An orderly EOF
                    // without a response can have an unknown transport cause.
                    #[allow(deprecated)]
                    socket.set_linger(Some(Duration::ZERO)).unwrap();
                    drop(socket);
                    continue;
                }
                socket
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    .await
                    .unwrap();
            }
        });
        let tool: CompiledTool = serde_json::from_value(json!({
            "is_mutation":ToolKind::WireRpc.is_mutating(method),
            "definition":{"name":"items","description":"Read items.","inputSchema":{"type":"object","properties":{}}},
            "execution":{"upstream_url_template":url,"http_method":method,"query_param_mappings":{},"body_template":if body { Some("{}") } else { None },"required_auth_keys":[]}
        })).unwrap();
        let response = UpstreamProxy::new()
            .unwrap()
            .execute(&tool, &json!({}), &AuthContext::default())
            .await;
        assert_eq!(response.is_ok(), expected == 2, "{method} body={body}");
        assert_eq!(calls.load(Ordering::SeqCst), expected);
        upstream.abort();
        let _ = upstream.await;
    }
}

#[tokio::test]
async fn identical_workflow_mounts_share_residency_and_new_source_generations_are_isolated() {
    use reify_server::store::ServerStore;
    use std::num::NonZeroUsize;
    let (_, builder, _) = fixture();
    let store =
        ServerStore::with_limits(NonZeroUsize::new(4).unwrap(), NonZeroUsize::new(2).unwrap())
            .unwrap();
    let server = ReifyServer::with_builder_and_store(builder, store);
    let app = profile(target(WARM)).unwrap();
    let key = CacheKey::from_target(&app.target);
    server.store().insert(key, app.clone()).await.unwrap();
    let recipe = json!({
        "name":"search_twice", "description":"Search twice.", "inputSchema":{"type":"object","properties":{}},
        "steps":[{"id":"first","tool":"search_stories","arguments":{"query":"first"}}, {"id":"second","tool":"search_stories","arguments":{"query":"second"}}],
        "output":{"from":"step","step":"second","path":"$"}
    });
    let arguments = json!({"url": app.target.url, "goal": app.target.goal, "workflow": recipe});
    let (_, first) = bootstrap_arguments(&server, arguments.clone()).await;
    assert_eq!(first["result"]["isError"], false, "{first}");
    let token = first["result"]["structuredContent"]["mount"]
        .as_str()
        .unwrap();
    for _ in 0..1_025 {
        let (_, repeated) = bootstrap_arguments(&server, arguments.clone()).await;
        assert_eq!(repeated["result"]["isError"], false, "{repeated}");
        assert_eq!(repeated["result"]["structuredContent"]["mount"], token);
    }
    let mut changed_recipe = arguments.clone();
    changed_recipe["workflow"]["steps"][0]["arguments"]["query"] = json!("other");
    let (_, changed) = bootstrap_arguments(&server, changed_recipe).await;
    assert_ne!(changed["result"]["structuredContent"]["mount"], token);
    server.store().insert(key, app).await.unwrap();
    let (_, refreshed) = bootstrap_arguments(&server, arguments).await;
    assert_eq!(refreshed["result"]["isError"], false, "{refreshed}");
    assert_ne!(refreshed["result"]["structuredContent"]["mount"], token);
}

#[tokio::test]
async fn saturated_cold_admission_preserves_warm_mounts_and_sanitizes_mcp_errors() {
    let (server, builder, mut entered) = fixture();
    let app = profile(target(WARM)).unwrap();
    server
        .store()
        .insert(CacheKey::from_target(&app.target), app)
        .await
        .unwrap();
    let warm = server.mount(target(WARM)).await.unwrap();
    assert!(warm.cache_hit);
    let tasks = saturate(&server, &mut entered).await;
    assert_eq!(builder.calls.load(Ordering::SeqCst), LIMIT);
    assert!(matches!(
        server.mount(target(LIMIT)).await,
        Err(ReifyError::CapacityExceeded(_))
    ));
    assert!(matches!(
        server.mount_fresh(target(WARM)).await,
        Err(ReifyError::CapacityExceeded(_))
    ));
    let cached = server.mount(target(WARM)).await.unwrap();
    assert!(cached.cache_hit);
    assert_eq!(cached.token, warm.token);
    let rejected = response(&server, LIMIT).await;
    assert_eq!(rejected["result"]["isError"], true);
    assert!(
        rejected["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("busy")
    );
    assert!(rejected.get("error").is_none());
    assert!(
        !rejected
            .to_string()
            .contains("website compilation admission")
    );
    let cached = response(&server, WARM).await;
    assert_eq!(cached["result"]["isError"], false);
    assert_eq!(cached["result"]["structuredContent"]["mount"], warm.token);
    assert_eq!(builder.calls.load(Ordering::SeqCst), LIMIT);
    finish(&builder, tasks).await;
}

#[tokio::test]
async fn canceling_a_build_admits_another_key_without_publishing_the_canceled_one() {
    let (server, builder, mut entered) = fixture();
    let mut tasks = saturate(&server, &mut entered).await;
    let canceled = tasks.remove(0);
    canceled.abort();
    assert!(matches!(canceled.await, Err(error) if error.is_cancelled()));
    assert!(
        server
            .store()
            .current(&CacheKey::from_target(&target(0)))
            .await
            .is_none()
    );
    let next = server.clone();
    tasks.push(tokio::spawn(async move { next.mount(target(LIMIT)).await }));
    let key = tokio::time::timeout(Duration::from_secs(2), entered.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(key, CacheKey::from_target(&target(LIMIT)));
    assert_eq!(builder.calls.load(Ordering::SeqCst), LIMIT + 1);
    assert!(matches!(
        server.mount(target(LIMIT + 1)).await,
        Err(ReifyError::CapacityExceeded(_))
    ));
    finish(&builder, tasks).await;
}

#[tokio::test(start_paused = true)]
async fn mount_timeouts_release_all_admission_and_publish_no_partial_generation() {
    let (server, builder, mut entered) = fixture();
    let tasks = saturate(&server, &mut entered).await;
    tokio::time::advance(Duration::from_secs(46)).await;
    for task in tasks {
        let error = match task.await.unwrap() {
            Err(error) => error,
            Ok(_) => panic!("held build unexpectedly completed"),
        };
        assert!(
            matches!(error, ReifyError::ExecutionError(ref text) if text.contains("timed out"))
        );
    }
    for index in 0..LIMIT {
        assert!(
            server
                .store()
                .current(&CacheKey::from_target(&target(index)))
                .await
                .is_none()
        );
    }
    builder.release.add_permits(1);
    let mounted = server.mount(target(LIMIT)).await.unwrap();
    assert!(!mounted.cache_hit);
    assert_eq!(builder.calls.load(Ordering::SeqCst), LIMIT + 1);
}

struct FailingBuilder {
    invalid: bool,
    calls: AtomicUsize,
}
impl AppBuilder for FailingBuilder {
    fn build(
        &self,
        _target: Target,
    ) -> Pin<Box<dyn Future<Output = Result<CachedApp, ReifyError>> + Send + '_>> {
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.invalid {
                profile(target(WARM))
            } else {
                Err(ReifyError::ExecutionError("fixture failure".into()))
            }
        })
    }
}
#[tokio::test]
async fn builder_failures_and_invalid_output_return_their_admission() {
    for invalid in [false, true] {
        let builder = Arc::new(FailingBuilder {
            invalid,
            calls: AtomicUsize::new(0),
        });
        let server = ReifyServer::with_builder(builder.clone());
        for index in 0..LIMIT + 8 {
            assert!(matches!(
                server.mount(target(index)).await,
                Err(ReifyError::ExecutionError(_))
            ));
            assert!(
                server
                    .store()
                    .current(&CacheKey::from_target(&target(index)))
                    .await
                    .is_none()
            );
        }
        assert_eq!(builder.calls.load(Ordering::SeqCst), LIMIT + 8);
    }
}

#[tokio::test]
#[ignore = "opt-in release benchmark of warm HTTP bootstrap under cold saturation"]
async fn benchmark_warm_bootstrap_under_cold_saturation() {
    let (server, builder, mut entered) = fixture();
    let app = profile(target(WARM)).unwrap();
    server
        .store()
        .insert(CacheKey::from_target(&app.target), app)
        .await
        .unwrap();
    let warm = server.mount(target(WARM)).await.unwrap();
    let tasks = saturate(&server, &mut entered).await;
    assert!(matches!(
        server.mount(target(LIMIT)).await,
        Err(ReifyError::CapacityExceeded(_))
    ));
    assert_eq!(
        response(&server, WARM).await["result"]["structuredContent"]["mount"],
        warm.token
    );
    let router = server.router();
    let iterations = 10_000;
    let start = Instant::now();
    for id in 0..iterations {
        let result = router.clone().oneshot(bootstrap(WARM, id)).await.unwrap();
        assert_eq!(result.status(), StatusCode::OK);
        let bytes = to_bytes(result.into_body(), 1024 * 1024).await.unwrap();
        let result: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(result["id"], id);
        assert_eq!(result["result"]["isError"], false);
        assert_eq!(result["result"]["structuredContent"]["mount"], warm.token);
        assert_eq!(
            result["result"]["structuredContent"]["tools"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            result["result"]["structuredContent"]["tools"][0]["name"],
            "search_stories"
        );
    }
    let elapsed = start.elapsed();
    assert_eq!(builder.calls.load(Ordering::SeqCst), LIMIT);
    println!(
        "warm_bootstrap_ns_per_request={} iterations={iterations} held_builds={LIMIT} expected_rejections=1 errors=0",
        elapsed.as_nanos() / iterations as u128
    );
    finish(&builder, tasks).await;
}
