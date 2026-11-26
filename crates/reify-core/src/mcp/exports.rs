//! Completed MCP resource and prompt results for the supported protocol revision.
use super::{ContentBlock, ResourceContent};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Discriminator of a completed (rather than input-required) result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Complete {
    /// The operation has completed.
    #[serde(rename = "complete")]
    Complete,
}
/// Standard MCP list-result visibility, distinct from Reify's execution hints.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ListCacheScope {
    /// Only the requesting principal can reuse this result.
    Private,
    /// The result can be reused by other principals.
    Public,
}
/// One discoverable resource backed by an execution plan in the current mount.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceDefinition {
    /// Absolute resource URI; it is not interpreted as an upstream URL.
    pub uri: String,
    /// Human-readable stable resource name.
    pub name: String,
    /// Meaning and provenance of the resource.
    pub description: String,
    /// Content type produced by the resource.
    pub mime_type: String,
}
/// Complete single-page resource listing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListResourcesResult {
    /// Complete result discriminator.
    pub result_type: Complete,
    /// All resources accessible through the selected mount.
    pub resources: Vec<ResourceDefinition>,
    /// Freshness of this listing in milliseconds.
    pub ttl_ms: u64,
    /// Standard listing visibility.
    pub cache_scope: ListCacheScope,
}
/// Parameters of a resource read; routing metadata is handled by the transport.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ReadResourceParams {
    /// An exact URI returned by resources/list for this mount.
    pub uri: String,
}
/// Completed textual resource read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadResourceResult {
    /// Complete result discriminator.
    pub result_type: Complete,
    /// Retrieved resource representations.
    pub contents: Vec<ResourceContent>,
}
/// Named string input accepted by a prompt template.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptArgument {
    /// Argument name.
    pub name: String,
    /// Meaning of the supplied text.
    pub description: String,
    /// Whether retrieval requires a value for this argument.
    pub required: bool,
}
/// Discoverable prompt tailored to one compiled tool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptDefinition {
    /// Stable prompt identifier within the selected mount.
    pub name: String,
    /// Purpose of this template.
    pub description: String,
    /// Named string inputs.
    pub arguments: Vec<PromptArgument>,
}
/// Complete single-page prompt listing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListPromptsResult {
    /// Complete result discriminator.
    pub result_type: Complete,
    /// Prompt templates accessible through the selected mount.
    pub prompts: Vec<PromptDefinition>,
    /// Freshness of this listing in milliseconds.
    pub ttl_ms: u64,
    /// Standard listing visibility.
    pub cache_scope: ListCacheScope,
}
/// Arguments used to retrieve a concrete prompt.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct GetPromptParams {
    /// A prompt name returned by prompts/list.
    pub name: String,
    /// String-valued template arguments, never tool execution arguments.
    #[serde(default)]
    pub arguments: BTreeMap<String, String>,
}
/// The speaker represented by a prompt message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PromptRole {
    /// User-authored task context.
    User,
    /// An assistant turn supplied as a template example.
    Assistant,
}
/// One message returned by a prompt template.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PromptMessage {
    /// Speaker of the message.
    pub role: PromptRole,
    /// Portable message content (these exporters produce text blocks).
    pub content: ContentBlock,
}
/// Completed prompt retrieval; rendering this result has no upstream effects.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetPromptResult {
    /// Complete result discriminator.
    pub result_type: Complete,
    /// Purpose of the instantiated template.
    pub description: String,
    /// Messages suitable for the client's model context.
    pub messages: Vec<PromptMessage>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    #[test]
    fn resource_wire_fields_and_standard_cache_scopes_are_exact() {
        let value = serde_json::to_value(ListResourcesResult {
            result_type: Complete::Complete,
            resources: vec![ResourceDefinition {
                uri: "reify://example.com/content".into(),
                name: "content".into(),
                description: "Page".into(),
                mime_type: "text/markdown".into(),
            }],
            ttl_ms: 100,
            cache_scope: ListCacheScope::Private,
        })
        .unwrap();
        assert_eq!(value["resultType"], "complete");
        assert_eq!(value["cacheScope"], "private");
        assert_eq!(value["ttlMs"], 100);
        assert_eq!(value["resources"][0]["mimeType"], "text/markdown");
        assert!(value.get("nextCursor").is_none());
        assert!(serde_json::from_value::<ListCacheScope>(json!("domain")).is_err());
    }
    #[test]
    fn prompt_parameters_require_named_string_values() {
        for bad in [
            json!({"name":"use_tool", "arguments":{"task":null}}),
            json!({"name":"use_tool", "arguments":{"task":1}}),
            json!({"name":"use_tool", "arguments":[]}),
            json!({"name":null}),
        ] {
            assert!(serde_json::from_value::<GetPromptParams>(bad).is_err());
        }
        let params: GetPromptParams = serde_json::from_value(
            json!({"name":"use_tool", "arguments":{"task":"Inspect"},"_meta":{}}),
        )
        .unwrap();
        assert_eq!(params.arguments["task"], "Inspect");
    }
    #[test]
    fn prompt_messages_use_portable_roles_and_content() {
        let result = GetPromptResult {
            result_type: Complete::Complete,
            description: "Inspect".into(),
            messages: vec![PromptMessage {
                role: PromptRole::User,
                content: ContentBlock::Text {
                    text: "Read the page".into(),
                },
            }],
        };
        let value: Value = serde_json::to_value(&result).unwrap();
        assert_eq!(
            value["messages"][0],
            json!({"role":"user","content":{"type":"text","text":"Read the page"}})
        );
        assert_eq!(
            serde_json::from_value::<GetPromptResult>(value).unwrap(),
            result
        );
    }
}
