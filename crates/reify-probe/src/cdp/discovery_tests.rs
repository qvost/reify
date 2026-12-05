use super::*;
use serde_json::json;
use std::sync::{Arc, atomic::AtomicUsize};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};
use tokio_tungstenite::accept_async;

const LIMIT: usize = 64 * 1024;

struct Task(Option<JoinHandle<()>>);

impl Task {
    async fn stop(&mut self) {
        if let Some(task) = self.0.take() {
            task.abort();
            if let Err(error) = task.await {
                assert!(error.is_cancelled(), "fixture task failed: {error}");
            }
        }
    }
}

impl Drop for Task {
    fn drop(&mut self) {
        if let Some(task) = &self.0 {
            task.abort();
        }
    }
}

// Raw HTTP permits missing lengths, chunked boundaries and deliberately stalled
// bodies. Tasks are owned by the fixture even when the client rejects mid-write.
struct HttpPeer {
    port: u16,
    requests: Arc<AtomicUsize>,
    closed: Arc<AtomicUsize>,
    task: Task,
}

impl HttpPeer {
    async fn new(head: String, chunks: Vec<Vec<u8>>, stall: bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests = Arc::new(AtomicUsize::new(0));
        let count = requests.clone();
        let closed = Arc::new(AtomicUsize::new(0));
        let done = closed.clone();
        let task = tokio::spawn(async move {
            // Repeated accepts also expose unexpected redirect/retry requests.
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    let byte = stream.read_u8().await.unwrap();
                    request.push(byte);
                    assert!(request.len() < 8192);
                }
                count.fetch_add(1, Ordering::SeqCst);
                assert!(request.starts_with(b"GET /json/version HTTP/1.1\r\n"));
                if stream.write_all(head.as_bytes()).await.is_ok() {
                    for chunk in &chunks {
                        if stream.write_all(chunk).await.is_err() {
                            break;
                        }
                        tokio::task::yield_now().await;
                    }
                }
                if stall {
                    let mut byte = [0];
                    // Rejection/cancellation must close the in-flight body.
                    match stream.read(&mut byte).await {
                        Ok(0) => {}
                        Err(error) if error.kind() == std::io::ErrorKind::ConnectionReset => {}
                        result => panic!("expected body connection to close: {result:?}"),
                    }
                }
                done.fetch_add(1, Ordering::SeqCst);
            }
        });
        Self {
            port,
            requests,
            closed,
            task: Task(Some(task)),
        }
    }

    fn count(&self) -> usize {
        self.requests.load(Ordering::SeqCst)
    }

    async fn wait_closed(&self) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while self.closed.load(Ordering::SeqCst) == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("discovery body connection remained open");
    }
}

struct SocketPeer {
    endpoint: String,
    connections: Arc<AtomicUsize>,
    task: Task,
}

impl SocketPeer {
    async fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!(
            "ws://{}/devtools/browser/test",
            listener.local_addr().unwrap()
        );
        let connections = Arc::new(AtomicUsize::new(0));
        let count = connections.clone();
        let task = tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                count.fetch_add(1, Ordering::SeqCst);
                let mut socket = accept_async(stream).await.unwrap();
                while let Some(Ok(Message::Text(text))) = socket.next().await {
                    let command: Value = serde_json::from_str(&text).unwrap();
                    socket
                        .send(Message::Text(
                            json!({"id":command["id"],"result":{"ok":true}}).to_string(),
                        ))
                        .await
                        .unwrap();
                }
            }
        });
        Self {
            endpoint,
            connections,
            task: Task(Some(task)),
        }
    }

    fn count(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }
}

fn body(endpoint: &str, size: usize) -> Vec<u8> {
    let mut body = json!({"webSocketDebuggerUrl":endpoint,"ignored":"private-value"})
        .to_string()
        .into_bytes();
    assert!(body.len() <= size);
    body.resize(size, b' ');
    body
}

fn fixed(length: usize) -> String {
    format!("HTTP/1.1 200 OK\r\nContent-Length: {length}\r\n\r\n")
}

async fn discover(port: u16, filtered: bool) -> Result<CdpClient, ReifyError> {
    if filtered {
        CdpClient::discover_for_probe(port).await
    } else {
        CdpClient::discover(port).await
    }
}

fn error(result: Result<CdpClient, ReifyError>) -> ReifyError {
    match result {
        Ok(_) => panic!("discovery accepted rejected input"),
        Err(error) => error,
    }
}

fn redacted(error: &ReifyError) {
    for output in [error.to_string(), format!("{error:?}")] {
        assert!(!output.contains("private-value"), "{output}");
        assert!(!output.contains("x-private"), "{output}");
        assert!(output.len() < 256);
    }
}

#[derive(Clone, Copy)]
enum Framing {
    Fixed,
    Close,
    Chunked,
}

fn frame(body: Vec<u8>, framing: Framing) -> (String, Vec<Vec<u8>>) {
    match framing {
        Framing::Fixed => (fixed(body.len()), vec![body]),
        Framing::Close => (
            "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n".into(),
            vec![body],
        ),
        Framing::Chunked => {
            let mut chunks: Vec<_> = body
                .chunks(4093)
                .map(|chunk| {
                    let mut wire = format!("{:x}\r\n", chunk.len()).into_bytes();
                    wire.extend_from_slice(chunk);
                    wire.extend_from_slice(b"\r\n");
                    wire
                })
                .collect();
            chunks.push(b"0\r\n\r\n".to_vec());
            (
                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n".into(),
                chunks,
            )
        }
    }
}

async fn command(client: &CdpClient) {
    assert_eq!(
        client
            .command("Test.discovery", json!({}), None)
            .await
            .unwrap(),
        json!({"ok": true})
    );
}

#[tokio::test]
async fn oversized_discovery_body_is_rejected_before_connecting_in_both_modes() {
    for filtered in [false, true] {
        let mut socket = SocketPeer::new().await;
        let payload = body(&socket.endpoint, LIMIT + 1);
        let mut peer = HttpPeer::new(fixed(payload.len()), vec![payload], false).await;
        let error = error(discover(peer.port, filtered).await);
        assert!(
            matches!(error, ReifyError::CapacityExceeded(_)),
            "{error:?}"
        );
        redacted(&error);
        assert_eq!(socket.count(), 0);
        assert_eq!(peer.count(), 1);
        peer.task.stop().await;
        socket.task.stop().await;
    }
}

#[tokio::test]
async fn exact_source_limit_connects_and_dispatches_for_all_framings_in_both_modes() {
    for filtered in [false, true] {
        for framing in [Framing::Fixed, Framing::Close, Framing::Chunked] {
            let mut socket = SocketPeer::new().await;
            let (head, chunks) = frame(body(&socket.endpoint, LIMIT), framing);
            let mut peer = HttpPeer::new(head, chunks, false).await;
            let client = discover(peer.port, filtered).await.unwrap();
            command(&client).await;
            assert_eq!(socket.count(), 1);
            assert_eq!(peer.count(), 1);
            drop(client);
            peer.task.stop().await;
            socket.task.stop().await;
        }
    }
}

#[tokio::test]
async fn excessive_announced_lengths_fail_without_waiting_for_a_body() {
    // Hyper reserves the top two u64 values for its framing sentinels.
    for length in [LIMIT as u64 + 1, u64::MAX - 2] {
        for filtered in [false, true] {
            let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {length}\r\n\r\n");
            let mut peer = HttpPeer::new(head, vec![], true).await;
            let result =
                tokio::time::timeout(Duration::from_secs(5), discover(peer.port, filtered))
                    .await
                    .expect("discovery waited for an already excessive body");
            let error = error(result);
            assert!(
                matches!(error, ReifyError::CapacityExceeded(_)),
                "{error:?}"
            );
            redacted(&error);
            peer.wait_closed().await;
            assert_eq!(peer.count(), 1);
            peer.task.stop().await;
        }
    }
}

#[tokio::test]
async fn streamed_excess_fails_before_eof_or_json_decoding_in_both_modes() {
    for filtered in [false, true] {
        for framing in [Framing::Close, Framing::Chunked] {
            let mut socket = SocketPeer::new().await;
            // No valid JSON: capacity must be checked before attempting decode.
            let (head, chunks) = frame(vec![b'!'; LIMIT + 1], framing);
            let mut peer = HttpPeer::new(head, chunks, true).await;
            let result =
                tokio::time::timeout(Duration::from_secs(5), discover(peer.port, filtered))
                    .await
                    .expect("discovery read past its body budget");
            let error = error(result);
            assert!(
                matches!(error, ReifyError::CapacityExceeded(_)),
                "{error:?}"
            );
            redacted(&error);
            peer.wait_closed().await;
            assert_eq!(peer.count(), 1);
            assert_eq!(socket.count(), 0);
            peer.task.stop().await;
            socket.task.stop().await;
        }
    }
}

#[tokio::test]
async fn cumulative_chunked_limit_counts_source_spelling_not_decoded_strings() {
    let mut socket = SocketPeer::new().await;
    let payload = format!(
        r#"{{"webSocketDebuggerUrl":"{}","x-private":"{}"}}"#,
        socket.endpoint,
        "\\u0073".repeat(11_000)
    )
    .into_bytes();
    assert!(payload.len() > LIMIT);
    assert!(
        serde_json::from_slice::<Value>(&payload)
            .unwrap()
            .to_string()
            .len()
            < LIMIT
    );
    let (head, chunks) = frame(payload, Framing::Chunked);
    let mut peer = HttpPeer::new(head, chunks, true).await;
    let error = error(discover(peer.port, false).await);
    assert!(
        matches!(error, ReifyError::CapacityExceeded(_)),
        "{error:?}"
    );
    redacted(&error);
    assert_eq!(socket.count(), 0);
    peer.wait_closed().await;
    peer.task.stop().await;
    socket.task.stop().await;
}

#[tokio::test]
async fn exact_utf8_bytes_and_escaped_endpoint_keys_preserve_normal_discovery() {
    for filtered in [false, true] {
        let mut socket = SocketPeer::new().await;
        let mut payload = format!(
            r#"{{"webSocketDebugger\u0055rl":"{}","Browser":"{}","nested":[{{"ok":true}}]}}"#,
            socket.endpoint,
            "界".repeat(20_000)
        )
        .into_bytes();
        assert!(payload.len() < LIMIT);
        payload.resize(LIMIT, b'\n');
        let (head, chunks) = frame(payload, Framing::Chunked);
        let mut peer = HttpPeer::new(head, chunks, false).await;
        let client = discover(peer.port, filtered).await.unwrap();
        command(&client).await;
        assert_eq!(socket.count(), 1);
        drop(client);
        peer.task.stop().await;
        socket.task.stop().await;
    }
}

#[tokio::test]
async fn malformed_and_ambiguous_discovery_json_is_redacted_and_never_connects() {
    let mut socket = SocketPeer::new().await;
    let documents = [
        "null".to_owned(),
        "true".into(),
        "42".into(),
        r#""private-value""#.into(),
        "[]".into(),
        "{}".into(),
        "{\"x-private".into(),
        r#"{"webSocketDebuggerUrl":null}"#.into(),
        r#"{"webSocketDebuggerUrl":false}"#.into(),
        r#"{"webSocketDebuggerUrl":123456789}"#.into(),
        r#"{"webSocketDebuggerUrl":{"x-private":"private-value"}}"#.into(),
        r#"{"webSocketDebuggerUrl":["private-value"]}"#.into(),
        format!(
            r#"{{"webSocketDebuggerUrl":"{}","webSocketDebuggerUrl":"{}"}}"#,
            socket.endpoint, socket.endpoint
        ),
        format!(
            r#"{{"webSocketDebuggerUrl":"{}"}} {{"x-private":"private-value"}}"#,
            socket.endpoint
        ),
        format!(
            r#"{{"webSocketDebuggerUrl":"{}","x-private": "private-value""#,
            socket.endpoint
        ),
    ];
    for filtered in [false, true] {
        for document in &documents {
            let mut peer = HttpPeer::new(
                fixed(document.len()),
                vec![document.as_bytes().to_vec()],
                false,
            )
            .await;
            let error = error(discover(peer.port, filtered).await);
            assert!(matches!(error, ReifyError::ExecutionError(_)), "{error:?}");
            redacted(&error);
            assert_eq!(socket.count(), 0);
            assert_eq!(peer.count(), 1);
            peer.task.stop().await;
        }
    }
    socket.task.stop().await;
}

#[tokio::test]
async fn http_redirects_are_rejected_without_requesting_the_advertised_destination() {
    let mut socket = SocketPeer::new().await;
    let payload = body(&socket.endpoint, 256);
    let mut destination = HttpPeer::new(fixed(payload.len()), vec![payload], false).await;
    for status in [301, 302, 303, 307, 308] {
        for filtered in [false, true] {
            let head = format!(
                "HTTP/1.1 {status} private-value\r\nLocation: http://127.0.0.1:{}/json/version\r\nContent-Length: 999999999\r\n\r\n",
                destination.port
            );
            let mut peer = HttpPeer::new(head, vec![], true).await;
            let result =
                tokio::time::timeout(Duration::from_secs(5), discover(peer.port, filtered))
                    .await
                    .expect("discovery followed a redirect or read its body");
            let error = error(result);
            assert!(matches!(error, ReifyError::ExecutionError(_)), "{error:?}");
            assert!(error.to_string().contains("unsuccessful HTTP status"));
            redacted(&error);
            assert_eq!(peer.count(), 1);
            assert_eq!(destination.count(), 0);
            assert_eq!(socket.count(), 0);
            peer.wait_closed().await;
            peer.task.stop().await;
        }
    }
    destination.task.stop().await;
    socket.task.stop().await;
}

#[tokio::test]
async fn unsuccessful_statuses_are_redacted_without_consuming_the_body() {
    for status in [300, 304, 400, 401, 403, 404, 429, 500, 503] {
        let head = format!(
            "HTTP/1.1 {status} private-value\r\nContent-Length: 999999999\r\nX-Private: private-value\r\n\r\n"
        );
        let mut peer = HttpPeer::new(head, vec![], true).await;
        let result = tokio::time::timeout(Duration::from_secs(5), discover(peer.port, false))
            .await
            .expect("discovery consumed an unsuccessful response body");
        let error = error(result);
        assert!(matches!(error, ReifyError::ExecutionError(_)), "{error:?}");
        assert!(error.to_string().contains("unsuccessful HTTP status"));
        redacted(&error);
        peer.wait_closed().await;
        assert_eq!(peer.count(), 1);
        peer.task.stop().await;
    }
}

#[tokio::test]
async fn invalid_utf8_and_http_body_framing_cannot_publish_an_endpoint() {
    for (head, chunks) in [
        (fixed(1), vec![vec![0xff]]),
        (
            format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", u64::MAX),
            vec![],
        ),
        (
            fixed(100),
            vec![b"{\"x-private\":\"private-value\"}".to_vec()],
        ),
        (
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n".into(),
            vec![b"not-hex\r\nprivate-value".to_vec()],
        ),
    ] {
        let mut peer = HttpPeer::new(head, chunks, false).await;
        let error = error(discover(peer.port, true).await);
        assert!(matches!(error, ReifyError::ExecutionError(_)), "{error:?}");
        redacted(&error);
        assert_eq!(peer.count(), 1);
        peer.task.stop().await;
    }
}

#[tokio::test]
async fn successful_statuses_and_unrelated_metadata_remain_compatible() {
    let mut socket = SocketPeer::new().await;
    for status in [200, 201, 202, 203, 206] {
        let payload = body(&socket.endpoint, 1024);
        // Like the previous JSON reader, discovery does not require a MIME type.
        let head = format!(
            "HTTP/1.1 {status} OK\r\nContent-Length: {}\r\n\r\n",
            payload.len()
        );
        let mut peer = HttpPeer::new(head, vec![payload], false).await;
        let client = discover(peer.port, true).await.unwrap();
        command(&client).await;
        drop(client);
        peer.task.stop().await;
    }
    assert_eq!(socket.count(), 5);
    socket.task.stop().await;
}

#[tokio::test]
async fn generated_source_byte_edges_match_an_independent_admission_model() {
    let mut socket = SocketPeer::new().await;
    let mut seed = 0x5eed_u64;
    let mut admitted = 0;
    for index in 0..128 {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        let length = LIMIT - 16 + (seed >> 32) as usize % 33;
        let (head, chunks) = frame(
            body(&socket.endpoint, length),
            if seed.is_multiple_of(2) {
                Framing::Chunked
            } else {
                Framing::Fixed
            },
        );
        let mut peer = HttpPeer::new(head, chunks, false).await;
        match discover(peer.port, seed.is_multiple_of(3)).await {
            Ok(client) => {
                assert!(length <= 65_536, "case {index}: {length}");
                command(&client).await;
                admitted += 1;
                drop(client);
            }
            Err(error) => {
                assert!(length > 65_536, "case {index}: {length}, {error:?}");
                assert!(matches!(error, ReifyError::CapacityExceeded(_)));
                redacted(&error);
            }
        }
        assert_eq!(socket.count(), admitted);
        assert_eq!(peer.count(), 1);
        peer.task.stop().await;
    }
    assert!(admitted > 0 && admitted < 128);
    socket.task.stop().await;
}

#[tokio::test]
async fn stalled_body_keeps_the_existing_five_second_request_deadline() {
    let mut peer = HttpPeer::new(fixed(LIMIT), vec![b"{".to_vec()], true).await;
    let result = tokio::time::timeout(Duration::from_secs(7), discover(peer.port, false))
        .await
        .expect("discovery lost its request deadline");
    let error = error(result);
    assert!(
        error.to_string().contains("HTTP body read failed"),
        "{error:?}"
    );
    redacted(&error);
    peer.wait_closed().await;
    assert_eq!(peer.count(), 1);
    peer.task.stop().await;
}

#[tokio::test]
async fn cancelling_discovery_closes_its_stalled_body_connection() {
    let mut peer = HttpPeer::new(fixed(LIMIT), vec![b"{".to_vec()], true).await;
    let mut future = Box::pin(discover(peer.port, true));
    // Wait until headers were actually requested before cancelling the future.
    tokio::select! {
        _ = &mut future => panic!("stalled discovery completed"),
        _ = async {
            while peer.count() == 0 { tokio::task::yield_now().await; }
        } => {},
        _ = tokio::time::sleep(Duration::from_secs(5)) => panic!("discovery did not reach HTTP peer"),
    }
    drop(future);
    peer.wait_closed().await;
    assert_eq!(peer.count(), 1);
    peer.task.stop().await;
}
