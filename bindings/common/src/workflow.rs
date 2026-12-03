//! Bounded in-process execution for compiled workflow tools.
use crate::{Transport, TransportOptions, bounded, decode, encode};
use http::{HeaderName, HeaderValue};
use reify_core::{
    ReifyError,
    domain::{CompiledTool, ToolKind, workflow::WorkflowSpec},
};
use reify_synth::compiler::PreparedTool;
use serde_json::{Value, json};
use std::{collections::HashMap, sync::LazyLock, time::Duration};
use tokio::{sync::Semaphore, time::Instant};
use url::Url;

const MAX_WORKFLOW_TIMEOUT_MS: u32 = 20_000;
const MAX_CREDENTIALS_BYTES: usize = 64 * 1024;
const MAX_WORKFLOW_CALLS: usize = 64;
static WORKFLOW_CALLS: LazyLock<Semaphore> = LazyLock::new(|| Semaphore::new(MAX_WORKFLOW_CALLS));

type HeadersByOrigin = HashMap<String, Vec<(String, String)>>;

struct WorkflowCall {
    plan: PreparedTool,
    credentials: HeadersByOrigin,
    transport: Transport,
    deadline: Instant,
}

struct Progress {
    completed: Vec<String>,
    current: Option<String>,
    may_have_side_effects: bool,
    responses: Vec<Value>,
    response_bytes: usize,
}

impl WorkflowCall {
    fn new(
        workflow_json: &str,
        credentials_json: &str,
        timeout_ms: u32,
    ) -> Result<Self, ReifyError> {
        bounded(credentials_json)?;
        if credentials_json.len() > MAX_CREDENTIALS_BYTES {
            return Err(ReifyError::CapacityExceeded("workflow credentials"));
        }
        if !(1..=MAX_WORKFLOW_TIMEOUT_MS).contains(&timeout_ms) {
            return Err(ReifyError::ProtocolViolation(
                "invalid workflow timeout".into(),
            ));
        }
        let deadline = Instant::now() + Duration::from_millis(u64::from(timeout_ms));

        let tool: CompiledTool = decode(workflow_json)?;
        if tool.execution_mode != ToolKind::Workflow {
            return Err(ReifyError::ProtocolViolation(
                "expected a compiled workflow".into(),
            ));
        }
        let plan = PreparedTool::new(&tool)?;
        let pipeline = plan
            .pipeline()
            .ok_or_else(|| ReifyError::SchemaValidationError("missing workflow plan".into()))?;
        let credentials: HeadersByOrigin = decode(credentials_json)?;
        if credentials.len() > WorkflowSpec::MAX_STEPS {
            return Err(ReifyError::CapacityExceeded("workflow credential origins"));
        }
        validate_credentials(pipeline, &credentials)?;

        let connect_timeout_ms = timeout_ms.min(TransportOptions::default().connect_timeout_ms);
        let transport = Transport::new(TransportOptions {
            timeout_ms,
            connect_timeout_ms,
            max_response_bytes: WorkflowSpec::MAX_RESPONSE_BYTES as u32,
        })?;
        Ok(Self {
            plan,
            credentials,
            transport,
            deadline,
        })
    }

    async fn execute(self, arguments_json: &str) -> Result<String, ReifyError> {
        let _permit = WORKFLOW_CALLS
            .try_acquire()
            .map_err(|_| ReifyError::CapacityExceeded("workflow invocations"))?;
        let input: Value = decode(arguments_json)?;
        self.plan.validate_arguments(&input)?;
        let prepared = self
            .plan
            .pipeline()
            .ok_or_else(|| ReifyError::SchemaValidationError("missing workflow plan".into()))?;
        prepared.preflight(&input)?;

        let mut progress = Progress {
            completed: Vec::with_capacity(prepared.steps.len()),
            current: None,
            may_have_side_effects: false,
            responses: Vec::with_capacity(prepared.steps.len()),
            response_bytes: 0,
        };
        let result = tokio::time::timeout_at(
            self.deadline,
            self.run_steps(prepared, &input, &mut progress),
        )
        .await;

        match result {
            Ok(Ok(value)) => encode(&value),
            Ok(Err(reason)) => encode(&failure(&progress, reason)),
            Err(_) => encode(&failure(&progress, "deadline_exceeded")),
        }
    }

    async fn run_steps(
        &self,
        prepared: &reify_synth::workflow::PreparedWorkflow,
        input: &Value,
        progress: &mut Progress,
    ) -> Result<Value, &'static str> {
        for (index, step) in prepared.steps.iter().enumerate() {
            progress.current = Some(step.step.id.clone());
            if Instant::now() >= self.deadline {
                return Err("deadline_exceeded");
            }

            let arguments = prepared
                .arguments(index, input, &progress.responses)
                .map_err(|_| "invalid_step_arguments")?;
            let rendered = step
                .renderer
                .render(&arguments)
                .map_err(|_| "invalid_step_arguments")?;
            let request = crate::encode_rendered_request(&step.step.tool, rendered)
                .map_err(|_| "invalid_step_arguments")?;
            let origin = request.url.origin().ascii_serialization();
            let pinned_url = Url::parse(&step.step.tool.execution.upstream_url_template)
                .map_err(|_| "invalid_step_arguments")?;
            if origin != pinned_url.origin().ascii_serialization() {
                return Err("invalid_step_arguments");
            }
            let mut headers = self.credentials.get(&origin).cloned().unwrap_or_default();
            add_content_type(&mut headers, request.content_type)
                .map_err(|_| "invalid_step_arguments")?;
            let headers_json =
                serde_json::to_string(&headers).map_err(|_| "invalid_step_arguments")?;
            let pending = self
                .transport
                .prepare(
                    &request.method,
                    request.url.as_str(),
                    &headers_json,
                    request.body.as_deref().map(str::as_bytes),
                )
                .map_err(|_| "upstream_invocation_failed")?;

            progress.may_have_side_effects |= step.step.tool.is_mutation;
            let response = pending
                .execute()
                .await
                .map_err(|_| "upstream_invocation_failed")?;
            if !(200..300).contains(&response.status) {
                return Err("upstream_step_failed");
            }
            let value: Value = if step.step.tool.is_mutation
                && (response.status == 204 || response.body.is_empty())
            {
                Value::Null
            } else {
                serde_json::from_slice(&response.body).map_err(|_| "step_response_is_not_json")?
            };
            let bytes = reify_core::domain::workflow::json_size(
                &value,
                WorkflowSpec::MAX_RESPONSE_BYTES.saturating_sub(progress.response_bytes),
            )
            .map_err(|_| "response_budget_exceeded")?;
            progress.response_bytes += bytes;
            step.validate_response(&value)
                .map_err(|_| "step_response_schema_mismatch")?;
            progress.responses.push(value);
            progress.completed.push(step.step.id.clone());
        }

        progress.current = None;
        let result = prepared
            .result(input, &progress.responses)
            .map_err(|_| "invalid_workflow_output")?;
        if contains_credentials(&result, &credential_values(&self.credentials)) {
            return Err("invalid_workflow_output");
        }
        Ok(result)
    }
}

fn validate_credentials(
    plan: &reify_synth::workflow::PreparedWorkflow,
    credentials: &HeadersByOrigin,
) -> Result<(), ReifyError> {
    let mut required_origins = HashMap::<String, Vec<String>>::new();
    for step in &plan.steps {
        let url = Url::parse(&step.step.tool.execution.upstream_url_template).map_err(|_| {
            ReifyError::SchemaValidationError("invalid workflow destination".into())
        })?;
        required_origins
            .entry(url.origin().ascii_serialization())
            .or_default()
            .extend(step.step.tool.execution.required_auth_keys.iter().cloned());
    }
    for (origin, headers) in credentials {
        let parsed = Url::parse(origin).map_err(|_| header_error())?;
        if parsed.origin().ascii_serialization() != *origin
            || parsed.path() != "/"
            || parsed.query().is_some()
            || parsed.fragment().is_some()
            || parsed.username() != ""
            || parsed.password().is_some()
            || !required_origins.contains_key(origin)
        {
            return Err(header_error());
        }
        validate_header_pairs(headers)?;
    }
    for (origin, required) in required_origins {
        let names = credentials
            .get(&origin)
            .into_iter()
            .flatten()
            .map(|(name, _)| name.to_ascii_lowercase())
            .collect::<Vec<_>>();
        if required.iter().any(|required| {
            !names
                .iter()
                .any(|name| name == &required.to_ascii_lowercase())
        }) {
            return Err(ReifyError::TenantAccessDenied);
        }
    }
    Ok(())
}

fn validate_header_pairs(headers: &[(String, String)]) -> Result<(), ReifyError> {
    const MAX_HEADERS: usize = 128;
    const MAX_HEADER_BYTES: usize = 64 * 1024;
    if headers.len() > MAX_HEADERS
        || headers
            .iter()
            .map(|(name, value)| name.len().saturating_add(value.len()))
            .sum::<usize>()
            > MAX_HEADER_BYTES
    {
        return Err(ReifyError::CapacityExceeded("workflow request headers"));
    }
    for (name, value) in headers {
        let name = HeaderName::from_bytes(name.as_bytes()).map_err(|_| header_error())?;
        HeaderValue::from_str(value).map_err(|_| header_error())?;
        if matches!(
            name.as_str(),
            "host"
                | "connection"
                | "upgrade"
                | "content-length"
                | "transfer-encoding"
                | "te"
                | "trailer"
                | "keep-alive"
        ) || name.as_str().starts_with("proxy-")
        {
            return Err(header_error());
        }
    }
    Ok(())
}

fn add_content_type(
    headers: &mut Vec<(String, String)>,
    content_type: Option<&'static str>,
) -> Result<(), ReifyError> {
    let Some(content_type) = content_type else {
        return Ok(());
    };
    let mut existing = headers
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("content-type"));
    if let Some((_, value)) = existing.next() {
        if existing.next().is_some() || !value.eq_ignore_ascii_case(content_type) {
            return Err(header_error());
        }
    } else {
        headers.push(("content-type".into(), content_type.into()));
    }
    Ok(())
}

fn failure(progress: &Progress, reason: &'static str) -> Value {
    json!({
        "isError": true,
        "completedSteps": progress.completed,
        "failedStep": progress.current,
        "mayHaveSideEffects": progress.may_have_side_effects,
        "reason": reason,
    })
}

fn credential_values(credentials: &HeadersByOrigin) -> Vec<&str> {
    let mut values = Vec::new();
    for (name, value) in credentials.values().flatten() {
        values.push(value.as_str());
        if name.eq_ignore_ascii_case("authorization") {
            values.extend(value.split_whitespace().skip(1));
        } else if name.eq_ignore_ascii_case("cookie") {
            values.extend(
                value
                    .split(';')
                    .filter_map(|pair| pair.split_once('=').map(|(_, value)| value.trim())),
            );
        }
    }
    values.retain(|value| !value.is_empty());
    values
}

fn contains_credentials(value: &Value, credentials: &[&str]) -> bool {
    let contains = |text: &str| {
        credentials
            .iter()
            .any(|credential| text.contains(credential))
    };
    match value {
        Value::Object(object) => object
            .iter()
            .any(|(name, child)| contains(name) || contains_credentials(child, credentials)),
        Value::Array(values) => values
            .iter()
            .any(|value| contains_credentials(value, credentials)),
        Value::String(value) => contains(value),
        Value::Number(_) | Value::Bool(_) => credentials.contains(&value.to_string().as_str()),
        _ => false,
    }
}

fn header_error() -> ReifyError {
    ReifyError::HeaderParseError("invalid workflow credentials".into())
}

/// Execute a compiled workflow with origin-scoped caller credentials.
///
/// `credentials_json` is an object from exact HTTP origins to header pairs,
/// such as `{"https://example.com":[["authorization","Bearer …"]]}`.
/// One deadline covers preflight and sequential steps. Intermediate responses
/// and credential values never appear in the returned JSON or failure report.
pub async fn execute_workflow_json(
    workflow_json: &str,
    arguments_json: &str,
    credentials_json: &str,
    timeout_ms: u32,
) -> Result<String, ReifyError> {
    WorkflowCall::new(workflow_json, credentials_json, timeout_ms)?
        .execute(arguments_json)
        .await
}
