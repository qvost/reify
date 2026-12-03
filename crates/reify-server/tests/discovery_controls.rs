use reify_core::tenant::TenantContext;
use reify_probe::ProbeEngine;
use reify_server::{AppBuilder, BrowserAppBuilder};
use reify_synth::SynthEngine;
use std::{sync::Arc, time::Duration};

fn builder() -> BrowserAppBuilder {
    BrowserAppBuilder::new(Arc::new(ProbeEngine::new()), Arc::new(SynthEngine::new()))
        .with_local_profile_cache(None)
}

#[tokio::test]
async fn mounts_preserve_and_partition_api_host_policy() {
    use reify_core::{
        ReifyError,
        domain::{AuthContext, Target},
    };
    use reify_server::{ReifyServer, store::CachedApp};
    use std::{future::Future, pin::Pin, time::Instant};
    struct Documents;
    impl AppBuilder for Documents {
        fn build(
            &self,
            target: Target,
        ) -> Pin<Box<dyn Future<Output = Result<CachedApp, ReifyError>> + Send + '_>> {
            Box::pin(async move {
                let auth = AuthContext::default();
                let tools = SynthEngine::new().synthesize(&target, &[], &auth)?.tools;
                Ok(CachedApp {
                    target,
                    tools,
                    auth,
                    created_at: Instant::now(),
                    ttl: Duration::from_secs(60),
                    rendered_document: None,
                })
            })
        }
    }
    let server = ReifyServer::with_builder(Arc::new(Documents));
    let plain = Target::new("https://example.com/docs", None).unwrap();
    let allowed = Target::new_with_allowed_api_hosts(
        plain.url.as_str(),
        None,
        vec!["api.example.net".into()],
    )
    .unwrap();
    let first = server.mount(plain.clone()).await.unwrap();
    let second = server.mount(allowed.clone()).await.unwrap();
    assert_eq!(second.app.target, allowed);
    assert!(!second.cache_hit);
    assert_ne!(first.key, second.key);
    assert_ne!(first.token, second.token);
    assert!(server.mount(plain).await.unwrap().cache_hit);
    assert!(server.mount(allowed).await.unwrap().cache_hit);
}

#[tokio::test]
async fn render_search_is_disabled_by_default_and_rejects_unsafe_inputs() {
    assert!(
        builder()
            .render_document(
                TenantContext::default(),
                "https://example.com/search?q=rust".parse().unwrap(),
                Arc::from("<h1>Search</h1>"),
                Duration::from_secs(1)
            )
            .await
            .unwrap()
            .is_none()
    );
    let enabled = builder().with_render_search(true);
    for url in ["file:///search", "https://user:secret@example.com/search"] {
        assert!(
            enabled
                .render_document(
                    TenantContext::default(),
                    url.parse().unwrap(),
                    Arc::from("<h1>Search</h1>"),
                    Duration::from_secs(1)
                )
                .await
                .unwrap()
                .is_none()
        );
    }
    assert!(
        enabled
            .render_document(
                TenantContext::default(),
                "https://example.com/search".parse().unwrap(),
                Arc::from("x".repeat(4 * 1024 * 1024 + 1)),
                Duration::from_secs(1)
            )
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
#[ignore = "requires local Chromium"]
async fn render_search_builder_policy_enables_real_hydration() {
    use axum::{Router, routing::get};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let upstream = tokio::spawn(async move {
        axum::serve(listener,Router::new().route("/searchtools.js",get(|| async {
            ([("content-type","application/javascript")],
                "setTimeout(()=>{document.querySelector('main').innerHTML='<h1>Policy enabled</h1><p>'+ 'Public search results. '.repeat(20)+'</p>'},100)")
        }))).await.unwrap();
    });
    let enabled = builder().with_render_search(true);
    let rendered = enabled.render_document(TenantContext::default(),
        format!("{base}/search.html?q=rust").parse().unwrap(),
        Arc::from("<html><body><main><h1>Loading results...</h1></main><script src='/searchtools.js'></script></body></html>"),
        Duration::from_secs(4)).await.unwrap().expect("rendered search results");
    upstream.abort();
    assert!(
        rendered.html.contains("Policy enabled"),
        "{}",
        rendered.html
    );
    assert!(!rendered.html.contains("Loading results"));
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "requires localhost.localdomain resolving to loopback"]
async fn mounted_api_tools_execute_without_page_credentials() {
    use axum::{
        Json, Router,
        body::{Body, to_bytes},
        routing::get,
    };
    use reify_core::{
        ReifyError,
        domain::{AuthContext, CapturedFrame, ResourceType, Target},
        mcp::PROTOCOL_VERSION,
    };
    use reify_server::{ReifyServer, store::CachedApp};
    use serde_json::{Value, json};
    use std::{collections::HashMap, future::Future, pin::Pin, sync::Mutex, time::Instant};
    use tower::ServiceExt;

    struct ApiBuilder(url::Url);
    impl AppBuilder for ApiBuilder {
        fn build(
            &self,
            target: Target,
        ) -> Pin<Box<dyn Future<Output = Result<CachedApp, ReifyError>> + Send + '_>> {
            Box::pin(async move {
                let auth = AuthContext {
                    cookies: HashMap::from([("session".into(), "cedar".into())]),
                    authorization_header: Some("Bearer amber".into()),
                    csrf_tokens: HashMap::from([("x-csrf-token".into(), "birch".into())]),
                    custom_headers: HashMap::from([("x-api-key".into(), "maple".into())]),
                    ..Default::default()
                };
                let frame = CapturedFrame {
                    id: uuid::Uuid::new_v4(),
                    url: self.0.clone(),
                    method: "GET".into(),
                    request_headers: HashMap::new(),
                    request_body: None,
                    status_code: 200,
                    response_headers: HashMap::from([(
                        "content-type".into(),
                        "application/json".into(),
                    )]),
                    response_body: Some(json!({"items":[{"title":"Public item"}]})),
                    timestamp: chrono::Utc::now(),
                    resource_type: ResourceType::Fetch,
                };
                let tools = SynthEngine::new()
                    .synthesize(&target, &[frame], &auth)?
                    .tools;
                Ok(CachedApp {
                    target,
                    tools,
                    auth,
                    created_at: Instant::now(),
                    ttl: Duration::from_secs(60),
                    rendered_document: None,
                })
            })
        }
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let headers = Arc::new(Mutex::new(Vec::new()));
    let seen = headers.clone();
    let upstream = tokio::spawn(async move {
        axum::serve(
            listener,
            Router::new().route(
                "/items",
                get(move |headers: http::HeaderMap| {
                    let seen = seen.clone();
                    async move {
                        seen.lock().unwrap().push(headers);
                        Json(json!({"items":[{"title":"Public item"}]}))
                    }
                }),
            ),
        )
        .await
        .unwrap();
    });
    let server = ReifyServer::with_builder(Arc::new(ApiBuilder(
        format!("http://localhost.localdomain:{}/items", address.port())
            .parse()
            .unwrap(),
    )));
    let target = Target::new_with_allowed_api_hosts(
        &format!("http://{address}"),
        None,
        vec!["localhost.localdomain".into()],
    )
    .unwrap();
    let mount = server.mount(target).await.unwrap();
    assert_eq!(mount.app.tools.len(), 1);
    assert_eq!(
        reify_synth::compiler::render(&mount.app.tools[0], &json!({}))
            .unwrap()
            .url
            .as_str(),
        format!("http://localhost.localdomain:{}/items", address.port())
    );
    let name = &mount.app.tools[0].definition.name;
    let request=http::Request::post("/mcp")
        .header("content-type","application/json").header("accept","application/json")
        .header("MCP-Protocol-Version",PROTOCOL_VERSION).header("Mcp-Method","tools/call").header("Mcp-Name",name)
        .body(Body::from(json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":{},"_meta":{"reify/mount":mount.token,"io.modelcontextprotocol/protocolVersion":PROTOCOL_VERSION,"io.modelcontextprotocol/clientCapabilities":{}}}}).to_string())).unwrap();
    let response = server.router().oneshot(request).await.unwrap();
    let result: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 65536).await.unwrap()).unwrap();
    upstream.abort();
    assert_eq!(result["result"]["isError"], false, "{result}");
    let headers = headers.lock().unwrap();
    assert_eq!(headers.len(), 1);
    for name in ["cookie", "authorization", "x-csrf-token", "x-api-key"] {
        assert!(!headers[0].contains_key(name));
    }
}
