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
