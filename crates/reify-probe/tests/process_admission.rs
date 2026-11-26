use reify_probe::process::{ChromiumProcess, wait_for_cleanup};
use std::{path::Path, sync::mpsc, time::Duration};

#[test]
fn public_cleanup_wait_includes_canceled_launches_queued_before_spawn() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    let (started, ready) = mpsc::channel();
    let (release, resume) = mpsc::channel();
    let blocker = runtime.spawn_blocking(move || {
        started.send(()).unwrap();
        resume.recv_timeout(Duration::from_secs(5)).unwrap();
    });
    ready.recv_timeout(Duration::from_secs(5)).unwrap();
    runtime.block_on(async {
        {
            let launch = ChromiumProcess::launch(Path::new("/does/not/exist"));
            tokio::pin!(launch);
            assert!(futures_util::poll!(launch.as_mut()).is_pending());
            assert!(wait_for_cleanup(Duration::ZERO).is_err());
        }
        // Dropping the launch future cannot make its queued blocking work
        // disappear from a process-exit cleanup check.
        assert!(wait_for_cleanup(Duration::ZERO).is_err());
        release.send(()).unwrap();
        blocker.await.unwrap();
    });
    wait_for_cleanup(Duration::from_secs(5)).unwrap();
}
