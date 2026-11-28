//! Bounded, credential-free local execution plans. Disk data is always untrusted.
use crate::{
    cache::CacheKey,
    domain::{CompiledTool, Target, normalize_goal},
};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    num::NonZeroUsize,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use url::Url;

const VERSION: u32 = 1;
const MAX_BYTES: u64 = 1024 * 1024;
const MAX_TTL: Duration = Duration::from_secs(24 * 60 * 60);

/// Disk cache configuration. Clones share a directory, protected by a file lock.
#[derive(Clone)]
pub struct LocalProfileCache {
    directory: PathBuf,
    ttl: Duration,
    max_entries: usize,
}

/// A validated public plan with its original remaining lifetime.
pub struct LocalProfile {
    /// Observed, public tool definitions and request templates.
    pub tools: Vec<CompiledTool>,
    /// Remaining original disk lifetime, capped by the configured policy.
    pub ttl: Duration,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    version: u32,
    key: String,
    mount_key: String,
    written_at_ms: u64,
    expires_at_ms: u64,
    tools: Vec<CompiledTool>,
}

impl LocalProfileCache {
    /// Use an explicit dedicated directory, with a five-minute TTL and 128 entries.
    pub fn new(directory: impl Into<PathBuf>) -> Self {
        Self {
            directory: directory.into(),
            ttl: Duration::from_secs(300),
            max_entries: 128,
        }
    }
    /// Resolve the dedicated directory without creating or reading it.
    pub fn user_cache() -> Option<Self> {
        let root = std::env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")))
            .filter(|path| path.is_absolute())?;
        Some(Self::new(root.join("reify/local-profiles")))
    }
    /// Set bounded lifetime and entry count. Policies cannot exceed one day/1024 entries.
    pub fn with_limits(mut self, ttl: Duration, max_entries: NonZeroUsize) -> Self {
        self.ttl = ttl.min(MAX_TTL);
        self.max_entries = max_entries.get().min(1024);
        self
    }
    /// Path for the canonical origin/path/goal digest. Queries are never persisted.
    pub fn entry_path(&self, target: &Target) -> PathBuf {
        self.directory
            .join(format!("v{VERSION}-{}.json", digest(target)))
    }
    fn lock(&self, create: bool) -> Option<File> {
        let mut directory = PathBuf::new();
        for component in self.directory.components() {
            directory.push(component);
            match fs::symlink_metadata(&directory) {
                Ok(metadata) if metadata.is_dir() => {}
                Err(error) if create && error.kind() == std::io::ErrorKind::NotFound => {
                    let mut builder = fs::DirBuilder::new();
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::DirBuilderExt;
                        builder.mode(0o700);
                    }
                    builder.create(&directory).ok()?;
                }
                _ => return None,
            }
        }
        if !private_permissions(&fs::symlink_metadata(&self.directory).ok()?) {
            return None;
        }
        let lock_path = self.directory.join(".lock");
        let mut options = OpenOptions::new();
        options.read(true).write(true);
        match fs::symlink_metadata(&lock_path) {
            Ok(metadata) if metadata.is_file() && private_permissions(&metadata) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                options.create_new(true);
            }
            _ => return None,
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(lock_path).ok()?;
        let metadata = file.metadata().ok()?;
        if !metadata.is_file() || !private_permissions(&metadata) {
            return None;
        }
        file.lock().ok()?;
        Some(file)
    }
    /// Load a bounded, compatible, fresh entry. Invalid entries are removed.
    pub fn load(&self, target: &Target) -> Option<LocalProfile> {
        if !safe_target(target) {
            return None;
        }
        let _lock = self.lock(false)?;
        let path = self.entry_path(target);
        let entry = self.read_entry(&path).filter(|entry| {
            entry.key == digest(target)
                && entry.mount_key == CacheKey::from_target(target).to_hex()
                && cacheable_tools(target, &entry.tools)
        });
        let Some(entry) = entry else {
            let _ = fs::remove_file(path);
            return None;
        };
        Some(LocalProfile {
            tools: entry.tools,
            ttl: Duration::from_millis(entry.expires_at_ms.saturating_sub(now_ms()?)).min(self.ttl),
        })
    }
    fn read_entry(&self, path: &Path) -> Option<Entry> {
        let metadata = fs::symlink_metadata(path).ok()?;
        if !metadata.is_file() || !private_permissions(&metadata) || metadata.len() > MAX_BYTES {
            return None;
        }
        let file = File::open(path).ok()?;
        let metadata = file.metadata().ok()?;
        if !metadata.is_file() || !private_permissions(&metadata) || metadata.len() > MAX_BYTES {
            return None;
        }
        let mut bytes = Vec::new();
        file.take(MAX_BYTES + 1).read_to_end(&mut bytes).ok()?;
        if bytes.len() as u64 > MAX_BYTES {
            return None;
        }
        let mut entry: Entry = serde_json::from_slice(&bytes).ok()?;
        let now = now_ms()?;
        let valid = entry.version == VERSION
            && entry.written_at_ms <= now
            && entry.expires_at_ms > now
            && entry.expires_at_ms.saturating_sub(entry.written_at_ms)
                <= MAX_TTL.as_millis() as u64
            && !entry.tools.is_empty()
            && entry.tools.len() <= 64;
        entry.expires_at_ms = entry.expires_at_ms.min(
            entry
                .written_at_ms
                .saturating_add(self.ttl.as_millis() as u64),
        );
        (valid && entry.expires_at_ms > now).then_some(entry)
    }
    /// Remove every path sharing a process-cache identity, including expired/corrupt rows.
    pub fn invalidate(&self, key: CacheKey) {
        let Some(_lock) = self.lock(false) else {
            return;
        };
        self.invalidate_locked(key);
    }
    fn files(&self) -> Vec<PathBuf> {
        fs::read_dir(&self.directory)
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| {
                if path.extension().is_some_and(|extension| extension == "tmp") {
                    let _ = fs::remove_file(path);
                    return false;
                }
                path.extension()
                    .is_some_and(|extension| extension == "json")
            })
            .collect()
    }
    fn invalidate_locked(&self, key: CacheKey) {
        for path in self.files() {
            if self
                .read_entry(&path)
                .is_none_or(|entry| entry.mount_key == key.to_hex())
            {
                let _ = fs::remove_file(path);
            }
        }
    }
    /// Replace the public plan after a generation has won publication. Callers
    /// must reject captured secret values before passing tool definitions here.
    pub fn replace(&self, key: CacheKey, target: &Target, tools: &[CompiledTool], ttl: Duration) {
        let Some(_lock) = self.lock(true) else {
            return;
        };
        self.invalidate_locked(key);
        if !safe_target(target) || !cacheable_tools(target, tools) {
            return;
        }
        let ttl = ttl.min(self.ttl).min(MAX_TTL);
        let Some(now) = now_ms().filter(|_| !ttl.is_zero()) else {
            return;
        };
        let entry = Entry {
            version: VERSION,
            key: digest(target),
            mount_key: key.to_hex(),
            written_at_ms: now,
            expires_at_ms: now.saturating_add(ttl.as_millis() as u64),
            tools: tools.to_vec(),
        };
        let Ok(bytes) = serde_json::to_vec(&entry) else {
            return;
        };
        if bytes.len() as u64 > MAX_BYTES {
            return;
        }
        let mut files: Vec<_> = self
            .files()
            .into_iter()
            .filter_map(|path| match self.read_entry(&path) {
                Some(entry) => Some((entry.written_at_ms, path)),
                None => {
                    let _ = fs::remove_file(path);
                    None
                }
            })
            .collect();
        files.sort();
        let remove = files
            .len()
            .saturating_add(1)
            .saturating_sub(self.max_entries);
        for (_, path) in files.into_iter().take(remove) {
            let _ = fs::remove_file(path);
        }
        let temporary = self.directory.join(format!("{}.tmp", uuid::Uuid::new_v4()));
        let write = || -> std::io::Result<()> {
            let mut options = OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut file = options.open(&temporary)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            fs::rename(&temporary, self.entry_path(target))
        };
        if write().is_err() {
            let _ = fs::remove_file(temporary);
        }
    }
}
fn private_permissions(metadata: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o077 == 0
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        true
    }
}
fn now_ms() -> Option<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_millis()
        .try_into()
        .ok()
}
fn digest(target: &Target) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"reify:local-profile:v1\0");
    for part in [
        target.url.origin().ascii_serialization(),
        target.url.path().to_owned(),
        normalize_goal(target.goal.as_deref().unwrap_or("")),
    ] {
        hasher.update(&(part.len() as u64).to_le_bytes());
        hasher.update(part.as_bytes());
    }
    hasher.finalize().to_hex().to_string()
}
fn safe_target(target: &Target) -> bool {
    matches!(target.url.scheme(), "http" | "https")
        && target.url.host_str().is_some()
        && target.url.username().is_empty()
        && target.url.password().is_none()
        && target.url.query().is_none()
}
/// Only observed, independently executable public HTTP plans may survive restart.
pub fn cacheable_tools(target: &Target, tools: &[CompiledTool]) -> bool {
    let mut names = std::collections::HashSet::new();
    !tools.is_empty()
        && tools.len() <= 64
        && tools.iter().all(|tool| {
            let Some(metadata) = &tool.definition.metadata else {
                return false;
            };
            let execution = &tool.execution;
            let Ok(url) = Url::parse(&execution.upstream_url_template) else {
                return false;
            };
            let host_matches =
                target
                    .url
                    .host_str()
                    .zip(url.host_str())
                    .is_some_and(|(target, host)| {
                        host == target
                            || host
                                .strip_suffix(target)
                                .is_some_and(|prefix| prefix.ends_with('.'))
                    });
            metadata.tags.iter().any(|tag| tag == "observed")
                && names.insert(&tool.definition.name)
                && !metadata
                    .tags
                    .iter()
                    .any(|tag| tag.starts_with("speculative"))
                && tool.execution_mode == crate::domain::ToolKind::WireRpc
                && execution.pipeline.is_none()
                && execution.websocket.is_none()
                && execution.required_auth_keys.is_empty()
                && !(target.url.scheme() == "https" && url.scheme() == "http")
                && safe_target(&Target { url, goal: None })
                && host_matches
                && tool.definition.name != "reify"
                && tool.definition.validate().is_ok()
                && ["GET", "HEAD", "OPTIONS", "POST", "PUT", "PATCH", "DELETE"]
                    .contains(&execution.http_method.as_str())
                && tool.is_mutation == execution.is_mutation(tool.execution_mode)
                && valid_bindings(tool)
        })
}

fn valid_bindings(tool: &CompiledTool) -> bool {
    let Some(properties) = tool.definition.input_schema["properties"].as_object() else {
        return false;
    };
    let mut template = tool.execution.upstream_url_template.as_str();
    while let Some((before, rest)) = template.split_once('{') {
        let Some((name, after)) = rest.split_once('}') else {
            return false;
        };
        if before.contains('}') || !properties.contains_key(name) {
            return false;
        }
        template = after;
    }
    !template.contains('}')
        && tool
            .execution
            .query_param_mappings
            .keys()
            .all(|key| properties.contains_key(key))
        && tool
            .execution
            .path_parameter_defaults
            .keys()
            .all(|key| properties.contains_key(key))
}
