#[path = "../../../test-support/environment.rs"]
mod environment;

use reify_core::domain::{SiteType, Target};
use reify_probe::ProbeEngine;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[tokio::test]
async fn static_document_uses_ssr_without_launching_chromium() {
    let Some(listener) = environment::loopback_listener().await else {
        return;
    };
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            request.push(socket.read_u8().await.unwrap());
        }
        let body = "<!doctype html><title>Book catalog</title><h1>Book catalog</h1>";
        socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
    });
    let target = Target::new(&url, Some("search books".into())).unwrap();
    let output = ProbeEngine::with_chromium("/missing/reify-test-chromium")
        .probe(&target, Duration::from_secs(2))
        .await
        .unwrap();
    assert_eq!(output.site_type(), SiteType::StaticDocument);
    assert_eq!(output.page_title.as_deref(), Some("Book catalog"));
    assert_eq!(output.final_url, target.url);
    assert!(output.duration_ms < 500);
    server.await.unwrap();
}

#[tokio::test]
async fn native_search_form_falls_back_to_browser_and_compiles_an_executable_query() {
    use axum::{Router, extract::Query, response::Html, routing::get};
    use reify_synth::{SynthEngine, compiler::render};
    use serde_json::json;
    use std::collections::HashMap;

    let Some(listener) = environment::loopback_listener().await else {
        return;
    };
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, Router::new()
            .route("/", get(|| async { Html("<!doctype html><title>Book catalog</title><h1>Book catalog</h1><form action='/search'><input type='search' name='q'><button>Search</button></form>") }))
            .route("/search", get(|Query(query): Query<HashMap<String, String>>| async move {
                Html(format!("<h1>Book results</h1><p>Results for {}</p>", query.get("q").map(String::as_str).unwrap_or_default()))
            }))).await.unwrap();
    });
    let target = Target::new(&url, Some("search books".into())).unwrap();
    let missing = ProbeEngine::with_chromium("/missing/reify-test-chromium")
        .probe(&target, Duration::from_secs(2))
        .await;
    assert!(missing.is_err(), "native forms require browser observation");
    let Ok(binary) = reify_probe::process::discover() else {
        eprintln!("skipping native form browser execution: Chromium is not installed");
        server.abort();
        return;
    };
    let output = ProbeEngine::with_chromium(binary)
        .probe(&target, Duration::from_secs(15))
        .await
        .unwrap();
    let compiled = SynthEngine::new()
        .synthesize(&target, &output.frames, &output.auth)
        .unwrap();
    let tool = compiled
        .tools
        .iter()
        .find(|tool| tool.definition.input_schema["properties"]["q"]["type"] == "string")
        .expect("observed query parameter");
    let rendered = render(tool, &json!({"q":"rust"})).unwrap();
    assert_eq!(rendered.method, "GET");
    assert_eq!(rendered.url.path(), "/search");
    assert!(
        rendered
            .url
            .query_pairs()
            .any(|(key, value)| key == "q" && value == "rust")
    );
    let response = reqwest::get(rendered.url)
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(response.contains("Results for rust"));
    server.abort();
}
