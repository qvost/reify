use super::*;
use reify_core::domain::workflow::WorkflowRecipe;
fn recipe(source: &CachedApp) -> WorkflowRecipe {
    let name = &source.tools[0].definition.name;
    serde_json::from_value(serde_json::json!({
        "name":"search_twice","description":"Search twice.","inputSchema":{"type":"object","properties":{}},
        "steps":[{"id":"first","tool":name,"arguments":{"query":"first"}},{"id":"second","tool":name,"arguments":{"query":"second"}}],
        "output":{"from":"step","step":"second","path":"$"}
    })).unwrap()
}
#[tokio::test]
async fn workflow_composition_preserves_source_freshness_auth_and_snapshot_identity() {
    let store = ServerStore::bounded(4, 1);
    let mut source = profile(0);
    source.created_at = Instant::now() - Duration::from_secs(10);
    source.ttl = Duration::from_secs(20);
    source.auth.expires_at = Some(chrono::Utc::now() + chrono::Duration::seconds(8));
    source.auth.authorization_header = Some("Bearer source-only".into());
    let source = Arc::new(source);
    store.insert(source.key(), (*source).clone()).await.unwrap();
    let (key, entry) = store
        .install_workflow(Arc::clone(&source), recipe(&source))
        .await
        .unwrap();
    assert_ne!(key, source.key());
    let composed = entry.app();
    assert_eq!(composed.created_at, source.created_at);
    assert_eq!(composed.ttl, source.ttl);
    assert!(composed.auth == source.auth);
    assert_eq!(composed.tools.len(), 1);
    assert!(composed.remaining() <= source.remaining() + Duration::from_millis(1));
    assert!(composed.remaining() <= Duration::from_secs(8));
    assert_eq!(store.inner.preparation.available_permits(), 1);
    // Replacing or removing the source must not rewrite the pinned macro.
    let mut replacement = (*source).clone();
    replacement.tools[0].definition.name = "new_schema".into();
    replacement.tools[0]
        .definition
        .metadata
        .as_mut()
        .unwrap()
        .tags
        .clear();
    store.insert(source.key(), replacement).await.unwrap();
    store.invalidate(&source.key()).await;
    let pinned = store.snapshot(&key).await.unwrap();
    assert_eq!(
        pinned.tools[0].execution.pipeline.as_ref().unwrap().steps[0].tool,
        source.tools[0]
    );
    let (other, _) = store
        .install_workflow(Arc::clone(&source), recipe(&source))
        .await
        .unwrap();
    assert_ne!(key, other);
}
#[tokio::test]
async fn workflow_rejects_expired_sources_and_full_preparation_before_publication() {
    let store = ServerStore::bounded(4, 1);
    for mode in 0..4 {
        let source = Arc::new(expired_source(mode));
        assert!(matches!(
            store
                .install_workflow(Arc::clone(&source), recipe(&source))
                .await,
            Err(ReifyError::ExecutionError(_))
        ));
        assert!(store.inner.entries.read().await.is_empty());
    }
    let source = Arc::new(profile(0));
    let held = store.prepare(profile(1)).await.unwrap();
    assert!(matches!(
        store
            .install_workflow(Arc::clone(&source), recipe(&source))
            .await,
        Err(ReifyError::CapacityExceeded(
            "application preparation admission"
        ))
    ));
    assert!(store.inner.entries.read().await.is_empty());
    drop(held);
    assert_eq!(store.inner.preparation.available_permits(), 1);
}
fn expired_source(mode: usize) -> CachedApp {
    let mut source = profile(0);
    match mode {
        0 => source.ttl = Duration::ZERO,
        1 => source.created_at = Instant::now() - source.ttl - Duration::from_secs(1),
        2 => source.auth.expires_at = Some(chrono::Utc::now() - chrono::Duration::seconds(1)),
        _ => source.auth.expires_at = Some(chrono::Utc::now()),
    }
    source
}
#[tokio::test]
async fn canceled_workflow_preparation_releases_admission_without_publishing() {
    let store = ServerStore::bounded(4, 1);
    let source = Arc::new(profile(0));
    let writer = store.inner.entries.write().await;
    let mut work = Box::pin(store.install_workflow(Arc::clone(&source), recipe(&source)));
    assert!(futures_util::poll!(work.as_mut()).is_pending());
    assert_eq!(store.inner.preparation.available_permits(), 0);
    drop(work);
    drop(writer);
    tokio::time::timeout(Duration::from_secs(3), async {
        while store.inner.preparation.available_permits() == 0 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .unwrap();
    assert!(store.inner.entries.read().await.is_empty());
    assert_eq!(store.inner.preparation.available_permits(), 1);
}

#[tokio::test]
async fn workflow_expiring_during_preparation_or_writer_wait_is_never_published() {
    let store = ServerStore::bounded(4, 1);
    let mut source = profile(0);
    source.ttl = Duration::from_millis(40);
    source.created_at = Instant::now();
    let source = Arc::new(source);
    let writer = store.inner.entries.write().await;
    let work = store.install_workflow(Arc::clone(&source), recipe(&source));
    tokio::pin!(work);
    assert!(futures_util::poll!(work.as_mut()).is_pending());
    tokio::time::sleep(Duration::from_millis(60)).await;
    drop(writer);
    assert!(matches!(work.await, Err(ReifyError::ExecutionError(_))));
    assert!(store.inner.entries.read().await.is_empty());
    assert_eq!(store.inner.preparation.available_permits(), 1);
}
