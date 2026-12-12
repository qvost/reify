//! Borrowed response views stream cached definition JSON without rebuilding trees.
use axum::{
    Json,
    response::{IntoResponse, Response, Sse, sse::Event},
};
use futures_util::{Stream, stream};
use http::{HeaderValue, StatusCode};
use reify_core::{
    ReifyError,
    mcp::{CacheHint, CacheScope, PROTOCOL_VERSION},
};
use serde::{Serialize, Serializer, ser::SerializeSeq};
use serde_json::{Value, value::RawValue};
use std::{sync::LazyLock, time::Duration};
#[derive(Serialize)]
pub(crate) struct ServerInfo {
    name: &'static str,
    version: &'static str,
}
pub(crate) fn info() -> ServerInfo {
    ServerInfo {
        name: "reify",
        version: env!("CARGO_PKG_VERSION"),
    }
}
#[derive(Serialize)]
struct Meta {
    #[serde(rename = "io.modelcontextprotocol/serverInfo")]
    server: ServerInfo,
    #[serde(rename = "reify/cacheHint")]
    cache: CacheHint,
}
fn meta(ttl: Duration, scope: CacheScope) -> Meta {
    Meta {
        server: info(),
        cache: CacheHint {
            ttl_ms: ttl.as_millis().min(u64::MAX as u128) as u64,
            cache_scope: scope,
            revalidate_in_background: false,
        },
    }
}
static ROOT: LazyLock<Result<Box<RawValue>, ReifyError>> =
    LazyLock::new(|| crate::handler::meta_tool().to_mcp_json());
static DISPATCH: LazyLock<Result<Box<RawValue>, ReifyError>> =
    LazyLock::new(|| crate::handler::dispatch_tool().to_mcp_json());
struct Tools<'a> {
    definitions: &'a [Box<RawValue>],
    root: bool,
}
impl Serialize for Tools<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut seq = s.serialize_seq(Some(self.definitions.len() + 2 * usize::from(self.root)))?;
        if self.root {
            let root = ROOT.as_ref().map_err(serde::ser::Error::custom)?;
            seq.serialize_element(root)?;
            let dispatch = DISPATCH.as_ref().map_err(serde::ser::Error::custom)?;
            seq.serialize_element(dispatch)?;
        }
        for tool in self.definitions {
            seq.serialize_element(tool)?;
        }
        seq.end()
    }
}
#[derive(Serialize)]
struct Envelope<'a, T> {
    jsonrpc: &'static str,
    id: &'a Value,
    result: T,
}
/// Serialize a typed result once; the caller owns its exact result metadata.
pub(crate) fn result_response<T: Serialize>(
    id: &Value,
    result: T,
    ttl: Duration,
    scope: CacheScope,
    streaming: bool,
) -> Result<Response, ReifyError> {
    let envelope = Envelope {
        jsonrpc: "2.0",
        id,
        result,
    };
    if streaming {
        let event = Event::default()
            .event("message")
            .data(serde_json::to_string(&envelope)?);
        Ok(sse_response(stream::iter([Ok(event)]), ttl, scope))
    } else {
        let bytes = serde_json::to_vec(&envelope)?;
        Ok(finish(
            (
                StatusCode::OK,
                [("content-type", "application/json")],
                bytes,
            )
                .into_response(),
            ttl,
            scope,
        ))
    }
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct List<'a> {
    result_type: &'static str,
    tools: Tools<'a>,
    ttl_ms: u64,
    cache_scope: &'static str,
    #[serde(rename = "_meta")]
    meta: Meta,
}
pub(crate) fn list(
    id: &Value,
    definitions: &[Box<RawValue>],
    ttl: Duration,
    scope: CacheScope,
) -> Response {
    finish(
        Json(Envelope {
            jsonrpc: "2.0",
            id,
            result: List {
                result_type: "complete",
                tools: Tools {
                    definitions,
                    root: true,
                },
                ttl_ms: ttl.as_millis().min(u64::MAX as u128) as u64,
                cache_scope: "private",
                meta: meta(ttl, scope),
            },
        })
        .into_response(),
        ttl,
        scope,
    )
}
#[derive(Serialize)]
struct Text<'a> {
    r#type: &'static str,
    text: &'a str,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Mounted<'a> {
    mount: &'a str,
    tools: Tools<'a>,
    primary_tool_name: Option<&'a str>,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Bootstrap<'a> {
    result_type: &'static str,
    content: [Text<'a>; 2],
    is_error: bool,
    structured_content: Mounted<'a>,
    #[serde(rename = "_meta")]
    meta: Meta,
}
pub(crate) fn bootstrap(
    id: &Value,
    definitions: &[Box<RawValue>],
    token: &str,
    primary: Option<&str>,
    ttl: Duration,
    scope: CacheScope,
) -> Response {
    let mounted = Mounted {
        mount: token,
        tools: Tools {
            definitions,
            root: false,
        },
        primary_tool_name: primary,
    };
    // Some clients forward only text content to the model, including OpenCode.
    let text = match serde_json::to_string(&mounted) {
        Ok(text) => text,
        Err(_) => return invalid_cache(id.clone()),
    };
    let result = Bootstrap {
        result_type: "complete",
        content: [
            Text {
                r#type: "text",
                text: "Call reify_call with mount set to the returned token, tool set to primaryToolName or a returned tool name, and arguments matching that tool's inputSchema. Advanced clients can also use params._meta[\"reify/mount\"] on tools/list and direct tools/call requests.",
            },
            Text {
                r#type: "text",
                text: &text,
            },
        ],
        is_error: false,
        structured_content: mounted,
        meta: meta(ttl, scope),
    };
    finish(
        Json(Envelope {
            jsonrpc: "2.0",
            id,
            result,
        })
        .into_response(),
        ttl,
        scope,
    )
}
pub(crate) fn finish(mut response: Response, ttl: Duration, scope: CacheScope) -> Response {
    let headers = response.headers_mut();
    headers.insert(
        "mcp-protocol-version",
        HeaderValue::from_static(PROTOCOL_VERSION),
    );
    headers.insert(
        "mcp-cache-scope",
        HeaderValue::from_static(match scope {
            CacheScope::Task => "task",
            CacheScope::Domain => "domain",
            CacheScope::Global => "global",
        }),
    );
    headers.insert(
        "mcp-ttl-ms",
        HeaderValue::from(ttl.as_millis().min(u64::MAX as u128) as u64),
    );
    headers.insert("mcp-stream", HeaderValue::from_static("false"));
    headers.insert("cache-control", HeaderValue::from_static("no-store"));
    response
}

/// Replace the default response revision with the version negotiated by the client.
pub(crate) fn set_protocol_version(mut response: Response, version: &str) -> Response {
    if let Ok(version) = HeaderValue::from_str(version) {
        response
            .headers_mut()
            .insert("mcp-protocol-version", version);
    }
    response
}
/// Format one JSON-RPC message as an SSE `message` event.
pub(crate) fn sse_message(value: &Value) -> Result<Event, ReifyError> {
    Ok(Event::default()
        .event("message")
        .data(serde_json::to_string(value)?))
}
/// Build a request-scoped SSE response with the MCP stream headers.
pub(crate) fn sse_response<S>(stream: S, ttl: Duration, scope: CacheScope) -> Response
where
    S: Stream<Item = Result<Event, ReifyError>> + Send + 'static,
{
    let mut response = Sse::new(stream).into_response();
    let headers = response.headers_mut();
    headers.insert(
        "content-type",
        HeaderValue::from_static("text/event-stream; charset=utf-8"),
    );
    headers.insert("cache-control", HeaderValue::from_static("no-cache"));
    headers.insert("connection", HeaderValue::from_static("keep-alive"));
    headers.insert("x-accel-buffering", HeaderValue::from_static("no"));
    headers.insert(
        "mcp-protocol-version",
        HeaderValue::from_static(PROTOCOL_VERSION),
    );
    headers.insert(
        "mcp-cache-scope",
        HeaderValue::from_static(match scope {
            CacheScope::Task => "task",
            CacheScope::Domain => "domain",
            CacheScope::Global => "global",
        }),
    );
    headers.insert(
        "mcp-ttl-ms",
        HeaderValue::from(ttl.as_millis().min(u64::MAX as u128) as u64),
    );
    headers.insert("mcp-stream", HeaderValue::from_static("true"));
    response
}
pub(crate) fn invalid_cache(id: Value) -> Response {
    crate::handler::error(
        StatusCode::INTERNAL_SERVER_ERROR,
        id,
        -32603,
        "Invalid cached tool schema",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn maximum_ttl_is_clamped_identically_for_json_and_sse() {
        for ttl in [
            Duration::ZERO,
            Duration::from_millis(u64::MAX),
            Duration::MAX,
        ] {
            let expected = ttl.as_millis().min(u64::MAX as u128).to_string();
            let json = finish(
                Json(serde_json::json!({})).into_response(),
                ttl,
                CacheScope::Global,
            );
            let body = serde_json::json!({"id":"quote\"\n世界", "result":{"text":"\0\r\n🦀"}});
            let sse = sse_response(stream::iter([sse_message(&body)]), ttl, CacheScope::Global);
            for response in [&json, &sse] {
                assert_eq!(response.headers()["mcp-ttl-ms"], expected);
                assert_eq!(response.headers()["mcp-cache-scope"], "global");
            }
            let bytes = axum::body::to_bytes(sse.into_body(), 4096).await.unwrap();
            let text = std::str::from_utf8(&bytes).unwrap();
            assert_eq!(text.matches("event: message").count(), 1);
            let data = text
                .lines()
                .find_map(|line| line.strip_prefix("data: "))
                .unwrap();
            assert_eq!(serde_json::from_str::<Value>(data).unwrap(), body);
        }
    }
    #[test]
    fn typed_envelopes_propagate_serialization_errors_on_both_paths() {
        struct Broken;
        impl Serialize for Broken {
            fn serialize<S: Serializer>(&self, _: S) -> Result<S::Ok, S::Error> {
                Err(serde::ser::Error::custom("test serializer failure"))
            }
        }
        for streaming in [false, true] {
            assert!(matches!(
                result_response(
                    &serde_json::json!(7),
                    Broken,
                    Duration::ZERO,
                    CacheScope::Task,
                    streaming
                ),
                Err(ReifyError::SerializationError(_))
            ));
        }
    }
    #[tokio::test]
    async fn borrowed_wire_matches_owned_results_without_losing_json_escaping() {
        let id = serde_json::json!("id \" 世界");
        let ttl = Duration::from_millis(123);
        let scope = CacheScope::Domain;
        let raw = crate::handler::meta_tool().to_mcp_json().unwrap();
        let definitions = vec![raw];
        let response = list(&id, &definitions, ttl, scope);
        assert_eq!(response.headers()["mcp-cache-scope"], "domain");
        let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["id"], id);
        assert_eq!(value["result"]["tools"].as_array().unwrap().len(), 3);
        assert_eq!(value["result"]["tools"][0]["name"], "reify");
        assert_eq!(
            value["result"]["tools"][1],
            crate::handler::dispatch_tool().to_mcp_value().unwrap()
        );
        assert_eq!(
            value["result"]["tools"][2],
            crate::handler::meta_tool().to_mcp_value().unwrap()
        );
        assert_eq!(value["result"]["ttlMs"], 123);
        let response = bootstrap(&id, &definitions, "token", Some("reify"), ttl, scope);
        let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            value["result"]["structuredContent"]["tools"][0],
            crate::handler::meta_tool().to_mcp_value().unwrap()
        );
        assert_eq!(
            value["result"]["_meta"]["reify/cacheHint"]["cacheScope"],
            "domain"
        );
        assert_eq!(value["result"]["isError"], false);
        let text = value["result"]["content"][1]["text"].as_str().unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(text).unwrap(),
            value["result"]["structuredContent"]
        );
    }
    #[tokio::test]
    async fn bootstrap_text_preserves_the_mount_and_schema_in_json_and_sse() {
        let id = serde_json::json!("escaped \" 世界");
        let definition = serde_json::json!({
            "name":"read_世界",
            "description":"Read \"quoted\" text",
            "inputSchema":{"type":"object","required":["section"],"additionalProperties":false,
                "properties":{"section":{"type":"string","enum":["methods","結果"]}}}
        });
        let definitions = vec![RawValue::from_string(definition.to_string()).unwrap()];
        let ttl = Duration::from_millis(123);
        let response = bootstrap(
            &id,
            &definitions,
            "r1.test-token",
            Some("read_世界"),
            ttl,
            CacheScope::Task,
        );
        let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let json: Value = serde_json::from_slice(&bytes).unwrap();
        let structured = &json["result"]["structuredContent"];
        assert_eq!(
            structured,
            &serde_json::json!({
                "mount":"r1.test-token","tools":[definition],"primaryToolName":"read_世界"
            })
        );
        let text = json["result"]["content"][1]["text"].as_str().unwrap();
        assert_eq!(&serde_json::from_str::<Value>(text).unwrap(), structured);
        let sse = result_response(&id, &json["result"], ttl, CacheScope::Task, true).unwrap();
        let bytes = axum::body::to_bytes(sse.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let wire = std::str::from_utf8(&bytes).unwrap();
        assert_eq!(wire.matches("event: message").count(), 1);
        let data = wire
            .lines()
            .find_map(|line| line.strip_prefix("data: "))
            .unwrap();
        assert_eq!(serde_json::from_str::<Value>(data).unwrap(), json);
    }
}
