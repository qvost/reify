use super::*;

async fn reject(client: &Client, request: Request) {
    assert!(matches!(
        client
            .execute(
                request,
                Instant::now() + Duration::from_secs(3),
                EarlyDataPolicy::Disabled
            )
            .await,
        Err(ReifyError::CapacityExceeded(_))
    ));
    assert_eq!(client.0.active.available_permits(), MAX_ACTIVE);
}

#[tokio::test]
async fn saturated_map_rejects_before_default_agent_insertion_or_origin_admission() {
    let client = Client::builder().user_agent("reify-test").build().unwrap();
    let mut request = client.get("http://127.0.0.1:1/").build().unwrap();
    for index in 0..40_000 {
        if request
            .headers_mut()
            .try_insert(
                http::HeaderName::from_bytes(format!("x-{index}").as_bytes()).unwrap(),
                http::HeaderValue::from_static("v"),
            )
            .is_err()
        {
            break;
        }
    }
    assert!(request.headers().len() > 128);
    reject(&client, request).await;
    assert!(client.0.origins.lock().unwrap().is_empty());
}

#[tokio::test]
async fn default_agent_participates_in_field_and_byte_admission() {
    let client = Client::builder().user_agent("reify-test").build().unwrap();
    let mut request = client.get("http://127.0.0.1:1/").build().unwrap();
    for _ in 0..128 {
        request
            .headers_mut()
            .append("x", http::HeaderValue::from_static("v"));
    }
    reject(&client, request).await;
    let request = client
        .get("http://127.0.0.1:1/")
        .header("x", "v".repeat(65_535))
        .build()
        .unwrap();
    reject(&client, request).await;
    assert!(client.0.origins.lock().unwrap().is_empty());
}

#[tokio::test]
async fn repeated_field_limits_reject_before_h2_and_h3_and_leave_connections_usable() {
    let peer = Peer::new().await;
    for protocol in [Version::HTTP_2, Version::HTTP_3] {
        for (count, size) in [(129, 1), (1, 65_536)] {
            let mut request = peer.client.get(peer.url.clone()).build().unwrap();
            for _ in 0..count {
                request
                    .headers_mut()
                    .append("x", http::HeaderValue::from_str(&"v".repeat(size)).unwrap());
            }
            let before = (
                peer.h2_calls.load(Ordering::SeqCst),
                peer.h3_calls.load(Ordering::SeqCst),
            );
            reject(&peer.client, request).await;
            assert_eq!(
                (
                    peer.h2_calls.load(Ordering::SeqCst),
                    peer.h3_calls.load(Ordering::SeqCst)
                ),
                before
            );
        }
        let mut request = peer.client.get(peer.url.clone()).build().unwrap();
        for _ in 0..128 {
            request
                .headers_mut()
                .append("x", http::HeaderValue::from_static("v"));
        }
        let response = peer
            .client
            .execute(
                request,
                Instant::now() + Duration::from_secs(3),
                EarlyDataPolicy::Disabled,
            )
            .await
            .unwrap();
        assert_eq!(response.version(), protocol);
        assert_eq!(response.bytes().await.unwrap(), "ok");
        assert_eq!(peer.client.0.active.available_permits(), MAX_ACTIVE);
    }
    assert_eq!(peer.h2_calls.load(Ordering::SeqCst), 1);
    assert_eq!(peer.h3_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn exact_byte_and_field_budgets_accept_an_explicit_agent_override_on_http1() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        for case in 0..2 {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut bytes = Vec::new();
            let mut chunk = [0; 4096];
            while !bytes.ends_with(b"\r\n\r\n") {
                let count = socket.read(&mut chunk).await.unwrap();
                assert_ne!(count, 0);
                bytes.extend_from_slice(&chunk[..count]);
                assert!(bytes.len() < 70_000);
            }
            let headers = String::from_utf8(bytes).unwrap();
            assert!(headers.contains("\r\nuser-agent: explicit\r\n"));
            if case == 0 {
                assert!(headers.contains(&format!("\r\nx: {}\r\n", "v".repeat(65_517))));
            } else {
                assert_eq!(headers.lines().filter(|line| *line == "x: v").count(), 127);
            }
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                .await
                .unwrap();
        }
    });
    let client = Client::builder()
        .user_agent("default".repeat(20_000))
        .build()
        .unwrap();
    for count in [1, 127] {
        let mut request = client
            .get(&url)
            .header("user-agent", "explicit")
            .build()
            .unwrap();
        for _ in 0..count {
            request.headers_mut().append(
                "x",
                http::HeaderValue::from_str(&"v".repeat(if count == 1 { 65_517 } else { 1 }))
                    .unwrap(),
            );
        }
        let response = client
            .execute(
                request,
                Instant::now() + Duration::from_secs(3),
                EarlyDataPolicy::Disabled,
            )
            .await
            .unwrap();
        assert_eq!(response.version(), Version::HTTP_11);
        assert_eq!(response.bytes().await.unwrap(), "ok");
    }
    tokio::time::timeout(Duration::from_secs(3), server)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(client.0.active.available_permits(), MAX_ACTIVE);
}
