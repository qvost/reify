//! Shared, bounded adapters. The compiler ABI is UTF-8 JSON, preserving Rust's
//! protocol and integer types without maintaining parallel language models.
#![forbid(unsafe_code)]
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::todo,
    clippy::unimplemented,
    clippy::unreachable
)]
#![warn(missing_docs)]

mod extraction;
mod probe;
mod response_cache;
mod transport;
mod workflow;
pub use extraction::{
    list_profiles, lookup_profile, parse_document_contacts, parse_document_links,
    parse_document_markdown,
};
pub use probe::{default_probe_timeout_ms, probe_and_synthesize_json, probe_url_json};
pub use response_cache::{PendingCall, ResponseCache};
pub use transport::{HttpResponse, PendingRequest, Transport, TransportOptions};
pub use workflow::execute_workflow_json;

use reify_core::{
    ReifyError,
    cache::CacheKey,
    domain::{
        AuthContext, CapturedFrame, CompiledTool, Target, ToolKind, workflow::WorkflowRecipe,
    },
};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::io::{self, Write};
use std::sync::{Arc, Mutex};

/// Maximum bytes in each compiler JSON input or serialized output.
pub const MAX_JSON_BYTES: usize = 4 * 1024 * 1024;
/// Maximum observations in a schema induction or synthesis input.
pub const MAX_SAMPLES: usize = 1024;

/// Stable language-independent error category and redacted public message.
/// Never pass compiler diagnostics, URLs, payloads, or credentials across FFI.
pub fn public_error(error: &ReifyError) -> (&'static str, &'static str) {
    match error {
        ReifyError::TenantAccessDenied => ("REIFY_AUTH", "tenant access denied"),
        ReifyError::InvalidTargetUrl(_) => (
            "REIFY_INVALID_TARGET",
            "expected an absolute HTTP(S) URL without credentials",
        ),
        ReifyError::ProtocolViolation(_) => {
            ("REIFY_PROTOCOL", "invalid binding input or operation")
        }
        ReifyError::SerializationError(_) => {
            ("REIFY_JSON", "invalid JSON shape, syntax, or nesting")
        }
        ReifyError::HeaderParseError(_) => ("REIFY_HEADERS", "invalid or unsupported HTTP headers"),
        ReifyError::SchemaValidationError(_) => (
            "REIFY_SCHEMA",
            "schema, capture, recipe, or arguments failed validation",
        ),
        ReifyError::CapacityExceeded(_) => (
            "REIFY_CAPACITY",
            "binding input, output, client, or active operation limit exceeded",
        ),
        ReifyError::ExecutionError(_) => (
            "REIFY_EXECUTION",
            "client closed, runtime unavailable, or HTTP exchange failed or exceeded its deadline",
        ),
    }
}

pub(crate) fn bounded(text: &str) -> Result<(), ReifyError> {
    if text.len() > MAX_JSON_BYTES {
        return Err(ReifyError::CapacityExceeded("binding JSON bytes"));
    }
    Ok(())
}

pub(crate) fn decode<T: DeserializeOwned>(text: &str) -> Result<T, ReifyError> {
    bounded(text)?;
    Ok(serde_json::from_str(text)?)
}

struct LimitedJson(Vec<u8>);
impl Write for LimitedJson {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > MAX_JSON_BYTES.saturating_sub(self.0.len()) {
            return Err(io::Error::other("binding JSON output limit"));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
fn encode(value: &impl Serialize) -> Result<String, ReifyError> {
    let mut writer = LimitedJson(Vec::new());
    serde_json::to_writer(&mut writer, value).map_err(|error| {
        if error.is_io() {
            ReifyError::CapacityExceeded("binding JSON output bytes")
        } else {
            error.into()
        }
    })?;
    String::from_utf8(writer.0)
        .map_err(|_| ReifyError::ProtocolViolation("JSON encoder emitted invalid UTF-8".into()))
}

fn target(url: &str, goal: Option<String>) -> Result<Target, ReifyError> {
    bounded(url)?;
    if let Some(goal) = &goal {
        bounded(goal)?;
    }
    let target = Target::new(url, goal)?;
    if !target.url.username().is_empty() || target.url.password().is_some() {
        return Err(ReifyError::InvalidTargetUrl(
            "URL credentials are unsupported".into(),
        ));
    }
    Ok(target)
}

/// Normalize a core Target and return its canonical `{url, goal}` JSON object.
pub fn normalize_target_json(url: &str, goal: Option<String>) -> Result<String, ReifyError> {
    encode(&target(url, goal)?)
}

/// Return the core's domain/goal compilation key (not an authorization boundary).
pub fn cache_key(url: &str, goal: Option<String>) -> Result<String, ReifyError> {
    Ok(CacheKey::from_target(&target(url, goal)?).to_hex())
}

/// Infer a schema from an explicit JSON array of up to 1,024 samples.
pub fn induce_schema_json(samples_json: &str) -> Result<String, ReifyError> {
    let samples: Vec<Value> = decode(samples_json)?;
    if samples.len() > MAX_SAMPLES {
        return Err(ReifyError::CapacityExceeded("binding schema samples"));
    }
    encode(&reify_synth::schema::induce(&samples)?)
}

/// Compile captured traffic using the real synthesis engine. No probing,
/// network activity, MCP mounting, or implicit credential discovery occurs.
pub fn synthesize_json(
    url: &str,
    frames_json: &str,
    goal: Option<String>,
    auth_json: Option<&str>,
) -> Result<String, ReifyError> {
    let target = target(url, goal)?;
    let frames: Vec<CapturedFrame> = decode(frames_json)?;
    if frames.len() > MAX_SAMPLES {
        return Err(ReifyError::CapacityExceeded("binding captured frames"));
    }
    let auth: AuthContext = auth_json.map(decode).transpose()?.unwrap_or_default();
    let output = reify_synth::SynthEngine::new().synthesize(&target, &frames, &auth)?;
    #[derive(Serialize)]
    struct Output {
        tools: Vec<CompiledTool>,
        primary_tool_name: String,
        synthesis_duration_ms: u64,
    }
    encode(&Output {
        tools: output.tools,
        primary_tool_name: output.primary_tool_name,
        synthesis_duration_ms: output.synthesis_duration_ms,
    })
}

/// Compile an explicit workflow recipe against a JSON array of compiled tools.
/// The result is an execution plan; this function executes no workflow steps.
pub fn compile_workflow_json(recipe_json: &str, tools_json: &str) -> Result<String, ReifyError> {
    let recipe: WorkflowRecipe = decode(recipe_json)?;
    let tools: Vec<CompiledTool> = decode(tools_json)?;
    if tools.len() > MAX_SAMPLES {
        return Err(ReifyError::CapacityExceeded("binding workflow catalog"));
    }
    encode(&reify_synth::workflow::compile(&recipe, &tools)?)
}

/// Validate arguments and render one ordinary HTTP tool to `{url, method,
/// body, content_type}`. Body is null or an already encoded string suitable for
/// UTF-8 transport. Credentials are never attached automatically.
pub fn render_request_json(tool_json: &str, arguments_json: &str) -> Result<String, ReifyError> {
    PreparedPlan::new(tool_json)?.render_request_json(arguments_json)
}

/// A compiled HTTP tool with its argument validator and renderer prepared once.
/// Keep this value for repeated calls; it retains no invocation arguments.
pub struct PreparedPlan {
    tool: CompiledTool,
    renderer: reify_synth::compiler::PreparedTool,
}

impl PreparedPlan {
    /// Decode and prepare one ordinary HTTP tool.
    pub fn new(tool_json: &str) -> Result<Self, ReifyError> {
        let tool: CompiledTool = decode(tool_json)?;
        if tool.execution_mode != ToolKind::WireRpc || tool.execution.pipeline.is_some() {
            return Err(ReifyError::ProtocolViolation(
                "render requires an ordinary HTTP tool".into(),
            ));
        }
        let renderer = reify_synth::compiler::PreparedTool::new(&tool)?;
        Ok(Self { tool, renderer })
    }

    /// Validate arguments and render a request using the retained validator.
    pub fn render_request_json(&self, arguments_json: &str) -> Result<String, ReifyError> {
        serialize_request(self.render(arguments_json)?)
    }

    fn render(&self, arguments_json: &str) -> Result<EncodedRequest, ReifyError> {
        let arguments: Value = decode(arguments_json)?;
        let rendered = self.renderer.render(&arguments)?;
        encode_rendered_request(&self.tool, rendered)
    }
}

/// A prepared HTTP renderer and persistent pooled client for repeated calls.
/// It retains no invocation arguments or credentials.
pub struct PreparedSession {
    plan: PreparedPlan,
    transport: Transport,
    cache: Arc<Mutex<ResponseCache>>,
}

impl PreparedSession {
    /// Compile one ordinary HTTP tool and create its isolated reusable pool.
    pub fn new(tool_json: &str, options: TransportOptions) -> Result<Self, ReifyError> {
        Ok(Self {
            plan: PreparedPlan::new(tool_json)?,
            transport: Transport::new(options)?,
            cache: Arc::default(),
        })
    }

    /// Whether the pooled client has been closed.
    pub fn is_closed(&self) -> bool {
        self.transport.is_closed()
    }

    /// Close idle pool ownership and reject later calls.
    pub fn close(&self) -> Result<(), ReifyError> {
        self.transport.close()?;
        self.cache
            .lock()
            .map_err(|_| response_cache::unavailable())?
            .close();
        Ok(())
    }

    /// Validate, render and admit one invocation without rebuilding the tool
    /// validator or connection pool. Header values remain caller supplied.
    pub fn prepare_call(
        &self,
        arguments_json: &str,
        headers_json: &str,
    ) -> Result<PendingCall, ReifyError> {
        let request = self.plan.render(arguments_json)?;
        let mut headers: Vec<(String, String)> = decode(headers_json)?;
        let cache_key = (request.method == "GET"
            && request.body.is_none()
            && headers.is_empty()
            && self.plan.tool.execution.required_auth_keys.is_empty())
        .then(|| {
            CacheKey::from_document(&Target {
                url: request.url.clone(),
                goal: None,
                allowed_api_hosts: Vec::new(),
            })
        });
        if let Some(content_type) = request.content_type {
            let mut found = false;
            for (name, value) in &headers {
                if name.eq_ignore_ascii_case("content-type") {
                    if found || !value.eq_ignore_ascii_case(content_type) {
                        return Err(ReifyError::HeaderParseError(
                            "conflicting binding content type".into(),
                        ));
                    }
                    found = true;
                }
            }
            if !found {
                headers.push(("content-type".into(), content_type.into()));
            }
        }
        let pending = self.transport.prepare(
            &request.method,
            request.url.as_str(),
            &encode(&headers)?,
            request.body.as_deref().map(str::as_bytes),
        )?;
        Ok(PendingCall::new(
            pending,
            self.plan.renderer.clone(),
            self.plan.tool.execution.body_encoding,
            self.cache.clone(),
            cache_key,
        ))
    }
}

struct EncodedRequest {
    url: url::Url,
    method: String,
    body: Option<String>,
    content_type: Option<&'static str>,
}

fn encode_rendered_request(
    tool: &CompiledTool,
    rendered: reify_synth::compiler::RenderedRequestRef<'_>,
) -> Result<EncodedRequest, ReifyError> {
    let (body, content_type) = match rendered.body {
        Some(value) => {
            let value = value.as_ref();
            match tool.execution.body_encoding {
                reify_core::domain::BodyEncoding::Json => {
                    (Some(encode(value)?), Some("application/json"))
                }
                reify_core::domain::BodyEncoding::Graphql => (
                    Some(
                        value
                            .get("query")
                            .and_then(Value::as_str)
                            .ok_or_else(|| {
                                ReifyError::SchemaValidationError("missing GraphQL document".into())
                            })?
                            .to_owned(),
                    ),
                    Some("application/graphql"),
                ),
                encoding if encoding.grpc_web().is_some() => {
                    let format = encoding.grpc_web().ok_or_else(|| {
                        ReifyError::ProtocolViolation("missing gRPC-Web format".into())
                    })?;
                    if !format.text {
                        return Err(ReifyError::ProtocolViolation("UTF-8 binding renderer cannot represent binary gRPC-Web; use the MCP server or gRPC-Web text encoding".into()));
                    }
                    let bytes = format.encode_request(value)?;
                    (
                        Some(String::from_utf8(bytes).map_err(|_| {
                            ReifyError::ProtocolViolation("gRPC-Web text must be UTF-8".into())
                        })?),
                        Some(format.content_type()),
                    )
                }
                reify_core::domain::BodyEncoding::FormUrlEncoded => (
                    Some(reify_core::domain::encode_form(value)?),
                    Some("application/x-www-form-urlencoded"),
                ),
                _ => {
                    return Err(ReifyError::ProtocolViolation(
                        "unsupported binding request encoding".into(),
                    ));
                }
            }
        }
        None => (None, None),
    };
    Ok(EncodedRequest {
        url: rendered.url,
        method: rendered.method.to_owned(),
        body,
        content_type,
    })
}

fn serialize_request(request: EncodedRequest) -> Result<String, ReifyError> {
    #[derive(Serialize)]
    struct Rendered<'a> {
        url: &'a str,
        method: &'a str,
        body: &'a Option<String>,
        content_type: Option<&'static str>,
    }
    encode(&Rendered {
        url: request.url.as_str(),
        method: &request.method,
        body: &request.body,
        content_type: request.content_type,
    })
}
