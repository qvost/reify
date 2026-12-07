use axum::{
    Json, Router,
    body::Body,
    extract::State,
    http::{HeaderMap, Response},
    routing::post,
};
use reify_cli::commands::gateway::{self, RemoteOptions};
use serde_json::{Value, json};
use std::{
    process::Command,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{net::TcpListener, task::JoinHandle};
use url::Url;

#[derive(Clone, Default)]
struct StateData {
    requests: Arc<Mutex<Vec<(HeaderMap, Value)>>>,
    mount_error: bool,
    tool_result: Option<Value>,
}
struct Fixture {
    endpoint: Url,
    state: StateData,
    task: JoinHandle<()>,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl Fixture {
    async fn start(mount_error: bool) -> Self {
        Self::with_state(StateData {
            mount_error,
            ..Default::default()
        })
        .await
    }
    async fn with_state(state: StateData) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint =
            Url::parse(&format!("http://{}/mcp", listener.local_addr().unwrap())).unwrap();
        let router = Router::new()
            .route("/mcp", post(reply))
            .with_state(state.clone());
        let task = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        Self {
            endpoint,
            state,
            task,
        }
    }
}
async fn reply(
    State(state): State<StateData>,
    headers: HeaderMap,
    Json(request): Json<Value>,
) -> Response<Body> {
    state
        .requests
        .lock()
        .unwrap()
        .push((headers, request.clone()));
    let result = if request["params"]["name"] == "reify" {
        if state.mount_error {
            json!({"isError":true,"content":[{"type":"text","text":"fixture Chromium capture failed"}]})
        } else {
            json!({"isError":false,"structuredContent":{"mount":"opaque-fixture-mount"}})
        }
    } else if request["method"] == "tools/list" {
        json!({"tools":[{"name":"read_items"}]})
    } else if let Some(result) = &state.tool_result {
        result.clone()
    } else {
        json!({"isError":false,"content":[{"type":"text","text":"café"}]})
    };
    let envelope = json!({"jsonrpc":"2.0","id":request["id"],"result":result});
    Response::builder().header("content-type", "text/event-stream; charset=utf-8")
        .body(Body::from(format!(": heartbeat\r\n\r\ndata: {{\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\"}}\r\n\r\nevent: message\r\ndata: {envelope}\r\n\r\n"))).unwrap()
}

#[tokio::test]
async fn remote_calls_parse_sse_and_forward_fresh_mount_and_bearer_identity() {
    let fixture = Fixture::start(false).await;
    let target = Url::parse("https://example.com").unwrap();
    let result = gateway::invoke(
        &fixture.endpoint,
        &target,
        Some("read".into()),
        Some("read_items"),
        json!({"_select":["items.id"]}),
        RemoteOptions {
            fresh: true,
            bearer: Some("fixture-bearer-identity"),
            timeout: Duration::from_secs(2),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(result["content"][0]["text"], "café");
    let requests = fixture.state.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].1["params"]["arguments"]["fresh"], true);
    assert_eq!(
        requests[1].1["params"]["_meta"]["reify/mount"],
        "opaque-fixture-mount"
    );
    assert_eq!(
        requests[1].1["params"]["arguments"]["_select"],
        json!(["items.id"])
    );
    assert!(
        requests
            .iter()
            .all(|(headers, _)| headers["authorization"] == "Bearer fixture-bearer-identity")
    );
}

#[tokio::test]
async fn mount_reuse_lists_without_bootstrapping_and_mount_failures_retain_the_real_message() {
    let fixture = Fixture::start(false).await;
    let target = Url::parse("https://example.com").unwrap();
    let result = gateway::invoke(
        &fixture.endpoint,
        &target,
        None,
        None,
        json!({}),
        RemoteOptions {
            mount: Some("existing-mount"),
            list: true,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(result["tools"][0]["name"], "read_items");
    {
        let requests = fixture.state.requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].1["method"], "tools/list");
        assert_eq!(
            requests[0].1["params"]["_meta"]["reify/mount"],
            "existing-mount"
        );
    }
    let failed = Fixture::start(true).await;
    let error = gateway::call_remote(&failed.endpoint, &target, None, "read_items", json!({}))
        .await
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("fixture Chromium capture failed")
    );
}

fn binary() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_reify"));
    command
        .env_remove("REIFY_BRIDGE_TOKEN")
        .env_remove("REIFY_BRIDGE_ENDPOINT")
        .env_remove("REIFY_GATEWAY")
        .env_remove("REIFY_GATEWAY_TOKEN")
        .env_remove("OTEL_EXPORTER_OTLP_ENDPOINT")
        .env("RUST_LOG", "warn");
    command
}

#[test]
fn local_list_uses_embedded_tools_and_fresh_surfaces_the_actual_browser_failure() {
    let output = binary()
        .args([
            "--chromium",
            "/missing/call-test-chromium",
            "call",
            "https://news.ycombinator.com",
            "--list",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(!result["tools"].as_array().unwrap().is_empty());
    let output = binary()
        .args([
            "--chromium",
            "/missing/call-test-chromium",
            "call",
            "https://news.ycombinator.com",
            "--fresh",
            "--list",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("spawn Chromium"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test]
async fn remote_incomplete_search_is_printed_and_exits_unsuccessfully() {
    let fixture = Fixture::with_state(StateData {
        tool_result: Some(json!({
            "isError":true,
            "content":[{"type":"text","text":"Search results are incomplete. Enable --render-search if it is disabled, or retry the search."}]
        })),
        ..Default::default()
    }).await;
    let endpoint = fixture.endpoint.to_string();
    let output = tokio::task::spawn_blocking(move || {
        binary()
            .args([
                "call",
                "https://example.com/search",
                "search_docs",
                "{\"query\":\"rust\"}",
                "--gateway",
                &endpoint,
                "--mount",
                "existing-mount",
            ])
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    assert_eq!(
        output.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["isError"], true);
    assert!(
        result["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("--render-search")
    );
}

mod search_renderer_configuration {
    use super::*;
    use axum::{http::Request, routing::any};
    use std::path::{Path, PathBuf};

    const EXECUTION_QUERY: &str = "renderer009";
    const RESULT: &str = "Renderer009 ownership reference";
    const COMPLETE: &str = "Search finished, found 1 page.";

    struct SearchFixture {
        base: String,
        requests: Arc<Mutex<Vec<String>>>,
        task: JoinHandle<()>,
    }
    impl Drop for SearchFixture {
        fn drop(&mut self) {
            self.task.abort();
        }
    }
    impl SearchFixture {
        async fn start() -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let requests = Arc::new(Mutex::new(Vec::new()));
            let router = Router::new()
                .fallback(any(search_reply))
                .with_state(requests.clone());
            let task = tokio::spawn(async move {
                axum::serve(listener, router).await.unwrap();
            });
            Self {
                base,
                requests,
                task,
            }
        }
    }

    async fn search_reply(
        State(requests): State<Arc<Mutex<Vec<String>>>>,
        request: Request<Body>,
    ) -> Response<Body> {
        assert_eq!(request.method(), "GET");
        assert!(!request.headers().contains_key("cookie"));
        assert!(!request.headers().contains_key("authorization"));
        let uri = request.uri();
        requests.lock().unwrap().push(uri.to_string());
        let url = Url::parse(&format!("http://fixture{uri}")).unwrap();
        let query = url
            .query_pairs()
            .find(|(name, _)| name == "query")
            .map(|(_, value)| value.into_owned())
            .unwrap_or_default();
        let (mime, body) = match url.path() {
            "/" => (
                "text/html",
                "<main><h1>Documentation</h1><form action='/search/docs' method='get'><input type='search' name='query' required><button>Search</button></form></main>".into(),
            ),
            "/search/docs" => (
                "text/html",
                format!(
                    "<main><h2>Search results</h2><div id='search-results' aria-busy='true'></div></main><script src='/searchtools.js?query={query}'></script>"
                ),
            ),
            "/searchtools.js" if query == EXECUTION_QUERY => (
                "application/javascript",
                format!(
                    "window.addEventListener('load',()=>fetch('/result-data?query={EXECUTION_QUERY}').then(r=>r.text()).then(t=>{{const out=document.querySelector('#search-results');out.innerHTML=t;out.setAttribute('aria-busy','false');}}));"
                ),
            ),
            "/searchtools.js" => ("application/javascript", String::new()),
            "/result-data" => (
                "text/html",
                format!("<p class='search-summary'>{COMPLETE}</p><a href='/ownership'>{RESULT}</a>"),
            ),
            _ => ("text/plain", String::new()),
        };
        Response::builder()
            .header("content-type", mime)
            .body(Body::from(body))
            .unwrap()
    }

    struct PrivateEnvironment(PathBuf);
    impl PrivateEnvironment {
        fn new() -> Self {
            let path =
                std::env::temp_dir().join(format!("reify-search-cli-{}", uuid::Uuid::new_v4()));
            for name in ["home", "path", "tmp"] {
                std::fs::create_dir_all(path.join(name)).unwrap();
            }
            Self(path)
        }
        fn command(&self, chromium: &Path) -> tokio::process::Command {
            let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_reify"));
            command
                .kill_on_drop(true)
                .env_clear()
                .env("HOME", self.0.join("home"))
                .env("XDG_CACHE_HOME", self.0.join("home/.cache"))
                .env("XDG_CONFIG_HOME", self.0.join("home/.config"))
                .env("PATH", self.0.join("path"))
                .env("TMPDIR", self.0.join("tmp"))
                .env("RUST_LOG", "warn")
                .args([
                    "--fresh",
                    "--timeout",
                    "20",
                    "--color",
                    "never",
                    "--chromium",
                ])
                .arg(chromium);
            command
        }
    }
    impl Drop for PrivateEnvironment {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[tokio::test]
    #[ignore = "opt-in Chromium execution; set REIFY_CHROMIUM_PATH"]
    async fn explicit_chromium_completes_search_with_an_isolated_environment() {
        let chromium = PathBuf::from(std::env::var_os("REIFY_CHROMIUM_PATH").unwrap());
        for (sandbox, environment_sandbox, conflicting_environment) in [
            (None, None, false),
            (Some("enabled"), Some("disabled"), true),
            (Some("disabled"), Some("enabled"), false),
        ] {
            let mut fixture = SearchFixture::start().await;
            let private = PrivateEnvironment::new();
            if !conflicting_environment {
                let listing = tokio::time::timeout(
                    Duration::from_secs(35),
                    private
                        .command(&chromium)
                        .args([
                            "call",
                            &fixture.base,
                            "--list",
                            "--goal",
                            "search discovery",
                        ])
                        .output(),
                )
                .await
                .expect("bounded CLI discovery")
                .unwrap();
                assert!(
                    listing.status.success(),
                    "{}",
                    String::from_utf8_lossy(&listing.stderr)
                );
                let listing: Value = serde_json::from_slice(&listing.stdout).unwrap();
                let tool = listing["tools"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|tool| tool["name"] == "search_docs")
                    .expect("observed HTML search operation");
                eprintln!("selected_tool={tool}");
                let provenance = &tool["_meta"]["reify/provenance"];
                assert_eq!(
                    provenance["sourceEndpoint"],
                    format!("{}/search/docs", fixture.base)
                );
                assert_eq!(provenance["tags"], json!(["observed", "get"]));
                assert!(
                    tool["description"]
                        .as_str()
                        .unwrap()
                        .contains("HTML search results")
                );
                fixture.requests.lock().unwrap().clear();
            }
            let mut command = private.command(&chromium);
            if let Some(sandbox) = sandbox {
                command.args(["--chromium-sandbox", sandbox]);
            }
            if let Some(value) = environment_sandbox {
                command.env("REIFY_CHROMIUM_SANDBOX", value);
            }
            if conflicting_environment {
                command.env(
                    "REIFY_CHROMIUM_PATH",
                    "/missing/renderer-environment-chromium",
                );
            }
            let output = tokio::time::timeout(
                Duration::from_secs(35),
                command
                    .args([
                        "--render-search",
                        "call",
                        &fixture.base,
                        "search_docs",
                        r#"{"query":"renderer009"}"#,
                        "--goal",
                        "search discovery",
                    ])
                    .output(),
            )
            .await
            .expect("bounded CLI invocation")
            .unwrap();
            let result: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
                panic!("{error}: {}", String::from_utf8_lossy(&output.stderr))
            });
            let requests = fixture.requests.lock().unwrap().clone();
            eprintln!(
                "sandbox={sandbox:?}, environment_sandbox={environment_sandbox:?}, conflicting_environment={conflicting_environment}, requests={requests:?}, result={result}"
            );
            assert!(requests.contains(&"/search/docs?query=discovery".into()));
            assert_eq!(
                requests
                    .iter()
                    .filter(|uri| *uri == "/search/docs?query=renderer009")
                    .count(),
                1,
                "execution must fetch a new HTML shell: {requests:?}"
            );
            assert!(
                output.status.success(),
                "explicit Chromium must complete the observed HTML search: {result}; {}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(result["isError"], false, "{result}");
            assert_eq!(result["resultType"], "complete", "{result}");
            let text = result["content"][0]["text"].as_str().unwrap();
            assert!(text.contains(RESULT), "{result}");
            assert!(text.contains(COMPLETE), "{result}");
            assert!(!text.contains("Search results are incomplete"), "{result}");
            for resource in [
                "/searchtools.js?query=renderer009",
                "/result-data?query=renderer009",
            ] {
                assert_eq!(requests.iter().filter(|uri| *uri == resource).count(), 1);
            }
            let profiles: Vec<_> = std::fs::read_dir(private.0.join("tmp"))
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .filter(|name| name.to_string_lossy().starts_with("reify-chromium-"))
                .collect();
            assert!(profiles.is_empty(), "browser profiles remain: {profiles:?}");
            fixture.task.abort();
            let address = fixture.base.trim_start_matches("http://");
            let _ = (&mut fixture.task).await;
            assert!(tokio::net::TcpStream::connect(address).await.is_err());
            let directory = private.0.clone();
            drop(private);
            assert!(!directory.exists());
        }
    }
}
