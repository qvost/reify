use reify_core::domain::{AuthContext, CapturedFrame, ResourceType, Target};
use reify_synth::{SynthEngine, compiler::PreparedTool};
use serde_json::{Value, json};
use std::collections::HashMap;

fn frame(query: String, response: Value) -> CapturedFrame {
    CapturedFrame {
        id: uuid::Uuid::nil(),
        url: "https://example.test/graphql".parse().unwrap(),
        method: "POST".into(),
        request_headers: HashMap::new(),
        request_body: Some(json!({"query":query})),
        status_code: 200,
        response_headers: HashMap::from([("content-type".into(), "application/json".into())]),
        response_body: Some(response),
        timestamp: chrono::Utc::now(),
        resource_type: ResourceType::Fetch,
    }
}

fn captures(query: String) -> Vec<CapturedFrame> {
    vec![
        frame(query, json!({"data":{"user":{"id":"1"}}})),
        frame(
            "query Introspection { __schema { queryType { name } } }".into(),
            json!({"data":{"__schema":{"queryType":{"name":"Query"},"types":[
                {"name":"Query","kind":"OBJECT","fields":[{"name":"user","args":[],"type":{"kind":"OBJECT","name":"User"}}]},
                {"name":"User","kind":"OBJECT","fields":[{"name":"id","args":[],"type":{"kind":"SCALAR","name":"String"}}]}
            ]}}}),
        ),
    ]
}

#[test]
fn repeated_fragment_expansion_shares_one_operation_budget() {
    let mut query = String::from("query Search { user { ...F0 } } ");
    // A small finite fixture exceeds the expansion budget without making the
    // pre-fix test expensive. Its compact source has only five fragments.
    for level in 0..5 {
        query.push_str(&format!("fragment F{level} on User {{ "));
        if level == 4 {
            query.push_str("id ");
        } else {
            for _ in 0..8 {
                query.push_str(&format!("...F{} ", level + 1));
            }
        }
        query.push_str("} ");
    }
    let frames = captures(query);
    let target = Target::new("https://example.test/", Some("get user".into())).unwrap();
    let result = SynthEngine.synthesize(&target, &frames, &AuthContext::default());
    assert!(
        result.is_err(),
        "repeated fragments must have one finite work budget"
    );
}

#[test]
fn shared_fragments_still_describe_both_sibling_fields() {
    let frames = captures(
        "query Search { first:user { ...Fields } second:user { ...Fields } } fragment Fields on User { id }".into(),
    );
    let target = Target::new("https://example.test/", Some("get user".into())).unwrap();
    let tools = SynthEngine
        .synthesize(&target, &frames, &AuthContext::default())
        .unwrap()
        .tools;
    let search = tools
        .iter()
        .find(|tool| {
            tool.execution
                .body_template
                .as_ref()
                .and_then(|body| body.get("operationName"))
                == Some(&json!("Search"))
        })
        .unwrap();
    let prepared = PreparedTool::new(search).unwrap();
    assert!(
        prepared
            .validate_output(Some(
                &json!({"data":{"first":{"id":"1"},"second":{"id":"2"}}})
            ))
            .is_ok()
    );
    assert!(
        prepared
            .validate_output(Some(&json!({"data":{"first":{"id":1},"second":{"id":2}}})))
            .is_err()
    );
}
