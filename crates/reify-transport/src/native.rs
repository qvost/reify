use crate::{
    EarlyData,
    body::NativeBody,
    failure, quic,
    settings::{Peer, Sessions, Vault},
};
use bytes::Bytes;
use http::{Method, StatusCode, header};
use reify_core::ReifyError;
use std::{
    sync::{Arc, OnceLock},
    time::Duration,
};
use tokio::{sync::OnceCell, task::JoinHandle};

type Sender = h3::client::SendRequest<quic::Open, Bytes>;
type Driver = h3::client::Connection<quic::Connection, Bytes>;

pub(crate) struct Endpoints {
    v4: Option<quinn::Endpoint>,
    v6: Option<quinn::Endpoint>,
}
impl Endpoints {
    pub(crate) fn new() -> Result<Self, ReifyError> {
        let v4 = quinn::Endpoint::client(([0, 0, 0, 0], 0).into()).ok();
        let v6 = quinn::Endpoint::client(([0u16; 8], 0).into()).ok();
        if v4.is_none() && v6.is_none() {
            return Err(failure("cannot bind QUIC endpoint"));
        }
        Ok(Self { v4, v6 })
    }
}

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
pub(crate) struct Fresh {
    raw: quinn::Connection,
    sender: Option<Sender>,
    driver: Option<Driver>,
    acceptance: Option<quinn::ZeroRttAccepted>,
    sessions: Arc<Sessions>,
    armed: bool,
}
pub(crate) enum ConfirmError {
    Rejected,
    Failed(ReifyError),
}
pub(crate) enum DialError {
    Unavailable,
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
    pub(crate) fn early(&self) -> bool {
        self.acceptance.is_some()
    }
    pub(crate) fn remembered_limit(&self) -> Option<u64> {
        self.sessions
            .resumed
            .get()
            .map(|settings| settings.header_limit())
    }
    pub(crate) async fn request(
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
    pub(crate) async fn confirm(mut self) -> Result<Arc<Session>, ConfirmError> {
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
        Ok(session)
    }
}

/// No request has been sent while this function is running.
pub(crate) async fn connect(
    endpoints: &OnceCell<Endpoints>,
    tls: &rustls::ClientConfig,
    vault: Arc<Vault>,
    url: &url::Url,
    early: bool,
) -> Result<Fresh, DialError> {
    let endpoints = endpoints
        .get_or_try_init(|| async { Endpoints::new() })
        .await
        .map_err(|_| DialError::Unavailable)?;
    let host = url
        .host_str()
        .ok_or_else(|| failure("HTTP origin has no host"))?;
    let port = url
        .port_or_known_default()
        .ok_or_else(|| failure("HTTP origin has no port"))?;
    let sessions = Arc::new(Sessions {
        vault,
        peer: Arc::new(Peer::default()),
        resumed: OnceLock::new(),
    });
    let mut tls = tls.clone();
    tls.alpn_protocols = vec![b"h3".to_vec()];
    tls.enable_early_data = early;
    tls.resumption = rustls::client::Resumption::store(sessions.clone());
    let crypto = quinn::crypto::rustls::QuicClientConfig::try_from(tls)
        .map_err(|_| failure("cannot configure QUIC TLS"))?;
    let mut config = quinn::ClientConfig::new(Arc::new(crypto));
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
    config.transport_config(Arc::new(transport));
    let mut addresses = tokio::net::lookup_host((host, port))
        .await
        .map_err(|_| DialError::Unavailable)?;
    let address = addresses
        .find(|address| {
            if address.is_ipv4() {
                endpoints.v4.is_some()
            } else {
                endpoints.v6.is_some()
            }
        })
        .ok_or_else(|| failure("no supported QUIC address"))?;
    let endpoint = if address.is_ipv4() {
        &endpoints.v4
    } else {
        &endpoints.v6
    };
    let connecting = endpoint
        .as_ref()
        .ok_or_else(|| failure("QUIC endpoint unavailable"))?
        .connect_with(config, address, host)
        .map_err(|_| failure("cannot start QUIC connection"))?;
    let (raw, acceptance) = if early {
        match connecting.into_0rtt() {
            Ok((raw, acceptance)) => (raw, Some(acceptance)),
            Err(connecting) => (connecting.await.map_err(dial_error)?, None),
        }
    } else {
        (connecting.await.map_err(dial_error)?, None)
    };
    // Guard raw ownership even if building critical streams is canceled.
    let mut fresh = Fresh {
        raw,
        sender: None,
        driver: None,
        acceptance,
        sessions,
        armed: true,
    };
    let (driver, sender) = h3::client::builder()
        .max_field_section_size(65536)
        .send_grease(false)
        .build(quic::Connection::new(
            fresh.raw.clone(),
            Some(fresh.sessions.peer.clone()),
        ))
        .await
        .map_err(|_| failure("cannot initialize HTTP/3"))?;
    fresh.driver = Some(driver);
    fresh.sender = Some(sender);
    Ok(fresh)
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
        if !head.status().is_informational() {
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
