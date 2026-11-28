use axum::{
    body::{Body, to_bytes},
    response::IntoResponse,
};
use futures_util::{SinkExt, StreamExt};
use http::{Request, StatusCode};
use reify_core::{
    ReifyError,
    cache::CacheKey,
    domain::{AuthContext, CapturedFrame, CompiledTool, ResourceType, Target, ToolKind},
    mcp::{ContentBlock, PROTOCOL_VERSION},
};
use reify_server::{AppBuilder, ReifyServer, proxy::UpstreamProxy, store::CachedApp};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    future::Future,
    pin::Pin,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{net::TcpListener, sync::oneshot};
use tokio_tungstenite::{
    accept_hdr_async,
    tungstenite::{
        Message,
        handshake::server::{Request as WsRequest, Response as WsResponse},
    },
};
use tower::ServiceExt;

fn auth() -> AuthContext {
    AuthContext {
        authorization_header: Some("Bearer explicit-secret".into()),
        cookies: HashMap::from([("session".into(), "cookie-secret".into())]),
        ..Default::default()
    }
}
fn tool(base: &str, with_body: bool) -> CompiledTool {
    let target = Target::new(base, None).unwrap();
    let url = base.replacen("http", "ws", 1);
    let frame = CapturedFrame {
        id: uuid::Uuid::new_v4(),
        url: format!("{url}/events/123?topic=observed-secret")
            .parse()
            .unwrap(),
        method: "GET".into(),
        request_headers: HashMap::new(),
        request_body: with_body.then(|| json!([{"op":"subscribe","channel":"captured-secret"}])),
        status_code: 101,
        response_headers: HashMap::from([
            ("x-reify-stream".into(), "websocket".into()),
            (
                "x-reify-websocket-origin".into(),
                "https://app.example.com".into(),
            ),
            ("sec-websocket-protocol".into(), "reify.json".into()),
        ]),
        response_body: Some(json!({"sequence":1,"payload":{"symbol":"captured-secret"}})),
        timestamp: chrono::Utc::now(),
        resource_type: ResourceType::WebSocket,
    };
    reify_synth::SynthEngine::new()
        .synthesize(&target, &[frame], &auth())
        .unwrap()
        .tools
        .remove(0)
}
fn arguments(with_body: bool) -> Value {
    let mut args = json!({"event_id":"7", "topic":"live"});
    if with_body {
        args["body"] = json!([{"op":"subscribe","channel":"explicit"}]);
    }
    args
}
#[allow(clippy::result_large_err)] // Required by tungstenite's handshake callback trait.
fn handshake(
    request: &WsRequest,
    mut response: WsResponse,
) -> Result<WsResponse, http::Response<Option<String>>> {
    assert_eq!(request.version(), http::Version::HTTP_11);
    assert_eq!(request.uri().to_string(), "/events/7?topic=live");
    assert_eq!(request.headers()["origin"], "https://app.example.com");
    assert_eq!(request.headers()["authorization"], "Bearer explicit-secret");
    assert_eq!(request.headers()["cookie"], "session=cookie-secret");
    assert_eq!(request.headers()["sec-websocket-protocol"], "reify.json");
    response
        .headers_mut()
        .insert("sec-websocket-protocol", "reify.json".parse().unwrap());
    Ok(response)
}

#[tokio::test]
async fn synthesized_websocket_replays_only_explicit_json_and_never_caches_subscriptions() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        for _ in 0..2 {
            let (socket, _) = listener.accept().await.unwrap();
            let mut socket = accept_hdr_async(socket, handshake).await.unwrap();
            let message = socket.next().await.unwrap().unwrap().into_text().unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(&message).unwrap(),
                json!({"op":"subscribe","channel":"explicit"})
            );
            socket.send(Message::Ping(vec![1, 2, 3])).await.unwrap();
            socket
                .send(Message::Text(
                    json!({"sequence":2,"payload":{"symbol":"live"}}).to_string(),
                ))
                .await
                .unwrap();
            // The client must acknowledge ping even while collecting a buffered result.
            assert_eq!(
                socket.next().await.unwrap().unwrap(),
                Message::Pong(vec![1, 2, 3])
            );
            socket
                .send(Message::Text(
                    json!({"sequence":3,"payload":{"symbol":"live"}}).to_string(),
                ))
                .await
                .unwrap();
            socket.close(None).await.unwrap();
        }
    });
    let tool = tool(&base, true);
    assert_eq!(tool.execution_mode, ToolKind::WebSocketSubscription);
    let published = tool.definition.to_mcp_value().unwrap();
    assert_eq!(published["annotations"]["readOnlyHint"], false);
    assert_eq!(published["annotations"]["destructiveHint"], true);
    for secret in [
        "captured-secret",
        "observed-secret",
        "explicit-secret",
        "cookie-secret",
    ] {
        assert!(!published.to_string().contains(secret));
    }
    let proxy = UpstreamProxy::new().unwrap();
    for _ in 0..2 {
        let response = tokio::time::timeout(
            Duration::from_secs(3),
            proxy.execute(&tool, &arguments(true), &auth()),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(!response.result.is_error, "{:?}", response.result.content);
        assert_eq!(response.cache_status.as_str(), "MISS");
        assert_eq!(
            response.result.content,
            vec![ContentBlock::Json {
                json: json!({"messages":[
                    {"sequence":2,"payload":{"symbol":"live"}}, {"sequence":3,"payload":{"symbol":"live"}}
                ]})
            }]
        );
    }
    task.await.unwrap();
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
        auth: auth(),
        created_at: Instant::now(),
        ttl: Duration::from_secs(60),
        rendered_document: None,
    })));
    let mount = server.mount(target.clone()).await.unwrap();
    assert_eq!(mount.key, CacheKey::from_target(&target));
    (server, mount.token, name)
}
fn invocation(token: &str, name: &str, accept: &str, args: Value) -> Request<Body> {
    let body = json!({"jsonrpc":"2.0","id":"socket-call","method":"tools/call","params":{
        "name":name,"arguments":args,"_meta":{"reify/mount":token,
        "io.modelcontextprotocol/protocolVersion":PROTOCOL_VERSION,"io.modelcontextprotocol/clientCapabilities":{}}
    }});
    Request::post("/mcp")
        .header("content-type", "application/json")
        .header("accept", accept)
        .header("mcp-protocol-version", PROTOCOL_VERSION)
        .header("mcp-method", "tools/call")
        .header("mcp-name", name)
        .body(Body::from(body.to_string()))
        .unwrap()
}
fn sse_messages(bytes: &[u8]) -> Vec<Value> {
    String::from_utf8_lossy(bytes)
        .replace("\r\n", "\n")
        .split("\n\n")
        .filter_map(|event| {
            event
                .lines()
                .find_map(|line| line.strip_prefix("data: "))
                .and_then(|json| serde_json::from_str(json).ok())
        })
        .collect()
}

#[tokio::test]
async fn mcp_websocket_notifies_before_close_and_completes_with_structured_output() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let (release, wait) = oneshot::channel();
    let task = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut socket = accept_hdr_async(socket, handshake).await.unwrap();
        socket
            .send(Message::Text(
                json!({"sequence":2,"payload":{"symbol":"live"}}).to_string(),
            ))
            .await
            .unwrap();
        wait.await.unwrap();
        socket.close(None).await.unwrap();
    });
    let (server, token, name) = mounted(&base, tool(&base, false)).await;
    let response = server
        .router()
        .oneshot(invocation(
            &token,
            &name,
            "text/event-stream",
            arguments(false),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()["content-type"],
        "text/event-stream; charset=utf-8"
    );
    assert_eq!(response.headers()["mcp-ttl-ms"], "0");
    let mut body = response.into_body().into_data_stream();
    let first = tokio::time::timeout(Duration::from_secs(3), body.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let notifications = sse_messages(&first);
    assert_eq!(notifications[0]["method"], "notifications/message");
    assert_eq!(
        notifications[0]["params"]["data"]["message"],
        json!({"sequence":2,"payload":{"symbol":"live"}})
    );
    release.send(()).unwrap();
    let mut remaining = Vec::new();
    while let Some(chunk) = body.next().await {
        remaining.extend_from_slice(&chunk.unwrap());
    }
    let messages = sse_messages(&remaining);
    let final_message = messages.last().unwrap();
    assert_eq!(final_message["id"], "socket-call");
    assert_eq!(final_message["result"]["isError"], false);
    assert_eq!(
        final_message["result"]["structuredContent"],
        json!({"messages":[{"sequence":2,"payload":{"symbol":"live"}}]})
    );
    task.await.unwrap();
}

#[tokio::test]
async fn mcp_json_subscription_returns_the_same_structured_message_envelope() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut socket = accept_hdr_async(socket, handshake).await.unwrap();
        socket
            .send(Message::Text(
                json!({"sequence":5,"payload":{"symbol":"live"}}).to_string(),
            ))
            .await
            .unwrap();
        socket.close(None).await.unwrap();
    });
    let (server, token, name) = mounted(&base, tool(&base, false)).await;
    let response = server
        .router()
        .oneshot(invocation(
            &token,
            &name,
            "application/json",
            arguments(false),
        ))
        .await
        .unwrap();
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    let result: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(result["result"]["isError"], false, "{result}");
    assert_eq!(
        result["result"]["structuredContent"],
        json!({"messages":[{"sequence":5,"payload":{"symbol":"live"}}]})
    );
    task.await.unwrap();
}

#[tokio::test]
async fn malformed_binary_changed_oversized_and_excessive_websocket_messages_fail_boundedly() {
    use reify_core::domain::WebSocketSpec;
    use tokio_tungstenite::tungstenite::protocol::{CloseFrame, frame::coding::CloseCode};
    let valid = || Message::Text(json!({"sequence":1,"payload":{"symbol":"live"}}).to_string());
    let cases = [
        ("malformed", vec![valid(), Message::Text("{invalid".into())]),
        ("binary", vec![Message::Binary(vec![1,2,3])]),
        ("schema drift", vec![Message::Text(json!({"sequence":"wrong-type","payload":{"symbol":"live"}}).to_string())]),
        ("oversized", vec![Message::Text(json!({"sequence":1,"payload":{"symbol":"x".repeat(WebSocketSpec::MAX_MESSAGE_BYTES)}}).to_string())]),
        ("too many messages", (0..=WebSocketSpec::MAX_MESSAGES).map(|_|valid()).collect()),
        ("total bytes", (0..71).map(|_|Message::Text(json!({"sequence":1,"payload":{"symbol":"x".repeat(60_000)}}).to_string())).collect()),
        ("control flood", (0..1025).map(|_|Message::Pong(vec![])).collect()),
        ("abnormal close", vec![Message::Close(Some(CloseFrame{code:CloseCode::Error,reason:"private server reason".into()}))]),
    ];
    for (case, messages) in cases {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut socket = accept_hdr_async(socket, handshake).await.unwrap();
            for message in messages {
                if socket.send(message).await.is_err() {
                    return;
                }
            }
            let _ = socket.close(None).await;
        });
        let response = tokio::time::timeout(
            Duration::from_secs(3),
            UpstreamProxy::new()
                .unwrap()
                .execute(&tool(&base, false), &arguments(false), &auth()),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(response.result.is_error, "{case}");
        assert_eq!(response.result.content.len(), 1);
        assert!(
            !serde_json::to_string(&response.result)
                .unwrap()
                .contains("private server reason")
        );
        task.await.unwrap();
    }
}

#[tokio::test]
async fn invalid_arguments_credentials_and_initialization_limits_fail_before_connecting() {
    use reify_core::domain::WebSocketSpec;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let tool = tool(&base, true);
    let proxy = UpstreamProxy::new().unwrap();
    for args in [
        json!({}),
        json!({"event_id":"7","topic":"live","body":[]}),
        json!({"event_id":"7","topic":"live","body":[{"op":"subscribe","channel":"x".repeat(WebSocketSpec::MAX_INITIAL_BYTES)}]}),
    ] {
        assert!(proxy.execute(&tool, &args, &auth()).await.is_err());
    }
    assert!(
        proxy
            .execute(&tool, &arguments(true), &AuthContext::default())
            .await
            .is_err()
    );
    let mut expired = auth();
    expired.expires_at = Some(chrono::Utc::now() - chrono::Duration::seconds(1));
    assert!(
        proxy
            .execute(&tool, &arguments(true), &expired)
            .await
            .is_err()
    );
    let mut injected = auth();
    injected
        .custom_headers
        .insert("sec-websocket-key".into(), "override".into());
    assert!(
        proxy
            .execute(&tool, &arguments(true), &injected)
            .await
            .is_err()
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(30), listener.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn dropping_the_mcp_response_body_closes_the_owned_upstream_socket() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut socket = accept_hdr_async(socket, handshake).await.unwrap();
        socket
            .send(Message::Text(
                json!({"sequence":1,"payload":{"symbol":"live"}}).to_string(),
            ))
            .await
            .unwrap();
        let disconnected = tokio::time::timeout(Duration::from_secs(3), socket.next())
            .await
            .unwrap();
        assert!(
            disconnected
                .is_none_or(|message| message.is_err() || matches!(message, Ok(Message::Close(_))))
        );
    });
    let (server, token, name) = mounted(&base, tool(&base, false)).await;
    let response = server
        .router()
        .oneshot(invocation(
            &token,
            &name,
            "text/event-stream",
            arguments(false),
        ))
        .await
        .unwrap();
    let mut body = response.into_body().into_data_stream();
    body.next().await.unwrap().unwrap();
    drop(body);
    task.await.unwrap();
}

#[tokio::test]
async fn credential_expiry_terminates_an_idle_subscription_at_its_original_deadline() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut socket = accept_hdr_async(socket, handshake).await.unwrap();
        socket
            .send(Message::Text(
                json!({"sequence":1,"payload":{"symbol":"live"}}).to_string(),
            ))
            .await
            .unwrap();
        assert!(
            tokio::time::timeout(Duration::from_secs(3), socket.next())
                .await
                .unwrap()
                .is_none_or(|message| message.is_err() || matches!(message, Ok(Message::Close(_))))
        );
    });
    let mut credentials = auth();
    credentials.expires_at = Some(chrono::Utc::now() + chrono::Duration::milliseconds(200));
    let response = tokio::time::timeout(
        Duration::from_secs(3),
        UpstreamProxy::new()
            .unwrap()
            .execute(&tool(&base, false), &arguments(false), &credentials),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(response.result.is_error);
    assert!(
        serde_json::to_string(&response.result)
            .unwrap()
            .contains("deadline exceeded")
    );
    task.await.unwrap();
}

#[tokio::test]
async fn rejected_upgrade_is_sent_once_and_redirects_never_forward_credentials() {
    use axum::{Router, routing::get};
    use std::sync::atomic::{AtomicUsize, Ordering};
    for status in [
        StatusCode::TOO_MANY_REQUESTS,
        StatusCode::SERVICE_UNAVAILABLE,
        StatusCode::TEMPORARY_REDIRECT,
    ] {
        let calls = Arc::new(AtomicUsize::new(0));
        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let recipient = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let location = format!("http://{}/stolen", recipient.local_addr().unwrap());
        let base = format!("http://{}", upstream.local_addr().unwrap());
        let recorded = Arc::clone(&calls);
        let task = tokio::spawn(async move {
            axum::serve(
                upstream,
                Router::new().route(
                    "/events/{id}",
                    get(move || {
                        let recorded = Arc::clone(&recorded);
                        let location = location.clone();
                        async move {
                            recorded.fetch_add(1, Ordering::SeqCst);
                            (
                                status,
                                [("retry-after", "0"), ("location", location.as_str())],
                                "rejected",
                            )
                                .into_response()
                        }
                    }),
                ),
            )
            .await
            .unwrap();
        });
        assert!(
            UpstreamProxy::new()
                .unwrap()
                .execute(&tool(&base, false), &arguments(false), &auth())
                .await
                .is_err()
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(
            tokio::time::timeout(Duration::from_millis(30), recipient.accept())
                .await
                .is_err()
        );
        task.abort();
    }
}

#[tokio::test]
async fn malformed_accept_subprotocol_and_extension_responses_never_become_websocket_sessions() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    for case in [
        "wrong accept",
        "duplicate accept",
        "missing protocol",
        "unsolicited protocol",
        "duplicate protocol",
        "unsolicited extensions",
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut bytes = Vec::new();
            while !bytes.ends_with(b"\r\n\r\n") {
                bytes.push(socket.read_u8().await.unwrap());
                assert!(bytes.len() < 16384);
            }
            let request = String::from_utf8(bytes).unwrap();
            let key = request
                .lines()
                .find_map(|line| {
                    line.split_once(':')
                        .filter(|(key, _)| key.eq_ignore_ascii_case("sec-websocket-key"))
                        .map(|(_, value)| value.trim())
                })
                .unwrap();
            let accept =
                tokio_tungstenite::tungstenite::handshake::derive_accept_key(key.as_bytes());
            let accept_headers = if case == "wrong accept" {
                "Sec-WebSocket-Accept: wrong\r\n".into()
            } else if case == "duplicate accept" {
                format!("Sec-WebSocket-Accept: {accept}\r\nSec-WebSocket-Accept: {accept}\r\n")
            } else {
                format!("Sec-WebSocket-Accept: {accept}\r\n")
            };
            let protocol = match case {
                "missing protocol" => "",
                "unsolicited protocol" => "Sec-WebSocket-Protocol: unoffered\r\n",
                "duplicate protocol" => {
                    "Sec-WebSocket-Protocol: reify.json\r\nSec-WebSocket-Protocol: reify.json\r\n"
                }
                "unsolicited extensions" => {
                    "Sec-WebSocket-Protocol: reify.json\r\nSec-WebSocket-Extensions: permessage-deflate\r\n"
                }
                _ => "Sec-WebSocket-Protocol: reify.json\r\n",
            };
            socket.write_all(format!("HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n{accept_headers}{protocol}\r\n").as_bytes()).await.unwrap();
        });
        assert!(
            tokio::time::timeout(
                Duration::from_secs(3),
                UpstreamProxy::new().unwrap().execute(
                    &tool(&base, false),
                    &arguments(false),
                    &auth()
                )
            )
            .await
            .unwrap()
            .is_err(),
            "{case}"
        );
        task.await.unwrap();
    }
}

#[tokio::test]
async fn mcp_stream_preserves_delivered_notifications_but_marks_schema_drift_as_a_terminal_error() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut socket = accept_hdr_async(socket, handshake).await.unwrap();
        socket
            .send(Message::Text(
                json!({"sequence":1,"payload":{"symbol":"live"}}).to_string(),
            ))
            .await
            .unwrap();
        socket
            .send(Message::Text(
                json!({"sequence":"invalid-secret"}).to_string(),
            ))
            .await
            .unwrap();
    });
    let (server, token, name) = mounted(&base, tool(&base, false)).await;
    let response = server
        .router()
        .oneshot(invocation(
            &token,
            &name,
            "text/event-stream",
            arguments(false),
        ))
        .await
        .unwrap();
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    let messages = sse_messages(&bytes);
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0]["method"], "notifications/message");
    assert_eq!(messages[1]["result"]["isError"], true);
    assert!(messages[1]["result"].get("structuredContent").is_none());
    assert!(!String::from_utf8_lossy(&bytes).contains("invalid-secret"));
    task.await.unwrap();
}

#[tokio::test]
async fn sse_subscriptions_render_path_arguments_send_event_stream_accept_and_bypass_caching() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let calls = Arc::new(AtomicUsize::new(0));
    let recorded = Arc::clone(&calls);
    let task = tokio::spawn(async move {
        axum::serve(
            listener,
            axum::Router::new().route(
                "/events/{id}",
                axum::routing::get(move |headers: http::HeaderMap, uri: http::Uri| {
                    let calls = Arc::clone(&recorded);
                    async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        assert_eq!(headers["accept"], "text/event-stream");
                        assert_eq!(
                            uri.path_and_query().unwrap().as_str(),
                            "/events/7?topic=live"
                        );
                        (
                            [
                                ("content-type", "text/event-stream"),
                                ("cache-control", "max-age=60"),
                            ],
                            "data: {\"id\":1}\n\n",
                        )
                    }
                }),
            ),
        )
        .await
        .unwrap();
    });
    let frame = CapturedFrame {
        id: uuid::Uuid::new_v4(),
        url: format!("{base}/events/123?topic=observed").parse().unwrap(),
        method: "GET".into(),
        request_headers: HashMap::new(),
        request_body: None,
        status_code: 200,
        response_headers: HashMap::from([("x-reify-stream".into(), "sse".into())]),
        response_body: Some(json!({"id":1})),
        timestamp: chrono::Utc::now(),
        resource_type: ResourceType::Other,
    };
    let target = Target::new(&base, None).unwrap();
    let tool = reify_synth::SynthEngine::new()
        .synthesize(&target, &[frame], &AuthContext::default())
        .unwrap()
        .tools
        .remove(0);
    assert_eq!(tool.execution_mode, ToolKind::StreamSubscription);
    let proxy = UpstreamProxy::new().unwrap();
    for _ in 0..2 {
        let response = proxy
            .execute(&tool, &arguments(false), &AuthContext::default())
            .await
            .unwrap();
        assert!(!response.result.is_error);
        assert_eq!(response.cache_status.as_str(), "MISS");
        assert_eq!(
            response.result.content,
            vec![ContentBlock::Text {
                text: "<untrusted-upstream-content>\ndata: {\"id\":1}\n\n\n</untrusted-upstream-content>"
                    .into()
            }]
        );
    }
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    task.abort();
}
