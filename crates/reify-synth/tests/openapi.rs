use reify_core::{
    ReifyError,
    domain::{
        AuthContext, BodyEncoding, CapturedFrame, CompiledTool, ResourceType, Target, ToolKind,
    },
};
use reify_synth::{SynthEngine, compiler::render};
use serde_json::{Value, json};
use std::collections::HashMap;

fn frame(url: &str, method: &str, response: Value) -> CapturedFrame {
    CapturedFrame {
        id: uuid::Uuid::new_v4(),
        url: url.parse().unwrap(),
        method: method.into(),
        request_headers: HashMap::new(),
        request_body: None,
        status_code: 200,
        response_headers: HashMap::from([("content-type".into(), "application/json".into())]),
        response_body: Some(response),
        timestamp: chrono::Utc::now(),
        resource_type: ResourceType::Fetch,
    }
}
fn spec(document: Value) -> CapturedFrame {
    frame("https://example.com/openapi.json", "GET", document)
}
fn tools(frames: &[CapturedFrame], goal: Option<&str>) -> Result<Vec<CompiledTool>, ReifyError> {
    SynthEngine
        .synthesize(
            &Target::new("https://example.com", goal.map(str::to_owned)).unwrap(),
            frames,
            &AuthContext::default(),
        )
        .map(|output| output.tools)
}
fn rest(tools: &[CompiledTool]) -> Vec<&CompiledTool> {
    tools
        .iter()
        .filter(|tool| tool.execution_mode == ToolKind::WireRpc)
        .collect()
}
fn body_spec(schema: Value) -> Value {
    json!({"openapi":"3.0.3","paths":{"/pets":{"post":{"requestBody":{
        "required":true,"content":{"application/json":{"schema":schema}}
    }}}}})
}

#[test]
fn openapi_generates_five_methods_with_typed_path_query_and_json_body_inputs() {
    let schema = json!({"type":"object","properties":{"name":{"type":"string","minLength":1},
        "age":{"type":"integer","minimum":0}},"required":["name"],"additionalProperties":false});
    let mut document = json!({"openapi":"3.0.3","servers":[{"url":"/api/v1"}],"paths":{}});
    for method in ["get", "post", "put", "patch", "delete"] {
        let mut operation = json!({"parameters":[
            {"in":"query","name":"pageSize","schema":{"type":"integer","minimum":1,"maximum":100}},
            {"in":"query","name":"mode","required":true,"schema":{"type":"string","enum":["brief","full"]}},
            {"in":"query","name":"tags","schema":{"type":"array","items":{"type":"string"}}}
        ]});
        if ["post", "put", "patch"].contains(&method) {
            operation["requestBody"] =
                json!({"required":true,"content":{"application/json":{"schema":schema}}});
        }
        document["paths"]["/pets/{petId}"][method] = operation;
    }
    document["paths"]["/pets/{petId}"]["parameters"] = json!([
        {"in":"path","name":"petId","required":true,"schema":{"type":"integer","minimum":1}}
    ]);
    let catalog = tools(&[spec(document)], None).unwrap();
    assert_eq!(rest(&catalog).len(), 5);
    for tool in rest(&catalog) {
        let method = tool.execution.http_method.as_str();
        assert_eq!(tool.is_mutation, method != "GET");
        assert_eq!(
            tool.execution.upstream_url_template,
            "https://example.com/api/v1/pets/{pet_id}"
        );
        assert!(tool.execution.path_parameter_defaults.is_empty());
        assert_eq!(
            tool.definition.input_schema["properties"]["pet_id"]["type"],
            "integer"
        );
        let mut arguments = json!({"pet_id":7,"mode":"full","page_size":3,"tags":["cat","dog"]});
        if ["POST", "PUT", "PATCH"].contains(&method) {
            arguments["body"] = json!({"name":"Pip","age":2});
        }
        let request = render(tool, &arguments).unwrap();
        assert_eq!(request.method, method);
        assert_eq!(request.url.path(), "/api/v1/pets/7");
        assert_eq!(
            request
                .url
                .query_pairs()
                .filter(|(k, _)| k == "tags")
                .count(),
            2
        );
        assert_eq!(
            request
                .url
                .query_pairs()
                .find(|(k, _)| k == "pageSize")
                .unwrap()
                .1,
            "3"
        );
        assert_eq!(request.body, arguments.get("body").cloned());
        for (key, value) in [
            ("pet_id", json!("7")),
            ("mode", json!("invalid")),
            ("page_size", json!(101)),
        ] {
            let mut invalid = arguments.clone();
            invalid[key] = value;
            assert!(render(tool, &invalid).is_err());
        }
        let mut omitted = arguments.clone();
        omitted.as_object_mut().unwrap().remove("page_size");
        omitted.as_object_mut().unwrap().remove("tags");
        assert!(render(tool, &omitted).is_ok());
        omitted.as_object_mut().unwrap().remove("mode");
        assert!(render(tool, &omitted).is_err());
        if arguments.get("body").is_some() {
            arguments["body"] = json!({"age":-1});
            assert!(render(tool, &arguments).is_err());
        }
        let tags = &tool.definition.metadata.as_ref().unwrap().tags;
        assert!(tags.contains(&"openapi".into()));
        assert!(!tags.contains(&"observed".into()));
    }
}

#[test]
fn required_query_arrays_reject_empty_values_before_request_rendering() {
    let document = json!({"openapi":"3.0.3","paths":{"/pets":{"get":{"parameters":[
        {"in":"query","name":"tags","required":true,"schema":{"type":"array","items":{"type":"string"}}},
        {"in":"query","name":"optional","schema":{"type":"array","items":{"type":"string"}}}
    ]}}}});
    let catalog = tools(&[spec(document)], None).unwrap();
    let tool = rest(&catalog)[0];

    assert_eq!(
        tool.definition.input_schema["properties"]["tags"]["minItems"],
        1
    );
    assert!(render(tool, &json!({"tags":[]})).is_err());
    assert!(render(tool, &json!({"tags":["dog"],"optional":[]})).is_ok());

    let request = render(tool, &json!({"tags":["dog"]})).unwrap();
    assert_eq!(
        request
            .url
            .query_pairs()
            .find(|(key, _)| key == "tags")
            .unwrap()
            .1,
        "dog"
    );

    let float_min = json!({"openapi":"3.0.3","paths":{"/pets":{"get":{"parameters":[
        {"in":"query","name":"tags","required":true,"schema":{"type":"array","minItems":2.0,"items":{"type":"string"}}}
    ]}}}});
    let float_catalog = tools(&[spec(float_min)], None).unwrap();
    assert_eq!(
        rest(&float_catalog)[0].definition.input_schema["properties"]["tags"]["minItems"],
        json!(2.0)
    );
}

#[test]
fn swagger_uses_base_path_body_definitions_and_parameter_overrides() {
    let document = json!({"swagger":"2.0","host":"example.com","schemes":["https"],"basePath":"/v2",
        "consumes":["application/json"],"definitions":{"Pet":{"type":"object",
            "properties":{"name":{"type":"string"},"weight":{"type":"number","minimum":0,"exclusiveMinimum":true}},
            "required":["name"],"additionalProperties":false}},
        "paths":{"/pets/{id}":{"parameters":[{"in":"path","name":"id","required":true,"type":"string"},
            {"in":"query","name":"limit","required":true,"type":"string"}],
            "put":{"parameters":[{"in":"query","name":"limit","type":"integer","minimum":1},
                {"in":"query","name":"tag","type":"array","items":{"type":"string"},"collectionFormat":"multi"},
                {"in":"body","name":"pet","required":true,"schema":{"$ref":"#/definitions/Pet"}}]}}}});
    let catalog = tools(&[spec(document)], None).unwrap();
    assert_eq!(rest(&catalog).len(), 1);
    let tool = &catalog[0];
    let args = json!({"id":"fluffy","limit":2,"tag":["a","b"],"body":{"name":"Pip","weight":0.1}});
    let request = render(tool, &args).unwrap();
    assert_eq!(request.url.path(), "/v2/pets/fluffy");
    assert_eq!(request.body, Some(args["body"].clone()));
    assert!(!tool.definition.input_schema.to_string().contains("$ref"));
    assert!(render(tool, &json!({"id":"fluffy","body":{"name":"Pip"}})).is_ok());
    assert!(render(tool, &json!({"id":"x","body":{"name":"Pip","weight":0}})).is_err());
}

#[test]
fn local_refs_inline_nested_arrays_composition_escaped_names_and_nullable_schemas() {
    let mut document = body_spec(json!({"$ref":"#/components/schemas/Pet~1Input~0"}));
    document["components"] = json!({"schemas":{
        "Pet/Input~":{"allOf":[{"$ref":"#/components/schemas/Named"}],
            "type":"object","properties":{"friends":{"type":"array","items":{"$ref":"#/components/schemas/Named"}},
                "nickname":{"type":"string","nullable":true}},"required":["friends"],
            "default":{"name":"never-default"},"example":{"name":"never-example"}},
        "Named":{"type":"object","properties":{"name":{"type":"string","enum":["Pip","Pop"]}},"required":["name"]}
    }});
    let catalog = tools(&[spec(document)], None).unwrap();
    let tool = &catalog[0];
    let args = json!({"body":{"name":"Pip","friends":[{"name":"Pop"}],"nickname":null}});
    assert!(render(tool, &args).is_ok());
    assert!(render(tool, &json!({"body":{"name":"Pip","friends":[{"name":3}]}})).is_err());
    assert!(render(tool, &json!({"body":{"friends":[]}})).is_err());
    let schema = tool.definition.input_schema.to_string();
    for forbidden in ["$ref", "never-default", "never-example"] {
        assert!(!schema.contains(forbidden));
    }
}

#[test]
fn observed_path_templates_deduplicate_without_changing_observed_form_or_body_schemas() {
    let document = json!({"openapi":"3.1.0","paths":{"/pets/{differentName}":{
        "get":{"parameters":[{"in":"query","name":"specOnly","schema":{"type":"integer"}}]},
        "patch":{"requestBody":{"required":true,"content":{"application/json":{"schema":{"type":"string"}}}}},
        "delete":{}
    }}});
    for id in [
        "42",
        "550e8400-e29b-41d4-a716-446655440000",
        "0123456789abcdef",
        "2026-11-28",
        "fluffy-cat",
    ] {
        let mut get = frame(
            &format!("https://example.com/pets/{id}?kind=cat"),
            "GET",
            json!({"name":"Pip"}),
        );
        get.response_headers.insert(
            "x-reify-form-controls".into(),
            json!([
                {"name":"kind","kind":"enum","required":true,"values":["cat","dog"]}
            ])
            .to_string(),
        );
        let mut patch = frame(
            &format!("https://example.com/pets/{id}"),
            "PATCH",
            json!({"ok":true}),
        );
        patch.request_headers.insert(
            "content-type".into(),
            "application/x-www-form-urlencoded".into(),
        );
        patch.request_body = Some(json!({"name":"observed-only-value"}));
        let originals = tools(&[get.clone(), patch.clone()], None).unwrap();
        let catalog = tools(&[spec(document.clone()), get, patch], None).unwrap();
        assert_eq!(rest(&catalog).len(), 3);
        for original in originals {
            assert!(catalog.contains(&original), "{id}");
        }
        assert_eq!(
            catalog
                .iter()
                .filter(|t| t.execution.body_encoding == BodyEncoding::FormUrlEncoded)
                .count(),
            1
        );
        assert_eq!(
            catalog
                .iter()
                .filter(|t| t
                    .definition
                    .metadata
                    .as_ref()
                    .unwrap()
                    .tags
                    .contains(&"openapi".into()))
                .count(),
            1
        );
        assert!(
            !serde_json::to_string(&catalog)
                .unwrap()
                .contains("observed-only-value")
        );
    }
}

#[test]
fn coverage_keeps_methods_origins_and_trailing_slashes_separate() {
    let document = json!({"openapi":"3.0.0","paths":{"/pets/{id}":{"get":{},"delete":{}},"/pets/{id}/":{"get":{}}}});
    for origin in [
        "https://example.com:444",
        "http://example.com",
        "https://child.example.com",
    ] {
        let observed = frame(&format!("{origin}/pets/7"), "GET", json!({}));
        let catalog = tools(&[spec(document.clone()), observed], None).unwrap();
        assert_eq!(
            catalog
                .iter()
                .filter(|t| t
                    .execution
                    .upstream_url_template
                    .starts_with("https://example.com/"))
                .count(),
            3
        );
    }
    let observed = frame("https://example.com/pets/7", "GET", json!({}));
    let catalog = tools(&[spec(document), observed], None).unwrap();
    assert_eq!(rest(&catalog).len(), 3);
}

#[test]
fn only_successful_non_ssr_same_origin_non_secret_specs_discover_operations() {
    let source = spec(json!({"openapi":"3.0.0","paths":{"/pets":{"get":{}}}}));
    for url in [
        "https://example.com:444/openapi.json",
        "http://example.com/openapi.json",
        "https://child.example.com/openapi.json",
        "https://other.test/openapi.json",
        "https://user:password@example.com/openapi.json",
        "https://example.com/openapi.json?token=secret",
        "https://example.com/openapi.json#secret",
    ] {
        let mut rejected = source.clone();
        rejected.url = url.parse().unwrap();
        assert!(rest(&tools(&[rejected], None).unwrap()).is_empty(), "{url}");
    }
    for status in [199, 300, 404, 500] {
        let mut rejected = source.clone();
        rejected.status_code = status;
        assert!(rest(&tools(&[rejected], None).unwrap()).is_empty());
    }
    let mut ssr = source.clone();
    ssr.response_headers
        .insert("X-Reify-Ssr-State".into(), "1".into());
    assert!(rest(&tools(&[ssr], None).unwrap()).is_empty());
    let mut accepted = source;
    accepted.status_code = 299;
    assert_eq!(rest(&tools(&[accepted], None).unwrap()).len(), 1);
}

#[test]
fn servers_resolve_relative_paths_and_operation_overrides_without_cross_origin_fallback() {
    let mut document =
        json!({"openapi":"3.0.3","servers":[{"url":"./api"}],"paths":{"/pets":{"get":{}}}});
    let mut source = spec(document.clone());
    source.url.set_path("/docs/openapi.json");
    assert_eq!(
        tools(&[source], None).unwrap()[0]
            .execution
            .upstream_url_template,
        "https://example.com/docs/api/pets"
    );
    for server in [
        "https://evil.test/api",
        "https://example.com:444/api",
        "http://example.com/api",
        "https://user:secret@example.com/api",
        "/api?token=secret",
        "/api#secret",
        "https://{host}/api",
    ] {
        document["servers"] = json!([{"url":server}]);
        assert!(
            rest(&tools(&[spec(document.clone())], None).unwrap()).is_empty(),
            "{server}"
        );
    }
    document["paths"]["/pets"]["servers"] = json!([{"url":"/path"}]);
    assert_eq!(
        tools(&[spec(document.clone())], None).unwrap()[0]
            .execution
            .upstream_url_template,
        "https://example.com/path/pets"
    );
    document["paths"]["/pets"]["get"]["servers"] = json!([{"url":"/operation"}]);
    assert_eq!(
        tools(&[spec(document)], None).unwrap()[0]
            .execution
            .upstream_url_template,
        "https://example.com/operation/pets"
    );
    for (key, value) in [("host", json!("evil.test")), ("schemes", json!(["http"]))] {
        let mut swagger = json!({"swagger":"2.0","paths":{"/pets":{"get":{}}}});
        swagger[key] = value;
        assert!(rest(&tools(&[spec(swagger)], None).unwrap()).is_empty());
    }
}

#[test]
fn duplicate_specs_are_order_independent_and_conflicting_same_url_specs_fail_closed() {
    let first = spec(json!({"openapi":"3.0.0","paths":{"/pets/{id}":{"get":{}}}}));
    let mut duplicate = first.clone();
    duplicate.id = uuid::Uuid::new_v4();
    duplicate.url.set_path("/swagger.json");
    let observed = frame("https://example.com/other", "GET", json!({"ok":true}));
    assert_eq!(
        tools(&[first.clone(), duplicate.clone(), observed.clone()], None).unwrap(),
        tools(&[observed, duplicate, first.clone()], None).unwrap()
    );
    let mut conflict = first.clone();
    conflict.response_body.as_mut().unwrap()["paths"]["/pets/{id}"]["delete"] = json!({});
    assert!(tools(&[first.clone(), conflict.clone()], None).is_err());
    assert!(tools(&[conflict, first], None).is_err());
}

#[test]
fn malformed_and_cyclic_used_schemas_are_rejected() {
    for document in [
        json!({"openapi":"2.0","paths":{}}),
        json!({"openapi":"3.invalid","paths":{}}),
        json!({"openapi":"3.0.0","paths":{"/pets/%2e%2e/other":{"get":{}}}}),
        json!({"swagger":"3.0","paths":{}}),
        json!({"openapi":"3.0.0","paths":[]}),
        json!({"openapi":"3.0.0"}),
        json!({"openapi":"3.0.0","paths":{"/pets":{"get":null}}}),
        json!({"openapi":"3.0.0","paths":{"//evil.test/pets":{"get":{}}}}),
    ] {
        assert!(tools(&[spec(document)], None).is_err());
    }
    for schema in [
        json!({"$ref":"https://evil.test/schema.json"}),
        json!({"$ref":"#/components/schemas/missing"}),
        json!({"$ref":7}),
        json!({"type":"invalid"}),
        json!({"properties":[]}),
        json!({"required":true}),
    ] {
        assert!(tools(&[spec(body_spec(schema))], None).is_err());
    }
    for (a, b) in [
        (
            json!({"$ref":"#/components/schemas/A"}),
            json!({"type":"string"}),
        ),
        (
            json!({"type":"object","properties":{"b":{"$ref":"#/components/schemas/B"}}}),
            json!({"type":"array","items":{"$ref":"#/components/schemas/A"}}),
        ),
    ] {
        let mut document = body_spec(json!({"$ref":"#/components/schemas/A"}));
        document["components"] = json!({"schemas":{"A":a,"B":b}});
        assert!(tools(&[spec(document)], None).is_err());
    }
}

#[test]
fn spec_tree_reference_depth_expansion_and_parameter_counts_are_bounded() {
    let mut oversized = body_spec(json!({"type":"string"}));
    oversized["description"] = json!("x".repeat(1024 * 1024));
    assert!(tools(&[spec(oversized)], None).is_err());
    for count in [16, 17] {
        let mut document = body_spec(json!({"$ref":"#/components/schemas/T0"}));
        for i in 0..count {
            document["components"]["schemas"][format!("T{i}")] = if i + 1 == count {
                json!({"type":"string"})
            } else {
                json!({"$ref":format!("#/components/schemas/T{}", i + 1)})
            };
        }
        assert_eq!(tools(&[spec(document)], None).is_ok(), count == 16);
    }
    let mut document = body_spec(json!({"$ref":"#/components/schemas/T0"}));
    for i in 0..14 {
        document["components"]["schemas"][format!("T{i}")] = if i == 13 {
            json!({"type":"string"})
        } else {
            json!({"type":"object","properties":{"left":{"$ref":format!("#/components/schemas/T{}", i + 1)},
            "right":{"$ref":format!("#/components/schemas/T{}", i + 1)}}})
        };
    }
    assert!(tools(&[spec(document)], None).is_err());
    let params: Vec<_> = (0..129)
        .map(|i| json!({"in":"query","name":format!("p{i}"),"schema":{"type":"string"}}))
        .collect();
    assert!(
        tools(
            &[spec(
                json!({"openapi":"3.0.0","paths":{"/pets":{"get":{"parameters":params}}}})
            )],
            None
        )
        .is_err()
    );
}

#[test]
fn noise_paths_do_not_consume_candidate_budget_and_raw_specs_never_become_tools() {
    let mut document = json!({"openapi":"3.0.0","paths":{}});
    for i in 0..150 {
        document["paths"][format!("/telemetry/route{i}")] = json!({"get":{}});
    }
    document["paths"]["/pets"] = json!({"get":{}});
    assert_eq!(
        tools(&[spec(document)], None).unwrap()[0]
            .execution
            .upstream_url_template,
        "https://example.com/pets"
    );
    assert!(rest(&tools(&[spec(json!({"openapi":"3.0.0","paths":{}}))], None).unwrap()).is_empty());
    let mut document = json!({"openapi":"3.0.0","paths":{}});
    for i in 0..129 {
        document["paths"][format!("/resource{i:03}")] = json!({"get":{}});
    }
    assert!(
        rest(&tools(&[spec(document)], Some("resource128")).unwrap())
            .iter()
            .any(|tool| tool
                .execution
                .upstream_url_template
                .ends_with("/resource128"))
    );
}

#[test]
fn parameter_and_request_body_refs_optional_body_and_query_name_collisions_work() {
    let document = json!({"openapi":"3.1.0","components":{
        "parameters":{"Id":{"in":"path","name":"id","required":true,"schema":{"type":"string"}}},
        "requestBodies":{"Pet":{"content":{"application/json":{"schema":{"type":"object","properties":{"query":{"type":"string"}}}}}}}},
        "paths":{"/pets/{id}":{"parameters":[{"$ref":"#/components/parameters/Id"}],"post":{
            "requestBody":{"$ref":"#/components/requestBodies/Pet"},"parameters":[
                {"in":"query","name":"id","schema":{"type":"string"}},
                {"in":"query","name":"body","schema":{"type":"string"}}]}}}});
    let catalog = tools(&[spec(document)], None).unwrap();
    let tool = &catalog[0];
    let request = render(
        tool,
        &json!({"id":"a/b","query_id":"lookup","query_body":"hint"}),
    )
    .unwrap();
    assert_eq!(request.url.path(), "/pets/a%2Fb");
    assert!(request.body.is_none());
    assert_eq!(
        request
            .url
            .query_pairs()
            .find(|(k, _)| k == "id")
            .unwrap()
            .1,
        "lookup"
    );
    assert_eq!(
        render(tool, &json!({"id":"x","body":{"query":"data"}}))
            .unwrap()
            .body,
        Some(json!({"query":"data"}))
    );
}

#[test]
fn unsupported_encodings_and_query_serializations_are_skipped() {
    for operation in [
        json!({"requestBody":{"content":{"multipart/form-data":{"schema":{"type":"object"}}}}}),
        json!({"parameters":[{"in":"query","name":"filter","schema":{"type":"object"}}]}),
        json!({"parameters":[{"in":"query","name":"tags","explode":false,"schema":{"type":"array","items":{"type":"string"}}}]}),
        json!({"parameters":[{"in":"header","name":"x-required","required":true,"schema":{"type":"string"}}]}),
    ] {
        assert!(
            rest(
                &tools(
                    &[spec(
                        json!({"openapi":"3.0.0","paths":{"/pets":{"post":operation}}})
                    )],
                    None
                )
                .unwrap()
            )
            .is_empty()
        );
    }
}

#[test]
fn observed_static_routes_do_not_suppress_distinct_parameterized_operations() {
    let source = spec(json!({"openapi":"3.0.0","paths":{
        "/pets/{petId}":{"get":{}},"/pets/search":{"get":{}}
    }}));
    let observed = frame(
        "https://example.com/pets/search",
        "GET",
        json!({"results":[]}),
    );
    let catalog = tools(&[source, observed], None).unwrap();
    assert_eq!(rest(&catalog).len(), 2);
    assert!(
        catalog
            .iter()
            .any(|tool| tool.execution.upstream_url_template.ends_with("/{pet_id}"))
    );
}

#[test]
fn document_source_path_counts_and_deep_schema_trees_are_bounded() {
    let sources: Vec<_> = (0..17)
        .map(|i| {
            frame(
                &format!("https://example.com/spec{i}.json"),
                "GET",
                json!({"openapi":"3.0.0","paths":{}}),
            )
        })
        .collect();
    assert!(tools(&sources, None).is_err());
    let mut document = json!({"openapi":"3.0.0","paths":{}});
    for i in 0..1025 {
        document["paths"][format!("/resource{i}")] = json!({"get":{}});
    }
    assert!(tools(&[spec(document)], None).is_err());
    let mut schema = json!({"type":"string"});
    for _ in 0..65 {
        schema = json!({"type":"array","items":schema});
    }
    assert!(tools(&[spec(body_spec(schema))], None).is_err());
}

#[test]
fn deduplication_canonicalizes_unicode_and_encoded_static_path_segments() {
    for path in [
        "/café/{petId}",
        "/pet stores/{petId}",
        "/pet%20stores/{petId}",
    ] {
        let source = spec(json!({"openapi":"3.0.0","paths":{path:{"get":{},"delete":{}}}}));
        let observed = frame(
            &format!("https://example.com{}", path.replace("{petId}", "42")),
            "GET",
            json!({"name":"Pip"}),
        );
        let expected_path = observed.url.path().to_owned();
        let original = tools(std::slice::from_ref(&observed), None)
            .unwrap()
            .remove(0);
        let catalog = tools(&[source, observed], None).unwrap();
        assert_eq!(rest(&catalog).len(), 2, "{path}");
        assert!(catalog.contains(&original));
        let delete = catalog
            .iter()
            .find(|tool| tool.execution.http_method == "DELETE")
            .unwrap();
        assert_eq!(
            render(delete, &json!({"pet_id":"42"})).unwrap().url.path(),
            expected_path
        );
    }
}

#[test]
fn openapi_retains_only_safe_examples_and_compiles_declared_output_schema() {
    let document = json!({
        "openapi":"3.1.0",
        "servers":[{
            "url":"https://{host}/api",
            "variables":{"host":{"default":"example.com"}}
        }],
        "paths":{"/movies/{movieId}":{"get":{
            "parameters":[
                {"in":"path","name":"movieId","required":true,"example":"movie-17","schema":{"type":"string"}},
                {"in":"query","name":"cursor","example":"next-page","examples":{"unsafe":{"value":"Bearer secret"}},"description":"untrusted description","schema":{"type":"string"}},
                {"in":"query","name":"page","schema":{"type":"integer"}},
                {"in":"query","name":"nullable","schema":{"type":["string","null"]}}
            ],
            "responses":{"200":{"description":"ok","content":{"application/problem+json; charset=utf-8":{"schema":{
                "type":"object","properties":{"id":{"type":"string"},"title":{"type":"string"}},"required":["id"]
            }}}}}
        }}}
    });
    let catalog = tools(&[spec(document)], Some("get movie")).unwrap();
    let tool = rest(&catalog)
        .into_iter()
        .find(|tool| tool.definition.name.contains("movie"))
        .expect("OpenAPI movie operation");

    assert_eq!(
        tool.execution.upstream_url_template,
        "https://example.com/api/movies/{movie_id}"
    );
    assert_eq!(
        tool.definition.input_schema["properties"]["movie_id"]["examples"],
        json!(["movie-17"])
    );
    assert_eq!(
        tool.definition.input_schema["properties"]["cursor"]["examples"],
        json!(["next-page"])
    );
    assert_eq!(
        tool.definition.input_schema["properties"]["cursor"]["description"],
        "Pagination cursor."
    );
    assert_eq!(
        tool.definition.input_schema["properties"]["page"]["description"],
        "Page number."
    );
    assert_eq!(
        tool.definition.input_schema["properties"]["nullable"]["type"],
        json!(["string", "null"])
    );
    assert!(
        tool.definition
            .output_schema
            .as_ref()
            .is_some_and(|schema| { schema["properties"]["title"]["type"] == "string" })
    );
    let public = tool.definition.to_mcp_value().unwrap().to_string();
    assert!(!public.contains("Bearer secret"));
    assert!(!public.contains("untrusted description"));
}

#[test]
fn operation_failures_do_not_discard_valid_neighbors_and_json_form_media_are_supported() {
    let valid_operation = json!({
        "requestBody":{"required":true,"content":{
            "application/vnd.example+json; charset=utf-8":{"schema":{
                "type":"object","properties":{"name":{"type":"string"}}
            }}
        }},
        "responses":{"200":{"description":"ok","content":{"application/json":{"schema":{
            "type":"object","properties":{"saved":{"type":"boolean"}}
        }}}}}
    });
    let form_operation = json!({
        "requestBody":{"required":true,"content":{
            "application/x-www-form-urlencoded":{"schema":{
                "type":"object","properties":{"name":{"type":"string"}}
            }}
        }}
    });
    let invalid_operation = json!({"parameters":[
        {"in":"path","name":"id","required":false,"schema":{"type":"string"}}
    ]});
    let reference_operation = json!({"parameters":[
        {"in":"query","name":"id","schema":{"$ref":"#/$defs/Identifier"}}
    ]});
    let document = json!({
        "openapi":"3.1.0",
        "paths":{
            "/valid":{"post":valid_operation},
            "/form":{"post":form_operation},
            "/invalid/{id}":{"get":invalid_operation},
            "/$ref":{"get":reference_operation}
        },
        "$defs":{"Identifier":{"type":"string"}}
    });
    let catalog = tools(&[spec(document)], None).unwrap();
    let valid = rest(&catalog);

    assert!(
        valid
            .iter()
            .any(|tool| tool.execution.upstream_url_template.ends_with("/valid"))
    );
    assert!(valid.iter().any(
        |tool| tool.execution.upstream_url_template.ends_with("/form")
            && tool.execution.body_encoding == BodyEncoding::FormUrlEncoded
    ));
    assert!(!valid.iter().any(|tool| {
        tool.execution
            .upstream_url_template
            .ends_with("/invalid/{id}")
    }));
}
