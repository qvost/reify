//! Chromium discovery, isolated profiles, startup detection, and independent reaping.
use crate::failure;
use reify_core::ReifyError;
use std::{
    io::{BufRead, BufReader},
    num::NonZeroUsize,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, LazyLock},
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, Notify, OwnedMutexGuard, oneshot};
use url::Url;
mod admission;
use admission::{Lease, Registry};

const MAX_OWNERS: usize = 64;
const STARTUP_GRACE: Duration = Duration::from_secs(12);
const POOLED_STARTUP_GRACE: Duration = Duration::from_secs(30);
static OWNERS: LazyLock<Arc<Registry>> = LazyLock::new(|| Arc::new(Registry::new(MAX_OWNERS)));

/// Requested Chromium platform sandbox policy, without attesting effective OS restrictions.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ChromiumSandbox {
    /// Keep Chromium's normal platform sandbox enabled.
    #[default]
    Enabled,
    /// Explicitly disable Chromium's sandbox for a deployment that requires it.
    Disabled,
}

/// Immutable launch configuration retained by probes and reusable browser pools.
#[derive(Clone, Debug, Default)]
pub struct ChromiumLaunchOptions {
    /// Selected executable, or automatic discovery when absent.
    pub executable: Option<PathBuf>,
    /// Requested platform sandbox policy, enabled by default.
    pub sandbox: ChromiumSandbox,
}

#[derive(Debug)]
enum StartupSignal {
    Endpoint(Url),
    Failure(SandboxStartupFailure),
}

#[derive(Debug)]
enum SandboxStartupFailure {
    Root,
    Unavailable,
}

impl SandboxStartupFailure {
    fn from_stderr(line: &str) -> Option<Self> {
        if line.contains("Running as root without --no-sandbox is not supported.") {
            Some(Self::Root)
        } else if line.contains("No usable sandbox!") {
            Some(Self::Unavailable)
        } else {
            None
        }
    }

    fn message(&self) -> &'static str {
        match self {
            Self::Root => {
                "Running as root without --no-sandbox is not supported. Run Chromium as a non-root user with a supported sandbox policy."
            }
            Self::Unavailable => {
                "No usable sandbox! Use a supported Chromium executable and runtime sandbox policy."
            }
        }
    }
}

/// Wait for admitted startup work, managed children and reapers after their async runtime has
/// shut down. This blocking process-exit hook lets SIGKILL/reaping finish before
/// the host exits; callers must stop new launches and drop browser owners first. Waits on completion
/// notifications, without polling. A timeout does not kill or forget an owner.
pub fn wait_for_cleanup(timeout: Duration) -> Result<(), ReifyError> {
    OWNERS.wait(timeout)
}

/// A browser whose process group is terminated and reaped even if the async runtime exits.
pub struct ChromiumProcess {
    _owner: ProcessOwner,
    endpoint: Url,
}

struct ProcessOwner(Option<ReapTask>);

struct ReapTask {
    child: Child,
    reader: Option<std::thread::JoinHandle<()>>,
    profile: PathBuf,
    // Fields drop after the cleanup body, with the lease last.
    _lease: Lease,
}

fn remove_profile(profile: &Path) -> bool {
    match std::fs::remove_dir_all(profile) {
        Ok(()) => true,
        Err(error) => error.kind() == std::io::ErrorKind::NotFound,
    }
}
fn executable(path: &Path) -> bool {
    let Ok(meta) = path.metadata() else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}
/// Discover an executable without mutating environment state. Explicit overrides fail closed.
pub fn discover_in(
    override_path: Option<&Path>,
    home: Option<&Path>,
    path: Option<&std::ffi::OsStr>,
) -> Result<PathBuf, ReifyError> {
    if let Some(p) = override_path {
        return if executable(p) {
            Ok(p.to_owned())
        } else {
            Err(failure(
                "REIFY_CHROMIUM_PATH is not executable",
                p.display(),
            ))
        };
    }
    if let Some(home) = home {
        let cache = home.join(".cache/ms-playwright");
        if let Ok(entries) = cache.read_dir() {
            let mut entries: Vec<_> = entries.filter_map(Result::ok).map(|e| e.path()).collect();
            entries.sort();
            entries.reverse();
            for entry in entries {
                if !entry
                    .file_name()
                    .is_some_and(|s| s.to_string_lossy().starts_with("chromium"))
                {
                    continue;
                }
                for relative in [
                    "chrome-linux64/chrome",
                    "chrome-headless-shell",
                    "chrome-linux/chrome",
                    "chrome-linux64/chrome-headless-shell",
                    "chrome-linux/headless_shell",
                    "chrome-headless-shell-linux64/chrome-headless-shell",
                    "chrome-linux64/headless_shell",
                ] {
                    let p = entry.join(relative);
                    if executable(&p) {
                        return Ok(p);
                    }
                }
            }
        }
    }
    if let Some(path) = path {
        for dir in std::env::split_paths(path) {
            for name in [
                "chromium",
                "chromium-browser",
                "google-chrome-stable",
                "google-chrome",
                "chrome-headless-shell",
            ] {
                let p = dir.join(name);
                if executable(&p) {
                    return Ok(p);
                }
            }
        }
    }
    Err(failure(
        "Chromium discovery",
        "set REIFY_CHROMIUM_PATH or install Chromium/Playwright",
    ))
}
/// Find Chromium using the configured override, Playwright cache, then PATH.
pub fn discover() -> Result<PathBuf, ReifyError> {
    discover_in(
        std::env::var_os("REIFY_CHROMIUM_PATH")
            .as_deref()
            .map(Path::new),
        std::env::var_os("HOME").as_deref().map(Path::new),
        std::env::var_os("PATH").as_deref(),
    )
}
/// Parse only a loopback DevTools announcement, ignoring unrelated stderr.
pub fn devtools_endpoint(line: &str) -> Option<Url> {
    let url = Url::parse(line.trim().strip_prefix("DevTools listening on ")?).ok()?;
    (url.scheme() == "ws"
        && matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))
        && url.port().is_some())
    .then_some(url)
}
impl ChromiumProcess {
    /// Launch with a fresh profile and wait at most twelve seconds for DevTools.
    /// A shared 64-owner limit includes queued startup and physical cleanup;
    /// excess launches return `ReifyError::CapacityExceeded` without waiting.
    pub async fn launch(binary: &Path) -> Result<Self, ReifyError> {
        Self::launch_with_options(ChromiumLaunchOptions {
            executable: Some(binary.to_owned()),
            ..ChromiumLaunchOptions::default()
        })
        .await
    }
    /// Launch with the selected executable and explicit sandbox policy.
    /// Failures never retry with a different executable or a weaker sandbox policy.
    pub async fn launch_with_options(options: ChromiumLaunchOptions) -> Result<Self, ReifyError> {
        Self::launch_in(options, OWNERS.clone()).await
    }
    async fn launch_in(
        options: ChromiumLaunchOptions,
        owners: Arc<Registry>,
    ) -> Result<Self, ReifyError> {
        Self::launch_with_grace(options, owners, STARTUP_GRACE).await
    }
    async fn launch_pooled_in(
        options: ChromiumLaunchOptions,
        owners: Arc<Registry>,
    ) -> Result<Self, ReifyError> {
        Self::launch_with_grace(options, owners, POOLED_STARTUP_GRACE).await
    }
    async fn launch_with_grace(
        options: ChromiumLaunchOptions,
        owners: Arc<Registry>,
        startup_grace: Duration,
    ) -> Result<Self, ReifyError> {
        let lease = owners.reserve()?;
        // The blocking closure owns its process guard. If the await is canceled,
        // dropping its output still reaps its child. Admission is already visible
        // to shutdown even while this closure is waiting in the blocking pool.
        let (owner, rx) = tokio::task::spawn_blocking(move || {
            let binary = match options.executable {
                Some(binary) => binary,
                None => discover()?,
            };
            Self::spawn(
                &binary,
                options.sandbox,
                lease,
                std::thread::Builder::new().name("reify-chromium-stderr".into()),
            )
        })
        .await
        .map_err(|_| failure("Chromium launch", "blocking worker failed"))??;
        Self::ready_with_grace(owner, rx, startup_grace).await
    }
    #[cfg(all(test, unix))]
    async fn ready(
        owner: ProcessOwner,
        rx: oneshot::Receiver<StartupSignal>,
    ) -> Result<Self, ReifyError> {
        Self::ready_with_grace(owner, rx, STARTUP_GRACE).await
    }
    async fn ready_with_grace(
        owner: ProcessOwner,
        rx: oneshot::Receiver<StartupSignal>,
        startup_grace: Duration,
    ) -> Result<Self, ReifyError> {
        let signal = tokio::time::timeout(startup_grace, rx)
            .await
            .map_err(|_| failure("Chromium startup", "DevTools timeout"))?
            .map_err(|_| failure("Chromium startup", "exited without a DevTools endpoint"))?;
        let endpoint = match signal {
            StartupSignal::Endpoint(endpoint) => endpoint,
            StartupSignal::Failure(reason) => {
                return Err(failure("Chromium startup", reason.message()));
            }
        };
        Ok(Self {
            _owner: owner,
            endpoint,
        })
    }
    fn spawn(
        binary: &Path,
        sandbox: ChromiumSandbox,
        mut lease: Lease,
        reader_builder: std::thread::Builder,
    ) -> Result<(ProcessOwner, oneshot::Receiver<StartupSignal>), ReifyError> {
        let profile = std::env::temp_dir().join(format!("reify-chromium-{}", uuid::Uuid::new_v4()));
        #[cfg(unix)]
        let mut directory = std::fs::DirBuilder::new();
        #[cfg(not(unix))]
        let directory = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            directory.mode(0o700);
        }
        directory
            .create(&profile)
            .map_err(|e| failure("create Chromium profile", e))?;
        let mut command = Command::new(binary);
        let shell = binary
            .file_name()
            .is_some_and(|n| n.to_string_lossy().contains("shell"));
        command.args([
            if shell {
                "--headless"
            } else {
                "--headless=new"
            },
            "--disable-gpu",
            "--disable-dev-shm-usage",
            "--disable-extensions",
            "--disable-background-networking",
            "--no-first-run",
            "--no-default-browser-check",
            "--remote-debugging-address=127.0.0.1",
            "--remote-debugging-port=0",
        ]);
        if sandbox == ChromiumSandbox::Disabled {
            tracing::warn!("Chromium sandbox explicitly disabled for this managed launch");
            command.arg("--no-sandbox");
        }
        command
            .arg(format!("--user-data-dir={}", profile.display()))
            .arg("about:blank")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        let child = match command.spawn() {
            Ok(c) => c,
            Err(e) => {
                if !remove_profile(&profile) {
                    lease.quarantine();
                }
                return Err(failure("spawn Chromium", e));
            }
        };
        let mut owner = ProcessOwner(Some(ReapTask {
            child,
            reader: None,
            profile,
            _lease: lease,
        }));
        let process = owner
            .0
            .as_mut()
            .ok_or_else(|| failure("Chromium startup", "missing owner"))?;
        let stderr = process
            .child
            .stderr
            .take()
            .ok_or_else(|| failure("Chromium stderr", "pipe missing"))?;
        let (tx, rx) = oneshot::channel();
        process.reader = Some(
            reader_builder
                .spawn(move || {
                    let mut tx = Some(tx);
                    // Keep draining after either terminal signal so logging cannot fill the pipe.
                    // read_until with take bounds individual lines, including malicious launch wrappers.
                    let mut reader = BufReader::new(stderr);
                    let mut line = Vec::with_capacity(256);
                    loop {
                        line.clear();
                        use std::io::Read;
                        match reader.by_ref().take(64 * 1024).read_until(b'\n', &mut line) {
                            Ok(0) | Err(_) => break,
                            Ok(_) => {
                                if tx.is_some() {
                                    let line = String::from_utf8_lossy(&line);
                                    let signal = devtools_endpoint(&line)
                                        .map(StartupSignal::Endpoint)
                                        .or_else(|| {
                                            SandboxStartupFailure::from_stderr(&line)
                                                .map(StartupSignal::Failure)
                                        });
                                    if let Some(signal) = signal
                                        && let Some(tx) = tx.take()
                                    {
                                        let _ = tx.send(signal);
                                    }
                                }
                            }
                        }
                    }
                })
                .map_err(|error| failure("Chromium stderr reader", error))?,
        );
        Ok((owner, rx))
    }
    /// Announced endpoint; discovery uses its port with `/json/version`.
    pub fn endpoint(&self) -> &Url {
        &self.endpoint
    }

    fn is_running(&self) -> bool {
        let Some(process) = self._owner.0.as_ref() else {
            return false;
        };
        #[cfg(target_os = "linux")]
        {
            let state = std::fs::read_to_string(format!("/proc/{}/stat", process.child.id()))
                .ok()
                .and_then(|stat| stat.rsplit_once(')').map(|(_, suffix)| suffix.to_owned()))
                .and_then(|suffix| suffix.split_whitespace().next().map(str::to_owned));
            state.is_some_and(|state| state != "Z" && state != "X")
        }
        #[cfg(not(target_os = "linux"))]
        {
            process
                .reader
                .as_ref()
                .is_some_and(|reader| !reader.is_finished())
        }
    }

    #[cfg(all(test, unix))]
    fn id(&self) -> Option<u32> {
        self._owner.0.as_ref().map(|process| process.child.id())
    }
}

/// A serialized, bounded owner for one reusable headless Chromium process.
#[derive(Clone)]
pub struct BrowserPool {
    inner: Arc<BrowserPoolInner>,
}

struct BrowserPoolInner {
    options: ChromiumLaunchOptions,
    max_probes: NonZeroUsize,
    idle_ttl: Duration,
    state: Arc<Mutex<BrowserPoolState>>,
    idle_changed: Arc<Notify>,
    #[cfg(test)]
    reaper_waiting: Arc<Notify>,
}

impl Drop for BrowserPoolInner {
    fn drop(&mut self) {
        // The reaper enables its waiter while holding a strong reference to us.
        // Final destruction therefore either wakes that registered waiter or
        // precedes the next weak upgrade, which then fails without waiting.
        self.idle_changed.notify_waiters();
    }
}

struct BrowserPoolState {
    process: Option<ChromiumProcess>,
    probes: usize,
    idle_since: Option<Instant>,
    reaper_started: bool,
    #[cfg(test)]
    reaper_task: Option<tokio::task::JoinHandle<()>>,
}

/// Exclusive process lease. An unacknowledged context is retired on drop.
pub struct BrowserLease {
    state: OwnedMutexGuard<BrowserPoolState>,
    launched: bool,
    max_probes: NonZeroUsize,
    idle_ttl: Duration,
    idle_changed: Arc<Notify>,
    context_open: bool,
    invalidated: bool,
}

impl BrowserPool {
    /// Construct a pool with fixed launch policy and bounded retention.
    pub fn new(
        options: ChromiumLaunchOptions,
        max_probes: NonZeroUsize,
        idle_ttl: Duration,
    ) -> Self {
        Self {
            inner: Arc::new(BrowserPoolInner {
                options,
                max_probes,
                idle_ttl,
                state: Arc::new(Mutex::new(BrowserPoolState {
                    process: None,
                    probes: 0,
                    idle_since: None,
                    reaper_started: false,
                    #[cfg(test)]
                    reaper_task: None,
                })),
                idle_changed: Arc::new(Notify::new()),
                #[cfg(test)]
                reaper_waiting: Arc::new(Notify::new()),
            }),
        }
    }

    /// Acquire exclusive ownership, starting a browser when necessary.
    pub async fn acquire(&self) -> Result<BrowserLease, ReifyError> {
        let mut state = self.inner.state.clone().lock_owned().await;
        if !state.reaper_started && !self.inner.idle_ttl.is_zero() {
            state.reaper_started = true;
            let weak = Arc::downgrade(&self.inner);
            let idle_ttl = self.inner.idle_ttl;
            #[cfg(test)]
            let waiting = self.inner.reaper_waiting.clone();
            let reaper = tokio::spawn(async move {
                loop {
                    let Some(inner) = weak.upgrade() else {
                        break;
                    };
                    let changed = inner.idle_changed.clone();
                    let notified = changed.notified();
                    tokio::pin!(notified);
                    notified.as_mut().enable();
                    let expires_at = {
                        let state = inner.state.lock().await;
                        state
                            .idle_since
                            .and_then(|idle_since| idle_since.checked_add(idle_ttl))
                    };
                    drop(inner);

                    let expired = if let Some(expires_at) = expires_at {
                        tokio::select! {
                            _ = tokio::time::sleep_until(tokio::time::Instant::from_std(expires_at)) => true,
                            _ = &mut notified => false,
                        }
                    } else {
                        #[cfg(test)]
                        waiting.notify_one();
                        notified.await;
                        false
                    };
                    if expired {
                        let Some(inner) = weak.upgrade() else {
                            break;
                        };
                        let mut state = inner.state.lock().await;
                        if state
                            .idle_since
                            .is_some_and(|idle_since| idle_since.elapsed() >= idle_ttl)
                        {
                            state.process.take();
                            state.probes = 0;
                            state.idle_since = None;
                        }
                    }
                }
            });
            #[cfg(test)]
            {
                state.reaper_task = Some(reaper);
            }
            #[cfg(not(test))]
            drop(reaper);
        }

        let dead = state
            .process
            .as_ref()
            .is_some_and(|process| !process.is_running());
        let expired = state
            .idle_since
            .is_some_and(|idle_since| idle_since.elapsed() >= self.inner.idle_ttl);
        if dead || expired || state.probes >= self.inner.max_probes.get() {
            state.process.take();
            state.probes = 0;
            state.idle_since = None;
        }
        let launched = state.process.is_none();
        if launched {
            state.process = Some(
                ChromiumProcess::launch_pooled_in(self.inner.options.clone(), OWNERS.clone())
                    .await?,
            );
        }
        state.idle_since = None;
        Ok(BrowserLease {
            state,
            launched,
            max_probes: self.inner.max_probes,
            idle_ttl: self.inner.idle_ttl,
            idle_changed: self.inner.idle_changed.clone(),
            context_open: false,
            invalidated: false,
        })
    }
}

impl BrowserLease {
    pub(crate) fn launched(&self) -> bool {
        self.launched
    }

    /// Borrow the leased browser endpoint.
    pub fn endpoint(&self) -> Result<&Url, ReifyError> {
        self.state
            .process
            .as_ref()
            .map(ChromiumProcess::endpoint)
            .ok_or_else(|| failure("browser pool", "lease has no process"))
    }

    /// Mark context creation before awaiting it, including cancellation ambiguity.
    pub fn context_opening(&mut self) {
        self.context_open = true;
    }

    /// Acknowledge successful disposal before allowing reuse.
    pub fn context_disposed(&mut self) {
        self.context_open = false;
    }

    pub(crate) fn invalidate(&mut self) {
        self.invalidated = true;
    }

    #[cfg(all(test, unix))]
    fn process_id(&self) -> Option<u32> {
        self.state.process.as_ref().and_then(ChromiumProcess::id)
    }
}

impl Drop for BrowserLease {
    fn drop(&mut self) {
        if self.context_open || self.invalidated || self.idle_ttl.is_zero() {
            self.state.process.take();
            self.state.probes = 0;
            self.state.idle_since = None;
            self.idle_changed.notify_one();
            return;
        }

        self.state.probes += 1;
        if self.state.probes >= self.max_probes.get() {
            self.state.process.take();
            self.state.probes = 0;
            self.state.idle_since = None;
        } else {
            self.state.idle_since = Some(Instant::now());
        }
        self.idle_changed.notify_one();
    }
}

impl ProcessOwner {
    fn reap(&mut self, builder: std::thread::Builder) -> std::io::Result<()> {
        if let Some(process) = self.0.take() {
            // ReapTask also cleans up when a failed thread creation drops this
            // closure. That rare fallback is synchronous, not a leaked child.
            builder.spawn(move || drop(process))?;
        }
        Ok(())
    }
}

impl Drop for ProcessOwner {
    fn drop(&mut self) {
        let _ = self.reap(std::thread::Builder::new().name("reify-chromium-reaper".into()));
    }
}

impl Drop for ReapTask {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            // The child starts a dedicated process group. Its PID remains owned
            // until wait(), so it cannot be recycled before these signals.
            unsafe {
                libc::kill(-(self.child.id() as i32), libc::SIGTERM);
            }
        }
        #[cfg(not(unix))]
        {
            let _ = self.child.kill();
        }
        // Do not call try_wait before the final group signal: reaping the
        // leader early would permit PID/process-group reuse.
        std::thread::sleep(Duration::from_millis(500));
        #[cfg(unix)]
        unsafe {
            libc::kill(-(self.child.id() as i32), libc::SIGKILL);
        }
        let _ = self.child.kill();
        let reaped = self.child.wait().is_ok();
        let reader_finished = self
            .reader
            .take()
            .is_none_or(|reader| reader.join().is_ok());
        let profile_removed = remove_profile(&self.profile);
        if !reaped || !reader_finished || !profile_removed {
            self._lease.quarantine();
        }
    }
}

#[cfg(test)]
mod tests;
