use super::*;

fn expired(mode: usize) -> CachedApp {
    let mut app = profile(0);
    match mode {
        0 => app.ttl = Duration::ZERO,
        1 => {
            app.created_at = Instant::now() - Duration::from_secs(60);
            app.ttl = Duration::from_secs(30);
        }
        2 => app.auth.expires_at = Some(chrono::Utc::now() - chrono::Duration::seconds(1)),
        3 => app.auth.expires_at = Some(chrono::Utc::now()),
        _ => panic!("unknown fixture expiry mode"),
    }
    assert!(app.remaining().is_zero());
    app
}

#[tokio::test]
async fn stale_results_fail_before_preparation_even_when_admission_is_full() {
    let store = ServerStore::bounded(1, 1);
    let app = profile(0);
    let key = app.key();
    store.insert(key, app).await.unwrap();
    let incumbent = store.current(&key).await.unwrap();
    let held = store.prepare(profile(1)).await.unwrap();
    for mode in 0..4 {
        assert!(matches!(
            store.install(key, expired(mode), None).await,
            Err(ReifyError::ExecutionError(_))
        ));
        assert!(matches!(
            store
                .replace_if_current(key, &incumbent, expired(mode))
                .await,
            Err(ReifyError::ExecutionError(_))
        ));
        assert_eq!(store.inner.preparation.available_permits(), 0);
        assert!(Arc::ptr_eq(&incumbent, &store.current(&key).await.unwrap()));
    }
    drop(held);
    assert_eq!(store.inner.preparation.available_permits(), 1);
}

#[tokio::test]
async fn late_stale_candidates_are_checked_under_writer_before_target_replacement() {
    for compilation in [false, true] {
        for mode in 0..4 {
            let store = ServerStore::bounded(2, 1);
            let app = if compilation { document(0) } else { profile(0) };
            let incumbent_key = app.key();
            store.insert(incumbent_key, app).await.unwrap();
            let incumbent = store.current(&incumbent_key).await.unwrap();
            let other = profile(1);
            let other_key = other.key();
            store.insert(other_key, other).await.unwrap();
            let unrelated = store.current(&other_key).await.unwrap();
            // Model a prepared result that has missed its TTL/auth deadline.
            // The trusted preparation primitive accepts it; strict publication
            // must inspect freshness again after acquiring the writer.
            let candidate = store.prepare(expired(mode)).await.unwrap();
            let key = candidate.entry.app.key();
            let publication = if compilation {
                Publication::Compilation {
                    superseded: Some(incumbent_key),
                }
            } else {
                Publication::Recovery {
                    expected: &incumbent,
                }
            };
            let writer = store.inner.entries.write().await;
            {
                let commit = store.publish(key, &candidate, publication);
                tokio::pin!(commit);
                assert!(futures_util::poll!(commit.as_mut()).is_pending());
                assert_eq!(store.inner.preparation.available_permits(), 0);
                drop(writer);
                assert!(matches!(commit.await, Err(ReifyError::ExecutionError(_))));
            }
            assert!(Arc::ptr_eq(
                &incumbent,
                &store.current(&incumbent_key).await.unwrap()
            ));
            assert!(Arc::ptr_eq(
                &unrelated,
                &store.current(&other_key).await.unwrap()
            ));
            if compilation {
                assert_ne!(key, incumbent_key);
                assert!(store.current(&key).await.is_none());
            }
            assert_eq!(store.inner.entries.read().await.len(), 2);
            drop(candidate);
            assert_eq!(store.inner.preparation.available_permits(), 1);
        }
    }
}

#[tokio::test]
async fn obsolete_recovery_precedes_stale_validation_and_preparation_admission() {
    let store = ServerStore::bounded(1, 1);
    let app = profile(0);
    let key = app.key();
    store.insert(key, app).await.unwrap();
    let incumbent = store.current(&key).await.unwrap();
    let wrong = Arc::new(profile(0));
    let held = store.prepare(profile(1)).await.unwrap();
    assert!(
        !store
            .replace_if_current(key, &wrong, expired(0))
            .await
            .unwrap()
    );
    store.invalidate(&key).await;
    assert!(
        !store
            .replace_if_current(key, &incumbent, expired(2))
            .await
            .unwrap()
    );
    assert_eq!(store.inner.preparation.available_permits(), 0);
    assert!(store.current(&key).await.is_none());
    drop(held);
}

#[tokio::test]
async fn stale_prepared_recovery_loses_to_a_newer_generation_or_invalidation() {
    let store = ServerStore::bounded(1, 2);
    let app = profile(0);
    let key = app.key();
    store.insert(key, app).await.unwrap();
    let incumbent = store.current(&key).await.unwrap();
    let candidate = store.prepare(expired(0)).await.unwrap();
    store.insert(key, profile(0)).await.unwrap();
    assert!(
        !store
            .publish(
                key,
                &candidate,
                Publication::Recovery {
                    expected: &incumbent
                }
            )
            .await
            .unwrap()
    );
    let newer = store.current(&key).await.unwrap();
    assert!(!Arc::ptr_eq(&incumbent, &newer));
    store.invalidate(&key).await;
    assert!(
        !store
            .publish(key, &candidate, Publication::Recovery { expected: &newer })
            .await
            .unwrap()
    );
    assert!(store.current(&key).await.is_none());
    drop(candidate);
    assert_eq!(store.inner.preparation.available_permits(), 2);
}

#[tokio::test]
async fn trusted_stale_preloads_remain_installable_and_recoverable() {
    let store = ServerStore::bounded(1, 1);
    for mode in 0..4 {
        let stale = expired(mode);
        let key = stale.key();
        store.insert(key, stale).await.unwrap();
        let expected = store.current(&key).await.unwrap();
        assert!(store.snapshot(&key).await.is_none());
        assert!(store.prepared(&key).await.unwrap().is_none());
        assert!(
            store
                .replace_if_current(key, &expected, profile(0))
                .await
                .unwrap()
        );
        assert!(store.prepared(&key).await.unwrap().is_some());
        assert_eq!(store.inner.entries.read().await.len(), 1);
        assert_eq!(store.inner.preparation.available_permits(), 1);
    }
}
