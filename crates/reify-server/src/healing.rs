//! Bounded drift worker: queued -> rebuilding -> cooldown; failed builds retain old state.
use crate::{
    server::AppBuilder,
    store::{CachedApp, ServerStore},
};
use reify_core::{cache::CacheKey, mcp::ContentBlock};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, Weak},
    time::Duration,
};
use tokio::{sync::mpsc, task::JoinSet, time::Instant};
mod authority;
use authority::AuthorityRegistry;

/// Passive evidence of upstream authentication or endpoint/schema changes.
#[derive(Debug, Clone)]
pub enum DriftEvent {
    /// Authentication was rejected upstream.
    AuthDrift {
        /// Compiled application identity.
        key: CacheKey,
        /// Upstream status (401/403).
        status: u16,
    },
    /// Endpoint disappeared or explicitly rejected a schema/field.
    SchemaDrift {
        /// Compiled application identity.
        key: CacheKey,
        /// Upstream status (400/404).
        status: u16,
        /// Sanitized diagnostic category.
        reason: String,
    },
}
// Queue only routing/evidence. Public diagnostic Strings are not needed by the
// worker, and a queued observation must not retain obsolete credential graphs.
struct PendingRecovery {
    key: CacheKey,
    expected: Option<Weak<CachedApp>>,
}
impl From<DriftEvent> for PendingRecovery {
    fn from(event: DriftEvent) -> Self {
        Self {
            key: event.key(),
            expected: None,
        }
    }
}
impl PendingRecovery {
    fn observed(event: DriftEvent, generation: &Arc<CachedApp>) -> Self {
        Self {
            key: event.key(),
            expected: Some(Arc::downgrade(generation)),
        }
    }

    async fn current(&self, store: &ServerStore) -> Option<Arc<CachedApp>> {
        let expected = match &self.expected {
            Some(expected) => Some(expected.upgrade()?),
            None => None,
        };
        let current = store.current(&self.key).await?;
        if expected.is_some_and(|expected| !Arc::ptr_eq(&expected, &current)) {
            return None;
        }
        Some(current)
    }
}
impl DriftEvent {
    /// Target key for deduplication.
    pub fn key(&self) -> CacheKey {
        match self {
            Self::AuthDrift { key, .. } | Self::SchemaDrift { key, .. } => *key,
        }
    }
}
/// Classify drift without treating ordinary validation/business-rule 400s as drift.
pub fn detect(key: CacheKey, status: u16, content: &[ContentBlock]) -> Option<DriftEvent> {
    match status {
        401 | 403 => Some(DriftEvent::AuthDrift { key, status }),
        404 => Some(DriftEvent::SchemaDrift {
            key,
            status,
            reason: "endpoint not found".into(),
        }),
        400 => {
            let text = content
                .iter()
                .map(|block| match block {
                    ContentBlock::Text { text } => text.clone(),
                    ContentBlock::Json { json } => json.to_string(),
                    _ => String::new(),
                })
                .collect::<Vec<_>>()
                .join(" ")
                .to_ascii_lowercase();
            [
                "unknown field",
                "unrecognized field",
                "unexpected field",
                "unknown parameter",
                "unknown argument",
                "cannot query field",
                "schema mismatch",
                "schema validation",
                "missing required field",
            ]
            .iter()
            .any(|s| text.contains(s))
            .then(|| DriftEvent::SchemaDrift {
                key,
                status,
                reason: "upstream field/schema rejection".into(),
            })
        }
        _ => None,
    }
}
/// Lazy-started coordinator; constructing a server does not require a Tokio runtime.
#[derive(Clone)]
pub struct SelfHealingCoordinator {
    inner: Arc<Coordinator>,
}
struct Coordinator {
    sender: mpsc::Sender<PendingRecovery>,
    receiver: Mutex<Option<mpsc::Receiver<PendingRecovery>>>,
    store: ServerStore,
    builder: Arc<dyn AppBuilder>,
    cooldown: Duration,
    task: Mutex<Option<tokio::task::AbortHandle>>,
}
impl SelfHealingCoordinator {
    /// Create a 64-event queue and a canonical-authority cooldown.
    pub fn new(store: ServerStore, builder: Arc<dyn AppBuilder>, cooldown: Duration) -> Self {
        let (sender, receiver) = mpsc::channel(64);
        Self {
            inner: Arc::new(Coordinator {
                sender,
                receiver: Mutex::new(Some(receiver)),
                store,
                builder,
                cooldown,
                task: Mutex::new(None),
            }),
        }
    }
    /// Queue manual recovery of the generation current at dequeue. For a failure
    /// observed against a specific request snapshot, use `submit_observed`.
    /// False means no runtime, poisoned startup state, or a full/closed queue.
    /// A later invocation may retry ordinary queue pressure.
    /// True means queued, not a guaranteed rebuild: active/cooling authorities
    /// and excess authority reservations are coalesced/dropped by the worker.
    pub fn submit(&self, event: DriftEvent) -> bool {
        self.enqueue(event.into())
    }
    /// Queue recovery only if the observed generation is still installed when
    /// dequeued. Weak evidence does not retain obsolete app/auth graphs. True
    /// means queued, not guaranteed recovery; stale evidence is discarded before
    /// authority admission or builder entry. Return policy matches `submit`.
    pub fn submit_observed(&self, event: DriftEvent, generation: &Arc<CachedApp>) -> bool {
        self.enqueue(PendingRecovery::observed(event, generation))
    }

    fn enqueue(&self, pending: PendingRecovery) -> bool {
        if tokio::runtime::Handle::try_current().is_err() {
            return false;
        }
        let Ok(mut receiver) = self.inner.receiver.lock() else {
            return false;
        };
        if receiver.is_some() {
            // Acquire the cleanup owner before consuming the only receiver.
            // Poisoned startup state rejects admission rather than spawning
            // an unowned worker or panicking during a request.
            let Ok(mut owner) = self.inner.task.lock() else {
                return false;
            };
            let Some(receiver) = receiver.take() else {
                return false;
            };
            let store = self.inner.store.clone();
            let builder = self.inner.builder.clone();
            let cooldown = self.inner.cooldown;
            let task = tokio::spawn(worker(
                receiver,
                store,
                builder,
                AuthorityRegistry::new(cooldown),
            ));
            *owner = Some(task.abort_handle());
        }
        self.inner.sender.try_send(pending).is_ok()
    }
}
async fn worker(
    mut receiver: mpsc::Receiver<PendingRecovery>,
    store: ServerStore,
    builder: Arc<dyn AppBuilder>,
    mut authorities: AuthorityRegistry,
) {
    let mut jobs = JoinSet::new();
    let mut identities: HashMap<tokio::task::Id, (CacheKey, String)> = HashMap::new();
    loop {
        tokio::select! {
            event = receiver.recv(), if jobs.len() < 2 => {
                let Some(event) = event else { break; }; let key = event.key;
                if identities.values().any(|(active,_)| *active == key) { continue; }
                let Some(previous) = event.current(&store).await else { continue; };
                let domain = authority(&previous.target);
                if !authorities.reserve(&domain, Instant::now()) { continue; }
                let builder = builder.clone(); let store = store.clone();
                let job = jobs.spawn(async move {
                    // The deadline covers validation, bounded preparation and
                    // publication too. Actual blocking work retains its own slot
                    // after cancellation; it cannot publish without this future.
                    let _ = tokio::time::timeout(Duration::from_secs(45), async {
                        if !store.invalidate_local_if_current(key, &previous).await { return; }
                        if let Ok(updated) = builder.build_live(previous.target.clone()).await
                            && updated.valid_for(key) {
                            let _ = store.replace_if_current(key,&previous,updated).await;
                        }
                    }).await;
                });
                identities.insert(job.id(),(key,domain));
            }
            Some(done) = jobs.join_next_with_id(), if !jobs.is_empty() => {
                let id = match &done { Ok((id,_)) => *id, Err(error) => error.id() };
                if let Some((_,domain)) = identities.remove(&id) { authorities.complete(&domain,Instant::now()); }
            }
        }
    }
    jobs.abort_all();
}

fn authority(target: &reify_core::domain::Target) -> String {
    format!(
        "{}:{:?}",
        target.url.host_str().unwrap_or(""),
        target.url.port()
    )
}

impl Drop for Coordinator {
    fn drop(&mut self) {
        // Even poisoned state must abort an installed worker during cleanup.
        if let Some(task) = self
            .task
            .get_mut()
            .unwrap_or_else(|error| error.into_inner())
            .take()
        {
            task.abort();
        }
    }
}

#[cfg(test)]
mod tests;
