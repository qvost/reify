#[path = "../../../test-support/environment.rs"]
mod environment;
use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::State,
    response::IntoResponse,
    routing::post,
};
use http::{Request, StatusCode};
use reify_core::{
    ReifyError,
    cache::CacheKey,
    domain::{AuthContext, CapturedFrame, ResourceType, Target},
    mcp::{ContentBlock, PROTOCOL_VERSION, SUPPORTED_PROTOCOL_VERSIONS},
};
use reify_server::{
    AppBuilder, ReifyServer,
    healing::{DriftEvent, SelfHealingCoordinator, detect},
    store::{CachedApp, ServerStore},
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    future::Future,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tower::ServiceExt;

struct FixtureBuilder {
    calls: AtomicUsize,
    fail: AtomicBool,
    delay: Duration,
}
impl FixtureBuilder {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicUsize::new(0),
            fail: AtomicBool::new(false),
            delay: Duration::from_millis(10),
        })
    }
}
fn fixture(target: Target, version: usize) -> CachedApp {
    let url = format!(
        "{}/api/items/123?q=observed",
        target.url.origin().ascii_serialization()
    );
    let frame = CapturedFrame {
        id: uuid::Uuid::new_v4(),
        url: url.parse().unwrap(),
        method: "POST".into(),
        request_headers: HashMap::new(),
        request_body: Some(json!({"enabled":true})),
        status_code: 200,
        response_headers: HashMap::new(),
        response_body: Some(json!({"items":[]})),
        timestamp: chrono::Utc::now(),
        resource_type: ResourceType::Fetch,
    };
    let auth = AuthContext {
        cookies: HashMap::from([("session".into(), "cookie-secret".into())]),
        authorization_header: Some("Bearer auth-secret".into()),
        csrf_tokens: HashMap::from([("x-csrf-token".into(), "csrf-secret".into())]),
        custom_headers: HashMap::from([("x-api-key".into(), "api-secret".into())]),
        ..Default::default()
    };
    let mut tools = reify_synth::SynthEngine::new()
        .synthesize(&target, &[frame], &auth)
        .unwrap()
        .tools;
    tools[0].definition.name = format!("items_v{version}");
    CachedApp {
        target,
        tools,
        auth,
        created_at: Instant::now(),
        ttl: Duration::from_secs(60),
        rendered_document: None,
    }
}
impl AppBuilder for FixtureBuilder {
    fn build(
        &self,
        target: Target,
    ) -> Pin<Box<dyn Future<Output = Result<CachedApp, ReifyError>> + Send + '_>> {
        Box::pin(async move {
            let version = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
            tokio::time::sleep(self.delay).await;
            if self.fail.load(Ordering::SeqCst) {
                Err(ReifyError::ExecutionError(
                    "fixture upstream unavailable".into(),
                ))
            } else {
                Ok(fixture(target, version))
            }
        })
    }
}
fn rpc(method: &str, mut params: Value) -> Value {
    params["_meta"]["io.modelcontextprotocol/protocolVersion"] = json!(PROTOCOL_VERSION);
    params["_meta"]["io.modelcontextprotocol/clientCapabilities"] = json!({});
    json!({"jsonrpc":"2.0","id":1,"method":method,"params":params})
}
fn request(value: &Value) -> Request<Body> {
    request_with_accept(value, "application/json, text/event-stream")
}
fn request_with_accept(value: &Value, accept: &str) -> Request<Body> {
    let mut builder = Request::post("/mcp")
        .header("Content-Type", "application/json")
        .header("Accept", accept)
        .header("MCP-Protocol-Version", PROTOCOL_VERSION)
        .header("Mcp-Method", value["method"].as_str().unwrap());
    if value["method"] == "tools/call" {
        builder = builder.header("Mcp-Name", value["params"]["name"].as_str().unwrap());
    }
    builder.body(Body::from(value.to_string())).unwrap()
}
async fn call(server: &ReifyServer, value: Value) -> (StatusCode, http::HeaderMap, Value) {
    let response = server.router().oneshot(request(&value)).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let body: Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 8 * 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    (status, headers, body)
}
async fn mount(server: &ReifyServer, url: &str) -> String {
    let (status, _, body) = call(
        server,
        rpc(
            "tools/call",
            json!({"name":"reify","arguments":{"url":url,"goal":"items"}}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["result"]["isError"], false, "{body}");
    body["result"]["structuredContent"]["mount"]
        .as_str()
        .unwrap()
        .to_owned()
}
#[tokio::test]
async fn test_initialize_and_tools_list() {
    let server = ReifyServer::with_builder(FixtureBuilder::new());
    for method in ["initialize", "server/discover", "tools/list"] {
        let (status, headers, body) = call(&server, rpc(method, json!({}))).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers["mcp-protocol-version"], PROTOCOL_VERSION);
        assert_eq!(headers["mcp-stream"], "false");
        assert_eq!(headers["cache-control"], "no-store");
        assert_eq!(
            body["result"]["_meta"]["io.modelcontextprotocol/serverInfo"]["name"],
            "reify"
        );
        if method == "initialize" {
            assert_eq!(body["result"]["protocolVersion"], PROTOCOL_VERSION);
        }
        if method == "tools/list" {
            assert_eq!(body["result"]["tools"].as_array().unwrap().len(), 2);
            assert_eq!(body["result"]["tools"][0]["name"], "reify");
            assert_eq!(body["result"]["tools"][1]["name"], "reify_call");
        }
    }
}

#[tokio::test]
async fn standard_initialize_negotiates_each_supported_protocol_revision() {
    let server = ReifyServer::with_builder(FixtureBuilder::new());
    for version in SUPPORTED_PROTOCOL_VERSIONS {
        let request = Request::post("/mcp")
            .header("content-type", "application/json")
            .header("accept", "application/json")
            .body(Body::from(
                json!({
                    "jsonrpc":"2.0",
                    "id":"initialize",
                    "method":"initialize",
                    "params":{
                        "protocolVersion":version,
                        "capabilities":{},
                        "clientInfo":{"name":"test-client","version":"1"}
                    }
                })
                .to_string(),
            ))
            .unwrap();
        let response = server.router().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()["mcp-protocol-version"], *version);
        let body: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await.unwrap())
                .unwrap();
        assert_eq!(body["result"]["protocolVersion"], *version);
    }

    let request = Request::post("/mcp")
        .header("content-type", "application/json")
        .header("accept", "application/json")
        .body(Body::from(
            json!({
                "jsonrpc":"2.0",
                "id":"initialize",
                "method":"initialize",
                "params":{"protocolVersion":"not-a-version","capabilities":{}}
            })
            .to_string(),
        ))
        .unwrap();
    let response = server.router().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await.unwrap())
            .unwrap();
    assert_eq!(body["error"]["code"], -32022);
    assert_eq!(
        body["error"]["data"]["supported"],
        json!(SUPPORTED_PROTOCOL_VERSIONS)
    );

    for version in SUPPORTED_PROTOCOL_VERSIONS {
        let request = Request::post("/mcp")
            .header("content-type", "application/json")
            .header("accept", "application/json")
            .header("mcp-protocol-version", *version)
            .header("mcp-method", "tools/list")
            .body(Body::from(
                json!({
                    "jsonrpc":"2.0",
                    "id":"list",
                    "method":"tools/list",
                    "params":{"_meta":{"io.modelcontextprotocol/protocolVersion":version}}
                })
                .to_string(),
            ))
            .unwrap();
        let response = server.router().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()["mcp-protocol-version"], *version);
    }
}
#[tokio::test]
async fn test_meta_tool_bootstrap() {
    let builder = FixtureBuilder::new();
    let server = ReifyServer::with_builder(builder.clone());
    let token = mount(&server, "http://example.test").await;
    let (_, _, body) = call(
        &server,
        rpc("tools/list", json!({"_meta":{"reify/mount":token}})),
    )
    .await;
    let tools = body["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 3);
    for value in tools {
        let tool: reify_core::mcp::ToolDefinition = serde_json::from_value(value.clone()).unwrap();
        tool.validate().unwrap();
    }
    assert_eq!(builder.calls.load(Ordering::SeqCst), 1);
    assert!(!body.to_string().contains("auth-secret"));
    // A different unscoped request does not inherit this mount.
    assert_eq!(
        call(&server, rpc("tools/list", json!({}))).await.2["result"]["tools"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}
#[tokio::test]
async fn test_cache_hit_reuses_compiled_app() {
    let builder = FixtureBuilder::new();
    let server = ReifyServer::with_builder(builder.clone());
    let expected = mount(&server, "http://example.test").await;
    // Warm in-process dispatch must reuse the compiled app.
    for _ in 0..5 {
        let token = mount(&server, "http://example.test").await;
        assert_eq!(token, expected);
    }
    assert_eq!(builder.calls.load(Ordering::SeqCst), 1);
}
#[tokio::test]
async fn simultaneous_cache_misses_compile_once() {
    let builder = FixtureBuilder::new();
    let server = ReifyServer::with_builder(builder.clone());
    let (a, b, c) = tokio::join!(
        mount(&server, "http://example.test"),
        mount(&server, "http://example.test"),
        mount(&server, "http://example.test")
    );
    assert_eq!(a, b);
    assert_eq!(b, c);
    assert_eq!(builder.calls.load(Ordering::SeqCst), 1);
}
#[derive(Clone)]
struct Upstream {
    status: Arc<AtomicUsize>,
    hits: Arc<AtomicUsize>,
    chunked: Arc<AtomicBool>,
}
async fn upstream(
    State(state): State<Upstream>,
    headers: http::HeaderMap,
    uri: http::Uri,
    Json(body): Json<Value>,
) -> axum::response::Response {
    let parsed = url::Url::parse(&format!("http://fixture.test{uri}")).unwrap();
    let query: HashMap<_, _> = parsed
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    state.hits.fetch_add(1, Ordering::SeqCst);
    assert_eq!(headers["authorization"], "Bearer auth-secret");
    assert_eq!(headers["cookie"], "session=cookie-secret");
    assert_eq!(headers["x-csrf-token"], "csrf-secret");
    assert_eq!(headers["x-api-key"], "api-secret");
    assert_eq!(query["q"], "hello & world");
    assert_eq!(body, json!({"enabled":false}));
    let status = StatusCode::from_u16(state.status.load(Ordering::SeqCst) as u16).unwrap();
    if state.chunked.load(Ordering::SeqCst) {
        let chunks = [
            axum::body::Bytes::from_static(b"{\"items\":"),
            axum::body::Bytes::from_static(b"[1,2]}"),
        ];
        let body = Body::from_stream(futures_util::stream::unfold(
            (chunks, 0usize),
            |(chunks, index)| async move {
                if index >= chunks.len() {
                    return None;
                }
                if index > 0 {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                Some((
                    Ok::<_, std::convert::Infallible>(chunks[index].clone()),
                    (chunks, index + 1),
                ))
            },
        ));
        (status, body).into_response()
    } else {
        (status, Json(json!({"items":[1,2]}))).into_response()
    }
}
async fn upstream_server() -> Option<(String, Upstream, tokio::task::JoinHandle<()>)> {
    let state = Upstream {
        status: Arc::new(AtomicUsize::new(200)),
        hits: Arc::new(AtomicUsize::new(0)),
        chunked: Arc::new(AtomicBool::new(false)),
    };
    let listener = environment::loopback_listener().await?;
    let url = format!("http://{}", listener.local_addr().unwrap());
    let router = Router::new()
        .route("/api/items/{item_id}", post(upstream))
        .with_state(state.clone());
    let job = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    Some((url, state, job))
}
fn invocation(token: &str, name: &str) -> Value {
    rpc(
        "tools/call",
        json!({"name":name,"arguments":{"item_id":"456","q":"hello & world","body":{"enabled":false}},"_meta":{"reify/mount":token}}),
    )
}
#[tokio::test]
async fn test_tool_execution_proxy() {
    let Some((url, state, job)) = upstream_server().await else {
        return;
    };
    let server = ReifyServer::with_builder(FixtureBuilder::new());
    let token = mount(&server, &url).await;
    let (status, headers, body) = call(&server, invocation(&token, "items_v1")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["result"]["isError"], false);
    assert_eq!(headers["mcp-ttl-ms"], "0");
    let data: Value =
        serde_json::from_str(body["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(data["items"], json!([1, 2]));
    assert_eq!(state.hits.load(Ordering::SeqCst), 1);
    job.abort();
}
#[tokio::test]
async fn test_tool_execution_sse_streaming() {
    let Some((url, state, job)) = upstream_server().await else {
        return;
    };
    let server = ReifyServer::with_builder(FixtureBuilder::new());
    let token = mount(&server, &url).await;
    state.chunked.store(true, Ordering::SeqCst);
    let response = server
        .router()
        .oneshot(request_with_accept(
            &invocation(&token, "items_v1"),
            "text/event-stream, application/json;q=0.8",
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()["content-type"],
        "text/event-stream; charset=utf-8"
    );
    assert_eq!(response.headers()["cache-control"], "no-cache");
    assert_eq!(response.headers()["connection"], "keep-alive");
    assert_eq!(response.headers()["x-accel-buffering"], "no");
    let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    let body = String::from_utf8(bytes.to_vec())
        .unwrap()
        .replace("\r\n", "\n");
    let messages: Vec<Value> = body
        .split("\n\n")
        .filter_map(|event| {
            let event_name = event
                .lines()
                .find_map(|line| line.strip_prefix("event: "))?;
            if event_name != "message" {
                return None;
            }
            let data = event.lines().find_map(|line| line.strip_prefix("data: "))?;
            serde_json::from_str(data).ok()
        })
        .collect();
    assert!(
        messages
            .iter()
            .filter(|message| {
                message["method"] == "notifications/message"
                    && message["params"]["data"]["chunk"].is_string()
            })
            .count()
            >= 2
    );
    let final_response = messages
        .iter()
        .find(|message| message["id"] == 1 && message["result"].is_object())
        .expect("SSE final JSON-RPC response");
    assert_eq!(final_response["jsonrpc"], "2.0");
    assert_eq!(final_response["result"]["isError"], false);
    let data: Value = serde_json::from_str(
        final_response["result"]["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(data["items"], json!([1, 2]));
    assert_eq!(state.hits.load(Ordering::SeqCst), 1);
    job.abort();
}

#[tokio::test]
async fn test_tool_execution_sse_unicode_is_progressive_before_eof() {
    use futures_util::StreamExt;

    fn messages(bytes: &[u8]) -> Vec<Value> {
        std::str::from_utf8(bytes)
            .unwrap()
            .split("\n\n")
            .filter_map(|event| event.lines().find_map(|line| line.strip_prefix("data: ")))
            .map(|data| serde_json::from_str(data).unwrap())
            .collect()
    }

    let release = Arc::new(tokio::sync::Notify::new());
    let upstream_release = Arc::clone(&release);
    let upstream = Router::new().route(
        "/text",
        post(move || {
            let release = Arc::clone(&upstream_release);
            async move {
                Body::from_stream(futures_util::stream::unfold(
                    (0, release),
                    |(index, release)| async move {
                        let bytes = match index {
                            0 => bytes::Bytes::from_static(b"A\xc2\xa2\xe0\xa4\xb9\xf0\x9f"),
                            1 => {
                                release.notified().await;
                                bytes::Bytes::from_static(b"\x98\x80B")
                            }
                            _ => return None,
                        };
                        Some((
                            Ok::<_, std::convert::Infallible>(bytes),
                            (index + 1, release),
                        ))
                    },
                ))
            }
        }),
    );
    let Some(listener) = environment::loopback_listener().await else {
        return;
    };
    let url = format!("http://{}/text", listener.local_addr().unwrap());
    let job = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
    let tool: reify_core::domain::CompiledTool = serde_json::from_value(json!({
        "is_mutation":true,
        "definition":{
            "name":"unicode_text", "description":"Unicode text fixture.",
            "inputSchema":{"type":"object","properties":{},"additionalProperties":false}
        },
        "execution":{
            "upstream_url_template":url, "http_method":"POST",
            "query_param_mappings":{}, "body_template":null, "required_auth_keys":[]
        }
    }))
    .unwrap();
    let server = ReifyServer::with_builder(FixtureBuilder::new());
    let target = Target::new(&url, None).unwrap();
    server
        .store()
        .insert(
            CacheKey::from_target(&target),
            CachedApp {
                target: target.clone(),
                tools: vec![tool],
                auth: AuthContext::default(),
                created_at: Instant::now(),
                ttl: Duration::from_secs(60),
                rendered_document: None,
            },
        )
        .await
        .unwrap();
    let token = server.mount(target).await.unwrap().token;
    let response = server
        .router()
        .oneshot(request_with_accept(
            &rpc(
                "tools/call",
                json!({
                    "name":"unicode_text", "arguments":{}, "_meta":{"reify/mount":token}
                }),
            ),
            "text/event-stream",
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let mut chunks = response.into_body().into_data_stream();
    let mut wire = Vec::new();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            wire.extend_from_slice(&chunks.next().await.unwrap().unwrap());
            if wire.ends_with(b"\n\n") {
                let received = messages(&wire);
                assert!(
                    received
                        .iter()
                        .all(|message| message["method"] == "notifications/message")
                );
                let text: String = received
                    .iter()
                    .map(|message| message["params"]["data"]["chunk"].as_str().unwrap())
                    .collect();
                assert!(
                    "A¢ह".starts_with(&text),
                    "unexpected progressive text: {text}"
                );
                if text == "A¢ह" {
                    break;
                }
            }
        }
    })
    .await
    .unwrap();
    let first = messages(&wire);
    assert!(
        first
            .iter()
            .all(|message| message["method"] == "notifications/message")
    );
    assert_eq!(
        first
            .iter()
            .map(|message| message["params"]["data"]["chunk"].as_str().unwrap())
            .collect::<String>(),
        "A¢ह"
    );
    release.notify_one();
    tokio::time::timeout(Duration::from_secs(3), async {
        while let Some(chunk) = chunks.next().await {
            wire.extend_from_slice(&chunk.unwrap());
        }
    })
    .await
    .unwrap();
    let messages = messages(&wire);
    let (terminal, notifications) = messages.split_last().unwrap();
    let mut previous = 0;
    let progressive: String = notifications
        .iter()
        .map(|message| {
            assert_eq!(message["method"], "notifications/message");
            let data = &message["params"]["data"];
            let index = data["index"].as_u64().unwrap();
            assert!(index > previous);
            previous = index;
            data["chunk"].as_str().unwrap()
        })
        .collect();
    assert_eq!(progressive, "A¢ह😀B");
    assert_eq!(terminal["id"], 1);
    assert_eq!(terminal["result"]["isError"], false);
    assert_eq!(
        terminal["result"]["content"][0]["text"],
        "<untrusted-upstream-content>\nA¢ह😀B\n</untrusted-upstream-content>"
    );
    assert_eq!(
        messages
            .iter()
            .filter(|message| message.get("result").is_some())
            .count(),
        1
    );
    job.abort();
}

#[tokio::test]
async fn test_content_negotiation_json_backward_compatibility() {
    let Some((url, state, job)) = upstream_server().await else {
        return;
    };
    let server = ReifyServer::with_builder(FixtureBuilder::new());
    let token = mount(&server, &url).await;
    let response = server
        .router()
        .oneshot(request_with_accept(
            &invocation(&token, "items_v1"),
            "application/json, text/event-stream;q=0.5",
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["content-type"], "application/json");
    let body: Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 8 * 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(body["jsonrpc"], "2.0");
    assert_eq!(body["id"], 1);
    assert_eq!(body["result"]["isError"], false);
    let data: Value =
        serde_json::from_str(body["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(data["items"], json!([1, 2]));
    let (status, _, default_body) = call(&server, invocation(&token, "items_v1")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, default_body);
    assert_eq!(state.hits.load(Ordering::SeqCst), 2);
    job.abort();
}
#[tokio::test]
async fn test_drift_detection_and_self_healing() {
    let Some((url, state, job)) = upstream_server().await else {
        return;
    };
    state.status.store(401, Ordering::SeqCst);
    let builder = FixtureBuilder::new();
    let server = ReifyServer::with_builder(builder.clone());
    let token = mount(&server, &url).await;
    let (_, _, body) = call(&server, invocation(&token, "items_v1")).await;
    assert_eq!(body["result"]["isError"], true);
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let (_, _, body) = call(
                &server,
                rpc("tools/list", json!({"_meta":{"reify/mount":token}})),
            )
            .await;
            if body["result"]["tools"][2]["name"] == "items_v2" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(builder.calls.load(Ordering::SeqCst), 2);
    state.status.store(404, Ordering::SeqCst);
    let (_, _, body) = call(&server, invocation(&token, "items_v2")).await;
    assert_eq!(body["result"]["isError"], true);
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(builder.calls.load(Ordering::SeqCst), 2);
    job.abort();
}
#[tokio::test]
async fn store_expiry_and_generation_compare_swap() {
    let store = ServerStore::new();
    let target = Target::new("https://example.test", None).unwrap();
    let key = CacheKey::from_target(&target);
    store.insert(key, fixture(target.clone(), 1)).await.unwrap();
    let old = store.snapshot(&key).await.unwrap();
    store.insert(key, fixture(target.clone(), 2)).await.unwrap();
    assert!(
        !store
            .replace_if_current(key, &old, fixture(target.clone(), 3))
            .await
            .unwrap()
    );
    store.invalidate(&key).await;
    assert!(
        !store
            .replace_if_current(key, &old, fixture(target.clone(), 3))
            .await
            .unwrap()
    );
    let mut expired = fixture(target, 4);
    expired.ttl = Duration::ZERO;
    store.insert(key, expired).await.unwrap();
    assert!(store.get(&key).await.is_none());
}
#[tokio::test]
async fn failed_healing_keeps_previous_generation_and_coalesces_events() {
    let builder = FixtureBuilder::new();
    builder.fail.store(true, Ordering::SeqCst);
    let store = ServerStore::new();
    let target = Target::new("https://example.test", None).unwrap();
    let key = CacheKey::from_target(&target);
    store.insert(key, fixture(target, 1)).await.unwrap();
    let old = store.current(&key).await.unwrap();
    let healing =
        SelfHealingCoordinator::new(store.clone(), builder.clone(), Duration::from_secs(30));
    for _ in 0..10 {
        assert!(healing.submit(DriftEvent::AuthDrift { key, status: 401 }));
    }
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(builder.calls.load(Ordering::SeqCst), 1);
    assert!(Arc::ptr_eq(&old, &store.current(&key).await.unwrap()));
}
#[test]
fn drift_classification_ignores_business_validation() {
    let key = CacheKey::from_target(&Target::new("https://example.test", None).unwrap());
    assert!(matches!(
        detect(key, 401, &[]),
        Some(DriftEvent::AuthDrift { .. })
    ));
    assert!(matches!(
        detect(key, 404, &[]),
        Some(DriftEvent::SchemaDrift { .. })
    ));
    assert!(
        detect(
            key,
            400,
            &[ContentBlock::Text {
                text: "unknown field: flight_id".into()
            }]
        )
        .is_some()
    );
    assert!(
        detect(
            key,
            400,
            &[ContentBlock::Text {
                text: "insufficient funds".into()
            }]
        )
        .is_none()
    );
    assert!(detect(key, 500, &[]).is_none());
}
#[tokio::test]
async fn malformed_requests_origins_and_headers_are_rejected() {
    let server = ReifyServer::with_builder(FixtureBuilder::new());
    let value = rpc("tools/list", json!({}));
    let mut req = request(&value);
    req.headers_mut().insert(
        "origin",
        http::HeaderValue::from_static("https://evil.test"),
    );
    assert_eq!(
        server.router().oneshot(req).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    let mut req = request(&value);
    req.headers_mut()
        .insert("mcp-method", http::HeaderValue::from_static("tools/call"));
    let response = server.router().oneshot(req).await.unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(body["error"]["code"], -32020);
    let mut req = request(&value);
    *req.body_mut() = Body::from("{");
    let response = server.router().oneshot(req).await.unwrap();
    let body: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(body["error"]["code"], -32700);
    assert_eq!(body["id"], Value::Null);
    assert_eq!(
        call(&server, rpc("unknown", json!({}))).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        call(
            &server,
            rpc("tools/list", json!({"_meta":{"reify/mount":"missing"}}))
        )
        .await
        .2["error"]["code"],
        -32602
    );
}

#[tokio::test]
async fn schema_404_rebuilds_without_retrying_the_upstream_mutation() {
    let Some((url, state, job)) = upstream_server().await else {
        return;
    };
    state.status.store(404, Ordering::SeqCst);
    let builder = FixtureBuilder::new();
    let server = ReifyServer::with_builder(builder.clone());
    let token = mount(&server, &url).await;
    assert_eq!(
        call(&server, invocation(&token, "items_v1")).await.2["result"]["isError"],
        true
    );
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let (_, _, body) = call(
                &server,
                rpc("tools/list", json!({"_meta":{"reify/mount":token}})),
            )
            .await;
            if body["result"]["tools"][2]["name"] == "items_v2" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(state.hits.load(Ordering::SeqCst), 1);
    assert_eq!(builder.calls.load(Ordering::SeqCst), 2);
    job.abort();
}
#[tokio::test]
async fn invalid_arguments_and_missing_mount_never_touch_upstream() {
    let Some((url, state, job)) = upstream_server().await else {
        return;
    };
    let server = ReifyServer::with_builder(FixtureBuilder::new());
    let token = mount(&server, &url).await;
    let mut invalid = invocation(&token, "items_v1");
    invalid["params"]["arguments"]["body"]["enabled"] = json!("not boolean");
    assert_eq!(call(&server, invalid).await.2["error"]["code"], -32602);
    assert_eq!(
        call(&server, invocation("unknown", "items_v1")).await.2["error"]["code"],
        -32602
    );
    assert_eq!(state.hits.load(Ordering::SeqCst), 0);
    job.abort();
}
#[tokio::test]
async fn expired_credentials_never_read_as_fresh() {
    let target = Target::new("https://example.test", None).unwrap();
    let key = CacheKey::from_target(&target);
    let mut app = fixture(target, 1);
    app.auth.expires_at = Some(chrono::Utc::now() - chrono::Duration::seconds(1));
    let store = ServerStore::new();
    store.insert(key, app).await.unwrap();
    assert!(store.snapshot(&key).await.is_none());
}

#[tokio::test]
async fn static_mount_header_lists_scoped_tools_without_custom_client_metadata() {
    let server = ReifyServer::with_builder(FixtureBuilder::new());
    let token = mount(&server, "http://example.test").await;
    let value = rpc("tools/list", json!({}));
    let mut request = request(&value);
    request
        .headers_mut()
        .insert("reify-mount", http::HeaderValue::from_str(&token).unwrap());
    let response = server.router().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await.unwrap())
            .unwrap();
    assert_eq!(body["result"]["tools"].as_array().unwrap().len(), 3);
}

#[tokio::test]
async fn prepared_generation_is_reused_replaced_and_never_retains_arguments() {
    let store = ServerStore::new();
    let target = Target::new("https://example.test", None).unwrap();
    let key = CacheKey::from_target(&target);
    store.insert(key, fixture(target.clone(), 1)).await.unwrap();
    let first = store.prepared(&key).await.unwrap().unwrap();
    let second = store.prepared(&key).await.unwrap().unwrap();
    assert!(Arc::ptr_eq(&first, &second));
    let args = json!({"item_id":"1","q":"one","body":{"enabled":false}});
    let rendered = first.renderer(0).unwrap().render(&args).unwrap();
    assert!(rendered.url.query().unwrap().contains("one"));
    let args = json!({"item_id":"2","q":"two","body":{"enabled":true}});
    let rendered = first.renderer(0).unwrap().render(&args).unwrap();
    assert!(rendered.url.query().unwrap().contains("two"));
    store.insert(key, fixture(target.clone(), 2)).await.unwrap();
    let updated = store.prepared(&key).await.unwrap().unwrap();
    assert!(!Arc::ptr_eq(&first, &updated));
    assert_eq!(first.app.tools[0].definition.name, "items_v1");
    assert_eq!(updated.app.tools[0].definition.name, "items_v2");
    assert!(
        !store
            .replace_if_current(key, &first.app, fixture(target, 3))
            .await
            .unwrap()
    );
    store.invalidate(&key).await;
    assert!(store.prepared(&key).await.unwrap().is_none());
}
#[tokio::test]
async fn prepared_argument_validation_rejects_before_any_network_access() {
    let server = ReifyServer::with_builder(FixtureBuilder::new());
    let token = mount(&server, "http://example.test").await;
    let invalid = rpc(
        "tools/call",
        json!({"name":"items_v1","arguments":{"item_id":"1","q":"a","body":{"enabled":"wrong"}},"_meta":{"reify/mount":token}}),
    );
    assert_eq!(call(&server, invalid).await.2["error"]["code"], -32602);
}
