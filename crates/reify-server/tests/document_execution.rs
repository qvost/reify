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
        "Observations from our mock blog.",
        "Inline `sample()` and the paper.",
        "- One\n- Two",
        "| Field | Result |\n| Capture | Ready |",
        "3. Three\n4. Four",
        "> We measure first.",
        "```\nlet x = 1;\n  let y = 2;\n```",
    ] {
        assert!(text.contains(expected), "missing {expected:?} in {text}");
    }
    for unwanted in [
        "<script",
        "<nav",
        "script noise",
        "should-not-appear",
        "navigation noise",
        "Accept cookies",
        "Modal noise",
        "Related noise",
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
    assert!(read_text.contains("| State | Value |\n| Page | Ready |"));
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
