//! A reservation outlives its job as cooldown state; completion never adds a row.
use std::{collections::HashMap, time::Duration};
use tokio::time::Instant;

const MAX_AUTHORITIES: usize = 256;

enum Phase {
    Active,
    Cooling(Instant),
}

pub(super) struct AuthorityRegistry {
    entries: HashMap<String, Phase>,
    capacity: usize,
    cooldown: Duration,
}
impl AuthorityRegistry {
    pub(super) fn new(cooldown: Duration) -> Self {
        Self::bounded(MAX_AUTHORITIES, cooldown)
    }

    pub(super) fn bounded(capacity: usize, cooldown: Duration) -> Self {
        Self {
            entries: HashMap::new(),
            capacity,
            cooldown,
        }
    }

    pub(super) fn reserve(&mut self, authority: &str, now: Instant) -> bool {
        // Known active/cooling authorities need no scan or allocation. An
        // expired authority can reuse its own slot without changing occupancy.
        if let Some(phase) = self.entries.get_mut(authority) {
            return match phase {
                Phase::Active => false,
                Phase::Cooling(at) if now.saturating_duration_since(*at) < self.cooldown => false,
                Phase::Cooling(_) => {
                    *phase = Phase::Active;
                    true
                }
            };
        }
        self.entries.retain(|_, phase| match phase {
            Phase::Active => true,
            Phase::Cooling(at) => now.saturating_duration_since(*at) < self.cooldown,
        });
        if self.entries.len() >= self.capacity {
            return false;
        }
        self.entries.insert(authority.to_owned(), Phase::Active);
        true
    }

    pub(super) fn complete(&mut self, authority: &str, now: Instant) {
        if let Some(phase @ Phase::Active) = self.entries.get_mut(authority) {
            *phase = Phase::Cooling(now);
        }
    }
}

#[cfg(test)]
mod tests;
