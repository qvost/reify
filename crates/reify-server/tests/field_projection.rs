use axum::{
    Json, Router,
    body::{Body, Bytes, to_bytes},
    extract::State,
    response::IntoResponse,
    routing::any,
};
use http::{HeaderMap, Request, StatusCode, Uri};
use reify_core::{
    cache::CacheKey,
    domain::{AuthContext, BodyEncoding, CompiledTool, ExecutionSpec, Target, ToolKind},
    mcp::{PROTOCOL_VERSION, ToolDefinition},
};
use reify_server::{ReifyServer, store::CachedApp};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tower::ServiceExt;

struct UpstreamCall {
    uri: Uri,
    body: Value,
}
type UpstreamState = (Arc<Mutex<Vec<UpstreamCall>>>, Value, bool);

struct Fixture {
    server: ReifyServer,
    token: String,
    calls: Arc<Mutex<Vec<UpstreamCall>>>,
    upstream: tokio::task::JoinHandle<()>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.upstream.abort();
    }
}

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    body: Value,
    notifications: Vec<Value>,
}

impl Reply {
    fn text(&self) -> &str {
        self.body["result"]["content"][0]["text"].as_str().unwrap()
    }

    fn json_content(&self) -> Value {
        serde_json::from_str(self.text()).unwrap()
    }
}

async fn fixture(payload: Value, output_schema: Option<Value>, method: &str) -> Fixture {
    fixture_with_body(payload, output_schema, method, false).await
}

async fn fixture_with_body(
    payload: Value,
    output_schema: Option<Value>,
    method: &str,
    raw_text: bool,
) -> Fixture {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/products", listener.local_addr().unwrap());
    let router =
        Router::new()
            .route(
                "/products",
                any(
                    |State((calls, payload, raw_text)): State<UpstreamState>,
                     uri: Uri,
                     body: Bytes| async move {
                        calls.lock().unwrap().push(UpstreamCall {
                            uri,
                            body: if body.is_empty() {
                                Value::Null
                            } else {
                                serde_json::from_slice(&body).unwrap()
                            },
                        });
                        if raw_text {
                            (
                                [("cache-control", "max-age=60")],
                                payload.as_str().unwrap().to_owned(),
                            )
                                .into_response()
                        } else {
                            ([("cache-control", "max-age=60")], Json(payload)).into_response()
                        }
                    },
                ),
            )
            .with_state((Arc::clone(&calls), payload, raw_text));
    let upstream = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let target = Target::new(&url, None).unwrap();
    let tool = CompiledTool {
        is_mutation: method == "POST",
        definition: ToolDefinition {
            name: "products".into(),
            description: "List products.".into(),
            input_schema: json!({
                "type":"object",
                "properties":{"query":{"type":"string","minLength":1}},
                "required":["query"],
                "additionalProperties":false
            }),
            output_schema,
            metadata: None,
        },
        execution_mode: ToolKind::WireRpc,
        execution: ExecutionSpec {
            pipeline: None,
            websocket: None,
            body_encoding: BodyEncoding::Json,
            upstream_url_template: url,
            http_method: method.into(),
            read_only_post: false,
            query_param_mappings: HashMap::from([("query".into(), "q".into())]),
            path_parameter_defaults: HashMap::new(),
            body_template: (method == "POST").then(|| json!({"query":"{query}"})),
            required_auth_keys: Vec::new(),
        },
    };
    let server = ReifyServer::new(
        Arc::new(reify_probe::ProbeEngine::new()),
        Arc::new(reify_synth::SynthEngine::new()),
    );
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
    let token = server.mount(target).await.unwrap().token;
    Fixture {
        server,
        token,
        calls,
        upstream,
    }
}

impl Fixture {
    async fn call(&self, accept: &str, arguments: Value) -> Reply {
        let body = json!({
            "jsonrpc":"2.0", "id":1, "method":"tools/call",
            "params":{
                "name":"products", "arguments":arguments,
                "_meta":{
                    "reify/mount":self.token,
                    "io.modelcontextprotocol/protocolVersion":PROTOCOL_VERSION,
                    "io.modelcontextprotocol/clientCapabilities":{}
                }
            }
        });
        let request = Request::post("/mcp")
            .header("content-type", "application/json")
            .header("accept", accept)
            .header("mcp-protocol-version", PROTOCOL_VERSION)
            .header("mcp-method", "tools/call")
            .header("mcp-name", "products")
            .body(Body::from(body.to_string()))
            .unwrap();
        let response = self.server.router().oneshot(request).await.unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
            .await
            .unwrap();
        let text = std::str::from_utf8(&bytes).unwrap();
        let mut notifications: Vec<Value> = text
            .lines()
            .filter_map(|line| line.strip_prefix("data:"))
            .map(|line| serde_json::from_str(line.trim()).unwrap())
            .collect();
        let body = if headers["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/event-stream")
        {
            let body = notifications
                .pop()
                .expect("SSE must contain a final result");
            assert_eq!(body["id"], 1);
            body
        } else {
            serde_json::from_str(text).unwrap()
        };
        Reply {
            status,
            headers,
            body,
            notifications,
        }
    }
}

fn product() -> Value {
    json!({"id":1,"title":"Widget","pricing":{"amount":12.5,"currency":"USD"}})
}

#[tokio::test]
async fn selects_nested_fields_without_forwarding_select_in_json_or_sse() {
    let fixture = fixture(product(), None, "POST").await;
    for accept in ["application/json", "text/event-stream"] {
        let reply = fixture
            .call(
                accept,
                json!({"query":"widgets","_select":["id","pricing.amount"]}),
            )
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        assert_eq!(reply.body["result"]["isError"], false);
        assert_eq!(
            reply.json_content(),
            json!({"id":1,"pricing":{"amount":12.5}})
        );
        assert!(reply.body["result"].get("structuredContent").is_none());
        assert!(
            reply.notifications.is_empty(),
            "unprojected chunks must not be published"
        );
    }
    let calls = fixture.calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
    for call in calls.iter() {
        assert_eq!(call.uri.query(), Some("q=widgets"));
        assert_eq!(call.body, json!({"query":"widgets"}));
    }
}

#[tokio::test]
async fn projects_root_arrays_and_arrays_inside_objects_in_both_transports() {
    for (payload, selectors, expected) in [
        (
            json!([product(), product()]),
            json!(["id", "pricing.amount"]),
            json!([{"id":1,"pricing":{"amount":12.5}},{"id":1,"pricing":{"amount":12.5}}]),
        ),
        (
            json!({"items":[product(), product()],"nextCursor":"next"}),
            json!(["items.id", "items.pricing.amount", "nextCursor"]),
            json!({"items":[{"id":1,"pricing":{"amount":12.5}},{"id":1,"pricing":{"amount":12.5}}],"nextCursor":"next"}),
        ),
    ] {
        let fixture = fixture(payload, None, "POST").await;
        for accept in ["application/json", "text/event-stream"] {
            let reply = fixture
                .call(accept, json!({"query":"widgets","_select":selectors}))
                .await;
            assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
            assert_eq!(reply.json_content(), expected);
        }
    }
}

#[tokio::test]
async fn absent_empty_and_unmatched_selections_have_distinct_results() {
    let fixture = fixture(product(), None, "POST").await;
    for accept in ["application/json", "text/event-stream"] {
        for (arguments, expected) in [
            (json!({"query":"widgets"}), product()),
            (json!({"query":"widgets","_select":[]}), json!({})),
            (json!({"query":"widgets","_select":["missing"]}), json!({})),
        ] {
            let reply = fixture.call(accept, arguments).await;
            assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
            assert_eq!(reply.json_content(), expected);
        }
    }
}

#[tokio::test]
async fn malformed_or_excessive_selectors_fail_before_upstream_invocation() {
    let fixture = fixture(product(), None, "POST").await;
    for accept in ["application/json", "text/event-stream"] {
        for selection in [
            Value::Null,
            json!(false),
            json!(1),
            json!("id"),
            json!({"id":true}),
            json!([null]),
            json!(["id", 1]),
            json!([{}]),
            json!([[]]),
            json!([""]),
            json!([".id"]),
            json!(["id."]),
            json!(["a..b"]),
            json!(["items[0].id"]),
            json!(["*"]),
            json!(["a/b"]),
            json!(["a b"]),
            json!(["a\nb"]),
            json!(["x".repeat(257)]),
            json!(["a.b.c.d.e.f.g.h.i"]),
            json!(vec!["id"; 33]),
        ] {
            let reply = fixture
                .call(accept, json!({"query":"widgets","_select":selection}))
                .await;
            assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{}", reply.body);
            assert_eq!(reply.body["error"]["code"], -32602);
            assert!(
                reply.body["error"]["message"]
                    .as_str()
                    .unwrap()
                    .contains("_select")
            );
        }
    }
    assert!(fixture.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn select_does_not_weaken_required_type_or_additional_property_validation() {
    let fixture = fixture(product(), None, "POST").await;
    for accept in ["application/json", "text/event-stream"] {
        for arguments in [
            json!({"_select":["id"]}),
            json!({"query":42,"_select":["id"]}),
            json!({"query":"","_select":["id"]}),
            json!({"query":"widgets","unexpected":true,"_select":["id"]}),
        ] {
            let reply = fixture.call(accept, arguments).await;
            assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{}", reply.body);
            assert_eq!(reply.body["error"]["code"], -32602);
        }
    }
    assert!(fixture.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn schema_bound_structured_content_remains_complete_and_valid() {
    let schema = json!({
        "type":"object", "required":["id","title","pricing"], "additionalProperties":false,
        "properties":{
            "id":{"type":"integer"}, "title":{"type":"string"},
            "pricing":{
                "type":"object", "required":["amount","currency"], "additionalProperties":false,
                "properties":{"amount":{"type":"number"},"currency":{"type":"string"}}
            }
        }
    });
    let validator = jsonschema::validator_for(&schema).unwrap();
    let fixture = fixture(product(), Some(schema), "POST").await;
    for accept in ["application/json", "text/event-stream"] {
        let reply = fixture
            .call(accept, json!({"query":"widgets","_select":["id"]}))
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        assert_eq!(reply.json_content(), json!({"id":1}));
        let structured = &reply.body["result"]["structuredContent"];
        assert_eq!(structured, &product());
        validator.validate(structured).unwrap();
        assert!(!validator.is_valid(&reply.json_content()));
    }
}

#[tokio::test]
async fn selection_precedes_compaction_so_all_selected_rows_can_fit() {
    let payload = json!(
        (0..400)
            .map(|id| json!({"id":id,"description":"x".repeat(256)}))
            .collect::<Vec<_>>()
    );
    let fixture = fixture(payload, None, "POST").await;
    for accept in ["application/json", "text/event-stream"] {
        let reply = fixture
            .call(accept, json!({"query":"widgets","_select":["id"]}))
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        let content = reply.json_content();
        assert_eq!(content.as_array().unwrap().len(), 400);
        assert_eq!(content[0], json!({"id":0}));
        assert_eq!(content[399], json!({"id":399}));
        assert!(!reply.text().contains("partial result"));
    }
}

#[tokio::test]
async fn compacted_results_publish_pagination_hints_and_preserve_schema_bound_data() {
    let payload = json!({
        "items":(0..400).map(|id| json!({"id":id,"description":"x".repeat(256)})).collect::<Vec<_>>(),
        "nextCursor":"page-two", "total":400
    });
    let schema = json!({
        "type":"object", "required":["items","nextCursor","total"], "additionalProperties":false,
        "properties":{
            "items":{"type":"array","items":{
                "type":"object", "required":["id","description"], "additionalProperties":false,
                "properties":{"id":{"type":"integer"},"description":{"type":"string"}}
            }},
            "nextCursor":{"type":"string"}, "total":{"type":"integer"}
        }
    });
    let validator = jsonschema::validator_for(&schema).unwrap();
    for output_schema in [None, Some(schema)] {
        let structured_output = output_schema.is_some();
        let fixture = fixture(payload.clone(), output_schema, "POST").await;
        for accept in ["application/json", "text/event-stream"] {
            let reply = fixture
                .call(
                    accept,
                    json!({"query":"widgets","_select":["items","nextCursor","total"]}),
                )
                .await;
            assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
            let (notice, content) = reply.text().split_once('\n').unwrap();
            assert!(notice.contains("partial result"));
            assert!(notice.contains("nextCursor=\"page-two\""));
            assert!(notice.contains("total=400"));
            assert!(reply.text().len() <= 16 * 1024);
            let compacted: Value = serde_json::from_str(content).unwrap();
            assert_eq!(compacted["items"].as_array().unwrap().len(), 20);
            assert_eq!(compacted["nextCursor"], "page-two");
            if structured_output {
                let structured = &reply.body["result"]["structuredContent"];
                assert_eq!(structured, &payload);
                validator.validate(structured).unwrap();
            } else {
                assert!(reply.body["result"].get("structuredContent").is_none());
            }
        }
    }
}

#[tokio::test]
async fn projections_are_per_call_and_do_not_change_cached_upstream_bytes() {
    let fixture = fixture(product(), None, "GET").await;
    for (accept, arguments, expected, cache_status) in [
        (
            "application/json",
            json!({"query":"widgets","_select":["id"]}),
            json!({"id":1}),
            "MISS",
        ),
        (
            "text/event-stream",
            json!({"query":"widgets","_select":["title"]}),
            json!({"title":"Widget"}),
            "HIT",
        ),
        (
            "application/json",
            json!({"query":"widgets"}),
            product(),
            "HIT",
        ),
        (
            "text/event-stream",
            json!({"query":"widgets","_select":[]}),
            json!({}),
            "HIT",
        ),
        (
            "application/json",
            json!({"query":"widgets","_select":["pricing"]}),
            json!({"pricing":{"amount":12.5,"currency":"USD"}}),
            "HIT",
        ),
    ] {
        let reply = fixture.call(accept, arguments).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        assert_eq!(reply.json_content(), expected);
        assert_eq!(reply.headers["x-reify-cache"], cache_status);
        assert_eq!(reply.body["result"]["_meta"]["reify/cache"], cache_status);
    }
    let calls = fixture.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].uri.query(), Some("q=widgets"));
    assert_eq!(calls[0].body, Value::Null);
}

#[tokio::test]
async fn upstream_output_schema_violations_are_tool_failures_in_json_and_sse() {
    let schema = json!({
        "type":"object", "required":["id"], "additionalProperties":false,
        "properties":{"id":{"type":"integer"}}
    });
    for (payload, raw_text) in [
        (json!({"id":"upstream-output-secret"}), false),
        (json!({"other":"upstream-output-secret"}), false),
        (json!("upstream-output-secret"), false),
        (json!("upstream-output-secret"), true),
    ] {
        let fixture = fixture_with_body(payload, Some(schema.clone()), "POST", raw_text).await;
        for accept in ["application/json", "text/event-stream"] {
            for projection in [false, true] {
                let arguments = if projection {
                    json!({"query":"widgets","_select":["id"]})
                } else {
                    json!({"query":"widgets"})
                };
                let reply = fixture.call(accept, arguments).await;
                assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
                assert_eq!(reply.body["result"]["isError"], true, "{}", reply.body);
                assert!(reply.body["result"].get("structuredContent").is_none());
                assert!(!reply.body.to_string().contains("upstream-output-secret"));
                assert!(
                    !serde_json::to_string(&reply.notifications)
                        .unwrap()
                        .contains("upstream-output-secret")
                );
            }
        }
    }
}

#[tokio::test]
async fn structured_output_compacts_without_a_projection_and_small_pages_include_hints() {
    let payload = json!({"items":(0..400).map(|id|json!({"id":id,"description":"x".repeat(256)})).collect::<Vec<_>>(),"pageInfo":{"endCursor":"page-two","hasNextPage":true}});
    let schema = json!({"type":"object","required":["items","pageInfo"],"properties":{"items":{"type":"array","minItems":400},"pageInfo":{"type":"object"}}});
    let validator = jsonschema::validator_for(&schema).unwrap();
    let large = fixture(payload.clone(), Some(schema), "POST").await;
    for accept in ["application/json", "text/event-stream"] {
        let reply = large.call(accept, json!({"query":"widgets"})).await;
        assert!(reply.text().contains("partial result"));
        assert!(reply.text().contains("pageInfo.endCursor=\"page-two\""));
        assert!(reply.text().len() <= 16 * 1024);
        assert_eq!(reply.body["result"]["structuredContent"], payload);
        validator
            .validate(&reply.body["result"]["structuredContent"])
            .unwrap();
    }
    drop(large);
    let fixture = fixture(
        json!({"items":[{"id":1}],"meta":{"pagination":{"nextCursor":"page-two"}}}),
        None,
        "POST",
    )
    .await;
    for accept in ["application/json", "text/event-stream"] {
        let reply = fixture.call(accept, json!({"query":"widgets"})).await;
        assert_eq!(reply.json_content()["items"].as_array().unwrap().len(), 1);
        assert!(
            reply.body["result"]["content"][1]["text"]
                .as_str()
                .unwrap()
                .contains("meta.pagination.nextCursor=\"page-two\"")
        );
    }
}

#[tokio::test]
async fn nested_compaction_keeps_exact_notice_and_complete_nullable_structured_output() {
    let long = "界".repeat(100);
    let payload = json!({
        "items":(0..21).map(|id| json!({
            "id":id,"zero":0,"nullable":null,"flag":false,
            "nested":vec![long.clone();30]
        })).collect::<Vec<_>>(),
        "nextCursor":null,"total":21
    });
    let schema = json!({
        "type":"object","required":["items","nextCursor","total"],
        "additionalProperties":false,
        "properties":{
            "items":{"type":"array","minItems":21,"maxItems":21,"items":{
                "type":"object","required":["id","zero","nullable","flag","nested"],
                "additionalProperties":false,
                "properties":{
                    "id":{"type":"integer"},"zero":{"const":0},
                    "nullable":{"type":"null"},"flag":{"const":false},
                    "nested":{"type":"array","minItems":30,"items":{"type":"string","minLength":100}}
                }
            }},
            "nextCursor":{"type":"null"},"total":{"const":21}
        }
    });
    let validator = jsonschema::validator_for(&schema).unwrap();
    let shortened = format!("{}… [truncated]", "界".repeat(80));
    let expected = json!({
        "items":(0..10).map(|id| json!({
            "id":id,"zero":0,"nullable":null,"flag":false,
            "nested":vec![shortened.clone();4]
        })).collect::<Vec<_>>(),
        "nextCursor":null,"total":21
    });
    let expected_text = format!(
        "Reify compacted 11 repetitive arrays for context and omitted 271 items. Shortened 300 long string values. This is a partial result; narrow the query or paginate for more. Pagination: nextCursor=null, total=21.\n{}",
        serde_json::to_string(&expected).unwrap()
    );
    let projected = json!({"items":(0..21).map(|id|json!({"id":id,"zero":0,"nullable":null,"flag":false})).collect::<Vec<_>>()});
    for method in ["GET", "POST"] {
        let fixture = fixture(payload.clone(), Some(schema.clone()), method).await;
        for accept in ["application/json", "text/event-stream"] {
            for select in [false, true] {
                let arguments = if select {
                    json!({"query":"widgets","_select":["items.id","items.zero","items.nullable","items.flag"]})
                } else {
                    json!({"query":"widgets"})
                };
                let reply = fixture.call(accept, arguments).await;
                assert_eq!(reply.status, StatusCode::OK);
                assert_eq!(reply.body["result"]["isError"], false);
                let structured = &reply.body["result"]["structuredContent"];
                assert_eq!(structured, &payload);
                validator.validate(structured).unwrap();
                if select {
                    assert_eq!(reply.json_content(), projected);
                    assert!(!reply.text().contains("partial result"));
                } else {
                    assert_eq!(reply.text(), expected_text);
                    assert!(!validator.is_valid(&expected));
                }
                assert!(
                    reply.notifications.is_empty(),
                    "unprojected data must not escape"
                );
            }
        }
        assert_eq!(
            fixture.calls.lock().unwrap().len(),
            if method == "GET" { 1 } else { 4 }
        );
    }
}
