//! Observed request encodings and strict, bounded form-body decoding.
use crate::ReifyError;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::HashMap;

/// The supported upstream serialization of a compiled request body.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BodyEncoding {
    /// Typed JSON, including scalar and array bodies.
    #[default]
    Json,
    /// HTML form fields, retaining repeated keys as arrays of strings.
    FormUrlEncoded,
    /// Multipart form fields containing only bounded UTF-8 text values.
    Multipart,
    /// Binary gRPC-Web protobuf messages.
    GrpcWeb,
    /// Base64 gRPC-Web protobuf messages.
    GrpcWebText,
    /// Binary gRPC-Web JSON messages.
    GrpcWebJson,
    /// Base64 gRPC-Web JSON messages.
    GrpcWebTextJson,
    /// A raw GraphQL operation document.
    Graphql,
}
impl BodyEncoding {
    pub(crate) fn is_json(&self) -> bool {
        *self == Self::Json
    }
    /// gRPC-Web framing configuration, if this is an RPC encoding.
    pub fn grpc_web(self) -> Option<super::grpc_web::Format> {
        use super::grpc_web::Format;
        match self {
            Self::GrpcWeb => Some(Format {
                text: false,
                json: false,
            }),
            Self::GrpcWebText => Some(Format {
                text: true,
                json: false,
            }),
            Self::GrpcWebJson => Some(Format {
                text: false,
                json: true,
            }),
            Self::GrpcWebTextJson => Some(Format {
                text: true,
                json: true,
            }),
            _ => None,
        }
    }
    /// Identify observed encodings. Unknown content types are not replayable.
    pub fn from_headers(headers: &HashMap<String, String>) -> Option<Self> {
        let content_type = headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
            .map(|(_, v)| v.as_str());
        let mime = content_type.map(|value| value.split(';').next().unwrap_or("").trim());
        if let Some(format) = mime.and_then(super::grpc_web::Format::from_mime) {
            return Some(match (format.text, format.json) {
                (false, false) => Self::GrpcWeb,
                (true, false) => Self::GrpcWebText,
                (false, true) => Self::GrpcWebJson,
                (true, true) => Self::GrpcWebTextJson,
            });
        }
        match mime {
            None => Some(Self::Json),
            Some(v)
                if v.eq_ignore_ascii_case("application/json")
                    || v.rsplit_once('/').is_some_and(|(_, s)| {
                        s.get(s.len().saturating_sub(5)..)
                            .is_some_and(|s| s.eq_ignore_ascii_case("+json"))
                    }) =>
            {
                Some(Self::Json)
            }
            Some(v) if v.eq_ignore_ascii_case("application/x-www-form-urlencoded") => {
                Some(Self::FormUrlEncoded)
            }
            Some(v)
                if v.eq_ignore_ascii_case("multipart/form-data")
                    && content_type.is_some_and(valid_multipart_content_type) =>
            {
                Some(Self::Multipart)
            }
            Some(v) if v.eq_ignore_ascii_case("application/graphql") => Some(Self::Graphql),
            _ => None,
        }
    }
}

fn valid_multipart_content_type(content_type: &str) -> bool {
    content_type.split(';').skip(1).any(|parameter| {
        let Some((name, value)) = parameter.trim().split_once('=') else {
            return false;
        };
        name.trim().eq_ignore_ascii_case("boundary") && value.trim().trim_matches('"').len() >= 2
    })
}
/// Whether replaying an HTTP method can cause upstream side effects. Unknown
/// methods are conservative mutations, irrespective of case or response content.
pub fn is_mutating_method(method: &str) -> bool {
    !["GET", "HEAD", "OPTIONS"]
        .iter()
        .any(|safe| method.eq_ignore_ascii_case(safe))
}
fn invalid(message: &str) -> ReifyError {
    ReifyError::SchemaValidationError(message.into())
}
/// Decode a bounded UTF-8 form. Malformed percent escapes and invalid UTF-8 are
/// rejected instead of being silently converted into replacement characters.
pub fn decode_form(body: &str) -> Result<Value, ReifyError> {
    if body.len() > 1024 * 1024 {
        return Err(invalid("form body exceeds 1 MiB"));
    }
    let bytes = body.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            if !bytes.get(index + 1).is_some_and(u8::is_ascii_hexdigit)
                || !bytes.get(index + 2).is_some_and(u8::is_ascii_hexdigit)
            {
                return Err(invalid("malformed form percent escape"));
            }
            index += 3;
        } else {
            index += 1;
        }
    }
    let mut result = Map::new();
    for (count, pair) in body.split('&').filter(|p| !p.is_empty()).enumerate() {
        if count >= 1024 {
            return Err(invalid("form body exceeds 1024 fields"));
        }
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        let decode = |value: &str| {
            percent_encoding::percent_decode_str(&value.replace('+', " "))
                .decode_utf8()
                .map(|s| s.into_owned())
                .map_err(|_| invalid("form body is not UTF-8"))
        };
        let key = decode(key)?;
        let value = Value::String(decode(value)?);
        match result.entry(key) {
            serde_json::map::Entry::Vacant(e) => {
                e.insert(value);
            }
            serde_json::map::Entry::Occupied(mut e) => match e.get_mut() {
                Value::Array(values) => values.push(value),
                current => {
                    *current = Value::Array(vec![current.take(), value]);
                }
            },
        }
    }
    Ok(Value::Object(result))
}
/// Serialize a typed form body with deterministic key ordering and repeated
/// values. Nested objects, numbers and nulls are rejected, never stringified.
pub fn encode_form(body: &Value) -> Result<String, ReifyError> {
    let object = body
        .as_object()
        .ok_or_else(|| invalid("form body must be an object"))?;
    let mut fields: Vec<_> = object.iter().collect();
    fields.sort_by_key(|(key, _)| *key);
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    for (key, value) in fields {
        let values = value
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_else(|| std::slice::from_ref(value));
        for value in values {
            serializer.append_pair(
                key,
                value
                    .as_str()
                    .ok_or_else(|| invalid("form values must be strings"))?,
            );
        }
    }
    Ok(serializer.finish())
}

/// Validate and flatten bounded multipart fields while preserving repeated keys.
/// Binary, nested, and non-string values are rejected instead of being guessed.
pub fn multipart_fields(body: &Value) -> Result<Vec<(String, String)>, ReifyError> {
    const MAX_FIELDS: usize = 1024;
    const MAX_BYTES: usize = 1024 * 1024;

    let object = body
        .as_object()
        .ok_or_else(|| invalid("multipart body must be an object"))?;
    let mut fields = Vec::new();
    let mut bytes = 0usize;
    let mut entries: Vec<_> = object.iter().collect();
    entries.sort_by_key(|(key, _)| *key);
    for (key, value) in entries {
        let values = value
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_else(|| std::slice::from_ref(value));
        for value in values {
            let value = value
                .as_str()
                .ok_or_else(|| invalid("multipart form fields must be strings"))?;
            if fields.len() >= MAX_FIELDS {
                return Err(invalid("multipart body exceeds 1024 fields"));
            }
            bytes = bytes.saturating_add(key.len()).saturating_add(value.len());
            if bytes > MAX_BYTES {
                return Err(invalid("multipart text fields exceed 1 MiB"));
            }
            fields.push((key.clone(), value.to_owned()));
        }
    }
    Ok(fields)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn forms_preserve_empty_unicode_and_repeated_fields() {
        let value = decode_form("q=caf%C3%A9+notes&tag=a&tag=b&empty=&flag").unwrap();
        assert_eq!(
            value,
            json!({"q":"café notes", "tag":["a","b"], "empty":"", "flag":""})
        );
        assert_eq!(decode_form(&encode_form(&value).unwrap()).unwrap(), value);
    }
    #[test]
    fn malformed_forms_and_unrepresentable_values_are_rejected() {
        for body in ["x=%", "x=%0", "x=%GG", "x=%FF"] {
            assert!(decode_form(body).is_err());
        }
        for value in [
            json!([]),
            json!({"x":null}),
            json!({"x":1}),
            json!({"x":{}}),
            json!({"x":[true]}),
        ] {
            assert!(encode_form(&value).is_err());
        }
        assert!(decode_form(&"x".repeat(1024 * 1024 + 1)).is_err());
    }
    #[test]
    fn multipart_fields_are_sorted_repeated_and_bounded_text_only() {
        let fields = multipart_fields(&json!({"tag":["one", "two"], "name":"café"})).unwrap();
        assert_eq!(
            fields,
            [
                ("name".into(), "café".into()),
                ("tag".into(), "one".into()),
                ("tag".into(), "two".into())
            ]
        );
        for value in [
            json!([]),
            json!({"value": null}),
            json!({"value": false}),
            json!({"value": 3}),
            json!({"value": {"data": [1, 2]}}),
            json!({"value": ["text", 2]}),
        ] {
            assert!(multipart_fields(&value).is_err(), "{value}");
        }
        assert!(multipart_fields(&json!({"large":"x".repeat(1024 * 1024 + 1)})).is_err());
        assert!(multipart_fields(&json!({"many":vec!["x"; 1025]})).is_err());
    }

    #[test]
    fn multipart_content_type_is_recognized_without_accepting_other_mimes() {
        assert_eq!(
            BodyEncoding::from_headers(&HashMap::from([(
                "Content-Type".into(),
                "Multipart/Form-Data; boundary=abc".into(),
            )])),
            Some(BodyEncoding::Multipart)
        );
        assert_eq!(
            BodyEncoding::from_headers(&HashMap::from([(
                "content-type".into(),
                "multipart/mixed".into(),
            )])),
            None
        );
        assert_eq!(
            BodyEncoding::from_headers(&HashMap::from([(
                "content-type".into(),
                "multipart/form-data".into(),
            )])),
            None
        );
    }
    #[test]
    fn unsafe_methods_are_conservative_and_case_insensitive() {
        for method in ["POST", "put", "PATCH", "DELETE", "CUSTOM"] {
            assert!(is_mutating_method(method));
        }
        for method in ["GET", "head", "OPTIONS"] {
            assert!(!is_mutating_method(method));
        }
    }
    #[test]
    #[ignore = "release-only mutation serialization benchmark"]
    fn benchmark_form_encoding() {
        let body = json!({"name":"Ada", "tag":["rust", "systems"], "message":"A message with spaces & café"});
        let iterations = 100_000u32;
        let start = std::time::Instant::now();
        for _ in 0..iterations {
            std::hint::black_box(encode_form(std::hint::black_box(&body)).unwrap());
        }
        println!(
            "form_encode_ns_mean={} iterations={iterations} fields=4 errors=0 scope=form_serialization_only",
            start.elapsed().as_nanos() / u128::from(iterations)
        );
    }
}
