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
<h2 id="study-methods">Methods</h2>
<p>Inline <code>sample()</code> and <a href="paper.html">the paper</a>.</p>
<ul><li>One</li><li>Two</li></ul>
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
