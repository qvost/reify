//! Validated targets, captured traffic, authentication, and compiled execution plans.
mod auth;
mod body;
/// Bounded GraphQL SSE event decoding.
pub mod graphql_sse;
/// Bounded gRPC-Web framing and descriptor-free protobuf wire values.
pub mod grpc_web;
/// Explicit sequential workflows and bounded JSON value selection.
pub mod workflow;
use crate::{ReifyError, mcp::ToolDefinition};
pub use body::{BodyEncoding, decode_form, encode_form, is_mutating_method, multipart_fields};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use url::Url;
use uuid::Uuid;

/// A canonical HTTP(S) compilation target.
/// Deserialization also passes through the constructor's validation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "TargetWire")]
pub struct Target {
    /// Canonical URL. URL serialization retains `/` for an origin's root path.
    pub url: Url,
    /// Lowercased goal with Unicode whitespace collapsed; blank becomes absent.
    pub goal: Option<String>,
    /// Explicit DNS host rules for read-only cross-origin API discovery.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_api_hosts: Vec<String>,
}
#[derive(Deserialize)]
struct TargetWire {
    url: String,
    goal: Option<String>,
    #[serde(default)]
    allowed_api_hosts: Vec<String>,
}
impl TryFrom<TargetWire> for Target {
    type Error = ReifyError;
    fn try_from(w: TargetWire) -> Result<Self, Self::Error> {
        Self::new_with_allowed_api_hosts(&w.url, w.goal, w.allowed_api_hosts)
    }
}
/// Normalize a goal for deterministic matching and caching.
pub fn normalize_goal(goal: &str) -> String {
    let mut normalized = String::with_capacity(goal.len());
    for word in goal.split_whitespace() {
        if !normalized.is_empty() {
            normalized.push(' ');
        }
        normalized.push_str(word);
    }
    if normalized.is_ascii() {
        normalized.make_ascii_lowercase();
        normalized
    } else {
        normalized.to_lowercase()
    }
}
impl Target {
    /// Explicitly read the current document without activating discovery controls.
    pub fn is_document_goal(&self) -> bool {
        matches!(
            self.goal.as_deref(),
            Some("read page" | "read document" | "read webpage" | "inspect page")
        )
    }

    /// Validate an absolute HTTP(S) URL, remove fragments, empty queries, and
    /// non-root trailing slashes. Nonempty queries and encoded slashes survive.
    pub fn new(url: &str, goal: Option<String>) -> Result<Self, ReifyError> {
        Self::new_with_allowed_api_hosts(url, goal, Vec::new())
    }
    /// Validate a target with explicit read-only cross-origin API host rules.
    pub fn new_with_allowed_api_hosts(
        url: &str,
        goal: Option<String>,
        allowed_api_hosts: Vec<String>,
    ) -> Result<Self, ReifyError> {
        let url = Url::parse(url).map_err(|e| ReifyError::InvalidTargetUrl(e.to_string()))?;
        Self::from_url_with_allowed_api_hosts(url, goal, allowed_api_hosts)
    }
    /// Normalize an already parsed URL without parsing and allocating it again.
    pub fn from_url(url: Url, goal: Option<String>) -> Result<Self, ReifyError> {
        Self::from_url_with_allowed_api_hosts(url, goal, Vec::new())
    }
    /// Normalize an already parsed URL and validate API host rules.
    pub fn from_url_with_allowed_api_hosts(
        mut url: Url,
        goal: Option<String>,
        allowed_api_hosts: Vec<String>,
    ) -> Result<Self, ReifyError> {
        if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
            return Err(ReifyError::InvalidTargetUrl(
                "expected absolute HTTP or HTTPS URL".into(),
            ));
        }
        url.set_fragment(None);
        if url.query() == Some("") {
            url.set_query(None);
        }
        let path = url.path().trim_end_matches('/');
        if path != url.path() {
            let path = if path.is_empty() {
                "/".to_owned()
            } else {
                path.to_owned()
            };
            url.set_path(&path);
        }
        let goal = goal.map(|g| normalize_goal(&g)).filter(|g| !g.is_empty());
        let mut allowed_api_hosts = allowed_api_hosts
            .into_iter()
            .map(|host| {
                crate::security::validate_api_host_rule(&host)
                    .map_err(|error| ReifyError::InvalidTargetUrl(error.into()))
            })
            .collect::<Result<Vec<_>, _>>()?;
        allowed_api_hosts.sort();
        allowed_api_hosts.dedup();
        Ok(Self {
            url,
            goal,
            allowed_api_hosts,
        })
    }
}
/// Browser request initiator category.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ResourceType {
    /// XMLHttpRequest.
    Xhr,
    /// Fetch API.
    Fetch,
    /// WebSocket connection.
    WebSocket,
    /// All other browser resource types.
    Other,
}
/// One observed upstream exchange. Header lookup helpers are case-insensitive.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CapturedFrame {
    /// Globally unique capture identifier, typically `Uuid::new_v4()`.
    pub id: Uuid,
    /// Request URL.
    pub url: Url,
    /// HTTP method.
    pub method: String,
    /// Observed request headers.
    pub request_headers: HashMap<String, String>,
    /// Parsed JSON request body, when available.
    pub request_body: Option<Value>,
    /// HTTP response status.
    pub status_code: u16,
    /// Observed response headers.
    pub response_headers: HashMap<String, String>,
    /// Parsed JSON response body, when available.
    pub response_body: Option<Value>,
    /// Capture time in UTC.
    pub timestamp: DateTime<Utc>,
    /// Browser initiator category.
    pub resource_type: ResourceType,
}
fn has_json_mime(headers: &HashMap<String, String>) -> bool {
    headers.iter().any(|(k, v)| {
        if !k.eq_ignore_ascii_case("content-type") {
            return false;
        }
        let mime = v.split(';').next().unwrap_or("").trim();
        let Some((kind, subtype)) = mime.split_once('/') else {
            return false;
        };
        !kind.is_empty()
            && !subtype.contains('/')
            && (subtype.eq_ignore_ascii_case("json")
                || subtype
                    .get(subtype.len().saturating_sub(5)..)
                    .is_some_and(|s| s.eq_ignore_ascii_case("+json")))
    })
}
fn graphql_body(value: &Value) -> bool {
    match value {
        Value::Object(o) => {
            o.get("query").is_some_and(Value::is_string)
                || o.get("extensions")
                    .and_then(|e| e.get("persistedQuery"))
                    .is_some_and(Value::is_object)
        }
        Value::Array(a) => !a.is_empty() && a.iter().all(graphql_body),
        _ => false,
    }
}
impl CapturedFrame {
    /// An explicitly marked JSON WebSocket observation, never an HTTP exchange.
    pub fn is_websocket(&self) -> bool {
        self.resource_type == ResourceType::WebSocket
            && matches!(self.url.scheme(), "ws" | "wss")
            && self.status_code == 101
            && self
                .response_headers
                .get("x-reify-stream")
                .is_some_and(|v| v == "websocket")
    }
    /// Whether this frame is an extracted JSON projection of an HTML document
    /// or Next.js/Remix route-data payload rather than an application API.
    pub fn is_ssr_projection(&self) -> bool {
        self.response_headers
            .keys()
            .any(|header| header.eq_ignore_ascii_case("x-reify-ssr-state"))
            || (self.method.eq_ignore_ascii_case("GET")
                && (self.url.path().starts_with("/_next/data/")
                    || self
                        .url
                        .query_pairs()
                        .any(|(key, _)| matches!(key.as_ref(), "_rsc" | "_data"))
                    || self.response_headers.iter().any(|(name, value)| {
                        name.eq_ignore_ascii_case("content-type")
                            && value.split(';').next().is_some_and(|mime| {
                                mime.trim().eq_ignore_ascii_case("text/x-component")
                            })
                    })
                    || self.response_body.as_ref().is_some_and(|body| {
                        body.get("__N_SSG").and_then(Value::as_bool) == Some(true)
                            || body.get("__N_SSP").and_then(Value::as_bool) == Some(true)
                    })))
    }

    /// Detect JSON MIME types, including structured `+json` suffixes. An already
    /// parsed response body also establishes JSON when Content-Type is absent/wrong.
    pub fn is_json_response(&self) -> bool {
        self.response_body.is_some() || has_json_mime(&self.response_headers)
    }
    /// Heuristically detect GraphQL endpoints, query bodies (including batches),
    /// persisted queries, and GET query parameters. Does not parse GraphQL syntax.
    pub fn is_graphql(&self) -> bool {
        self.url.path_segments().is_some_and(|segments| {
            segments
                .into_iter()
                .any(|s| s.eq_ignore_ascii_case("graphql"))
        }) || self.request_body.as_ref().is_some_and(graphql_body)
            || self.url.query_pairs().any(|(k, v)| {
                (k == "query" && !v.trim().is_empty())
                    || (k == "extensions"
                        && serde_json::from_str::<Value>(&v)
                            .is_ok_and(|e| e.get("persistedQuery").is_some_and(Value::is_object)))
            })
    }
}
/// Per-execution credentials. Intentionally does not implement Debug to avoid
/// accidentally logging secrets. Serialization is for trusted bridge transport.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthContext {
    /// Cookie names and values.
    pub cookies: HashMap<String, String>,
    /// Complete Authorization header value.
    pub authorization_header: Option<String>,
    /// CSRF token names and values.
    pub csrf_tokens: HashMap<String, String>,
    /// Additional upstream headers.
    pub custom_headers: HashMap<String, String>,
    /// Credential expiry, if known.
    pub expires_at: Option<DateTime<Utc>>,
}
/// Classification based on whether a probe observed API frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SiteType {
    /// The probe retained at least one API frame.
    DynamicApplication,
    /// The probe retained no API frames.
    StaticDocument,
}
/// How a compiled tool interprets its upstream response.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolKind {
    /// Return an observed API response.
    #[default]
    WireRpc,
    /// Convert the document body to Markdown.
    DocumentReader,
    /// Return links discovered in the document.
    LinkExtractor,
    /// Return contact details discovered in the document.
    ContactExtractor,
    /// Return Markdown, links, and contact details from one document fetch.
    DocumentInspector,
    /// Subscribe to a captured Server-Sent Events stream.
    StreamSubscription,
    /// Send explicit JSON initialization messages and subscribe to WebSocket JSON messages.
    WebSocketSubscription,
    /// Execute an explicitly compiled, fail-fast sequence of HTTP JSON calls.
    Workflow,
}
impl ToolKind {
    fn is_wire_rpc(&self) -> bool {
        *self == Self::WireRpc
    }
    /// Conservative kind/method classification, including arbitrary WebSocket sends
    /// and workflows. Use `ExecutionSpec::is_mutation` for a resolved pipeline.
    pub fn is_mutating(self, method: &str) -> bool {
        matches!(self, Self::WebSocketSubscription | Self::Workflow)
            || (matches!(self, Self::WireRpc | Self::StreamSubscription)
                && is_mutating_method(method))
    }
    /// Whether this kind reads a page rather than an observed API or subscription.
    pub fn is_document(self) -> bool {
        matches!(
            self,
            Self::DocumentReader
                | Self::LinkExtractor
                | Self::ContactExtractor
                | Self::DocumentInspector
        )
    }
}
/// Browser handshake context for a JSON WebSocket subscription. Credentials and
/// observed application messages are deliberately excluded from this plan.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WebSocketSpec {
    /// HTTP(S) page origin sent in the browser's opening handshake.
    pub origin: String,
    /// Negotiated application protocol, if any; never the entire offered list.
    pub subprotocol: Option<String>,
}
impl WebSocketSpec {
    /// Maximum UTF-8 bytes in one captured or executed JSON message.
    pub const MAX_MESSAGE_BYTES: usize = 64 * 1024;
    /// Maximum total bytes in one explicitly supplied initialization sequence.
    pub const MAX_INITIAL_BYTES: usize = 64 * 1024;
    /// Maximum messages sent at the beginning of one subscription.
    pub const MAX_INITIAL_MESSAGES: usize = 16;
    /// Maximum messages received during one bounded subscription.
    pub const MAX_MESSAGES: usize = 256;
    /// Maximum total received JSON bytes during one subscription.
    pub const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

    /// Reject malformed origins and protocol/header injection before dialing.
    pub fn validate(&self) -> Result<(), ReifyError> {
        let invalid =
            || ReifyError::SchemaValidationError("invalid WebSocket handshake context".into());
        let origin = Url::parse(&self.origin).map_err(|_| invalid())?;
        if !matches!(origin.scheme(), "http" | "https")
            || origin.host_str().is_none()
            || origin.origin().ascii_serialization() != self.origin
            || self.subprotocol.as_ref().is_some_and(|protocol| {
                protocol.is_empty()
                    || protocol.len() > 128
                    || !protocol
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
            })
        {
            return Err(invalid());
        }
        Ok(())
    }
}
/// A discoverable tool paired with its upstream execution plan.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CompiledTool {
    /// True for wire methods which can cause upstream side effects.
    pub is_mutation: bool,
    /// Public tool signature.
    pub definition: ToolDefinition,
    /// Older serialized plans omit this field and execute as wire RPCs.
    #[serde(default, skip_serializing_if = "ToolKind::is_wire_rpc")]
    pub execution_mode: ToolKind,
    /// Upstream request construction rules.
    pub execution: ExecutionSpec,
}
/// Declarative execution configuration; interpolation belongs to the executor.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExecutionSpec {
    /// Present only for workflow plans; legacy tools execute a single request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pipeline: Option<workflow::WorkflowSpec>,
    /// Present only for WebSocket subscription plans; absent in legacy plans.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub websocket: Option<WebSocketSpec>,
    /// Request-body serialization. Legacy plans default to JSON.
    #[serde(default, skip_serializing_if = "BodyEncoding::is_json")]
    pub body_encoding: BodyEncoding,
    /// URL template containing executor-defined placeholders.
    pub upstream_url_template: String,
    /// Upstream HTTP method.
    pub http_method: String,
    /// Whether this is a verified read-only Algolia search POST.
    #[serde(default, skip_serializing_if = "is_false")]
    pub read_only_post: bool,
    /// Tool argument name to upstream query parameter name.
    pub query_param_mappings: HashMap<String, String>,
    /// Defaults for optional arguments embedded in URL path segments.
    #[serde(default)]
    pub path_parameter_defaults: HashMap<String, String>,
    /// Optional request JSON template.
    pub body_template: Option<Value>,
    /// Credential keys the executor must resolve before making a request.
    pub required_auth_keys: Vec<String>,
}

impl ExecutionSpec {
    /// Determine side effects from the actual plan rather than caller metadata.
    pub fn is_mutation(&self, kind: ToolKind) -> bool {
        if self.read_only_post {
            false
        } else if kind == ToolKind::Workflow {
            self.pipeline
                .as_ref()
                .is_some_and(workflow::WorkflowSpec::is_mutation)
        } else {
            kind.is_mutating(&self.http_method)
        }
    }
    /// Reject mismatched, recursive or ambiguous workflow plans before execution.
    pub fn validate_pipeline(&self, kind: ToolKind) -> Result<(), ReifyError> {
        if self.read_only_post
            && (kind != ToolKind::WireRpc
                || !self.http_method.eq_ignore_ascii_case("POST")
                || self.body_encoding != BodyEncoding::Json
                || self.body_template.is_none()
                || !is_algolia_search_endpoint(&self.upstream_url_template))
        {
            return Err(ReifyError::SchemaValidationError(
                "invalid read-only search request".into(),
            ));
        }
        match (&self.pipeline, kind) {
            (Some(pipeline), ToolKind::Workflow) => {
                if !self.upstream_url_template.is_empty()
                    || self.http_method != "WORKFLOW"
                    || self.websocket.is_some()
                    || !self.query_param_mappings.is_empty()
                    || !self.path_parameter_defaults.is_empty()
                    || self.body_template.is_some()
                    || !self.required_auth_keys.is_empty()
                    || self.body_encoding != BodyEncoding::Json
                {
                    return Err(ReifyError::SchemaValidationError(
                        "workflow cannot carry a standalone request".into(),
                    ));
                }
                pipeline.validate()
            }
            (None, ToolKind::Workflow) | (Some(_), _) => Err(ReifyError::SchemaValidationError(
                "workflow execution kind/pipeline mismatch".into(),
            )),
            (None, _) => Ok(()),
        }
    }
}

fn is_false(value: &bool) -> bool {
    !value
}

fn is_algolia_search_endpoint(value: &str) -> bool {
    url::Url::parse(value).is_ok_and(|url| crate::security::is_algolia_search_url(&url))
}

impl<'de> Deserialize<'de> for CompiledTool {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Wire {
            definition: ToolDefinition,
            #[serde(default)]
            execution_mode: ToolKind,
            execution: ExecutionSpec,
            is_mutation: Option<bool>,
        }
        let wire = Wire::deserialize(deserializer)?;
        wire.execution
            .validate_pipeline(wire.execution_mode)
            .map_err(serde::de::Error::custom)?;
        let is_mutation = wire.execution.is_mutation(wire.execution_mode);
        if wire.is_mutation.is_some_and(|flag| flag != is_mutation) {
            return Err(serde::de::Error::custom(
                "mutation flag conflicts with execution method",
            ));
        }
        Ok(Self {
            definition: wire.definition,
            execution_mode: wire.execution_mode,
            execution: wire.execution,
            is_mutation,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::Target;

    #[test]
    fn document_goals_match_only_explicit_normalized_phrases() {
        for goal in [
            "Read  PAGE",
            "read\tdocument",
            "read webpage",
            "  inspect page  ",
        ] {
            let target = Target::new("https://example.com/docs", Some(goal.into())).unwrap();
            assert!(target.is_document_goal(), "{goal}");
        }
        for goal in [
            None,
            Some(""),
            Some("read accounts"),
            Some("read documents"),
            Some("search page"),
            Some("search Python documentation"),
            Some("page metadata"),
            Some("read page and delete account"),
        ] {
            let target = Target::new("https://example.com/docs", goal.map(str::to_owned)).unwrap();
            assert!(!target.is_document_goal(), "{goal:?}");
        }
    }
}
