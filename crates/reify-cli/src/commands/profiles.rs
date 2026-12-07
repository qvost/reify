//! Bounded offline storage and explicit downloads for signed community profiles.
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use crate::{CliError, args::PullArgs, failure};
use chrono::{DateTime, Utc};
use reify_core::{
    ReifyError,
    profiles::registry::{
        MAX_ENVELOPE_BYTES, MAX_PROFILES, MAX_TRUST_BYTES, ProfileCatalog, TrustStore,
        normalize_domain, validate_transport_url,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};
use url::Url;

const MAX_STATE_BYTES: usize = MAX_PROFILES * (MAX_ENVELOPE_BYTES + 1024);
const STATE_FILE: &str = "installed.json";

/// Explicit local storage and trust paths, also suitable for isolated embedding.
#[derive(Clone, Debug)]
pub struct ProfilePaths {
    /// Directory containing installed.json and a stable installation lock.
    pub directory: PathBuf,
    /// Operator-owned scoped public-key policy. Never written by a pull.
    pub trust_file: PathBuf,
}
impl ProfilePaths {
    /// Resolve CLI overrides or the user data directory. No paths are created.
    pub fn discover(
        directory: Option<PathBuf>,
        trust_file: Option<PathBuf>,
    ) -> Result<Self, CliError> {
        let directory = match directory {
            Some(directory) if !directory.as_os_str().is_empty() => directory,
            Some(_) => return Err(failure("profile directory cannot be empty")),
            None => default_directory()?,
        };
        let trust_file = trust_file.unwrap_or_else(|| directory.join("trust.json"));
        if trust_file.as_os_str().is_empty() {
            return Err(failure("profile trust path cannot be empty"));
        }
        Ok(Self {
            directory,
            trust_file,
        })
    }
}
fn default_directory() -> Result<PathBuf, CliError> {
    #[cfg(windows)]
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    #[cfg(not(windows))]
    let base = std::env::var_os("XDG_DATA_HOME")
        .filter(|path| Path::new(path).is_absolute())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|path| !path.is_empty())
                .map(|home| PathBuf::from(home).join(".local/share"))
        });
    base.filter(|base| base.is_absolute())
        .map(|base| base.join("reify/profiles"))
        .ok_or_else(|| failure("cannot locate user data directory; set --profile-dir"))
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StateFile {
    version: u32,
    profiles: Vec<Record>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    domain: String,
    revision: u64,
    payload_digest: String,
    envelope: Box<RawValue>,
}
impl Default for StateFile {
    fn default() -> Self {
        Self {
            version: 1,
            profiles: Vec::new(),
        }
    }
}

fn read_regular(path: &Path, limit: usize) -> Result<Vec<u8>, CliError> {
    // Preflight avoids opening ordinary FIFOs/devices. The directory and policy
    // are trusted local state, not a sandbox against a hostile filesystem owner.
    if !fs::metadata(path)?.is_file() {
        return Err(failure("profile storage requires regular files"));
    }
    let file = File::open(path)?;
    if !file.metadata()?.is_file() {
        return Err(failure("profile storage requires regular files"));
    }
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(failure("profile file exceeds its size limit"));
    }
    Ok(bytes)
}
fn read_state(paths: &ProfilePaths) -> Result<StateFile, CliError> {
    let bytes = match read_regular(&paths.directory.join(STATE_FILE), MAX_STATE_BYTES) {
        Err(CliError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(StateFile::default());
        }
        result => result?,
    };
    let state: StateFile =
        serde_json::from_slice(&bytes).map_err(|_| failure("invalid installed profile state"))?;
    let mut domains = HashSet::new();
    if state.version != 1 || state.profiles.len() > MAX_PROFILES {
        return Err(failure("unsupported or oversized installed profile state"));
    }
    for record in &state.profiles {
        if normalize_domain(&record.domain)? != record.domain
            || !domains.insert(&record.domain)
            || record.revision == 0
            || record.payload_digest.len() != 64
            || !record
                .payload_digest
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
            || record.envelope.get().len() > MAX_ENVELOPE_BYTES
        {
            return Err(failure("invalid installed profile receipt"));
        }
    }
    Ok(state)
}
fn read_trust(paths: &ProfilePaths) -> Result<TrustStore, CliError> {
    let bytes = read_regular(&paths.trust_file, MAX_TRUST_BYTES).map_err(|error| match error {
        CliError::Io(error) if error.kind() == std::io::ErrorKind::NotFound =>
            failure("no profile trust store; configure scoped public keys in <profile-dir>/trust.json or --profile-trust (see COMMUNITY_PROFILES.md)"),
        error => error,
    })?;
    Ok(TrustStore::from_json(&bytes)?)
}

/// Offline catalog and diagnostics for expired/revoked/invalid installed entries.
pub struct LoadedProfiles {
    /// Only currently verified entries can reach server construction.
    pub catalog: ProfileCatalog,
    /// Canonical domain and safe diagnostic for each disabled entry.
    pub disabled: Vec<(String, String)>,
}
/// Read one atomic snapshot without creating paths or contacting a registry.
/// Revoked or expired entries retain their rollback receipts but cannot execute.
pub fn load(paths: &ProfilePaths, now: DateTime<Utc>) -> Result<LoadedProfiles, CliError> {
    let state = read_state(paths)?;
    let mut profiles = Vec::new();
    let mut disabled = Vec::new();
    if !state.profiles.is_empty() {
        let trust = read_trust(paths)?;
        for record in state.profiles {
            match trust.verify(record.envelope.get().as_bytes(), &record.domain, now) {
                Ok(profile)
                    if profile.revision() == record.revision
                        && profile.payload_digest() == record.payload_digest =>
                {
                    profiles.push(profile)
                }
                Ok(_) => disabled.push((
                    record.domain,
                    "installed receipt does not match authenticated payload".into(),
                )),
                Err(error) => disabled.push((record.domain, error.to_string())),
            }
        }
    }
    Ok(LoadedProfiles {
        catalog: ProfileCatalog::new(profiles)?,
        disabled,
    })
}

/// Machine-readable result of a successful, verified installation.
#[derive(Debug, Serialize)]
pub struct InstallOutcome {
    /// Exact canonical installed domain.
    pub domain: String,
    /// Authenticated monotonic revision.
    pub revision: u64,
    /// Key authorized by local policy.
    pub key_id: String,
    /// Exact payload identity.
    pub payload_digest: String,
    /// Number of typed HTTP tools in the complete profile.
    pub tools: usize,
    /// False when the same signed envelope is already present.
    pub changed: bool,
}

/// Verify and atomically install a complete signed envelope. A stable file lock
/// serializes writers and rollback checks. No live row is evicted for admission.
/// The local state/receipts must be retained to preserve downgrade protection.
pub fn install(
    paths: &ProfilePaths,
    domain: &str,
    envelope: &[u8],
    now: DateTime<Utc>,
) -> Result<InstallOutcome, CliError> {
    let profile = read_trust(paths)?.verify(envelope, domain, now)?;
    let raw: Box<RawValue> =
        serde_json::from_slice(envelope).map_err(|_| failure("invalid signed envelope"))?;
    let envelope_value: serde_json::Value =
        serde_json::from_slice(envelope).map_err(|_| failure("invalid signed envelope"))?;
    let mut directory = fs::DirBuilder::new();
    directory.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        directory.mode(0o700);
    }
    directory.create(&paths.directory)?;
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    private_file(&mut options);
    let lock = options.open(paths.directory.join(".install.lock"))?;
    lock.try_lock().map_err(|error| match error {
        fs::TryLockError::WouldBlock => CliError::Core(ReifyError::CapacityExceeded(
            "another profile installation is active; retry after it completes",
        )),
        fs::TryLockError::Error(error) => error.into(),
    })?;
    let lock = InstallationLock(lock);
    let mut state = read_state(paths)?;
    let mut changed = true;
    if let Some(record) = state
        .profiles
        .iter_mut()
        .find(|record| record.domain == profile.domain())
    {
        profile.check_upgrade(record.revision, &record.payload_digest)?;
        // Envelope formatting is unsigned; payload bytes and signature remain
        // exact. A registry changing outer whitespace must not churn the file.
        changed = !serde_json::from_str::<serde_json::Value>(record.envelope.get())
            .is_ok_and(|stored| stored == envelope_value);
        record.revision = profile.revision();
        record.payload_digest = profile.payload_digest().into();
        record.envelope = raw;
    } else {
        if state.profiles.len() >= MAX_PROFILES {
            return Err(ReifyError::CapacityExceeded("installed community profiles").into());
        }
        state.profiles.push(Record {
            domain: profile.domain().into(),
            revision: profile.revision(),
            payload_digest: profile.payload_digest().into(),
            envelope: raw,
        });
    }
    if changed {
        state
            .profiles
            .sort_by(|left, right| left.domain.cmp(&right.domain));
        let bytes = serde_json::to_vec(&state)?;
        if bytes.len() > MAX_STATE_BYTES {
            return Err(failure("installed profile snapshot exceeds its size limit"));
        }
        AtomicFile::create(&paths.directory)?.publish(&paths.directory, &bytes)?;
    }
    // Lock ownership ends only after publication and directory synchronization.
    drop(lock);
    Ok(InstallOutcome {
        domain: profile.domain().into(),
        revision: profile.revision(),
        key_id: profile.key_id().into(),
        payload_digest: profile.payload_digest().into(),
        tools: profile.tools().len(),
        changed,
    })
}
fn private_file(options: &mut OpenOptions) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    #[cfg(not(unix))]
    let _ = options;
}
struct InstallationLock(File);

impl Drop for InstallationLock {
    fn drop(&mut self) {
        // A duplicated or inherited descriptor can retain the open file description.
        // Release ownership at the operation boundary, before closing our file.
        let _ = self.0.unlock();
    }
}

struct AtomicFile {
    path: PathBuf,
    file: Option<File>,
}
impl AtomicFile {
    fn create(directory: &Path) -> Result<Self, CliError> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        for _ in 0..32 {
            let path = directory.join(format!(
                ".installed.{}.{}.tmp",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let mut options = OpenOptions::new();
            options.write(true).create_new(true);
            private_file(&mut options);
            match options.open(&path) {
                Ok(file) => {
                    return Ok(Self {
                        path,
                        file: Some(file),
                    });
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error.into()),
            }
        }
        Err(failure("cannot reserve an atomic profile snapshot"))
    }
    fn publish(mut self, directory: &Path, bytes: &[u8]) -> Result<(), CliError> {
        let mut file = self
            .file
            .take()
            .ok_or_else(|| failure("profile snapshot is already closed"))?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&self.path, directory.join(STATE_FILE))?;
        #[cfg(unix)]
        File::open(directory)?.sync_all()?;
        Ok(())
    }
}
impl Drop for AtomicFile {
    fn drop(&mut self) {
        drop(self.file.take());
        let _ = fs::remove_file(&self.path);
    }
}

/// Fetch exactly one envelope. Redirects, ambient proxies and credentials are
/// disabled; the deadline covers headers and the entire bounded body.
pub async fn download(
    registry: &Url,
    domain: &str,
    timeout: Duration,
) -> Result<Vec<u8>, CliError> {
    validate_transport_url(registry)?;
    if registry.query().is_some()
        || !registry.path().ends_with('/')
        || registry.as_str().len() > 4096
    {
        return Err(failure("registry must be a directory URL without a query"));
    }
    let domain = normalize_domain(domain)?;
    let endpoint = registry
        .join(&format!("{domain}.json"))
        .map_err(|_| failure("invalid registry URL"))?;
    let client = reify_transport::Client::builder()
        .connect_timeout(timeout.min(Duration::from_secs(10)))
        .timeout(timeout.min(Duration::from_secs(30)))
        .user_agent(concat!("reify/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|_| failure("cannot initialize profile registry client"))?;
    let request = client
        .get(endpoint)
        .header("Accept", "application/json")
        .build()
        .map_err(|_| failure("cannot construct profile registry request"))?;
    let deadline = tokio::time::Instant::now() + timeout.min(Duration::from_secs(30));
    let mut response = client
        .execute(
            request,
            deadline,
            reify_transport::EarlyDataPolicy::Disabled,
        )
        .await
        .map_err(|error| match error {
            ReifyError::CapacityExceeded(_) => CliError::Core(error),
            _ => failure("profile registry request failed"),
        })?;
    if response.status() != reqwest::StatusCode::OK {
        return Err(failure(format!(
            "profile registry returned HTTP {}",
            response.status().as_u16()
        )));
    }
    if response
        .content_length()
        .is_some_and(|length| length > MAX_ENVELOPE_BYTES as u64)
    {
        return Err(failure("profile registry response exceeds 256 KiB"));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| failure("profile registry body failed or timed out"))?
    {
        if chunk.len() > MAX_ENVELOPE_BYTES.saturating_sub(bytes.len()) {
            return Err(failure("profile registry response exceeds 256 KiB"));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

pub(super) async fn pull(
    options: PullArgs,
    paths: ProfilePaths,
    timeout: Duration,
    stop: tokio::sync::watch::Receiver<bool>,
) -> Result<InstallOutcome, CliError> {
    let policy = paths.clone();
    // Fail before contacting a registry when no local trust policy exists.
    tokio::task::spawn_blocking(move || read_trust(&policy))
        .await
        .map_err(|_| failure("profile policy worker failed"))??;
    let envelope = tokio::select! {
        result = download(&options.registry, &options.domain, timeout) => result?,
        _ = super::wait_for_shutdown(stop) => return Err(CliError::Interrupted),
    };
    // Once accepted, the short atomic commit phase is drained through completion
    // even if shutdown arrives; cancellation never abandons a half-written row.
    tokio::task::spawn_blocking(move || install(&paths, &options.domain, &envelope, Utc::now()))
        .await
        .map_err(|_| failure("profile installation worker failed"))?
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn installation_lock_releases_ownership_while_a_duplicate_descriptor_remains_open()
    -> Result<(), Box<dyn std::error::Error>> {
        struct Directory(PathBuf);
        impl Drop for Directory {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let path =
            std::env::temp_dir().join(format!("reify-installation-lock-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&path)?;
        let directory = Directory(path);
        let path = directory.0.join(".install.lock");
        let original = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)?;
        original.try_lock()?;
        let duplicate = original.try_clone()?;
        let competing = OpenOptions::new().read(true).write(true).open(&path)?;
        assert!(matches!(
            competing.try_lock(),
            Err(fs::TryLockError::WouldBlock)
        ));
        drop(original);
        // A plain close retains ownership while the duplicate description lives.
        assert!(matches!(
            competing.try_lock(),
            Err(fs::TryLockError::WouldBlock)
        ));
        let lock = InstallationLock(duplicate);
        // This has the same lock ownership as a descriptor inherited at fork.
        let inherited = lock.0.try_clone()?;
        drop(lock);
        assert!(
            competing.try_lock().is_ok(),
            "installation ownership must end while a duplicate remains open"
        );
        competing.unlock()?;
        drop(inherited);
        Ok(())
    }
}
