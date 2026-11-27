//! Bounded, page-session-local CDP WebSocket correlation. Only successful
//! handshakes and complete JSON text messages become synthesis observations.
use crate::{auth::AuthExtractor, cdp::CdpEvent, filter, metadata};
use chrono::Utc;
use reify_core::{
    ReifyError,
    domain::{CapturedFrame, ResourceType, WebSocketSpec},
};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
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
    graphql_operations: BTreeMap<String, Value>,
    graphql_ack: bool,
}
impl Capture {
    pub(crate) fn event(
        &mut self,
        event: &mut CdpEvent,
        (scope, target): (&Url, &Url),
        auth: &mut AuthExtractor,
        completed: &mut Vec<(u64, CapturedFrame)>,
        next: &mut u64,
    ) -> Result<(), ReifyError> {
        let p = &mut event.params;
        let Some(id) = p
            .get("requestId")
            .and_then(Value::as_str)
            .map(str::to_owned)
        else {
            return Ok(());
        };
        match event.method.as_str() {
            "Network.webSocketCreated" => {
                self.connections.remove(&id);
                if self.admitted >= MAX_CONNECTIONS {
                    return Ok(());
                }
                let Some(url) = p
                    .get("url")
                    .and_then(Value::as_str)
                    .and_then(|url| Url::parse(url).ok())
                else {
                    return Ok(());
                };
                let mut http_url = url.clone();
                let scheme = match url.scheme() {
                    "ws" => "http",
                    "wss" => "https",
                    _ => return Ok(()),
                };
                if http_url.set_scheme(scheme).is_err() {
                    return Ok(());
                }
                if !url.username().is_empty()
                    || url.password().is_some()
                    || url.fragment().is_some()
                    || !(filter::is_first_party(scope, &http_url)
                        || filter::is_first_party(target, &http_url))
                    || filter::is_noise(&http_url, "")
                {
                    return Ok(());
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
                        graphql_operations: BTreeMap::new(),
                        graphql_ack: false,
                    },
                );
            }
            "Network.webSocketWillSendHandshakeRequest" => {
                let Some(mut connection) = self.connections.remove(&id) else {
                    return Ok(());
                };
                let mut request_headers = metadata::headers(
                    p.get_mut("request")
                        .and_then(|request| request.get_mut("headers"))
                        .ok_or_else(metadata::invalid)?,
                )?;
                // Origin is handshake context, never an arbitrary credential header.
                let origin = request_headers
                    .remove("origin")
                    .ok_or_else(metadata::invalid)?;
                WebSocketSpec {
                    origin: origin.clone(),
                    subprotocol: None,
                }
                .validate()
                .map_err(|_| metadata::invalid())?;
                connection
                    .frame
                    .response_headers
                    .insert("x-reify-websocket-origin".into(), origin);
                auth.observe_headers(&request_headers, true);
                // Application messages always use JSON, independent of handshake headers.
                request_headers.insert("content-type".into(), "application/json".into());
                connection.frame.request_headers = request_headers;
                self.connections.insert(id, connection);
            }
            "Network.webSocketHandshakeResponseReceived" => {
                let Some(mut connection) = self.connections.remove(&id) else {
                    return Ok(());
                };
                let response = p
                    .get_mut("response")
                    .and_then(Value::as_object_mut)
                    .ok_or_else(metadata::invalid)?;
                let status =
                    metadata::status(response.get("status").ok_or_else(metadata::invalid)?)?;
                if status != 101
                    || !connection
                        .frame
                        .response_headers
                        .contains_key("x-reify-websocket-origin")
                {
                    return Ok(());
                }
                let response_headers =
                    metadata::headers(response.get_mut("headers").ok_or_else(metadata::invalid)?)?;
                if let Some(protocol) = response_headers.get("sec-websocket-protocol") {
                    let spec = WebSocketSpec {
                        origin: connection
                            .frame
                            .response_headers
                            .get("x-reify-websocket-origin")
                            .ok_or_else(metadata::invalid)?
                            .clone(),
                        subprotocol: Some(protocol.clone()),
                    };
                    spec.validate().map_err(|_| metadata::invalid())?;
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
                self.connections.insert(id, connection);
            }
            "Network.webSocketFrameSent" | "Network.webSocketFrameReceived" => {
                let Some(connection) = self.connections.get_mut(&id) else {
                    return Ok(());
                };
                if connection.frame.status_code != 101 {
                    return Ok(());
                }
                let response = &p["response"];
                let Some(opcode) = response["opcode"].as_u64() else {
                    return Ok(());
                };
                match opcode {
                    8..=10 => return Ok(()), // Close/ping/pong are not JSON messages.
                    1 => {}
                    _ => {
                        self.connections.remove(&id);
                        return Ok(());
                    }
                }
                let Some(text) = response["payloadData"].as_str() else {
                    return Ok(());
                };
                let payload = if text.len() <= WebSocketSpec::MAX_MESSAGE_BYTES {
                    serde_json::from_str::<Value>(text).ok()
                } else {
                    None
                };
                let Some(payload) = payload else {
                    self.connections.remove(&id);
                    return Ok(());
                };
                if connection
                    .frame
                    .response_headers
                    .get("sec-websocket-protocol")
                    .map(String::as_str)
                    == Some("graphql-transport-ws")
                {
                    if text
                        .len()
                        .saturating_add(connection.received_bytes)
                        .saturating_add(connection.sent_bytes)
                        > WebSocketSpec::MAX_RESPONSE_BYTES
                    {
                        self.connections.remove(&id);
                        return Ok(());
                    }
                    let sent = event.method == "Network.webSocketFrameSent";
                    if sent {
                        connection.sent_bytes += text.len();
                    } else {
                        connection.received_bytes += text.len();
                    }
                    match (sent, payload["type"].as_str()) {
                        (true, Some("connection_init" | "ping" | "pong"))
                        | (false, Some("ping" | "pong")) => return Ok(()),
                        (false, Some("connection_ack")) => {
                            connection.graphql_ack = true;
                            return Ok(());
                        }
                        (true, Some("subscribe")) if connection.graphql_ack => {
                            if connection.graphql_operations.len() >= 16 {
                                self.connections.remove(&id);
                                return Ok(());
                            }
                            if let (Some(key), Some(body)) = (
                                payload["id"]
                                    .as_str()
                                    .filter(|key| !key.is_empty() && key.len() <= 128),
                                payload
                                    .get("payload")
                                    .filter(|body| body.get("query").is_some_and(Value::is_string)),
                            ) && connection
                                .graphql_operations
                                .insert(key.into(), body.clone())
                                .is_some()
                            {
                                self.connections.remove(&id);
                            }
                            return Ok(());
                        }
                        (_, Some("complete" | "error")) => {
                            if let Some(key) = payload["id"].as_str() {
                                connection.graphql_operations.remove(key);
                            }
                            return Ok(());
                        }
                        (false, Some("next")) if connection.graphql_ack => {
                            let Some(body) = payload["id"]
                                .as_str()
                                .and_then(|key| connection.graphql_operations.get(key))
                            else {
                                return Ok(());
                            };
                            let Some(result) = payload.get("payload").filter(|v| v.is_object())
                            else {
                                return Ok(());
                            };
                            if completed.len() >= MAX_FRAMES
                                || *next >= MAX_FRAMES as u64
                                || connection.received >= WebSocketSpec::MAX_MESSAGES
                            {
                                return Ok(());
                            }
                            let mut frame = connection.frame.clone();
                            frame.id = Uuid::new_v4();
                            frame.timestamp = Utc::now();
                            frame.request_body = Some(
                                serde_json::json!([{"type":"connection_init"},{"id":"reify","type":"subscribe","payload":body}]),
                            );
                            frame.response_body = Some(result.clone());
                            completed.push((*next, frame));
                            *next += 1;
                            connection.received += 1;
                            return Ok(());
                        }
                        _ => {
                            self.connections.remove(&id);
                            return Ok(());
                        }
                    }
                }
                if event.method == "Network.webSocketFrameSent" {
                    if connection.sent.len() >= WebSocketSpec::MAX_INITIAL_MESSAGES
                        || connection.sent_bytes.saturating_add(text.len())
                            > WebSocketSpec::MAX_INITIAL_BYTES
                    {
                        self.connections.remove(&id);
                        return Ok(());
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
                        return Ok(());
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
        Ok(())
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
            self.try_event(method, params).unwrap();
        }
        fn try_event(&mut self, method: &str, params: Value) -> Result<(), ReifyError> {
            let mut event = CdpEvent {
                method: format!("Network.{method}"),
                params,
                session_id: Some("page".into()),
            };
            self.capture.event(
                &mut event,
                (&self.scope, &self.scope),
                &mut self.auth,
                &mut self.completed,
                &mut self.next,
            )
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
    fn graphql_capture_correlates_operations_and_discards_connection_secrets() {
        let mut fixture = Fixture::new();
        fixture.event(
            "webSocketCreated",
            json!({"requestId":"g","url":"wss://example.com/graphql"}),
        );
        fixture.event(
            "webSocketWillSendHandshakeRequest",
            json!({"requestId":"g","request":{"headers":{"Origin":"https://example.com"}}}),
        );
        fixture.event("webSocketHandshakeResponseReceived",json!({"requestId":"g","response":{"status":101,"headers":{"Sec-WebSocket-Protocol":"graphql-transport-ws"}}}));
        fixture.message(
            "g",
            true,
            1,
            r#"{"type":"connection_init","payload":{"token":"never-retain-this-secret"}}"#,
        );
        fixture.message("g", false, 1, r#"{"type":"connection_ack"}"#);
        for (id, op) in [("a", "First"), ("b", "Second")] {
            fixture.message("g",true,1,&json!({"id":id,"type":"subscribe","payload":{"query":format!("subscription {op}($id:ID!) {{ bookChanged(id:$id) {{ id }} }}"),"operationName":op,"variables":{"id":id}}}).to_string());
        }
        fixture.message(
            "g",
            false,
            1,
            r#"{"id":"unknown","type":"next","payload":{"data":{"bad":true}}}"#,
        );
        fixture.message(
            "g",
            false,
            1,
            r#"{"id":"b","type":"next","payload":{"data":{"bookChanged":{"id":"second"}}}}"#,
        );
        fixture.message(
            "g",
            false,
            1,
            r#"{"id":"a","type":"next","payload":{"data":{"bookChanged":{"id":"first"}}}}"#,
        );
        fixture.message("g", false, 1, r#"{"id":"b","type":"complete"}"#);
        fixture.message(
            "g",
            false,
            1,
            r#"{"id":"b","type":"next","payload":{"data":{"bookChanged":{"id":"late"}}}}"#,
        );
        assert_eq!(fixture.completed.len(), 2);
        assert_eq!(
            fixture.completed[0].1.request_body.as_ref().unwrap()[1]["payload"]["operationName"],
            "Second"
        );
        assert_eq!(
            fixture.completed[1].1.request_body.as_ref().unwrap()[1]["payload"]["operationName"],
            "First"
        );
        let frames: Vec<_> = fixture
            .completed
            .into_iter()
            .map(|(_, frame)| frame)
            .collect();
        assert!(
            !serde_json::to_string(&frames)
                .unwrap()
                .contains("never-retain-this-secret")
        );
        let tools = reify_synth::SynthEngine::new()
            .synthesize(
                &reify_core::domain::Target::new("https://example.com", None).unwrap(),
                &frames,
                &Default::default(),
            )
            .unwrap()
            .tools;
        assert_eq!(tools.len(), 2);
        assert!(tools.iter().all(|tool| {
            tool.definition
                .metadata
                .as_ref()
                .unwrap()
                .tags
                .contains(&"graphql_subscription".into())
        }));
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

    #[test]
    fn rejected_handshake_headers_retire_connections_without_observing_credentials() {
        let too_many = (0..128)
            .map(|i| (format!("x-{i}"), json!("v")))
            .chain([("Authorization".into(), json!("private-value"))])
            .collect();
        for headers in [
            Value::Object(too_many),
            json!({"Origin":"https://example.com","Authorization":"private-value","x-private":"s".repeat(65_537)}),
            json!({"Origin":"https://example.com","Authorization":"private-value","x-private":false}),
            json!(null),
            json!(true),
            json!([]),
        ] {
            let mut fixture = Fixture::new();
            fixture.event(
                "webSocketCreated",
                json!({"requestId":"a","url":"wss://example.com/quotes"}),
            );
            let error = fixture
                .try_event(
                    "webSocketWillSendHandshakeRequest",
                    json!({"requestId":"a","request":{"headers":headers}}),
                )
                .unwrap_err();
            assert!(!format!("{error:?}").contains("private-value"));
            assert!(!error.to_string().contains("x-private"));
            assert!(fixture.capture.connections.is_empty());
            fixture.message("a", false, 1, "{}");
            assert!(fixture.completed.is_empty());
            assert!(fixture.auth.finish().authorization_header.is_none());
        }
    }

    #[test]
    fn rejected_response_metadata_cannot_leave_a_replayable_handshake() {
        let too_many = (0..129).map(|i| (format!("x-{i}"), json!("v"))).collect();
        for response in [
            json!(null),
            json!(false),
            json!(7),
            json!([]),
            json!("private-value"),
            json!({"status":101.5,"headers":{}}),
            json!({"status":101}),
            json!({"status":101,"headers":{"x-private":"s".repeat(65_537)}}),
            json!({"status":101,"headers":{"x-private":["private-value"]}}),
            json!({"status":101,"headers":Value::Object(too_many)}),
        ] {
            let mut fixture = Fixture::new();
            fixture.connect("a", "wss://example.com/quotes");
            let error = fixture
                .try_event(
                    "webSocketHandshakeResponseReceived",
                    json!({"requestId":"a","response":response}),
                )
                .unwrap_err();
            assert!(!format!("{error:?}").contains("private-value"));
            assert!(fixture.capture.connections.is_empty());
            fixture.message("a", false, 1, "{}");
            assert!(fixture.completed.is_empty());
        }
    }

    #[test]
    fn exact_header_budgets_still_allow_websocket_message_synthesis() {
        let mut headers: serde_json::Map<String, Value> =
            (0..126).map(|i| (format!("x-{i}"), json!(""))).collect();
        headers.insert("Origin".into(), json!("https://example.com"));
        let used: usize = headers
            .iter()
            .map(|(k, v)| k.len() + v.as_str().unwrap().len())
            .sum();
        headers.insert("X-Pad".into(), json!("s".repeat(65_536 - used - 5)));
        let mut fixture = Fixture::new();
        fixture.event(
            "webSocketCreated",
            json!({"requestId":"a","url":"wss://example.com/quotes"}),
        );
        fixture.event(
            "webSocketWillSendHandshakeRequest",
            json!({"requestId":"a","request":{"headers":headers}}),
        );
        fixture.event(
            "webSocketHandshakeResponseReceived",
            json!({"requestId":"a","response":{"status":101.0,"headers":headers}}),
        );
        fixture.message("a", true, 1, r#"{"subscribe":"quotes"}"#);
        fixture.message("a", false, 1, r#"{"price":7}"#);
        assert_eq!(fixture.completed.len(), 1);
        assert_eq!(
            fixture.completed[0].1.response_body,
            Some(json!({"price":7}))
        );
        assert_eq!(
            fixture.completed[0].1.request_body,
            Some(json!([{"subscribe":"quotes"}]))
        );
        let frames: Vec<_> = fixture
            .completed
            .into_iter()
            .map(|(_, frame)| frame)
            .collect();
        let tools = reify_synth::SynthEngine::new()
            .synthesize(
                &reify_core::domain::Target::new("https://example.com", None).unwrap(),
                &frames,
                &fixture.auth.finish(),
            )
            .unwrap()
            .tools;
        assert_eq!(tools.len(), 1);
        assert_eq!(
            tools[0].execution_mode,
            reify_core::domain::ToolKind::WebSocketSubscription
        );
        reify_synth::compiler::PreparedTool::new(&tools[0])
            .unwrap()
            .validate_websocket_message(&json!({"price":7}))
            .unwrap();
    }
}
