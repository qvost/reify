use reify_core::domain::{
    AuthContext, BodyEncoding, CapturedFrame, CompiledTool, ResourceType, Target, decode_form,
};
use reify_synth::{
    SynthEngine,
    cluster::cluster_frames,
    compiler::{PreparedTool, compile},
};
use serde_json::{Value, json};
use std::collections::HashMap;
fn frame(method: &str, mime: &str, body: Value) -> CapturedFrame {
    CapturedFrame {
        id: uuid::Uuid::new_v4(),
        url: "https://example.com/contact".parse().unwrap(),
        method: method.into(),
        request_headers: HashMap::from([("Content-Type".into(), mime.into())]),
        request_body: Some(body),
        status_code: 200,
        response_headers: HashMap::from([("content-type".into(), "text/html".into())]),
        response_body: None,
        timestamp: chrono::Utc::now(),
        resource_type: ResourceType::Other,
    }
}
fn compiled(frame: CapturedFrame) -> CompiledTool {
    SynthEngine::new()
        .synthesize(
            &Target::new("https://example.com", None).unwrap(),
            &[frame],
            &AuthContext::default(),
        )
        .unwrap()
        .tools
        .remove(0)
}
#[test]
fn json_mutations_have_strict_schemas_and_advertise_side_effects() {
    for method in ["POST", "PUT", "PATCH"] {
        let body = json!({"message":"Hello", "priority":1, "profile":{"name":"A"}});
        let tool = compiled(frame(method, "application/json", body.clone()));
        assert!(tool.is_mutation);
        assert_eq!(
            tool.definition.input_schema["$schema"],
            "https://json-schema.org/draft/2020-12/schema"
        );
        let prepared = PreparedTool::new(&tool).unwrap();
        let args = json!({"body":body});
        assert!(prepared.render(&args).is_ok());
        for invalid in [
            json!({}),
            json!({"body":{"message":"Hi", "priority":"1", "profile":{"name":"A"}}}),
            json!({"body":{"message":"Hi", "priority":1,"profile":{"name":"A","unexpected":true}}}),
        ] {
            assert!(prepared.render(&invalid).is_err());
        }
        let wire = tool.definition.to_mcp_value().unwrap();
        assert_eq!(wire["annotations"]["readOnlyHint"], false);
        assert_eq!(wire["annotations"]["destructiveHint"], true);
        assert_eq!(wire["_meta"]["reify/isMutation"], true);
        let borrowed: Value =
            serde_json::from_str(tool.definition.to_mcp_json().unwrap().get()).unwrap();
        assert_eq!(wire, borrowed);
    }
}
#[test]
fn form_mutations_keep_repeated_strings_and_reject_extra_fields() {
    let body = decode_form("name=Ada&tag=systems&tag=rust&message=Hello").unwrap();
    let tool = compiled(frame(
        "POST",
        "application/x-www-form-urlencoded; charset=UTF-8",
        body.clone(),
    ));
    assert!(tool.is_mutation);
    assert_eq!(tool.execution.body_encoding, BodyEncoding::FormUrlEncoded);
    let prepared = PreparedTool::new(&tool).unwrap();
    assert!(prepared.render(&json!({"body":body})).is_ok());
    assert!(
        prepared
            .render(&json!({"body":{"name":"Ada","tag":["rust"],"message":"Hello","admin":true}}))
            .is_err()
    );
}
#[test]
fn old_plans_infer_mutation_and_forged_flags_are_rejected() {
    let tool = compiled(frame("POST", "application/json", json!({"name":"A"})));
    let mut stored = serde_json::to_value(&tool).unwrap();
    stored.as_object_mut().unwrap().remove("is_mutation");
    stored["execution"]
        .as_object_mut()
        .unwrap()
        .remove("body_encoding");
    let legacy: CompiledTool = serde_json::from_value(stored.clone()).unwrap();
    assert!(legacy.is_mutation);
    assert_eq!(legacy.execution.body_encoding, BodyEncoding::Json);
    stored["is_mutation"] = json!(false);
    assert!(serde_json::from_value::<CompiledTool>(stored).is_err());
    let mut forged = tool;
    forged.is_mutation = false;
    assert!(PreparedTool::new(&forged).is_err());
}
#[test]
fn body_encodings_are_separate_clusters_and_opaque_mutations_fail_closed() {
    let frames = [
        frame("POST", "application/json", json!({"x":"one"})),
        frame(
            "POST",
            "application/x-www-form-urlencoded",
            json!({"x":"two"}),
        ),
    ];
    assert_eq!(cluster_frames(&frames).len(), 2);
    for mime in [
        "multipart/form-data; boundary=x",
        "application/octet-stream",
    ] {
        let f = frame("POST", mime, json!({"x":"one"}));
        let frames = [f];
        let groups = cluster_frames(&frames);
        assert!(compile(&groups[0], &AuthContext::default(), "unsafe_body".into()).is_err());
    }
}
