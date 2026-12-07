use super::*;
use std::os::unix::fs::PermissionsExt;

struct Fixture {
    binary: PathBuf,
}
impl Fixture {
    fn new(name: &str) -> Self {
        // Execute immutable fixtures: writing executable scripts while parallel
        // tests spawn children can transiently expose writable descriptors to
        // those children and produce ETXTBSY on Linux.
        let binary = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/process")
            .join(name);
        assert!(executable(&binary));
        Self { binary }
    }
    fn ready() -> Self {
        Self::new("ready-shell")
    }
    fn spawn(&self, owners: &Arc<Registry>) -> (ProcessOwner, oneshot::Receiver<StartupSignal>) {
        ChromiumProcess::spawn(
            &self.binary,
            ChromiumSandbox::Enabled,
            owners.reserve().unwrap(),
            std::thread::Builder::new(),
        )
        .unwrap()
    }
}
async fn cleaned(owners: Arc<Registry>) -> Result<(), ReifyError> {
    tokio::task::spawn_blocking(move || owners.wait(Duration::from_secs(5)))
        .await
        .unwrap()
}

pub(super) struct PolicyFixture {
    pub(super) directory: PathBuf,
    pub(super) binary: PathBuf,
}

impl PolicyFixture {
    pub(super) fn new(mode: &str) -> Self {
        use std::os::unix::fs::{DirBuilderExt, symlink};
        let directory = std::env::temp_dir().join(format!("reify-policy-{}", uuid::Uuid::new_v4()));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&directory)
            .unwrap();
        let binary = directory.join("chromium-shell");
        symlink(Fixture::new("policy-shell").binary, &binary).unwrap();
        std::fs::write(directory.join("mode"), mode).unwrap();
        Self { directory, binary }
    }

    pub(super) fn options(&self, sandbox: ChromiumSandbox) -> ChromiumLaunchOptions {
        ChromiumLaunchOptions {
            executable: Some(self.binary.clone()),
            sandbox,
        }
    }

    pub(super) fn launches(&self) -> Vec<Vec<String>> {
        let mut paths: Vec<_> = std::fs::read_dir(&self.directory)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                path.extension()
                    .is_some_and(|extension| extension == "argv")
            })
            .collect();
        paths.sort();
        paths
            .into_iter()
            .map(|path| {
                std::fs::read_to_string(path)
                    .unwrap()
                    .lines()
                    .map(str::to_owned)
                    .collect()
            })
            .collect()
    }
}

impl Drop for PolicyFixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

#[tokio::test]
async fn sandbox_policy_controls_exact_arguments_without_changing_the_selected_executable() {
    for sandbox in [ChromiumSandbox::Enabled, ChromiumSandbox::Disabled] {
        let fixture = PolicyFixture::new("ready");
        let owners = Arc::new(Registry::new(1));
        let process = ChromiumProcess::launch_in(fixture.options(sandbox), owners.clone())
            .await
            .unwrap();
        let profile = process._owner.0.as_ref().unwrap().profile.clone();
        assert_eq!(
            std::fs::metadata(&profile).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            process.endpoint().as_str(),
            "ws://127.0.0.1:12345/devtools/browser/policy"
        );
        let mut expected: Vec<String> = [
            "--headless",
            "--disable-gpu",
            "--disable-dev-shm-usage",
            "--disable-extensions",
            "--disable-background-networking",
            "--no-first-run",
            "--no-default-browser-check",
            "--remote-debugging-address=127.0.0.1",
            "--remote-debugging-port=0",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        if sandbox == ChromiumSandbox::Disabled {
            expected.push("--no-sandbox".into());
        }
        expected.push(format!("--user-data-dir={}", profile.display()));
        expected.push("about:blank".into());
        let launches = fixture.launches();
        assert_eq!(launches.len(), 1);
        assert_eq!(Path::new(&launches[0][0]), fixture.binary);
        assert_eq!(launches[0][1..], expected);
        drop(process);
        cleaned(owners).await.unwrap();
        assert!(!profile.exists());
    }
}

#[tokio::test]
async fn compatibility_launch_and_default_options_request_the_platform_sandbox() {
    assert_eq!(
        ChromiumLaunchOptions::default().sandbox,
        ChromiumSandbox::Enabled
    );
    let fixture = PolicyFixture::new("ready");
    let process = ChromiumProcess::launch(&fixture.binary).await.unwrap();
    let profile = process._owner.0.as_ref().unwrap().profile.clone();
    assert!(
        fixture.launches()[0]
            .iter()
            .all(|argument| !argument.contains("sandbox"))
    );
    drop(process);
    tokio::task::spawn_blocking(|| wait_for_cleanup(Duration::from_secs(5)))
        .await
        .unwrap()
        .unwrap();
    assert!(!profile.exists());
}

#[tokio::test]
async fn known_sandbox_failures_are_fixed_early_signals_without_retry_or_stderr_leakage() {
    for (mode, expected) in [
        (
            "root",
            "Chromium startup: Running as root without --no-sandbox is not supported. Run Chromium as a non-root user with a supported sandbox policy.",
        ),
        (
            "failure-first",
            "Chromium startup: Running as root without --no-sandbox is not supported. Run Chromium as a non-root user with a supported sandbox policy.",
        ),
        (
            "unavailable",
            "Chromium startup: No usable sandbox! Use a supported Chromium executable and runtime sandbox policy.",
        ),
        (
            "unknown",
            "Chromium startup: exited without a DevTools endpoint",
        ),
    ] {
        for sandbox in [ChromiumSandbox::Enabled, ChromiumSandbox::Disabled] {
            let fixture = PolicyFixture::new(mode);
            let owners = Arc::new(Registry::new(1));
            let result = tokio::time::timeout(
                Duration::from_secs(2),
                ChromiumProcess::launch_in(fixture.options(sandbox), owners.clone()),
            )
            .await
            .unwrap();
            let Err(ReifyError::ExecutionError(message)) = result else {
                panic!("expected fixed startup failure");
            };
            assert_eq!(message, expected);
            assert!(!message.contains("private-wrapper-token"));
            assert!(!message.contains("/private/wrapper/path"));
            assert!(!message.contains("https://private.invalid"));
            let launches = fixture.launches();
            assert_eq!(launches.len(), 1);
            let profile = PathBuf::from(
                launches[0]
                    .iter()
                    .find_map(|arg| arg.strip_prefix("--user-data-dir="))
                    .unwrap(),
            );
            let pid = std::fs::read_to_string(fixture.directory.join("pid")).unwrap();
            cleaned(owners).await.unwrap();
            assert!(!profile.exists());
            #[cfg(target_os = "linux")]
            assert!(!Path::new(&format!("/proc/{}", pid.trim())).exists());
            #[cfg(not(target_os = "linux"))]
            let _ = pid;
            if let Ok(descendant) = std::fs::read_to_string(fixture.directory.join("descendant")) {
                let descendant: i32 = descendant.trim().parse().unwrap();
                assert_eq!(
                    unsafe { libc::kill(descendant, 0) },
                    -1,
                    "owned descendant survived cleanup"
                );
                assert_eq!(
                    std::io::Error::last_os_error().raw_os_error(),
                    Some(libc::ESRCH)
                );
            }
        }
    }
}

#[tokio::test]
async fn first_terminal_signal_wins_and_stderr_keeps_draining_after_either_signal() {
    for mode in ["endpoint-first", "failure-first"] {
        let fixture = PolicyFixture::new(mode);
        let owners = Arc::new(Registry::new(1));
        let (owner, receiver) = ChromiumProcess::spawn(
            &fixture.binary,
            ChromiumSandbox::Enabled,
            owners.reserve().unwrap(),
            std::thread::Builder::new(),
        )
        .unwrap();
        let signal = tokio::time::timeout(Duration::from_secs(2), receiver)
            .await
            .unwrap()
            .unwrap();
        match signal {
            StartupSignal::Endpoint(endpoint) => {
                assert_eq!(mode, "endpoint-first");
                assert_eq!(endpoint.path(), "/devtools/browser/policy");
            }
            StartupSignal::Failure(SandboxStartupFailure::Root) => {
                assert_eq!(mode, "failure-first")
            }
            StartupSignal::Failure(SandboxStartupFailure::Unavailable) => {
                panic!("unexpected sandbox failure category")
            }
        }
        tokio::time::timeout(Duration::from_secs(2), async {
            while !fixture.directory.join("drained").exists() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(fixture.launches().len(), 1);
        drop(owner);
        cleaned(owners).await.unwrap();
    }
}

#[tokio::test]
async fn a_missing_explicit_executable_fails_without_fallback_for_either_policy() {
    let fixture = PolicyFixture::new("ready");
    for sandbox in [ChromiumSandbox::Enabled, ChromiumSandbox::Disabled] {
        let owners = Arc::new(Registry::new(1));
        let result = ChromiumProcess::launch_in(
            ChromiumLaunchOptions {
                executable: Some(fixture.directory.join("missing-browser")),
                sandbox,
            },
            owners.clone(),
        )
        .await;
        assert!(
            matches!(result, Err(ReifyError::ExecutionError(message)) if message.starts_with("spawn Chromium:"))
        );
        cleaned(owners).await.unwrap();
        assert!(fixture.launches().is_empty());
    }
}

#[tokio::test]
async fn ready_process_retains_capacity_through_reader_join_and_profile_cleanup() {
    let fixture = Fixture::ready();
    let owners = Arc::new(Registry::new(1));
    let mut process =
        ChromiumProcess::launch_in(launch_options(Some(fixture.binary.clone())), owners.clone())
            .await
            .unwrap();
    assert_eq!(process.endpoint().port(), Some(12345));
    let task = process._owner.0.as_mut().unwrap();
    let profile = task.profile.clone();
    let pid = task.child.id();
    assert_eq!(
        std::fs::metadata(&profile).unwrap().permissions().mode() & 0o777,
        0o700
    );
    let reader = task.reader.take().unwrap();
    let (finished, read_done) = oneshot::channel();
    let (release, resumed) = std::sync::mpsc::channel();
    // Hold real reader completion after its actual EOF. The reaper must keep
    // admission until it joins this handle, not merely until child.wait().
    task.reader = Some(std::thread::spawn(move || {
        reader.join().unwrap();
        finished.send(()).unwrap();
        let _ = resumed.recv_timeout(Duration::from_secs(5));
    }));
    assert!(owners.reserve().is_err());
    drop(process);
    tokio::time::timeout(Duration::from_secs(5), read_done)
        .await
        .unwrap()
        .unwrap();
    assert!(owners.reserve().is_err());
    assert!(owners.wait(Duration::ZERO).is_err());
    let waiting = owners.clone();
    assert!(
        tokio::task::spawn_blocking(move || waiting.wait(Duration::from_secs(1)))
            .await
            .unwrap()
            .is_err()
    );
    assert!(owners.reserve().is_err());
    assert!(profile.exists());
    release.send(()).unwrap();
    cleaned(owners.clone()).await.unwrap();
    assert!(!profile.exists());
    #[cfg(target_os = "linux")]
    assert!(!Path::new(&format!("/proc/{pid}")).exists());
    #[cfg(not(target_os = "linux"))]
    let _ = pid;
    drop(owners.reserve().unwrap());
}

#[tokio::test(start_paused = true)]
async fn slow_devtools_announcement_is_accepted_within_the_startup_grace() {
    let fixture = Fixture::new("quiet-shell");
    let owners = Arc::new(Registry::new(1));
    let (owner, _stderr_receiver) = fixture.spawn(&owners);
    let (announcement, receiver) = oneshot::channel();
    let ready = ChromiumProcess::ready_with_grace(owner, receiver, POOLED_STARTUP_GRACE);
    tokio::pin!(ready);
    assert!(futures_util::poll!(ready.as_mut()).is_pending());
    tokio::time::advance(Duration::from_secs(13)).await;
    assert!(futures_util::poll!(ready.as_mut()).is_pending());
    announcement
        .send(StartupSignal::Endpoint(
            Url::parse("ws://127.0.0.1:12345/devtools/browser/slow").unwrap(),
        ))
        .unwrap();
    let process = ready.await.unwrap();
    assert_eq!(process.endpoint().path(), "/devtools/browser/slow");
    drop(process);
    cleaned(owners).await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn pooled_startup_grace_has_a_thirty_second_cutoff_and_reaps() {
    let fixture = Fixture::new("quiet-shell");
    let owners = Arc::new(Registry::new(1));
    let (owner, receiver) = fixture.spawn(&owners);
    let ready = ChromiumProcess::ready_with_grace(owner, receiver, POOLED_STARTUP_GRACE);
    tokio::pin!(ready);
    assert!(futures_util::poll!(ready.as_mut()).is_pending());
    tokio::time::advance(Duration::from_secs(29)).await;
    assert!(futures_util::poll!(ready.as_mut()).is_pending());
    tokio::time::advance(Duration::from_secs(1)).await;
    assert!(
        matches!(ready.await, Err(ReifyError::ExecutionError(message)) if message.contains("DevTools timeout"))
    );
    cleaned(owners).await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn startup_deadline_keeps_ownership_until_real_reaping_finishes() {
    let fixture = Fixture::new("quiet-shell");
    let owners = Arc::new(Registry::new(1));
    let (owner, receiver) = fixture.spawn(&owners);
    let profile = owner.0.as_ref().unwrap().profile.clone();
    {
        let ready = ChromiumProcess::ready(owner, receiver);
        tokio::pin!(ready);
        assert!(futures_util::poll!(ready.as_mut()).is_pending());
        tokio::time::advance(Duration::from_secs(11)).await;
        assert!(futures_util::poll!(ready.as_mut()).is_pending());
        tokio::time::advance(Duration::from_secs(1)).await;
        assert!(
            matches!(ready.await, Err(ReifyError::ExecutionError(message)) if message.contains("DevTools timeout"))
        );
    }
    cleaned(owners.clone()).await.unwrap();
    assert!(!profile.exists());
    drop(owners.reserve().unwrap());
}

#[tokio::test]
async fn canceling_startup_after_spawn_reaps_the_same_owned_child() {
    let fixture = Fixture::new("quiet-shell");
    let owners = Arc::new(Registry::new(1));
    let (owner, receiver) = fixture.spawn(&owners);
    let profile = owner.0.as_ref().unwrap().profile.clone();
    {
        let ready = ChromiumProcess::ready(owner, receiver);
        tokio::pin!(ready);
        assert!(futures_util::poll!(ready.as_mut()).is_pending());
        assert!(owners.reserve().is_err());
    }
    cleaned(owners.clone()).await.unwrap();
    assert!(!profile.exists());
}

#[tokio::test]
async fn closed_or_invalid_devtools_announcements_do_not_leak_owners() {
    for name in ["exited-shell", "invalid-shell"] {
        let fixture = Fixture::new(name);
        let owners = Arc::new(Registry::new(1));
        assert!(
            matches!(ChromiumProcess::launch_in(launch_options(Some(fixture.binary.clone())), owners.clone()).await, Err(ReifyError::ExecutionError(message)) if message.contains("without a DevTools endpoint"))
        );
        cleaned(owners).await.unwrap();
    }
}

#[tokio::test]
async fn cleanup_failure_quarantines_the_slot_without_claiming_success() {
    let fixture = Fixture::ready();
    let owners = Arc::new(Registry::new(1));
    let process =
        ChromiumProcess::launch_in(launch_options(Some(fixture.binary.clone())), owners.clone())
            .await
            .unwrap();
    let profile = process._owner.0.as_ref().unwrap().profile.clone();
    std::fs::remove_dir_all(&profile).unwrap();
    std::fs::write(&profile, b"force a real NotADirectory cleanup error").unwrap();
    drop(process);
    assert!(
        cleaned(owners.clone())
            .await
            .unwrap_err()
            .to_string()
            .contains("quarantined")
    );
    assert!(matches!(
        owners.reserve(),
        Err(ReifyError::CapacityExceeded(_))
    ));
    std::fs::remove_file(&profile).unwrap();
    assert!(owners.wait(Duration::ZERO).is_err());
}

#[tokio::test]
async fn already_removed_profiles_are_clean_and_do_not_quarantine_capacity() {
    let fixture = Fixture::ready();
    let owners = Arc::new(Registry::new(1));
    let process =
        ChromiumProcess::launch_in(launch_options(Some(fixture.binary.clone())), owners.clone())
            .await
            .unwrap();
    let profile = process._owner.0.as_ref().unwrap().profile.clone();
    std::fs::remove_dir_all(&profile).unwrap();
    drop(process);
    cleaned(owners.clone()).await.unwrap();
    drop(owners.reserve().unwrap());
}

#[tokio::test]
async fn failed_reader_completion_quarantines_cleanup_under_unwinding_tests() {
    let fixture = Fixture::ready();
    let owners = Arc::new(Registry::new(1));
    let mut process =
        ChromiumProcess::launch_in(launch_options(Some(fixture.binary.clone())), owners.clone())
            .await
            .unwrap();
    let task = process._owner.0.as_mut().unwrap();
    let profile = task.profile.clone();
    let reader = task.reader.take().unwrap();
    task.reader = Some(std::thread::spawn(move || {
        reader.join().unwrap();
        panic!("fixture reader completion failure");
    }));
    drop(process);
    assert!(
        cleaned(owners.clone())
            .await
            .unwrap_err()
            .to_string()
            .contains("quarantined")
    );
    assert!(!profile.exists());
    assert!(owners.reserve().is_err());
}

#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
#[test]
fn failed_native_reaper_thread_creation_cleans_up_synchronously() {
    let fixture = Fixture::ready();
    let owners = Arc::new(Registry::new(1));
    let (mut owner, _receiver) = fixture.spawn(&owners);
    let profile = owner.0.as_ref().unwrap().profile.clone();
    let pid = owner.0.as_ref().unwrap().child.id();
    // This real native thread request exceeds Linux's address space; there is
    // no mocked spawner. Closure destruction must run ReapTask's fallback Drop.
    assert!(
        owner
            .reap(std::thread::Builder::new().stack_size(isize::MAX as usize))
            .is_err()
    );
    assert!(owner.0.is_none());
    owners.wait(Duration::ZERO).unwrap();
    assert!(!profile.exists());
    assert!(!Path::new(&format!("/proc/{pid}")).exists());
    drop(owners.reserve().unwrap());
}

#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
#[test]
fn failed_native_stderr_thread_creation_still_reaps_its_registered_child() {
    let fixture = Fixture::ready();
    let owners = Arc::new(Registry::new(1));
    assert!(
        matches!(ChromiumProcess::spawn(&fixture.binary, ChromiumSandbox::Enabled, owners.reserve().unwrap(), std::thread::Builder::new().stack_size(isize::MAX as usize)), Err(ReifyError::ExecutionError(message)) if message.contains("stderr reader"))
    );
    owners.wait(Duration::from_secs(5)).unwrap();
    drop(owners.reserve().unwrap());
}

#[tokio::test]
#[ignore = "opt-in release benchmark requiring installed Chromium and real process cleanup"]
async fn benchmark_real_chromium_cleanup() {
    let binary = discover().expect("release lifecycle benchmark requires installed Chromium");
    let owners = Arc::new(Registry::new(1));
    let started = std::time::Instant::now();
    let process = ChromiumProcess::launch_in(launch_options(Some(binary)), owners.clone())
        .await
        .unwrap();
    let startup = started.elapsed();
    let profile = process._owner.0.as_ref().unwrap().profile.clone();
    let cleanup_started = std::time::Instant::now();
    drop(process);
    cleaned(owners.clone()).await.unwrap();
    let cleanup = cleanup_started.elapsed();
    let elapsed = started.elapsed();
    assert!(!profile.exists());
    drop(owners.reserve().unwrap());
    println!(
        "chromium_lifecycle_us={} startup_us={} cleanup_us={} iterations=1 completed_processes=1 profiles_removed=1 errors=0",
        elapsed.as_micros(),
        startup.as_micros(),
        cleanup.as_micros()
    );
}
