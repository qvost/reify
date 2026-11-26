//! Work-counted cold/warm rooted H1/H2 benchmark. Run with `cargo run --release
//! -p reify-transport --example tcp_establishment`; setup is outside timings.
use bytes::Bytes;
use reify_transport::{Client, EarlyDataPolicy};
use std::{
    error::Error,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant as Clock},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::oneshot,
    task::{JoinHandle, JoinSet},
    time::{Instant, timeout},
};

type Failure = Box<dyn Error + Send + Sync>;
struct Fixture {
    url: String,
    root: Vec<u8>,
    connections: Arc<AtomicUsize>,
    calls: Arc<AtomicUsize>,
    stop: Option<oneshot::Sender<()>>,
    server: JoinHandle<Result<(), Failure>>,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}
impl Fixture {
    async fn new(h2: bool) -> Result<Self, Failure> {
        let certificate = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()])?;
        let der = certificate.cert.der().clone();
        let key =
            rustls::pki_types::PrivatePkcs8KeyDer::from(certificate.signing_key.serialize_der());
        let mut config = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(vec![der.clone()], key.into())?;
        config.alpn_protocols = vec![if h2 {
            b"h2".to_vec()
        } else {
            b"http/1.1".to_vec()
        }];
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("https://{}/", listener.local_addr()?);
        let connections = Arc::new(AtomicUsize::new(0));
        let calls = Arc::new(AtomicUsize::new(0));
        let accepted = connections.clone();
        let handled = calls.clone();
        let (stop, mut stopped) = oneshot::channel();
        let server = tokio::spawn(async move {
            let mut owners = JoinSet::new();
            loop {
                tokio::select! {
                    _ = &mut stopped => break,
                    result = listener.accept() => {
                        let (socket, _) = result?;
                        socket.set_nodelay(true)?;
                        accepted.fetch_add(1, Ordering::SeqCst);
                        owners.spawn(serve(socket, acceptor.clone(), h2, handled.clone()));
                    }
                    result = owners.join_next(), if !owners.is_empty() => { result.ok_or("missing owner")???; }
                }
            }
            owners.abort_all();
            while let Some(result) = owners.join_next().await {
                match result {
                    Ok(result) => result?,
                    Err(error) if error.is_cancelled() => {}
                    Err(error) => return Err(error.into()),
                }
            }
            Ok(())
        });
        Ok(Self {
            url,
            root: der.to_vec(),
            connections,
            calls,
            stop: Some(stop),
            server,
        })
    }
    async fn finish(mut self) -> Result<(), Failure> {
        self.stop
            .take()
            .ok_or("missing stop sender")?
            .send(())
            .map_err(|_| "fixture ended early")?;
        timeout(Duration::from_secs(3), &mut self.server).await???;
        Ok(())
    }
}
async fn serve(
    socket: TcpStream,
    acceptor: tokio_rustls::TlsAcceptor,
    h2: bool,
    calls: Arc<AtomicUsize>,
) -> Result<(), Failure> {
    let mut tls = acceptor.accept(socket).await?;
    if h2 {
        let mut connection = h2::server::handshake(tls).await?;
        while let Some(request) = connection.accept().await {
            let (_, mut respond) = request?;
            calls.fetch_add(1, Ordering::SeqCst);
            let response = http::Response::builder()
                .status(200)
                .header("content-length", "2")
                .body(())?;
            respond
                .send_response(response, false)?
                .send_data(Bytes::from_static(b"ok"), true)?;
        }
    } else {
        loop {
            let mut header = Vec::new();
            while !header.ends_with(b"\r\n\r\n") {
                if header.len() == 8192 {
                    return Err("oversized fixture header".into());
                }
                let mut byte = [0];
                if tls.read(&mut byte).await? == 0 {
                    return if header.is_empty() {
                        Ok(())
                    } else {
                        Err("truncated fixture header".into())
                    };
                }
                header.push(byte[0]);
            }
            calls.fetch_add(1, Ordering::SeqCst);
            tls.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: keep-alive\r\n\r\nok",
            )
            .await?;
            tls.flush().await?;
        }
    }
    Ok(())
}
#[tokio::main(worker_threads = 2)]
async fn main() -> Result<(), Failure> {
    let mut total = 0;
    let mut accepted = 0;
    for h2 in [false, true] {
        let protocol = if h2 { "h2" } else { "h1" };
        let version = if h2 {
            http::Version::HTTP_2
        } else {
            http::Version::HTTP_11
        };
        for trial in 0..10 {
            let fixture = Fixture::new(h2).await?;
            let client = Client::builder()
                .add_root_certificate_der(&fixture.root)
                .build()?;
            for sample in 0..11 {
                let start = Clock::now();
                let response = client
                    .execute(
                        client.get(&fixture.url).build()?,
                        Instant::now() + Duration::from_secs(3),
                        EarlyDataPolicy::Disabled,
                    )
                    .await?;
                if response.status().as_u16() != 200 || response.version() != version {
                    return Err("status/protocol mismatch".into());
                }
                if response.bytes().await?.as_ref() != b"ok" {
                    return Err("body mismatch".into());
                }
                let elapsed = start.elapsed().as_nanos();
                total += 1;
                println!(
                    "{{\"protocol\":\"{protocol}\",\"trial\":{trial},\"stage\":\"{}\",\"ns\":{elapsed}}}",
                    if sample == 0 { "cold" } else { "warm" }
                );
            }
            if fixture.calls.load(Ordering::SeqCst) != 11
                || fixture.connections.load(Ordering::SeqCst) != 1
            {
                return Err("fixture work/reuse mismatch".into());
            }
            accepted += fixture.connections.load(Ordering::SeqCst);
            drop(client);
            fixture.finish().await?;
        }
    }
    if (total, accepted) != (220, 20) {
        return Err("aggregate work mismatch".into());
    }
    println!(
        "{{\"checked_calls\":{total},\"body_bytes\":{},\"connections\":{accepted},\"errors\":0}}",
        total * 2
    );
    Ok(())
}
