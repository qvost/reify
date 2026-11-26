//! Task-scoped deterministic orchestration.
use crate::{cluster, compiler, prune};
use reify_core::{
    ReifyError,
    domain::{AuthContext, CapturedFrame, CompiledTool, ExecutionSpec, Target, ToolKind},
    mcp::ToolDefinition,
};
use serde_json::json;
use std::{collections::BTreeSet, time::Instant};
use url::Url;

/// Compiled task tools in rank order; the first is the primary recommendation.
#[derive(Debug)]
pub struct SynthOutput {
    /// Up to five relevant endpoint tools, or three document tools.
    pub tools: Vec<CompiledTool>,
    /// Name of the highest-ranked tool, always present in `tools`.
    pub primary_tool_name: String,
    /// Wall-clock compilation duration; excluded from deterministic content.
    pub synthesis_duration_ms: u64,
}
/// Stateless compiler; no browser, network, or runtime is required.
#[derive(Debug, Default, Clone, Copy)]
pub struct SynthEngine;
impl SynthEngine {
    /// Construct a stateless compiler.
    pub fn new() -> Self {
        Self
    }
    /// Synthesize tools for the target, using semantic document tools when there
    /// are no relevant captures.
    pub fn synthesize(
        &self,
        target: &Target,
        frames: &[CapturedFrame],
        auth: &AuthContext,
    ) -> Result<SynthOutput, ReifyError> {
        self.synthesize_for_page(target, frames, auth, &target.url)
    }

    /// Scope captures to the navigated page and preserve its exact URL for
    /// document requests, including canonical trailing slashes.
    pub fn synthesize_for_page(
        &self,
        target: &Target,
        frames: &[CapturedFrame],
        auth: &AuthContext,
        final_url: &Url,
    ) -> Result<SynthOutput, ReifyError> {
        let start = Instant::now();
        Target::new(target.url.as_str(), target.goal.clone())?;
        // A navigation may finish on a different origin. Document tools must
        // never replay the original page credentials to that redirect target.
        let page_url = if final_url.origin() == target.url.origin() {
            final_url
        } else {
            &target.url
        };
        let scope = Target::from_url(page_url.clone(), target.goal.clone())?;
        let scoped: Vec<_> = frames
            .iter()
            .filter(|f| {
                if f.is_ssr_projection() {
                    return false;
                }
                let (Some(host), Some(candidate)) = (scope.url.host_str(), f.url.host_str()) else {
                    return false;
                };
                (host == candidate
                    || (scope.url.domain().is_some()
                        && candidate
                            .strip_suffix(host)
                            .is_some_and(|s| s.ends_with('.'))))
                    && (f.is_json_response()
                        || f.is_graphql()
                        || (reify_core::domain::is_mutating_method(&f.method)
                            && f.request_body.is_some()
                            && reify_core::domain::BodyEncoding::from_headers(&f.request_headers)
                                .is_some()))
            })
            .collect();
        let clusters = cluster::cluster_refs(scoped);
        let selected = prune::select(&clusters, scope.goal.as_deref());
        let mut tools = Vec::new();
        let mut names = BTreeSet::new();
        for cluster in selected {
            let base = prune::tool_name(cluster);
            let mut name = base.clone();
            let mut suffix = 2;
            while !names.insert(name.clone()) {
                name = format!("{base}_{suffix}");
                suffix += 1;
            }
            tools.push(compiler::compile(cluster, auth, name)?);
        }
        if tools.is_empty() {
            tools = synthesize_document_tools(page_url).into();
        }
        let primary_tool_name = tools[0].definition.name.clone();
        Ok(SynthOutput {
            tools,
            primary_tool_name,
            synthesis_duration_ms: start.elapsed().as_millis().min(u64::MAX as u128) as u64,
        })
    }
}

fn synthesize_document_tools(url: &Url) -> [CompiledTool; 3] {
    let execution = ExecutionSpec {
        body_encoding: Default::default(),
        upstream_url_template: url.as_str().into(),
        http_method: "GET".into(),
        query_param_mappings: Default::default(),
        path_parameter_defaults: Default::default(),
        body_template: None,
        required_auth_keys: Vec::new(),
    };
    [
        (
            "read_document",
            "Extracts clean, token-pruned markdown text from the document (stripping scripts, styling, cookie banners, and navigation). Supports optional section filtering.",
            ToolKind::DocumentReader,
            json!({"section": {"type": "string", "description": "Optional heading or section title to focus on."}}),
        ),
        (
            "list_links",
            "Extracts structured outbound links, research publications, articles, and navigation paths discovered on the page.",
            ToolKind::LinkExtractor,
            json!({}),
        ),
        (
            "get_contact_points",
            "Extracts verified contact emails (mailto:), social profiles, and communication links discovered on this site.",
            ToolKind::ContactExtractor,
            json!({}),
        ),
    ]
    .map(|(name, description, execution_mode, properties)| CompiledTool {
        is_mutation: false,
        definition: ToolDefinition {
            name: name.into(),
            description: description.into(),
            input_schema: json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object",
                "properties": properties,
                "additionalProperties": false,
            }),
            metadata: None,
        },
        execution_mode,
        execution: execution.clone(),
    })
}
