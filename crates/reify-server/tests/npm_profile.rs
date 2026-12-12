use axum::{
    Json, Router,
    body::{Body, Bytes, to_bytes},
    extract::State,
};
use http::{HeaderMap, Method, Request, StatusCode, Uri};
use reify_core::{
    cache::CacheKey,
    domain::{AuthContext, CompiledTool, Target},
    mcp::PROTOCOL_VERSION,
    profiles,
};
use reify_server::{ReifyServer, store::CachedApp};
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{sync::oneshot, task::JoinHandle};
use tower::ServiceExt;

const GOAL: &str = "get package version manifest";

fn profile_server() -> ReifyServer {
    ReifyServer::new(
        Arc::new(reify_probe::ProbeEngine::with_chromium(
            "/missing/npm-profile-test-chromium",
        )),
        Arc::new(reify_synth::SynthEngine::new()),
    )
}

fn manifest_tool() -> CompiledTool {
    let profile = profiles::lookup_str("https://npmjs.com", Some(GOAL)).unwrap();
    let mut tools = profiles::compile_tools(profile, Some(GOAL))
        .unwrap()
        .unwrap();
    assert_eq!(tools.len(), 1);
    let tool = tools.pop().unwrap();
    assert_eq!(tool.definition.name, "get_package_version");
    assert!(
        tool.definition
            .metadata
            .as_ref()
            .unwrap()
            .tags
            .iter()
            .any(|tag| tag == "prewarmed")
    );
    tool
}

struct UpstreamCall {
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
}

type UpstreamState = (Arc<Mutex<Vec<UpstreamCall>>>, StatusCode, Value);

struct Fixture {
    server: ReifyServer,
    token: String,
    tool_name: String,
    calls: Arc<Mutex<Vec<UpstreamCall>>>,
    shutdown: Option<oneshot::Sender<()>>,
    upstream: JoinHandle<()>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.upstream.abort();
    }
}

impl Fixture {
    async fn new(status: StatusCode, payload: Value) -> Self {
        Self::with_tool(manifest_tool(), status, payload).await
    }

    async fn with_tool(embedded: CompiledTool, status: StatusCode, payload: Value) -> Self {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        // Record every path so a metadata or search fallback cannot pass unnoticed.
        let router = Router::new()
            .fallback(
                |State((calls, status, payload)): State<UpstreamState>,
                 method: Method,
                 uri: Uri,
                 headers: HeaderMap,
                 body: Bytes| async move {
                    calls.lock().unwrap().push(UpstreamCall {
                        method,
                        uri,
                        headers,
                        body,
                    });
                    (status, [("cache-control", "no-store")], Json(payload))
                },
            )
            .with_state((Arc::clone(&calls), status, payload));

        let mut tool = embedded.clone();
        let path = tool
            .execution
            .upstream_url_template
            .strip_prefix("https://registry.npmjs.org")
            .unwrap();
        assert!(matches!(path, "/{package}" | "/{package}/{version}"));
        // A redirected test copy needs ordinary preparation instead of immutable profile reuse.
        tool.execution.upstream_url_template = format!("{origin}{path}");
        let metadata = tool.definition.metadata.as_mut().unwrap();
        metadata.tags.retain(|tag| tag != "prewarmed");
        assert!(!metadata.tags.iter().any(|tag| tag == "prewarmed"));
        let mut restored = tool.clone();
        restored.execution.upstream_url_template = embedded.execution.upstream_url_template.clone();
        restored.definition.metadata.as_mut().unwrap().tags =
            embedded.definition.metadata.as_ref().unwrap().tags.clone();
        assert_eq!(restored, embedded);
        let target = Target::new(&origin, Some(GOAL.into())).unwrap();
        let server = profile_server();
        server
            .store()
            .insert(
                CacheKey::from_target(&target),
                CachedApp {
                    target: target.clone(),
                    tools: vec![tool],
                    auth: AuthContext::default(),
                    created_at: Instant::now(),
                    ttl: Duration::from_secs(60),
                    rendered_document: None,
                },
            )
            .await
            .unwrap();
        let mounted = server.mount(target).await.unwrap();
        assert!(mounted.cache_hit);
        let (shutdown, receiver) = oneshot::channel();
        let upstream = tokio::spawn(async move {
            axum::serve(listener, router)
                .with_graceful_shutdown(async move {
                    let _ = receiver.await;
                })
                .await
                .unwrap();
        });
        Self {
            server,
            token: mounted.token,
            tool_name: embedded.definition.name,
            calls,
            shutdown: Some(shutdown),
            upstream,
        }
    }

    async fn call(&self, arguments: Value) -> Value {
        let (status, response) =
            mcp_call(&self.server, &self.token, &self.tool_name, arguments, false).await;
        assert_eq!(status, StatusCode::OK);
        assert!(response["result"].is_object(), "{response}");
        response["result"].clone()
    }

    fn assert_paths(&self, expected: &[&str]) {
        let calls = self.calls.lock().unwrap();
        assert_eq!(
            calls
                .iter()
                .map(|call| call.uri.path_and_query().unwrap().as_str())
                .collect::<Vec<_>>(),
            expected
        );
        for call in calls.iter() {
            assert_eq!(call.method, Method::GET);
            assert!(call.body.is_empty());
            assert!(!call.headers.get("accept").is_some_and(|accept| {
                accept
                    .as_bytes()
                    .windows(b"application/vnd.npm.install-v1+json".len())
                    .any(|value| value == b"application/vnd.npm.install-v1+json")
            }));
        }
    }

    async fn shutdown(mut self) {
        let _ = self.shutdown.take().unwrap().send(());
        tokio::time::timeout(Duration::from_secs(5), &mut self.upstream)
            .await
            .unwrap()
            .unwrap();
    }
}

async fn mcp_call(
    server: &ReifyServer,
    token: &str,
    name: &str,
    arguments: Value,
    sse: bool,
) -> (StatusCode, Value) {
    let body = json!({
        "jsonrpc":"2.0", "id":1, "method":"tools/call",
        "params":{
            "name":name, "arguments":arguments,
            "_meta":{
                "reify/mount":token,
                "io.modelcontextprotocol/protocolVersion":PROTOCOL_VERSION,
                "io.modelcontextprotocol/clientCapabilities":{}
            }
        }
    });
    let request = Request::post("/mcp")
        .header("content-type", "application/json")
        .header(
            "accept",
            if sse {
                "text/event-stream"
            } else {
                "application/json"
            },
        )
        .header("mcp-protocol-version", PROTOCOL_VERSION)
        .header("mcp-method", "tools/call")
        .header("mcp-name", name)
        .body(Body::from(body.to_string()))
        .unwrap();
    tokio::time::timeout(Duration::from_secs(25), async {
        let response = server.router().oneshot(request).await.unwrap();
        let status = response.status();
        let event_stream = response.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/event-stream");
        let bytes = to_bytes(response.into_body(), 5 * 1024 * 1024)
            .await
            .unwrap();
        let response = if event_stream {
            assert!(sse);
            let wire = std::str::from_utf8(&bytes).unwrap();
            assert_eq!(wire.matches("event: message").count(), 1);
            serde_json::from_str(
                wire.lines()
                    .find_map(|line| line.strip_prefix("data: "))
                    .unwrap(),
            )
            .unwrap()
        } else {
            serde_json::from_slice(&bytes).unwrap()
        };
        (status, response)
    })
    .await
    .unwrap()
}

fn json_content(result: &Value) -> Value {
    serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap()
}

#[tokio::test]
async fn npm_version_profile_mounts_without_chromium_and_encodes_path_segments() {
    let server = profile_server();
    let target = Target::new("https://npmjs.com", Some(GOAL.into())).unwrap();
    let mounted = server.mount(target).await.unwrap();
    assert_eq!(mounted.app.tools.len(), 1);
    assert_eq!(mounted.app.tools[0].definition.name, "get_package_version");
    assert!(
        mounted.app.tools[0]
            .definition
            .metadata
            .as_ref()
            .unwrap()
            .tags
            .iter()
            .any(|tag| tag == "prewarmed")
    );
    let prepared = server
        .store()
        .prepared(&mounted.key)
        .await
        .unwrap()
        .unwrap();
    let renderer = prepared.renderer(0).unwrap();
    for (arguments, path) in [
        (json!({"package":"react"}), "/react/latest"),
        (
            json!({"package":"react", "version":"19.0.0"}),
            "/react/19.0.0",
        ),
        (json!({"package":"react", "version":"next"}), "/react/next"),
        (
            json!({"package":"@scope/widget"}),
            "/@scope%2Fwidget/latest",
        ),
        (
            json!({"package":"@scope/widget", "version":"beta"}),
            "/@scope%2Fwidget/beta",
        ),
        (
            json!({"package":"@scope/widget", "version":"next/preview?x=1#tag"}),
            "/@scope%2Fwidget/next%2Fpreview%3Fx=1%23tag",
        ),
    ] {
        let request = renderer.render(&arguments).unwrap();
        assert_eq!(request.method, "GET");
        assert_eq!(
            request.url.as_str(),
            format!("https://registry.npmjs.org{path}")
        );
        assert_eq!(request.url.path_segments().unwrap().count(), 2);
        assert!(request.body.is_none());
    }
    for arguments in [
        json!({}),
        json!({"package":"react", "version":19}),
        json!({"package":"react", "version":""}),
        json!({"package":"react", "version":".."}),
    ] {
        assert!(renderer.render(&arguments).is_err(), "{arguments}");
    }
}

#[tokio::test]
async fn npm_version_mcp_fetches_only_the_requested_manifest() {
    for (package, selector, path) in [
        ("react", None, "/react/latest"),
        ("react", Some("19.0.0"), "/react/19.0.0"),
        ("react", Some("next"), "/react/next"),
        ("@scope/widget", None, "/@scope%2Fwidget/latest"),
        ("@scope/widget", Some("beta"), "/@scope%2Fwidget/beta"),
    ] {
        let payload = json!({
            "name":package, "version":"19.0.0", "description":"Fixture package.",
            "dist":{"tarball":"https://example.invalid/package.tgz"}
        });
        let fixture = Fixture::new(StatusCode::OK, payload.clone()).await;
        let mut arguments = json!({"package":package});
        if let Some(selector) = selector {
            arguments["version"] = json!(selector);
        }
        let full = fixture.call(arguments.clone()).await;
        assert_eq!(full["isError"], false, "{full}");
        assert_eq!(json_content(&full), payload);
        arguments["_select"] = json!(["name", "version", "description"]);
        let projected = fixture.call(arguments).await;
        assert_eq!(projected["isError"], false, "{projected}");
        assert_eq!(
            json_content(&projected),
            json!({
                "name":package, "version":"19.0.0", "description":"Fixture package."
            })
        );
        // Both calls reach the no-store upstream, including the projected call.
        fixture.assert_paths(&[path, path]);
        fixture.shutdown().await;
    }
}

#[tokio::test]
async fn npm_version_mcp_preserves_an_absent_description() {
    let payload = json!({"name":"fixture", "version":"1.0.0"});
    let fixture = Fixture::new(StatusCode::OK, payload.clone()).await;
    for arguments in [
        json!({"package":"fixture"}),
        json!({"package":"fixture", "version":"1.0.0", "_select":["name","version","description"]}),
    ] {
        let result = fixture.call(arguments).await;
        assert_eq!(result["isError"], false, "{result}");
        assert_eq!(json_content(&result), payload);
        assert!(json_content(&result).get("description").is_none());
    }
    fixture.assert_paths(&["/fixture/latest", "/fixture/1.0.0"]);
    fixture.shutdown().await;
}

#[tokio::test]
async fn npm_version_mcp_retains_non_success_as_a_tool_error_without_fallback() {
    let fixture = Fixture::new(
        StatusCode::BAD_REQUEST,
        json!({"error":"Invalid selector."}),
    )
    .await;
    let result = fixture
        .call(json!({"package":"react", "version":"invalid"}))
        .await;
    assert_eq!(result["isError"], true, "{result}");
    assert!(
        result["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Upstream HTTP error response")
    );
    assert!(result.get("structuredContent").is_none());
    fixture.assert_paths(&["/react/invalid"]);
    fixture.shutdown().await;
}

#[tokio::test]
async fn npm_version_mcp_enforces_the_response_cap_before_projection_without_fallback() {
    let payload =
        json!({"name":"react", "version":"19.0.0", "description":"x".repeat(4 * 1024 * 1024)});
    assert!(serde_json::to_vec(&payload).unwrap().len() > 4 * 1024 * 1024);
    let fixture = Fixture::new(StatusCode::OK, payload).await;
    let result = fixture
        .call(json!({"package":"react", "_select":["name","version"]}))
        .await;
    assert_eq!(result["isError"], true, "{result}");
    assert!(
        result["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("upstream response exceeds 4 MiB")
    );
    assert!(result.get("structuredContent").is_none());
    fixture.assert_paths(&["/react/latest"]);
    fixture.shutdown().await;
}

#[tokio::test]
async fn npm_full_metadata_and_other_plans_keep_full_document_fields() {
    let profile = profiles::lookup_str("https://npmjs.com", None).unwrap();
    let tool = profiles::compile_tools(profile, None)
        .unwrap()
        .unwrap()
        .into_iter()
        .find(|tool| tool.definition.name == "get_package")
        .unwrap();
    let payload = json!({
        "name":"fixture", "description":"Package metadata.",
        "dist-tags":{"latest":"1.0.0", "next":"2.0.0-rc.1"},
        "versions":{"1.0.0":{"name":"fixture", "version":"1.0.0"}},
        "time":{"modified":"2026-12-12T00:00:00Z"}, "readme":"Full readme."
    });
    let fixture = Fixture::with_tool(tool, StatusCode::OK, payload.clone()).await;
    for (arguments, expected) in [
        (json!({"package":"fixture"}), payload.clone()),
        (
            json!({"package":"fixture", "_select":["name","versions","readme"]}),
            json!({"name":"fixture", "versions":payload["versions"], "readme":"Full readme."}),
        ),
        (
            json!({"package":"fixture", "_select":["name","dist-tags.latest","description"]}),
            json!({"name":"fixture", "dist-tags":{"latest":"1.0.0"}, "description":"Package metadata."}),
        ),
    ] {
        let result = fixture.call(arguments).await;
        assert_eq!(result["isError"], false, "{result}");
        assert_eq!(json_content(&result), expected);
    }
    // The redirected plan is not the embedded plan, so all calls use the full document.
    fixture.assert_paths(&["/fixture", "/fixture", "/fixture"]);
    fixture.shutdown().await;
}

#[tokio::test]
async fn npm_metadata_schema_errors_are_equivalent_for_json_and_sse() {
    let server = profile_server();
    let mounted = server
        .mount(Target::new("https://npmjs.com", None).unwrap())
        .await
        .unwrap();
    for mut arguments in [
        json!({}),
        json!({"package":42}),
        json!({"package":"react", "version":"1.2.3"}),
    ] {
        arguments["_select"] = json!(["name", "description", "dist-tags.latest"]);
        let json = mcp_call(
            &server,
            &mounted.token,
            "get_package",
            arguments.clone(),
            false,
        )
        .await;
        let sse = mcp_call(&server, &mounted.token, "get_package", arguments, true).await;
        assert_eq!(json, sse);
        assert_eq!(json.0, StatusCode::BAD_REQUEST);
        assert_eq!(json.1["error"]["code"], -32602);
    }
}

#[tokio::test]
#[ignore = "requires public npm registry access"]
async fn live_npm_metadata_json_and_sse_are_equivalent_and_full_metadata_stays_capped() {
    let server = profile_server();
    let mounted = server
        .mount(Target::new("https://npmjs.com", None).unwrap())
        .await
        .unwrap();
    for package in ["react", "@types/react"] {
        let arguments = json!({"package":package, "_select":["name","description","dist-tags"]});
        let json = mcp_call(
            &server,
            &mounted.token,
            "get_package",
            arguments.clone(),
            false,
        )
        .await;
        let sse = mcp_call(&server, &mounted.token, "get_package", arguments, true).await;
        assert_eq!(json.0, StatusCode::OK);
        assert_eq!(sse.0, StatusCode::OK);
        assert_eq!(json.1["result"]["isError"], false);
        assert_eq!(sse.1["result"]["isError"], false);
        let content = json_content(&json.1["result"]);
        assert_eq!(content, json_content(&sse.1["result"]));
        assert_eq!(content["name"], package);
        assert!(
            content["description"]
                .as_str()
                .is_some_and(|text| !text.is_empty())
        );
        assert!(
            content["dist-tags"]["latest"]
                .as_str()
                .is_some_and(|tag| !tag.is_empty())
        );
        assert!(content["dist-tags"].as_object().unwrap().len() > 1);
        assert_eq!(json.1["result"]["_meta"]["reify/cacheHint"]["ttlMs"], 0);
    }
    for arguments in [
        json!({"package":"react"}),
        json!({"package":"react", "_select":["name","versions"]}),
    ] {
        for sse in [false, true] {
            let response = mcp_call(
                &server,
                &mounted.token,
                "get_package",
                arguments.clone(),
                sse,
            )
            .await;
            assert_eq!(response.0, StatusCode::OK);
            assert_eq!(response.1["result"]["isError"], true);
            assert!(
                response.1["result"]["content"][0]["text"]
                    .as_str()
                    .unwrap()
                    .contains("upstream response exceeds 4 MiB")
            );
        }
    }
}
