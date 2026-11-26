//! Bounded, unrequested QUIC selection. Only this module may start connections.
use super::{DialError, Fresh, dial_error};
use crate::{
    MAX_ACTIVE, MAX_ORIGINS, Network, dns, failure,
    settings::{Sessions, Vault},
};
use futures_util::{FutureExt, StreamExt, stream::FuturesUnordered};
use std::{
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::time::{Instant, sleep_until, timeout_at};

const MAX_NATIVE: usize = MAX_ORIGINS + MAX_ACTIVE;
const PER_FAMILY: usize = 4;
const MAX_RESOLVED: usize = 64;
const MAX_ATTEMPTS: usize = 2;
const STAGGER: Duration = Duration::from_millis(100);

fn transport_host(url: &url::Url) -> Result<&str, crate::ReifyError> {
    let host = url
        .host_str()
        .ok_or_else(|| failure("HTTP origin has no host"))?;
    if matches!(url.host(), Some(url::Host::Ipv6(_))) {
        // URL serialization brackets delimit HTTP authority, not the DNS/IP
        // input or certificate identity. Borrow only the typed IPv6 interior.
        host.strip_prefix('[')
            .and_then(|host| host.strip_suffix(']'))
            .ok_or_else(|| failure("invalid IPv6 origin host"))
    } else {
        Ok(host)
    }
}

#[cfg(test)]
mod tests;

pub(crate) struct Endpoints {
    v4: Option<quinn::Endpoint>,
    v6: Option<quinn::Endpoint>,
    starts: Mutex<()>,
    limit: usize,
    #[cfg(test)]
    started: Mutex<Vec<(SocketAddr, Instant)>>,
    #[cfg(test)]
    refused: tokio::sync::Notify,
    #[cfg(test)]
    changed: tokio::sync::Notify,
}
impl Endpoints {
    fn new() -> Result<Self, crate::ReifyError> {
        Self::with_limit(MAX_NATIVE)
    }
    fn with_limit(limit: usize) -> Result<Self, crate::ReifyError> {
        let v4 = quinn::Endpoint::client(([0, 0, 0, 0], 0).into()).ok();
        let v6 = quinn::Endpoint::client(([0u16; 8], 0).into()).ok();
        if v4.is_none() && v6.is_none() {
            return Err(failure("cannot bind QUIC endpoint"));
        }
        Ok(Self {
            v4,
            v6,
            starts: Mutex::new(()),
            limit,
            #[cfg(test)]
            started: Mutex::new(Vec::new()),
            #[cfg(test)]
            refused: tokio::sync::Notify::new(),
            #[cfg(test)]
            changed: tokio::sync::Notify::new(),
        })
    }
    fn count(&self) -> usize {
        self.v4
            .as_ref()
            .map_or(0, quinn::Endpoint::open_connections)
            + self
                .v6
                .as_ref()
                .map_or(0, quinn::Endpoint::open_connections)
    }
    fn supports(&self, address: SocketAddr) -> bool {
        if address.is_ipv4() {
            self.v4.is_some()
        } else {
            self.v6.is_some()
        }
    }
    fn start(
        &self,
        prepared: Prepared,
        address: SocketAddr,
        host: &str,
        deadline: Instant,
    ) -> Result<Started, DialError> {
        let _gate = self.starts.lock().map_err(|_| DialError::LocalCapacity)?;
        // Quinn inserts synchronously in connect_with and removes only at
        // Drained. All creation passes this gate; client-only endpoints cannot
        // add inbound entries. Concurrent draining can only overcount here.
        if self.count() >= self.limit {
            #[cfg(test)]
            self.refused.notify_one();
            return Err(DialError::LocalCapacity);
        }
        if Instant::now() >= deadline {
            return Err(DialError::Unavailable);
        }
        let endpoint = if address.is_ipv4() {
            &self.v4
        } else {
            &self.v6
        };
        let connecting = endpoint
            .as_ref()
            .ok_or_else(|| failure("QUIC endpoint unavailable"))?
            .connect_with(prepared.config, address, host)
            .map_err(|_| failure("cannot start QUIC connection"))?;
        #[cfg(test)]
        self.record_start(address);
        Ok(Started {
            connecting,
            sessions: prepared.sessions,
        })
    }
    #[cfg(test)]
    fn record_start(&self, address: SocketAddr) {
        self.started.lock().unwrap().push((address, Instant::now()));
        self.changed.notify_waiters();
    }
    #[cfg(test)]
    async fn started_at_least(&self, minimum: usize) {
        loop {
            let changed = self.changed.notified();
            if self.started.lock().unwrap().len() >= minimum {
                return;
            }
            changed.await;
        }
    }
}

/// Fixed retained plan; the system resolver's own storage is outside this bound.
#[derive(Clone, Copy)]
struct Addresses {
    items: [Option<SocketAddr>; 2 * PER_FAMILY],
}
impl Addresses {
    fn new(addresses: impl IntoIterator<Item = SocketAddr>, endpoints: &Endpoints) -> Self {
        let mut families = [[None; PER_FAMILY]; 2];
        let mut counts = [0; 2];
        let mut first = None;
        for address in addresses.into_iter().take(MAX_RESOLVED) {
            if !endpoints.supports(address) {
                continue;
            }
            let family = usize::from(address.is_ipv6());
            if counts[family] == PER_FAMILY || families[family].contains(&Some(address)) {
                continue;
            }
            first.get_or_insert(family);
            families[family][counts[family]] = Some(address);
            counts[family] += 1;
        }
        let mut items = [None; 2 * PER_FAMILY];
        let mut next = 0;
        let first = first.unwrap_or(0);
        for (preferred, alternate) in families[first].into_iter().zip(families[1 - first]) {
            for address in [preferred, alternate].into_iter().flatten() {
                items[next] = Some(address);
                next += 1;
            }
        }
        Self { items }
    }
}

struct Prepared {
    config: quinn::ClientConfig,
    sessions: Arc<Sessions>,
}
struct Started {
    connecting: quinn::Connecting,
    sessions: Arc<Sessions>,
}
impl Started {
    async fn ready(self, ordinal: usize, offer: Option<u64>) -> Result<(usize, Fresh), DialError> {
        let early = offer.is_some_and(|required| {
            self.sessions
                .resumed
                .get()
                .is_some_and(|settings| required <= settings.header_limit())
        });
        let (raw, acceptance) = if early {
            match self.connecting.into_0rtt() {
                Ok((raw, acceptance)) => (raw, Some(acceptance)),
                Err(connecting) => (connecting.await.map_err(dial_error)?, None),
            }
        } else {
            (self.connecting.await.map_err(dial_error)?, None)
        };
        // This guard precedes every post-raw await, including H3 initialization.
        Ok((
            ordinal,
            Fresh {
                raw,
                sender: None,
                driver: None,
                acceptance,
                sessions: self.sessions,
                armed: true,
            },
        ))
    }
}

/// One cold-flight authority, including the proven TLS-rejection replacement.
pub(super) struct Flight<'a> {
    endpoints: &'a Endpoints,
    tls: &'a rustls::ClientConfig,
    vault: Arc<Vault>,
    host: &'a str,
    addresses: Addresses,
    deadline: Instant,
    last_started: Option<Instant>,
    capacity_blocked: bool,
    transport: Arc<quinn::TransportConfig>,
}
impl<'a> Flight<'a> {
    pub(super) async fn resolve(
        network: &'a Network,
        vault: Arc<Vault>,
        url: &'a url::Url,
        deadline: Instant,
    ) -> Result<Self, DialError> {
        timeout_at(deadline, async {
            let endpoints = network
                .endpoints
                .get_or_try_init(|| async { Endpoints::new() })
                .await
                .map_err(|_| DialError::Unavailable)?;
            let host = transport_host(url)?;
            let port = url
                .port_or_known_default()
                .ok_or_else(|| failure("HTTP origin has no port"))?;
            let resolved = network
                .dns
                .lookup(host)
                .await
                .map_err(|error| match error {
                    dns::Error::Capacity => DialError::LocalCapacity,
                    dns::Error::Io(_) => DialError::Unavailable,
                })?
                .map(|mut address| {
                    address.set_port(port);
                    address
                });
            Self::resolved(
                endpoints,
                &network.tls,
                vault,
                host,
                Addresses::new(resolved, endpoints),
                deadline,
            )
        })
        .await
        .map_err(|_| DialError::Unavailable)?
    }
    fn resolved(
        endpoints: &'a Endpoints,
        tls: &'a rustls::ClientConfig,
        vault: Arc<Vault>,
        host: &'a str,
        addresses: Addresses,
        deadline: Instant,
    ) -> Result<Self, DialError> {
        let mut transport = quinn::TransportConfig::default();
        transport
            .max_concurrent_bidi_streams(0u32.into())
            .max_concurrent_uni_streams(8u32.into())
            .stream_receive_window((256 * 1024u32).into())
            .receive_window((8 * 1024 * 1024u32).into())
            .send_window(1024 * 1024)
            .max_idle_timeout(Some(
                Duration::from_secs(30)
                    .try_into()
                    .map_err(|_| failure("invalid QUIC idle timeout"))?,
            ));
        Ok(Self {
            endpoints,
            tls,
            vault,
            host,
            addresses,
            deadline,
            last_started: None,
            capacity_blocked: false,
            transport: Arc::new(transport),
        })
    }
    fn prepare(&self, primary: bool, early: bool) -> Result<Prepared, DialError> {
        let sessions = Sessions::new(self.vault.clone(), primary);
        let mut tls = self.tls.clone();
        tls.alpn_protocols = vec![b"h3".to_vec()];
        tls.enable_early_data = early;
        tls.resumption = rustls::client::Resumption::store(sessions.clone());
        let crypto = quinn::crypto::rustls::QuicClientConfig::try_from(tls)
            .map_err(|_| failure("cannot configure QUIC TLS"))?;
        let mut config = quinn::ClientConfig::new(Arc::new(crypto));
        config.transport_config(self.transport.clone());
        Ok(Prepared { config, sessions })
    }
    pub(super) async fn connect(&mut self, offer: Option<u64>) -> Result<Fresh, DialError> {
        self.capacity_blocked = false;
        let result = timeout_at(self.deadline, async {
            self.select(offer).await?.initialize().await
        })
        .await;
        match result {
            Ok(result) => result,
            Err(_) if self.capacity_blocked => Err(DialError::LocalCapacity),
            Err(_) => Err(DialError::Unavailable),
        }
    }
    async fn select(&mut self, offer: Option<u64>) -> Result<Fresh, DialError> {
        let mut addresses = self.addresses.items.into_iter().flatten().enumerate();
        let mut next = addresses.next();
        let mut pending = FuturesUnordered::new();
        let mut completed = None;
        loop {
            let mut winner = None;
            if let Some(result) = completed.take() {
                observe(result, &mut winner)?;
            }
            // An observed validation failure wins over simultaneously ready
            // successes. Pending losers are canceled when a winner is selected.
            while !pending.is_empty() {
                match pending.next().now_or_never() {
                    Some(Some(result)) => observe(result, &mut winner)?,
                    _ => break,
                }
            }
            if let Some((_, fresh)) = winner {
                return Ok(fresh);
            }
            if Instant::now() >= self.deadline {
                return self.unavailable();
            }
            let can_start =
                next.is_some() && !self.capacity_blocked && pending.len() < MAX_ATTEMPTS;
            let start_at = self
                .last_started
                .map_or_else(Instant::now, |last| last + STAGGER);
            if can_start && Instant::now() >= start_at {
                if let Some((ordinal, address)) = next.take() {
                    let prepared = self.prepare(ordinal == 0, offer.is_some())?;
                    match self
                        .endpoints
                        .start(prepared, address, self.host, self.deadline)
                    {
                        Ok(started) => {
                            // Measure after the actual synchronous start, never
                            // when an unpolled future was merely enqueued.
                            self.last_started = Some(Instant::now());
                            pending.push(started.ready(ordinal, offer));
                            next = addresses.next();
                        }
                        Err(DialError::LocalCapacity) => self.capacity_blocked = true,
                        Err(error) => return Err(error),
                    }
                }
                continue;
            }
            if pending.is_empty() && !can_start {
                return self.unavailable();
            }
            tokio::select! {
                result = pending.next(), if !pending.is_empty() => completed = result,
                _ = sleep_until(start_at), if can_start => {}
            }
        }
    }
    fn unavailable<T>(&self) -> Result<T, DialError> {
        Err(if self.capacity_blocked {
            DialError::LocalCapacity
        } else {
            DialError::Unavailable
        })
    }
}

fn observe(
    result: Result<(usize, Fresh), DialError>,
    winner: &mut Option<(usize, Fresh)>,
) -> Result<(), DialError> {
    match result {
        Ok(candidate)
            if winner
                .as_ref()
                .is_none_or(|(ordinal, _)| candidate.0 < *ordinal) =>
        {
            *winner = Some(candidate);
        }
        Err(DialError::Fatal(error)) => return Err(DialError::Fatal(error)),
        _ => {}
    }
    Ok(())
}
