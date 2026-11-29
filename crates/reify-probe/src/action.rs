//! One bounded attempt to excite a safe discovery control in the current page.
use crate::cdp::CdpClient;
use reify_core::{
    ReifyError,
    security::{hidden_name_is_private, safe_hidden_control, secret_like_value, unsafe_form_text},
};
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

fn safe_option_value(value: &str) -> bool {
    value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b" .,:&/()+_'!-".contains(&byte))
        && !secret_like_value(value)
        && !unsafe_form_text(value)
        && !value.split_once(':').is_some_and(|(prefix, _)| {
            ["javascript", "vbscript", "data"]
                .iter()
                .any(|scheme| prefix.trim().eq_ignore_ascii_case(scheme))
        })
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
            || hidden_name_is_private(&control.name)
            || unsafe_form_text(&control.name)
            || !names.insert(control.name.clone())
        {
            return None;
        }
        let values = match (control.kind.as_str(), control.values) {
            ("string", None) => None,
            ("enum", Some(values))
                if !values.is_empty()
                    && values.len() <= 64
                    && values.iter().all(|value| safe_option_value(value))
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
        .take(4)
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
    excite_bounded(cdp, session, goal, None, false).await
}

/// Later passes may fill a newly revealed input or activate a public facet.
/// They never repeat a control or activate another reveal, tab or pagination control.
/// A navigation invalidates the pass.
pub(crate) async fn excite_after_reveal(
    cdp: &CdpClient,
    session: &str,
    goal: Option<&str>,
    page: &Url,
) -> Result<Option<ActionResult>, ReifyError> {
    excite_bounded(cdp, session, goal, Some(page), false).await
}

pub(crate) async fn excite_facets(
    cdp: &CdpClient,
    session: &str,
    goal: Option<&str>,
    page: &Url,
) -> Result<Option<ActionResult>, ReifyError> {
    excite_bounded(cdp, session, goal, Some(page), true).await
}

async fn excite_bounded(
    cdp: &CdpClient,
    session: &str,
    goal: Option<&str>,
    expected_page: Option<&Url>,
    facets_only: bool,
) -> Result<Option<ActionResult>, ReifyError> {
    let expression = format!(
        "({})({})",
        include_str!("action.js"),
        json!({"term": probe_term(goal), "goal": goal.map(|goal| goal.chars().take(256).collect::<String>()),
            "inputOnly": expected_page.is_some(), "facetsOnly": facets_only,
            "expectedPage": expected_page.map(Url::as_str)})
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
        assert_eq!(
            probe_term(Some("please search for one two three four five six")),
            "one two three four"
        );
        assert_eq!(probe_term(Some(&"猫".repeat(100))).chars().count(), 64);
        assert!(!probe_term(Some("find x');fetch('/bad');//")).contains(['\'', ';', '(', ')']));
    }

    #[test]
    fn public_option_values_allow_clean_punctuation_and_reject_scripts_controls_and_secrets() {
        for value in [
            "",
            "Arts, crafts & design",
            "English (US)",
            "a/b",
            "title:asc",
            "A_B.C-1",
            "data",
        ] {
            assert!(safe_option_value(value), "{value}");
        }
        for value in [
            "javascript:alert(1)",
            "data:text/plain",
            "<script>",
            "line\nbreak",
            "Bearer private",
            "550e8400-e29b-41d4-a716-446655440000",
            "delete account",
            "encoded%20value",
        ] {
            assert!(!safe_option_value(value), "{value}");
        }
        let destination = Url::parse("https://example.com/search").unwrap();
        let form = json!({"destination":destination,"method":"GET","controls":[{"name":"category","kind":"enum","required":false,"values":["Arts, crafts & design"]}]});
        assert!(parse_form(&form, Some(&destination)).is_some());
        let mut unsafe_form = form;
        unsafe_form["controls"][0]["values"][0] = json!("javascript:alert(1)");
        assert!(parse_form(&unsafe_form, Some(&destination)).is_none());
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
