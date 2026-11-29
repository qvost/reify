use axum::{
    Router,
    body::{Body, to_bytes},
    extract::State,
    http::{HeaderMap, Request, StatusCode},
    response::Html,
    routing::get,
};
use reify_core::{
    cache::CacheKey,
    domain::{AuthContext, Target},
    mcp::{PROTOCOL_VERSION, encode_header_value},
};
use reify_server::{ReifyServer, store::CachedApp};
use serde_json::{Value, json};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tower::ServiceExt;

fn server() -> ReifyServer {
    ReifyServer::new(
        Arc::new(reify_probe::ProbeEngine::with_chromium(
            "/missing/export-test-browser",
        )),
        Arc::new(reify_synth::SynthEngine::new()),
    )
}
async fn mount(
    server: &ReifyServer,
    url: &str,
    documents: &[url::Url],
    auth: AuthContext,
) -> (String, CacheKey) {
    let target = Target::new(url, None).unwrap();
    let tools = reify_synth::SynthEngine::new()
        .synthesize_with_documents(&target, &[], &auth, &target.url, documents)
        .unwrap()
        .tools;
    let key = CacheKey::from_document(&target);
    server
        .store()
        .insert(
            key,
            CachedApp {
                target: target.clone(),
                tools,
                auth,
                created_at: Instant::now(),
                ttl: Duration::from_secs(60),
                rendered_document: None,
            },
        )
        .await
        .unwrap();
    let mounted = server.mount(target).await.unwrap();
    assert!(mounted.cache_hit);
    (mounted.token, key)
}
fn request(method: &str, mut params: Value, mount: Option<&str>, accept: &str) -> Request<Body> {
    params["_meta"]["io.modelcontextprotocol/protocolVersion"] = json!(PROTOCOL_VERSION);
    params["_meta"]["io.modelcontextprotocol/clientCapabilities"] = json!({});
    if let Some(mount) = mount {
        params["_meta"]["reify/mount"] = json!(mount);
    }
    let mut builder = Request::post("/mcp")
        .header("content-type", "application/json")
        .header("accept", accept)
        .header("mcp-method", method)
        .header("mcp-protocol-version", PROTOCOL_VERSION);
    let name = if method == "resources/read" {
        params["uri"].as_str()
    } else if method == "prompts/get" {
        params["name"].as_str()
    } else {
        None
    };
    if let Some(name) = name {
        builder = builder.header("mcp-name", encode_header_value(name).unwrap());
    }
    builder
        .body(Body::from(
            json!({"jsonrpc":"2.0","id":7,"method":method,"params":params}).to_string(),
        ))
        .unwrap()
}
async fn call(
    server: &ReifyServer,
    method: &str,
    params: Value,
    mount: Option<&str>,
) -> (StatusCode, HeaderMap, Value) {
    let response = server
        .router()
        .oneshot(request(method, params, mount, "application/json"))
        .await
        .unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    (status, headers, serde_json::from_slice(&bytes).unwrap())
}
async fn upstream() -> (String, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
    async fn page(
        State(calls): State<Arc<AtomicUsize>>,
        headers: HeaderMap,
    ) -> (HeaderMap, Html<String>) {
        calls.fetch_add(1, Ordering::SeqCst);
        let mut response = HeaderMap::new();
        response.insert("cache-control", "max-age=60".parse().unwrap());
        let value = if headers.contains_key("authorization") {
            "Authorized page"
        } else {
            "Public page"
        };
        (
            response,
            Html(format!(
                "<main><h1>{value}</h1><a href='/docs/child'>Child</a></main>"
            )),
        )
    }
    let calls = Arc::new(AtomicUsize::new(0));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let router = Router::new()
        .route("/", get(page))
        .route("/docs/child", get(page))
        .route("/other", get(|| async { Html("<h1>Other mount</h1>") }))
        .with_state(Arc::clone(&calls));
    let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (url, calls, task)
}
#[tokio::test]
async fn discovery_advertises_only_implemented_capabilities_and_empty_root_lists() {
    let server = server();
    for method in ["initialize", "server/discover"] {
        let (status, _, body) = call(&server, method, json!({}), None).await;
        assert_eq!(status, StatusCode::OK);
        for name in ["tools", "resources", "prompts"] {
            assert!(body["result"]["capabilities"].get(name).is_some());
        }
        assert!(
            body["result"]["capabilities"]
                .get("subscriptions")
                .is_none()
        );
    }
    for (method, field) in [
        ("resources/list", "resources"),
        ("prompts/list", "prompts"),
        ("resources/templates/list", "resourceTemplates"),
    ] {
        let (_, headers, body) = call(&server, method, json!({}), None).await;
        assert_eq!(body["result"][field], json!([]));
        assert_eq!(body["result"]["cacheScope"], "private");
        assert_eq!(body["result"]["ttlMs"], 0);
        assert_eq!(headers["cache-control"], "no-store");
    }
    let (_, _, schema) = call(
        &server,
        "resources/read",
        json!({"uri":"reify://schemas/workflow-recipe"}),
        None,
    )
    .await;
    let text = schema["result"]["contents"][0]["text"].as_str().unwrap();
    assert!(text.contains("urn:reify:workflow-recipe"));
}
#[tokio::test]
async fn resource_views_use_known_document_plans_and_share_the_upstream_cache() {
    let (base, calls, task) = upstream().await;
    let server = server();
    let (token, _) = mount(
        &server,
        &base,
        &[format!("{base}/docs/child").parse().unwrap()],
        AuthContext::default(),
    )
    .await;
    let (_, _, list) = call(&server, "resources/list", json!({}), Some(&token)).await;
    let resources = list["result"]["resources"].as_array().unwrap();
    assert_eq!(resources.len(), 4);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let content = resources[0]["uri"].as_str().unwrap();
    let links = resources[1]["uri"].as_str().unwrap();
    assert!(content.ends_with("/content"));
    assert!(!content.contains("pages/"));
    assert!(links.ends_with("/links"));
    let (_, headers, body) = call(
        &server,
        "resources/read",
        json!({"uri":content}),
        Some(&token),
    )
    .await;
    assert_eq!(headers["x-reify-cache"], "MISS");
    assert_eq!(body["result"]["contents"][0]["mimeType"], "text/markdown");
    assert!(
        body["result"]["contents"][0]["text"]
            .as_str()
            .unwrap()
            .contains("# Public page")
    );
    assert_eq!(body["result"]["contents"][0]["uri"], content);
    let (_, headers, body) = call(
        &server,
        "resources/read",
        json!({"uri":links}),
        Some(&token),
    )
    .await;
    assert_eq!(headers["x-reify-cache"], "HIT");
    assert_eq!(body["result"]["_meta"]["reify/cache"], "HIT");
    let links: Value =
        serde_json::from_str(body["result"]["contents"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(links["links"][0]["href"], format!("{base}/docs/child"));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let child = resources[2]["uri"].as_str().unwrap();
    let (_, _, body) = call(
        &server,
        "resources/read",
        json!({"uri":child}),
        Some(&token),
    )
    .await;
    assert!(
        body["result"]["contents"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Public page")
    );
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    task.abort();
}
#[tokio::test]
async fn resource_scope_blocks_uri_injection_unknown_mounts_and_expired_generations() {
    let (base, calls, task) = upstream().await;
    let server = server();
    let (token, key) = mount(&server, &base, &[], AuthContext::default()).await;
    for uri in [
        "file:///etc/passwd",
        "https://attacker.test/",
        "reify://attacker.test/content",
        "reify://x/../content",
    ] {
        let (_, _, body) = call(&server, "resources/read", json!({"uri":uri}), Some(&token)).await;
        assert_eq!(body["error"]["code"], -32602);
    }
    for method in ["resources/list", "prompts/list"] {
        let (_, _, body) = call(&server, method, json!({}), Some("unknown")).await;
        assert_eq!(body["error"]["code"], -32602);
        let (_, _, body) = call(&server, method, json!({"cursor":"forged"}), Some(&token)).await;
        assert_eq!(body["error"]["code"], -32602);
    }
    server.store().invalidate(&key).await;
    let (_, _, body) = call(&server, "resources/list", json!({}), Some(&token)).await;
    assert_eq!(body["error"]["code"], -32602);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    task.abort();
}
#[tokio::test]
async fn same_authority_mounts_keep_distinct_resource_content() {
    let (base, _, task) = upstream().await;
    let server = server();
    let (first, _) = mount(
        &server,
        &base,
        &[format!("{base}/docs/child").parse().unwrap()],
        AuthContext::default(),
    )
    .await;
    let (other, _) = mount(
        &server,
        &format!("{base}/other"),
        &[],
        AuthContext::default(),
    )
    .await;
    let (_, _, list) = call(&server, "resources/list", json!({}), Some(&first)).await;
    let uri = list["result"]["resources"][0]["uri"].as_str().unwrap();
    let (_, _, body) = call(&server, "resources/read", json!({"uri":uri}), Some(&other)).await;
    assert!(
        body["result"]["contents"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Other mount")
    );
    let uri = list["result"]["resources"][2]["uri"].as_str().unwrap();
    let (_, _, body) = call(&server, "resources/read", json!({"uri":uri}), Some(&other)).await;
    assert_eq!(body["error"]["code"], -32602);
    task.abort();
}
#[tokio::test]
async fn authenticated_resources_revalidate_credentials_and_never_reuse_shared_bytes() {
    let (base, calls, task) = upstream().await;
    let server = server();
    let auth = AuthContext {
        authorization_header: Some("Bearer private-secret".into()),
        ..Default::default()
    };
    let (token, _) = mount(&server, &base, &[], auth).await;
    let (_, _, list) = call(&server, "resources/list", json!({}), Some(&token)).await;
    let uri = list["result"]["resources"][0]["uri"].as_str().unwrap();
    for _ in 0..2 {
        let (_, headers, body) =
            call(&server, "resources/read", json!({"uri":uri}), Some(&token)).await;
        assert_eq!(headers["x-reify-cache"], "MISS");
        assert!(
            body["result"]["contents"][0]["text"]
                .as_str()
                .unwrap()
                .contains("Authorized page")
        );
        assert!(!body.to_string().contains("private-secret"));
    }
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    task.abort();
}
#[tokio::test]
async fn prompts_are_tailored_validated_and_inert() {
    let (base, calls, task) = upstream().await;
    let server = server();
    let (token, _) = mount(&server, &base, &[], AuthContext::default()).await;
    let (_, _, list) = call(&server, "prompts/list", json!({}), Some(&token)).await;
    assert_eq!(list["result"]["prompts"].as_array().unwrap().len(), 4);
    let name = list["result"]["prompts"][0]["name"].as_str().unwrap();
    for args in [
        json!({}),
        json!({"task":""}),
        json!({"task":7}),
        json!({"task":"Inspect","unknown":"x"}),
        json!([]),
    ] {
        let (_, _, body) = call(
            &server,
            "prompts/get",
            json!({"name":name,"arguments":args}),
            Some(&token),
        )
        .await;
        assert_eq!(body["error"]["code"], -32602);
    }
    let (_, _, body) = call(
        &server,
        "prompts/get",
        json!({"name":name,"arguments":{"task":"Read Methods","context":"Focus on experiments"}}),
        Some(&token),
    )
    .await;
    let text = body["result"]["messages"][0]["content"]["text"]
        .as_str()
        .unwrap();
    for expected in [
        "read_document",
        "JSON Schema",
        "Read Methods",
        "Focus on experiments",
        "mount token",
    ] {
        assert!(text.contains(expected));
    }
    assert_eq!(body["result"]["messages"][0]["role"], "user");
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    task.abort();
}
#[tokio::test]
async fn mutation_prompts_warn_without_exposing_or_executing_upstream_bodies() {
    let server = server();
    let target = Target::new("https://example.test/", None).unwrap();
    let mut tool = reify_synth::SynthEngine::new()
        .synthesize(&target, &[], &AuthContext::default())
        .unwrap()
        .tools
        .remove(0);
    tool.execution_mode = reify_core::domain::ToolKind::WireRpc;
    tool.execution.http_method = "POST".into();
    tool.is_mutation = true;
    let key = CacheKey::from_target(&target);
    server
        .store()
        .insert(
            key,
            CachedApp {
                target: target.clone(),
                tools: vec![tool],
                auth: AuthContext::default(),
                created_at: Instant::now(),
                ttl: Duration::from_secs(60),
                rendered_document: None,
            },
        )
        .await
        .unwrap();
    let mounted = server.mount(target).await.unwrap();
    let (_, _, list) = call(&server, "resources/list", json!({}), Some(&mounted.token)).await;
    assert_eq!(list["result"]["resources"], json!([]));
    let (_, _, body) = call(
        &server,
        "prompts/get",
        json!({"name":"use_read_document","arguments":{"task":"Send a contact request"}}),
        Some(&mounted.token),
    )
    .await;
    let text = body["result"]["messages"][0]["content"]["text"]
        .as_str()
        .unwrap();
    assert!(text.contains("causes upstream side effects"));
    assert!(text.contains("do not retry"));
}
#[tokio::test]
async fn header_mirrors_sse_and_missing_scopes_are_enforced() {
    let server = server();
    let (token, _) = mount(
        &server,
        "https://example.test/",
        &[],
        AuthContext::default(),
    )
    .await;
    let mut req = request(
        "prompts/get",
        json!({"name":"use_read_document","arguments":{"task":"Read"}}),
        Some(&token),
        "application/json",
    );
    req.headers_mut()
        .insert("mcp-name", "other_name".parse().unwrap());
    let response = server.router().oneshot(req).await.unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let bytes = to_bytes(response.into_body(), 100_000).await.unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["error"]["code"], -32020);
    for (method, params) in [
        (
            "resources/read",
            json!({"uri":"reify://example.test/content"}),
        ),
        (
            "prompts/get",
            json!({"name":"use_read_document","arguments":{"task":"Read"}}),
        ),
    ] {
        let (_, _, body) = call(&server, method, params, None).await;
        assert_eq!(body["error"]["code"], -32602);
    }
    for method in ["resources/list", "prompts/list"] {
        let response = server
            .router()
            .oneshot(request(
                method,
                json!({}),
                Some(&token),
                "text/event-stream",
            ))
            .await
            .unwrap();
        assert!(
            response.headers()["content-type"]
                .to_str()
                .unwrap()
                .starts_with("text/event-stream")
        );
        let bytes = to_bytes(response.into_body(), 1_000_000).await.unwrap();
        let text = std::str::from_utf8(&bytes).unwrap();
        assert_eq!(
            text.lines()
                .filter(|line| line.starts_with("data:"))
                .count(),
            1
        );
        assert!(text.contains("\"resultType\":\"complete\""));
    }
}
#[tokio::test]
#[ignore = "release-only prepared export listing benchmark"]
async fn benchmark_prepared_export_lists() {
    let server = server();
    let (token, _) = mount(
        &server,
        "https://example.test/",
        &[],
        AuthContext::default(),
    )
    .await;
    for method in ["resources/list", "prompts/list"] {
        let (field, count) = if method == "resources/list" {
            ("resources", 2)
        } else {
            ("prompts", 4)
        };
        let iterations = 10_000u32;
        let start = Instant::now();
        for _ in 0..iterations {
            let (status, _, body) = call(&server, method, json!({}), Some(&token)).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(body["id"], 7);
            assert_eq!(body["result"][field].as_array().unwrap().len(), count);
            assert!(body.get("error").is_none());
            std::hint::black_box(body);
        }
        println!(
            "prepared_export_list method={method} mean_ns={} iterations={iterations} errors=0 scope=in_process_request_build_route_serialize_parse excludes=network_browser",
            start.elapsed().as_nanos() / u128::from(iterations)
        );
    }
}

#[tokio::test]
async fn list_envelopes_match_owned_models_for_json_sse_and_escaped_ids() {
    use reify_core::mcp::{ListPromptsResult, ListResourcesResult};
    let server = server();
    let (token, _) = mount(
        &server,
        "https://example.test/",
        &[],
        AuthContext::default(),
    )
    .await;
    for mount in [None, Some(token.as_str())] {
        for accept in ["application/json", "text/event-stream"] {
            for id in [json!(7), json!("catalog \" 世界\n")] {
                for (method, field) in [
                    ("resources/list", "resources"),
                    ("prompts/list", "prompts"),
                    ("resources/templates/list", "resourceTemplates"),
                ] {
                    let req = request(method, json!({}), mount, accept);
                    let (parts, body) = req.into_parts();
                    let bytes = to_bytes(body, 100_000).await.unwrap();
                    let mut body: Value = serde_json::from_slice(&bytes).unwrap();
                    body["id"] = id.clone();
                    let req = Request::from_parts(parts, Body::from(body.to_string()));
                    let response = server.router().oneshot(req).await.unwrap();
                    assert_eq!(response.status(), StatusCode::OK);
                    let headers = response.headers().clone();
                    let bytes = to_bytes(response.into_body(), 1_000_000).await.unwrap();
                    let body: Value = if accept == "text/event-stream" {
                        assert_eq!(headers["mcp-stream"], "true");
                        assert_eq!(headers["cache-control"], "no-cache");
                        let text = std::str::from_utf8(&bytes).unwrap();
                        assert_eq!(text.matches("event: message").count(), 1);
                        let messages: Vec<_> = text
                            .lines()
                            .filter_map(|line| line.strip_prefix("data:"))
                            .collect();
                        assert_eq!(messages.len(), 1);
                        serde_json::from_str(messages[0].trim_start()).unwrap()
                    } else {
                        assert_eq!(headers["mcp-stream"], "false");
                        assert_eq!(headers["cache-control"], "no-store");
                        assert_eq!(headers["content-type"], "application/json");
                        serde_json::from_slice(&bytes).unwrap()
                    };
                    assert_eq!(body["jsonrpc"], "2.0");
                    assert_eq!(body["id"], id);
                    assert_eq!(headers["mcp-cache-scope"], "task");
                    let ttl = headers["mcp-ttl-ms"]
                        .to_str()
                        .unwrap()
                        .parse::<u64>()
                        .unwrap();
                    assert_eq!(body["result"]["ttlMs"], ttl);
                    assert_eq!(ttl == 0, mount.is_none());
                    let result = &body["result"];
                    let meta = json!({"io.modelcontextprotocol/serverInfo":{
                        "name":"reify","version":env!("CARGO_PKG_VERSION")
                    }});
                    assert_eq!(result["_meta"], meta);
                    let mut expected = match method {
                        "resources/list" => serde_json::to_value(
                            serde_json::from_value::<ListResourcesResult>(result.clone()).unwrap(),
                        )
                        .unwrap(),
                        "prompts/list" => serde_json::to_value(
                            serde_json::from_value::<ListPromptsResult>(result.clone()).unwrap(),
                        )
                        .unwrap(),
                        _ => json!({"resultType":"complete","resourceTemplates":[],
                            "ttlMs":ttl,"cacheScope":"private"}),
                    };
                    expected["_meta"] = meta;
                    assert_eq!(*result, expected);
                    let expected_count = match (mount.is_some(), method) {
                        (true, "resources/list") => 2,
                        (true, "prompts/list") => 4,
                        _ => 0,
                    };
                    assert_eq!(result[field].as_array().unwrap().len(), expected_count);
                }
            }
        }
    }
}

#[tokio::test]
async fn export_catalogs_follow_replacement_generations_and_current_ttl() {
    let server = server();
    let (token, key) = mount(
        &server,
        "https://example.test/",
        &[],
        AuthContext::default(),
    )
    .await;
    let old = server.store().prepared(&key).await.unwrap().unwrap();
    let (_, _, before) = call(&server, "resources/list", json!({}), Some(&token)).await;
    let mut replacement = server.store().get(&key).await.unwrap();
    replacement.tools[0].definition.name = "fresh_document".into();
    replacement.created_at = Instant::now() - Duration::from_secs(10);
    server.store().insert(key, replacement).await.unwrap();
    let current = server.store().prepared(&key).await.unwrap().unwrap();
    assert!(!Arc::ptr_eq(&old, &current));
    assert_eq!(old.app.tools[0].definition.name, "read_document");
    for (method, field, expected) in [
        ("resources/list", "resources", "fresh_document_content"),
        ("prompts/list", "prompts", "use_fresh_document"),
    ] {
        let (status, headers, body) = call(&server, method, json!({}), Some(&token)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["result"][field][0]["name"], expected);
        let ttl = body["result"]["ttlMs"].as_u64().unwrap();
        assert!((1..=50_000).contains(&ttl));
        assert_eq!(headers["mcp-ttl-ms"], ttl.to_string());
    }
    assert_eq!(
        before["result"]["resources"][0]["name"],
        "read_document_content"
    );
    server.store().invalidate(&key).await;
    for method in ["resources/list", "prompts/list"] {
        let (_, _, body) = call(&server, method, json!({}), Some(&token)).await;
        assert_eq!(body["error"]["code"], -32602);
        assert!(body.get("result").is_none());
    }
}

#[tokio::test]
async fn resource_catalog_filters_unsafe_plans_and_preserves_ipv6_authorities() {
    let server = server();
    let target = Target::new("https://[::1]:8443/", None).unwrap();
    let mut tools = reify_synth::SynthEngine::new()
        .synthesize_with_documents(&target, &[], &AuthContext::default(), &target.url, &[])
        .unwrap()
        .tools;
    let reader = tools[0].clone();
    for (name, url, body) in [
        ("remote", "https://other.test/", None),
        ("credentials", "https://secret@[::1]:8443/", None),
        (
            "body",
            "https://[::1]:8443/",
            Some(json!({"action":"delete"})),
        ),
    ] {
        let mut tool = reader.clone();
        tool.definition.name = name.into();
        tool.execution.upstream_url_template = url.into();
        tool.execution.body_template = body;
        tools.push(tool);
    }
    let key = CacheKey::from_document(&target);
    server
        .store()
        .insert(
            key,
            CachedApp {
                target: target.clone(),
                tools,
                auth: AuthContext::default(),
                created_at: Instant::now(),
                ttl: Duration::from_secs(60),
                rendered_document: None,
            },
        )
        .await
        .unwrap();
    let mounted = server.mount(target).await.unwrap();
    assert!(mounted.cache_hit);
    let (_, _, body) = call(&server, "resources/list", json!({}), Some(&mounted.token)).await;
    let resources = body["result"]["resources"].as_array().unwrap();
    assert_eq!(resources.len(), 2);
    assert_eq!(resources[0]["uri"], "reify://[::1]:8443/content");
    assert_eq!(resources[1]["uri"], "reify://[::1]:8443/links");
}

#[tokio::test]
async fn resource_upstream_failures_are_sanitized_protocol_errors() {
    let (base, _, task) = upstream().await;
    let server = server();
    let (token, _) = mount(
        &server,
        &format!("{base}/missing"),
        &[],
        AuthContext::default(),
    )
    .await;
    let (_, _, list) = call(&server, "resources/list", json!({}), Some(&token)).await;
    let uri = &list["result"]["resources"][0]["uri"];
    let (status, _, body) = call(&server, "resources/read", json!({"uri":uri}), Some(&token)).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(body["error"]["code"], -32603);
    assert_eq!(
        body["error"]["message"],
        "Upstream HTTP error response: endpoint removed or not found; reify the target again."
    );
    assert!(body.get("result").is_none());
    task.abort();
}
