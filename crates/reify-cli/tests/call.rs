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
