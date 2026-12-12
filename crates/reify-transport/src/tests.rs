use super::*;
use axum::{Router, http::StatusCode, routing::post};
use bytes::Bytes;
use futures_util::FutureExt;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use tokio::{
    net::{TcpListener, UdpSocket},
    sync::{Barrier, Notify},
    task::JoinHandle,
};

mod address_benchmark;
mod deadlines;
mod dns_benchmark;
mod header_limits;

// Address-family errors may remain Uncategorized. Use only the current
// platform's value; unrelated bind/resource failures must still fail tests.
const IPV6_FAMILY_ERROR: Option<i32> = if cfg!(windows) {
    Some(10047) // WSAEAFNOSUPPORT
} else if cfg!(any(target_os = "linux", target_os = "android")) {
    Some(97) // EAFNOSUPPORT
} else if cfg!(any(
    target_vendor = "apple",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
)) {
    Some(47) // BSD EAFNOSUPPORT
} else {
    None
};
fn ipv6_unavailable(error: &std::io::Error, family_error: Option<i32>) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::AddrNotAvailable | std::io::ErrorKind::Unsupported
    ) || family_error.is_some_and(|code| error.raw_os_error() == Some(code))
}

#[test]
fn ipv6_fixture_classifies_only_known_unavailability() {
    for code in [47, 97, 10047] {
        let error = std::io::Error::from_raw_os_error(code);
        assert!(ipv6_unavailable(&error, Some(code)));
    }
    for kind in [
        std::io::ErrorKind::AddrNotAvailable,
        std::io::ErrorKind::Unsupported,
    ] {
        assert!(ipv6_unavailable(&std::io::Error::from(kind), None));
    }
    for kind in [
        std::io::ErrorKind::PermissionDenied,
        std::io::ErrorKind::AddrInUse,
        std::io::ErrorKind::Other,
    ] {
        assert!(!ipv6_unavailable(
            &std::io::Error::from(kind),
            IPV6_FAMILY_ERROR
        ));
    }
    assert!(!ipv6_unavailable(
        &std::io::Error::other("unclassified fixture error"),
        None
    ));
}

pub(crate) struct Peer {
    pub(crate) client: Client,
    pub(crate) url: url::Url,
    pub(crate) endpoint: quinn::Endpoint,
    tcp: JoinHandle<()>,
    quic: JoinHandle<()>,
    relay: JoinHandle<()>,
    pub(crate) h2_connections: Arc<AtomicUsize>,
    pub(crate) h3_connections: Arc<AtomicUsize>,
    pub(crate) h2_calls: Arc<AtomicUsize>,
    pub(crate) h3_calls: Arc<AtomicUsize>,
    pub(crate) tls: rustls::ServerConfig,
    gate: Arc<Notify>,
    pub(crate) hold: Arc<AtomicBool>,
    pub(crate) release: Arc<Notify>,
    proof: Arc<Notify>,
    early_before_handshake: Arc<AtomicBool>,
    pub(crate) header_limit: Arc<AtomicU64>,
    advertise: Arc<AtomicBool>,
}
impl Drop for Peer {
    fn drop(&mut self) {
        self.endpoint.close(0u32.into(), b"fixture ended");
        self.tcp.abort();
        self.quic.abort();
        self.relay.abort();
    }
}
impl Peer {
    pub(crate) async fn new() -> Self {
        Self::with_names(vec!["localhost".into(), "127.0.0.1".into()]).await
    }
    pub(crate) async fn new_with_telemetry(telemetry: ReifyTelemetry) -> Self {
        let (listener, front) = fixture_sockets().await;
        Self::on_sockets(
            vec!["localhost".into(), "127.0.0.1".into()],
            listener,
            front,
            Some(telemetry),
        )
        .await
    }
    async fn with_names(names: Vec<String>) -> Self {
        let (listener, front) = fixture_sockets().await;
        Self::on_sockets(names, listener, front, None).await
    }
    pub(crate) async fn ipv6(names: Vec<String>) -> Option<Self> {
        match fixture_sockets_on(std::net::Ipv6Addr::LOCALHOST.into()).await {
            Ok((listener, front)) => Some(Self::on_sockets(names, listener, front, None).await),
            Err(error) => {
                assert!(
                    ipv6_unavailable(&error, IPV6_FAMILY_ERROR),
                    "cannot construct IPv6 fixture: {error}"
                );
                eprintln!("IPv6 loopback unavailable; socket fixture skipped: {error}");
                None
            }
        }
    }
    async fn on_sockets(
        names: Vec<String>,
        listener: TcpListener,
        front: UdpSocket,
        telemetry: Option<ReifyTelemetry>,
    ) -> Self {
        let certificate = rcgen::generate_simple_self_signed(names).unwrap();
        let der = certificate.cert.der().clone();
        let key =
            rustls::pki_types::PrivatePkcs8KeyDer::from(certificate.signing_key.serialize_der());
        let mut tls = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![der.clone()], key.into())
        .unwrap();
        tls.max_early_data_size = u32::MAX;
        tls.alpn_protocols = vec![b"h3".to_vec()];
        let address = listener.local_addr().unwrap();
        let endpoint =
            quinn::Endpoint::server(server_config(tls.clone()), ([127, 0, 0, 1], 0).into())
                .unwrap();
        let back = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let upstream = endpoint.local_addr().unwrap();
        let hold = Arc::new(AtomicBool::new(false));
        let release = Arc::new(Notify::new());
        let flag = hold.clone();
        let wake = release.clone();
        let relay = tokio::spawn(async move {
            let mut request = vec![0u8; 65536];
            let mut response = vec![0u8; 65536];
            let mut remote = None;
            let mut delayed = Vec::new();
            loop {
                tokio::select! {
                    packet = front.recv_from(&mut request) => {
                        let Ok((count, client)) = packet else { return; };
                        remote = Some(client); let _ = back.send_to(&request[..count], upstream).await;
                    }
                    packet = back.recv_from(&mut response) => {
                        let Ok((count, _)) = packet else { return; };
                        if flag.load(Ordering::SeqCst) {
                            if delayed.len() < 64 { delayed.push(response[..count].to_vec()); }
                        } else if let Some(client) = remote { let _ = front.send_to(&response[..count], client).await; }
                    }
                    _ = wake.notified() => {
                        if !flag.load(Ordering::SeqCst) && let Some(client) = remote {
                            for packet in delayed.drain(..) { let _ = front.send_to(&packet, client).await; }
                        }
                    }
                }
            }
        });
        let mut builder = Client::builder().add_root_certificate_der(der.as_ref());
        if let Some(telemetry) = telemetry {
            builder = builder.telemetry(telemetry);
        }
        let client = builder.build().unwrap();
        // SocketAddr preserves brackets for the IPv6 HTTP authority. The
        // default fixture still uses an IPv4 literal to exclude DNS ordering.
        let url = url::Url::parse(&format!("https://{address}/")).unwrap();
        let h2_connections = Arc::new(AtomicUsize::new(0));
        let h3_connections = Arc::new(AtomicUsize::new(0));
        let h2_calls = Arc::new(AtomicUsize::new(0));
        let h3_calls = Arc::new(AtomicUsize::new(0));
        let gate = Arc::new(Notify::new());
        let overlap = Arc::new(Barrier::new(2));
        let proof = Arc::new(Notify::new());
        let early_before_handshake = Arc::new(AtomicBool::new(false));
        let header_limit = Arc::new(AtomicU64::new(65536));
        let advertise = Arc::new(AtomicBool::new(true));
        let mut tcp_tls = tls.clone();
        tcp_tls.max_early_data_size = 0;
        tcp_tls.alpn_protocols = vec![b"h2".to_vec()];
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(tcp_tls));
        let connections = h2_connections.clone();
        let calls = h2_calls.clone();
        let barrier = overlap.clone();
        let advertised = advertise.clone();
        let tcp = tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                connections.fetch_add(1, Ordering::Relaxed);
                let acceptor = acceptor.clone();
                let calls = calls.clone();
                let barrier = barrier.clone();
                let advertised = advertised.clone();
                tokio::spawn(async move {
                    let Ok(tls) = acceptor.accept(socket).await else {
                        return;
                    };
                    let Ok(mut connection) = h2::server::handshake(tls).await else {
                        return;
                    };
                    while let Some(Ok((request, mut respond))) = connection.accept().await {
                        calls.fetch_add(1, Ordering::Relaxed);
                        let barrier = barrier.clone();
                        let advertised = advertised.clone();
                        tokio::spawn(async move {
                            if request.uri().path() == "/overlap" {
                                barrier.wait().await;
                            }
                            let mut response = http::Response::builder()
                                .header("content-length", "2")
                                .header("set-cookie", "one=1")
                                .header("set-cookie", "two=2");
                            if request.uri().path() == "/authority" {
                                response = response.header(
                                    "x-fixture-authority",
                                    request
                                        .uri()
                                        .authority()
                                        .map_or("<missing>", |value| value.as_str()),
                                );
                            }
                            if advertised.load(Ordering::Relaxed) {
                                response = response.header(
                                    "alt-svc",
                                    format!("h3=\":{}\"; ma=3600", address.port()),
                                );
                            }
                            let response = response.body(()).unwrap();
                            if let Ok(mut stream) = respond.send_response(response, false) {
                                let _ = stream.send_data(Bytes::from_static(b"ok"), true);
                            }
                        });
                    }
                });
            }
        });
        let server = endpoint.clone();
        let connections = h3_connections.clone();
        let calls = h3_calls.clone();
        let wait = gate.clone();
        let barrier = overlap.clone();
        let proof_seen = proof.clone();
        let before = early_before_handshake.clone();
        let limit = header_limit.clone();
        let quic = tokio::spawn(async move {
            while let Some(incoming) = server.accept().await {
                connections.fetch_add(1, Ordering::Relaxed);
                let calls = calls.clone();
                let wait = wait.clone();
                let barrier = barrier.clone();
                let proof_seen = proof_seen.clone();
                let before = before.clone();
                let limit = limit.clone();
                tokio::spawn(async move {
                    let Ok(connecting) = incoming.accept() else {
                        return;
                    };
                    let Ok((raw, accepted)) = connecting.into_0rtt() else {
                        return;
                    };
                    let accepted = accepted.shared();
                    let Ok(mut h3) = h3::server::builder()
                        .max_field_section_size(limit.load(Ordering::SeqCst))
                        .send_grease(false)
                        .build(quic::Connection::new(raw.clone(), None))
                        .await
                    else {
                        return;
                    };
                    while let Ok(Some(resolver)) = h3.accept().await {
                        let calls = calls.clone();
                        let wait = wait.clone();
                        let barrier = barrier.clone();
                        let raw = raw.clone();
                        let accepted = accepted.clone();
                        let proof_seen = proof_seen.clone();
                        let before = before.clone();
                        tokio::spawn(async move {
                            let Ok((request, mut stream)) = resolver.resolve_request().await else {
                                return;
                            };
                            calls.fetch_add(1, Ordering::Relaxed);
                            let path = request.uri().path();
                            if path == "/proof" {
                                before.store(
                                    accepted.now_or_never().is_none()
                                        && request
                                            .headers()
                                            .get("early-data")
                                            .is_some_and(|value| value == "1"),
                                    Ordering::SeqCst,
                                );
                                proof_seen.notify_one();
                            }
                            if path == "/overlap" {
                                barrier.wait().await;
                            }
                            if path == "/reset" {
                                raw.close(0x102u32.into(), b"ambiguous after dispatch");
                                return;
                            }
                            if let Some(name) = path.strip_prefix("/interim/") {
                                let mut interim = http::Response::builder().status(
                                    if name == "switching-protocols" {
                                        101
                                    } else {
                                        103
                                    },
                                );
                                interim = match name {
                                    "valid" | "switching-protocols" => interim,
                                    "length-zero" => interim.header("content-length", "0"),
                                    "length-nonzero" => interim.header("content-length", "2"),
                                    "length-malformed" => {
                                        interim.header("content-length", "invalid")
                                    }
                                    "length-duplicate" => interim
                                        .header("content-length", "0")
                                        .header("content-length", "1"),
                                    "length-overflow" => {
                                        interim.header("content-length", "18446744073709551616")
                                    }
                                    _ => interim.header(name, "x"),
                                };
                                if stream
                                    .send_response(interim.body(()).unwrap())
                                    .await
                                    .is_err()
                                {
                                    return;
                                }
                            }
                            let status = if path == "/304" {
                                304
                            } else if path == "/425" && request.headers().contains_key("early-data")
                            {
                                425
                            } else {
                                200
                            };
                            let mut response = http::Response::builder()
                                .status(status)
                                .header("set-cookie", "one=1")
                                .header("set-cookie", "two=2");
                            if path == "/authority" {
                                response = response.header(
                                    "x-fixture-authority",
                                    request
                                        .uri()
                                        .authority()
                                        .map_or("<missing>", |value| value.as_str()),
                                );
                            }
                            if !matches!(path, "/pending" | "/unknown") {
                                response = response.header(
                                    "content-length",
                                    if path == "/short" {
                                        "5"
                                    } else if path == "/long" {
                                        "1"
                                    } else if path == "/zero" {
                                        "0"
                                    } else {
                                        "2"
                                    },
                                );
                            }
                            if stream
                                .send_response(response.body(()).unwrap())
                                .await
                                .is_err()
                            {
                                return;
                            }
                            if path == "/pending" {
                                wait.notified().await;
                            }
                            if request.method() == Method::HEAD || path == "/304" {
                                let _ = stream.finish().await;
                                return;
                            }
                            let _ = stream.send_data(Bytes::from_static(b"ok")).await;
                            let _ = stream.finish().await;
                        });
                    }
                });
            }
        });
        Self {
            client,
            url,
            endpoint,
            tcp,
            quic,
            relay,
            h2_connections,
            h3_connections,
            h2_calls,
            h3_calls,
            tls,
            gate,
            hold,
            release,
            proof,
            early_before_handshake,
            header_limit,
            advertise,
        }
    }
    pub(crate) async fn call(&self, path: &str) -> Response {
        let request = self
            .client
            .get(self.url.join(path).unwrap())
            .build()
            .unwrap();
        self.client
            .execute(
                request,
                Instant::now() + Duration::from_secs(3),
                EarlyDataPolicy::Anonymous,
            )
            .await
            .unwrap()
    }
    pub(crate) async fn seed(&self) {
        let response = self.call("/").await;
        assert_eq!(response.version(), Version::HTTP_2);
        assert_eq!(response.bytes().await.unwrap(), "ok");
    }
    pub(crate) async fn close_quic(&self) {
        let origin = self.client.origin(&self.url).unwrap();
        if origin.state.lock().await.session.is_some() {
            tokio::time::timeout(Duration::from_secs(2), origin.tickets.ready_ticket())
                .await
                .unwrap();
        }
        origin.state.lock().await.session.take();
    }
}
// Select TCP first so its allocator excludes ports unavailable to TCP on Windows.
// Keep rejected listeners reserved so retries cannot select the same port again.
async fn fixture_sockets() -> (TcpListener, UdpSocket) {
    fixture_sockets_on(std::net::Ipv4Addr::LOCALHOST.into())
        .await
        .unwrap()
}
async fn fixture_sockets_on(ip: std::net::IpAddr) -> std::io::Result<(TcpListener, UdpSocket)> {
    let mut rejected = Vec::new();
    let mut last_collision = None;
    for _ in 0..64 {
        let listener = TcpListener::bind(std::net::SocketAddr::new(ip, 0)).await?;
        let address = listener.local_addr()?;
        match UdpSocket::bind(address).await {
            Ok(front) => return Ok((listener, front)),
            Err(error)
                if error.kind() == std::io::ErrorKind::AddrInUse
                    || cfg!(windows) && error.raw_os_error() == Some(10013) =>
            {
                last_collision = Some((address, error));
                rejected.push(listener);
            }
            Err(error) => return Err(error),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AddrInUse,
        format!(
            "could not reserve a shared fixture TCP/UDP port after 64 attempts; last collision: {last_collision:?}"
        ),
    ))
}
pub(crate) fn server_config(tls: rustls::ServerConfig) -> quinn::ServerConfig {
    let crypto = quinn::crypto::rustls::QuicServerConfig::try_from(tls).unwrap();
    let mut config = quinn::ServerConfig::with_crypto(Arc::new(crypto));
    let mut transport = quinn::TransportConfig::default();
    transport
        .max_concurrent_bidi_streams(64u32.into())
        .max_concurrent_uni_streams(8u32.into());
    config.transport_config(Arc::new(transport));
    config
}

#[tokio::test]
async fn h2_negotiates_and_multiplexes_one_connection() {
    let peer = Peer::new().await;
    peer.seed().await;
    // Suppress H3 to exercise the existing TCP connection on both calls.
    peer.client
        .origin(&peer.url)
        .unwrap()
        .state
        .lock()
        .await
        .hint = None;
    let (one, two) = tokio::join!(peer.call("/overlap"), peer.call("/overlap"));
    assert_eq!(one.version(), Version::HTTP_2);
    assert_eq!(two.version(), Version::HTTP_2);
    assert_eq!(one.bytes().await.unwrap(), "ok");
    assert_eq!(two.bytes().await.unwrap(), "ok");
    assert_eq!(peer.h2_connections.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn h3_negotiates_multiplexes_and_preserves_metadata() {
    let peer = Peer::new().await;
    peer.seed().await;
    let mut response = peer.call("/").await;
    assert_eq!(response.version(), Version::HTTP_3);
    assert_eq!(response.url(), &peer.url);
    assert_eq!(response.headers().get_all("set-cookie").iter().count(), 2);
    let connection = response
        .extensions()
        .get::<Observation>()
        .unwrap()
        .quic_connection;
    assert_eq!(response.chunk().await.unwrap().unwrap(), "ok");
    assert!(response.chunk().await.unwrap().is_none());
    let (one, two) = tokio::join!(peer.call("/overlap"), peer.call("/overlap"));
    for response in [one, two] {
        let evidence = *response.extensions().get::<Observation>().unwrap();
        assert_eq!(evidence.quic_connection, connection);
        assert!(evidence.reused_quic);
        assert_eq!(response.bytes().await.unwrap(), "ok");
    }
    assert_eq!(peer.h3_connections.load(Ordering::Relaxed), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn telemetry_records_real_h1_h2_h3_dispatch_protocols_and_latency() {
    let collector = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", collector.local_addr().unwrap());
    let collector_task = tokio::spawn(async move {
        let app = Router::new().route("/v1/{signal}", post(|| async { StatusCode::OK }));
        let _ = axum::serve(collector, app).await;
    });
    let telemetry = ReifyTelemetry::new(&endpoint).unwrap();

    let peer = Peer::new_with_telemetry(telemetry.clone()).await;
    peer.seed().await;
    assert_eq!(peer.call("/").await.version(), Version::HTTP_3);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let http1_task = tokio::spawn(async move {
        let app = Router::new().route("/", axum::routing::get(|| async { "ok" }));
        let _ = axum::serve(listener, app).await;
    });
    let h1_client = Client::builder()
        .telemetry(telemetry.clone())
        .build()
        .unwrap();
    let h1_url = url::Url::parse(&format!("http://{address}/")).unwrap();
    let h1_request = h1_client.get(h1_url).build().unwrap();
    let h1_response = h1_client
        .execute(
            h1_request,
            Instant::now() + Duration::from_secs(3),
            EarlyDataPolicy::Anonymous,
        )
        .await
        .unwrap();
    assert_eq!(h1_response.version(), Version::HTTP_11);

    let metrics = telemetry.prometheus_text().unwrap();
    for protocol in ["h1", "h2", "h3"] {
        assert!(
            metrics.contains(&format!("protocol=\"{protocol}\"")),
            "missing protocol {protocol}: {metrics}"
        );
        assert!(
            metrics.lines().any(|line| {
                line.starts_with("reify_dispatch_duration_seconds_count{")
                    && line.contains("outcome=\"success\"")
                    && line.contains(&format!("protocol=\"{protocol}\""))
                    && line.ends_with(" 1")
            }),
            "missing dispatch latency for {protocol}: {metrics}"
        );
    }
    telemetry.shutdown().unwrap();
    collector_task.abort();
    http1_task.abort();
}

#[tokio::test]
async fn resumed_h3_uses_real_early_api_and_recovers_rejection() {
    let peer = Peer::new().await;
    peer.seed().await;
    assert_eq!(peer.call("/").await.bytes().await.unwrap(), "ok");
    peer.close_quic().await;
    let response = peer.call("/").await;
    assert_eq!(
        response.extensions().get::<Observation>().unwrap().early,
        EarlyData::Accepted
    );
    assert_eq!(response.bytes().await.unwrap(), "ok");
    let mut reject = peer.tls.clone();
    reject.max_early_data_size = 0;
    peer.endpoint.set_server_config(Some(server_config(reject)));
    peer.close_quic().await;
    let response = peer.call("/").await;
    assert_eq!(
        response.extensions().get::<Observation>().unwrap().early,
        EarlyData::RejectedRecovered
    );
    assert_eq!(response.bytes().await.unwrap(), "ok");
    assert_eq!(peer.h3_calls.load(Ordering::Relaxed), 3);
}

#[tokio::test]
async fn early_request_is_decoded_while_every_server_handshake_packet_is_held() {
    let peer = Peer::new().await;
    peer.seed().await;
    peer.call("/").await.bytes().await.unwrap();
    peer.close_quic().await;
    peer.hold.store(true, Ordering::SeqCst);
    let request = peer
        .client
        .get(peer.url.join("/proof").unwrap())
        .build()
        .unwrap();
    let client = peer.client.clone();
    let pending = tokio::spawn(async move {
        client
            .execute(
                request,
                Instant::now() + Duration::from_secs(3),
                EarlyDataPolicy::Anonymous,
            )
            .await
    });
    tokio::time::timeout(Duration::from_secs(2), peer.proof.notified())
        .await
        .unwrap();
    assert!(
        peer.early_before_handshake.load(Ordering::SeqCst),
        "server decoded early request before its handshake confirmed"
    );
    assert!(
        !pending.is_finished(),
        "response cannot be exposed before TLS confirmation"
    );
    peer.hold.store(false, Ordering::SeqCst);
    peer.release.notify_one();
    let response = pending.await.unwrap().unwrap();
    assert_eq!(
        response.extensions().get::<Observation>().unwrap().early,
        EarlyData::Accepted
    );
    assert_eq!(response.bytes().await.unwrap(), "ok");
    assert_eq!(peer.h3_calls.load(Ordering::Relaxed), 2);
}

#[tokio::test]
async fn canceled_pending_read_releases_leases_and_preserves_sibling_streams() {
    let peer = Peer::new().await;
    peer.seed().await;
    let mut pending = peer.call("/pending").await;
    let id = pending
        .extensions()
        .get::<Observation>()
        .unwrap()
        .quic_connection;
    assert!(pending.chunk().now_or_never().is_none());
    drop(pending);
    peer.gate.notify_one();
    let sibling = peer.call("/").await;
    assert_eq!(
        sibling
            .extensions()
            .get::<Observation>()
            .unwrap()
            .quic_connection,
        id
    );
    assert_eq!(sibling.bytes().await.unwrap(), "ok");
    assert_eq!(peer.client.0.active.available_permits(), MAX_ACTIVE);
    assert_eq!(
        peer.client
            .origin(&peer.url)
            .unwrap()
            .streams
            .available_permits(),
        MAX_STREAMS
    );
    assert_eq!(peer.h3_connections.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn body_timeout_uses_original_deadline_and_cancels_immediately() {
    let peer = Peer::new().await;
    peer.seed().await;
    peer.call("/").await.bytes().await.unwrap();
    let request = peer
        .client
        .get(peer.url.join("/pending").unwrap())
        .build()
        .unwrap();
    let deadline = Instant::now() + Duration::from_millis(40);
    let mut response = peer
        .client
        .execute(request, deadline, EarlyDataPolicy::Anonymous)
        .await
        .unwrap();
    assert!(response.chunk().await.is_err());
    assert!(Instant::now().duration_since(deadline) < Duration::from_secs(2));
    assert_eq!(peer.client.0.active.available_permits(), MAX_ACTIVE);
    peer.gate.notify_one();
    assert_eq!(peer.call("/").await.bytes().await.unwrap(), "ok");
}

#[tokio::test]
async fn h3_validates_actual_length_and_no_body_semantics() {
    let peer = Peer::new().await;
    peer.seed().await;
    for path in ["/short", "/long", "/zero"] {
        let response = peer.call(path).await;
        assert!(response.bytes().await.is_err(), "{path} must fail framing");
    }
    let response = peer.call("/unknown").await;
    assert_eq!(response.content_length(), None);
    assert_eq!(response.bytes().await.unwrap(), "ok");
    let response = peer.call("/304").await;
    assert_eq!(response.status(), http::StatusCode::NOT_MODIFIED);
    assert!(response.bytes().await.unwrap().is_empty());
    let request = peer
        .client
        .request(Method::HEAD, peer.url.clone())
        .build()
        .unwrap();
    let response = peer
        .client
        .execute(
            request,
            Instant::now() + Duration::from_secs(2),
            EarlyDataPolicy::Anonymous,
        )
        .await
        .unwrap();
    assert_eq!(response.headers()[header::CONTENT_LENGTH], "2");
    assert_eq!(response.content_length(), Some(0));
    assert!(response.bytes().await.unwrap().is_empty());
}

#[tokio::test]
async fn h3_rejects_forbidden_informational_headers_before_exposing_the_final_response() {
    for name in [
        "valid",
        "connection",
        "proxy-connection",
        "keep-alive",
        "transfer-encoding",
        "upgrade",
        "te",
    ] {
        let peer = Peer::new().await;
        peer.seed().await;
        let request = peer
            .client
            .get(peer.url.join(&format!("/interim/{name}")).unwrap())
            .build()
            .unwrap();
        let result = peer
            .client
            .execute(
                request,
                Instant::now() + Duration::from_secs(3),
                EarlyDataPolicy::Disabled,
            )
            .await;
        if name == "valid" {
            let response = result.unwrap();
            assert_eq!(response.version(), Version::HTTP_3);
            assert_eq!(response.bytes().await.unwrap(), "ok");
        } else {
            assert!(
                result.is_err(),
                "interim {name} must fail header validation"
            );
        }
        assert_eq!(peer.h2_calls.load(Ordering::SeqCst), 1);
        assert_eq!(peer.h3_calls.load(Ordering::SeqCst), 1);
        assert_eq!(peer.client.0.active.available_permits(), MAX_ACTIVE);
    }
}

#[tokio::test]
async fn h3_rejects_informational_content_length_and_switching_protocols() {
    let mut accepted = Vec::new();
    for name in [
        "length-zero",
        "length-nonzero",
        "length-malformed",
        "length-duplicate",
        "length-overflow",
        "switching-protocols",
    ] {
        let peer = Peer::new().await;
        peer.seed().await;
        let request = peer
            .client
            .get(peer.url.join(&format!("/interim/{name}")).unwrap())
            .build()
            .unwrap();
        if let Ok(response) = peer
            .client
            .execute(
                request,
                Instant::now() + Duration::from_secs(3),
                EarlyDataPolicy::Disabled,
            )
            .await
        {
            assert_eq!(response.version(), Version::HTTP_3);
            assert_eq!(response.bytes().await.unwrap(), "ok");
            accepted.push(name);
        }
        assert_eq!(peer.h2_calls.load(Ordering::SeqCst), 1);
        assert_eq!(peer.h3_calls.load(Ordering::SeqCst), 1);
        assert_eq!(peer.client.0.active.available_permits(), MAX_ACTIVE);
    }
    assert!(
        accepted.is_empty(),
        "accepted invalid interim responses: {accepted:?}"
    );
}

#[tokio::test]
async fn credentials_bodies_queries_and_mutations_never_send_early_data() {
    let peer = Peer::new().await;
    peer.seed().await;
    peer.call("/").await.bytes().await.unwrap();
    let mut cases = Vec::new();
    for method in [Method::POST, Method::PUT, Method::PATCH, Method::DELETE] {
        cases.push(
            peer.client
                .request(method, peer.url.clone())
                .build()
                .unwrap(),
        );
    }
    for name in ["authorization", "cookie", "x-custom-token"] {
        cases.push(
            peer.client
                .get(peer.url.clone())
                .header(name, "sensitive")
                .build()
                .unwrap(),
        );
    }
    let mut sensitive = peer
        .client
        .get(peer.url.clone())
        .header("accept", "text/plain")
        .build()
        .unwrap();
    sensitive
        .headers_mut()
        .get_mut("accept")
        .unwrap()
        .set_sensitive(true);
    cases.push(sensitive);
    cases.push(
        peer.client
            .get(peer.url.join("/?token=secret").unwrap())
            .build()
            .unwrap(),
    );
    cases.push(peer.client.get(peer.url.clone()).body("").build().unwrap());
    for request in cases {
        peer.close_quic().await;
        assert!(!early_eligible(&request, EarlyDataPolicy::Anonymous));
        let response = peer
            .client
            .execute(
                request,
                Instant::now() + Duration::from_secs(2),
                EarlyDataPolicy::Anonymous,
            )
            .await
            .unwrap();
        assert_eq!(
            response.extensions().get::<Observation>().unwrap().early,
            EarlyData::NotAttempted
        );
        assert_eq!(response.bytes().await.unwrap(), "ok");
    }
    peer.close_quic().await;
    let request = peer.client.get(peer.url.clone()).build().unwrap();
    let response = peer
        .client
        .execute(
            request,
            Instant::now() + Duration::from_secs(2),
            EarlyDataPolicy::Disabled,
        )
        .await
        .unwrap();
    assert_eq!(
        response.extensions().get::<Observation>().unwrap().early,
        EarlyData::NotAttempted
    );
}

#[tokio::test]
async fn accepted_early_425_is_replaced_once_on_confirmed_connection() {
    let peer = Peer::new().await;
    peer.seed().await;
    peer.call("/").await.bytes().await.unwrap();
    peer.close_quic().await;
    let response = peer.call("/425").await;
    assert_eq!(response.status(), http::StatusCode::OK);
    assert_eq!(
        response.extensions().get::<Observation>().unwrap().early,
        EarlyData::TooEarlyRecovered
    );
    assert_eq!(response.bytes().await.unwrap(), "ok");
    assert_eq!(peer.h3_calls.load(Ordering::Relaxed), 3);
    assert_eq!(peer.h3_connections.load(Ordering::Relaxed), 2);
}

#[tokio::test]
async fn incompatible_accepted_settings_fail_closed_without_tcp_replay() {
    let peer = Peer::new().await;
    peer.seed().await;
    peer.call("/").await.bytes().await.unwrap();
    peer.close_quic().await;
    peer.header_limit.store(4096, Ordering::SeqCst);
    let request = peer.client.get(peer.url.clone()).build().unwrap();
    let error = peer
        .client
        .execute(
            request,
            Instant::now() + Duration::from_secs(2),
            EarlyDataPolicy::Anonymous,
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("SETTINGS"));
    assert_eq!(peer.h2_calls.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn ambiguous_mutation_failure_is_never_replayed_over_tcp() {
    let peer = Peer::new().await;
    peer.seed().await;
    peer.call("/").await.bytes().await.unwrap();
    let request = peer
        .client
        .request(Method::DELETE, peer.url.join("/reset").unwrap())
        .build()
        .unwrap();
    assert!(
        peer.client
            .execute(
                request,
                Instant::now() + Duration::from_secs(2),
                EarlyDataPolicy::Disabled
            )
            .await
            .is_err()
    );
    assert_eq!(peer.h2_calls.load(Ordering::Relaxed), 1);
    assert_eq!(peer.h3_calls.load(Ordering::Relaxed), 2);
}

#[tokio::test]
async fn udp_blackhole_falls_back_before_dispatch_and_suppresses_redial() {
    let peer = Peer::new().await;
    peer.seed().await;
    peer.hold.store(true, Ordering::SeqCst);
    let response = peer.call("/").await;
    assert_eq!(response.version(), Version::HTTP_2);
    assert_eq!(response.bytes().await.unwrap(), "ok");
    assert_eq!(peer.h3_calls.load(Ordering::Relaxed), 0);
    let origin = peer.client.origin(&peer.url).unwrap();
    assert!(origin.state.lock().await.suppressed.is_some());
    let attempts = peer.h3_connections.load(Ordering::Relaxed);
    assert_eq!(peer.call("/").await.bytes().await.unwrap(), "ok");
    assert_eq!(peer.h3_connections.load(Ordering::Relaxed), attempts);
    assert_eq!(peer.h2_calls.load(Ordering::Relaxed), 3);
}

#[test]
fn alt_svc_policy_rejects_untrusted_routes_and_honors_expiry() {
    for invalid in [
        "h3=\"evil.test:443\"",
        "h3=\":444\"",
        "h3=\":443\"; ma=-1",
        "h3=\":443\"; ma=1; ma=2",
        "h3=\":443\"; ma=\"1\"",
    ] {
        let mut headers = http::HeaderMap::new();
        headers.insert("alt-svc", invalid.parse().unwrap());
        assert_eq!(alt_svc(&headers, 443), None, "{invalid}");
    }
    for (value, age) in [
        ("clear", 0),
        ("h3=\":443\"; ma=0", 0),
        ("h3=\":443\"; ma=2", 2),
        ("h3=\":443\"; ma=999999", 86400),
        ("h2=\":443\", h3=\":443\"; ma=5", 5),
    ] {
        let mut headers = http::HeaderMap::new();
        headers.insert("alt-svc", value.parse().unwrap());
        assert_eq!(alt_svc(&headers, 443), Some(Duration::from_secs(age)));
    }
}

#[tokio::test]
async fn bounded_origin_and_exchange_state_rejects_pinned_exhaustion() {
    let client = Client::builder().build().unwrap();
    let mut pinned = Vec::new();
    for port in 1..=MAX_ORIGINS {
        pinned.push(
            client
                .origin(&url::Url::parse(&format!("https://example.test:{port}/")).unwrap())
                .unwrap(),
        );
    }
    let next = url::Url::parse("https://other.test/").unwrap();
    assert!(matches!(
        client.origin(&next),
        Err(ReifyError::CapacityExceeded("HTTP origin registry"))
    ));
    drop(pinned);
    assert!(client.origin(&next).is_ok());
    assert_eq!(client.0.origins.lock().unwrap().len(), MAX_ORIGINS);
    let _all = client
        .0
        .active
        .clone()
        .acquire_many_owned(MAX_ACTIVE as u32)
        .await
        .unwrap();
    let request = client.get("https://example.test/").build().unwrap();
    assert!(matches!(
        client
            .execute(
                request,
                Instant::now() + Duration::from_secs(1),
                EarlyDataPolicy::Disabled
            )
            .await,
        Err(ReifyError::CapacityExceeded("HTTP exchange limit"))
    ));
}

#[tokio::test]
async fn tls_validation_is_required_on_tcp_and_quic() {
    let peer = Peer::new().await;
    let stranger = Client::builder().build().unwrap();
    let request = stranger.get(peer.url.clone()).build().unwrap();
    assert!(
        stranger
            .execute(
                request,
                Instant::now() + Duration::from_secs(1),
                EarlyDataPolicy::Anonymous
            )
            .await
            .is_err()
    );
    // Even a manually seeded route cannot disable QUIC trust validation.
    stranger.origin(&peer.url).unwrap().state.lock().await.hint =
        Some(Instant::now() + Duration::from_secs(30));
    let request = stranger.get(peer.url.clone()).build().unwrap();
    assert!(
        stranger
            .execute(
                request,
                Instant::now() + Duration::from_secs(1),
                EarlyDataPolicy::Anonymous
            )
            .await
            .is_err()
    );
    assert_eq!(peer.h2_calls.load(Ordering::Relaxed), 0);
    assert_eq!(peer.h3_calls.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn pending_chunk_wakes_on_data_and_retains_exact_length_admission() {
    let peer = Peer::new().await;
    peer.seed().await;
    let response = peer.call("/").await;
    assert_eq!(response.content_length(), Some(2));
    response.bytes().await.unwrap();
    let mut pending = peer.call("/pending").await;
    let read = pending.chunk();
    tokio::pin!(read);
    assert!(read.as_mut().now_or_never().is_none());
    let start = Instant::now();
    peer.gate.notify_one();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(5), read)
            .await
            .unwrap()
            .unwrap()
            .unwrap(),
        "ok"
    );
    assert!(
        start.elapsed() < Duration::from_secs(4),
        "read must wake on data, without waiting for its deadline"
    );
}

#[tokio::test]
async fn protected_call_waits_for_private_early_flight_then_uses_confirmed_session() {
    let peer = Peer::new().await;
    peer.seed().await;
    peer.call("/").await.bytes().await.unwrap();
    peer.close_quic().await;
    peer.hold.store(true, Ordering::SeqCst);
    let client = peer.client.clone();
    let url = peer.url.clone();
    let early_request = client.get(url.join("/proof").unwrap()).build().unwrap();
    let first = tokio::spawn(async move {
        client
            .execute(
                early_request,
                Instant::now() + Duration::from_secs(3),
                EarlyDataPolicy::Anonymous,
            )
            .await
    });
    tokio::time::timeout(Duration::from_secs(2), peer.proof.notified())
        .await
        .unwrap();
    let client = peer.client.clone();
    let request = client
        .get(url)
        .header("x-secret", "secret")
        .build()
        .unwrap();
    let second = client.execute(
        request,
        Instant::now() + Duration::from_secs(3),
        EarlyDataPolicy::Disabled,
    );
    tokio::pin!(second);
    assert!(second.as_mut().now_or_never().is_none());
    let origin = peer.client.origin(&peer.url).unwrap();
    assert_eq!(origin.streams.available_permits(), MAX_STREAMS - 2);
    assert_eq!(peer.h3_calls.load(Ordering::Relaxed), 2);
    peer.hold.store(false, Ordering::SeqCst);
    peer.release.notify_one();
    for response in [first.await.unwrap().unwrap(), second.await.unwrap()] {
        assert_eq!(response.bytes().await.unwrap(), "ok");
    }
    assert_eq!(peer.h3_connections.load(Ordering::Relaxed), 2);
    assert_eq!(peer.h3_calls.load(Ordering::Relaxed), 3);
}

#[tokio::test]
async fn expiry_clear_and_stream_limits_are_origin_scoped() {
    let peer = Peer::new().await;
    peer.seed().await;
    let origin = peer.client.origin(&peer.url).unwrap();
    origin.state.lock().await.hint = Some(Instant::now());
    assert_eq!(peer.call("/").await.version(), Version::HTTP_2);
    let response: Response = http::Response::builder()
        .url(peer.url.clone())
        .header("alt-svc", "clear")
        .body("")
        .unwrap()
        .into();
    peer.client.learn(&origin, &response).await;
    assert!(origin.state.lock().await.hint.is_none());
    let other = peer
        .client
        .origin(&url::Url::parse("https://example.test/").unwrap())
        .unwrap();
    assert!(!Arc::ptr_eq(&origin.tickets, &other.tickets));
    assert!(other.state.lock().await.hint.is_none());
    let _all = origin
        .streams
        .clone()
        .acquire_many_owned(MAX_STREAMS as u32)
        .await
        .unwrap();
    let request = peer.client.get(peer.url.clone()).build().unwrap();
    assert!(matches!(
        peer.client
            .execute(
                request,
                Instant::now() + Duration::from_secs(1),
                EarlyDataPolicy::Disabled
            )
            .await,
        Err(ReifyError::CapacityExceeded("HTTP origin stream limit"))
    ));
}

#[tokio::test]
#[ignore = "manual local TLS transport benchmark; run with --release --ignored --nocapture"]
async fn benchmark_transport_pool_and_resumption() {
    let peer = Peer::new().await;
    peer.advertise.store(false, Ordering::Relaxed);
    peer.seed().await;
    for protocol in [Version::HTTP_2, Version::HTTP_3] {
        if protocol == Version::HTTP_3 {
            peer.advertise.store(true, Ordering::Relaxed);
            peer.call("/").await.bytes().await.unwrap();
            peer.call("/").await.bytes().await.unwrap();
        }
        let start = Instant::now();
        let mut latencies = Vec::new();
        for _ in 0..100 {
            let sent = Instant::now();
            let response = peer.call("/").await;
            assert_eq!(response.version(), protocol);
            assert_eq!(response.bytes().await.unwrap(), "ok");
            latencies.push(sent.elapsed().as_micros());
        }
        latencies.sort_unstable();
        println!(
            "{protocol:?}: calls=100 elapsed_us={} p50_us={} p95_us={} tcp_connections={} quic_connections={}",
            start.elapsed().as_micros(),
            latencies[50],
            latencies[95],
            peer.h2_connections.load(Ordering::Relaxed),
            peer.h3_connections.load(Ordering::Relaxed)
        );
    }
    for policy in [EarlyDataPolicy::Disabled, EarlyDataPolicy::Anonymous] {
        let start = Instant::now();
        let mut accepted = 0;
        let mut latencies = Vec::new();
        for _ in 0..20 {
            peer.close_quic().await;
            let request = peer.client.get(peer.url.clone()).build().unwrap();
            let sent = Instant::now();
            let response = peer
                .client
                .execute(request, Instant::now() + Duration::from_secs(3), policy)
                .await
                .unwrap();
            if response.extensions().get::<Observation>().unwrap().early == EarlyData::Accepted {
                accepted += 1;
            }
            assert_eq!(response.bytes().await.unwrap(), "ok");
            latencies.push(sent.elapsed().as_micros());
        }
        latencies.sort_unstable();
        println!(
            "{policy:?}: redials=20 early_accepted={accepted} elapsed_us={} p50_us={} p95_us={}",
            start.elapsed().as_micros(),
            latencies[10],
            latencies[19]
        );
        assert_eq!(
            accepted,
            if policy == EarlyDataPolicy::Anonymous {
                20
            } else {
                0
            }
        );
    }
    assert_eq!(peer.h2_calls.load(Ordering::Relaxed), 102);
    assert_eq!(peer.h3_calls.load(Ordering::Relaxed), 141);
    println!(
        "transport_successes=243 timed_calls=240 control_calls=3 h2_calls=102 h3_calls=141 errors=0"
    );
}

#[tokio::test]
async fn cold_h3_dial_is_single_flight_while_responses_overlap() {
    let peer = Peer::new().await;
    peer.seed().await;
    let (one, two) = tokio::join!(peer.call("/overlap"), peer.call("/overlap"));
    for response in [one, two] {
        assert_eq!(response.version(), Version::HTTP_3);
        assert_eq!(response.bytes().await.unwrap(), "ok");
    }
    assert_eq!(peer.h3_connections.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn trusted_certificate_with_wrong_hostname_is_rejected_on_both_transports() {
    let peer = Peer::with_names(vec!["localhost".into()]).await;
    for quic in [false, true] {
        if quic {
            peer.client
                .origin(&peer.url)
                .unwrap()
                .state
                .lock()
                .await
                .hint = Some(Instant::now() + Duration::from_secs(2));
        }
        let request = peer.client.get(peer.url.clone()).build().unwrap();
        assert!(
            peer.client
                .execute(
                    request,
                    Instant::now() + Duration::from_secs(2),
                    EarlyDataPolicy::Anonymous
                )
                .await
                .is_err()
        );
    }
    assert_eq!(peer.h2_calls.load(Ordering::Relaxed), 0);
    assert_eq!(peer.h3_calls.load(Ordering::Relaxed), 0);
}
