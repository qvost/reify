#[path = "../../../test-support/workflow.rs"]
mod fixture;
use reify_core::domain::{
    CompiledTool, ToolKind,
    workflow::{JsonPath, WorkflowSource, WorkflowSpec, json_size},
};
use serde_json::{Value, json};

#[test]
fn singular_jsonpath_preserves_types_and_distinguishes_null_from_missing() {
    let value = json!({"items":[{"id":42,"nothing":null}],"weird.key":{"a/b~c":[true,"雪"]},"":7,"01":"object key"});
    for (path, expected) in [
        ("$", value.clone()),
        ("$.items[0].id", json!(42)),
        ("$.items[0].nothing", Value::Null),
        (r#"$["weird.key"]["a/b~c"][1]"#, json!("雪")),
        (r#"$[""]"#, json!(7)),
        (r#"$["01"]"#, json!("object key")),
    ] {
        let path = JsonPath::parse(path).unwrap();
        assert_eq!(path.select(&value).unwrap(), &expected);
        let wire = serde_json::to_value(&path).unwrap();
        assert_eq!(serde_json::from_value::<JsonPath>(wire).unwrap(), path);
    }
    for path in [
        "$.missing",
        "$.items[1]",
        "$.items.id",
        "$.items[0].id[0]",
        "$[0]",
    ] {
        assert!(
            JsonPath::parse(path).unwrap().select(&value).is_err(),
            "{path}"
        );
    }
}
#[test]
fn singular_jsonpath_rejects_ambiguous_executable_and_unbounded_selectors() {
    for path in [
        "",
        "items",
        " $",
        "$.",
        "$..id",
        "$.*",
        "$.items[*]",
        "$.items[-1]",
        "$.items[01]",
        "$.items[0:2]",
        "$.items[?(@.id)]",
        "$.items[0,1]",
        "$.items[0]tail",
        "$[",
        "$[]",
        "$[\"x\"",
        "$[\"\\x\"]",
        "$[\"x\" ]",
        "$[9999999999999999999999999999999999]",
        "$.0",
        "$[0] ",
        "$.雪",
    ] {
        assert!(JsonPath::parse(path).is_err(), "{path}");
        assert!(
            serde_json::from_value::<JsonPath>(json!(path)).is_err(),
            "{path}"
        );
    }
    assert!(JsonPath::parse(&format!("${}", ".a".repeat(65))).is_err());
    assert!(JsonPath::parse(&format!("$.{}", "a".repeat(1024))).is_err());
    JsonPath::parse(&format!("${}", ".a".repeat(64))).unwrap();
}
#[test]
fn json_byte_count_is_exact_and_stops_at_the_limit() {
    for value in [json!(null), json!({"雪":["\n\"",true,13]}), json!([])] {
        let size = serde_json::to_vec(&value).unwrap().len();
        assert_eq!(json_size(&value, size).unwrap(), size);
        assert!(json_size(&value, size - 1).is_err());
    }
}
#[test]
fn workflow_wire_validates_dependency_order_kind_and_authoritative_mutation() {
    let tools = fixture::tools("https://example.test");
    let recipe = fixture::recipe();
    let steps: Vec<_> = recipe.steps.iter().zip(&tools).map(|(step, tool)| json!({"id":step.id,"tool":tool,"arguments":step.arguments,"bindings":step.bindings})).collect();
    let wire = json!({
        "definition":{"name":"workflow","description":"test","inputSchema":recipe.input_schema},
        "execution_mode":"workflow",
        "execution":{"pipeline":{"steps":steps,"output":recipe.output},"upstream_url_template":"","http_method":"WORKFLOW","query_param_mappings":{},"body_template":null,"required_auth_keys":[]}
    });
    let parsed: CompiledTool = serde_json::from_value(wire.clone()).unwrap();
    assert_eq!(parsed.execution_mode, ToolKind::Workflow);
    assert!(parsed.is_mutation);
    assert_eq!(
        serde_json::from_value::<CompiledTool>(serde_json::to_value(&parsed).unwrap()).unwrap(),
        parsed
    );
    for (pointer, value) in [
        ("/is_mutation", json!(false)),
        ("/execution_mode", json!("wire_rpc")),
        ("/execution/http_method", json!("GET")),
        (
            "/execution/upstream_url_template",
            json!("https://evil.test"),
        ),
        ("/execution/body_template", json!({"extra":true})),
        ("/execution/pipeline/steps/1/id", json!("search")),
        (
            "/execution/pipeline/steps/1/bindings/0/source/step",
            json!("save"),
        ),
        (
            "/execution/pipeline/steps/1/bindings/0/target",
            json!("/missing"),
        ),
        (
            "/execution/pipeline/steps/1/tool/execution_mode",
            json!("stream_subscription"),
        ),
        ("/execution/pipeline/output/step", json!("missing")),
    ] {
        let mut invalid = wire.clone();
        if pointer == "/is_mutation" {
            invalid["is_mutation"] = value;
        } else if pointer == "/execution/pipeline/steps/1/tool/execution_mode" {
            invalid["execution"]["pipeline"]["steps"][1]["tool"]["execution_mode"] = value;
        } else {
            *invalid.pointer_mut(pointer).unwrap() = value;
        }
        assert!(
            serde_json::from_value::<CompiledTool>(invalid).is_err(),
            "{pointer}"
        );
    }
    let mut pipeline = parsed.execution.pipeline.unwrap();
    let mut invalid = pipeline.clone();
    invalid.steps.truncate(1);
    assert!(invalid.validate().is_err());
    invalid.steps = vec![pipeline.steps[0].clone(); WorkflowSpec::MAX_STEPS + 1];
    assert!(invalid.validate().is_err());
    let binding = pipeline.steps[2].bindings[0].clone();
    pipeline.steps[2].bindings.push(binding);
    assert!(pipeline.validate().is_err());
}
#[test]
fn bindings_reject_overlaps_invalid_escapes_and_unknown_recipe_fields() {
    let mut wire = serde_json::to_value(fixture::recipe()).unwrap();
    wire["steps"][0]["ignored"] = json!(true);
    assert!(serde_json::from_value::<reify_core::domain::workflow::WorkflowRecipe>(wire).is_err());
    for wire in [
        json!({"from":"input","path":"$","step":"ignored"}),
        json!({"from":"step","step":"a","path":"$","extra":1}),
    ] {
        assert!(serde_json::from_value::<WorkflowSource>(wire).is_err());
    }
}
