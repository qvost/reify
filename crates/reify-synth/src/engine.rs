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
    /// Relevant endpoint tools, generated workflows, or static-document tools.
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
    /// Synthesize tools for the target, using semantic document tools for explicit
    /// document goals or when there are no relevant captures.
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
        self.synthesize_with_documents(target, frames, auth, final_url, &[])
    }

    /// Compile granular readers for verified same-origin document crawl results.
    pub fn synthesize_with_documents(
        &self,
        target: &Target,
        frames: &[CapturedFrame],
        auth: &AuthContext,
        final_url: &Url,
        documents: &[Url],
    ) -> Result<SynthOutput, ReifyError> {
        let start = Instant::now();
        Target::from_url_with_allowed_api_hosts(
            target.url.clone(),
            target.goal.clone(),
            target.allowed_api_hosts.clone(),
        )?;
        // Only HTTPS www/apex aliases with the same effective port may change
        // origin. Unrelated navigation targets must not receive page credentials.
        let www_canonical = target.url.scheme() == "https"
            && final_url.scheme() == "https"
            && target.url.port_or_known_default() == final_url.port_or_known_default()
            && final_url.username().is_empty()
            && final_url.password().is_none()
            && target
                .url
                .domain()
                .zip(final_url.domain())
                .is_some_and(|(a, b)| {
                    a.strip_prefix("www.").unwrap_or(a) == b.strip_prefix("www.").unwrap_or(b)
                });
        let page_url = if final_url.origin() == target.url.origin() || www_canonical {
            final_url
        } else {
            &target.url
        };
        let scope = Target::from_url_with_allowed_api_hosts(
            page_url.clone(),
            target.goal.clone(),
            target.allowed_api_hosts.clone(),
        )?;
        // Page readers must not be replaced by incidental API traffic.
        let frames = if scope.is_document_goal() {
            &[]
        } else {
            frames
        };
        let discovered = crate::graphql::discover(frames, &scope.url, &scope.allowed_api_hosts)?;
        let openapi = crate::openapi::discover(
            frames,
            &scope.url,
            &scope.allowed_api_hosts,
            scope.goal.as_deref(),
        )?;
        let scoped: Vec<_> = frames
            .iter()
            .chain(discovered.iter())
            .filter(|f| {
                // A REST input named `query` also matches the broad GraphQL
                // transport heuristic. It must never authorize unmarked HTML.
                // Supported observed mutation bodies retain their existing path.
                let supported_mutation = reify_core::domain::is_mutating_method(&f.method)
                    && f.request_body.is_some()
                    && reify_core::domain::BodyEncoding::from_headers(&f.request_headers).is_some();
                let html = f.response_headers.iter().any(|(name, value)| {
                    let mime = value.split(';').next().unwrap_or("").trim();
                    name.eq_ignore_ascii_case("content-type")
                        && (mime.eq_ignore_ascii_case("text/html")
                            || mime.eq_ignore_ascii_case("application/xhtml+xml"))
                });
                if html && !compiler::is_verified_form(f) && !supported_mutation {
                    return false;
                }
                if f.is_ssr_projection()
                    || crate::openapi::is_document(f)
                    || f.response_body
                        .as_ref()
                        .is_some_and(|body| body.pointer("/data/__schema").is_some())
                {
                    return false;
                }
                let (Some(host), Some(candidate)) = (scope.url.host_str(), f.url.host_str()) else {
                    return false;
                };
                (reify_core::security::is_first_party_host(host, candidate)
                    || reify_core::security::is_allowed_api_origin(
                        &scope.url,
                        &f.url,
                        &scope.allowed_api_hosts,
                    ))
                    && (f.is_websocket()
                        || f.is_json_response()
                        || f.is_graphql()
                        || compiler::is_verified_form(f)
                        || f.response_headers
                            .get("x-reify-stream")
                            .is_some_and(|kind| kind == "sse")
                        || supported_mutation)
            })
            .collect();
        let mut clusters = cluster::cluster_refs(scoped);
        crate::openapi::prepare_clusters(&mut clusters, &openapi);
        let selected = prune::select_with_fields(&clusters, scope.goal.as_deref(), |cluster| {
            crate::openapi::declared_fields(cluster, &openapi)
        })?;
        let mut tools = Vec::new();
        let mut workflow_sources = Vec::new();
        let mut names = BTreeSet::new();
        for cluster in selected {
            let base = prune::tool_name(cluster);
            let mut name = base.clone();
            let mut suffix = 2;
            while !names.insert(name.clone()) {
                name = format!("{base}_{suffix}");
                suffix += 1;
            }
            let graphql_schema = cluster
                .frames
                .first()
                .and_then(|frame| crate::graphql::schema_for(frames, frame));
            let anonymous_api = cluster.frames.first().is_some_and(|frame| {
                frame.url.origin() != scope.url.origin()
                    && reify_core::security::is_allowed_api_origin(
                        &scope.url,
                        &frame.url,
                        &scope.allowed_api_hosts,
                    )
            });
            let mut tool = compiler::compile_with_graphql_schema(
                cluster,
                auth,
                name,
                graphql_schema,
                scope.goal.as_deref(),
            )?;
            crate::openapi::enrich(&mut tool, cluster, &openapi, auth)?;
            if anonymous_api {
                if tool.is_mutation {
                    continue;
                }
                // Known page secrets still redact schemas and observed defaults.
                // The allowlisted API executes independently of page auth.
                tool.execution.required_auth_keys.clear();
            }
            // A captured workflow needs explicit query inputs to preserve the
            // observed request's intent, even when the endpoint allows omission.
            let mut workflow_source = tool.clone();
            for (argument, upstream) in &tool.execution.query_param_mappings {
                if cluster.query_parameters.contains_key(upstream)
                    && let Some(required) =
                        workflow_source.definition.input_schema["required"].as_array_mut()
                    && !required.contains(&json!(argument))
                {
                    required.push(json!(argument));
                }
            }
            workflow_sources.push(workflow_source);
            tools.push(tool);
        }
        if !tools.is_empty() {
            let mut workflows = crate::workflow::synthesize_captured(frames, &workflow_sources)?;
            // Keep endpoint requiredness unchanged in the pinned source tools;
            // the workflow's explicit bindings define its own input contract.
            for workflow in &mut workflows {
                if let Some(pipeline) = &mut workflow.execution.pipeline {
                    for step in &mut pipeline.steps {
                        if let Some(source) = tools
                            .iter()
                            .find(|tool| tool.definition.name == step.tool.definition.name)
                        {
                            let mut source = source.clone();
                            crate::workflow::strip_observed_examples(&mut source);
                            step.tool = source;
                        }
                    }
                }
            }
            tools.extend(workflows);
        }
        if tools.is_empty() {
            tools = synthesize_document_tools(page_url).into();
            let mut pages: Vec<_> = documents
                .iter()
                .filter(|url| {
                    url.origin() == page_url.origin()
                        && url.username().is_empty()
                        && url.password().is_none()
                        && url.query().is_none()
                        && url.fragment().is_none()
                        && *url != page_url
                })
                .collect();
            pages.sort_by(|a, b| a.as_str().cmp(b.as_str()));
            pages.dedup();
            let mut names: BTreeSet<_> = tools
                .iter()
                .map(|tool| tool.definition.name.clone())
                .collect();
            for url in pages.into_iter().take(8) {
                let mut tool = tools[0].clone();
                tool.execution.upstream_url_template = url.as_str().into();
                let mut path_name = crate::words::snake(url.path());
                path_name.truncate(96);
                let base = format!("read_{path_name}_page");
                let mut name = base.clone();
                let mut suffix = 2;
                while !names.insert(name.clone()) {
                    name = format!("{base}_{suffix}");
                    suffix += 1;
                }
                tool.definition.name = name;
                tool.definition.description = format!(
                    "Read the discovered document at {} as Markdown. Supports optional section filtering.",
                    url.path()
                );
                tools.push(tool);
            }
        }
        let primary_tool_name = tools[0].definition.name.clone();
        Ok(SynthOutput {
            tools,
            primary_tool_name,
            synthesis_duration_ms: start.elapsed().as_millis().min(u64::MAX as u128) as u64,
        })
    }
}

fn synthesize_document_tools(url: &Url) -> [CompiledTool; 4] {
    let execution = ExecutionSpec {
        pipeline: None,
        websocket: None,
        body_encoding: Default::default(),
        upstream_url_template: url.as_str().into(),
        http_method: "GET".into(),
        read_only_post: false,
        query_param_mappings: Default::default(),
        path_parameter_defaults: Default::default(),
        body_template: None,
        required_auth_keys: Vec::new(),
    };
    [
        (
            "read_document",
            "Read page Markdown (optional section filter).",
            ToolKind::DocumentReader,
            json!({"section": {"type": "string", "description": "Optional heading or section title."}}),
        ),
        (
            "list_links",
            "List outbound page links.",
            ToolKind::LinkExtractor,
            json!({}),
        ),
        (
            "get_contact_points",
            "Extract contact emails and social links.",
            ToolKind::ContactExtractor,
            json!({}),
        ),
        (
            "inspect_page",
            "Fetch page Markdown, links, and contacts once.",
            ToolKind::DocumentInspector,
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
            output_schema: None,
        },
        execution_mode,
        execution: execution.clone(),
    })
}
