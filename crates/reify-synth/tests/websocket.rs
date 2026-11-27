use reify_core::domain::{AuthContext, CapturedFrame, ResourceType, Target, ToolKind};
use reify_synth::{
    SynthEngine,
    compiler::{PreparedTool, render},
};
use serde_json::{Value, json};
use std::collections::HashMap;

fn frame(sent: Option<Value>, received: Value) -> CapturedFrame {
    CapturedFrame {
        id: uuid::Uuid::new_v4(),
        url: "wss://example.com/feeds/123?topic=observed-secret"
            .parse()
            .unwrap(),
        method: "GET".into(),
        request_headers: HashMap::new(),
        request_body: sent,
        status_code: 101,
        response_headers: HashMap::from([
            ("x-reify-stream".into(), "websocket".into()),
            (
                "x-reify-websocket-origin".into(),
                "https://example.com".into(),
            ),
            ("sec-websocket-protocol".into(), "json.v1".into()),
        ]),
        response_body: Some(received),
        timestamp: chrono::Utc::now(),
        resource_type: ResourceType::WebSocket,
    }
}
fn synthesize(frames: &[CapturedFrame]) -> Vec<reify_core::domain::CompiledTool> {
    SynthEngine::new()
        .synthesize(
            &Target::new("https://example.com", None).unwrap(),
            frames,
            &AuthContext::default(),
        )
        .unwrap()
        .tools
}

#[test]
fn websocket_infers_ordered_initialization_and_received_schemas_without_payload_defaults() {
    let frames = [
        frame(
            Some(json!([{"token":"captured-secret"}, {"channel":"first","id":1}])),
            json!({"price":1,"currency":"USD"}),
        ),
        frame(
            Some(json!([{"token":"another-secret"}, {"channel":"second","id":2}])),
            json!({"price":1.5,"available":true}),
        ),
    ];
    let tool = synthesize(&frames).remove(0);
    assert_eq!(tool.execution_mode, ToolKind::WebSocketSubscription);
    assert_eq!(
        serde_json::to_value(tool.execution_mode).unwrap(),
        json!("web_socket_subscription")
    );
    assert!(tool.is_mutation);
    assert_eq!(tool.execution.body_template, Some(json!("{body}")));
    let args = json!({"feed_id":"456/encoded", "topic":"live & now", "body":[{"token":"explicit"},{"channel":"live","id":3}]});
    let request = render(&tool, &args).unwrap();
    assert_eq!(
        request.url.as_str(),
        "wss://example.com/feeds/456%2Fencoded?topic=live+%26+now"
    );
    assert_eq!(request.body, Some(args["body"].clone()));
    let schema = tool.definition.output_schema.as_ref().unwrap();
    assert_eq!(
        schema["properties"]["messages"]["items"]["properties"]["price"]["type"],
        "number"
    );
    let prepared = PreparedTool::new(&tool).unwrap();
    for frame in &frames {
        prepared
            .validate_websocket_message(frame.response_body.as_ref().unwrap())
            .unwrap();
    }
    assert!(
        prepared
            .validate_websocket_message(&json!({"price":"bad"}))
            .is_err()
    );
    for body in [
        json!([]),
        json!([{"channel":"live","id":3},{"token":"explicit"}]),
        json!([{"token":"explicit"}]),
    ] {
        let mut args = args.clone();
        args["body"] = body;
        assert!(render(&tool, &args).is_err());
    }
    let published = tool.definition.to_mcp_value().unwrap();
    for secret in [
        "captured-secret",
        "another-secret",
        "observed-secret",
        "first",
        "second",
    ] {
        assert!(!published.to_string().contains(secret), "{secret}");
    }
    assert!(published.get("outputSchema").is_some());
    assert_eq!(
        serde_json::from_str::<Value>(tool.definition.to_mcp_json().unwrap().get()).unwrap(),
        published
    );
    assert_eq!(synthesize(&[frames[1].clone(), frames[0].clone()])[0], tool);
    let restored: reify_core::domain::CompiledTool =
        serde_json::from_value(serde_json::to_value(&tool).unwrap()).unwrap();
    assert_eq!(restored, tool);
}

#[test]
fn push_only_websockets_require_no_application_messages_and_keep_handshake_context_separate() {
    let a = frame(None, json!(1));
    let mut b = a.clone();
    b.response_headers
        .insert("sec-websocket-protocol".into(), "json.v2".into());
    let mut c = a.clone();
    c.url = "https://example.com/feeds/123?topic=observed-secret"
        .parse()
        .unwrap();
    c.status_code = 200;
    c.resource_type = ResourceType::Fetch;
    c.response_headers.clear();
    let tools = synthesize(&[a, b, c]);
    assert_eq!(tools.len(), 3);
    assert_eq!(
        tools
            .iter()
            .filter(|tool| tool.execution_mode == ToolKind::WebSocketSubscription)
            .count(),
        2
    );
    for tool in tools
        .iter()
        .filter(|tool| tool.execution_mode == ToolKind::WebSocketSubscription)
    {
        assert!(tool.execution.body_template.is_none());
        assert!(
            render(tool, &json!({"feed_id":"42","topic":"live"}))
                .unwrap()
                .body
                .is_none()
        );
        assert!(render(tool, &json!({"feed_id":"42","topic":"live","body":[]})).is_err());
    }
}

#[test]
fn forged_websocket_plans_fail_before_network_execution() {
    let tool = synthesize(&[frame(None, json!({"id":1}))]).remove(0);
    let mut forged = tool.clone();
    forged.is_mutation = false;
    assert!(PreparedTool::new(&forged).is_err());
    assert!(
        serde_json::from_value::<reify_core::domain::CompiledTool>(
            serde_json::to_value(forged).unwrap()
        )
        .is_err()
    );
    let mut forged = tool.clone();
    forged.execution.websocket = None;
    assert!(PreparedTool::new(&forged).is_err());
    let mut forged = tool.clone();
    forged.execution.http_method = "POST".into();
    assert!(PreparedTool::new(&forged).is_err());
    let mut forged = tool.clone();
    forged.execution_mode = ToolKind::WireRpc;
    forged.is_mutation = false;
    assert!(PreparedTool::new(&forged).is_err());
    for destination in [
        "https://example.com/feeds",
        "file:///tmp/secret",
        "wss://user:secret@example.com/feeds",
        "wss://example.com/feeds#fragment",
    ] {
        let mut forged = tool.clone();
        forged.execution.upstream_url_template = destination.into();
        assert!(render(&forged, &json!({"feed_id":"1","topic":"live"})).is_err());
    }
}
