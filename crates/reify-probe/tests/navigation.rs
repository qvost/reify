#[path = "../../../test-support/environment.rs"]
mod environment;

use reify_core::domain::Target;
use reify_probe::{ProbeEngine, process};
use std::time::Duration;

#[tokio::test]
async fn slow_document_commit_keeps_the_navigation_budget_and_discovers_search() {
    let Ok(binary) = process::discover() else {
        eprintln!("skipping navigation integration test: Chromium is unavailable");
        return;
    };
    let Some(listener) = environment::loopback_listener().await else {
        return;
    };
    let base = format!("http://{}", listener.local_addr().unwrap());
    let router = axum::Router::new()
        .route(
            "/",
            axum::routing::get(|| async {
                tokio::time::sleep(Duration::from_millis(5500)).await;
                axum::response::Html(
                    r#"<!doctype html><title>Book search</title>
                    <button type="button" aria-label="Search" onclick="document.querySelector('dialog').showModal()">Search</button>
                    <dialog><form action="/search" method="get"><input type="search" name="q"></form></dialog>
                    <script>void fetch;</script>"#,
                )
            }),
        )
        .route(
            "/search",
            axum::routing::get(|| async {
                axum::response::Html("<!doctype html><title>Books</title><main>Book results</main>")
            }),
        );
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let target = Target::new(&base, Some("search books".into())).unwrap();
    let result = ProbeEngine::with_chromium(binary)
        .probe(&target, Duration::from_secs(15))
        .await;
    server.abort();
    let output =
        result.expect("a slow document commit must retain its ten-second navigation budget");
    assert!(
        output.frames.iter().any(|frame| {
            frame.url.path() == "/search"
                && frame
                    .url
                    .query_pairs()
                    .any(|(name, value)| name == "q" && value == "books")
                && frame.response_headers.contains_key("x-reify-form-controls")
        }),
        "the revealed safe GET search form must still be observed"
    );
}

#[tokio::test]
async fn dynamic_modules_attach_the_search_reveal_before_discovery_clicks() {
    let Ok(binary) = process::discover() else {
        eprintln!("skipping navigation integration test: Chromium is unavailable");
        return;
    };
    let Some(listener) = environment::loopback_listener().await else {
        return;
    };
    let base = format!("http://{}", listener.local_addr().unwrap());
    let router = axum::Router::new()
        .route(
            "/",
            axum::routing::get(|| async {
                axum::response::Html(
                    r#"<!doctype html><title>Book search</title>
                    <button type="button" aria-label="Search">Search</button>
                    <script type="module">import('/main.js');import('/components.js');</script>"#,
                )
            }),
        )
        .route(
            "/main.js",
            axum::routing::get(|| async {
                tokio::time::sleep(Duration::from_millis(800)).await;
                (
                    [(axum::http::header::CONTENT_TYPE, "text/javascript")],
                    r#"const modal=document.createElement('search-dialog');modal.hidden=true;
                    customElements.whenDefined('search-dialog').then(()=>{
                        document.body.append(modal);
                        document.querySelector('button').addEventListener('click',()=>modal.hidden=false);
                    });"#,
                )
            }),
        )
        .route(
            "/components.js",
            axum::routing::get(|| async {
                tokio::time::sleep(Duration::from_millis(1000)).await;
                (
                    [(axum::http::header::CONTENT_TYPE, "text/javascript")],
                    r#"setTimeout(()=>customElements.define('search-dialog',class extends HTMLElement{
                        connectedCallback(){this.attachShadow({mode:'open'}).innerHTML=
                            '<form action="/search" method="get"><input type="search" name="q"></form>';}
                    }),100);"#,
                )
            }),
        )
        .route(
            "/search",
            axum::routing::get(|| async {
                axum::response::Html("<!doctype html><title>Books</title><main>Book results</main>")
            }),
        );
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let target = Target::new(&base, Some("search books".into())).unwrap();
    let result = ProbeEngine::with_chromium(binary)
        .probe(&target, Duration::from_secs(8))
        .await;
    server.abort();
    let output = result.expect("dynamic module initialization must retain its navigation budget");
    assert!(
        output.frames.iter().any(|frame| {
            frame.url.path() == "/search"
                && frame
                    .url
                    .query_pairs()
                    .any(|(name, value)| name == "q" && value == "books")
        }),
        "a dynamic module must attach the reveal listener before the one discovery click"
    );
    assert!(
        output.duration_ms < 4000,
        "initialization must settle promptly"
    );
}

#[tokio::test]
async fn slow_dynamic_initialization_gets_one_bounded_grace_after_usable_html() {
    let Ok(binary) = process::discover() else {
        eprintln!("skipping navigation integration test: Chromium is unavailable");
        return;
    };
    let Some(listener) = environment::loopback_listener().await else {
        return;
    };
    let base = format!("http://{}", listener.local_addr().unwrap());
    let router = axum::Router::new()
        .route(
            "/",
            axum::routing::get(|| async {
                axum::response::Html(
                    r#"<!doctype html><title>Book search</title>
                    <button type="button" aria-label="Search">Search</button>
                    <script type="module">import('/search-module.js');void fetch;</script>"#,
                )
            }),
        )
        .route(
            "/search-module.js",
            axum::routing::get(|| async {
                tokio::time::sleep(Duration::from_secs(11)).await;
                (
                    [(axum::http::header::CONTENT_TYPE, "text/javascript")],
                    r#"customElements.define('search-dialog',class extends HTMLElement{
                        connectedCallback(){this.attachShadow({mode:'open'}).innerHTML=
                            '<form action="/search" method="get"><input type="search" name="q"></form>';}
                    });
                    const modal=document.createElement('search-dialog');modal.hidden=true;
                    document.body.append(modal);
                    document.querySelector('button').addEventListener('click',()=>modal.hidden=false);"#,
                )
            }),
        )
        .route(
            "/search",
            axum::routing::get(|| async {
                axum::response::Html("<!doctype html><title>Books</title><main>Book results</main>")
            }),
        );
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let target = Target::new(&base, Some("search books".into())).unwrap();
    let result = ProbeEngine::with_chromium(binary)
        .probe(&target, Duration::from_secs(18))
        .await;
    server.abort();
    let output =
        result.expect("usable HTML must permit bounded completion of pending initialization");
    assert!(
        output.frames.iter().any(|frame| {
            frame.url.path() == "/search"
                && frame
                    .url
                    .query_pairs()
                    .any(|(name, value)| name == "q" && value == "books")
        }),
        "pending initialization was cancelled before discovery after {}ms",
        output.duration_ms
    );
    assert!(
        output.duration_ms < 15_000,
        "initialization must settle promptly"
    );
}

#[tokio::test]
async fn native_search_form_does_not_wait_for_unrelated_dynamic_modules() {
    let Ok(binary) = process::discover() else {
        eprintln!("skipping navigation integration test: Chromium is unavailable");
        return;
    };
    let Some(listener) = environment::loopback_listener().await else {
        return;
    };
    let base = format!("http://{}", listener.local_addr().unwrap());
    let requested = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let observed = requested.clone();
    let router = axum::Router::new()
        .route(
            "/",
            axum::routing::get(|| async {
                axum::response::Html(
                    r#"<!doctype html><title>Book search</title>
                    <form action="/search" method="get"><input type="search" name="q"></form>
                    <script type="module">import('/slow.js');void fetch;</script>"#,
                )
            }),
        )
        .route(
            "/slow.js",
            axum::routing::get(move || {
                let observed = observed.clone();
                async move {
                    observed.store(true, std::sync::atomic::Ordering::Relaxed);
                    tokio::time::sleep(Duration::from_secs(6)).await;
                    ([(axum::http::header::CONTENT_TYPE, "text/javascript")], "")
                }
            }),
        )
        .route(
            "/search",
            axum::routing::get(|| async {
                axum::response::Html("<!doctype html><title>Books</title><main>Book results</main>")
            }),
        );
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let target = Target::new(&base, Some("search books".into())).unwrap();
    let result = ProbeEngine::with_chromium(binary)
        .probe(&target, Duration::from_secs(8))
        .await;
    server.abort();
    let output = result.expect("a native form must remain independent of dynamic initialization");
    assert!(requested.load(std::sync::atomic::Ordering::Relaxed));
    assert!(
        output
            .frames
            .iter()
            .any(|frame| frame.url.path() == "/search")
    );
    assert!(
        output.duration_ms < 4500,
        "a native form must not wait for the six-second dynamic module: {}ms",
        output.duration_ms
    );
}
