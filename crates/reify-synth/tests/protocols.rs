use reify_core::domain::{AuthContext, CapturedFrame, ResourceType, Target, ToolKind};
use reify_synth::{
    SynthEngine,
    compiler::{PreparedTool, render},
};
use serde_json::{Value, json};
use std::collections::HashMap;
fn frame(body: Value, response: Option<Value>) -> CapturedFrame {
    CapturedFrame {
        id: uuid::Uuid::new_v4(),
        url: "https://example.com/graphql".parse().unwrap(),
        method: "POST".into(),
        request_headers: HashMap::from([("content-type".into(), "application/json".into())]),
        request_body: Some(body),
        status_code: 200,
        response_headers: HashMap::from([("content-type".into(), "application/json".into())]),
        response_body: response,
        timestamp: chrono::Utc::now(),
        resource_type: ResourceType::Fetch,
    }
}
fn introspection() -> CapturedFrame {
    frame(
        json!({"query":"query IntrospectionQuery { __schema { types { name } } }","operationName":"IntrospectionQuery"}),
        Some(
            serde_json::from_str(include_str!(
                "../../../tests/fixtures/graphql-introspection.json"
            ))
            .unwrap(),
        ),
    )
}
fn tools(
    frames: &[CapturedFrame],
    goal: Option<&str>,
) -> Result<Vec<reify_core::domain::CompiledTool>, reify_core::ReifyError> {
    SynthEngine::new()
        .synthesize(
            &Target::new("https://example.com", goal.map(String::from)).unwrap(),
            frames,
            &AuthContext::default(),
        )
        .map(|out| out.tools)
}
#[test]
fn introspection_generates_typed_queries_mutations_enums_recursive_inputs_and_outputs() {
    let tools = tools(&[introspection()], Some("search books")).unwrap();
    let tool = tools
        .iter()
        .find(|t| t.definition.name == "reify_query_search_books")
        .unwrap();
    assert!(tool.is_mutation); // POST remains conservative, including GraphQL queries.
    assert!(
        tool.definition
            .metadata
            .as_ref()
            .unwrap()
            .tags
            .contains(&"graphql_query".into())
    );
    let valid = json!({"variables":{"filter":{"query":"rust","statuses":["PUBLISHED"],"and":[{"query":"async"}]}}});
    let rendered = render(tool, &valid).unwrap();
    assert_eq!(
        rendered.body.as_ref().unwrap()["variables"],
        valid["variables"]
    );
    assert!(
        rendered.body.unwrap()["query"]
            .as_str()
            .unwrap()
            .contains("searchBooks(filter: $filter")
    );
    for invalid in [
        json!({"variables":{}}),
        json!({"variables":{"filter":null}}),
        json!({"variables":{"filter":{"query":1}}}),
        json!({"variables":{"filter":{"query":"x","statuses":["INVALID"]}}}),
        json!({"variables":{"filter":{"query":"x"},"limit":2147483648i64}}),
        json!({"variables":{"filter":{"query":"x"},"extra":true}}),
    ] {
        assert!(render(tool, &invalid).is_err(), "{invalid}");
    }
    let out = tool.definition.output_schema.as_ref().unwrap();
    let validator = jsonschema::validator_for(out).unwrap();
    assert!(validator.is_valid(&json!({"data":{"searchBooks":[{"id":"7","title":"Rust","price":null,"status":"PUBLISHED"}]}})));
    assert!(
        !validator.is_valid(
            &json!({"data":{"searchBooks":[{"id":"7","title":99,"status":"PUBLISHED"}]}})
        )
    );
    let mutations = tools_from_schema_mutations();
    assert!(mutations.iter().any(|tool| {
        tool.definition
            .metadata
            .as_ref()
            .unwrap()
            .tags
            .contains(&"graphql_mutation".into())
            && tool.is_mutation
    }));
}

#[test]
fn observed_graphql_root_fields_replace_duplicate_introspection_tools() {
    let observed_query = frame(
        json!({
            "query":"query SearchBooks($filter: SearchFilter!) { searchBooks(filter: $filter) { id title status } }",
            "operationName":"SearchBooks",
            "variables":{"filter":{"query":"captured"}}
        }),
        Some(json!({"data":{"searchBooks":[]}})),
    );
    let observed_mutation = frame(
        json!({
            "query":"mutation RenameBook($id: ID!, $title: String!) { renameBook(id: $id, title: $title) { id title } }",
            "operationName":"RenameBook",
            "variables":{"id":"captured","title":"captured"}
        }),
        Some(json!({"data":{"renameBook":{"id":"7","title":"Book"}}})),
    );
    let catalog = tools(&[introspection(), observed_query, observed_mutation], None).unwrap();

    assert_eq!(
        catalog.len(),
        2,
        "{:#?}",
        catalog
            .iter()
            .map(|t| &t.definition.name)
            .collect::<Vec<_>>()
    );
    assert!(
        catalog
            .iter()
            .any(|tool| tool.definition.name == "search_books")
    );
    assert!(
        catalog
            .iter()
            .any(|tool| tool.definition.name == "rename_book")
    );
    assert!(catalog.iter().all(|tool| {
        !tool.definition.name.starts_with("reify_")
            && tool
                .definition
                .output_schema
                .as_ref()
                .is_some_and(|schema| {
                    schema.to_string().contains("searchBooks")
                        || schema.to_string().contains("renameBook")
                })
    }));
}
fn tools_from_schema_mutations() -> Vec<reify_core::domain::CompiledTool> {
    tools(&[introspection()], Some("rename book")).unwrap()
}
#[test]
fn operation_selection_defaults_and_subscription_variables_are_typed() {
    let frame = frame(
        json!({"query":"query Other { books { id } } subscription Changes($id: ID!, $limit: Int = 10, $tags: [String!]!) { bookChanged(id: $id) { id } }","operationName":"Changes","variables":{"id":"captured-secret","tags":["secret"]}}),
        Some(json!({"data":{"bookChanged":{"id":"7"}}})),
    );
    let tool = tools(&[frame], None).unwrap().remove(0);
    assert_eq!(tool.execution_mode, ToolKind::StreamSubscription);
    let request = render(&tool, &json!({"variables":{"id":"live","tags":[]}})).unwrap();
    assert_eq!(request.body.unwrap()["operationName"], "Changes");
    assert!(render(&tool, &json!({"variables":{"id":"x","tags":[null]}})).is_err());
    assert!(
        !tool
            .definition
            .to_mcp_value()
            .unwrap()
            .to_string()
            .contains("captured-secret")
    );
}
#[test]
fn get_graphql_parameters_are_fixed_and_variable_json_is_not_stringified() {
    let mut frame = frame(json!(null), Some(json!({"data":{"book":{"id":"7"}}})));
    frame.method = "GET".into();
    frame.request_body = None;
    frame
        .url
        .query_pairs_mut()
        .append_pair("query", "query Book($id: ID!) { book(id: $id) { id } }")
        .append_pair("variables", "{\"id\":\"captured\"}")
        .append_pair("operationName", "Book");
    let tool = tools(&[frame], None).unwrap().remove(0);
    assert!(tool.execution.query_param_mappings.is_empty());
    assert_eq!(
        tool.definition.to_mcp_value().unwrap()["annotations"]["readOnlyHint"],
        false
    );
    assert!(tool.definition.description.contains("using POST "));
    let rendered = render(&tool, &json!({"variables":{"id":42}})).unwrap();
    assert_eq!(rendered.method, "POST");
    assert!(rendered.url.query().is_none());
    assert_eq!(rendered.body.unwrap()["variables"]["id"], 42);
}
#[test]
fn introspection_requires_observed_sse_before_advertising_subscription_root() {
    assert!(
        !tools(&[introspection()], Some("book changed"))
            .unwrap()
            .iter()
            .any(|tool| tool.execution_mode == ToolKind::StreamSubscription)
    );
    let mut stream = frame(
        json!({"query":"subscription Changes($id:ID!) { bookChanged(id:$id) { id } }","operationName":"Changes","variables":{"id":"captured"}}),
        None,
    );
    stream
        .response_headers
        .insert("x-reify-stream".into(), "sse".into());
    let tools = tools(&[introspection(), stream], Some("book changed")).unwrap();
    assert!(tools.iter().any(|tool| tool.definition.name == "changes"
        && tool.execution_mode == ToolKind::StreamSubscription));
}
#[test]
fn malformed_ambiguous_and_hostile_documents_are_rejected_without_panics() {
    for body in [
        json!({"query":"query A { a } query B { b }"}),
        json!({"query":"query A { a }","operationName":"Missing"}),
        json!({"query":"query A($x:Int!,$x:String) { a }"}),
        json!({"query":"query {"}),
        json!({"query":"query ".repeat(12000)}),
    ] {
        assert!(tools(&[frame(body, None)], None).is_err());
    }
    let nested = format!("query {{ {} id {} }}", "a {".repeat(100), "}".repeat(100));
    assert!(tools(&[frame(json!({"query":nested}), None)], None).is_err());
    let mut hostile = introspection();
    hostile.url = "https://evil.example/graphql".parse().unwrap();
    hostile.response_body = Some(json!({"data":{"__schema":{"types":false}}}));
    assert!(tools(&[hostile], None).is_ok());
}
#[test]
fn graphql_websocket_operations_cluster_separately_and_do_not_publish_protocol_secrets() {
    let make = |name: &str| {
        let mut f = frame(
            json!([{"type":"connection_init","payload":{"token":"init-secret"}},{"type":"subscribe","id":"captured-id","payload":{"operationName":name,"query":format!("subscription {name}($id:ID!) {{ bookChanged(id:$id) {{ id }} }}"),"variables":{"id":"captured-secret"}}}]),
            Some(json!({"data":{"bookChanged":{"id":"7"}}})),
        );
        f.url = "wss://example.com/graphql".parse().unwrap();
        f.method = "GET".into();
        f.status_code = 101;
        f.resource_type = ResourceType::WebSocket;
        f.response_headers = HashMap::from([
            ("x-reify-stream".into(), "websocket".into()),
            (
                "x-reify-websocket-origin".into(),
                "https://example.com".into(),
            ),
            (
                "sec-websocket-protocol".into(),
                "graphql-transport-ws".into(),
            ),
        ]);
        f
    };
    let frames = [make("First"), make("Second")];
    let tools = tools(&frames, None).unwrap();
    assert_eq!(tools.len(), 2);
    for tool in tools {
        let rendered = render(&tool, &json!({"variables":{"id":"live"},"connection":{}})).unwrap();
        let body = rendered.body.unwrap();
        assert_eq!(body[1]["id"], "reify");
        assert_eq!(body[1]["payload"]["variables"]["id"], "live");
        assert!(!body.to_string().contains("secret"));
        let _ = PreparedTool::new(&tool).unwrap();
    }
}

#[test]
fn introspection_discovery_is_order_independent_and_conflicting_versions_fail_closed() {
    let first = introspection();
    let mut duplicate = first.clone();
    duplicate.id = uuid::Uuid::new_v4();
    let other = frame(
        json!({"query":"query Catalog($limit:Int!) { books(limit:$limit) { id } }","operationName":"Catalog"}),
        Some(json!({"data":{"books":[]}})),
    );
    let a = tools(&[first.clone(), other.clone(), duplicate.clone()], None).unwrap();
    let b = tools(&[duplicate.clone(), other, first.clone()], None).unwrap();
    assert_eq!(a, b);
    duplicate.response_body.as_mut().unwrap()["data"]["__schema"]["types"][0]["fields"][0]["name"] =
        json!("changed");
    assert!(tools(&[first.clone(), duplicate.clone()], None).is_err());
    assert!(tools(&[duplicate, first], None).is_err());
}
#[test]
fn introspection_enriches_observed_and_discovered_graphql_websocket_subscriptions() {
    let mut ws = frame(
        json!([{"type":"connection_init"},{"id":"captured","type":"subscribe","payload":{"query":"subscription Changed($id:ID!) { bookChanged(id:$id) { id title status } }","operationName":"Changed"}}]),
        Some(json!({"data":{"bookChanged":{"id":"7","title":"T","status":"DRAFT"}}})),
    );
    ws.url = "wss://example.com/graphql".parse().unwrap();
    ws.method = "GET".into();
    ws.status_code = 101;
    ws.resource_type = ResourceType::WebSocket;
    ws.response_headers = HashMap::from([
        ("x-reify-stream".into(), "websocket".into()),
        (
            "x-reify-websocket-origin".into(),
            "https://example.com".into(),
        ),
        (
            "sec-websocket-protocol".into(),
            "graphql-transport-ws".into(),
        ),
    ]);
    let catalog = tools(&[introspection(), ws], Some("book changed")).unwrap();
    let generated = catalog
        .iter()
        .find(|tool| tool.definition.name == "changed")
        .unwrap();
    assert_eq!(generated.execution_mode, ToolKind::WebSocketSubscription);
    let prepared = PreparedTool::new(generated).unwrap();
    assert!(
        prepared
            .validate_websocket_message(
                &json!({"data":{"bookChanged":{"id":"7","title":"T","status":"INVALID"}}})
            )
            .is_err()
    );
    prepared
        .validate_websocket_message(
            &json!({"data":{"bookChanged":{"id":"7","title":"T","status":"PUBLISHED"}}}),
        )
        .unwrap();
}

#[test]
fn graphql_sse_output_schema_wraps_all_observed_execution_results() {
    let mut first = frame(
        json!({"query":"subscription Changed { bookChanged { id title } }"}),
        Some(json!({"data":{"bookChanged":{"id":"7","title":"First"}}})),
    );
    first
        .response_headers
        .insert("x-reify-stream".into(), "sse".into());
    let mut second = first.clone();
    second.response_body =
        Some(json!({"messages":[{"data":{"bookChanged":{"id":"8","title":null}}}]}));
    let output = tools(&[first, second], None).unwrap();
    let schema = output[0].definition.output_schema.as_ref().unwrap();
    let validator = jsonschema::validator_for(schema).unwrap();
    assert!(validator.is_valid(&json!({"messages":[{"data":{"bookChanged":{"id":"9","title":"Live"}}},{"data":{"bookChanged":{"id":"10","title":null}}}]})));
    assert!(
        !validator.is_valid(&json!({"data":{"bookChanged":{"id":"7","title":"Wrong envelope"}}}))
    );
}
