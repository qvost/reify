//! Bound incomplete request headers without limiting handler or response lifetimes.
use axum::{Router, body::Body};
use hyper::{
    body::Incoming,
    service::{Service, service_fn},
};
use hyper_util::{
    rt::{TokioExecutor, TokioIo, TokioTimer},
    server::conn::auto::Builder,
    service::TowerToHyperService,
};
use reify_core::ReifyError;
use std::{
    future::Future,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::{Notify, watch},
    task::JoinSet,
};

const HEADER_BUDGET: Duration = Duration::from_secs(30);

#[derive(Default)]
struct FirstHeaders {
    received: AtomicBool,
    changed: Notify,
}
impl FirstHeaders {
    fn observe(&self) {
        if !self.received.swap(true, Ordering::Release) {
            self.changed.notify_one();
        }
    }
}

pub(crate) async fn serve<F>(
    listener: TcpListener,
    router: Router,
    shutdown: F,
) -> Result<(), ReifyError>
where
    F: Future<Output = ()> + Send + 'static,
{
    let (stop, _) = watch::channel(false);
    let mut connections = JoinSet::new();
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            _ = &mut shutdown => break,
            Some(_) = connections.join_next(), if !connections.is_empty() => {},
            accepted = listener.accept() => match accepted {
                Ok((socket, _)) => {
                    connections.spawn(connection(socket, router.clone(), stop.subscribe()));
                }
                Err(_) => {
                    tracing::warn!("MCP listener temporarily cannot accept connections");
                    tokio::select! {
                        _ = &mut shutdown => break,
                        _ = tokio::time::sleep(Duration::from_secs(1)) => {},
                    }
                }
            },
        }
    }
    drop(listener);
    let _ = stop.send(true);
    while connections.join_next().await.is_some() {}
    Ok(())
}

async fn connection(socket: TcpStream, router: Router, mut shutdown: watch::Receiver<bool>) {
    let first = Arc::<FirstHeaders>::default();
    let observed = first.clone();
    let service = TowerToHyperService::new(router);
    let service = service_fn(move |request: hyper::Request<Incoming>| {
        observed.observe();
        service.call(request.map(Body::new))
    });
    let mut builder = Builder::new(TokioExecutor::new());
    builder
        .http1()
        .timer(TokioTimer::new())
        .header_read_timeout(HEADER_BUDGET);
    let connection = builder.serve_connection_with_upgrades(TokioIo::new(socket), service);
    tokio::pin!(connection);
    let first_deadline = tokio::time::sleep(HEADER_BUDGET);
    tokio::pin!(first_deadline);
    let mut awaiting_first = true;
    loop {
        tokio::select! {
            _ = &mut connection => break,
            _ = shutdown.changed() => {
                connection.as_mut().graceful_shutdown();
                let _ = connection.await;
                break;
            },
            _ = first.changed.notified(), if awaiting_first => awaiting_first = false,
            _ = &mut first_deadline, if awaiting_first => {
                // Service entry may precede notification polling, including a
                // ready timer. Never cancel a handler whose headers arrived.
                if first.received.load(Ordering::Acquire) {
                    awaiting_first = false;
                } else {
                    break;
                }
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Bytes, routing::get};
    use futures_util::stream;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test(start_paused = true)]
    async fn complete_headers_disarm_the_budget_before_a_long_sse_body() {
        let release = Arc::new(Notify::new());
        let released = release.clone();
        let router = Router::new().route(
            "/events",
            get(move || {
                let release = released.clone();
                async move {
                    let chunks = stream::unfold((0, release), |(index, release)| async move {
                        match index {
                            0 => Some((
                                Ok::<_, std::io::Error>(Bytes::from_static(b"data: first\n\n")),
                                (1, release),
                            )),
                            1 => {
                                release.notified().await;
                                Some((Ok(Bytes::from_static(b"data: last\n\n")), (2, release)))
                            }
                            _ => None,
                        }
                    });
                    (
                        [("content-type", "text/event-stream")],
                        Body::from_stream(chunks),
                    )
                }
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (shutdown, stopped) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(serve(listener, router, async move {
            let _ = stopped.await;
        }));
        let mut client = TcpStream::connect(address).await.unwrap();
        client
            .write_all(b"GET /events HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut first = Vec::new();
        while !String::from_utf8_lossy(&first).contains("data: first") {
            let mut bytes = [0; 4096];
            let count = client.read(&mut bytes).await.unwrap();
            assert_ne!(count, 0, "initial SSE event must arrive before EOF");
            first.extend_from_slice(&bytes[..count]);
        }
        shutdown.send(()).unwrap();
        tokio::time::advance(HEADER_BUDGET + Duration::from_secs(1)).await;
        tokio::task::yield_now().await;
        assert!(
            !task.is_finished(),
            "graceful shutdown must drain the active SSE body"
        );
        release.notify_one();
        let mut rest = Vec::new();
        client.read_to_end(&mut rest).await.unwrap();
        assert!(String::from_utf8_lossy(&rest).contains("data: last"));
        task.await.unwrap().unwrap();
    }
}
