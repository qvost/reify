//! Dedicated anonymous renderer retention, separate from discovery and credentials.
use super::render_search_document_inner;
use reify_core::{
    ReifyError,
    tenant::{TenantContext, TenantId},
};
use reify_probe::{ChromiumLaunchOptions, RenderedDocument, process::BrowserPool};
use std::{
    num::NonZeroUsize,
    sync::{Arc, LazyLock},
    time::Duration,
};
use tokio::sync::{Mutex, OwnedSemaphorePermit, Semaphore};

static RETAINED: LazyLock<Arc<Semaphore>> = LazyLock::new(|| Arc::new(Semaphore::new(2)));

struct Entry {
    tenant: TenantId,
    pool: BrowserPool,
    _reservation: OwnedSemaphorePermit,
}

/// Builder-owned anonymous browser slots with fixed launch policy.
/// Two global pool reservations last until eviction or builder drop.
/// An active reaper retires browsers after 30 idle seconds. Physical reaping may
/// overlap replacement; the process registry separately bounds cleanup owners.
pub struct SearchRenderer {
    options: ChromiumLaunchOptions,
    slots: [Mutex<Option<Entry>>; 2],
}

impl SearchRenderer {
    /// Construct without launching a process or retaining any credential.
    pub fn new(options: ChromiumLaunchOptions) -> Self {
        Self {
            options,
            slots: std::array::from_fn(|_| Mutex::new(None)),
        }
    }

    /// Render using a fresh context, reusing a process only within this tenant.
    /// Busy slots never queue. Global rendering admission remains in the renderer.
    pub async fn render(
        &self,
        tenant: TenantContext,
        url: url::Url,
        html: Arc<str>,
        budget: Duration,
        enabled: bool,
    ) -> Result<Option<RenderedDocument>, ReifyError> {
        if !enabled {
            return Ok(None);
        }
        for slot in &self.slots {
            let Ok(mut slot) = slot.try_lock() else {
                continue;
            };
            if slot
                .as_ref()
                .is_some_and(|entry| &entry.tenant != tenant.namespace())
            {
                slot.take();
            }
            if slot.is_none()
                && let Ok(reservation) = RETAINED.clone().try_acquire_owned()
            {
                *slot = Some(Entry {
                    tenant: tenant.namespace().clone(),
                    pool: BrowserPool::new(
                        self.options.clone(),
                        NonZeroUsize::new(100).unwrap_or(NonZeroUsize::MIN),
                        Duration::from_secs(30),
                    ),
                    _reservation: reservation,
                });
            }
            let pool = slot.as_ref().map(|entry| &entry.pool);
            return render_search_document_inner(
                url,
                html,
                budget,
                enabled,
                self.options.clone(),
                pool,
            )
            .await;
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests;
