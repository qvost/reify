//! Speculative form plans obtained by inspecting the DOM without sending requests.
use crate::cdp::CdpClient;
use reify_core::{
    ReifyError,
    domain::{CapturedFrame, ResourceType, encode_form},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use url::Url;

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct FormControl {
    name: String,
    #[serde(rename = "type")]
    input_type: String,
    kind: String,
    required: bool,
    multiple: bool,
    pattern: Option<String>,
    min: Option<String>,
    max: Option<String>,
    min_length: Option<u64>,
    max_length: Option<u64>,
    values: Option<Vec<String>>,
}

fn control_metadata(candidate: &Value, fields: &serde_json::Map<String, Value>) -> Option<String> {
    let controls: Vec<FormControl> =
        serde_json::from_value(candidate.get("controls")?.clone()).ok()?;
    if controls.is_empty() || controls.len() > 128 {
        return None;
    }
    for control in &controls {
        if !fields.contains_key(&control.name)
            || control.input_type.len() > 32
            || !matches!(control.kind.as_str(), "string" | "enum" | "file")
            || control
                .pattern
                .iter()
                .chain(&control.min)
                .chain(&control.max)
                .any(|value| value.len() > 4096)
            || control.values.as_ref().is_some_and(|values| {
                values.len() > 64 || values.iter().any(|value| value.len() > 1024)
            })
        {
            return None;
        }
    }
    if fields
        .keys()
        .any(|name| !controls.iter().any(|control| &control.name == name))
    {
        return None;
    }
    let serialized = serde_json::to_string(&controls).ok()?;
    (serialized.len() <= 16 * 1024).then_some(serialized)
}

pub(crate) fn requested(goal: Option<&str>) -> bool {
    goal.is_some_and(|goal| {
        goal.split(|c: char| !c.is_alphanumeric()).any(|word| {
            ["submit", "send", "create", "update", "checkout", "purchase"]
                .iter()
                .any(|verb| word.eq_ignore_ascii_case(verb))
        })
    })
}
pub(crate) async fn inspect(
    cdp: &CdpClient,
    session: &str,
    origin: &Url,
) -> Result<Vec<CapturedFrame>, ReifyError> {
    let result = cdp.command("Runtime.evaluate", json!({"expression":format!("({})()",include_str!("mutation.js")),"returnByValue":true}),Some(session)).await?;
    if result.get("exceptionDetails").is_some() {
        return Ok(Vec::new());
    }
    Ok(candidates(&result["result"]["value"], origin))
}
fn candidates(value: &Value, origin: &Url) -> Vec<CapturedFrame> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .take(16)
        .filter_map(|candidate| {
            let url = Url::parse(candidate["url"].as_str()?).ok()?;
            if url.origin() != origin.origin()
                || !matches!(url.scheme(), "http" | "https")
                || !url.username().is_empty()
                || url.password().is_some()
            {
                return None;
            }
            let fields = candidate.get("fields")?.as_object()?;
            if fields.is_empty()
                || fields.len() > 128
                || fields.keys().any(|key| key.is_empty() || key.len() > 1024)
                || fields.values().any(|value| match value {
                    Value::String(value) => !value.is_empty(),
                    Value::Array(values) => {
                        values.is_empty()
                            || values.len() > 128
                            || values.iter().any(|value| value.as_str() != Some(""))
                    }
                    _ => true,
                })
            {
                return None;
            }
            let encoding = candidate["encoding"]
                .as_str()
                .unwrap_or("application/x-www-form-urlencoded");
            if !matches!(
                encoding,
                "application/x-www-form-urlencoded" | "multipart/form-data"
            ) {
                return None;
            }
            let mut response_headers =
                HashMap::from([("x-reify-speculative-form".into(), "true".into())]);
            if candidate.get("controls").is_some() {
                response_headers.insert(
                    "x-reify-form-controls".into(),
                    control_metadata(candidate, fields)?,
                );
            }
            let body = Value::Object(fields.clone());
            if encode_form(&body).is_err() {
                return None;
            }
            Some(CapturedFrame {
                id: uuid::Uuid::new_v4(),
                url,
                method: "POST".into(),
                request_headers: HashMap::from([("content-type".into(), encoding.into())]),
                request_body: Some(body),
                status_code: 0,
                response_headers,
                response_body: None,
                timestamp: chrono::Utc::now(),
                resource_type: ResourceType::Other,
            })
        })
        .collect()
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn speculative_candidates_are_bounded_same_origin_typed_and_marked() {
        let origin = Url::parse("https://example.com").unwrap();
        let frames = candidates(
            &json!([
                {"url":"https://example.com/contact", "fields":{"email":"", "message":""}},
                {"url":"https://evil.test/contact", "fields":{"x":""}},
                {"url":"https://user@example.com/contact", "fields":{"x":""}},
                {"url":"https://example.com/contact", "fields":{"x":{}}}
            ]),
            &origin,
        );
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].status_code, 0);
        assert!(
            frames[0]
                .response_headers
                .contains_key("x-reify-speculative-form")
        );
        assert!(requested(Some("submit a contact request")));
        assert!(!requested(Some("read the contact page")));
    }
}
