//! Runtime-independent ownership from queued launch through completed cleanup.
use crate::failure;
use reify_core::ReifyError;
use std::{
    sync::{Arc, Condvar, Mutex},
    time::{Duration, Instant},
};

pub(super) struct Registry {
    state: Mutex<State>,
    completed: Condvar,
    capacity: usize,
}

#[derive(Default)]
struct State {
    active: usize,
    quarantined: usize,
}

impl Registry {
    pub(super) fn new(capacity: usize) -> Self {
        Self {
            state: Mutex::new(State::default()),
            completed: Condvar::new(),
            capacity,
        }
    }

    pub(super) fn reserve(self: &Arc<Self>) -> Result<Lease, ReifyError> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| failure("Chromium admission", "state unavailable"))?;
        if state.active.saturating_add(state.quarantined) >= self.capacity {
            return Err(ReifyError::CapacityExceeded(
                "managed Chromium startup/reaping",
            ));
        }
        state.active += 1;
        Ok(Lease {
            registry: self.clone(),
            quarantined: false,
        })
    }

    pub(super) fn wait(&self, timeout: Duration) -> Result<(), ReifyError> {
        let state = self
            .state
            .lock()
            .map_err(|_| failure("Chromium cleanup", "state unavailable"))?;
        if state.active != 0
            && state.quarantined == 0
            && Instant::now().checked_add(timeout).is_none()
        {
            return Err(failure("Chromium cleanup", "unsupported wait duration"));
        }
        let (state, _) = self
            .completed
            .wait_timeout_while(state, timeout, |state| {
                state.active != 0 && state.quarantined == 0
            })
            .map_err(|_| failure("Chromium cleanup", "state unavailable"))?;
        if state.quarantined != 0 {
            return Err(failure(
                "Chromium cleanup",
                "failed cleanup quarantined browser admission",
            ));
        }
        if state.active != 0 {
            return Err(failure(
                "Chromium cleanup",
                "managed browser startup or cleanup did not finish",
            ));
        }
        Ok(())
    }
}

// Deliberately not Clone: one reservation follows one launch, child and reaper.
pub(super) struct Lease {
    registry: Arc<Registry>,
    quarantined: bool,
}

impl Lease {
    pub(super) fn quarantine(&mut self) {
        self.quarantined = true;
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let completed = {
            // Poison rejects new work/waits, but cleanup must still release its
            // existing owner and notify waiters without a second panic.
            let mut state = self
                .registry
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            state.active = state.active.saturating_sub(1);
            state.quarantined = state
                .quarantined
                .saturating_add(usize::from(self.quarantined));
            state.active == 0 || state.quarantined != 0
        };
        if completed {
            self.registry.completed.notify_all();
        }
    }
}

#[cfg(test)]
mod tests;
