use crate::{
    EarlyData, EarlyDataPolicy, Network,
    body::NativeBody,
    budget, early_eligible, failure, header_size, quic,
    settings::{Sessions, Vault},
};
use bytes::Bytes;
use http::{Method, StatusCode, header};
use reify_core::ReifyError;
use std::sync::Arc;
use tokio::{task::JoinHandle, time::Instant};

mod dial;
pub(crate) use dial::Endpoints;

type Sender = h3::client::SendRequest<quic::Open, Bytes>;
type Driver = h3::client::Connection<quic::Connection, Bytes>;

pub(crate) struct Session {
    pub(crate) raw: quinn::Connection,
    sender: Sender,
    driver: JoinHandle<()>,
}
impl Drop for Session {
    fn drop(&mut self) {
        self.raw
            .close(quinn::VarInt::from_u32(0x100), b"pool connection released");
        self.driver.abort();
    }
}
struct Fresh {
    raw: quinn::Connection,
    sender: Option<Sender>,
    driver: Option<Driver>,
    acceptance: Option<quinn::ZeroRttAccepted>,
    sessions: Arc<Sessions>,
    armed: bool,
}
enum ConfirmError {
    Rejected,
    Failed(ReifyError),
}
#[derive(Debug)]
pub(crate) enum DialError {
    Unavailable,
    LocalCapacity,
    Fatal(ReifyError),
}
impl From<ReifyError> for DialError {
    fn from(error: ReifyError) -> Self {
        Self::Fatal(error)
    }
}
fn dial_error(error: quinn::ConnectionError) -> DialError {
    match error {
        // QUIC crypto errors include certificate/hostname verification failures.
        // Fail closed rather than masking them with a different TLS connection.
        quinn::ConnectionError::TransportError(_) => {
            DialError::Fatal(failure("QUIC TLS or transport validation failed"))
        }
        _ => DialError::Unavailable,
    }
}
impl Drop for Fresh {
    fn drop(&mut self) {
        if self.armed {
            self.raw.close(
                quinn::VarInt::from_u32(0x10c),
                b"canceled unpublished connection",
            );
        }
    }
}
impl Fresh {
    fn early(&self) -> bool {
        self.acceptance.is_some()
    }
    async fn initialize(mut self) -> Result<Self, DialError> {
        let (driver, sender) = h3::client::builder()
            .max_field_section_size(65536)
            .send_grease(false)
            .build(quic::Connection::new(
                self.raw.clone(),
                Some(self.sessions.peer.clone()),
            ))
            .await
            .map_err(|_| failure("cannot initialize HTTP/3"))?;
        self.driver = Some(driver);
        self.sender = Some(sender);
        Ok(self)
    }
    async fn request(
        &self,
        request: &reqwest::Request,
        early: bool,
    ) -> Result<NativeBody, ReifyError> {
        let sender = self
            .sender
            .as_ref()
            .ok_or_else(|| failure("HTTP/3 sender unavailable"))?;
        send(sender.clone(), request, early).await
    }
    async fn confirm(mut self) -> Result<Arc<Session>, ConfirmError> {
        let early = self.acceptance.is_some();
        if let Some(accepted) = self.acceptance.take()
            && !accepted.await
        {
            return if self.raw.close_reason().is_none() {
                Err(ConfirmError::Rejected)
            } else {
                Err(ConfirmError::Failed(failure("QUIC handshake failed")))
            };
        }
        let handshake = self
            .raw
            .handshake_data()
            .and_then(|data| data.downcast::<quinn::crypto::rustls::HandshakeData>().ok());
        if !handshake.is_some_and(|data| data.protocol.as_deref() == Some(b"h3")) {
            return Err(ConfirmError::Failed(failure(
                "HTTP/3 ALPN negotiation failed",
            )));
        }
        let mut driver = self
            .driver
            .take()
            .ok_or_else(|| ConfirmError::Failed(failure("HTTP/3 driver unavailable")))?;
        let sender = self
            .sender
            .take()
            .ok_or_else(|| ConfirmError::Failed(failure("HTTP/3 sender unavailable")))?;
        let session = Arc::new(Session {
            raw: self.raw.clone(),
            sender,
            driver: tokio::spawn(async move {
                let _ = driver.wait_idle().await;
            }),
        });
        self.armed = false;
        if early {
            let current = self.sessions.peer.get().await;
            if !self
                .sessions
                .resumed
                .get()
                .is_some_and(|previous| current.compatible(*previous))
            {
                session.raw.close(
                    quinn::VarInt::from_u32(0x109),
                    b"incompatible early SETTINGS",
                );
                return Err(ConfirmError::Failed(failure(
                    "incompatible resumed HTTP/3 SETTINGS",
                )));
            }
        }
        self.sessions.select();
        Ok(session)
    }
}

pub(crate) struct Sent {
    pub(crate) session: Arc<Session>,
    pub(crate) body: NativeBody,
    pub(crate) early: EarlyData,
}

/// Select a transport before committing the single cold application request.
pub(crate) async fn first(
    network: &Network,
    vault: Arc<Vault>,
    request: &reqwest::Request,
    deadline: Instant,
    dial_deadline: Instant,
    policy: EarlyDataPolicy,
) -> Result<Sent, DialError> {
    let mut flight = dial::Flight::resolve(network, vault, request.url(), dial_deadline).await?;
    first_on(&mut flight, request, deadline, policy).await
}

// Resolution and proven rejection share this flight; only it may dispatch.
async fn first_on(
    flight: &mut dial::Flight<'_>,
    request: &reqwest::Request,
    deadline: Instant,
    policy: EarlyDataPolicy,
) -> Result<Sent, DialError> {
    let mut late = false;
    let mut early = EarlyData::NotAttempted;
    loop {
        let offer = (!late && early_eligible(request, policy)).then(|| header_size(request) + 43);
        let fresh = flight.connect(offer).await?;
        let sent = if fresh.early() {
            budget(deadline)?;
            Some(fresh.request(request, true).await)
        } else {
            None
        };
        let session = match fresh.confirm().await {
            Ok(session) => session,
            Err(ConfirmError::Rejected) if !late => {
                drop(sent);
                late = true;
                early = EarlyData::RejectedRecovered;
                continue;
            }
            Err(ConfirmError::Rejected) => {
                return Err(failure("repeated QUIC early rejection").into());
            }
            Err(ConfirmError::Failed(error)) => return Err(error.into()),
        };
        let body = if let Some(sent) = sent {
            early = EarlyData::Accepted;
            sent?
        } else {
            budget(deadline)?;
            session.request(request).await?
        };
        return Ok(Sent {
            session,
            body,
            early,
        });
    }
}
async fn send(
    mut sender: Sender,
    request: &reqwest::Request,
    early: bool,
) -> Result<NativeBody, ReifyError> {
    let mut head = http::Request::builder()
        .method(request.method().clone())
        .uri(request.url().as_str());
    let fields = head
        .headers_mut()
        .ok_or_else(|| failure("invalid HTTP/3 request"))?;
    *fields = request.headers().clone();
    fields.remove(header::HOST);
    if early {
        fields.insert("early-data", http::HeaderValue::from_static("1"));
    }
    let stream = sender
        .send_request(
            head.body(())
                .map_err(|_| failure("invalid HTTP/3 request"))?,
        )
        .await
        .map_err(|_| failure("HTTP/3 request dispatch failed"))?;
    let mut body = NativeBody::new(stream);
    body.stream
        .finish()
        .await
        .map_err(|_| failure("HTTP/3 request completion failed"))?;
    Ok(body)
}
impl Session {
    pub(crate) async fn request(
        self: &Arc<Self>,
        request: &reqwest::Request,
    ) -> Result<NativeBody, ReifyError> {
        let mut body = send(self.sender.clone(), request, false).await?;
        body.session = Some(self.clone());
        Ok(body)
    }
}
pub(crate) async fn response(
    mut body: NativeBody,
    request: &reqwest::Request,
    session: Arc<Session>,
    early: EarlyData,
) -> Result<(http::Response<NativeBody>, EarlyData), ReifyError> {
    body.session = Some(session);
    let mut head = body
        .stream
        .recv_response()
        .await
        .map_err(|_| failure("HTTP/3 response headers failed"))?;
    for _ in 0..8 {
        if !head.status().is_informational()
            || head.status() == StatusCode::SWITCHING_PROTOCOLS
            || forbidden(head.headers())
            || head.headers().contains_key(header::CONTENT_LENGTH)
        {
            break;
        }
        head = body
            .stream
            .recv_response()
            .await
            .map_err(|_| failure("HTTP/3 informational response failed"))?;
    }
    if head.status().is_informational() || forbidden(head.headers()) {
        return Err(failure("invalid HTTP/3 response headers"));
    }
    let no_body = request.method() == Method::HEAD
        || matches!(
            head.status(),
            StatusCode::NO_CONTENT | StatusCode::NOT_MODIFIED
        );
    let declared = content_length(head.headers())?;
    body.length(if no_body { Some(0) } else { declared });
    *head.version_mut() = http::Version::HTTP_3;
    Ok((head.map(|_| body), early))
}
pub(crate) fn forbidden(headers: &http::HeaderMap) -> bool {
    [
        "connection",
        "proxy-connection",
        "keep-alive",
        "transfer-encoding",
        "upgrade",
        "te",
    ]
    .iter()
    .any(|name| headers.contains_key(*name))
}
pub(crate) fn content_length(headers: &http::HeaderMap) -> Result<Option<u64>, ReifyError> {
    let mut values = headers.get_all(header::CONTENT_LENGTH).iter();
    let Some(value) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some() {
        return Err(failure("ambiguous HTTP Content-Length"));
    }
    let value = value
        .to_str()
        .map_err(|_| failure("invalid HTTP Content-Length"))?;
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(failure("invalid HTTP Content-Length"));
    }
    Ok(Some(
        value
            .parse()
            .map_err(|_| failure("invalid HTTP Content-Length"))?,
    ))
}
