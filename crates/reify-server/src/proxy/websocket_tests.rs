use super::*;
use futures_util::SinkExt;
use reify_core::domain::{CapturedFrame, ResourceType, Target};
use std::collections::HashMap;
use tokio::{net::TcpListener, time::Instant as TokioInstant};
use tokio_rustls::{TlsAcceptor, rustls};
use tokio_tungstenite::{accept_async, tungstenite::Message};

fn push_tool(base: &str) -> CompiledTool {
    let target = Target::new(base, None).unwrap();
    let frame = CapturedFrame {
        id: uuid::Uuid::new_v4(),
        url: base.replacen("http", "ws", 1).parse().unwrap(),
        method: "GET".into(),
        request_headers: HashMap::new(),
        request_body: None,
        status_code: 101,
        response_headers: HashMap::from([
            ("x-reify-stream".into(), "websocket".into()),
            (
                "x-reify-websocket-origin".into(),
                target.url.origin().ascii_serialization(),
            ),
        ]),
        response_body: Some(json!({"sequence":1})),
        timestamp: Utc::now(),
        resource_type: ResourceType::WebSocket,
    };
    reify_synth::SynthEngine::new()
        .synthesize(&target, &[frame], &AuthContext::default())
        .unwrap()
        .tools
        .remove(0)
}

#[tokio::test]
async fn wss_negotiates_http1_even_with_a_live_http2_origin_and_reuses_shared_tls_roots() {
    let certificate = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
    let der = certificate.cert.der().clone();
    let key = rustls::pki_types::PrivatePkcs8KeyDer::from(certificate.signing_key.serialize_der());
    let mut tls = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(vec![der.clone()], key.into())
    .unwrap();
    tls.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    let acceptor = TlsAcceptor::from(Arc::new(tls));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("https://{}/quotes", listener.local_addr().unwrap());
    let (release, wait) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(async move {
        // An untrusted default client must fail certificate validation.
        let (stream, _) = listener.accept().await.unwrap();
        assert!(acceptor.accept(stream).await.is_err());
        let (stream, _) = listener.accept().await.unwrap();
        let tls = acceptor.accept(stream).await.unwrap();
        assert_eq!(tls.get_ref().1.alpn_protocol(), Some(b"h2".as_slice()));
        let h2 = tokio::spawn(async move {
            let mut connection = h2::server::handshake(tls).await.unwrap();
            let (_, mut response) = connection.accept().await.unwrap().unwrap();
            response
                .send_response(
                    http::Response::builder().status(200).body(()).unwrap(),
                    false,
                )
                .unwrap()
                .send_data(Bytes::from_static(b"warm"), true)
                .unwrap();
            tokio::select! { _ = wait => {}, _ = async { while connection.accept().await.is_some() {} } => {} }
        });
        let (stream, _) = listener.accept().await.unwrap();
        let tls = acceptor.accept(stream).await.unwrap();
        assert_eq!(
            tls.get_ref().1.alpn_protocol(),
            Some(b"http/1.1".as_slice()),
            "WebSocket attempted to use an HTTP/2 connection"
        );
        let mut socket = accept_async(tls).await.unwrap();
        socket
            .send(Message::Text(json!({"sequence":2}).to_string()))
            .await
            .unwrap();
        socket.close(None).await.unwrap();
        h2.await.unwrap();
    });
    let tool = push_tool(&base);
    let mut proxy = UpstreamProxy::new().unwrap();
    assert!(
        proxy
            .execute(&tool, &json!({}), &AuthContext::default())
            .await
            .is_err()
    );
    proxy.client = reify_transport::Client::builder()
        .add_root_certificate_der(&der)
        .build()
        .unwrap();
    let request = proxy.client.get(&base).build().unwrap();
    let mut response = proxy
        .client
        .execute(
            request,
            TokioInstant::now() + Duration::from_secs(3),
            reify_transport::EarlyDataPolicy::Disabled,
        )
        .await
        .unwrap();
    assert_eq!(response.version(), http::Version::HTTP_2);
    assert_eq!(response.chunk().await.unwrap().unwrap(), "warm");
    let response = tokio::time::timeout(
        Duration::from_secs(3),
        proxy.execute(&tool, &json!({}), &AuthContext::default()),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(!response.result.is_error, "{:?}", response.result.content);
    assert_eq!(
        response.result.content,
        vec![ContentBlock::Json {
            json: json!({"messages":[{"sequence":2}]})
        }]
    );
    release.send(()).unwrap();
    task.await.unwrap();
}

#[tokio::test]
async fn websocket_capacity_follows_live_streams_across_clones_and_returns_on_cancellation() {
    use futures_util::StreamExt;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/quotes", listener.local_addr().unwrap());
    let task =
        tokio::spawn(async move {
            for _ in 0..2 {
                let (stream, _) = listener.accept().await.unwrap();
                let mut socket = accept_async(stream).await.unwrap();
                let closed = tokio::time::timeout(Duration::from_secs(3), socket.next())
                    .await
                    .unwrap();
                assert!(closed.is_none_or(
                    |message| message.is_err() || matches!(message, Ok(Message::Close(_)))
                ));
            }
        });
    let tool = push_tool(&base);
    let prepared = reify_synth::compiler::PreparedTool::new(&tool).unwrap();
    let mut proxy = UpstreamProxy::new().unwrap();
    proxy.websocket_slots = Arc::new(tokio::sync::Semaphore::new(1));
    let clone = proxy.clone();
    let first = proxy
        .execute_prepared_streaming(
            &tool,
            &prepared,
            &json!({}),
            &AuthContext::default(),
            &http::HeaderMap::new(),
        )
        .await
        .unwrap();
    assert_eq!(proxy.websocket_slots.available_permits(), 0);
    assert!(matches!(
        clone
            .execute(&tool, &json!({}), &AuthContext::default())
            .await,
        Err(ReifyError::CapacityExceeded("WebSocket subscriptions"))
    ));
    drop(first);
    assert_eq!(proxy.websocket_slots.available_permits(), 1);
    let second = clone
        .execute_prepared_streaming(
            &tool,
            &prepared,
            &json!({}),
            &AuthContext::default(),
            &http::HeaderMap::new(),
        )
        .await
        .unwrap();
    assert_eq!(proxy.websocket_slots.available_permits(), 0);
    drop(second);
    assert_eq!(proxy.websocket_slots.available_permits(), 1);
    task.await.unwrap();
}

#[tokio::test]
async fn cancelling_a_pending_websocket_handshake_closes_the_connection_and_releases_capacity() {
    use tokio::io::AsyncReadExt;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/quotes", listener.local_addr().unwrap());
    let (ready, received) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            request.push(stream.read_u8().await.unwrap());
        }
        ready.send(()).unwrap();
        let mut byte = [0];
        let count = tokio::time::timeout(Duration::from_secs(3), stream.read(&mut byte))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(count, 0);
    });
    let tool = push_tool(&base);
    let mut proxy = UpstreamProxy::new().unwrap();
    proxy.websocket_slots = Arc::new(tokio::sync::Semaphore::new(1));
    let clone = proxy.clone();
    let copy = tool.clone();
    let pending = tokio::spawn(async move {
        clone
            .execute(&copy, &json!({}), &AuthContext::default())
            .await
    });
    received.await.unwrap();
    assert_eq!(proxy.websocket_slots.available_permits(), 0);
    assert!(matches!(
        proxy
            .execute(&tool, &json!({}), &AuthContext::default())
            .await,
        Err(ReifyError::CapacityExceeded(_))
    ));
    pending.abort();
    let _ = pending.await;
    assert_eq!(proxy.websocket_slots.available_permits(), 1);
    task.await.unwrap();
}
