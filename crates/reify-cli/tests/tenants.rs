#[path = "../../../test-support/profile_registry.rs"]
mod publisher;
use axum::http::{self, StatusCode};
use axum::{
    Json, Router, body::Body, extract::Request, middleware::Next, response::Response, routing::get,
};
use reify_bridge::{BridgeServer, HttpTransport};
use reify_cli::{
    Cli,
    commands::profiles::{self, ProfilePaths},
};
use reify_core::{
    domain::AuthContext,
    mcp::PROTOCOL_VERSION,
    tenant::{TenantId, TenantTokens},
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::PathBuf,
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::io::{AsyncBufReadExt, BufReader};

const ROOT: &str = "cli-root-bridge-secret-123456";
const A: &str = "cli-agent-a-secret-123456789";
const B: &str = "cli-agent-b-secret-123456789";
const DOMAIN: &str = "catalog.example";

struct Files(PathBuf);
impl Files {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("reify-tenants-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn command(&self) -> tokio::process::Command {
        let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_reify"));
        command
            .args([
                "--color",
                "never",
                "--chromium",
                "/missing/tenant-test-chromium",
                "--profile-dir",
            ])
            .arg(self.0.join("profiles"))
            .arg("--profile-trust")
            .arg(self.0.join("trust.json"))
            .env_remove("REIFY_PROFILE_DIR")
            .env_remove("REIFY_PROFILE_TRUST")
            .env_remove("REIFY_TENANT_TOKENS")
            .env_remove("REIFY_BRIDGE_TOKEN")
            .env_remove("REIFY_BRIDGE_ENDPOINT")
            .env_remove("OTEL_EXPORTER_OTLP_ENDPOINT")
            .env("RUST_LOG", "warn")
            .env("TOKIO_WORKER_THREADS", "2")
            .kill_on_drop(true);
        command
    }
    fn tokens(&self) -> PathBuf {
        let path = self.0.join("tokens.json");
        std::fs::write(
            &path,
            json!([{"tenant":"a","token":A},{"tenant":"b","token":B}]).to_string(),
        )
        .unwrap();
        path
    }
}
impl Drop for Files {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn launch(mut command: tokio::process::Command) -> (tokio::process::Child, String) {
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let endpoint = tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(line) = lines.next_line().await.unwrap() {
            if let Some(url) = line
                .split_whitespace()
                .find(|word| word.starts_with("http://127.0.0.1:"))
            {
                return url.to_owned();
            }
        }
        panic!("gateway exited before printing its endpoint");
    })
    .await
    .unwrap();
    (child, endpoint)
}
async fn rpc(
    client: &reqwest::Client,
    endpoint: &str,
    method: &str,
    mut params: Value,
    token: Option<&str>,
    selected: Option<&str>,
    mount: Option<&str>,
) -> (StatusCode, Value) {
    params["_meta"]["io.modelcontextprotocol/protocolVersion"] = json!(PROTOCOL_VERSION);
    params["_meta"]["io.modelcontextprotocol/clientCapabilities"] = json!({});
    let mut request = client
        .post(endpoint)
        .header("mcp-method", method)
        .header("mcp-protocol-version", PROTOCOL_VERSION)
        .header("accept", "application/json");
    if method == "tools/call" {
        request = request.header("mcp-name", params["name"].as_str().unwrap());
    }
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    if let Some(selected) = selected {
        request = request.header("x-reify-tenant", selected);
    }
    if let Some(mount) = mount {
        request = request.header("reify-mount", mount);
    }
    let response = request
        .json(&json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}))
        .send()
        .await
        .unwrap();
    (response.status(), response.json().await.unwrap())
}

#[test]
fn tenant_configuration_global_options_preserve_root_goal_parsing() {
    for option in ["--tenant-tokens", "--otlp-endpoint"] {
        let value = if option == "--tenant-tokens" {
            "/tmp/tenants.json"
        } else {
            "http://127.0.0.1:4318"
        };
        let parsed = Cli::parse_checked_from([
            "reify",
            option,
            value,
            "https://example.com",
            "serve",
            "content",
        ])
        .unwrap();
        assert!(parsed.command.is_none());
        assert_eq!(parsed.goal, ["serve", "content"]);
    }
    let parsed =
        Cli::parse_checked_from(["reify", "serve", "--tenant-tokens", "/tmp/tenants.json"])
            .unwrap();
    assert_eq!(
        parsed.tenant_tokens.unwrap(),
        PathBuf::from("/tmp/tenants.json")
    );
}

#[tokio::test]
async fn malformed_or_oversized_token_files_fail_before_listening_without_echoing_secrets() {
    let files = Files::new();
    let path = files.0.join("bad.json");
    for bytes in [
        format!(r#"[{{"tenant":"a","token":"{A}"}},{{"tenant":"a","token":"{B}"}}]"#),
        format!("{A}{}", " ".repeat(65_537)),
    ] {
        std::fs::write(&path, bytes).unwrap();
        let output = files
            .command()
            .arg("--tenant-tokens")
            .arg(&path)
            .args(["serve", "--port", "0"])
            .output()
            .await
            .unwrap();
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(!stderr.contains(A));
        assert!(!stderr.contains(B));
        assert!(!stderr.contains("panicked"));
    }
}

#[tokio::test]
async fn real_cli_gateway_bridge_proxy_and_fresh_probe_keep_the_same_tenant_identity() {
    let files = Files::new();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let upstream = Router::new().route("/v1/search", get(|headers: http::HeaderMap| async move {
        assert!(!headers.contains_key("x-reify-tenant"));
        Json(json!({"cookie":headers.get("cookie").and_then(|value| value.to_str().ok()),"authorization":headers.get("authorization").and_then(|value| value.to_str().ok())}))
    }));
    let upstream_task = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
    let paths = ProfilePaths::discover(
        Some(files.0.join("profiles")),
        Some(files.0.join("trust.json")),
    )
    .unwrap();
    std::fs::write(
        &paths.trust_file,
        publisher::trust_json(&[DOMAIN], &[&origin]).to_string(),
    )
    .unwrap();
    let now = chrono::Utc::now();
    let payload = publisher::payload(DOMAIN, &origin, now);
    profiles::install(&paths, DOMAIN, &publisher::sign(&payload), now).unwrap();
    let mut tokens = TenantTokens::default();
    tokens
        .insert(TenantId::new("a").unwrap(), A.into())
        .unwrap();
    tokens
        .insert(TenantId::new("b").unwrap(), B.into())
        .unwrap();
    let bridge = BridgeServer::with_transport(Arc::new(HttpTransport::new().unwrap()), ROOT.into())
        .unwrap()
        .with_tenant_tokens(tokens)
        .unwrap();
    for (name, cookie) in [
        ("a", "a-private"),
        ("b", "b-private"),
        ("default", "root-private"),
    ] {
        let store = bridge.store().for_tenant(TenantId::new(name).unwrap());
        for url in [&origin, "https://catalog.example"] {
            store
                .insert_origin(
                    &url.parse().unwrap(),
                    AuthContext {
                        cookies: HashMap::from([("session".into(), cookie.into())]),
                        authorization_header: Some(format!("Bearer {cookie}")),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
        }
    }
    let accesses = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let observed = accesses.clone();
    let router = bridge.router().layer(axum::middleware::from_fn(
        move |request: Request<Body>, next: Next| {
            let observed = observed.clone();
            async move {
                if request.uri().path() == "/session/auth" {
                    observed.lock().unwrap().push((
                        request.headers()["authorization"].to_str().unwrap().into(),
                        request.headers()["x-reify-tenant"].to_str().unwrap().into(),
                    ));
                }
                let response: Response = next.run(request).await;
                response
            }
        },
    ));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let bridge_endpoint = format!("http://{}/", listener.local_addr().unwrap());
    let bridge_task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let mut command = files.command();
    command
        .env("REIFY_TENANT_TOKENS", files.tokens())
        .env("REIFY_BRIDGE_TOKEN", ROOT)
        .env("REIFY_BRIDGE_ENDPOINT", &bridge_endpoint)
        .args(["serve", "--port", "0"]);
    let (mut child, endpoint) = launch(command).await;
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    assert_eq!(
        rpc(
            &client,
            &endpoint,
            "tools/list",
            json!({}),
            None,
            None,
            None
        )
        .await
        .0,
        StatusCode::UNAUTHORIZED
    );
    let mut mounts = Vec::new();
    for token in [A, B] {
        let (status, body) = rpc(
            &client,
            &endpoint,
            "tools/call",
            json!({"name":"reify","arguments":{"url":"https://catalog.example"}}),
            Some(token),
            None,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["result"]["isError"], false, "{body}");
        mounts.push(
            body["result"]["structuredContent"]["mount"]
                .as_str()
                .unwrap()
                .to_owned(),
        );
    }
    assert_ne!(mounts[0], mounts[1]);
    for (index, token, name) in [(0, A, "a"), (1, B, "b"), (0, A, "a"), (1, B, "b")] {
        let (_, body) = rpc(
            &client,
            &endpoint,
            "tools/call",
            json!({"name":"search_items","arguments":{"q":"fixture"}}),
            Some(token),
            Some(name),
            Some(&mounts[index]),
        )
        .await;
        assert_eq!(body["result"]["isError"], false, "{body}");
        let value: Value =
            serde_json::from_str(body["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(value["cookie"], format!("session={name}-private"));
        assert_eq!(value["authorization"], format!("Bearer {name}-private"));
    }
    assert_eq!(
        rpc(
            &client,
            &endpoint,
            "tools/list",
            json!({}),
            Some(B),
            None,
            Some(&mounts[0])
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        rpc(
            &client,
            &endpoint,
            "tools/list",
            json!({}),
            Some(A),
            Some("b"),
            Some(&mounts[1])
        )
        .await
        .0,
        StatusCode::UNAUTHORIZED
    );
    bridge
        .store()
        .for_tenant(TenantId::new("a").unwrap())
        .remove_origin(&origin.parse().unwrap())
        .await;
    let (_, body) = rpc(
        &client,
        &endpoint,
        "tools/call",
        json!({"name":"search_items","arguments":{"q":"fixture"}}),
        Some(A),
        None,
        Some(&mounts[0]),
    )
    .await;
    let value: Value =
        serde_json::from_str(body["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert!(value["cookie"].is_null());
    assert!(value["authorization"].is_null());
    for token in [A, B] {
        let (_, body) = rpc(
            &client,
            &endpoint,
            "tools/call",
            json!({"name":"reify","arguments":{"url":"https://catalog.example","fresh":true}}),
            Some(token),
            None,
            None,
        )
        .await;
        assert_eq!(body["result"]["isError"], true); // The fixture Chromium path is intentionally absent.
    }
    let records = accesses.lock().unwrap().clone();
    assert_eq!(records.len(), 7);
    for (token, namespace) in records {
        let expected = match namespace.as_str() {
            "a" => A,
            "b" => B,
            _ => panic!("unexpected tenant at companion"),
        };
        assert_eq!(token, format!("Bearer {expected}"));
        assert!(!token.contains(ROOT));
    }
    child.kill().await.unwrap();
    let _ = child.wait().await;
    // A header-routed named tenant without a provisioned companion token must
    // fail before sending the ambient default secret to any companion endpoint.
    let mut command = files.command();
    command
        .env("REIFY_BRIDGE_TOKEN", ROOT)
        .env("REIFY_BRIDGE_ENDPOINT", &bridge_endpoint)
        .args(["serve", "--port", "0"]);
    let (mut child, endpoint) = launch(command).await;
    let (_, body) = rpc(
        &client,
        &endpoint,
        "tools/call",
        json!({"name":"reify","arguments":{"url":"https://catalog.example"}}),
        None,
        Some("unprovisioned"),
        None,
    )
    .await;
    assert_eq!(body["result"]["isError"], false);
    let mount = body["result"]["structuredContent"]["mount"]
        .as_str()
        .unwrap();
    let (_, body) = rpc(
        &client,
        &endpoint,
        "tools/call",
        json!({"name":"search_items","arguments":{"q":"fixture"}}),
        None,
        Some("unprovisioned"),
        Some(mount),
    )
    .await;
    assert_eq!(body["result"]["isError"], true);
    let (_, body) = rpc(
        &client,
        &endpoint,
        "tools/call",
        json!({"name":"reify","arguments":{"url":"https://catalog.example","fresh":true}}),
        None,
        Some("unprovisioned"),
        None,
    )
    .await;
    assert_eq!(body["result"]["isError"], true);
    assert_eq!(accesses.lock().unwrap().len(), 7);
    child.kill().await.unwrap();
    let _ = child.wait().await;
    upstream_task.abort();
    bridge_task.abort();
    let _ = tokio::join!(upstream_task, bridge_task);
}
