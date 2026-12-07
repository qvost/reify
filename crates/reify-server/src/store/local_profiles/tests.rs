use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Point {
    Job,
    BeforeWrite,
    AfterWrite,
    BeforeLoad,
    AfterLoad,
}
pub(super) struct Pause {
    point: Point,
    reached: oneshot::Sender<()>,
    proceed: std::sync::mpsc::Receiver<()>,
}
impl LocalProfiles {
    pub(super) fn pause(&self, point: Point) {
        let pause = {
            let mut state = self.state();
            if state
                .pause
                .as_ref()
                .is_some_and(|pause| pause.point == point)
            {
                state.pause.take()
            } else {
                None
            }
        };
        if let Some(pause) = pause {
            let _ = pause.reached.send(());
            pause.proceed.recv_timeout(Duration::from_secs(5)).unwrap();
        }
    }
}

use super::super::{CachedApp, Publication, ServerStore};
use reify_core::domain::AuthContext;
use std::{fs, path::PathBuf, time::Instant};

struct Directory(PathBuf);
impl Directory {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!("reify-local-order-{}", uuid::Uuid::new_v4())))
    }
    fn cache(&self) -> LocalProfileCache {
        LocalProfileCache::new(self.0.join("profiles"))
    }
    fn store(&self, preparations: usize) -> ServerStore {
        ServerStore::bounded(128, preparations).with_local_profile_cache(Some(self.cache()))
    }
}
impl Drop for Directory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn app(version: usize) -> CachedApp {
    let target = Target::new("https://ordered.invalid/items", None).unwrap();
    let tool = serde_json::from_value(serde_json::json!({
        "is_mutation": false,
        "definition": {
            "name": "items", "description": "List items.",
            "inputSchema": {"type":"object", "properties":{}, "additionalProperties":false},
            "metadata": {"tags":["observed", "get"]}
        },
        "execution": {
            "upstream_url_template": format!("https://ordered.invalid/api/v{version}/items"),
            "http_method":"GET", "query_param_mappings":{}, "body_template":null,
            "required_auth_keys":[]
        }
    }))
    .unwrap();
    CachedApp {
        target,
        tools: vec![tool],
        auth: AuthContext::default(),
        created_at: Instant::now(),
        ttl: Duration::from_secs(60),
        rendered_document: None,
    }
}
fn seed(cache: &LocalProfileCache, app: &CachedApp) {
    cache
        .replace_checked(app.key(), &app.target, &app.tools, app.remaining())
        .unwrap();
}

struct Block {
    reached: Option<oneshot::Receiver<()>>,
    release: Option<std::sync::mpsc::Sender<()>>,
}
impl Block {
    fn at(store: &ServerStore, point: Point) -> Self {
        let (reached, receipt) = oneshot::channel();
        let (release, proceed) = std::sync::mpsc::channel();
        let mut state = store.inner.local_profiles.state();
        assert!(state.pause.is_none());
        state.pause = Some(Pause {
            point,
            reached,
            proceed,
        });
        Self {
            reached: Some(receipt),
            release: Some(release),
        }
    }
    async fn reached(&mut self) {
        tokio::time::timeout(Duration::from_secs(2), self.reached.take().unwrap())
            .await
            .unwrap()
            .unwrap();
    }
    fn release(mut self) {
        let _ = self.release.take().unwrap().send(());
    }
}
impl Drop for Block {
    fn drop(&mut self) {
        if let Some(release) = self.release.take() {
            let _ = release.send(());
        }
    }
}
async fn idle(store: &ServerStore) {
    tokio::time::timeout(Duration::from_secs(2), async {
        while store.inner.local_profiles.state().running {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(store.inner.local_profiles.state().pending.is_empty());
}
async fn committed(
    store: &ServerStore,
    app: CachedApp,
    superseded: Option<CacheKey>,
) -> Arc<StoredApp> {
    let key = app.key();
    let candidate = store.prepare(app).await.unwrap();
    let (selected, receipt) = store
        .publish_selected(key, &candidate, Publication::Compilation { superseded })
        .await
        .unwrap();
    drop(candidate);
    drop(receipt);
    selected.unwrap()
}

#[tokio::test]
async fn delayed_selected_write_cannot_survive_replacement_or_invalidation() {
    for point in [Point::BeforeWrite, Point::AfterWrite] {
        for invalidate in [false, true] {
            let directory = Directory::new();
            let store = directory.store(2);
            let key = app(1).key();
            let mut block = Block::at(&store, point);
            let old = committed(&store, app(1), None).await;
            block.reached().await;
            // Retaining both Arc types deliberately defeats a liveness-only check.
            let retained = old.app().clone();
            if invalidate {
                let publication = store.inner.publication.lock().await;
                let previous = store.inner.entries.write().await.remove(&key);
                let receipt = store
                    .inner
                    .local_profiles
                    .record(&store.inner, key, None, None);
                drop(publication);
                drop((previous, receipt));
            } else {
                committed(&store, app(2), None).await;
            }
            assert_eq!(store.inner.preparation.available_permits(), 2);
            assert!(store.inner.local_profiles.state().running);
            block.release();
            idle(&store).await;
            let disk = directory.cache().load_checked(&app(1).target).unwrap();
            if invalidate {
                assert!(disk.is_none());
                assert!(store.restore_local(&app(1).target).await.unwrap().is_none());
            } else {
                assert_eq!(disk.unwrap().tools, app(2).tools);
            }
            assert_eq!(retained.tools, app(1).tools);
            assert!(!store.inner.local_profiles.state().uncertain);
        }
    }
}

#[tokio::test]
async fn retired_and_dropped_weak_writes_erase_older_disk_rows() {
    for retained in [false, true] {
        let directory = Directory::new();
        let store = directory.store(1);
        let cache = directory.cache();
        seed(&cache, &app(0));
        let mut block = Block::at(&store, Point::Job);
        let old = committed(&store, app(1), None).await;
        block.reached().await;
        let key = old.app().key();
        let weak = Arc::downgrade(&old);
        let publication = store.inner.publication.lock().await;
        let previous = store.inner.entries.write().await.remove(&key);
        // A revision is sufficient to fence restoration. The pending old write
        // itself must still erase, even without a newer erase intent to help it.
        store.inner.local_profiles.changed();
        drop((publication, previous));
        let old = retained.then_some(old);
        assert_eq!(weak.upgrade().is_some(), retained);
        block.release();
        idle(&store).await;
        assert!(cache.load_checked(&app(0).target).unwrap().is_none());
        assert!(!store.inner.local_profiles.state().uncertain);
        drop(old);
    }
}

#[tokio::test]
async fn canceled_receipt_keeps_physical_admission_and_releases_preparation_before_wait() {
    let directory = Directory::new();
    let store = directory.store(1);
    let key = app(1).key();
    let mut block = Block::at(&store, Point::BeforeWrite);
    let task = {
        let store = store.clone();
        tokio::spawn(async move { store.install(key, app(1), None).await })
    };
    block.reached().await;
    assert_eq!(store.inner.preparation.available_permits(), 1);
    task.abort();
    assert!(matches!(task.await, Err(error) if error.is_cancelled()));
    // A later memory publication must finish while physical I/O is unfinished.
    let replacement = committed(&store, app(2), None).await;
    assert_eq!(replacement.app().tools, app(2).tools);
    {
        let state = store.inner.local_profiles.state();
        assert!(state.running);
        assert_eq!(state.pending.len(), 1);
    }
    block.release();
    idle(&store).await;
    assert_eq!(
        directory.cache().load(&app(2).target).unwrap().tools,
        app(2).tools
    );
}

#[tokio::test]
async fn queued_invalidation_and_same_directory_reconfiguration_keep_uncertainty() {
    let directory = Directory::new();
    let store = directory.store(1);
    let cache = directory.cache();
    seed(&cache, &app(0));
    let mut block = Block::at(&store, Point::Job);
    let old = committed(&store, app(1), None).await;
    block.reached().await;
    let invalidation = {
        let store = store.clone();
        tokio::spawn(async move { store.invalidate(&app(1).key()).await })
    };
    tokio::time::timeout(Duration::from_secs(2), async {
        while store.inner.entries.read().await.contains_key(&app(1).key()) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let store = store.with_local_profile_cache(Some(cache.clone()));
    assert!(store.inner.local_profiles.state().uncertain);
    assert!(store.restore_local(&app(0).target).await.unwrap().is_none());
    block.release();
    invalidation.await.unwrap();
    idle(&store).await;
    assert!(cache.load_checked(&app(0).target).unwrap().is_none());
    assert!(store.restore_local(&app(0).target).await.unwrap().is_none());
    drop(old);
}

#[tokio::test]
async fn overflow_is_bounded_and_reconfiguration_never_resets_uncertainty() {
    let directory = Directory::new();
    let store = directory.store(1);
    let cache = directory.cache();
    seed(&cache, &app(0));
    let mut block = Block::at(&store, Point::Job);
    committed(&store, app(1), None).await;
    block.reached().await;
    for _ in 0..MAX_PENDING {
        let publication = store.inner.publication.lock().await;
        assert!(
            store
                .inner
                .local_profiles
                .record(&store.inner, app(1).key(), None, None)
                .is_some()
        );
        drop(publication);
    }
    assert_eq!(
        store.inner.local_profiles.state().pending.len(),
        MAX_PENDING
    );
    assert!(
        store
            .inner
            .local_profiles
            .record(&store.inner, app(1).key(), None, None)
            .is_none()
    );
    let store = store.with_local_profile_cache(Some(cache));
    {
        let state = store.inner.local_profiles.state();
        assert!(state.running);
        assert!(state.uncertain);
        assert_eq!(state.pending.len(), MAX_PENDING);
    }
    assert!(store.restore_local(&app(0).target).await.unwrap().is_none());
    block.release();
    idle(&store).await;
    assert!(store.restore_local(&app(0).target).await.unwrap().is_none());
}

#[tokio::test]
async fn pending_loads_use_no_preparation_and_restore_publishes_the_same_prepared_generation() {
    let directory = Directory::new();
    let store = directory.store(1);
    let cache = directory.cache();
    seed(&cache, &app(0));
    let mut block = Block::at(&store, Point::Job);
    let (fence, receipt) = {
        let _publication = store.inner.publication.lock().await;
        store
            .inner
            .local_profiles
            .restore(&store.inner, app(0).target)
            .unwrap()
    };
    block.reached().await;
    let mut queued = Vec::new();
    for _ in 0..MAX_PENDING {
        let _publication = store.inner.publication.lock().await;
        queued.push(
            store
                .inner
                .local_profiles
                .restore(&store.inner, app(0).target)
                .unwrap(),
        );
    }
    assert_eq!(store.inner.preparation.available_permits(), 1);
    let prepared = store.prepare(app(3)).await.unwrap();
    drop(prepared);
    // Cancel waiting loads. They retain only their target/fence and no schema.
    drop(queued);
    let mut prepared = Block::at(&store, Point::AfterLoad);
    block.release();
    prepared.reached().await;
    assert_eq!(store.inner.preparation.available_permits(), 0);
    let loaded = store
        .inner
        .local_profiles
        .state()
        .loaded
        .as_ref()
        .unwrap()
        .upgrade()
        .unwrap();
    prepared.release();
    let candidate = receipt.await.unwrap().unwrap();
    assert!(Arc::ptr_eq(&loaded, &candidate.entry));
    let installed = store
        .publish_owned(
            candidate.entry.app().key(),
            candidate,
            Publication::LocalRestoration { fence },
        )
        .await
        .unwrap()
        .unwrap();
    assert!(Arc::ptr_eq(&loaded, &installed));
    assert!(Arc::ptr_eq(
        loaded.prepared.as_ref().unwrap(),
        installed.prepared.as_ref().unwrap()
    ));
    assert_eq!(store.inner.preparation.available_permits(), 1);
    idle(&store).await;
}

#[tokio::test]
async fn canceled_running_load_owns_preparation_until_physical_completion() {
    let directory = Directory::new();
    let store = directory.store(1);
    seed(&directory.cache(), &app(0));
    let mut block = Block::at(&store, Point::BeforeLoad);
    let task = {
        let store = store.clone();
        tokio::spawn(async move { store.restore_local(&app(0).target).await })
    };
    block.reached().await;
    assert_eq!(store.inner.preparation.available_permits(), 0);
    task.abort();
    assert!(matches!(task.await, Err(error) if error.is_cancelled()));
    assert_eq!(store.inner.preparation.available_permits(), 0);
    assert!(store.inner.local_profiles.state().running);
    block.release();
    idle(&store).await;
    assert_eq!(store.inner.preparation.available_permits(), 1);
    assert!(store.current(&app(0).key()).await.is_none());
}

#[tokio::test]
async fn load_fence_rejects_newer_publication_and_invalidation() {
    for invalidate in [false, true] {
        let directory = Directory::new();
        let store = directory.store(2);
        seed(&directory.cache(), &app(0));
        let mut block = Block::at(&store, Point::AfterLoad);
        let load = {
            let store = store.clone();
            tokio::spawn(async move { store.restore_local(&app(0).target).await })
        };
        block.reached().await;
        if invalidate {
            let _publication = store.inner.publication.lock().await;
            drop(
                store
                    .inner
                    .local_profiles
                    .record(&store.inner, app(0).key(), None, None),
            );
        } else {
            committed(&store, app(2), None).await;
        }
        block.release();
        let restored = load.await.unwrap().unwrap();
        idle(&store).await;
        if invalidate {
            assert!(restored.is_none());
            assert!(store.current(&app(0).key()).await.is_none());
        } else {
            assert_eq!(restored.unwrap().app().tools, app(2).tools);
        }
    }
}

#[tokio::test]
async fn superseded_document_is_erased_in_the_same_order_as_its_replacement() {
    let directory = Directory::new();
    let store = directory.store(2);
    let mut document = app(0);
    document.target.url.set_path("/guide");
    document.tools[0].execution_mode = reify_core::domain::ToolKind::DocumentReader;
    let document_key = document.key();
    committed(&store, document.clone(), None).await;
    idle(&store).await;
    assert!(directory.cache().entry_path(&document.target).exists());
    let mut block = Block::at(&store, Point::Job);
    committed(&store, app(1), Some(document_key)).await;
    block.reached().await;
    assert!(store.current(&document_key).await.is_none());
    block.release();
    idle(&store).await;
    assert_eq!(
        directory.cache().load(&app(1).target).unwrap().tools,
        app(1).tools
    );
    assert!(!directory.cache().entry_path(&document.target).exists());
    store.invalidate(&app(1).key()).await;
    assert!(directory.cache().load(&document.target).is_none());
}

#[tokio::test]
async fn uncertainty_from_failed_erase_survives_configuration_and_memory_stays_usable() {
    let directory = Directory::new();
    let store = directory.store(1);
    let cache = directory.cache();
    seed(&cache, &app(0));
    let held = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(directory.0.join("profiles/.lock"))
        .unwrap();
    held.lock().unwrap();
    store.invalidate(&app(0).key()).await;
    held.unlock().unwrap();
    assert!(cache.load(&app(0).target).is_some());
    let store = store
        .with_local_profile_cache(None)
        .with_local_profile_cache(Some(cache));
    assert!(store.restore_local(&app(0).target).await.unwrap().is_none());
    committed(&store, app(2), None).await;
    idle(&store).await;
    assert!(store.prepared(&app(2).key()).await.unwrap().is_some());
    assert!(store.inner.local_profiles.state().uncertain);
}

#[tokio::test]
async fn fence_overflow_disables_restoration_without_wrapping() {
    let directory = Directory::new();
    let store = directory.store(1);
    store.inner.local_profiles.state().fence.revision = u64::MAX;
    store.invalidate(&app(0).key()).await;
    assert_eq!(store.inner.local_profiles.state().fence.revision, u64::MAX);
    assert!(store.inner.local_profiles.state().uncertain);
    assert!(store.restore_local(&app(0).target).await.unwrap().is_none());
}

#[tokio::test]
async fn canceled_write_and_invalidation_receipts_leave_committed_intents_owned() {
    for invalidate in [false, true] {
        let directory = Directory::new();
        let store = directory.store(1);
        let mut block = Block::at(&store, Point::Job);
        committed(&store, app(1), None).await;
        block.reached().await;
        if invalidate {
            let task = {
                let store = store.clone();
                tokio::spawn(async move { store.invalidate(&app(1).key()).await })
            };
            tokio::time::timeout(Duration::from_secs(2), async {
                while store.current(&app(1).key()).await.is_some() {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            task.abort();
            assert!(matches!(task.await, Err(error) if error.is_cancelled()));
        }
        block.release();
        idle(&store).await;
        let disk = directory.cache().load(&app(1).target);
        assert_eq!(disk.is_none(), invalidate);
        if let Some(disk) = disk {
            assert_eq!(disk.tools, app(1).tools);
        }
    }
}

#[tokio::test]
async fn obsolete_recovery_records_no_disk_work_after_newer_publication() {
    let directory = Directory::new();
    let store = directory.store(2);
    let mut block = Block::at(&store, Point::Job);
    let initial = committed(&store, app(1), None).await;
    block.reached().await;
    let candidate = store.prepare(app(2)).await.unwrap();
    committed(&store, app(3), None).await;
    let pending = store.inner.local_profiles.state().pending.len();
    let (selected, receipt) = store
        .publish_selected(
            app(2).key(),
            &candidate,
            Publication::Recovery {
                expected: initial.app(),
            },
        )
        .await
        .unwrap();
    assert!(selected.is_none());
    assert!(receipt.is_none());
    assert_eq!(store.inner.local_profiles.state().pending.len(), pending);
    drop(candidate);
    block.release();
    idle(&store).await;
    assert_eq!(
        directory.cache().load(&app(3).target).unwrap().tools,
        app(3).tools
    );
}

#[test]
fn queued_drainer_claim_survives_cancellation_and_configuration_without_another_job() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    let directory = Directory::new();
    let store = directory.store(2);
    runtime.block_on(async {
        let first = store.prepare(app(1)).await.unwrap();
        let second = store.prepare(app(2)).await.unwrap();
        let (started, ready) = oneshot::channel();
        let (release, proceed) = std::sync::mpsc::channel();
        // Dropping Block also releases the pool helper on assertion failure.
        let release = Block {
            reached: None,
            release: Some(release),
        };
        let blocker = tokio::task::spawn_blocking(move || {
            let _ = started.send(());
            proceed.recv_timeout(Duration::from_secs(5)).unwrap();
        });
        ready.await.unwrap();
        let first_result = store
            .publish_selected(
                app(1).key(),
                &first,
                Publication::Compilation { superseded: None },
            )
            .await
            .unwrap();
        drop((first_result, first));
        assert!(store.inner.local_profiles.state().running);
        assert_eq!(store.inner.local_profiles.state().pending.len(), 1);
        let store = store
            .clone()
            .with_local_profile_cache(Some(directory.cache()));
        let second_result = store
            .publish_selected(
                app(2).key(),
                &second,
                Publication::Compilation { superseded: None },
            )
            .await
            .unwrap();
        drop((second_result, second));
        assert_eq!(store.inner.preparation.available_permits(), 2);
        assert_eq!(store.inner.local_profiles.state().pending.len(), 2);
        release.release();
        blocker.await.unwrap();
        idle(&store).await;
        assert!(store.inner.local_profiles.state().uncertain);
        assert_eq!(
            directory.cache().load(&app(2).target).unwrap().tools,
            app(2).tools
        );
    });
}

#[tokio::test]
async fn timed_out_receipt_does_not_release_physical_job_or_preparation_again() {
    let directory = Directory::new();
    let store = directory.store(1);
    let mut block = Block::at(&store, Point::Job);
    let task = {
        let store = store.clone();
        tokio::spawn(async move { store.install(app(1).key(), app(1), None).await })
    };
    block.reached().await;
    // The 250 ms receipt budget expires while the physical job is still held.
    let installed = tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(installed.app().tools, app(1).tools);
    assert!(store.inner.local_profiles.state().running);
    assert_eq!(store.inner.preparation.available_permits(), 1);
    let current = store.prepared(&app(1).key()).await.unwrap().unwrap();
    assert!(Arc::ptr_eq(&current.app, installed.app()));
    block.release();
    idle(&store).await;
    assert_eq!(
        directory.cache().load(&app(1).target).unwrap().tools,
        app(1).tools
    );
}
