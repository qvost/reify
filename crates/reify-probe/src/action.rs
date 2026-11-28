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

/// One safe string input or single-select control from a form.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FormControl {
    /// Upstream field name.
    pub name: String,
    /// `string` for text/search inputs; `enum` for a single select.
    pub kind: String,
    /// Whether the browser form requires a value.
    pub required: bool,
    /// HTML minimum string length, when declared.
    pub min_length: Option<u64>,
    /// HTML maximum string length, when declared.
    pub max_length: Option<u64>,
    /// Static enabled option values for single-select controls.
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
    let form = serde_json::from_value::<RawForm>(value["form"].clone())
        .ok()
        .and_then(|raw| {
            let form_destination = Url::parse(&raw.destination).ok()?;
            if raw.method != "GET"
                || destination.as_ref() != Some(&form_destination)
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
                    || !names.insert(control.name.clone())
                {
                    return None;
                }
                let values = match (control.kind.as_str(), control.values) {
                    ("string", None) => None,
                    ("enum", Some(values))
                        if !values.is_empty()
                            && values.len() <= 64
                            && values.iter().all(|value| value.len() <= 256) =>
                    {
                        let unique: HashSet<_> = values.iter().collect();
                        if unique.len() != values.len() {
                            return None;
                        }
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
        });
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
}
