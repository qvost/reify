use axum::body::{Body, to_bytes};
use http::Request;
use reify_core::{ReifyError, domain::Target, mcp::PROTOCOL_VERSION};
use reify_server::{AppBuilder, ReifyServer, prewarmed_app, store::CachedApp};
use serde_json::{Value, json};
use std::{
    future::Future,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tower::ServiceExt;

#[derive(Default)]
struct Profiles {
    calls: AtomicUsize,
    live_calls: AtomicUsize,
}
impl AppBuilder for Profiles {
    fn build(
        &self,
        target: Target,
    ) -> Pin<Box<dyn Future<Output = Result<CachedApp, ReifyError>> + Send + '_>> {
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::SeqCst);
            prewarmed_app(target)?
                .map(|(_, app)| app)
                .ok_or_else(|| ReifyError::ExecutionError("fixture profile missing".into()))
        })
    }
    fn build_live(
        &self,
        target: Target,
    ) -> Pin<Box<dyn Future<Output = Result<CachedApp, ReifyError>> + Send + '_>> {
        Box::pin(async move {
            self.live_calls.fetch_add(1, Ordering::SeqCst);
            self.build(target).await
        })
    }
}
fn target(index: usize) -> Target {
    Target::new(
        "https://news.ycombinator.com",
        Some(format!("search stories {index}")),
    )
    .unwrap()
}
fn metadata(token: &str) -> Value {
    json!({"_meta": {"io.modelcontextprotocol/protocolVersion": PROTOCOL_VERSION, "reify/mount": token}})
}
async fn request(
    server: &ReifyServer,
    method: &str,
    mut params: Value,
    token_header: Option<&str>,
) -> Value {
    params["_meta"]["io.modelcontextprotocol/protocolVersion"] = json!(PROTOCOL_VERSION);
    params["_meta"]["io.modelcontextprotocol/clientCapabilities"] = json!({});
    let mut builder = Request::post("/mcp")
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .header("mcp-method", method)
        .header("mcp-protocol-version", PROTOCOL_VERSION);
    if let Some(token) = token_header {
        builder = builder.header("reify-mount", token);
    }
    if method == "tools/call" {
        builder = builder.header("mcp-name", params["name"].as_str().unwrap());
    }
    let response = server
        .router()
        .oneshot(
            builder
                .body(Body::from(
                    serde_json::to_vec(&json!({
                        "jsonrpc":"2.0", "id":"identity", "method":method, "params":params
                    }))
                    .unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    let response: Value = serde_json::from_slice(&bytes).unwrap();
    let expected = if response.get("error").is_some() {
        http::StatusCode::BAD_REQUEST
    } else {
        http::StatusCode::OK
    };
    assert_eq!(status, expected, "{method}: {response}");
    assert_eq!(response["id"], "identity");
    response
}

#[test]
fn construction_and_cloning_need_no_async_runtime() {
    assert!(tokio::runtime::Handle::try_current().is_err());
    let server = ReifyServer::with_builder(Arc::new(Profiles::default()));
    let cloned = server.clone();
    drop(cloned.router());
    drop(server);
}

#[tokio::test]
async fn token_survives_invalidation_expiry_and_successful_fresh_replacement() {
    let builder = Arc::new(Profiles::default());
    let server = ReifyServer::with_builder(builder.clone());
    let mounted = server.mount(target(0)).await.unwrap();
    let old = server
        .store()
        .prepared(&mounted.key)
        .await
        .unwrap()
        .unwrap();
    server.store().invalidate(&mounted.key).await;
    let removed = request(&server, "tools/list", metadata(&mounted.token), None).await;
    assert_eq!(removed["error"]["code"], -32602);
    assert!(
        removed["error"]["message"]
            .as_str()
            .unwrap()
            .contains("expired")
    );

    let remounted = server.mount(target(0)).await.unwrap();
    assert!(!remounted.cache_hit);
    assert_eq!(remounted.token, mounted.token);
    let mut expired = (*remounted.app).clone();
    expired.ttl = Duration::ZERO;
    server.store().insert(remounted.key, expired).await.unwrap();
    assert!(server.store().snapshot(&mounted.key).await.is_none());
    let stale = request(&server, "tools/list", metadata(&mounted.token), None).await;
    assert_eq!(stale["error"]["code"], -32602);
    assert!(
        stale["error"]["message"]
            .as_str()
            .unwrap()
            .contains("expired")
    );

    let rebuilt = server.mount(target(0)).await.unwrap();
    assert!(!rebuilt.cache_hit);
    assert_eq!(rebuilt.token, mounted.token);
    let fresh = server.mount_fresh(target(0)).await.unwrap();
    assert!(!fresh.cache_hit);
    assert_eq!(fresh.token, mounted.token);
    assert!(!Arc::ptr_eq(&fresh.app, &mounted.app));
    assert_eq!(builder.calls.load(Ordering::SeqCst), 4);
    assert_eq!(builder.live_calls.load(Ordering::SeqCst), 1);
    assert_eq!(old.app.tools[0].definition.name, "search_stories");
    let listed = request(
        &server,
        "tools/list",
        metadata(&mounted.token),
        Some(&mounted.token),
    )
    .await;
    assert!(listed.get("error").is_none());
    assert_eq!(listed["result"]["tools"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn server_clones_share_tokens_and_independent_servers_reject_them() {
    let a = ReifyServer::with_builder(Arc::new(Profiles::default()));
    let b = ReifyServer::with_builder(Arc::new(Profiles::default()));
    let a_mount = a.mount(target(0)).await.unwrap();
    let b_mount = b.mount(target(0)).await.unwrap();
    assert_eq!(a_mount.key, b_mount.key);
    assert_ne!(a_mount.token, b_mount.token);
    for method in ["tools/list", "resources/list", "prompts/list"] {
        let valid = request(&a.clone(), method, json!({}), Some(&a_mount.token)).await;
        assert!(valid.get("error").is_none(), "{method}: {valid}");
        let foreign = request(&b, method, metadata(&a_mount.token), None).await;
        assert_eq!(foreign["error"]["code"], -32602, "{method}: {foreign}");
        let valid = request(&b, method, metadata(&b_mount.token), None).await;
        assert!(valid.get("error").is_none(), "{method}: {valid}");
    }
}

#[tokio::test]
async fn distinct_goal_churn_keeps_historical_identity_without_retaining_apps() {
    let builder = Arc::new(Profiles::default());
    let server = ReifyServer::with_builder(builder.clone());
    let first = server.mount(target(0)).await.unwrap();
    server.store().invalidate(&first.key).await;
    for index in 1..128 {
        let mounted = server.mount(target(index)).await.unwrap();
        assert_ne!(mounted.key, first.key);
        assert_ne!(mounted.token, first.token);
        server.store().invalidate(&mounted.key).await;
        assert!(server.store().current(&mounted.key).await.is_none());
    }
    assert!(server.store().current(&first.key).await.is_none());
    let remounted = server.mount(target(0)).await.unwrap();
    assert!(!remounted.cache_hit);
    assert_eq!(remounted.token, first.token);
    let warm = server.mount(target(0)).await.unwrap();
    assert!(warm.cache_hit);
    assert_eq!(warm.token, first.token);
    assert_eq!(builder.calls.load(Ordering::SeqCst), 129);
}

#[tokio::test]
async fn tampered_and_oversized_tokens_never_route_to_a_live_mount() {
    let server = ReifyServer::with_builder(Arc::new(Profiles::default()));
    let mounted = server.mount(target(0)).await.unwrap();
    let mut tampered = mounted.token.clone().into_bytes();
    let last = tampered.len() - 2;
    tampered[last] = if tampered[last] == b'A' { b'B' } else { b'A' };
    let tampered = String::from_utf8(tampered).unwrap();
    for method in ["tools/list", "resources/list", "prompts/list"] {
        for bad in [&tampered, &"x".repeat(100_000)] {
            let rejected = request(&server, method, metadata(bad), None).await;
            assert_eq!(rejected["error"]["code"], -32602, "{method}: {rejected}");
        }
        let header = request(&server, method, json!({}), Some(&tampered)).await;
        assert_eq!(header["error"]["code"], -32602);
    }
    let valid = request(&server, "tools/list", metadata(&mounted.token), None).await;
    assert!(valid.get("error").is_none());
}

#[tokio::test]
async fn bootstrap_can_recover_while_carrying_an_invalid_old_mount() {
    let server = ReifyServer::with_builder(Arc::new(Profiles::default()));
    let mounted = server.mount(target(0)).await.unwrap();
    let mut params = metadata("invalid old metadata");
    params["name"] = json!("reify");
    params["arguments"] = json!({"url":target(0).url, "goal":target(0).goal});
    let response = request(&server, "tools/call", params, Some("invalid old header")).await;
    assert!(response.get("error").is_none());
    assert_eq!(response["result"]["isError"], false);
    assert_eq!(
        response["result"]["structuredContent"]["mount"],
        mounted.token
    );
}
