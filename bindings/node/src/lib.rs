//! Thin Node-API adapters; only owned Rust request data enters the Tokio runtime.
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::todo,
    clippy::unimplemented,
    clippy::unreachable
)]
use napi::{
    Env,
    bindgen_prelude::{Buffer, PromiseRaw, ToNapiValue},
};
use napi_derive::napi;
use reify_bindings::{self as api, Transport, TransportOptions};
use reify_core::ReifyError;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use tokio::runtime::Runtime;

static COMPILER_JOBS: AtomicUsize = AtomicUsize::new(0);

struct CompilerJob;
impl Drop for CompilerJob {
    fn drop(&mut self) {
        COMPILER_JOBS.fetch_sub(1, Ordering::Relaxed);
    }
}

fn node_error(env: &Env, error: ReifyError) -> napi::Error {
    let (code, message) = api::public_error(&error);
    let mapped = (|| {
        let mut error = env.create_error(napi::Error::from_reason(message))?;
        error.set("code", code)?;
        Ok(napi::Error::from(error.into_unknown(env)?))
    })();
    match mapped {
        Ok(error) => error,
        Err(error) => error,
    }
}

fn runtime() -> Result<&'static Runtime, ReifyError> {
    static RUNTIME: OnceLock<Result<Runtime, std::io::Error>> = OnceLock::new();
    RUNTIME
        .get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .max_blocking_threads(8)
                .thread_name("reify-node")
                .enable_all()
                .build()
        })
        .as_ref()
        .map_err(|_| ReifyError::ExecutionError("cannot initialize Node binding runtime".into()))
}

#[napi]
pub fn normalize_target_json(env: Env, url: String, goal: Option<String>) -> napi::Result<String> {
    api::normalize_target_json(&url, goal).map_err(|error| node_error(&env, error))
}

#[napi]
pub fn cache_key(env: Env, url: String, goal: Option<String>) -> napi::Result<String> {
    api::cache_key(&url, goal).map_err(|error| node_error(&env, error))
}

#[napi]
pub fn induce_schema_json(env: Env, samples_json: String) -> napi::Result<String> {
    api::induce_schema_json(&samples_json).map_err(|error| node_error(&env, error))
}

#[napi]
pub fn synthesize_json(
    env: Env,
    url: String,
    frames_json: String,
    goal: Option<String>,
    auth_json: Option<String>,
) -> napi::Result<String> {
    api::synthesize_json(&url, &frames_json, goal, auth_json.as_deref())
        .map_err(|error| node_error(&env, error))
}

#[napi]
pub fn compile_workflow_json(
    env: Env,
    recipe_json: String,
    tools_json: String,
) -> napi::Result<String> {
    api::compile_workflow_json(&recipe_json, &tools_json).map_err(|error| node_error(&env, error))
}

#[napi]
pub fn render_request_json(
    env: Env,
    tool_json: String,
    arguments_json: String,
) -> napi::Result<String> {
    api::render_request_json(&tool_json, &arguments_json).map_err(|error| node_error(&env, error))
}

#[napi]
pub fn parse_document_markdown(
    env: Env,
    html: String,
    url: String,
    section: Option<String>,
) -> napi::Result<String> {
    api::parse_document_markdown(&html, &url, section.as_deref())
        .map_err(|error| node_error(&env, error))
}

#[napi]
pub fn parse_document_links(env: Env, html: String, url: String) -> napi::Result<String> {
    api::parse_document_links(&html, &url).map_err(|error| node_error(&env, error))
}

#[napi]
pub fn parse_document_contacts(env: Env, html: String, url: String) -> napi::Result<String> {
    api::parse_document_contacts(&html, &url).map_err(|error| node_error(&env, error))
}

#[napi]
pub fn lookup_profile(env: Env, url: String, goal: Option<String>) -> napi::Result<String> {
    api::lookup_profile(&url, goal).map_err(|error| node_error(&env, error))
}

#[napi]
pub fn list_profiles(env: Env) -> napi::Result<String> {
    api::list_profiles().map_err(|error| node_error(&env, error))
}

fn offload<'env>(
    env: &'env Env,
    input_sizes: &[usize],
    operation: impl FnOnce() -> Result<String, ReifyError> + Send + 'static,
) -> napi::Result<PromiseRaw<'env, String>> {
    if input_sizes.iter().any(|size| *size > api::MAX_JSON_BYTES) {
        return Err(node_error(
            env,
            ReifyError::CapacityExceeded("binding compiler input"),
        ));
    }
    COMPILER_JOBS
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |count| {
            (count < 8).then_some(count + 1)
        })
        .map_err(|_| node_error(env, ReifyError::CapacityExceeded("binding compiler jobs")))?;
    let job = CompilerJob;
    env.spawn_future_with_callback(
        async move {
            napi::bindgen_prelude::spawn_blocking(move || {
                let _job = job;
                operation()
            })
            .await
            .map_err(|_| napi::Error::from_reason("binding compiler worker unavailable"))
        },
        |env, result| result.map_err(|error| node_error(env, error)),
    )
}

/// Infer a schema on a native worker while the JavaScript event loop continues.
#[napi]
pub fn induce_schema_json_async(
    env: &Env,
    samples_json: String,
) -> napi::Result<PromiseRaw<'_, String>> {
    offload(env, &[samples_json.len()], move || {
        api::induce_schema_json(&samples_json)
    })
}

/// Compile captured traffic on a native worker, preserving the synchronous form.
#[napi]
pub fn synthesize_json_async(
    env: &Env,
    url: String,
    frames_json: String,
    goal: Option<String>,
    auth_json: Option<String>,
) -> napi::Result<PromiseRaw<'_, String>> {
    offload(
        env,
        &[
            url.len(),
            frames_json.len(),
            goal.as_ref().map_or(0, String::len),
            auth_json.as_ref().map_or(0, String::len),
        ],
        move || api::synthesize_json(&url, &frames_json, goal, auth_json.as_deref()),
    )
}

/// Compile an explicit workflow on a native worker.
#[napi]
pub fn compile_workflow_json_async(
    env: &Env,
    recipe_json: String,
    tools_json: String,
) -> napi::Result<PromiseRaw<'_, String>> {
    offload(env, &[recipe_json.len(), tools_json.len()], move || {
        api::compile_workflow_json(&recipe_json, &tools_json)
    })
}

/// Execute a compiled workflow sequentially under one bounded deadline.
#[napi]
pub fn execute_workflow_json_async(
    env: &Env,
    workflow_json: String,
    arguments_json: String,
    credentials_json: Option<String>,
    timeout_ms: Option<f64>,
) -> napi::Result<PromiseRaw<'_, String>> {
    let timeout_ms = option(timeout_ms, 20_000).map_err(|error| node_error(env, error))?;
    if !(1..=20_000).contains(&timeout_ms) {
        return Err(node_error(
            env,
            ReifyError::ProtocolViolation("invalid workflow timeout".into()),
        ));
    }
    let deadline = Instant::now() + Duration::from_millis(u64::from(timeout_ms));
    offload(
        env,
        &[
            workflow_json.len(),
            arguments_json.len(),
            credentials_json.as_ref().map_or(0, String::len),
        ],
        move || {
            let runtime = runtime()?;
            let remaining_ms = deadline
                .saturating_duration_since(Instant::now())
                .as_millis() as u32;
            if remaining_ms == 0 {
                return Err(ReifyError::ExecutionError(
                    "workflow deadline exceeded".into(),
                ));
            }
            runtime.block_on(api::execute_workflow_json(
                &workflow_json,
                &arguments_json,
                credentials_json.as_deref().unwrap_or("{}"),
                remaining_ms,
            ))
        },
    )
}

/// Probe a public HTTP(S) target on a native worker and return bounded metadata.
#[napi]
pub fn probe_url_json_async(
    env: &Env,
    url: String,
    goal: Option<String>,
    timeout_ms: Option<f64>,
) -> napi::Result<PromiseRaw<'_, String>> {
    let timeout_ms = option(timeout_ms, api::default_probe_timeout_ms())
        .map_err(|error| node_error(env, error))?;
    let deadline = Instant::now() + Duration::from_millis(u64::from(timeout_ms));
    offload(
        env,
        &[url.len(), goal.as_ref().map_or(0, String::len)],
        move || {
            let runtime = runtime()?;
            let remaining_ms = remaining_probe_timeout(deadline, timeout_ms)?;
            runtime.block_on(api::probe_url_json(&url, goal, remaining_ms))
        },
    )
}

/// Probe a public target and synthesize its bounded tool catalog asynchronously.
#[napi]
pub fn probe_and_synthesize_json_async(
    env: &Env,
    url: String,
    goal: Option<String>,
    timeout_ms: Option<f64>,
) -> napi::Result<PromiseRaw<'_, String>> {
    let timeout_ms = option(timeout_ms, api::default_probe_timeout_ms())
        .map_err(|error| node_error(env, error))?;
    let deadline = Instant::now() + Duration::from_millis(u64::from(timeout_ms));
    offload(
        env,
        &[url.len(), goal.as_ref().map_or(0, String::len)],
        move || {
            let runtime = runtime()?;
            let remaining_ms = remaining_probe_timeout(deadline, timeout_ms)?;
            runtime.block_on(api::probe_and_synthesize_json(&url, goal, remaining_ms))
        },
    )
}

fn remaining_probe_timeout(deadline: Instant, timeout_ms: u32) -> Result<u32, ReifyError> {
    if !(1..=20_000).contains(&timeout_ms) {
        return Err(ReifyError::ProtocolViolation(
            "invalid probe timeout".into(),
        ));
    }
    let remaining = deadline
        .saturating_duration_since(Instant::now())
        .as_millis() as u32;
    if remaining == 0 {
        return Err(ReifyError::ExecutionError("probe deadline exceeded".into()));
    }
    Ok(remaining)
}

/// Prepare, validate and render on a native worker.
#[napi]
pub fn render_request_json_async(
    env: &Env,
    tool_json: String,
    arguments_json: String,
) -> napi::Result<PromiseRaw<'_, String>> {
    offload(env, &[tool_json.len(), arguments_json.len()], move || {
        api::render_request_json(&tool_json, &arguments_json)
    })
}

/// Prepared ordinary HTTP tool; reuses schema validation across renders.
#[napi]
pub struct PreparedPlan(api::PreparedPlan);

#[napi]
impl PreparedPlan {
    #[napi(constructor)]
    pub fn new(env: Env, tool_json: String) -> napi::Result<Self> {
        api::PreparedPlan::new(&tool_json)
            .map(Self)
            .map_err(|error| node_error(&env, error))
    }

    #[napi]
    pub fn render_request_json(&self, env: Env, arguments_json: String) -> napi::Result<String> {
        self.0
            .render_request_json(&arguments_json)
            .map_err(|error| node_error(&env, error))
    }
}

/// Raw response header. A list preserves duplicate fields; Buffer preserves bytes.
#[napi(object)]
pub struct HttpHeader {
    pub name: String,
    pub value: Buffer,
}

/// Complete bounded response. HTTP error statuses are returned normally.
#[napi(object)]
pub struct HttpResponse {
    pub status: u16,
    pub protocol: String,
    pub headers: Vec<HttpHeader>,
    pub body: Buffer,
}
impl From<api::HttpResponse> for HttpResponse {
    fn from(response: api::HttpResponse) -> Self {
        Self {
            status: response.status,
            protocol: response.protocol,
            headers: response
                .headers
                .into_iter()
                .map(|(name, value)| HttpHeader {
                    name,
                    value: value.into(),
                })
                .collect(),
            body: response.body.into(),
        }
    }
}

#[napi(object)]
#[derive(Default)]
pub struct HttpClientOptions {
    pub timeout_ms: Option<f64>,
    pub connect_timeout_ms: Option<f64>,
    pub max_response_bytes: Option<f64>,
}

// Node-API's uint32 conversion wraps and truncates JS numbers. Parse numbers
// explicitly so fractions, negative values, NaN and overflow fail at the ABI.
fn option(value: Option<f64>, default: u32) -> Result<u32, ReifyError> {
    let Some(value) = value else {
        return Ok(default);
    };
    if !value.is_finite() || value.fract() != 0.0 || value < 0.0 || value > u32::MAX as f64 {
        return Err(ReifyError::ProtocolViolation(
            "expected unsigned integer option".into(),
        ));
    }
    Ok(value as u32)
}

/// Isolated pool on NAPI-RS's persistent Tokio runtime. No subprocess or MCP hop.
#[napi]
pub struct HttpClient(Transport);

#[napi]
impl HttpClient {
    #[napi(constructor)]
    pub fn new(env: Env, options: Option<HttpClientOptions>) -> napi::Result<Self> {
        let options = options.unwrap_or_default();
        let defaults = TransportOptions::default();
        let build = || {
            Ok(Self(Transport::new(TransportOptions {
                timeout_ms: option(options.timeout_ms, defaults.timeout_ms)?,
                connect_timeout_ms: option(
                    options.connect_timeout_ms,
                    defaults.connect_timeout_ms,
                )?,
                max_response_bytes: option(
                    options.max_response_bytes,
                    defaults.max_response_bytes,
                )?,
            })?))
        };
        build().map_err(|error| node_error(&env, error))
    }

    #[napi(getter)]
    pub fn closed(&self) -> bool {
        self.0.is_closed()
    }

    #[napi]
    pub fn close(&self, env: Env) -> napi::Result<()> {
        self.0.close().map_err(|error| node_error(&env, error))
    }

    /// Input errors throw synchronously; accepted operations settle one Promise.
    /// Admission/deadline are pinned before runtime scheduling. The future owns
    /// its pool independently of this JavaScript wrapper's garbage collection.
    #[napi]
    pub fn request<'env>(
        &self,
        env: &'env Env,
        method: String,
        url: String,
        headers_json: Option<String>,
        body: Option<Buffer>,
    ) -> napi::Result<PromiseRaw<'env, HttpResponse>> {
        let pending = self
            .0
            .prepare(
                &method,
                &url,
                headers_json.as_deref().unwrap_or("[]"),
                body.as_deref(),
            )
            .map_err(|error| node_error(env, error))?;
        env.spawn_future_with_callback(
            async move { Ok(pending.execute().await) },
            |env, response| {
                response
                    .map(HttpResponse::from)
                    .map_err(|error| node_error(env, error))
            },
        )
    }
}

/// Prepared HTTP tool with one reusable validator and pooled client.
#[napi]
pub struct PreparedSession(api::PreparedSession);

#[napi]
impl PreparedSession {
    #[napi(constructor)]
    pub fn new(
        env: Env,
        tool_json: String,
        options: Option<HttpClientOptions>,
    ) -> napi::Result<Self> {
        let options = options.unwrap_or_default();
        let defaults = TransportOptions::default();
        let options = TransportOptions {
            timeout_ms: option(options.timeout_ms, defaults.timeout_ms)
                .map_err(|error| node_error(&env, error))?,
            connect_timeout_ms: option(options.connect_timeout_ms, defaults.connect_timeout_ms)
                .map_err(|error| node_error(&env, error))?,
            max_response_bytes: option(options.max_response_bytes, defaults.max_response_bytes)
                .map_err(|error| node_error(&env, error))?,
        };
        api::PreparedSession::new(&tool_json, options)
            .map(Self)
            .map_err(|error| node_error(&env, error))
    }

    #[napi(getter)]
    pub fn closed(&self) -> bool {
        self.0.is_closed()
    }

    #[napi]
    pub fn close(&self, env: Env) -> napi::Result<()> {
        self.0.close().map_err(|error| node_error(&env, error))
    }

    #[napi]
    pub fn call<'env>(
        &self,
        env: &'env Env,
        arguments_json: String,
        headers_json: Option<String>,
    ) -> napi::Result<PromiseRaw<'env, HttpResponse>> {
        let pending = self
            .0
            .prepare_call(&arguments_json, headers_json.as_deref().unwrap_or("[]"))
            .map_err(|error| node_error(env, error))?;
        env.spawn_future_with_callback(
            async move { Ok(pending.execute().await) },
            |env, response| {
                response
                    .map(HttpResponse::from)
                    .map_err(|error| node_error(env, error))
            },
        )
    }
}
