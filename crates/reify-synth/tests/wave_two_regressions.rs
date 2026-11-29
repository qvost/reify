use reify_core::domain::{AuthContext, CapturedFrame, CompiledTool, ResourceType, Target};
use reify_synth::{SynthEngine, compiler::PreparedTool};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap};

fn frame(url: &str, response: Value) -> CapturedFrame {
    CapturedFrame {
        id: uuid::Uuid::nil(),
        url: url.parse().expect("fixture URL"),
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

fn synthesize(frames: &[CapturedFrame], auth: &AuthContext) -> Vec<CompiledTool> {
    SynthEngine
        .synthesize(
            &Target::new("https://example.com", None).expect("fixture target"),
            frames,
            auth,
        )
        .expect("valid captured contracts")
        .tools
}

#[test]
fn swagger_200_schema_remains_callable_and_validates_output() {
    let observed = frame(
        "https://example.com/swagger.json",
        json!({"swagger":"2.0","produces":["application/json"],"definitions":{
            "Pets":{"type":"object","properties":{"pets":{"type":"array","items":{"type":"string"}}},"required":["pets"]}
        },"paths":{"/pets":{"get":{"responses":{"200":{"description":"Pet list","schema":{"$ref":"#/definitions/Pets"}}}}}}}),
    );
    let tools = synthesize(&[observed], &AuthContext::default());
    assert_eq!(tools.len(), 1);
    let prepared = PreparedTool::new(&tools[0]).expect("prepared Swagger operation");
    assert_eq!(
        prepared
            .render(&json!({}))
            .expect("rendered request")
            .url
            .path(),
        "/pets"
    );
    assert!(
        prepared
            .validate_output(Some(&json!({"pets":["cat"]})))
            .is_ok()
    );
    assert!(prepared.validate_output(Some(&json!({"pets":17}))).is_err());
}

#[test]
fn description_only_200_responses_do_not_discard_operations() {
    for version in [json!({"openapi":"3.0.3"}), json!({"swagger":"2.0"})] {
        let mut document = version;
        document["paths"] =
            json!({"/pets":{"get":{"responses":{"200":{"description":"Successful response"}}}}});
        let tools = synthesize(
            &[frame("https://example.com/openapi.json", document)],
            &AuthContext::default(),
        );
        assert_eq!(tools.len(), 1);
        assert!(tools[0].definition.output_schema.is_none());
        let prepared =
            PreparedTool::new(&tools[0]).expect("prepared operation without declared output");
        assert_eq!(
            prepared
                .render(&json!({}))
                .expect("rendered request")
                .url
                .path(),
            "/pets"
        );
    }
}

#[test]
fn swagger_non_json_responses_do_not_require_json_decoding() {
    let observed = frame(
        "https://example.com/swagger.json",
        json!({"swagger":"2.0","produces":["application/json"],"paths":{"/pets":{"get":{
            "produces":["text/plain"],"responses":{"200":{"description":"Pet names","schema":{"type":"string"}}}
        }}}}),
    );
    let tools = synthesize(&[observed], &AuthContext::default());
    assert_eq!(tools.len(), 1);
    assert!(tools[0].definition.output_schema.is_none());
    assert!(
        PreparedTool::new(&tools[0])
            .expect("plain-text Swagger operation")
            .validate_output(None)
            .is_ok()
    );
}

fn get_graphql(hash: Option<&str>) -> CapturedFrame {
    let mut observed = frame("https://example.com/graphql", json!({"data":{"books":[]}}));
    let mut query = observed.url.query_pairs_mut();
    if let Some(hash) = hash {
        query.append_pair(
            "extensions",
            &json!({"persistedQuery":{"version":1,"sha256Hash":hash}}).to_string(),
        );
    } else {
        query.append_pair(
            "query",
            "query Books($term: String!) { books(term: $term) { id } }",
        );
    }
    query.append_pair("variables", &json!({"term":"captured"}).to_string());
    drop(query);
    observed
}

#[test]
fn graphql_get_variables_survive_post_conversion() {
    for hash in [
        None,
        Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
    ] {
        let tools = synthesize(&[get_graphql(hash)], &AuthContext::default());
        assert_eq!(tools.len(), 1);
        let tool = &tools[0];
        assert!(tool.is_mutation, "POST execution remains conservative");
        let prepared = PreparedTool::new(tool).expect("prepared GraphQL operation");
        let arguments = json!({"variables":{"term":"rust"}});
        let rendered = prepared
            .render(&arguments)
            .expect("rendered caller variables");
        assert_eq!(rendered.method, "POST");
        assert!(rendered.url.query().is_none());
        assert_eq!(
            rendered.body.as_ref().expect("GraphQL envelope")["variables"],
            arguments["variables"]
        );
        let tags = &tool
            .definition
            .metadata
            .as_ref()
            .expect("operation metadata")
            .tags;
        assert!(tags.iter().any(|tag| tag == "post"));
        assert!(tags.iter().any(|tag| tag == "mutation"));
        assert!(!tags.iter().any(|tag| tag == "get"));
    }
}

#[test]
fn distinct_get_persisted_hashes_produce_distinct_fixed_tools() {
    let hashes = [
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
    ];
    let captures = hashes.map(|hash| get_graphql(Some(hash)));
    let tools = synthesize(&captures, &AuthContext::default());
    assert_eq!(tools.len(), 2);
    let rendered_hashes: BTreeSet<_> = tools.iter().map(|tool| {
        let prepared = PreparedTool::new(tool).expect("prepared persisted operation");
        let arguments = json!({"variables":{"term":"rust"}});
        let rendered = prepared.render(&arguments).expect("persisted request");
        rendered.body.as_ref().expect("fixed envelope")["extensions"]["persistedQuery"]["sha256Hash"].as_str().expect("fixed hash").to_owned()
    }).collect();
    assert_eq!(
        rendered_hashes,
        hashes.into_iter().map(str::to_owned).collect()
    );
}

fn persisted_websocket(hash: &str) -> CapturedFrame {
    let mut observed = frame(
        "wss://example.com/graphql",
        json!({"data":{"bookChanged":{"id":"7"}}}),
    );
    observed.status_code = 101;
    observed.resource_type = ResourceType::WebSocket;
    observed.response_headers = HashMap::from([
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
    observed.request_body = Some(json!([
        {"type":"connection_init","payload":{"token":"captured-connection-secret"}},
        {"id":"captured-id","type":"subscribe","payload":{
            "operationName":"Changed",
            "extensions":{"persistedQuery":{"version":1,"sha256Hash":hash}},
            "variables":{"id":"captured-variable-secret"}
        }}
    ]));
    observed
}

#[test]
fn persisted_websocket_preserves_handshake_and_explicit_protocol_inputs() {
    let hash = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let tools = synthesize(&[persisted_websocket(hash)], &AuthContext::default());
    assert_eq!(tools.len(), 1);
    let tool = &tools[0];
    let prepared = PreparedTool::new(tool).expect("prepared persisted WebSocket operation");
    assert_eq!(
        tool.execution_mode,
        reify_core::domain::ToolKind::WebSocketSubscription
    );
    assert!(
        tool.is_mutation,
        "WebSocket sends remain conservatively mutating"
    );
    let tags = &tool.definition.metadata.as_ref().expect("metadata").tags;
    assert!(tags.iter().any(|tag| tag == "get"));
    assert!(tags.iter().any(|tag| tag == "mutation"));
    assert!(!tags.iter().any(|tag| tag == "post"));
    let websocket = tool
        .execution
        .websocket
        .as_ref()
        .expect("handshake context");
    assert_eq!(websocket.origin, "https://example.com");
    assert_eq!(
        websocket.subprotocol.as_deref(),
        Some("graphql-transport-ws")
    );
    assert!(
        prepared
            .render(&json!({"variables":{"id":"live"}}))
            .is_err()
    );
    let arguments = json!({"variables":{"id":"live"},"connection":{"token":"live-token"}});
    let rendered = prepared
        .render(&arguments)
        .expect("explicit persisted subscription inputs");
    assert_eq!(rendered.method, "GET");
    assert_eq!(rendered.url.as_str(), "wss://example.com/graphql");
    assert_eq!(
        rendered.body.expect("protocol messages").as_ref(),
        &json!([
            {"type":"connection_init","payload":{"token":"live-token"}},
            {"id":"reify","type":"subscribe","payload":{
                "operationName":"Changed",
                "extensions":{"persistedQuery":{"version":1,"sha256Hash":hash}},
                "variables":{"id":"live"}
            }}
        ])
    );
    assert!(
        !serde_json::to_string(tool)
            .expect("public plan")
            .contains("captured-")
    );
    prepared
        .validate_websocket_message(&json!({"data":{"bookChanged":{"id":"8"}}}))
        .expect("observed execution result schema");
}

#[test]
fn persisted_websocket_hashes_produce_distinct_fixed_tools() {
    let hashes = [
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
    ];
    let captures = hashes.map(persisted_websocket);
    let tools = synthesize(&captures, &AuthContext::default());
    assert_eq!(tools.len(), 2);
    let rendered_hashes: BTreeSet<_> = tools
        .iter()
        .map(|tool| {
            let prepared = PreparedTool::new(tool).expect("prepared persisted subscription");
            let arguments = json!({"variables":{},"connection":{}});
            let rendered = prepared.render(&arguments).expect("persisted subscription");
            rendered.body.expect("protocol messages")[1]["payload"]["extensions"]["persistedQuery"]
                ["sha256Hash"]
                .as_str()
                .expect("fixed hash")
                .to_owned()
        })
        .collect();
    assert_eq!(
        rendered_hashes,
        hashes.into_iter().map(str::to_owned).collect()
    );
}

#[test]
fn openapi_examples_exclude_private_properties_and_known_auth_values() {
    let auth = AuthContext {
        cookies: HashMap::from([("session".into(), "CookieFixture".into())]),
        custom_headers: HashMap::from([("x-api-key".into(), "HeaderFixture".into())]),
        authorization_header: Some("Bearer ShortFixture".into()),
        ..AuthContext::default()
    };
    let document = json!({"openapi":"3.0.3","paths":{"/pets":{"post":{
        "parameters":[
            {"in":"query","name":"password","schema":{"type":"string","example":"hunter2"}},
            {"in":"query","name":"q","schema":{"type":"string"},"examples":{"public":{"value":"rust"},"private":{"value":"HeaderFixture"}}}
        ],
        "requestBody":{"required":true,"content":{"application/json":{"schema":{
            "type":"object","properties":{
                "password":{"type":"string","examples":["hunter2"]},
                "credentials":{"type":"array","items":{"type":"object","properties":{"label":{"type":"string","example":"privateitem"}}}},
                "label":{"type":"string","examples":["rust","CookieFixture","ShortFixture"]}
            }
        }}}},
        "responses":{"200":{"description":"Pet","content":{"application/json":{"schema":{"type":"object","properties":{
            "password":{"type":"string","example":"responsepass"},
            "label":{"type":"string","examples":["rust","HeaderFixture"]}
        }}}}}}
    }}}});
    let tools = synthesize(
        &[frame("https://example.com/openapi.json", document)],
        &auth,
    );
    assert_eq!(tools.len(), 1);
    let tool = &tools[0];
    let encoded = serde_json::to_string(tool).expect("serialized public plan");
    for private in [
        "hunter2",
        "privateitem",
        "responsepass",
        "CookieFixture",
        "HeaderFixture",
        "ShortFixture",
    ] {
        assert!(
            !encoded.contains(private),
            "private example {private} in {encoded}"
        );
    }
    assert_eq!(
        tool.definition.input_schema["properties"]["q"]["examples"],
        json!(["rust"])
    );
    assert_eq!(
        tool.definition.input_schema["properties"]["body"]["properties"]["label"]["examples"],
        json!(["rust"])
    );
    assert_eq!(
        tool.definition
            .output_schema
            .as_ref()
            .expect("response schema")["properties"]["label"]["examples"],
        json!(["rust"])
    );
}

#[test]
fn graphql_fixed_documents_reject_known_credentials_with_redacted_errors() {
    let secret = "violet-private-fixture";
    let auth = AuthContext {
        custom_headers: HashMap::from([("x-api-key".into(), secret.into())]),
        ..AuthContext::default()
    };
    for query in [
        r#"query Search { search(apiKey: "violet-private-fixture") { id } }"#,
        r#"query Search { search(apiKey: "\u0076iolet-private-fixture") { id } }"#,
        r#"query Search($key: String = "violet-private-fixture") { search(apiKey: $key) { id } }"#,
        r#"query Search { search @context(auth: {keys: ["violet-private-fixture"]}) { id } }"#,
        r#"query Search { search { ...Private } } fragment Private on Result { item(apiKey: "violet-private-fixture") }"#,
    ] {
        let mut observed = frame("https://example.com/graphql", json!({"data":{"search":[]}}));
        observed.method = "POST".into();
        observed.request_body = Some(json!({"query":query,"operationName":"Search"}));
        let result = SynthEngine.synthesize(
            &Target::new("https://example.com", None).expect("fixture target"),
            &[observed],
            &auth,
        );
        let error = match result {
            Err(error) => error.to_string(),
            Ok(_) => panic!("known credential must not become fixed query data"),
        };
        assert!(!error.contains(secret));
        assert!(!error.contains("search(apiKey"));
    }
}

#[test]
fn graphql_explicit_credential_variables_remain_caller_inputs() {
    let secret = "violet-private-fixture";
    let auth = AuthContext {
        custom_headers: HashMap::from([("x-api-key".into(), secret.into())]),
        ..AuthContext::default()
    };
    let mut observed = frame("https://example.com/graphql", json!({"data":{"search":[]}}));
    observed.method = "POST".into();
    observed.request_body = Some(json!({
        "query":"query Search($apiKey: String!) { search(apiKey: $apiKey) { id } }",
        "variables":{"apiKey":secret}
    }));
    let tools = synthesize(&[observed], &auth);
    assert_eq!(tools.len(), 1);
    assert!(
        !serde_json::to_string(&tools)
            .expect("public plans")
            .contains(secret)
    );
    let prepared = PreparedTool::new(&tools[0]).expect("prepared explicit inputs");
    let arguments = json!({"variables":{"apiKey":"caller-credential"}});
    let rendered = prepared
        .render(&arguments)
        .expect("caller credential variables");
    assert_eq!(
        rendered.body.expect("GraphQL envelope")["variables"]["apiKey"],
        "caller-credential"
    );
}

#[test]
fn graphql_persisted_queries_drop_unvalidated_extension_siblings() {
    let hash = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let mut post = frame("https://example.com/graphql", json!({"data":{"search":[]}}));
    post.method = "POST".into();
    post.request_body = Some(
        json!({"operationName":"Search","extensions":{"persistedQuery":{
        "version":1,"sha256Hash":hash,"authorization":"violet-private-fixture",
        "unknown":{"credential":"hidden-extension-fixture"}
    }},"variables":{}}),
    );
    let mut get = get_graphql(Some(hash));
    get.url.query_pairs_mut().clear().append_pair(
        "extensions",
        &post.request_body.as_ref().expect("request envelope")["extensions"].to_string(),
    );
    let mut websocket = persisted_websocket(hash);
    websocket.request_body.as_mut().expect("protocol messages")[1]["payload"]["extensions"] =
        post.request_body.as_ref().expect("request envelope")["extensions"].clone();
    for observed in [post, get, websocket] {
        let tools = synthesize(&[observed], &AuthContext::default());
        assert_eq!(tools.len(), 1);
        let plan = serde_json::to_string(&tools).expect("public plans");
        assert!(!plan.contains("violet-private-fixture"));
        assert!(!plan.contains("hidden-extension-fixture"));
        let prepared = PreparedTool::new(&tools[0]).expect("prepared persisted query");
        let arguments =
            if tools[0].execution_mode == reify_core::domain::ToolKind::WebSocketSubscription {
                json!({"variables":{},"connection":{}})
            } else {
                json!({"variables":{}})
            };
        let rendered = prepared
            .render(&arguments)
            .expect("explicit operation inputs");
        let body = rendered.body.expect("persisted envelope");
        let persisted = if body.is_array() {
            &body[1]["payload"]["extensions"]["persistedQuery"]
        } else {
            &body["extensions"]["persistedQuery"]
        };
        assert_eq!(persisted, &json!({"version":1,"sha256Hash":hash}));
    }
}

#[test]
fn graphql_persisted_operation_names_reject_known_credentials() {
    let secret = "VioletPrivateFixture";
    let auth = AuthContext {
        custom_headers: HashMap::from([("x-api-key".into(), secret.into())]),
        ..AuthContext::default()
    };
    let mut observed = get_graphql(Some(
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    ));
    observed
        .url
        .query_pairs_mut()
        .append_pair("operationName", secret);
    let result = SynthEngine.synthesize(
        &Target::new("https://example.com", None).expect("fixture target"),
        &[observed],
        &auth,
    );
    let error = match result {
        Err(error) => error.to_string(),
        Ok(_) => panic!("known credential must not become a fixed persisted operation name"),
    };
    assert!(!error.contains(secret));
}
