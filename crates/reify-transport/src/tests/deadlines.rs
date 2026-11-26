use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

struct HttpPeer {
    url: url::Url,
    calls: Arc<AtomicUsize>,
    server: JoinHandle<()>,
}

impl HttpPeer {
    async fn new(pending_body: bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let observed = calls.clone();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut head = [0; 4096];
            let mut used = 0;
            loop {
                let count = socket.read(&mut head[used..]).await.unwrap();
                assert_ne!(count, 0);
                used += count;
                if head[..used].ends_with(b"\r\n\r\n") {
                    break;
                }
                assert!(used < head.len());
            }
            assert!(head[..used].starts_with(b"GET /deadline HTTP/1.1\r\n"));
            observed.fetch_add(1, Ordering::SeqCst);
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n")
                .await
                .unwrap();
            if pending_body {
                // An owned pending future keeps this real response body open;
                // tests advance time only after receiving the network headers.
                futures_util::future::pending::<()>().await;
            }
            socket.write_all(b"ok").await.unwrap();
        });
        Self {
            url: url::Url::parse(&format!("http://{address}/deadline")).unwrap(),
            calls,
            server,
        }
    }
}

impl Drop for HttpPeer {
    fn drop(&mut self) {
        self.server.abort();
    }
}

#[tokio::test]
async fn maximum_timeout_still_rejects_expired_callers_before_admission() {
    let client = Client::builder().timeout(Duration::MAX).build().unwrap();
    let request = client
        .get(url::Url::parse("http://127.0.0.1:9/deadline").unwrap())
        .build()
        .unwrap();
    assert!(matches!(
        client.execute(request, Instant::now(), EarlyDataPolicy::Disabled).await,
        Err(ReifyError::ExecutionError(message)) if message == "HTTP transport deadline exceeded"
    ));
    assert_eq!(client.0.active.available_permits(), MAX_ACTIVE);
    assert!(client.0.origins.lock().unwrap().is_empty());
}

#[tokio::test]
async fn maximum_configured_and_request_timeouts_allow_a_finite_successful_call() {
    let peer = HttpPeer::new(false).await;
    let client = Client::builder()
        .timeout(Duration::MAX)
        .connect_timeout(Duration::MAX)
        .build()
        .unwrap();
    let request = client
        .get(peer.url.clone())
        .timeout(Duration::MAX)
        .build()
        .unwrap();
    let response = client
        .execute(
            request,
            Instant::now() + Duration::from_secs(3600),
            EarlyDataPolicy::Disabled,
        )
        .await
        .unwrap();
    assert_eq!(response.status(), http::StatusCode::OK);
    assert_eq!(response.bytes().await.unwrap(), "ok");
    assert_eq!(peer.calls.load(Ordering::SeqCst), 1);
    assert_eq!(client.0.active.available_permits(), MAX_ACTIVE);
}

#[tokio::test]
async fn caller_deadline_still_bounds_a_pending_body_with_maximum_timeouts() {
    let peer = HttpPeer::new(true).await;
    let client = Client::builder().timeout(Duration::MAX).build().unwrap();
    let request = client.get(peer.url.clone()).build().unwrap();
    let timeout = Duration::from_secs(3600);
    let response = client
        .execute(request, Instant::now() + timeout, EarlyDataPolicy::Disabled)
        .await
        .unwrap();
    assert_eq!(peer.calls.load(Ordering::SeqCst), 1);
    assert_eq!(client.0.active.available_permits(), MAX_ACTIVE - 1);
    tokio::time::pause();
    let body = response.bytes();
    tokio::pin!(body);
    assert!(futures_util::poll!(body.as_mut()).is_pending());
    tokio::time::advance(timeout).await;
    // advance() need not process the timer driver before returning. A bounded
    // virtual-time allowance covers its millisecond tick, without letting an
    // incorrectly later caller deadline make this assertion pass.
    assert!(
        tokio::time::timeout(Duration::from_millis(2), body.as_mut())
            .await
            .expect("body deadline did not fire within timer granularity")
            .is_err()
    );
    assert_eq!(client.0.active.available_permits(), MAX_ACTIVE);
}

#[tokio::test]
async fn finite_configuration_and_request_caps_remain_tighter_than_the_caller() {
    for (configured, requested, expected) in [
        (
            Duration::from_secs(10),
            Duration::MAX,
            Duration::from_secs(10),
        ),
        (
            Duration::MAX,
            Duration::from_secs(5),
            Duration::from_secs(5),
        ),
    ] {
        let peer = HttpPeer::new(true).await;
        let client = Client::builder().timeout(configured).build().unwrap();
        let request = client
            .get(peer.url.clone())
            .timeout(requested)
            .build()
            .unwrap();
        let response = client
            .execute(
                request,
                Instant::now() + Duration::from_secs(3600),
                EarlyDataPolicy::Disabled,
            )
            .await
            .unwrap();
        assert_eq!(peer.calls.load(Ordering::SeqCst), 1);
        tokio::time::pause();
        let body = response.bytes();
        tokio::pin!(body);
        assert!(futures_util::poll!(body.as_mut()).is_pending());
        tokio::time::advance(expected).await;
        assert!(
            tokio::time::timeout(Duration::from_millis(2), body.as_mut())
                .await
                .expect("body deadline did not fire within timer granularity")
                .is_err()
        );
        assert_eq!(client.0.active.available_permits(), MAX_ACTIVE);
        tokio::time::resume();
    }
}

#[tokio::test]
async fn zero_request_timeout_rejects_before_admission_with_maximum_configuration() {
    let client = Client::builder().timeout(Duration::MAX).build().unwrap();
    let request = client
        .get(url::Url::parse("http://127.0.0.1:9/deadline").unwrap())
        .timeout(Duration::ZERO)
        .build()
        .unwrap();
    assert!(matches!(
        client.execute(request, Instant::now() + Duration::from_secs(3600), EarlyDataPolicy::Disabled).await,
        Err(ReifyError::ExecutionError(message)) if message == "HTTP transport deadline exceeded"
    ));
    assert_eq!(client.0.active.available_permits(), MAX_ACTIVE);
    assert!(client.0.origins.lock().unwrap().is_empty());
}

#[test]
fn zero_builder_timeouts_remain_explicit_configuration_errors() {
    for builder in [
        Client::builder().timeout(Duration::ZERO),
        Client::builder().connect_timeout(Duration::ZERO),
    ] {
        assert!(
            matches!(builder.build(), Err(ReifyError::ExecutionError(message)) if message == "HTTP timeout must be positive")
        );
    }
}
