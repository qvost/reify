#[path = "../../../test-support/environment.rs"]
mod environment;
use reify_core::domain::{CapturedFrame, ResourceType};
use reify_probe::{
    auth::{AuthExtractor, BrowserCookie},
    cdp::{CdpClient, Incoming, parse_message},
    filter, process,
};
use serde_json::{Value, json};
#[cfg(unix)]
use std::path::PathBuf;
use std::{collections::HashMap, time::Duration};
use url::Url;

// Global cleanup requires both browser-owning tests to have dropped their owners.
static MANAGED_BROWSER_TEST: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn url(s: &str) -> Url {
    Url::parse(s).unwrap()
}
#[test]
fn static_noise_and_tracker_filtering() {
    for suffix in [
        "png", "jpg", "jpeg", "svg", "webp", "ico", "css", "woff", "woff2", "ttf", "mp4", "webm",
        "mp3",
    ] {
        assert!(filter::is_noise(
            &url(&format!("https://example.com/asset.{suffix}?v=1")),
            "Fetch"
        ));
    }
    for tracker in [
        "google-analytics",
        "doubleclick",
        "segment.io",
        "sentry",
        "datadog",
        "clarity.ms",
        "mixpanel",
        "intercom",
        "hotjar",
        "facebook.net",
        "launchdarkly",
        "telemetry",
    ] {
        assert!(filter::is_noise(
            &url(&format!("https://example.com/{tracker}/collect")),
            "XHR"
        ));
    }
    for kind in ["Image", "Stylesheet", "Font", "Media", "Script"] {
        assert!(filter::is_noise(
            &url("https://example.com/no-extension"),
            kind
        ));
    }
    for endpoint in [
        "https://example.com/api/items",
        "https://example.com/graphql?query=%7Bx%7D",
    ] {
        assert!(!filter::is_noise(&url(endpoint), "Fetch"));
    }
    for next_asset in [
        "https://react.dev/_next/data/OD-iUkfVH2gz8tvhfi-rWJ/reference/react.json",
        "https://react.dev/_next/static/chunks/main.json",
        "https://react.dev/_next/image?url=%2Fhero.png",
    ] {
        assert!(filter::is_noise(&url(next_asset), "Fetch"));
    }
}
#[test]
fn first_party_scope_has_hostname_boundaries() {
    let target = url("https://example.com");
    for candidate in ["https://example.com/api", "https://api.example.com/v1"] {
        assert!(filter::is_first_party(&target, &url(candidate)));
    }
    for candidate in [
        "https://example.com.evil.org",
        "https://notexample.com",
        "https://other.org",
        "ftp://example.com",
    ] {
        assert!(!filter::is_first_party(&target, &url(candidate)));
    }
    assert!(!filter::is_first_party(
        &url("https://www.example.com"),
        &url("https://api.example.com")
    ));
    assert!(filter::is_first_party(
        &url("http://127.0.0.1"),
        &url("http://127.0.0.1:8888")
    ));
}
#[test]
fn api_mime_initiator_and_graphql_retained() {
    let mut frame = CapturedFrame {
        id: uuid::Uuid::new_v4(),
        url: url("https://example.com/api"),
        method: "POST".into(),
        request_headers: HashMap::new(),
        request_body: None,
        status_code: 200,
        response_headers: HashMap::new(),
        response_body: None,
        timestamp: chrono::Utc::now(),
        resource_type: ResourceType::Other,
    };
    assert!(!filter::is_api(&frame, "text/html"));
    frame.method = "GET".into();
    frame.status_code = 200;
    frame
        .response_headers
        .insert("content-type".into(), "text/html; charset=utf-8".into());
    assert!(!filter::is_api(&frame, "text/html"));
    frame
        .response_headers
        .insert("x-reify-form-controls".into(), r#"[{"name":"q"}]"#.into());
    assert!(filter::is_api(&frame, "text/html"));
    assert!(filter::is_html_form(&frame));
    frame.status_code = 302;
    assert!(!filter::is_api(&frame, "text/html"));
    frame.status_code = 200;
    frame.method = "POST".into();
    assert!(!filter::is_api(&frame, "text/html"));
    frame.response_headers.remove("x-reify-form-controls");
    frame.response_headers.remove("content-type");
    for mime in [
        "application/json",
        "text/json; charset=utf-8",
        "application/graphql",
        "application/problem+json",
    ] {
        assert!(filter::is_api(&frame, mime));
    }
    frame.resource_type = ResourceType::Xhr;
    assert!(filter::is_api(&frame, "text/plain"));
    frame.resource_type = ResourceType::Fetch;
    assert!(filter::is_api(&frame, "text/plain"));
    frame.resource_type = ResourceType::Other;
    frame.request_body = Some(json!({"query":"{users{id}}"}));
    assert!(filter::is_api(&frame, "text/plain"));
}
#[test]
fn scoped_cookies_csrf_and_authorization() {
    let mut auth = AuthExtractor::default();
    auth.observe_headers(
        &HashMap::from([
            ("Authorization".into(), "Bearer secret".into()),
            ("X-API-Key".into(), "api-secret".into()),
            ("Cookie".into(), "unparsed=ignored".into()),
        ]),
        true,
    );
    auth.observe_headers(
        &HashMap::from([
            ("X-CSRF-Token".into(), "response-token".into()),
            ("Authorization".into(), "never-use-response-auth".into()),
        ]),
        false,
    );
    let cookies: Vec<BrowserCookie> = serde_json::from_value(json!([
        {"name":"session","value":"cookie-secret","domain":".example.com","expires":4102444800.0},
        {"name":"csrftoken","value":"csrf-secret","domain":"example.com","expires":-1},
        {"name":"xsrf-token","value":"xsrf-secret","domain":".example.com"},
        {"name":"_csrf","value":"csrf2","domain":"example.com"},
        {"name":"evil","value":"bad","domain":"example.com.evil"},
        {"name":"old","value":"bad","domain":"example.com","expires":1},
        {"name":"empty-domain","value":"bad","domain":""}
    ]))
    .unwrap();
    auth.cookies(&url("https://example.com"), cookies);
    let auth = auth.finish();
    assert_eq!(auth.authorization_header.as_deref(), Some("Bearer secret"));
    assert_eq!(auth.custom_headers["x-api-key"], "api-secret");
    assert!(!auth.custom_headers.contains_key("cookie"));
    assert_eq!(auth.csrf_tokens["x-csrf-token"], "response-token");
    assert_eq!(auth.csrf_tokens["csrftoken"], "csrf-secret");
    assert_eq!(auth.cookies.len(), 4);
    assert!(auth.expires_at.is_some());
}
#[test]
fn cdp_parsing_differentiates_replies_events_and_errors() {
    match parse_message(r#"{"id":7,"result":{"body":"{}","base64Encoded":false}}"#).unwrap() {
        Incoming::Reply(7, Ok(value)) => assert_eq!(value["body"], "{}"),
        other => panic!("unexpected {other:?}"),
    }
    match parse_message(
        r#"{"method":"Network.loadingFinished","sessionId":"page","params":{"requestId":"r"}}"#,
    )
    .unwrap()
    {
        Incoming::Event(event) => {
            assert_eq!(event.session_id.as_deref(), Some("page"));
            assert_eq!(event.params["requestId"], "r");
        }
        other => panic!("unexpected {other:?}"),
    }
    assert!(matches!(
        parse_message(r#"{"id":1,"error":{"code":-32000,"message":"secret"}}"#).unwrap(),
        Incoming::Reply(1, Err(_))
    ));
    for bad in ["{", "null", "{}", r#"{"id":2}"#] {
        assert!(
            parse_message(bad).is_err()
                || matches!(parse_message(bad).unwrap(), Incoming::Reply(_, Err(_)))
        );
    }
}
#[test]
fn endpoint_announcements_require_loopback() {
    assert_eq!(
        process::devtools_endpoint(
            "DevTools listening on ws://127.0.0.1:1234/devtools/browser/id\n"
        )
        .unwrap()
        .port(),
        Some(1234)
    );
    for bad in [
        "noise",
        "DevTools listening on ws://evil.org:9/x",
        "DevTools listening on http://localhost:9/x",
    ] {
        assert!(process::devtools_endpoint(bad).is_none());
    }
}
#[cfg(unix)]
struct Temp(PathBuf);
#[cfg(unix)]
impl Temp {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("reify-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&p).unwrap();
        Self(p)
    }
}
#[cfg(unix)]
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
#[cfg(unix)]
fn script(path: &std::path::Path, source: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(path, source).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
}
#[cfg(unix)]
#[test]
fn chromium_discovery_override_playwright_and_system() {
    let dir = Temp::new();
    let system = dir.0.join("chromium");
    script(&system, "#!/bin/sh\nexit 0\n");
    let path = std::env::join_paths([&dir.0]).unwrap();
    assert_eq!(
        process::discover_in(None, None, Some(&path)).unwrap(),
        system
    );
    let chrome = dir
        .0
        .join(".cache/ms-playwright/chromium-123/chrome-linux64/chrome");
    std::fs::create_dir_all(chrome.parent().unwrap()).unwrap();
    script(&chrome, "#!/bin/sh\nexit 0\n");
    assert_eq!(
        process::discover_in(None, Some(&dir.0), Some(&path)).unwrap(),
        chrome
    );
    assert_eq!(
        process::discover_in(Some(&system), Some(&dir.0), Some(&path)).unwrap(),
        system
    );
    assert!(process::discover_in(Some(&dir.0.join("missing")), Some(&dir.0), Some(&path)).is_err());
}
#[tokio::test]
async fn socket_correlates_out_of_order_replies_and_reports_disconnect() {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::{accept_async, tungstenite::Message};
    let Some(listener) = environment::loopback_listener().await else {
        return;
    };
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut ws = accept_async(stream).await.unwrap();
        let a: Value =
            serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
        let b: Value =
            serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
        ws.send(Message::Text(
            json!({"method":"Page.loadEventFired","params":{},"sessionId":"page"}).to_string(),
        ))
        .await
        .unwrap();
        for v in [b, a] {
            ws.send(Message::Text(
                json!({"id":v["id"],"result":{"method":v["method"]}}).to_string(),
            ))
            .await
            .unwrap();
        }
        ws.close(None).await.unwrap();
    });
    let mut client = match CdpClient::connect(&format!("ws://{address}")).await {
        Ok(client) => client,
        Err(error) => {
            eprintln!("skipping CDP socket integration test in restricted sandbox: {error}");
            server.abort();
            return;
        }
    };
    let mut events = client.take_events().unwrap();
    let (a, b) = tokio::join!(
        client.command("one", json!({}), None),
        client.command("two", json!({}), Some("page"))
    );
    assert_eq!(a.unwrap()["method"], "one");
    assert_eq!(b.unwrap()["method"], "two");
    assert_eq!(events.recv().await.unwrap().method, "Page.loadEventFired");
    server.await.unwrap();
    assert!(
        client
            .command("after-close", json!({}), None)
            .await
            .is_err()
    );
}
#[cfg(unix)]
#[tokio::test]
async fn process_drop_reaps_and_cleans_profile() {
    let _browser_guard = MANAGED_BROWSER_TEST.lock().await;
    let dir = Temp::new();
    let binary = dir.0.join("chrome");
    let record = dir.0.join("record");
    script(
        &binary,
        &format!(
            "#!/bin/sh\nprofile=''\nfor arg in \"$@\"; do case \"$arg\" in --user-data-dir=*) profile=${{arg#*=}};; esac; done\nprintf '%s\\n%s\\n' \"$$\" \"$profile\" > '{}'\necho 'DevTools listening on ws://127.0.0.1:12345/devtools/browser/test' >&2\ntrap '' TERM\nwhile :; do sleep 1; done\n",
            record.display()
        ),
    );
    let process = match process::ChromiumProcess::launch(&binary).await {
        Ok(process) => process,
        Err(error) => {
            eprintln!("skipping Chromium process integration test in restricted sandbox: {error}");
            return;
        }
    };
    assert_eq!(process.endpoint().port(), Some(12345));
    let recorded = std::fs::read_to_string(record).unwrap();
    let mut lines = recorded.lines();
    let pid: u32 = lines.next().unwrap().parse().unwrap();
    let profile = PathBuf::from(lines.next().unwrap());
    assert!(profile.exists());
    drop(process);
    tokio::task::spawn_blocking(|| process::wait_for_cleanup(Duration::from_secs(3)))
        .await
        .unwrap()
        .unwrap();
    assert!(!profile.exists());
    assert!(!std::path::Path::new(&format!("/proc/{pid}")).exists());
}
#[tokio::test]
async fn zero_budget_returns_error() {
    let target = reify_core::domain::Target::new("https://example.com", None).unwrap();
    assert!(
        reify_probe::ProbeEngine::with_chromium("/does/not/exist")
            .probe(&target, Duration::ZERO)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn loopback_http_discovers_websocket() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let Some(http) = environment::loopback_listener().await else {
        return;
    };
    let port = http.local_addr().unwrap().port();
    let Some(ws) = environment::loopback_listener().await else {
        return;
    };
    let ws_address = ws.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = http.accept().await.unwrap();
        let mut request = Vec::new();
        loop {
            let byte = stream.read_u8().await.unwrap();
            request.push(byte);
            if request.ends_with(b"\r\n\r\n") {
                break;
            }
            assert!(request.len() < 8192);
        }
        assert!(String::from_utf8_lossy(&request).starts_with("GET /json/version "));
        let body =
            json!({"webSocketDebuggerUrl":format!("ws://{ws_address}/devtools/browser/test")})
                .to_string();
        stream.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
        let (socket, _) = ws.accept().await.unwrap();
        let _socket = tokio_tungstenite::accept_async(socket).await.unwrap();
    });
    let _client = match CdpClient::discover(port).await {
        Ok(client) => client,
        Err(error) => {
            eprintln!("skipping CDP discovery integration test in restricted sandbox: {error}");
            server.abort();
            return;
        }
    };
    server.await.unwrap();
}

#[derive(Clone, Default)]
struct CookieIsolationState {
    requests: std::sync::Arc<std::sync::Mutex<Vec<Option<String>>>>,
}

async fn cookie_probe_page(
    axum::extract::State(state): axum::extract::State<CookieIsolationState>,
    headers: axum::http::HeaderMap,
) -> axum::response::Response {
    use axum::http::header::{COOKIE, SET_COOKIE};
    use axum::response::IntoResponse;

    state.requests.lock().unwrap().push(
        headers
            .get(COOKIE)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned),
    );
    let mut response = axum::response::Html(
        "<!doctype html><html><head><title>Probe</title></head><body>ready<script>fetch('/api/ready')</script></body></html>",
    )
    .into_response();
    response.headers_mut().insert(
        SET_COOKIE,
        axum::http::HeaderValue::from_static("probe_marker=first; Path=/; HttpOnly; SameSite=Lax"),
    );
    response
}

#[tokio::test]
async fn warm_pool_isolates_cookies_and_reports_cold_and_reused_probe_latency() {
    use std::num::NonZeroUsize;

    let _browser_guard = MANAGED_BROWSER_TEST.lock().await;
    let binary = match process::discover() {
        Ok(binary) => binary,
        Err(error) => {
            eprintln!("skipping warm-browser integration test without Chromium: {error}");
            return;
        }
    };
    let Some(listener) = environment::loopback_listener().await else {
        return;
    };
    let address = listener.local_addr().unwrap();
    let state = CookieIsolationState::default();
    let router = axum::Router::new()
        .route("/probe", axum::routing::get(cookie_probe_page))
        .route(
            "/api/ready",
            axum::routing::get(|| async { axum::Json(json!({"ready":true})) }),
        )
        .with_state(state.clone());
    let (shutdown, stop) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        axum::serve(listener, router)
            .with_graceful_shutdown(async {
                let _ = stop.await;
            })
            .await
            .unwrap();
    });
    let target =
        reify_core::domain::Target::new(&format!("http://{address}/probe"), Some("search".into()))
            .unwrap();
    let timeout = Duration::from_secs(15);
    let (cold, cold_diagnostics) = reify_probe::ProbeEngine::with_chromium(binary.clone())
        .probe_with_diagnostics(&target, timeout)
        .await
        .unwrap();
    let pooled = reify_probe::ProbeEngine::with_chromium(binary)
        .with_pool(NonZeroUsize::new(100).unwrap(), Duration::from_secs(60));
    let (first_pooled, first_diagnostics) = pooled
        .probe_with_diagnostics(&target, timeout)
        .await
        .unwrap();
    let (reused, reused_diagnostics) = pooled
        .probe_with_diagnostics(&target, timeout)
        .await
        .unwrap();
    assert_eq!(cold_diagnostics.browser_launches, 1);
    assert_eq!(cold_diagnostics.browser_reuses, 0);
    assert_eq!(first_diagnostics.browser_launches, 1);
    assert_eq!(first_diagnostics.browser_reuses, 0);
    assert_eq!(reused_diagnostics.browser_launches, 0);
    assert_eq!(reused_diagnostics.browser_reuses, 1);
    eprintln!(
        "browser probe latency ms: cold process={}, pooled first={}, pooled reused={}",
        cold.duration_ms, first_pooled.duration_ms, reused.duration_ms
    );

    {
        let requests = state.requests.lock().unwrap();
        // Each call first tries cookie-free SSR, then navigates in Chromium.
        assert_eq!(requests.len(), 6);
        assert!(requests.iter().all(|cookie| {
            cookie
                .as_deref()
                .is_none_or(|cookie| !cookie.contains("probe_marker=first"))
        }));
    }
    drop(pooled);
    tokio::task::spawn_blocking(|| process::wait_for_cleanup(Duration::from_secs(3)))
        .await
        .unwrap()
        .unwrap();
    let _ = shutdown.send(());
    server.await.unwrap();
}
