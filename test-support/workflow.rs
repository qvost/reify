//! Shared wire-level fixtures for the workflow contract and executor.
use reify_core::domain::{CompiledTool, workflow::WorkflowRecipe};
use serde_json::{Value, json};

pub fn tools(base: &str) -> Vec<CompiledTool> {
    [
        ("search_items", "GET", "/search", json!({"query":{"type":"string"}}), json!(["query"]), json!({"query":"q"}), Value::Null),
        ("read_item", "GET", "/items/{item_id}", json!({"item_id":{"type":"string"}}), json!(["item_id"]), json!({}), Value::Null),
        ("save_item", "POST", "/saved", json!({"body":{"type":"object","properties":{"id":{"type":"integer"},"title":{"type":"string"},"enabled":{"type":"boolean"}},"required":["id","title","enabled"],"additionalProperties":false}}), json!(["body"]), json!({}), json!("{body}")),
    ].into_iter().map(|(name, method, path, properties, required, mappings, body)| {
        serde_json::from_value(json!({
            "definition":{"name":name,"description":format!("Fixture {name}"),"inputSchema":{"type":"object","properties":properties,"required":required,"additionalProperties":false},"metadata":{"tags":[method.to_ascii_lowercase()],"sourceEndpoint":format!("{base}{path}")}},
            "execution":{"upstream_url_template":format!("{base}{path}"),"http_method":method,"query_param_mappings":mappings,"body_template":body,"required_auth_keys":[]}
        })).unwrap()
    }).collect()
}

pub fn recipe() -> WorkflowRecipe {
    serde_json::from_str(include_str!("../examples/workflows/find-and-save.json")).unwrap()
}
