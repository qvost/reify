//! One bounded invocation owns the entire sequential workflow and its admission.
use super::*;
use reify_core::domain::workflow::{WorkflowSpec, json_size};
use reify_synth::{compiler::PreparedTool, workflow::PreparedWorkflow};
use std::sync::LazyLock;
use tokio::sync::Semaphore;

pub(super) fn shared_slots() -> Arc<Semaphore> {
    static SLOTS: LazyLock<Arc<Semaphore>> = LazyLock::new(|| Arc::new(Semaphore::new(64)));
    Arc::clone(&SLOTS)
}

impl UpstreamProxy {
    pub(super) async fn execute_workflow(
        &self,
        prepared: &PreparedTool,
        input: &Value,
        auth: &AuthContext,
        headers: &http::HeaderMap,
    ) -> Result<ProxyResponse, ReifyError> {
        let _permit = Arc::clone(&self.workflow_slots)
            .try_acquire_owned()
            .map_err(|_| ReifyError::CapacityExceeded("workflow invocation admission"))?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        let pipeline = prepared
            .pipeline()
            .ok_or_else(|| failure("missing prepared workflow"))?;
        json_size(input, WorkflowSpec::MAX_ARGUMENT_BYTES)?;
        prepared.validate_arguments(input)?;
        pipeline.preflight(input)?;
        // Resolve every origin before dispatch, including steps with response-bound arguments.
        tokio::time::timeout_at(deadline, async {
            for step in &pipeline.steps {
                if let Some(bridge) = &self.bridge {
                    let url = url::Url::parse(&step.step.tool.execution.upstream_url_template)
                        .map_err(|_| failure("invalid workflow origin"))?;
                    let current = bridge.auth_for(&url).await?.unwrap_or_default();
                    Self::validate_auth(&step.step.tool, &current, &current.to_headers()?)?;
                } else {
                    Self::validate_auth(&step.step.tool, auth, headers)?;
                }
            }
            Ok::<_, ReifyError>(())
        })
        .await
        .map_err(|_| failure("workflow preflight deadline exceeded"))??;
        let mut run = Run {
            completed: Vec::new(),
            current: None,
            may_have_side_effects: false,
            responses: Vec::new(),
            bytes: 0,
            deadline,
        };
        let _mutations: Vec<_> = pipeline
            .steps
            .iter()
            .filter(|step| step.step.tool.is_mutation)
            .map(|step| {
                url::Url::parse(&step.step.tool.execution.upstream_url_template)
                    .map(|url| self.origin_mutation_guard(&url))
            })
            .collect::<Result<_, _>>()
            .map_err(|_| failure("invalid workflow origin"))?;
        let result = tokio::time::timeout_at(
            deadline,
            self.run_workflow(pipeline, input, auth, headers, &mut run),
        )
        .await;
        Ok(match result {
            Ok(Ok(value)) => result_with_content(200, ContentBlock::Json { json: value }),
            Ok(Err(reason)) => run.failure(reason),
            Err(_) => run.failure("deadline_exceeded"),
        })
    }
    async fn observe_workflow_step(&self, status: u16, content: &[ContentBlock]) {
        let Some(context) = &self.execution else {
            return;
        };
        let Some(generation) = context.generation.upgrade() else {
            return;
        };
        if !context
            .store
            .current(&context.key)
            .await
            .is_some_and(|current| Arc::ptr_eq(&current, &generation))
        {
            return;
        }
        let Some((key, recovery)) = &context.recovery else {
            return;
        };
        let Some(source) = recovery.upgrade() else {
            return;
        };
        let Some(event) = crate::healing::detect(*key, status, content) else {
            return;
        };
        if context
            .store
            .current(key)
            .await
            .is_some_and(|current| Arc::ptr_eq(&current, &source))
        {
            context.healing.submit_observed(event, &source);
        }
    }

    async fn run_workflow(
        &self,
        pipeline: &PreparedWorkflow,
        input: &Value,
        auth: &AuthContext,
        headers: &http::HeaderMap,
        run: &mut Run,
    ) -> Result<Value, &'static str> {
        for (index, step) in pipeline.steps.iter().enumerate() {
            run.current = Some(step.step.id.clone());
            if tokio::time::Instant::now() >= run.deadline {
                return Err("deadline_exceeded");
            }
            let arguments = pipeline
                .arguments(index, input, &run.responses)
                .map_err(|_| "invalid_step_arguments")?;
            if tokio::time::Instant::now() >= run.deadline {
                return Err("deadline_exceeded");
            }
            // Conservatively mark before dispatch: a lost response may follow a
            // successful write. Neither this layer nor HTTP retries the workflow.
            run.may_have_side_effects |= step.step.tool.is_mutation;
            let response = self
                .execute_single_prepared(
                    &step.step.tool,
                    &step.renderer,
                    &arguments,
                    auth,
                    headers,
                    RequestPolicy::Workflow {
                        deadline: run.deadline,
                        retry: !run.may_have_side_effects,
                    },
                    None,
                )
                .await
                .map_err(|_| "upstream_invocation_failed")?;
            self.observe_workflow_step(response.status, &response.result.content)
                .await;
            if response.result.is_error || !(200..300).contains(&response.status) {
                return Err("upstream_step_failed");
            }
            let mut content = response.result.content.into_iter();
            let value = match (content.next(), content.next()) {
                (Some(ContentBlock::Json { json }), None) => json,
                (Some(ContentBlock::Text { text }), None)
                    if step.step.tool.is_mutation
                        && (response.status == 204 || text.is_empty()) =>
                {
                    Value::Null
                }
                _ => return Err("step_response_is_not_json"),
            };
            let bytes = json_size(
                &value,
                WorkflowSpec::MAX_RESPONSE_BYTES.saturating_sub(run.bytes),
            )
            .map_err(|_| "response_budget_exceeded")?;
            run.bytes += bytes;
            // Ordinary tools need not declare an output schema. Where present,
            // the prepared step validator enforces it before any dependent call.
            if step.validate_response(&value).is_err() {
                self.observe_workflow_step(
                    200,
                    &[ContentBlock::Text {
                        text: "Upstream output does not match the tool's output schema".into(),
                    }],
                )
                .await;
                return Err("step_response_schema_mismatch");
            }
            run.responses.push(value);
            run.completed.push(step.step.id.clone());
        }
        run.current = None;
        pipeline
            .result(input, &run.responses)
            .map_err(|_| "invalid_workflow_output")
    }
}
// A recipe pins source plans. An old recipe must not heal a newer, different catalog.
pub(super) fn source_matches(
    recipe: &crate::store::CachedApp,
    source: &crate::store::CachedApp,
) -> bool {
    recipe
        .tools
        .iter()
        .filter_map(|tool| tool.execution.pipeline.as_ref())
        .flat_map(|pipeline| &pipeline.steps)
        .all(|step| {
            source
                .tools
                .iter()
                .filter(|tool| tool.definition.name == step.tool.definition.name)
                .any(|tool| {
                    let mut tool = tool.clone();
                    reify_synth::workflow::strip_observed_examples(&mut tool);
                    tool == step.tool
                })
        })
}

struct Run {
    completed: Vec<String>,
    current: Option<String>,
    may_have_side_effects: bool,
    responses: Vec<Value>,
    bytes: usize,
    deadline: tokio::time::Instant,
}
impl Run {
    fn failure(&self, reason: &'static str) -> ProxyResponse {
        // Deliberately exclude upstream bodies, dynamic arguments, credentials,
        // URLs and validation details from an externally visible partial result.
        let mut result = result_with_content(
            200,
            ContentBlock::Json {
                json: json!({
                    "completedSteps":self.completed,
                    "failedStep":self.current,
                    "mayHaveSideEffects":self.may_have_side_effects,
                    "reason":reason,
                }),
            },
        );
        result.result.is_error = true;
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reify_core::domain::workflow::WorkflowRecipe;
    use tokio::sync::{Notify, oneshot};

    fn compiled(base: &str) -> CompiledTool {
        let step: CompiledTool = serde_json::from_value(json!({
            "definition":{"name":"create","description":"test","inputSchema":{"type":"object","properties":{}}},
            "execution":{"upstream_url_template":format!("{base}/create"),"http_method":"POST","query_param_mappings":{},"body_template":null,"required_auth_keys":[]}
        })).unwrap();
        compile_twice(step)
    }

    fn compile_twice(step: CompiledTool) -> CompiledTool {
        let recipe: WorkflowRecipe = serde_json::from_value(json!({
            "name":"twice","description":"Create then create.","inputSchema":{"type":"object","properties":{}},
            "steps":[{"id":"first","tool":"create"},{"id":"second","tool":"create"}],
            "output":{"from":"step","step":"second","path":"$"}
        })).unwrap();
        reify_synth::workflow::compile(&recipe, &[step]).unwrap()
    }

    #[test]
    fn source_matching_ignores_only_stripped_observed_examples() {
        let mut source_tool = compiled("https://example.test")
            .execution
            .pipeline
            .unwrap()
            .steps
            .remove(0)
            .tool;
        source_tool.definition.metadata = Some(reify_core::mcp::ToolMetadata {
            tags: vec!["observed".into()],
            source_endpoint: None,
        });
        source_tool.definition.input_schema = json!({
            "type":"object","properties":{"label":{"type":"string","examples":["public"]}}
        });
        source_tool.definition.output_schema = Some(json!({
            "type":"object","properties":{"label":{"type":"string","examples":["result"]}}
        }));
        let app = |tools| crate::store::CachedApp {
            target: reify_core::domain::Target::new("https://example.test", None).unwrap(),
            tools,
            auth: AuthContext::default(),
            created_at: Instant::now(),
            ttl: Duration::from_secs(60),
            rendered_document: None,
        };
        let recipe = app(vec![compile_twice(source_tool.clone())]);
        let source = app(vec![source_tool.clone()]);
        assert!(source_matches(&recipe, &source));

        let mut changed = source.clone();
        changed.tools[0].definition.input_schema["properties"]["label"]["examples"] =
            json!(["different"]);
        changed.tools[0].definition.output_schema.as_mut().unwrap()["properties"]["label"]["examples"] =
            json!(["different"]);
        assert!(source_matches(&recipe, &changed));

        let mut changed = source.clone();
        changed.tools[0].execution.upstream_url_template = "https://other.test/create".into();
        assert!(!source_matches(&recipe, &changed));

        let mut changed = source.clone();
        changed.tools[0]
            .execution
            .required_auth_keys
            .push("authorization".into());
        assert!(!source_matches(&recipe, &changed));

        let mut changed = source;
        changed.tools[0].definition.input_schema["properties"]["label"]["type"] = json!("number");
        assert!(!source_matches(&recipe, &changed));

        source_tool.definition.metadata.as_mut().unwrap().tags = vec!["openapi".into()];
        let recipe = app(vec![compile_twice(source_tool.clone())]);
        let mut source = app(vec![source_tool]);
        assert!(source_matches(&recipe, &source));
        source.tools[0].definition.input_schema["properties"]["label"]["examples"] =
            json!(["different"]);
        assert!(!source_matches(&recipe, &source));
    }

    async fn stalled_upstream() -> (String, Arc<Notify>, tokio::task::JoinHandle<()>) {
        let received = Arc::new(Notify::new());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let handler_received = Arc::clone(&received);
        let router = axum::Router::new().route(
            "/create",
            axum::routing::post(move || {
                let received = Arc::clone(&handler_received);
                async move {
                    received.notify_one();
                    std::future::pending::<String>().await
                }
            }),
        );
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        (base, received, task)
    }
    #[tokio::test]
    async fn admission_follows_the_owned_invocation_and_cancellation_releases_it() {
        let (base, received, server) = stalled_upstream().await;
        let tool = compiled(&base);
        let mut proxy = UpstreamProxy::new().unwrap();
        proxy.workflow_slots = Arc::new(Semaphore::new(1));
        let proxy = Arc::new(proxy);
        let worker = Arc::clone(&proxy);
        let worker_tool = tool.clone();
        let first = tokio::spawn(async move {
            worker
                .execute(&worker_tool, &json!({}), &AuthContext::default())
                .await
        });
        tokio::time::timeout(Duration::from_secs(3), received.notified())
            .await
            .unwrap();
        assert_eq!(proxy.workflow_slots.available_permits(), 0);
        assert!(matches!(
            proxy
                .execute(&tool, &json!({}), &AuthContext::default())
                .await,
            Err(ReifyError::CapacityExceeded(
                "workflow invocation admission"
            ))
        ));
        let before = proxy.cache.key(false, &format!("{base}/read"));
        first.abort();
        assert!(matches!(first.await, Err(error) if error.is_cancelled()));
        assert_eq!(proxy.workflow_slots.available_permits(), 1);
        let after = proxy.cache.key(false, &format!("{base}/read"));
        assert_ne!(
            before, after,
            "cancellation must fence cache fills from inside the mutation window"
        );
        server.abort();
    }
    #[tokio::test]
    async fn one_deadline_cancels_the_sequence_and_reports_an_ambiguous_write() {
        let (base, received, server) = stalled_upstream().await;
        let tool = compiled(&base);
        let mut proxy = UpstreamProxy::new().unwrap();
        proxy.workflow_slots = Arc::new(Semaphore::new(1));
        let slots = Arc::clone(&proxy.workflow_slots);
        let (tx, rx) = oneshot::channel();
        let task = tokio::spawn(async move {
            let result = proxy
                .execute(&tool, &json!({}), &AuthContext::default())
                .await;
            assert!(tx.send(result).is_ok());
        });
        tokio::time::timeout(Duration::from_secs(3), received.notified())
            .await
            .unwrap();
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(21)).await;
        let response = rx.await.unwrap().unwrap();
        assert!(response.result.is_error);
        let ContentBlock::Json { json } = &response.result.content[0] else {
            panic!("expected failure report")
        };
        assert_eq!(json["completedSteps"], json!([]));
        assert_eq!(json["failedStep"], "first");
        assert_eq!(json["mayHaveSideEffects"], true);
        assert!(matches!(
            json["reason"].as_str(),
            Some("deadline_exceeded" | "upstream_invocation_failed")
        ));
        assert_eq!(slots.available_permits(), 1);
        task.await.unwrap();
        server.abort();
    }
    #[tokio::test]
    async fn later_known_invalid_arguments_prevent_an_earlier_mutation() {
        let (base, _, server) = stalled_upstream().await;
        let mut tool = compiled(&base);
        let pipeline = tool.execution.pipeline.as_mut().unwrap();
        pipeline.steps[1].arguments = json!({"unexpected":true});
        let response = UpstreamProxy::new()
            .unwrap()
            .execute(&tool, &json!({}), &AuthContext::default())
            .await;
        assert!(matches!(
            response,
            Err(ReifyError::SchemaValidationError(_))
        ));
        server.abort();
    }
    #[tokio::test]
    async fn each_http_step_honors_the_remaining_run_deadline() {
        let (base, _, server) = stalled_upstream().await;
        let tool = compiled(&base);
        let prepared = PreparedTool::new(&tool).unwrap();
        let mut run = Run {
            completed: Vec::new(),
            current: None,
            may_have_side_effects: false,
            responses: Vec::new(),
            bytes: 0,
            deadline: tokio::time::Instant::now() + Duration::from_millis(80),
        };
        let result = tokio::time::timeout(
            Duration::from_millis(500),
            UpstreamProxy::new().unwrap().run_workflow(
                prepared.pipeline().unwrap(),
                &json!({}),
                &AuthContext::default(),
                &http::HeaderMap::new(),
                &mut run,
            ),
        )
        .await;
        assert_eq!(result.unwrap(), Err("upstream_invocation_failed"));
        server.abort();
    }
    #[tokio::test]
    async fn every_bridge_step_is_preflighted_before_any_mutation() {
        let (base, received, server) = stalled_upstream().await;
        let mut tool = compiled(&base);
        tool.execution.pipeline.as_mut().unwrap().steps[1]
            .tool
            .execution
            .required_auth_keys
            .push("authorization".into());
        let bridge = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let bridge_url = format!("http://{}/", bridge.local_addr().unwrap());
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = calls.clone();
        let router = axum::Router::new().route(
            "/session/auth",
            axum::routing::get(move || {
                let calls = counted.clone();
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    axum::Json(json!({"auth":null}))
                }
            }),
        );
        let bridge = tokio::spawn(async move { axum::serve(bridge, router).await.unwrap() });
        let mut proxy = UpstreamProxy::new().unwrap();
        proxy.bridge = Some(
            reify_bridge::BridgeClient::with_endpoint(
                "workflow-token-0000".into(),
                bridge_url.parse().unwrap(),
            )
            .unwrap(),
        );
        assert!(
            proxy
                .execute(&tool, &json!({}), &AuthContext::default())
                .await
                .is_err()
        );
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert!(
            tokio::time::timeout(Duration::from_millis(30), received.notified())
                .await
                .is_err()
        );
        bridge.abort();
        server.abort();
    }
}
