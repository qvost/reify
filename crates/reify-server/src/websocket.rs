//! JSON WebSocket framing over the shared, certificate-verified HTTP/1.1
//! transport. No detached reader tasks, redirects, caches, or replayed sends.
use crate::{
    failure,
    proxy::{MutationGuard, UpstreamChunks},
    resilience::Completion,
};
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt, stream};
use http::{HeaderMap, HeaderValue};
use reify_core::{ReifyError, domain::WebSocketSpec};
use reify_synth::compiler::PreparedTool;
use serde_json::Value;
use std::io::{self, Write};
use std::sync::{Arc, LazyLock};
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore},
    time::Instant,
};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{
        Message,
        client::IntoClientRequest,
        protocol::{Role, WebSocketConfig, frame::coding::CloseCode},
    },
};
use url::Url;

const MAX_SUBSCRIPTIONS: usize = 64;
static SLOTS: LazyLock<Arc<Semaphore>> =
    LazyLock::new(|| Arc::new(Semaphore::new(MAX_SUBSCRIPTIONS)));

pub(crate) fn shared_slots() -> Arc<Semaphore> {
    Arc::clone(&SLOTS)
}
pub(crate) fn reserve(slots: Arc<Semaphore>) -> Result<OwnedSemaphorePermit, ReifyError> {
    slots
        .try_acquire_owned()
        .map_err(|_| ReifyError::CapacityExceeded("WebSocket subscriptions"))
}

pub(crate) fn initial_messages(body: Option<&Value>) -> Result<Vec<String>, ReifyError> {
    let invalid = || {
        ReifyError::SchemaValidationError(
            "invalid or oversized WebSocket initialization sequence".into(),
        )
    };
    let Some(body) = body else {
        return Ok(Vec::new());
    };
    let messages = body
        .as_array()
        .filter(|messages| messages.len() <= WebSocketSpec::MAX_INITIAL_MESSAGES)
        .ok_or_else(invalid)?;
    let mut bytes = 0usize;
    let mut initial = Vec::with_capacity(messages.len());
    for message in messages {
        let mut writer = JsonBuffer {
            bytes: Vec::new(),
            limit: WebSocketSpec::MAX_INITIAL_BYTES
                .saturating_sub(bytes)
                .min(WebSocketSpec::MAX_MESSAGE_BYTES),
        };
        serde_json::to_writer(&mut writer, message).map_err(|_| invalid())?;
        let text = String::from_utf8(writer.bytes).map_err(|_| invalid())?;
        bytes = bytes.saturating_add(text.len());
        if text.len() > WebSocketSpec::MAX_MESSAGE_BYTES || bytes > WebSocketSpec::MAX_INITIAL_BYTES
        {
            return Err(invalid());
        }
        initial.push(text);
    }
    Ok(initial)
}
struct JsonBuffer {
    bytes: Vec<u8>,
    limit: usize,
}
impl Write for JsonBuffer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.bytes.len().saturating_add(bytes.len()) > self.limit {
            return Err(io::Error::other(
                "WebSocket initialization byte limit exceeded",
            ));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(crate) fn handshake_headers(
    url: &Url,
    spec: &WebSocketSpec,
    auth: &HeaderMap,
) -> Result<HeaderMap, ReifyError> {
    spec.validate()?;
    if auth.keys().any(|name| {
        matches!(name.as_str(), "origin" | "host" | "connection" | "upgrade")
            || name.as_str().starts_with("sec-websocket-")
    }) {
        return Err(failure("reserved WebSocket credential header"));
    }
    let mut ws = url.clone();
    ws.set_scheme(match url.scheme() {
        "http" => "ws",
        "https" => "wss",
        _ => return Err(failure("invalid WebSocket URL")),
    })
    .map_err(|_| failure("invalid WebSocket URL"))?;
    let mut headers = ws
        .as_str()
        .into_client_request()
        .map_err(|_| failure("cannot construct WebSocket handshake"))?
        .into_parts()
        .0
        .headers;
    headers.extend(auth.clone());
    headers.insert(
        "origin",
        HeaderValue::from_str(&spec.origin).map_err(|_| failure("invalid WebSocket origin"))?,
    );
    if let Some(protocol) = &spec.subprotocol {
        headers.insert(
            "sec-websocket-protocol",
            HeaderValue::from_str(protocol).map_err(|_| failure("invalid WebSocket protocol"))?,
        );
    }
    Ok(headers)
}

pub(crate) struct Upgrade {
    pub response: reqwest::Response,
    pub completion: Completion,
    pub expected_accept: String,
    pub protocol: Option<String>,
    pub initial: Vec<String>,
    pub deadline: Instant,
    pub permit: OwnedSemaphorePermit,
    pub mutation: MutationGuard,
    pub prepared: PreparedTool,
}

pub(crate) async fn upgrade(input: Upgrade) -> Result<UpstreamChunks, ReifyError> {
    let Upgrade {
        response,
        completion,
        expected_accept,
        protocol,
        initial,
        deadline,
        permit,
        mutation,
        prepared,
    } = input;
    let headers = response.headers();
    let single = |name: &str| {
        let mut values = headers.get_all(name).iter();
        let value = values.next()?.to_str().ok()?;
        values.next().is_none().then_some(value)
    };
    let tokens = |name: &str, expected: &str| {
        headers
            .get_all(name)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .flat_map(|value| value.split(','))
            .any(|value| value.trim().eq_ignore_ascii_case(expected))
    };
    if response.status() != http::StatusCode::SWITCHING_PROTOCOLS
        || !tokens("upgrade", "websocket")
        || !tokens("connection", "upgrade")
        || single("sec-websocket-accept") != Some(expected_accept.as_str())
        || match protocol.as_deref() {
            Some(protocol) => single("sec-websocket-protocol") != Some(protocol),
            None => headers.contains_key("sec-websocket-protocol"),
        }
        || headers.contains_key("sec-websocket-extensions")
    {
        completion.failure();
        return Err(failure("upstream rejected WebSocket handshake"));
    }
    let upgraded = match tokio::time::timeout_at(deadline, response.upgrade()).await {
        Ok(Ok(upgraded)) => upgraded,
        _ => {
            completion.failure();
            return Err(failure("WebSocket upgrade failed or timed out"));
        }
    };
    let config = WebSocketConfig {
        write_buffer_size: 0,
        max_write_buffer_size: WebSocketSpec::MAX_MESSAGE_BYTES + 1024,
        max_message_size: Some(WebSocketSpec::MAX_MESSAGE_BYTES),
        max_frame_size: Some(WebSocketSpec::MAX_MESSAGE_BYTES),
        ..Default::default()
    };
    let mut socket = WebSocketStream::from_raw_socket(upgraded, Role::Client, Some(config)).await;
    let graphql = protocol.as_deref() == Some("graphql-transport-ws");
    let (initial, graphql_pending) = if graphql {
        if initial.len() != 2 {
            return Err(failure(
                "GraphQL WebSocket requires initialization and one operation",
            ));
        }
        let init: Value = serde_json::from_str(&initial[0])?;
        let subscribe: Value = serde_json::from_str(&initial[1])?;
        if init["type"] != "connection_init"
            || subscribe["type"] != "subscribe"
            || subscribe["id"] != "reify"
        {
            return Err(failure("invalid GraphQL WebSocket sequence"));
        }
        (vec![initial[0].clone()], Some(initial[1].clone()))
    } else {
        (initial, None)
    };
    for message in initial {
        if !matches!(
            tokio::time::timeout_at(deadline, socket.send(Message::Text(message))).await,
            Ok(Ok(()))
        ) {
            completion.failure();
            return Err(failure("WebSocket initialization failed or timed out"));
        }
    }
    let session = Session {
        socket,
        completion: Some(completion),
        deadline,
        size: 0,
        count: 0,
        controls: 0,
        prepared,
        graphql,
        graphql_pending,
        _mutation: mutation,
        _permit: permit,
    };
    Ok(Box::pin(stream::unfold(
        Some(session),
        |session| async move {
            let mut session = session?;
            match session.next().await {
                Ok(Some(message)) => Some((Ok(message), Some(session))),
                Ok(None) => {
                    if let Some(completion) = session.completion.take() {
                        completion.success();
                    }
                    None
                }
                Err(error) => {
                    if let Some(completion) = session.completion.take() {
                        completion.failure();
                    }
                    Some((Err(error), None))
                }
            }
        },
    )))
}

struct Session {
    socket: WebSocketStream<reqwest::Upgraded>,
    completion: Option<Completion>,
    deadline: Instant,
    size: usize,
    count: usize,
    controls: usize,
    prepared: PreparedTool,
    graphql: bool,
    graphql_pending: Option<String>,
    // Socket is destroyed before its cache fence and capacity reservation.
    _mutation: MutationGuard,
    _permit: OwnedSemaphorePermit,
}
impl Session {
    async fn next(&mut self) -> Result<Option<Bytes>, &'static str> {
        loop {
            let message = match tokio::time::timeout_at(self.deadline, self.socket.next()).await {
                Ok(Some(Ok(message))) => message,
                Ok(None) => return Err("WebSocket closed without a close frame"),
                Ok(Some(Err(_))) => return Err("cannot read upstream WebSocket message"),
                Err(_) => return Err("WebSocket subscription deadline exceeded"),
            };
            match message {
                Message::Text(text) => {
                    if (!self.graphql && self.count >= WebSocketSpec::MAX_MESSAGES)
                        || self.size.saturating_add(text.len()) > WebSocketSpec::MAX_RESPONSE_BYTES
                    {
                        return Err("WebSocket subscription message or byte limit exceeded");
                    }
                    let value: Value =
                        serde_json::from_str(&text).map_err(|_| "WebSocket message is not JSON")?;
                    if self.graphql {
                        self.controls += 1;
                        self.size += text.len();
                        if self.controls > 1024 {
                            return Err("GraphQL control message limit exceeded");
                        }
                        match value["type"].as_str() {
                            Some("connection_ack") => {
                                let subscribe = self
                                    .graphql_pending
                                    .take()
                                    .ok_or("duplicate GraphQL connection_ack")?;
                                if !matches!(
                                    tokio::time::timeout_at(
                                        self.deadline,
                                        self.socket.send(Message::Text(subscribe))
                                    )
                                    .await,
                                    Ok(Ok(()))
                                ) {
                                    return Err("cannot send GraphQL subscription");
                                }
                                continue;
                            }
                            Some("ping") => {
                                let mut pong = serde_json::json!({"type":"pong"});
                                if let Some(payload) = value.get("payload") {
                                    pong["payload"] = payload.clone();
                                }
                                if !matches!(
                                    tokio::time::timeout_at(
                                        self.deadline,
                                        self.socket.send(Message::Text(pong.to_string()))
                                    )
                                    .await,
                                    Ok(Ok(()))
                                ) {
                                    return Err("cannot acknowledge GraphQL ping");
                                }
                                continue;
                            }
                            Some("pong") => continue,
                            Some("complete")
                                if self.graphql_pending.is_none() && value["id"] == "reify" =>
                            {
                                let _ =
                                    tokio::time::timeout_at(self.deadline, self.socket.close(None))
                                        .await;
                                return Ok(None);
                            }
                            Some("error") => return Err("GraphQL subscription operation failed"),
                            Some("next")
                                if self.graphql_pending.is_none() && value["id"] == "reify" =>
                            {
                                if self.count >= WebSocketSpec::MAX_MESSAGES {
                                    return Err("GraphQL message limit exceeded");
                                }
                                let payload = value
                                    .get("payload")
                                    .filter(|v| v.is_object())
                                    .ok_or("invalid GraphQL next payload")?;
                                self.prepared
                                    .validate_websocket_message(payload)
                                    .map_err(|_| "GraphQL payload differs from output schema")?;
                                self.count += 1;
                                return Ok(Some(Bytes::from(
                                    serde_json::to_vec(payload)
                                        .map_err(|_| "cannot serialize GraphQL result")?,
                                )));
                            }
                            _ => return Err("invalid GraphQL WebSocket protocol sequence"),
                        }
                    }
                    self.prepared
                        .validate_websocket_message(&value)
                        .map_err(|_| "WebSocket message differs from observed schema")?;
                    self.count += 1;
                    self.size += text.len();
                    return Ok(Some(Bytes::from(text)));
                }
                Message::Ping(_) | Message::Pong(_) => {
                    self.controls += 1;
                    if self.controls > 1024 {
                        return Err("WebSocket control frame limit exceeded");
                    }
                    // Tungstenite queues pong replies; flush without replaying any application message.
                    if !matches!(
                        tokio::time::timeout_at(self.deadline, self.socket.flush()).await,
                        Ok(Ok(()))
                    ) {
                        return Err("cannot acknowledge WebSocket control frame");
                    }
                }
                Message::Close(frame) => {
                    if self.graphql {
                        return Err("GraphQL WebSocket closed before complete");
                    }
                    if frame.as_ref().is_some_and(|frame| {
                        !matches!(frame.code, CloseCode::Normal | CloseCode::Away)
                    }) {
                        return Err("upstream closed WebSocket with an error");
                    }
                    let _ = tokio::time::timeout_at(self.deadline, self.socket.flush()).await;
                    return Ok(None);
                }
                _ => return Err("unsupported non-text WebSocket message"),
            }
        }
    }
}
