use reify_core::{domain::WebSocketSpec, mcp::ToolDefinition};
use serde_json::{Value, json};

#[test]
fn websocket_handshake_context_accepts_only_canonical_origins_and_one_protocol_token() {
    for origin in [
        "https://example.com",
        "http://127.0.0.1:8080",
        "https://[::1]:8443",
    ] {
        WebSocketSpec {
            origin: origin.into(),
            subprotocol: Some("graphql-transport-ws".into()),
        }
        .validate()
        .unwrap();
    }
    for origin in [
        "null",
        "file:///tmp/secret",
        "wss://example.com",
        "https://example.com/",
        "https://example.com/path",
        "https://user:secret@example.com",
        "https://example.com?secret=x",
        "https://example.com#fragment",
        "https://example.com\r\nx-secret: x",
    ] {
        assert!(
            WebSocketSpec {
                origin: origin.into(),
                subprotocol: None
            }
            .validate()
            .is_err(),
            "{origin:?}"
        );
    }
    for protocol in [
        "",
        "json,secret",
        "with space",
        "json\r\nx-secret:x",
        "世界",
    ] {
        assert!(
            WebSocketSpec {
                origin: "https://example.com".into(),
                subprotocol: Some(protocol.into())
            }
            .validate()
            .is_err()
        );
    }
}

#[test]
fn optional_output_schemas_roundtrip_and_validate_on_every_public_serialization_path() {
    let legacy = json!({"name":"test","description":"Test","inputSchema":{"type":"object"}});
    let definition: ToolDefinition = serde_json::from_value(legacy.clone()).unwrap();
    assert_eq!(definition.output_schema, None);
    assert_eq!(serde_json::to_value(&definition).unwrap(), legacy);
    let mut wire = legacy.clone();
    wire["outputSchema"] = json!({"type":"object","properties":{"messages":{"type":"array","items":{"type":"string"}}}});
    let definition: ToolDefinition = serde_json::from_value(wire.clone()).unwrap();
    assert_eq!(serde_json::to_value(&definition).unwrap(), wire);
    assert_eq!(
        definition.to_mcp_value().unwrap()["outputSchema"],
        wire["outputSchema"]
    );
    assert_eq!(
        serde_json::from_str::<Value>(definition.to_mcp_json().unwrap().get()).unwrap()["outputSchema"],
        wire["outputSchema"]
    );
    for invalid in [
        json!([]),
        json!(true),
        json!({"type":"imaginary"}),
        json!({"$schema":"https://unknown.invalid/schema"}),
    ] {
        let mut wire = legacy.clone();
        wire["outputSchema"] = invalid.clone();
        assert!(serde_json::from_value::<ToolDefinition>(wire).is_err());
        let mut definition = definition.clone();
        definition.output_schema = Some(invalid);
        assert!(definition.to_mcp_value().is_err());
        assert!(definition.to_mcp_json().is_err());
        assert!(serde_json::to_value(&definition).is_err());
    }
}
