use axum::body::{Body, to_bytes};
use http::{Request, StatusCode};
use reify_bridge::{
    BridgeClient, BridgeServer, ForwardRequest, ForwardResponse, ForwardTransport, ResponseBody,
};
use reify_core::{
    ReifyError,
    domain::AuthContext,
    tenant::{TenantId, TenantTokens},
};
use serde_json::{Value, json};
use std::{collections::HashMap, future::Future, pin::Pin, sync::Arc};
use tower::ServiceExt;
use url::Url;

const ROOT: &str = "default-bridge-secret-12345";
const A: &str = "agent-a-bridge-secret-12345";
const B: &str = "agent-b-bridge-secret-12345";
const ORIGIN: &str = "https://same.example";

struct Echo;
impl ForwardTransport for Echo {
    fn forward(
        &self,
        request: ForwardRequest,
    ) -> Pin<Box<dyn Future<Output = Result<ForwardResponse, ReifyError>> + Send + '_>> {
        Box::pin(async move {
            Ok(ForwardResponse {
                status: 200,
                headers: Default::default(),
                body: ResponseBody::Json(json!(request.headers)),
            })
        })
    }
}
fn fixture() -> BridgeServer {
    let mut tokens = TenantTokens::default();
    tokens
        .insert(TenantId::new("a").unwrap(), A.into())
        .unwrap();
    tokens
        .insert(TenantId::new("b").unwrap(), B.into())
        .unwrap();
    BridgeServer::with_transport(Arc::new(Echo), ROOT.into())
        .unwrap()
        .with_tenant_tokens(tokens)
        .unwrap()
}
fn session(origin: &str, secret: &str) -> Value {
    json!({"origin":origin,"headers":{"cookie":format!("session={secret}"),"authorization":format!("Bearer upstream-{secret}"),"x-csrf-token":format!("csrf-{secret}")},"ttl_seconds":60})
}
async fn call(
    bridge: &BridgeServer,
    method: &str,
    path: &str,
    token: &str,
    selectors: &[&str],
    payload: Value,
) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json");
    if !token.is_empty() {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    for selector in selectors {
        request = request.header("x-reify-tenant", *selector);
    }
    let response = bridge
        .router()
        .oneshot(request.body(Body::from(payload.to_string())).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}
async fn forward(bridge: &BridgeServer, token: &str, tenant: &[&str]) -> Value {
    let (status, body) = call(
        bridge,
        "POST",
        "/forward",
        token,
        tenant,
        json!({"target_url":format!("{ORIGIN}/api"),"method":"GET","headers":{}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["body"]["value"].clone()
}

#[tokio::test]
async fn identical_origins_keep_cookies_authorization_csrf_and_revocation_isolated() {
    let bridge = fixture();
    let (a, b, root) = tokio::join!(
        call(
            &bridge,
            "POST",
            "/session",
            A,
            &[],
            session(ORIGIN, "a-secret")
        ),
        call(
            &bridge,
            "POST",
            "/session",
            B,
            &["b"],
            session(ORIGIN, "b-secret")
        ),
        call(
            &bridge,
            "POST",
            "/session",
            ROOT,
            &[],
            session(ORIGIN, "root-secret")
        ),
    );
    for response in [a, b, root] {
        assert_eq!(response.0, StatusCode::OK);
    }
    for (token, namespace, secret) in [
        (A, "a", "a-secret"),
        (B, "b", "b-secret"),
        (ROOT, "default", "root-secret"),
    ] {
        let headers = forward(&bridge, token, &[namespace]).await;
        assert_eq!(headers["cookie"], format!("session={secret}"));
        assert_eq!(
            headers["authorization"],
            format!("Bearer upstream-{secret}")
        );
        assert_eq!(headers["x-csrf-token"], format!("csrf-{secret}"));
        assert!(headers.get("x-reify-tenant").is_none());
        let (_, auth) = call(
            &bridge,
            "GET",
            &format!("/session/auth?origin={ORIGIN}"),
            token,
            &[],
            Value::Null,
        )
        .await;
        assert_eq!(
            auth["auth"]["custom_headers"]["cookie"],
            format!("session={secret}")
        );
    }
    assert_eq!(
        call(
            &bridge,
            "DELETE",
            "/session",
            B,
            &[],
            json!({"origin":ORIGIN})
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    assert!(
        forward(&bridge, B, &[])
            .await
            .as_object()
            .unwrap()
            .is_empty()
    );
    assert_eq!(forward(&bridge, A, &[]).await["cookie"], "session=a-secret");
    assert_eq!(
        forward(&bridge, ROOT, &[]).await["cookie"],
        "session=root-secret"
    );
}

#[tokio::test]
async fn every_credential_route_rejects_foreign_or_ambiguous_namespace_selectors() {
    let bridge = fixture();
    call(
        &bridge,
        "POST",
        "/session",
        A,
        &[],
        session(ORIGIN, "a-secret"),
    )
    .await;
    let routes = [
        ("GET", "/sessions".to_owned(), Value::Null),
        ("GET", format!("/session/auth?origin={ORIGIN}"), Value::Null),
        ("POST", "/session".into(), session(ORIGIN, "overwrite")),
        ("DELETE", "/session".into(), json!({"origin":ORIGIN})),
        (
            "POST",
            "/forward".into(),
            json!({"target_url":ORIGIN,"method":"GET","headers":{}}),
        ),
    ];
    for (method, path, payload) in routes {
        for (token, selectors) in [
            (A, vec!["b"]),
            (A, vec!["default"]),
            (B, vec!["a"]),
            (ROOT, vec!["a"]),
            (A, vec!["a", "a"]),
            (A, vec!["a,b"]),
            (A, vec![" a"]),
            (A, vec!["../a"]),
            ("unknown-secret-123456789", vec!["a"]),
            ("", vec!["a"]),
        ] {
            let (status, body) =
                call(&bridge, method, &path, token, &selectors, payload.clone()).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {path}: {body}");
            assert!(!body.to_string().contains("a-secret"));
        }
    }
    assert_eq!(forward(&bridge, A, &[]).await["cookie"], "session=a-secret");
}

#[tokio::test]
async fn session_lists_and_legacy_host_bundles_do_not_fall_back_between_tenants() {
    let bridge = fixture();
    call(
        &bridge,
        "POST",
        "/session",
        A,
        &[],
        session("https://a.example", "a-secret"),
    )
    .await;
    call(
        &bridge,
        "POST",
        "/session",
        B,
        &[],
        session("https://b.example", "b-secret"),
    )
    .await;
    for (token, expected) in [(A, "https://a.example"), (B, "https://b.example")] {
        let (_, body) = call(&bridge, "GET", "/sessions", token, &[], Value::Null).await;
        assert_eq!(body["sessions"].as_array().unwrap().len(), 1);
        assert_eq!(body["sessions"][0]["origin"], expected);
        assert!(!body.to_string().contains("secret"));
    }
    let auth = |value: &str| AuthContext {
        cookies: HashMap::from([("session".into(), value.into())]),
        ..Default::default()
    };
    bridge
        .store()
        .insert("same.example", auth("root-only"))
        .await
        .unwrap();
    let a = bridge.store().for_tenant(TenantId::new("a").unwrap());
    a.insert("same.example", auth("a-only")).await.unwrap();
    assert_eq!(forward(&bridge, A, &[]).await["cookie"], "session=a-only");
    assert!(
        forward(&bridge, B, &[])
            .await
            .as_object()
            .unwrap()
            .is_empty()
    );
    a.remove("same.example").await.unwrap();
    assert!(
        forward(&bridge, A, &[])
            .await
            .as_object()
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        forward(&bridge, ROOT, &[]).await["cookie"],
        "session=root-only"
    );
}

#[tokio::test]
async fn native_clients_enforce_scope_and_live_revocation_over_real_http() {
    let bridge = fixture();
    call(
        &bridge,
        "POST",
        "/session",
        A,
        &[],
        session(ORIGIN, "a-secret"),
    )
    .await;
    call(
        &bridge,
        "POST",
        "/session",
        B,
        &[],
        session(ORIGIN, "b-secret"),
    )
    .await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint: Url = format!("http://{}/", listener.local_addr().unwrap())
        .parse()
        .unwrap();
    let serving = bridge.clone();
    let task = tokio::spawn(async move {
        serving
            .serve_listener(listener, std::future::pending())
            .await
    });
    let a = BridgeClient::with_endpoint(A.into(), endpoint.clone())
        .unwrap()
        .for_tenant(TenantId::new("a").unwrap());
    let b = BridgeClient::with_endpoint(B.into(), endpoint.clone())
        .unwrap()
        .for_tenant(TenantId::new("b").unwrap());
    let origin: Url = ORIGIN.parse().unwrap();
    let (first, second) = tokio::join!(a.auth_for(&origin), b.auth_for(&origin));
    assert_eq!(
        first.unwrap().unwrap().custom_headers["cookie"],
        "session=a-secret"
    );
    assert_eq!(
        second.unwrap().unwrap().custom_headers["cookie"],
        "session=b-secret"
    );
    let spoof = BridgeClient::with_endpoint(A.into(), endpoint.clone())
        .unwrap()
        .for_tenant(TenantId::new("b").unwrap());
    assert!(spoof.auth_for(&origin).await.is_err());
    let default = BridgeClient::with_endpoint(ROOT.into(), endpoint)
        .unwrap()
        .for_tenant(TenantId::new("a").unwrap());
    assert!(default.auth_for(&origin).await.is_err());
    call(
        &bridge,
        "DELETE",
        "/session",
        A,
        &[],
        json!({"origin":ORIGIN}),
    )
    .await;
    assert!(a.auth_for(&origin).await.unwrap().is_none());
    assert!(b.auth_for(&origin).await.unwrap().is_some());
    task.abort();
    let _ = task.await;
}

#[test]
fn native_clients_reject_non_loopback_endpoints_and_secret_bearing_urls() {
    for url in [
        "https://127.0.0.1/",
        "http://example.com/",
        "http://localhost/",
        "http://127.0.0.1/path",
        "http://secret@127.0.0.1/",
        "http://127.0.0.1/?token=secret",
        "http://127.0.0.1/#secret",
    ] {
        assert!(BridgeClient::with_endpoint(A.into(), url.parse().unwrap()).is_err());
    }
}
