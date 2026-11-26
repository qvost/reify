//! System/NSS resolution with admission owned by physical work and results.
use reify_core::ReifyError;
use std::{
    error::Error as StdError,
    io,
    net::{IpAddr, SocketAddr, ToSocketAddrs},
    sync::{Arc, LazyLock},
};
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore},
    task::JoinHandle,
};

const MAX_SYSTEM_DNS: usize = 64;
const CAPACITY: &str = "system DNS jobs";
static SHARED: LazyLock<Arc<Resolver>> = LazyLock::new(|| Arc::new(Resolver::new(MAX_SYSTEM_DNS)));

#[cfg(test)]
mod tests;
#[cfg(test)]
type Backend = dyn Fn(&str) -> io::Result<std::vec::IntoIter<SocketAddr>> + Send + Sync;

#[derive(Clone)]
pub(super) struct Resolver {
    slots: Arc<Semaphore>,
    #[cfg(test)]
    backend: Option<Arc<Backend>>,
}
#[derive(Debug)]
pub(super) enum Error {
    Capacity,
    Io(io::Error),
}
pub(super) struct Answer(AnswerKind);
enum AnswerKind {
    Literal(Option<SocketAddr>),
    System(SystemAnswer),
}
struct SystemAnswer {
    values: std::vec::IntoIter<SocketAddr>,
    // Field order releases addresses before their admission.
    _permit: OwnedSemaphorePermit,
}
struct Input {
    host: String,
    #[cfg(test)]
    backend: Option<Arc<Backend>>,
    // Also stays behind the hostname when queued work is canceled or unwinds.
    permit: OwnedSemaphorePermit,
}
struct Job {
    join: JoinHandle<io::Result<Answer>>,
}
impl Resolver {
    fn new(limit: usize) -> Self {
        Self {
            slots: Arc::new(Semaphore::new(limit)),
            #[cfg(test)]
            backend: None,
        }
    }
    pub(super) fn shared() -> Arc<Self> {
        SHARED.clone()
    }
    pub(super) async fn lookup(&self, host: &str) -> Result<Answer, Error> {
        if let Ok(ip) = host.parse::<IpAddr>() {
            return Ok(Answer(AnswerKind::Literal(Some(SocketAddr::new(ip, 0)))));
        }
        let permit = self
            .slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| Error::Capacity)?;
        let input = Input {
            host: host.to_owned(),
            #[cfg(test)]
            backend: self.backend.clone(),
            permit,
        };
        Job {
            join: tokio::task::spawn_blocking(move || input.run()),
        }
        .finish()
        .await
    }
}
impl Input {
    fn run(self) -> io::Result<Answer> {
        #[cfg(test)]
        let result = match &self.backend {
            Some(backend) => backend(&self.host),
            None => (self.host.as_str(), 0).to_socket_addrs(),
        };
        #[cfg(not(test))]
        let result = (self.host.as_str(), 0).to_socket_addrs();
        let values = result?;
        let Self {
            host,
            permit,
            #[cfg(test)]
                backend: _backend,
        } = self;
        drop(host);
        Ok(Answer(AnswerKind::System(SystemAnswer {
            values,
            _permit: permit,
        })))
    }
}
impl Job {
    async fn finish(mut self) -> Result<Answer, Error> {
        (&mut self.join)
            .await
            .map_err(|_| Error::Io(io::Error::other("system DNS task failed")))?
            .map_err(Error::Io)
    }
}
impl Drop for Job {
    fn drop(&mut self) {
        // Abort requests cancellation; queued captures retain their permit until
        // Tokio destroys them. A running OS lookup cannot be stopped this way.
        self.join.abort();
    }
}
impl Iterator for Answer {
    type Item = SocketAddr;
    fn next(&mut self) -> Option<Self::Item> {
        match &mut self.0 {
            AnswerKind::Literal(address) => address.take(),
            AnswerKind::System(answer) => answer.values.next(),
        }
    }
}
impl reqwest::dns::Resolve for Resolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let resolver = self.clone();
        Box::pin(async move {
            resolver
                .lookup(name.as_str())
                .await
                .map(|answer| Box::new(answer) as reqwest::dns::Addrs)
                .map_err(|error| -> Box<dyn StdError + Send + Sync> {
                    match error {
                        Error::Capacity => Box::new(ReifyError::CapacityExceeded(CAPACITY)),
                        Error::Io(error) => Box::new(error),
                    }
                })
        })
    }
}
pub(super) fn capacity(error: &(dyn StdError + 'static)) -> Option<ReifyError> {
    let mut source = Some(error);
    // The actual Reqwest/Hyper chain is short; malformed cyclic sources cannot
    // turn classification into an unbounded synchronous loop.
    for _ in 0..32 {
        let current = source?;
        if matches!(
            current.downcast_ref::<ReifyError>(),
            Some(ReifyError::CapacityExceeded(CAPACITY))
        ) {
            return Some(ReifyError::CapacityExceeded(CAPACITY));
        }
        source = current.source();
    }
    None
}
