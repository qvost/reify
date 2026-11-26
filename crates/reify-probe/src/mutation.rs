//! Speculative form plans obtained by inspecting the DOM without sending requests.
use crate::cdp::CdpClient;
use reify_core::{
    ReifyError,
    domain::{CapturedFrame, ResourceType, encode_form},
};
use serde_json::{Value, json};
use std::collections::HashMap;
use url::Url;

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
            if fields.is_empty() || fields.len() > 128 || fields.keys().any(|key| key.len() > 1024)
            {
                return None;
            }
            let body = Value::Object(fields.clone());
            if encode_form(&body).is_err() {
                return None;
            }
            Some(CapturedFrame {
                id: uuid::Uuid::new_v4(),
                url,
                method: "POST".into(),
                request_headers: HashMap::from([(
                    "content-type".into(),
                    "application/x-www-form-urlencoded".into(),
                )]),
                request_body: Some(body),
                status_code: 0,
                response_headers: HashMap::from([(
                    "x-reify-speculative-form".into(),
                    "true".into(),
                )]),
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
