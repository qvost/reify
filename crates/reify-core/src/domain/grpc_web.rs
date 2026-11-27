//! Bounded gRPC-Web framing and lossless protobuf wire values. No descriptor or
//! scalar semantics are guessed: length-delimited protobuf fields remain base64.
use crate::ReifyError;
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// Maximum encoded or decoded exchange size accepted by the codec.
pub const MAX_BYTES: usize = 4 * 1024 * 1024;
/// Maximum data messages in one finite server stream.
pub const MAX_MESSAGES: usize = 256;
/// Maximum protobuf field occurrences in a message.
pub const MAX_FIELDS: usize = 4096;

fn invalid() -> ReifyError {
    ReifyError::SchemaValidationError("invalid, unsupported or oversized gRPC-Web payload".into())
}

/// Exact gRPC-Web content encoding, with protocol-default protobuf support.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Format {
    /// Base64 text transport, including independently padded flushes.
    pub text: bool,
    /// JSON messages instead of protobuf wire messages.
    pub json: bool,
}
impl Format {
    /// Recognize only gRPC-Web MIME types, ignoring parameters and ASCII case.
    pub fn from_mime(mime: &str) -> Option<Self> {
        let mime = mime.split(';').next()?.trim().to_ascii_lowercase();
        let (text, suffix) = if let Some(suffix) = mime.strip_prefix("application/grpc-web-text") {
            (true, suffix)
        } else {
            (false, mime.strip_prefix("application/grpc-web")?)
        };
        Some(Self {
            text,
            json: match suffix {
                "" | "+proto" => false,
                "+json" => true,
                _ => return None,
            },
        })
    }
    /// Canonical wire content type.
    pub fn content_type(self) -> &'static str {
        match (self.text, self.json) {
            (false, false) => "application/grpc-web+proto",
            (false, true) => "application/grpc-web+json",
            (true, false) => "application/grpc-web-text+proto",
            (true, true) => "application/grpc-web-text+json",
        }
    }
    fn bytes(self, body: &[u8]) -> Result<Vec<u8>, ReifyError> {
        if body.len() > MAX_BYTES {
            return Err(invalid());
        }
        if !self.text {
            return Ok(body.to_vec());
        }
        let body: Vec<_> = body
            .iter()
            .copied()
            .filter(|b| !b.is_ascii_whitespace())
            .collect();
        if body.len() % 4 != 0 {
            return Err(invalid());
        }
        let mut result = Vec::new();
        let mut rest = body.as_slice();
        while !rest.is_empty() {
            let end = rest
                .iter()
                .position(|b| *b == b'=')
                .map(|index| (index / 4 + 1) * 4)
                .unwrap_or(rest.len());
            let part = STANDARD.decode(&rest[..end]).map_err(|_| invalid())?;
            result.extend_from_slice(&part);
            rest = &rest[end..];
        }
        Ok(result)
    }
    fn message(self, bytes: &[u8]) -> Result<Value, ReifyError> {
        if self.json {
            serde_json::from_slice(bytes).map_err(|_| invalid())
        } else {
            decode_protobuf(bytes)
        }
    }
    /// Decode exactly one uncompressed request message, with no trailers.
    pub fn decode_request(self, body: &[u8]) -> Result<Value, ReifyError> {
        let bytes = self.bytes(body)?;
        let mut frames = frames(&bytes)?;
        if frames.len() != 1 || frames[0].0 != 0 {
            return Err(invalid());
        }
        self.message(frames.remove(0).1)
    }
    /// Serialize one explicit typed request as an uncompressed gRPC-Web frame.
    pub fn encode_request(self, value: &Value) -> Result<Vec<u8>, ReifyError> {
        let payload = if self.json {
            serde_json::to_vec(value)?
        } else {
            encode_protobuf(value)?
        };
        if payload.len() > MAX_BYTES - 5 {
            return Err(invalid());
        }
        let mut bytes = Vec::with_capacity(payload.len() + 5);
        bytes.push(0);
        bytes.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        bytes.extend(payload);
        let bytes = if self.text {
            STANDARD.encode(bytes).into_bytes()
        } else {
            bytes
        };
        if bytes.len() > MAX_BYTES {
            return Err(invalid());
        }
        Ok(bytes)
    }
    /// Decode a complete unary/finite streaming response. Trailers must be last;
    /// a single numeric grpc-status is mandatory, either in trailers or headers.
    /// Nonzero statuses remain structured results for callers to mark as errors.
    pub fn decode_response(
        self,
        body: &[u8],
        header_status: Option<&str>,
    ) -> Result<Value, ReifyError> {
        let bytes = self.bytes(body)?;
        let mut messages = Vec::new();
        let mut trailers = BTreeMap::new();
        let mut ended = false;
        for (flag, payload) in frames(&bytes)? {
            if ended {
                return Err(invalid());
            }
            if flag == 0x80 {
                ended = true;
                let text = std::str::from_utf8(payload).map_err(|_| invalid())?;
                if text.len() > 16 * 1024 {
                    return Err(invalid());
                }
                for line in text.split("\r\n").filter(|line| !line.is_empty()) {
                    let (key, value) = line.split_once(':').ok_or_else(invalid)?;
                    if key.is_empty()
                        || !key.bytes().all(|b| {
                            b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_".contains(&b)
                        })
                        || value.bytes().any(|b| b < 32 && b != b'\t' || b == 127)
                        || trailers
                            .insert(key.to_owned(), value.trim().to_owned())
                            .is_some()
                    {
                        return Err(invalid());
                    }
                }
            } else {
                if messages.len() >= MAX_MESSAGES {
                    return Err(invalid());
                }
                messages.push(self.message(payload)?);
            }
        }
        if let Some(status) = header_status {
            if trailers
                .get("grpc-status")
                .is_some_and(|value| value != status)
            {
                return Err(invalid());
            }
            trailers.insert("grpc-status".into(), status.into());
        }
        let status = trailers.get("grpc-status").ok_or_else(invalid)?;
        if status
            .parse::<u8>()
            .ok()
            .filter(|v| *v <= 16 && v.to_string() == *status)
            .is_none()
            || status.is_empty()
            || !status.bytes().all(|b| b.is_ascii_digit())
        {
            return Err(invalid());
        }
        Ok(json!({"messages":messages,"trailers":trailers}))
    }
}
fn frames(mut bytes: &[u8]) -> Result<Vec<(u8, &[u8])>, ReifyError> {
    let mut frames = Vec::new();
    while !bytes.is_empty() {
        if bytes.len() < 5 || frames.len() > MAX_MESSAGES || ![0, 0x80].contains(&bytes[0]) {
            return Err(invalid());
        }
        let len = u32::from_be_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]) as usize;
        let end = 5usize
            .checked_add(len)
            .filter(|end| *end <= bytes.len())
            .ok_or_else(invalid)?;
        frames.push((bytes[0], &bytes[5..end]));
        bytes = &bytes[end..];
    }
    Ok(frames)
}
fn varint(bytes: &mut &[u8]) -> Result<u64, ReifyError> {
    let mut value = 0u64;
    for shift in (0..70).step_by(7) {
        let (&b, rest) = bytes.split_first().ok_or_else(invalid)?;
        *bytes = rest;
        if shift == 63 && b > 1 {
            return Err(invalid());
        }
        value |= u64::from(b & 127) << shift;
        if b & 128 == 0 {
            return Ok(value);
        }
    }
    Err(invalid())
}
fn put_varint(mut value: u64, bytes: &mut Vec<u8>) {
    while value >= 128 {
        bytes.push((value as u8 & 127) | 128);
        value >>= 7;
    }
    bytes.push(value as u8);
}
fn take<'a>(bytes: &mut &'a [u8], len: usize) -> Result<&'a [u8], ReifyError> {
    let result = bytes.get(..len).ok_or_else(invalid)?;
    *bytes = &bytes[len..];
    Ok(result)
}
fn decode_protobuf(mut bytes: &[u8]) -> Result<Value, ReifyError> {
    let mut fields = Vec::new();
    while !bytes.is_empty() {
        if fields.len() >= MAX_FIELDS {
            return Err(invalid());
        }
        let key = varint(&mut bytes)?;
        let number = key >> 3;
        if number == 0 || number > 536_870_911 {
            return Err(invalid());
        }
        let wire = key & 7;
        let value = match wire {
            0 => varint(&mut bytes)?.to_string(),
            1 | 5 => {
                let raw = take(&mut bytes, if wire == 1 { 8 } else { 4 })?;
                let mut padded = [0u8; 8];
                padded[..raw.len()].copy_from_slice(raw);
                u64::from_le_bytes(padded).to_string()
            }
            2 => {
                let len = usize::try_from(varint(&mut bytes)?).map_err(|_| invalid())?;
                STANDARD.encode(take(&mut bytes, len)?)
            }
            _ => return Err(invalid()),
        };
        fields.push(json!({"number":number,"wireType":wire,"value":value}));
    }
    Ok(json!({"fields":fields}))
}
fn encode_protobuf(value: &Value) -> Result<Vec<u8>, ReifyError> {
    let object = value
        .as_object()
        .filter(|object| object.len() == 1)
        .ok_or_else(invalid)?;
    let fields = object
        .get("fields")
        .and_then(Value::as_array)
        .filter(|v| v.len() <= MAX_FIELDS)
        .ok_or_else(invalid)?;
    let mut bytes = Vec::new();
    for field in fields {
        let object = field
            .as_object()
            .filter(|v| v.len() == 3)
            .ok_or_else(invalid)?;
        let number = object
            .get("number")
            .and_then(Value::as_u64)
            .filter(|v| (1..=536_870_911).contains(v))
            .ok_or_else(invalid)?;
        let wire = object
            .get("wireType")
            .and_then(Value::as_u64)
            .ok_or_else(invalid)?;
        let value = object
            .get("value")
            .and_then(Value::as_str)
            .filter(|s| s.len() <= MAX_BYTES)
            .ok_or_else(invalid)?;
        put_varint((number << 3) | wire, &mut bytes);
        match wire {
            0 | 1 | 5 => {
                if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(invalid());
                }
                let n = value.parse::<u64>().map_err(|_| invalid())?;
                match wire {
                    0 => put_varint(n, &mut bytes),
                    1 => bytes.extend_from_slice(&n.to_le_bytes()),
                    _ => bytes
                        .extend_from_slice(&u32::try_from(n).map_err(|_| invalid())?.to_le_bytes()),
                }
            }
            2 => {
                let data = STANDARD.decode(value).map_err(|_| invalid())?;
                put_varint(data.len() as u64, &mut bytes);
                bytes.extend(data);
            }
            _ => return Err(invalid()),
        }
        if bytes.len() > MAX_BYTES - 5 {
            return Err(invalid());
        }
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn format(text: bool, json: bool) -> Format {
        Format { text, json }
    }
    fn response(format: Format, value: &Value, status: &str) -> Vec<u8> {
        let mut f = format;
        f.text = false;
        let mut bytes = f.encode_request(value).unwrap();
        let trailer = format!("grpc-status: {status}\r\ngrpc-message: fixture\r\n");
        bytes.push(0x80);
        bytes.extend_from_slice(&(trailer.len() as u32).to_be_bytes());
        bytes.extend_from_slice(trailer.as_bytes());
        if format.text {
            STANDARD.encode(bytes).into_bytes()
        } else {
            bytes
        }
    }
    #[test]
    fn binary_and_text_proto_and_json_round_trip() {
        for text in [false, true] {
            for json in [false, true] {
                let f = format(text, json);
                let value = if json {
                    json!({"id":42,"ok":true})
                } else {
                    json!({"fields":[
                {"number":1,"wireType":0,"value":u64::MAX.to_string()},
                {"number":2,"wireType":1,"value":u64::MAX.to_string()},
                {"number":3,"wireType":2,"value":"AP+A"},
                {"number":4,"wireType":5,"value":u32::MAX.to_string()},
                {"number":1,"wireType":0,"value":"1"}]})
                };
                assert_eq!(
                    f.decode_request(&f.encode_request(&value).unwrap())
                        .unwrap(),
                    value
                );
                let decoded = f.decode_response(&response(f, &value, "0"), None).unwrap();
                assert_eq!(decoded["messages"], json!([value]));
                assert_eq!(decoded["trailers"]["grpc-status"], "0");
                assert_eq!(Format::from_mime(f.content_type()), Some(f));
            }
        }
    }
    #[test]
    fn text_independently_padded_flushes_and_trailers_only() {
        let f = format(true, true);
        let bytes = response(format(false, true), &json!({"ok":true}), "7");
        let text = bytes
            .chunks(7)
            .map(|part| STANDARD.encode(part))
            .collect::<String>();
        assert_eq!(
            f.decode_response(text.as_bytes(), None).unwrap()["trailers"]["grpc-status"],
            "7"
        );
        assert_eq!(
            f.decode_response(b"", Some("0")).unwrap()["messages"],
            json!([])
        );
    }
    #[test]
    fn malformed_compressed_truncated_overflow_and_missing_status_fail_closed() {
        let f = format(false, false);
        for raw in [
            vec![0],
            vec![0, 0, 0, 0, 1],
            vec![1, 0, 0, 0, 0],
            vec![0x81, 0, 0, 0, 0],
            vec![0, 0xff, 0xff, 0xff, 0xff],
            vec![0, 0, 0, 0, 1, 0],
            vec![0, 0, 0, 0, 2, 8, 0x80],
        ] {
            assert!(f.decode_request(&raw).is_err(), "{raw:?}");
        }
        for bytes in [
            vec![8, 255, 255, 255, 255, 255, 255, 255, 255, 255, 2],
            vec![11],
            vec![18, 255, 255, 255, 255, 127],
        ] {
            assert!(decode_protobuf(&bytes).is_err());
        }
        assert!(
            f.decode_response(&f.encode_request(&json!({"fields":[]})).unwrap(), None)
                .is_err()
        );
        for status in ["-1", "17", "oops", ""] {
            assert!(f.decode_response(b"", Some(status)).is_err());
        }
        assert!(format(true, false).decode_request(b"%%%%").is_err());
        assert!(f.decode_request(&vec![0; MAX_BYTES + 1]).is_err());
        let mut bytes = response(f, &json!({"fields":[]}), "0");
        bytes.extend_from_slice(&[0, 0, 0, 0, 0]);
        assert!(f.decode_response(&bytes, None).is_err());
        assert!(
            f.decode_response(&response(f, &json!({"fields":[]}), "0"), Some("1"))
                .is_err()
        );
    }
    #[test]
    fn finite_streams_and_exact_message_and_field_limits() {
        let f = format(false, false);
        let value = json!({"fields":[]});
        let message = f.encode_request(&value).unwrap();
        let trailer = response(f, &value, "0");
        let mut stream = Vec::new();
        for _ in 0..MAX_MESSAGES - 1 {
            stream.extend_from_slice(&message);
        }
        stream.extend_from_slice(&trailer);
        assert_eq!(
            f.decode_response(&stream, None).unwrap()["messages"]
                .as_array()
                .unwrap()
                .len(),
            MAX_MESSAGES
        );
        stream.splice(0..0, message);
        assert!(f.decode_response(&stream, None).is_err());
        let mut fields = vec![json!({"number":1,"wireType":0,"value":"1"}); MAX_FIELDS];
        let valid = json!({"fields":fields});
        assert_eq!(
            f.decode_request(&f.encode_request(&valid).unwrap())
                .unwrap(),
            valid
        );
        fields.push(json!({"number":2,"wireType":0,"value":"2"}));
        assert!(f.encode_request(&json!({"fields":fields})).is_err());
    }
    #[test]
    fn invalid_wire_values_and_duplicate_or_malformed_trailers_are_rejected() {
        let f = format(false, false);
        for field in [
            json!({"number":0,"wireType":0,"value":"1"}),
            json!({"number":536870912,"wireType":0,"value":"1"}),
            json!({"number":1,"wireType":3,"value":"1"}),
            json!({"number":1,"wireType":0,"value":"18446744073709551616"}),
            json!({"number":1,"wireType":5,"value":"4294967296"}),
            json!({"number":1,"wireType":2,"value":"%%%"}),
            json!({"number":1,"wireType":0,"value":"-1"}),
        ] {
            assert!(f.encode_request(&json!({"fields":[field]})).is_err());
        }
        for trailer in [
            "grpc-status: 0\r\ngrpc-status: 0",
            "Grpc-Status: 0",
            "grpc-status: 00",
            "grpc-status: 0\nsmuggled: value",
        ] {
            let mut bytes = vec![128];
            bytes.extend_from_slice(&(trailer.len() as u32).to_be_bytes());
            bytes.extend_from_slice(trailer.as_bytes());
            assert!(f.decode_response(&bytes, None).is_err(), "{trailer:?}");
        }
    }

    #[test]
    fn mime_matching_is_exact() {
        assert!(Format::from_mime("Application/GRPC-Web; charset=utf-8").is_some());
        for mime in [
            "application/grpc",
            "application/grpc-web-junk",
            "application/grpc-web+unknown",
            "text/grpc-web",
        ] {
            assert!(Format::from_mime(mime).is_none());
        }
    }
}
