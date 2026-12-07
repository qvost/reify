use axum::{
    Json, Router,
    body::Body,
    extract::State,
    http::{HeaderMap, Response, StatusCode},
    routing::post,
};
use futures_util::StreamExt;
use serde_json::{Value, json};
use std::{
    convert::Infallible,
    process::{Output, Stdio},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    net::TcpListener,
    process::Command,
    sync::{Notify, oneshot},
    task::JoinHandle,
};

const TOKEN: &str = "synthetic-remote-dispatch-bearer";

#[derive(Clone, Copy)]
enum Reply {
    Complete,
    ToolFailure,
    BootstrapFailure,
    Denied,
    PendingBody,
}

#[derive(Clone)]
struct GatewayState {
    reply: Reply,
    requests: Arc<Mutex<Vec<(HeaderMap, Value)>>>,
    received: Arc<Notify>,
}

struct Gateway {
    endpoint: String,
    state: GatewayState,
    task: JoinHandle<()>,
    shutdown: Option<oneshot::Sender<()>>,
}

impl Gateway {
    async fn start(reply: Reply) -> Self {
        let state = GatewayState {
            reply,
            requests: Arc::default(),
            received: Arc::default(),
        };
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/mcp", listener.local_addr().unwrap());
        let router = Router::new()
            .route("/mcp", post(respond))
            .with_state(state.clone());
        let (shutdown, stopped) = oneshot::channel();
        let task = tokio::spawn(async move {
            axum::serve(listener, router)
                .with_graceful_shutdown(async {
                    let _ = stopped.await;
                })
                .await
                .unwrap()
        });
        Self {
            endpoint,
            state,
            task,
            shutdown: Some(shutdown),
        }
    }

    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_reify"));
        command
            .kill_on_drop(true)
            .env_clear()
            .env("REIFY_GATEWAY_TOKEN", TOKEN)
            .env("TOKIO_WORKER_THREADS", "2")
            .env("RUST_LOG", "warn")
            .args([
                "--color",
                "never",
                "--timeout",
                "2",
                "--chromium",
                "/missing/remote-call-chromium",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // Winsock needs the Windows installation path even in an isolated child.
        #[cfg(windows)]
        command.env("SystemRoot", std::env::var_os("SystemRoot").unwrap());
        command
    }

    async fn close(mut self) {
        self.shutdown.take().unwrap().send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(5), &mut self.task)
            .await
            .expect("fixture gateway must finish shutdown")
            .unwrap();
    }
}

impl Drop for Gateway {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn complete() -> Value {
    json!({"isError":false,"resultType":"complete","content":[{"type":"text","text":"café"}]})
}

async fn respond(
    State(state): State<GatewayState>,
    headers: HeaderMap,
    Json(request): Json<Value>,
) -> Response<Body> {
    state
        .requests
        .lock()
        .unwrap()
        .push((headers, request.clone()));
    state.received.notify_one();
    if matches!(state.reply, Reply::PendingBody) {
        let body = futures_util::stream::iter([Ok::<_, Infallible>("{")])
            .chain(futures_util::stream::pending());
        return Response::builder()
            .header("content-type", "application/json")
            .body(Body::from_stream(body))
            .unwrap();
    }
    let (status, envelope) = if matches!(state.reply, Reply::Denied) {
        (
            StatusCode::UNAUTHORIZED,
            json!({"jsonrpc":"2.0","id":request["id"],"error":{"code":-32001,"message":"denied"}}),
        )
    } else {
        let result = if request["params"]["name"] == "reify" {
            if matches!(state.reply, Reply::BootstrapFailure) {
                json!({"isError":true,"content":[{"type":"text","text":"synthetic compilation failed"}]})
            } else {
                json!({"isError":false,"structuredContent":{"mount":"synthetic-new-mount"}})
            }
        } else if request["method"] == "tools/list" {
            json!({"tools":[{"name":"read_items"}]})
        } else if matches!(state.reply, Reply::ToolFailure) {
            json!({"isError":true,"content":[{"type":"text","text":"synthetic tool failed"}]})
        } else {
            complete()
        };
        (
            StatusCode::OK,
            json!({"jsonrpc":"2.0","id":request["id"],"result":result}),
        )
    };
    Response::builder()
        .status(status)
        .header("content-type", "application/json")
        .body(Body::from(envelope.to_string()))
        .unwrap()
}

async fn output(command: &mut Command) -> Output {
    tokio::time::timeout(Duration::from_secs(6), command.output())
        .await
        .expect("bounded remote CLI process")
        .unwrap()
}

fn assert_json_stdout(output: &Output, expected: Value) {
    let mut bytes = serde_json::to_vec_pretty(&expected).unwrap();
    bytes.push(b'\n');
    assert_eq!(output.stdout, bytes);
    assert!(!String::from_utf8_lossy(&output.stderr).contains(TOKEN));
}

#[tokio::test]
async fn remote_dispatch_bootstraps_with_exact_options_and_prints_complete_json() {
    let gateway = Gateway::start(Reply::Complete).await;
    let output = output(gateway.command().args([
        "--fresh",
        "--allow-api-host",
        "api.example.com",
        "call",
        "https://example.com/docs",
        "read_items",
        r#"{"query":"rust","_select":["old"]}"#,
        "--select",
        "items.id,total",
        "--goal",
        "read docs",
        "--gateway",
        &gateway.endpoint,
    ]))
    .await;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_json_stdout(&output, complete());
    {
        let requests = gateway.state.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].1["params"]["name"], "reify");
        assert_eq!(
            requests[0].1["params"]["arguments"],
            json!({
                "url":"https://example.com/docs", "goal":"read docs", "fresh":true,
                "allowedApiHosts":["api.example.com"]
            })
        );
        assert_eq!(requests[1].1["params"]["name"], "read_items");
        assert_eq!(
            requests[1].1["params"]["arguments"],
            json!({"query":"rust","_select":["items.id","total"]})
        );
        assert_eq!(
            requests[1].1["params"]["_meta"]["reify/mount"],
            "synthetic-new-mount"
        );
        assert!(
            requests
                .iter()
                .all(|(headers, _)| headers["authorization"] == format!("Bearer {TOKEN}"))
        );
    }
    gateway.close().await;
}

#[tokio::test]
async fn remote_dispatch_environment_gateway_reuses_mount_for_list() {
    let gateway = Gateway::start(Reply::Complete).await;
    let output = output(
        gateway
            .command()
            .env("REIFY_GATEWAY", &gateway.endpoint)
            .args([
                "call",
                "https://example.com/docs",
                "--mount",
                "synthetic-existing-mount",
                "--list",
            ]),
    )
    .await;
    assert!(output.status.success());
    assert_json_stdout(&output, json!({"tools":[{"name":"read_items"}]}));
    {
        let requests = gateway.state.requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].1["method"], "tools/list");
        assert_eq!(
            requests[0].1["params"]["_meta"]["reify/mount"],
            "synthetic-existing-mount"
        );
        assert_eq!(requests[0].0["authorization"], format!("Bearer {TOKEN}"));
    }
    gateway.close().await;
}

#[tokio::test]
async fn remote_dispatch_preserves_tool_bootstrap_and_rpc_failure_boundaries() {
    for (reply, expected) in [
        (
            Reply::ToolFailure,
            "tool execution failed (see JSON result above)",
        ),
        (Reply::BootstrapFailure, "synthetic compilation failed"),
        (
            Reply::Denied,
            "gateway rejected request (HTTP 401 Unauthorized, RPC code -32001)",
        ),
    ] {
        let gateway = Gateway::start(reply).await;
        let output = output(gateway.command().args([
            "call",
            "https://example.com/docs",
            "read_items",
            "--gateway",
            &gateway.endpoint,
        ]))
        .await;
        assert_eq!(output.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&output.stderr).contains(expected));
        assert!(!String::from_utf8_lossy(&output.stderr).contains(TOKEN));
        if matches!(reply, Reply::ToolFailure) {
            assert_json_stdout(
                &output,
                json!({"isError":true,"content":[{"type":"text","text":"synthetic tool failed"}]}),
            );
        } else {
            assert!(output.stdout.is_empty());
        }
        assert_eq!(
            gateway.state.requests.lock().unwrap().len(),
            if matches!(reply, Reply::ToolFailure) {
                2
            } else {
                1
            }
        );
        gateway.close().await;
    }
}

#[tokio::test]
async fn remote_dispatch_timeout_bounds_the_response_body_without_retry() {
    let gateway = Gateway::start(Reply::PendingBody).await;
    let output = output(gateway.command().args([
        "call",
        "https://example.com/docs",
        "read_items",
        "--gateway",
        &gateway.endpoint,
        "--mount",
        "synthetic-existing-mount",
    ]))
    .await;
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("gateway response read failed"));
    assert_eq!(gateway.state.requests.lock().unwrap().len(), 1);
    gateway.close().await;
}

#[cfg(unix)]
#[tokio::test]
async fn remote_dispatch_sigterm_interrupts_an_active_call_without_json() {
    let gateway = Gateway::start(Reply::PendingBody).await;
    let child = gateway
        .command()
        .args([
            "call",
            "https://example.com/docs",
            "read_items",
            "--gateway",
            &gateway.endpoint,
            "--mount",
            "synthetic-existing-mount",
        ])
        .spawn()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(4), gateway.state.received.notified())
        .await
        .unwrap();
    assert!(
        std::process::Command::new("/bin/kill")
            .args(["-TERM", &child.id().unwrap().to_string(),])
            .status()
            .unwrap()
            .success()
    );
    let output = tokio::time::timeout(Duration::from_secs(6), child.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(output.status.code(), Some(130));
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("reify: interrupted"));
    assert_eq!(gateway.state.requests.lock().unwrap().len(), 1);
    gateway.close().await;
}
