use reify_bindings::{Transport, TransportOptions, public_error};
use std::time::Duration;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn header_budget_rejections_are_redacted_and_release_binding_admission() -> TestResult {
    let client = Transport::new(TransportOptions::default())?;
    for pairs in [
        vec![("x-private-name", "secret-value"); 129],
        vec![("x-private-name", "secret-value"); 40_000],
        vec![("x-private-name", "secret-value")],
    ] {
        let mut pairs: Vec<(&str, String)> = pairs
            .into_iter()
            .map(|(name, value)| (name, value.into()))
            .collect();
        if pairs.len() == 1 {
            pairs[0].1 = "secret-value".repeat(6000);
        }
        let json = serde_json::to_string(&pairs)?;
        for _ in 0..128 {
            let error = client
                .prepare("GET", "http://127.0.0.1:1/", &json, None)
                .err()
                .ok_or("expected header capacity rejection")?;
            assert_eq!(public_error(&error).0, "REIFY_CAPACITY");
            assert!(!format!("{error}").contains("secret-value"));
            assert!(!format!("{error}").contains("x-private-name"));
        }
    }
    for pairs in [
        vec![("x", "v".to_owned()); 128],
        vec![("x", "v".repeat(65_535))],
    ] {
        for _ in 0..128 {
            drop(client.prepare(
                "GET",
                "http://127.0.0.1:1/",
                &serde_json::to_string(&pairs)?,
                None,
            )?);
        }
    }
    client.close()?;
    Ok(())
}
async fn fixture(
    reply: &'static [u8],
    body_delay: Option<Duration>,
) -> Result<(String, tokio::task::JoinHandle<Vec<u8>>), Box<dyn std::error::Error>> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/exact//?x=1&x=2", listener.local_addr()?);
    let task = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.expect("accept fixture");
        let mut request = Vec::new();
        let mut block = [0; 1024];
        loop {
            let count = socket.read(&mut block).await.expect("read request");
            assert_ne!(count, 0);
            request.extend_from_slice(&block[..count]);
            if request.windows(4).any(|s| s == b"\r\n\r\n") {
                break;
            }
        }
        if let Some(delay) = body_delay {
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\n")
                .await
                .expect("write headers");
            tokio::time::sleep(delay).await;
        }
        // The peer may cancel or reject the body after its headers.
        let _ = socket.write_all(reply).await;
        request
    });
    Ok((url, task))
}

#[tokio::test]
async fn preserves_exact_url_binary_body_duplicates_and_status_without_redirects() -> TestResult {
    let (url, task) = fixture(b"HTTP/1.1 302 Found\r\nLocation: /must-not-follow\r\nSet-Cookie: a=1\r\nSet-Cookie: b=2\r\nX-Bytes: \xff\r\nContent-Length: 3\r\nConnection: close\r\n\r\n\0\xffx", None).await?;
    let client = Transport::new(TransportOptions::default())?;
    let response = client
        .prepare("GET", &url, r#"[["x-pair","one"],["x-pair","two"]]"#, None)?
        .execute()
        .await?;
    assert_eq!(response.status, 302);
    assert_eq!(response.protocol, "HTTP/1.1");
    assert_eq!(response.body, b"\0\xffx");
    assert_eq!(
        response
            .headers
            .iter()
            .filter(|(name, _)| name == "set-cookie")
            .count(),
        2
    );
    assert!(response.headers.contains(&("x-bytes".into(), vec![255])));
    let request = String::from_utf8(task.await?)?;
    assert!(request.starts_with("GET /exact//?x=1&x=2 HTTP/1.1\r\n"));
    assert!(request.contains("x-pair: one\r\n"));
    assert!(request.contains("x-pair: two\r\n"));
    Ok(())
}

#[tokio::test]
async fn rejects_oversized_and_truncated_responses() -> TestResult {
    for reply in [
        b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\n12345".as_slice(),
        b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\n123".as_slice(),
    ] {
        let (url, task) = fixture(reply, None).await?;
        let client = Transport::new(TransportOptions {
            max_response_bytes: 4,
            ..Default::default()
        })?;
        let error = client
            .prepare("GET", &url, "[]", None)?
            .execute()
            .await
            .err()
            .ok_or("expected body failure")?;
        assert!(matches!(
            public_error(&error).0,
            "REIFY_CAPACITY" | "REIFY_EXECUTION"
        ));
        task.await?;
    }
    Ok(())
}

#[tokio::test]
async fn original_deadline_covers_scheduling_and_body_reads() -> TestResult {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let client = Transport::new(TransportOptions {
        timeout_ms: 30,
        connect_timeout_ms: 20,
        ..Default::default()
    })?;
    let pending = client.prepare(
        "GET",
        &format!("http://{}", listener.local_addr()?),
        "[]",
        None,
    )?;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(pending.execute().await.is_err());
    assert!(
        tokio::time::timeout(Duration::from_millis(30), listener.accept())
            .await
            .is_err()
    );
    let (url, task) = fixture(b"x", Some(Duration::from_millis(200))).await?;
    assert!(
        client
            .prepare("GET", &url, "[]", None)?
            .execute()
            .await
            .is_err()
    );
    task.abort();
    let _ = task.await;
    Ok(())
}

#[test]
fn invalid_requests_fail_before_runtime_or_network_use() -> TestResult {
    let client = Transport::new(TransportOptions::default())?;
    for url in [
        "file:///etc/passwd",
        "https://user:SECRET@example.com",
        "http://example.com/#fragment",
    ] {
        assert!(client.prepare("GET", url, "[]", None).is_err());
    }
    for method in [
        "CONNECT",
        "connect",
        "TRACE",
        "trace",
        "GET\r\nInjected: x",
        "",
    ] {
        assert!(
            client
                .prepare(method, "http://example.com", "[]", None)
                .is_err()
        );
    }
    for header in [
        "Host",
        "Connection",
        "Content-Length",
        "Transfer-Encoding",
        "TE",
        "Trailer",
        "Upgrade",
        "Proxy-Authorization",
    ] {
        assert!(
            client
                .prepare(
                    "GET",
                    "http://example.com",
                    &serde_json::json!([[header, "evil"]]).to_string(),
                    None
                )
                .is_err()
        );
    }
    assert!(
        client
            .prepare("GET", "http://example.com", "{}", None)
            .is_err()
    );
    let body = vec![0; reify_bindings::MAX_JSON_BYTES + 1];
    assert!(
        client
            .prepare("POST", "http://example.com", "[]", Some(&body))
            .is_err()
    );
    client.close()?;
    client.close()?;
    assert!(client.is_closed());
    assert!(
        client
            .prepare("GET", "http://example.com", "[]", None)
            .is_err()
    );
    Ok(())
}
