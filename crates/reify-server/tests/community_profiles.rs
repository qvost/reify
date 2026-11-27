#[path = "../../../test-support/profile_registry.rs"]
mod fixture;
use axum::{
    Json, Router,
    body::{Body, Bytes, to_bytes},
    extract::State,
    routing::any,
};
use chrono::{Duration as ChronoDuration, Utc};
use http::{Method, Request, Uri};
use reify_core::{
    domain::Target,
    mcp::PROTOCOL_VERSION,
    profiles::registry::{ProfileCatalog, TrustStore},
};
use reify_probe::ProbeEngine;
use reify_server::{AppBuilder, BrowserAppBuilder, ReifyServer, community_app};
use reify_synth::SynthEngine;
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tower::ServiceExt;

const DOMAIN: &str = "catalog.example";
fn catalog(
    payload: &Value,
    domain: &str,
    origin: &str,
    now: chrono::DateTime<Utc>,
) -> Arc<ProfileCatalog> {
    let trust = TrustStore::from_json(
        &serde_json::to_vec(&fixture::trust_json(&[domain], &[origin])).unwrap(),
    )
    .unwrap();
    Arc::new(
        ProfileCatalog::new([trust.verify(&fixture::sign(payload), domain, now).unwrap()]).unwrap(),
    )
}
fn builder(catalog: Arc<ProfileCatalog>) -> BrowserAppBuilder {
    BrowserAppBuilder::new(
        Arc::new(ProbeEngine::with_chromium(
            "/missing/community-profile-test-chromium",
        )),
        Arc::new(SynthEngine::new()),
    )
    .with_community_profiles(catalog)
}
async fn rpc(server: &ReifyServer, method: &str, mut params: Value, mount: Option<&str>) -> Value {
    params["_meta"] = json!({"io.modelcontextprotocol/protocolVersion":PROTOCOL_VERSION,"io.modelcontextprotocol/clientCapabilities":{}});
    if let Some(mount) = mount {
        params["_meta"]["reify/mount"] = json!(mount);
    }
    let mut request = Request::post("/mcp")
        .header("content-type", "application/json")
        .header("accept", "application/json")
        .header("MCP-Protocol-Version", PROTOCOL_VERSION)
        .header("Mcp-Method", method);
    if let Some(name) = params["name"].as_str() {
        request = request.header("Mcp-Name", name);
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
    let value: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await.unwrap())
            .unwrap();
    if value.get("error").is_some() {
        value
    } else {
        value["result"].clone()
    }
}

#[tokio::test]
async fn verified_offline_mount_uses_normal_cache_and_fresh_bypasses_both_catalogs() {
    let now = Utc::now();
    let origin = "https://api.catalog.example";
    let catalog = catalog(&fixture::payload(DOMAIN, origin, now), DOMAIN, origin, now);
    let builder = builder(catalog);
    let target = Target::new("https://catalog.example", Some("search".into())).unwrap();
    assert!(builder.build_live(target.clone()).await.is_err());
    let server = ReifyServer::with_builder(Arc::new(builder));
    let first = server.mount(target.clone()).await.unwrap();
    assert!(!first.cache_hit);
    assert_eq!(first.app.tools.len(), 1);
    assert!(first.app.auth.authorization_header.is_none());
    assert!(first.app.auth.cookies.is_empty());
    let prepared = server.store().prepared(&first.key).await.unwrap().unwrap();
    let arguments = json!({"q":"rust & 雪", "limit":3});
    let rendered = prepared.renderer(0).unwrap().render(&arguments).unwrap();
    assert_eq!(rendered.url.origin().ascii_serialization(), origin);
    assert!(
        rendered
            .url
            .query_pairs()
            .any(|(key, value)| key == "query" && value == "rust & 雪")
    );
    let cached = server.mount(target.clone()).await.unwrap();
    assert!(cached.cache_hit);
    assert_eq!(first.token, cached.token);
    assert!(server.mount_fresh(target.clone()).await.is_err());
    assert!(server.mount(target).await.unwrap().cache_hit);
}

#[tokio::test]
async fn expiry_caps_mount_ttl_and_expired_catalogs_fall_back_to_live_discovery() {
    let now = Utc::now();
    let origin = "https://api.catalog.example";
    let mut payload = fixture::payload(DOMAIN, origin, now);
    payload["expires_at"] = json!((now + ChronoDuration::seconds(30)).timestamp());
    let active = catalog(&payload, DOMAIN, origin, now);
    let target = Target::new("https://catalog.example", None).unwrap();
    let (_, app) = community_app(target.clone(), &active).unwrap();
    assert!(app.ttl <= Duration::from_secs(30));
    assert!(app.remaining() > Duration::ZERO);
    let past = now - ChronoDuration::hours(2);
    let expired = catalog(
        &fixture::payload(DOMAIN, origin, past),
        DOMAIN,
        origin,
        past,
    );
    assert!(community_app(target.clone(), &expired).is_none());
    assert!(builder(expired).build(target).await.is_err());
}

#[tokio::test]
async fn embedded_precedence_disabled_profiles_and_unrelated_goals_preserve_discovery_policy() {
    let now = Utc::now();
    let origin = "https://api.github.com";
    let installed = catalog(
        &fixture::payload("github.com", origin, now),
        "github.com",
        origin,
        now,
    );
    let target = Target::new("https://github.com", None).unwrap();
    let app = builder(installed.clone())
        .build(target.clone())
        .await
        .unwrap();
    assert!(
        app.tools
            .iter()
            .any(|tool| tool.definition.name == "search_repositories")
    );
    assert!(
        !app.tools
            .iter()
            .any(|tool| tool.definition.name == "search_items")
    );
    assert!(
        builder(installed)
            .with_profiles(false)
            .build(target)
            .await
            .is_err()
    );
    let origin = "https://api.catalog.example";
    let installed = catalog(&fixture::payload(DOMAIN, origin, now), DOMAIN, origin, now);
    let target = Target::new("https://catalog.example", Some("unrelated weather".into())).unwrap();
    assert!(builder(installed).build(target).await.is_err());
}

type Calls = Arc<Mutex<Vec<(Method, String, Value)>>>;
async fn upstream(
    State(calls): State<Calls>,
    method: Method,
    uri: Uri,
    body: Bytes,
) -> Json<Value> {
    let body = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body).unwrap()
    };
    calls
        .lock()
        .unwrap()
        .push((method.clone(), uri.to_string(), body.clone()));
    Json(json!({"method":method.as_str(),"path":uri.path(),"body":body,"ok":true}))
}
#[tokio::test]
async fn signed_profiles_mount_list_and_execute_real_http_through_mcp() {
    let calls: Calls = Arc::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let router = Router::new()
        .fallback(any(upstream))
        .with_state(calls.clone());
    let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let now = Utc::now();
    let installed = catalog(
        &fixture::payload(DOMAIN, &origin, now),
        DOMAIN,
        &origin,
        now,
    );
    let server = ReifyServer::with_builder(Arc::new(builder(installed)));
    let mounted = rpc(
        &server,
        "tools/call",
        json!({"name":"reify","arguments":{"url":"https://catalog.example"}}),
        None,
    )
    .await;
    assert_eq!(mounted["isError"], false, "{mounted}");
    let mount = mounted["structuredContent"]["mount"].as_str().unwrap();
    assert!(
        calls.lock().unwrap().is_empty(),
        "mount must not perform discovery or execute a tool"
    );
    let listing = rpc(&server, "tools/list", json!({}), Some(mount)).await;
    let create = listing["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "create_item")
        .unwrap();
    assert_eq!(create["annotations"]["destructiveHint"], true);
    assert!(
        create["_meta"]["reify/provenance"]["tags"]
            .as_array()
            .unwrap()
            .contains(&json!("signed-profile"))
    );
    for (name, args) in [
        ("search_items", json!({"q":"a/b & 雪","limit":2})),
        ("get_item", json!({"id":"a/b?next=evil"})),
        ("create_item", json!({"name":"Rust","enabled":true})),
    ] {
        let result = rpc(
            &server,
            "tools/call",
            json!({"name":name,"arguments":args}),
            Some(mount),
        )
        .await;
        assert_eq!(result["isError"], false, "{result}");
    }
    {
        let observed = calls.lock().unwrap();
        assert_eq!(observed.len(), 3);
        assert!(observed[0].1.contains("query=a%2Fb+%26+%E9%9B%AA"));
        assert_eq!(observed[1].1, "/v1/items/a%2Fb%3Fnext=evil");
        assert_eq!(observed[2].0, Method::POST);
        assert_eq!(observed[2].2, json!({"name":"Rust","enabled":true}));
    }
    let result = rpc(
        &server,
        "tools/call",
        json!({"name":"search_items","arguments":{"q":42}}),
        Some(mount),
    )
    .await;
    assert_eq!(result["error"]["code"], -32602);
    assert_eq!(calls.lock().unwrap().len(), 3);
    task.abort();
    let _ = task.await;
}
