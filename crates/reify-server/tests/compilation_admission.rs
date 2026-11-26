use axum::body::{Body, to_bytes};
use http::{Request, StatusCode};
use reify_core::{ReifyError, cache::CacheKey, domain::Target, mcp::PROTOCOL_VERSION};
use reify_server::{AppBuilder, MountedApp, ReifyServer, prewarmed_app, store::CachedApp};
use serde_json::{Value, json};
use std::{
    future::Future,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{
    sync::{Semaphore, mpsc},
    task::JoinHandle,
};
use tower::ServiceExt;

const LIMIT: usize = 32;
const WARM: usize = 1_000_000;
type MountTask = JoinHandle<Result<MountedApp, ReifyError>>;

fn target(index: usize) -> Target {
    Target::new(
        "https://news.ycombinator.com",
        Some(format!("search stories {index}")),
    )
    .unwrap()
}
fn profile(target: Target) -> Result<CachedApp, ReifyError> {
    prewarmed_app(target)?
        .map(|(_, app)| app)
        .ok_or_else(|| ReifyError::ExecutionError("fixture profile missing".into()))
}
struct HeldBuilder {
    entered: mpsc::UnboundedSender<CacheKey>,
    release: Semaphore,
    calls: AtomicUsize,
}
impl AppBuilder for HeldBuilder {
    fn build(
        &self,
        target: Target,
    ) -> Pin<Box<dyn Future<Output = Result<CachedApp, ReifyError>> + Send + '_>> {
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.entered
                .send(CacheKey::from_target(&target))
                .map_err(|_| ReifyError::ExecutionError("fixture receiver closed".into()))?;
            self.release
                .acquire()
                .await
                .map_err(|_| ReifyError::ExecutionError("fixture closed".into()))?
                .forget();
            profile(target)
        })
    }
}
fn fixture() -> (
    ReifyServer,
    Arc<HeldBuilder>,
    mpsc::UnboundedReceiver<CacheKey>,
) {
    let (entered, receiver) = mpsc::unbounded_channel();
    let builder = Arc::new(HeldBuilder {
        entered,
        release: Semaphore::new(0),
        calls: AtomicUsize::new(0),
    });
    (
        ReifyServer::with_builder(builder.clone()),
        builder,
        receiver,
    )
}
async fn saturate(
    server: &ReifyServer,
    entered: &mut mpsc::UnboundedReceiver<CacheKey>,
) -> Vec<MountTask> {
    let mut tasks = Vec::new();
    for index in 0..LIMIT {
        let server = server.clone();
        tasks.push(tokio::spawn(
            async move { server.mount(target(index)).await },
        ));
    }
    for _ in 0..LIMIT {
        tokio::time::timeout(Duration::from_secs(2), entered.recv())
            .await
            .unwrap()
            .unwrap();
    }
    tasks
}
async fn finish(builder: &HeldBuilder, tasks: Vec<MountTask>) {
    builder.release.add_permits(tasks.len());
    for task in tasks {
        let mounted = task.await.unwrap().unwrap();
        assert!(!mounted.cache_hit);
        assert_eq!(mounted.app.tools[0].definition.name, "search_stories");
    }
}
fn bootstrap(index: usize, id: usize) -> Request<Body> {
    let target = target(index);
    Request::post("/mcp")
        .header("content-type", "application/json")
        .header("accept", "application/json")
        .header("mcp-method", "tools/call")
        .header("mcp-name", "reify")
        .header("mcp-protocol-version", PROTOCOL_VERSION)
        .body(Body::from(
            json!({
                "jsonrpc":"2.0", "id":id, "method":"tools/call",
                "params":{"name":"reify","arguments":{"url":target.url,"goal":target.goal},"_meta":{
                    "io.modelcontextprotocol/protocolVersion":PROTOCOL_VERSION,
                    "io.modelcontextprotocol/clientCapabilities":{}
                }}
            })
            .to_string(),
        ))
        .unwrap()
}
async fn response(server: &ReifyServer, index: usize) -> Value {
    let response = server.router().oneshot(bootstrap(index, 1)).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn saturated_cold_admission_preserves_warm_mounts_and_sanitizes_mcp_errors() {
    let (server, builder, mut entered) = fixture();
    let app = profile(target(WARM)).unwrap();
    server
        .store()
        .insert(CacheKey::from_target(&app.target), app)
        .await
        .unwrap();
    let warm = server.mount(target(WARM)).await.unwrap();
    assert!(warm.cache_hit);
    let tasks = saturate(&server, &mut entered).await;
    assert_eq!(builder.calls.load(Ordering::SeqCst), LIMIT);
    assert!(matches!(
        server.mount(target(LIMIT)).await,
        Err(ReifyError::CapacityExceeded(_))
    ));
    assert!(matches!(
        server.mount_fresh(target(WARM)).await,
        Err(ReifyError::CapacityExceeded(_))
    ));
    let cached = server.mount(target(WARM)).await.unwrap();
    assert!(cached.cache_hit);
    assert_eq!(cached.token, warm.token);
    let rejected = response(&server, LIMIT).await;
    assert_eq!(rejected["result"]["isError"], true);
    assert!(rejected.get("error").is_none());
    assert!(
        !rejected
            .to_string()
            .contains("website compilation admission")
    );
    let cached = response(&server, WARM).await;
    assert_eq!(cached["result"]["isError"], false);
    assert_eq!(cached["result"]["structuredContent"]["mount"], warm.token);
    assert_eq!(builder.calls.load(Ordering::SeqCst), LIMIT);
    finish(&builder, tasks).await;
}

#[tokio::test]
async fn canceling_a_build_admits_another_key_without_publishing_the_canceled_one() {
    let (server, builder, mut entered) = fixture();
    let mut tasks = saturate(&server, &mut entered).await;
    let canceled = tasks.remove(0);
    canceled.abort();
    assert!(matches!(canceled.await, Err(error) if error.is_cancelled()));
    assert!(
        server
            .store()
            .current(&CacheKey::from_target(&target(0)))
            .await
            .is_none()
    );
    let next = server.clone();
    tasks.push(tokio::spawn(async move { next.mount(target(LIMIT)).await }));
    let key = tokio::time::timeout(Duration::from_secs(2), entered.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(key, CacheKey::from_target(&target(LIMIT)));
    assert_eq!(builder.calls.load(Ordering::SeqCst), LIMIT + 1);
    assert!(matches!(
        server.mount(target(LIMIT + 1)).await,
        Err(ReifyError::CapacityExceeded(_))
    ));
    finish(&builder, tasks).await;
}

#[tokio::test(start_paused = true)]
async fn mount_timeouts_release_all_admission_and_publish_no_partial_generation() {
    let (server, builder, mut entered) = fixture();
    let tasks = saturate(&server, &mut entered).await;
    tokio::time::advance(Duration::from_secs(46)).await;
    for task in tasks {
        let error = match task.await.unwrap() {
            Err(error) => error,
            Ok(_) => panic!("held build unexpectedly completed"),
        };
        assert!(
            matches!(error, ReifyError::ExecutionError(ref text) if text.contains("timed out"))
        );
    }
    for index in 0..LIMIT {
        assert!(
            server
                .store()
                .current(&CacheKey::from_target(&target(index)))
                .await
                .is_none()
        );
    }
    builder.release.add_permits(1);
    let mounted = server.mount(target(LIMIT)).await.unwrap();
    assert!(!mounted.cache_hit);
    assert_eq!(builder.calls.load(Ordering::SeqCst), LIMIT + 1);
}

struct FailingBuilder {
    invalid: bool,
    calls: AtomicUsize,
}
impl AppBuilder for FailingBuilder {
    fn build(
        &self,
        _target: Target,
    ) -> Pin<Box<dyn Future<Output = Result<CachedApp, ReifyError>> + Send + '_>> {
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.invalid {
                profile(target(WARM))
            } else {
                Err(ReifyError::ExecutionError("fixture failure".into()))
            }
        })
    }
}
#[tokio::test]
async fn builder_failures_and_invalid_output_return_their_admission() {
    for invalid in [false, true] {
        let builder = Arc::new(FailingBuilder {
            invalid,
            calls: AtomicUsize::new(0),
        });
        let server = ReifyServer::with_builder(builder.clone());
        for index in 0..LIMIT + 8 {
            assert!(matches!(
                server.mount(target(index)).await,
                Err(ReifyError::ExecutionError(_))
            ));
            assert!(
                server
                    .store()
                    .current(&CacheKey::from_target(&target(index)))
                    .await
                    .is_none()
            );
        }
        assert_eq!(builder.calls.load(Ordering::SeqCst), LIMIT + 8);
    }
}

#[tokio::test]
#[ignore = "opt-in release benchmark of warm HTTP bootstrap under cold saturation"]
async fn benchmark_warm_bootstrap_under_cold_saturation() {
    let (server, builder, mut entered) = fixture();
    let app = profile(target(WARM)).unwrap();
    server
        .store()
        .insert(CacheKey::from_target(&app.target), app)
        .await
        .unwrap();
    let warm = server.mount(target(WARM)).await.unwrap();
    let tasks = saturate(&server, &mut entered).await;
    assert!(matches!(
        server.mount(target(LIMIT)).await,
        Err(ReifyError::CapacityExceeded(_))
    ));
    assert_eq!(
        response(&server, WARM).await["result"]["structuredContent"]["mount"],
        warm.token
    );
    let router = server.router();
    let iterations = 10_000;
    let start = Instant::now();
    for id in 0..iterations {
        let result = router.clone().oneshot(bootstrap(WARM, id)).await.unwrap();
        assert_eq!(result.status(), StatusCode::OK);
        let bytes = to_bytes(result.into_body(), 1024 * 1024).await.unwrap();
        let result: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(result["id"], id);
        assert_eq!(result["result"]["isError"], false);
        assert_eq!(result["result"]["structuredContent"]["mount"], warm.token);
        assert_eq!(
            result["result"]["structuredContent"]["tools"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            result["result"]["structuredContent"]["tools"][0]["name"],
            "search_stories"
        );
    }
    let elapsed = start.elapsed();
    assert_eq!(builder.calls.load(Ordering::SeqCst), LIMIT);
    println!(
        "warm_bootstrap_ns_per_request={} iterations={iterations} held_builds={LIMIT} expected_rejections=1 errors=0",
        elapsed.as_nanos() / iterations as u128
    );
    finish(&builder, tasks).await;
}
