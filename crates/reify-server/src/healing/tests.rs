use super::*;
use crate::store::CachedApp;
use reify_core::{ReifyError, domain::Target};
use std::{future::Future, num::NonZeroUsize, pin::Pin, task::Poll};
use tokio::sync::oneshot;

mod freshness;
mod observations;
mod poison;

enum Outcome {
    Success(Box<CachedApp>),
    Failure,
    Panic,
}
struct Started {
    target: Target,
    at: Instant,
    finish: oneshot::Sender<Outcome>,
    returning: oneshot::Receiver<()>,
}
struct ControlledBuilder {
    entered: mpsc::UnboundedSender<Started>,
}
impl AppBuilder for ControlledBuilder {
    fn build(
        &self,
        target: Target,
    ) -> Pin<Box<dyn Future<Output = Result<CachedApp, ReifyError>> + Send + '_>> {
        Box::pin(async move {
            let (finish, response) = oneshot::channel();
            let (returned, returning) = oneshot::channel();
            self.entered
                .send(Started {
                    target,
                    at: Instant::now(),
                    finish,
                    returning,
                })
                .map_err(|_| crate::failure("fixture observer closed"))?;
            let outcome = response
                .await
                .map_err(|_| crate::failure("fixture canceled"))?;
            let _ = returned.send(());
            match outcome {
                Outcome::Success(app) => Ok(*app),
                Outcome::Failure => Err(crate::failure("fixture build failed")),
                Outcome::Panic => panic!("fixture recovery worker panic"),
            }
        })
    }
}

fn target(host: usize, goal: usize) -> Target {
    Target::new(
        &format!("https://host-{host}.test/"),
        Some(format!("search stories {goal}")),
    )
    .unwrap()
}
fn app(target: Target) -> CachedApp {
    let source = Target::new(
        "https://news.ycombinator.com/",
        Some("search stories".into()),
    )
    .unwrap();
    let mut app = crate::prewarmed_app(source).unwrap().unwrap().1;
    app.target = target;
    app
}
fn drift(key: CacheKey) -> PendingRecovery {
    DriftEvent::AuthDrift { key, status: 401 }.into()
}
async fn start(receiver: &mut mpsc::UnboundedReceiver<Started>) -> Started {
    tokio::time::timeout(Duration::from_secs(1), receiver.recv())
        .await
        .unwrap()
        .unwrap()
}
async fn finish(started: Started, outcome: Outcome) {
    assert!(started.finish.send(outcome).is_ok());
    started.returning.await.unwrap();
}
async fn no_start(receiver: &mut mpsc::UnboundedReceiver<Started>) {
    assert!(
        tokio::time::timeout(Duration::from_secs(1), receiver.recv())
            .await
            .is_err()
    );
}

#[tokio::test(start_paused = true)]
async fn superseded_recovery_jobs_do_not_start_the_live_builder() {
    let store = ServerStore::new();
    let original = app(target(0, 0));
    let key = original.key();
    store.insert(key, original.clone()).await.unwrap();
    let (entered, mut observed) = mpsc::unbounded_channel();
    let (sender, receiver) = mpsc::channel(64);
    let recovery = worker(
        receiver,
        store.clone(),
        Arc::new(ControlledBuilder { entered }),
        AuthorityRegistry::new(Duration::ZERO),
    );
    tokio::pin!(recovery);
    sender.send(drift(key)).await.unwrap();
    // Dequeue the old observation, but leave its spawned build unpolled.
    assert!(matches!(
        futures_util::poll!(recovery.as_mut()),
        Poll::Pending
    ));
    // Prewarmed preparation and uncontended publication finish without yielding.
    store.insert(key, original).await.unwrap();
    no_start(&mut observed).await;
    drop(sender);
    recovery.await;
}

#[test]
fn authority_scope_preserves_canonical_host_port_and_ignores_goal_path_and_scheme() {
    let first = Target::new("http://EXAMPLE.test:80/a", Some("first".into())).unwrap();
    let second = Target::new("https://example.test:443/b?q=1", Some("other".into())).unwrap();
    assert_eq!(authority(&first), authority(&second));
    let different = Target::new("http://example.test:8080/", None).unwrap();
    assert_ne!(authority(&first), authority(&different));
    let ipv6 = Target::new("http://[2001:db8::1]:8080/a", None).unwrap();
    let same_ipv6 = Target::new("https://[2001:db8::1]:8080/b", None).unwrap();
    assert_eq!(authority(&ipv6), authority(&same_ipv6));
    assert_ne!(authority(&ipv6), authority(&different));
}

#[tokio::test(start_paused = true)]
async fn full_authority_reservations_keep_active_and_cooling_owners_until_expiry() {
    let store = ServerStore::new();
    let first = app(target(0, 0));
    let first_key = first.key();
    let second = app(target(1, 0));
    let second_key = second.key();
    store.insert(first_key, first.clone()).await.unwrap();
    store.insert(second_key, second.clone()).await.unwrap();
    let original_second = store.current(&second_key).await.unwrap();
    let (entered, mut observed) = mpsc::unbounded_channel();
    let builder = Arc::new(ControlledBuilder { entered });
    let (sender, receiver) = mpsc::channel(64);
    let task = tokio::spawn(worker(
        receiver,
        store.clone(),
        builder,
        AuthorityRegistry::bounded(1, Duration::from_secs(30)),
    ));
    sender.send(drift(first_key)).await.unwrap();
    let active = start(&mut observed).await;
    sender.send(drift(second_key)).await.unwrap();
    no_start(&mut observed).await;
    assert!(Arc::ptr_eq(
        &original_second,
        &store.current(&second_key).await.unwrap()
    ));
    finish(active, Outcome::Success(Box::new(first))).await;
    sender.send(drift(second_key)).await.unwrap();
    no_start(&mut observed).await;
    tokio::time::advance(Duration::from_secs(30)).await;
    sender.send(drift(second_key)).await.unwrap();
    let admitted = start(&mut observed).await;
    assert_eq!(admitted.target, second.target);
    finish(admitted, Outcome::Success(Box::new(second))).await;
    sender.send(drift(first_key)).await.unwrap();
    no_start(&mut observed).await;
    assert!(!Arc::ptr_eq(
        &original_second,
        &store.current(&second_key).await.unwrap()
    ));
    drop(sender);
    task.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn same_authority_goals_coalesce_and_failed_or_panicked_jobs_keep_cooldown() {
    let store = ServerStore::new();
    let first = app(target(0, 0));
    let other_goal = app(target(0, 1));
    let independent = app(target(1, 0));
    let keys = [first.key(), other_goal.key(), independent.key()];
    for app in [first, other_goal.clone(), independent] {
        store.insert(app.key(), app).await.unwrap();
    }
    let original = [
        store.current(&keys[0]).await.unwrap(),
        store.current(&keys[2]).await.unwrap(),
    ];
    let (entered, mut observed) = mpsc::unbounded_channel();
    let (sender, receiver) = mpsc::channel(64);
    let task = tokio::spawn(worker(
        receiver,
        store.clone(),
        Arc::new(ControlledBuilder { entered }),
        AuthorityRegistry::bounded(2, Duration::from_secs(10)),
    ));
    sender.send(drift(keys[0])).await.unwrap();
    let first = start(&mut observed).await;
    sender.send(drift(keys[0])).await.unwrap();
    sender.send(drift(keys[1])).await.unwrap();
    no_start(&mut observed).await;
    finish(first, Outcome::Failure).await;
    sender.send(drift(keys[1])).await.unwrap();
    no_start(&mut observed).await;
    sender.send(drift(keys[2])).await.unwrap();
    let independent = start(&mut observed).await;
    finish(independent, Outcome::Panic).await;
    sender.send(drift(keys[2])).await.unwrap();
    no_start(&mut observed).await;
    assert!(Arc::ptr_eq(
        &original[0],
        &store.current(&keys[0]).await.unwrap()
    ));
    assert!(Arc::ptr_eq(
        &original[1],
        &store.current(&keys[2]).await.unwrap()
    ));
    tokio::time::advance(Duration::from_secs(11)).await;
    sender.send(drift(keys[1])).await.unwrap();
    let admitted = start(&mut observed).await;
    assert_eq!(admitted.target, other_goal.target);
    finish(admitted, Outcome::Success(Box::new(other_goal))).await;
    sender.send(drift(keys[0])).await.unwrap();
    no_start(&mut observed).await;
    drop(sender);
    task.await.unwrap();
}

// A manual deadline avoids depending on auto-advance while a real blocking pool
// is intentionally occupied. Both positive delivery and failure finish in virtual time.
async fn manually_bounded_start(receiver: &mut mpsc::UnboundedReceiver<Started>) -> Started {
    let next = tokio::time::timeout(Duration::from_secs(1), receiver.recv());
    tokio::pin!(next);
    let result = match futures_util::poll!(next.as_mut()) {
        Poll::Ready(result) => result,
        Poll::Pending => {
            tokio::time::advance(Duration::from_secs(1)).await;
            next.await
        }
    };
    result.unwrap().unwrap()
}

#[test]
fn full_recovery_deadline_includes_queued_preparation_without_late_publication() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .start_paused(true)
        .build()
        .unwrap();
    let store =
        ServerStore::with_limits(NonZeroUsize::new(3).unwrap(), NonZeroUsize::new(2).unwrap())
            .unwrap();
    let targets = [target(0, 0), target(1, 0), target(2, 0)];
    let apps = targets.clone().map(app);
    let keys = apps.each_ref().map(CachedApp::key);
    let (started, ready) = std::sync::mpsc::channel();
    let (release, proceed) = std::sync::mpsc::channel();
    let blocker = runtime.spawn_blocking(move || {
        started.send(()).unwrap();
        proceed.recv_timeout(Duration::from_secs(5)).unwrap();
    });
    ready.recv_timeout(Duration::from_secs(2)).unwrap();
    let originals = runtime.block_on(async {
        for app in apps.clone() {
            store.insert(app.key(), app).await.unwrap();
        }
        let originals = [
            store.current(&keys[0]).await.unwrap(),
            store.current(&keys[1]).await.unwrap(),
        ];
        let (entered, mut observed) = mpsc::unbounded_channel();
        let (sender, receiver) = mpsc::channel(64);
        let task = tokio::spawn(worker(
            receiver,
            store.clone(),
            Arc::new(ControlledBuilder { entered }),
            AuthorityRegistry::new(Duration::from_secs(30)),
        ));
        sender.send(drift(keys[0])).await.unwrap();
        sender.send(drift(keys[1])).await.unwrap();
        let first = manually_bounded_start(&mut observed).await;
        let second = manually_bounded_start(&mut observed).await;
        let earliest = first.at.min(second.at);
        let latest = first.at.max(second.at);
        for started in [first, second] {
            let mut compiled = app(started.target.clone());
            compiled.tools[0]
                .definition
                .metadata
                .as_mut()
                .unwrap()
                .tags
                .clear();
            // The current-thread job continues from this signal through its
            // uncontended store read to the blocking preparation await point.
            finish(started, Outcome::Success(Box::new(compiled))).await;
        }
        assert!(matches!(
            store.insert(keys[2], apps[2].clone()).await,
            Err(ReifyError::CapacityExceeded(
                "application preparation admission"
            ))
        ));
        sender.send(drift(keys[2])).await.unwrap();
        tokio::time::advance(
            (earliest + Duration::from_secs(44)).saturating_duration_since(Instant::now()),
        )
        .await;
        assert!(observed.try_recv().is_err());
        tokio::time::advance(
            (latest + Duration::from_secs(46)).saturating_duration_since(Instant::now()),
        )
        .await;
        let next = manually_bounded_start(&mut observed).await;
        assert_eq!(next.target, targets[2]);
        assert!(Arc::ptr_eq(
            &originals[0],
            &store.current(&keys[0]).await.unwrap()
        ));
        assert!(Arc::ptr_eq(
            &originals[1],
            &store.current(&keys[1]).await.unwrap()
        ));
        // Timeouts released logical jobs, but queued real workers still own
        // preparation capacity until the actual blocking pool drains.
        assert!(matches!(
            store.insert(keys[2], apps[2].clone()).await,
            Err(ReifyError::CapacityExceeded(
                "application preparation admission"
            ))
        ));
        finish(next, Outcome::Failure).await;
        drop(sender);
        task.await.unwrap();
        release.send(()).unwrap();
        blocker.await.unwrap();
        originals
    });
    // Runtime shutdown waits for both detached blocking results to be destroyed.
    drop(runtime);
    let verification = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    verification.block_on(async {
        assert!(Arc::ptr_eq(
            &originals[0],
            &store.current(&keys[0]).await.unwrap()
        ));
        assert!(Arc::ptr_eq(
            &originals[1],
            &store.current(&keys[1]).await.unwrap()
        ));
        store.insert(keys[2], apps[2].clone()).await.unwrap();
    });
}
