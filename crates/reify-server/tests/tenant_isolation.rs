use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::State,
    response::IntoResponse,
    routing::get,
};
use http::{HeaderMap, Request, StatusCode};
use reify_core::{
    ReifyError,
    cache::CacheKey,
    domain::{AuthContext, Target},
    mcp::PROTOCOL_VERSION,
    tenant::{MAX_TENANTS, TenantId, TenantTokens},
};
use reify_server::{AppBuilder, ReifyServer, store::CachedApp};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    future::Future,
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tower::ServiceExt;

const A: &str = "gateway-agent-a-secret-12345";
const B: &str = "gateway-agent-b-secret-12345";

struct Builder {
    calls: Mutex<Vec<(String, bool)>>,
    authenticated: bool,
}
impl Builder {
    fn new(authenticated: bool) -> Arc<Self> {
        Arc::new(Self {
            calls: Mutex::default(),
            authenticated,
        })
    }
    fn compile(
        &self,
        tenant: TenantId,
        target: Target,
        fresh: bool,
    ) -> Result<CachedApp, ReifyError> {
        let mut calls = self.calls.lock().unwrap();
        calls.push((tenant.as_str().into(), fresh));
        let version = calls
            .iter()
            .filter(|(name, _)| name == tenant.as_str())
            .count();
        let auth = if self.authenticated {
            AuthContext {
                authorization_header: Some(format!("Bearer upstream-{}", tenant.as_str())),
                cookies: HashMap::from([("session".into(), format!("cookie-{}", tenant.as_str()))]),
                csrf_tokens: HashMap::from([(
                    "x-csrf-token".into(),
                    format!("csrf-{}", tenant.as_str()),
                )]),
                ..Default::default()
            }
        } else {
            AuthContext::default()
        };
        let tool = serde_json::from_value(json!({
            "definition":{"name":"read_identity","description":format!("{} generation {version}",tenant.as_str()),"inputSchema":{"type":"object","properties":{},"additionalProperties":false}},
            "execution":{"upstream_url_template":format!("{}identity",target.url),"http_method":"GET","query_param_mappings":{},"body_template":null,"required_auth_keys":if self.authenticated {vec!["authorization","cookie","x-csrf-token"]} else {vec![]}}
        }))?;
        Ok(CachedApp {
            target,
            tools: vec![tool],
            auth,
            created_at: Instant::now(),
            ttl: Duration::from_secs(60),
            rendered_document: None,
        })
    }
}
impl AppBuilder for Builder {
    fn build(
        &self,
        target: Target,
    ) -> Pin<Box<dyn Future<Output = Result<CachedApp, ReifyError>> + Send + '_>> {
        Box::pin(async move { self.compile(TenantId::default(), target, false) })
    }
    fn build_for_tenant(
        &self,
        tenant: reify_core::tenant::TenantContext,
        target: Target,
        fresh: bool,
        _: Option<reify_server::ReifyTelemetry>,
    ) -> Pin<Box<dyn Future<Output = Result<CachedApp, ReifyError>> + Send + '_>> {
        Box::pin(async move { self.compile(tenant.namespace().clone(), target, fresh) })
    }
}
fn tenant(value: &str) -> TenantId {
    TenantId::new(value).unwrap()
}
fn secured(builder: Arc<Builder>) -> ReifyServer {
    let mut tokens = TenantTokens::default();
    tokens.insert(tenant("a"), A.into()).unwrap();
    tokens.insert(tenant("b"), B.into()).unwrap();
    ReifyServer::with_builder(builder)
        .with_tenant_tokens(tokens)
        .unwrap()
}
fn request(
    method: &str,
    mut params: Value,
    token: Option<&str>,
    selectors: &[&str],
    mount: Option<&str>,
    accept: &str,
) -> Request<Body> {
    params["_meta"]["io.modelcontextprotocol/protocolVersion"] = json!(PROTOCOL_VERSION);
    params["_meta"]["io.modelcontextprotocol/clientCapabilities"] = json!({});
    let mut request = Request::post("/mcp")
        .header("content-type", "application/json")
        .header("mcp-method", method)
        .header("mcp-protocol-version", PROTOCOL_VERSION)
        .header("accept", accept);
    if let Some(token) = token {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    for selector in selectors {
        request = request.header("x-reify-tenant", *selector);
    }
    if let Some(mount) = mount {
        request = request.header("reify-mount", mount);
    }
    let name = match method {
        "tools/call" | "prompts/get" => params["name"].as_str(),
        "resources/read" => params["uri"].as_str(),
        _ => None,
    };
    if let Some(name) = name {
        request = request.header("mcp-name", name);
    }
    request
        .body(Body::from(
            json!({"jsonrpc":"2.0","id":"isolation","method":method,"params":params}).to_string(),
        ))
        .unwrap()
}
async fn call(
    server: &ReifyServer,
    method: &str,
    params: Value,
    token: Option<&str>,
    selectors: &[&str],
    mount: Option<&str>,
) -> (StatusCode, Value) {
    let response = server
        .router()
        .oneshot(request(
            method,
            params,
            token,
            selectors,
            mount,
            "application/json",
        ))
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}
async fn mount(server: &ReifyServer, url: &str, token: &str) -> String {
    let (status, body) = call(
        server,
        "tools/call",
        json!({"name":"reify","arguments":{"url":url}}),
        Some(token),
        &[],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["result"]["isError"], false, "{body}");
    body["result"]["structuredContent"]["mount"]
        .as_str()
        .unwrap()
        .into()
}
fn output(value: &Value) -> Value {
    serde_json::from_str(value["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
}

#[derive(Default)]
struct Upstream {
    calls: AtomicUsize,
    reject_a_once: AtomicBool,
}
async fn upstream() -> (String, Arc<Upstream>, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/", listener.local_addr().unwrap());
    let state = Arc::new(Upstream::default());
    let router = Router::new()
        .route(
            "/identity",
            get(
                |State(state): State<Arc<Upstream>>, headers: HeaderMap| async move {
                    let count = state.calls.fetch_add(1, Ordering::SeqCst) + 1;
                    if headers
                        .get("authorization")
                        .is_some_and(|value| value == "Bearer upstream-a")
                        && state.reject_a_once.swap(false, Ordering::SeqCst)
                    {
                        return (StatusCode::UNAUTHORIZED, "expired").into_response();
                    }
                    assert!(!headers.contains_key("x-reify-tenant"));
                    assert!(!headers.contains_key("reify-mount"));
                    ([("cache-control", "public, max-age=60")], Json(json!({
            "authorization":headers.get("authorization").and_then(|value| value.to_str().ok()),
            "cookie":headers.get("cookie").and_then(|value| value.to_str().ok()),
            "csrf":headers.get("x-csrf-token").and_then(|value| value.to_str().ok()),"count":count
        }))).into_response()
                },
            ),
        )
        .with_state(state.clone());
    let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (base, state, task)
}

#[tokio::test]
async fn header_namespaces_partition_mounts_credentials_and_invalidation_for_identical_keys() {
    let builder = Builder::new(true);
    let server = ReifyServer::with_builder(builder.clone());
    let target = Target::new("https://same.example/", None).unwrap();
    let tenant_a = tenant("a");
    let tenant_b = tenant("b");
    let (a, b) = tokio::join!(
        server.mount_for_tenant(&tenant_a, target.clone(), false),
        server.mount_for_tenant(&tenant_b, target.clone(), false)
    );
    let a = a.unwrap();
    let b = b.unwrap();
    assert_eq!(a.key, b.key);
    assert_ne!(a.token, b.token);
    assert_eq!(a.app.auth.cookies["session"], "cookie-a");
    assert_eq!(b.app.auth.cookies["session"], "cookie-b");
    assert!(server.store().snapshot(&a.key).await.is_none());
    for (selected, mount, expected) in [("a", &a, "a generation 1"), ("b", &b, "b generation 1")] {
        let (status, body) = call(
            &server,
            "tools/list",
            json!({}),
            None,
            &[selected],
            Some(&mount.token),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["result"]["tools"][1]["description"], expected);
    }
    let warm = server
        .mount_for_tenant(&tenant("a"), target.clone(), false)
        .await
        .unwrap();
    assert!(warm.cache_hit);
    assert_eq!(warm.token, a.token);
    let fresh = server
        .mount_for_tenant(&tenant("b"), target, true)
        .await
        .unwrap();
    assert!(!fresh.cache_hit);
    assert_eq!(fresh.token, b.token);
    assert_eq!(fresh.app.tools[0].definition.description, "b generation 2");
    let a_store = server.store_for_tenant(&tenant("a")).unwrap();
    a_store.invalidate(&a.key).await;
    assert!(a_store.snapshot(&a.key).await.is_none());
    assert!(
        server
            .store_for_tenant(&tenant("b"))
            .unwrap()
            .snapshot(&a.key)
            .await
            .is_some()
    );
    assert_eq!(builder.calls.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn stolen_mounts_cannot_list_call_read_or_render_another_tenants_exports() {
    let server = secured(Builder::new(true));
    let a = mount(&server, "https://same.example/", A).await;
    let b = mount(&server, "https://same.example/", B).await;
    for (method, params) in [
        ("tools/list", json!({})),
        ("resources/list", json!({})),
        ("resources/templates/list", json!({})),
        ("prompts/list", json!({})),
        ("prompts/get", json!({"name":"anything"})),
        (
            "resources/read",
            json!({"uri":"https://same.example/identity"}),
        ),
        ("tools/call", json!({"name":"read_identity","arguments":{}})),
    ] {
        for use_metadata in [false, true] {
            let mut params = params.clone();
            let header = if use_metadata {
                params["_meta"]["reify/mount"] = json!(a);
                None
            } else {
                Some(a.as_str())
            };
            let (status, body) = call(&server, method, params, Some(B), &[], header).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{method}: {body}");
            assert_eq!(body["error"]["code"], -32602);
            assert!(!body.to_string().contains("generation"));
        }
    }
    for (token, mount) in [(A, &a), (B, &b)] {
        assert_eq!(
            call(
                &server,
                "tools/list",
                json!({}),
                Some(token),
                &[],
                Some(mount)
            )
            .await
            .0,
            StatusCode::OK
        );
    }
}

#[tokio::test]
async fn scoped_bearers_reject_spoofing_duplicates_and_missing_identity_before_building() {
    let builder = Builder::new(true);
    let server = secured(builder.clone());
    for (token, selectors, expected) in [
        (Some(A), vec!["b"], StatusCode::UNAUTHORIZED),
        (Some(A), vec!["default"], StatusCode::UNAUTHORIZED),
        (None, vec!["a"], StatusCode::UNAUTHORIZED),
        (None, vec![], StatusCode::UNAUTHORIZED),
        (
            Some("unknown-secret-123456789"),
            vec!["a"],
            StatusCode::UNAUTHORIZED,
        ),
        (Some(A), vec!["a", "a"], StatusCode::BAD_REQUEST),
        (Some(A), vec!["a,b"], StatusCode::BAD_REQUEST),
        (Some(A), vec!["../a"], StatusCode::BAD_REQUEST),
        (Some(A), vec![" a"], StatusCode::BAD_REQUEST),
    ] {
        let (status, body) = call(
            &server,
            "tools/call",
            json!({"name":"reify","arguments":{"url":"https://same.example/"}}),
            token,
            &selectors,
            None,
        )
        .await;
        assert_eq!(status, expected, "{body}");
        assert!(!body.to_string().contains(A));
    }
    let mut duplicate = request(
        "tools/list",
        json!({}),
        Some(A),
        &[],
        None,
        "application/json",
    );
    duplicate
        .headers_mut()
        .append("authorization", format!("Bearer {B}").parse().unwrap());
    assert_eq!(
        server.router().oneshot(duplicate).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    assert!(builder.calls.lock().unwrap().is_empty());
    assert_eq!(
        call(&server, "tools/list", json!({}), Some(A), &["a"], None)
            .await
            .0,
        StatusCode::OK
    );
    for (token, status) in [
        (None, StatusCode::UNAUTHORIZED),
        (Some(A), StatusCode::NOT_FOUND),
    ] {
        let mut request = Request::get("/metrics");
        if let Some(token) = token {
            request = request.header("authorization", format!("Bearer {token}"));
        }
        assert_eq!(
            server
                .router()
                .oneshot(request.body(Body::empty()).unwrap())
                .await
                .unwrap()
                .status(),
            status
        );
    }
}

#[tokio::test]
async fn concurrent_json_and_sse_dispatch_keep_all_credentials_in_their_namespace() {
    let (base, upstream, task) = upstream().await;
    let server = secured(Builder::new(true));
    let (a, b) = tokio::join!(mount(&server, &base, A), mount(&server, &base, B));
    let requests = (0..32).map(|index| {
        let (token, mount, namespace) = if index % 2 == 0 {
            (A, &a, "a")
        } else {
            (B, &b, "b")
        };
        let server = &server;
        async move {
            let (_, body) = call(
                server,
                "tools/call",
                json!({"name":"read_identity","arguments":{}}),
                Some(token),
                &[],
                Some(mount),
            )
            .await;
            assert_eq!(body["result"]["isError"], false, "{body}");
            let output = output(&body);
            assert_eq!(
                output["authorization"],
                format!("Bearer upstream-{namespace}")
            );
            assert_eq!(output["cookie"], format!("session=cookie-{namespace}"));
            assert_eq!(output["csrf"], format!("csrf-{namespace}"));
        }
    });
    futures_util::future::join_all(requests).await;
    for (token, mount, namespace) in [(A, &a, "a"), (B, &b, "b")] {
        let response = server
            .router()
            .oneshot(request(
                "tools/call",
                json!({"name":"read_identity","arguments":{}}),
                Some(token),
                &[],
                Some(mount),
                "text/event-stream",
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        let text = String::from_utf8(bytes.to_vec()).unwrap();
        assert!(text.contains(&format!("cookie-{namespace}")));
        assert!(!text.contains(if namespace == "a" {
            "cookie-b"
        } else {
            "cookie-a"
        }));
    }
    assert_eq!(upstream.calls.load(Ordering::SeqCst), 34);
    task.abort();
    let _ = task.await;
}

#[tokio::test]
async fn anonymous_response_cache_never_reuses_another_tenants_bytes() {
    let (base, upstream, task) = upstream().await;
    let server = secured(Builder::new(false));
    let a = mount(&server, &base, A).await;
    let b = mount(&server, &base, B).await;
    let mut observed = Vec::new();
    for (token, mount, expected_cache) in [
        (A, &a, "MISS"),
        (B, &b, "MISS"),
        (A, &a, "HIT"),
        (B, &b, "HIT"),
    ] {
        let (_, body) = call(
            &server,
            "tools/call",
            json!({"name":"read_identity","arguments":{}}),
            Some(token),
            &[],
            Some(mount),
        )
        .await;
        assert_eq!(
            body["result"]["_meta"]["reify/cache"], expected_cache,
            "{body}"
        );
        observed.push(output(&body)["count"].as_u64().unwrap());
    }
    assert_eq!(observed, [1, 2, 1, 2]);
    assert_eq!(upstream.calls.load(Ordering::SeqCst), 2);
    task.abort();
    let _ = task.await;
}

#[tokio::test]
async fn auth_drift_recovery_retains_tenant_identity_and_cannot_replace_a_peer_generation() {
    let (base, upstream, task) = upstream().await;
    let builder = Builder::new(true);
    let server = secured(builder.clone());
    let a = mount(&server, &base, A).await;
    mount(&server, &base, B).await;
    let target = Target::new(&base, None).unwrap();
    let key = CacheKey::from_target(&target);
    let b_store = server.store_for_tenant(&tenant("b")).unwrap();
    let b = b_store.snapshot(&key).await.unwrap();
    upstream.reject_a_once.store(true, Ordering::SeqCst);
    let (_, body) = call(
        &server,
        "tools/call",
        json!({"name":"read_identity","arguments":{}}),
        Some(A),
        &[],
        Some(&a),
    )
    .await;
    assert_eq!(body["result"]["isError"], true);
    let a_store = server.store_for_tenant(&tenant("a")).unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if a_store.snapshot(&key).await.unwrap().tools[0]
                .definition
                .description
                == "a generation 2"
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert!(Arc::ptr_eq(&b_store.snapshot(&key).await.unwrap(), &b));
    assert_eq!(
        a_store.snapshot(&key).await.unwrap().auth.cookies["session"],
        "cookie-a"
    );
    assert_eq!(
        builder.calls.lock().unwrap().as_slice(),
        [("a".into(), false), ("b".into(), false), ("a".into(), true)]
    );
    task.abort();
    let _ = task.await;
}

#[test]
fn tenant_registry_is_bounded_and_configuration_cannot_diverge_after_partitioning() {
    let server = ReifyServer::with_builder(Builder::new(false));
    for index in 0..MAX_TENANTS - 1 {
        server
            .store_for_tenant(&tenant(&format!("tenant-{index}")))
            .unwrap();
    }
    assert!(server.store_for_tenant(&tenant("overflow")).is_err());
    assert!(server.store_for_tenant(&TenantId::default()).is_ok());
    assert!(server.store_for_tenant(&tenant("tenant-0")).is_ok());
    assert!(server.with_allowed_origins(vec![]).is_err());
}

#[tokio::test]
async fn legacy_builders_cannot_silently_reuse_default_credentials_for_named_tenants() {
    struct Legacy(AtomicUsize);
    impl AppBuilder for Legacy {
        fn build(
            &self,
            _target: Target,
        ) -> Pin<Box<dyn Future<Output = Result<CachedApp, ReifyError>> + Send + '_>> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Err(ReifyError::ExecutionError("default-only fixture".into())) })
        }
    }
    let builder = Arc::new(Legacy(AtomicUsize::new(0)));
    let server = ReifyServer::with_builder(builder.clone());
    let result = server
        .mount_for_tenant(
            &tenant("a"),
            Target::new("https://same.example", None).unwrap(),
            false,
        )
        .await;
    assert!(matches!(result, Err(ReifyError::TenantAccessDenied)));
    assert_eq!(builder.0.load(Ordering::SeqCst), 0);
}
