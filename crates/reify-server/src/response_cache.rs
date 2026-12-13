//! Bounded concurrent TinyLFU storage of immutable upstream representations.
use bytes::Bytes;
use http::HeaderMap;
use moka::sync::Cache;
use reify_core::cache::http::HttpCachePolicy;
use std::{
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, Semaphore, SemaphorePermit};

mod headers;
pub(crate) use headers::{cache_policy, revalidated_headers};

pub(crate) type Key = (u64, bool, String);
pub(crate) struct Entry {
    pub bytes: Bytes,
    pub headers: HeaderMap,
    pub policy: HttpCachePolicy,
    pub stored: Instant,
    document_text: OnceLock<Box<str>>,
    refreshing: AtomicBool,
    validation: Mutex<()>,
    participants: Semaphore,
    #[cfg(test)]
    validation_body_started: AtomicBool,
}
impl Entry {
    pub fn new(bytes: Bytes, headers: HeaderMap, policy: HttpCachePolicy) -> Self {
        Self {
            bytes,
            headers,
            policy,
            stored: Instant::now(),
            document_text: OnceLock::new(),
            refreshing: AtomicBool::new(false),
            validation: Mutex::new(()),
            participants: Semaphore::new(8),
            #[cfg(test)]
            validation_body_started: AtomicBool::new(false),
        }
    }
    // Moka weighs entries only on insertion. Reserve the maximum retained text
    // up front, including room for the untrusted-content markers on small pages.
    fn document_budget(&self) -> usize {
        (self.bytes.len() + 64).min(64 * 1024)
    }
    pub fn document_text(&self) -> Option<&str> {
        self.document_text.get().map(AsRef::as_ref)
    }
    pub fn remember_document(&self, text: &str) {
        if text.len() <= self.document_budget() {
            self.document_text.get_or_init(|| text.into());
        }
    }
    pub fn begin_refresh(self: &Arc<Self>) -> Option<RefreshGuard> {
        self.refreshing
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| RefreshGuard(Arc::clone(self)))
    }
    pub async fn validation_lock(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.validation.lock().await
    }
    #[cfg(test)]
    pub fn validation_participants(&self) -> usize {
        8 - self.participants.available_permits()
    }
    #[cfg(test)]
    pub fn mark_validation_body(&self) {
        self.validation_body_started.store(true, Ordering::Release);
    }
    #[cfg(test)]
    pub fn validation_body_started(&self) -> bool {
        self.validation_body_started.load(Ordering::Acquire)
    }
}
// Both permits are acquired without queuing, before joining the async gate.
pub(crate) struct ValidationPermit<'a> {
    _proxy: SemaphorePermit<'a>,
    _entry: SemaphorePermit<'a>,
}
pub(crate) struct RefreshGuard(Arc<Entry>);
impl Drop for RefreshGuard {
    fn drop(&mut self) {
        self.0.refreshing.store(false, Ordering::Release);
    }
}
#[derive(Clone)]
pub(crate) struct ResponseCache {
    entries: Cache<Key, Arc<Entry>>,
    generation: Arc<AtomicU64>,
    validation_slots: Arc<Semaphore>,
}
impl ResponseCache {
    pub fn new() -> Self {
        Self {
            entries: Cache::builder()
                .max_capacity(64 * 1024 * 1024)
                .weigher(|key: &Key, entry: &Arc<Entry>| {
                    let headers: usize = entry
                        .headers
                        .iter()
                        .map(|(k, v)| k.as_str().len() + v.len() + 64)
                        .sum();
                    let document = if key.1 { entry.document_budget() } else { 0 };
                    (entry.bytes.len()
                        + document
                        + headers
                        + key.2.len()
                        + 512
                        + std::mem::size_of::<Mutex<()>>()
                        + std::mem::size_of::<Semaphore>())
                    .min(u32::MAX as usize) as u32
                })
                .time_to_live(Duration::from_secs(86_400))
                .build(),
            generation: Arc::new(AtomicU64::new(0)),
            validation_slots: Arc::new(Semaphore::new(256)),
        }
    }
    pub fn key(&self, document: bool, url: &str) -> Key {
        (
            self.generation.load(Ordering::Acquire),
            document,
            url.to_owned(),
        )
    }
    pub fn get(&self, key: &Key) -> Option<Arc<Entry>> {
        self.entries.get(key)
    }
    pub fn begin_validation<'a>(&'a self, entry: &'a Entry) -> Option<ValidationPermit<'a>> {
        let proxy = self.validation_slots.try_acquire().ok()?;
        let entry = entry.participants.try_acquire().ok()?;
        Some(ValidationPermit {
            _proxy: proxy,
            _entry: entry,
        })
    }
    pub fn insert(&self, key: Key, entry: Arc<Entry>) {
        // A mutation invalidates requests which began before it completed too.
        if key.0 == self.generation.load(Ordering::Acquire)
            && headers::within_limits(&entry.headers)
        {
            self.entries.insert(key, entry);
        }
    }
    pub fn remove(&self, key: &Key) {
        self.entries.invalidate(key);
    }
    pub fn invalidate_all(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.entries.invalidate_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn refresh_guard_is_single_flight_and_cancellation_safe() {
        let entry = Arc::new(Entry::new(
            Bytes::new(),
            HeaderMap::new(),
            HttpCachePolicy {
                max_age: Duration::ZERO,
                stale_while_revalidate: Duration::ZERO,
                initial_age: Duration::ZERO,
            },
        ));
        let guard = entry.begin_refresh().unwrap();
        assert!(entry.begin_refresh().is_none());
        drop(guard);
        assert!(entry.begin_refresh().is_some());
    }
    #[test]
    fn mutations_fence_inflight_cache_fills() {
        let cache = ResponseCache::new();
        let key = cache.key(false, "http://localhost/");
        let entry = Arc::new(Entry::new(
            Bytes::new(),
            HeaderMap::new(),
            HttpCachePolicy {
                max_age: Duration::ZERO,
                stale_while_revalidate: Duration::ZERO,
                initial_age: Duration::ZERO,
            },
        ));
        cache.invalidate_all();
        cache.insert(key.clone(), entry);
        assert!(cache.get(&key).is_none());
    }
    #[test]
    fn metadata_admission_covers_all_insertions_and_preserves_a_valid_incumbent() {
        let cache = ResponseCache::new();
        let key = cache.key(false, "http://localhost/");
        let policy = HttpCachePolicy {
            max_age: Duration::from_secs(60),
            stale_while_revalidate: Duration::ZERO,
            initial_age: Duration::ZERO,
        };
        let incumbent = Arc::new(Entry::new(
            Bytes::from_static(b"valid"),
            HeaderMap::new(),
            policy,
        ));
        cache.insert(key.clone(), Arc::clone(&incumbent));
        let mut too_many_bytes = HeaderMap::new();
        too_many_bytes.insert(
            "x",
            http::HeaderValue::from_bytes(&vec![b'a'; 65_536]).unwrap(),
        );
        let mut too_many_fields = HeaderMap::new();
        for _ in 0..129 {
            too_many_fields.append("x", http::HeaderValue::from_static("v"));
        }
        for headers in [too_many_bytes, too_many_fields] {
            cache.insert(
                key.clone(),
                Arc::new(Entry::new(
                    Bytes::from_static(b"excess"),
                    headers.clone(),
                    policy,
                )),
            );
            assert!(Arc::ptr_eq(&cache.get(&key).unwrap(), &incumbent));
            let new_key = cache.key(false, "http://localhost/other");
            cache.insert(
                new_key.clone(),
                Arc::new(Entry::new(Bytes::new(), headers, policy)),
            );
            assert!(cache.get(&new_key).is_none());
        }
    }
    #[test]
    #[ignore = "release-only microbenchmark; run scripts/verify-roadmap.sh"]
    fn benchmark_warm_lookup() {
        use std::hint::black_box;
        let cache = ResponseCache::new();
        let key = cache.key(false, "https://fixture.invalid/api/items?page=1");
        cache.insert(
            key.clone(),
            Arc::new(Entry::new(
                Bytes::from(vec![b'x'; 4096]),
                HeaderMap::new(),
                HttpCachePolicy {
                    max_age: Duration::from_secs(60),
                    stale_while_revalidate: Duration::from_secs(30),
                    initial_age: Duration::ZERO,
                },
            )),
        );
        let iterations = 1_000_000u32;
        for _ in 0..10_000 {
            black_box(cache.get(black_box(&key)).unwrap());
        }
        let mut samples = Vec::with_capacity(25);
        for _ in 0..25 {
            let start = Instant::now();
            for _ in 0..iterations / 25 {
                let entry = cache.get(black_box(&key)).unwrap();
                black_box(entry.policy.remaining(entry.stored.elapsed()));
                black_box(entry.bytes.clone());
            }
            samples.push(start.elapsed().as_nanos() as f64 / f64::from(iterations / 25));
        }
        samples.sort_by(f64::total_cmp);
        println!(
            "response_cache_warm_lookup batch_mean_ns_p50={:.1} batch_mean_ns_p96={:.1} iterations={iterations} payload_bytes=4096 errors=0 scope=precomputed_key_lookup_arc_bytes_clone_freshness excludes=schema_rendering_http_json_document_extraction",
            samples[12], samples[23]
        );
    }
}
