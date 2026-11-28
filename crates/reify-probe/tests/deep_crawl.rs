use axum::{
    Router,
    extract::{Path, State},
    response::{Html, IntoResponse, Redirect},
    routing::get,
};
use reify_core::domain::Target;
use reify_probe::ProbeEngine;
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::Barrier;

#[derive(Clone)]
struct Concurrency {
    active: Arc<AtomicUsize>,
    peak: Arc<AtomicUsize>,
    barrier: Arc<Barrier>,
}
async fn section(State(state): State<Concurrency>, Path(name): Path<String>) -> Html<String> {
    let active = state.active.fetch_add(1, Ordering::SeqCst) + 1;
    state.peak.fetch_max(active, Ordering::SeqCst);
    state.barrier.wait().await;
    state.active.fetch_sub(1, Ordering::SeqCst);
    Html(format!("<h1>{name}</h1><a href='/blog/deep'>Deep</a>"))
}
#[tokio::test]
async fn crawls_four_sections_in_parallel_and_follows_one_more_level() {
    let state = Concurrency {
        active: Arc::new(AtomicUsize::new(0)),
        peak: Arc::new(AtomicUsize::new(0)),
        barrier: Arc::new(Barrier::new(4)),
    };
    let router = Router::new().route("/",get(||async {Html("<h1>Home</h1><a href='/research/'>Research</a><a href='/docs/'>Docs</a><a href='/blog/'>Blog</a><a href='/pricing/'>Pricing</a>")}))
        .route("/{name}/",get(section))
        .route("/blog/deep",get(||async {Html("<h1>Deep article</h1><a href='/blog/too-deep'>Stop at depth two</a>")})).with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let target = Target::new(&url, None).unwrap();
    let started = std::time::Instant::now();
    let output = ProbeEngine::with_chromium("/missing/browser")
        .probe(&target, Duration::from_secs(5))
        .await
        .unwrap();
    println!(
        "parallel_document_crawl elapsed_us={} pages=6 additional_pages={} peak_workers={} depth=2 errors=0 scope=loopback_http_discovery_html_parsing excludes=browser_startup",
        started.elapsed().as_micros(),
        output.documents.len(),
        state.peak.load(Ordering::SeqCst)
    );
    assert_eq!(state.peak.load(Ordering::SeqCst), 4);
    assert_eq!(
        output
            .documents
            .iter()
            .map(|u| u.path())
            .collect::<Vec<_>>(),
        vec!["/blog/", "/blog/deep", "/docs/", "/pricing/", "/research/"]
    );
    let compiled = reify_synth::SynthEngine::new()
        .synthesize_with_documents(
            &target,
            &output.frames,
            &output.auth,
            &output.final_url,
            &output.documents,
        )
        .unwrap();
    assert_eq!(compiled.tools.len(), 9);
    assert!(
        compiled
            .tools
            .iter()
            .any(|t| t.definition.name == "read_blog_deep_page")
    );
    task.abort();
}
#[tokio::test]
async fn failed_and_timed_out_children_preserve_the_landing_document() {
    let router = Router::new()
        .route(
            "/",
            get(|| async {
                Html(
                    "<h1>Home</h1><a href='/docs/hang'>Hang</a><a href='/blog/missing'>Missing</a>",
                )
            }),
        )
        .route(
            "/docs/hang",
            get(|| async { std::future::pending::<Html<&str>>().await }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let output = ProbeEngine::with_chromium("/missing/browser")
        .probe(&Target::new(&url, None).unwrap(), Duration::from_secs(2))
        .await
        .unwrap();
    assert!(output.documents.is_empty());
    assert_eq!(output.final_url.as_str(), url);
    task.abort();
}
#[tokio::test]
async fn child_redirects_cannot_escape_the_origin() {
    let external_hits = Arc::new(AtomicUsize::new(0));
    let hits = Arc::clone(&external_hits);
    let external = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let destination = format!("http://{}/docs/secret", external.local_addr().unwrap());
    let external_task = tokio::spawn(async move {
        axum::serve(
            external,
            Router::new().fallback(move || {
                let hits = Arc::clone(&hits);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    Html("<h1>External</h1>")
                }
            }),
        )
        .await
        .unwrap()
    });
    let router = Router::new()
        .route(
            "/",
            get(|| async { Html("<h1>Home</h1><a href='/docs/escape'>Escape</a>") }),
        )
        .route(
            "/docs/escape",
            get(move || {
                let destination = destination.clone();
                async move { Redirect::temporary(&destination).into_response() }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let output = ProbeEngine::with_chromium("/missing/browser")
        .probe(&Target::new(&url, None).unwrap(), Duration::from_secs(2))
        .await
        .unwrap();
    assert!(output.documents.is_empty());
    assert_eq!(external_hits.load(Ordering::SeqCst), 0);
    task.abort();
    external_task.abort();
}
