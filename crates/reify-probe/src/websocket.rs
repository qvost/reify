//! Bounded, page-session-local CDP WebSocket correlation. Only successful
//! handshakes and complete JSON text messages become synthesis observations.
use crate::{auth::AuthExtractor, cdp::CdpEvent, engine::headers, filter};
use chrono::Utc;
use reify_core::domain::{CapturedFrame, ResourceType, WebSocketSpec};
use serde_json::Value;
use std::collections::HashMap;
use url::Url;
use uuid::Uuid;

const MAX_CONNECTIONS: usize = 32;
const MAX_FRAMES: usize = 512;

#[derive(Default)]
pub(crate) struct Capture {
    connections: HashMap<String, Connection>,
    admitted: usize,
}
struct Connection {
    frame: CapturedFrame,
    sent: Vec<Value>,
    sent_bytes: usize,
    received: usize,
    received_bytes: usize,
}
impl Capture {
    pub(crate) fn event(
        &mut self,
        event: &mut CdpEvent,
        (scope, target): (&Url, &Url),
        auth: &mut AuthExtractor,
        completed: &mut Vec<(u64, CapturedFrame)>,
        next: &mut u64,
    ) -> Option<()> {
        let p = &mut event.params;
        let id = p.get("requestId")?.as_str()?.to_owned();
        match event.method.as_str() {
            "Network.webSocketCreated" => {
                self.connections.remove(&id);
                if self.admitted >= MAX_CONNECTIONS {
                    return None;
                }
                let url = Url::parse(p.get("url")?.as_str()?).ok()?;
                let mut http_url = url.clone();
                let scheme = match url.scheme() {
                    "ws" => "http",
                    "wss" => "https",
                    _ => return None,
                };
                http_url.set_scheme(scheme).ok()?;
                if !url.username().is_empty()
                    || url.password().is_some()
                    || url.fragment().is_some()
                    || !(filter::is_first_party(scope, &http_url)
                        || filter::is_first_party(target, &http_url))
                    || filter::is_noise(&http_url, "")
                {
                    return None;
                }
                self.admitted += 1;
                self.connections.insert(
                    id,
                    Connection {
                        frame: CapturedFrame {
                            id: Uuid::new_v4(),
                            url,
                            method: "GET".into(),
                            request_headers: HashMap::new(),
                            request_body: None,
                            status_code: 0,
                            response_headers: HashMap::new(),
                            response_body: None,
                            timestamp: Utc::now(),
                            resource_type: ResourceType::WebSocket,
                        },
                        sent: Vec::new(),
                        sent_bytes: 0,
                        received: 0,
                        received_bytes: 0,
                    },
                );
            }
            "Network.webSocketWillSendHandshakeRequest" => {
                let connection = self.connections.get_mut(&id)?;
                let mut request_headers = headers(p.get_mut("request")?.get_mut("headers")?);
                // Origin is handshake context, never an arbitrary credential header.
                let origin = request_headers.remove("origin")?;
                WebSocketSpec {
                    origin: origin.clone(),
                    subprotocol: None,
                }
                .validate()
                .ok()?;
                connection
                    .frame
                    .response_headers
                    .insert("x-reify-websocket-origin".into(), origin);
                auth.observe_headers(&request_headers, true);
                // Application messages always use JSON, independent of handshake headers.
                request_headers.insert("content-type".into(), "application/json".into());
                connection.frame.request_headers = request_headers;
            }
            "Network.webSocketHandshakeResponseReceived" => {
                let connection = self.connections.get_mut(&id)?;
                if p["response"]["status"].as_f64() != Some(101.0)
                    || !connection
                        .frame
                        .response_headers
                        .contains_key("x-reify-websocket-origin")
                {
                    self.connections.remove(&id);
                    return None;
                }
                let response_headers = headers(p.get_mut("response")?.get_mut("headers")?);
                if let Some(protocol) = response_headers.get("sec-websocket-protocol") {
                    let spec = WebSocketSpec {
                        origin: connection
                            .frame
                            .response_headers
                            .get("x-reify-websocket-origin")?
                            .clone(),
                        subprotocol: Some(protocol.clone()),
                    };
                    if spec.validate().is_err() {
                        self.connections.remove(&id);
                        return None;
                    }
                    connection
                        .frame
                        .response_headers
                        .insert("sec-websocket-protocol".into(), protocol.clone());
                }
                connection.frame.status_code = 101;
                connection
                    .frame
                    .response_headers
                    .insert("x-reify-stream".into(), "websocket".into());
            }
            "Network.webSocketFrameSent" | "Network.webSocketFrameReceived" => {
                let connection = self.connections.get_mut(&id)?;
                if connection.frame.status_code != 101 {
                    return None;
                }
                let response = &p["response"];
                match response["opcode"].as_u64()? {
                    8..=10 => return Some(()), // Close/ping/pong are not JSON messages.
                    1 => {}
                    _ => {
                        self.connections.remove(&id);
                        return None;
                    }
                }
                let text = response["payloadData"].as_str()?;
                let payload = if text.len() <= WebSocketSpec::MAX_MESSAGE_BYTES {
                    serde_json::from_str::<Value>(text).ok()
                } else {
                    None
                };
                let Some(payload) = payload else {
                    self.connections.remove(&id);
                    return None;
                };
                if event.method == "Network.webSocketFrameSent" {
                    if connection.sent.len() >= WebSocketSpec::MAX_INITIAL_MESSAGES
                        || connection.sent_bytes.saturating_add(text.len())
                            > WebSocketSpec::MAX_INITIAL_BYTES
                    {
                        self.connections.remove(&id);
                        return None;
                    }
                    connection.sent_bytes += text.len();
                    connection.sent.push(payload);
                } else {
                    if completed.len() >= MAX_FRAMES
                        || *next >= MAX_FRAMES as u64
                        || connection.received >= WebSocketSpec::MAX_MESSAGES
                        || connection.received_bytes.saturating_add(text.len())
                            > WebSocketSpec::MAX_RESPONSE_BYTES
                    {
                        return None;
                    }
                    let mut frame = connection.frame.clone();
                    frame.id = Uuid::new_v4();
                    frame.timestamp = Utc::now();
                    frame.request_body = (!connection.sent.is_empty())
                        .then(|| Value::Array(connection.sent.clone()));
                    frame.response_body = Some(payload);
                    completed.push((*next, frame));
                    *next += 1;
                    connection.received += 1;
                    connection.received_bytes += text.len();
                }
            }
            "Network.webSocketClosed" | "Network.webSocketFrameError" => {
                self.connections.remove(&id);
            }
            _ => {}
        }
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct Fixture {
        capture: Capture,
        auth: AuthExtractor,
        completed: Vec<(u64, CapturedFrame)>,
        next: u64,
        scope: Url,
    }
    impl Fixture {
        fn new() -> Self {
            Self {
                capture: Capture::default(),
                auth: AuthExtractor::default(),
                completed: Vec::new(),
                next: 0,
                scope: Url::parse("https://example.com").unwrap(),
            }
        }
        fn event(&mut self, method: &str, params: Value) {
            let mut event = CdpEvent {
                method: format!("Network.{method}"),
                params,
                session_id: Some("page".into()),
            };
            let _ = self.capture.event(
                &mut event,
                (&self.scope, &self.scope),
                &mut self.auth,
                &mut self.completed,
                &mut self.next,
            );
        }
        fn connect(&mut self, id: &str, url: &str) {
            self.event("webSocketCreated", json!({"requestId":id,"url":url}));
            self.event("webSocketWillSendHandshakeRequest", json!({"requestId":id,"request":{"headers":{"Origin":"https://example.com","Authorization":"Bearer secret"}}}));
            self.event("webSocketHandshakeResponseReceived", json!({"requestId":id,"response":{"status":101,"headers":{"Sec-WebSocket-Protocol":"json.v1"}}}));
        }
        fn message(&mut self, id: &str, sent: bool, opcode: u8, text: &str) {
            self.event(
                if sent {
                    "webSocketFrameSent"
                } else {
                    "webSocketFrameReceived"
                },
                json!({"requestId":id,"response":{"opcode":opcode,"payloadData":text}}),
            );
        }
    }

    #[test]
    fn cdp_correlates_handshakes_messages_and_closes_without_cross_connection_payloads() {
        let mut fixture = Fixture::new();
        fixture.connect("a", "wss://example.com/quotes");
        fixture.connect("b", "wss://api.example.com/updates");
        fixture.message("a", true, 1, r#"{"subscribe":"quotes"}"#);
        fixture.message("b", false, 1, r#"{"sequence":1}"#);
        fixture.message("a", false, 1, r#"{"price":2.5}"#);
        fixture.message("a", false, 9, "heartbeat");
        fixture.message("a", false, 1, r#"{"price":3.5}"#);
        assert_eq!(fixture.completed.len(), 3);
        assert_eq!(fixture.completed[0].1.request_body, None);
        assert_eq!(
            fixture.completed[1].1.request_body,
            Some(json!([{"subscribe":"quotes"}]))
        );
        assert!(
            fixture
                .completed
                .iter()
                .all(|(_, frame)| frame.is_websocket())
        );
        assert_ne!(fixture.completed[1].1.id, fixture.completed[2].1.id);
        assert_eq!(
            fixture.completed[2].1.response_body,
            Some(json!({"price":3.5}))
        );
        fixture.event("webSocketClosed", json!({"requestId":"a"}));
        fixture.message("a", false, 1, "{}");
        assert_eq!(fixture.completed.len(), 3);
        assert_eq!(fixture.capture.connections.len(), 1);
        assert_eq!(
            fixture.auth.finish().authorization_header.as_deref(),
            Some("Bearer secret")
        );
    }

    #[test]
    fn failed_foreign_and_malformed_cdp_observations_do_not_create_replayable_frames() {
        for url in [
            "wss://example.com.evil/quotes",
            "ws://user:secret@example.com/quotes",
            "ftp://example.com/quotes",
            "wss://example.com/telemetry",
        ] {
            let mut fixture = Fixture::new();
            fixture.connect("a", url);
            fixture.message("a", false, 1, "{}");
            assert!(fixture.completed.is_empty());
            assert!(fixture.auth.finish().authorization_header.is_none());
        }
        for payload in [
            json!(null),
            json!(false),
            json!("malformed"),
            json!([]),
            json!({}),
            json!({"requestId":"a","request":true,"response":1}),
        ] {
            let mut fixture = Fixture::new();
            for method in [
                "webSocketCreated",
                "webSocketWillSendHandshakeRequest",
                "webSocketHandshakeResponseReceived",
                "webSocketFrameSent",
                "webSocketFrameReceived",
                "webSocketClosed",
            ] {
                fixture.event(method, payload.clone());
            }
            assert!(fixture.completed.is_empty());
        }
        let mut fixture = Fixture::new();
        fixture.connect("a", "wss://example.com/quotes");
        fixture.event(
            "webSocketHandshakeResponseReceived",
            json!({"requestId":"a","response":{"status":403,"headers":{}}}),
        );
        fixture.message("a", false, 1, "{}");
        assert!(fixture.completed.is_empty());
        for (opcode, payload) in [(2, "e30="), (1, "not json"), (0, "{}"), (1, "{")] {
            let mut fixture = Fixture::new();
            fixture.connect("a", "wss://example.com/quotes");
            fixture.message("a", true, opcode, payload);
            fixture.message("a", false, 1, "{}");
            assert!(fixture.completed.is_empty());
        }
    }

    #[test]
    fn websocket_capture_bounds_connection_churn_outgoing_sequences_and_incoming_messages() {
        let mut fixture = Fixture::new();
        for index in 0..MAX_CONNECTIONS + 10 {
            fixture.connect(&index.to_string(), "wss://example.com/quotes");
        }
        assert_eq!(fixture.capture.connections.len(), MAX_CONNECTIONS);
        for index in 0..MAX_CONNECTIONS {
            fixture.event("webSocketClosed", json!({"requestId":index.to_string()}));
        }
        fixture.connect("new", "wss://example.com/quotes");
        assert!(fixture.capture.connections.is_empty());
        let mut fixture = Fixture::new();
        fixture.connect("a", "wss://example.com/quotes");
        for _ in 0..WebSocketSpec::MAX_INITIAL_MESSAGES + 1 {
            fixture.message("a", true, 1, "{}");
        }
        fixture.message("a", false, 1, "{}");
        assert!(fixture.completed.is_empty());
        let mut fixture = Fixture::new();
        fixture.connect("a", "wss://example.com/quotes");
        for _ in 0..WebSocketSpec::MAX_MESSAGES + 20 {
            fixture.message("a", false, 1, "{}");
        }
        assert_eq!(fixture.completed.len(), WebSocketSpec::MAX_MESSAGES);
        assert_eq!(fixture.next as usize, WebSocketSpec::MAX_MESSAGES);
    }

    #[test]
    fn websocket_capture_bounds_total_bytes_and_rejects_oversized_messages() {
        let payload = json!({"text":"x".repeat(60_000)}).to_string();
        let mut fixture = Fixture::new();
        fixture.connect("a", "wss://example.com/quotes");
        for _ in 0..100 {
            fixture.message("a", false, 1, &payload);
        }
        assert_eq!(
            fixture.completed.len(),
            WebSocketSpec::MAX_RESPONSE_BYTES / payload.len()
        );
        let mut fixture = Fixture::new();
        fixture.connect("a", "wss://example.com/quotes");
        fixture.message("a", true, 1, &payload);
        fixture.message("a", true, 1, &payload);
        fixture.message("a", false, 1, "{}");
        assert!(fixture.completed.is_empty());
        let mut fixture = Fixture::new();
        fixture.connect("a", "wss://example.com/quotes");
        fixture.message(
            "a",
            false,
            1,
            &json!("x".repeat(WebSocketSpec::MAX_MESSAGE_BYTES)).to_string(),
        );
        assert!(fixture.completed.is_empty());
    }
}
