use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::Barrier,
    task::{JoinHandle, JoinSet},
};

async fn call(client: &Client, url: url::Url) -> Response {
    client
        .execute(
            client.get(url).build().unwrap(),
            Instant::now() + Duration::from_secs(3),
            EarlyDataPolicy::Disabled,
        )
        .await
        .unwrap()
}

struct BurstPeer {
    url: url::Url,
    connections: Arc<AtomicUsize>,
    server: JoinHandle<()>,
}
impl Drop for BurstPeer {
    fn drop(&mut self) {
        self.server.abort();
    }
}
impl BurstPeer {
    async fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/burst", listener.local_addr().unwrap())
            .parse()
            .unwrap();
        let connections = Arc::new(AtomicUsize::new(0));
        let counted = connections.clone();
        let barrier = Arc::new(Barrier::new(8));
        let server = tokio::spawn(async move {
            let mut tasks = JoinSet::new();
            loop {
                tokio::select! {
                    accepted = listener.accept() => {
                        let (mut socket, _) = accepted.unwrap();
                        counted.fetch_add(1, Ordering::SeqCst);
                        let barrier = barrier.clone();
                        tasks.spawn(async move {
                            loop {
                                let mut header = Vec::new();
                                while !header.ends_with(b"\r\n\r\n") {
                                    let Ok(byte) = socket.read_u8().await else { return; };
                                    header.push(byte);
                                    assert!(header.len() < 8192);
                                }
                                if header.starts_with(b"GET /redirect ") {
                                    socket.write_all(b"HTTP/1.1 302 Found\r\nLocation: /login?code=secret#token\r\nContent-Length: 0\r\n\r\n").await.unwrap();
                                } else {
                                    barrier.wait().await;
                                    socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok").await.unwrap();
                                }
                            }
                        });
                    }
                    result = tasks.join_next(), if !tasks.is_empty() => { result.unwrap().unwrap(); }
                }
            }
        });
        Self {
            url,
            connections,
            server,
        }
    }
}

#[tokio::test]
async fn h1_keeps_eight_idle_connections_for_the_next_burst() {
    let peer = BurstPeer::new().await;
    let client = Client::builder().build().unwrap();
    for _ in 0..2 {
        let responses = futures_util::future::join_all((0..8).map(|_| async {
            let response = call(&client, peer.url.clone()).await;
            assert_eq!(response.version(), Version::HTTP_11);
            assert_eq!(response.bytes().await.unwrap(), "ok");
        }));
        tokio::time::timeout(Duration::from_secs(4), responses)
            .await
            .unwrap();
        assert_eq!(peer.connections.load(Ordering::SeqCst), 8);
    }
}

#[tokio::test]
async fn h2_survives_origin_registry_eviction_and_request_builders_share_its_pool() {
    let peer = crate::tests::Peer::new().await;
    peer.seed().await;
    for port in 1..=MAX_ORIGINS + 1 {
        peer.client
            .origin(&format!("http://example.test:{port}").parse().unwrap())
            .unwrap();
    }
    assert!(
        !peer
            .client
            .0
            .origins
            .lock()
            .unwrap()
            .contains_key(&peer.url.origin().ascii_serialization())
    );
    assert_eq!(
        call(&peer.client, peer.url.clone())
            .await
            .bytes()
            .await
            .unwrap(),
        "ok"
    );
    assert_eq!(
        peer.client
            .get(peer.url.clone())
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap(),
        "ok"
    );
    assert_eq!(peer.h2_connections.load(Ordering::SeqCst), 1);
    assert_eq!(peer.h2_calls.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn redirects_return_sanitized_metadata_without_following() {
    let peer = BurstPeer::new().await;
    let client = Client::builder().build().unwrap();
    let response = call(&client, peer.url.join("/redirect").unwrap()).await;
    assert_eq!(response.status(), http::StatusCode::FOUND);
    assert_eq!(
        response.headers()[header::LOCATION],
        "/login?code=secret#token"
    );
    let target = response.extensions().get::<RedirectTarget>().unwrap();
    assert_eq!(target.url, peer.url.join("/login").unwrap());
    assert!(target.same_origin);
    assert!(response.bytes().await.unwrap().is_empty());
    assert_eq!(peer.connections.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn tcp_tls_resumes_after_the_origin_registry_entry_is_evicted() {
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
    tls.alpn_protocols = vec![b"http/1.1".to_vec()];
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(tls));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url: url::Url = format!("https://{}/", listener.local_addr().unwrap())
        .parse()
        .unwrap();
    let server = tokio::spawn(async move {
        let mut resumed = Vec::new();
        for _ in 0..2 {
            let (socket, _) = listener.accept().await.unwrap();
            let mut stream = acceptor.accept(socket).await.unwrap();
            resumed
                .push(stream.get_ref().1.handshake_kind() == Some(rustls::HandshakeKind::Resumed));
            let mut header = Vec::new();
            while !header.ends_with(b"\r\n\r\n") {
                header.push(stream.read_u8().await.unwrap());
                assert!(header.len() < 8192);
            }
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 2\r\n\r\nok")
                .await
                .unwrap();
            stream.shutdown().await.unwrap();
        }
        resumed
    });
    let client = Client::builder()
        .add_root_certificate_der(der.as_ref())
        .build()
        .unwrap();
    assert_eq!(
        call(&client, url.clone()).await.bytes().await.unwrap(),
        "ok"
    );
    for port in 1..=MAX_ORIGINS + 1 {
        client
            .origin(&format!("http://example.test:{port}").parse().unwrap())
            .unwrap();
    }
    assert!(
        !client
            .0
            .origins
            .lock()
            .unwrap()
            .contains_key(&url.origin().ascii_serialization())
    );
    assert_eq!(call(&client, url).await.bytes().await.unwrap(), "ok");
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(3), server)
            .await
            .unwrap()
            .unwrap(),
        [false, true]
    );
}

#[test]
fn redirect_metadata_covers_every_redirect_status_and_http_protocol() {
    let source: url::Url = "https://app.example.com/private".parse().unwrap();
    for version in [Version::HTTP_11, Version::HTTP_2, Version::HTTP_3] {
        for status in [301, 302, 303, 307, 308] {
            let response = http::Response::builder()
                .status(status)
                .version(version)
                .header(header::LOCATION, "../login?return=secret#token")
                .body("")
                .unwrap();
            let response = with_url(response, source.clone()).unwrap();
            let target = response.extensions().get::<RedirectTarget>().unwrap();
            assert_eq!(target.url.as_str(), "https://app.example.com/login");
            assert!(target.same_origin);
        }
    }
}

#[test]
fn redirect_hosts_are_canonical_and_cross_origin_targets_are_identified() {
    let source = "https://app.example.com/private".parse().unwrap();
    for (location, sanitized, same_origin) in [
        (
            "//LOGIN.example.com/signin?token=secret",
            "https://login.example.com/signin",
            false,
        ),
        (
            "https://app.example.com:8443/login",
            "https://app.example.com:8443/login",
            false,
        ),
        (
            "http://app.example.com/login",
            "http://app.example.com/login",
            false,
        ),
        (
            "https://APP.example.com:443/login",
            "https://app.example.com/login",
            true,
        ),
        (
            "https://[::1]:9099/login",
            "https://[::1]:9099/login",
            false,
        ),
    ] {
        let mut headers = http::HeaderMap::new();
        headers.insert(header::LOCATION, location.parse().unwrap());
        let target = redirect_target(http::StatusCode::FOUND, &headers, &source).unwrap();
        assert_eq!(target.url.as_str(), sanitized);
        assert_eq!(target.same_origin, same_origin);
    }
}

#[test]
fn unsafe_ambiguous_or_non_redirect_locations_have_no_diagnostic_target() {
    let source = "https://app.example.com/private".parse().unwrap();
    for location in [
        "",
        " https://evil.test",
        "https://user:password@evil.test/login",
        "https://evil.test\\@app.example.com",
        "javascript:alert(1)",
        "file:///tmp/secret",
        "https://[invalid]/",
        "http://bad host/",
    ] {
        let mut headers = http::HeaderMap::new();
        headers.insert(header::LOCATION, location.parse().unwrap());
        assert!(
            redirect_target(http::StatusCode::FOUND, &headers, &source).is_none(),
            "{location}"
        );
    }
    let mut headers = http::HeaderMap::new();
    headers.insert(
        header::LOCATION,
        format!("/{}", "a".repeat(2048)).parse().unwrap(),
    );
    assert!(redirect_target(http::StatusCode::FOUND, &headers, &source).is_none());
    headers.insert(header::LOCATION, "/login".parse().unwrap());
    for status in [200, 300, 304, 305, 306, 400, 500] {
        assert!(
            redirect_target(
                http::StatusCode::from_u16(status).unwrap(),
                &headers,
                &source
            )
            .is_none()
        );
    }
    headers.append(header::LOCATION, "/other".parse().unwrap());
    assert!(redirect_target(http::StatusCode::FOUND, &headers, &source).is_none());
}
