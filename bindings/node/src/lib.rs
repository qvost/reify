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
