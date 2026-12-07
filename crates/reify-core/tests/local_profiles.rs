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
        // macOS temporary directories may include the system /var symlink.
        Self(fs::canonicalize(path).unwrap())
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
fn symlinked_parent_allows_cache_operations_but_symlinked_cache_is_rejected() {
    use std::os::unix::fs::symlink;
    let directory = Directory::new();
    let parent = directory.0.join("parent");
    fs::create_dir(&parent).unwrap();
    let linked_parent = directory.0.join("linked-parent");
    symlink(&parent, &linked_parent).unwrap();
    let cache_directory = linked_parent.join("missing/cache");
    let cache = LocalProfileCache::new(&cache_directory);
    let (target, tools) = target_and_tools();
    let key = CacheKey::from_target(&target);
    assert!(cache.load(&target).is_none());
    assert!(!cache_directory.exists());
    cache.replace(key, &target, &tools, Duration::from_secs(60));
    assert_eq!(cache.load(&target).unwrap().tools, tools);

    let linked_cache = directory.0.join("linked-cache");
    symlink(&cache_directory, &linked_cache).unwrap();
    let linked_cache = LocalProfileCache::new(linked_cache);
    assert!(linked_cache.load(&target).is_none());
    linked_cache.replace(key, &target, &[], Duration::from_secs(60));
    linked_cache.invalidate(key);
    assert_eq!(cache.load(&target).unwrap().tools, tools);

    cache.invalidate(key);
    assert!(cache.load(&target).is_none());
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

#[test]
fn public_openapi_and_observed_document_readers_survive_restart() {
    use reify_core::{domain::ToolKind, profiles::local::cacheable_tools};
    for mode in [ToolKind::WireRpc, ToolKind::DocumentReader] {
        let directory = Directory::new();
        let cache = LocalProfileCache::new(directory.0.join("cache"));
        let (target, mut tools) = target_and_tools();
        tools[0].execution_mode = mode;
        let metadata = tools[0].definition.metadata.as_mut().unwrap();
        if mode == ToolKind::WireRpc {
            metadata.tags = vec!["openapi".into(), "get".into()];
        } else {
            tools[0]
                .execution
                .upstream_url_template
                .push_str("?format=json&sort=relevance");
        }
        assert!(cacheable_tools(&target, &tools), "{mode:?}");
        cache.replace(
            CacheKey::from_target(&target),
            &target,
            &tools,
            Duration::from_secs(60),
        );
        assert_eq!(cache.load(&target).unwrap().tools, tools);
    }
}

#[test]
fn document_profile_admission_does_not_broaden_to_other_kinds_or_mutations() {
    use reify_core::{domain::ToolKind, profiles::local::cacheable_tools};
    let (target, mut tools) = target_and_tools();
    for mode in [
        ToolKind::DocumentReader,
        ToolKind::LinkExtractor,
        ToolKind::DocumentInspector,
        ToolKind::ContactExtractor,
        ToolKind::StreamSubscription,
        ToolKind::WebSocketSubscription,
        ToolKind::Workflow,
    ] {
        tools[0].execution_mode = mode;
        if mode == ToolKind::DocumentReader {
            tools[0].execution.http_method = "POST".into();
            tools[0].is_mutation = false;
        }
        assert!(!cacheable_tools(&target, &tools), "{mode:?}");
    }
    let (target, mut tools) = target_and_tools();
    tools[0].execution_mode = ToolKind::DocumentReader;
    tools[0].execution.body_template = Some(json!("{body}"));
    assert!(!cacheable_tools(&target, &tools));
    let (target, mut tools) = target_and_tools();
    tools[0]
        .definition
        .metadata
        .as_mut()
        .unwrap()
        .tags
        .push("speculative_form".into());
    assert!(!cacheable_tools(&target, &tools));
}

#[test]
fn disk_profiles_reject_secret_literals_on_write_and_after_tampering() {
    let mutations: &[fn(&mut CompiledTool)] = &[
        |tool| {
            tool.definition
                .metadata
                .as_mut()
                .unwrap()
                .tags
                .push("ghp_example".into())
        },
        |tool| tool.definition.name = "ghp_example".into(),
        |tool| tool.execution.body_template = Some(json!({"ghp_example":"public"})),
        |tool| {
            tool.definition.input_schema["properties"] = json!({"ghp_example":{"type":"string"}})
        },
        |tool| tool.execution.required_auth_keys.push("cookie".into()),
        |tool| {
            tool.execution
                .upstream_url_template
                .push_str("?session=hunter2")
        },
        |tool| {
            tool.execution
                .upstream_url_template
                .push_str("?format=ghp_example")
        },
        |tool| {
            tool.execution
                .upstream_url_template
                .push_str("/0123456789abcdef")
        },
        |tool| tool.execution.body_template = Some(json!({"password":"hunter2"})),
        |tool| {
            tool.definition.input_schema["properties"] =
                json!({"password":{"type":"string","default":"hunter2"}});
        },
        |tool| {
            tool.definition.input_schema["properties"] =
                json!({"format":{"type":"string","examples":["ghp_example"]}});
        },
        |tool| {
            tool.definition.input_schema["properties"] = json!({"format":{"type":"string"}});
            tool.execution
                .path_parameter_defaults
                .insert("format".into(), "0123456789abcdef".into());
        },
        |tool| tool.definition.description = "Captured token ghp_example".into(),
        |tool| {
            tool.definition.metadata.as_mut().unwrap().source_endpoint =
                Some("https://example.test/?token=hunter2".into())
        },
    ];
    for mutate in mutations {
        let directory = Directory::new();
        let (cache, target) = populate(&directory);
        let mut tools = cache.load(&target).unwrap().tools;
        mutate(&mut tools[0]);
        cache.replace(
            CacheKey::from_target(&target),
            &target,
            &tools,
            Duration::from_secs(60),
        );
        assert!(cache.load(&target).is_none());
        let (cache, target) = populate(&directory);
        let path = cache.entry_path(&target);
        let mut entry: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        entry["tools"] = serde_json::to_value(tools).unwrap();
        fs::write(&path, entry.to_string()).unwrap();
        assert!(cache.load(&target).is_none());
        assert!(!path.exists());
    }
}

#[test]
fn disk_profiles_preserve_dynamic_arguments_and_safe_public_defaults() {
    use reify_core::profiles::local::cacheable_tools;
    let (target, mut tools) = target_and_tools();
    tools[0].definition.input_schema["properties"] = json!({"body":{"type":"object"}, "locale":{"type":"string","default":"en-US","enum":["en-US","fr"]}});
    tools[0].execution.body_template = Some(json!("{body}"));
    tools[0]
        .execution
        .path_parameter_defaults
        .insert("locale".into(), "en-US".into());
    assert!(cacheable_tools(&target, &tools));
    tools[0].execution.upstream_url_template = "https://api.example.test/products".into();
    assert!(cacheable_tools(&target, &tools));
    tools[0].execution.upstream_url_template = "https://notexample.test/products".into();
    assert!(!cacheable_tools(&target, &tools));
}

#[test]
fn checked_operations_report_lock_contention_without_waiting_for_release() {
    let directory = Directory::new();
    let (cache, target) = populate(&directory);
    let held = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(directory.0.join("cache/.lock"))
        .unwrap();
    held.lock().unwrap();
    let (finished, completion) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        let key = CacheKey::from_target(&target);
        let (_, tools) = target_and_tools();
        let unavailable = [
            cache.load_checked(&target).err().map(|error| error.kind()),
            cache
                .invalidate_checked(key)
                .err()
                .map(|error| error.kind()),
            cache
                .replace_checked(key, &target, &tools, Duration::from_secs(60))
                .err()
                .map(|error| error.kind()),
        ];
        finished.send(unavailable).unwrap();
    });
    let result = completion.recv_timeout(Duration::from_secs(2));
    held.unlock().unwrap();
    worker.join().unwrap();
    assert_eq!(result.unwrap(), [Some(std::io::ErrorKind::WouldBlock); 3]);
}

#[test]
fn checked_invalid_entry_cleanup_failure_is_never_a_confirmed_miss_or_erase() {
    let directory = Directory::new();
    let (cache, target) = populate(&directory);
    let path = cache.entry_path(&target);
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    fs::write(path.join("keep"), b"cannot erase a directory as a file").unwrap();
    let key = CacheKey::from_target(&target);
    let (_, tools) = target_and_tools();
    assert!(cache.load_checked(&target).is_err());
    assert!(cache.invalidate_checked(key).is_err());
    assert!(
        cache
            .replace_checked(key, &target, &tools, Duration::from_secs(60))
            .is_err()
    );
    assert!(path.join("keep").exists());
}

#[cfg(unix)]
#[test]
fn checked_scan_open_errors_are_unavailable_and_do_not_publish_a_replacement() {
    use std::os::unix::fs::PermissionsExt;
    let directory = Directory::new();
    let (cache, target) = populate(&directory);
    let cache_directory = directory.0.join("cache");
    let original = fs::read(cache.entry_path(&target)).unwrap();
    fs::set_permissions(&cache_directory, fs::Permissions::from_mode(0o300)).unwrap();
    let key = CacheKey::from_target(&target);
    let (_, tools) = target_and_tools();
    let invalidated = cache.invalidate_checked(key);
    let replaced = cache.replace_checked(key, &target, &tools, Duration::from_secs(60));
    fs::set_permissions(&cache_directory, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(invalidated.is_err());
    assert!(replaced.is_err());
    assert_eq!(fs::read(cache.entry_path(&target)).unwrap(), original);
}

#[test]
fn checked_missing_directory_is_a_confirmed_miss_and_invalidation() {
    let directory = Directory::new();
    let cache = LocalProfileCache::new(directory.0.join("missing"));
    let (target, _) = target_and_tools();
    assert!(cache.load_checked(&target).unwrap().is_none());
    cache
        .invalidate_checked(CacheKey::from_target(&target))
        .unwrap();
    assert!(!directory.0.join("missing").exists());
}
