use reify_core::domain::{AuthContext, CapturedFrame, ResourceType, Target, ToolKind};
use reify_synth::{SynthEngine, compiler};
use serde_json::json;
use std::collections::HashMap;

fn frame(host: &str, query: &str) -> CapturedFrame {
    CapturedFrame {
        id: uuid::Uuid::new_v4(),
        url: format!("https://{host}/api/items?q={query}")
            .parse()
            .unwrap(),
        method: "GET".into(),
        request_headers: HashMap::new(),
        request_body: None,
        status_code: 200,
        response_headers: HashMap::from([("content-type".into(), "application/json".into())]),
        response_body: Some(json!({"items":[{"title":"Paper"}]})),
        timestamp: chrono::Utc::now(),
        resource_type: ResourceType::Fetch,
    }
}

#[test]
fn only_explicit_api_hosts_are_synthesized_without_page_auth_requirements() {
    let plain = Target::new("https://example.com", None).unwrap();
    let allowed = Target::new_with_allowed_api_hosts(
        plain.url.as_str(),
        None,
        vec!["api.example.net".into()],
    )
    .unwrap();
    let frames = [
        frame("api.example.net", "papers"),
        frame("evil.test", "papers"),
    ];
    let mut auth = AuthContext::default();
    auth.cookies.insert("session".into(), "cedar".into());
    auth.authorization_header = Some("Bearer amber".into());
    let excluded = SynthEngine::new()
        .synthesize(&plain, &frames, &auth)
        .unwrap();
    assert!(
        excluded
            .tools
            .iter()
            .all(|tool| tool.execution_mode != ToolKind::WireRpc)
    );
    let compiled = SynthEngine::new()
        .synthesize(&allowed, &frames, &auth)
        .unwrap();
    assert_eq!(compiled.tools.len(), 1);
    let tool = &compiled.tools[0];
    assert_eq!(tool.execution_mode, ToolKind::WireRpc);
    assert!(tool.execution.required_auth_keys.is_empty());
    let request = compiler::render(tool, &json!({"q":"science"})).unwrap();
    assert_eq!(
        request.url.as_str(),
        "https://api.example.net/api/items?q=science"
    );
}

#[test]
fn anonymous_api_synthesis_still_redacts_known_page_credentials() {
    let target = Target::new_with_allowed_api_hosts(
        "https://example.com",
        None,
        vec!["api.example.net".into()],
    )
    .unwrap();
    let mut auth = AuthContext::default();
    auth.cookies.insert("session".into(), "cedar".into());
    let compiled = SynthEngine::new()
        .synthesize(&target, &[frame("api.example.net", "cedar")], &auth)
        .unwrap();
    assert_eq!(compiled.tools.len(), 1);
    assert!(compiled.tools[0].execution.required_auth_keys.is_empty());
    assert!(
        !serde_json::to_string(&compiled.tools)
            .unwrap()
            .contains("cedar")
    );
}

#[test]
fn api_host_permission_does_not_discover_cross_origin_rest_mutations() {
    let target = Target::new_with_allowed_api_hosts(
        "https://example.com",
        None,
        vec!["api.example.net".into()],
    )
    .unwrap();
    let mut mutation = frame("api.example.net", "papers");
    mutation.method = "POST".into();
    mutation
        .request_headers
        .insert("content-type".into(), "application/json".into());
    mutation.request_body = Some(json!({"title":"Paper"}));
    let compiled = SynthEngine::new()
        .synthesize(&target, &[mutation], &AuthContext::default())
        .unwrap();
    assert!(compiled.tools.iter().all(|tool| !tool.is_mutation));
    assert!(compiled.tools.iter().all(|tool| {
        !tool
            .execution
            .upstream_url_template
            .contains("api.example.net")
    }));
}

#[test]
fn allowlisted_algolia_search_post_is_synthesized_without_page_auth() {
    let target = Target::new_with_allowed_api_hosts(
        "https://hn.algolia.com/",
        Some("search stories".into()),
        vec!["*.algolia.net".into()],
    )
    .unwrap();
    let frame = CapturedFrame {
        id: uuid::Uuid::new_v4(),
        url: "https://uj5wyc0l7x-dsn.algolia.net/1/indexes/Item_dev/query?x-algolia-api-key=0123456789abcdef0123456789abcdef&x-algolia-application-id=UJ5WYC0L7X"
            .parse()
            .unwrap(),
        method: "POST".into(),
        request_headers: HashMap::from([("content-type".into(), "application/json".into())]),
        request_body: Some(json!({"query":"stories","page":0,"hitsPerPage":20})),
        status_code: 200,
        response_headers: HashMap::from([
            ("content-type".into(), "application/json".into()),
            ("x-reify-read-only-search-post".into(), "true".into()),
        ]),
        response_body: Some(json!({"hits":[{"title":"Story"}]})),
        timestamp: chrono::Utc::now(),
        resource_type: ResourceType::Fetch,
    };
    let mut auth = AuthContext::default();
    auth.cookies.insert("session".into(), "cedar".into());
    auth.authorization_header = Some("Bearer amber".into());
    assert!(reify_core::security::is_allowed_api_origin(
        &target.url,
        &frame.url,
        &target.allowed_api_hosts
    ));
    assert!(frame.is_json_response());
    let output = SynthEngine::new()
        .synthesize(&target, &[frame], &auth)
        .unwrap();
    assert_eq!(output.tools.len(), 1);
    let tool = &output.tools[0];
    assert_eq!(tool.execution_mode, ToolKind::WireRpc);
    assert!(!tool.is_mutation);
    assert!(tool.execution.read_only_post);
    assert!(tool.execution.required_auth_keys.is_empty());
    assert!(!tool.execution.query_param_mappings.values().any(|name| {
        ["x-algolia-api-key", "x-algolia-application-id"]
            .iter()
            .any(|parameter| name.eq_ignore_ascii_case(parameter))
    }));
    assert_eq!(
        tool.execution.upstream_url_template,
        "https://uj5wyc0l7x-dsn.algolia.net/1/indexes/Item_dev/query?x-algolia-api-key=0123456789abcdef0123456789abcdef&x-algolia-application-id=UJ5WYC0L7X"
    );
    let request = compiler::render(
        tool,
        &json!({"body":{"query":"rust","page":0,"hitsPerPage":20}}),
    )
    .unwrap();
    assert_eq!(request.method, "POST");
    assert_eq!(
        request.body,
        Some(json!({"query":"rust","page":0,"hitsPerPage":20}))
    );
    let mcp = tool.definition.to_mcp_value().unwrap();
    assert_eq!(mcp["annotations"]["readOnlyHint"], true);
    assert_eq!(mcp["annotations"]["destructiveHint"], false);
    assert!(
        !serde_json::to_string(&output.tools)
            .unwrap()
            .contains("cedar")
    );
    assert!(
        !serde_json::to_string(&output.tools)
            .unwrap()
            .contains("amber")
    );
}
