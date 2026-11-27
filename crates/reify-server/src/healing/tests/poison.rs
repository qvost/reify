use super::*;
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::Mutex,
};

fn poison<T>(mutex: &Mutex<T>) {
    assert!(
        catch_unwind(AssertUnwindSafe(|| {
            let _guard = mutex.lock().unwrap();
            panic!("fixture startup/cleanup owner poison");
        }))
        .is_err()
    );
}

#[tokio::test]
async fn poisoned_receiver_rejects_admission_without_starting_or_panicking() {
    let (entered, mut observed) = mpsc::unbounded_channel();
    let coordinator = SelfHealingCoordinator::new(
        ServerStore::new(),
        Arc::new(ControlledBuilder { entered }),
        Duration::ZERO,
    );
    poison(&coordinator.inner.receiver);
    let source = Arc::new(app(target(0, 0)));
    assert!(!coordinator.submit_observed(
        DriftEvent::AuthDrift {
            key: source.key(),
            status: 401
        },
        &source
    ));
    assert!(coordinator.inner.task.lock().unwrap().is_none());
    assert_eq!(Arc::weak_count(&source), 0);
    assert!(matches!(
        observed.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
}

#[tokio::test]
async fn poisoned_cleanup_owner_preserves_receiver_and_rejects_admission() {
    let (entered, mut observed) = mpsc::unbounded_channel();
    let coordinator = SelfHealingCoordinator::new(
        ServerStore::new(),
        Arc::new(ControlledBuilder { entered }),
        Duration::ZERO,
    );
    poison(&coordinator.inner.task);
    assert!(!coordinator.submit(DriftEvent::AuthDrift {
        key: CacheKey::from_target(&target(0, 0)),
        status: 401
    }));
    assert!(coordinator.inner.receiver.lock().unwrap().is_some());
    assert!(matches!(
        observed.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
    drop(coordinator);
    assert!(observed.recv().await.is_none());
}

#[tokio::test]
async fn poisoned_cleanup_owner_still_aborts_the_worker_and_pending_build() {
    let store = ServerStore::new();
    let source = app(target(0, 0));
    let key = source.key();
    store.insert(key, source).await.unwrap();
    let (entered, mut observed) = mpsc::unbounded_channel();
    let coordinator = SelfHealingCoordinator::new(
        store,
        Arc::new(ControlledBuilder { entered }),
        Duration::ZERO,
    );
    assert!(coordinator.submit(DriftEvent::AuthDrift { key, status: 401 }));
    let mut started = start(&mut observed).await;
    poison(&coordinator.inner.task);
    drop(coordinator);
    tokio::time::timeout(Duration::from_secs(2), started.finish.closed())
        .await
        .unwrap();
    assert!(started.returning.await.is_err());
    assert!(observed.recv().await.is_none());
}
