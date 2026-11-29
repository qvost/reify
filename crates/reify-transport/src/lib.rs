//! Shared bounded HTTP/1.1, HTTP/2 and native HTTP/3 transport.
//!
//! Authentication, redirects, status retries and representation caching belong
//! to callers. This crate never follows a redirect or replays an uncertain call.
#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::todo,
        clippy::unimplemented,
        clippy::unreachable
    )
)]
mod body;
mod dns;
mod framing;
mod native;
mod quic;
mod settings;
mod tcp;

use body::Leased;
use http::{Method, Version, header};
use reify_core::ReifyError;
use reify_core::http_headers::check_header_limits;
use reify_telemetry::{HttpProtocol, ReifyTelemetry, SpanOperation};
use reqwest::{Request, Response, ResponseBuilderExt};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    sync::{OnceCell, OwnedSemaphorePermit, Semaphore},
    time::Instant,
};

const MAX_ORIGINS: usize = 64;
const MAX_ACTIVE: usize = 256;
const MAX_STREAMS: usize = 32;
const IDLE: Duration = Duration::from_secs(30);
const ORIGIN_IDLE: Duration = Duration::from_secs(600);

/// Caller provenance; anonymity is additionally checked against wire fields.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EarlyDataPolicy {
    /// Credentials or invocation provenance might be sensitive.
    #[default]
    Disabled,
    /// Caller has proved no bridge, authentication or credential requirements.
    Anonymous,
}
/// Observed early-request outcome, independent of HTTP response caching.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EarlyData {
    /// No application request was sent before handshake confirmation.
    #[default]
    NotAttempted,
    /// A resumed early request was accepted by TLS.
    Accepted,
    /// TLS rejected early data; one confirmed replacement was sent.
    RejectedRecovered,
    /// The early request received 425; one confirmed replacement was sent.
    TooEarlyRecovered,
}
/// Transport evidence attached to the returned response's extensions.
#[derive(Clone, Copy, Debug)]
pub struct Observation {
    /// Negotiated HTTP protocol, obtained from the response.
    pub protocol: Version,
    /// Stable process-local QUIC connection identity, when applicable.
    pub quic_connection: Option<usize>,
    /// Whether this request selected an already confirmed QUIC connection.
    pub reused_quic: bool,
    /// Early application request outcome.
    pub early: EarlyData,
}

/// Diagnostic Location metadata on 301/302/303/307/308 responses. This is not
/// permission to follow a redirect or to forward credentials to its destination.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RedirectTarget {
    /// Resolved HTTP(S) URL with query and fragment removed. URL credentials,
    /// control characters, backslashes and ambiguous Location fields are rejected.
    pub url: url::Url,
    /// Exact scheme, host and port comparison against the request origin.
    pub same_origin: bool,
}

struct Config {
    network: Network,
    timeout: Duration,
    connect_timeout: Duration,
    agent: Option<http::HeaderValue>,
}
struct Network {
    tls: rustls::ClientConfig,
    dns: Arc<dns::Resolver>,
    endpoints: OnceCell<native::Endpoints>,
}
impl Config {
    fn tcp(&self) -> Result<reqwest::Client, ReifyError> {
        self.tcp_with_layer(tcp::layer())
    }
    fn tcp_with_layer(&self, layer: tcp::ConnectLayer) -> Result<reqwest::Client, ReifyError> {
        self.tcp_config(layer, false)
    }
    fn tcp_config(
        &self,
        layer: tcp::ConnectLayer,
        upgrade: bool,
    ) -> Result<reqwest::Client, ReifyError> {
        let mut tls = self.network.tls.clone();
        tls.alpn_protocols = if upgrade {
            vec![b"http/1.1".to_vec()]
        } else {
            vec![b"h2".to_vec(), b"http/1.1".to_vec()]
        };
        tls.enable_early_data = false;
        tls.resumption = rustls::client::Resumption::in_memory_sessions(16);
        let builder = reqwest::Client::builder()
            .dns_resolver(self.network.dns.clone())
            .connector_layer(layer)
            .no_proxy()
            .no_gzip()
            .no_brotli()
            .no_deflate()
            .no_zstd()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .use_preconfigured_tls(tls)
            .connect_timeout(self.connect_timeout)
            .timeout(self.timeout)
            .pool_idle_timeout(IDLE)
            .pool_max_idle_per_host(8)
            .http2_max_header_list_size(65536);
        let builder = if upgrade {
            builder.http1_only()
        } else {
            builder
        };
        builder
            .build()
            .map_err(|_| failure("cannot build HTTP transport"))
    }
}
/// Transport construction with identical validated roots for TCP and QUIC.
pub struct Builder {
    timeout: Duration,
    connect_timeout: Duration,
    agent: Option<String>,
    roots: Vec<Vec<u8>>,
    telemetry: Option<ReifyTelemetry>,
}
impl Default for Builder {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(20),
            connect_timeout: Duration::from_secs(5),
            agent: None,
            roots: Vec::new(),
            telemetry: None,
        }
    }
}
impl Builder {
    /// Cap the whole exchange, including its streamed body.
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }
    /// Cap TCP establishment and the bounded QUIC negotiation attempt.
    pub fn connect_timeout(mut self, timeout: Duration) -> Self {
        self.connect_timeout = timeout;
        self
    }
    /// Supply a default User-Agent without overwriting an explicit request field.
    pub fn user_agent(mut self, agent: impl Into<String>) -> Self {
        self.agent = Some(agent.into());
        self
    }
    /// Add a DER root certificate while retaining public WebPKI roots.
    pub fn add_root_certificate_der(mut self, der: &[u8]) -> Self {
        self.roots.push(der.to_vec());
        self
    }
    /// Record protocol and dispatch observations through the shared telemetry handle.
    pub fn telemetry(mut self, telemetry: ReifyTelemetry) -> Self {
        self.telemetry = telemetry.is_enabled().then_some(telemetry);
        self
    }
    /// Construct a cloneable pool; no network or runtime is required until use.
    pub fn build(self) -> Result<Client, ReifyError> {
        if self.timeout.is_zero() || self.connect_timeout.is_zero() {
            return Err(failure("HTTP timeout must be positive"));
        }
        let mut roots = rustls::RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        for root in self.roots {
            roots
                .add(rustls::pki_types::CertificateDer::from(root))
                .map_err(|_| failure("invalid HTTP root certificate"))?;
        }
        let provider = rustls::crypto::ring::default_provider();
        let tls = rustls::ClientConfig::builder_with_provider(Arc::new(provider))
            .with_safe_default_protocol_versions()
            .map_err(|_| failure("cannot configure HTTP TLS"))?
            .with_root_certificates(roots)
            .with_no_client_auth();
        let config = Config {
            network: Network {
                tls,
                dns: dns::Resolver::shared(),
                endpoints: OnceCell::new(),
            },
            timeout: self.timeout,
            connect_timeout: self.connect_timeout,
            agent: self
                .agent
                .map(|agent| {
                    http::HeaderValue::from_str(&agent)
                        .map_err(|_| failure("invalid HTTP User-Agent"))
                })
                .transpose()?,
        };
        Client::from_config_with_telemetry(config, self.telemetry)
    }
}
struct Pool {
    config: Config,
    requests: reqwest::Client,
    // H2 connections cannot carry HTTP/1.1 WebSocket upgrades. All origins
    // share this lazy HTTP/1.1 pool, separate from the normal H1/H2 pool.
    upgrades: OnceCell<reqwest::Client>,
    origins: Mutex<HashMap<String, (Arc<Origin>, Instant)>>,
    active: Arc<Semaphore>,
    telemetry: Option<ReifyTelemetry>,
}
struct Origin {
    state: tokio::sync::Mutex<State>,
    streams: Arc<Semaphore>,
    tickets: Arc<settings::Vault>,
}
#[derive(Default)]
struct State {
    hint: Option<Instant>,
    suppressed: Option<Instant>,
    session: Option<Arc<native::Session>>,
}
struct Lease {
    _origin: Arc<Origin>,
    _global: OwnedSemaphorePermit,
    _stream: OwnedSemaphorePermit,
}

/// Cloneable shared protocol engine with bounded per-origin pools.
#[derive(Clone)]
pub struct Client(Arc<Pool>);
impl Client {
    #[cfg(test)]
    fn from_config(config: Config) -> Result<Self, ReifyError> {
        Self::from_config_with_telemetry(config, None)
    }
    fn from_config_with_telemetry(
        config: Config,
        telemetry: Option<ReifyTelemetry>,
    ) -> Result<Self, ReifyError> {
        let requests = config.tcp()?;
        Ok(Self(Arc::new(Pool {
            config,
            requests,
            upgrades: OnceCell::new(),
            origins: Mutex::new(HashMap::new()),
            active: Arc::new(Semaphore::new(MAX_ACTIVE)),
            telemetry,
        })))
    }
    /// Configure an isolated connection/ticket pool; clones share it. All pools
    /// share process-wide system-DNS admission, without sharing DNS results.
    pub fn builder() -> Builder {
        Builder::default()
    }
    /// Construct a request. Call `.build()` and pass it to `execute`.
    pub fn get(&self, url: impl reqwest::IntoUrl) -> reqwest::RequestBuilder {
        self.0.requests.get(url)
    }
    /// Construct a request using the existing exact body/header encoders.
    pub fn request(&self, method: Method, url: impl reqwest::IntoUrl) -> reqwest::RequestBuilder {
        self.0.requests.request(method, url)
    }
    fn origin(&self, url: &url::Url) -> Result<Arc<Origin>, ReifyError> {
        if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
            return Err(failure("unsupported HTTP origin"));
        }
        let key = url.origin().ascii_serialization();
        let mut origins = self
            .0
            .origins
            .lock()
            .map_err(|_| failure("HTTP origin state unavailable"))?;
        let now = Instant::now();
        origins.retain(|_, (origin, used)| {
            now.duration_since(*used) < ORIGIN_IDLE || Arc::strong_count(origin) != 1
        });
        if let Some((origin, used)) = origins.get_mut(&key) {
            *used = now;
            return Ok(origin.clone());
        }
        if origins.len() == MAX_ORIGINS {
            let oldest = origins
                .iter()
                .filter(|(_, (origin, _))| Arc::strong_count(origin) == 1)
                .min_by_key(|(_, (_, used))| *used)
                .map(|(key, _)| key.clone());
            if let Some(oldest) = oldest {
                origins.remove(&oldest);
            } else {
                return Err(ReifyError::CapacityExceeded("HTTP origin registry"));
            }
        }
        let origin = Arc::new(Origin {
            state: tokio::sync::Mutex::new(State::default()),
            streams: Arc::new(Semaphore::new(MAX_STREAMS)),
            tickets: Arc::new(settings::Vault::default()),
        });
        origins.insert(key, (origin.clone(), now));
        Ok(origin)
    }
    /// Execute within the caller's original deadline, including every body read.
    /// Only a proven early rejection permits a single transport replacement.
    /// Admit at most 128 header fields and 64 KiB of name/value bytes before
    /// acquiring an origin or exchange lease. A default User-Agent counts when
    /// needed; protocol-generated framing fields are outside this input budget.
    pub async fn execute(
        &self,
        request: Request,
        deadline: Instant,
        policy: EarlyDataPolicy,
    ) -> Result<Response, ReifyError> {
        let Some(telemetry) = &self.0.telemetry else {
            return self.execute_inner(request, deadline, policy).await;
        };
        let started = Instant::now();
        let result = match telemetry.span(SpanOperation::Transport) {
            Some(span) => {
                use tracing::Instrument;
                self.execute_inner(request, deadline, policy)
                    .instrument(span)
                    .await
            }
            None => self.execute_inner(request, deadline, policy).await,
        };
        let protocol =
            result
                .as_ref()
                .map_or(HttpProtocol::Unknown, |response| match response.version() {
                    Version::HTTP_10 | Version::HTTP_11 => HttpProtocol::H1,
                    Version::HTTP_2 => HttpProtocol::H2,
                    Version::HTTP_3 => HttpProtocol::H3,
                    _ => HttpProtocol::Unknown,
                });
        telemetry.record_dispatch(protocol, started.elapsed(), result.is_ok());
        result
    }

    async fn execute_inner(
        &self,
        mut request: Request,
        deadline: Instant,
        policy: EarlyDataPolicy,
    ) -> Result<Response, ReifyError> {
        // An unrepresentable duration cannot tighten the finite caller deadline.
        let deadline = Instant::now()
            .checked_add(
                request
                    .timeout()
                    .copied()
                    .unwrap_or(self.0.config.timeout)
                    .min(self.0.config.timeout),
            )
            .map_or(deadline, |limit| deadline.min(limit));
        if deadline <= Instant::now() {
            return Err(failure("HTTP transport deadline exceeded"));
        }
        let agent = self
            .0
            .config
            .agent
            .as_ref()
            .filter(|_| !request.headers().contains_key(header::USER_AGENT));
        check_header_limits(
            request
                .headers()
                .iter()
                .map(|(name, value)| (name.as_str(), value.as_bytes()))
                .chain(agent.map(|value| ("user-agent", value.as_bytes()))),
        )?;
        if let Some(agent) = agent {
            request
                .headers_mut()
                .try_insert(header::USER_AGENT, agent.clone())
                .map_err(|_| ReifyError::CapacityExceeded("HTTP request header fields"))?;
        }
        let global = self
            .0
            .active
            .clone()
            .try_acquire_owned()
            .map_err(|_| ReifyError::CapacityExceeded("HTTP exchange limit"))?;
        let origin = self.origin(request.url())?;
        let stream = origin
            .streams
            .clone()
            .try_acquire_owned()
            .map_err(|_| ReifyError::CapacityExceeded("HTTP origin stream limit"))?;
        let lease = Lease {
            _origin: origin.clone(),
            _global: global,
            _stream: stream,
        };
        tokio::time::timeout_at(deadline, async {
            let upgrade = request.headers().contains_key(header::UPGRADE);
            if !upgrade
                && let Some((response, observation)) =
                    self.h3(&origin, &request, deadline, policy).await?
            {
                let mut response =
                    response.map(|body| reqwest::Body::wrap(Leased::new(body, deadline, lease)));
                response.extensions_mut().insert(observation);
                let response = Response::from(with_url(response, request.url().clone())?);
                self.learn(&origin, &response).await;
                return Ok(response);
            }
            budget(deadline)?;
            *request.timeout_mut() = Some(deadline.saturating_duration_since(Instant::now()));
            let tcp = if upgrade {
                *request.version_mut() = Version::HTTP_11;
                self.0
                    .upgrades
                    .get_or_try_init(|| async { self.0.config.tcp_config(tcp::layer(), true) })
                    .await?
            } else {
                &self.0.requests
            };
            let response = tcp
                .execute(request)
                .await
                .map_err(|error| request_failure(&error))?;
            self.learn(&origin, &response).await;
            let url = response.url().clone();
            let observation = Observation {
                protocol: response.version(),
                quic_connection: None,
                reused_quic: false,
                early: EarlyData::NotAttempted,
            };
            let mut response: http::Response<reqwest::Body> = response.into();
            response.extensions_mut().insert(observation);
            Ok(Response::from(with_url(
                response.map(|body| reqwest::Body::wrap(Leased::new(body, deadline, lease))),
                url,
            )?))
        })
        .await
        .map_err(|_| failure("HTTP transport deadline exceeded"))?
    }
    async fn learn(&self, origin: &Origin, response: &Response) {
        if response.url().scheme() != "https" {
            return;
        }
        let Some(lifetime) = alt_svc(
            response.headers(),
            response.url().port_or_known_default().unwrap_or(443),
        ) else {
            return;
        };
        let mut state = origin.state.lock().await;
        state.hint = (!lifetime.is_zero()).then(|| Instant::now() + lifetime);
        if lifetime.is_zero() {
            state.session.take();
        }
    }
    async fn h3(
        &self,
        origin: &Arc<Origin>,
        request: &Request,
        deadline: Instant,
        policy: EarlyDataPolicy,
    ) -> Result<Option<(http::Response<body::NativeBody>, Observation)>, ReifyError> {
        // Streaming/body-bearing uploads retain the mature TCP/H2 duplex path.
        if request.url().scheme() != "https"
            || request.body().is_some()
            || !request.url().username().is_empty()
            || request.url().password().is_some()
            || request.headers().contains_key(header::HOST)
            || native::forbidden(request.headers())
        {
            return Ok(None);
        }
        let mut state = origin.state.lock().await;
        let now = Instant::now();
        if state.hint.is_none_or(|expires| expires <= now)
            || state.suppressed.is_some_and(|until| until > now)
        {
            return Ok(None);
        }
        let ready = state
            .session
            .as_ref()
            .filter(|session| session.raw.close_reason().is_none())
            .cloned();
        let reused = ready.is_some();
        let mut early = EarlyData::NotAttempted;
        let (session, body) = if let Some(session) = ready {
            drop(state);
            budget(deadline)?;
            let body = match session.request(request).await {
                Ok(body) => body,
                Err(error) => {
                    forget(origin, &session).await;
                    return Err(error);
                }
            };
            (session, body)
        } else {
            state.session.take();
            let dial_budget = self
                .0
                .config
                .connect_timeout
                .min(Duration::from_millis(250))
                .min(deadline.saturating_duration_since(now) / 2);
            let dial_deadline = now + dial_budget;
            let sent = match native::first(
                &self.0.config.network,
                origin.tickets.clone(),
                request,
                deadline,
                dial_deadline,
                policy,
            )
            .await
            {
                Ok(sent) => sent,
                Err(native::DialError::Fatal(error)) => return Err(error),
                Err(native::DialError::Unavailable) => {
                    state.suppressed = Some(Instant::now() + Duration::from_secs(60));
                    return Ok(None);
                }
                // Native/DNS pressure is local, not an upstream fault.
                Err(native::DialError::LocalCapacity) => return Ok(None),
            };
            early = sent.early;
            state.session = Some(sent.session.clone());
            drop(state);
            (sent.session, sent.body)
        };
        let result = async {
            let (mut response, _) = native::response(body, request, session.clone(), early).await?;
            if response.status() == http::StatusCode::TOO_EARLY && early == EarlyData::Accepted {
                drop(response);
                early = EarlyData::TooEarlyRecovered;
                budget(deadline)?;
                response = native::response(
                    session.request(request).await?,
                    request,
                    session.clone(),
                    early,
                )
                .await?
                .0;
            }
            Ok::<_, ReifyError>(response)
        }
        .await;
        let response = match result {
            Ok(response) => response,
            Err(error) => {
                forget(origin, &session).await;
                return Err(error);
            }
        };
        let observation = Observation {
            protocol: Version::HTTP_3,
            quic_connection: Some(session.raw.stable_id()),
            reused_quic: reused,
            early,
        };
        Ok(Some((response, observation)))
    }
}
fn early_eligible(request: &Request, policy: EarlyDataPolicy) -> bool {
    policy == EarlyDataPolicy::Anonymous
        && request.url().scheme() == "https"
        && matches!(
            *request.method(),
            Method::GET | Method::HEAD | Method::OPTIONS
        )
        && request.body().is_none()
        && request.url().username().is_empty()
        && request.url().password().is_none()
        && request.url().query().is_none()
        && header_size(request) <= 65536
        && request.headers().iter().all(|(name, value)| {
            !value.is_sensitive()
                && matches!(
                    name.as_str(),
                    "accept"
                        | "accept-encoding"
                        | "user-agent"
                        | "if-none-match"
                        | "if-modified-since"
                )
        })
}
fn header_size(request: &Request) -> u64 {
    request
        .headers()
        .iter()
        .map(|(name, value)| (name.as_str().len() + value.len() + 32) as u64)
        .sum::<u64>()
        + request.url().as_str().len() as u64
        + request.method().as_str().len() as u64
        + 200
}
fn alt_svc(headers: &http::HeaderMap, port: u16) -> Option<Duration> {
    let mut values = headers.get_all("alt-svc").iter();
    let value = values.next()?.to_str().ok()?;
    if values.next().is_some() || value.len() > 2048 {
        return None;
    }
    if value.trim() == "clear" {
        return Some(Duration::ZERO);
    }
    for alternative in value.split(',') {
        let mut parts = alternative.trim().split(';');
        let protocol = parts.next()?.trim();
        if !protocol.starts_with("h3=") {
            continue;
        }
        let authority = protocol.strip_prefix("h3=\":")?.strip_suffix('"')?;
        if authority.parse::<u16>().ok()? != port {
            continue;
        }
        let mut age = None;
        for parameter in parts {
            if let Some(value) = parameter.trim().strip_prefix("ma=") {
                if age.is_some() || value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                age = Some(value.parse::<u64>().ok()?);
            }
        }
        return Some(Duration::from_secs(age.unwrap_or(86400).min(86400)));
    }
    None
}
fn request_failure(error: &reqwest::Error) -> ReifyError {
    if let Some(capacity) = local_capacity(error) {
        return capacity;
    }
    if error.is_timeout() {
        return failure("HTTP transport deadline exceeded");
    }
    let mut source = std::error::Error::source(error);
    // Retry only proven connection failures. TLS, permission, and unknown
    // causes retain the permanent fallback without exposing their diagnostics.
    for _ in 0..32 {
        let Some(current) = source else {
            break;
        };
        if current
            .downcast_ref::<std::io::Error>()
            .is_some_and(|error| {
                matches!(
                    error.kind(),
                    std::io::ErrorKind::ConnectionRefused
                        | std::io::ErrorKind::ConnectionReset
                        | std::io::ErrorKind::ConnectionAborted
                        | std::io::ErrorKind::NotConnected
                        | std::io::ErrorKind::BrokenPipe
                        | std::io::ErrorKind::UnexpectedEof
                )
            })
        {
            return failure("HTTP connection failed");
        }
        source = current.source();
    }
    failure("HTTP request failed")
}

fn local_capacity(error: &(dyn std::error::Error + 'static)) -> Option<ReifyError> {
    let mut source = Some(error);
    // Reqwest/Hyper preserve typed causes; malformed cycles must terminate too.
    for _ in 0..32 {
        let current = source?;
        if let Some(ReifyError::CapacityExceeded(limit @ (dns::CAPACITY | tcp::CAPACITY))) =
            current.downcast_ref::<ReifyError>()
        {
            return Some(ReifyError::CapacityExceeded(limit));
        }
        source = current.source();
    }
    None
}
fn failure(message: &str) -> ReifyError {
    ReifyError::ExecutionError(message.into())
}
fn budget(deadline: Instant) -> Result<(), ReifyError> {
    if Instant::now() >= deadline {
        Err(failure("HTTP transport deadline exceeded"))
    } else {
        Ok(())
    }
}
async fn forget(origin: &Origin, session: &Arc<native::Session>) {
    let mut state = origin.state.lock().await;
    if state
        .session
        .as_ref()
        .is_some_and(|current| Arc::ptr_eq(current, session))
    {
        state.session.take();
    }
}
fn with_url<B>(
    response: http::Response<B>,
    url: url::Url,
) -> Result<http::Response<B>, ReifyError> {
    let (mut parts, body) = response.into_parts();
    if let Some(target) = redirect_target(parts.status, &parts.headers, &url) {
        parts.extensions.insert(target);
    }
    let mut builder = http::Response::builder()
        .status(parts.status)
        .version(parts.version);
    *builder
        .headers_mut()
        .ok_or_else(|| failure("invalid HTTP response"))? = parts.headers;
    *builder
        .extensions_mut()
        .ok_or_else(|| failure("invalid HTTP response"))? = parts.extensions;
    builder
        .url(url)
        .body(body)
        .map_err(|_| failure("invalid HTTP response"))
}

fn redirect_target(
    status: http::StatusCode,
    headers: &http::HeaderMap,
    source: &url::Url,
) -> Option<RedirectTarget> {
    if !matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308) {
        return None;
    }
    let mut locations = headers.get_all(header::LOCATION).iter();
    let location = locations.next()?.to_str().ok()?;
    if locations.next().is_some()
        || location.is_empty()
        || location.len() > 2048
        || location
            .bytes()
            .any(|byte| byte <= b' ' || byte == 0x7f || byte == b'\\')
    {
        return None;
    }
    let mut url = source.join(location).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    let same_origin = url.origin() == source.origin();
    url.set_query(None);
    url.set_fragment(None);
    Some(RedirectTarget { url, same_origin })
}

#[cfg(test)]
mod tests;

#[cfg(test)]
#[path = "tests/pool.rs"]
mod pool_tests;

#[cfg(test)]
#[path = "tests/failures.rs"]
mod failure_tests;
