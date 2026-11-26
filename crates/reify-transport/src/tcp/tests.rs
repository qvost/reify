use super::*;
use futures_util::FutureExt;
use std::sync::atomic::{AtomicUsize, Ordering};

mod sockets;

#[derive(Clone, Copy)]
enum Outcome {
    Pending,
    Success,
    Failure,
}
struct Witness {
    slots: Arc<Semaphore>,
    dropped: Arc<AtomicUsize>,
}
impl Drop for Witness {
    fn drop(&mut self) {
        assert_eq!(self.slots.available_permits(), 0);
        self.dropped.fetch_add(1, Ordering::SeqCst);
    }
}
#[derive(Debug)]
struct Marker(Arc<()>);
impl std::fmt::Display for Marker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("original connector error")
    }
}
impl Error for Marker {}
struct StubFuture {
    _witness: Witness,
    outcome: Outcome,
    value: Arc<()>,
}
impl Future for StubFuture {
    type Output = Result<Arc<()>, BoxError>;
    fn poll(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Self::Output> {
        match self.outcome {
            Outcome::Pending => Poll::Pending,
            Outcome::Success => Poll::Ready(Ok(self.value.clone())),
            Outcome::Failure => Poll::Ready(Err(Box::new(Marker(self.value.clone())))),
        }
    }
}
#[derive(Clone)]
struct Stub {
    slots: Arc<Semaphore>,
    calls: Arc<AtomicUsize>,
    dropped: Arc<AtomicUsize>,
    outcome: Outcome,
    value: Arc<()>,
}
impl Service<()> for Stub {
    type Response = Arc<()>;
    type Error = BoxError;
    type Future = StubFuture;
    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), BoxError>> {
        Poll::Ready(Ok(()))
    }
    fn call(&mut self, _: ()) -> Self::Future {
        self.calls.fetch_add(1, Ordering::SeqCst);
        StubFuture {
            _witness: Witness {
                slots: self.slots.clone(),
                dropped: self.dropped.clone(),
            },
            outcome: self.outcome,
            value: self.value.clone(),
        }
    }
}
fn stub(outcome: Outcome) -> Connect<Stub> {
    let slots = Arc::new(Semaphore::new(1));
    ConnectLayer {
        slots: slots.clone(),
    }
    .layer(Stub {
        slots,
        calls: Arc::new(AtomicUsize::new(0)),
        dropped: Arc::new(AtomicUsize::new(0)),
        outcome,
        value: Arc::new(()),
    })
}

#[test]
fn default_layers_and_clients_share_the_process_authority_without_a_runtime() {
    assert!(Arc::ptr_eq(&layer().slots, &layer().slots));
    let first = crate::Client::builder().build().unwrap();
    let second = crate::Client::builder().build().unwrap();
    assert!(!Arc::ptr_eq(&first.0, &second.0));
    assert!(Arc::ptr_eq(&layer().slots, &SLOTS));
}

#[test]
fn unpolled_and_canceled_connectors_own_admission_after_service_drop() {
    for poll in [false, true] {
        let mut service = stub(Outcome::Pending);
        let slots = service.slots.clone();
        let dropped = service.inner.dropped.clone();
        assert!(
            futures_util::future::poll_fn(|cx| service.poll_ready(cx))
                .now_or_never()
                .unwrap()
                .is_ok()
        );
        assert_eq!(slots.available_permits(), 1);
        let mut future = service.call(());
        assert_eq!(slots.available_permits(), 0);
        if poll {
            assert!((&mut future).now_or_never().is_none());
        }
        drop(service);
        assert_eq!(slots.available_permits(), 0);
        drop(future);
        assert_eq!(dropped.load(Ordering::SeqCst), 1);
        assert_eq!(slots.available_permits(), 1);
    }
}

#[test]
fn rejection_does_not_submit_work_or_queue_and_preserves_typed_cause() {
    let mut service = stub(Outcome::Pending);
    let admitted = service.call(());
    let mut clone = service.clone();
    for _ in 0..100 {
        let error = clone.call(()).now_or_never().unwrap().unwrap_err();
        assert!(matches!(
            crate::local_capacity(error.as_ref()),
            Some(ReifyError::CapacityExceeded(CAPACITY))
        ));
    }
    assert_eq!(service.inner.calls.load(Ordering::SeqCst), 1);
    drop(admitted);
    assert_eq!(service.slots.available_permits(), 1);
}

#[test]
fn retained_completed_futures_drop_captures_before_releasing_success_and_error() {
    for outcome in [Outcome::Success, Outcome::Failure] {
        let mut service = stub(outcome);
        let mut future = service.call(());
        let value = (&mut future).now_or_never().unwrap();
        match value {
            Ok(value) => assert!(Arc::ptr_eq(&value, &service.inner.value)),
            Err(error) => assert!(Arc::ptr_eq(
                &error.downcast_ref::<Marker>().unwrap().0,
                &service.inner.value
            )),
        }
        assert!(matches!(future, Connecting::Done));
        assert_eq!(service.inner.dropped.load(Ordering::SeqCst), 1);
        assert_eq!(service.slots.available_permits(), 1);
        drop(future);
        assert_eq!(service.inner.dropped.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn concurrent_clones_share_one_fail_fast_bound() {
    let service = stub(Outcome::Pending);
    let barrier = Arc::new(std::sync::Barrier::new(16));
    let futures = std::thread::scope(|scope| {
        let jobs: Vec<_> = (0..16)
            .map(|_| {
                let mut service = service.clone();
                let barrier = barrier.clone();
                scope.spawn(move || {
                    barrier.wait();
                    service.call(())
                })
            })
            .collect();
        jobs.into_iter()
            .map(|job| job.join().unwrap())
            .collect::<Vec<_>>()
    });
    assert_eq!(service.inner.calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        futures
            .iter()
            .filter(|f| matches!(f, Connecting::Admitted { .. }))
            .count(),
        1
    );
    drop(futures);
    assert_eq!(service.slots.available_permits(), 1);
}

#[test]
fn capacity_classification_has_a_bounded_source_depth() {
    #[derive(Debug)]
    struct Cause(BoxError);
    impl std::fmt::Display for Cause {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("outer error")
        }
    }
    impl Error for Cause {
        fn source(&self) -> Option<&(dyn Error + 'static)> {
            Some(self.0.as_ref())
        }
    }
    let mut error: BoxError = Box::new(ReifyError::CapacityExceeded(CAPACITY));
    for _ in 0..31 {
        error = Box::new(Cause(error));
    }
    assert!(crate::local_capacity(error.as_ref()).is_some());
    error = Box::new(Cause(error));
    assert!(crate::local_capacity(error.as_ref()).is_none());
    assert!(crate::local_capacity(&std::io::Error::other(CAPACITY)).is_none());
}

#[test]
fn runtime_shutdown_destroys_the_charged_future_before_restoring_admission() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let mut service = stub(Outcome::Pending);
    runtime.block_on(async {
        let future = service.call(());
        let (sent, received) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            sent.send(()).unwrap();
            future.await
        });
        received.await.unwrap();
    });
    assert_eq!(service.slots.available_permits(), 0);
    drop(runtime);
    assert_eq!(service.inner.dropped.load(Ordering::SeqCst), 1);
    assert_eq!(service.slots.available_permits(), 1);
}
