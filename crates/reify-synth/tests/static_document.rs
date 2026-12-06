use chrono::Utc;
use reify_core::domain::{AuthContext, CapturedFrame, ResourceType, Target, ToolKind};
use reify_synth::{SynthEngine, compiler::PreparedTool};
use serde_json::json;
use std::collections::HashMap;
use url::Url;
use uuid::Uuid;

#[test]
fn empty_capture_compiles_typed_document_tools() {
    let target = Target::new("https://example.com/blog", None).unwrap();
    let final_url = target.url.join("/blog/?q={literal}").unwrap();
    let auth = AuthContext::default();
    let engine = SynthEngine::new();
    let output = engine
        .synthesize_for_page(&target, &[], &auth, &final_url)
        .unwrap();
    assert_eq!(output.primary_tool_name, "read_document");
    assert_eq!(output.tools.len(), 4);
    assert_eq!(
        output.tools,
        engine
            .synthesize_for_page(&target, &[], &auth, &final_url)
            .unwrap()
            .tools
    );
    for (tool, (name, kind)) in output.tools.iter().zip([
        ("read_document", ToolKind::DocumentReader),
        ("list_links", ToolKind::LinkExtractor),
        ("get_contact_points", ToolKind::ContactExtractor),
        ("inspect_page", ToolKind::DocumentInspector),
    ]) {
        assert_eq!(tool.definition.name, name);
        assert_eq!(tool.execution_mode, kind);
        assert_eq!(
            tool.definition.input_schema["$schema"],
            "https://json-schema.org/draft/2020-12/schema"
        );
        jsonschema::meta::validate(&tool.definition.input_schema).unwrap();

        let prepared = PreparedTool::new(tool).unwrap();
        let args = json!({});
        let rendered = prepared.render(&args).unwrap();
        assert_eq!(rendered.method, "GET");
        assert_eq!(rendered.url, final_url);
        assert!(rendered.body.is_none());
        assert!(prepared.render(&json!({"unknown": "argument"})).is_err());

        let args = json!({"section": "Methods"});
        if kind == ToolKind::DocumentReader {
            assert_eq!(prepared.render(&args).unwrap().url, final_url);
            assert!(prepared.render(&json!({"section": 7})).is_err());
        } else {
            assert!(prepared.render(&args).is_err());
        }
    }
}

#[test]
fn document_tools_do_not_follow_cross_origin_navigation_targets() {
    let redirect = Url::parse("https://attacker.example/collect").unwrap();
    for goal in [None, Some("read page".into())] {
        let target = Target::new("https://example.com/blog", goal).unwrap();
        let output = SynthEngine::new()
            .synthesize_for_page(&target, &[], &AuthContext::default(), &redirect)
            .unwrap();
        assert!(
            output
                .tools
                .iter()
                .all(|tool| { tool.execution.upstream_url_template == target.url.as_str() })
        );
    }
}

#[test]
fn explicit_document_goals_keep_readers_despite_incidental_api_capture() {
    let api_url = Url::parse("https://example.com/api/pages").unwrap();
    let frame = CapturedFrame {
        id: Uuid::new_v4(),
        url: api_url.clone(),
        method: "GET".into(),
        request_headers: HashMap::new(),
        request_body: None,
        status_code: 200,
        response_headers: HashMap::from([("content-type".into(), "application/json".into())]),
        response_body: Some(json!({"page": {"title": "Async reference"}})),
        timestamp: Utc::now(),
        resource_type: ResourceType::Fetch,
    };
    let final_url = Url::parse("https://example.com/docs/asyncio/").unwrap();
    let documents = [Url::parse("https://example.com/docs/tasks/").unwrap()];
    for goal in ["read page", "read document", "read webpage", "inspect page"] {
        let target = Target::new(final_url.as_str(), Some(goal.into())).unwrap();
        let output = SynthEngine::new()
            .synthesize_with_documents(
                &target,
                std::slice::from_ref(&frame),
                &AuthContext::default(),
                &final_url,
                &documents,
            )
            .unwrap();
        assert_eq!(output.primary_tool_name, "read_document", "{goal}");
        assert_eq!(output.tools.len(), 5);
        assert_eq!(
            output.tools[0].execution.upstream_url_template,
            final_url.as_str()
        );
        assert_eq!(
            output.tools[4].execution.upstream_url_template,
            documents[0].as_str()
        );
        assert!(
            output
                .tools
                .iter()
                .all(|tool| tool.execution_mode != ToolKind::WireRpc)
        );
    }
    for goal in [None, Some("pages"), Some("search page")] {
        let target = Target::new(final_url.as_str(), goal.map(str::to_owned)).unwrap();
        let output = SynthEngine::new()
            .synthesize_for_page(
                &target,
                std::slice::from_ref(&frame),
                &AuthContext::default(),
                &final_url,
            )
            .unwrap();
        assert_eq!(output.tools.len(), 1);
        assert_eq!(output.tools[0].execution_mode, ToolKind::WireRpc);
        assert_eq!(
            output.tools[0].execution.upstream_url_template,
            api_url.as_str()
        );
    }
}

#[test]
fn hydration_json_is_not_misclassified_as_a_wire_api() {
    let target = Target::new("https://example.com/blog", None).unwrap();
    let hydration = CapturedFrame {
        id: Uuid::new_v4(),
        url: Url::parse("https://example.com/blog").unwrap(),
        method: "GET".into(),
        request_headers: HashMap::new(),
        request_body: None,
        status_code: 200,
        response_headers: HashMap::from([
            ("content-type".into(), "application/json".into()),
            ("x-reify-ssr-state".into(), "__NEXT_DATA__".into()),
        ]),
        response_body: Some(json!({"props":{"pageProps":{"posts":[{"title":"Field notes"}]}}})),
        timestamp: Utc::now(),
        resource_type: ResourceType::Other,
    };
    assert!(hydration.is_ssr_projection());
    let output = SynthEngine::new()
        .synthesize(&target, &[hydration], &AuthContext::default())
        .unwrap();
    assert_eq!(output.tools.len(), 4);
    assert!(
        output
            .tools
            .iter()
            .all(|tool| tool.execution_mode != ToolKind::WireRpc)
    );
}

#[test]
fn next_data_prefetch_json_is_not_misclassified_as_a_wire_api() {
    let target = Target::new("https://react.dev/", None).unwrap();
    let next_data = CapturedFrame {
        id: Uuid::new_v4(),
        url: Url::parse("https://react.dev/_next/data/build-123/reference/react.json").unwrap(),
        method: "GET".into(),
        request_headers: HashMap::new(),
        request_body: None,
        status_code: 200,
        response_headers: HashMap::from([("content-type".into(), "application/json".into())]),
        response_body: Some(json!({"pageProps": {"title": "React"}, "__N_SSG": true})),
        timestamp: Utc::now(),
        resource_type: ResourceType::Fetch,
    };
    assert!(next_data.is_ssr_projection());
    let output = SynthEngine::new()
        .synthesize(&target, &[next_data], &AuthContext::default())
        .unwrap();
    assert_eq!(output.tools.len(), 4);
    assert!(
        output
            .tools
            .iter()
            .all(|tool| tool.execution_mode != ToolKind::WireRpc)
    );
}

#[test]
fn discovered_pages_become_deterministic_scoped_granular_readers() {
    let target = Target::new("https://example.com/", None).unwrap();
    let urls: Vec<_> = [
        "https://example.com/research/",
        "https://example.com/blog/first",
        "https://example.com/blog/second",
        "https://example.com/blog/first",
        "https://evil.test/docs/",
        "https://example.com/docs/?user=private",
    ]
    .iter()
    .map(|url| Url::parse(url).unwrap())
    .collect();
    let engine = SynthEngine::new();
    let output = engine
        .synthesize_with_documents(&target, &[], &AuthContext::default(), &target.url, &urls)
        .unwrap();
    assert_eq!(output.tools.len(), 7);
    let mut reversed = urls.clone();
    reversed.reverse();
    assert_eq!(
        output.tools,
        engine
            .synthesize_with_documents(
                &target,
                &[],
                &AuthContext::default(),
                &target.url,
                &reversed
            )
            .unwrap()
            .tools
    );
    for tool in output.tools.iter().skip(4) {
        assert!(!tool.is_mutation);
        assert_eq!(tool.execution_mode, ToolKind::DocumentReader);
        assert_eq!(
            PreparedTool::new(tool)
                .unwrap()
                .render(&json!({}))
                .unwrap()
                .url
                .as_str(),
            tool.execution.upstream_url_template
        );
    }
}
