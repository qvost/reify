//! Chromium discovery, isolated profiles, startup detection, and independent reaping.
use crate::failure;
use reify_core::ReifyError;
use std::{
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, LazyLock},
    time::Duration,
};
use tokio::sync::oneshot;
use url::Url;
mod admission;
use admission::{Lease, Registry};

const MAX_OWNERS: usize = 64;
static OWNERS: LazyLock<Arc<Registry>> = LazyLock::new(|| Arc::new(Registry::new(MAX_OWNERS)));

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
    /// Launch with a fresh profile and wait at most ten seconds for DevTools.
    /// A shared 64-owner limit includes queued startup and physical cleanup;
    /// excess launches return `ReifyError::CapacityExceeded` without waiting.
    pub async fn launch(binary: &Path) -> Result<Self, ReifyError> {
        Self::launch_optional(Some(binary.to_owned())).await
    }
    pub(crate) async fn discover_and_launch() -> Result<Self, ReifyError> {
        Self::launch_optional(None).await
    }
    async fn launch_optional(binary: Option<PathBuf>) -> Result<Self, ReifyError> {
        Self::launch_in(binary, OWNERS.clone()).await
    }
    async fn launch_in(binary: Option<PathBuf>, owners: Arc<Registry>) -> Result<Self, ReifyError> {
        let lease = owners.reserve()?;
        // The blocking closure owns its process guard. If the await is canceled,
        // dropping its output still reaps its child. Admission is already visible
        // to shutdown even while this closure is waiting in the blocking pool.
        let (owner, rx) = tokio::task::spawn_blocking(move || {
            let binary = match binary {
                Some(binary) => binary,
                None => discover()?,
            };
            Self::spawn(
                &binary,
                lease,
                std::thread::Builder::new().name("reify-chromium-stderr".into()),
            )
        })
        .await
        .map_err(|_| failure("Chromium launch", "blocking worker failed"))??;
        Self::ready(owner, rx).await
    }
    async fn ready(owner: ProcessOwner, rx: oneshot::Receiver<Url>) -> Result<Self, ReifyError> {
        let endpoint = tokio::time::timeout(Duration::from_secs(10), rx)
            .await
            .map_err(|_| failure("Chromium startup", "DevTools timeout"))?
            .map_err(|_| failure("Chromium startup", "exited without a DevTools endpoint"))?;
        Ok(Self {
            _owner: owner,
            endpoint,
        })
    }
    fn spawn(
        binary: &Path,
        mut lease: Lease,
        reader_builder: std::thread::Builder,
    ) -> Result<(ProcessOwner, oneshot::Receiver<Url>), ReifyError> {
        let profile = std::env::temp_dir().join(format!("reify-chromium-{}", uuid::Uuid::new_v4()));
        let mut directory = std::fs::DirBuilder::new();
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
        command
            .args([
                if shell {
                    "--headless"
                } else {
                    "--headless=new"
                },
                "--disable-gpu",
                "--no-sandbox",
                "--disable-dev-shm-usage",
                "--disable-extensions",
                "--disable-background-networking",
                "--no-first-run",
                "--no-default-browser-check",
                "--remote-debugging-address=127.0.0.1",
                "--remote-debugging-port=0",
            ])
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
                    // Keep draining after discovery so browser logging cannot fill the pipe.
                    // read_until with take bounds individual lines, including malicious launch wrappers.
                    let mut reader = BufReader::new(stderr);
                    let mut line = Vec::with_capacity(256);
                    loop {
                        line.clear();
                        use std::io::Read;
                        match reader.by_ref().take(64 * 1024).read_until(b'\n', &mut line) {
                            Ok(0) | Err(_) => break,
                            Ok(_) => {
                                if let Some(url) =
                                    devtools_endpoint(&String::from_utf8_lossy(&line))
                                    && let Some(tx) = tx.take()
                                {
                                    let _ = tx.send(url);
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
