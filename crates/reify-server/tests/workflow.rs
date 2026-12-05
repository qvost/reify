#[path = "../../../test-support/workflow.rs"]
mod fixture;
use axum::{
    Json, Router,
    body::{Body, Bytes, to_bytes},
    extract::State,
    response::IntoResponse,
    routing::any,
};
use http::{HeaderMap, Request, StatusCode, Uri};
use reify_core::{
    ReifyError,
    cache::CacheKey,
    domain::{AuthContext, CapturedFrame, ResourceType, Target, workflow::WorkflowSpec},
    mcp::{ContentBlock, PROTOCOL_VERSION},
};
use reify_server::{
    AppBuilder, ReifyServer,
    proxy::UpstreamProxy,
    store::{CachedApp, ServerStore},
};
use serde_json::{Value, json};
use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tower::ServiceExt;

#[derive(Default)]
struct Upstream {
    requests: Mutex<Vec<(String, Value)>>,
    fail: Mutex<Option<&'static str>>,
    require_auth: bool,
}
async fn endpoint(
    State(state): State<Arc<Upstream>>,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    if state.require_auth {
        assert_eq!(headers["authorization"], "Bearer private-credential");
    }
    let body = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body).unwrap()
    };
    state
        .requests
        .lock()
        .unwrap()
        .push((uri.to_string(), body.clone()));
    let fail = *state.fail.lock().unwrap();
    match uri.path() {
        "/search" if uri.query() == Some("q=auto") => {
            Json(json!({"items":[{"id":"42"}]})).into_response()
        }
        "/search" => {
            if fail == Some("transient_read") && state.requests.lock().unwrap().len() == 1 {
                return (StatusCode::SERVICE_UNAVAILABLE, "transient").into_response();
            }
            if fail == Some("post_write_read")
                && state
                    .requests
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|(path, _)| path == "/saved")
            {
                return (StatusCode::SERVICE_UNAVAILABLE, "private-error-body").into_response();
            }
            if fail == Some("404") {
                return (StatusCode::NOT_FOUND, "private-error-body").into_response();
            }
            if fail == Some("403") {
                return (StatusCode::FORBIDDEN, "private-error-body").into_response();
            }
            if fail == Some("schema") {
                return (StatusCode::BAD_REQUEST, "unknown field private-error-body")
                    .into_response();
            }
            if fail == Some("503") {
                return (StatusCode::SERVICE_UNAVAILABLE, "private-error-body").into_response();
            }
            if fail == Some("invalid_json") {
                return "not-json-private".into_response();
            }
            if fail == Some("empty") {
                return Json(json!({"items":[]})).into_response();
            }
            if fail == Some("type") {
                return Json(json!({"items":[{"id":42}]})).into_response();
            }
            if fail == Some("large") {
                return Json(json!({"items":[{"id":"a/b?c=1"}],"extra":"x".repeat(WorkflowSpec::MAX_RESPONSE_BYTES / 2)})).into_response();
            }
            (
                [("cache-control", "public, max-age=600")],
                Json(json!({"items":[{"id":"a/b?c=1"}]})),
            )
                .into_response()
        }
        "/items/a%2Fb%3Fc=1" => {
            if fail == Some("detail") {
                return (StatusCode::BAD_GATEWAY, "private-error-body").into_response();
            }
            if fail == Some("large") {
                return Json(
                    json!({"id":42,"extra":"x".repeat(WorkflowSpec::MAX_RESPONSE_BYTES / 2)}),
                )
                .into_response();
            }
            Json(json!({"id":42,"private":"intermediate-secret"})).into_response()
        }
        "/items/42" => Json(json!({"id":43})).into_response(),
        "/saved" => {
            if fail == Some("no_content") {
                return StatusCode::NO_CONTENT.into_response();
            }
            if fail == Some("empty_mutation") {
                return StatusCode::OK.into_response();
            }
            assert!(matches!(body["id"].as_i64(), Some(42 | 43)));
            assert_eq!(body["title"], "雪 & rust");
            assert_eq!(body["enabled"], true);
            if fail == Some("mutation") {
                return (StatusCode::BAD_GATEWAY, "private-error-body").into_response();
            }
            Json(json!({"saved":{"id":42,"ok":true}})).into_response()
        }
        _ => (StatusCode::NOT_FOUND, "unexpected path").into_response(),
    }
}
async fn upstream(require_auth: bool) -> (String, Arc<Upstream>, tokio::task::JoinHandle<()>) {
    let state = Arc::new(Upstream {
        require_auth,
        ..Default::default()
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let router = Router::new()
        .fallback(any(endpoint))
        .with_state(Arc::clone(&state));
    let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (base, state, task)
}
fn arguments() -> Value {
    json!({"query":"rust & café","title":"雪 & rust"})
}
fn content(result: &reify_core::mcp::ToolCallResult) -> Value {
    match &result.content[0] {
        ContentBlock::Json { json } => json.clone(),
        _ => panic!("expected JSON content"),
    }
}
struct NoBuild;
impl AppBuilder for NoBuild {
    fn build(
        &self,
        _target: Target,
    ) -> Pin<Box<dyn Future<Output = Result<CachedApp, ReifyError>> + Send + '_>> {
        Box::pin(async {
            Err(ReifyError::ExecutionError(
                "unexpected browser compilation".into(),
            ))
        })
    }
}
fn app(base: &str, auth: AuthContext) -> CachedApp {
    CachedApp {
        target: Target::new(base, None).unwrap(),
        tools: fixture::tools(base),
        auth,
        created_at: Instant::now(),
        ttl: Duration::from_secs(60),
        rendered_document: None,
    }
}
async fn rpc(
    server: &ReifyServer,
    name: &str,
    arguments: Value,
    token: Option<&str>,
    accept: &str,
) -> (StatusCode, HeaderMap, String) {
    let mut params = json!({"name":name,"arguments":arguments,"_meta":{"io.modelcontextprotocol/protocolVersion":PROTOCOL_VERSION,"io.modelcontextprotocol/clientCapabilities":{}}});
    if let Some(token) = token {
        params["_meta"]["reify/mount"] = json!(token);
    }
    let body = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":params});
    let request = Request::post("/mcp")
        .header("content-type", "application/json")
        .header("accept", accept)
        .header("MCP-Protocol-Version", PROTOCOL_VERSION)
        .header("Mcp-Method", "tools/call")
        .header("Mcp-Name", name)
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = server.router().oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), 16 * 1024 * 1024)
        .await
        .unwrap();
    (status, headers, String::from_utf8(bytes.to_vec()).unwrap())
}
#[tokio::test]
async fn macro_executes_sequentially_once_with_typed_dependencies_and_no_cached_steps() {
    let (base, state, task) = upstream(true).await;
    let auth = AuthContext {
        authorization_header: Some("Bearer private-credential".into()),
        ..Default::default()
    };
    let mut tools = fixture::tools(&base);
    for tool in &mut tools {
        tool.execution
            .required_auth_keys
            .push("authorization".into());
    }
    let tool = reify_synth::workflow::compile(&fixture::recipe(), &tools).unwrap();
    let proxy = UpstreamProxy::new().unwrap();
    for _ in 0..2 {
        let response = proxy.execute(&tool, &arguments(), &auth).await.unwrap();
        assert!(!response.result.is_error, "{:?}", response.result);
        assert_eq!(
            content(&response.result),
            json!({"result":{"id":42,"ok":true},"completedSteps":["search","inspect","save"]})
        );
        assert_eq!(response.cache_status.as_str(), "MISS");
        assert!(response.result.cache_hint.is_none());
    }
    let requests = state.requests.lock().unwrap();
    assert_eq!(requests.len(), 6);
    assert_eq!(requests[0].0, "/search?q=rust+%26+caf%C3%A9");
    assert_eq!(requests[1].0, "/items/a%2Fb%3Fc=1");
    assert_eq!(requests[2].0, "/saved");
    task.abort();
}

#[tokio::test]
async fn captured_rest_flow_executes_as_an_automatically_synthesized_macro() {
    let (base, state, task) = upstream(false).await;
    let time = chrono::Utc::now();
    let frames = [
        (
            format!("{base}/search?q=auto"),
            "GET",
            None,
            json!({"items":[{"id":"42"}]}),
        ),
        (
            format!("{base}/items/42"),
            "GET",
            None,
            json!({"id":43,"private":"captured-only"}),
        ),
        (
            format!("{base}/saved"),
            "POST",
            Some(json!({"id":43,"title":"雪 & rust","enabled":true})),
            json!({"saved":{"id":42}}),
        ),
    ]
    .into_iter()
    .enumerate()
    .map(
        |(index, (url, method, request_body, response_body))| CapturedFrame {
            id: uuid::Uuid::new_v4(),
            url: url.parse().unwrap(),
            method: method.into(),
            request_headers: if request_body.is_some() {
                std::collections::HashMap::from([(
                    "content-type".into(),
                    "application/json".into(),
                )])
            } else {
                std::collections::HashMap::new()
            },
            request_body,
            status_code: 200,
            response_headers: std::collections::HashMap::from([(
                "content-type".into(),
                "application/json".into(),
            )]),
            response_body: Some(response_body),
            timestamp: time + chrono::Duration::seconds(index as i64),
            resource_type: ResourceType::Fetch,
        },
    )
    .collect::<Vec<_>>();
    let target = Target::new(&base, None).unwrap();
    let tools = reify_synth::SynthEngine::new()
        .synthesize(&target, &frames, &AuthContext::default())
        .unwrap()
        .tools;
    let macro_tool = tools
        .iter()
        .find(|tool| tool.execution_mode == reify_core::domain::ToolKind::Workflow)
        .expect("automatically synthesized workflow");
    assert_eq!(
        macro_tool.execution.pipeline.as_ref().unwrap().steps.len(),
        3,
        "{}",
        macro_tool.definition.name
    );
    let pipeline = macro_tool.execution.pipeline.as_ref().unwrap();
    let arguments = json!({
        (pipeline.steps[0].id.clone()):{"q":"auto"},
        (pipeline.steps[2].id.clone()):{"body":{"title":"雪 & rust","enabled":true}}
    });
    let serialized = serde_json::to_string(macro_tool).unwrap();
    assert!(!serialized.contains("captured-only"));
    assert!(!serialized.contains("\"43\""));
    let result = UpstreamProxy::new()
        .unwrap()
        .execute(macro_tool, &arguments, &AuthContext::default())
        .await
        .unwrap();
    assert!(!result.result.is_error);
    assert_eq!(
        content(&result.result),
        json!({
            "result":{"saved":{"id":42,"ok":true}},
            "completedSteps":pipeline.steps.iter().map(|step| step.id.clone()).collect::<Vec<_>>()
        })
    );
    assert_eq!(state.requests.lock().unwrap().len(), 3);
    task.abort();
}
#[tokio::test]
async fn fail_fast_reports_partial_execution_without_replay_or_leaking_intermediates() {
    for (mode, completed, failed, side_effects, reason, calls) in [
        ("503", json!([]), "search", false, "upstream_step_failed", 3),
        (
            "invalid_json",
            json!([]),
            "search",
            false,
            "step_response_is_not_json",
            1,
        ),
        (
            "empty",
            json!(["search"]),
            "inspect",
            false,
            "invalid_step_arguments",
            1,
        ),
        (
            "type",
            json!(["search"]),
            "inspect",
            false,
            "invalid_step_arguments",
            1,
        ),
        (
            "detail",
            json!(["search"]),
            "inspect",
            false,
            "upstream_step_failed",
            4,
        ),
        (
            "mutation",
            json!(["search", "inspect"]),
            "save",
            true,
            "upstream_step_failed",
            3,
        ),
        (
            "large",
            json!(["search"]),
            "inspect",
            false,
            "response_budget_exceeded",
            2,
        ),
    ] {
        let (base, state, task) = upstream(false).await;
        *state.fail.lock().unwrap() = Some(mode);
        let tool =
            reify_synth::workflow::compile(&fixture::recipe(), &fixture::tools(&base)).unwrap();
        let result = UpstreamProxy::new()
            .unwrap()
            .execute(&tool, &arguments(), &AuthContext::default())
            .await
            .unwrap();
        assert!(result.result.is_error, "{mode}");
        assert_eq!(
            content(&result.result),
            json!({"completedSteps":completed,"failedStep":failed,"mayHaveSideEffects":side_effects,"reason":reason}),
            "{mode}"
        );
        assert_eq!(state.requests.lock().unwrap().len(), calls, "{mode}");
        let public = result.result.into_mcp_value().unwrap().to_string();
        for secret in [
            "private-error-body",
            "intermediate-secret",
            "private-credential",
            "not-json-private",
        ] {
            assert!(!public.contains(secret), "{mode}: {secret}");
        }
        task.abort();
    }
}
#[tokio::test]
async fn invalid_public_inputs_later_input_bindings_and_credentials_fail_before_dispatch() {
    let (base, state, task) = upstream(false).await;
    let tools = fixture::tools(&base);
    let recipe = fixture::recipe();
    let tool = reify_synth::workflow::compile(&recipe, &tools).unwrap();
    let proxy = UpstreamProxy::new().unwrap();
    for args in [
        json!({"query":42,"title":"x"}),
        json!({"query":"x"}),
        json!({"query":"x","title":"x","extra":1}),
        json!({"query":"x".repeat(WorkflowSpec::MAX_ARGUMENT_BYTES),"title":"x"}),
    ] {
        assert!(
            proxy
                .execute(&tool, &args, &AuthContext::default())
                .await
                .is_err()
        );
    }
    let mut recipe = recipe;
    recipe.steps[2].bindings[1].source =
        serde_json::from_value(json!({"from":"input","path":"$.missing"})).unwrap();
    let tool = reify_synth::workflow::compile(&recipe, &tools).unwrap();
    assert!(
        proxy
            .execute(&tool, &arguments(), &AuthContext::default())
            .await
            .is_err()
    );
    let mut tools = tools;
    tools[2]
        .execution
        .required_auth_keys
        .push("authorization".into());
    let tool = reify_synth::workflow::compile(&fixture::recipe(), &tools).unwrap();
    assert!(
        proxy
            .execute(&tool, &arguments(), &AuthContext::default())
            .await
            .is_err()
    );
    let auth = AuthContext {
        authorization_header: Some("Bearer expired".into()),
        expires_at: Some(chrono::Utc::now() - chrono::Duration::seconds(1)),
        ..Default::default()
    };
    assert!(proxy.execute(&tool, &arguments(), &auth).await.is_err());
    assert!(state.requests.lock().unwrap().is_empty());
    task.abort();
}
#[tokio::test]
async fn declared_response_schema_is_enforced_before_a_dependent_request() {
    let (base, state, task) = upstream(false).await;
    let mut tools = fixture::tools(&base);
    tools[0].definition.output_schema = Some(json!({"type":"object","required":["missing"]}));
    let tool = reify_synth::workflow::compile(&fixture::recipe(), &tools).unwrap();
    let response = UpstreamProxy::new()
        .unwrap()
        .execute(&tool, &arguments(), &AuthContext::default())
        .await
        .unwrap();
    assert!(response.result.is_error);
    assert_eq!(
        content(&response.result)["reason"],
        "step_response_schema_mismatch"
    );
    assert_eq!(state.requests.lock().unwrap().len(), 1);
    task.abort();
}
#[tokio::test]
async fn bootstrap_publishes_an_isolated_typed_macro_and_one_final_json_or_sse_result() {
    let (base, state, task) = upstream(false).await;
    let server = ReifyServer::with_builder(Arc::new(NoBuild));
    let source = app(&base, AuthContext::default());
    let created_at = source.created_at;
    let key = CacheKey::from_target(&source.target);
    server.store().insert(key, source).await.unwrap();
    let original = server
        .mount(Target::new(&base, None).unwrap())
        .await
        .unwrap();
    let mut tokens = Vec::new();
    for accept in ["application/json", "text/event-stream"] {
        let (status, _, body) = rpc(
            &server,
            "reify",
            json!({"url":base,"workflow":fixture::recipe()}),
            None,
            "application/json",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let body: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(body["result"]["isError"], false, "{body}");
        assert_eq!(
            body["result"]["structuredContent"]["tools"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        let token = body["result"]["structuredContent"]["mount"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_ne!(token, original.token);
        assert_eq!(
            body["result"]["structuredContent"]["primaryToolName"],
            "find_and_save"
        );
        assert_eq!(
            body["result"]["structuredContent"]["tools"][0]["annotations"]["destructiveHint"],
            true
        );
        let (status, headers, result) =
            rpc(&server, "find_and_save", arguments(), Some(&token), accept).await;
        assert_eq!(status, StatusCode::OK, "{result}");
        assert_eq!(headers["x-reify-cache"], "MISS");
        let result = if accept == "text/event-stream" {
            assert_eq!(result.matches("event: message").count(), 1);
            assert!(!result.contains("notifications/message"));
            let data = result
                .lines()
                .find_map(|line| line.strip_prefix("data: "))
                .unwrap();
            serde_json::from_str::<Value>(data).unwrap()
        } else {
            serde_json::from_str(&result).unwrap()
        };
        assert_eq!(result["result"]["isError"], false);
        assert_eq!(
            result["result"]["structuredContent"],
            json!({"result":{"id":42,"ok":true},"completedSteps":["search","inspect","save"]})
        );
        assert!(!result.to_string().contains("intermediate-secret"));
        tokens.push(token);
    }
    assert_eq!(tokens[0], tokens[1]);
    let reloaded = server
        .mount(Target::new(&base, None).unwrap())
        .await
        .unwrap();
    assert_eq!(reloaded.token, original.token);
    assert_eq!(reloaded.app.created_at, created_at);
    assert_eq!(reloaded.app.tools.len(), 3);
    assert_eq!(state.requests.lock().unwrap().len(), 6);
    task.abort();
}
#[tokio::test]
async fn invalid_recipes_and_capacity_do_not_replace_source_generations_or_execute_calls() {
    let (base, state, task) = upstream(false).await;
    let store = ServerStore::with_limits(
        std::num::NonZeroUsize::new(1).unwrap(),
        std::num::NonZeroUsize::new(1).unwrap(),
    )
    .unwrap();
    let server = ReifyServer::with_builder_and_store(Arc::new(NoBuild), store);
    let source = app(&base, AuthContext::default());
    let key = CacheKey::from_target(&source.target);
    server.store().insert(key, source).await.unwrap();
    let mut recipe = fixture::recipe();
    recipe.steps[0].tool = "missing".into();
    let (status, _, body) = rpc(
        &server,
        "reify",
        json!({"url":base,"workflow":recipe}),
        None,
        "application/json",
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let mut invalid_mirrors = fixture::recipe();
    invalid_mirrors.input_schema["properties"]["query"]["x-mcp-header"] = json!("bad\nheader");
    let (status, _, body) = rpc(
        &server,
        "reify",
        json!({"url":base,"workflow":invalid_mirrors}),
        None,
        "application/json",
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, _, body) = rpc(
        &server,
        "reify",
        json!({"url":base,"workflow":fixture::recipe()}),
        None,
        "application/json",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["result"]["isError"],
        true
    );
    assert_eq!(server.store().snapshot(&key).await.unwrap().tools.len(), 3);
    assert!(state.requests.lock().unwrap().is_empty());
    task.abort();
}

#[tokio::test]
async fn read_only_macro_bypasses_warm_anonymous_get_representations() {
    let (base, state, task) = upstream(false).await;
    let tools = fixture::tools(&base);
    let proxy = UpstreamProxy::new().unwrap();
    let auth = AuthContext::default();
    let warm = proxy
        .execute(&tools[0], &json!({"query":"rust & café"}), &auth)
        .await
        .unwrap();
    assert!(!warm.result.is_error);
    let cached = proxy
        .execute(&tools[0], &json!({"query":"rust & café"}), &auth)
        .await
        .unwrap();
    assert_eq!(cached.cache_status.as_str(), "HIT");
    let mut recipe = fixture::recipe();
    recipe.steps.truncate(2);
    recipe.output =
        serde_json::from_value(json!({"from":"step","step":"inspect","path":"$.id"})).unwrap();
    let macro_tool = reify_synth::workflow::compile(&recipe, &tools).unwrap();
    assert!(!macro_tool.is_mutation);
    for _ in 0..2 {
        let result = proxy
            .execute(&macro_tool, &arguments(), &auth)
            .await
            .unwrap();
        assert!(!result.result.is_error);
        assert_eq!(content(&result.result)["result"], 42);
        assert_eq!(result.cache_status.as_str(), "MISS");
    }
    assert_eq!(state.requests.lock().unwrap().len(), 5);
    assert_eq!(
        state
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|(url, _)| url.starts_with("/search"))
            .count(),
        3
    );
    task.abort();
}

#[tokio::test]
async fn workflows_accept_empty_post_and_delete_results_as_null() {
    for method in ["POST", "DELETE"] {
        for mode in ["no_content", "empty_mutation"] {
            let (base, state, task) = upstream(false).await;
            *state.fail.lock().unwrap() = Some(mode);
            let mut tools = fixture::tools(&base);
            tools[2].execution.http_method = method.into();
            let mut recipe = fixture::recipe();
            recipe.output =
                serde_json::from_value(json!({"from":"step","step":"save","path":"$"})).unwrap();
            let tool = reify_synth::workflow::compile(&recipe, &tools).unwrap();
            let response = UpstreamProxy::new()
                .unwrap()
                .execute(&tool, &arguments(), &AuthContext::default())
                .await
                .unwrap();
            assert!(
                !response.result.is_error,
                "{method} {mode}: {:?}",
                response.result
            );
            assert_eq!(content(&response.result)["result"], Value::Null);
            assert_eq!(state.requests.lock().unwrap().len(), 3);
            task.abort();
        }
    }
}
#[tokio::test]
async fn workflow_retries_reads_before_writes_and_never_retries_after_writes() {
    let (base, state, task) = upstream(false).await;
    *state.fail.lock().unwrap() = Some("transient_read");
    let tools = fixture::tools(&base);
    let tool = reify_synth::workflow::compile(&fixture::recipe(), &tools).unwrap();
    let response = UpstreamProxy::new()
        .unwrap()
        .execute(&tool, &arguments(), &AuthContext::default())
        .await
        .unwrap();
    assert!(!response.result.is_error, "{:?}", response.result);
    assert_eq!(state.requests.lock().unwrap().len(), 4);
    task.abort();

    let (base, state, task) = upstream(false).await;
    *state.fail.lock().unwrap() = Some("post_write_read");
    let tools = fixture::tools(&base);
    let mut recipe = fixture::recipe();
    let mut read_again = recipe.steps[0].clone();
    read_again.id = "read_again".into();
    recipe.steps.push(read_again);
    let tool = reify_synth::workflow::compile(&recipe, &tools).unwrap();
    let response = UpstreamProxy::new()
        .unwrap()
        .execute(&tool, &arguments(), &AuthContext::default())
        .await
        .unwrap();
    assert!(response.result.is_error);
    assert_eq!(content(&response.result)["failedStep"], "read_again");
    assert_eq!(content(&response.result)["mayHaveSideEffects"], true);
    assert_eq!(state.requests.lock().unwrap().len(), 4);
    task.abort();
}
struct RecoverySignal(tokio::sync::mpsc::UnboundedSender<Target>);
impl AppBuilder for RecoverySignal {
    fn build(
        &self,
        target: Target,
    ) -> Pin<Box<dyn Future<Output = Result<CachedApp, ReifyError>> + Send + '_>> {
        Box::pin(async move {
            let _ = self.0.send(target.clone());
            Ok(app(target.url.as_str(), AuthContext::default()))
        })
    }
}
#[tokio::test]
async fn drifted_workflow_steps_emit_healing_without_exposing_intermediate_responses() {
    for composed in [false, true] {
        for mode in ["404", "403", "schema", "output_schema"] {
            for accept in ["application/json", "text/event-stream"] {
                let (base, state, task) = upstream(false).await;
                *state.fail.lock().unwrap() = Some(mode);
                let mut tools = fixture::tools(&base);
                if mode == "output_schema" {
                    tools[0].definition.output_schema =
                        Some(json!({"type":"object","required":["missing"]}));
                }
                // Captured source catalogs can contain macros alongside their HTTP tools.
                let mut captured = fixture::recipe();
                captured.name = "captured_find_and_save".into();
                tools.push(reify_synth::workflow::compile(&captured, &tools).unwrap());
                let (entered, mut recovered) = tokio::sync::mpsc::unbounded_channel();
                let server = ReifyServer::with_builder(Arc::new(RecoverySignal(entered)));
                let mut source = app(&base, AuthContext::default());
                source.tools = tools;
                let target = source.target.clone();
                server
                    .store()
                    .insert(CacheKey::from_target(&target), source)
                    .await
                    .unwrap();
                let original = server.mount(target.clone()).await.unwrap();
                let (name, token) = if composed {
                    let (_, _, compiled) = rpc(
                        &server,
                        "reify",
                        json!({"url":base,"workflow":fixture::recipe()}),
                        None,
                        "application/json",
                    )
                    .await;
                    let compiled: Value = serde_json::from_str(&compiled).unwrap();
                    (
                        "find_and_save",
                        compiled["result"]["structuredContent"]["mount"]
                            .as_str()
                            .unwrap()
                            .to_owned(),
                    )
                } else {
                    ("captured_find_and_save", original.token.clone())
                };
                let (_, _, body) = rpc(&server, name, arguments(), Some(&token), accept).await;
                assert!(body.contains("completedSteps"), "{body}");
                assert!(body.contains("failedStep"));
                assert!(!body.contains("private-error-body"));
                assert_eq!(
                    tokio::time::timeout(Duration::from_secs(5), recovered.recv())
                        .await
                        .unwrap()
                        .unwrap(),
                    target
                );
                tokio::time::timeout(Duration::from_secs(5), async {
                    loop {
                        let current = server.mount(target.clone()).await.unwrap();
                        if !Arc::ptr_eq(&current.app, &original.app) {
                            break;
                        }
                        tokio::task::yield_now().await;
                    }
                })
                .await
                .unwrap();
                if composed {
                    let (_, _, second) =
                        rpc(&server, name, arguments(), Some(&token), accept).await;
                    assert!(
                        second.contains("failedStep"),
                        "recipe must survive successful source healing: {second}"
                    );
                }
                assert_eq!(
                    state.requests.lock().unwrap().len(),
                    if composed { 2 } else { 1 }
                );
                task.abort();
            }
        }
    }
}
