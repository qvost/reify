//! Ticket-scoped peer settings; never share resumption across logical origins.
use rustls::{
    NamedGroup,
    client::{ClientSessionStore, Tls12ClientSessionValue, Tls13ClientSessionValue},
    pki_types::ServerName,
};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, OnceLock, Weak},
};
use tokio::sync::Notify;

const IDS: [u64; 7] = [1, 6, 7, 8, 0x33, 0x2b603742, 0x2b603743];
const DEFAULTS: [u64; 7] = [0, (1 << 62) - 1, 0, 0, 0, 0, 0];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Settings([Option<u64>; 7]);
impl Settings {
    pub(crate) fn header_limit(self) -> u64 {
        self.0[1].unwrap_or(DEFAULTS[1])
    }
    pub(crate) fn compatible(self, previous: Self) -> bool {
        self.0
            .iter()
            .zip(previous.0)
            .enumerate()
            .all(|(i, (new, old))| {
                let old_value = old.unwrap_or(DEFAULTS[i]);
                !(old_value != DEFAULTS[i] && new.is_none())
                    && new.unwrap_or(DEFAULTS[i]) >= old_value
            })
    }
}

#[derive(Debug, Default)]
pub(crate) struct Peer {
    pub(crate) settings: OnceLock<Settings>,
    pub(crate) changed: Notify,
    owner: Weak<Sessions>,
}
impl Peer {
    pub(crate) async fn get(&self) -> Settings {
        loop {
            let notified = self.changed.notified();
            if let Some(settings) = self.settings.get() {
                return *settings;
            }
            notified.await;
        }
    }
}

/// The wire observer is bounded independently of unknown peer settings.
#[derive(Default)]
pub(crate) struct Observer {
    prefix: Vec<u8>,
    done: bool,
}
impl Observer {
    pub(crate) fn data(&mut self, bytes: &[u8], peer: &Peer) -> Result<(), ()> {
        if self.done {
            return Ok(());
        }
        // Only the first control SETTINGS frame is retained, never body data.
        let count = bytes.len().min(4112usize.saturating_sub(self.prefix.len()));
        self.prefix.extend_from_slice(&bytes[..count]);
        let Some((kind, start)) = varint(&self.prefix) else {
            return Ok(());
        };
        if kind != 0 {
            self.done = true;
            self.prefix.clear();
            return Ok(());
        }
        let Some((frame, used)) = varint(&self.prefix[start..]) else {
            return Ok(());
        };
        if frame != 4 {
            return Err(());
        }
        let start = start + used;
        let Some((length, used)) = varint(&self.prefix[start..]) else {
            return Ok(());
        };
        if length > 4096 {
            return Err(());
        }
        let start = start + used;
        let end = start + length as usize;
        if self.prefix.len() < end {
            return Ok(());
        }
        let mut fields = &self.prefix[start..end];
        let mut settings = Settings::default();
        let mut seen = [0u64; 64];
        let mut count = 0;
        while !fields.is_empty() {
            let (id, n) = varint(fields).ok_or(())?;
            fields = &fields[n..];
            let (value, n) = varint(fields).ok_or(())?;
            fields = &fields[n..];
            if count == seen.len() || seen[..count].contains(&id) {
                return Err(());
            }
            seen[count] = id;
            count += 1;
            if matches!(id, 2..=5) || matches!(id, 8 | 0x33 | 0x2b603742) && value > 1 {
                return Err(());
            }
            if let Some(i) = IDS.iter().position(|candidate| *candidate == id) {
                settings.0[i] = Some(value);
            }
        }
        if peer.settings.set(settings).is_err() {
            return Err(());
        }
        if let Some(owner) = peer.owner.upgrade() {
            owner.publish();
        }
        peer.changed.notify_waiters();
        self.done = true;
        self.prefix.clear();
        Ok(())
    }
}
fn varint(bytes: &[u8]) -> Option<(u64, usize)> {
    let length = 1usize << (bytes.first()? >> 6);
    let bytes = bytes.get(..length)?;
    let value = bytes
        .iter()
        .skip(1)
        .fold(u64::from(bytes[0] & 0x3f), |n, b| (n << 8) | u64::from(*b));
    Some((value, length))
}

struct Ticket {
    value: Tls13ClientSessionValue,
    peer: Arc<Peer>,
}
#[derive(Default)]
pub(crate) struct Vault {
    tickets: Mutex<VecDeque<Ticket>>,
    group: Mutex<Option<NamedGroup>>,
    #[cfg(test)]
    changed: Notify,
    #[cfg(test)]
    pub(crate) takes: std::sync::atomic::AtomicUsize,
}
#[cfg(test)]
impl Vault {
    pub(crate) async fn ready_ticket(&self) {
        loop {
            let changed = self.changed.notified();
            let peer = self
                .tickets
                .lock()
                .ok()
                .and_then(|tickets| tickets.back().map(|ticket| ticket.peer.clone()));
            if let Some(peer) = peer {
                peer.get().await;
                return;
            }
            changed.await;
        }
    }
}
impl std::fmt::Debug for Vault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("OriginTickets(..)")
    }
}

/// One store per connection associates tickets with that connection's SETTINGS.
#[derive(Debug)]
pub(crate) struct Sessions {
    pub(crate) vault: Arc<Vault>,
    pub(crate) peer: Arc<Peer>,
    pub(crate) resumed: OnceLock<Settings>,
    take_tickets: bool,
    provisional: Mutex<Provisional>,
    #[cfg(test)]
    received: std::sync::atomic::AtomicUsize,
    #[cfg(test)]
    issued: Notify,
}
#[derive(Default)]
struct Provisional {
    selected: bool,
    tickets: VecDeque<Tls13ClientSessionValue>,
}
impl std::fmt::Debug for Provisional {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Provisional")
            .field("selected", &self.selected)
            .field("tickets", &self.tickets.len())
            .finish()
    }
}
impl Sessions {
    pub(crate) fn new(vault: Arc<Vault>, take_tickets: bool) -> Arc<Self> {
        Arc::new_cyclic(|owner| Self {
            vault,
            peer: Arc::new(Peer {
                owner: owner.clone(),
                ..Peer::default()
            }),
            resumed: OnceLock::new(),
            take_tickets,
            provisional: Mutex::new(Provisional::default()),
            #[cfg(test)]
            received: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(test)]
            issued: Notify::new(),
        })
    }
    // Only a successfully confirmed/compatible connection may publish tickets.
    pub(crate) fn select(&self) {
        if let Ok(mut provisional) = self.provisional.lock() {
            provisional.selected = true;
            self.publish_locked(&mut provisional);
        }
    }
    fn publish(&self) {
        if let Ok(mut provisional) = self.provisional.lock() {
            self.publish_locked(&mut provisional);
        }
    }
    fn publish_locked(&self, provisional: &mut Provisional) {
        if !provisional.selected || self.peer.settings.get().is_none() {
            return;
        }
        if let Ok(mut tickets) = self.vault.tickets.lock() {
            for value in provisional.tickets.drain(..) {
                if tickets.len() == 2 {
                    tickets.pop_front();
                }
                tickets.push_back(Ticket {
                    value,
                    peer: self.peer.clone(),
                });
            }
            #[cfg(test)]
            self.vault.changed.notify_waiters();
        }
    }
    #[cfg(test)]
    pub(crate) async fn received_tickets(&self, minimum: usize) {
        loop {
            let issued = self.issued.notified();
            if self.received.load(std::sync::atomic::Ordering::Relaxed) >= minimum {
                return;
            }
            issued.await;
        }
    }
}
impl ClientSessionStore for Sessions {
    fn set_kx_hint(&self, _: ServerName<'static>, group: NamedGroup) {
        if let Ok(mut hint) = self.vault.group.lock() {
            *hint = Some(group);
        }
    }
    fn kx_hint(&self, _: &ServerName<'_>) -> Option<NamedGroup> {
        *self.vault.group.lock().ok()?
    }
    fn set_tls12_session(&self, _: ServerName<'static>, _: Tls12ClientSessionValue) {}
    fn tls12_session(&self, _: &ServerName<'_>) -> Option<Tls12ClientSessionValue> {
        None
    }
    fn remove_tls12_session(&self, _: &ServerName<'static>) {}
    fn insert_tls13_ticket(&self, _: ServerName<'static>, value: Tls13ClientSessionValue) {
        // Unselected raw handshakes never write the origin vault. Selection,
        // SETTINGS and ticket arrival may occur in any order under this lock.
        if let Ok(mut provisional) = self.provisional.lock() {
            if provisional.tickets.len() == 2 {
                provisional.tickets.pop_front();
            }
            provisional.tickets.push_back(value);
            self.publish_locked(&mut provisional);
        }
        #[cfg(test)]
        {
            self.received
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            self.issued.notify_waiters();
        }
    }
    fn take_tls13_ticket(&self, _: &ServerName<'static>) -> Option<Tls13ClientSessionValue> {
        if !self.take_tickets {
            return None;
        }
        let mut tickets = self.vault.tickets.lock().ok()?;
        while let Some(ticket) = tickets.pop_back() {
            if let Some(settings) = ticket.peer.settings.get() {
                self.resumed.set(*settings).ok()?;
                #[cfg(test)]
                self.vault
                    .takes
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                return Some(ticket.value);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_retained_settings_observer_cannot_keep_its_ticket_store_or_vault_alive() {
        let vault = Arc::<Vault>::default();
        let weak_vault = Arc::downgrade(&vault);
        let sessions = Sessions::new(vault, true);
        let weak_store = Arc::downgrade(&sessions);
        let peer = sessions.peer.clone();
        drop(sessions);
        assert!(weak_store.upgrade().is_none());
        assert!(weak_vault.upgrade().is_none());
        assert!(peer.owner.upgrade().is_none());
    }
    #[test]
    fn fragmented_settings_and_early_compatibility() {
        let peer = Peer::default();
        let mut observer = Observer::default();
        for byte in [0, 4, 5, 6, 64, 100, 7] {
            observer.data(&[byte], &peer).unwrap();
        }
        assert!(peer.settings.get().is_none());
        observer.data(&[0], &peer).unwrap();
        let previous = *peer.settings.get().unwrap();
        assert_eq!(previous.header_limit(), 100);
        assert!(previous.compatible(previous));
        assert!(!Settings::default().compatible(previous));
        assert!(!Settings([None, Some(99), Some(0), None, None, None, None]).compatible(previous));
    }
    #[test]
    fn malformed_duplicate_and_oversized_settings_are_rejected() {
        for frame in [
            &[0, 4, 4, 6, 1, 6, 1][..],
            &[0, 4, 1, 6],
            &[0, 4, 0x50, 1],
            &[0, 1, 0],
        ] {
            assert!(Observer::default().data(frame, &Peer::default()).is_err());
        }
        assert!(
            Observer::default()
                .data(&[2, 255, 255], &Peer::default())
                .is_ok()
        );
    }
}
