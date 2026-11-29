use super::*;

fn observed(key: CacheKey, source: &Arc<CachedApp>) -> PendingRecovery {
    PendingRecovery::observed(DriftEvent::AuthDrift { key, status: 401 }, source)
}

#[tokio::test]
async fn fixed_queue_projection_keeps_weak_evidence_and_public_manual_compatibility() {
    assert_eq!(
        std::mem::size_of::<PendingRecovery>(),
        std::mem::size_of::<CacheKey>() + std::mem::size_of::<Option<Weak<CachedApp>>>()
    );
    let store = ServerStore::new();
    let (entered, _observed) = mpsc::unbounded_channel();
    let coordinator = SelfHealingCoordinator::new(
        store.clone(),
        Arc::new(ControlledBuilder { entered }),
        Duration::ZERO,
    );
    // Own the actual receiver to inspect what the public methods enqueue. No
    // worker consumes it, just as after lazy startup transfers receiver ownership.
    let mut receiver = coordinator.inner.receiver.lock().unwrap().take().unwrap();
    let source = Arc::new(app(target(0, 0)));
    let key = source.key();
    let evidence = Arc::downgrade(&source);
    for _ in 0..64 {
        assert!(coordinator.submit_observed(
            DriftEvent::SchemaDrift {
                key,
                status: 400,
                reason: "not retained in the queue".repeat(1_024),
            },
            &source
        ));
    }
    assert!(coordinator.submit_observed(DriftEvent::AuthDrift { key, status: 401 }, &source));
    assert_eq!(
        receiver.len(),
        1,
        "duplicate keys must share one queue slot"
    );
    assert_eq!(Arc::strong_count(&source), 1);
    drop(source);
    assert!(evidence.upgrade().is_none());
    let pending = receiver.try_recv().unwrap();
    assert_eq!(pending.key, key);
    assert!(pending.expected.is_some());
    assert!(pending.current(&store).await.is_none());
    assert!(receiver.try_recv().is_err());
    coordinator.inner.queued.lock().unwrap().remove(&key);
    assert!(coordinator.submit(DriftEvent::SchemaDrift {
        key,
        status: 400,
        reason: "manual".into()
    }));
    let manual = receiver.try_recv().unwrap();
    assert!(manual.expected.is_none());
    store.insert(key, app(target(0, 0))).await.unwrap();
    let current = store.current(&key).await.unwrap();
    assert!(Arc::ptr_eq(
        &manual.current(&store).await.unwrap(),
        &current
    ));
}

#[test]
fn observed_submission_without_a_runtime_releases_its_evidence() {
    assert!(tokio::runtime::Handle::try_current().is_err());
    let (entered, _observed) = mpsc::unbounded_channel();
    let coordinator = SelfHealingCoordinator::new(
        ServerStore::new(),
        Arc::new(ControlledBuilder { entered }),
        Duration::ZERO,
    );
    let source = Arc::new(app(target(0, 0)));
    assert!(!coordinator.submit_observed(
        DriftEvent::AuthDrift {
            key: source.key(),
            status: 401
        },
        &source
    ));
    assert!(!coordinator.submit(DriftEvent::AuthDrift {
        key: source.key(),
        status: 401
    }));
    assert_eq!(Arc::strong_count(&source), 1);
    assert_eq!(Arc::weak_count(&source), 0);
    assert!(coordinator.inner.task.lock().unwrap().is_none());
}

#[tokio::test]
async fn observed_selection_accepts_the_stale_installed_generation() {
    let store = ServerStore::new();
    let mut expired = app(target(0, 0));
    expired.ttl = Duration::ZERO;
    let key = expired.key();
    store.insert(key, expired).await.unwrap();
    assert!(store.snapshot(&key).await.is_none());
    let source = store.current(&key).await.unwrap();
    assert!(Arc::ptr_eq(
        &observed(key, &source).current(&store).await.unwrap(),
        &source
    ));
}

#[tokio::test]
async fn observed_selection_rejects_wrong_keys_missing_rows_and_dead_evidence() {
    let store = ServerStore::new();
    let first = app(target(0, 0));
    let key = first.key();
    store.insert(key, first).await.unwrap();
    let source = store.current(&key).await.unwrap();
    let other = app(target(1, 0));
    let other_key = other.key();
    store.insert(other_key, other).await.unwrap();
    assert!(observed(other_key, &source).current(&store).await.is_none());
    store.invalidate(&key).await;
    assert!(observed(key, &source).current(&store).await.is_none());
    let pending = observed(key, &source);
    let weak = Arc::downgrade(&source);
    drop(source);
    assert!(weak.upgrade().is_none());
    store.insert(key, app(target(0, 0))).await.unwrap();
    assert!(pending.current(&store).await.is_none());
}

#[tokio::test(start_paused = true)]
async fn queued_observations_cannot_retarget_replacement_or_invalidate_remount_generations() {
    for invalidate in [false, true] {
        let store = ServerStore::new();
        let apps = [app(target(0, 0)), app(target(1, 0)), app(target(2, 0))];
        let keys = apps.each_ref().map(CachedApp::key);
        for app in apps.clone() {
            store.insert(app.key(), app).await.unwrap();
        }
        let source = store.current(&keys[2]).await.unwrap();
        let (entered, mut observed_jobs) = mpsc::unbounded_channel();
        let (sender, receiver) = mpsc::channel(64);
        let task = tokio::spawn(worker(
            receiver,
            store.clone(),
            Arc::new(ControlledBuilder { entered }),
            AuthorityRegistry::bounded(3, Duration::from_secs(30)),
        ));
        sender.send(drift(keys[0])).await.unwrap();
        sender.send(drift(keys[1])).await.unwrap();
        let first = start(&mut observed_jobs).await;
        let second = start(&mut observed_jobs).await;
        sender.send(observed(keys[2], &source)).await.unwrap();
        if invalidate {
            store.invalidate(&keys[2]).await;
        }
        store.insert(keys[2], apps[2].clone()).await.unwrap();
        let replacement = store.current(&keys[2]).await.unwrap();
        assert!(!Arc::ptr_eq(&source, &replacement));
        finish(first, Outcome::Failure).await;
        finish(second, Outcome::Failure).await;
        no_start(&mut observed_jobs).await;
        assert!(Arc::ptr_eq(
            &replacement,
            &store.current(&keys[2]).await.unwrap()
        ));
        // Discarding stale evidence must not consume the third authority slot.
        sender.send(drift(keys[2])).await.unwrap();
        let manual = start(&mut observed_jobs).await;
        assert_eq!(manual.target, replacement.target);
        finish(manual, Outcome::Failure).await;
        sender.send(drift(keys[2])).await.unwrap();
        no_start(&mut observed_jobs).await;
        drop(sender);
        task.await.unwrap();
    }
}

#[tokio::test(start_paused = true)]
async fn an_admitted_observation_still_loses_cas_to_a_newer_generation() {
    let store = ServerStore::new();
    let mut expired = app(target(0, 0));
    expired.ttl = Duration::ZERO;
    expired
        .auth
        .cookies
        .insert("session".into(), "obsolete-secret".into());
    let key = expired.key();
    store.insert(key, expired).await.unwrap();
    let source = store.current(&key).await.unwrap();
    let weak = Arc::downgrade(&source);
    let (entered, mut observed_jobs) = mpsc::unbounded_channel();
    let (sender, receiver) = mpsc::channel(64);
    let task = tokio::spawn(worker(
        receiver,
        store.clone(),
        Arc::new(ControlledBuilder { entered }),
        AuthorityRegistry::new(Duration::from_secs(30)),
    ));
    sender.send(observed(key, &source)).await.unwrap();
    let active = start(&mut observed_jobs).await;
    drop(source);
    store.insert(key, app(target(0, 0))).await.unwrap();
    let replacement = store.current(&key).await.unwrap();
    finish(active, Outcome::Success(Box::new(app(target(0, 0))))).await;
    sender.send(drift(key)).await.unwrap();
    no_start(&mut observed_jobs).await;
    assert!(Arc::ptr_eq(
        &replacement,
        &store.current(&key).await.unwrap()
    ));
    assert!(weak.upgrade().is_none());
    drop(sender);
    task.await.unwrap();
}

async fn check_protocol_observation(accept: &str) {
    use axum::{
        Json, Router,
        body::{Body, to_bytes},
        http::{Request, StatusCode},
        routing::get,
    };
    use reify_core::{
        domain::{AuthContext, CapturedFrame, ResourceType},
        mcp::PROTOCOL_VERSION,
    };
    use serde_json::json;
    use tower::ServiceExt;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let upstream = tokio::spawn(async move {
        axum::serve(
            listener,
            Router::new().route(
                "/api/items",
                get(|| async {
                    (
                        StatusCode::UNAUTHORIZED,
                        Json(json!({"error":"authentication required"})),
                    )
                }),
            ),
        )
        .await
        .unwrap();
    });
    let target = Target::new(&base, None).unwrap();
    let frame = CapturedFrame {
        id: uuid::Uuid::new_v4(),
        url: format!("{base}/api/items?q=observed").parse().unwrap(),
        method: "GET".into(),
        request_headers: HashMap::new(),
        request_body: None,
        status_code: 200,
        response_headers: HashMap::new(),
        response_body: Some(json!({"items":[]})),
        timestamp: chrono::Utc::now(),
        resource_type: ResourceType::Fetch,
    };
    let auth = AuthContext::default();
    let mut tools = reify_synth::SynthEngine::new()
        .synthesize(&target, &[frame], &auth)
        .unwrap()
        .tools;
    assert_eq!(tools.len(), 1);
    tools[0].definition.name = "fetch_items".into();
    let app = CachedApp {
        target: target.clone(),
        tools,
        auth,
        created_at: std::time::Instant::now(),
        ttl: Duration::from_secs(60),
        rendered_document: None,
    };
    let key = app.key();
    let store = ServerStore::new();
    store.insert(key, app).await.unwrap();
    let (entered, mut observed_jobs) = mpsc::unbounded_channel();
    let server = crate::ReifyServer::with_builder_and_store(
        Arc::new(ControlledBuilder { entered }),
        store.clone(),
    );
    let mut queue = server
        .state
        .healing
        .inner
        .receiver
        .lock()
        .unwrap()
        .take()
        .unwrap();
    let mounted = server.mount(target).await.unwrap();
    assert!(mounted.cache_hit);
    let request = Request::post("/mcp").header("content-type", "application/json")
        .header("accept", accept).header("mcp-protocol-version", PROTOCOL_VERSION)
        .header("mcp-method", "tools/call").header("mcp-name", "fetch_items")
        .body(Body::from(serde_json::to_vec(&json!({"jsonrpc":"2.0","id":11,"method":"tools/call",
            "params":{"name":"fetch_items","arguments":{"q":"sample"},"_meta":{
                "reify/mount":mounted.token,"io.modelcontextprotocol/protocolVersion":PROTOCOL_VERSION,
                "io.modelcontextprotocol/clientCapabilities":{}}}})).unwrap())).unwrap();
    let response = server.router().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let content_type = response.headers()["content-type"]
        .to_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        content_type.starts_with("text/event-stream"),
        accept.starts_with("text/event-stream")
    );
    let text = String::from_utf8(
        to_bytes(response.into_body(), 1024 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(text.contains("\"isError\":true"), "{text}");
    let pending = queue.try_recv().unwrap();
    assert_eq!(pending.key, key);
    assert!(pending.expected.is_some());
    assert!(Arc::ptr_eq(
        &pending.current(&store).await.unwrap(),
        &mounted.app
    ));
    store.insert(key, (*mounted.app).clone()).await.unwrap();
    assert!(pending.current(&store).await.is_none());
    assert!(queue.try_recv().is_err());
    assert!(observed_jobs.try_recv().is_err());
    upstream.abort();
    let _ = upstream.await;
}

#[tokio::test]
async fn buffered_tool_failure_enqueues_its_exact_observed_generation() {
    check_protocol_observation("application/json, text/event-stream;q=0.5").await;
}

#[tokio::test]
async fn streaming_tool_failure_enqueues_its_exact_observed_generation() {
    check_protocol_observation("text/event-stream, application/json;q=0.5").await;
}

#[test]
#[ignore = "opt-in release benchmark of fixed observation projection and full queue rotation"]
fn benchmark_observation_queue_rotation() {
    const ITERATIONS: usize = 100_000;
    let source = Arc::new(app(target(0, 0)));
    let key = source.key();
    let event = || DriftEvent::SchemaDrift {
        key,
        status: 400,
        reason: "upstream schema rejection".into(),
    };
    let (sender, mut receiver) = mpsc::channel(64);
    for _ in 0..64 {
        assert!(
            sender
                .try_send(PendingRecovery::observed(event(), &source))
                .is_ok()
        );
    }
    assert!(
        sender
            .try_send(PendingRecovery::observed(event(), &source))
            .is_err()
    );
    let started = std::time::Instant::now();
    for _ in 0..ITERATIONS {
        let pending = receiver.try_recv().unwrap();
        assert_eq!(pending.key, key);
        assert!(Arc::ptr_eq(
            &pending.expected.as_ref().unwrap().upgrade().unwrap(),
            &source
        ));
        assert!(
            sender
                .try_send(PendingRecovery::observed(
                    std::hint::black_box(event()),
                    &source
                ))
                .is_ok()
        );
        assert_eq!(sender.capacity(), 0);
    }
    println!(
        "observation_queue_ns_per_iteration={} iterations={ITERATIONS} capacity=64 payload_bytes={} expected_rejections=1 errors=0",
        started.elapsed().as_nanos() / ITERATIONS as u128,
        std::mem::size_of::<PendingRecovery>()
    );
    assert_eq!(Arc::strong_count(&source), 1);
}
