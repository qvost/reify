use super::*;
use crate::{BrowserAppBuilder, ReifyServer, store::CachedApp};
use axum::{
    Router,
    body::{Body, to_bytes},
    response::Html,
    routing::get,
};
use http::Request;
use reify_core::{
    domain::{Target, ToolKind},
    mcp::PROTOCOL_VERSION,
};
use reify_probe::{ProbeEngine, cdp::CdpClient};
use serde_json::{Value, json};
use tower::ServiceExt;

#[cfg(unix)]
#[path = "disposal_tests.rs"]
mod disposal_tests;

const SHELL: &str = r#"<main><h2>Search results</h2><div id="search-results" aria-busy="true"></div></main><script>
const q=new URLSearchParams(location.search).get('q');
const clean=!document.cookie&&!localStorage.getItem('prior')&&!sessionStorage.getItem('prior');
document.cookie='prior='+q+'; path=/';localStorage.setItem('prior',q);sessionStorage.setItem('prior',q);
fetch('/data?q='+q).then(r=>r.text()).then(generation=>{
 const out=document.querySelector('#search-results');
 out.innerHTML='<p class="search-summary">Search finished, found 1 page.</p><a href="/answer">'+q+' '+generation+' storage-'+(clean?'clean':'dirty')+'</a>';
 out.setAttribute('aria-busy','false');
});</script>"#;

async fn call(server: &ReifyServer, token: &str, query: &str) -> Value {
    let response = server.router().oneshot(Request::post("/mcp")
        .header("content-type", "application/json").header("accept", "application/json")
        .header("mcp-protocol-version", PROTOCOL_VERSION).header("mcp-method", "tools/call").header("mcp-name", "search_docs")
        .body(Body::from(json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"search_docs","arguments":{"query":query},"_meta":{"reify/mount":token,"io.modelcontextprotocol/protocolVersion":PROTOCOL_VERSION,"io.modelcontextprotocol/clientCapabilities":{}}}}).to_string())).unwrap()).await.unwrap();
    assert_eq!(response.status(), http::StatusCode::OK);
    serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await.unwrap()).unwrap()
}

// Inspect the browser process endpoint and live contexts after acknowledged disposal.
async fn browser(renderer: &SearchRenderer) -> (String, Value) {
    let slot = renderer.slots[0].lock().await;
    let lease = slot.as_ref().unwrap().pool.acquire().await.unwrap();
    let endpoint = lease.endpoint().unwrap().to_string();
    let cdp = CdpClient::connect(&endpoint).await.unwrap();
    let version = cdp
        .command("Browser.getVersion", json!({}), None)
        .await
        .unwrap();
    let contexts = cdp
        .command("Target.getBrowserContexts", json!({}), None)
        .await
        .unwrap();
    assert_eq!(contexts["browserContextIds"], json!([]));
    (endpoint, version)
}

#[tokio::test]
#[ignore = "requires pinned Chromium and serialized diagnostic lane"]
async fn real_mcp_queries_reuse_process_isolate_storage_and_cancel_retires() {
    let _guard = super::super::SEARCH_RENDER_TEST_LOCK.lock().await;
    let executable =
        std::env::var_os("REIFY_CHROMIUM_PATH").expect("explicit pinned browser required");
    let probe = ProbeEngine::with_chromium(std::path::PathBuf::from(executable));
    let builder = Arc::new(
        BrowserAppBuilder::new(Arc::new(probe), Arc::new(reify_synth::SynthEngine::new()))
            .with_render_search(true),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let entered = Arc::new(tokio::sync::Notify::new());
    let notify = entered.clone();
    let generation = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let requests = generation.clone();
    let upstream = tokio::spawn(
        axum::serve(
            listener,
            Router::new()
                .route("/search.html", get(|| async { Html(SHELL) }))
                .route(
                    "/data",
                    get(
                        move |axum::extract::Query(query): axum::extract::Query<
                            std::collections::HashMap<String, String>,
                        >,
                              headers: http::HeaderMap| {
                            let notify = notify.clone();
                            let requests = requests.clone();
                            async move {
                                assert!(!headers.contains_key("cookie"));
                                assert!(!headers.contains_key("authorization"));
                                if query.get("q").map(String::as_str) == Some("cancel") {
                                    notify.notify_one();
                                    std::future::pending::<()>().await;
                                }
                                format!(
                                    "generation-{}",
                                    requests.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1
                                )
                            }
                        },
                    ),
                ),
        )
        .into_future(),
    );
    let server = ReifyServer::with_builder(builder.clone());
    let target = Target::new(&base, None).unwrap();
    let mut tool: reify_core::domain::CompiledTool=serde_json::from_value(json!({
        "definition":{"name":"search_docs","description":"Search docs.","inputSchema":{"type":"object","properties":{"query":{"type":"string"}},"required":["query"]},"metadata":{"tags":["observed","get"],"sourceEndpoint":format!("{base}/search.html")}},
        "execution":{"upstream_url_template":format!("{base}/search.html"),"http_method":"GET","query_param_mappings":{"query":"q"},"body_template":null,"required_auth_keys":[]}
    })).unwrap();
    tool.execution_mode = ToolKind::DocumentReader;
    let app = CachedApp {
        target: target.clone(),
        tools: vec![tool],
        auth: Default::default(),
        created_at: std::time::Instant::now(),
        ttl: Duration::from_secs(60),
        rendered_document: None,
    };
    server.store().insert(app.key(), app).await.unwrap();
    let mount = server.mount(target).await.unwrap();
    let first = call(&server, &mount.token, "alpha").await;
    assert_ne!(first["result"]["isError"], true, "{first}");
    assert!(
        first
            .to_string()
            .contains("alpha generation-1 storage-clean"),
        "{first}"
    );
    let (endpoint, version) = browser(&builder.renderer).await;
    let second = call(&server, &mount.token, "beta").await;
    assert_ne!(second["result"]["isError"], true, "{second}");
    assert!(
        second
            .to_string()
            .contains("beta generation-2 storage-clean"),
        "{second}"
    );
    assert!(!second.to_string().contains("alpha"));
    assert_eq!(endpoint, browser(&builder.renderer).await.0);
    let task_server = server.clone();
    let token = mount.token.clone();
    let cancelled = tokio::spawn(async move { call(&task_server, &token, "cancel").await });
    tokio::time::timeout(Duration::from_secs(10), entered.notified())
        .await
        .unwrap();
    cancelled.abort();
    assert!(cancelled.await.unwrap_err().is_cancelled());
    let third = call(&server, &mount.token, "gamma").await;
    assert!(
        third
            .to_string()
            .contains("gamma generation-3 storage-clean"),
        "{third}"
    );
    let replacement = browser(&builder.renderer).await.0;
    assert_ne!(endpoint, replacement);
    // A different tenant must retire the previous process, even with a fresh context.
    let tenant = TenantContext::new(TenantId::new("other").unwrap());
    let rendered = builder
        .renderer
        .render(
            tenant,
            url::Url::parse(&format!("{base}/search.html?q=delta")).unwrap(),
            SHELL.into(),
            Duration::from_secs(12),
            true,
        )
        .await
        .unwrap()
        .unwrap();
    assert!(rendered.html.contains("delta generation-4 storage-clean"));
    assert_ne!(replacement, browser(&builder.renderer).await.0);
    // Explicit pending state must continue to refuse output under the deadline.
    let pending = "<main><div id='search-results' aria-busy='true'><p>No results.</p></div></main>";
    let error = builder
        .renderer
        .render(
            Default::default(),
            url::Url::parse(&format!("{base}/search.html?q=pending")).unwrap(),
            pending.into(),
            Duration::from_millis(600),
            true,
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("deadline exceeded"));
    let empty = builder
        .renderer
        .render(
            Default::default(),
            url::Url::parse(&format!("{base}/search.html?q=empty")).unwrap(),
            "<main><p>No results.</p></main>".into(),
            Duration::from_secs(12),
            true,
        )
        .await
        .unwrap()
        .unwrap();
    assert!(empty.html.contains("No results."));
    assert_eq!(
        browser(&builder.renderer).await.1["product"],
        version["product"]
    );
    println!(
        "preview evidence: browser={} protocol={}, distinct queries and generations passed, storage clean, contexts disposed, cancellation retired endpoint",
        version["product"], version["protocolVersion"]
    );
    drop(mount);
    drop(server);
    drop(builder);
    upstream.abort();
    let _ = upstream.await;
    tokio::task::spawn_blocking(|| reify_probe::process::wait_for_cleanup(Duration::from_secs(10)))
        .await
        .unwrap()
        .unwrap();
    println!("preview evidence: all managed Chromium owners reaped and profiles removed");
}

#[tokio::test]
async fn global_admission_refuses_across_builders_without_launching() {
    let _guard = super::super::SEARCH_RENDER_TEST_LOCK.lock().await;
    let permits = super::super::SEARCH_RENDER_SLOTS
        .try_acquire_many(2)
        .unwrap();
    for _ in 0..3 {
        let renderer = SearchRenderer::new(ChromiumLaunchOptions {
            executable: Some("/missing/must-not-launch".into()),
            ..Default::default()
        });
        assert!(
            renderer
                .render(
                    Default::default(),
                    url::Url::parse("http://127.0.0.1:9/search?q=blocked").unwrap(),
                    SHELL.into(),
                    Duration::from_secs(12),
                    true
                )
                .await
                .unwrap()
                .is_none()
        );
    }
    drop(permits);
}
