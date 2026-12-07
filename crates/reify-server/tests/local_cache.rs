use reify_core::{
    ReifyError,
    cache::CacheKey,
    domain::{AuthContext, CapturedFrame, ResourceType, Target},
    profiles::local::LocalProfileCache,
};
#[cfg(unix)]
use reify_probe::ProbeEngine;
#[cfg(unix)]
use reify_server::BrowserAppBuilder;
use reify_server::{
    AppBuilder, ReifyServer,
    healing::{DriftEvent, SelfHealingCoordinator},
    store::CachedApp,
};
use reify_synth::SynthEngine;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs,
    future::Future,
    num::NonZeroUsize,
    path::PathBuf,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

struct Directory(PathBuf);
impl Directory {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!("reify-local-cache-{}", uuid::Uuid::new_v4())))
    }
    fn cache(&self) -> LocalProfileCache {
        LocalProfileCache::new(self.0.join("profiles"))
    }
    fn entries(&self) -> Vec<PathBuf> {
        fs::read_dir(self.0.join("profiles"))
            .into_iter()
            .flatten()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                path.extension()
                    .is_some_and(|extension| extension == "json")
            })
            .collect()
    }
}
impl Drop for Directory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

// A real private lock with an owned, bounded safety release. Drop joins the
// helper even if a runtime assertion unwinds.
struct HeldCacheLock {
    release: Option<std::sync::mpsc::Sender<()>>,
    helper: Option<std::thread::JoinHandle<()>>,
    released: Arc<AtomicBool>,
}
impl HeldCacheLock {
    fn new(directory: &Directory) -> Self {
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(directory.0.join("profiles/.lock"))
            .unwrap();
        let (started, ready) = std::sync::mpsc::channel();
        let (release, proceed) = std::sync::mpsc::channel();
        let released = Arc::new(AtomicBool::new(false));
        let finished = released.clone();
        let helper = std::thread::spawn(move || {
            file.lock().unwrap();
            started.send(()).unwrap();
            let safety_release = proceed.recv_timeout(Duration::from_secs(5)).is_err();
            finished.store(true, Ordering::SeqCst);
            file.unlock().unwrap();
            eprintln!("private lock released, safety_release={safety_release}");
        });
        ready.recv_timeout(Duration::from_secs(2)).unwrap();
        Self {
            release: Some(release),
            helper: Some(helper),
            released,
        }
    }
}
impl Drop for HeldCacheLock {
    fn drop(&mut self) {
        if let Some(release) = self.release.take() {
            let _ = release.send(());
        }
        if let Some(helper) = self.helper.take() {
            helper.join().unwrap();
        }
    }
}

#[test]
fn held_private_lock_keeps_current_thread_runtime_responsive() {
    let directory = Directory::new();
    let app = compiled(target(), 1);
    let cache = directory.cache();
    cache.replace(
        CacheKey::from_target(&app.target),
        &app.target,
        &app.tools,
        app.ttl,
    );
    let server = ReifyServer::with_builder(CapturedBuilder::new(cache));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let lock = HeldCacheLock::new(&directory);
    let responsive = runtime.block_on(async {
        let mount = server.mount(target());
        tokio::pin!(mount);
        let first_poll = futures_util::poll!(mount.as_mut());
        // This is an unrelated memory operation on the same executor. The old
        // synchronous restore cannot reach it until the helper's safety release.
        let _ = server
            .store()
            .current(&CacheKey::from_target(&target()))
            .await;
        let responsive = !lock.released.load(Ordering::SeqCst);
        eprintln!("memory heartbeat while private lock held={responsive}");
        drop(first_poll);
        responsive
    });
    drop(lock);
    drop(runtime);
    assert!(
        responsive,
        "optional cache lock blocked the current-thread runtime until safety release"
    );
}

fn target() -> Target {
    Target::new(
        "https://local-cache.invalid/catalog",
        Some("search items".into()),
    )
    .unwrap()
}

fn compiled(target: Target, version: usize) -> CachedApp {
    let frame = CapturedFrame {
        id: uuid::Uuid::new_v4(),
        url: format!(
            "{}/api/v{version}/items?q=rust",
            target.url.origin().ascii_serialization()
        )
        .parse()
        .unwrap(),
        method: "GET".into(),
        request_headers: HashMap::new(),
        request_body: None,
        status_code: 200,
        response_headers: HashMap::from([("content-type".into(), "application/json".into())]),
        response_body: Some(json!({"items":[{"id":1,"name":"example"}]})),
        timestamp: chrono::Utc::now(),
        resource_type: ResourceType::Fetch,
    };
    let tools = SynthEngine::new()
        .synthesize(&target, &[frame], &AuthContext::default())
        .unwrap()
        .tools;
    CachedApp {
        target,
        tools,
        auth: AuthContext::default(),
        created_at: Instant::now(),
        ttl: Duration::from_secs(60),
        rendered_document: None,
    }
}

struct CapturedBuilder {
    cache: LocalProfileCache,
    calls: AtomicUsize,
    fail: AtomicBool,
    credentials: bool,
}
impl CapturedBuilder {
    fn new(cache: LocalProfileCache) -> Arc<Self> {
        Arc::new(Self {
            cache,
            calls: AtomicUsize::new(0),
            fail: AtomicBool::new(false),
            credentials: false,
        })
    }
}
impl AppBuilder for CapturedBuilder {
    fn local_profile_cache(&self) -> Option<LocalProfileCache> {
        Some(self.cache.clone())
    }
    fn build(
        &self,
        target: Target,
    ) -> Pin<Box<dyn Future<Output = Result<CachedApp, ReifyError>> + Send + '_>> {
        Box::pin(async move {
            let version = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
            if self.fail.load(Ordering::SeqCst) {
                return Err(ReifyError::ExecutionError("fixture probe failed".into()));
            }
            let mut app = compiled(target, version);
            if self.credentials {
                app.auth
                    .cookies
                    .insert("session".into(), "cookie-secret".into());
                app.auth.authorization_header = Some("Bearer authorization-secret".into());
                app.auth
                    .csrf_tokens
                    .insert("csrf".into(), "csrf-secret".into());
                app.auth
                    .custom_headers
                    .insert("x-api-key".into(), "custom-header-secret".into());
            }
            Ok(app)
        })
    }
}

// An executable records every Chromium launch and exits. Interactive goals
// enter ProbeEngine's browser path directly, making cache misses observable.
#[cfg(unix)]
fn browser(directory: &Directory, enabled: bool) -> ReifyServer {
    use std::os::unix::fs::PermissionsExt;
    fs::create_dir_all(&directory.0).unwrap();
    let binary = directory.0.join("chromium");
    let calls = directory.0.join("probe-calls");
    fs::write(
        &binary,
        format!(
            "#!/bin/sh\nprintf 'probe\\n' >> '{}'\nexit 1\n",
            calls.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
    ReifyServer::with_builder(Arc::new(
        BrowserAppBuilder::new(
            Arc::new(ProbeEngine::with_chromium(binary)),
            Arc::new(SynthEngine::new()),
        )
        .with_profiles(enabled)
        .with_local_profile_cache(Some(directory.cache())),
    ))
}

#[cfg(unix)]
#[tokio::test]
async fn restarted_server_mounts_from_disk_without_probing() {
    let directory = Directory::new();
    let builder = CapturedBuilder::new(directory.cache());
    let target = target();
    let initial = ReifyServer::with_builder(builder.clone());
    let mounted = initial.mount(target.clone()).await.unwrap();
    let expected = mounted.app.tools.clone();
    assert!(!mounted.cache_hit);
    assert_eq!(builder.calls.load(Ordering::SeqCst), 1);
    assert_eq!(directory.entries().len(), 1);
    drop(mounted);
    drop(initial);
    drop(builder);

    let restarted = browser(&directory, true);
    let mounted = restarted.mount(target.clone()).await.unwrap();
    assert!(mounted.cache_hit);
    assert_eq!(mounted.app.tools, expected);
    assert!(!directory.0.join("probe-calls").exists());
    assert!(
        restarted
            .store()
            .prepared(&mounted.key)
            .await
            .unwrap()
            .is_some()
    );
    // Direct AppBuilder consumers also validate and reuse these public plans.
    let direct = BrowserAppBuilder::new(
        Arc::new(ProbeEngine::with_chromium("/missing")),
        Arc::new(SynthEngine::new()),
    )
    .with_local_profile_cache(Some(directory.cache()));
    assert_eq!(direct.build(target).await.unwrap().tools, expected);
}

#[tokio::test]
async fn fresh_bypasses_disk_and_successfully_overwrites_it() {
    let directory = Directory::new();
    let builder = CapturedBuilder::new(directory.cache());
    let first = ReifyServer::with_builder(builder.clone());
    let initial = first.mount(target()).await.unwrap();
    drop(first);
    let second = ReifyServer::with_builder(builder.clone());
    let fresh = second.mount_fresh(target()).await.unwrap();
    assert!(!fresh.cache_hit);
    assert_ne!(initial.app.tools, fresh.app.tools);
    assert_eq!(builder.calls.load(Ordering::SeqCst), 2);
    let third = ReifyServer::with_builder(builder.clone());
    assert_eq!(
        third.mount(target()).await.unwrap().app.tools,
        fresh.app.tools
    );
    assert_eq!(builder.calls.load(Ordering::SeqCst), 2);
}

#[cfg(unix)]
#[tokio::test]
async fn disabled_profiles_do_not_read_write_or_invalidate_disk_even_when_fresh() {
    let directory = Directory::new();
    ReifyServer::with_builder(CapturedBuilder::new(directory.cache()))
        .mount(target())
        .await
        .unwrap();
    let path = directory.cache().entry_path(&target());
    let before = fs::read(&path).unwrap();
    let server = browser(&directory, false);
    assert!(server.mount(target()).await.is_err());
    assert!(server.mount_fresh(target()).await.is_err());
    assert_eq!(fs::read(path).unwrap(), before);
    assert_eq!(
        fs::read_to_string(directory.0.join("probe-calls"))
            .unwrap()
            .lines()
            .count(),
        2
    );
}

#[tokio::test]
async fn credentials_are_never_serialized_and_restored_auth_is_empty() {
    let directory = Directory::new();
    let builder = Arc::new(CapturedBuilder {
        cache: directory.cache(),
        calls: AtomicUsize::new(0),
        fail: AtomicBool::new(false),
        credentials: true,
    });
    let mounted = ReifyServer::with_builder(builder.clone())
        .mount(target())
        .await
        .unwrap();
    assert!(!mounted.app.auth.cookies.is_empty());
    let contents = fs::read_to_string(directory.cache().entry_path(&target())).unwrap();
    for forbidden in [
        "cookie-secret",
        "authorization-secret",
        "csrf-secret",
        "custom-header-secret",
        "authorization_header",
        "cookies",
        "AuthContext",
    ] {
        assert!(!contents.contains(forbidden), "persisted {forbidden}");
    }
    let restored = ReifyServer::with_builder(builder)
        .mount(target())
        .await
        .unwrap();
    assert!(restored.cache_hit);
    assert!(restored.app.auth == AuthContext::default());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(directory.cache().entry_path(&target()))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
}

#[tokio::test]
async fn corrupt_incompatible_expired_and_unverified_files_fail_closed() {
    let directory = Directory::new();
    let builder = CapturedBuilder::new(directory.cache());
    let initial = ReifyServer::with_builder(builder.clone())
        .mount(target())
        .await
        .unwrap();
    let path = directory.cache().entry_path(&target());
    let original: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let mut corruptions = vec![b"invalid json".to_vec()];
    for (field, value) in [
        ("version", json!(999)),
        ("key", json!("mismatch")),
        ("mount_key", json!("mismatch")),
        ("expires_at_ms", json!(0)),
        ("tools", json!([])),
    ] {
        let mut entry = original.clone();
        entry[field] = value;
        corruptions.push(serde_json::to_vec(&entry).unwrap());
    }
    for (pointer, value) in [
        (
            "/tools/0/definition/metadata/tags",
            json!(["observed", "speculative_form"]),
        ),
        (
            "/tools/0/execution/upstream_url_template",
            json!("file:///etc/passwd"),
        ),
        ("/tools/0/execution/http_method", json!("CONNECT")),
        ("/tools/0/definition/inputSchema", json!({"type":"broken"})),
        (
            "/tools/0/execution/required_auth_keys",
            json!(["authorization"]),
        ),
    ] {
        let mut entry = original.clone();
        // ToolDefinition uses inputSchema on the wire; require the actual key.
        if let Some(slot) = entry.pointer_mut(pointer) {
            *slot = value;
        } else {
            panic!("missing fixture field {pointer}");
        }
        corruptions.push(serde_json::to_vec(&entry).unwrap());
    }
    for bytes in corruptions {
        fs::write(&path, bytes).unwrap();
        let calls = builder.calls.load(Ordering::SeqCst);
        let result = ReifyServer::with_builder(builder.clone())
            .mount(target())
            .await
            .unwrap();
        assert!(!result.cache_hit);
        assert_eq!(builder.calls.load(Ordering::SeqCst), calls + 1);
    }
    assert!(!initial.app.tools.is_empty());
}

#[tokio::test]
async fn invalidation_and_conditional_recovery_cannot_restore_stale_disk_endpoints() {
    let directory = Directory::new();
    let builder = CapturedBuilder::new(directory.cache());
    let server = ReifyServer::with_builder(builder.clone());
    let first = server.mount(target()).await.unwrap();
    server.store().invalidate(&first.key).await;
    assert!(directory.entries().is_empty());
    let rebuilt = server.mount(target()).await.unwrap();
    assert_eq!(builder.calls.load(Ordering::SeqCst), 2);
    assert!(
        server
            .store()
            .replace_if_current(rebuilt.key, &rebuilt.app, compiled(target(), 3))
            .await
            .unwrap()
    );
    assert!(
        !server
            .store()
            .replace_if_current(first.key, &first.app, compiled(target(), 4))
            .await
            .unwrap()
    );
    let restarted = ReifyServer::with_builder(builder.clone())
        .mount(target())
        .await
        .unwrap();
    assert!(restarted.cache_hit);
    assert_eq!(restarted.app.tools, compiled(target(), 3).tools);
    assert_eq!(builder.calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn coordinator_rebuild_replaces_the_disk_generation() {
    let directory = Directory::new();
    let builder = CapturedBuilder::new(directory.cache());
    let server = ReifyServer::with_builder(builder.clone());
    let mounted = server.mount(target()).await.unwrap();
    let coordinator = SelfHealingCoordinator::new(server.store(), builder.clone(), Duration::ZERO);
    assert!(coordinator.submit(DriftEvent::SchemaDrift {
        key: mounted.key,
        status: 404,
        reason: "endpoint removed".into()
    }));
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let current = server.store().snapshot(&mounted.key).await.unwrap();
            if !Arc::ptr_eq(&current, &mounted.app) {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    // Memory publication precedes persistence. Observe the atomic file without
    // cache.load(), whose exclusive lock can make the optional writer skip it.
    let expected = serde_json::to_value(compiled(target(), 2).tools).unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let path = directory.cache().entry_path(&target());
            let persisted = tokio::task::spawn_blocking(move || {
                fs::read(path)
                    .ok()
                    .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            })
            .await
            .unwrap();
            if persisted.is_some_and(|profile| profile["tools"] == expected) {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    // Rename makes the row visible before the writer releases its lock. Wait
    // for a validated read so restart does not intentionally skip a busy cache.
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let cache = directory.cache();
            let restored = tokio::task::spawn_blocking(move || cache.load_checked(&target()))
                .await
                .unwrap();
            match restored {
                Ok(Some(profile)) => {
                    assert_eq!(serde_json::to_value(profile.tools).unwrap(), expected);
                    break;
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    tokio::task::yield_now().await;
                }
                Ok(None) => panic!("published profile disappeared"),
                Err(error) => panic!("published profile was not readable: {error}"),
            }
        }
    })
    .await
    .unwrap();
    let restarted = ReifyServer::with_builder(builder.clone())
        .mount(target())
        .await
        .unwrap();
    assert!(restarted.cache_hit);
    assert_eq!(restarted.app.tools, compiled(target(), 2).tools);
    assert_eq!(builder.calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn cache_has_bounded_entries_ttl_and_origin_path_goal_identity() {
    let directory = Directory::new();
    let cache = directory
        .cache()
        .with_limits(Duration::from_secs(10), NonZeroUsize::new(2).unwrap());
    let mut targets = Vec::new();
    for url in [
        "https://local-cache.invalid/a",
        "https://local-cache.invalid/b",
        "http://local-cache.invalid/a",
    ] {
        let target = Target::new(url, Some("search items".into())).unwrap();
        let app = compiled(target.clone(), 1);
        cache.replace(CacheKey::from_target(&target), &target, &app.tools, app.ttl);
        targets.push(target);
    }
    // Different paths share the process cache key, but disk identities differ.
    assert_ne!(cache.entry_path(&targets[0]), cache.entry_path(&targets[1]));
    assert_ne!(cache.entry_path(&targets[0]), cache.entry_path(&targets[2]));
    let other_goal = Target::new(targets[0].url.as_str(), Some("inspect items".into())).unwrap();
    assert_ne!(cache.entry_path(&targets[0]), cache.entry_path(&other_goal));
    assert!(directory.entries().len() <= 2);
    let restored = cache.load(&targets[2]).unwrap();
    assert!(restored.ttl <= Duration::from_secs(10));
    let expired = directory
        .cache()
        .with_limits(Duration::ZERO, NonZeroUsize::new(2).unwrap());
    let app = compiled(targets[2].clone(), 1);
    expired.replace(
        CacheKey::from_target(&targets[2]),
        &targets[2],
        &app.tools,
        app.ttl,
    );
    assert!(cache.load(&targets[2]).is_none());
}

#[tokio::test]
async fn secrets_embedded_in_templates_or_schema_samples_are_rejected() {
    let directory = Directory::new();
    let builder = CapturedBuilder::new(directory.cache());
    for secret in ["plain-secret", "escaped/secret", "quoted-\"secret"] {
        let server = ReifyServer::with_builder(builder.clone());
        let first = server.mount_fresh(target()).await.unwrap();
        let mut updated = compiled(target(), 2);
        updated.auth.cookies.insert("session".into(), secret.into());
        updated.tools[0].definition.input_schema["properties"]["credential"] =
            json!({"type":"string", "enum":[secret]});
        assert!(
            server
                .store()
                .replace_if_current(first.key, &first.app, updated)
                .await
                .unwrap()
        );
        assert!(directory.entries().is_empty());
    }
    let server = ReifyServer::with_builder(builder);
    let first = server.mount_fresh(target()).await.unwrap();
    let mut updated = compiled(target(), 2);
    updated.auth.authorization_header = Some("Bearer path/secret".into());
    updated.tools[0]
        .execution
        .upstream_url_template
        .push_str("/path%2Fsecret");
    assert!(
        server
            .store()
            .replace_if_current(first.key, &first.app, updated)
            .await
            .unwrap()
    );
    assert!(directory.entries().is_empty());
}

#[tokio::test]
async fn url_encoded_credentials_in_schema_keys_and_text_are_not_persisted() {
    let directory = Directory::new();
    let builder = CapturedBuilder::new(directory.cache());
    for encoded_key in [true, false] {
        let server = ReifyServer::with_builder(builder.clone());
        let first = server.mount_fresh(target()).await.unwrap();
        let mut updated = compiled(target(), 2);
        updated
            .auth
            .cookies
            .insert("session".into(), "private/value".into());
        if encoded_key {
            updated.tools[0].definition.input_schema["properties"]["private%2Fvalue"] =
                json!({"type":"string"});
        } else {
            updated.tools[0].definition.description = "description&private%2Fvalue=sample".into();
        }
        assert!(
            server
                .store()
                .replace_if_current(first.key, &first.app, updated)
                .await
                .unwrap()
        );
        assert!(
            directory.entries().is_empty(),
            "persisted a URL-encoded credential with encoded_key={encoded_key}"
        );
    }
}

#[tokio::test]
async fn eviction_removes_oldest_entries_and_restart_never_extends_expiry() {
    let directory = Directory::new();
    let cache = directory
        .cache()
        .with_limits(Duration::from_secs(10), NonZeroUsize::new(2).unwrap());
    let mut targets = Vec::new();
    for index in 0..3 {
        let target = Target::new(
            &format!("https://cache-{index}.invalid/catalog"),
            Some("search items".into()),
        )
        .unwrap();
        let app = compiled(target.clone(), 1);
        cache.replace(CacheKey::from_target(&target), &target, &app.tools, app.ttl);
        // Deterministic timestamps establish eviction order without sleeps.
        let path = cache.entry_path(&target);
        let mut entry: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        entry["written_at_ms"] = json!(entry["written_at_ms"].as_u64().unwrap() - (3 - index));
        fs::write(path, serde_json::to_vec(&entry).unwrap()).unwrap();
        targets.push(target);
    }
    assert_eq!(directory.entries().len(), 2);
    assert!(cache.load(&targets[0]).is_none());
    assert!(cache.load(&targets[1]).is_some());
    let path = cache.entry_path(&targets[2]);
    let before: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let builder = CapturedBuilder::new(cache);
    assert!(
        ReifyServer::with_builder(builder.clone())
            .mount(targets[2].clone())
            .await
            .unwrap()
            .cache_hit
    );
    let after: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert_eq!(before["expires_at_ms"], after["expires_at_ms"]);
    assert_eq!(builder.calls.load(Ordering::SeqCst), 0);
}

#[cfg(unix)]
#[tokio::test]
async fn fresh_and_corrupt_disk_entries_reach_the_real_probe_engine() {
    let directory = Directory::new();
    let cache = directory.cache();
    let app = compiled(target(), 1);
    cache.replace(
        CacheKey::from_target(&target()),
        &target(),
        &app.tools,
        app.ttl,
    );
    let path = cache.entry_path(&target());
    let original = fs::read(&path).unwrap();
    assert!(
        browser(&directory, true)
            .mount_fresh(target())
            .await
            .is_err()
    );
    assert_eq!(fs::read(&path).unwrap(), original);
    assert!(
        browser(&directory, true)
            .mount(target())
            .await
            .unwrap()
            .cache_hit
    );
    for bytes in [b"broken json".to_vec(), vec![b'x'; 1024 * 1024 + 1]] {
        fs::write(&path, bytes).unwrap();
        assert!(browser(&directory, true).mount(target()).await.is_err());
        assert!(!path.exists());
    }
    // Failed live recovery preserves the last verified generation on disk.
    fs::write(&path, &original).unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    }
    let server = browser(&directory, true);
    let mounted = server.mount(target()).await.unwrap();
    struct ObservedRecovery {
        builder: BrowserAppBuilder,
        completed: tokio::sync::mpsc::Sender<bool>,
    }
    impl AppBuilder for ObservedRecovery {
        fn build(
            &self,
            target: Target,
        ) -> Pin<Box<dyn Future<Output = Result<CachedApp, ReifyError>> + Send + '_>> {
            Box::pin(async move {
                let result = self.builder.build_live(target).await;
                self.completed.send(result.is_err()).await.unwrap();
                result
            })
        }
    }
    let (completed, mut completion) = tokio::sync::mpsc::channel(1);
    let recovery = Arc::new(ObservedRecovery {
        builder: BrowserAppBuilder::new(
            Arc::new(ProbeEngine::with_chromium(directory.0.join("chromium"))),
            Arc::new(SynthEngine::new()),
        )
        .with_local_profile_cache(Some(cache)),
        completed,
    });
    let coordinator = SelfHealingCoordinator::new(server.store(), recovery, Duration::ZERO);
    assert!(coordinator.submit(DriftEvent::SchemaDrift {
        key: mounted.key,
        status: 404,
        reason: "endpoint removed".into()
    }));
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(3), completion.recv())
            .await
            .unwrap(),
        Some(true)
    );
    assert_eq!(fs::read(&path).unwrap(), original);
    assert!(Arc::ptr_eq(
        &server.store().current(&mounted.key).await.unwrap(),
        &mounted.app
    ));
    assert!(
        browser(&directory, true)
            .mount(target())
            .await
            .unwrap()
            .cache_hit
    );
    assert_eq!(
        fs::read_to_string(directory.0.join("probe-calls"))
            .unwrap()
            .lines()
            .count(),
        4
    );
}

#[tokio::test]
async fn shared_store_handles_invalidate_disk_and_unverified_rebuilds_are_not_persisted() {
    let directory = Directory::new();
    let builder = CapturedBuilder::new(directory.cache());
    let shared = reify_server::store::ServerStore::new();
    let server = ReifyServer::with_builder_and_store(builder.clone(), shared.clone());
    let mounted = server.mount(target()).await.unwrap();
    shared.invalidate(&mounted.key).await;
    assert!(directory.entries().is_empty());
    for speculative in [false, true] {
        let mounted = server.mount_fresh(target()).await.unwrap();
        let mut unverified = compiled(target(), 1);
        if speculative {
            unverified.tools[0]
                .definition
                .metadata
                .as_mut()
                .unwrap()
                .tags
                .push("speculative_form".into());
        } else {
            unverified.tools.clear();
        }
        assert!(
            shared
                .replace_if_current(mounted.key, &mounted.app, unverified)
                .await
                .unwrap()
        );
        assert!(directory.entries().is_empty());
        let restarted = ReifyServer::with_builder(builder.clone())
            .mount(target())
            .await
            .unwrap();
        assert!(!restarted.cache_hit);
    }
}

#[test]
fn held_private_lock_keeps_warm_reads_and_unrelated_memory_publication_available() {
    let directory = Directory::new();
    let cache = directory.cache();
    let builder = CapturedBuilder::new(cache.clone());
    let server = ReifyServer::with_builder(builder);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let mounted = server.mount(target()).await.unwrap();
        let warm = server
            .store()
            .prepared(&mounted.key)
            .await
            .unwrap()
            .unwrap();
        let held = HeldCacheLock::new(&directory);
        server
            .store()
            .invalidate(&CacheKey::from_bytes([9; 32]))
            .await;
        let other = Target::new(
            "https://other-cache.invalid/catalog",
            Some("search items".into()),
        )
        .unwrap();
        let installed = server.mount_fresh(other).await.unwrap();
        assert!(!installed.cache_hit);
        let selected = server
            .store()
            .prepared(&mounted.key)
            .await
            .unwrap()
            .unwrap();
        assert!(Arc::ptr_eq(&warm, &selected));
        assert!(!held.released.load(Ordering::SeqCst));
        eprintln!(
            "warm prepared read and unrelated memory publication completed with private lock held"
        );
        drop(held);
    });
}

#[cfg(unix)]
#[tokio::test]
async fn uncertain_store_miss_cannot_retry_disk_through_the_browser_builder() {
    let directory = Directory::new();
    let cache = directory.cache();
    let app = compiled(target(), 1);
    cache.replace(
        CacheKey::from_target(&app.target),
        &app.target,
        &app.tools,
        app.ttl,
    );
    let server = browser(&directory, true);
    let held = HeldCacheLock::new(&directory);
    server
        .store()
        .invalidate(&CacheKey::from_target(&target()))
        .await;
    drop(held);
    assert!(cache.load(&target()).is_some());
    // A duplicate builder read would restore the still-present old disk plan.
    assert!(server.mount(target()).await.is_err());
    assert_eq!(
        fs::read_to_string(directory.0.join("probe-calls"))
            .unwrap()
            .lines()
            .count(),
        1
    );
}
