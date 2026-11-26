use super::*;
use crate::{Client, Config, EarlyDataPolicy, Network};
use std::{io, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::Notify,
    task::{JoinHandle, JoinSet},
    time::{Instant, timeout},
};

struct Task<T>(JoinHandle<T>);
impl<T> Drop for Task<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}
impl<T> Task<T> {
    async fn join(mut self) -> T {
        timeout(Duration::from_secs(4), &mut self.0)
            .await
            .unwrap()
            .unwrap()
    }
}

fn with_slots(template: &Client, url: &url::Url, slots: Arc<Semaphore>) -> Client {
    let mut client = Client::from_config(Config {
        network: Network {
            tls: template.0.config.network.tls.clone(),
            dns: template.0.config.network.dns.clone(),
            endpoints: tokio::sync::OnceCell::new(),
        },
        timeout: template.0.config.timeout,
        connect_timeout: template.0.config.connect_timeout,
        agent: template.0.config.agent.clone(),
    })
    .unwrap();
    // Exercise the production factory for both independent Reqwest pools. No
    // production quota reset or parallel accounting is needed for these tests.
    client.origin(url).unwrap();
    let pool = Arc::get_mut(&mut client.0).unwrap();
    let layer = ConnectLayer { slots };
    pool.requests = pool.config.tcp_with_layer(layer.clone()).unwrap();
    let tcp = pool.config.tcp_with_layer(layer).unwrap();
    let entry = pool.origins.get_mut().unwrap().values_mut().next().unwrap();
    Arc::get_mut(&mut entry.0).unwrap().tcp = tcp;
    client
}
async fn available(slots: &Arc<Semaphore>, count: u32) {
    drop(
        timeout(
            Duration::from_secs(3),
            slots.clone().acquire_many_owned(count),
        )
        .await
        .unwrap()
        .unwrap(),
    );
}
async fn execute(client: &Client, url: url::Url) -> Result<reqwest::Response, ReifyError> {
    client
        .execute(
            client.get(url).build().unwrap(),
            Instant::now() + Duration::from_secs(3),
            EarlyDataPolicy::Disabled,
        )
        .await
}
async fn call(client: &Client, url: url::Url, version: http::Version) {
    let response = execute(client, url).await.unwrap();
    assert_eq!(response.status(), http::StatusCode::OK);
    assert_eq!(response.version(), version);
    assert_eq!(response.bytes().await.unwrap(), "ok");
}
async fn header(stream: &mut (impl AsyncRead + Unpin)) -> io::Result<Option<String>> {
    let mut bytes = Vec::new();
    while bytes.len() < 8192 {
        let mut byte = [0];
        match stream.read(&mut byte).await {
            Ok(0) => break,
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof && bytes.is_empty() => break,
            Err(error) => return Err(error),
            Ok(_) => bytes.push(byte[0]),
        }
        if bytes.ends_with(b"\r\n\r\n") {
            return String::from_utf8(bytes).map(Some).map_err(io::Error::other);
        }
    }
    if bytes.is_empty() {
        Ok(None)
    } else {
        Err(io::Error::other("incomplete or oversized fixture header"))
    }
}
#[derive(Default)]
struct Signals {
    hold_second: std::sync::atomic::AtomicBool,
    second_seen: Notify,
    release_second: Notify,
    second_tls: Notify,
    second_done: Notify,
    release_body: Notify,
    connections: AtomicUsize,
    calls: AtomicUsize,
}
struct H1 {
    url: url::Url,
    root: Vec<u8>,
    signals: Arc<Signals>,
    _task: Task<()>,
}
impl H1 {
    async fn new() -> Self {
        let certificate = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
        let der = certificate.cert.der().clone();
        let key =
            rustls::pki_types::PrivatePkcs8KeyDer::from(certificate.signing_key.serialize_der());
        let mut config = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![der.clone()], key.into())
        .unwrap();
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = url::Url::parse(&format!("https://{}/", listener.local_addr().unwrap())).unwrap();
        let signals = Arc::new(Signals::default());
        let state = signals.clone();
        let task = Task(tokio::spawn(async move {
            let mut owners = JoinSet::new();
            loop {
                tokio::select! {
                    accepted = listener.accept() => {
                        let (socket, _) = accepted.unwrap();
                        let number = state.connections.fetch_add(1, Ordering::SeqCst) + 1;
                        let state = state.clone();
                        let acceptor = acceptor.clone();
                        owners.spawn(async move {
                            let held = number == 2 && state.hold_second.load(Ordering::SeqCst);
                            if held {
                                state.second_seen.notify_one();
                                state.release_second.notified().await;
                            }
                            if let Ok(mut tls) = acceptor.accept(socket).await {
                                if held { state.second_tls.notify_one(); }
                                while let Some(request) = header(&mut tls).await.unwrap() {
                                    state.calls.fetch_add(1, Ordering::SeqCst);
                                    tls.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: keep-alive\r\n\r\n").await.unwrap();
                                    tls.flush().await.unwrap();
                                    if request.starts_with("GET /a ") {
                                        state.release_body.notified().await;
                                    }
                                    tls.write_all(b"ok").await.unwrap();
                                    tls.flush().await.unwrap();
                                }
                            }
                            if held { state.second_done.notify_one(); }
                        });
                    }
                    result = owners.join_next(), if !owners.is_empty() => {
                        result.unwrap().unwrap();
                    }
                }
            }
        }));
        Self {
            url,
            root: der.to_vec(),
            signals,
            _task: task,
        }
    }
    fn client(&self, slots: Arc<Semaphore>, connect_timeout: Duration) -> Client {
        let template = Client::builder()
            .add_root_certificate_der(&self.root)
            .connect_timeout(connect_timeout)
            .build()
            .unwrap();
        with_slots(&template, &self.url, slots)
    }
    async fn event(&self, signal: &Notify) {
        timeout(Duration::from_secs(3), signal.notified())
            .await
            .unwrap();
    }
}

async fn background_race(expire: bool) {
    let peer = H1::new().await;
    peer.signals.hold_second.store(true, Ordering::SeqCst);
    let slots = Arc::new(Semaphore::new(2));
    let client = peer.client(
        slots.clone(),
        if expire {
            Duration::from_millis(400)
        } else {
            Duration::from_secs(20)
        },
    );
    call(&client, peer.url.clone(), http::Version::HTTP_11).await;
    let origin = client.origin(&peer.url).unwrap();
    let weak = Arc::downgrade(&origin);
    let response = execute(&client, peer.url.join("a").unwrap()).await.unwrap();
    assert_eq!(response.status(), http::StatusCode::OK);
    let b_client = client.clone();
    let b_url = peer.url.join("b").unwrap();
    let b = Task(tokio::spawn(async move {
        call(&b_client, b_url, http::Version::HTTP_11).await
    }));
    peer.event(&peer.signals.second_seen).await;
    assert_eq!(slots.available_permits(), 1);
    peer.signals.release_body.notify_one();
    assert_eq!(response.bytes().await.unwrap(), "ok");
    b.join().await;
    assert_eq!(client.0.active.available_permits(), crate::MAX_ACTIVE);
    assert_eq!(origin.streams.available_permits(), crate::MAX_STREAMS);
    drop(origin);
    for port in 1..=crate::MAX_ORIGINS {
        client
            .origin(&url::Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap())
            .unwrap();
    }
    assert!(
        weak.upgrade().is_none(),
        "background work does not pin the evicted origin"
    );
    drop(client);
    assert_eq!(
        slots.available_permits(),
        1,
        "Client drop cannot mint admission"
    );
    if expire {
        available(&slots, 2).await;
        assert_eq!(slots.available_permits(), 2);
        peer.signals.release_second.notify_one();
    } else {
        assert!(slots.clone().try_acquire_many_owned(2).is_err());
        peer.signals.release_second.notify_one();
        peer.event(&peer.signals.second_tls).await;
        available(&slots, 2).await;
    }
    peer.event(&peer.signals.second_done).await;
    assert_eq!(peer.signals.connections.load(Ordering::SeqCst), 2);
    assert_eq!(
        peer.signals.calls.load(Ordering::SeqCst),
        3,
        "no extra HTTP application request"
    );
}
#[tokio::test]
async fn background_tls_retains_admission_past_bodies_eviction_and_client_drop() {
    background_race(false).await;
}
#[tokio::test]
async fn background_tls_keeps_its_finite_connect_timeout_after_client_drop() {
    background_race(true).await;
}

#[tokio::test]
async fn saturated_gate_keeps_warm_h1_and_raw_send_usable_and_rejects_cold_clients() {
    let peer = H1::new().await;
    let slots = Arc::new(Semaphore::new(1));
    let client = peer.client(slots.clone(), Duration::from_secs(5));
    call(&client, peer.url.clone(), http::Version::HTTP_11).await;
    assert_eq!(
        client
            .get(peer.url.clone())
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap(),
        "ok"
    );
    let occupied = slots.clone().try_acquire_owned().unwrap();
    call(&client, peer.url.clone(), http::Version::HTTP_11).await;
    assert_eq!(
        client
            .get(peer.url.clone())
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap(),
        "ok"
    );
    let cold = peer.client(slots.clone(), Duration::from_secs(5));
    assert!(matches!(
        execute(&cold, peer.url.clone()).await,
        Err(ReifyError::CapacityExceeded(CAPACITY))
    ));
    for method in [http::Method::GET, http::Method::POST] {
        let error = cold
            .request(method, peer.url.clone())
            .send()
            .await
            .unwrap_err();
        assert!(error.is_connect());
        assert!(matches!(
            crate::local_capacity(&error),
            Some(ReifyError::CapacityExceeded(CAPACITY))
        ));
    }
    assert_eq!(peer.signals.connections.load(Ordering::SeqCst), 2);
    assert_eq!(peer.signals.calls.load(Ordering::SeqCst), 4);
    drop(occupied);
    call(&cold, peer.url.clone(), http::Version::HTTP_11).await;
    assert_eq!(peer.signals.connections.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn saturated_gate_keeps_warm_h2_usable_and_capacity_does_not_suppress_h3() {
    let mut peer = crate::tests::Peer::new().await;
    let slots = Arc::new(Semaphore::new(1));
    peer.client = with_slots(&peer.client, &peer.url, slots.clone());
    peer.seed().await;
    let origin = peer.client.origin(&peer.url).unwrap();
    let suppression = Instant::now() + Duration::from_secs(60);
    origin.state.lock().await.suppressed = Some(suppression);
    let occupied = slots.clone().try_acquire_owned().unwrap();
    call(&peer.client, peer.url.clone(), http::Version::HTTP_2).await;
    assert_eq!(origin.state.lock().await.suppressed, Some(suppression));
    let cold = with_slots(&peer.client, &peer.url, slots.clone());
    assert!(matches!(
        execute(&cold, peer.url.clone()).await,
        Err(ReifyError::CapacityExceeded(CAPACITY))
    ));
    assert!(
        cold.origin(&peer.url)
            .unwrap()
            .state
            .lock()
            .await
            .suppressed
            .is_none()
    );
    assert_eq!(peer.h2_connections.load(Ordering::SeqCst), 1);
    assert_eq!(peer.h2_calls.load(Ordering::SeqCst), 2);
    drop(occupied);
    origin.state.lock().await.suppressed = None;
    let response = peer.call("/").await;
    assert_eq!(response.version(), http::Version::HTTP_3);
    assert_eq!(response.bytes().await.unwrap(), "ok");
}

#[tokio::test]
async fn genuine_tls_failure_is_not_capacity_and_releases_its_connector() {
    let peer = H1::new().await;
    let slots = Arc::new(Semaphore::new(1));
    let template = Client::builder().build().unwrap();
    let client = with_slots(&template, &peer.url, slots.clone());
    let error = client.get(peer.url.clone()).send().await.unwrap_err();
    assert!(error.is_connect());
    assert!(crate::local_capacity(&error).is_none());
    available(&slots, 1).await;
    let error = execute(&client, peer.url.clone()).await.unwrap_err();
    assert!(!matches!(error, ReifyError::CapacityExceeded(_)));
    available(&slots, 1).await;
    assert_eq!(peer.signals.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn cold_cancellation_exchange_deadline_and_connect_timeout_destroy_socket_owners() {
    for mode in 0..3 {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = url::Url::parse(&format!("https://{}/", listener.local_addr().unwrap())).unwrap();
        let seen = Arc::new(Notify::new());
        let observed = seen.clone();
        let server = Task(tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            observed.notify_one();
            let mut bytes = Vec::new();
            timeout(Duration::from_secs(3), socket.read_to_end(&mut bytes))
                .await
                .unwrap()
                .unwrap();
        }));
        let slots = Arc::new(Semaphore::new(1));
        let template = Client::builder()
            .connect_timeout(if mode == 2 {
                Duration::from_millis(100)
            } else {
                Duration::from_secs(20)
            })
            .build()
            .unwrap();
        let client = with_slots(&template, &url, slots.clone());
        let worker = client.clone();
        let started = Instant::now();
        let pending = Task(tokio::spawn(async move {
            worker
                .execute(
                    worker.get(url).build().unwrap(),
                    Instant::now()
                        + if mode == 1 {
                            Duration::from_millis(100)
                        } else {
                            Duration::from_secs(3)
                        },
                    EarlyDataPolicy::Disabled,
                )
                .await
        }));
        timeout(Duration::from_secs(3), seen.notified())
            .await
            .unwrap();
        assert_eq!(slots.available_permits(), 0);
        if mode == 0 {
            pending.0.abort();
            drop(pending);
        } else {
            let error = pending.join().await.unwrap_err();
            assert!(!matches!(error, ReifyError::CapacityExceeded(_)));
            // Reqwest's equal request timer and the outer deadline may race;
            // either existing error form is valid, but the short cap must win.
            assert!(started.elapsed() < Duration::from_secs(1));
        }
        drop(client);
        server.join().await;
        available(&slots, 1).await;
    }
}

#[tokio::test]
async fn concurrent_independent_clients_cannot_multiply_the_shared_connect_quota() {
    use futures_util::StreamExt;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = url::Url::parse(&format!("https://{}/", listener.local_addr().unwrap())).unwrap();
    let seen = Arc::new(Notify::new());
    let observed = seen.clone();
    let accepted = Arc::new(AtomicUsize::new(0));
    let counted = accepted.clone();
    let server = Task(tokio::spawn(async move {
        let mut owners = futures_util::stream::FuturesUnordered::new();
        for _ in 0..2 {
            let (mut socket, _) = listener.accept().await.unwrap();
            counted.fetch_add(1, Ordering::SeqCst);
            owners.push(async move {
                let mut bytes = Vec::new();
                socket.read_to_end(&mut bytes).await.unwrap();
            });
        }
        observed.notify_one();
        while owners.next().await.is_some() {}
    }));
    let slots = Arc::new(Semaphore::new(2));
    let template = Client::builder()
        .connect_timeout(Duration::from_secs(20))
        .build()
        .unwrap();
    let barrier = Arc::new(tokio::sync::Barrier::new(16));
    let mut jobs = JoinSet::new();
    for _ in 0..16 {
        let client = with_slots(&template, &url, slots.clone());
        let url = url.clone();
        let barrier = barrier.clone();
        jobs.spawn(async move {
            barrier.wait().await;
            execute(&client, url).await
        });
    }
    timeout(Duration::from_secs(3), seen.notified())
        .await
        .unwrap();
    for _ in 0..14 {
        let error = timeout(Duration::from_secs(2), jobs.join_next())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .unwrap_err();
        assert!(matches!(error, ReifyError::CapacityExceeded(CAPACITY)));
    }
    assert_eq!(accepted.load(Ordering::SeqCst), 2);
    assert_eq!(slots.available_permits(), 0);
    jobs.abort_all();
    while let Some(result) = jobs.join_next().await {
        assert!(result.unwrap_err().is_cancelled());
    }
    server.join().await;
    available(&slots, 2).await;
}
