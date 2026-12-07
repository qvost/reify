//! Bounded, credential-free local execution plans. Disk data is always untrusted.
use crate::{
    cache::CacheKey,
    domain::{BodyEncoding, CompiledTool, Target, ToolKind, normalize_goal},
    security::{
        hidden_name_is_private, is_first_party_host, safe_example_string, safe_hidden_control,
        secret_like_value,
    },
};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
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

struct ProfileLock(File);

impl Drop for ProfileLock {
    fn drop(&mut self) {
        // A child between fork and exec can retain the open file description.
        // Release the lock at the operation boundary, before closing our file.
        let _ = self.0.unlock();
    }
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
    fn lock(&self, create: bool) -> io::Result<Option<ProfileLock>> {
        if create {
            let mut builder = fs::DirBuilder::new();
            builder.recursive(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            builder.create(&self.directory)?;
        }
        let metadata = match fs::symlink_metadata(&self.directory) {
            Ok(metadata) => metadata,
            Err(error) if !create && error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        if !metadata.is_dir() || !private_permissions(&metadata) {
            return Err(io::Error::from(io::ErrorKind::PermissionDenied));
        }
        let lock_path = self.directory.join(".lock");
        let mut options = OpenOptions::new();
        options.read(true).write(true);
        match fs::symlink_metadata(&lock_path) {
            Ok(metadata) if metadata.is_file() && private_permissions(&metadata) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                options.create_new(true);
            }
            _ => return Err(io::Error::from(io::ErrorKind::PermissionDenied)),
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(lock_path)?;
        let metadata = file.metadata()?;
        if !metadata.is_file() || !private_permissions(&metadata) {
            return Err(io::Error::from(io::ErrorKind::PermissionDenied));
        }
        file.try_lock().map_err(|error| match error {
            fs::TryLockError::WouldBlock => io::Error::from(io::ErrorKind::WouldBlock),
            fs::TryLockError::Error(error) => error,
        })?;
        Ok(Some(ProfileLock(file)))
    }
    /// Load a bounded, compatible, fresh entry. Invalid entries are removed.
    pub fn load(&self, target: &Target) -> Option<LocalProfile> {
        self.load_checked(target).ok().flatten()
    }
    /// Distinguish a confirmed hit/miss from unavailable I/O or failed cleanup.
    /// File locking is nonblocking; all filesystem/validation work is synchronous.
    pub fn load_checked(&self, target: &Target) -> io::Result<Option<LocalProfile>> {
        if !safe_target(target) {
            return Ok(None);
        }
        let Some(_lock) = self.lock(false)? else {
            return Ok(None);
        };
        let path = self.entry_path(target);
        let entry = self.read_entry(&path)?.filter(|entry| {
            entry.key == digest(target)
                && entry.mount_key == CacheKey::from_target(target).to_hex()
                && cacheable_tools(target, &entry.tools)
        });
        let Some(entry) = entry else {
            remove_file(&path)?;
            return Ok(None);
        };
        Ok(Some(LocalProfile {
            tools: entry.tools,
            ttl: Duration::from_millis(entry.expires_at_ms.saturating_sub(clock_ms()?))
                .min(self.ttl),
        }))
    }
    fn read_entry(&self, path: &Path) -> io::Result<Option<Entry>> {
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        if !metadata.is_file() || !private_permissions(&metadata) || metadata.len() > MAX_BYTES {
            return Ok(None);
        }
        let file = File::open(path)?;
        let metadata = file.metadata()?;
        if !metadata.is_file() || !private_permissions(&metadata) || metadata.len() > MAX_BYTES {
            return Ok(None);
        }
        let mut bytes = Vec::new();
        file.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_BYTES {
            return Ok(None);
        }
        let Ok(mut entry) = serde_json::from_slice::<Entry>(&bytes) else {
            return Ok(None);
        };
        let now = clock_ms()?;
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
        Ok((valid && entry.expires_at_ms > now).then_some(entry))
    }
    /// Remove every path sharing a process-cache identity, including expired/corrupt rows.
    pub fn invalidate(&self, key: CacheKey) {
        let _ = self.invalidate_checked(key);
    }
    /// Confirm invalidation, or report unavailable I/O including scan/erase failures.
    pub fn invalidate_checked(&self, key: CacheKey) -> io::Result<()> {
        let Some(_lock) = self.lock(false)? else {
            return Ok(());
        };
        self.invalidate_locked(key)
    }
    fn files(&self) -> io::Result<Vec<PathBuf>> {
        let mut files = Vec::new();
        for entry in fs::read_dir(&self.directory)? {
            let path = entry?.path();
            if path.extension().is_some_and(|extension| extension == "tmp") {
                remove_file(&path)?;
            } else if path
                .extension()
                .is_some_and(|extension| extension == "json")
            {
                files.push(path);
            }
        }
        Ok(files)
    }
    fn invalidate_locked(&self, key: CacheKey) -> io::Result<()> {
        for path in self.files()? {
            if self
                .read_entry(&path)?
                .is_none_or(|entry| entry.mount_key == key.to_hex())
            {
                remove_file(&path)?;
            }
        }
        Ok(())
    }
    /// Replace the public plan after a generation has won publication. Callers
    /// must reject captured secret values before passing tool definitions here.
    pub fn replace(&self, key: CacheKey, target: &Target, tools: &[CompiledTool], ttl: Duration) {
        let _ = self.replace_checked(key, target, tools, ttl);
    }
    /// Confirm replacement or safe exclusion. Lock/scan/erase/write failures are errors.
    pub fn replace_checked(
        &self,
        key: CacheKey,
        target: &Target,
        tools: &[CompiledTool],
        ttl: Duration,
    ) -> io::Result<()> {
        let _lock = self.lock(true)?;
        self.invalidate_locked(key)?;
        if !safe_target(target) || !cacheable_tools(target, tools) {
            return Ok(());
        }
        let ttl = ttl.min(self.ttl).min(MAX_TTL);
        if ttl.is_zero() {
            return Ok(());
        }
        let now = clock_ms()?;
        let entry = Entry {
            version: VERSION,
            key: digest(target),
            mount_key: key.to_hex(),
            written_at_ms: now,
            expires_at_ms: now.saturating_add(ttl.as_millis() as u64),
            tools: tools.to_vec(),
        };
        let bytes = serde_json::to_vec(&entry)?;
        if bytes.len() as u64 > MAX_BYTES {
            return Ok(());
        }
        let mut files = Vec::new();
        for path in self.files()? {
            match self.read_entry(&path)? {
                Some(entry) => files.push((entry.written_at_ms, path)),
                None => remove_file(&path)?,
            }
        }
        files.sort();
        let remove = files
            .len()
            .saturating_add(1)
            .saturating_sub(self.max_entries);
        for (_, path) in files.into_iter().take(remove) {
            remove_file(&path)?;
        }
        let temporary = self.directory.join(format!("{}.tmp", uuid::Uuid::new_v4()));
        let write = || -> io::Result<()> {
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
        if let Err(error) = write() {
            remove_file(&temporary)?;
            return Err(error);
        }
        Ok(())
    }
}
fn remove_file(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}
fn clock_ms() -> io::Result<u64> {
    now_ms().ok_or_else(|| io::Error::other("local profile clock unavailable"))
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
            let host_matches = target
                .url
                .host_str()
                .zip(url.host_str())
                .is_some_and(|(target, host)| is_first_party_host(target, host));
            let public_kind = match tool.execution_mode {
                ToolKind::WireRpc => true,
                ToolKind::DocumentReader => {
                    execution.http_method == "GET"
                        && execution.body_template.is_none()
                        && execution.body_encoding == BodyEncoding::Json
                }
                _ => false,
            };
            metadata
                .tags
                .iter()
                .any(|tag| matches!(tag.as_str(), "observed" | "openapi"))
                && names.insert(&tool.definition.name)
                && !metadata
                    .tags
                    .iter()
                    .any(|tag| tag.starts_with("speculative"))
                && public_kind
                && execution.pipeline.is_none()
                && execution.websocket.is_none()
                && execution.required_auth_keys.is_empty()
                && !(target.url.scheme() == "https" && url.scheme() == "http")
                && public_url(&url)
                && host_matches
                && tool.definition.name != "reify"
                && tool.definition.validate().is_ok()
                && ["GET", "HEAD", "OPTIONS", "POST", "PUT", "PATCH", "DELETE"]
                    .contains(&execution.http_method.as_str())
                && tool.is_mutation == execution.is_mutation(tool.execution_mode)
                && valid_bindings(tool)
                && public_literals(tool)
                && metadata
                    .source_endpoint
                    .as_deref()
                    .is_none_or(|endpoint| Url::parse(endpoint).is_ok_and(|url| public_url(&url)))
                && serde_json::to_value(tool).is_ok_and(|value| public_text(&value, 0))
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

// Disk plans may contain declared argument placeholders, never captured values
// that resemble credentials. This also screens static hidden GET defaults.
fn public_url(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https")
        && url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
        && url.path_segments().into_iter().flatten().all(|segment| {
            let segment = percent_encoding::percent_decode_str(segment).decode_utf8_lossy();
            !secret_like_value(&segment)
        })
        && url
            .query_pairs()
            .all(|(name, value)| safe_hidden_control(&name, &value))
}

fn text_contains_secret(text: &str) -> bool {
    text.split_whitespace().any(|word| {
        secret_like_value(word.trim_matches(|character: char| {
            !character.is_ascii_alphanumeric() && !matches!(character, '_' | '-')
        }))
    })
}

fn public_literals(tool: &CompiledTool) -> bool {
    let Some(properties) = tool.definition.input_schema["properties"].as_object() else {
        return false;
    };
    let safe_value =
        |value: &serde_json::Value, private| public_value(value, properties, private, 0);
    tool.execution
        .path_parameter_defaults
        .iter()
        .all(|(name, value)| !hidden_name_is_private(name) && safe_example_string(value))
        && tool
            .execution
            .body_template
            .as_ref()
            .is_none_or(|body| safe_value(body, false))
        && public_schema(&tool.definition.input_schema, properties, false, 0)
        && tool
            .definition
            .output_schema
            .as_ref()
            .is_none_or(|schema| public_schema(schema, properties, false, 0))
}

fn public_value(
    value: &serde_json::Value,
    properties: &serde_json::Map<String, serde_json::Value>,
    private: bool,
    depth: usize,
) -> bool {
    if depth > 32 {
        return false;
    }
    match value {
        serde_json::Value::String(value) => {
            value
                .strip_prefix('{')
                .and_then(|value| value.strip_suffix('}'))
                .is_some_and(|name| properties.contains_key(name))
                || (!private && safe_example_string(value))
        }
        serde_json::Value::Array(values) => values
            .iter()
            .all(|value| public_value(value, properties, private, depth + 1)),
        serde_json::Value::Object(values) => values.iter().all(|(name, value)| {
            public_value(
                value,
                properties,
                private || hidden_name_is_private(name),
                depth + 1,
            )
        }),
        _ => !private,
    }
}

fn public_schema(
    value: &serde_json::Value,
    properties: &serde_json::Map<String, serde_json::Value>,
    private: bool,
    depth: usize,
) -> bool {
    if depth > 32 {
        return false;
    }
    match value {
        serde_json::Value::Object(object) => object.iter().all(|(name, value)| {
            if matches!(
                name.as_str(),
                "default" | "const" | "enum" | "examples" | "example"
            ) {
                public_value(value, properties, private, depth + 1)
            } else if name == "properties" {
                value.as_object().is_none_or(|fields| {
                    fields.iter().all(|(name, schema)| {
                        public_schema(
                            schema,
                            properties,
                            private || hidden_name_is_private(name),
                            depth + 1,
                        )
                    })
                })
            } else {
                public_schema(value, properties, private, depth + 1)
            }
        }),
        serde_json::Value::Array(values) => values
            .iter()
            .all(|value| public_schema(value, properties, private, depth + 1)),
        _ => true,
    }
}

// Inspect every persisted string and object key, including optional metadata.
// Context-specific literal guards above additionally reject private field values.
fn public_text(value: &serde_json::Value, depth: usize) -> bool {
    if depth > 32 {
        return false;
    }
    match value {
        serde_json::Value::Object(values) => values
            .iter()
            .all(|(name, value)| !text_contains_secret(name) && public_text(value, depth + 1)),
        serde_json::Value::Array(values) => {
            values.iter().all(|value| public_text(value, depth + 1))
        }
        serde_json::Value::String(value) => !text_contains_secret(value),
        _ => true,
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn operation_releases_lock_while_a_duplicate_descriptor_remains_open() {
        struct Directory(PathBuf);
        impl Drop for Directory {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let directory = Directory(
            std::env::temp_dir().join(format!("reify-local-profile-lock-{}", uuid::Uuid::new_v4())),
        );
        let cache = LocalProfileCache::new(&directory.0);
        let lock = cache.lock(true).unwrap().unwrap();
        // This has the same lock ownership as a descriptor inherited at fork.
        let inherited = lock.0.try_clone().unwrap();
        drop(lock);
        assert!(cache.lock(false).unwrap().is_some());
        drop(inherited);
    }
}
