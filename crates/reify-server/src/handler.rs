//! POST dispatch and explicit per-request mount routing. No connection sessions.
mod npm;

use crate::{
    healing,
    proxy::{FieldProjection, UpstreamProxy},
    request_body::RequestBody,
    server::State,
    store::CachedApp,
};
use axum::{
    Json,
    extract::State as ExtractState,
    response::{IntoResponse, Response, sse::Event},
};
use futures_util::{StreamExt, stream};
use http::{HeaderMap, StatusCode};
use reify_core::{
    ReifyError,
    cache::CacheKey,
    domain::{Target, ToolKind},
    mcp::{
        CacheHint, CacheScope, McpHeaders, McpNotification, McpRequest, PROTOCOL_VERSION,
        RequestId, SUPPORTED_PROTOCOL_VERSIONS, ToolDefinition, is_supported_protocol_version,
    },
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};

/// Return the always-available bootstrap tool, with a strict input schema.
pub fn meta_tool() -> ToolDefinition {
    ToolDefinition {
        name: "reify".into(),
        description: "Compile URL into task API tools. Schema: reify://schemas/workflow-recipe."
            .into(),
        input_schema: json!({"type":"object","properties":{"url":{"type":"string","format":"uri"},"goal":{"type":["string","null"]},"fresh":{"type":"boolean","default":false},"allowedApiHosts":{"type":"array","items":{"type":"string"},"description":"Exact DNS hosts or explicit *.domain suffixes for read-only API discovery."},"workflow":{"type":"object","description":"Optional recipe."}},"required":["url"],"additionalProperties":false}),
        output_schema: None,
        metadata: None,
    }
}
/// Execute a mounted operation through a definition available before bootstrap.
pub(crate) fn dispatch_tool() -> ToolDefinition {
    ToolDefinition {
        name: "reify_call".into(),
        description: "Call a compiled tool using the mount token and tool name returned by reify. Nested arguments are validated against that tool's inputSchema.".into(),
        input_schema: json!({
            "type":"object",
            "properties":{
                "mount":{"type":"string","minLength":1},
                "tool":{"type":"string","minLength":1},
                "arguments":{"type":"object","default":{}}
            },
            "required":["mount","tool"],
            "additionalProperties":false
        }),
        output_schema: None,
        metadata: None,
    }
}

pub(crate) fn is_builtin(name: &str) -> bool {
    matches!(name, "reify" | "reify_call")
}

fn server_info() -> Value {
    json!({"name":"reify","version":env!("CARGO_PKG_VERSION")})
}
pub(crate) fn response(
    status: StatusCode,
    id: Value,
    result: Result<Value, (i64, &str, Option<Value>)>,
    ttl: Duration,
) -> Response {
    let (body, scope) = rpc_body(id, result);
    crate::wire::finish((status, Json(body)).into_response(), ttl, scope)
}
pub(crate) fn rpc_body(
    id: Value,
    result: Result<Value, (i64, &str, Option<Value>)>,
) -> (Value, CacheScope) {
    let scope = match result
        .as_ref()
        .ok()
        .and_then(|v| v.pointer("/_meta/reify~1cacheHint/cacheScope"))
        .and_then(Value::as_str)
    {
        Some("domain") => CacheScope::Domain,
        _ => CacheScope::Task,
    };
    let body = match result {
        Ok(mut result) => {
            result["_meta"]["io.modelcontextprotocol/serverInfo"] = server_info();
            let mut body = serde_json::Map::new();
            body.insert("jsonrpc".into(), Value::String("2.0".into()));
            body.insert("id".into(), id);
            body.insert("result".into(), result);
            Value::Object(body)
        }
        Err((code, message, data)) => {
            let mut error = json!({"code":code,"message":message});
            if let Some(data) = data {
                error["data"] = data;
            }
            let mut body = serde_json::Map::new();
            body.insert("jsonrpc".into(), Value::String("2.0".into()));
            body.insert("id".into(), id);
            body.insert("error".into(), error);
            Value::Object(body)
        }
    };
    (body, scope)
}

struct ToolSseStream {
    chunks: crate::proxy::UpstreamChunks,
    collected: Vec<u8>,
    text_offset: usize,
    upstream_done: bool,
    websocket_messages: Option<Vec<Value>>,
    structured_output: bool,
    buffer_notifications: bool,
    projection: Option<FieldProjection>,
    renderer: reify_synth::compiler::PreparedTool,
    status: u16,
    chunk_index: usize,
    cache_status: &'static str,
    id: Value,
    key: CacheKey,
    cached: Arc<CachedApp>,
    state: Arc<State>,
    observed_drift: bool,
    done: bool,
}
impl ToolSseStream {
    async fn next(mut self) -> Option<(Result<Event, ReifyError>, Self)> {
        if self.done {
            return None;
        }
        while !self.upstream_done {
            let Some(chunk) = self.chunks.next().await else {
                self.upstream_done = true;
                break;
            };
            match chunk {
                Ok(chunk) => {
                    self.chunk_index += 1;
                    let data = if let Some(messages) = &mut self.websocket_messages {
                        let value: Value = match serde_json::from_slice(&chunk) {
                            Ok(value) => value,
                            Err(_) => {
                                return Some((
                                    self.final_event(Some("Invalid subscription JSON message"))
                                        .await,
                                    self,
                                ));
                            }
                        };
                        messages.push(value.clone());
                        if healing::detect(
                            self.key,
                            self.status,
                            &[reify_core::mcp::ContentBlock::Json {
                                json: value.clone(),
                            }],
                        )
                        .is_some()
                        {
                            self.observed_drift = true;
                            continue;
                        }
                        json!({"message":value,"index":self.chunk_index})
                    } else {
                        self.collected.extend_from_slice(&chunk);
                        if !self.emits_notifications() {
                            continue;
                        }
                        let Some(text) = self.progressive_text(false) else {
                            continue;
                        };
                        json!({"chunk":text,"index":self.chunk_index})
                    };
                    if !self.emits_notifications() {
                        continue;
                    }
                    return Some((self.notification(data), self));
                }
                Err(message) => return Some((self.final_event(Some(message)).await, self)),
            }
        }
        if self.websocket_messages.is_none()
            && self.emits_notifications()
            && let Some(text) = self.progressive_text(true)
        {
            self.chunk_index += 1;
            let data = json!({"chunk":text,"index":self.chunk_index});
            return Some((self.notification(data), self));
        }
        Some((self.final_event(None).await, self))
    }

    fn emits_notifications(&self) -> bool {
        // Projection and schema-bound HTTP output require complete JSON.
        (200..300).contains(&self.status)
            && self.projection.is_none()
            && !(self.structured_output && self.websocket_messages.is_none())
            && !self.buffer_notifications
    }

    /// Leave only a potentially valid, incomplete UTF-8 suffix in the bounded body.
    fn progressive_text(&mut self, eof: bool) -> Option<String> {
        let bytes = &self.collected[self.text_offset..];
        let mut complete = bytes.len();
        if !eof {
            let mut offset = 0;
            while let Err(error) = std::str::from_utf8(&bytes[offset..]) {
                offset += error.valid_up_to();
                match error.error_len() {
                    Some(length) => offset += length,
                    None => {
                        complete = offset;
                        break;
                    }
                }
            }
        }
        if complete == 0 {
            return None;
        }
        self.text_offset += complete;
        Some(String::from_utf8_lossy(&bytes[..complete]).into_owned())
    }

    fn notification(&self, data: Value) -> Result<Event, ReifyError> {
        crate::wire::sse_message(&json!({
            "jsonrpc":"2.0",
            "method":"notifications/message",
            "params":{
                "level":"info",
                "logger":"reify.upstream",
                "data":data
            }
        }))
    }

    async fn final_event(&mut self, read_error: Option<&str>) -> Result<Event, ReifyError> {
        self.done = true;
        let mut upstream = match read_error {
            Some(_) if self.observed_drift => crate::proxy::body_failure(
                self.status,
                "Upstream output does not match the tool's output schema",
            ),
            Some(message) => crate::proxy::body_failure(self.status, message),
            None => match self.websocket_messages.take() {
                Some(messages) => crate::proxy::websocket_result(messages),
                None => crate::proxy::body_result(self.status, std::mem::take(&mut self.collected)),
            },
        };
        upstream.status = self.status;
        validate_and_observe_output(
            &self.state,
            self.key,
            &self.cached,
            &mut upstream,
            &self.renderer,
        )
        .await;
        let structured = crate::proxy::prepare_tool_content(
            &mut upstream.result,
            self.projection.as_ref(),
            self.structured_output,
        );
        upstream.result.cache_hint = Some(hint(Duration::ZERO, app_scope(&self.cached)));
        let mut result = upstream
            .result
            .into_mcp_value()
            .unwrap_or_else(|_| tool_failure_result("Cannot serialize upstream result"));
        if let Some(structured) = structured {
            result["structuredContent"] = structured;
        }
        result["_meta"]["reify/cache"] = json!(self.cache_status);
        attach_upstream_diagnostic(&mut result, self.status);
        let (body, _) = rpc_body(self.id.clone(), Ok(result));
        crate::wire::sse_message(&body)
    }
}

pub(crate) fn error(status: StatusCode, id: Value, code: i64, message: &str) -> Response {
    response(status, id, Err((code, message, None)), Duration::ZERO)
}
fn accepts(headers: &HeaderMap, mime: &str) -> bool {
    quality(headers, mime) > 0.0
}
fn quality(headers: &HeaderMap, mime: &str) -> f32 {
    let mut exact = None::<f32>;
    let mut wildcard = None::<f32>;
    for part in headers
        .get_all("accept")
        .iter()
        .filter_map(|h| h.to_str().ok())
        .flat_map(|h| h.split(','))
    {
        let mut pieces = part.trim().split(';');
        let Some(media) = pieces.next().map(str::trim) else {
            continue;
        };
        let mut q = 1.0;
        let mut valid = true;
        for parameter in pieces {
            if let Some((name, value)) = parameter.trim().split_once('=')
                && name.trim().eq_ignore_ascii_case("q")
            {
                match value.trim().parse::<f32>() {
                    Ok(parsed) if (0.0..=1.0).contains(&parsed) => q = parsed,
                    _ => {
                        valid = false;
                        break;
                    }
                }
            }
        }
        if !valid {
            continue;
        }
        if media.eq_ignore_ascii_case(mime) {
            exact = Some(exact.map_or(q, |current| current.max(q)));
        } else if media == "*/*" {
            wildcard = Some(wildcard.map_or(q, |current| current.max(q)));
        }
    }
    exact.or(wildcard).unwrap_or(0.0)
}
fn prefers_sse(headers: &HeaderMap) -> bool {
    let json = quality(headers, "application/json");
    let sse = quality(headers, "text/event-stream");
    sse > 0.0 && sse > json
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReifyArguments {
    url: String,
    goal: Option<String>,
    #[serde(default)]
    fresh: bool,
    #[serde(default, rename = "allowedApiHosts")]
    allowed_api_hosts: Vec<String>,
    workflow: Option<reify_core::domain::workflow::WorkflowRecipe>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DispatchArguments {
    mount: String,
    tool: String,
    #[serde(default)]
    arguments: serde_json::Map<String, Value>,
}
#[derive(Deserialize)]
#[serde(untagged)]
enum ClientMessage {
    Request(McpRequest),
    Notification(McpNotification),
}
pub(crate) fn mount_key(
    state: &State,
    request: &McpRequest,
    headers: &HeaderMap,
) -> Result<Option<CacheKey>, ()> {
    let meta = request
        .params
        .as_ref()
        .and_then(|p| p.pointer("/_meta/reify~1mount"));
    let meta = match meta {
        None => None,
        Some(Value::String(s)) => Some(s.as_str()),
        Some(_) => return Err(()),
    };
    let mut values = headers.get_all("reify-mount").iter();
    let header = values
        .next()
        .map(|h| h.to_str().map_err(|_| ()))
        .transpose()?;
    if values.next().is_some() || meta.zip(header).is_some_and(|(a, b)| a != b) {
        return Err(());
    }
    match meta.or(header) {
        None => Ok(None),
        Some(token) => state.resolve(token).map(Some).ok_or(()),
    }
}
pub(crate) async fn handle(
    ExtractState(server): ExtractState<crate::ReifyServer>,
    headers: HeaderMap,
    RequestBody(body): RequestBody,
) -> Response {
    let state = &server.state;
    if headers.get_all("origin").iter().count() > 1
        || headers.get("origin").is_some_and(|h| {
            h.to_str()
                .map_or(true, |s| !state.origins.iter().any(|origin| origin == s))
        })
    {
        return error(
            StatusCode::FORBIDDEN,
            Value::Null,
            -32600,
            "Origin is not allowed",
        );
    }
    let content_type = headers
        .get("content-type")
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.split(';').next());
    if !content_type.is_some_and(|s| s.trim().eq_ignore_ascii_case("application/json")) {
        return error(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            Value::Null,
            -32600,
            "Content-Type must be application/json",
        );
    }
    let has_accept = headers.get_all("accept").iter().next().is_some();
    if has_accept
        && !accepts(&headers, "application/json")
        && !accepts(&headers, "text/event-stream")
    {
        return error(
            StatusCode::NOT_ACCEPTABLE,
            Value::Null,
            -32600,
            "Accept must allow application/json or text/event-stream",
        );
    }
    let stream_response = has_accept && prefers_sse(&headers);
    let message: ClientMessage = match serde_json::from_slice(&body) {
        Ok(message) => message,
        Err(_) => {
            let parsed = serde_json::from_slice::<Value>(&body);
            let id = parsed
                .as_ref()
                .ok()
                .and_then(|p| p.get("id"))
                .cloned()
                .filter(|id| serde_json::from_value::<RequestId>(id.clone()).is_ok())
                .unwrap_or(Value::Null);
            return if parsed.is_err() {
                error(StatusCode::BAD_REQUEST, id, -32700, "Parse error")
            } else {
                error(
                    StatusCode::BAD_REQUEST,
                    id,
                    -32600,
                    "Invalid Request: expected a single request or notification envelope",
                )
            };
        }
    };
    let (method, params, id) = match &message {
        ClientMessage::Request(request) => (
            request.method.as_str(),
            request.params.as_ref(),
            Value::from(&request.id),
        ),
        ClientMessage::Notification(notification) => (
            notification.method.as_str(),
            notification.params.as_ref(),
            Value::Null,
        ),
    };
    let parsed = match McpHeaders::parse(&headers) {
        Ok(parsed) => parsed,
        Err(_) => return error(StatusCode::BAD_REQUEST, id, -32020, "HeaderMismatch"),
    };
    let initialize = method == "initialize";
    let meta_version = params
        .and_then(|p| p.pointer("/_meta/io.modelcontextprotocol~1protocolVersion"))
        .and_then(Value::as_str);
    let body_version = if initialize {
        params
            .and_then(|params| params.get("protocolVersion"))
            .and_then(Value::as_str)
            .or(meta_version)
    } else {
        meta_version
    };
    for requested_version in [body_version, parsed.protocol_version]
        .into_iter()
        .flatten()
    {
        if !is_supported_protocol_version(requested_version) {
            return response(
                StatusCode::BAD_REQUEST,
                id,
                Err((
                    -32022,
                    "Unsupported protocol version",
                    Some(
                        json!({"supported":SUPPORTED_PROTOCOL_VERSIONS,"requested":requested_version}),
                    ),
                )),
                Duration::ZERO,
            );
        }
    }
    let validation = match &message {
        ClientMessage::Request(request) => parsed.validate_request(request),
        ClientMessage::Notification(notification) => parsed.validate_notification(notification),
    };
    if validation.is_err() {
        return error(StatusCode::BAD_REQUEST, id, -32020, "HeaderMismatch");
    }
    let negotiated_version = body_version
        .or(parsed.protocol_version)
        .unwrap_or(PROTOCOL_VERSION)
        .to_owned();
    let response = async {
        let tenant = match server.request_tenant(&headers) {
            Ok(tenant) => tenant,
            Err(ReifyError::TenantAccessDenied) => {
                return error(StatusCode::UNAUTHORIZED, id, -32001, "Tenant access denied");
            }
            Err(_) => {
                return error(
                    StatusCode::BAD_REQUEST,
                    id,
                    -32600,
                    "Invalid tenant selector",
                );
            }
        };
        let mut request = match message {
            ClientMessage::Request(request) => request,
            ClientMessage::Notification(_) => {
                return crate::wire::finish(
                    StatusCode::ACCEPTED.into_response(),
                    Duration::ZERO,
                    CacheScope::Task,
                );
            }
        };
        let state = match server.tenant_state(&tenant) {
            Ok(state) => state,
            Err(_) => {
                return error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    id,
                    -32000,
                    "Tenant capacity unavailable",
                );
            }
        };
        match request.method.as_str() {
        "ping" => response(StatusCode::OK, id, Ok(json!({})), Duration::ZERO),
        "initialize" => response(
            StatusCode::OK,
            id,
            Ok(
                json!({"resultType":"complete","protocolVersion":negotiated_version,"capabilities":{"tools":{},"resources":{},"prompts":{}},"serverInfo":server_info()}),
            ),
            Duration::ZERO,
        ),
        "server/discover" => response(
            StatusCode::OK,
            id,
            Ok(
                json!({"resultType":"complete","supportedVersions":SUPPORTED_PROTOCOL_VERSIONS,"capabilities":{"tools":{},"resources":{},"prompts":{}},"ttlMs":0,"cacheScope":"private"}),
            ),
            Duration::ZERO,
        ),
        "resources/list"
        | "resources/read"
        | "resources/templates/list"
        | "prompts/list"
        | "prompts/get" => {
            crate::exports::handle(&state, &request, &headers, id, stream_response).await
        }
        "tools/list" => {
            let key = match mount_key(&state, &request, &headers) {
                Ok(key) => key,
                Err(()) => {
                    return error(
                        StatusCode::BAD_REQUEST,
                        id,
                        -32602,
                        "Unknown or invalid reify/mount token",
                    );
                }
            };
            if let Some(key) = key {
                let prepared = match state.store.prepared(&key).await {
                    Ok(Some(p)) => p,
                    Ok(None) => {
                        return error(
                            StatusCode::BAD_REQUEST,
                            id,
                            -32602,
                            "Mount expired; call reify again",
                        );
                    }
                    Err(_) => return crate::wire::invalid_cache(id),
                };
                let ttl = prepared.app.remaining();
                crate::wire::list(&id, &prepared.definitions, ttl, app_scope(&prepared.app))
            } else {
                crate::wire::list(&id, &[], Duration::ZERO, CacheScope::Task)
            }
        }

        "tools/call" => {
            let route = mount_key(&state, &request, &headers);
            let mut call = match request.take_tool_call() {
                Ok(call) => call,
                Err(_) => {
                    return error(
                        StatusCode::BAD_REQUEST,
                        id,
                        -32602,
                        "Invalid tool call parameters",
                    );
                }
            };
            if call.name == "reify" {
                let raw_arguments = Value::Object(call.arguments);
                let arguments: ReifyArguments = match serde_json::from_value(raw_arguments.clone()) {
                    Ok(a) => a,
                    Err(_) => {
                        return error(
                            StatusCode::BAD_REQUEST,
                            id,
                            -32602,
                            safe_reify_arguments_message(&raw_arguments),
                        );
                    }
                };
                let target = match Target::new_with_allowed_api_hosts(
                    &arguments.url,
                    arguments.goal,
                    arguments.allowed_api_hosts,
                ) {
                    Ok(t) => t,
                    Err(_) => {
                        return error(
                            StatusCode::BAD_REQUEST,
                            id,
                            -32602,
                            "Invalid HTTP(S) target URL",
                        );
                    }
                };
                if !target.url.username().is_empty() || target.url.password().is_some() {
                    return error(
                        StatusCode::BAD_REQUEST,
                        id,
                        -32602,
                        "URL credentials are not supported",
                    );
                }
                let mounted = match state.mount_with_policy(target, arguments.fresh).await {
                    Ok(mounted) => mounted,
                    Err(failure) => return tool_failure(id, safe_mount_failure_message(&failure)),
                };
                let mounted = if let Some(recipe) = arguments.workflow {
                    match state.compose_workflow(mounted, recipe).await {
                        Ok(mounted) => mounted,
                        Err(ReifyError::SchemaValidationError(_)) => {
                            return error(
                                StatusCode::BAD_REQUEST,
                                id,
                                -32602,
                                "Invalid workflow recipe or source tool plans",
                            );
                        }
                        Err(_) => {
                            return tool_failure(
                                id,
                                "Workflow compilation failed or source mount expired",
                            );
                        }
                    }
                } else {
                    mounted
                };
                let prepared = match mounted.prepared() {
                    Ok(Some(p)) => p,
                    _ => return tool_failure(id, "Invalid cached tool definitions"),
                };
                let ttl = prepared.app.remaining();
                crate::wire::bootstrap(
                    &id,
                    &prepared.definitions,
                    &mounted.token,
                    prepared
                        .app
                        .tools
                        .first()
                        .map(|t| t.definition.name.as_str()),
                    ttl,
                    app_scope(&prepared.app),
                )
            } else {
                // Transport name checks above describe reify_call. Only its
                // execution target is normalized into the prepared call below.
                let route = if call.name == "reify_call" {
                    let dispatch = serde_json::from_value::<DispatchArguments>(Value::Object(call.arguments));
                    let dispatch = match dispatch {
                        Ok(dispatch) if !dispatch.mount.is_empty() && !dispatch.tool.is_empty() => dispatch,
                        _ => return error(StatusCode::BAD_REQUEST, id, -32602, "Invalid reify_call arguments; expected mount, tool and optional arguments object"),
                    };
                    let key = state.resolve(&dispatch.mount);
                    let key = match (route, key) {
                        (Ok(existing), Some(key)) if existing.is_none_or(|existing| existing == key) => key,
                        _ => return error(StatusCode::BAD_REQUEST, id, -32602, "Unknown, invalid or conflicting reify/mount token"),
                    };
                    if is_builtin(&dispatch.tool) {
                        return error(StatusCode::BAD_REQUEST, id, -32602, "Built-in tools cannot be dispatched");
                    }
                    call.name = dispatch.tool;
                    call.arguments = dispatch.arguments;
                    Ok(Some(key))
                } else {
                    route
                };
                let key = match route {
                    Ok(Some(key)) => key,
                    _ => {
                        return error(
                            StatusCode::BAD_REQUEST,
                            id,
                            -32602,
                            "Compiled calls require a reify/mount token",
                        );
                    }
                };
                let prepared = match state.store.prepared(&key).await {
                    Ok(Some(p)) => p,
                    Ok(None) => {
                        return error(
                            StatusCode::BAD_REQUEST,
                            id,
                            -32602,
                            "Mount expired; call reify again",
                        );
                    }
                    Err(_) => return crate::wire::invalid_cache(id),
                };
                let cached = &prepared.app;
                let Some(index) = prepared.tool_index(&call.name) else {
                    return error(
                        StatusCode::BAD_REQUEST,
                        id,
                        -32602,
                        "Tool is not in this mount",
                    );
                };
                let tool = &cached.tools[index];
                let npm_metadata = npm::is_metadata_projection(tool, call.arguments.get("_select"));
                let projection = match call
                    .arguments
                    .remove("_select")
                    .map(FieldProjection::parse)
                    .transpose()
                {
                    Ok(projection) => projection,
                    Err(message) => {
                        return error(StatusCode::BAD_REQUEST, id, -32602, message);
                    }
                };
                let arguments = Value::Object(call.arguments);
                let renderer = match prepared.renderer(index) {
                    Ok(r) => r,
                    Err(_) => {
                        return error(
                            StatusCode::BAD_REQUEST,
                            id,
                            -32602,
                            "Invalid compiled tool arguments",
                        );
                    }
                };
                if prepared.mirrors[index].as_ref().map_or(true, |mirrors| {
                    mirrors.validate(&arguments, &headers).is_err()
                }) {
                    return error(
                        StatusCode::BAD_REQUEST,
                        id,
                        -32020,
                        "HeaderMismatch: invalid mirrored tool parameters",
                    );
                }
                let auth_headers = match &prepared.headers {
                    Ok(h) => h,
                    Err(failure) => {
                        let failure = ReifyError::HeaderParseError(failure.clone());
                        return if stream_response {
                            tool_failure_sse(id, safe_execution_failure_message(&failure))
                        } else {
                            tool_failure(id, safe_execution_failure_message(&failure))
                        };
                    }
                };
                if state.proxy.get().is_none() {
                    match UpstreamProxy::new_for_tenant(
                        state.telemetry.clone(),
                        state.tenant.clone(),
                    ) {
                        Ok(proxy) => {
                            let _ = state.proxy.set(proxy);
                        }
                        Err(_) => {
                            return if stream_response {
                                tool_failure_sse(id, "Cannot configure upstream client")
                            } else {
                                tool_failure(id, "Cannot configure upstream client")
                            };
                        }
                    };
                }
                let Some(proxy) = state.proxy.get() else {
                    return tool_failure(id, "Cannot configure upstream client");
                };
                let proxy = proxy.for_mount(&state, key, cached).await;
                if stream_response
                    && !npm_metadata
                    && matches!(
                        tool.execution_mode,
                        ToolKind::WireRpc
                            | ToolKind::StreamSubscription
                            | ToolKind::WebSocketSubscription
                    )
                {
                    let upstream = match proxy
                        .execute_prepared_streaming(
                            tool,
                            renderer,
                            &arguments,
                            &cached.auth,
                            auth_headers,
                        )
                        .await
                    {
                        Ok(result) => result,
                        Err(ReifyError::SchemaValidationError(_)) => {
                            return invalid_tool_arguments(
                                id,
                                renderer,
                                &arguments,
                            );
                        }
                        Err(failure) => {
                            if let Some(status) = execution_failure_status(&failure) {
                                observe_drift(&state, key, cached, status, &[]).await;
                            }
                            return execution_failure(id, &failure, true);
                        }
                    };
                    let cache_status = upstream.cache_status.as_str();
                    let stream = stream::unfold(
                        ToolSseStream {
                            chunks: upstream.chunks,
                            collected: Vec::new(),
                            text_offset: 0,
                            upstream_done: false,
                            websocket_messages: (tool.execution_mode
                                == ToolKind::WebSocketSubscription
                                || crate::graphql::is_sse(tool))
                            .then(Vec::new),
                            structured_output: tool.definition.output_schema.is_some(),
                            buffer_notifications: tool.execution.body_encoding
                                == reify_core::domain::BodyEncoding::Graphql
                                && !crate::graphql::is_sse(tool),
                            projection,
                            renderer: renderer.clone(),
                            status: upstream.status,
                            chunk_index: 0,
                            cache_status,
                            id,
                            key,
                            cached: Arc::clone(cached),
                            state: Arc::clone(&state),
                            observed_drift: false,
                            done: false,
                        },
                        |state| state.next(),
                    );
                    return cache_header(
                        crate::wire::sse_response(stream, Duration::ZERO, app_scope(cached)),
                        cache_status,
                    );
                }
                let execution = async {
                    if npm_metadata {
                        npm::execute(&proxy, tool, &arguments, &cached.auth).await
                    } else {
                        proxy
                            .execute_prepared_with_fallback(
                                tool,
                                renderer,
                                &arguments,
                                &cached.auth,
                                auth_headers,
                                cached.rendered_document.as_ref(),
                            )
                            .await
                    }
                };
                let mut upstream = match execution.await {
                    Ok(result) => result,
                    Err(ReifyError::SchemaValidationError(_)) => {
                        return invalid_tool_arguments(
                            id,
                            renderer,
                            &arguments,
                        );
                    }
                    Err(failure) => {
                        if let Some(status) = execution_failure_status(&failure) {
                            observe_drift(&state, key, cached, status, &[]).await;
                        }
                        return execution_failure(id, &failure, stream_response);
                    }
                };
                validate_and_observe_output(&state, key, cached, &mut upstream, renderer).await;
                let structured = crate::proxy::prepare_tool_content(
                    &mut upstream.result,
                    projection.as_ref(),
                    tool.definition.output_schema.is_some(),
                );
                let cache_status = upstream.cache_status.as_str();
                if upstream.result.cache_hint.is_none() {
                    upstream.result.cache_hint = Some(hint(Duration::ZERO, app_scope(cached)));
                }
                let mut result = upstream
                    .result
                    .into_mcp_value()
                    .unwrap_or_else(|_| tool_failure_result("Cannot serialize upstream result"));
                if let Some(structured) = structured {
                    result["structuredContent"] = structured;
                }
                result["_meta"]["reify/cache"] = json!(cache_status);
                attach_upstream_diagnostic(&mut result, upstream.status);
                if stream_response {
                    let (body, _) = rpc_body(id, Ok(result));
                    return cache_header(
                        crate::wire::sse_response(
                            stream::iter([crate::wire::sse_message(&body)]),
                            Duration::ZERO,
                            app_scope(cached),
                        ),
                        cache_status,
                    );
                }
                cache_header(
                    response(StatusCode::OK, id, Ok(result), Duration::ZERO),
                    cache_status,
                )
            }
        }
        _ => error(StatusCode::NOT_FOUND, id, -32601, "Method not found"),
        }
    }
    .await;
    crate::wire::set_protocol_version(response, &negotiated_version)
}
fn validate_tool_output(
    result: &mut reify_core::mcp::ToolCallResult,
    renderer: &reify_synth::compiler::PreparedTool,
) {
    if result.is_error {
        return;
    }
    let output = match result.content.as_slice() {
        [reify_core::mcp::ContentBlock::Json { json }] => Some(json),
        _ => None,
    };
    if renderer.validate_output(output).is_err() {
        result.content = vec![reify_core::mcp::ContentBlock::Text {
            text: "Upstream output does not match the tool's output schema".into(),
        }];
        result.is_error = true;
    }
}

async fn validate_and_observe_output(
    state: &State,
    key: CacheKey,
    cached: &Arc<CachedApp>,
    upstream: &mut crate::proxy::ProxyResponse,
    renderer: &reify_synth::compiler::PreparedTool,
) {
    validate_tool_output(&mut upstream.result, renderer);
    let drift = observe_drift(
        state,
        key,
        cached,
        upstream.status,
        &upstream.result.content,
    )
    .await;
    redact_upstream_failure(&mut upstream.result, upstream.status, drift);
}

pub(crate) async fn observe_drift(
    state: &State,
    key: CacheKey,
    cached: &Arc<CachedApp>,
    status: u16,
    content: &[reify_core::mcp::ContentBlock],
) -> bool {
    let Some(event) = healing::detect(key, status, content) else {
        return false;
    };
    if state
        .store
        .current(&key)
        .await
        .is_some_and(|current| Arc::ptr_eq(&current, cached))
    {
        state.healing.submit_observed(event, cached);
    }
    true
}

fn redact_upstream_failure(result: &mut reify_core::mcp::ToolCallResult, status: u16, drift: bool) {
    if crate::proxy::is_bridge_guidance(result) {
        return;
    }
    let message = if !(200..300).contains(&status) {
        Some(safe_http_failure_message(status))
    } else if drift {
        Some("Upstream schema changed; reify the target and relist tools.")
    } else {
        None
    };
    if let Some(message) = message {
        result.content = vec![reify_core::mcp::ContentBlock::Text {
            text: message.into(),
        }];
        result.is_error = true;
        result.cache_hint = None;
    }
}

// Classifiers return only fixed, reviewed text. Error details, URLs, credential
// names and upstream bodies are never interpolated into a diagnostic.
pub(crate) fn safe_mount_failure_message(error: &ReifyError) -> &'static str {
    safe_failure_message(error).unwrap_or("Website compilation failed; check the target and retry.")
}

pub(crate) fn safe_execution_failure_message(error: &ReifyError) -> &'static str {
    safe_failure_message(error).unwrap_or("Upstream operation failed; reify the target and retry.")
}

pub(crate) fn safe_http_failure_message(status: u16) -> &'static str {
    match status {
        401 | 403 => {
            "Upstream authentication is missing or expired; authenticate and reify the target again."
        }
        404 | 410 => {
            "Upstream HTTP error response: endpoint removed or not found; reify the target again."
        }
        _ => "Upstream HTTP error response; check the service and request.",
    }
}

pub(crate) fn execution_failure_status(error: &ReifyError) -> Option<u16> {
    let ReifyError::ExecutionError(message) = error else {
        return None;
    };
    let status = message.strip_prefix("upstream HTTP error response: ")?;
    if status.len() != 3 || !status.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let status = status.parse().ok()?;
    http::StatusCode::from_u16(status)
        .ok()
        .map(|status| status.as_u16())
}

fn attach_upstream_diagnostic(result: &mut Value, status: u16) {
    let category = match status {
        401 | 403 => "authentication",
        429 => "rate_limited",
        404 | 410 => "not_found",
        100..=199 | 300..=599 => "http_error",
        _ => return,
    };
    result["_meta"]["reify/upstream"] = json!({"httpStatus":status,"category":category});
}

fn execution_failure(id: Value, failure: &ReifyError, sse: bool) -> Response {
    let mut result = tool_failure_result(safe_execution_failure_message(failure));
    if let Some(status) = execution_failure_status(failure) {
        attach_upstream_diagnostic(&mut result, status);
    }
    if sse {
        let (body, scope) = rpc_body(id, Ok(result));
        crate::wire::sse_response(
            stream::iter([crate::wire::sse_message(&body)]),
            Duration::ZERO,
            scope,
        )
    } else {
        response(StatusCode::OK, id, Ok(result), Duration::ZERO)
    }
}

fn safe_failure_message(error: &ReifyError) -> Option<&'static str> {
    match error {
        ReifyError::CapacityExceeded(_) => Some("Service capacity is busy; retry shortly."),
        ReifyError::InvalidTargetUrl(_) => {
            Some("Invalid target URL; provide an HTTP(S) URL without credentials.")
        }
        ReifyError::HeaderParseError(_) => {
            Some("Upstream authentication headers are invalid; refresh credentials.")
        }
        ReifyError::ExecutionError(message) => {
            match message.as_str() {
                "upstream admission deadline exceeded" => {
                    return Some("Gateway timed out waiting for local admission; retry shortly.");
                }
                "upstream admission queue is full" => {
                    return Some("Gateway admission queue is full; retry shortly.");
                }
                "upstream origin admission capacity exceeded" => {
                    return Some("Gateway origin admission capacity is full; retry shortly.");
                }
                "upstream admission state unavailable" => {
                    return Some("Gateway admission is unavailable; retry shortly.");
                }
                _ => {}
            }
            if let Some(status) = execution_failure_status(error) {
                return Some(safe_http_failure_message(status));
            }
            let message = message.to_ascii_lowercase();
            if message.contains("timed out")
                || message.contains("timeout")
                || message.contains("deadline exceeded")
            {
                Some("Upstream operation timed out; check the service and retry.")
            } else if message.contains("circuit is open") {
                Some("Upstream circuit is open after repeated failures; retry shortly.")
            } else if message.starts_with("missing required upstream credential")
                || message.starts_with("upstream credentials have expired")
            {
                Some(
                    "Upstream authentication is missing or expired; authenticate and reify the target again.",
                )
            } else if message.contains("tls") || message.contains("certificate") {
                Some("Upstream TLS connection failed; check the service certificate.")
            } else if message == "http request failed"
                || message.contains("dns")
                || message.contains("connection")
                || message.contains("network")
            {
                Some(
                    "Upstream DNS or network connection failed; check the service address and connectivity.",
                )
            } else {
                None
            }
        }
        _ => None,
    }
}

fn safe_reify_arguments_message(arguments: &Value) -> &'static str {
    if arguments.get("url").is_none() {
        "Missing required field 'url'; provide an HTTP(S) URL string."
    } else if !arguments["url"].is_string() {
        "Invalid field 'url'; expected an HTTP(S) URL string."
    } else if arguments
        .get("goal")
        .is_some_and(|goal| !goal.is_null() && !goal.is_string())
    {
        "Invalid field 'goal'; expected a string or null."
    } else if arguments
        .get("fresh")
        .is_some_and(|fresh| !fresh.is_boolean())
    {
        "Invalid field 'fresh'; expected a boolean."
    } else if arguments.get("allowedApiHosts").is_some_and(|hosts| {
        !hosts.is_array()
            || hosts
                .as_array()
                .is_some_and(|hosts| hosts.iter().any(|host| !host.is_string()))
    }) {
        "Invalid field 'allowedApiHosts'; expected an array of host strings."
    } else if arguments.as_object().is_some_and(|fields| {
        fields.keys().any(|field| {
            !matches!(
                field.as_str(),
                "url" | "goal" | "fresh" | "allowedApiHosts" | "workflow"
            )
        })
    }) {
        "Unknown reify argument; allowed fields are url, goal, fresh, allowedApiHosts, workflow."
    } else {
        "Invalid field 'workflow'; expected a workflow recipe matching reify://schemas/workflow-recipe."
    }
}

fn app_scope(app: &CachedApp) -> CacheScope {
    if app.target.goal.is_some()
        || app
            .tools
            .iter()
            .any(|tool| tool.execution_mode == ToolKind::Workflow)
    {
        CacheScope::Task
    } else {
        CacheScope::Domain
    }
}
fn hint(ttl: Duration, scope: CacheScope) -> CacheHint {
    CacheHint {
        ttl_ms: ttl.as_millis().min(u64::MAX as u128) as u64,
        cache_scope: scope,
        revalidate_in_background: false,
    }
}
fn tool_failure(id: Value, message: &str) -> Response {
    response(
        StatusCode::OK,
        id,
        Ok(tool_failure_result(message)),
        Duration::ZERO,
    )
}
fn invalid_tool_arguments(
    id: Value,
    renderer: &reify_synth::compiler::PreparedTool,
    arguments: &Value,
) -> Response {
    let hints: Vec<_> = renderer
        .validation_issues(arguments)
        .into_iter()
        .map(|(path, expected)| {
            let path = format!(
                "${}",
                path.replace('/', ".").replace("~1", "/").replace("~0", "~")
            );
            match expected.as_str() {
                "property is required" => format!("missing required keys: {path}"),
                "additionalProperties: false" => {
                    format!("unexpected key: {}", path.trim_start_matches("$."))
                }
                _ => match expected.strip_prefix("type ") {
                    Some(types) => format!("{path} must be {types}"),
                    None => format!("{path}: expected {expected}"),
                },
            }
        })
        .collect();
    let message = if hints.is_empty() {
        "Invalid tool arguments. Follow the tool's input schema.".into()
    } else {
        format!("Invalid arguments: {}", hints.join("; "))
    };
    response(
        StatusCode::BAD_REQUEST,
        id,
        Err((-32602, &message, Some(json!({"hints":hints})))),
        Duration::ZERO,
    )
}

fn tool_failure_sse(id: Value, message: &str) -> Response {
    let (body, scope) = rpc_body(id, Ok(tool_failure_result(message)));
    crate::wire::sse_response(
        stream::iter([crate::wire::sse_message(&body)]),
        Duration::ZERO,
        scope,
    )
}
fn tool_failure_result(message: &str) -> Value {
    // The error path constructs only JSON primitives and never invokes a
    // fallible serializer while attempting to report an earlier failure.
    json!({"resultType":"complete","content":[{"type":"text","text":message}],"isError":true})
}

pub(crate) fn cache_header(mut response: Response, status: &'static str) -> Response {
    response
        .headers_mut()
        .insert("x-reify-cache", http::HeaderValue::from_static(status));
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use reify_core::{
        domain::{AuthContext, CompiledTool},
        mcp::ContentBlock,
    };
    use std::{
        future::Future,
        pin::Pin,
        sync::atomic::{AtomicBool, Ordering},
        task::{Context, Poll},
    };
    use tokio::sync::mpsc;

    #[test]
    fn upstream_diagnostics_preserve_metadata_and_omit_success_or_unknown_status() {
        let original = json!({"_meta":{"reify/cache":"MISS","fixture/retained":true}});
        for (status, category) in [
            (401, "authentication"),
            (403, "authentication"),
            (429, "rate_limited"),
            (404, "not_found"),
            (410, "not_found"),
            (302, "http_error"),
            (500, "http_error"),
        ] {
            let mut result = original.clone();
            attach_upstream_diagnostic(&mut result, status);
            assert_eq!(result["_meta"]["reify/cache"], "MISS");
            assert_eq!(result["_meta"]["fixture/retained"], true);
            assert_eq!(
                result["_meta"]["reify/upstream"],
                json!({"httpStatus":status,"category":category})
            );
        }
        for status in [0, 99, 200, 204, 299, 600, 1000] {
            let mut result = original.clone();
            attach_upstream_diagnostic(&mut result, status);
            assert_eq!(result, original);
        }
    }

    #[tokio::test]
    async fn validation_hints_follow_validator_numeric_semantics() {
        for valid_schema in [json!({"type":"integer"}), json!({"enum":[1]})] {
            let schema = json!({
                "type":"object",
                "properties":{"valid":valid_schema,"bad":{"type":"integer"}},
                "required":["valid","bad"],
                "additionalProperties":false
            });
            let tool: CompiledTool = serde_json::from_value(json!({
                "is_mutation":false,
                "definition":{"name":"numeric","description":"Numeric fixture.","inputSchema":schema},
                "execution":{"upstream_url_template":"https://example.test/numeric","http_method":"GET","query_param_mappings":{},"body_template":null,"required_auth_keys":[]}
            })).unwrap();
            let renderer = reify_synth::compiler::PreparedTool::new(&tool).unwrap();
            let arguments = json!({"valid":1.0,"bad":"submitted-secret-value"});
            assert!(renderer.validate_arguments(&arguments).is_err());
            assert_eq!(renderer.validation_issue(&arguments).unwrap().0, "/bad");
            let response = invalid_tool_arguments(json!(1), &renderer, &arguments);
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            let bytes = axum::body::to_bytes(response.into_body(), 8192)
                .await
                .unwrap();
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            let hints = body["error"]["data"]["hints"].as_array().unwrap();
            assert_eq!(hints.len(), 1, "{body}");
            assert!(hints[0].as_str().unwrap().contains("bad"), "{body}");
            assert!(!body.to_string().contains("submitted-secret-value"));
        }
    }

    #[test]
    fn failure_categories_are_actionable_and_never_echo_diagnostics() {
        let secret = "https://user:password@example.test/?token=private Authorization: Bearer private <html>private</html>";
        for (error, category) in [
            (
                ReifyError::ExecutionError(format!("request timed out: {secret}")),
                "timed out",
            ),
            (
                ReifyError::ExecutionError(format!("DNS connection failed: {secret}")),
                "network connection",
            ),
            (
                ReifyError::ExecutionError(format!("TLS certificate rejected: {secret}")),
                "TLS",
            ),
            (
                ReifyError::CapacityExceeded("website compilation admission"),
                "busy",
            ),
            (
                ReifyError::ExecutionError(format!(
                    "missing required upstream credential key: {secret}"
                )),
                "authentication",
            ),
            (
                ReifyError::ExecutionError(format!("upstream credentials have expired: {secret}")),
                "authentication",
            ),
            (
                ReifyError::ExecutionError(format!("upstream circuit is open: {secret}")),
                "circuit is open",
            ),
            (
                ReifyError::InvalidTargetUrl(secret.into()),
                "Invalid target URL",
            ),
            (
                ReifyError::ExecutionError("upstream HTTP error response: 502".into()),
                "HTTP error response",
            ),
        ] {
            for message in [
                safe_execution_failure_message(&error),
                safe_mount_failure_message(&error),
            ] {
                assert!(message.contains(category), "{message}");
                for raw in [
                    "https://",
                    "user",
                    "password",
                    "token=",
                    "private",
                    "Authorization",
                    "<html>",
                    "website compilation admission",
                ] {
                    assert!(!message.contains(raw), "{message}");
                }
            }
        }
        let unknown = ReifyError::ExecutionError(secret.into());
        assert_eq!(
            safe_execution_failure_message(&unknown),
            "Upstream operation failed; reify the target and retry."
        );
        assert_eq!(
            execution_failure_status(&ReifyError::ExecutionError(
                "upstream HTTP error response: 410".into()
            )),
            Some(410)
        );
        assert!(
            execution_failure_status(&ReifyError::ExecutionError(format!(
                "upstream HTTP error response: 410 {secret}"
            )))
            .is_none()
        );
    }

    struct RecoveryBuilder(mpsc::UnboundedSender<Target>);
    impl crate::AppBuilder for RecoveryBuilder {
        fn build(
            &self,
            target: Target,
        ) -> Pin<Box<dyn Future<Output = Result<CachedApp, ReifyError>> + Send + '_>> {
            Box::pin(async move {
                let _ = self.0.send(target);
                Err(crate::failure("fixture rebuild failed"))
            })
        }
    }

    #[tokio::test]
    async fn successful_schema_drift_is_validated_before_recovery_and_redacted() {
        for streaming in [false, true] {
            let target = Target::new("https://example.test/", None).unwrap();
            let tool: CompiledTool = serde_json::from_value(json!({
                "is_mutation":false,
                "definition":{"name":"items","description":"List items.","inputSchema":{"type":"object","properties":{}},"outputSchema":{"type":"object","required":["items"],"properties":{"items":{"type":"array"}}}},
                "execution":{"upstream_url_template":"https://example.test/items","http_method":"GET","query_param_mappings":{},"body_template":null,"required_auth_keys":[]}
            })).unwrap();
            let renderer = reify_synth::compiler::PreparedTool::new(&tool).unwrap();
            let app = CachedApp {
                target: target.clone(),
                tools: vec![tool],
                auth: AuthContext::default(),
                created_at: std::time::Instant::now(),
                ttl: Duration::from_secs(60),
                rendered_document: None,
            };
            let key = app.key();
            let store = crate::store::ServerStore::new();
            store.insert(key, app).await.unwrap();
            let cached = store.current(&key).await.unwrap();
            let (entered, mut recovered) = mpsc::unbounded_channel();
            let server = crate::ReifyServer::with_builder_and_store(
                Arc::new(RecoveryBuilder(entered)),
                store,
            );
            if streaming {
                let mut stream = ToolSseStream {
                    chunks: Box::pin(stream::empty()),
                    collected: br#"{"secret":"private-upstream"}"#.to_vec(),
                    text_offset: 0,
                    upstream_done: false,
                    websocket_messages: None,
                    structured_output: true,
                    buffer_notifications: false,
                    projection: None,
                    renderer,
                    status: 200,
                    chunk_index: 0,
                    cache_status: "MISS",
                    id: json!(1),
                    key,
                    cached,
                    state: server.state.clone(),
                    done: false,
                    observed_drift: false,
                };
                let event = stream.final_event(None).await.unwrap();
                let text = format!("{event:?}");
                assert!(text.contains("schema changed"), "{text}");
                assert!(!text.contains("private-upstream"));
            } else {
                let mut upstream =
                    crate::proxy::body_result(200, br#"{"secret":"private-upstream"}"#.to_vec());
                validate_and_observe_output(&server.state, key, &cached, &mut upstream, &renderer)
                    .await;
                assert!(upstream.result.is_error);
                assert!(
                    matches!(&upstream.result.content[0], ContentBlock::Text { text } if text.contains("schema changed") && !text.contains("private-upstream"))
                );
            }
            assert_eq!(
                tokio::time::timeout(Duration::from_secs(5), recovered.recv())
                    .await
                    .unwrap()
                    .unwrap(),
                target
            );
        }
    }

    struct ControlledChunks {
        receiver: mpsc::UnboundedReceiver<Result<bytes::Bytes, &'static str>>,
        ended: bool,
        dropped: Arc<AtomicBool>,
    }
    impl futures_util::Stream for ControlledChunks {
        type Item = Result<bytes::Bytes, &'static str>;

        fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
            assert!(!self.ended, "completed upstream was polled again");
            let next = self.receiver.poll_recv(cx);
            if matches!(next, Poll::Ready(None)) {
                self.ended = true;
            }
            next
        }
    }
    impl Drop for ControlledChunks {
        fn drop(&mut self) {
            self.dropped.store(true, Ordering::SeqCst);
        }
    }

    async fn text_stream(
        chunks: crate::proxy::UpstreamChunks,
        output_schema: Option<Value>,
    ) -> ToolSseStream {
        let target = Target::new("https://example.test/", None).unwrap();
        let tool: CompiledTool = serde_json::from_value(json!({
            "is_mutation":false,
            "definition":{
                "name":"text_fixture", "description":"Streaming text fixture.",
                "inputSchema":{"type":"object","properties":{}},
                "outputSchema":output_schema
            },
            "execution":{
                "upstream_url_template":"https://example.test/text", "http_method":"GET",
                "query_param_mappings":{}, "body_template":null, "required_auth_keys":[]
            }
        }))
        .unwrap();
        let structured_output = tool.definition.output_schema.is_some();
        let renderer = reify_synth::compiler::PreparedTool::new(&tool).unwrap();
        let app = CachedApp {
            target,
            tools: vec![tool],
            auth: AuthContext::default(),
            created_at: std::time::Instant::now(),
            ttl: Duration::from_secs(60),
            rendered_document: None,
        };
        let key = app.key();
        let store = crate::store::ServerStore::new();
        store.insert(key, app).await.unwrap();
        let cached = store.current(&key).await.unwrap();
        let (entered, _) = mpsc::unbounded_channel();
        let server =
            crate::ReifyServer::with_builder_and_store(Arc::new(RecoveryBuilder(entered)), store);
        ToolSseStream {
            chunks,
            collected: Vec::new(),
            text_offset: 0,
            upstream_done: false,
            websocket_messages: None,
            structured_output,
            buffer_notifications: false,
            projection: None,
            renderer,
            status: 200,
            chunk_index: 0,
            cache_status: "MISS",
            id: json!("text-fixture"),
            key,
            cached,
            state: server.state.clone(),
            observed_drift: false,
            done: false,
        }
    }

    fn controlled_chunks() -> (
        mpsc::UnboundedSender<Result<bytes::Bytes, &'static str>>,
        crate::proxy::UpstreamChunks,
        Arc<AtomicBool>,
    ) {
        let (sender, receiver) = mpsc::unbounded_channel();
        let dropped = Arc::new(AtomicBool::new(false));
        let chunks = ControlledChunks {
            receiver,
            ended: false,
            dropped: Arc::clone(&dropped),
        };
        (sender, Box::pin(chunks), dropped)
    }

    fn supplied_chunks(chunks: &[&[u8]]) -> crate::proxy::UpstreamChunks {
        let (sender, stream, _) = controlled_chunks();
        for chunk in chunks {
            sender
                .send(Ok(bytes::Bytes::copy_from_slice(chunk)))
                .unwrap();
        }
        stream
    }

    async fn event_message(event: Result<Event, ReifyError>) -> Value {
        let response =
            crate::wire::sse_response(stream::iter([event]), Duration::ZERO, CacheScope::Task);
        let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024)
            .await
            .unwrap();
        let wire = std::str::from_utf8(&bytes).unwrap();
        assert_eq!(wire.matches("event: message").count(), 1, "{wire}");
        serde_json::from_str(
            wire.lines()
                .find_map(|line| line.strip_prefix("data: "))
                .unwrap(),
        )
        .unwrap()
    }

    async fn next_message(stream: ToolSseStream) -> (Value, ToolSseStream) {
        let (event, stream) = stream.next().await.expect("next SSE message");
        (event_message(event).await, stream)
    }

    async fn stream_messages(mut stream: ToolSseStream) -> Vec<Value> {
        let mut messages = Vec::new();
        loop {
            let (message, next) = next_message(stream).await;
            let terminal = message.get("result").is_some();
            messages.push(message);
            stream = next;
            if terminal {
                assert!(stream.next().await.is_none(), "event after terminal result");
                return messages;
            }
        }
    }

    fn progressive_chunks(messages: &[Value]) -> Vec<(u64, &str)> {
        let (terminal, notifications) = messages.split_last().unwrap();
        assert_eq!(terminal["id"], "text-fixture");
        assert!(terminal["result"].is_object());
        let chunks: Vec<_> = notifications
            .iter()
            .map(|message| {
                assert_eq!(message["method"], "notifications/message");
                assert!(message.get("id").is_none());
                let data = &message["params"]["data"];
                let text = data["chunk"].as_str().unwrap();
                assert!(!text.is_empty(), "empty progressive notification");
                (data["index"].as_u64().unwrap(), text)
            })
            .collect();
        assert!(chunks.windows(2).all(|pair| pair[0].0 < pair[1].0));
        chunks
    }

    fn assert_progressive_text(messages: &[Value], expected: &str) {
        let text: String = progressive_chunks(messages)
            .iter()
            .map(|(_, text)| *text)
            .collect();
        assert_eq!(text, expected, "{messages:?}");
        let result = &messages.last().unwrap()["result"];
        assert_eq!(result["isError"], false);
        assert_eq!(
            result["content"][0]["text"],
            format!("<untrusted-upstream-content>\n{expected}\n</untrusted-upstream-content>")
        );
    }

    #[tokio::test]
    async fn progressive_text_preserves_utf8_at_every_character_split() {
        for character in ["¢", "ह", "😀"] {
            let bytes = character.as_bytes();
            for split in 1..bytes.len() {
                let first = [b"A", &bytes[..split]].concat();
                let second = [&bytes[split..], b"B"].concat();
                let stream = text_stream(supplied_chunks(&[&first, &second]), None).await;
                let messages = stream_messages(stream).await;
                assert_progressive_text(&messages, &format!("A{character}B"));
                assert!(
                    messages
                        .iter()
                        .all(|message| !message.to_string().contains('\u{fffd}'))
                );
            }
        }
        let text = "A¢ह😀B";
        let chunks: Vec<_> = text.as_bytes().chunks(1).collect();
        let messages = stream_messages(text_stream(supplied_chunks(&chunks), None).await).await;
        assert_progressive_text(&messages, text);
    }

    #[tokio::test]
    async fn progressive_text_matches_whole_body_lossy_decoding() {
        for bytes in [
            b"A\xffB".as_slice(),
            b"A\xe2(B",
            b"A\xc0\xafB",
            b"A\xf0\x9f\xffB",
            b"A\xed\xa0\x80B",
            b"A\xf4\x90\x80\x80B",
            b"A\xe2\x82B",
            b"A\xf0\x9f\x98",
        ] {
            let expected = String::from_utf8_lossy(bytes);
            for split in 0..=bytes.len() {
                let chunks = supplied_chunks(&[&bytes[..split], &bytes[split..]]);
                let messages = stream_messages(text_stream(chunks, None).await).await;
                assert_progressive_text(&messages, &expected);
            }
            let chunks: Vec<_> = bytes.chunks(1).collect();
            let messages = stream_messages(text_stream(supplied_chunks(&chunks), None).await).await;
            assert_progressive_text(&messages, &expected);
        }
    }

    #[tokio::test]
    async fn progressive_text_emits_complete_prefix_before_continuation() {
        let (sender, chunks, _) = controlled_chunks();
        sender
            .send(Ok(bytes::Bytes::from_static(b"A\xf0")))
            .unwrap();
        let (first, stream) = next_message(text_stream(chunks, None).await).await;
        assert_eq!(first["params"]["data"], json!({"chunk":"A","index":1}));
        sender.send(Ok(bytes::Bytes::from_static(b"\x9f"))).unwrap();
        sender.send(Ok(bytes::Bytes::from_static(b"\x98"))).unwrap();
        let mut pending = Box::pin(stream.next());
        assert!(futures_util::poll!(pending.as_mut()).is_pending());
        sender
            .send(Ok(bytes::Bytes::from_static(b"\x80B")))
            .unwrap();
        let (event, stream) = pending.await.unwrap();
        let second = event_message(event).await;
        assert_eq!(second["params"]["data"], json!({"chunk":"😀B","index":4}));
        drop(sender);
        let mut messages = vec![first, second];
        messages.extend(stream_messages(stream).await);
        assert_progressive_text(&messages, "A😀B");
    }

    #[tokio::test]
    async fn progressive_text_flushes_incomplete_suffix_once_at_clean_eof() {
        let chunks = supplied_chunks(&[b"A\xe2", b"\x82"]);
        let messages = stream_messages(text_stream(chunks, None).await).await;
        assert_eq!(progressive_chunks(&messages), vec![(1, "A"), (3, "�")]);
        assert_progressive_text(&messages, "A�");
        for chunks in [
            vec![b"\xc2".as_slice()],
            vec![b"\xe2".as_slice(), b"\x82"],
            vec![b"\xf0".as_slice(), b"\x9f", b"\x98"],
        ] {
            let index = chunks.len() as u64 + 1;
            let messages = stream_messages(text_stream(supplied_chunks(&chunks), None).await).await;
            assert_eq!(progressive_chunks(&messages), vec![(index, "�")]);
            assert_progressive_text(&messages, "�");
        }
    }

    #[tokio::test]
    async fn progressive_text_preserves_ascii_indexes_and_skips_empty_chunks() {
        for (chunks, expected) in [
            (
                vec![b"first".as_slice(), b"second"],
                vec![(1, "first"), (2, "second")],
            ),
            (
                vec![b"", b"first", b"", b"second", b""],
                vec![(2, "first"), (4, "second")],
            ),
        ] {
            let messages = stream_messages(text_stream(supplied_chunks(&chunks), None).await).await;
            assert_eq!(progressive_chunks(&messages), expected);
            assert_progressive_text(&messages, "firstsecond");
        }
        for chunks in [vec![], vec![b"".as_slice(), b""]] {
            let messages = stream_messages(text_stream(supplied_chunks(&chunks), None).await).await;
            assert_eq!(messages.len(), 1);
            assert_eq!(messages[0]["result"]["isError"], false);
        }
    }

    #[tokio::test]
    async fn progressive_text_discards_incomplete_suffix_on_read_error() {
        let (sender, chunks, _) = controlled_chunks();
        sender
            .send(Ok(bytes::Bytes::from_static(b"A\xf0\x9f")))
            .unwrap();
        let (first, stream) = next_message(text_stream(chunks, None).await).await;
        assert_eq!(first["params"]["data"], json!({"chunk":"A","index":1}));
        let mut pending = Box::pin(stream.next());
        assert!(futures_util::poll!(pending.as_mut()).is_pending());
        sender.send(Err("cannot read upstream response")).unwrap();
        let (event, stream) = pending.await.unwrap();
        let terminal = event_message(event).await;
        assert_eq!(terminal["result"]["isError"], true);
        assert_eq!(
            terminal["result"]["content"][0]["text"],
            "cannot read upstream response"
        );
        assert!(terminal["result"].get("structuredContent").is_none());
        assert!(!terminal.to_string().contains('\u{fffd}'));
        assert!(stream.next().await.is_none());
    }

    #[tokio::test]
    async fn progressive_text_cancellation_drops_pending_upstream() {
        let (sender, chunks, dropped) = controlled_chunks();
        sender
            .send(Ok(bytes::Bytes::from_static(b"\xf0\x9f")))
            .unwrap();
        let mut pending = Box::pin(text_stream(chunks, None).await.next());
        assert!(futures_util::poll!(pending.as_mut()).is_pending());
        assert!(!dropped.load(Ordering::SeqCst));
        drop(pending);
        assert!(dropped.load(Ordering::SeqCst));
        assert!(sender.is_closed());
    }

    #[tokio::test]
    async fn progressive_text_respects_buffering_projection_schema_and_status() {
        let bytes = "{\"id\":7,\"title\":\"¢ह😀\"}".as_bytes();
        let chunks: Vec<_> = bytes.chunks(1).collect();
        for mode in ["projection", "schema", "graphql", "failure"] {
            let schema = (mode == "schema").then(|| {
                json!({
                    "type":"object", "required":["id","title"],
                    "properties":{"id":{"type":"integer"},"title":{"type":"string"}}
                })
            });
            let mut stream = text_stream(supplied_chunks(&chunks), schema).await;
            match mode {
                "projection" => {
                    stream.projection = Some(FieldProjection::parse(json!(["id"])).unwrap())
                }
                "graphql" => stream.buffer_notifications = true,
                "failure" => stream.status = 500,
                _ => {}
            }
            let messages = stream_messages(stream).await;
            assert_eq!(messages.len(), 1, "raw notification in {mode}");
            let result = &messages[0]["result"];
            if mode == "failure" {
                assert_eq!(result["isError"], true);
                assert_eq!(result["content"][0]["text"], safe_http_failure_message(500));
                assert!(!messages[0].to_string().contains("¢ह😀"));
            } else {
                assert_eq!(result["isError"], false);
                assert_eq!(
                    serde_json::from_str::<Value>(result["content"][0]["text"].as_str().unwrap())
                        .unwrap(),
                    if mode == "projection" {
                        json!({"id":7})
                    } else {
                        json!({"id":7,"title":"¢ह😀"})
                    }
                );
                if mode == "schema" {
                    assert_eq!(result["structuredContent"], json!({"id":7,"title":"¢ह😀"}));
                }
            }
        }
    }

    #[tokio::test]
    async fn decoded_subscription_messages_bypass_progressive_text_decoding() {
        let bytes = "{\"id\":\"¢ह😀\"}".as_bytes();
        let mut stream = text_stream(supplied_chunks(&[bytes, bytes]), None).await;
        stream.websocket_messages = Some(Vec::new());
        stream.structured_output = true;
        let messages = stream_messages(stream).await;
        assert_eq!(messages.len(), 3);
        for (index, message) in messages[..2].iter().enumerate() {
            assert_eq!(message["method"], "notifications/message");
            assert_eq!(
                message["params"]["data"],
                json!({"message":{"id":"¢ह😀"},"index":index + 1})
            );
        }
        assert_eq!(messages[2]["result"]["isError"], false);
        assert_eq!(
            messages[2]["result"]["structuredContent"],
            json!({"messages":[{"id":"¢ह😀"},{"id":"¢ह😀"}]})
        );
    }

    #[tokio::test]
    async fn local_admission_diagnostics_are_exact_and_equivalent_in_json_and_sse() {
        for (raw, expected) in [
            (
                "upstream admission deadline exceeded",
                "Gateway timed out waiting for local admission; retry shortly.",
            ),
            (
                "upstream admission queue is full",
                "Gateway admission queue is full; retry shortly.",
            ),
            (
                "upstream origin admission capacity exceeded",
                "Gateway origin admission capacity is full; retry shortly.",
            ),
            (
                "upstream admission state unavailable",
                "Gateway admission is unavailable; retry shortly.",
            ),
            (
                "upstream execution deadline exceeded",
                "Upstream operation timed out; check the service and retry.",
            ),
        ] {
            let error = ReifyError::ExecutionError(raw.into());
            assert_eq!(safe_execution_failure_message(&error), expected);
            assert_eq!(safe_mount_failure_message(&error), expected);
            let mut replies = Vec::new();
            for sse in [false, true] {
                let response = execution_failure(json!("diagnostic"), &error, sse);
                assert_eq!(response.status(), StatusCode::OK);
                let bytes = axum::body::to_bytes(response.into_body(), 8192)
                    .await
                    .unwrap();
                let wire = std::str::from_utf8(&bytes).unwrap();
                let data = if sse {
                    assert_eq!(wire.matches("event: message").count(), 1);
                    wire.lines()
                        .find_map(|line| line.strip_prefix("data: "))
                        .unwrap()
                } else {
                    wire
                };
                let reply: Value = serde_json::from_str(data).unwrap();
                assert_eq!(reply["id"], "diagnostic");
                assert_eq!(reply["result"]["isError"], true);
                assert_eq!(reply["result"]["content"][0]["text"], expected);
                assert!(reply["result"]["_meta"].get("reify/upstream").is_none());
                assert!(reply["result"].get("structuredContent").is_none());
                replies.push(reply);
            }
            assert_eq!(replies[0], replies[1]);
        }
        for raw in [
            "upstream admission queue is full: https://example.test/private",
            "remote admission deadline exceeded: private",
            "UPSTREAM ADMISSION QUEUE IS FULL",
        ] {
            let error = ReifyError::ExecutionError(raw.into());
            let message = safe_execution_failure_message(&error);
            assert!(!message.starts_with("Gateway"));
            assert!(!message.contains("private"));
            assert!(!message.contains("example.test"));
        }
    }
}
