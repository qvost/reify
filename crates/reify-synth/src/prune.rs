//! Deterministic lexical relevance and response-quality ranking.
use crate::{
    cluster::{EndpointCluster, QueryParameter, cluster_key},
    words::{singular, stem, stems, tokens},
};
use regex::Regex;
use reify_core::ReifyError;
use serde_json::Value;
use std::{collections::BTreeSet, sync::OnceLock};

const ACTIONS: &[&str] = &[
    "search", "get", "list", "book", "create", "update", "delete", "cancel", "add", "remove",
    "post", "submit", "save", "edit", "patch", "put",
];
const READ_ACTIONS: &[&str] = &["search", "get", "list", "inspect"];
const MUTATING_ACTIONS: &[&str] = &[
    "create", "add", "update", "delete", "remove", "book", "post", "submit", "cancel", "save",
    "edit", "patch", "put",
];
fn keywords(goal: &str) -> BTreeSet<String> {
    stems(goal)
        .into_iter()
        .filter(|t| {
            ![
                "a", "an", "the", "and", "or", "to", "for", "of", "in", "on", "with", "my", "me",
                "please", "want", "i",
            ]
            .contains(&t.as_str())
        })
        .collect()
}
/// Whether an optional query input is useful to a goal-directed tool.
///
/// Only explicitly operational names with at most two observed values are
/// removed. Required inputs and inputs constrained by a live form always stay.
pub(crate) fn keep_parameter(
    goal: Option<&str>,
    name: &str,
    parameter: &QueryParameter,
    required: bool,
    form_constrained: bool,
) -> bool {
    let Some(goal) = goal.filter(|goal| !goal.trim().is_empty()) else {
        return true;
    };
    if required || form_constrained {
        return true;
    }
    let name_words = stems(name);
    let goal_words = keywords(goal);
    if !name_words.is_disjoint(&goal_words) {
        return true;
    }
    let operational = name.to_ascii_lowercase().starts_with("utm_")
        || [
            "track",
            "tracking",
            "telemetry",
            "analytic",
            "metric",
            "beacon",
            "trace",
            "experiment",
            "debug",
        ]
        .iter()
        .any(|word| name_words.contains(*word));
    let distinct: BTreeSet<_> = parameter.samples.iter().map(Value::to_string).collect();
    !operational || distinct.len() > 2
}
fn fields<'a>(value: &'a Value, output: &mut BTreeSet<&'a str>, depth: usize) {
    if depth >= 64 {
        return;
    }
    match value {
        Value::Object(o) => {
            for (key, value) in o {
                output.insert(key);
                fields(value, output, depth + 1);
            }
        }
        Value::Array(a) => {
            for value in a {
                fields(value, output, depth + 1);
            }
        }
        _ => {}
    }
}
/// An endpoint's score, topical relevance, and exclusion decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EndpointScore {
    /// Larger values rank first.
    pub score: i64,
    /// Matches a topical goal token, or any token for an action-only goal.
    pub relevant: bool,
    /// Operational noise should never become an agent tool.
    pub noise: bool,
}
const OPERATIONAL_PATHS: &[&str] = &[
    "config",
    "configuration",
    "bootstrap",
    "telemetry",
    "heartbeat",
    "health",
    "healthcheck",
    "analytics",
    "tracking",
    "metric",
    "ping",
    "metadata",
    "manifest",
    "flag",
    "sentry",
    "stats",
];

fn path_has_operational(path: &BTreeSet<String>) -> bool {
    OPERATIONAL_PATHS
        .iter()
        .any(|word| path.contains(&stem(word)))
}

fn goal_names_operational(path: &BTreeSet<String>, goal: &BTreeSet<String>) -> bool {
    OPERATIONAL_PATHS.iter().any(|word| {
        let word = stem(word);
        path.contains(&word) && goal.contains(&word)
    })
}

/// Score path/query/body/response field names without reading scalar payload values.
/// Lexical-pattern initialization errors use `ReifyError`.
pub fn score(
    cluster: &EndpointCluster<'_>,
    goal: Option<&str>,
) -> Result<EndpointScore, ReifyError> {
    score_with_fields(cluster, goal, std::iter::empty())
}

pub(crate) fn score_with_fields<'a>(
    cluster: &'a EndpointCluster<'_>,
    goal: Option<&str>,
    declared_fields: impl IntoIterator<Item = &'a str>,
) -> Result<EndpointScore, ReifyError> {
    let mut vocabulary = cluster.path_template.clone();
    for name in cluster
        .query_parameters
        .keys()
        .map(String::as_str)
        .chain(declared_fields)
    {
        vocabulary.push(' ');
        vocabulary.push_str(name);
    }
    let mut names = BTreeSet::new();
    for frame in &cluster.frames {
        if let Some(body) = &frame.request_body {
            fields(body, &mut names, 0);
        }
        if let Some(body) = &frame.response_body {
            fields(body, &mut names, 0);
        }
    }
    for name in names {
        vocabulary.push(' ');
        vocabulary.push_str(name);
    }
    if let Ok(operation) = serde_json::from_str::<Value>(&cluster.operation) {
        if let Some(name) = operation["operationName"].as_str() {
            vocabulary.push(' ');
            vocabulary.push_str(name);
        }
        if let Some(query) = operation["query"].as_str() {
            // Only document identifiers matter; discard comments and string literals
            // so user-provided scalar text cannot steer relevance.
            static LITERALS: OnceLock<Result<Regex, String>> = OnceLock::new();
            let literals = LITERALS
                .get_or_init(|| {
                    Regex::new(r#""""(?s:.*?)"""|"(?:\\.|[^"\\])*"|#[^\r\n]*"#)
                        .map_err(|error| format!("GraphQL lexical pattern: {error}"))
                })
                .as_ref()
                .map_err(|message| ReifyError::SchemaValidationError(message.clone()))?;
            vocabulary.push(' ');
            vocabulary.push_str(&literals.replace_all(query, " "));
        }
    }
    let observed = stems(&vocabulary);
    let path = stems(&cluster.path_template);
    // Match verb tokens before singularization so "posts" and "books" remain
    // resource names rather than mutation instructions.
    let mutating_goal = tokens(goal.unwrap_or(""))
        .iter()
        .any(|word| MUTATING_ACTIONS.contains(&word.as_str()));
    let search_goal = !mutating_goal
        && tokens(goal.unwrap_or("")).iter().any(|word| {
            matches!(
                word.as_str(),
                "search" | "searching" | "find" | "query" | "lookup"
            )
        });
    let verified_search = search_goal
        && !cluster.frames.is_empty()
        && cluster
            .frames
            .iter()
            .all(|frame| crate::compiler::is_verified_search(frame));
    let goal = keywords(goal.unwrap_or(""));
    let noise = path_has_operational(&path);
    let read_only = READ_ACTIONS.iter().any(|word| goal.contains(*word)) && !mutating_goal;
    let mutation_penalty = if read_only
        && reify_core::domain::is_mutating_method(&cluster.method)
        && !cluster
            .frames
            .iter()
            .all(|frame| crate::compiler::is_verified_search(frame))
    {
        1000
    } else {
        0
    };
    let topical: BTreeSet<_> = goal
        .iter()
        .filter(|t| !ACTIONS.contains(&t.as_str()))
        .cloned()
        .collect();
    let overlap = goal.intersection(&observed).count() as i64;
    let topical_overlap = topical.intersection(&observed).count() as i64;
    let rich = cluster.frames.iter().any(|f| {
        ((200..300).contains(&f.status_code) || f.is_websocket())
            && f.response_body
                .as_ref()
                .is_some_and(|b| b.is_array() || b.is_object())
    });
    Ok(EndpointScore {
        score: overlap * 100
            + topical_overlap * 50
            + if rich { 30 } else { 0 }
            + if verified_search { 200 } else { 0 }
            - if noise { 1000 } else { 0 }
            - mutation_penalty,
        relevant: verified_search
            || goal.is_empty()
            || if topical.is_empty() {
                overlap > 0
            } else {
                topical_overlap > 0
            },
        noise,
    })
}
/// Return at most five relevant non-noise endpoints, ties resolved by canonical key.
/// Fewer than three are returned when the capture does not support three tools.
pub fn select<'a>(
    clusters: &'a [EndpointCluster<'a>],
    goal: Option<&str>,
) -> Result<Vec<&'a EndpointCluster<'a>>, ReifyError> {
    select_with_fields(clusters, goal, |_| &[])
}

pub(crate) fn select_with_fields<'a>(
    clusters: &'a [EndpointCluster<'a>],
    goal: Option<&str>,
    declared_fields: impl Fn(&EndpointCluster<'a>) -> &'a [String],
) -> Result<Vec<&'a EndpointCluster<'a>>, ReifyError> {
    let score = |cluster| {
        score_with_fields(
            cluster,
            goal,
            declared_fields(cluster).iter().map(String::as_str),
        )
    };
    let mut scored = Vec::new();
    let mut all_noise = !clusters.is_empty();
    let goal_stems = keywords(goal.unwrap_or(""));
    for cluster in clusters {
        let score = score(cluster)?;
        all_noise &= score.noise;
        if score.relevant && !score.noise {
            scored.push((cluster, score, cluster_key(cluster)));
        }
    }
    if scored.is_empty() && all_noise && !goal_stems.is_empty() {
        for cluster in clusters {
            let path = stems(&cluster.path_template);
            let score = score(cluster)?;
            if score.relevant && goal_names_operational(&path, &goal_stems) {
                scored.push((cluster, score, cluster_key(cluster)));
            }
        }
    }
    scored.sort_by(|(_, a, ka), (_, b, kb)| b.score.cmp(&a.score).then_with(|| ka.cmp(kb)));
    Ok(scored.into_iter().take(5).map(|(c, _, _)| c).collect())
}
/// Build a readable snake_case operation name from method and static resource path.
pub fn tool_name(cluster: &EndpointCluster<'_>) -> String {
    if let Ok(operation) = serde_json::from_str::<Value>(&cluster.operation)
        && let Some(name) = operation["operationName"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
    {
        let mut name = crate::words::snake(name);
        name.truncate(96);
        return name.trim_end_matches('_').to_owned();
    }
    let mut parts: Vec<String> = cluster
        .path_template
        .split('/')
        .filter(|s| !s.is_empty() && !s.starts_with('{'))
        .flat_map(tokens)
        .filter(|s| {
            s != "api" && !(s.starts_with('v') && s[1..].bytes().all(|c| c.is_ascii_digit()))
        })
        .collect();
    let websocket = cluster.frames.iter().any(|frame| frame.is_websocket());
    let explicit = parts
        .iter()
        .position(|p| ACTIONS.contains(&stem(p).as_str()));
    let action = if websocket {
        "subscribe".into()
    } else {
        explicit.map(|i| stem(&parts.remove(i))).unwrap_or_else(|| {
            match cluster.method.as_str() {
                "GET" | "HEAD" => "get",
                "DELETE" => "delete",
                "PUT" | "PATCH" => "update",
                _ => "create",
            }
            .into()
        })
    };
    if parts.is_empty() {
        parts.push("endpoint".into());
    }
    let n = parts.len();
    for p in &mut parts[..n - 1] {
        *p = singular(p);
    }
    let mut name = format!("{action}_{}", parts.join("_"));
    name.truncate(96);
    name.trim_end_matches('_').to_owned()
}
/// Describe captured behavior and response shape without exposing observed values.
pub fn description(cluster: &EndpointCluster<'_>) -> String {
    let mut shapes = BTreeSet::new();
    for frame in &cluster.frames {
        if let Some(body) = &frame.response_body {
            shapes.insert(match body {
                Value::Object(o) => format!(
                    "{{{}}}",
                    o.keys().take(6).cloned().collect::<Vec<_>>().join(", ")
                ),
                Value::Array(_) => "JSON[]".into(),
                Value::Null => "null".into(),
                _ => "scalar".into(),
            });
        }
    }
    let returns = if shapes.is_empty() {
        "upstream response".into()
    } else {
        shapes.into_iter().collect::<Vec<_>>().join(" | ")
    };
    let mut operation = tool_name(cluster).replace('_', " ");
    if let Some(initial) = operation.get_mut(..1) {
        initial.make_ascii_uppercase();
    }
    format!(
        "{operation} using {} {}. Returns {returns}.",
        cluster.method, cluster.path_template
    )
}

#[cfg(test)]
mod parameter_tests {
    use super::*;
    use serde_json::json;

    fn optional(samples: Vec<Value>) -> QueryParameter {
        QueryParameter {
            required: false,
            samples,
        }
    }

    #[test]
    fn goal_pruning_removes_only_low_entropy_irrelevant_operational_flags() {
        let parameter = optional(vec![json!("0"), json!("1"), json!("0")]);
        assert!(!keep_parameter(
            Some("search flights"),
            "tracking",
            &parameter,
            false,
            false,
        ));
        assert!(keep_parameter(
            Some("search flights"),
            "tracking",
            &parameter,
            true,
            false,
        ));
        assert!(keep_parameter(
            Some("search flights"),
            "tracking",
            &parameter,
            false,
            true,
        ));
        assert!(keep_parameter(
            Some("search flights tracking"),
            "tracking",
            &parameter,
            false,
            false,
        ));
        assert!(keep_parameter(
            Some("search flights"),
            "tracking",
            &optional(vec![json!("a"), json!("b"), json!("c")]),
            false,
            false,
        ));
        assert!(keep_parameter(None, "tracking", &parameter, false, false,));
    }
}
