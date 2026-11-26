use reify_core::{ReifyError, cache::CacheKey, domain::Target};
use reify_server::{
    AppBuilder, ReifyServer, prewarmed_app,
    store::{CachedApp, ServerStore},
};
use std::{
    future::Future,
    num::NonZeroUsize,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

fn target() -> Target {
    Target::new(
        "https://news.ycombinator.com/",
        Some("search stories".into()),
    )
    .unwrap()
}

fn profile() -> CachedApp {
    prewarmed_app(target()).unwrap().unwrap().1
}

fn expire(app: &mut CachedApp, mode: usize) {
    match mode {
        0 => {}
        1 => app.ttl = Duration::ZERO,
        2 => {
            app.created_at = Instant::now() - Duration::from_secs(60);
            app.ttl = Duration::from_secs(30);
        }
        3 => app.auth.expires_at = Some(chrono::Utc::now() - chrono::Duration::seconds(1)),
        4 => app.auth.expires_at = Some(chrono::Utc::now()),
        _ => panic!("unknown fixture expiry mode"),
    }
}

#[derive(Default)]
struct ExpiringBuilder {
    mode: AtomicUsize,
    calls: AtomicUsize,
}
impl AppBuilder for ExpiringBuilder {
    fn build(
        &self,
        requested: Target,
    ) -> Pin<Box<dyn Future<Output = Result<CachedApp, ReifyError>> + Send + '_>> {
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let mut app = profile();
            assert_eq!(app.target, requested);
            expire(&mut app, self.mode.load(Ordering::SeqCst));
            Ok(app)
        })
    }
}

fn server(builder: Arc<ExpiringBuilder>) -> ReifyServer {
    ReifyServer::with_builder_and_store(
        builder,
        ServerStore::with_limits(NonZeroUsize::MIN, NonZeroUsize::MIN).unwrap(),
    )
}

#[tokio::test]
async fn expired_cold_compilations_publish_nothing_and_return_admission() {
    for mode in 1..=4 {
        let builder = Arc::new(ExpiringBuilder::default());
        builder.mode.store(mode, Ordering::SeqCst);
        let server = server(builder.clone());
        let key = CacheKey::from_target(&target());
        for _ in 0..40 {
            assert!(matches!(
                server.mount(target()).await,
                Err(ReifyError::ExecutionError(_))
            ));
            assert!(server.store().current(&key).await.is_none());
        }
        builder.mode.store(0, Ordering::SeqCst);
        let fresh = server.mount(target()).await.unwrap();
        assert!(!fresh.cache_hit);
        let warm = server.mount(target()).await.unwrap();
        assert!(warm.cache_hit);
        assert!(Arc::ptr_eq(&fresh.app, &warm.app));
        assert_eq!(builder.calls.load(Ordering::SeqCst), 41);
    }
}

#[tokio::test]
async fn expired_fresh_compilations_preserve_wire_and_document_incumbents() {
    for document in [false, true] {
        let builder = Arc::new(ExpiringBuilder::default());
        let server = server(builder.clone());
        let mut app = profile();
        if document {
            app.tools = reify_synth::SynthEngine::new()
                .synthesize_with_documents(&app.target, &[], &app.auth, &app.target.url, &[])
                .unwrap()
                .tools;
        }
        let key = if document {
            CacheKey::from_document(&target())
        } else {
            CacheKey::from_target(&target())
        };
        server.store().insert(key, app).await.unwrap();
        let incumbent = server.mount(target()).await.unwrap();
        let prepared = server.store().prepared(&key).await.unwrap().unwrap();
        for mode in 1..=4 {
            builder.mode.store(mode, Ordering::SeqCst);
            for _ in 0..10 {
                assert!(matches!(
                    server.mount_fresh(target()).await,
                    Err(ReifyError::ExecutionError(_))
                ));
                assert!(Arc::ptr_eq(
                    &incumbent.app,
                    &server.store().current(&key).await.unwrap()
                ));
                assert!(Arc::ptr_eq(
                    &prepared,
                    &server.store().prepared(&key).await.unwrap().unwrap()
                ));
                let warm = server.mount(target()).await.unwrap();
                assert!(warm.cache_hit);
                assert_eq!(warm.token, incumbent.token);
                if document {
                    assert!(
                        server
                            .store()
                            .current(&CacheKey::from_target(&target()))
                            .await
                            .is_none()
                    );
                }
            }
        }
        builder.mode.store(0, Ordering::SeqCst);
        let fresh = server.mount_fresh(target()).await.unwrap();
        assert!(!fresh.cache_hit);
        assert!(!Arc::ptr_eq(&incumbent.app, &fresh.app));
        assert_eq!(fresh.key, CacheKey::from_target(&target()));
        if document {
            assert!(server.store().current(&key).await.is_none());
        } else {
            assert_eq!(incumbent.token, fresh.token);
        }
        assert_eq!(builder.calls.load(Ordering::SeqCst), 41);
    }
}

#[tokio::test]
async fn expired_fresh_bootstrap_is_sanitized_and_keeps_the_installed_generation() {
    use axum::body::{Body, to_bytes};
    use http::{Request, StatusCode};
    use reify_core::mcp::PROTOCOL_VERSION;
    use serde_json::{Value, json};
    use tower::ServiceExt;

    let builder = Arc::new(ExpiringBuilder::default());
    let server = server(builder.clone());
    let incumbent = server.mount(target()).await.unwrap();
    let prepared = server
        .store()
        .prepared(&incumbent.key)
        .await
        .unwrap()
        .unwrap();
    for mode in 1..=4 {
        builder.mode.store(mode, Ordering::SeqCst);
        let request = Request::post("/mcp")
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream;q=0.5")
            .header("mcp-protocol-version", PROTOCOL_VERSION)
            .header("mcp-method", "tools/call")
            .header("mcp-name", "reify")
            .body(Body::from(serde_json::to_vec(&json!({
                "jsonrpc":"2.0", "id":mode, "method":"tools/call",
                "params":{"name":"reify", "arguments":{"url":target().url,"goal":target().goal,"fresh":true},
                "_meta":{"io.modelcontextprotocol/protocolVersion":PROTOCOL_VERSION,
                    "io.modelcontextprotocol/clientCapabilities":{}}}
            })).unwrap())).unwrap();
        let response = server.router().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["id"], mode);
        assert_eq!(body["result"]["isError"], true);
        assert!(!body.to_string().contains("already expired"));
        assert!(Arc::ptr_eq(
            &incumbent.app,
            &server.store().current(&incumbent.key).await.unwrap()
        ));
        assert!(Arc::ptr_eq(
            &prepared,
            &server
                .store()
                .prepared(&incumbent.key)
                .await
                .unwrap()
                .unwrap()
        ));
    }
    builder.mode.store(0, Ordering::SeqCst);
    let recovered = server.mount_fresh(target()).await.unwrap();
    assert_eq!(recovered.token, incumbent.token);
    assert!(!Arc::ptr_eq(&incumbent.app, &recovered.app));
}

#[tokio::test]
#[ignore = "opt-in release benchmark of rejected expired compilation with a live incumbent"]
async fn benchmark_expired_mount_rejection() {
    const ITERATIONS: usize = 10_000;
    let builder = Arc::new(ExpiringBuilder::default());
    let server = server(builder.clone());
    let requested = target();
    let incumbent = server.mount(requested.clone()).await.unwrap();
    builder.mode.store(1, Ordering::SeqCst);
    let started = Instant::now();
    for _ in 0..ITERATIONS {
        assert!(matches!(
            server.mount_fresh(requested.clone()).await,
            Err(ReifyError::ExecutionError(message)) if message == "compiled application is already expired"
        ));
        assert!(Arc::ptr_eq(
            &incumbent.app,
            &server.store().current(&incumbent.key).await.unwrap()
        ));
    }
    let elapsed = started.elapsed();
    builder.mode.store(0, Ordering::SeqCst);
    let valid = server.mount_fresh(requested).await.unwrap();
    assert!(!valid.cache_hit);
    assert!(!Arc::ptr_eq(&valid.app, &incumbent.app));
    assert_eq!(valid.token, incumbent.token);
    assert_eq!(builder.calls.load(Ordering::SeqCst), ITERATIONS + 2);
    println!(
        "expired_mount_ns_per_rejection={} iterations={ITERATIONS} expected_expiry_rejections={ITERATIONS} control_successes=2 residency=1 preparations=1 unexpected_errors=0",
        elapsed.as_nanos() / ITERATIONS as u128
    );
}
