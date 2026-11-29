use axum::body::{Body, to_bytes};
use http::{Request, StatusCode};
use reify_bridge::{
    BridgeClient, BridgeServer, ForwardRequest, ForwardResponse, ForwardTransport, ResponseBody,
    store::SessionStore,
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

const ROOT: &str = "root-session-scope-token-123456";
const A: &str = "tenant-a-scope-token-123456";
const B: &str = "tenant-b-scope-token-123456";
const APP: &str = "https://app.example.com";
const API: &str = "https://api.example.com";

fn auth(secret: &str) -> AuthContext {
    AuthContext {
        authorization_header: Some(format!("Bearer {secret}")),
        csrf_tokens: HashMap::from([("x-csrf-token".into(), format!("csrf-{secret}"))]),
        ..Default::default()
    }
}
struct Echo;
impl ForwardTransport for Echo {
    fn forward(
        &self,
        request: ForwardRequest,
    ) -> Pin<Box<dyn Future<Output = Result<ForwardResponse, ReifyError>> + Send + '_>> {
        Box::pin(async move {
            Ok(ForwardResponse {
                status: 200,
                headers: HashMap::new(),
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
async fn call(
    bridge: &BridgeServer,
    method: &str,
    path: &str,
    token: &str,
    payload: Value,
) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .body(Body::from(payload.to_string()))
        .unwrap();
    let response = bridge.router().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}
async fn read(bridge: &BridgeServer, origin: &str, token: &str) -> Value {
    let (status, body) = call(
        bridge,
        "GET",
        &format!("/session/auth?origin={origin}"),
        token,
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["auth"].clone()
}
async fn forward(bridge: &BridgeServer, origin: &str, token: &str) -> Value {
    let (status, body) = call(
        bridge,
        "POST",
        "/forward",
        token,
        json!({"target_url":format!("{origin}/private"),"method":"GET"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["body"]["value"].clone()
}

#[tokio::test]
async fn session_file_host_keys_work_for_native_reads_with_tenant_isolation() {
    let bridge = fixture();
    // This is the same map and insertion path used by CLI --session-file.
    let file = serde_json::to_vec(&HashMap::from([("EXAMPLE.com.", auth("default"))])).unwrap();
    let entries: HashMap<String, AuthContext> = serde_json::from_slice(&file).unwrap();
    for (domain, auth) in entries {
        bridge.store().insert(&domain, auth).await.unwrap();
    }
    bridge
        .store()
        .for_tenant(TenantId::new("a").unwrap())
        .insert("example.com", auth("a"))
        .await
        .unwrap();
    for origin in [
        "https://example.com",
        "https://example.com.",
        "http://example.com:8080",
    ] {
        assert_eq!(
            read(&bridge, origin, ROOT).await["authorization_header"],
            "Bearer default"
        );
        assert_eq!(
            read(&bridge, origin, A).await["authorization_header"],
            "Bearer a"
        );
        assert!(read(&bridge, origin, B).await.is_null());
        assert_eq!(
            forward(&bridge, origin, A).await["authorization"],
            "Bearer a"
        );
    }
    for origin in [
        "https://api.example.com",
        "https://example.com.evil.test",
        "https://otherexample.com",
    ] {
        assert!(read(&bridge, origin, ROOT).await.is_null());
    }
    bridge.store().insert("[::1]", auth("ipv6")).await.unwrap();
    assert_eq!(
        read(&bridge, "http://[::1]:9090", ROOT).await["authorization_header"],
        "Bearer ipv6"
    );
}

#[tokio::test]
async fn explicit_sibling_scope_preserves_tenant_scheme_port_and_host_boundaries() {
    let bridge = fixture();
    for (token, secret) in [(ROOT, "root"), (A, "a"), (B, "b")] {
        let (status, _) = call(&bridge, "POST", "/session", token, json!({
            "origin":APP, "allowed_origins":[API], "headers":{"authorization":format!("Bearer {secret}"), "x-csrf-token":format!("csrf-{secret}")}, "ttl_seconds":60
        })).await;
        assert_eq!(status, StatusCode::OK);
    }
    for (token, secret) in [(ROOT, "root"), (A, "a"), (B, "b")] {
        for origin in [APP, API] {
            assert_eq!(
                read(&bridge, origin, token).await["authorization_header"],
                format!("Bearer {secret}")
            );
            let headers = forward(&bridge, origin, token).await;
            assert_eq!(headers["authorization"], format!("Bearer {secret}"));
            assert_eq!(headers["x-csrf-token"], format!("csrf-{secret}"));
        }
        for origin in [
            "https://example.com",
            "https://unlisted.example.com",
            "http://api.example.com",
            "https://api.example.com:8443",
            "https://api.example.com.evil.test",
            "https://api.other.com",
        ] {
            assert!(read(&bridge, origin, token).await.is_null(), "{origin}");
            assert_eq!(forward(&bridge, origin, token).await, json!({}));
        }
    }
    let (_, listed) = call(&bridge, "GET", "/sessions", A, Value::Null).await;
    assert_eq!(listed["sessions"][0]["allowed_origins"], json!([API]));
    assert!(!listed.to_string().contains("csrf-a"));
    call(&bridge, "DELETE", "/session", A, json!({"origin":APP})).await;
    assert!(read(&bridge, API, A).await.is_null());
    assert!(read(&bridge, APP, A).await.is_null());
    assert_eq!(
        read(&bridge, API, B).await["authorization_header"],
        "Bearer b"
    );
    assert_eq!(
        read(&bridge, API, ROOT).await["authorization_header"],
        "Bearer root"
    );
}

#[tokio::test]
async fn replacing_scopes_and_expiring_them_cannot_leak_between_tenants() {
    let store = SessionStore::new();
    let a = store.for_tenant(TenantId::new("a").unwrap());
    let b = store.for_tenant(TenantId::new("b").unwrap());
    let app: Url = APP.parse().unwrap();
    let api: Url = API.parse().unwrap();
    for (view, secret) in [(&a, "a"), (&b, "b")] {
        view.insert_origin_scoped(&app, std::slice::from_ref(&api), auth(secret))
            .await
            .unwrap();
    }
    a.insert_origin(&app, auth("replacement")).await.unwrap();
    assert!(a.auth_for_origin(&api).await.is_none());
    assert!(b.auth_for_origin(&api).await.is_some());
    let mut expired = auth("expired");
    expired.expires_at = Some(chrono::Utc::now() - chrono::Duration::seconds(1));
    a.insert_origin_scoped(&app, std::slice::from_ref(&api), expired)
        .await
        .unwrap();
    assert!(a.auth_for_origin(&api).await.is_none());
    assert!(a.origins().await.is_empty());
    assert_eq!(b.origins().await.len(), 1);
    assert!(store.auth_for_origin(&api).await.is_none());
}

#[tokio::test]
async fn exact_entries_win_and_overlapping_explicit_scopes_fail_closed() {
    let store = SessionStore::new();
    let api: Url = API.parse().unwrap();
    store
        .insert_origin_scoped(
            &APP.parse().unwrap(),
            std::slice::from_ref(&api),
            auth("app"),
        )
        .await
        .unwrap();
    store
        .insert_origin_scoped(
            &"https://other.example.com".parse().unwrap(),
            std::slice::from_ref(&api),
            auth("other"),
        )
        .await
        .unwrap();
    assert!(store.auth_for_origin(&api).await.is_none());
    store.insert("api.example.com", auth("host")).await.unwrap();
    assert_eq!(
        store
            .auth_for_origin(&api)
            .await
            .unwrap()
            .authorization_header
            .as_deref(),
        Some("Bearer host")
    );
    store.insert_origin(&api, auth("exact")).await.unwrap();
    assert_eq!(
        store
            .auth_for_origin(&api)
            .await
            .unwrap()
            .authorization_header
            .as_deref(),
        Some("Bearer exact")
    );
    let mut expired = auth("expired");
    expired.expires_at = Some(chrono::Utc::now() - chrono::Duration::seconds(1));
    store.insert_origin(&api, expired).await.unwrap();
    assert!(store.auth_for_origin(&api).await.is_none());
}

#[tokio::test]
async fn cookie_less_bearer_csrf_and_custom_auth_bundles_roundtrip() {
    let bridge = fixture();
    for headers in [
        json!({"authorization":"Bearer spa"}),
        json!({"cookie":"", "X-CSRF-Token":"csrf-only"}),
        json!({"x-xsrf-token":"xsrf-only"}),
        json!({"X-API-Key":"custom-only"}),
    ] {
        let (status, body) = call(
            &bridge,
            "POST",
            "/session",
            A,
            json!({"origin":APP,"headers":headers,"ttl_seconds":60}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let forwarded = forward(&bridge, APP, A).await;
        assert!(forwarded.get("cookie").is_none());
        for (name, value) in headers.as_object().unwrap() {
            if name != "cookie" {
                assert_eq!(forwarded[&name.to_ascii_lowercase()], *value);
            }
        }
        assert!(read(&bridge, APP, B).await.is_null());
    }
}

#[tokio::test]
async fn rejected_scopes_or_headers_preserve_the_previous_live_session() {
    let bridge = fixture();
    call(
        &bridge,
        "POST",
        "/session",
        A,
        json!({"origin":APP,"headers":{"authorization":"Bearer original"},"ttl_seconds":60}),
    )
    .await;
    let mut payloads = Vec::new();
    for headers in [
        json!({"cookie":""}),
        json!({"user-agent":"only"}),
        json!({"authorization":""}),
        json!({"authorization":"Bearer x\r\nInjected: yes"}),
        json!({"x-api-key":"x","X-API-Key":"y"}),
        json!({"host":"evil.test"}),
        json!({"x-reify-tenant":"b"}),
        json!({"content-type":"application/json"}),
        json!({"cookie":"invalid cookie"}),
        json!({"x-api-key":"v".repeat(65536)}),
    ] {
        payloads.push(json!({"origin":APP,"headers":headers,"ttl_seconds":60}));
    }
    for scopes in [
        json!(["https://api.example.com/path"]),
        json!(["https://user:pass@api.example.com"]),
        json!(["file:///tmp"]),
        json!(vec![API; 33]),
    ] {
        payloads.push(json!({"origin":APP,"allowed_origins":scopes,"headers":{"authorization":"Bearer replacement"},"ttl_seconds":60}));
    }
    for payload in payloads {
        let (status, body) = call(&bridge, "POST", "/session", A, payload).await;
        assert!(status.is_client_error(), "{status}: {body}");
        assert!(!body.to_string().contains("Bearer"));
        assert_eq!(
            read(&bridge, APP, A).await["authorization_header"],
            "Bearer original"
        );
    }
}

#[tokio::test]
async fn empty_cookie_counts_toward_original_session_header_limits() {
    let bridge = fixture();
    let (status, _) = call(
        &bridge,
        "POST",
        "/session",
        A,
        json!({"origin":APP,"headers":{"authorization":"Bearer original"},"ttl_seconds":60}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let mut fields: HashMap<String, String> = (0..128)
        .map(|index| (format!("x-{index:03}"), "v".into()))
        .collect();
    fields.insert("cookie".into(), String::new());
    let bytes = HashMap::from([
        ("cookie".into(), String::new()),
        (
            "x-key".into(),
            "v".repeat(
                reify_core::http_headers::MAX_HEADER_BYTES - "cookie".len() - "x-key".len() + 1,
            ),
        ),
    ]);
    for headers in [&fields, &bytes] {
        let (status, body) = call(
            &bridge,
            "POST",
            "/session",
            A,
            json!({"origin":APP,"headers":headers,"ttl_seconds":60}),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(
            read(&bridge, APP, A).await["authorization_header"],
            "Bearer original"
        );
        assert!(read(&bridge, APP, B).await.is_null());
    }
    fields.remove("x-127");
    let (status, body) = call(
        &bridge,
        "POST",
        "/session",
        A,
        json!({"origin":APP,"headers":fields,"ttl_seconds":60}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn native_lookup_rejects_unsupported_or_secret_bearing_targets_before_connecting() {
    let client = BridgeClient::new(ROOT.into()).unwrap();
    for origin in [
        "ftp://example.com",
        "file:///tmp",
        "https://user:secret@example.com",
    ] {
        assert!(matches!(
            client.auth_for(&origin.parse().unwrap()).await,
            Err(ReifyError::InvalidTargetUrl(_))
        ));
    }
}

#[tokio::test]
async fn explicit_scope_does_not_infer_trust_from_public_suffixes_or_unicode_labels() {
    let store = SessionStore::new();
    for (source, allowed, rejected) in [
        (
            "https://app.example.co.uk",
            "https://api.example.co.uk",
            "https://api.other.co.uk",
        ),
        (
            "https://app.bücher.example",
            "https://api.bücher.example",
            "https://api.bucher.example",
        ),
    ] {
        let source: Url = source.parse().unwrap();
        let allowed: Url = allowed.parse().unwrap();
        store
            .insert_origin_scoped(&source, std::slice::from_ref(&allowed), auth("explicit"))
            .await
            .unwrap();
        assert!(store.auth_for_origin(&allowed).await.is_some());
        assert!(
            store
                .auth_for_origin(&rejected.parse().unwrap())
                .await
                .is_none()
        );
    }
}
