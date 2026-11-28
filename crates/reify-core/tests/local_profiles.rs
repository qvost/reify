use reify_core::{
    cache::CacheKey,
    domain::{CompiledTool, Target},
    profiles::local::LocalProfileCache,
};
use serde_json::json;
use std::{fs, path::PathBuf, time::Duration};

struct Directory(PathBuf);
impl Directory {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "reify-local-profile-audit-{}",
            uuid::Uuid::new_v4()
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Directory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn target_and_tools() -> (Target, Vec<CompiledTool>) {
    let target = Target::new("https://example.test/products", None).unwrap();
    let tool = serde_json::from_value(json!({
        "is_mutation":false,
        "definition":{
            "name":"products", "description":"List products.",
            "inputSchema":{"type":"object","properties":{},"additionalProperties":false},
            "metadata":{"tags":["observed","get"],"sourceEndpoint":"https://example.test/products"}
        },
        "execution":{
            "upstream_url_template":"https://example.test/products", "http_method":"GET",
            "query_param_mappings":{}, "body_template":null, "required_auth_keys":[]
        }
    }))
    .unwrap();
    (target, vec![tool])
}

fn populate(directory: &Directory) -> (LocalProfileCache, Target) {
    let cache = LocalProfileCache::new(directory.0.join("cache"));
    let (target, tools) = target_and_tools();
    cache.replace(
        CacheKey::from_target(&target),
        &target,
        &tools,
        Duration::from_secs(60),
    );
    assert!(cache.load(&target).is_some());
    (cache, target)
}

#[cfg(unix)]
#[test]
fn symlinked_cache_directory_cannot_change_or_remove_unrelated_files() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let directory = Directory::new();
    let unrelated = directory.0.join("unrelated");
    fs::create_dir(&unrelated).unwrap();
    fs::set_permissions(&unrelated, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(unrelated.join("keep.json"), b"unrelated JSON").unwrap();
    fs::write(unrelated.join("keep.tmp"), b"unrelated temporary file").unwrap();
    symlink(&unrelated, directory.0.join("cache")).unwrap();
    let cache = LocalProfileCache::new(directory.0.join("cache"));
    let (target, tools) = target_and_tools();
    cache.replace(
        CacheKey::from_target(&target),
        &target,
        &tools,
        Duration::from_secs(60),
    );
    assert!(
        unrelated.join("keep.json").exists(),
        "cache removed an unrelated JSON file through a directory symlink"
    );
    assert!(
        unrelated.join("keep.tmp").exists(),
        "cache removed an unrelated temporary file through a directory symlink"
    );
    assert_eq!(
        fs::metadata(&unrelated).unwrap().permissions().mode() & 0o777,
        0o755
    );
    assert!(!unrelated.join(".lock").exists());
    assert!(cache.load(&target).is_none());
    cache.invalidate(CacheKey::from_target(&target));
    assert!(unrelated.join("keep.json").exists());
}

#[cfg(unix)]
#[test]
fn symlinked_lock_is_rejected_instead_of_locking_an_unrelated_file() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let directory = Directory::new();
    let cache_directory = directory.0.join("cache");
    fs::create_dir(&cache_directory).unwrap();
    fs::set_permissions(&cache_directory, fs::Permissions::from_mode(0o700)).unwrap();
    let unrelated = directory.0.join("unrelated");
    fs::write(&unrelated, b"unrelated file").unwrap();
    symlink(&unrelated, cache_directory.join(".lock")).unwrap();
    let cache = LocalProfileCache::new(cache_directory);
    let (target, tools) = target_and_tools();
    cache.replace(
        CacheKey::from_target(&target),
        &target,
        &tools,
        Duration::from_secs(60),
    );
    assert!(
        !cache.entry_path(&target).exists(),
        "cache followed a symlinked lock file"
    );
    assert_eq!(fs::read(unrelated).unwrap(), b"unrelated file");
}

#[cfg(unix)]
#[test]
fn group_writable_cache_directory_cannot_be_loaded() {
    use std::os::unix::fs::PermissionsExt;
    let directory = Directory::new();
    let (cache, target) = populate(&directory);
    fs::set_permissions(directory.0.join("cache"), fs::Permissions::from_mode(0o770)).unwrap();
    assert!(
        cache.load(&target).is_none(),
        "cache trusted plans inside a group-writable directory"
    );
}

#[cfg(unix)]
#[test]
fn group_writable_cache_entry_cannot_be_loaded() {
    use std::os::unix::fs::PermissionsExt;
    let directory = Directory::new();
    let (cache, target) = populate(&directory);
    fs::set_permissions(cache.entry_path(&target), fs::Permissions::from_mode(0o660)).unwrap();
    assert!(
        cache.load(&target).is_none(),
        "cache trusted a group-writable plan file"
    );
}

#[test]
fn unsupported_disk_versions_are_removed_without_loading_tools() {
    let directory = Directory::new();
    let (cache, target) = populate(&directory);
    let path = cache.entry_path(&target);
    let mut entry: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    entry["version"] = json!(999);
    fs::write(&path, entry.to_string()).unwrap();
    assert!(cache.load(&target).is_none());
    assert!(!path.exists());
}

#[cfg(unix)]
#[test]
fn ordinary_cache_writes_use_private_permissions_and_atomic_names() {
    use std::os::unix::fs::PermissionsExt;
    let directory = Directory::new();
    let (cache, target) = populate(&directory);
    assert_eq!(
        fs::metadata(directory.0.join("cache"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    for path in [directory.0.join("cache/.lock"), cache.entry_path(&target)] {
        assert_eq!(
            fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    assert!(
        fs::read_dir(directory.0.join("cache"))
            .unwrap()
            .all(|entry| entry
                .unwrap()
                .path()
                .extension()
                .is_none_or(|extension| extension != "tmp"))
    );
}

#[test]
fn persisted_https_plans_reject_case_insensitive_http_downgrades() {
    use reify_core::profiles::local::cacheable_tools;
    let (target, mut tools) = target_and_tools();
    for url in [
        "http://example.test/products",
        "HTTP://example.test/products",
        "hTtP://example.test/products",
    ] {
        tools[0].execution.upstream_url_template = url.into();
        assert!(
            !cacheable_tools(&target, &tools),
            "HTTPS target admitted a cleartext cached execution plan: {url}"
        );
    }
}
