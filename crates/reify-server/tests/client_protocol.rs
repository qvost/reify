#[path = "../../../test-support/environment.rs"]
mod environment;

use axum::{
    Router,
    body::{Body, to_bytes},
    response::Html,
    routing::get,
};
use http::{Request, StatusCode};
use reify_core::{
    mcp::{PROTOCOL_VERSION, SUPPORTED_PROTOCOL_VERSIONS},
    tenant::{TenantId, TenantTokens},
};
use reify_server::ReifyServer;
use serde_json::{Value, json};
use tower::ServiceExt;

fn server() -> ReifyServer {
    ReifyServer::new(
        reify_probe::ProbeEngine::with_chromium("/missing/reify-client-test-chromium").into(),
        reify_synth::SynthEngine::new().into(),
    )
}
fn request(version: &str, message: &Value, mount: Option<&str>) -> Request<Body> {
    let mut request = Request::post("/mcp")
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", version);
    if let Some(mount) = mount {
        request = request.header("reify-mount", mount);
    }
    request.body(Body::from(message.to_string())).unwrap()
}
async fn rpc(
    server: &ReifyServer,
    version: &str,
    method: &str,
    params: Value,
    mount: Option<&str>,
) -> Value {
    let message = json!({"jsonrpc":"2.0","id":"client-contract","method":method,"params":params});
    let response = server
        .router()
        .oneshot(request(version, &message, mount))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK, "{method}");
    assert_eq!(response.headers()["mcp-protocol-version"], version);
    serde_json::from_slice(&to_bytes(response.into_body(), 256 * 1024).await.unwrap()).unwrap()
}

#[tokio::test]
async fn plain_legacy_clients_initialize_notify_list_compile_and_read_a_real_document() {
    let Some(listener) = environment::loopback_listener().await else {
        return;
    };
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let upstream = tokio::spawn(async move {
        axum::serve(listener, Router::new().route("/", get(|| async {
            Html("<main><h1>Client contract</h1><p>Sample size is 27.</p><a href='/methods'>Methods</a></main>")
        }))).await.unwrap();
    });
    let server = server();
    for version in &SUPPORTED_PROTOCOL_VERSIONS[1..] {
        let initialized = rpc(&server, version, "initialize", json!({
            "protocolVersion":version,"capabilities":{},"clientInfo":{"name":"plain-client","version":"1"}
        }), None).await;
        assert_eq!(initialized["result"]["protocolVersion"], *version);
        let notification = json!({"jsonrpc":"2.0","method":"notifications/initialized"});
        let response = server
            .router()
            .oneshot(request(version, &notification, None))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        assert!(
            to_bytes(response.into_body(), 1024)
                .await
                .unwrap()
                .is_empty()
        );
        let listed = rpc(&server, version, "tools/list", json!({}), None).await;
        assert_eq!(listed["result"]["tools"][0]["name"], "reify");
        assert!(
            rpc(&server, version, "ping", json!({}), None)
                .await
                .get("error")
                .is_none()
        );
        let compiled = rpc(
            &server,
            version,
            "tools/call",
            json!({"name":"reify","arguments":{"url":url}}),
            None,
        )
        .await;
        assert_eq!(compiled["result"]["isError"], false, "{compiled}");
        let token = compiled["result"]["structuredContent"]["mount"]
            .as_str()
            .unwrap();
        let tools = rpc(&server, version, "tools/list", json!({}), Some(token)).await;
        assert!(
            tools["result"]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|tool| tool["name"] == "read_document")
        );
        let read = rpc(
            &server,
            version,
            "tools/call",
            json!({"name":"read_document","arguments":{}}),
            Some(token),
        )
        .await;
        assert_eq!(read["result"]["isError"], false);
        let text = read["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("Sample size is 27."));
        assert!(text.contains("<untrusted-upstream-content>"));
        let unscoped = rpc(&server, version, "tools/list", json!({}), None).await;
        assert_eq!(unscoped["result"]["tools"].as_array().unwrap().len(), 1);
    }
    upstream.abort();
}

#[tokio::test]
async fn notifications_require_authentication_and_never_execute_requests_without_ids() {
    let mut tokens = TenantTokens::default();
    tokens
        .insert(
            TenantId::new("client").unwrap(),
            "notification-test-token-32-bytes-long".into(),
        )
        .unwrap();
    let server = server().with_tenant_tokens(tokens).unwrap();
    let notification = json!({"jsonrpc":"2.0","method":"notifications/initialized"});
    let response = server
        .router()
        .oneshot(request("2025-11-25", &notification, None))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let mut authorized = request("2025-11-25", &notification, None);
    authorized.headers_mut().insert(
        "authorization",
        "Bearer notification-test-token-32-bytes-long"
            .parse()
            .unwrap(),
    );
    let response = server.router().oneshot(authorized).await.unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    for invalid in [
        json!({"jsonrpc":"2.0","method":"tools/call","params":{"name":"reify","arguments":{"url":"http://example.test"}}}),
        json!({"jsonrpc":"2.0","id":null,"method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized","params":null}),
    ] {
        let response = server
            .router()
            .oneshot(request("2025-11-25", &invalid, None))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }
    let response = server
        .router()
        .oneshot(request(PROTOCOL_VERSION, &notification, None))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}
