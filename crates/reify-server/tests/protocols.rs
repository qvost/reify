use axum::{
    Router,
    body::{Body, Bytes, to_bytes},
    response::IntoResponse,
    routing::post,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::{SinkExt, StreamExt};
use http::{HeaderMap, Request};
use reify_core::{
    ReifyError,
    domain::{AuthContext, CapturedFrame, CompiledTool, ResourceType, Target, grpc_web::Format},
    mcp::{ContentBlock, PROTOCOL_VERSION},
};
use reify_server::{AppBuilder, ReifyServer, proxy::UpstreamProxy, store::CachedApp};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    future::Future,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::net::TcpListener;
use tokio_tungstenite::{
    accept_hdr_async,
    tungstenite::{
        Message,
        handshake::server::{Request as WsRequest, Response as WsResponse},
    },
};
use tower::ServiceExt;

fn frame(base: &str, body: Value, response: Value) -> CapturedFrame {
    CapturedFrame {
        id: uuid::Uuid::new_v4(),
        url: format!("{base}/graphql").parse().unwrap(),
        method: "POST".into(),
        request_headers: HashMap::from([("content-type".into(), "application/json".into())]),
        request_body: Some(body),
        status_code: 200,
        response_headers: HashMap::from([("content-type".into(), "application/json".into())]),
        response_body: Some(response),
        timestamp: chrono::Utc::now(),
        resource_type: ResourceType::Fetch,
    }
}
fn synth(base: &str, frame: CapturedFrame) -> CompiledTool {
    reify_synth::SynthEngine::new()
        .synthesize(
            &Target::new(base, None).unwrap(),
            &[frame],
            &AuthContext::default(),
        )
        .unwrap()
        .tools
        .remove(0)
}
fn content(result: &reify_server::proxy::ProxyResponse) -> Value {
    match &result.result.content[0] {
        ContentBlock::Json { json } => json.clone(),
        other => panic!("expected JSON, got {other:?}"),
    }
}
fn grpc_response(format: Format, value: &Value, status: &str) -> Vec<u8> {
    let mut raw = format;
    raw.text = false;
    let mut bytes = raw.encode_request(value).unwrap();
    let trailer = format!("grpc-status: {status}\r\n");
    bytes.push(128);
    bytes.extend_from_slice(&(trailer.len() as u32).to_be_bytes());
    bytes.extend_from_slice(trailer.as_bytes());
    if format.text {
        bytes
            .chunks(7)
            .map(|part| STANDARD.encode(part))
            .collect::<String>()
            .into_bytes()
    } else {
        bytes
    }
}
struct StaticBuilder(CachedApp);
impl AppBuilder for StaticBuilder {
    fn build(
        &self,
        _: Target,
    ) -> Pin<Box<dyn Future<Output = Result<CachedApp, ReifyError>> + Send + '_>> {
        Box::pin(async { Ok(self.0.clone()) })
    }
}
async fn mounted(base: &str, tool: CompiledTool) -> (ReifyServer, String, String) {
    let name = tool.definition.name.clone();
    let target = Target::new(base, None).unwrap();
    let server = ReifyServer::with_builder(Arc::new(StaticBuilder(CachedApp {
        target: target.clone(),
        tools: vec![tool],
        auth: AuthContext::default(),
        created_at: Instant::now(),
        ttl: Duration::from_secs(60),
        rendered_document: None,
    })));
    let mount = server.mount(target).await.unwrap();
    (server, mount.token, name)
}
fn invocation(token: &str, name: &str, args: Value, stream: bool) -> Request<Body> {
    Request::post("/mcp").header("content-type","application/json").header("accept",if stream {"text/event-stream"} else {"application/json"}).header("mcp-protocol-version",PROTOCOL_VERSION).header("mcp-method","tools/call").header("mcp-name",name)
        .body(Body::from(json!({"jsonrpc":"2.0","id":"protocol-call","method":"tools/call","params":{"name":name,"arguments":args,"_meta":{"reify/mount":token,"io.modelcontextprotocol/protocolVersion":PROTOCOL_VERSION,"io.modelcontextprotocol/clientCapabilities":{}}}}).to_string())).unwrap()
}
fn events(bytes: &[u8]) -> Vec<Value> {
    String::from_utf8_lossy(bytes)
        .split("\n\n")
        .filter_map(|event| {
            event
                .lines()
                .find_map(|line| line.strip_prefix("data: "))
                .and_then(|data| serde_json::from_str(data).ok())
        })
        .collect()
}

#[tokio::test]
async fn grpc_web_binary_text_proto_json_and_mcp_structured_results() {
    for text in [false, true] {
        for json_mode in [false, true] {
            let format = Format {
                text,
                json: json_mode,
            };
            let calls = Arc::new(AtomicUsize::new(0));
            let called = calls.clone();
            let value = if json_mode {
                json!({"id":7,"active":true})
            } else {
                json!({"fields":[{"number":1,"wireType":0,"value":"18446744073709551615"},{"number":2,"wireType":2,"value":"AP+A"}]})
            };
            let expected = value.clone();
            let router = Router::new().route(
                "/catalog.BookService/GetBook",
                post(move |headers: HeaderMap, body: Bytes| {
                    let value = expected.clone();
                    let calls = called.clone();
                    async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        assert_eq!(headers["content-type"], format.content_type());
                        assert_eq!(headers["accept"], format.content_type());
                        assert_eq!(headers["x-grpc-web"], "1");
                        assert_eq!(format.decode_request(&body).unwrap(), value);
                        (
                            [
                                ("content-type", format.content_type()),
                                ("cache-control", "max-age=600"),
                            ],
                            grpc_response(format, &value, "0"),
                        )
                    }
                }),
            );
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let job = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
            let mut observed = frame(
                &base,
                value.clone(),
                json!({"messages":[value],"trailers":{"grpc-status":"0"}}),
            );
            observed.url = format!("{base}/catalog.BookService/GetBook")
                .parse()
                .unwrap();
            observed
                .request_headers
                .insert("content-type".into(), format.content_type().into());
            observed
                .response_headers
                .insert("content-type".into(), format.content_type().into());
            let tool = synth(&base, observed);
            let name = tool.definition.name.clone();
            let proxy = UpstreamProxy::new().unwrap();
            for _ in 0..2 {
                let result = proxy
                    .execute(&tool, &json!({"body":value}), &AuthContext::default())
                    .await
                    .unwrap();
                assert!(!result.result.is_error);
                assert_eq!(content(&result)["messages"], json!([value]));
                assert_eq!(result.cache_status.as_str(), "MISS");
            }
            let (server, token, _) = mounted(&base, tool).await;
            for stream in [false, true] {
                let response = server
                    .router()
                    .oneshot(invocation(&token, &name, json!({"body":value}), stream))
                    .await
                    .unwrap();
                assert_eq!(response.status(), 200);
                let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
                let result = if stream {
                    events(&bytes).last().unwrap()["result"].clone()
                } else {
                    serde_json::from_slice::<Value>(&bytes).unwrap()["result"].clone()
                };
                assert_eq!(result["isError"], false);
                if !stream {
                    assert_eq!(result["structuredContent"]["messages"], json!([value]));
                }
            }
            assert_eq!(calls.load(Ordering::SeqCst), 4);
            job.abort();
        }
    }
}

#[tokio::test]
async fn invalid_tool_arguments_return_safe_actionable_schema_hints() {
    let base = "http://example.test";
    let observed = reify_core::domain::CapturedFrame {
        id: uuid::Uuid::new_v4(),
        url: format!("{base}/api").parse().unwrap(),
        method: "POST".into(),
        request_headers: HashMap::from([("content-type".into(), "application/json".into())]),
        request_body: Some(json!({"query":"observed"})),
        status_code: 200,
        response_headers: HashMap::from([("content-type".into(), "application/json".into())]),
        response_body: Some(json!({"ok":true})),
        timestamp: chrono::Utc::now(),
        resource_type: reify_core::domain::ResourceType::Fetch,
    };
    let mut tool = reify_synth::SynthEngine::new()
        .synthesize(
            &reify_core::domain::Target::new(base, None).unwrap(),
            &[observed],
            &AuthContext::default(),
        )
        .unwrap()
        .tools
        .remove(0);
    tool.definition.input_schema = json!({
        "type":"object",
        "properties":{
            "query":{"type":"string"},
            "mode":{"type":"string","enum":["safe","strict","public","private","internal","preview","archived","legacy","future"]}
        },
        "required":["query"],
        "additionalProperties":false
    });
    let (server, token, name) = mounted(base, tool).await;
    let response = server
        .router()
        .oneshot(invocation(
            &token,
            &name,
            json!({"mode":"secret-raw-value","unexpected":"private-input"}),
            false,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), http::StatusCode::BAD_REQUEST);
    let body: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await.unwrap())
            .unwrap();
    assert_eq!(body["error"]["code"], -32602);
    let message = body["error"]["message"].as_str().unwrap();
    assert!(message.contains("missing required keys"));
    assert!(message.contains("unexpected key: unexpected"));
    assert!(message.contains("safe"));
    assert!(message.contains("strict"));
    assert!(!message.contains("future"));
    assert!(!message.contains("secret-raw-value"));
    assert!(!message.contains("private-input"));
    assert_eq!(body["error"]["data"]["hints"].as_array().unwrap().len(), 3);

    let response = server
        .router()
        .oneshot(invocation(
            &token,
            &name,
            json!({"query":42,"mode":"safe"}),
            false,
        ))
        .await
        .unwrap();
    let body: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await.unwrap())
            .unwrap();
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("$.query must be string")
    );
    assert!(!body["error"]["message"].as_str().unwrap().contains("42"));
}
#[tokio::test]
async fn grpc_status_compression_truncation_and_wrong_content_type_are_errors() {
    for case in [
        "status",
        "compressed",
        "truncated",
        "mime",
        "missing_status",
    ] {
        let f = Format {
            text: false,
            json: true,
        };
        let case = case.to_owned();
        let scenario = case.clone();
        let router = Router::new().route(
            "/graphql",
            post(move || {
                let case = scenario.clone();
                async move {
                    let (mime, body) = match case.as_str() {
                        "status" => (f.content_type(), grpc_response(f, &json!({"ok":true}), "7")),
                        "compressed" => (f.content_type(), vec![1, 0, 0, 0, 0]),
                        "truncated" => (f.content_type(), vec![0, 0, 0, 0, 5, b'{']),
                        "missing_status" => (
                            f.content_type(),
                            f.encode_request(&json!({"ok":true})).unwrap(),
                        ),
                        _ => ("text/html", b"oops".to_vec()),
                    };
                    ([("content-type", mime)], body)
                }
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let job = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let mut observed = frame(
            &base,
            json!({"id":1}),
            json!({"messages":[{"ok":true}],"trailers":{"grpc-status":"0"}}),
        );
        observed
            .request_headers
            .insert("content-type".into(), f.content_type().into());
        observed
            .response_headers
            .insert("content-type".into(), f.content_type().into());
        let tool = synth(&base, observed);
        let proxy = UpstreamProxy::new().unwrap();
        let result = proxy
            .execute(&tool, &json!({"body":{"id":2}}), &AuthContext::default())
            .await
            .unwrap();
        assert!(result.result.is_error, "{case}");
        if case == "status" {
            assert_eq!(content(&result)["trailers"]["grpc-status"], "7");
        }
        job.abort();
    }
}
#[tokio::test]
async fn introspection_tools_execute_typed_variables_and_validate_before_dispatch() {
    let calls = Arc::new(AtomicUsize::new(0));
    let called = calls.clone();
    let router=Router::new().route("/graphql",post(move |axum::Json(body):axum::Json<Value>|{let calls=called.clone();async move{
        calls.fetch_add(1,Ordering::SeqCst);assert_eq!(body["variables"],json!({"filter":{"query":"rust","statuses":["PUBLISHED"]}}));assert!(body["query"].as_str().unwrap().contains("searchBooks(filter: $filter"));
        axum::Json(json!({"data":{"searchBooks":[{"id":"7","title":"Rust","price":12.5,"status":"PUBLISHED"}]}}))
    }}));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let job = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let observed = frame(
        &base,
        json!({"query":"query IntrospectionQuery { __schema { types { name } } }"}),
        serde_json::from_str(include_str!(
            "../../../tests/fixtures/graphql-introspection.json"
        ))
        .unwrap(),
    );
    let tool = reify_synth::SynthEngine::new()
        .synthesize(
            &Target::new(&base, Some("search books".into())).unwrap(),
            &[observed],
            &AuthContext::default(),
        )
        .unwrap()
        .tools
        .into_iter()
        .find(|t| t.definition.name == "reify_query_search_books")
        .unwrap();
    let proxy = UpstreamProxy::new().unwrap();
    assert!(
        proxy
            .execute(
                &tool,
                &json!({"variables":{"filter":{"query":1}}}),
                &AuthContext::default()
            )
            .await
            .is_err()
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let (server, token, name) = mounted(&base, tool).await;
    let response = server
        .router()
        .oneshot(invocation(
            &token,
            &name,
            json!({"variables":{"filter":{"query":"rust","statuses":["PUBLISHED"]}}}),
            false,
        ))
        .await
        .unwrap();
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    let result: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        result["result"]["structuredContent"]["data"]["searchBooks"][0]["title"],
        "Rust"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    job.abort();
}
#[tokio::test]
async fn graphql_sse_decodes_split_events_and_completes_mcp_notifications() {
    let calls = Arc::new(AtomicUsize::new(0));
    let called = calls.clone();
    let router=Router::new().route("/graphql",post(move |headers:HeaderMap,axum::Json(body):axum::Json<Value>|{let calls=called.clone();async move{
        calls.fetch_add(1,Ordering::SeqCst);assert_eq!(headers["accept"],"text/event-stream");assert_eq!(body["variables"]["id"],"live");
        let chunks="event: next\ndata: {\"data\":{\"bookChanged\":{\"id\":\"café\"}}}\n\nevent: complete\n\n".as_bytes().chunks(3).map(|part|Ok::<_,std::io::Error>(Bytes::copy_from_slice(part))).collect::<Vec<_>>();
        ([("content-type","text/event-stream")],Body::from_stream(futures_util::stream::iter(chunks))).into_response()
    }}));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let job = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let mut observed = frame(
        &base,
        json!({"query":"subscription Changed($id:ID!) { bookChanged(id:$id) { id } }","operationName":"Changed","variables":{"id":"captured"}}),
        json!({"messages":[{"data":{"bookChanged":{"id":"7"}}}]}),
    );
    observed
        .response_headers
        .insert("x-reify-stream".into(), "sse".into());
    let tool = synth(&base, observed);
    let proxy = UpstreamProxy::new().unwrap();
    let result = proxy
        .execute(
            &tool,
            &json!({"variables":{"id":"live"}}),
            &AuthContext::default(),
        )
        .await
        .unwrap();
    assert!(!result.result.is_error);
    assert_eq!(
        content(&result)["messages"][0]["data"]["bookChanged"]["id"],
        "café"
    );
    let (server, token, name) = mounted(&base, tool).await;
    let response = server
        .router()
        .oneshot(invocation(
            &token,
            &name,
            json!({"variables":{"id":"live"}}),
            true,
        ))
        .await
        .unwrap();
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    let messages = events(&bytes);
    assert_eq!(messages[0]["method"], "notifications/message");
    assert_eq!(
        messages.last().unwrap()["result"]["structuredContent"]["messages"][0]["data"]["bookChanged"]
            ["id"],
        "café"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    job.abort();
}
#[allow(clippy::result_large_err)]
fn graphql_handshake(
    _: &WsRequest,
    mut response: WsResponse,
) -> Result<WsResponse, http::Response<Option<String>>> {
    response.headers_mut().insert(
        "sec-websocket-protocol",
        "graphql-transport-ws".parse().unwrap(),
    );
    Ok(response)
}
fn websocket_tool(base: &str) -> CompiledTool {
    let mut observed = frame(
        base,
        json!([{"type":"connection_init"},{"id":"captured","type":"subscribe","payload":{"query":"subscription Changes($id:ID!) { bookChanged(id:$id) { id } }","operationName":"Changes","variables":{"id":"captured-secret"}}}]),
        json!({"data":{"bookChanged":{"id":"7"}}}),
    );
    observed.url = format!("{}/graphql", base.replacen("http", "ws", 1))
        .parse()
        .unwrap();
    observed.method = "GET".into();
    observed.status_code = 101;
    observed.resource_type = ResourceType::WebSocket;
    observed.response_headers = HashMap::from([
        ("x-reify-stream".into(), "websocket".into()),
        (
            "x-reify-websocket-origin".into(),
            "https://example.com".into(),
        ),
        (
            "sec-websocket-protocol".into(),
            "graphql-transport-ws".into(),
        ),
    ]);
    synth(base, observed)
}
#[tokio::test]
async fn graphql_ws_waits_for_ack_handles_ping_and_returns_only_correlated_next() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let job = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut socket = accept_hdr_async(socket, graphql_handshake).await.unwrap();
        let init: Value =
            serde_json::from_str(&socket.next().await.unwrap().unwrap().into_text().unwrap())
                .unwrap();
        assert_eq!(
            init,
            json!({"type":"connection_init","payload":{"token":"explicit"}})
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(30), socket.next())
                .await
                .is_err()
        );
        socket
            .send(Message::Text(
                json!({"type":"ping","payload":{"nonce":7}}).to_string(),
            ))
            .await
            .unwrap();
        let pong: Value =
            serde_json::from_str(&socket.next().await.unwrap().unwrap().into_text().unwrap())
                .unwrap();
        assert_eq!(pong, json!({"type":"pong","payload":{"nonce":7}}));
        socket
            .send(Message::Text(json!({"type":"connection_ack"}).to_string()))
            .await
            .unwrap();
        let subscribe: Value =
            serde_json::from_str(&socket.next().await.unwrap().unwrap().into_text().unwrap())
                .unwrap();
        assert_eq!(subscribe["payload"]["variables"]["id"], "live");
        assert_eq!(subscribe["id"], "reify");
        socket.send(Message::Text(json!({"type":"next","id":"reify","payload":{"data":{"bookChanged":{"id":"live"}}}}).to_string())).await.unwrap();
        socket
            .send(Message::Text(
                json!({"type":"complete","id":"reify"}).to_string(),
            ))
            .await
            .unwrap();
        let _ = socket.next().await;
    });
    let result = tokio::time::timeout(
        Duration::from_secs(3),
        UpstreamProxy::new().unwrap().execute(
            &websocket_tool(&base),
            &json!({"variables":{"id":"live"},"connection":{"token":"explicit"}}),
            &AuthContext::default(),
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(!result.result.is_error, "{:?}", result.result.content);
    assert_eq!(
        content(&result),
        json!({"messages":[{"data":{"bookChanged":{"id":"live"}}}]})
    );
    job.await.unwrap();
}
#[tokio::test]
async fn graphql_ws_rejects_next_before_ack_wrong_ids_and_protocol_errors() {
    for reply in [
        json!({"type":"next","id":"reify","payload":{"data":{}}}),
        json!({"type":"error","id":"reify","payload":[{"message":"denied"}]}),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let job = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut socket = accept_hdr_async(socket, graphql_handshake).await.unwrap();
            let _ = socket.next().await;
            socket.send(Message::Text(reply.to_string())).await.unwrap();
            let _ = socket.next().await;
        });
        let result = UpstreamProxy::new()
            .unwrap()
            .execute(
                &websocket_tool(&base),
                &json!({"variables":{"id":"live"},"connection":{}}),
                &AuthContext::default(),
            )
            .await
            .unwrap();
        assert!(result.result.is_error);
        job.await.unwrap();
    }
}

#[tokio::test]
async fn graphql_ws_rejects_wrong_ids_duplicate_ack_and_close_before_complete() {
    for scenario in ["wrong_id", "duplicate_ack", "early_close"] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let job = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut socket = accept_hdr_async(socket, graphql_handshake).await.unwrap();
            let _ = socket.next().await;
            socket
                .send(Message::Text(json!({"type":"connection_ack"}).to_string()))
                .await
                .unwrap();
            let _ = socket.next().await;
            match scenario {
                "wrong_id"=>socket.send(Message::Text(json!({"type":"next","id":"someone-else","payload":{"data":{"bookChanged":{"id":"foreign"}}}}).to_string())).await.unwrap(),
                "duplicate_ack"=>socket.send(Message::Text(json!({"type":"connection_ack"}).to_string())).await.unwrap(),
                _=>socket.close(None).await.unwrap(),
            }
            let _ = socket.next().await;
        });
        let tool = websocket_tool(&base);
        let result = tokio::time::timeout(
            Duration::from_secs(3),
            UpstreamProxy::new().unwrap().execute(
                &tool,
                &json!({"variables":{"id":"live"},"connection":{}}),
                &AuthContext::default(),
            ),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(result.result.is_error, "{scenario}");
        job.await.unwrap();
    }
}
#[tokio::test]
async fn graphql_sse_incomplete_and_malformed_events_fail_the_call() {
    for bytes in [
        "event: next\ndata: {\"data\":null}\n\n",
        "event: next\ndata: oops\n\n",
        "event: complete\n\nevent: next\ndata: {\"data\":null}\n\n",
    ] {
        let router = Router::new().route(
            "/graphql",
            post(move || async move { ([("content-type", "text/event-stream")], bytes) }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let job = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let tool = synth(
            &base,
            frame(
                &base,
                json!({"query":"subscription Changed { bookChanged { id } }"}),
                json!({"data":{"bookChanged":{"id":"7"}}}),
            ),
        );
        let result = UpstreamProxy::new()
            .unwrap()
            .execute(&tool, &json!({"variables":{}}), &AuthContext::default())
            .await
            .unwrap();
        assert!(result.result.is_error);
        job.abort();
    }
}
#[tokio::test]
async fn graphql_sse_notifies_before_the_upstream_completes() {
    let release = Arc::new(tokio::sync::Notify::new());
    let upstream_release = release.clone();
    let router=Router::new().route("/graphql",post(move || {let release=upstream_release.clone();async move {
        let stream=futures_util::stream::unfold((0,release),|(index,release)| async move {
            match index {
                0=>Some((Ok::<_,std::io::Error>(Bytes::from_static(b"event: next\ndata: {\"data\":{\"bookChanged\":{\"id\":\"live\"}}}\n\n")),(1,release))),
                1=>{release.notified().await;Some((Ok(Bytes::from_static(b"event: complete\n\n")),(2,release)))},
                _=>None,
            }
        });
        ([("content-type","text/event-stream")],Body::from_stream(stream))
    }}));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let job = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let tool = synth(
        &base,
        frame(
            &base,
            json!({"query":"subscription Changed { bookChanged { id } }"}),
            json!({"data":{"bookChanged":{"id":"7"}}}),
        ),
    );
    let (server, token, name) = mounted(&base, tool).await;
    let response = server
        .router()
        .oneshot(invocation(&token, &name, json!({"variables":{}}), true))
        .await
        .unwrap();
    let mut chunks = response.into_body().into_data_stream();
    let first = tokio::time::timeout(Duration::from_secs(3), chunks.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(events(&first)[0]["method"], "notifications/message");
    release.notify_one();
    let mut rest = Vec::new();
    while let Some(chunk) = chunks.next().await {
        rest.extend_from_slice(&chunk.unwrap());
    }
    assert_eq!(
        events(&rest).last().unwrap()["result"]["structuredContent"]["messages"][0]["data"]["bookChanged"]
            ["id"],
        "live"
    );
    job.abort();
}

#[tokio::test]
async fn graphql_sse_rejects_json_messages_with_html_or_json_mime() {
    for mime in ["text/html", "application/json"] {
        let router = Router::new().route(
            "/graphql",
            post(move || async move {
                (
                    [("content-type", mime)],
                    r#"{"data":{"bookChanged":{"id":"7"}}}"#,
                )
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let job = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let tool = synth(
            &base,
            frame(
                &base,
                json!({"query":"subscription Changed { bookChanged { id } }"}),
                json!({"data":{"bookChanged":{"id":"7"}}}),
            ),
        );
        let (server, token, name) = mounted(&base, tool).await;
        for stream in [false, true] {
            let response = server
                .router()
                .oneshot(invocation(&token, &name, json!({"variables":{}}), stream))
                .await
                .unwrap();
            let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
            let result = if stream {
                let messages = events(&bytes);
                assert!(
                    !messages
                        .iter()
                        .any(|message| message["method"] == "notifications/message")
                );
                messages.last().unwrap()["result"].clone()
            } else {
                serde_json::from_slice::<Value>(&bytes).unwrap()["result"].clone()
            };
            assert_eq!(result["isError"], true, "{mime}: {result}");
        }
        job.abort();
    }
}
