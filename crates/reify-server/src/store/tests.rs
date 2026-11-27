use super::*;

mod freshness;
mod workflow;

fn profile(index: usize) -> CachedApp {
    let target = Target::new(
        "https://news.ycombinator.com/",
        Some(format!("search stories {index}")),
    )
    .unwrap();
    crate::prewarmed_app(target).unwrap().unwrap().1
}

fn document(index: usize) -> CachedApp {
    let mut app = profile(index);
    app.tools = reify_synth::SynthEngine::new()
        .synthesize_with_documents(&app.target, &[], &app.auth, &app.target.url, &[])
        .unwrap()
        .tools;
    assert!(!app.tools.is_empty());
    assert_eq!(app.key(), CacheKey::from_document(&app.target));
    app
}

#[test]
fn defaults_and_explicit_positive_limits_need_no_runtime() {
    assert!(tokio::runtime::Handle::try_current().is_err());
    let defaults = ServerStore::new();
    assert_eq!(defaults.inner.capacity, 1_024);
    assert_eq!(defaults.inner.preparation.available_permits(), 4);
    let small = ServerStore::with_limits(NonZeroUsize::MIN, NonZeroUsize::MIN).unwrap();
    assert_eq!(small.inner.capacity, 1);
    assert_eq!(small.inner.preparation.available_permits(), 1);
    assert!(Arc::ptr_eq(&small.inner, &small.clone().inner));
}

#[test]
fn oversized_preparation_configuration_returns_an_error_without_panicking() {
    for size in [Semaphore::MAX_PERMITS + 1, usize::MAX] {
        assert!(matches!(
            ServerStore::with_limits(NonZeroUsize::MIN, NonZeroUsize::new(size).unwrap()),
            Err(ReifyError::ExecutionError(_))
        ));
    }
}

#[tokio::test]
async fn capacity_preserves_incumbents_and_allows_same_key_replacement() {
    let store = ServerStore::bounded(1, 1);
    let first = profile(0);
    let key = first.key();
    store.insert(key, first.clone()).await.unwrap();
    let old = store.snapshot(&key).await.unwrap();
    let other = profile(1);
    let other_key = other.key();
    assert!(matches!(
        store.insert(other_key, other).await,
        Err(ReifyError::CapacityExceeded(
            "application generation residency"
        ))
    ));
    assert!(Arc::ptr_eq(&old, &store.current(&key).await.unwrap()));
    assert!(store.current(&other_key).await.is_none());
    assert_eq!(store.inner.entries.read().await.len(), 1);
    assert_eq!(store.inner.preparation.available_permits(), 1);
    store.insert(key, first).await.unwrap();
    assert!(!Arc::ptr_eq(&old, &store.current(&key).await.unwrap()));
    assert_eq!(store.inner.entries.read().await.len(), 1);
    assert!(store.prepared(&key).await.unwrap().is_some());
}

#[tokio::test]
async fn expiry_reclaims_residency_without_revoking_external_snapshots() {
    for credential_expiry in [false, true] {
        let store = ServerStore::bounded(1, 1);
        let mut app = profile(0);
        if credential_expiry {
            app.auth.expires_at = Some(chrono::Utc::now() - chrono::Duration::seconds(1));
        } else {
            app.ttl = Duration::ZERO;
        }
        let key = app.key();
        store.insert(key, app).await.unwrap();
        let retained = store.current(&key).await.unwrap();
        assert!(store.snapshot(&key).await.is_none());
        assert!(store.prepared(&key).await.unwrap().is_none());
        let next = profile(1);
        let next_key = next.key();
        store.insert(next_key, next).await.unwrap();
        assert!(store.current(&key).await.is_none());
        assert!(store.snapshot(&next_key).await.is_some());
        assert_eq!(retained.tools[0].definition.name, "search_stories");
        assert_eq!(store.inner.entries.read().await.len(), 1);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_writes_and_clones_share_one_strict_residency_limit() {
    let store = ServerStore::bounded(8, 64);
    let mut jobs = tokio::task::JoinSet::new();
    for index in 0..64 {
        let store = store.clone();
        let app = profile(index);
        jobs.spawn(async move { store.insert(app.key(), app).await });
    }
    let mut installed = 0;
    let mut rejected = 0;
    while let Some(result) = jobs.join_next().await {
        match result.unwrap() {
            Ok(()) => installed += 1,
            Err(ReifyError::CapacityExceeded("application generation residency")) => rejected += 1,
            Err(error) => panic!("unexpected write failure: {error}"),
        }
    }
    assert_eq!((installed, rejected), (8, 56));
    assert_eq!(store.inner.entries.read().await.len(), 8);
    assert_eq!(store.inner.preparation.available_permits(), 64);
}

#[tokio::test]
async fn ready_candidate_keeps_preparation_through_writer_wait_and_cancellation() {
    let store = ServerStore::bounded(2, 1);
    let app = profile(0);
    let key = app.key();
    store.insert(key, app).await.unwrap();
    let old = store.snapshot(&key).await.unwrap();
    let app = profile(1);
    let next_key = app.key();
    assert!(store.current(&next_key).await.is_none());
    let writer = store.inner.entries.write().await;
    {
        let publication = store.install(next_key, app, None);
        tokio::pin!(publication);
        assert!(futures_util::poll!(publication.as_mut()).is_pending());
        assert_eq!(store.inner.preparation.available_permits(), 0);
        assert!(matches!(
            store.prepare(profile(2)).await,
            Err(ReifyError::CapacityExceeded(
                "application preparation admission"
            ))
        ));
        assert_eq!(store.inner.preparation.available_permits(), 0);
    }
    assert_eq!(store.inner.preparation.available_permits(), 1);
    drop(writer);
    assert!(store.current(&next_key).await.is_none());
    assert!(Arc::ptr_eq(&old, &store.snapshot(&key).await.unwrap()));
    let next = profile(1);
    store.insert(next_key, next).await.unwrap();
}

#[test]
fn canceled_queued_preparation_retains_its_worker_slot_and_never_publishes() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    let store = ServerStore::bounded(1, 1);
    let mut app = profile(0);
    app.tools[0]
        .definition
        .metadata
        .as_mut()
        .unwrap()
        .tags
        .clear();
    let key = app.key();
    let (started, ready) = std::sync::mpsc::channel();
    let (release, proceed) = std::sync::mpsc::channel();
    let blocker = runtime.spawn_blocking(move || {
        started.send(()).unwrap();
        proceed.recv_timeout(Duration::from_secs(5)).unwrap();
    });
    ready.recv_timeout(Duration::from_secs(2)).unwrap();
    runtime.block_on(async {
        {
            let insertion = store.insert(key, app);
            tokio::pin!(insertion);
            assert!(futures_util::poll!(insertion.as_mut()).is_pending());
            assert_eq!(store.inner.preparation.available_permits(), 0);
        }
        assert_eq!(store.inner.preparation.available_permits(), 0);
        assert!(matches!(
            store.insert(profile(1).key(), profile(1)).await,
            Err(ReifyError::CapacityExceeded(
                "application preparation admission"
            ))
        ));
        assert!(store.current(&key).await.is_none());
        release.send(()).unwrap();
        blocker.await.unwrap();
        let permit = tokio::time::timeout(
            Duration::from_secs(2),
            store.inner.preparation.clone().acquire_owned(),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(store.current(&key).await.is_none());
        drop(permit);
        let app = profile(1);
        store.insert(app.key(), app).await.unwrap();
    });
}

#[tokio::test]
async fn late_prepared_cas_cannot_overwrite_a_newer_or_invalidated_generation() {
    let store = ServerStore::bounded(1, 2);
    let app = profile(0);
    let key = app.key();
    store.insert(key, app.clone()).await.unwrap();
    let old = store.current(&key).await.unwrap();
    let late = store.prepare(app.clone()).await.unwrap();
    store.insert(key, app.clone()).await.unwrap();
    let newer = store.current(&key).await.unwrap();
    assert!(
        !store
            .publish(key, &late, Publication::Recovery { expected: &old })
            .await
            .unwrap()
    );
    drop(late);
    assert!(Arc::ptr_eq(&newer, &store.current(&key).await.unwrap()));
    let late = store.prepare(app).await.unwrap();
    store.invalidate(&key).await;
    assert!(
        !store
            .publish(key, &late, Publication::Recovery { expected: &newer })
            .await
            .unwrap()
    );
    drop(late);
    assert!(store.current(&key).await.is_none());
    assert_eq!(store.inner.preparation.available_permits(), 2);
}

#[tokio::test]
async fn stale_cas_recovers_at_capacity_and_obsolete_cas_needs_no_preparation() {
    let store = ServerStore::bounded(1, 1);
    let mut app = profile(0);
    app.ttl = Duration::ZERO;
    let key = app.key();
    store.insert(key, app).await.unwrap();
    let old = store.current(&key).await.unwrap();
    let candidate = store.prepare(profile(1)).await.unwrap();
    assert!(matches!(
        store.replace_if_current(key, &old, profile(0)).await,
        Err(ReifyError::CapacityExceeded(
            "application preparation admission"
        ))
    ));
    assert!(Arc::ptr_eq(&old, &store.current(&key).await.unwrap()));
    let unrelated = Arc::new(profile(0));
    assert!(
        !store
            .replace_if_current(key, &unrelated, profile(0))
            .await
            .unwrap()
    );
    drop(candidate);
    assert!(
        store
            .replace_if_current(key, &old, profile(0))
            .await
            .unwrap()
    );
    assert!(store.snapshot(&key).await.is_some());
    assert_eq!(store.inner.entries.read().await.len(), 1);
}

#[tokio::test]
async fn document_retirement_is_credited_only_by_a_successful_atomic_install() {
    let store = ServerStore::bounded(1, 1);
    let doc = document(0);
    let doc_key = doc.key();
    store.insert(doc_key, doc).await.unwrap();
    let old = store.snapshot(&doc_key).await.unwrap();
    let wire = profile(0);
    let key = wire.key();
    assert_ne!(key, doc_key);
    let held = store.prepare(profile(1)).await.unwrap();
    assert!(matches!(
        store.install(key, wire.clone(), Some(doc_key)).await,
        Err(ReifyError::CapacityExceeded(
            "application preparation admission"
        ))
    ));
    assert!(Arc::ptr_eq(&old, &store.current(&doc_key).await.unwrap()));
    assert!(store.current(&key).await.is_none());
    drop(held);
    assert!(matches!(
        store
            .install(key, wire.clone(), Some(profile(2).key()))
            .await,
        Err(ReifyError::CapacityExceeded(
            "application generation residency"
        ))
    ));
    assert!(Arc::ptr_eq(&old, &store.current(&doc_key).await.unwrap()));
    let installed = store
        .install(key, wire.clone(), Some(doc_key))
        .await
        .unwrap();
    assert!(Arc::ptr_eq(
        installed.app(),
        &store.current(&key).await.unwrap()
    ));
    assert!(store.current(&doc_key).await.is_none());
    assert_eq!(store.inner.entries.read().await.len(), 1);
    // Identical retirement/install keys must not be counted twice.
    store.install(key, wire, Some(key)).await.unwrap();
    assert_eq!(store.inner.entries.read().await.len(), 1);
    assert!(!old.tools.is_empty());
}

#[tokio::test]
async fn trusted_preload_validation_errors_stay_installed_until_replaced() {
    let store = ServerStore::bounded(1, 1);
    let mut invalid = profile(0);
    invalid.tools[0].definition.name = "unknown_prewarmed_definition".into();
    let key = invalid.key();
    store.insert(key, invalid).await.unwrap();
    assert!(store.snapshot(&key).await.is_some());
    assert!(matches!(
        store.prepared(&key).await,
        Err(ReifyError::SchemaValidationError(_))
    ));
    assert_eq!(store.inner.entries.read().await.len(), 1);
    assert!(matches!(
        store.insert(profile(1).key(), profile(1)).await,
        Err(ReifyError::CapacityExceeded(
            "application generation residency"
        ))
    ));
    store.insert(key, profile(0)).await.unwrap();
    assert!(store.prepared(&key).await.unwrap().is_some());
}

#[tokio::test]
async fn document_first_lookup_falls_back_only_when_document_is_stale() {
    let store = ServerStore::bounded(2, 1);
    let doc = document(0);
    let doc_key = doc.key();
    let wire = profile(0);
    let wire_key = wire.key();
    store.insert(wire_key, wire).await.unwrap();
    store.insert(doc_key, doc.clone()).await.unwrap();
    let (key, selected) = store.first_fresh([doc_key, wire_key]).await.unwrap();
    assert_eq!(key, doc_key);
    assert!(Arc::ptr_eq(
        selected.app(),
        &store.snapshot(&doc_key).await.unwrap()
    ));
    let mut expired = doc;
    expired.ttl = Duration::ZERO;
    store.insert(doc_key, expired).await.unwrap();
    let (key, selected) = store.first_fresh([doc_key, wire_key]).await.unwrap();
    assert_eq!(key, wire_key);
    assert!(Arc::ptr_eq(
        selected.app(),
        &store.snapshot(&wire_key).await.unwrap()
    ));
}

#[tokio::test]
async fn full_preparation_admission_leaves_fresh_reads_available() {
    let store = ServerStore::bounded(2, 1);
    let app = profile(0);
    let key = app.key();
    store.insert(key, app).await.unwrap();
    let prepared = store.prepared(&key).await.unwrap().unwrap();
    let held = store.prepare(profile(1)).await.unwrap();
    assert_eq!(store.inner.preparation.available_permits(), 0);
    let cached = store.prepared(&key).await.unwrap().unwrap();
    assert!(Arc::ptr_eq(&prepared, &cached));
    assert!(store.snapshot(&key).await.is_some());
    assert!(store.first_fresh([profile(2).key(), key]).await.is_some());
    drop(held);
    assert_eq!(store.inner.preparation.available_permits(), 1);
}
