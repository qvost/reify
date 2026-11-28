#[path = "../../../test-support/workflow.rs"]
mod fixture;
use reify_core::domain::{
    AuthContext, CapturedFrame, CompiledTool, ResourceType, Target, ToolKind,
    workflow::{JsonPath, WorkflowSource, WorkflowSpec},
};
use reify_synth::{
    compiler::PreparedTool,
    workflow::{compile, recipe_schema},
};
use serde_json::{Value, json};
use std::collections::HashMap;

#[test]
fn workflow_compilation_pins_tools_and_preserves_nested_types() {
    let mut tools = fixture::tools("https://example.test");
    let recipe = fixture::recipe();
    let compiled = compile(&recipe, &tools).unwrap();
    assert_eq!(compiled.execution_mode, ToolKind::Workflow);
    assert!(compiled.is_mutation);
    let public = compiled.definition.to_mcp_value().unwrap();
    assert_eq!(public["annotations"]["readOnlyHint"], false);
    assert_eq!(public["annotations"]["idempotentHint"], false);
    tools[0].execution.upstream_url_template = "https://changed.invalid".into();
    assert_eq!(
        compiled.execution.pipeline.as_ref().unwrap().steps[0]
            .tool
            .execution
            .upstream_url_template,
        "https://example.test/search"
    );
    let prepared = PreparedTool::new(&compiled).unwrap();
    let pipeline = prepared.pipeline().unwrap();
    let input = json!({"query":"rust & café", "title":"雪"});
    prepared.validate_arguments(&input).unwrap();
    pipeline.preflight(&input).unwrap();
    assert!(prepared.render(&input).is_err());
    let first = pipeline.arguments(0, &input, &[]).unwrap();
    assert_eq!(first, json!({"query":"rust & café"}));
    let search = json!({"items":[{"id":"a/b?c=1"}]});
    let second = pipeline
        .arguments(1, &input, std::slice::from_ref(&search))
        .unwrap();
    assert_eq!(second, json!({"item_id":"a/b?c=1"}));
    assert_eq!(
        pipeline.steps[1]
            .renderer
            .render(&second)
            .unwrap()
            .url
            .as_str(),
        "https://example.test/items/a%2Fb%3Fc=1"
    );
    let third = pipeline
        .arguments(2, &input, &[search.clone(), json!({"id":42})])
        .unwrap();
    assert_eq!(third, json!({"body":{"id":42,"title":"雪","enabled":true}}));
    assert_eq!(
        pipeline
            .result(
                &input,
                &[
                    search,
                    json!({"id":42}),
                    json!({"saved":{"id":42,"ok":true}})
                ]
            )
            .unwrap(),
        json!({"result":{"id":42,"ok":true},"completedSteps":["search","inspect","save"]})
    );
    let restored: CompiledTool =
        serde_json::from_slice(&serde_json::to_vec(&compiled).unwrap()).unwrap();
    assert_eq!(restored, compiled);
    PreparedTool::new(&restored).unwrap();
    assert_eq!(
        compile(&recipe, &fixture::tools("https://example.test")).unwrap(),
        compiled
    );
    jsonschema::validator_for(&recipe_schema())
        .unwrap()
        .validate(&serde_json::to_value(&recipe).unwrap())
        .unwrap();
}

fn booking_capture() -> [CapturedFrame; 3] {
    let timestamp = chrono::Utc::now();
    [
        (
            "https://example.test/api/flights/search?origin=SFO&destination=SEA&date=2026-12-15",
            "GET",
            None,
            json!({"flights":[{"id":"731","number":"RF731"}]}),
        ),
        (
            "https://example.test/api/flights/731/select",
            "POST",
            Some(json!({"seat":"12A"})),
            json!({"status":"selected","flightId":"731"}),
        ),
        (
            "https://example.test/api/bookings",
            "POST",
            Some(json!({"flight":{"id":"731"},"passenger":{"first_name":"Ada","last_name":"Lovelace"}})),
            json!({"booking":{"id":"B-1","status":"confirmed"}}),
        ),
    ]
    .into_iter()
    .enumerate()
    .map(|(index, (url, method, request_body, response_body))| CapturedFrame {
        id: uuid::Uuid::new_v4(),
        url: url.parse().unwrap(),
        method: method.into(),
        request_headers: if request_body.is_some() {
            HashMap::from([("content-type".into(), "application/json".into())])
        } else {
            HashMap::new()
        },
        request_body,
        status_code: 200,
        response_headers: HashMap::from([("content-type".into(), "application/json".into())]),
        response_body: Some(response_body),
        timestamp: timestamp + chrono::Duration::seconds(index as i64),
        resource_type: ResourceType::Fetch,
    })
    .collect::<Vec<_>>()
    .try_into()
    .unwrap()
}

#[test]
fn capture_synthesis_binds_sequential_rest_values_without_replaying_samples() {
    let frames = booking_capture();
    let target = Target::new(
        "https://example.test",
        Some("search flights select a flight book a passenger itinerary".into()),
    )
    .unwrap();
    let output = reify_synth::SynthEngine::new()
        .synthesize(&target, &frames, &AuthContext::default())
        .unwrap();
    let workflow = output
        .tools
        .iter()
        .find(|tool| tool.execution_mode == ToolKind::Workflow)
        .expect("captured booking workflow");
    let pipeline = workflow.execution.pipeline.as_ref().unwrap();
    assert_eq!(pipeline.steps.len(), 3);
    let flight_id = pipeline.steps[1]
        .bindings
        .iter()
        .find(|binding| binding.target == "/flight_id")
        .expect("flight ID binding");
    assert_eq!(
        flight_id.source,
        WorkflowSource::Step {
            step: pipeline.steps[0].id.clone(),
            path: JsonPath::parse("$.flights[0].id").unwrap(),
        }
    );
    assert!(
        pipeline.steps[2].bindings.iter().any(|binding| {
            binding.target == "/body/flight/id"
                && binding.source
                    == WorkflowSource::Step {
                        step: pipeline.steps[1].id.clone(),
                        path: JsonPath::parse("$.flightId").unwrap(),
                    }
        }),
        "{:#?}",
        pipeline.steps[2].bindings
    );
    let serialized = serde_json::to_string(workflow).unwrap();
    for captured in ["731", "Ada", "Lovelace", "12A"] {
        assert!(!serialized.contains(captured));
    }
    let origin = &pipeline.steps[0].tool.definition.input_schema["properties"]["origin"];
    assert!(origin["description"].as_str().unwrap().contains("SFO"));
    assert!(origin.get("enum").is_none());
    assert!(origin.get("default").is_none());
    for step in &pipeline.steps {
        let execution = serde_json::to_string(&step.tool.execution).unwrap();
        let arguments = serde_json::to_string(&step.arguments).unwrap();
        for captured in ["731", "SFO", "SEA", "2026-12-15", "Ada", "Lovelace", "12A"] {
            assert!(!execution.contains(captured));
            assert!(!arguments.contains(captured));
        }
    }

    let prepared = PreparedTool::new(workflow).unwrap();
    let input = json!({
        (pipeline.steps[0].id.clone()): {"origin":"SFO","destination":"SEA","date":"2026-12-15"},
        (pipeline.steps[1].id.clone()): {"body":{"seat":"12A"}},
        (pipeline.steps[2].id.clone()): {"body":{"passenger":{"first_name":"Ada","last_name":"Lovelace"}}}
    });
    prepared.validate_arguments(&input).unwrap();
    let pipeline = prepared.pipeline().unwrap();
    let search = json!({"flights":[{"id":"live-flight","number":"RF731"}]});
    let select = json!({"status":"selected","flightId":"live-flight"});
    let search_args = pipeline.arguments(0, &input, &[]).unwrap();
    let select_args = pipeline
        .arguments(1, &input, std::slice::from_ref(&search))
        .unwrap();
    assert_eq!(select_args["flight_id"], "live-flight");
    assert_eq!(
        pipeline.steps[1]
            .renderer
            .render(&select_args)
            .unwrap()
            .url
            .path(),
        "/api/flights/live-flight/select"
    );
    let booking_args = pipeline
        .arguments(2, &input, &[search.clone(), select.clone()])
        .unwrap();
    assert_eq!(booking_args["body"]["flight"]["id"], "live-flight");
    let result = pipeline
        .result(
            &input,
            &[search, select, json!({"booking":{"status":"confirmed"}})],
        )
        .unwrap();
    assert_eq!(result["result"]["booking"]["status"], "confirmed");
    assert_eq!(result["completedSteps"].as_array().unwrap().len(), 3);
    assert_ne!(search_args, Value::Null);
}
#[test]
fn read_only_workflows_publish_conservative_nonmutating_annotations() {
    let tools = fixture::tools("https://example.test");
    let mut recipe = fixture::recipe();
    recipe.steps.truncate(2);
    recipe.output = WorkflowSource::Step {
        step: "inspect".into(),
        path: JsonPath::parse("$").unwrap(),
    };
    let compiled = compile(&recipe, &tools).unwrap();
    assert!(!compiled.is_mutation);
    let public = compiled.definition.to_mcp_value().unwrap();
    assert_eq!(public["_meta"]["reify/isMutation"], false);
    assert_eq!(public["annotations"]["readOnlyHint"], true);
    assert_eq!(public["annotations"]["destructiveHint"], false);
}
#[test]
fn workflows_reject_nesting_streaming_unsafe_authorities_and_untrusted_flags() {
    let tools = fixture::tools("https://example.test");
    let recipe = fixture::recipe();
    for url in [
        "https://{host}/search",
        "https://user:secret@example.test/search",
        "file:///tmp/secret",
        "https://example.test/search#fragment",
        "http://example.test{port}/search",
    ] {
        let mut tools = tools.clone();
        tools[0].execution.upstream_url_template = url.into();
        assert!(compile(&recipe, &tools).is_err(), "{url}");
    }
    for mode in [
        ToolKind::DocumentReader,
        ToolKind::StreamSubscription,
        ToolKind::WebSocketSubscription,
    ] {
        let mut tools = tools.clone();
        tools[0].execution_mode = mode;
        assert!(compile(&recipe, &tools).is_err());
    }
    let mut tools = tools.clone();
    tools[0].is_mutation = true;
    assert!(compile(&recipe, &tools).is_err());
    let mut tools = fixture::tools("https://example.test");
    tools[0].execution.http_method = "CONNECT".into();
    tools[0].is_mutation = true;
    assert!(compile(&recipe, &tools).is_err());
    let mut tools = fixture::tools("https://example.test");
    let nested = compile(&recipe, &tools).unwrap();
    let mut outer = recipe.clone();
    outer.steps[0].tool = nested.definition.name.clone();
    tools.push(nested);
    assert!(compile(&outer, &tools).is_err());
    let mut ambiguous = fixture::tools("https://example.test");
    ambiguous.push(ambiguous[0].clone());
    assert!(compile(&recipe, &ambiguous).is_err());
}
#[test]
fn recipes_fail_closed_for_order_cycles_slots_schema_and_capacity() {
    let recipe = fixture::recipe();
    let tools = fixture::tools("https://example.test");
    let original = serde_json::to_value(&recipe).unwrap();
    for (pointer, value) in [
        ("/name", json!("reify")),
        ("/name", json!("bad-name")),
        ("/description", json!(" ")),
        ("/inputSchema", json!({"type":"array"})),
        ("/inputSchema/properties/query/type", json!("bogus")),
        ("/steps/0/tool", json!("not_in_mount")),
        ("/steps/1/id", json!("search")),
        ("/steps/1/bindings/0/source/step", json!("inspect")),
        ("/steps/1/bindings/0/source/step", json!("save")),
        ("/steps/0/bindings/0/target", json!("")),
        ("/steps/0/bindings/0/target", json!("/q~2")),
        ("/steps/2/bindings/1/target", json!("/body")),
        ("/steps/2/bindings/1/target", json!("/body/id")),
        ("/steps/2/arguments", json!([])),
    ] {
        let mut invalid = original.clone();
        *invalid.pointer_mut(pointer).unwrap() = value;
        let recipe = serde_json::from_value(invalid).unwrap();
        assert!(compile(&recipe, &tools).is_err(), "{pointer}");
    }
    let mut invalid = recipe.clone();
    invalid.description = "x".repeat(WorkflowSpec::MAX_RECIPE_BYTES);
    assert!(compile(&invalid, &tools).is_err());
    invalid = recipe.clone();
    invalid.steps[0].bindings =
        vec![invalid.steps[0].bindings[0].clone(); WorkflowSpec::MAX_BINDINGS + 1];
    assert!(compile(&invalid, &tools).is_err());
    invalid = recipe;
    invalid.steps = vec![invalid.steps[0].clone(); WorkflowSpec::MAX_STEPS + 1];
    assert!(compile(&invalid, &tools).is_err());
}
#[test]
fn dynamic_dependencies_are_typed_and_resolved_only_from_successful_steps() {
    let compiled = compile(&fixture::recipe(), &fixture::tools("https://example.test")).unwrap();
    let prepared = PreparedTool::new(&compiled).unwrap();
    let pipeline = prepared.pipeline().unwrap();
    let input = json!({"query":"rust","title":"test"});
    for responses in [
        vec![],
        vec![json!({"items":[]})],
        vec![json!({"items":[{"id":null}]})],
        vec![json!({"items":[{"id":42}]})],
    ] {
        assert!(pipeline.arguments(1, &input, &responses).is_err());
    }
    for input in [
        json!({"query":42,"title":"test"}),
        json!({"query":"rust"}),
        json!({"query":"rust","title":"test","extra":true}),
        Value::Null,
    ] {
        assert!(prepared.validate_arguments(&input).is_err());
    }
    assert!(pipeline.preflight(&json!({"query":"rust"})).is_err());
    assert!(pipeline.arguments(usize::MAX, &input, &[]).is_err());
    assert!(pipeline.result(&input, &[]).is_err());
    let search = json!({"items":[{"id":"x".repeat(WorkflowSpec::MAX_ARGUMENT_BYTES)}]});
    assert!(pipeline.arguments(1, &input, &[search]).is_err());
}
#[test]
fn templates_bind_escaped_pointer_slots_and_preserve_arrays_objects_and_null() {
    let mut tools = fixture::tools("https://example.test");
    let mut recipe = fixture::recipe();
    tools[2].definition.input_schema =
        json!({"type":"object","properties":{"body":{"type":"object"}},"required":["body"]});
    recipe.steps[2].arguments = json!({"body":{"a/b~c":null,"second":null,"third":null}});
    recipe.steps[2].bindings = serde_json::from_value(json!([
        {"target":"/body/a~1b~0c","source":{"from":"step","step":"inspect","path":"$.value"}},
        {"target":"/body/second","source":{"from":"step","step":"inspect","path":"$.other"}},
        {"target":"/body/third","source":{"from":"step","step":"inspect","path":"$.nothing"}}
    ]))
    .unwrap();
    let compiled = compile(&recipe, &tools).unwrap();
    let prepared = PreparedTool::new(&compiled).unwrap();
    let pipeline = prepared.pipeline().unwrap();
    let args = pipeline
        .arguments(
            2,
            &json!({}),
            &[
                json!({}),
                json!({"value":[true,7],"other":{"x":"y"},"nothing":null}),
            ],
        )
        .unwrap();
    assert_eq!(
        args,
        json!({"body":{"a/b~c":[true,7],"second":{"x":"y"},"third":null}})
    );
}

#[test]
fn resolved_plan_budget_rejects_large_repeated_source_schemas_before_pinning() {
    let mut tools = fixture::tools("https://example.test");
    tools[0].definition.description = "x".repeat(WorkflowSpec::MAX_PLAN_BYTES / 2);
    tools[1].definition.description = tools[0].definition.description.clone();
    assert!(compile(&fixture::recipe(), &tools).is_err());
    let mut recipe = fixture::recipe();
    recipe.output = WorkflowSource::Input {
        path: JsonPath::parse("$.missing").unwrap(),
    };
    let compiled = compile(&recipe, &fixture::tools("https://example.test")).unwrap();
    let prepared = PreparedTool::new(&compiled).unwrap();
    assert!(
        prepared
            .pipeline()
            .unwrap()
            .preflight(&json!({"query":"rust","title":"test"}))
            .is_err()
    );
}
