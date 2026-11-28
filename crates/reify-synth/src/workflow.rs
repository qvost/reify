//! Compile explicit recipes into immutable, bounded sequential execution plans.
use crate::compiler::PreparedTool;
use reify_core::{
    ReifyError,
    domain::{
        CompiledTool, ExecutionSpec, ToolKind,
        workflow::{self, WorkflowRecipe, WorkflowSource, WorkflowSpec, WorkflowStep, json_size},
    },
    mcp::{ToolDefinition, ToolMetadata},
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn invalid(message: &str) -> ReifyError {
    ReifyError::SchemaValidationError(message.into())
}

/// Resolve an explicit recipe against a mounted catalog. Captured response values
/// are never replayed, and causal dependencies are never inferred from coincidence.
pub fn compile(
    recipe: &WorkflowRecipe,
    tools: &[CompiledTool],
) -> Result<CompiledTool, ReifyError> {
    let mut remaining =
        WorkflowSpec::MAX_PLAN_BYTES - json_size(recipe, WorkflowSpec::MAX_RECIPE_BYTES)?;
    if !workflow::valid_name(&recipe.name)
        || recipe.name == "reify"
        || recipe.description.trim().is_empty()
        || recipe.description.len() > 4096
        || recipe.input_schema.get("type").and_then(Value::as_str) != Some("object")
        || !recipe
            .input_schema
            .get("properties")
            .is_some_and(Value::is_object)
        || !(2..=WorkflowSpec::MAX_STEPS).contains(&recipe.steps.len())
    {
        return Err(invalid(
            "invalid workflow name, description, input schema or step count",
        ));
    }
    let mut catalog = BTreeMap::new();
    for tool in tools {
        if catalog
            .insert(tool.definition.name.as_str(), tool)
            .is_some()
        {
            return Err(invalid("ambiguous source tool names"));
        }
    }
    let mut steps = Vec::with_capacity(recipe.steps.len());
    for step in &recipe.steps {
        let tool = catalog
            .get(step.tool.as_str())
            .ok_or_else(|| invalid("workflow source tool is not in this mount"))?;
        if tool.execution_mode != ToolKind::WireRpc || tool.execution.pipeline.is_some() {
            return Err(invalid(
                "workflow source tools must be ordinary HTTP JSON tools",
            ));
        }
        // Count each resolved occurrence before cloning large source schemas.
        remaining -= json_size(*tool, remaining)?;
        steps.push(WorkflowStep {
            id: step.id.clone(),
            tool: (*tool).clone(),
            arguments: step.arguments.clone(),
            bindings: step.bindings.clone(),
        });
    }
    let pipeline = WorkflowSpec {
        steps,
        output: recipe.output.clone(),
    };
    pipeline.validate()?;
    let is_mutation = pipeline.is_mutation();
    let tool = CompiledTool {
        is_mutation,
        execution_mode: ToolKind::Workflow,
        definition: ToolDefinition {
            name: recipe.name.clone(),
            description: format!(
                "{} Runs {} sequential HTTP steps in one call; stops on failure.{}",
                recipe.description,
                pipeline.steps.len(),
                if is_mutation {
                    " Causes upstream side effects. Earlier writes are not rolled back; do not retry an ambiguous result."
                } else {
                    ""
                }
            ),
            input_schema: recipe.input_schema.clone(),
            output_schema: Some(
                json!({"type":"object","properties":{"result":{},"completedSteps":{"type":"array","items":{"type":"string"},"maxItems":WorkflowSpec::MAX_STEPS}},"required":["result","completedSteps"],"additionalProperties":false}),
            ),
            metadata: Some(ToolMetadata {
                tags: if is_mutation {
                    vec!["workflow".into(), "mutation".into()]
                } else {
                    vec!["workflow".into()]
                },
                source_endpoint: None,
            }),
        },
        execution: ExecutionSpec {
            pipeline: Some(pipeline),
            websocket: None,
            body_encoding: Default::default(),
            upstream_url_template: String::new(),
            http_method: "WORKFLOW".into(),
            query_param_mappings: Default::default(),
            path_parameter_defaults: Default::default(),
            body_template: None,
            required_auth_keys: Vec::new(),
        },
    };
    PreparedTool::new(&tool)?;
    Ok(tool)
}

/// A resolved step paired with its reusable validator and renderer.
#[derive(Clone)]
pub struct PreparedStep {
    /// Immutable request construction and binding rules.
    pub step: WorkflowStep,
    /// Prepared single-request renderer.
    pub renderer: PreparedTool,
    output_validator: Option<jsonschema::Validator>,
}
impl PreparedStep {
    /// Validate an upstream JSON value when the source tool declares a schema.
    pub fn validate_response(&self, value: &Value) -> Result<(), ReifyError> {
        if let Some(validator) = &self.output_validator {
            validator
                .validate(value)
                .map_err(|_| invalid("workflow step output schema mismatch"))?;
        }
        Ok(())
    }
}
/// Runtime workflow data compiled once per mounted generation.
#[derive(Clone)]
pub struct PreparedWorkflow {
    /// Validated ordered requests, with no nested pipelines.
    pub steps: Vec<PreparedStep>,
    output: WorkflowSource,
    output_validator: jsonschema::Validator,
}
impl PreparedWorkflow {
    pub(crate) fn new(tool: &CompiledTool) -> Result<Self, ReifyError> {
        let pipeline = tool
            .execution
            .pipeline
            .as_ref()
            .ok_or_else(|| invalid("missing workflow pipeline"))?;
        pipeline.validate()?;
        let mut steps = Vec::with_capacity(pipeline.steps.len());
        for step in &pipeline.steps {
            // A binding can change a path/query/body value, never the destination
            // authority. Source tools, rather than caller URLs, define authority.
            let url = url::Url::parse(&step.tool.execution.upstream_url_template)
                .map_err(|_| invalid("invalid workflow step URL"))?;
            let authority = step
                .tool
                .execution
                .upstream_url_template
                .split_once("://")
                .map(|(_, rest)| rest.split(['/', '?', '#']).next().unwrap_or(""))
                .ok_or_else(|| invalid("invalid workflow authority"))?;
            if !matches!(url.scheme(), "http" | "https")
                || url.host_str().is_none()
                || !url.username().is_empty()
                || url.password().is_some()
                || url.fragment().is_some()
                || authority.contains(['{', '}'])
            {
                return Err(invalid(
                    "workflow step authority must be a fixed HTTP(S) destination",
                ));
            }
            let output_validator = step
                .tool
                .definition
                .output_schema
                .as_ref()
                .map(|schema| {
                    jsonschema::validator_for(schema)
                        .map_err(|_| invalid("invalid workflow step output schema"))
                })
                .transpose()?;
            steps.push(PreparedStep {
                step: step.clone(),
                renderer: PreparedTool::new(&step.tool)?,
                output_validator,
            });
        }
        let schema = tool
            .definition
            .output_schema
            .as_ref()
            .ok_or_else(|| invalid("workflow requires an output schema"))?;
        let output_validator = jsonschema::validator_for(schema)
            .map_err(|_| invalid("invalid workflow output schema"))?;
        Ok(Self {
            steps,
            output: pipeline.output.clone(),
            output_validator,
        })
    }
    /// Resolve every input dependency before dispatch. Fully known steps are also
    /// rendered up front so a bad later literal cannot follow an earlier write.
    pub fn preflight(&self, input: &Value) -> Result<(), ReifyError> {
        json_size(input, WorkflowSpec::MAX_ARGUMENT_BYTES)?;
        if matches!(self.output, WorkflowSource::Input { .. }) {
            select(&self.output, input, &[])?;
        }
        for step in &self.steps {
            let mut arguments = step.step.arguments.clone();
            for binding in &step.step.bindings {
                if matches!(binding.source, WorkflowSource::Input { .. }) {
                    replace(
                        &mut arguments,
                        &binding.target,
                        select(&binding.source, input, &[])?,
                    )?;
                }
            }
            if step
                .step
                .bindings
                .iter()
                .all(|binding| matches!(binding.source, WorkflowSource::Input { .. }))
            {
                step.renderer.render(&arguments)?;
            }
        }
        Ok(())
    }
    /// Resolve typed argument slots for one step using only successful responses.
    pub fn arguments(
        &self,
        index: usize,
        input: &Value,
        responses: &[Value],
    ) -> Result<Value, ReifyError> {
        let step = self
            .steps
            .get(index)
            .ok_or_else(|| invalid("invalid workflow step index"))?;
        let mut arguments = step.step.arguments.clone();
        for binding in &step.step.bindings {
            let source = select(&binding.source, input, &self.named(responses))?;
            replace(&mut arguments, &binding.target, source)?;
        }
        step.renderer.render(&arguments)?;
        Ok(arguments)
    }
    /// Build and validate the single final result; intermediate responses stay private.
    pub fn result(&self, input: &Value, responses: &[Value]) -> Result<Value, ReifyError> {
        let value = select(&self.output, input, &self.named(responses))?;
        let result = json!({"result":value,"completedSteps":self.steps.iter().take(responses.len()).map(|s| s.step.id.as_str()).collect::<Vec<_>>()});
        self.output_validator
            .validate(&result)
            .map_err(|_| invalid("workflow result violates its output schema"))?;
        Ok(result)
    }
    fn named<'a>(&'a self, responses: &'a [Value]) -> Vec<(&'a str, &'a Value)> {
        self.steps
            .iter()
            .zip(responses)
            .map(|(step, response)| (step.step.id.as_str(), response))
            .collect()
    }
}
fn select<'a>(
    source: &WorkflowSource,
    input: &'a Value,
    responses: &[(&str, &'a Value)],
) -> Result<&'a Value, ReifyError> {
    match source {
        WorkflowSource::Input { path } => path.select(input),
        WorkflowSource::Step { step, path } => path.select(
            responses
                .iter()
                .find(|(name, _)| *name == step)
                .map(|(_, value)| *value)
                .ok_or_else(|| invalid("workflow dependency has no successful response"))?,
        ),
    }
}
fn replace(arguments: &mut Value, target: &str, value: &Value) -> Result<(), ReifyError> {
    let limit = WorkflowSpec::MAX_ARGUMENT_BYTES;
    let size = json_size(arguments, limit)?;
    let previous = arguments
        .pointer(target)
        .ok_or_else(|| invalid("workflow binding slot is missing"))?;
    let size = size.saturating_sub(json_size(previous, limit)?);
    let replacement = json_size(value, limit.saturating_sub(size))?;
    if size.saturating_add(replacement) > limit {
        return Err(invalid("workflow arguments exceed byte limit"));
    }
    *arguments
        .pointer_mut(target)
        .ok_or_else(|| invalid("workflow binding slot is missing"))? = value.clone();
    Ok(())
}

/// Discoverable JSON Schema for explicit workflow authoring through MCP bootstrap.
pub fn recipe_schema() -> Value {
    // Reuse repeated sub-schemas rather than repeating the JSONPath, identifier,
    // and source definitions in every step. This remains a complete strict
    // schema; only its serialized representation is smaller.
    json!({
        "$id":"urn:reify:workflow-recipe",
        "type":"object",
        "$defs":{
            "name":{"type":"string","pattern":"^[A-Za-z_][A-Za-z0-9_]{0,63}$"},
            "path":{"type":"string","minLength":1,"maxLength":1024,"description":"Singular JSONPath: $, .member, [index], or [\"quoted member\"]. No wildcards, filters, slices, or recursion."},
            "source":{"oneOf":[
                {"type":"object","properties":{"from":{"const":"input"},"path":{"$ref":"#/$defs/path"}},"required":["from","path"],"additionalProperties":false},
                {"type":"object","properties":{"from":{"const":"step"},"step":{"$ref":"#/$defs/name"},"path":{"$ref":"#/$defs/path"}},"required":["from","step","path"],"additionalProperties":false}
            ]}
        },
        "properties":{
            "name":{"$ref":"#/$defs/name"},
            "description":{"type":"string","minLength":1,"maxLength":4096},
            "inputSchema":{"type":"object","description":"Object schema with properties for workflow inputs."},
            "steps":{"type":"array","minItems":2,"maxItems":WorkflowSpec::MAX_STEPS,"items":{
                "type":"object","properties":{
                    "id":{"$ref":"#/$defs/name"},
                    "tool":{"type":"string","minLength":1},
                    "arguments":{"type":"object","description":"Literal step arguments. Set each bound target to null."},
                    "bindings":{"type":"array","maxItems":WorkflowSpec::MAX_BINDINGS,"items":{
                        "type":"object","properties":{
                            "target":{"type":"string","minLength":1,"maxLength":1024},
                            "source":{"$ref":"#/$defs/source"}
                        },"required":["target","source"],"additionalProperties":false
                    }}
                },"required":["id","tool"],"additionalProperties":false
            }},
            "output":{"$ref":"#/$defs/source"}
        },
        "required":["name","description","inputSchema","steps","output"],
        "additionalProperties":false
    })
}
