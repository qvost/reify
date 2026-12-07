use super::*;

fn launch_options(executable: Option<PathBuf>) -> ChromiumLaunchOptions {
    ChromiumLaunchOptions {
        executable,
        ..ChromiumLaunchOptions::default()
    }
}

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
            ChromiumProcess::launch_in(launch_options(binary), owners.clone()).await,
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
            ChromiumProcess::launch_in(
                launch_options(Some(PathBuf::from("/does/not/exist"))),
                owners.clone()
            )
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
            let launch = ChromiumProcess::launch_in(
                launch_options(Some(PathBuf::from("/does/not/exist"))),
                owners.clone(),
            );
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
        let launch = ChromiumProcess::launch_in(
            launch_options(Some(PathBuf::from("/does/not/exist"))),
            owners.clone(),
        );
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

#[cfg(unix)]
mod pool_tests {
    use super::*;
    use std::{num::NonZeroUsize, os::unix::fs::PermissionsExt};

    struct Temp(PathBuf);

    impl Temp {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("reify-pool-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn browser(&self) -> PathBuf {
            let binary = self.0.join("chromium");
            std::fs::write(
                &binary,
                "#!/bin/sh\necho 'DevTools listening on ws://127.0.0.1:12345/devtools/browser/test' >&2\ntrap '' TERM\nwhile :; do sleep 1; done\n",
            )
            .unwrap();
            std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
            binary
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn pool(binary: PathBuf, max_probes: usize, idle_ttl: Duration) -> BrowserPool {
        BrowserPool::new(
            launch_options(Some(binary)),
            NonZeroUsize::new(max_probes).unwrap(),
            idle_ttl,
        )
    }

    fn process_exists(pid: u32) -> bool {
        // SAFETY: signal zero only checks whether the owned child PID still exists.
        (unsafe { libc::kill(pid as i32, 0) == 0 })
            || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
    }

    async fn wait_until_reaped(pid: u32) {
        tokio::time::timeout(Duration::from_secs(3), async {
            while process_exists(pid) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    }

    // Observe this pool's registered indefinite wait, then join its exact task.
    // Merely checking Weak::upgrade would miss a detached task holding Notify.
    async fn assert_reaper_exits_on_drop(pool: BrowserPool) {
        tokio::time::timeout(Duration::from_secs(3), pool.inner.reaper_waiting.notified())
            .await
            .expect("reaper must reach its registered indefinite wait");
        let task = pool.inner.state.lock().await.reaper_task.take().unwrap();
        drop(pool);
        tokio::time::timeout(Duration::from_secs(3), task)
            .await
            .expect("destroyed pool must wake and finish its own reaper")
            .unwrap();
    }

    #[tokio::test]
    async fn reaper_exits_when_pool_dropped_after_idle_expiry() {
        let temp = Temp::new();
        let pool = pool(temp.browser(), 10, Duration::from_millis(30));
        let lease = pool.acquire().await.unwrap();
        let pid = lease.process_id().unwrap();
        drop(lease);
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if pool.inner.state.lock().await.process.is_none() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("idle expiry must retire the process before pool destruction");
        assert_reaper_exits_on_drop(pool).await;
        wait_until_reaped(pid).await;
    }

    #[tokio::test]
    async fn reaper_exits_when_pool_dropped_after_dirty_retirement() {
        let temp = Temp::new();
        let pool = pool(temp.browser(), 10, Duration::from_secs(60));
        let mut lease = pool.acquire().await.unwrap();
        let pid = lease.process_id().unwrap();
        lease.context_opening();
        drop(lease);
        assert_reaper_exits_on_drop(pool).await;
        wait_until_reaped(pid).await;
    }

    #[tokio::test]
    async fn reaper_exits_when_pool_dropped_after_failed_launch() {
        let pool = pool(
            PathBuf::from("/does/not/exist"),
            10,
            Duration::from_secs(60),
        );
        assert!(pool.acquire().await.is_err());
        assert_reaper_exits_on_drop(pool).await;
    }

    #[tokio::test]
    async fn reuses_then_recycles_at_the_probe_limit_and_reaps_on_drop() {
        let temp = Temp::new();
        let pool = pool(temp.browser(), 2, Duration::from_secs(60));
        let first = pool.acquire().await.unwrap();
        assert!(first.launched());
        let first_pid = first.process_id().unwrap();
        drop(first);
        let second = pool.acquire().await.unwrap();
        assert!(!second.launched());
        assert_eq!(second.process_id(), Some(first_pid));
        drop(second);
        let third = pool.acquire().await.unwrap();
        assert!(third.launched());
        let third_pid = third.process_id().unwrap();
        assert_ne!(third_pid, first_pid);
        drop(third);
        drop(pool);
        tokio::task::spawn_blocking(|| wait_for_cleanup(Duration::from_secs(3)))
            .await
            .unwrap()
            .unwrap();
        assert!(!process_exists(third_pid));
    }

    #[tokio::test]
    async fn idle_timeout_and_unfinished_context_both_force_recycling() {
        let temp = Temp::new();
        let pool = pool(temp.browser(), 10, Duration::from_millis(30));
        let first = pool.acquire().await.unwrap();
        let first_pid = first.process_id().unwrap();
        drop(first);
        wait_until_reaped(first_pid).await;
        let second = pool.acquire().await.unwrap();
        let second_pid = second.process_id().unwrap();
        assert!(second.launched());
        assert_ne!(second_pid, first_pid);
        let mut second = second;
        second.context_opening();
        drop(second);
        let third = pool.acquire().await.unwrap();
        assert_ne!(third.process_id(), Some(second_pid));
        assert!(third.launched());
        drop(third);
        drop(pool);
        tokio::task::spawn_blocking(|| wait_for_cleanup(Duration::from_secs(3)))
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn a_crashed_browser_is_replaced_before_the_next_lease() {
        let temp = Temp::new();
        let pool = pool(temp.browser(), 100, Duration::from_secs(60));
        let first = pool.acquire().await.unwrap();
        let first_pid = first.process_id().unwrap();
        drop(first);
        // SAFETY: the child pid remains owned by the ChromiumProcess until its
        // process group is signaled and waited by the reaper.
        assert_eq!(unsafe { libc::kill(first_pid as i32, libc::SIGKILL) }, 0);
        let replacement = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let lease = pool.acquire().await.unwrap();
                if lease.process_id() != Some(first_pid) {
                    break lease;
                }
                drop(lease);
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let replacement_pid = replacement.process_id().unwrap();
        assert!(replacement.launched());
        drop(replacement);
        drop(pool);
        tokio::task::spawn_blocking(|| wait_for_cleanup(Duration::from_secs(3)))
            .await
            .unwrap()
            .unwrap();
        assert!(!process_exists(first_pid));
        assert!(!process_exists(replacement_pid));
    }

    #[tokio::test]
    async fn pooled_policy_survives_reuse_limits_invalidation_and_idle_replacement() {
        for sandbox in [ChromiumSandbox::Enabled, ChromiumSandbox::Disabled] {
            let fixture = unix::PolicyFixture::new("ready");
            let mut options = fixture.options(sandbox);
            let pool = BrowserPool::new(
                options.clone(),
                NonZeroUsize::new(2).unwrap(),
                Duration::from_millis(40),
            );
            options.executable = Some(fixture.directory.join("must-not-be-selected"));
            options.sandbox = if sandbox == ChromiumSandbox::Enabled {
                ChromiumSandbox::Disabled
            } else {
                ChromiumSandbox::Enabled
            };
            let first = pool.acquire().await.unwrap();
            let first_pid = first.process_id().unwrap();
            assert!(first.launched());
            drop(first);
            let second = pool.acquire().await.unwrap();
            assert!(!second.launched());
            assert_eq!(second.process_id(), Some(first_pid));
            drop(second);
            let mut third = pool.acquire().await.unwrap();
            assert!(third.launched());
            assert_ne!(third.process_id(), Some(first_pid));
            third.invalidate();
            drop(third);
            let fourth = pool.acquire().await.unwrap();
            assert!(fourth.launched());
            let fourth_pid = fourth.process_id().unwrap();
            drop(fourth);
            wait_until_reaped(fourth_pid).await;
            let fifth = pool.acquire().await.unwrap();
            assert!(fifth.launched());
            assert_ne!(fifth.process_id(), Some(fourth_pid));
            drop(fifth);
            drop(pool);
            tokio::task::spawn_blocking(|| wait_for_cleanup(Duration::from_secs(5)))
                .await
                .unwrap()
                .unwrap();
            let launches = fixture.launches();
            assert_eq!(launches.len(), 4);
            for argv in launches {
                assert_eq!(Path::new(&argv[0]), fixture.binary);
                assert_eq!(
                    argv.iter()
                        .filter(|argument| argument.as_str() == "--no-sandbox")
                        .count(),
                    usize::from(sandbox == ChromiumSandbox::Disabled)
                );
            }
        }
    }
}
