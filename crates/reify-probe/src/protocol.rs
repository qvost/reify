//! Shared bounded request/response decoding at the browser protocol boundary.
use base64::{Engine, engine::general_purpose::STANDARD};
use reify_core::{
    ReifyError,
    domain::{BodyEncoding, grpc_web::Format},
};
use serde_json::{Value, json};
use std::collections::HashMap;
const MAX_BODY: usize = 1024 * 1024;
fn invalid() -> ReifyError {
    ReifyError::SchemaValidationError("unavailable or invalid captured protocol body".into())
}

/// Decode browser postDataEntries without passing binary data through UTF-8.
/// The entries take precedence over postData, which can be lossy for protobuf.
pub fn decode_request(
    request: &Value,
    headers: &HashMap<String, String>,
) -> Result<Option<Value>, ReifyError> {
    let request = request.as_object().ok_or_else(invalid)?;
    decode_request_fields(request, headers)
}
pub(crate) fn decode_request_fields(
    request: &serde_json::Map<String, Value>,
    headers: &HashMap<String, String>,
) -> Result<Option<Value>, ReifyError> {
    let encoding = BodyEncoding::from_headers(headers).ok_or_else(invalid)?;
    let bytes = if let Some(entries) = request.get("postDataEntries") {
        let entries = entries
            .as_array()
            .filter(|v| v.len() <= 1024)
            .ok_or_else(invalid)?;
        let mut bytes = Vec::new();
        for entry in entries {
            let raw = entry
                .get("bytes")
                .and_then(Value::as_str)
                .filter(|s| s.len() <= MAX_BODY * 4 / 3 + 4)
                .ok_or_else(invalid)?;
            let part = STANDARD.decode(raw).map_err(|_| invalid())?;
            if bytes.len().saturating_add(part.len()) > MAX_BODY {
                return Err(invalid());
            }
            bytes.extend(part);
        }
        bytes
    } else if let Some(post) = request.get("postData").and_then(Value::as_str) {
        if post.len() > MAX_BODY {
            return Err(invalid());
        }
        post.as_bytes().to_vec()
    } else if request.get("hasPostData").and_then(Value::as_bool) == Some(true) {
        return Err(invalid());
    } else {
        return Ok(None);
    };
    if let Some(format) = encoding.grpc_web() {
        return format.decode_request(&bytes).map(Some);
    }
    let text = std::str::from_utf8(&bytes).map_err(|_| invalid())?;
    Ok(Some(match encoding {
        BodyEncoding::FormUrlEncoded => reify_core::domain::decode_form(text)?,
        BodyEncoding::Graphql => json!({"query":text}),
        _ => serde_json::from_slice(&bytes).map_err(|_| invalid())?,
    }))
}
/// Decode a CDP response body, applying its actual response Content-Type.
pub fn decode_response(
    response: &Value,
    headers: &HashMap<String, String>,
) -> Result<Value, ReifyError> {
    let body = response
        .get("body")
        .and_then(Value::as_str)
        .filter(|s| s.len() <= MAX_BODY * 4 / 3 + 4)
        .ok_or_else(invalid)?;
    let bytes = if response.get("base64Encoded").and_then(Value::as_bool) == Some(true) {
        STANDARD.decode(body).map_err(|_| invalid())?
    } else {
        body.as_bytes().to_vec()
    };
    if bytes.len() > MAX_BODY {
        return Err(invalid());
    }
    if let Some(format) = headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case("content-type"))
        .and_then(|(_, value)| Format::from_mime(value))
    {
        let status = headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case("grpc-status"))
            .map(|(_, value)| value.as_str());
        return format.decode_response(&bytes, status);
    }
    if headers.iter().any(|(key, value)| {
        key.eq_ignore_ascii_case("content-type")
            && value
                .split(';')
                .next()
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("text/event-stream"))
    }) {
        let mut decoder = reify_core::domain::graphql_sse::Decoder::default();
        let messages = decoder.push(&bytes)?;
        decoder.finish()?;
        return Ok(json!({"messages":messages}));
    }
    serde_json::from_slice(&bytes).map_err(|_| invalid())
}
