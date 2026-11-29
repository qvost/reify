//! Runtime-neutral HTTP ownership. Adapters provide a persistent Tokio runtime;
//! this module never spawns detached invocations or creates runtimes per call.
use crate::{MAX_JSON_BYTES, decode};
use http::{HeaderMap, HeaderName, HeaderValue, Method};
use reify_core::ReifyError;
use reify_transport::{Client, EarlyDataPolicy};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{sync::Semaphore, time::Instant};
use url::Url;

static CLIENTS: Semaphore = Semaphore::const_new(64);
static EXCHANGES: Semaphore = Semaphore::const_new(64);
const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_HEADERS: usize = 128;

/// Validated at client construction; all quantities are milliseconds or bytes.
#[derive(Clone, Copy, Debug)]
pub struct TransportOptions {
    /// Whole-exchange deadline, including response body (1–60,000 ms).
    pub timeout_ms: u32,
    /// TCP/QUIC connection budget, no greater than the whole-exchange budget.
    pub connect_timeout_ms: u32,
    /// Retained response bytes, from 1 byte through 4 MiB.
    pub max_response_bytes: u32,
}
impl Default for TransportOptions {
    fn default() -> Self {
        Self {
            timeout_ms: 20_000,
            connect_timeout_ms: 5_000,
            max_response_bytes: MAX_JSON_BYTES as u32,
        }
    }
}

struct State {
    client: Mutex<Option<Arc<PoolOwner>>>,
    options: TransportOptions,
}
struct PoolOwner {
    client: Client,
    _admission: tokio::sync::SemaphorePermit<'static>,
}
/// Cloneable handle; close affects every clone. Accepted exchanges finish within
/// their original deadlines and retain their physical client/admission ownership.
#[derive(Clone)]
pub struct Transport(Arc<State>);

/// A bounded, complete wire response. Duplicate headers and arbitrary byte values
/// are preserved. Non-2xx HTTP statuses are returned normally.
#[derive(Clone)]
pub struct HttpResponse {
    /// Upstream HTTP status code.
    pub status: u16,
    /// Negotiated HTTP version: HTTP/1.0, HTTP/1.1, HTTP/2.0 or HTTP/3.0.
    pub protocol: String,
    /// Lowercase header names and unmodified value bytes, including duplicates.
    pub headers: Vec<(String, Vec<u8>)>,
    /// Unmodified response body (no decompression or text decoding).
    pub body: Vec<u8>,
}

/// Owned and validated request, admitted before an adapter yields to its runtime.
/// Dropping this value releases admission without dispatching the request.
pub struct PendingRequest {
    owner: Arc<PoolOwner>,
    request: reqwest::Request,
    deadline: Instant,
    max_bytes: usize,
    _exchange: tokio::sync::SemaphorePermit<'static>,
}

impl Transport {
    /// Construct an isolated pool. At most 64 clients may own pools per loaded
    /// binding library. No network connection or Tokio context is needed yet.
    pub fn new(options: TransportOptions) -> Result<Self, ReifyError> {
        if !(1..=60_000).contains(&options.timeout_ms)
            || options.connect_timeout_ms == 0
            || options.connect_timeout_ms > options.timeout_ms
            || !(1..=MAX_JSON_BYTES as u32).contains(&options.max_response_bytes)
        {
            return Err(ReifyError::ProtocolViolation(
                "invalid transport options".into(),
            ));
        }
        let admission = CLIENTS
            .try_acquire()
            .map_err(|_| ReifyError::CapacityExceeded("binding clients"))?;
        let client = Client::builder()
            .timeout(Duration::from_millis(options.timeout_ms.into()))
            .connect_timeout(Duration::from_millis(options.connect_timeout_ms.into()))
            .build()?;
        Ok(Self(Arc::new(State {
            client: Mutex::new(Some(Arc::new(PoolOwner {
                client,
                _admission: admission,
            }))),
            options,
        })))
    }

    /// Idempotently release idle connections and reject later admissions.
    /// Accepted requests retain their client until completion; close is not an
    /// upstream cancellation or rollback operation.
    pub fn close(&self) -> Result<(), ReifyError> {
        self.0.client.lock().map_err(|_| unavailable())?.take();
        Ok(())
    }

    /// Whether close has been called. Poisoned state fails closed.
    pub fn is_closed(&self) -> bool {
        self.0.client.lock().map_or(true, |client| client.is_none())
    }

    /// Validate and admit one raw HTTP request before any network side effect.
    /// Headers are JSON `[[name, value], ...]`, preserving duplicate fields.
    pub fn prepare(
        &self,
        method: &str,
        url: &str,
        headers_json: &str,
        body: Option<&[u8]>,
    ) -> Result<PendingRequest, ReifyError> {
        let deadline = Instant::now()
            .checked_add(Duration::from_millis(self.0.options.timeout_ms.into()))
            .ok_or_else(unavailable)?;
        let owner = self
            .0
            .client
            .lock()
            .map_err(|_| unavailable())?
            .as_ref()
            .ok_or_else(unavailable)?
            .clone();
        let exchange = EXCHANGES
            .try_acquire()
            .map_err(|_| ReifyError::CapacityExceeded("binding exchanges"))?;
        if body.is_some_and(|body| body.len() > MAX_JSON_BYTES)
            || url.len() > 16 * 1024
            || method.len() > 32
        {
            return Err(ReifyError::CapacityExceeded("binding request bytes"));
        }
        let url =
            Url::parse(url).map_err(|_| ReifyError::InvalidTargetUrl("invalid HTTP URL".into()))?;
        if !matches!(url.scheme(), "http" | "https")
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
        {
            return Err(ReifyError::InvalidTargetUrl("unsupported HTTP URL".into()));
        }
        let method = Method::from_bytes(method.as_bytes())
            .map_err(|_| ReifyError::ProtocolViolation("invalid HTTP method".into()))?;
        if method.as_str().eq_ignore_ascii_case("CONNECT")
            || method.as_str().eq_ignore_ascii_case("TRACE")
        {
            return Err(ReifyError::ProtocolViolation(
                "unsupported HTTP method".into(),
            ));
        }
        let pairs: Vec<(String, String)> = decode(headers_json)?;
        if pairs.len() > MAX_HEADERS {
            return Err(ReifyError::CapacityExceeded("binding request headers"));
        }
        let mut bytes = 0;
        let mut headers = HeaderMap::new();
        for (name, value) in pairs {
            bytes += name.len() + value.len();
            if bytes > MAX_HEADER_BYTES {
                return Err(ReifyError::CapacityExceeded("binding request header bytes"));
            }
            let name = HeaderName::from_bytes(name.as_bytes()).map_err(|_| header_error())?;
            if matches!(
                name.as_str(),
                "host"
                    | "connection"
                    | "upgrade"
                    | "content-length"
                    | "transfer-encoding"
                    | "te"
                    | "trailer"
                    | "keep-alive"
            ) || name.as_str().starts_with("proxy-")
            {
                return Err(header_error());
            }
            let value = HeaderValue::from_str(&value).map_err(|_| header_error())?;
            headers.append(name, value);
        }
        let mut request = owner.client.request(method, url).headers(headers);
        if let Some(body) = body {
            request = request.body(body.to_vec());
        }
        let request = request
            .build()
            .map_err(|_| ReifyError::ProtocolViolation("cannot construct HTTP request".into()))?;
        Ok(PendingRequest {
            owner,
            request,
            deadline,
            max_bytes: self.0.options.max_response_bytes as usize,
            _exchange: exchange,
        })
    }
}

impl PendingRequest {
    pub(crate) fn deadline(&self) -> Instant {
        self.deadline
    }
    /// Run on the adapter's persistent Tokio runtime. One deadline spans runtime
    /// scheduling, headers, and the complete body. Dropping the future cancels it.
    pub async fn execute(self) -> Result<HttpResponse, ReifyError> {
        tokio::time::timeout_at(self.deadline, async {
            let mut response = self
                .owner
                .client
                .execute(self.request, self.deadline, EarlyDataPolicy::Disabled)
                .await?;
            let status = response.status().as_u16();
            let protocol = format!("{:?}", response.version());
            let mut headers = Vec::new();
            let mut bytes = 0;
            for (name, value) in response.headers() {
                bytes += name.as_str().len() + value.as_bytes().len();
                if headers.len() >= MAX_HEADERS || bytes > MAX_HEADER_BYTES {
                    return Err(ReifyError::CapacityExceeded("binding response headers"));
                }
                headers.push((name.as_str().to_owned(), value.as_bytes().to_vec()));
            }
            let mut body = Vec::new();
            while let Some(chunk) = response.chunk().await.map_err(|_| unavailable())? {
                if chunk.len() > self.max_bytes.saturating_sub(body.len()) {
                    return Err(ReifyError::CapacityExceeded("binding response bytes"));
                }
                body.extend_from_slice(&chunk);
            }
            Ok(HttpResponse {
                status,
                protocol,
                headers,
                body,
            })
        })
        .await
        .map_err(|_| unavailable())?
    }
}

fn unavailable() -> ReifyError {
    ReifyError::ExecutionError("binding client or HTTP exchange unavailable".into())
}
fn header_error() -> ReifyError {
    ReifyError::HeaderParseError("invalid binding HTTP headers".into())
}
