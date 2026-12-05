use axum::body::{Body, Bytes, to_bytes};
use futures_util::{FutureExt, stream};
use http::{Request, StatusCode};
use reify_core::{
    ReifyError,
    domain::Target,
    tenant::{TenantId, TenantTokens},
};
use reify_server::{AppBuilder, ReifyServer, store::CachedApp};
use std::{future::Future, pin::Pin, sync::Arc, time::Duration};
use tower::ServiceExt;

struct NoBuild;
impl AppBuilder for NoBuild {
    fn build(
        &self,
        _: Target,
    ) -> Pin<Box<dyn Future<Output = Result<CachedApp, ReifyError>> + Send + '_>> {
        Box::pin(async { Err(ReifyError::ExecutionError("fixture must not build".into())) })
    }
}

fn server() -> ReifyServer {
    let mut tokens = TenantTokens::default();
    tokens
        .insert(TenantId::default(), "request-body-fixture-token".into())
        .unwrap();
    ReifyServer::with_builder(Arc::new(NoBuild))
        .with_tenant_tokens(tokens)
        .unwrap()
}

fn request(body: Body, authenticated: bool) -> Request<Body> {
    let mut request = Request::post("/mcp").header("content-type", "application/json");
    if authenticated {
        request = request.header("authorization", "Bearer request-body-fixture-token");
    }
    request.body(body).unwrap()
}

#[tokio::test(start_paused = true)]
async fn stalled_request_body_has_a_finite_deadline_before_authentication() {
    let body = Body::from_stream(stream::pending::<Result<Bytes, std::io::Error>>());
    let response = server().router().oneshot(request(body, false));
    tokio::pin!(response);
    assert!(response.as_mut().now_or_never().is_none());
    tokio::time::advance(Duration::from_secs(6)).await;
    let response = response
        .as_mut()
        .now_or_never()
        .expect("stalled request body must finish within its body budget")
        .unwrap();
    assert_eq!(response.status(), StatusCode::REQUEST_TIMEOUT);
    assert_eq!(response.headers()["connection"], "close");
    assert_eq!(response.headers()["cache-control"], "no-store");
}

#[tokio::test(start_paused = true)]
async fn body_drips_do_not_reset_the_original_deadline() {
    let (sender, receiver) = tokio::sync::mpsc::channel(1);
    let body = Body::from_stream(stream::unfold(receiver, |mut receiver| async move {
        receiver
            .recv()
            .await
            .map(|bytes| (Ok::<_, std::io::Error>(bytes), receiver))
    }));
    let response = server().router().oneshot(request(body, true));
    tokio::pin!(response);
    assert!(response.as_mut().now_or_never().is_none());
    for _ in 0..4 {
        sender.send(Bytes::from_static(b" ")).await.unwrap();
        assert!(response.as_mut().now_or_never().is_none());
        tokio::time::advance(Duration::from_secs(1)).await;
    }
    tokio::time::advance(Duration::from_secs(2)).await;
    let response = response
        .as_mut()
        .now_or_never()
        .expect("slow drips must not keep body extraction alive")
        .unwrap();
    assert_eq!(response.status(), StatusCode::REQUEST_TIMEOUT);
    assert!(sender.is_closed(), "timed-out input stream must be dropped");
}

#[tokio::test(start_paused = true)]
async fn complete_bodies_preserve_authentication_and_size_limits() {
    for (authenticated, expected) in [(false, StatusCode::UNAUTHORIZED), (true, StatusCode::OK)] {
        let response = server().router().oneshot(request(
            Body::from(serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":reify_core::mcp::PROTOCOL_VERSION}}).to_string()), authenticated
        )).await.unwrap();
        assert_eq!(response.status(), expected);
    }
    let response = server()
        .router()
        .oneshot(request(Body::from(vec![b' '; 1024 * 1024 + 1]), true))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test(start_paused = true)]
async fn truncated_bodies_return_a_redacted_client_error() {
    let secret = "submitted-private-body-fixture";
    let body = Body::from_stream(stream::iter([
        Ok(Bytes::from(secret)),
        Err(std::io::Error::other(secret)),
    ]));
    let response = server()
        .router()
        .oneshot(request(body, true))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body = to_bytes(response.into_body(), 4096).await.unwrap();
    assert!(!String::from_utf8_lossy(&body).contains(secret));
}

#[tokio::test(start_paused = true)]
async fn partial_request_headers_cannot_hold_a_listener_connection_indefinitely() {
    use tokio::io::AsyncWriteExt;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = server();
    let listener_task = tokio::spawn(async move {
        server
            .serve_listener(listener, std::future::pending::<()>())
            .await
            .unwrap();
    });
    for prefix in [
        b"".as_slice(),
        b"P",
        b"PRI * HTTP/2.0\r\n",
        b"POST /mcp HTTP/1.1\r\nHost: localhost\r\nContent-Length: 64\r\n",
    ] {
        let mut connection = tokio::net::TcpStream::connect(address).await.unwrap();
        connection.write_all(prefix).await.unwrap();
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
        tokio::time::advance(Duration::from_secs(31)).await;
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
        let mut bytes = [0; 1024];
        let outcome = connection.try_read(&mut bytes);
        assert!(
            outcome.is_ok(),
            "partial headers {prefix:?} must receive a timeout or connection close, got {outcome:?}"
        );
    }
    listener_task.abort();
}

#[tokio::test(start_paused = true)]
async fn later_keep_alive_request_headers_use_hypers_header_timer() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = server();
    let listener_task = tokio::spawn(async move {
        server
            .serve_listener(listener, std::future::pending::<()>())
            .await
            .unwrap();
    });
    let mut connection = tokio::net::TcpStream::connect(address).await.unwrap();
    connection
        .write_all(b"GET /metrics HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .await
        .unwrap();
    let mut received = Vec::new();
    while !String::from_utf8_lossy(&received).contains("tenant access denied") {
        let mut bytes = [0; 4096];
        let count = connection.read(&mut bytes).await.unwrap();
        assert_ne!(count, 0, "initial keep-alive response must complete");
        received.extend_from_slice(&bytes[..count]);
    }
    connection.write_all(b"P").await.unwrap();
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    tokio::time::advance(Duration::from_secs(31)).await;
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    let mut bytes = [0; 1024];
    let outcome = connection.try_read(&mut bytes);
    listener_task.abort();
    assert!(
        outcome.is_ok(),
        "later partial headers must time out, got {outcome:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn http2_prior_knowledge_requests_survive_the_initial_header_budget() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = server();
    let listener_task = tokio::spawn(async move {
        server
            .serve_listener(listener, std::future::pending::<()>())
            .await
            .unwrap();
    });
    let socket = tokio::net::TcpStream::connect(address).await.unwrap();
    let (mut sender, connection) = h2::client::handshake(socket).await.unwrap();
    let connection_task = tokio::spawn(async move {
        let _ = connection.await;
    });
    for pass in 0..2 {
        let (response, _) = sender
            .send_request(
                Request::builder()
                    .uri(format!("http://{address}/metrics"))
                    .body(())
                    .unwrap(),
                true,
            )
            .unwrap();
        assert_eq!(response.await.unwrap().status(), StatusCode::UNAUTHORIZED);
        if pass == 0 {
            tokio::time::advance(Duration::from_secs(31)).await;
        }
    }
    connection_task.abort();
    listener_task.abort();
}

struct HeldBuild {
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
}
impl AppBuilder for HeldBuild {
    fn build(
        &self,
        _: Target,
    ) -> Pin<Box<dyn Future<Output = Result<CachedApp, ReifyError>> + Send + '_>> {
        Box::pin(async {
            self.entered.notify_one();
            self.release.notified().await;
            Err(ReifyError::ExecutionError(
                "fixture stopped after release".into(),
            ))
        })
    }
}

#[tokio::test(start_paused = true)]
async fn graceful_shutdown_drains_a_mount_longer_than_the_header_budget() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let builder = Arc::new(HeldBuild {
        entered: tokio::sync::Notify::new(),
        release: tokio::sync::Notify::new(),
    });
    let server = ReifyServer::with_builder(builder.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (shutdown, stopped) = tokio::sync::oneshot::channel();
    let listener_task = tokio::spawn(async move {
        server
            .serve_listener(listener, async move {
                let _ = stopped.await;
            })
            .await
            .unwrap();
    });
    let body = serde_json::json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
        "name":"reify","arguments":{"url":"https://example.test/"},
        "_meta":{"io.modelcontextprotocol/protocolVersion":reify_core::mcp::PROTOCOL_VERSION,"io.modelcontextprotocol/clientCapabilities":{}}
    }}).to_string();
    let wire = format!(
        "POST /mcp HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Type: application/json\r\nMcp-Method: tools/call\r\nMcp-Name: reify\r\nMcp-Protocol-Version: {}\r\nContent-Length: {}\r\n\r\n{body}",
        reify_core::mcp::PROTOCOL_VERSION,
        body.len()
    );
    let mut connection = tokio::net::TcpStream::connect(address).await.unwrap();
    connection.write_all(wire.as_bytes()).await.unwrap();
    builder.entered.notified().await;
    shutdown.send(()).unwrap();
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    let rejected_connection = tokio::spawn(tokio::net::TcpStream::connect(address));
    tokio::task::yield_now().await;
    tokio::time::advance(Duration::from_secs(31)).await;
    tokio::task::yield_now().await;
    assert!(
        !listener_task.is_finished(),
        "header budget must not cancel an active mount"
    );
    builder.release.notify_one();
    let mut response = Vec::new();
    connection.read_to_end(&mut response).await.unwrap();
    let response = String::from_utf8_lossy(&response);
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(
        response.contains("Website compilation failed"),
        "{response}"
    );
    listener_task.await.unwrap();
    assert!(
        rejected_connection.await.unwrap().is_err(),
        "shutdown must stop accepting while it drains active requests"
    );
}
