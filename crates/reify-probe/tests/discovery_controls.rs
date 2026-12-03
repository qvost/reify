use axum::{Router, response::Html, routing::get};
use reify_core::domain::Target;
use reify_probe::ProbeEngine;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

#[tokio::test]
async fn deep_probes_only_three_high_signal_pages_at_depth_one() {
    let requested = Arc::new(Mutex::new(Vec::new()));
    let recorded = requested.clone();
    let ordinary = (0..40)
        .map(|index| format!("<a href='/blog/{index:02}'>Article</a>"))
        .collect::<String>();
    let html = format!(
        r#"<h1>Home</h1>{ordinary}<a href='/api/'>API</a><a href='/openapi/'>OpenAPI</a><a href='/swagger/'>Swagger</a><a href='/dashboard'>Dashboard</a><a href='/search'>Search</a><a href='/docs/delete'>Delete</a><a href='/api/%64elete'>Delete</a><a href='https://evil.test/docs'>External</a>"#
    );
    let router = Router::new()
        .route(
            "/",
            get(move || {
                let html = html.clone();
                async move { Html(html) }
            }),
        )
        .fallback(get(move |uri: axum::http::Uri| {
            let recorded = recorded.clone();
            async move {
                recorded.lock().unwrap().push(uri.path().to_owned());
                Html("<h1>Discovery</h1><a href='/docs/child'>Child</a>")
            }
        }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target = Target::new(&format!("http://{}/", listener.local_addr().unwrap()), None).unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let output = ProbeEngine::with_chromium("/missing/browser")
        .with_deep(true)
        .probe(&target, Duration::from_secs(5))
        .await
        .unwrap();
    server.abort();
    let mut requests = requested.lock().unwrap().clone();
    requests.sort();
    assert_eq!(requests, ["/api/", "/openapi/", "/swagger/"]);
    assert_eq!(
        output
            .documents
            .iter()
            .map(|url| url.path())
            .collect::<Vec<_>>(),
        requests
    );
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "requires local Chromium and localhost.localdomain resolving to loopback"]
async fn chromium_api_discovery_handles_preflight_and_keeps_page_credentials_private() {
    use axum::{Json, routing::any};
    use serde_json::json;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let page = format!("http://{address}");
    let api = format!("http://localhost.localdomain:{}/graphql", address.port());
    let script = format!(
        r#"
        document.cookie='session=cedar; path=/';
        const options={{method:'POST',credentials:'include',headers:{{'Content-Type':'application/json','Authorization':'Bearer amber','X-API-Key':'maple'}}}};
        fetch('{api}',{{...options,body:JSON.stringify({{query:'mutation {{ deleteItem }}'}})}}).catch(()=>{{}});
        fetch('{api}',{{...options,body:JSON.stringify({{query:'query {{ items {{ title }} }}'}})}})
            .then(r=>r.json()).then(()=>document.getElementById('root').textContent='Public items loaded');
    "#
    );
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = requests.clone();
    let origin = page.clone();
    let router = Router::new()
        .route("/",get(|| async { Html("<html><body><div id='root'></div><script src='/app.js'></script></body></html>") }))
        .route("/app.js",get(move || { let script=script.clone(); async move { ([("content-type","application/javascript")],script) } }))
        .route("/graphql",any(move |method: http::Method, headers: http::HeaderMap, Json(body): Json<serde_json::Value>| {
            let seen=seen.clone(); let origin=origin.clone();
            async move {
                seen.lock().unwrap().push((method,headers,body));
                ([("access-control-allow-origin",origin),("access-control-allow-credentials","true".into())],Json(json!({"data":{"items":[{"title":"Public item"}]}})))
            }
        }));
    let upstream = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    let target =
        Target::new_with_allowed_api_hosts(&page, None, vec!["localhost.localdomain".into()])
            .unwrap();
    let output = ProbeEngine::new()
        .probe(&target, Duration::from_secs(15))
        .await
        .unwrap();
    upstream.abort();
    let requests = requests.lock().unwrap();
    assert!(
        !requests.is_empty(),
        "Chromium must complete a preflighted API query"
    );
    for (method, headers, body) in requests.iter() {
        assert_eq!(*method, http::Method::POST);
        assert!(
            !body["query"]
                .as_str()
                .unwrap()
                .trim_start()
                .starts_with("mutation"),
            "{body}"
        );
        for name in ["cookie", "authorization", "x-api-key"] {
            assert!(!headers.contains_key(name));
        }
    }
    assert!(
        output.frames.iter().any(
            |frame| frame.url.host_str() == Some("localhost.localdomain")
                && frame
                    .response_body
                    .as_ref()
                    .is_some_and(|body| body.pointer("/data/items").is_some())
        ),
        "API query response must be captured"
    );
    assert_eq!(
        output.auth.cookies.get("session").map(String::as_str),
        Some("cedar")
    );
}
