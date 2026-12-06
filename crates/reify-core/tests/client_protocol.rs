use http::HeaderMap;
use reify_core::mcp::{
    MCP_METHOD, MCP_NAME, MCP_PROTOCOL_VERSION, McpHeaders, McpNotification, McpRequest,
    PROTOCOL_VERSION, SUPPORTED_PROTOCOL_VERSIONS,
};
use serde_json::{Value, json};

#[test]
fn legacy_requests_allow_absent_mirrors_but_reject_supplied_conflicts() {
    for version in &SUPPORTED_PROTOCOL_VERSIONS[1..] {
        let mut headers = HeaderMap::new();
        headers.insert(MCP_PROTOCOL_VERSION, version.parse().unwrap());
        for (method, params) in [
            ("tools/list", None),
            ("ping", None),
            (
                "tools/call",
                Some(json!({"name":"read_document","arguments":{}})),
            ),
            ("prompts/get", Some(json!({"name":"summary"}))),
            ("resources/read", Some(json!({"uri":"reify://document"}))),
        ] {
            let request = McpRequest::new(1_i64.into(), method, params).unwrap();
            McpHeaders::parse(&headers)
                .unwrap()
                .validate_request(&request)
                .unwrap();
            let mut conflicting = headers.clone();
            conflicting.insert(MCP_METHOD, "tools/other".parse().unwrap());
            assert!(
                McpHeaders::parse(&conflicting)
                    .unwrap()
                    .validate_request(&request)
                    .is_err()
            );
            if method != "tools/list" && method != "ping" {
                let mut conflicting = headers.clone();
                conflicting.insert(MCP_NAME, "wrong".parse().unwrap());
                assert!(
                    McpHeaders::parse(&conflicting)
                        .unwrap()
                        .validate_request(&request)
                        .is_err()
                );
            }
            for meta in [
                json!({"io.modelcontextprotocol/protocolVersion":PROTOCOL_VERSION}),
                json!({"io.modelcontextprotocol/protocolVersion":42}),
                Value::Null,
            ] {
                let mut modified = request.clone();
                let params = modified.params.get_or_insert_with(|| json!({}));
                params["_meta"] = meta;
                assert!(
                    McpHeaders::parse(&headers)
                        .unwrap()
                        .validate_request(&modified)
                        .is_err()
                );
            }
        }
    }
}

#[test]
fn modern_requests_still_require_method_name_and_version_mirrors() {
    let request = McpRequest::new(
        1_i64.into(),
        "tools/call",
        Some(json!({
            "name":"read_document", "arguments":{},
            "_meta":{"io.modelcontextprotocol/protocolVersion":PROTOCOL_VERSION}
        })),
    )
    .unwrap();
    let mut headers = HeaderMap::new();
    headers.insert(MCP_PROTOCOL_VERSION, PROTOCOL_VERSION.parse().unwrap());
    headers.insert(MCP_METHOD, "tools/call".parse().unwrap());
    headers.insert(MCP_NAME, "read_document".parse().unwrap());
    McpHeaders::parse(&headers)
        .unwrap()
        .validate_request(&request)
        .unwrap();
    for missing in [MCP_PROTOCOL_VERSION, MCP_METHOD, MCP_NAME] {
        let mut absent = headers.clone();
        absent.remove(missing);
        assert!(
            McpHeaders::parse(&absent)
                .unwrap()
                .validate_request(&request)
                .is_err()
        );
    }
    let mut absent = request.clone();
    absent
        .params
        .as_mut()
        .unwrap()
        .as_object_mut()
        .unwrap()
        .remove("_meta");
    assert!(
        McpHeaders::parse(&headers)
            .unwrap()
            .validate_request(&absent)
            .is_err()
    );
}

#[test]
fn notifications_have_no_id_and_use_the_selected_protocol_contract() {
    for version in &SUPPORTED_PROTOCOL_VERSIONS[1..] {
        let notification: McpNotification = serde_json::from_value(json!({
            "jsonrpc":"2.0", "method":"notifications/initialized"
        }))
        .unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(MCP_PROTOCOL_VERSION, version.parse().unwrap());
        McpHeaders::parse(&headers)
            .unwrap()
            .validate_notification(&notification)
            .unwrap();
    }
    for invalid in [
        json!({"jsonrpc":"2.0","method":"notifications/initialized","id":null}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized","id":1}),
        json!({"jsonrpc":"2.0","method":"tools/call","params":{"name":"reify"}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized","params":null}),
        json!({"jsonrpc":"1.0","method":"notifications/initialized"}),
    ] {
        assert!(serde_json::from_value::<McpNotification>(invalid).is_err());
    }
}

#[test]
fn initialization_rejects_conflicting_body_protocol_versions() {
    let request = McpRequest::new(
        1_i64.into(),
        "initialize",
        Some(json!({
            "protocolVersion":"2025-11-25",
            "_meta":{"io.modelcontextprotocol/protocolVersion":PROTOCOL_VERSION}
        })),
    )
    .unwrap();
    assert!(
        McpHeaders::parse(&HeaderMap::new())
            .unwrap()
            .validate_request(&request)
            .is_err()
    );
}
