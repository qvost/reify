//! One bounded attempt to excite a safe discovery control in the current page.
use crate::cdp::CdpClient;
use reify_core::ReifyError;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashSet;
use url::Url;

/// The discovery action dispatched by the page inspection script.
#[derive(Debug)]
pub struct ActionResult {
    /// Explicit search form destination, used to scope subsequent API capture.
    pub destination: Option<Url>,
    /// Constraints from the exact safe GET form, when one was inspected.
    pub form: Option<FormConstraints>,
    pub(crate) page: Url,
    pub(crate) revealed: bool,
    pub(crate) search_input: bool,
}

/// Non-value constraints read from a visible, safe GET form.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FormConstraints {
    /// Exact form destination.
    pub destination: Url,
    /// Form method, currently only `GET` is admitted.
    pub method: String,
    /// Named input/select constraints, with live values excluded.
    pub controls: Vec<FormControl>,
}

/// One safe string input, single-select control, or static hidden default.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FormControl {
    /// Upstream field name.
    pub name: String,
    /// `string` for text/search inputs, `enum` for a single select, or `hidden` for a static default.
    pub kind: String,
    /// Whether the browser form requires a value.
    pub required: bool,
    /// HTML minimum string length, when declared.
    pub min_length: Option<u64>,
    /// HTML maximum string length, when declared.
    pub max_length: Option<u64>,
    /// Static enabled options or the one validated hidden default.
    pub values: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawForm {
    destination: String,
    method: String,
    controls: Vec<RawControl>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawControl {
    name: String,
    kind: String,
    required: bool,
    min_length: Option<u64>,
    max_length: Option<u64>,
    values: Option<Vec<String>>,
}

fn hidden_name_is_private(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    [
        "password",
        "passwd",
        "signature",
        "email",
        "tel",
        "phone",
        "address",
        "account",
        "user",
        "customer",
        "token",
        "secret",
        "csrf",
        "xsrf",
        "session",
        "credential",
        "cookie",
        "payment",
        "card",
        "delete",
        "checkout",
    ]
    .iter()
    .any(|word| name.contains(word))
        || name.replace(['_', '-'], "").contains("apikey")
        || name
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|word| {
                matches!(
                    word,
                    "auth"
                        | "authorization"
                        | "key"
                        | "keys"
                        | "sid"
                        | "jwt"
                        | "nonce"
                        | "otp"
                        | "pwd"
                )
            })
}

fn unsafe_form_text(value: &str) -> bool {
    let mut separated = String::with_capacity(value.len());
    let mut previous_lower = false;
    for character in value.chars() {
        if previous_lower && character.is_ascii_uppercase() {
            separated.push(' ');
        }
        previous_lower = character.is_ascii_lowercase();
        separated.push(character.to_ascii_lowercase());
    }
    let words: Vec<_> = separated
        .split(|c: char| !c.is_ascii_alphanumeric())
        .collect();
    words.iter().any(|word| {
        [
            "delete",
            "remove",
            "create",
            "update",
            "send",
            "checkout",
            "pay",
            "buy",
            "logout",
            "signout",
            "purchase",
            "reset",
            "destroy",
            "unsubscribe",
        ]
        .contains(word)
    }) || words
        .windows(2)
        .any(|pair| pair == ["log", "out"] || pair == ["sign", "out"])
}

pub(crate) fn secret_like_value(value: &str) -> bool {
    let lowercase = value.to_ascii_lowercase();
    let parts: Vec<_> = lowercase
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|part| !part.is_empty())
        .collect();
    let uuid_like = {
        let segments: Vec<_> = value.split('-').collect();
        segments.len() == 5
            && [8, 4, 4, 4, 12]
                .iter()
                .zip(segments)
                .all(|(length, segment)| {
                    segment.len() == *length && segment.bytes().all(|byte| byte.is_ascii_hexdigit())
                })
    };
    let jwt_like = {
        let segments: Vec<_> = value.split('.').collect();
        segments.len() == 3
            && segments.iter().all(|segment| {
                !segment.is_empty()
                    && segment
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
            })
    };
    let credential_prefix = [
        "bearer",
        "basic",
        "token",
        "secret",
        "csrf",
        "xsrf",
        "session",
        "auth",
        "sk-",
        "sk_",
        "ghp_",
        "github_pat_",
        "glpat-",
        "xox",
        "akia",
        "eyj",
    ]
    .iter()
    .any(|prefix| lowercase.starts_with(prefix));

    uuid_like
        || jwt_like
        || credential_prefix
        || value.len() >= 16 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
        || parts.iter().any(|part| {
            matches!(
                *part,
                "secret" | "token" | "password" | "passwd" | "credential"
            ) || part.len() >= 24
                || part.len() >= 16 && part.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
}

pub(crate) fn safe_hidden_control(name: &str, value: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_.:[]-".contains(&byte))
        && !hidden_name_is_private(name)
        && !unsafe_form_text(name)
        && !value.trim().is_empty()
        && value.len() <= 64
        && value.bytes().enumerate().all(|(index, byte)| {
            byte.is_ascii_alphanumeric() || index > 0 && b"_.:-".contains(&byte)
        })
        && !hidden_name_is_private(value)
        && !unsafe_form_text(value)
        && !secret_like_value(value)
}

fn parse_form(value: &serde_json::Value, destination: Option<&Url>) -> Option<FormConstraints> {
    let raw = serde_json::from_value::<RawForm>(value.clone()).ok()?;
    let form_destination = Url::parse(&raw.destination).ok()?;
    if raw.method != "GET"
        || destination != Some(&form_destination)
        || raw.controls.is_empty()
        || raw.controls.len() > 64
    {
        return None;
    }
    let mut names = HashSet::new();
    let mut controls = Vec::with_capacity(raw.controls.len());
    for control in raw.controls {
        if control.name.is_empty()
            || control.name.len() > 128
            || !control
                .name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"_.:[]-".contains(&byte))
            || !names.insert(control.name.clone())
        {
            return None;
        }
        let values = match (control.kind.as_str(), control.values) {
            ("string", None) => None,
            ("enum", Some(values))
                if !values.is_empty()
                    && values.len() <= 64
                    && values.iter().all(|value| value.len() <= 256)
                    && values.iter().collect::<HashSet<_>>().len() == values.len() =>
            {
                Some(values)
            }
            ("hidden", Some(values))
                if !control.required
                    && control.min_length.is_none()
                    && control.max_length.is_none()
                    && values.len() == 1
                    && safe_hidden_control(&control.name, &values[0]) =>
            {
                Some(values)
            }
            _ => return None,
        };
        controls.push(FormControl {
            name: control.name,
            kind: control.kind,
            required: control.required,
            min_length: control.min_length,
            max_length: control.max_length,
            values,
        });
    }
    Some(FormConstraints {
        destination: form_destination,
        method: raw.method,
        controls,
    })
}

fn words(value: &str) -> impl Iterator<Item = &str> {
    value
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
}

/// Whether the task explicitly calls for discovery through user interaction.
pub fn is_interactive(goal: Option<&str>) -> bool {
    goal.is_some_and(|goal| {
        words(goal).any(|word| {
            [
                "search",
                "searching",
                "query",
                "find",
                "filter",
                "filtering",
                "lookup",
                "tab",
                "tabs",
                "pagination",
                "paginate",
                "next",
                "more",
            ]
            .iter()
            .any(|action| word.eq_ignore_ascii_case(action))
        })
    })
}

pub(crate) fn probe_term(goal: Option<&str>) -> String {
    let term = words(goal.unwrap_or_default())
        .filter(|word| {
            ![
                "search",
                "searching",
                "query",
                "find",
                "filter",
                "filtering",
                "lookup",
                "for",
                "the",
                "a",
                "an",
                "please",
                "me",
                "show",
                "get",
            ]
            .iter()
            .any(|stop| word.eq_ignore_ascii_case(stop))
        })
        .collect::<Vec<_>>()
        .join(" ");
    if term.is_empty() {
        "test".into()
    } else {
        term.chars().take(64).collect()
    }
}

/// Inspect the main document and excite one safe search/pagination control or
/// at most three inactive tabs. The caller gates this on the goal or sparse capture.
/// Missing controls and page script errors are benign misses. Transport errors
/// remain errors; the caller owns the bounded network observation window.
pub async fn excite(
    cdp: &CdpClient,
    session: &str,
    goal: Option<&str>,
) -> Result<Option<ActionResult>, ReifyError> {
    excite_bounded(cdp, session, goal, None).await
}

/// The second pass may fill a newly revealed input, but never click another
/// reveal toggle, tab, or pagination control. A navigation invalidates the pass.
pub(crate) async fn excite_after_reveal(
    cdp: &CdpClient,
    session: &str,
    goal: Option<&str>,
    page: &Url,
) -> Result<Option<ActionResult>, ReifyError> {
    excite_bounded(cdp, session, goal, Some(page)).await
}

async fn excite_bounded(
    cdp: &CdpClient,
    session: &str,
    goal: Option<&str>,
    expected_page: Option<&Url>,
) -> Result<Option<ActionResult>, ReifyError> {
    let expression = format!(
        "({})({})",
        include_str!("action.js"),
        json!({"term": probe_term(goal), "goal": goal.map(|goal| goal.chars().take(256).collect::<String>()),
            "inputOnly": expected_page.is_some(), "expectedPage": expected_page.map(Url::as_str)})
    );
    let response = cdp
        .command(
            "Runtime.evaluate",
            json!({
                "expression": expression, "returnByValue": true,
            }),
            Some(session),
        )
        .await?;
    if response.get("exceptionDetails").is_some() {
        tracing::debug!("discovery excitation skipped: page script evaluation failed");
        return Ok(None);
    }
    let value = &response["result"]["value"];
    if value["acted"].as_bool() != Some(true) {
        tracing::debug!("discovery excitation skipped: no safe discovery control");
        return Ok(None);
    }
    let Some(page) = value["page"].as_str().and_then(|s| Url::parse(s).ok()) else {
        return Ok(None);
    };
    let destination = value["destination"]
        .as_str()
        .and_then(|s| Url::parse(s).ok())
        .filter(|url| {
            matches!(url.scheme(), "http" | "https")
                && url.username().is_empty()
                && url.password().is_none()
        });
    tracing::debug!("dispatched bounded discovery excitation");
    let form = parse_form(&value["form"], destination.as_ref());
    Ok(Some(ActionResult {
        destination,
        form,
        page,
        revealed: value["reveal"].as_bool() == Some(true),
        search_input: value["searchInput"].as_bool() == Some(true),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_terms_are_bounded_data_with_a_benign_default() {
        assert_eq!(probe_term(None), "test");
        assert_eq!(probe_term(Some("please search for the")), "test");
        assert_eq!(probe_term(Some("find café stories")), "café stories");
        assert_eq!(probe_term(Some(&"猫".repeat(100))).chars().count(), 64);
        assert!(!probe_term(Some("find x');fetch('/bad');//")).contains(['\'', ';', '(', ')']));
    }

    #[test]
    fn hidden_defaults_require_one_safe_static_identifier_value() {
        let safe = |name: &str, value: &str| safe_hidden_control(name, value);
        assert!(safe("searchtype", "all"));
        assert!(safe("source", "header"));
        for (name, value) in [
            ("_csrf_token", "fixture"),
            ("session_id", "fixture"),
            ("source", "Bearer secret"),
            ("source", "a1b2c3d4e5f6a1b2c3d4e5f6"),
            ("source", "550e8400-e29b-41d4-a716-446655440000"),
            ("source", "eyJhbGci.eyJzdWIi.signature"),
            ("source", "delete/evil"),
            ("source", "  "),
            ("source", &"a".repeat(65)),
        ] {
            assert!(!safe(name, value), "{name}={value}");
        }
    }

    #[test]
    fn parsed_hidden_defaults_keep_unique_names_and_reject_malformed_hints() {
        let destination = Url::parse("https://arxiv.org/search").unwrap();
        let controls = json!({
            "destination":"https://arxiv.org/search",
            "method":"GET",
            "controls":[
                {"name":"query","kind":"string","required":false},
                {"name":"searchtype","kind":"hidden","required":false,"values":["all"]}
            ]
        });
        let parsed = parse_form(&controls, Some(&destination)).unwrap();
        assert_eq!(parsed.controls[1].kind, "hidden");

        for hidden in [
            json!({"name":"searchtype","kind":"hidden","required":false}),
            json!({"name":"searchtype","kind":"hidden","required":false,"values":[]}),
            json!({"name":"searchtype","kind":"hidden","required":true,"values":["all"]}),
            json!({"name":"searchtype","kind":"hidden","required":false,"minLength":1,"values":["all"]}),
            json!({"name":"searchtype","kind":"hidden","required":false,"values":["all","title"]}),
        ] {
            let forged = json!({
                "destination":"https://arxiv.org/search",
                "method":"GET",
                "controls":[
                    {"name":"query","kind":"string","required":false},
                    hidden
                ]
            });
            assert!(
                parse_form(&forged, Some(&destination)).is_none(),
                "{forged}"
            );
        }

        let duplicate = json!({
            "destination":"https://arxiv.org/search",
            "method":"GET",
            "controls":[
                {"name":"query","kind":"string","required":false},
                {"name":"query","kind":"hidden","required":false,"values":["all"]}
            ]
        });
        assert!(parse_form(&duplicate, Some(&destination)).is_none());
    }
}
