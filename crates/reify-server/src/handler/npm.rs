//! Explicit npm metadata projections avoid downloading the entire version history.
use crate::proxy::{ProxyResponse, UpstreamProxy, body_failure, body_result};
use reify_core::{
    ReifyError,
    domain::{AuthContext, CompiledTool, workflow::json_size},
    mcp::ContentBlock,
    profiles,
};
use serde_json::{Value, json};
use std::{sync::LazyLock, time::Duration};

const MAX_JSON: usize = reify_core::domain::workflow::WorkflowSpec::MAX_RESPONSE_BYTES;
const INVALID_METADATA: &str = "Invalid npm package metadata response";

static PACKAGE: LazyLock<Option<CompiledTool>> = LazyLock::new(|| {
    let profile = profiles::lookup_str("https://npmjs.com", None)?;
    profiles::compile_tools(profile, None)
        .ok()??
        .into_iter()
        .find(|tool| tool.definition.name == "get_package")
});

/// Only the unchanged embedded plan and explicit supported field selections opt in.
pub(super) fn is_metadata_projection(tool: &CompiledTool, selection: Option<&Value>) -> bool {
    if tool.definition.name != "get_package" {
        return false;
    }
    let Some(Value::Array(fields)) = selection else {
        return false;
    };
    !fields.is_empty()
        && fields.iter().all(|field| {
            field.as_str().is_some_and(|field| {
                matches!(field, "name" | "description" | "dist-tags")
                    || field
                        .strip_prefix("dist-tags.")
                        .is_some_and(|tag| !tag.is_empty() && !tag.contains('.'))
            })
        })
        && PACKAGE.as_ref() == Some(tool)
}

/// Fetch tags, then the exact manifest they identify, within one invocation deadline.
pub(super) async fn execute(
    proxy: &UpstreamProxy,
    package_tool: &CompiledTool,
    arguments: &Value,
    auth: &AuthContext,
) -> Result<ProxyResponse, ReifyError> {
    tokio::time::timeout(
        Duration::from_secs(20),
        read_metadata(proxy, package_tool, arguments, auth),
    )
    .await
    .map_err(|_| crate::failure("npm metadata deadline exceeded"))?
}

async fn read_metadata(
    proxy: &UpstreamProxy,
    package_tool: &CompiledTool,
    arguments: &Value,
    auth: &AuthContext,
) -> Result<ProxyResponse, ReifyError> {
    let origin = package_tool
        .execution
        .upstream_url_template
        .strip_suffix("/{package}")
        .ok_or_else(|| crate::failure("invalid npm metadata plan"))?;
    let mut tags_tool = package_tool.clone();
    tags_tool.definition.metadata = None;
    tags_tool.execution.upstream_url_template = format!("{origin}/-/package/{{package}}/dist-tags");
    let mut response = proxy.execute(&tags_tool, arguments, auth).await?;
    if response.result.is_error {
        return Ok(response);
    }
    let Some(tags) = take_json(&mut response) else {
        return Ok(body_failure(response.status, INVALID_METADATA));
    };
    let Ok(tags_bytes) = json_size(&tags, MAX_JSON) else {
        return Ok(body_failure(200, "npm metadata exceeds 4 MiB"));
    };
    let Some(latest) = tags
        .get("latest")
        .and_then(Value::as_str)
        .filter(|version| {
            concrete_version(version)
                && tags.as_object().is_some_and(|tags| {
                    tags.values()
                        .all(|value| value.as_str().is_some_and(|version| !version.is_empty()))
                })
        })
    else {
        return Ok(body_failure(200, INVALID_METADATA));
    };
    let mut version_tool = package_tool.clone();
    version_tool.definition.metadata = None;
    version_tool.execution.upstream_url_template = format!("{origin}/{{package}}/{{version}}");
    version_tool.definition.input_schema["properties"]["version"] = json!({"type":"string"});
    version_tool.definition.input_schema["required"] = json!(["package", "version"]);
    let mut version_arguments = arguments.clone();
    version_arguments["version"] = json!(latest);
    let mut response = proxy
        .execute(&version_tool, &version_arguments, auth)
        .await?;
    if response.result.is_error {
        return Ok(response);
    }
    let Some(mut manifest) = take_json(&mut response) else {
        return Ok(body_failure(response.status, INVALID_METADATA));
    };
    if json_size(&manifest, MAX_JSON.saturating_sub(tags_bytes)).is_err() {
        return Ok(body_failure(200, "npm metadata exceeds 4 MiB"));
    }
    if manifest.get("name") != arguments.get("package")
        || manifest.get("version").and_then(Value::as_str) != Some(latest)
        || manifest
            .get("description")
            .is_some_and(|value| !value.is_string())
    {
        return Ok(body_failure(200, INVALID_METADATA));
    }
    let Some(manifest) = manifest.as_object_mut() else {
        return Ok(body_failure(200, INVALID_METADATA));
    };
    let mut metadata = json!({"name":manifest.remove("name"), "dist-tags":tags});
    if let Some(description) = manifest.remove("description") {
        metadata["description"] = description;
    }
    if json_size(&metadata, MAX_JSON).is_err() {
        return Ok(body_failure(200, "npm metadata exceeds 4 MiB"));
    }
    // The two reads have independent cache policies. Do not publish a combined TTL.
    Ok(body_result(200, serde_json::to_vec(&metadata)?))
}

fn take_json(response: &mut ProxyResponse) -> Option<Value> {
    match response.result.content.as_mut_slice() {
        [ContentBlock::Json { json }] => Some(json.take()),
        _ => None,
    }
}

fn concrete_version(version: &str) -> bool {
    if version.is_empty()
        || version.len() > 256
        || !version
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b".+-".contains(&byte))
    {
        return false;
    }
    let mut core = version
        .split(['-', '+'])
        .next()
        .unwrap_or_default()
        .split('.');
    (0..3).all(|_| {
        core.next()
            .is_some_and(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
    }) && core.next().is_none()
}

#[cfg(test)]
mod tests;
