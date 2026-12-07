use axum::{
    Json, Router,
    body::{Body, Bytes, to_bytes},
    extract::State,
    response::IntoResponse,
    routing::any,
};
use http::{HeaderMap, Method, Request, StatusCode, Uri};
use reify_core::{
    ReifyError,
    domain::{AuthContext, Target},
    mcp::PROTOCOL_VERSION,
    tenant::TenantContext,
};
use reify_server::{AppBuilder, ReifyServer, store::CachedApp};
use serde_json::{Value, json};
use std::{
    future::Future,
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tower::ServiceExt;

struct Builder {
    name: String,
    required: bool,
    mutation: bool,
    missing_auth: bool,
    builds: AtomicUsize,
    built: tokio::sync::Notify,
}
impl Default for Builder {
    fn default() -> Self {
        Self {
            name: "fixture_operation".into(),
            required: true,
            mutation: false,
            missing_auth: false,
            builds: AtomicUsize::new(0),
            built: tokio::sync::Notify::new(),
        }
    }
}
impl Builder {
    fn compile(&self, target: Target, tenant: &str) -> Result<CachedApp, ReifyError> {
        self.builds.fetch_add(1, Ordering::SeqCst);
        self.built.notify_one();
        let tool = serde_json::from_value(json!({
            "is_mutation":self.mutation,
            "definition":{
                "name":self.name,"description":"Controlled client dispatch fixture.",
                "inputSchema":{
                    "type":"object", "properties":{"query":{"type":"string","minLength":1}},
                    "required":if self.required {vec!["query"]} else {vec![]},
                    "additionalProperties":false
                },
                "outputSchema":{
                    "type":"object", "required":["id","label"], "additionalProperties":false,
                    "properties":{"id":{"type":"integer"},"label":{"type":"string"}}
                }
            },
            "execution":{
                "upstream_url_template":target.url.as_str(),
                "http_method":if self.mutation {"POST"} else {"GET"},
                "query_param_mappings":{"query":"q"}, "body_template":null,
                "required_auth_keys":vec![if self.missing_auth {"synthetic-missing-key"} else {"authorization"}]
            }
        }))?;
        Ok(CachedApp {
            target,
            tools: vec![tool],
            auth: AuthContext {
                authorization_header: Some(format!("Bearer synthetic-upstream-{tenant}")),
                ..AuthContext::default()
            },
            created_at: Instant::now(),
            ttl: Duration::from_secs(60),
            rendered_document: None,
        })
    }
}
impl AppBuilder for Builder {
    fn build(
        &self,
        target: Target,
    ) -> Pin<Box<dyn Future<Output = Result<CachedApp, ReifyError>> + Send + '_>> {
        Box::pin(async move { self.compile(target, "default") })
    }
    fn build_for_tenant(
        &self,
        tenant: TenantContext,
        target: Target,
        _: bool,
        _: Option<reify_server::ReifyTelemetry>,
    ) -> Pin<Box<dyn Future<Output = Result<CachedApp, ReifyError>> + Send + '_>> {
        Box::pin(async move { self.compile(target, tenant.namespace().as_str()) })
    }
}

struct Record {
    uri: Uri,
    method: Method,
    headers: HeaderMap,
    body: Bytes,
}
struct Upstream {
    calls: Mutex<Vec<Record>>,
    status: AtomicUsize,
    bad_output: AtomicBool,
}
struct Fixture {
    server: ReifyServer,
    builder: Arc<Builder>,
    upstream: Arc<Upstream>,
    task: tokio::task::JoinHandle<()>,
    base: String,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl Fixture {
    async fn new(builder: Builder) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let upstream = Arc::new(Upstream {
            calls: Mutex::new(Vec::new()),
            status: AtomicUsize::new(200),
            bad_output: AtomicBool::new(false),
        });
        let router = Router::new()
            .fallback(any(
                |State(state): State<Arc<Upstream>>,
                 uri: Uri,
                 method: Method,
                 headers: HeaderMap,
                 body: Bytes| async move {
                    let label = uri.path().to_owned();
                    state.calls.lock().unwrap().push(Record {
                        uri,
                        method,
                        headers,
                        body,
                    });
                    let status =
                        StatusCode::from_u16(state.status.load(Ordering::SeqCst) as u16).unwrap();
                    let payload = if !status.is_success() || state.bad_output.load(Ordering::SeqCst)
                    {
                        json!({"private":"synthetic-private-response"})
                    } else {
                        json!({"id":27,"label":label})
                    };
                    (
                        status,
                        [
                            ("cache-control", "no-store"),
                            ("x-private", "synthetic-private-header"),
                        ],
                        Json(payload),
                    )
                        .into_response()
                },
            ))
            .with_state(upstream.clone());
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let builder = Arc::new(builder);
        Self {
            server: ReifyServer::with_builder(builder.clone()),
            builder,
            upstream,
            task,
            base,
        }
    }
    fn count(&self) -> usize {
        self.upstream.calls.lock().unwrap().len()
    }
    async fn mount(&self, path: &str) -> Value {
        let reply = send(
            &self.server,
            "tools/call",
            json!({"name":"reify","arguments":{"url":format!("{}{path}",self.base),"goal":path}}),
            false,
            &[],
        )
        .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        assert_eq!(reply.body["result"]["isError"], false, "{}", reply.body);
        reply.body["result"]["structuredContent"].clone()
    }
    async fn dispatch(&self, token: &str, arguments: Value, sse: bool) -> Reply {
        send(&self.server,"tools/call",json!({"name":"reify_call","arguments":{"mount":token,"tool":self.builder.name,"arguments":arguments}}),sse,&[]).await
    }
}
struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    body: Value,
    notifications: Vec<Value>,
    wire: String,
}
async fn send(
    server: &ReifyServer,
    method: &str,
    mut params: Value,
    sse: bool,
    headers: &[(&str, &str)],
) -> Reply {
    params["_meta"]["io.modelcontextprotocol/protocolVersion"] = json!(PROTOCOL_VERSION);
    params["_meta"]["io.modelcontextprotocol/clientCapabilities"] = json!({});
    let mut request = Request::post("/mcp")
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
        .header("mcp-method", method);
    if let Some(name) = params["name"].as_str().filter(|_| {
        !headers
            .iter()
            .any(|(key, _)| key.eq_ignore_ascii_case("mcp-name"))
    }) {
        request = request.header("mcp-name", name);
    }
    for (key, value) in headers {
        request = request.header(*key, *value);
    }
    let response = tokio::time::timeout(
        Duration::from_secs(5),
        server.router().oneshot(
            request
                .body(Body::from(
                    json!({"jsonrpc":"2.0","id":"dispatch","method":method,"params":params})
                        .to_string(),
                ))
                .unwrap(),
        ),
    )
    .await
    .unwrap()
    .unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = tokio::time::timeout(
        Duration::from_secs(5),
        to_bytes(response.into_body(), 1024 * 1024),
    )
    .await
    .unwrap()
    .unwrap();
    let wire = String::from_utf8(bytes.to_vec()).unwrap();
    let mut notifications: Vec<Value> = wire
        .lines()
        .filter_map(|line| line.strip_prefix("data:"))
        .map(|line| serde_json::from_str(line.trim()).unwrap())
        .collect();
    let body = if headers["content-type"]
        .to_str()
        .unwrap()
        .starts_with("text/event-stream")
    {
        notifications.pop().expect("terminal result")
    } else {
        serde_json::from_str(&wire).unwrap()
    };
    Reply {
        status,
        headers,
        body,
        notifications,
        wire,
    }
}

#[tokio::test]
async fn always_advertises_bootstrap_then_dispatch_before_mounting() {
    let fixture = Fixture::new(Builder::default()).await;
    let reply = send(&fixture.server, "tools/list", json!({}), false, &[]).await;
    let names: Vec<_> = reply.body["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["reify", "reify_call"]);
}

#[tokio::test]
async fn dispatches_useful_json_and_sse_without_routing_headers() {
    let fixture = Fixture::new(Builder::default()).await;
    let mounted = fixture.mount("/alpha").await;
    for sse in [false, true] {
        let reply = fixture
            .dispatch(
                mounted["mount"].as_str().unwrap(),
                json!({"query":"widgets"}),
                sse,
            )
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        assert_eq!(reply.body["result"]["isError"], false, "{}", reply.body);
        assert_eq!(
            reply.body["result"]["structuredContent"],
            json!({"id":27,"label":"/alpha"})
        );
    }
    assert_eq!(fixture.count(), 2);
}

fn token(mounted: &Value) -> &str {
    mounted["mount"].as_str().unwrap()
}
fn content(reply: &Reply) -> Value {
    serde_json::from_str(reply.body["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
}
fn assert_rejected(reply: &Reply) {
    assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{}", reply.body);
    assert_eq!(reply.body["error"]["code"], -32602, "{}", reply.body);
}

#[tokio::test]
async fn advertised_contract_is_strict_generic_and_not_read_only() {
    let fixture = Fixture::new(Builder::default()).await;
    let reply = send(&fixture.server, "tools/list", json!({}), false, &[]).await;
    let dispatch = &reply.body["result"]["tools"][1];
    assert_eq!(dispatch["name"], "reify_call");
    assert!(dispatch.get("outputSchema").is_none());
    assert_ne!(dispatch["annotations"]["readOnlyHint"], true);
    assert_eq!(
        dispatch["inputSchema"],
        json!({
            "type":"object", "required":["mount","tool"], "additionalProperties":false,
            "properties":{
                "mount":{"type":"string","minLength":1},
                "tool":{"type":"string","minLength":1},
                "arguments":{"type":"object","default":{}}
            }
        })
    );
    let validator = jsonschema::validator_for(&dispatch["inputSchema"]).unwrap();
    assert!(validator.is_valid(&json!({"mount":"token","tool":"name"})));
    assert!(
        validator.is_valid(&json!({"mount":"token","tool":"name","arguments":{"anything":true}}))
    );
    for invalid in [
        json!({}),
        json!({"mount":"","tool":"name"}),
        json!({"mount":"token","tool":""}),
        json!({"mount":7,"tool":"name"}),
        json!({"mount":"token","tool":"name","arguments":null}),
        json!({"mount":"token","tool":"name","extra":1}),
    ] {
        assert!(!validator.is_valid(&invalid), "{invalid}");
    }
    assert_eq!(fixture.count(), 0);
}

#[tokio::test]
async fn bootstrap_retains_token_primary_and_full_schema_and_lists_builtins_first() {
    let fixture = Fixture::new(Builder::default()).await;
    let reply=send(&fixture.server,"tools/call",json!({"name":"reify","arguments":{"url":format!("{}/alpha",fixture.base),"goal":"/alpha"}}),false,&[]).await;
    let mounted = &reply.body["result"]["structuredContent"];
    assert!(!token(mounted).is_empty());
    assert_eq!(mounted["primaryToolName"], fixture.builder.name);
    assert_eq!(mounted["tools"].as_array().unwrap().len(), 1);
    assert_eq!(
        mounted["tools"][0]["inputSchema"]["required"],
        json!(["query"])
    );
    assert_eq!(
        mounted["tools"][0]["outputSchema"]["required"],
        json!(["id", "label"])
    );
    assert!(
        reply.body["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("reify_call")
    );
    let listing = send(
        &fixture.server,
        "tools/list",
        json!({"_meta":{"reify/mount":token(mounted)}}),
        false,
        &[],
    )
    .await;
    let tools = listing.body["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 3);
    assert_eq!(tools[0]["name"], "reify");
    assert_eq!(tools[1]["name"], "reify_call");
    assert_eq!(tools[2], mounted["tools"][0]);
    assert_eq!(fixture.count(), 0);
}

#[tokio::test]
async fn rejects_outer_types_unknown_fields_and_nested_schema_before_upstream() {
    let fixture = Fixture::new(Builder::default()).await;
    let mounted = fixture.mount("/alpha").await;
    let mount = token(&mounted);
    for sse in [false, true] {
        for arguments in [
            Value::Null,
            json!([]),
            json!(1),
            json!(true),
            json!("arguments"),
            json!({}),
            json!({"mount":mount}),
            json!({"tool":"fixture_operation"}),
            json!({"mount":null,"tool":"fixture_operation"}),
            json!({"mount":1,"tool":"fixture_operation"}),
            json!({"mount":{},"tool":"fixture_operation"}),
            json!({"mount":[],"tool":"fixture_operation"}),
            json!({"mount":false,"tool":"fixture_operation"}),
            json!({"mount":"","tool":"fixture_operation"}),
            json!({"mount":mount,"tool":null}),
            json!({"mount":mount,"tool":1}),
            json!({"mount":mount,"tool":{}}),
            json!({"mount":mount,"tool":[]}),
            json!({"mount":mount,"tool":false}),
            json!({"mount":mount,"tool":""}),
            json!({"mount":mount,"tool":"fixture_operation","arguments":null}),
            json!({"mount":mount,"tool":"fixture_operation","arguments":[]}),
            json!({"mount":mount,"tool":"fixture_operation","arguments":7}),
            json!({"mount":mount,"tool":"fixture_operation","arguments":false}),
            json!({"mount":mount,"tool":"fixture_operation","arguments":"secret-input"}),
            json!({"mount":mount,"tool":"fixture_operation","unknown":"secret-input"}),
        ] {
            let reply = send(
                &fixture.server,
                "tools/call",
                json!({"name":"reify_call","arguments":arguments}),
                sse,
                &[],
            )
            .await;
            assert_rejected(&reply);
            assert!(!reply.wire.contains("secret-input"));
        }
        for arguments in [
            json!({}),
            json!({"query":7}),
            json!({"query":""}),
            json!({"query":"widgets","extra":true}),
            json!({"query":"widgets","_select":null}),
            json!({"query":"widgets","_select":["*"]}),
        ] {
            let reply = fixture.dispatch(mount, arguments, sse).await;
            assert_rejected(&reply);
        }
        let reply = send(
            &fixture.server,
            "tools/call",
            json!({"name":"reify_call","arguments":{"mount":mount,"tool":"fixture_operation"}}),
            sse,
            &[],
        )
        .await;
        assert_rejected(&reply);
        assert!(
            reply.body["error"]["message"]
                .as_str()
                .unwrap()
                .contains("query")
        );
    }
    assert_eq!(fixture.count(), 0);
}

#[tokio::test]
async fn omitted_nested_arguments_mean_empty_object_when_compiled_schema_allows_it() {
    let fixture = Fixture::new(Builder {
        required: false,
        ..Builder::default()
    })
    .await;
    let mounted = fixture.mount("/alpha").await;
    for sse in [false, true] {
        let reply=send(&fixture.server,"tools/call",json!({"name":"reify_call","arguments":{"mount":token(&mounted),"tool":fixture.builder.name}}),sse,&[]).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        assert_eq!(content(&reply), json!({"id":27,"label":"/alpha"}));
    }
    assert_eq!(fixture.count(), 2);
}

#[tokio::test]
async fn direct_and_dispatched_projection_and_output_are_identical_on_both_transports() {
    let fixture = Fixture::new(Builder::default()).await;
    let mounted = fixture.mount("/alpha").await;
    for sse in [false, true] {
        let arguments = json!({"query":"hello & world","_select":["id"]});
        let dispatched = fixture
            .dispatch(token(&mounted), arguments.clone(), sse)
            .await;
        let direct=send(&fixture.server,"tools/call",json!({"name":fixture.builder.name,"arguments":arguments,"_meta":{"reify/mount":token(&mounted)}}),sse,&[]).await;
        assert_eq!(dispatched.status, StatusCode::OK, "{}", dispatched.body);
        assert_eq!(dispatched.body, direct.body);
        assert_eq!(content(&dispatched), json!({"id":27}));
        assert_eq!(
            dispatched.body["result"]["structuredContent"],
            json!({"id":27,"label":"/alpha"})
        );
        assert!(dispatched.notifications.is_empty());
        assert_eq!(
            dispatched.headers["mcp-stream"],
            if sse { "true" } else { "false" }
        );
        assert_eq!(dispatched.body["result"]["_meta"]["reify/cache"], "MISS");
    }
    let calls = fixture.upstream.calls.lock().unwrap();
    assert_eq!(calls.len(), 4);
    for call in calls.iter() {
        assert_eq!(call.method, Method::GET);
        assert_eq!(call.uri.path(), "/alpha");
        assert_eq!(call.uri.query(), Some("q=hello+%26+world"));
        assert!(call.body.is_empty());
        assert_eq!(
            call.headers["authorization"],
            "Bearer synthetic-upstream-default"
        );
        for name in ["reify-mount", "x-reify-tenant", "mcp-name", "mcp-method"] {
            assert!(!call.headers.contains_key(name));
        }
    }
}

#[tokio::test]
async fn interleaves_two_explicit_mounts_and_accepts_only_matching_existing_selectors() {
    let fixture = Fixture::new(Builder::default()).await;
    let a = fixture.mount("/alpha").await;
    let b = fixture.mount("/beta").await;
    assert_ne!(token(&a), token(&b));
    for (index, mounted) in [&a, &b, &a, &b].into_iter().enumerate() {
        let reply = fixture
            .dispatch(token(mounted), json!({"query":"widgets"}), index % 2 == 1)
            .await;
        assert_eq!(
            content(&reply)["label"],
            if index % 2 == 0 { "/alpha" } else { "/beta" }
        );
    }
    for sse in [false, true] {
        let reply=send(&fixture.server,"tools/call",json!({"name":"reify_call","arguments":{"mount":token(&a),"tool":fixture.builder.name,"arguments":{"query":"widgets"}},"_meta":{"reify/mount":token(&a)}}),sse,&[("reify-mount",token(&a))]).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        assert_eq!(content(&reply)["label"], "/alpha");
    }
    assert_eq!(fixture.count(), 6);
}

#[tokio::test]
async fn invalid_unknown_conflicting_and_expired_selectors_never_contact_upstream() {
    let fixture = Fixture::new(Builder::default()).await;
    let a = fixture.mount("/alpha").await;
    let b = fixture.mount("/beta").await;
    for sse in [false, true] {
        for (mount, name) in [
            ("unknown", "fixture_operation"),
            ("r1.invalid", "fixture_operation"),
            (token(&a), "unknown"),
            (token(&a), "reify"),
            (token(&a), "reify_call"),
        ] {
            let reply=send(&fixture.server,"tools/call",json!({"name":"reify_call","arguments":{"mount":mount,"tool":name,"arguments":{"query":"widgets"}}}),sse,&[]).await;
            assert_rejected(&reply);
        }
        let params = json!({"name":"reify_call","arguments":{"mount":token(&a),"tool":fixture.builder.name,"arguments":{"query":"widgets"}}});
        for bad in [
            json!(false),
            json!(null),
            json!({}),
            json!("unknown"),
            json!(token(&b)),
        ] {
            let mut params = params.clone();
            params["_meta"]["reify/mount"] = bad;
            assert_rejected(&send(&fixture.server, "tools/call", params, sse, &[]).await);
        }
        for headers in [
            vec![("reify-mount", "unknown")],
            vec![("reify-mount", token(&b))],
            vec![("reify-mount", token(&a)), ("reify-mount", token(&a))],
        ] {
            assert_rejected(
                &send(&fixture.server, "tools/call", params.clone(), sse, &headers).await,
            );
        }
        let mut conflict = params.clone();
        conflict["_meta"]["reify/mount"] = json!(token(&a));
        assert_rejected(
            &send(
                &fixture.server,
                "tools/call",
                conflict,
                sse,
                &[("reify-mount", token(&b))],
            )
            .await,
        );
        let reply = send(
            &fixture.server,
            "tools/call",
            params,
            sse,
            &[("mcp-name", "fixture_operation")],
        )
        .await;
        assert_eq!(reply.body["error"]["code"], -32020, "{}", reply.body);
    }
    let target = Target::new(&format!("{}/alpha", fixture.base), Some("/alpha".into())).unwrap();
    let key = reify_core::cache::CacheKey::from_target(&target);
    let mut expired = fixture.server.store().get(&key).await.unwrap();
    expired.ttl = Duration::ZERO;
    fixture.server.store().insert(key, expired).await.unwrap();
    for sse in [false, true] {
        let reply = fixture
            .dispatch(token(&a), json!({"query":"widgets"}), sse)
            .await;
        assert_rejected(&reply);
        assert!(
            reply.body["error"]["message"]
                .as_str()
                .unwrap()
                .contains("expired")
        );
    }
    fixture.server.store().invalidate(&key).await;
    assert_rejected(
        &fixture
            .dispatch(token(&a), json!({"query":"widgets"}), false)
            .await,
    );
    assert_eq!(fixture.count(), 0);
}

#[tokio::test]
async fn tenant_bound_tokens_cannot_select_another_tenants_mount_or_credentials() {
    use reify_core::tenant::TenantId;
    let fixture = Fixture::new(Builder::default()).await;
    let target = Target::new(&format!("{}/alpha", fixture.base), Some("/alpha".into())).unwrap();
    let a = fixture
        .server
        .mount_for_tenant(&TenantId::new("a").unwrap(), target.clone(), false)
        .await
        .unwrap();
    let b = fixture
        .server
        .mount_for_tenant(&TenantId::new("b").unwrap(), target, false)
        .await
        .unwrap();
    assert_eq!(a.key, b.key);
    assert_ne!(a.token, b.token);
    for sse in [false, true] {
        for (namespace, token) in [("a", &b.token), ("b", &a.token), ("default", &a.token)] {
            let reply=send(&fixture.server,"tools/call",json!({"name":"reify_call","arguments":{"mount":token,"tool":fixture.builder.name,"arguments":{"query":"widgets"}}}),sse,&[("x-reify-tenant",namespace)]).await;
            assert_rejected(&reply);
        }
    }
    assert_eq!(fixture.count(), 0);
    for (namespace, token) in [("a", &a.token), ("b", &b.token)] {
        let reply=send(&fixture.server,"tools/call",json!({"name":"reify_call","arguments":{"mount":token,"tool":fixture.builder.name,"arguments":{"query":"widgets"}}}),false,&[("x-reify-tenant",namespace)]).await;
        assert_eq!(reply.body["result"]["isError"], false, "{}", reply.body);
    }
    let calls = fixture.upstream.calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert_eq!(
        calls[0].headers["authorization"],
        "Bearer synthetic-upstream-a"
    );
    assert_eq!(
        calls[1].headers["authorization"],
        "Bearer synthetic-upstream-b"
    );
}

#[tokio::test]
async fn both_builtin_names_are_reserved_for_compiler_output() {
    for name in ["reify", "reify_call"] {
        let fixture = Fixture::new(Builder {
            name: name.into(),
            ..Builder::default()
        })
        .await;
        let reply = send(
            &fixture.server,
            "tools/call",
            json!({"name":"reify","arguments":{"url":fixture.base}}),
            false,
            &[],
        )
        .await;
        assert_eq!(reply.body["result"]["isError"], true, "{}", reply.body);
        assert_eq!(fixture.count(), 0);
    }
}

#[tokio::test]
async fn schema_bound_output_failure_is_redacted_identically_for_direct_and_dispatch() {
    for sse in [false, true] {
        let fixture = Fixture::new(Builder::default()).await;
        let mounted = fixture.mount("/alpha").await;
        fixture.upstream.bad_output.store(true, Ordering::SeqCst);
        let dispatched = fixture
            .dispatch(
                token(&mounted),
                json!({"query":"widgets","_select":["id"]}),
                sse,
            )
            .await;
        let direct=send(&fixture.server,"tools/call",json!({"name":fixture.builder.name,"arguments":{"query":"widgets","_select":["id"]},"_meta":{"reify/mount":token(&mounted)}}),sse,&[]).await;
        assert_eq!(dispatched.body, direct.body);
        assert_eq!(dispatched.body["result"]["isError"], true);
        assert!(dispatched.body["result"].get("structuredContent").is_none());
        assert!(
            dispatched.body["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("schema changed")
        );
        assert!(!dispatched.wire.contains("synthetic-private"));
        assert!(dispatched.notifications.is_empty());
        assert_eq!(fixture.count(), 2);
    }
}

#[tokio::test]
async fn mutation_diagnostics_and_recovery_do_not_replay_and_match_direct_execution() {
    for status in [401, 403, 429, 404, 410, 500] {
        for sse in [false, true] {
            let fixture = Fixture::new(Builder {
                mutation: true,
                ..Builder::default()
            })
            .await;
            let mounted = fixture.mount("/alpha").await;
            fixture.upstream.status.store(status, Ordering::SeqCst);
            let dispatched = fixture
                .dispatch(token(&mounted), json!({"query":"widgets"}), sse)
                .await;
            assert_eq!(fixture.count(), 1, "mutation automatically replayed");
            if [401, 403, 404, 410].contains(&status) {
                tokio::time::timeout(Duration::from_secs(5), async {
                    while fixture.builder.builds.load(Ordering::SeqCst) < 2 {
                        fixture.builder.built.notified().await;
                    }
                })
                .await
                .unwrap();
                assert_eq!(fixture.count(), 1, "recovery replayed the mutation");
            }
            let direct=send(&fixture.server,"tools/call",json!({"name":fixture.builder.name,"arguments":{"query":"widgets"},"_meta":{"reify/mount":token(&mounted)}}),sse,&[]).await;
            assert_eq!(dispatched.body, direct.body);
            assert_eq!(dispatched.body["result"]["isError"], true);
            assert_eq!(
                dispatched.body["result"]["_meta"]["reify/upstream"],
                json!({"httpStatus":status,"category":match status {401|403=>"authentication",429=>"rate_limited",404|410=>"not_found",_=>"http_error"}})
            );
            assert_eq!(dispatched.body["result"]["_meta"]["reify/cache"], "MISS");
            assert!(dispatched.body["result"]["_meta"]["reify/cacheHint"].is_object());
            assert!(!dispatched.wire.contains("synthetic-private"));
            assert!(!dispatched.wire.contains("synthetic-upstream"));
            assert!(dispatched.notifications.is_empty());
            assert_eq!(fixture.count(), 2);
            assert!(
                fixture
                    .upstream
                    .calls
                    .lock()
                    .unwrap()
                    .iter()
                    .all(|call| call.method == Method::POST)
            );
        }
    }
}

#[tokio::test]
async fn missing_credentials_fail_without_upstream_or_secret_disclosure() {
    let fixture = Fixture::new(Builder {
        missing_auth: true,
        ..Builder::default()
    })
    .await;
    let mounted = fixture.mount("/alpha").await;
    for sse in [false, true] {
        let reply = fixture
            .dispatch(token(&mounted), json!({"query":"widgets"}), sse)
            .await;
        assert_eq!(reply.body["result"]["isError"], true, "{}", reply.body);
        assert!(
            reply.body["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("authentication")
        );
        assert!(!reply.wire.contains("synthetic-missing-key"));
        assert!(!reply.wire.contains("synthetic-upstream"));
    }
    assert_eq!(fixture.count(), 0);
}
