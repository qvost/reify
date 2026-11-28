use reify_core::domain::{AuthContext, CapturedFrame, ResourceType, Target, ToolKind};
use reify_synth::{SynthEngine, compiler::render};
use serde_json::{Value, json};
use std::collections::HashMap;

fn frame(url: &str, response: Value) -> CapturedFrame {
    CapturedFrame {
        id: uuid::Uuid::new_v4(),
        url: url.parse().unwrap(),
        method: "GET".into(),
        request_headers: HashMap::new(),
        request_body: None,
        status_code: 200,
        response_headers: HashMap::from([("content-type".into(), "application/json".into())]),
        response_body: Some(response),
        timestamp: chrono::Utc::now(),
        resource_type: ResourceType::Fetch,
    }
}

#[test]
fn openapi_preserves_distinct_declared_numeric_static_paths() {
    for (left, right) in [
        ("2024", "2025"),
        ("2026-01-01", "2026-01-02"),
        ("0123456789abcdef", "1123456789abcdef"),
        (
            "550e8400-e29b-41d4-a716-446655440000",
            "550e8400-e29b-41d4-a716-446655440001",
        ),
    ] {
        let left = format!("/reports/{left}");
        let right = format!("/reports/{right}");
        let frames = [frame(
            "https://example.com/openapi.json",
            json!({"openapi":"3.1.0","paths":{&left:{"get":{}},&right:{"get":{}}}}),
        )];
        let output = SynthEngine
            .synthesize(
                &Target::new("https://example.com", None).unwrap(),
                &frames,
                &AuthContext::default(),
            )
            .unwrap();
        let tools: Vec<_> = output
            .tools
            .iter()
            .filter(|tool| tool.execution_mode == ToolKind::WireRpc)
            .collect();
        assert_eq!(
            tools.len(),
            2,
            "both explicit static operations must survive"
        );
        let mut paths: Vec<_> = tools
            .iter()
            .map(|tool| render(tool, &json!({})).unwrap().url.path().to_owned())
            .collect();
        paths.sort();
        assert_eq!(paths, [left, right]);
    }
}

#[test]
fn declared_static_paths_do_not_merge_with_different_observed_ids() {
    let observed = frame(
        "https://example.com/reports/2025",
        json!({"title":"observed"}),
    );
    let target = Target::new("https://example.com", None).unwrap();
    let original = SynthEngine
        .synthesize(
            &target,
            std::slice::from_ref(&observed),
            &AuthContext::default(),
        )
        .unwrap();
    let source = frame(
        "https://example.com/openapi.json",
        json!({"openapi":"3.1.0","paths":{"/reports/2024":{"get":{}}}}),
    );
    let output = SynthEngine
        .synthesize(&target, &[source, observed], &AuthContext::default())
        .unwrap();
    assert_eq!(output.tools.len(), 2);
    assert!(
        output.tools.contains(&original.tools[0]),
        "observed plan must remain intact"
    );
    assert!(
        output
            .tools
            .iter()
            .any(|tool| tool.execution.upstream_url_template == "https://example.com/reports/2024")
    );
}

#[test]
fn workflow_inference_ignores_unaddressable_unrelated_response_fields() {
    let mut deep = json!("unrelated");
    for _ in 0..65 {
        deep = json!([deep]);
    }
    for metadata in [json!({("x".repeat(1025)):"unrelated"}), deep] {
        let frames = [
            frame(
                "https://example.com/search",
                json!({"id":7,"metadata":metadata}),
            ),
            frame("https://example.com/items/7", json!({"ok":true})),
        ];
        let output = SynthEngine
            .synthesize(
                &Target::new("https://example.com", None).unwrap(),
                &frames,
                &AuthContext::default(),
            )
            .expect("unrelated metadata must not reject otherwise valid tools");
        assert_eq!(
            output
                .tools
                .iter()
                .filter(|tool| tool.execution_mode == ToolKind::WireRpc)
                .count(),
            2
        );
        assert!(
            output
                .tools
                .iter()
                .any(|tool| tool.execution_mode == ToolKind::Workflow)
        );
    }
}

#[test]
fn captured_workflow_preserves_dependencies_inside_optional_request_bodies() {
    let timestamp = chrono::Utc::now();
    let mut search = frame("https://example.com/search", json!({"id":"a"}));
    search.timestamp = timestamp;
    let mut write = frame("https://example.com/items", json!({"id":"b"}));
    write.timestamp = timestamp + chrono::Duration::seconds(1);
    write.method = "POST".into();
    write
        .request_headers
        .insert("content-type".into(), "application/json".into());
    write.request_body = Some(json!({"parent_id":"a","title":"captured title"}));
    let mut no_body = write.clone();
    no_body.timestamp = timestamp + chrono::Duration::seconds(2);
    no_body.request_body = None;
    no_body.response_body = Some(json!({"id":"c"}));
    let output = SynthEngine
        .synthesize(
            &Target::new("https://example.com", None).unwrap(),
            &[search, write, no_body],
            &AuthContext::default(),
        )
        .unwrap();
    let workflow = output
        .tools
        .iter()
        .find(|tool| tool.execution_mode == ToolKind::Workflow)
        .expect("captured dependency creates a workflow");
    let pipeline = workflow.execution.pipeline.as_ref().unwrap();
    assert!(
        pipeline.steps[1]
            .bindings
            .iter()
            .any(|binding| binding.target == "/body/parent_id"),
        "the captured body dependency must not disappear from the workflow"
    );
    let prepared = reify_synth::compiler::PreparedTool::new(workflow).unwrap();
    let pipeline = prepared.pipeline().unwrap();
    let arguments = pipeline
        .arguments(
            1,
            &json!({"create_items":{"body":{"title":"live title"}}}),
            &[json!({"id":"live-id"})],
        )
        .unwrap();
    assert_eq!(
        arguments,
        json!({"body":{"parent_id":"live-id","title":"live title"}})
    );
}

#[test]
fn ordinary_rest_query_parameters_are_not_graphql_documents() {
    let frames = [
        frame(
            "https://example.com/search?query=rust+books",
            json!({"items":[]}),
        ),
        frame(
            "https://example.com/search?query=async+rust",
            json!({"items":[]}),
        ),
    ];
    let output = SynthEngine
        .synthesize(
            &Target::new("https://example.com", None).unwrap(),
            &frames,
            &AuthContext::default(),
        )
        .expect("REST search terms must not be parsed as GraphQL source");
    assert_eq!(output.tools.len(), 1);
    let request = render(&output.tools[0], &json!({"query":"live search"})).unwrap();
    assert_eq!(request.method, "GET");
    assert_eq!(
        request.url.query_pairs().collect::<Vec<_>>(),
        [("query".into(), "live search".into())]
    );
    assert!(request.body.is_none());
}

#[test]
fn ordinary_rest_query_body_is_preserved_as_json() {
    let mut capture = frame("https://example.com/search", json!({"items":[]}));
    capture.method = "POST".into();
    capture
        .request_headers
        .insert("content-type".into(), "application/json".into());
    capture.request_body = Some(json!({"query":"rust books"}));
    let output = SynthEngine
        .synthesize(
            &Target::new("https://example.com", None).unwrap(),
            &[capture],
            &AuthContext::default(),
        )
        .unwrap();
    let request = render(&output.tools[0], &json!({"body":{"query":"live search"}})).unwrap();
    assert_eq!(request.method, "POST");
    assert_eq!(request.body, Some(json!({"query":"live search"})));
}

#[test]
fn out_of_scope_graphql_captures_cannot_reject_the_catalog() {
    let good = frame("https://example.com/items", json!({"items":[]}));
    let mut unrelated = frame("https://unrelated.test/graphql", json!({"errors":[]}));
    unrelated.method = "POST".into();
    unrelated
        .request_headers
        .insert("content-type".into(), "application/json".into());
    unrelated.request_body = Some(json!({"query":"query {"}));
    let target = Target::new("https://example.com", None).unwrap();
    let expected = SynthEngine
        .synthesize(
            &target,
            std::slice::from_ref(&good),
            &AuthContext::default(),
        )
        .unwrap();
    let output = SynthEngine
        .synthesize(&target, &[good, unrelated], &AuthContext::default())
        .expect("unrelated origins must not influence synthesis validation");
    assert_eq!(output.tools, expected.tools);
}
