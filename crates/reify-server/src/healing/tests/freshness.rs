use super::*;

#[tokio::test(start_paused = true)]
async fn stale_recovery_results_keep_incumbents_and_allow_later_fresh_recovery() {
    for stale_expected in [false, true] {
        for stale_credentials in [false, true] {
            let store = ServerStore::new();
            let mut original = app(target(0, 0));
            if stale_expected {
                original.ttl = Duration::ZERO;
            }
            let key = original.key();
            store.insert(key, original).await.unwrap();
            let incumbent = store.current(&key).await.unwrap();
            let (entered, mut observed_jobs) = mpsc::unbounded_channel();
            let (sender, receiver) = mpsc::channel(64);
            let task = tokio::spawn(worker(
                receiver,
                store.clone(),
                Arc::new(ControlledBuilder { entered }),
                AuthorityRegistry::new(Duration::from_secs(30)),
            ));
            sender.send(drift(key)).await.unwrap();
            let active = start(&mut observed_jobs).await;
            let mut invalid = app(active.target.clone());
            if stale_credentials {
                invalid.auth.expires_at = Some(chrono::Utc::now() - chrono::Duration::seconds(1));
            } else {
                invalid.ttl = Duration::ZERO;
            }
            finish(active, Outcome::Success(Box::new(invalid))).await;
            sender.send(drift(key)).await.unwrap();
            no_start(&mut observed_jobs).await;
            assert!(Arc::ptr_eq(&incumbent, &store.current(&key).await.unwrap()));
            assert_eq!(store.snapshot(&key).await.is_none(), stale_expected);
            tokio::time::advance(Duration::from_secs(30)).await;
            sender.send(drift(key)).await.unwrap();
            let retry = start(&mut observed_jobs).await;
            let valid = app(retry.target.clone());
            finish(retry, Outcome::Success(Box::new(valid))).await;
            sender.send(drift(key)).await.unwrap();
            no_start(&mut observed_jobs).await;
            let repaired = store.snapshot(&key).await.unwrap();
            assert!(!Arc::ptr_eq(&incumbent, &repaired));
            assert!(store.prepared(&key).await.unwrap().is_some());
            drop(sender);
            task.await.unwrap();
        }
    }
}
