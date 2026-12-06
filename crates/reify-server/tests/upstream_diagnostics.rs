use axum::{
    Json, Router,
    body::{Body, to_bytes},
    routing::post,
};
use http::{HeaderMap, Request, StatusCode, Uri};
use reify_core::{
    ReifyError,
    cache::CacheKey,
    domain::{AuthContext, CompiledTool, Target, ToolKind},
    mcp::PROTOCOL_VERSION,
};
use reify_server::{AppBuilder, ReifyServer, store::CachedApp};
use serde_json::{Value, json};
use std::{
    future::Future,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tower::ServiceExt;

const BODY_MARKER: &str = "synthetic-private-upstream-body";
const HEADER_MARKER: &str = "synthetic-private-upstream-header";
const TOKEN_MARKER: &str = "synthetic-private-bearer-token";
const URL_MARKER: &str = "synthetic-private-url";
const MISSING_KEY: &str = "synthetic-private-missing-credential";

struct NoRecovery;
impl AppBuilder for NoRecovery {
    fn build(
        &self,
        _: Target,
    ) -> Pin<Box<dyn Future<Output = Result<CachedApp, ReifyError>> + Send + '_>> {
        Box::pin(async {
            Err(ReifyError::ExecutionError(
                "fixture recovery disabled".into(),
            ))
        })
    }
}

struct Fixture {
    server: ReifyServer,
    token: String,
    calls: Arc<AtomicUsize>,
    upstream: tokio::task::JoinHandle<()>,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.upstream.abort();
    }
}

struct Reply {
    body: Value,
    wire: String,
}
impl Reply {
    fn result(&self) -> &Value {
        &self.body["result"]
    }
    fn text(&self) -> &str {
        self.result()["content"][0]["text"].as_str().unwrap()
    }
    fn assert_redacted_failure(&self) {
        assert_eq!(self.result()["isError"], true, "{}", self.body);
        assert!(self.result().get("structuredContent").is_none());
        assert!(self.result()["_meta"]["io.modelcontextprotocol/serverInfo"].is_object());
        for marker in [
            BODY_MARKER,
            HEADER_MARKER,
            TOKEN_MARKER,
            URL_MARKER,
            MISSING_KEY,
        ] {
            assert!(
                !self.wire.contains(marker),
                "leaked {marker}: {}",
                self.wire
            );
        }
    }
}

async fn fixture(
    status: u16,
    mode: ToolKind,
    output_schema: Option<Value>,
    missing_auth: bool,
) -> Fixture {
    let calls = Arc::new(AtomicUsize::new(0));
    let called = Arc::clone(&calls);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "http://{}/{URL_MARKER}?token={TOKEN_MARKER}",
        listener.local_addr().unwrap()
    );
    let upstream = Router::new().route(
        &format!("/{URL_MARKER}"),
        post(move |headers: HeaderMap, uri: Uri| {
            called.fetch_add(1, Ordering::SeqCst);
            assert_eq!(headers["authorization"], format!("Bearer {TOKEN_MARKER}"));
            assert_eq!(uri.query(), Some(format!("token={TOKEN_MARKER}").as_str()));
            async move {
                (
                    StatusCode::from_u16(status).unwrap(),
                    [
                        ("x-private-upstream", HEADER_MARKER),
                        ("location", "/login/synthetic-private-url"),
                    ],
                    Json(if status == 200 {
                        json!({"id":7,"title":"Widget"})
                    } else {
                        json!({"private":BODY_MARKER,"token":TOKEN_MARKER,"url":URL_MARKER})
                    }),
                )
            }
        }),
    );
    let upstream = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
    let target = Target::new(&url, None).unwrap();
    let mut tool: CompiledTool = serde_json::from_value(json!({
        "is_mutation":true,
        "definition":{
            "name":"diagnostic_fixture", "description":"Local diagnostic fixture.",
            "inputSchema":{"type":"object","properties":{},"additionalProperties":false},
            "outputSchema":output_schema
        },
        "execution":{
            "upstream_url_template":url, "http_method":"POST",
            "query_param_mappings":{}, "body_template":null,
            "required_auth_keys":if missing_auth {vec![MISSING_KEY]} else {vec![]}
        }
    }))
    .unwrap();
    tool.execution_mode = mode;
    let server = ReifyServer::with_builder(Arc::new(NoRecovery));
    server
        .store()
        .insert(
            CacheKey::from_target(&target),
            CachedApp {
                target: target.clone(),
                tools: vec![tool],
                auth: AuthContext {
                    authorization_header: Some(format!("Bearer {TOKEN_MARKER}")),
                    ..AuthContext::default()
                },
                created_at: Instant::now(),
                ttl: Duration::from_secs(60),
                rendered_document: None,
            },
        )
        .await
        .unwrap();
    let token = server.mount(target).await.unwrap().token;
    Fixture {
        server,
        token,
        calls,
        upstream,
    }
}

impl Fixture {
    async fn call(&self, sse: bool, select: bool) -> Reply {
        let body = json!({
            "jsonrpc":"2.0", "id":"diagnostics", "method":"tools/call",
            "params":{
                "name":"diagnostic_fixture", "arguments":if select {json!({"_select":["id"]})} else {json!({})},
                "_meta":{
                    "reify/mount":self.token,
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
            .header("mcp-name", "diagnostic_fixture")
            .body(Body::from(body.to_string()))
            .unwrap();
        let response = self.server.router().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(
            response.headers()["content-type"]
                .to_str()
                .unwrap()
                .starts_with(if sse {
                    "text/event-stream"
                } else {
                    "application/json"
                })
        );
        let headers = format!("{:?}", response.headers());
        let bytes = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
        let wire = String::from_utf8(bytes.to_vec()).unwrap();
        let body = if sse {
            let mut events: Vec<Value> = wire
                .lines()
                .filter_map(|line| line.strip_prefix("data:"))
                .map(|line| serde_json::from_str(line.trim()).unwrap())
                .collect();
            let result = events.pop().expect("terminal SSE result");
            assert!(
                events.is_empty(),
                "failure or schema output must be buffered"
            );
            result
        } else {
            serde_json::from_str(&wire).unwrap()
        };
        assert_eq!(body["id"], "diagnostics");
        Reply {
            body,
            wire: headers + &wire,
        }
    }
}

async fn assert_http_diagnostic(status: u16, category: &str, mode: ToolKind) {
    let mut missing = Vec::new();
    for sse in [false, true] {
        for select in [false, true] {
            let fixture = fixture(status, mode, None, false).await;
            let reply = fixture.call(sse, select).await;
            reply.assert_redacted_failure();
            assert_eq!(
                fixture.calls.load(Ordering::SeqCst),
                1,
                "unexpected upstream replay"
            );
            if status == 302 {
                assert!(reply.text().contains("browser verification is required"));
            } else if matches!(status, 401 | 403) {
                assert!(
                    reply
                        .text()
                        .contains("authentication is missing or expired")
                );
            } else {
                assert!(reply.text().contains("HTTP error response"));
            }
            let meta = &reply.result()["_meta"];
            if mode == ToolKind::WireRpc {
                assert_eq!(meta["reify/cache"], "MISS");
                assert!(meta["reify/cacheHint"].is_object());
            }
            if meta["reify/upstream"] != json!({"httpStatus":status,"category":category}) {
                missing.push(
                    json!({"status":status,"sse":sse,"select":select,"result":reply.result()}),
                );
            }
        }
    }
    assert!(
        missing.is_empty(),
        "missing safe upstream diagnostics: {missing:?}"
    );
}

macro_rules! http_failure_test {
    ($name:ident, $status:expr, $category:expr) => {
        #[tokio::test]
        async fn $name() {
            assert_http_diagnostic($status, $category, ToolKind::WireRpc).await;
        }
    };
}
http_failure_test!(unauthorized_json_and_sse, 401, "authentication");
http_failure_test!(forbidden_json_and_sse, 403, "authentication");
http_failure_test!(rate_limited_json_and_sse, 429, "rate_limited");
http_failure_test!(not_found_json_and_sse, 404, "not_found");
http_failure_test!(gone_json_and_sse, 410, "not_found");
http_failure_test!(server_error_json_and_sse, 500, "http_error");
http_failure_test!(bridge_guidance_keeps_redirect_diagnostic, 302, "http_error");

#[tokio::test]
async fn early_execution_status_in_json_and_sse() {
    for status in [404, 410] {
        assert_http_diagnostic(status, "not_found", ToolKind::StreamSubscription).await;
    }
}

#[tokio::test]
async fn successful_schema_bound_output_has_no_failure_diagnostic() {
    for sse in [false, true] {
        for select in [false, true] {
            let fixture = fixture(
                200,
                ToolKind::WireRpc,
                Some(json!({
                    "type":"object", "required":["id","title"],
                    "properties":{"id":{"type":"integer"},"title":{"type":"string"}}
                })),
                false,
            )
            .await;
            let reply = fixture.call(sse, select).await;
            assert_eq!(fixture.calls.load(Ordering::SeqCst), 1);
            assert_eq!(reply.result()["isError"], false);
            assert_eq!(
                reply.result()["structuredContent"],
                json!({"id":7,"title":"Widget"})
            );
            assert_eq!(
                serde_json::from_str::<Value>(reply.text()).unwrap(),
                if select {
                    json!({"id":7})
                } else {
                    json!({"id":7,"title":"Widget"})
                }
            );
            assert!(reply.result()["_meta"].get("reify/upstream").is_none());
            assert_eq!(reply.result()["_meta"]["reify/cache"], "MISS");
        }
    }
}

#[tokio::test]
async fn schema_failure_at_http_200_has_no_http_failure_diagnostic() {
    for sse in [false, true] {
        for select in [false, true] {
            let fixture = fixture(
                200,
                ToolKind::WireRpc,
                Some(json!({
                    "type":"object", "required":["id"], "properties":{"id":{"type":"string"}}
                })),
                false,
            )
            .await;
            let reply = fixture.call(sse, select).await;
            reply.assert_redacted_failure();
            assert!(reply.text().contains("schema changed"));
            assert!(reply.result()["_meta"].get("reify/upstream").is_none());
            assert_eq!(fixture.calls.load(Ordering::SeqCst), 1);
        }
    }
}

#[tokio::test]
async fn execution_failure_without_http_status_has_no_http_failure_diagnostic() {
    for sse in [false, true] {
        for select in [false, true] {
            let fixture = fixture(200, ToolKind::WireRpc, None, true).await;
            let reply = fixture.call(sse, select).await;
            reply.assert_redacted_failure();
            assert!(
                reply
                    .text()
                    .contains("authentication is missing or expired")
            );
            assert!(reply.result()["_meta"].get("reify/upstream").is_none());
            assert_eq!(fixture.calls.load(Ordering::SeqCst), 0);
        }
    }
}
