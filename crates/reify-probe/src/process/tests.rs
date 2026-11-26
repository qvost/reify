use super::*;

#[cfg(unix)]
mod unix;

#[test]
fn default_registry_uses_one_shared_finite_limit_without_a_runtime() {
    assert!(tokio::runtime::Handle::try_current().is_err());
    assert_eq!(MAX_OWNERS, 64);
    assert!(Arc::ptr_eq(&OWNERS, &OWNERS.clone()));
}

#[tokio::test]
async fn full_admission_rejects_explicit_and_automatic_launch_before_startup() {
    let owners = Arc::new(Registry::new(0));
    for binary in [None, Some(PathBuf::from("/does/not/exist"))] {
        assert!(matches!(
            ChromiumProcess::launch_in(binary, owners.clone()).await,
            Err(ReifyError::CapacityExceeded(
                "managed Chromium startup/reaping"
            ))
        ));
    }
    owners.wait(Duration::ZERO).unwrap();
}

#[tokio::test]
async fn failed_spawn_returns_its_admission_without_partial_owners() {
    let owners = Arc::new(Registry::new(1));
    for _ in 0..8 {
        assert!(matches!(
            ChromiumProcess::launch_in(Some(PathBuf::from("/does/not/exist")), owners.clone())
                .await,
            Err(ReifyError::ExecutionError(_))
        ));
        owners.wait(Duration::ZERO).unwrap();
        drop(owners.reserve().unwrap());
    }
}

#[test]
fn canceled_queued_launch_stays_visible_until_its_blocking_work_finishes() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    let owners = Arc::new(Registry::new(1));
    let (started, ready) = std::sync::mpsc::channel();
    let (release, resume) = std::sync::mpsc::channel();
    let blocker = runtime.spawn_blocking(move || {
        started.send(()).unwrap();
        resume.recv_timeout(Duration::from_secs(5)).unwrap();
    });
    ready.recv_timeout(Duration::from_secs(5)).unwrap();
    runtime.block_on(async {
        {
            let launch =
                ChromiumProcess::launch_in(Some(PathBuf::from("/does/not/exist")), owners.clone());
            tokio::pin!(launch);
            assert!(futures_util::poll!(launch.as_mut()).is_pending());
            assert!(matches!(
                owners.reserve(),
                Err(ReifyError::CapacityExceeded(_))
            ));
        }
        // Canceled awaiter, but the actual closure is still queued behind blocker.
        assert!(owners.wait(Duration::ZERO).is_err());
        assert!(owners.reserve().is_err());
        release.send(()).unwrap();
        blocker.await.unwrap();
    });
    // Outside the runtime driver: the queued native launch can still finish.
    owners.wait(Duration::from_secs(5)).unwrap();
    drop(owners.reserve().unwrap());
}

#[test]
fn runtime_shutdown_does_not_hide_a_reserved_detached_launch() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    let owners = Arc::new(Registry::new(1));
    let (started, ready) = std::sync::mpsc::channel();
    let (release, resume) = std::sync::mpsc::channel();
    runtime.spawn_blocking(move || {
        started.send(()).unwrap();
        resume.recv_timeout(Duration::from_secs(5)).unwrap();
    });
    ready.recv_timeout(Duration::from_secs(5)).unwrap();
    runtime.block_on(async {
        let launch =
            ChromiumProcess::launch_in(Some(PathBuf::from("/does/not/exist")), owners.clone());
        tokio::pin!(launch);
        assert!(futures_util::poll!(launch.as_mut()).is_pending());
        assert!(owners.wait(Duration::ZERO).is_err());
    });
    runtime.shutdown_timeout(Duration::ZERO);
    // Tokio may cancel queued blocking work at shutdown, or execute it once the
    // blocker exits. Both paths must eventually drop that same reservation.
    release.send(()).unwrap();
    owners.wait(Duration::from_secs(5)).unwrap();
}
