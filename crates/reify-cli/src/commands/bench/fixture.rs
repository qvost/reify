use super::{CliError, OwnedServer, failure};
use axum::{
    Json, Router,
    extract::{Query, State},
    http::StatusCode,
    response::{Html, IntoResponse, Response},
    routing::get,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

pub(super) const HTML: &str = include_str!("fixture.html");
pub(super) const CASES: &str = include_str!("schema-cases.json");

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub(super) struct Counts {
    pub pages: u64,
    pub api_requests: u64,
    pub api_successes: u64,
    pub api_errors: u64,
}
#[derive(Default)]
struct Counters {
    pages: AtomicU64,
    api_requests: AtomicU64,
    api_successes: AtomicU64,
    api_errors: AtomicU64,
}
pub(super) struct Fixture {
    pub server: OwnedServer,
    counts: Arc<Counters>,
}
impl Fixture {
    pub async fn start() -> Result<Self, CliError> {
        let counts = Arc::new(Counters::default());
        let router = Router::new()
            .route("/", get(page))
            .route("/api/search", get(search))
            .route("/favicon.ico", get(|| async { StatusCode::NO_CONTENT }))
            .with_state(counts.clone());
        Ok(Self {
            server: OwnedServer::start(router).await?,
            counts,
        })
    }
    pub fn counts(&self) -> Counts {
        Counts {
            pages: self.counts.pages.load(Ordering::SeqCst),
            api_requests: self.counts.api_requests.load(Ordering::SeqCst),
            api_successes: self.counts.api_successes.load(Ordering::SeqCst),
            api_errors: self.counts.api_errors.load(Ordering::SeqCst),
        }
    }
    pub fn verify_calls(&self, before: Counts, expected: u64) -> Result<(), CliError> {
        verify_delta(before, self.counts(), expected)
    }
}
pub(super) fn verify_delta(before: Counts, after: Counts, expected: u64) -> Result<(), CliError> {
    if after.api_requests.checked_sub(before.api_requests) != Some(expected)
        || after.api_successes.checked_sub(before.api_successes) != Some(expected)
        || after.api_errors != before.api_errors
    {
        return Err(failure(format!(
            "benchmark upstream work mismatch: before {before:?}, after {after:?}, expected {expected} successful calls"
        )));
    }
    Ok(())
}
async fn page(State(counts): State<Arc<Counters>>) -> impl IntoResponse {
    counts.pages.fetch_add(1, Ordering::SeqCst);
    ([("Cache-Control", "no-store")], Html(HTML))
}
async fn search(
    State(counts): State<Arc<Counters>>,
    Query(query): Query<BTreeMap<String, String>>,
) -> Response {
    counts.api_requests.fetch_add(1, Ordering::SeqCst);
    let q = query.get("q").map(String::as_str).unwrap_or_default();
    let category = query.get("category").map(String::as_str);
    if q.is_empty()
        || q.len() > 4096
        || query.keys().any(|key| key != "q" && key != "category")
        || category.is_some_and(|value| !["all", "science", "arts"].contains(&value))
    {
        counts.api_errors.fetch_add(1, Ordering::SeqCst);
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"invalid fixture query"})),
        )
            .into_response();
    }
    let result = expected_result(q, category);
    counts.api_successes.fetch_add(1, Ordering::SeqCst);
    ([("Cache-Control", "no-store")], Json(result)).into_response()
}
pub(super) fn expected_result(q: &str, category: Option<&str>) -> Value {
    let category = category.unwrap_or("all");
    let items: Vec<_> = (1..=12)
        .map(|id| {
            let kind = if category == "all" {
                if id % 2 == 0 { "science" } else { "arts" }
            } else {
                category
            };
            json!({"id":id,"title":format!("{kind} research record {id}"),"category":kind})
        })
        .collect();
    json!({"q":q,"category":category,"items":items})
}
#[derive(Clone, Deserialize, Serialize)]
pub(super) struct LabelledInput {
    pub name: String,
    pub arguments: Value,
    pub accepted: bool,
}
pub(super) fn labelled_inputs() -> Result<Vec<LabelledInput>, CliError> {
    let cases: Vec<LabelledInput> = serde_json::from_str(CASES)?;
    let positives = cases.iter().filter(|case| case.accepted).count();
    if positives == 0 || positives * 2 != cases.len() {
        return Err(failure(
            "benchmark schema corpus must be nonempty and balanced",
        ));
    }
    Ok(cases)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_missing_replayed_failed_and_regressing_work() {
        let before = Counts {
            api_requests: 4,
            api_successes: 4,
            ..Default::default()
        };
        assert!(verify_delta(before, before, 1).is_err());
        assert!(
            verify_delta(
                before,
                Counts {
                    api_requests: 5,
                    api_successes: 4,
                    api_errors: 1,
                    ..before
                },
                1
            )
            .is_err()
        );
        assert!(verify_delta(before, Counts::default(), 1).is_err());
        assert!(
            verify_delta(
                before,
                Counts {
                    api_requests: 6,
                    api_successes: 6,
                    ..before
                },
                1
            )
            .is_err()
        );
        assert!(
            verify_delta(
                before,
                Counts {
                    api_requests: 5,
                    api_successes: 5,
                    ..before
                },
                1
            )
            .is_ok()
        );
    }
    #[tokio::test]
    async fn loopback_fixture_checks_outputs_and_never_caches() {
        let fixture = Fixture::start().await.unwrap();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let endpoint = fixture.server.url.join("api/search").unwrap();
        let response = client
            .get(endpoint.clone())
            .query(&[("q", "कला & paper"), ("category", "arts")])
            .send()
            .await
            .unwrap();
        assert_eq!(response.headers()["cache-control"], "no-store");
        assert_eq!(
            response.json::<Value>().await.unwrap(),
            expected_result("कला & paper", Some("arts"))
        );
        fixture.verify_calls(Counts::default(), 1).unwrap();
        let before = fixture.counts();
        let bad = client
            .get(endpoint)
            .query(&[("q", "")])
            .send()
            .await
            .unwrap();
        assert_eq!(bad.status(), StatusCode::BAD_REQUEST);
        assert!(fixture.verify_calls(before, 1).is_err());
        fixture.server.close().await.unwrap();
    }
}
