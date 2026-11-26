use axum::body::{Body, to_bytes};
use http::{Request, StatusCode};
use reify_core::{ReifyError, cache::CacheKey, domain::Target, mcp::PROTOCOL_VERSION};
use reify_server::{
    AppBuilder, ReifyServer, prewarmed_app,
    store::{CachedApp, ServerStore},
};
use serde_json::{Value, json};
use std::{
    future::Future,
    num::NonZeroUsize,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Instant,
};
use tower::ServiceExt;

#[derive(Default)]
struct Profiles {
    calls: AtomicUsize,
    documents: bool,
    fail_live: AtomicBool,
}
impl AppBuilder for Profiles {
    fn build(
        &self,
        target: Target,
    ) -> Pin<Box<dyn Future<Output = Result<CachedApp, ReifyError>> + Send + '_>> {
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let mut app = profile(target)?;
            if self.documents {
                app.tools = reify_synth::SynthEngine::new()
                    .synthesize_with_documents(&app.target, &[], &app.auth, &app.target.url, &[])?
                    .tools;
            }
            Ok(app)
        })
    }

    fn build_live(
        &self,
        target: Target,
    ) -> Pin<Box<dyn Future<Output = Result<CachedApp, ReifyError>> + Send + '_>> {
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.fail_live.load(Ordering::SeqCst) {
                return Err(ReifyError::ExecutionError("private fixture failure".into()));
            }
            profile(target)
        })
    }
}

fn target(index: usize) -> Target {
    Target::new(
        "https://news.ycombinator.com/",
        Some(format!("search stories {index}")),
    )
    .unwrap()
}
fn profile(target: Target) -> Result<CachedApp, ReifyError> {
    prewarmed_app(target)?
        .map(|(_, app)| app)
        .ok_or_else(|| ReifyError::ExecutionError("missing fixture profile".into()))
}
fn limited(builder: Arc<Profiles>) -> ReifyServer {
    ReifyServer::with_builder_and_store(
        builder,
        ServerStore::with_limits(NonZeroUsize::MIN, NonZeroUsize::MIN).unwrap(),
    )
}
async fn bootstrap(server: &ReifyServer, index: usize) -> Value {
    let target = target(index);
    let request = Request::post("/mcp")
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", PROTOCOL_VERSION)
        .header("mcp-method", "tools/call")
        .header("mcp-name", "reify")
        .body(Body::from(
            serde_json::to_vec(&json!({
                "jsonrpc":"2.0", "id":index, "method":"tools/call",
                "params":{"name":"reify", "arguments":{"url":target.url, "goal":target.goal},
                    "_meta":{"io.modelcontextprotocol/protocolVersion":PROTOCOL_VERSION,
                        "io.modelcontextprotocol/clientCapabilities":{}}}
            }))
            .unwrap(),
        ))
        .unwrap();
    let response = server.router().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["id"], index);
    body
}

#[tokio::test]
async fn full_store_keeps_warm_mounts_and_same_key_fresh_replacement_usable() {
    let builder = Arc::new(Profiles::default());
    let server = limited(builder.clone());
    let first = server.mount(target(0)).await.unwrap();
    assert!(matches!(
        server.mount(target(1)).await,
        Err(ReifyError::CapacityExceeded(
            "application generation residency"
        ))
    ));
    assert!(
        server
            .store()
            .snapshot(&CacheKey::from_target(&target(1)))
            .await
            .is_none()
    );
    let warm = server.mount(target(0)).await.unwrap();
    assert!(warm.cache_hit);
    assert_eq!(warm.token, first.token);
    assert_eq!(builder.calls.load(Ordering::SeqCst), 2);
    let failure = bootstrap(&server, 1).await;
    assert_eq!(failure["result"]["isError"], true);
    assert!(!failure.to_string().contains("residency"));
    assert!(!failure.to_string().contains("Capacity"));
    let success = bootstrap(&server, 0).await;
    assert_ne!(success["result"]["isError"], true);
    assert_eq!(success["result"]["structuredContent"]["mount"], first.token);
    let fresh = server.mount_fresh(target(0)).await.unwrap();
    assert!(!fresh.cache_hit);
    assert_eq!(fresh.token, first.token);
    assert!(!Arc::ptr_eq(&fresh.app, &first.app));
    assert!(Arc::ptr_eq(
        &fresh.app,
        &server.store().snapshot(&fresh.key).await.unwrap()
    ));
}

#[tokio::test]
async fn fresh_wire_mount_atomically_replaces_a_document_in_one_slot() {
    let server = limited(Arc::new(Profiles {
        documents: true,
        ..Default::default()
    }));
    let doc = server.mount(target(0)).await.unwrap();
    assert_eq!(doc.key, CacheKey::from_document(&target(0)));
    let old = server.store().prepared(&doc.key).await.unwrap().unwrap();
    let wire = server.mount_fresh(target(0)).await.unwrap();
    assert_eq!(wire.key, CacheKey::from_target(&target(0)));
    assert_ne!(doc.key, wire.key);
    assert!(server.store().current(&doc.key).await.is_none());
    assert!(server.store().prepared(&wire.key).await.unwrap().is_some());
    let warm = server.mount(target(0)).await.unwrap();
    assert!(warm.cache_hit);
    assert_eq!(warm.token, wire.token);
    assert!(Arc::ptr_eq(&doc.app, &old.app));
}

#[tokio::test]
async fn failed_fresh_build_preserves_the_existing_document_at_capacity() {
    let builder = Arc::new(Profiles {
        documents: true,
        ..Default::default()
    });
    let server = limited(builder.clone());
    let doc = server.mount(target(0)).await.unwrap();
    let prepared = server.store().prepared(&doc.key).await.unwrap().unwrap();
    builder.fail_live.store(true, Ordering::SeqCst);
    assert!(matches!(
        server.mount_fresh(target(0)).await,
        Err(ReifyError::ExecutionError(_))
    ));
    assert!(Arc::ptr_eq(
        &prepared,
        &server.store().prepared(&doc.key).await.unwrap().unwrap()
    ));
    let warm = server.mount(target(0)).await.unwrap();
    assert!(warm.cache_hit);
    assert_eq!(warm.token, doc.token);
    builder.fail_live.store(false, Ordering::SeqCst);
    assert!(server.mount_fresh(target(0)).await.is_ok());
}

#[tokio::test]
async fn trusted_preloads_share_server_capacity_and_clone_admission() {
    let builder = Arc::new(Profiles::default());
    let store = ServerStore::with_limits(NonZeroUsize::MIN, NonZeroUsize::MIN).unwrap();
    let first = profile(target(0)).unwrap();
    let key = CacheKey::from_target(&first.target);
    store.insert(key, first).await.unwrap();
    let server = ReifyServer::with_builder_and_store(builder.clone(), store.clone());
    let mounted = server.mount(target(0)).await.unwrap();
    assert!(mounted.cache_hit);
    let next = profile(target(1)).unwrap();
    assert!(matches!(
        store
            .clone()
            .insert(CacheKey::from_target(&next.target), next)
            .await,
        Err(ReifyError::CapacityExceeded(
            "application generation residency"
        ))
    ));
    assert_eq!(builder.calls.load(Ordering::SeqCst), 0);
    assert_eq!(server.mount(target(0)).await.unwrap().token, mounted.token);
    store.invalidate(&key).await;
    let remounted = server.mount(target(1)).await.unwrap();
    assert!(!remounted.cache_hit);
    assert_ne!(remounted.key, key);
    assert_eq!(builder.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
#[ignore = "opt-in release benchmark of replacement/prepared reads at full store capacity"]
async fn benchmark_full_store_replacement() {
    const ENTRIES: usize = 1_024;
    const ITERATIONS: usize = 10_000;
    let store = ServerStore::new();
    let source = profile(target(0)).unwrap();
    let key = CacheKey::from_target(&source.target);
    for index in 0..ENTRIES {
        let app = profile(target(index)).unwrap();
        store
            .insert(CacheKey::from_target(&app.target), app)
            .await
            .unwrap();
    }
    let extra = profile(target(ENTRIES)).unwrap();
    assert!(matches!(
        store
            .insert(CacheKey::from_target(&extra.target), extra)
            .await,
        Err(ReifyError::CapacityExceeded(
            "application generation residency"
        ))
    ));
    let started = Instant::now();
    for _ in 0..ITERATIONS {
        store.insert(key, source.clone()).await.unwrap();
        let prepared = store.prepared(&key).await.unwrap().unwrap();
        assert_eq!(prepared.app.tools.len(), 1);
        assert_eq!(prepared.app.tools[0].definition.name, "search_stories");
    }
    println!(
        "full_store_ns_per_replacement={} entries={ENTRIES} iterations={ITERATIONS} expected_rejections=1 errors=0",
        started.elapsed().as_nanos() / ITERATIONS as u128
    );
}
