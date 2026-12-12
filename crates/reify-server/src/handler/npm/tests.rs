use super::*;
use axum::{Router, body::Bytes, extract::State};
use http::{HeaderMap, Method, StatusCode, Uri};
use std::sync::{Arc, Mutex};
use tokio::sync::{Notify, oneshot};

#[derive(Clone)]
struct Reply {
    status: StatusCode,
    body: Bytes,
    delay: Duration,
}
impl Reply {
    fn json(value: Value) -> Self {
        Self {
            status: StatusCode::OK,
            body: serde_json::to_vec(&value).unwrap().into(),
            delay: Duration::ZERO,
        }
    }
}

struct Call {
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
}
struct FixtureState {
    replies: Vec<Reply>,
    calls: Mutex<Vec<Call>>,
    received: Notify,
}
struct Fixture {
    tool: CompiledTool,
    state: Arc<FixtureState>,
    shutdown: Option<oneshot::Sender<()>>,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl Fixture {
    async fn new(replies: Vec<Reply>) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(FixtureState {
            replies,
            calls: Mutex::new(Vec::new()),
            received: Notify::new(),
        });
        let router = Router::new()
            .fallback(
                |State(state): State<Arc<FixtureState>>,
                 method: Method,
                 uri: Uri,
                 headers: HeaderMap,
                 body: Bytes| async move {
                    let reply = {
                        let mut calls = state.calls.lock().unwrap();
                        let reply = state.replies.get(calls.len()).cloned();
                        calls.push(Call {
                            method,
                            uri,
                            headers,
                            body,
                        });
                        reply
                    };
                    state.received.notify_one();
                    let reply = reply.unwrap_or_else(|| Reply {
                        status: StatusCode::NOT_FOUND,
                        ..Reply::json(json!({"error":"unexpected request"}))
                    });
                    if !reply.delay.is_zero() {
                        tokio::time::sleep(reply.delay).await;
                    }
                    (
                        reply.status,
                        [
                            ("content-type", "application/json"),
                            ("cache-control", "no-store"),
                            ("retry-after", "3600"),
                        ],
                        reply.body,
                    )
                },
            )
            .with_state(Arc::clone(&state));
        let (shutdown, receiver) = oneshot::channel();
        let task = tokio::spawn(async move {
            axum::serve(listener, router)
                .with_graceful_shutdown(async move {
                    let _ = receiver.await;
                })
                .await
                .unwrap();
        });
        let mut tool = PACKAGE.as_ref().unwrap().clone();
        tool.definition.metadata = None;
        tool.execution.upstream_url_template = format!("{origin}/{{package}}");
        Self {
            tool,
            state,
            shutdown: Some(shutdown),
            task,
        }
    }

    async fn call(&self, arguments: Value) -> Result<ProxyResponse, ReifyError> {
        execute(
            &UpstreamProxy::new().unwrap(),
            &self.tool,
            &arguments,
            &AuthContext::default(),
        )
        .await
    }

    fn assert_paths(&self, paths: &[&str]) {
        let calls = self.state.calls.lock().unwrap();
        assert_eq!(
            calls
                .iter()
                .map(|call| call.uri.path_and_query().unwrap().as_str())
                .collect::<Vec<_>>(),
            paths
        );
        for call in calls.iter() {
            assert_eq!(call.method, Method::GET);
            assert!(call.body.is_empty());
            assert!(call.headers.get("authorization").is_none());
            assert!(call.headers.get("cookie").is_none());
            assert!(!call.headers.get("accept").is_some_and(|accept| {
                accept
                    .as_bytes()
                    .windows(b"application/vnd.npm.install-v1+json".len())
                    .any(|value| value == b"application/vnd.npm.install-v1+json")
            }));
        }
    }

    async fn shutdown(mut self) {
        let _ = self.shutdown.take().unwrap().send(());
        tokio::time::timeout(Duration::from_secs(5), &mut self.task)
            .await
            .unwrap()
            .unwrap();
    }
}

fn content(response: &ProxyResponse) -> &Value {
    assert!(!response.result.is_error);
    let [ContentBlock::Json { json }] = response.result.content.as_slice() else {
        panic!("expected metadata JSON");
    };
    json
}

#[test]
fn only_explicit_metadata_fields_on_the_exact_embedded_tool_opt_in() {
    let tool = PACKAGE.as_ref().unwrap();
    for fields in [
        json!(["name", "description", "dist-tags.latest"]),
        json!(["dist-tags"]),
        json!(["dist-tags.next", "dist-tags.missing"]),
        json!(["name"]),
    ] {
        assert!(is_metadata_projection(tool, Some(&fields)));
    }
    assert!(!is_metadata_projection(tool, None));
    for fields in [
        json!([]),
        json!(["name", "versions"]),
        json!(["time"]),
        json!(["readme"]),
        json!(["description.nested"]),
        json!(["dist-tags.latest.nested"]),
        json!(["dist-tags."]),
        json!(["unknown"]),
        json!([null]),
        json!({}),
    ] {
        assert!(!is_metadata_projection(tool, Some(&fields)), "{fields}");
    }
    for edit in ["endpoint", "schema", "method", "provenance", "output"] {
        let mut changed = tool.clone();
        match edit {
            "endpoint" => {
                changed.execution.upstream_url_template = "https://example.test/{package}".into()
            }
            "schema" => changed.definition.input_schema["additionalProperties"] = json!(true),
            "method" => changed.execution.http_method = "POST".into(),
            "provenance" => changed.definition.metadata = None,
            "output" => changed.definition.output_schema = Some(json!({"type":"object"})),
            _ => unreachable!(),
        }
        assert!(
            !is_metadata_projection(&changed, Some(&json!(["name"]))),
            "{edit}"
        );
    }
}

#[tokio::test]
async fn npm_metadata_uses_real_tags_and_exact_version_for_regular_and_scoped_packages() {
    for (package, tag_path, manifest_path) in [
        ("react", "/-/package/react/dist-tags", "/react/1.2.3"),
        (
            "@scope/widget",
            "/-/package/@scope%2Fwidget/dist-tags",
            "/@scope%2Fwidget/1.2.3",
        ),
    ] {
        let tags = json!({"latest":"1.2.3", "next":"2.0.0-rc.1", "legacy":"0.9.0"});
        let fixture = Fixture::new(vec![
            Reply::json(tags.clone()),
            Reply::json(json!({
                "name":package, "version":"1.2.3", "description":"Fixture package.",
                "versions":{"should-not":"leak"}, "private-extra":"omitted"
            })),
        ])
        .await;
        let response = fixture.call(json!({"package":package})).await.unwrap();
        assert_eq!(
            content(&response),
            &json!({"name":package, "description":"Fixture package.", "dist-tags":tags})
        );
        assert!(response.result.cache_hint.is_none());
        for (fields, expected) in [
            (
                json!(["name", "description", "dist-tags.latest"]),
                json!({"name":package, "description":"Fixture package.", "dist-tags":{"latest":"1.2.3"}}),
            ),
            (json!(["dist-tags"]), json!({"dist-tags":tags})),
            (json!(["dist-tags.missing"]), json!({"dist-tags":{}})),
        ] {
            let projection = crate::proxy::FieldProjection::parse(fields).unwrap();
            let mut result = response.result.clone();
            assert!(
                crate::proxy::prepare_tool_content(&mut result, Some(&projection), false).is_none()
            );
            let [ContentBlock::Json { json }] = result.content.as_slice() else {
                panic!("expected JSON")
            };
            assert_eq!(json, &expected);
        }
        fixture.assert_paths(&[tag_path, manifest_path]);
        fixture.shutdown().await;
    }
}

#[tokio::test]
async fn npm_metadata_keeps_missing_description_absent_and_pins_prerelease_tags() {
    let fixture = Fixture::new(vec![
        Reply::json(json!({"latest":"2.0.0-rc.1+build.7", "next":"2.0.0-rc.2"})),
        Reply::json(json!({"name":"fixture", "version":"2.0.0-rc.1+build.7"})),
    ])
    .await;
    let response = fixture.call(json!({"package":"fixture"})).await.unwrap();
    assert!(content(&response).get("description").is_none());
    assert_eq!(
        content(&response)["dist-tags"]["latest"],
        "2.0.0-rc.1+build.7"
    );
    fixture.assert_paths(&[
        "/-/package/fixture/dist-tags",
        "/fixture/2.0.0-rc.1+build.7",
    ]);
    fixture.shutdown().await;
}

#[tokio::test]
async fn npm_metadata_rejects_invalid_tags_before_reading_a_manifest() {
    for tags in [
        json!({}),
        json!([]),
        json!({"latest":"latest"}),
        json!({"latest":"1.2.3/../../elsewhere"}),
        json!({"latest":"1.2.3?other=1"}),
        json!({"latest":"1.2.3#fragment"}),
        json!({"latest":"1.2.3%2Felsewhere"}),
        json!({"latest":"1.2.3\\elsewhere"}),
        json!({"latest":".."}),
        json!({"latest":42}),
        json!({"latest":"1.2.3", "next":null}),
    ] {
        let fixture = Fixture::new(vec![Reply::json(tags)]).await;
        let response = fixture.call(json!({"package":"fixture"})).await.unwrap();
        assert!(response.result.is_error);
        fixture.assert_paths(&["/-/package/fixture/dist-tags"]);
        fixture.shutdown().await;
    }
}

#[tokio::test]
async fn npm_metadata_validates_arguments_before_any_upstream_read() {
    let fixture = Fixture::new(vec![]).await;
    for arguments in [
        json!({}),
        json!({"package":42}),
        json!({"package":"fixture", "version":"1.2.3"}),
    ] {
        assert!(matches!(
            fixture.call(arguments).await,
            Err(ReifyError::SchemaValidationError(_))
        ));
    }
    fixture.assert_paths(&[]);
    fixture.shutdown().await;
}

#[tokio::test]
async fn npm_metadata_rejects_mismatched_or_non_json_manifests_without_fallback() {
    for manifest in [
        Reply::json(json!({"name":"other", "version":"1.2.3"})),
        Reply::json(json!({"name":"fixture", "version":"2.0.0"})),
        Reply::json(json!({"name":"fixture", "version":"1.2.3", "description":null})),
        Reply {
            body: Bytes::from_static(b"not json"),
            ..Reply::json(json!({}))
        },
    ] {
        let fixture = Fixture::new(vec![Reply::json(json!({"latest":"1.2.3"})), manifest]).await;
        let response = fixture.call(json!({"package":"fixture"})).await.unwrap();
        assert!(response.result.is_error);
        fixture.assert_paths(&["/-/package/fixture/dist-tags", "/fixture/1.2.3"]);
        fixture.shutdown().await;
    }
}

#[tokio::test]
async fn npm_metadata_preserves_http_failure_status_at_either_step() {
    for step in 0..2 {
        for status in [StatusCode::NOT_FOUND, StatusCode::TOO_MANY_REQUESTS] {
            let failed = Reply {
                status,
                ..Reply::json(json!({"error":"fixture"}))
            };
            let replies = if step == 0 {
                vec![failed]
            } else {
                vec![Reply::json(json!({"latest":"1.2.3"})), failed]
            };
            let fixture = Fixture::new(replies).await;
            let response = fixture.call(json!({"package":"fixture"})).await.unwrap();
            assert!(response.result.is_error);
            assert_eq!(response.status, status.as_u16());
            fixture.assert_paths(if step == 0 {
                &["/-/package/fixture/dist-tags"]
            } else {
                &["/-/package/fixture/dist-tags", "/fixture/1.2.3"]
            });
            fixture.shutdown().await;
        }
    }
}

#[tokio::test]
async fn npm_metadata_keeps_each_response_and_combined_json_within_four_mib() {
    let tags = json!({"latest":"1.2.3", "padding":"x".repeat(2 * 1024 * 1024)});
    let manifest =
        json!({"name":"fixture", "version":"1.2.3", "description":"x".repeat(2 * 1024 * 1024)});
    assert!(json_size(&tags, MAX_JSON).is_ok());
    assert!(json_size(&manifest, MAX_JSON).is_ok());
    let fixture = Fixture::new(vec![Reply::json(tags), Reply::json(manifest)]).await;
    let response = fixture.call(json!({"package":"fixture"})).await.unwrap();
    assert!(response.result.is_error);
    fixture.assert_paths(&["/-/package/fixture/dist-tags", "/fixture/1.2.3"]);
    fixture.shutdown().await;

    for step in 0..2 {
        let oversized = Reply::json(json!({"padding":"x".repeat(MAX_JSON)}));
        let replies = if step == 0 {
            vec![oversized]
        } else {
            vec![Reply::json(json!({"latest":"1.2.3"})), oversized]
        };
        let fixture = Fixture::new(replies).await;
        let response = fixture.call(json!({"package":"fixture"})).await.unwrap();
        assert!(response.result.is_error);
        assert!(
            matches!(&response.result.content[0], ContentBlock::Text { text } if text.contains("upstream response exceeds 4 MiB"))
        );
        assert_eq!(fixture.state.calls.lock().unwrap().len(), step + 1);
        fixture.shutdown().await;
    }
}

#[tokio::test]
async fn npm_metadata_uses_one_deadline_for_both_reads() {
    let fixture = Fixture::new(vec![
        Reply {
            delay: Duration::from_secs(12),
            ..Reply::json(json!({"latest":"1.2.3"}))
        },
        Reply {
            delay: Duration::from_secs(12),
            ..Reply::json(json!({"name":"fixture", "version":"1.2.3"}))
        },
    ])
    .await;
    let state = Arc::clone(&fixture.state);
    let tool = fixture.tool.clone();
    let task = tokio::spawn(async move {
        execute(
            &UpstreamProxy::new().unwrap(),
            &tool,
            &json!({"package":"fixture"}),
            &AuthContext::default(),
        )
        .await
    });
    tokio::time::timeout(Duration::from_secs(3), state.received.notified())
        .await
        .unwrap();
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(12)).await;
    tokio::time::resume();
    tokio::time::timeout(Duration::from_secs(3), state.received.notified())
        .await
        .unwrap();
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(9)).await;
    let result = task.await.unwrap();
    assert!(
        matches!(result, Err(ReifyError::ExecutionError(message)) if message == "npm metadata deadline exceeded")
    );
    fixture.assert_paths(&["/-/package/fixture/dist-tags", "/fixture/1.2.3"]);
}
