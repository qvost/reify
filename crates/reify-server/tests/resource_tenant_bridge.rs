use axum::{
    Json, Router,
    body::{Body, to_bytes},
    response::Html,
    routing::get,
};
use http::{HeaderMap, Request};
use reify_core::{
    ReifyError,
    domain::{AuthContext, Target},
    mcp::PROTOCOL_VERSION,
    tenant::{TenantId, TenantTokens},
};
use reify_server::{AppBuilder, ReifyServer, store::CachedApp};
use serde_json::{Value, json};
use std::{future::Future, pin::Pin, sync::Arc, time::Duration};
use tower::ServiceExt;

const AMBIENT: &str = "audit-ambient-bridge-token";
const NAMED: &str = "audit-named-bridge-token";
const CHILD: &str = "REIFY_AUDIT_RESOURCE_CHILD";

struct Documents;
impl AppBuilder for Documents {
    fn build(
        &self,
        target: Target,
    ) -> Pin<Box<dyn Future<Output = Result<CachedApp, ReifyError>> + Send + '_>> {
        Box::pin(async move {
            let tools = reify_synth::SynthEngine::new()
                .synthesize_with_documents(&target, &[], &AuthContext::default(), &target.url, &[])?
                .tools;
            Ok(CachedApp {
                target,
                tools,
                auth: AuthContext::default(),
                created_at: std::time::Instant::now(),
                ttl: Duration::from_secs(60),
                rendered_document: None,
            })
        })
    }

    fn build_for_tenant(
        &self,
        _: reify_core::tenant::TenantContext,
        target: Target,
        _: bool,
        _: Option<reify_server::ReifyTelemetry>,
    ) -> Pin<Box<dyn Future<Output = Result<CachedApp, ReifyError>> + Send + '_>> {
        self.build(target)
    }
}

async fn call(server: &ReifyServer, method: &str, mut params: Value) -> Value {
    params["_meta"]["io.modelcontextprotocol/protocolVersion"] = json!(PROTOCOL_VERSION);
    params["_meta"]["io.modelcontextprotocol/clientCapabilities"] = json!({});
    let mut request = Request::post("/mcp")
        .header("content-type", "application/json")
        .header("accept", "application/json")
        .header("authorization", format!("Bearer {NAMED}"))
        .header("mcp-protocol-version", PROTOCOL_VERSION)
        .header("mcp-method", method);
    if let Some(name) = params[if method == "resources/read" {
        "uri"
    } else {
        "name"
    }]
    .as_str()
    {
        request = request.header("mcp-name", name);
    }
    let response = server
        .router()
        .oneshot(
            request
                .body(Body::from(
                    json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[test]
fn resource_first_invocation_keeps_the_named_tenant_companion_identity() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let listener = runtime
        .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
        .unwrap();
    let endpoint = format!("http://{}/", listener.local_addr().unwrap());
    let bridge = runtime.spawn(async move {
        let router = Router::new().route(
            "/session/auth",
            get(|headers: HeaderMap| async move {
                let named = headers.get("authorization").is_some_and(|value| value.as_bytes() == format!("Bearer {NAMED}").as_bytes())
                    && headers.get("x-reify-tenant").is_some_and(|value| value == "named");
                Json(json!({"auth":AuthContext {
                    authorization_header: Some(if named { "Bearer named-session" } else { "Bearer default-session" }.into()),
                    ..Default::default()
                }}))
            }),
        );
        axum::serve(listener, router).await.unwrap();
    });
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "resource_bridge_child",
            "--ignored",
            "--nocapture",
        ])
        .env(CHILD, "1")
        .env("REIFY_BRIDGE_TOKEN", AMBIENT)
        .env("REIFY_BRIDGE_ENDPOINT", endpoint)
        .output()
        .unwrap();
    bridge.abort();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test]
#[ignore = "runs in a child with isolated companion environment"]
async fn resource_bridge_child() {
    if std::env::var(CHILD).as_deref() != Ok("1") {
        return;
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let upstream = tokio::spawn(async move {
        let router = Router::new().route(
            "/",
            get(|headers: HeaderMap| async move {
                Html(format!(
                    "<main><h1>{}</h1></main>",
                    headers["authorization"].to_str().unwrap()
                ))
            }),
        );
        axum::serve(listener, router).await.unwrap();
    });
    let mut tokens = TenantTokens::default();
    tokens
        .insert(TenantId::new("named").unwrap(), NAMED.into())
        .unwrap();
    let server = ReifyServer::with_builder(Arc::new(Documents))
        .with_tenant_tokens(tokens)
        .unwrap();
    let mounted = call(
        &server,
        "tools/call",
        json!({"name":"reify","arguments":{"url":url}}),
    )
    .await;
    let token = mounted["result"]["structuredContent"]["mount"]
        .as_str()
        .unwrap();
    let listed = call(
        &server,
        "resources/list",
        json!({"_meta":{"reify/mount":token}}),
    )
    .await;
    let uri = listed["result"]["resources"][0]["uri"].as_str().unwrap();
    let resource = call(
        &server,
        "resources/read",
        json!({"uri":uri,"_meta":{"reify/mount":token}}),
    )
    .await;
    assert!(
        resource["result"]["contents"][0]["text"]
            .as_str()
            .unwrap()
            .contains("named-session"),
        "resource crossed tenant boundary: {resource}"
    );
    let tool = call(
        &server,
        "tools/call",
        json!({"name":"read_document","arguments":{},"_meta":{"reify/mount":token}}),
    )
    .await;
    assert!(
        tool["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("named-session"),
        "resource initialization poisoned tool proxy: {tool}"
    );
    upstream.abort();
}
