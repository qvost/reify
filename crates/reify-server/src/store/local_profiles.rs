//! Ordered optional disk work. The store records intents while publishing; one
//! admitted blocking drainer owns them independently of their callers.
use super::{PreparedCandidate, StoreInner, StoredApp, contains_credentials, load_local_profile};
use reify_core::{cache::CacheKey, domain::Target, profiles::local::LocalProfileCache};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, MutexGuard, Weak},
    time::Duration,
};
use tokio::sync::oneshot;

const MAX_PENDING: usize = 64;
pub(super) const RECEIPT_BUDGET: Duration = Duration::from_millis(250);
pub(super) type Receipt = oneshot::Receiver<()>;

pub(super) struct RestorationGuard<'a>(MutexGuard<'a, State>);
impl RestorationGuard<'_> {
    pub(super) fn committed(mut self) {
        self.0.advance();
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Fence {
    epoch: u64,
    revision: u64,
}

pub(super) struct LocalProfiles {
    state: Mutex<State>,
}
struct State {
    cache: Option<LocalProfileCache>,
    fence: Fence,
    uncertain: bool,
    // Claimed before spawn_blocking, including time queued in Tokio's pool.
    running: bool,
    pending: VecDeque<Intent>,
    #[cfg(test)]
    pause: Option<tests::Pause>,
    #[cfg(test)]
    loaded: Option<Weak<StoredApp>>,
}
struct Intent {
    cache: LocalProfileCache,
    fence: Fence,
    work: Work,
}
enum Work {
    Record {
        key: CacheKey,
        generation: Option<Weak<StoredApp>>,
        superseded: Option<CacheKey>,
        completed: oneshot::Sender<()>,
    },
    Load {
        target: Target,
        completed: oneshot::Sender<Option<PreparedCandidate>>,
    },
}
impl Default for LocalProfiles {
    fn default() -> Self {
        Self {
            state: Mutex::new(State {
                cache: None,
                fence: Fence {
                    epoch: 0,
                    revision: 0,
                },
                uncertain: false,
                running: false,
                pending: VecDeque::new(),
                #[cfg(test)]
                pause: None,
                #[cfg(test)]
                loaded: None,
            }),
        }
    }
}
impl State {
    fn advance(&mut self) {
        if let Some(revision) = self.fence.revision.checked_add(1) {
            self.fence.revision = revision;
        } else {
            self.uncertain = true;
        }
    }
}
impl LocalProfiles {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|error| {
            let mut state = error.into_inner();
            state.uncertain = true;
            state
        })
    }

    pub(super) fn configure(&self, cache: Option<LocalProfileCache>) {
        let mut state = self.state();
        // Changing even to the same directory cannot forget unresolved work.
        // Keep its owner, queue and uncertainty for this entire store lifetime.
        if state.running {
            state.uncertain = true;
        }
        if let Some(epoch) = state.fence.epoch.checked_add(1) {
            state.fence.epoch = epoch;
        } else {
            state.uncertain = true;
        }
        state.advance();
        state.cache = cache;
    }

    pub(super) fn changed(&self) {
        self.state().advance();
    }

    pub(super) fn valid(&self, fence: Fence) -> bool {
        let state = self.state();
        !state.uncertain && state.cache.is_some() && state.fence == fence
    }

    pub(super) fn fence(&self, fence: Fence) -> Option<RestorationGuard<'_>> {
        let state = self.state();
        (!state.uncertain && state.cache.is_some() && state.fence == fence)
            .then_some(RestorationGuard(state))
    }

    fn uncertain(&self) {
        self.state().uncertain = true;
    }

    pub(super) fn record(
        self: &Arc<Self>,
        store: &Arc<StoreInner>,
        key: CacheKey,
        generation: Option<&Arc<StoredApp>>,
        superseded: Option<CacheKey>,
    ) -> Option<Receipt> {
        let mut state = self.state();
        state.advance();
        let cache = state.cache.clone()?;
        let (completed, receipt) = oneshot::channel();
        let intent = Intent {
            cache,
            fence: state.fence,
            work: Work::Record {
                key,
                generation: generation.map(Arc::downgrade),
                superseded,
                completed,
            },
        };
        self.enqueue(store, state, intent).then_some(receipt)
    }

    // Called under the same publication mutex as record. Only the executing
    // load acquires preparation admission, never loads waiting in this FIFO.
    pub(super) fn restore(
        self: &Arc<Self>,
        store: &Arc<StoreInner>,
        target: Target,
    ) -> Option<(Fence, oneshot::Receiver<Option<PreparedCandidate>>)> {
        let state = self.state();
        if state.uncertain {
            return None;
        }
        let cache = state.cache.clone()?;
        let fence = state.fence;
        let (completed, receipt) = oneshot::channel();
        let intent = Intent {
            cache,
            fence,
            work: Work::Load { target, completed },
        };
        self.enqueue(store, state, intent)
            .then_some((fence, receipt))
    }

    fn enqueue(
        self: &Arc<Self>,
        store: &Arc<StoreInner>,
        mut state: MutexGuard<'_, State>,
        intent: Intent,
    ) -> bool {
        if state.pending.len() == MAX_PENDING {
            state.uncertain = true;
            return false;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            state.uncertain = true;
            return false;
        };
        state.pending.push_back(intent);
        let drainer = if !state.running {
            state.running = true;
            // This is the physical admission claim. No per-call blocking jobs
            // or permit waiters can be submitted while it remains owned.
            Some(Drainer {
                owner: self.clone(),
                armed: true,
            })
        } else {
            None
        };
        drop(state);
        if let Some(drainer) = drainer {
            let store = Arc::downgrade(store);
            runtime.spawn_blocking(move || drainer.run(store));
        }
        true
    }

    fn selected(
        &self,
        store: &StoreInner,
        intent: &Intent,
        key: CacheKey,
        entry: &Arc<StoredApp>,
    ) -> bool {
        if self.state().fence.epoch != intent.fence.epoch {
            return false;
        }
        store
            .entries
            .blocking_read()
            .get(&key)
            .is_some_and(|current| Arc::ptr_eq(current, entry))
    }

    fn record_disk(
        &self,
        store: Option<&StoreInner>,
        intent: &Intent,
        key: CacheKey,
        generation: &Option<Weak<StoredApp>>,
        superseded: Option<CacheKey>,
    ) -> std::io::Result<()> {
        if let Some(key) = superseded {
            intent.cache.invalidate_checked(key)?;
        }
        let entry = generation.as_ref().and_then(Weak::upgrade);
        let entry = entry.filter(|entry| {
            store.is_some_and(|store| self.selected(store, intent, key, entry))
                && !entry.app().remaining().is_zero()
                && entry.app().valid_for(key)
                && !contains_credentials(entry.app())
                && entry.prepared.as_ref().is_ok_and(|prepared| {
                    prepared.renderers.iter().all(Result::is_ok)
                        && prepared.mirrors.iter().all(Result::is_ok)
                })
        });
        let Some(entry) = entry else {
            // A retained Arc is not necessarily current. Even an expired Weak
            // must erase an older disk row rather than silently skip the intent.
            return intent.cache.invalidate_checked(key);
        };
        #[cfg(test)]
        self.pause(tests::Point::BeforeWrite);
        let app = entry.app();
        intent
            .cache
            .replace_checked(key, &app.target, &app.tools, app.remaining())?;
        #[cfg(test)]
        self.pause(tests::Point::AfterWrite);
        if !store.is_some_and(|store| self.selected(store, intent, key, &entry)) {
            intent.cache.invalidate_checked(key)?;
        }
        Ok(())
    }

    fn load_disk(
        &self,
        store: &StoreInner,
        intent: &Intent,
        target: &Target,
    ) -> Option<PreparedCandidate> {
        if !self.valid(intent.fence) {
            return None;
        }
        let permit = store.preparation.clone().try_acquire_owned().ok()?;
        #[cfg(test)]
        self.pause(tests::Point::BeforeLoad);
        match load_local_profile(&intent.cache, target.clone()) {
            Ok(entry) => {
                #[cfg(test)]
                {
                    self.state().loaded = entry.as_ref().map(Arc::downgrade);
                    self.pause(tests::Point::AfterLoad);
                }
                entry.map(|entry| PreparedCandidate {
                    entry,
                    _permit: permit,
                })
            }
            Err(_) => {
                self.uncertain();
                None
            }
        }
    }
}

// The guard is moved into the submitted closure. Even a queued job owns the
// claim after its awaiter disappears. Unwinding disables restoration and clears
// only lightweight pending work; ordinary memory operations remain available.
struct Drainer {
    owner: Arc<LocalProfiles>,
    armed: bool,
}
impl Drainer {
    fn run(mut self, store: Weak<StoreInner>) {
        loop {
            let intent = {
                let mut state = self.owner.state();
                match state.pending.pop_front() {
                    Some(intent) => intent,
                    None => {
                        state.running = false;
                        self.armed = false;
                        return;
                    }
                }
            };
            #[cfg(test)]
            self.owner.pause(tests::Point::Job);
            let store = store.upgrade();
            match &intent.work {
                Work::Record {
                    key,
                    generation,
                    superseded,
                    ..
                } => {
                    if self
                        .owner
                        .record_disk(store.as_deref(), &intent, *key, generation, *superseded)
                        .is_err()
                    {
                        self.owner.uncertain();
                    }
                }
                Work::Load { target, completed } if !completed.is_closed() => {
                    let candidate = store
                        .as_ref()
                        .and_then(|store| self.owner.load_disk(store, &intent, target));
                    if let Work::Load { completed, .. } = intent.work {
                        let _ = completed.send(candidate);
                    }
                    continue;
                }
                Work::Load { .. } => continue,
            }
            if let Work::Record { completed, .. } = intent.work {
                let _ = completed.send(());
            }
        }
    }
}
impl Drop for Drainer {
    fn drop(&mut self) {
        if self.armed {
            let mut state = self.owner.state();
            state.uncertain = true;
            state.pending.clear();
            state.running = false;
        }
    }
}

#[cfg(test)]
mod tests;
