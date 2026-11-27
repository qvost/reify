//! Finite mount ownership; active gate identities cannot be evicted.
use crate::failure;
use reify_core::{ReifyError, cache::CacheKey};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, Weak},
};
use tokio::{
    sync::{Mutex as AsyncMutex, OwnedMutexGuard, OwnedSemaphorePermit, Semaphore},
    task::JoinHandle,
};

const MAX_PENDING: usize = 32;

pub(crate) struct CompilationAdmission {
    pending: Arc<Semaphore>,
    gates: Mutex<HashMap<CacheKey, Weak<AsyncMutex<()>>>>,
}
impl Default for CompilationAdmission {
    fn default() -> Self {
        Self::new(MAX_PENDING)
    }
}
impl CompilationAdmission {
    pub(crate) fn partition(&self) -> Self {
        Self {
            pending: self.pending.clone(),
            gates: Mutex::new(HashMap::new()),
        }
    }
    fn new(limit: usize) -> Self {
        Self {
            pending: Arc::new(Semaphore::new(limit)),
            gates: Mutex::new(HashMap::new()),
        }
    }

    pub(crate) async fn enter(&self, key: CacheKey) -> Result<CompilationGuard, ReifyError> {
        // Claim before retaining either a gate or a waiter; there is no hidden
        // semaphore admission queue. Warm lookups happen before this operation.
        let pending = self
            .pending
            .clone()
            .try_acquire_owned()
            .map_err(|_| ReifyError::CapacityExceeded("website compilation admission"))?;
        let gate = {
            let mut gates = self
                .gates
                .lock()
                .map_err(|_| failure("mount gate mutex poisoned"))?;
            if let Some(gate) = gates.get(&key).and_then(Weak::upgrade) {
                gate
            } else {
                gates.retain(|_, gate| gate.strong_count() > 0);
                let gate = Arc::new(AsyncMutex::new(()));
                gates.insert(key, Arc::downgrade(&gate));
                gate
            }
        };
        Ok(CompilationGuard {
            _gate: gate.lock_owned().await,
            _pending: pending,
        })
    }
}

pub(crate) struct CompilationGuard {
    // Field drop order releases the actual gate before admitting another owner.
    _gate: OwnedMutexGuard<()>,
    _pending: OwnedSemaphorePermit,
}

/// The worker owns its slot even if its JoinHandle/awaiter is dropped or aborted.
pub(crate) fn blocking<T, F>(permit: OwnedSemaphorePermit, work: F) -> JoinHandle<T>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        work()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::atomic::{AtomicBool, Ordering},
        task::Poll,
        time::Duration,
    };

    fn key(index: u64) -> CacheKey {
        let mut bytes = [0; 32];
        bytes[..8].copy_from_slice(&index.to_le_bytes());
        CacheKey::from_bytes(bytes)
    }

    #[tokio::test]
    async fn queued_same_key_uses_one_gate_and_cancellation_returns_capacity() {
        let admission = CompilationAdmission::new(2);
        let first = admission.enter(key(0)).await.unwrap();
        {
            let queued = admission.enter(key(0));
            tokio::pin!(queued);
            assert!(futures_util::poll!(queued.as_mut()).is_pending());
            assert_eq!(admission.pending.available_permits(), 0);
            assert_eq!(admission.gates.lock().unwrap().len(), 1);
            let rejected = admission.enter(key(1));
            tokio::pin!(rejected);
            assert!(matches!(
                futures_util::poll!(rejected.as_mut()),
                Poll::Ready(Err(ReifyError::CapacityExceeded(_)))
            ));
            assert_eq!(admission.gates.lock().unwrap().len(), 1);
        }
        assert_eq!(admission.pending.available_permits(), 1);
        let other = admission.enter(key(1)).await.unwrap();
        drop(first);
        let same = admission.enter(key(0)).await.unwrap();
        assert_eq!(admission.gates.lock().unwrap().len(), 2);
        drop((other, same));
        assert_eq!(admission.pending.available_permits(), 2);
    }

    #[tokio::test]
    async fn live_waiter_keeps_gate_identity_when_the_holder_leaves() {
        let admission = CompilationAdmission::new(3);
        let first = admission.enter(key(0)).await.unwrap();
        let next = admission.enter(key(0));
        tokio::pin!(next);
        assert!(futures_util::poll!(next.as_mut()).is_pending());
        drop(first);
        let next = next.await.unwrap();
        let last = admission.enter(key(0));
        tokio::pin!(last);
        assert!(futures_util::poll!(last.as_mut()).is_pending());
        assert_eq!(admission.gates.lock().unwrap().len(), 1);
        drop(next);
        drop(last.await.unwrap());
        assert_eq!(admission.pending.available_permits(), 3);
    }

    #[tokio::test]
    async fn distinct_key_churn_does_not_grow_retained_gate_state() {
        let admission = CompilationAdmission::new(2);
        let held = admission.enter(key(0)).await.unwrap();
        for index in 1..10_000 {
            let guard = admission.enter(key(index)).await.unwrap();
            assert_eq!(admission.gates.lock().unwrap().len(), 2);
            drop(guard);
        }
        drop(held);
        let guard = admission.enter(key(10_000)).await.unwrap();
        assert_eq!(admission.gates.lock().unwrap().len(), 1);
        drop(guard);
    }

    #[tokio::test]
    async fn poisoned_registry_returns_an_error_without_leaking_capacity() {
        let admission = Arc::new(CompilationAdmission::new(2));
        let worker = admission.clone();
        assert!(
            std::thread::spawn(move || {
                let _guard = worker.gates.lock().unwrap();
                panic!("fixture registry poison");
            })
            .join()
            .is_err()
        );
        assert!(matches!(
            admission.enter(key(0)).await,
            Err(ReifyError::ExecutionError(_))
        ));
        assert_eq!(admission.pending.available_permits(), 2);
    }

    #[tokio::test]
    async fn canceled_awaiter_cannot_release_a_running_blocking_workers_slot() {
        let slots = Arc::new(Semaphore::new(1));
        let permit = slots.clone().acquire_owned().await.unwrap();
        let (started, ready) = tokio::sync::oneshot::channel();
        let (release, proceed) = std::sync::mpsc::channel();
        let finished = Arc::new(AtomicBool::new(false));
        let worker_finished = finished.clone();
        let task = tokio::spawn(async move {
            blocking(permit, move || {
                started.send(()).unwrap();
                proceed.recv_timeout(Duration::from_secs(5)).unwrap();
                worker_finished.store(true, Ordering::SeqCst);
            })
            .await
            .unwrap();
        });
        tokio::time::timeout(Duration::from_secs(2), ready)
            .await
            .unwrap()
            .unwrap();
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert!(slots.clone().try_acquire_owned().is_err());
        assert!(!finished.load(Ordering::SeqCst));
        release.send(()).unwrap();
        let permit = tokio::time::timeout(Duration::from_secs(2), slots.clone().acquire_owned())
            .await
            .unwrap()
            .unwrap();
        assert!(finished.load(Ordering::SeqCst));
        drop(permit);
        assert_eq!(slots.available_permits(), 1);
    }

    #[tokio::test]
    async fn panicked_blocking_worker_releases_its_slot() {
        let slots = Arc::new(Semaphore::new(1));
        let permit = slots.clone().acquire_owned().await.unwrap();
        let result = blocking(permit, || panic!("fixture worker panic")).await;
        assert!(result.unwrap_err().is_panic());
        assert!(slots.try_acquire_owned().is_ok());
    }
}
