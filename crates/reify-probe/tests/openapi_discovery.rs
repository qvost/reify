use axum::{Router, http::Uri, response::Html, routing::get};
use reify_core::domain::{Target, ToolKind};
use reify_probe::{ProbeDiagnostics, ProbeEngine, ProbeOutput};
use reify_synth::{SynthEngine, compiler::render};
use serde_json::json;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::task::JoinHandle;
use url::Url;

const SPEC: &str = r#"{
    "openapi":"3.0.3", "info":{"title":"Catalog","version":"1.0"},
    "paths":{"/items":{"get":{
        "parameters":[{"name":"q","in":"query","required":true,"schema":{"type":"string"}}],
        "responses":{"200":{"description":"Matching items"}}
    }}}
}"#;

async fn serve(app: Router) -> (Url, JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url.parse().unwrap(), task)
}

async fn probe(target: &Target, deep: bool) -> ProbeOutput {
    let (output, diagnostics) = ProbeEngine::with_chromium("/missing/browser")
        .with_deep(deep)
        .probe_with_diagnostics(target, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(diagnostics, ProbeDiagnostics::default());
    output
}

fn assert_catalog(target: &Target, output: &ProbeOutput) {
    let catalog = SynthEngine::new()
        .synthesize_with_documents(
            target,
            &output.frames,
            &output.auth,
            &output.final_url,
            &output.documents,
        )
        .unwrap();
    let tool = catalog
        .tools
        .iter()
        .find(|tool| tool.execution_mode == ToolKind::WireRpc)
        .expect("expected a catalog API tool");
    assert!(render(tool, &json!({})).is_err());
    let request = render(tool, &json!({"q":"paper books"})).unwrap();
    assert_eq!(request.method, "GET");
    assert_eq!(
        request.url,
        target.url.join("/items?q=paper+books").unwrap()
    );
}

#[tokio::test]
async fn direct_openapi_response_compiles_without_chromium() {
    let (url, task) = serve(Router::new().route(
        "/openapi.json",
        get(|| async {
            (
                [
                    (
                        "content-type",
                        "application/vnd.oai.openapi+json; charset=utf-8",
                    ),
                    ("x-reify-ssr-state", "from-server"),
                ],
                SPEC,
            )
        }),
    ))
    .await;
    let target =
        Target::from_url(url.join("openapi.json").unwrap(), Some("list items".into())).unwrap();
    let output = probe(&target, false).await;
    task.abort();
    assert_eq!(output.final_url, target.url);
    assert!(output.documents.is_empty());
    assert_eq!(output.frames.len(), 1);
    let frame = &output.frames[0];
    assert_eq!(frame.url, target.url);
    assert_eq!(frame.status_code, 200);
    assert!(!frame.is_ssr_projection());
    assert!(frame.is_json_response());
    assert_catalog(&target, &output);
}

#[tokio::test]
async fn only_deep_api_discovery_visits_linked_specs_and_preserves_documents() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let recorded = requests.clone();
    let (url, task) = serve(
        Router::new()
            .route(
                "/",
                get(|| async {
                    Html(
                        r#"<h1>Catalog</h1>
            <a href="/docs/guide">Guide</a><a href="/api/openapi.json">OpenAPI</a>
            <a href="/api/openapi.json#items">Items</a><a href="/docs/users.json">Data</a>
            <a href="/admin/openapi.json">Admin</a><a href="/swagger.json?v=2">Version</a>"#,
                    )
                }),
            )
            .fallback(get(move |uri: Uri| {
                let recorded = recorded.clone();
                async move {
                    recorded.lock().unwrap().push(uri.to_string());
                    match uri.path() {
                        "/docs/guide" => ([("content-type", "text/html")], "<h1>Guide</h1>"),
                        _ => ([("content-type", "application/json")], SPEC),
                    }
                }
            })),
    )
    .await;
    let target = Target::from_url(url.clone(), Some("list items".into())).unwrap();
    let page = Target::from_url(url.clone(), Some("read page".into())).unwrap();
    for (target, deep) in [(&target, false), (&page, true)] {
        let output = probe(target, deep).await;
        assert!(output.frames.is_empty());
        let visited = std::mem::take(&mut *requests.lock().unwrap());
        assert_eq!(visited, ["/docs/guide"]);
    }
    let output = probe(&target, true).await;
    task.abort();
    let mut visited = requests.lock().unwrap().clone();
    visited.sort();
    assert_eq!(visited, ["/api/openapi.json", "/docs/guide"]);
    assert_eq!(output.final_url, url);
    assert_eq!(output.documents, [url.join("docs/guide").unwrap()]);
    assert_eq!(output.frames.len(), 1);
    assert_eq!(output.frames[0].url, url.join("api/openapi.json").unwrap());
    assert_catalog(&target, &output);
}
