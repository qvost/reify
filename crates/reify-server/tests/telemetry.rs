use axum::{Router, http::StatusCode, routing::post};
use reify_core::{
    ReifyError,
    domain::{AuthContext, Target},
    mcp::PROTOCOL_VERSION,
    tenant::{TenantId, TenantTokens},
};
use reify_server::{AppBuilder, ReifyServer, ReifyTelemetry, store::CachedApp};
use serde_json::{Value, json};
use std::{
    future::Future,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::net::TcpListener;
use tower::ServiceExt;

struct ProfileBuilder;

impl AppBuilder for ProfileBuilder {
    fn build(
        &self,
        target: Target,
    ) -> Pin<Box<dyn Future<Output = Result<CachedApp, ReifyError>> + Send + '_>> {
        Box::pin(async move {
            reify_server::prewarmed_app(target)
                .map_err(|_| ReifyError::ExecutionError("fixture profile failed".into()))?
                .map(|(_, app)| app)
                .ok_or_else(|| ReifyError::ExecutionError("fixture profile unavailable".into()))
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn metrics_route_exposes_mount_cache_and_cold_build_measurements() {
    let disabled = ReifyServer::with_builder(std::sync::Arc::new(ProfileBuilder));
    let disabled_response = disabled
        .router()
        .oneshot(
            http::Request::get("/metrics")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(disabled_response.status(), StatusCode::NOT_FOUND);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let exporter = tokio::spawn(async move {
        let app = Router::new().route("/v1/{signal}", post(|| async { StatusCode::OK }));
        let _ = axum::serve(listener, app).await;
    });
    let telemetry = ReifyTelemetry::new(&endpoint).unwrap();
    let server = ReifyServer::with_builder(std::sync::Arc::new(ProfileBuilder))
        .with_telemetry(telemetry.clone())
        .unwrap();
    let target = Target::new("https://news.ycombinator.com/", None).unwrap();
    let cold = server.mount(target.clone()).await.unwrap();
    assert!(!cold.cache_hit);
    let warm = server.mount(target).await.unwrap();
    assert!(warm.cache_hit);

    let response = server
        .router()
        .oneshot(
            http::Request::get("/metrics")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[http::header::CONTENT_TYPE],
        "text/plain; version=0.0.4; charset=utf-8"
    );
    assert_eq!(response.headers()[http::header::CACHE_CONTROL], "no-store");
    let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let body = String::from_utf8(body.to_vec()).unwrap();
    for outcome in ["hit", "miss"] {
        assert!(
            body.lines().any(|line| {
                line.starts_with("reify_mount_cache_total{")
                    && line.contains(&format!("outcome=\"{outcome}\""))
                    && line.ends_with(" 1")
            }),
            "missing {outcome} cache count: {body}"
        );
    }
    assert!(
        body.contains("reify_mount_cold_duration_seconds_count{outcome=\"success\""),
        "{body}"
    );

    telemetry.shutdown().unwrap();
    exporter.abort();
    assert!(exporter.await.unwrap_err().is_cancelled());
}

struct AdmissionBuilder;
impl AppBuilder for AdmissionBuilder {
    fn build_for_tenant(
        &self,
        _: reify_core::tenant::TenantContext,
        target: Target,
        _: bool,
        _: Option<ReifyTelemetry>,
    ) -> Pin<Box<dyn Future<Output = Result<CachedApp, ReifyError>> + Send + '_>> {
        self.build(target)
    }

    fn build(
        &self,
        target: Target,
    ) -> Pin<Box<dyn Future<Output = Result<CachedApp, ReifyError>> + Send + '_>> {
        Box::pin(async move {
            let tool = serde_json::from_value(json!({
                "definition": {
                    "name":"read_admission_fixture",
                    "description":"Read the admission fixture.",
                    "inputSchema":{"type":"object","properties":{},"additionalProperties":false}
                },
                "execution": {
                    "upstream_url_template":target.url.as_str(),
                    "http_method":"GET",
                    "query_param_mappings":{},
                    "body_template":null,
                    "required_auth_keys":[]
                }
            }))?;
            Ok(CachedApp {
                target,
                tools: vec![tool],
                auth: AuthContext::default(),
                created_at: Instant::now(),
                ttl: Duration::from_secs(60),
                rendered_document: None,
            })
        })
    }
}

async fn scrape(
    server: &ReifyServer,
    token: Option<&str>,
    selector: Option<&str>,
) -> (StatusCode, String) {
    let mut request = http::Request::get("/metrics");
    if let Some(token) = token {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    if let Some(selector) = selector {
        request = request.header("x-reify-tenant", selector);
    }
    let response = server
        .router()
        .oneshot(request.body(axum::body::Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    assert_eq!(response.headers()[http::header::CACHE_CONTROL], "no-store");
    let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap();
    (status, String::from_utf8(body.to_vec()).unwrap())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn enabled_proxy_admission_metrics_precede_dispatch_and_preserve_tenant_auth() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let exporter = tokio::spawn(async move {
        axum::serve(
            listener,
            Router::new().route("/v1/{signal}", post(|| async { StatusCode::OK })),
        )
        .await
        .unwrap();
    });
    let telemetry = ReifyTelemetry::new(&endpoint).unwrap();
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let calls = Arc::new(AtomicUsize::new(0));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let origin = {
        let entered = Arc::clone(&entered);
        let release = Arc::clone(&release);
        let calls = Arc::clone(&calls);
        tokio::spawn(async move {
            let app = Router::new().route(
                "/",
                axum::routing::get(move || {
                    let entered = Arc::clone(&entered);
                    let release = Arc::clone(&release);
                    let calls = Arc::clone(&calls);
                    async move {
                        let status = if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                            entered.notify_one();
                            release.notified().await;
                            StatusCode::BAD_GATEWAY
                        } else {
                            StatusCode::OK
                        };
                        (
                            status,
                            [("cache-control", "max-age=60")],
                            axum::Json(json!({"complete":true})),
                        )
                    }
                }),
            );
            axum::serve(listener, app).await.unwrap();
        })
    };
    let tenant = TenantId::new("admission-fixture").unwrap();
    let token = "admission-fixture-gateway-token";
    let mut tokens = TenantTokens::default();
    tokens.insert(tenant.clone(), token.into()).unwrap();
    let server = ReifyServer::with_builder(Arc::new(AdmissionBuilder))
        .with_tenant_tokens(tokens)
        .unwrap()
        .with_telemetry(telemetry.clone())
        .unwrap();
    let mount = server
        .mount_for_tenant(&tenant, Target::new(&url, None).unwrap(), false)
        .await
        .unwrap();
    let request = || {
        http::Request::post("/mcp")
            .header("content-type", "application/json")
            .header("accept", "application/json")
            .header("mcp-method", "tools/call")
            .header("mcp-name", "read_admission_fixture")
            .header("mcp-protocol-version", PROTOCOL_VERSION)
            .header("authorization", format!("Bearer {token}"))
            .header("reify-mount", &mount.token)
            .body(axum::body::Body::from(
                json!({
                    "jsonrpc":"2.0", "id":"admission", "method":"tools/call",
                    "params":{
                        "name":"read_admission_fixture", "arguments":{},
                        "_meta":{
                            "io.modelcontextprotocol/protocolVersion":PROTOCOL_VERSION,
                            "io.modelcontextprotocol/clientCapabilities":{}
                        }
                    }
                })
                .to_string(),
            ))
            .unwrap()
    };
    let pending = tokio::spawn(server.router().oneshot(request()));
    tokio::time::timeout(Duration::from_secs(5), entered.notified())
        .await
        .unwrap();
    let (status, body) = scrape(&server, Some(token), None).await;
    assert_eq!(status, StatusCode::OK);
    for metric in [
        "reify_upstream_admission_total",
        "reify_upstream_admission_wait_seconds_count",
    ] {
        assert!(
            body.lines()
                .any(|line| line.starts_with(&format!("{metric}{{"))
                    && line.contains("outcome=\"admitted\"")
                    && line.ends_with(" 1")),
            "{body}"
        );
    }
    assert!(
        !body.contains("reify_dispatch_duration_seconds_count"),
        "headers are still blocked: {body}"
    );
    for (credential, selector) in [
        (None, None),
        (Some("unknown-fixture-token"), None),
        (Some(token), Some("other-tenant")),
    ] {
        let (status, denied) = scrape(&server, credential, selector).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert!(!denied.contains("reify_upstream_admission"));
    }
    release.notify_one();
    let response = tokio::time::timeout(Duration::from_secs(5), pending)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let response = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let response: Value = serde_json::from_slice(&response).unwrap();
    assert_eq!(response["result"]["isError"], false, "{response}");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "the safe call retried once"
    );
    let cached = server.router().oneshot(request()).await.unwrap();
    assert_eq!(cached.status(), StatusCode::OK);
    let cached = axum::body::to_bytes(cached.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let cached: Value = serde_json::from_slice(&cached).unwrap();
    assert_eq!(cached["result"]["isError"], false, "{cached}");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "the cached call did not dispatch"
    );
    let (status, body) = scrape(&server, Some(token), Some(tenant.as_str())).await;
    assert_eq!(status, StatusCode::OK);
    for metric in [
        "reify_upstream_admission_total",
        "reify_upstream_admission_wait_seconds_count",
        "reify_dispatch_duration_seconds_count",
    ] {
        assert!(
            body.lines()
                .any(|line| line.starts_with(&format!("{metric}{{")) && line.ends_with(" 2")),
            "{body}"
        );
    }
    for line in body
        .lines()
        .filter(|line| line.starts_with("reify_upstream_admission_"))
    {
        let labels = line.split_once('{').unwrap().1.split_once('}').unwrap().0;
        for label in labels.split(',') {
            assert!(
                label == "outcome=\"admitted\""
                    || label == "otel_scope_name=\"reify\""
                    || label.starts_with("le=\""),
                "{label}"
            );
        }
    }
    for sensitive in [
        url.as_str(),
        tenant.as_str(),
        token,
        "read_admission_fixture",
    ] {
        assert!(
            !body.contains(sensitive),
            "unexpected caller value in metrics: {body}"
        );
    }
    telemetry.shutdown().unwrap();
    exporter.abort();
    origin.abort();
    assert!(exporter.await.unwrap_err().is_cancelled());
    assert!(origin.await.unwrap_err().is_cancelled());
}
