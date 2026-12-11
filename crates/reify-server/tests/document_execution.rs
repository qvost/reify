#[path = "../../../test-support/environment.rs"]
mod environment;

use axum::{
    Router,
    body::{Body, to_bytes},
    response::{Html, Redirect},
    routing::get,
};
use http::{Request, StatusCode};
use reify_core::{
    domain::Target,
    mcp::{ContentBlock, PROTOCOL_VERSION},
};
use reify_server::{ReifyServer, proxy::UpstreamProxy};
use serde_json::json;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tower::ServiceExt;

const BLOG: &str = r#"<!doctype html>
<html><head><title>Field Notes &amp; Research</title>
<style>should-not-appear</style></head><body>
<nav><a href="/archive">Archive</a> navigation noise</nav>
<div class="cookie-consent">Accept cookies</div>
<div role="dialog">Modal noise</div>
<main><article>
<h1>Field Notes &amp; Research</h1>
<p>Observations from our <em>mock</em> blog.</p>
<p style="display: none">Hidden inline display text</p>
<section style="color: red; visibility: hidden !important"><p>Hidden ancestor text</p></section>
<span class="visually-hidden">Hidden accessibility utility text</span>
<h2 id="study-methods">Methods</h2>
<p>Inline <code>sample()</code> and <a href="paper.html">the paper</a>.</p>
<ul><li>One</li><li><svg aria-hidden="true"><path d="M0 0"></path></svg></li><li>Two</li></ul>
<table><tr><th>Field</th><th>Result</th></tr><tr><td>Capture</td><td>Ready</td></tr></table>
<ol start="3"><li>Three</li><li>Four</li></ol>
<blockquote>We <em>measure</em> first.</blockquote>
<pre><code>let x = 1;
  let y = 2;</code></pre>
<h3>Details</h3><p>Nested material.</p>
<h2>Results</h2><p>The last section.</p>
<aside>Related noise</aside>
<script>console.log('script noise');</script><script src="/presentation.js"></script>
</article></main>
<footer>Footer noise
<a href="mailto:research%40example.org?subject=Hello">Email</a>
<a href="tel:+1-415-555-0110">Call</a>
<a href="https://github.com/example">GitHub</a>
<a href="https://www.linkedin.com/company/example?trk=footer">LinkedIn</a>
<a href="https://x.com/example">X</a>
<a href="https://github.com/example/project">Code</a>
<a href="https://x.com.evil.example/example">Impostor</a>
<a href="javascript:alert(1)">Unusable link</a>
<a href="/cdn-cgi/l/email-protection#a0d2c5d3c5c1d2c3c8e0cdc1cec1d3ccd5ccc1c2d38ed8d9da">Protected email</a>
</footer></body></html>"#;

#[tokio::test]
async fn document_tools_fetch_and_extract_the_canonical_page() {
    let Some(listener) = environment::loopback_listener().await else {
        return;
    };
    let base = format!("http://{}", listener.local_addr().unwrap());
    let upstream = tokio::spawn(async move {
        axum::serve(
            listener,
            Router::new()
                .route("/blog", get(|| async { Redirect::permanent("/blog/") }))
                .route("/blog/", get(|| async { Html(BLOG) }))
                .route(
                    "/presentation.js",
                    get(|| async { "document.body.classList.add('ready');" }),
                )
                .route(
                    "/other",
                    get(|| async { Html("<h1>Another document</h1>") }),
                ),
        )
        .await
        .unwrap();
    });

    let target = Target::new(&format!("{base}/blog"), None).unwrap();
    let server = ReifyServer::new(
        reify_probe::ProbeEngine::with_chromium("/missing/reify-test-chromium").into(),
        reify_synth::SynthEngine::new().into(),
    );
    let mount = server.mount(target.clone()).await.unwrap();
    assert_eq!(mount.app.tools.len(), 4);
    assert!(
        mount
            .app
            .tools
            .iter()
            .all(|tool| tool.execution.upstream_url_template == format!("{base}/blog/"))
    );

    let proxy = UpstreamProxy::new().unwrap();
    let invoke = |index, args| {
        let (proxy, app) = (&proxy, &mount.app);
        async move {
            let response = proxy
                .execute(&app.tools[index], &args, &app.auth)
                .await
                .unwrap();
            assert_eq!(response.status, 200);
            assert!(!response.result.is_error);
            response.result.content.into_iter().next().unwrap()
        }
    };

    let ContentBlock::Text { text } = invoke(0, json!({})).await else {
        panic!("expected Markdown")
    };
    for expected in [
        "# Field Notes & Research",
        "Observations from our *mock* blog.",
        "- One\n- Two",
        "| Field | Result |\n| --- | --- |\n| Capture | Ready |",
        "3. Three\n4. Four",
        "> We *measure* first.",
        "Related noise",
        "```\nlet x = 1;\n  let y = 2;\n```",
    ] {
        assert!(text.contains(expected), "missing {expected:?} in {text}");
    }
    assert!(text.contains(&format!(
        "Inline `sample()` and [the paper]({base}/blog/paper.html)."
    )));
    for unwanted in [
        "<script",
        "<nav",
        "script noise",
        "should-not-appear",
        "navigation noise",
        "Accept cookies",
        "Modal noise",
        "Footer noise",
        "Hidden inline display text",
        "Hidden ancestor text",
        "Hidden accessibility utility text",
    ] {
        assert!(!text.contains(unwanted), "{unwanted:?} in {text}");
    }

    for section in [" METHODS ", "study-methods"] {
        let ContentBlock::Text { text } = invoke(0, json!({"section": section})).await else {
            panic!("expected Markdown");
        };
        assert!(text.contains("<untrusted-upstream-content>\n## Methods\n"));
        assert!(text.contains("### Details\n"));
        assert!(!text.contains("## Results"));
        assert!(!text.contains("Field Notes"));
    }
    assert_eq!(
        invoke(0, json!({"section": "Missing"})).await,
        ContentBlock::Text {
            text: String::new()
        }
    );

    let ContentBlock::Json { json: links } = invoke(1, json!({})).await else {
        panic!("expected links")
    };
    assert_eq!(
        links["links"][0],
        json!({"title":"Archive","href":format!("{base}/archive")})
    );
    assert_eq!(
        links["links"][1],
        json!({"title":"the paper","href":format!("{base}/blog/paper.html")})
    );
    assert!(!links.to_string().contains("javascript:"));
    assert!(links.to_string().contains("research@manaslulabs.xyz"));

    let ContentBlock::Json { json: contacts } = invoke(2, json!({})).await else {
        panic!("expected contacts")
    };
    assert_eq!(
        contacts,
        json!({
            "emails": ["research@example.org", "research@manaslulabs.xyz"],
            "phones": ["+1-415-555-0110"],
            "social_profiles": ["https://github.com/example", "https://www.linkedin.com/company/example", "https://x.com/example"]
        })
    );

    let result = server
        .router()
        .oneshot(mcp_read(&mount.token))
        .await
        .unwrap();
    assert_eq!(result.status(), StatusCode::OK);
    assert!(
        result.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/event-stream")
    );
    let body = to_bytes(result.into_body(), 64 * 1024).await.unwrap();
    let body = std::str::from_utf8(&body).unwrap();
    assert_eq!(
        body.lines()
            .filter(|line| line.starts_with("data:"))
            .count(),
        1
    );
    assert!(body.contains("## Methods"));
    assert!(!body.contains("notifications/message"));
    assert!(!body.contains("navigation noise"));

    let other = server
        .mount(Target::new(&format!("{base}/other"), None).unwrap())
        .await
        .unwrap();
    assert_ne!(mount.token, other.token);
    assert_eq!(
        other.app.tools[0].execution.upstream_url_template,
        format!("{base}/other")
    );
    let again = server.mount(target).await.unwrap();
    assert!(again.cache_hit);
    assert_eq!(again.token, mount.token);

    upstream.abort();
}

#[tokio::test]
async fn inspect_page_returns_all_views_from_one_mcp_call_and_one_fetch() {
    let Some(listener) = environment::loopback_listener().await else {
        return;
    };
    async fn page(
        axum::extract::State(calls): axum::extract::State<Arc<AtomicUsize>>,
    ) -> Html<&'static str> {
        calls.fetch_add(1, Ordering::SeqCst);
        Html(
            "<main><h1>Research</h1><p>Useful evidence.</p><a href='/methods'>Methods</a><a href='mailto:team@example.org'>Email</a></main>",
        )
    }
    let address = listener.local_addr().unwrap();
    let base = format!("http://{address}");
    let calls = Arc::new(AtomicUsize::new(0));
    let upstream_calls = Arc::clone(&calls);
    let upstream = tokio::spawn(async move {
        axum::serve(
            listener,
            Router::new()
                .route("/", get(page))
                .with_state(upstream_calls),
        )
        .await
        .unwrap();
    });
    let server = ReifyServer::new(
        reify_probe::ProbeEngine::with_chromium("/missing/reify-test-chromium").into(),
        reify_synth::SynthEngine::new().into(),
    );
    let mount = server
        .mount(Target::new(&base, None).unwrap())
        .await
        .unwrap();
    let before = calls.load(Ordering::SeqCst);
    let response = server
        .router()
        .oneshot(
            Request::post("/mcp")
                .header("content-type", "application/json")
                .header("accept", "application/json")
                .header("mcp-protocol-version", PROTOCOL_VERSION)
                .header("mcp-method", "tools/call")
                .header("mcp-name", "inspect_page")
                .body(Body::from(
                    json!({
                        "jsonrpc":"2.0",
                        "id":2,
                        "method":"tools/call",
                        "params":{
                            "name":"inspect_page",
                            "arguments":{},
                            "_meta":{
                                "io.modelcontextprotocol/protocolVersion":PROTOCOL_VERSION,
                                "io.modelcontextprotocol/clientCapabilities":{},
                                "reify/mount":mount.token
                            }
                        }
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    let result: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(result["result"]["isError"], false);
    let inspected: serde_json::Value =
        serde_json::from_str(result["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert!(
        inspected["document"]
            .as_str()
            .unwrap()
            .contains("# Research")
    );
    assert_eq!(inspected["links"][0]["href"], format!("{base}/methods"));
    assert_eq!(inspected["contacts"]["emails"], json!(["team@example.org"]));
    assert_eq!(calls.load(Ordering::SeqCst) - before, 1);
    upstream.abort();
}

fn mcp_read(mount: &str) -> Request<Body> {
    Request::post("/mcp")
        .header("Content-Type", "application/json")
        .header("Accept", "text/event-stream")
        .header("MCP-Protocol-Version", PROTOCOL_VERSION)
        .header("Mcp-Method", "tools/call")
        .header("Mcp-Name", "read_document")
        .body(Body::from(
            serde_json::to_string(&json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {
                    "name": "read_document",
                    "arguments": {"section":"Methods"},
                    "_meta": {
                        "io.modelcontextprotocol/protocolVersion": PROTOCOL_VERSION,
                        "io.modelcontextprotocol/clientCapabilities": {},
                        "reify/mount": mount
                    }
                }
            }))
            .unwrap(),
        ))
        .unwrap()
}

#[tokio::test]
async fn csr_empty_shell_uses_rendered_fallback_while_ssr_and_subpaths_do_not() {
    let Some(listener) = environment::loopback_listener().await else {
        return;
    };
    let base = format!("http://{}", listener.local_addr().unwrap());
    let upstream = tokio::spawn(async move {
        axum::serve(
            listener,
            Router::new()
                .route(
                    "/",
                    get(|| async {
                        Html(
                            "<!doctype html><body><noscript>Enable JavaScript</noscript><div id=\"root\"></div></body>",
                        )
                    }),
                )
                .route(
                    "/ssr",
                    get(|| async {
                        Html(format!(
                            "<!doctype html><body><main><h1>Live SSR Content</h1><p>{}</p><a href=\"/next\">Next</a></main></body>",
                            "Substantive live prose returned directly by upstream HTTP. ".repeat(3)
                        ))
                    }),
                )
                .route(
                    "/empty-subpage",
                    get(|| async { Html("<!doctype html><body><div id=\"root\"></div></body>") }),
                ),
        )
        .await
        .unwrap();
    });

    let server = ReifyServer::new(
        reify_probe::ProbeEngine::with_chromium("/missing/reify-test-chromium").into(),
        reify_synth::SynthEngine::new().into(),
    );
    let root_url = url::Url::parse(&format!("{base}/")).unwrap();
    let ssr_url = url::Url::parse(&format!("{base}/ssr")).unwrap();
    let empty_sub_url = url::Url::parse(&format!("{base}/empty-subpage")).unwrap();
    let target = Target::new(root_url.as_str(), None).unwrap();
    let tools = reify_synth::SynthEngine::new()
        .synthesize_with_documents(
            &target,
            &[],
            &Default::default(),
            &root_url,
            &[ssr_url.clone(), empty_sub_url.clone()],
        )
        .unwrap()
        .tools;
    let rendered_root = reify_probe::RenderedDocument {
        url: root_url.clone(),
        html: Arc::from(
            "<main><h1>CSR Rendered App</h1><p>Hydrated story headline</p><a href=\"/story/1\">Story 1</a><article><h2>Open shadow content</h2><p>Rendered component text <a href=\"/shadow-story\">Shadow story</a></p><p style=\"display:none\">Hidden fallback text</p><ul><li><svg aria-hidden=\"true\"></svg></li><li>Visible item</li></ul><table><tr><th>State</th><th>Value</th></tr><tr><td>Page</td><td>Ready</td></tr></table></article><a href=\"mailto:ops@example.org\">Email</a></main>",
        ),
    };
    let app = reify_server::store::CachedApp {
        target: target.clone(),
        tools: tools.clone(),
        auth: Default::default(),
        created_at: std::time::Instant::now(),
        ttl: std::time::Duration::from_secs(60),
        rendered_document: Some(rendered_root),
    };
    let key = reify_core::cache::CacheKey::from_document(&target);
    server.store().insert(key, app).await.unwrap();
    let mount = server.mount(target).await.unwrap();
    assert!(mount.cache_hit);

    let call_mcp = |name: &str| {
        let server = &server;
        let token = mount.token.clone();
        let name = name.to_owned();
        async move {
            let response = server
                .router()
                .oneshot(
                    Request::post("/mcp")
                        .header("Content-Type", "application/json")
                        .header("Accept", "application/json")
                        .header("MCP-Protocol-Version", PROTOCOL_VERSION)
                        .header("Mcp-Method", "tools/call")
                        .header("Mcp-Name", &name)
                        .body(Body::from(
                            serde_json::to_string(&json!({
                                "jsonrpc": "2.0",
                                "id": 1,
                                "method": "tools/call",
                                "params": {
                                    "name": name,
                                    "arguments": {},
                                    "_meta": {
                                        "io.modelcontextprotocol/protocolVersion": PROTOCOL_VERSION,
                                        "io.modelcontextprotocol/clientCapabilities": {},
                                        "reify/mount": token
                                    }
                                }
                            }))
                            .unwrap(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let bytes = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
            let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            body["result"].clone()
        }
    };

    // 1. Empty CSR root uses rendered fallback for read_document / list_links.
    let read_root = call_mcp("read_document").await;
    assert_eq!(read_root["isError"], false);
    let read_text = read_root["content"][0]["text"].as_str().unwrap();
    assert!(read_text.contains("CSR Rendered App"));
    assert!(read_text.contains("Hydrated story headline"));
    assert!(read_text.contains("Open shadow content"));
    assert!(read_text.contains("| State | Value |\n| --- | --- |\n| Page | Ready |"));
    assert!(!read_text.contains("Hidden fallback text"));
    assert!(!read_text.contains("- \n"));

    let links_root = call_mcp("list_links").await;
    let links_json: serde_json::Value =
        serde_json::from_str(links_root["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(links_json["links"][0]["href"], format!("{base}/story/1"));
    assert!(
        links_json["links"]
            .as_array()
            .unwrap()
            .iter()
            .any(|link| link["href"] == format!("{base}/shadow-story"))
    );

    let inspect_root = call_mcp("inspect_page").await;
    let inspected: serde_json::Value =
        serde_json::from_str(inspect_root["content"][0]["text"].as_str().unwrap()).unwrap();
    assert!(
        inspected["document"]
            .as_str()
            .unwrap()
            .contains("Open shadow content")
    );
    assert!(
        !inspected["document"]
            .as_str()
            .unwrap()
            .contains("Hidden fallback text")
    );
    assert!(
        inspected["links"]
            .as_array()
            .unwrap()
            .iter()
            .any(|link| link["href"] == format!("{base}/shadow-story"))
    );

    // 2. Discovered /ssr subpage serves live HTTP prose instead of landing fallback.
    let ssr_tool_name = tools
        .iter()
        .find(|t| t.execution.upstream_url_template == ssr_url.as_str())
        .unwrap()
        .definition
        .name
        .clone();
    let ssr_res = call_mcp(&ssr_tool_name).await;
    let ssr_text = ssr_res["content"][0]["text"].as_str().unwrap();
    assert!(ssr_text.contains("Live SSR Content"));
    assert!(!ssr_text.contains("CSR Rendered App"));

    // 3. Empty /empty-subpage MUST NOT inherit landing page's rendered_document.
    let sub_tool_name = tools
        .iter()
        .find(|t| t.execution.upstream_url_template == empty_sub_url.as_str())
        .unwrap()
        .definition
        .name
        .clone();
    let sub_res = call_mcp(&sub_tool_name).await;
    let sub_text = sub_res["content"][0]["text"].as_str().unwrap();
    assert!(!sub_text.contains("CSR Rendered App"));

    upstream.abort();
}

const SEARCH_SHELL: &str = "<main><h1>Search</h1><div id='search-results'></div></main><script src='/searchtools.js'></script>";

#[derive(Clone, Copy, Debug)]
enum RenderOutcome {
    Success,
    Delayed,
    Chromium,
    CrossOrigin,
    CrossQuery,
    Challenge,
    Timeout,
    Unavailable,
    Failure,
    Shell,
    Oversized,
    ShortResults,
    NoResults,
    PendingResults,
    PendingSummary,
    CompletedSummary,
}
struct SearchRenderer {
    calls: AtomicUsize,
    outcome: RenderOutcome,
}
impl reify_server::AppBuilder for SearchRenderer {
    fn build(
        &self,
        _target: Target,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<
                    Output = Result<reify_server::store::CachedApp, reify_core::ReifyError>,
                > + Send
                + '_,
        >,
    > {
        Box::pin(async {
            Err(reify_core::ReifyError::ExecutionError(
                "fixture uses preloaded tools".into(),
            ))
        })
    }
    fn render_document(
        &self,
        _tenant: reify_core::tenant::TenantContext,
        mut url: url::Url,
        html: Arc<str>,
        budget: std::time::Duration,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<
                    Output = Result<Option<reify_probe::RenderedDocument>, reify_core::ReifyError>,
                > + Send
                + '_,
        >,
    > {
        self.calls.fetch_add(1, Ordering::SeqCst);
        assert!(budget <= std::time::Duration::from_secs(12));
        assert!(html.contains("search-results"));
        Box::pin(async move {
            match self.outcome {
                RenderOutcome::Chromium => {
                    return reify_server::server::render_search_document(url, html, budget).await;
                }
                RenderOutcome::Delayed => {
                    tokio::time::sleep(std::time::Duration::from_millis(8500)).await;
                }
                RenderOutcome::CrossOrigin => {
                    url.set_host(Some("different.invalid")).unwrap();
                }
                RenderOutcome::CrossQuery => url.set_query(Some("q=different")),
                RenderOutcome::Timeout => return std::future::pending().await,
                RenderOutcome::Unavailable => return Ok(None),
                RenderOutcome::Failure => {
                    return Err(reify_core::ReifyError::ExecutionError(
                        "fixture renderer failed at https://private.invalid/?token=private".into(),
                    ));
                }
                _ => {}
            }
            let html = match self.outcome {
                RenderOutcome::Challenge => {
                    "<title>Just a moment</title><script>window._cf_chl_opt={}</script>".into()
                }
                RenderOutcome::Shell => SEARCH_SHELL.into(),
                RenderOutcome::Oversized => "x".repeat(512 * 1024 + 1),
                RenderOutcome::ShortResults => {
                    "<main><h2>Search results</h2><a href='/rust'>Rust reference</a></main>".into()
                }
                RenderOutcome::NoResults => "<main><p>No results.</p></main>".into(),
                RenderOutcome::PendingResults => "<main><h2>Search results</h2><div id='search-results' aria-busy='true'><a href='/rust'>Rust reference</a></div></main>".into(),
                RenderOutcome::PendingSummary => "<main><h2>Search results</h2><div id='search-results'><p class='search-summary'></p><a href='/rust'>Rust reference</a></div></main>".into(),
                RenderOutcome::CompletedSummary => "<main><h2>Search results</h2><p>Search finished, found 1 page.</p><a href='/ownership'>Ownership</a><p>Rust makes memory safety guarantees.</p></main>".into(),
                _ => format!(
                    "<main><h1>Search</h1><article><h2>Rust results</h2><p>{}</p><a href='/rust'>Rust reference</a></article></main>",
                    "Rendered documentation results. ".repeat(10)
                ),
            };
            Ok(Some(reify_probe::RenderedDocument {
                url,
                html: Arc::from(html),
            }))
        })
    }
}
async fn search_call(server: &ReifyServer, token: &str, accept: &str) -> serde_json::Value {
    search_call_with_query(server, token, accept, "rust").await
}
async fn search_call_with_query(
    server: &ReifyServer,
    token: &str,
    accept: &str,
    query: &str,
) -> serde_json::Value {
    let response = server.router().oneshot(Request::post("/mcp")
        .header("content-type","application/json").header("accept",accept)
        .header("mcp-protocol-version",PROTOCOL_VERSION).header("mcp-method","tools/call").header("mcp-name","search_docs")
        .body(Body::from(json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"search_docs","arguments":{"query":query},"_meta":{"reify/mount":token,"io.modelcontextprotocol/protocolVersion":PROTOCOL_VERSION,"io.modelcontextprotocol/clientCapabilities":{}}}}).to_string())).unwrap()).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    let text = std::str::from_utf8(&bytes).unwrap();
    if accept == "text/event-stream" {
        let result = text
            .lines()
            .filter_map(|line| line.strip_prefix("data:"))
            .next_back()
            .unwrap();
        serde_json::from_str::<serde_json::Value>(result).unwrap()["result"].clone()
    } else {
        serde_json::from_str::<serde_json::Value>(text).unwrap()["result"].clone()
    }
}
async fn search_mount(
    base: &str,
    builder: Arc<dyn reify_server::AppBuilder>,
    kind: reify_core::domain::ToolKind,
    observed: bool,
    auth: reify_core::domain::AuthContext,
) -> (ReifyServer, String) {
    let server = ReifyServer::with_builder(builder);
    let target = Target::new(base, None).unwrap();
    let mut tool: reify_core::domain::CompiledTool=serde_json::from_value(json!({
        "definition":{"name":"search_docs","description":"Search docs.","inputSchema":{"type":"object","properties":{"query":{"type":"string"}},"required":["query"]},"metadata":{"tags":if observed {vec!["observed","get"]} else {vec!["catalog"]},"sourceEndpoint":format!("{base}/search.html")}},
        "execution":{"upstream_url_template":format!("{base}/search.html"),"http_method":"GET","query_param_mappings":{"query":"q"},"body_template":null,"required_auth_keys":[]}
    })).unwrap();
    tool.execution_mode = kind;
    let key = if kind.is_document() {
        reify_core::cache::CacheKey::from_document(&target)
    } else {
        reify_core::cache::CacheKey::from_target(&target)
    };
    server
        .store()
        .insert(
            key,
            reify_server::store::CachedApp {
                target: target.clone(),
                tools: vec![tool],
                auth,
                created_at: std::time::Instant::now(),
                ttl: std::time::Duration::from_secs(60),
                rendered_document: None,
            },
        )
        .await
        .unwrap();
    let mount = server.mount(target).await.unwrap();
    (server, mount.token)
}
#[tokio::test]
async fn observed_search_renders_thin_html_and_rejects_unsafe_or_unrelated_fallbacks() {
    use reify_core::domain::{AuthContext, ToolKind};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let upstream = tokio::spawn(async move {
        axum::serve(
            listener,
            Router::new().route("/search.html", get(|| async { Html(SEARCH_SHELL) })),
        )
        .await
        .unwrap()
    });
    for (kind, observed, auth, outcome, rendered, expected_calls) in [
        (
            ToolKind::DocumentReader,
            true,
            AuthContext::default(),
            RenderOutcome::Success,
            true,
            1,
        ),
        (
            ToolKind::DocumentReader,
            true,
            AuthContext::default(),
            RenderOutcome::CrossOrigin,
            false,
            1,
        ),
        (
            ToolKind::DocumentReader,
            true,
            AuthContext::default(),
            RenderOutcome::CrossQuery,
            false,
            1,
        ),
        (
            ToolKind::DocumentReader,
            true,
            AuthContext::default(),
            RenderOutcome::Challenge,
            false,
            1,
        ),
        (
            ToolKind::DocumentReader,
            true,
            AuthContext::default(),
            RenderOutcome::Unavailable,
            false,
            1,
        ),
        (
            ToolKind::DocumentReader,
            true,
            AuthContext::default(),
            RenderOutcome::Failure,
            false,
            1,
        ),
        (
            ToolKind::DocumentReader,
            true,
            AuthContext::default(),
            RenderOutcome::Shell,
            false,
            1,
        ),
        (
            ToolKind::DocumentReader,
            true,
            AuthContext::default(),
            RenderOutcome::Oversized,
            false,
            1,
        ),
        (
            ToolKind::DocumentReader,
            true,
            AuthContext::default(),
            RenderOutcome::PendingResults,
            false,
            1,
        ),
        (
            ToolKind::DocumentReader,
            true,
            AuthContext::default(),
            RenderOutcome::PendingSummary,
            false,
            1,
        ),
        (
            ToolKind::DocumentReader,
            false,
            AuthContext::default(),
            RenderOutcome::Success,
            false,
            0,
        ),
        (
            ToolKind::LinkExtractor,
            true,
            AuthContext::default(),
            RenderOutcome::Success,
            false,
            0,
        ),
        (
            ToolKind::WireRpc,
            true,
            AuthContext::default(),
            RenderOutcome::Success,
            false,
            0,
        ),
        (
            ToolKind::DocumentReader,
            true,
            AuthContext {
                authorization_header: Some("Bearer private".into()),
                ..Default::default()
            },
            RenderOutcome::Success,
            false,
            0,
        ),
    ] {
        for accept in ["application/json", "text/event-stream"] {
            let builder = Arc::new(SearchRenderer {
                calls: AtomicUsize::new(0),
                outcome,
            });
            let (server, token) =
                search_mount(&base, builder.clone(), kind, observed, auth.clone()).await;
            let result = search_call(&server, &token, accept).await;
            let incomplete = expected_calls > 0 && !rendered;
            assert_eq!(result["isError"], incomplete, "{outcome:?}: {result}");
            if incomplete {
                assert!(
                    result["content"][0]["text"]
                        .as_str()
                        .unwrap()
                        .contains("Search results are incomplete"),
                    "{result}"
                );
                assert!(
                    result["content"][0]["text"]
                        .as_str()
                        .unwrap()
                        .contains("--render-search"),
                    "{result}"
                );
                assert!(
                    result["content"][1]["text"]
                        .as_str()
                        .unwrap()
                        .starts_with("<untrusted-upstream-content>"),
                    "{result}"
                );
                assert!(!result.to_string().contains("private"), "{result}");
            }
            assert_eq!(
                result
                    .to_string()
                    .contains("Rendered documentation results"),
                rendered,
                "{result}"
            );
            assert_eq!(builder.calls.load(Ordering::SeqCst), expected_calls);
        }
    }
    upstream.abort();
}

#[tokio::test]
async fn observed_search_accepts_completed_short_and_zero_match_rendered_results() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let upstream = tokio::spawn(async move {
        axum::serve(listener, Router::new().route("/search.html", get(|| async {
            Html("<main><h1>Search</h1><div id='search-results'></div><p>Enable JavaScript to search the documentation index for matching pages.</p></main><script src='/searchtools.js'></script>")
        }))).await.unwrap()
    });
    for (outcome, expected) in [
        (RenderOutcome::ShortResults, "Rust reference"),
        (RenderOutcome::NoResults, "No results."),
    ] {
        for accept in ["application/json", "text/event-stream"] {
            let builder = Arc::new(SearchRenderer {
                calls: AtomicUsize::new(0),
                outcome,
            });
            let (server, token) = search_mount(
                &base,
                builder.clone(),
                reify_core::domain::ToolKind::DocumentReader,
                true,
                Default::default(),
            )
            .await;
            let result = search_call(&server, &token, accept).await;
            assert_eq!(result["isError"], false, "{outcome:?}: {result}");
            assert!(result.to_string().contains(expected), "{result}");
            assert!(
                !result.to_string().contains("Enable JavaScript"),
                "{result}"
            );
            assert_eq!(builder.calls.load(Ordering::SeqCst), 1);
        }
    }
    upstream.abort();
}

#[tokio::test]
async fn observed_search_shell_links_and_zero_match_mentions_are_not_results() {
    for body in [
        "<main><h1>Search</h1><a href='/'>Home</a><a href='/help'>Rust help</a><a href='/privacy'>Privacy</a><div id='search-results'></div></main><script src='/searchtools.js'></script>",
        "<main><h1>Search results</h1><a href='/help'>Help</a><div id='search-results'></div></main><script src='/searchtools.js'></script>",
        "<main><h1>Search</h1><p>If no results appear, enable JavaScript.</p><div id='search-results'></div></main><script>const message='No results.';</script>",
        "<main><h1>Search</h1><p>No results? Read the search help.</p><div id='search-results'></div></main>",
        "<main><h1>Search results</h1><nav><a href='/rust'>Rust guide</a></nav><div id='search-results'></div></main>",
        "<main><h2>Search results</h2><div id='search-results' aria-busy='true'><a href='/rust'>Rust reference</a></div></main><script src='/searchtools.js'></script>",
        "<main><h2>Search results</h2><div id='search-results'><p class='search-summary'></p><a href='/rust'>Rust reference</a></div></main><script src='/searchtools.js'></script>",
        "<main><h2>Search results</h2><div id='search-results' aria-busy='true'><p>Search finished, found 1 page.</p><a href='/rust'>Rust reference</a></div></main><script src='/searchtools.js'></script>",
        "<main><h2>Search results</h2><div id='search-results' aria-busy='true'><p>No results.</p></div></main><script src='/searchtools.js'></script>",
        "<main><h2>Search results</h2><div id='search-results' aria-busy='true'><p>Incremental documentation results. Incremental documentation results. Incremental documentation results. Incremental documentation results. Incremental documentation results. Incremental documentation results. Incremental documentation results.</p></div></main><script src='/searchtools.js'></script>",
    ] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let upstream = tokio::spawn(async move {
            axum::serve(
                listener,
                Router::new().route("/search.html", get(move || async move { Html(body) })),
            )
            .await
            .unwrap()
        });
        let builder = Arc::new(SearchRenderer {
            calls: AtomicUsize::new(0),
            outcome: RenderOutcome::Unavailable,
        });
        let (server, token) = search_mount(
            &base,
            builder.clone(),
            reify_core::domain::ToolKind::DocumentReader,
            true,
            Default::default(),
        )
        .await;
        for accept in ["application/json", "text/event-stream"] {
            let result = search_call(&server, &token, accept).await;
            assert_eq!(result["isError"], true, "{result}");
            assert!(
                result["content"][0]["text"]
                    .as_str()
                    .unwrap()
                    .starts_with("Search results are incomplete."),
                "{result}"
            );
        }
        assert_eq!(builder.calls.load(Ordering::SeqCst), 2);
        upstream.abort();
    }
}

#[tokio::test]
async fn observed_search_explicit_completion_does_not_require_query_in_result_title() {
    for rendered in [false, true] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let upstream = tokio::spawn(async move {
            axum::serve(listener, Router::new().route("/search.html", get(move || async move {
                Html(if rendered { SEARCH_SHELL } else {
                    "<main><h2>Search results</h2><p>Search finished, found 1 page.</p><a href='/ownership'>Ownership</a><p>Rust makes memory safety guarantees.</p></main><script src='/searchtools.js'></script>"
                })
            }))).await.unwrap()
        });
        let builder = Arc::new(SearchRenderer {
            calls: AtomicUsize::new(0),
            outcome: RenderOutcome::CompletedSummary,
        });
        let (server, token) = search_mount(
            &base,
            builder.clone(),
            reify_core::domain::ToolKind::DocumentReader,
            true,
            Default::default(),
        )
        .await;
        for accept in ["application/json", "text/event-stream"] {
            let result = search_call_with_query(&server, &token, accept, "memory safety").await;
            assert_eq!(result["isError"], false, "{result}");
            assert!(result.to_string().contains("Ownership"), "{result}");
            assert!(
                result.to_string().contains("memory safety guarantees"),
                "{result}"
            );
        }
        assert_eq!(
            builder.calls.load(Ordering::SeqCst),
            if rendered { 2 } else { 0 }
        );
        upstream.abort();
    }
}

#[tokio::test]
async fn observed_search_render_hook_is_canceled_after_twelve_seconds() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let upstream = tokio::spawn(async move {
        axum::serve(
            listener,
            Router::new().route("/search.html", get(|| async { Html(SEARCH_SHELL) })),
        )
        .await
        .unwrap()
    });
    let builder = Arc::new(SearchRenderer {
        calls: AtomicUsize::new(0),
        outcome: RenderOutcome::Timeout,
    });
    let (server, token) = search_mount(
        &base,
        builder.clone(),
        reify_core::domain::ToolKind::DocumentReader,
        true,
        Default::default(),
    )
    .await;
    let start = std::time::Instant::now();
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(13),
        search_call(&server, &token, "application/json"),
    )
    .await
    .unwrap();
    assert!(start.elapsed() >= std::time::Duration::from_secs(12));
    assert_eq!(result["isError"], true, "{result}");
    assert!(result.to_string().contains("Search results are incomplete"));
    assert_eq!(builder.calls.load(Ordering::SeqCst), 1);
    upstream.abort();
}
#[tokio::test]
async fn search_does_not_render_non_html_or_substantive_http_content_and_preserves_bridge_guidance()
{
    for (status, mime, body, expected_error) in [
        (200, "application/json", SEARCH_SHELL, false),
        (
            200,
            "text/html",
            "<main><h1>Search results</h1><div id='search-results'><a href='/rust'>Rust reference</a></div></main><script src='/searchtools.js'></script>",
            false,
        ),
        (
            200,
            "text/html",
            "<main><h1>Search</h1><div id='search-results'>No matching documents.</div></main><script src='/searchtools.js'></script>",
            false,
        ),
        (
            200,
            "text/html",
            "<main><p>Substantive HTTP search results. Substantive HTTP search results. Substantive HTTP search results. Substantive HTTP search results. Substantive HTTP search results. Substantive HTTP search results. Substantive HTTP search results. Substantive HTTP search results.</p></main>",
            false,
        ),
        (
            403,
            "text/html",
            "<title>Just a moment</title><script>window._cf_chl_opt={private:true}</script>",
            true,
        ),
        (302, "text/html", "private redirect body", true),
    ] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let upstream = tokio::spawn(async move {
            axum::serve(
                listener,
                Router::new().route(
                    "/search.html",
                    get(move || async move {
                        (
                            StatusCode::from_u16(status).unwrap(),
                            [
                                ("content-type", mime),
                                ("location", "https://sso.invalid/login?secret=private"),
                            ],
                            body,
                        )
                    }),
                ),
            )
            .await
            .unwrap()
        });
        let builder = Arc::new(SearchRenderer {
            calls: AtomicUsize::new(0),
            outcome: RenderOutcome::Success,
        });
        let (server, token) = search_mount(
            &base,
            builder.clone(),
            reify_core::domain::ToolKind::DocumentReader,
            true,
            Default::default(),
        )
        .await;
        for accept in ["application/json", "text/event-stream"] {
            let result = search_call(&server, &token, accept).await;
            assert_eq!(result["isError"], expected_error, "{result}");
            if expected_error {
                assert!(result.to_string().contains("reify bridge"), "{result}");
                assert!(!result.to_string().contains("private"));
            }
        }
        assert_eq!(builder.calls.load(Ordering::SeqCst), 0);
        upstream.abort();
    }
}
#[tokio::test]
#[ignore = "opt-in Chromium execution; set REIFY_RENDER_SEARCH=1"]
async fn chromium_search_renderer_hydrates_and_blocks_cross_origin_credentials_and_mutations() {
    use axum::routing::any;
    let external = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let external_url = format!("http://{}", external.local_addr().unwrap());
    let leaks = Arc::new(AtomicUsize::new(0));
    let seen = leaks.clone();
    let other = tokio::spawn(async move {
        axum::serve(
            external,
            Router::new().fallback(any(move || {
                let seen = seen.clone();
                async move {
                    seen.fetch_add(1, Ordering::SeqCst);
                    "external"
                }
            })),
        )
        .await
        .unwrap()
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let mutations = Arc::new(AtomicUsize::new(0));
    let writes = mutations.clone();
    let script = format!(
        "fetch('{external_url}/leak');fetch('/mutate',{{method:'POST',body:'private'}});document.cookie='session=private; path=/';document.querySelector('main').innerHTML='<h1>Loading results...</h1>';setTimeout(()=>fetch('/data').then(r=>r.text()).then(t=>document.querySelector('main').innerHTML='<h1>Hydrated results</h1><p>'+t+'</p>'),500);"
    );
    let gets = Arc::new(AtomicUsize::new(0));
    let reads = gets.clone();
    let upstream = tokio::spawn(async move {
        axum::serve(
            listener,
            Router::new()
                .route(
                    "/searchtools.js",
                    get(move || {
                        let script = script.clone();
                        async move { ([("content-type", "application/javascript")], script) }
                    }),
                )
                .route(
                    "/data",
                    get(move |headers: http::HeaderMap| {
                        let reads = reads.clone();
                        async move {
                            assert!(!headers.contains_key("cookie"));
                            assert!(!headers.contains_key("authorization"));
                            reads.fetch_add(1, Ordering::SeqCst);
                            "Public hydrated result. ".repeat(12)
                        }
                    }),
                )
                .route(
                    "/mutate",
                    any(move || {
                        let writes = writes.clone();
                        async move {
                            writes.fetch_add(1, Ordering::SeqCst);
                            "mutated"
                        }
                    }),
                ),
        )
        .await
        .unwrap()
    });
    let start = std::time::Instant::now();
    let rendered = reify_server::server::render_search_document(
        format!("{base}/search.html?q=rust").parse().unwrap(),
        Arc::from(SEARCH_SHELL),
        std::time::Duration::from_secs(4),
    )
    .await
    .unwrap()
    .expect("rendered search results");
    assert!(
        rendered.html.contains("Hydrated results"),
        "{}",
        rendered.html
    );
    assert!(start.elapsed() >= std::time::Duration::from_millis(500));
    assert!(!rendered.html.contains("Loading results"));
    assert_eq!(gets.load(Ordering::SeqCst), 1);
    assert_eq!(leaks.load(Ordering::SeqCst), 0);
    assert_eq!(mutations.load(Ordering::SeqCst), 0);
    upstream.abort();
    other.abort();
}

#[tokio::test]
async fn observed_search_render_hook_allows_results_after_eight_seconds() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let upstream = tokio::spawn(async move {
        axum::serve(
            listener,
            Router::new().route("/search.html", get(|| async { Html(SEARCH_SHELL) })),
        )
        .await
        .unwrap();
    });
    let builder = Arc::new(SearchRenderer {
        calls: AtomicUsize::new(0),
        outcome: RenderOutcome::Delayed,
    });
    let (server, token) = search_mount(
        &base,
        builder,
        reify_core::domain::ToolKind::DocumentReader,
        true,
        Default::default(),
    )
    .await;
    let result = search_call(&server, &token, "application/json").await;
    assert_eq!(result["isError"], false, "{result}");
    assert!(
        result
            .to_string()
            .contains("Rendered documentation results"),
        "{result}"
    );
    upstream.abort();
}

#[tokio::test]
#[ignore = "opt-in Chromium execution; set REIFY_RENDER_SEARCH=1"]
async fn chromium_search_renderer_waits_for_delayed_index_and_sphinx_completion() {
    for delayed_fetch in [false, true] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let reads = Arc::new(AtomicUsize::new(0));
        let observed = reads.clone();
        let script = format!(
            r#"window.addEventListener('load',()=>{{
          const out=document.querySelector('#search-results');
          out.innerHTML='<h2>Searching</h2><p class="search-summary"></p><ul class="search"></ul><p>'+('Preparing the search index. '.repeat(15))+'</p>';
          setTimeout(()=>fetch('/searchindex.js').then(r=>r.text()).then(t=>{{
            out.querySelector('ul').innerHTML=t;
            setTimeout(()=>{{out.querySelector('h2').textContent='Search Results';out.querySelector('.search-summary').textContent='Search finished, found one page.';}},400);
          }}),{});
        }});"#,
            if delayed_fetch { 350 } else { 0 }
        );
        let upstream = tokio::spawn(async move {
            axum::serve(listener, Router::new()
                .route("/search.html",get(||async {Html(SEARCH_SHELL)}))
                .route("/searchtools.js",get(move || {let script=script.clone();async move {([("content-type","application/javascript")],script)}}))
                .route("/searchindex.js",get(move |headers:http::HeaderMap| {
                    let observed=observed.clone();
                    async move {
                        assert!(!headers.contains_key("cookie"));
                        assert!(!headers.contains_key("authorization"));
                        observed.fetch_add(1,Ordering::SeqCst);
                        tokio::time::sleep(std::time::Duration::from_millis(4200)).await;
                        Html(format!("<li><a href='/library/asyncio.html'>asyncio reference</a><p>{}</p></li>","Actual indexed search result. ".repeat(12)))
                    }
                }))).await.unwrap();
        });
        let builder = Arc::new(SearchRenderer {
            calls: AtomicUsize::new(0),
            outcome: RenderOutcome::Chromium,
        });
        let (server, token) = search_mount(
            &base,
            builder,
            reify_core::domain::ToolKind::DocumentReader,
            true,
            Default::default(),
        )
        .await;
        let result = search_call(&server, &token, "application/json").await;
        assert_eq!(result["isError"], false, "{result}");
        let text = result.to_string();
        assert!(text.contains("asyncio reference"), "{result}");
        assert!(text.contains("Search finished"), "{result}");
        assert_eq!(reads.load(Ordering::SeqCst), 1);
        upstream.abort();
    }
}

#[tokio::test]
#[ignore = "opt-in Chromium execution; set REIFY_RENDER_SEARCH=1"]
async fn chromium_search_renderer_accepts_completed_compact_results_and_zero_matches() {
    for (content, expected) in [
        (
            "<h2>Search results</h2><a href='/rust'>Rust reference</a>",
            "Rust reference",
        ),
        ("<p>No results.</p>", "No results."),
    ] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let script = format!(
            "window.addEventListener('load',()=>{{document.querySelector('main').innerHTML={};}});",
            serde_json::to_string(content).unwrap()
        );
        let upstream = tokio::spawn(async move {
            axum::serve(listener, Router::new()
                .route("/search.html", get(|| async {
                    Html("<main><h1>Search</h1><div id='search-results'></div><p>Enable JavaScript to search the documentation index for matching pages.</p></main><script src='/searchtools.js'></script>")
                }))
                .route("/searchtools.js", get(move || {let script=script.clone();async move {([("content-type","application/javascript")],script)}}))
            ).await.unwrap()
        });
        let builder = Arc::new(SearchRenderer {
            calls: AtomicUsize::new(0),
            outcome: RenderOutcome::Chromium,
        });
        let (server, token) = search_mount(
            &base,
            builder.clone(),
            reify_core::domain::ToolKind::DocumentReader,
            true,
            Default::default(),
        )
        .await;
        let result = search_call(&server, &token, "application/json").await;
        assert_eq!(result["isError"], false, "{result}");
        assert!(result.to_string().contains(expected), "{result}");
        assert!(
            !result.to_string().contains("Enable JavaScript"),
            "{result}"
        );
        assert_eq!(builder.calls.load(Ordering::SeqCst), 1);
        upstream.abort();
    }
}

#[tokio::test]
#[ignore = "opt-in Chromium execution; set REIFY_RENDER_SEARCH=1"]
async fn chromium_search_renderer_waits_for_pending_incremental_results_to_finish() {
    for busy_attribute in [false, true] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let body = format!(
            "<main><h2>Search results</h2><div id='search-results' {}>{}<a href='/rust'>Rust early partial</a></div></main><script src='/searchtools.js'></script>",
            if busy_attribute {
                "aria-busy='true'"
            } else {
                ""
            },
            if busy_attribute {
                ""
            } else {
                "<p class='search-summary'></p>"
            }
        );
        let upstream = tokio::spawn(async move {
            axum::serve(listener, Router::new()
                .route("/search.html", get(move || {let body=body.clone();async move {Html(body)}}))
                .route("/searchtools.js", get(|| async {([("content-type","application/javascript")],
                    "window.addEventListener('load',()=>setTimeout(()=>{const out=document.querySelector('#search-results');out.setAttribute('aria-busy','false');out.innerHTML='<p class=\"search-summary\">Search finished, found 1 page.</p><a href=\"/rust\">Rust complete reference</a>';},700));") }))
            ).await.unwrap()
        });
        let builder = Arc::new(SearchRenderer {
            calls: AtomicUsize::new(0),
            outcome: RenderOutcome::Chromium,
        });
        let (server, token) = search_mount(
            &base,
            builder.clone(),
            reify_core::domain::ToolKind::DocumentReader,
            true,
            Default::default(),
        )
        .await;
        let result = search_call(&server, &token, "application/json").await;
        assert_eq!(result["isError"], false, "{result}");
        assert!(
            result.to_string().contains("Rust complete reference"),
            "{result}"
        );
        assert!(
            !result.to_string().contains("Rust early partial"),
            "{result}"
        );
        assert_eq!(builder.calls.load(Ordering::SeqCst), 1);
        upstream.abort();
    }
}

#[tokio::test]
#[ignore = "opt-in Chromium execution; set REIFY_RENDER_SEARCH=1"]
async fn chromium_search_resource_limit_returns_an_incomplete_tool_error() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let reads = Arc::new(AtomicUsize::new(0));
    let observed = reads.clone();
    let upstream = tokio::spawn(async move {
        axum::serve(
            listener,
            Router::new()
                .route("/search.html", get(|| async { Html(SEARCH_SHELL) }))
                .route(
                    "/searchtools.js",
                    get(move |headers: http::HeaderMap| {
                        let observed = observed.clone();
                        async move {
                            assert!(!headers.contains_key("cookie"));
                            assert!(!headers.contains_key("authorization"));
                            observed.fetch_add(1, Ordering::SeqCst);
                            (
                                [("content-type", "application/javascript")],
                                " ".repeat(4 * 1024 * 1024 + 1),
                            )
                        }
                    }),
                ),
        )
        .await
        .unwrap()
    });
    let builder = Arc::new(SearchRenderer {
        calls: AtomicUsize::new(0),
        outcome: RenderOutcome::Chromium,
    });
    let (server, token) = search_mount(
        &base,
        builder.clone(),
        reify_core::domain::ToolKind::DocumentReader,
        true,
        Default::default(),
    )
    .await;
    let start = std::time::Instant::now();
    let result = search_call(&server, &token, "application/json").await;
    assert_eq!(result["isError"], true, "{result}");
    assert!(
        result.to_string().contains("Search results are incomplete"),
        "{result}"
    );
    assert!(start.elapsed() < std::time::Duration::from_secs(8));
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    assert_eq!(builder.calls.load(Ordering::SeqCst), 1);
    upstream.abort();
}

mod renderer_configuration {
    use super::*;
    use reify_server::{AppBuilder, BrowserAppBuilder};
    use std::{path::PathBuf, time::Duration};

    struct PrivateEnvironment(PathBuf);
    impl Drop for PrivateEnvironment {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[tokio::test]
    #[ignore = "opt-in Chromium execution; set REIFY_CHROMIUM_PATH"]
    async fn browser_builder_preserves_explicit_renderer_configuration() {
        let chromium = std::env::var_os("REIFY_CHROMIUM_PATH").unwrap();
        for case in ["explicit", "invalid", "disabled"] {
            let private = PrivateEnvironment(
                std::env::temp_dir().join(format!("r009-builder-{}", uuid::Uuid::new_v4())),
            );
            for name in ["home", "path", "tmp"] {
                std::fs::create_dir_all(private.0.join(name)).unwrap();
            }
            let output = tokio::time::timeout(
                Duration::from_secs(35),
                tokio::process::Command::new(std::env::current_exe().unwrap())
                    .kill_on_drop(true)
                    .args([
                        "--ignored",
                        "--exact",
                        "renderer_configuration::browser_builder_configuration_child",
                        "--nocapture",
                    ])
                    .env_clear()
                    .env("HOME", private.0.join("home"))
                    .env("PATH", private.0.join("path"))
                    .env("TMPDIR", private.0.join("tmp"))
                    .env("REIFY_TEST_RENDERER_CASE", case)
                    .env("REIFY_TEST_CHROMIUM", &chromium)
                    .env("REIFY_RENDER_SEARCH", "1")
                    .env(
                        "REIFY_CHROMIUM_PATH",
                        if case == "explicit" {
                            std::ffi::OsStr::new("/missing/environment-chromium")
                        } else {
                            &chromium
                        },
                    )
                    .output(),
            )
            .await
            .expect("bounded builder configuration check")
            .unwrap();
            eprintln!("case={case}: {}", String::from_utf8_lossy(&output.stdout));
            eprintln!("{}", String::from_utf8_lossy(&output.stderr));
            assert!(
                output.status.success(),
                "case={case}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            let profiles: Vec<_> = std::fs::read_dir(private.0.join("tmp"))
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .filter(|name| name.to_string_lossy().starts_with("reify-chromium-"))
                .collect();
            assert!(profiles.is_empty(), "browser profiles remain: {profiles:?}");
            let directory = private.0.clone();
            drop(private);
            assert!(!directory.exists());
        }
    }

    #[tokio::test]
    #[ignore = "isolated child of browser_builder_preserves_explicit_renderer_configuration"]
    async fn browser_builder_configuration_child() {
        let case = std::env::var("REIFY_TEST_RENDERER_CASE").unwrap();
        let chromium = PathBuf::from(std::env::var_os("REIFY_TEST_CHROMIUM").unwrap());
        if case == "explicit" {
            assert!(reify_probe::process::discover().is_err());
        } else {
            assert_eq!(reify_probe::process::discover().unwrap(), chromium);
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let base = format!("http://{address}");
        let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorded = requests.clone();
        let mut upstream = tokio::spawn(async move {
            axum::serve(
                listener,
                Router::new().fallback(axum::routing::any(move |request: Request<Body>| {
                    let recorded = recorded.clone();
                    async move {
                        assert_eq!(request.method(), "GET");
                        assert!(!request.headers().contains_key("cookie"));
                        assert!(!request.headers().contains_key("authorization"));
                        let path = request.uri().path();
                        recorded.lock().unwrap().push(path.to_owned());
                        let (mime, body) = match path {
                            "/search.html" => ("text/html", SEARCH_SHELL),
                            "/searchtools.js" => (
                                "application/javascript",
                                "window.addEventListener('load',()=>fetch('/data').then(r=>r.text()).then(t=>document.querySelector('main').innerHTML=t));",
                            ),
                            "/data" => (
                                "text/html",
                                "<h2>Search results</h2><p>Search finished, found 1 page.</p><a href='/rust'>Configured Rust reference</a>",
                            ),
                            _ => ("text/plain", ""),
                        };
                        ([("content-type", mime)], body)
                    }
                })),
            )
            .await
            .unwrap();
        });
        let probe = reify_probe::ProbeEngine::with_chromium(if case == "explicit" {
            chromium
        } else {
            PathBuf::from("/missing/instance-chromium")
        });
        let builder = Arc::new(
            BrowserAppBuilder::new(probe.into(), reify_synth::SynthEngine::new().into())
                .with_local_profile_cache(None)
                .with_render_search(case != "disabled"),
        );
        let direct = builder
            .render_document(
                Default::default(),
                format!("{base}/search.html?q=rust").parse().unwrap(),
                Arc::from(SEARCH_SHELL),
                Duration::from_secs(12),
            )
            .await;
        match case.as_str() {
            "explicit" => {
                let rendered = direct.unwrap().expect("configured browser renders");
                assert!(rendered.html.contains("Configured Rust reference"));
                assert!(rendered.html.contains("Search finished, found 1 page."));
            }
            "invalid" => assert!(direct.unwrap_err().to_string().contains("spawn Chromium")),
            "disabled" => assert_eq!(direct.unwrap(), None),
            _ => panic!("unexpected fixture case"),
        }
        let (server, token) = search_mount(
            &base,
            builder,
            reify_core::domain::ToolKind::DocumentReader,
            true,
            Default::default(),
        )
        .await;
        let result = search_call(&server, &token, "application/json").await;
        assert_eq!(result["isError"], case != "explicit", "{result}");
        assert_eq!(result["resultType"], "complete", "{result}");
        if case == "explicit" {
            assert!(result.to_string().contains("Configured Rust reference"));
            assert!(
                result
                    .to_string()
                    .contains("Search finished, found 1 page.")
            );
        } else {
            assert!(result.to_string().contains("Search results are incomplete"));
            assert!(!result.to_string().contains("Configured Rust reference"));
        }
        let requests = requests.lock().unwrap().clone();
        eprintln!("case={case}, requests={requests:?}, result={result}");
        assert_eq!(
            requests
                .iter()
                .filter(|path| *path == "/search.html")
                .count(),
            1
        );
        for path in ["/searchtools.js", "/data"] {
            assert_eq!(
                requests.iter().filter(|request| *request == path).count(),
                if case == "explicit" { 2 } else { 0 },
                "rejected rendering must not fetch resources: {requests:?}"
            );
        }
        // ReifyServer owns the builder and its retained browser pool. Drop it
        // before waiting for the process registry, as production shutdown does.
        drop(server);
        tokio::task::spawn_blocking(|| {
            reify_probe::process::wait_for_cleanup(Duration::from_secs(3))
        })
        .await
        .unwrap()
        .unwrap();
        upstream.abort();
        let _ = (&mut upstream).await;
        assert!(tokio::net::TcpStream::connect(address).await.is_err());
    }
}
