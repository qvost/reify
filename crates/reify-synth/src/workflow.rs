//! Compile explicit recipes into immutable, bounded sequential execution plans.
use crate::compiler::PreparedTool;
use reify_core::{
    ReifyError,
    domain::{
        CapturedFrame, CompiledTool, ExecutionSpec, ToolKind,
        workflow::{
            self, JsonPath, WorkflowBinding, WorkflowRecipe, WorkflowRecipeStep, WorkflowSource,
            WorkflowSpec, WorkflowStep, json_size,
        },
    },
    mcp::{ToolDefinition, ToolMetadata},
};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};

fn invalid(message: &str) -> ReifyError {
    ReifyError::SchemaValidationError(message.into())
}

fn observed_tool(tool: &CompiledTool) -> bool {
    tool.definition
        .metadata
        .as_ref()
        .is_some_and(|metadata| metadata.tags.iter().any(|tag| tag == "observed"))
}

fn strip_examples(schema: &mut Value) {
    match schema {
        Value::Object(object) => {
            object.remove("examples");
            for value in object.values_mut() {
                strip_examples(value);
            }
        }
        Value::Array(values) => {
            for value in values {
                strip_examples(value);
            }
        }
        _ => {}
    }
}

/// Keep captured request values out of workflow schemas that pin observed tools.
pub fn strip_observed_examples(tool: &mut CompiledTool) {
    if !observed_tool(tool) {
        return;
    }
    strip_examples(&mut tool.definition.input_schema);
    if let Some(schema) = &mut tool.definition.output_schema {
        strip_examples(schema);
    }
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
        let mut source_tool = (*tool).clone();
        strip_observed_examples(&mut source_tool);
        steps.push(WorkflowStep {
            id: step.id.clone(),
            tool: source_tool,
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
                "{} Runs {} steps sequentially; fails fast.{}",
                recipe.description,
                pipeline.steps.len(),
                if is_mutation {
                    " Mutates state; prior writes do not roll back."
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
            read_only_post: false,
            query_param_mappings: Default::default(),
            path_parameter_defaults: Default::default(),
            body_template: None,
            required_auth_keys: Vec::new(),
        },
    };
    PreparedTool::new(&tool)?;
    Ok(tool)
}

type Dependencies = BTreeMap<Vec<String>, (usize, JsonPath)>;
type BuiltStepArguments = (Value, Vec<WorkflowBinding>, Option<Value>);

struct CapturedStep<'a> {
    frame: &'a CapturedFrame,
    tool: &'a CompiledTool,
}

struct ResponseLeaf {
    value: Value,
    path: JsonPath,
    names: Vec<String>,
}

struct RequestField {
    value: Value,
    target: Vec<String>,
    names: Vec<String>,
}

/// Compile macros only where adjacent successful REST exchanges show an exact,
/// semantically named response value reused by the next request.
pub(crate) fn synthesize_captured(
    frames: &[CapturedFrame],
    tools: &[CompiledTool],
) -> Result<Vec<CompiledTool>, ReifyError> {
    let mut ordered: Vec<_> = frames
        .iter()
        .filter(|frame| {
            matches!(frame.url.scheme(), "http" | "https")
                && !frame.is_websocket()
                && !frame.is_graphql()
                && !frame.is_ssr_projection()
        })
        .collect();
    ordered.sort_by(|a, b| {
        a.timestamp
            .cmp(&b.timestamp)
            .then_with(|| a.url.as_str().cmp(b.url.as_str()))
            .then_with(|| a.method.cmp(&b.method))
    });

    let steps: Vec<_> = ordered
        .into_iter()
        .map(|frame| {
            let step = (!benign_intervening_read(frame))
                .then(|| captured_step(frame, tools))
                .flatten();
            (frame, step)
        })
        .collect();
    let mut names: BTreeSet<_> = tools
        .iter()
        .map(|tool| tool.definition.name.clone())
        .collect();
    let mut workflows = Vec::new();
    let mut chain: Vec<CapturedStep<'_>> = Vec::new();
    let mut edges = Vec::new();
    for (frame, step) in steps {
        let Some(step) = step else {
            if benign_intervening_read(frame) {
                continue;
            }
            flush_chain(&mut chain, &mut edges, tools, &mut names, &mut workflows)?;
            continue;
        };
        if !chain.is_empty() {
            if !chain
                .iter()
                .any(|existing| existing.tool.definition.name == step.tool.definition.name)
                && let Some(dependencies) = dependencies(&chain, &step)?
            {
                edges.push(dependencies);
                chain.push(step);
                if chain.len() == WorkflowSpec::MAX_STEPS {
                    flush_chain(&mut chain, &mut edges, tools, &mut names, &mut workflows)?;
                }
                continue;
            }
            flush_chain(&mut chain, &mut edges, tools, &mut names, &mut workflows)?;
        }
        chain.push(step);
    }
    flush_chain(&mut chain, &mut edges, tools, &mut names, &mut workflows)?;
    Ok(workflows)
}

fn benign_intervening_read(frame: &CapturedFrame) -> bool {
    frame.method.eq_ignore_ascii_case("GET")
        && frame.request_body.is_none()
        && (200..300).contains(&frame.status_code)
        && frame.url.path_segments().is_some_and(|mut segments| {
            segments
                .rfind(|segment| !segment.is_empty())
                .is_some_and(|segment| matches!(segment, "config" | "me"))
        })
}

fn flush_chain<'a>(
    chain: &mut Vec<CapturedStep<'a>>,
    edges: &mut Vec<Dependencies>,
    tools: &[CompiledTool],
    names: &mut BTreeSet<String>,
    output: &mut Vec<CompiledTool>,
) -> Result<(), ReifyError> {
    if chain.len() >= 2 && output.len() < 5 {
        let tool = compile_captured_chain(chain, edges, tools)?;
        if let Some(mut tool) = tool {
            let base = tool.definition.name.clone();
            let mut name = base.clone();
            let mut suffix = 2;
            while !names.insert(name.clone()) {
                name = format!("{base}_{suffix}");
                suffix += 1;
            }
            tool.definition.name = name;
            output.push(tool);
        }
    }
    chain.clear();
    edges.clear();
    Ok(())
}

fn captured_step<'a>(
    frame: &'a CapturedFrame,
    tools: &'a [CompiledTool],
) -> Option<CapturedStep<'a>> {
    let matches: Vec<_> = tools
        .iter()
        .filter(|tool| tool_matches_frame(tool, frame))
        .collect();
    let [tool] = matches.as_slice() else {
        return None;
    };
    if !(200..300).contains(&frame.status_code)
        || !frame.is_json_response()
        || !frame
            .response_body
            .as_ref()
            .is_some_and(|body| body.is_object() || body.is_array())
        || frame.request_body.is_some()
            && reify_core::domain::BodyEncoding::from_headers(&frame.request_headers)
                != Some(reify_core::domain::BodyEncoding::Json)
        || tool.execution.body_encoding != reify_core::domain::BodyEncoding::Json
        || tool
            .execution
            .body_template
            .as_ref()
            .is_some_and(|body| body.as_str() != Some("{body}"))
    {
        return None;
    }
    Some(CapturedStep { frame, tool })
}

fn tool_matches_frame(tool: &CompiledTool, frame: &CapturedFrame) -> bool {
    if tool.execution_mode != ToolKind::WireRpc
        || tool.execution.pipeline.is_some()
        || !tool
            .execution
            .http_method
            .eq_ignore_ascii_case(&frame.method)
    {
        return false;
    }
    let Some((scheme, rest)) = tool.execution.upstream_url_template.split_once("://") else {
        return false;
    };
    let authority_end = rest.find('/').unwrap_or(rest.len());
    let origin = format!("{scheme}://{}", &rest[..authority_end]);
    if origin != frame.url.origin().ascii_serialization() {
        return false;
    }
    let template_path = rest
        .get(authority_end..)
        .unwrap_or("/")
        .split(['?', '#'])
        .next()
        .unwrap_or("/");
    let template: Vec<_> = template_path.split('/').collect();
    let actual: Vec<_> = frame.url.path().split('/').collect();
    template.len() == actual.len()
        && template.iter().zip(actual).all(|(expected, observed)| {
            expected.starts_with('{') && expected.ends_with('}') || *expected == observed
        })
}

fn dependencies(
    previous: &[CapturedStep<'_>],
    next: &CapturedStep<'_>,
) -> Result<Option<Dependencies>, ReifyError> {
    let request = request_fields(next)?;
    if request.is_empty() {
        return Ok(None);
    }
    let mut result = Dependencies::new();
    let mut responses: Vec<Option<Vec<ResponseLeaf>>> = previous.iter().map(|_| None).collect();
    for field in request {
        let mut matches = Vec::new();
        for (index, step) in previous.iter().enumerate() {
            if step.frame.url.origin() != next.frame.url.origin() {
                continue;
            }
            let Some(body) = &step.frame.response_body else {
                continue;
            };
            // Populate only when the original field/step traversal reaches this body.
            let response = match &mut responses[index] {
                Some(response) => response,
                slot @ None => {
                    let mut response = Vec::new();
                    collect_response_leaves(body, "$".into(), Vec::new(), 0, &mut response)?;
                    slot.insert(response)
                }
            };
            matches.extend(response.iter().filter_map(|leaf| {
                let score = relationship_score(&leaf.names, &field.names);
                (same_observed_value(&leaf.value, &field.value) && score > 0)
                    .then(|| (score, index, leaf.path.clone()))
            }));
        }
        let best = matches.iter().map(|(score, _, _)| *score).max();
        let best_matches: Vec<_> = matches
            .into_iter()
            .filter(|(score, _, _)| Some(*score) == best)
            .collect();
        if let [(_, source, path)] = best_matches.as_slice()
            && !result.contains_key(&field.target)
        {
            result.insert(field.target, (*source, path.clone()));
        }
    }
    Ok((!result.is_empty()).then_some(result))
}

fn collect_response_leaves(
    value: &Value,
    path: String,
    names: Vec<String>,
    depth: usize,
    output: &mut Vec<ResponseLeaf>,
) -> Result<(), ReifyError> {
    #[cfg(test)]
    dependency_tests::record_response_visit(value, depth);
    // An unrelated response branch outside JSONPath's addressable bounds must
    // not invalidate the ordinary tools or prevent a valid captured dependency.
    if path.len() > 1024 || depth > 64 {
        return Ok(());
    }
    match value {
        Value::Object(object) => {
            for (key, value) in object {
                let mut child_names = names.clone();
                child_names.push(key.clone());
                collect_response_leaves(
                    value,
                    format!("{}{}", path, json_path_member(key)),
                    child_names,
                    depth + 1,
                    output,
                )?;
            }
        }
        Value::Array(values) => {
            for (index, value) in values.iter().enumerate() {
                collect_response_leaves(
                    value,
                    format!("{path}[{index}]"),
                    names.clone(),
                    depth + 1,
                    output,
                )?;
            }
        }
        Value::Null | Value::Bool(_) => {}
        value => output.push(ResponseLeaf {
            value: value.clone(),
            path: JsonPath::parse(&path)?,
            names,
        }),
    }
    Ok(())
}

fn request_fields(step: &CapturedStep<'_>) -> Result<Vec<RequestField>, ReifyError> {
    let mut result = Vec::new();
    let template = &step.tool.execution.upstream_url_template;
    let Some((_, rest)) = template.split_once("://") else {
        return Ok(result);
    };
    let path_start = rest.find('/').unwrap_or(rest.len());
    let expected: Vec<_> = rest[path_start..]
        .split(['?', '#'])
        .next()
        .unwrap_or("/")
        .split('/')
        .collect();
    let actual: Vec<_> = step.frame.url.path().split('/').collect();
    for (expected, observed) in expected.iter().zip(actual) {
        if let (Some(argument), true) = (
            expected
                .strip_prefix('{')
                .and_then(|part| part.strip_suffix('}')),
            expected.starts_with('{'),
        ) {
            let Some(value) = percent_encoding::percent_decode_str(observed)
                .decode_utf8()
                .ok()
            else {
                continue;
            };
            result.push(RequestField {
                value: Value::String(value.into_owned()),
                target: vec![argument.into()],
                names: vec![argument.into()],
            });
        }
    }
    for (key, value) in step.frame.url.query_pairs() {
        if let Some((argument, _)) = step
            .tool
            .execution
            .query_param_mappings
            .iter()
            .find(|(_, upstream)| *upstream == key.as_ref())
        {
            result.push(RequestField {
                value: Value::String(value.into_owned()),
                target: vec![argument.clone()],
                names: vec![argument.clone()],
            });
        }
    }
    if let (Some(Value::Object(body)), Some(schema)) = (
        step.frame.request_body.as_ref(),
        step.tool
            .definition
            .input_schema
            .pointer("/properties/body"),
    ) {
        collect_request_body_fields(
            &Value::Object(body.clone()),
            schema,
            vec!["body".into()],
            &mut result,
        );
    }
    Ok(result)
}

fn collect_request_body_fields(
    value: &Value,
    schema: &Value,
    path: Vec<String>,
    output: &mut Vec<RequestField>,
) {
    match value {
        Value::Object(object) => {
            for (key, value) in object {
                let Some(child_schema) = schema.pointer(&format!(
                    "/properties/{}",
                    crate::compiler::pointer_escape(key)
                )) else {
                    continue;
                };
                let mut child_path = path.clone();
                child_path.push(key.clone());
                collect_request_body_fields(value, child_schema, child_path, output);
            }
        }
        Value::Array(_) | Value::Null | Value::Bool(_) => {}
        value => output.push(RequestField {
            value: value.clone(),
            target: path.clone(),
            names: path,
        }),
    }
}

fn same_observed_value(left: &Value, right: &Value) -> bool {
    left == right
        || left
            .as_str()
            .zip(right.as_number())
            .is_some_and(|(string, number)| string == number.to_string())
        || right
            .as_str()
            .zip(left.as_number())
            .is_some_and(|(string, number)| string == number.to_string())
}

fn relationship_score(source: &[String], target: &[String]) -> usize {
    let Some(source) = source.last() else {
        return 0;
    };
    let source = crate::words::tokens(source);
    if source.is_empty() {
        return 0;
    }
    let target: Vec<_> = target
        .iter()
        .flat_map(|name| crate::words::tokens(name))
        .collect();
    if target.ends_with(&source) {
        source.len()
    } else {
        0
    }
}

fn json_path_member(name: &str) -> String {
    if !name.is_empty()
        && name.bytes().enumerate().all(|(index, byte)| {
            byte == b'_' || byte.is_ascii_alphanumeric() && (index > 0 || !byte.is_ascii_digit())
        })
    {
        format!(".{name}")
    } else {
        format!(
            "[{}]",
            serde_json::to_string(name).unwrap_or_else(|_| "\"\"".into())
        )
    }
}

fn compile_captured_chain(
    chain: &[CapturedStep<'_>],
    edges: &[Dependencies],
    tools: &[CompiledTool],
) -> Result<Option<CompiledTool>, ReifyError> {
    if chain.len() < 2 || edges.len() + 1 != chain.len() {
        return Ok(None);
    }
    let ids = unique_step_ids(chain);
    let mut input_properties = Map::new();
    let mut input_required = Vec::new();
    let mut steps = Vec::with_capacity(chain.len());
    for (index, captured) in chain.iter().enumerate() {
        let dependencies: BTreeMap<Vec<String>, WorkflowSource> = if index == 0 {
            BTreeMap::new()
        } else {
            edges[index - 1]
                .iter()
                .map(|(target, (source, path))| {
                    (
                        target.clone(),
                        WorkflowSource::Step {
                            step: ids[*source].clone(),
                            path: path.clone(),
                        },
                    )
                })
                .collect()
        };
        let Some((arguments, bindings, schema)) =
            build_step_arguments(captured, &ids[index], &dependencies)?
        else {
            return Ok(None);
        };
        if let Some(mut schema) = schema {
            if observed_tool(captured.tool) {
                strip_examples(&mut schema);
            }
            input_properties.insert(ids[index].clone(), schema);
            input_required.push(Value::String(ids[index].clone()));
        }
        steps.push(WorkflowRecipeStep {
            id: ids[index].clone(),
            tool: captured.tool.definition.name.clone(),
            arguments,
            bindings,
        });
    }
    let base = format!(
        "workflow_{}",
        chain
            .last()
            .map(|step| step.tool.definition.name.as_str())
            .unwrap_or("sequence")
    );
    let mut name = base.chars().take(64).collect::<String>();
    while name.ends_with('_') {
        name.pop();
    }
    if name.is_empty() || !workflow::valid_name(&name) {
        return Ok(None);
    }
    let output = WorkflowSource::Step {
        step: ids
            .last()
            .cloned()
            .ok_or_else(|| invalid("captured workflow is empty"))?,
        path: JsonPath::parse("$")?,
    };
    let recipe = WorkflowRecipe {
        name,
        description: "Run captured workflow.".into(),
        input_schema: json!({
            "type":"object",
            "properties":Value::Object(input_properties),
            "required":input_required,
            "additionalProperties":false,
        }),
        steps,
        output,
    };
    Ok(compile(&recipe, tools).ok())
}

fn unique_step_ids(chain: &[CapturedStep<'_>]) -> Vec<String> {
    let mut used = BTreeSet::new();
    chain
        .iter()
        .map(|step| {
            let mut id = crate::words::snake(&step.tool.definition.name);
            id.truncate(48);
            if id.is_empty() || !id.as_bytes()[0].is_ascii_alphabetic() && !id.starts_with('_') {
                id.insert_str(0, "step_");
            }
            let base = id.clone();
            let mut suffix = 2;
            while !used.insert(id.clone()) {
                id = format!("{base}_{suffix}");
                suffix += 1;
            }
            id
        })
        .collect()
}

fn build_step_arguments(
    captured: &CapturedStep<'_>,
    step_id: &str,
    dependencies: &BTreeMap<Vec<String>, WorkflowSource>,
) -> Result<Option<BuiltStepArguments>, ReifyError> {
    let schema = &captured.tool.definition.input_schema;
    let Some(properties) = schema.get("properties").and_then(Value::as_object) else {
        return Ok(None);
    };
    let required: BTreeSet<_> = schema
        .get("required")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let mut argument_values = Map::new();
    let mut bindings = Vec::new();
    let mut input_properties = Map::new();
    let mut input_required = Vec::new();
    let mut argument_names: BTreeSet<String> = required.iter().map(|name| (*name).into()).collect();
    argument_names.extend(dependencies.keys().filter_map(|path| path.first().cloned()));
    for name in argument_names {
        let Some(argument_schema) = properties.get(&name) else {
            return Ok(None);
        };
        if name == "body" {
            let Some(body) = captured.frame.request_body.as_ref() else {
                return Ok(None);
            };
            if !body.is_object()
                || argument_schema.get("type").and_then(Value::as_str) != Some("object")
            {
                return Ok(None);
            }
            let mut path = vec![name.clone()];
            let Some((body_argument, body_schema)) = build_body_argument(
                body,
                argument_schema,
                &mut path,
                step_id,
                dependencies,
                &mut bindings,
            )?
            else {
                return Ok(None);
            };
            argument_values.insert(name.clone(), body_argument);
            if let Some(body_schema) = body_schema {
                input_properties.insert(name.clone(), body_schema);
                input_required.push(Value::String(name));
            }
            continue;
        }
        let path = vec![name.clone()];
        if let Some(source) = dependencies.get(&path) {
            argument_values.insert(name.clone(), Value::Null);
            bindings.push(WorkflowBinding {
                target: format!("/{}", crate::compiler::pointer_escape(&name)),
                source: source.clone(),
            });
        } else if required.contains(name.as_str()) {
            argument_values.insert(name.clone(), Value::Null);
            input_properties.insert(name.clone(), argument_schema.clone());
            input_required.push(Value::String(name.clone()));
            bindings.push(WorkflowBinding {
                target: format!("/{}", crate::compiler::pointer_escape(&name)),
                source: WorkflowSource::Input {
                    path: input_path(step_id, &[name.as_str()])?,
                },
            });
        }
    }
    let step_schema = (!input_properties.is_empty()).then(|| {
        json!({
            "type":"object",
            "properties":Value::Object(input_properties),
            "required":input_required,
            "additionalProperties":false,
        })
    });
    Ok(Some((
        Value::Object(argument_values),
        bindings,
        step_schema,
    )))
}

fn build_body_argument(
    sample: &Value,
    schema: &Value,
    path: &mut Vec<String>,
    step_id: &str,
    dependencies: &BTreeMap<Vec<String>, WorkflowSource>,
    bindings: &mut Vec<WorkflowBinding>,
) -> Result<Option<(Value, Option<Value>)>, ReifyError> {
    if let Some(source) = dependencies.get(path) {
        bindings.push(WorkflowBinding {
            target: format!(
                "/{}",
                path.iter()
                    .map(|part| crate::compiler::pointer_escape(part))
                    .collect::<Vec<_>>()
                    .join("/")
            ),
            source: source.clone(),
        });
        return Ok(Some((Value::Null, None)));
    }
    let (Some(sample_object), Some(schema_properties)) = (
        sample.as_object(),
        schema.get("properties").and_then(Value::as_object),
    ) else {
        bindings.push(WorkflowBinding {
            target: format!(
                "/{}",
                path.iter()
                    .map(|part| crate::compiler::pointer_escape(part))
                    .collect::<Vec<_>>()
                    .join("/")
            ),
            source: WorkflowSource::Input {
                path: input_path(
                    step_id,
                    &path.iter().map(String::as_str).collect::<Vec<_>>(),
                )?,
            },
        });
        return Ok(Some((Value::Null, Some(schema.clone()))));
    };
    let required: BTreeSet<_> = schema
        .get("required")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let mut names: BTreeSet<String> = required.iter().map(|name| (*name).into()).collect();
    names.extend(
        dependencies
            .keys()
            .filter(|target| target.len() > path.len() && target.starts_with(path))
            .map(|target| target[path.len()].clone()),
    );
    let mut arguments = Map::new();
    let mut input_properties = Map::new();
    let mut input_required = Vec::new();
    for name in names {
        let (Some(value), Some(child_schema)) =
            (sample_object.get(&name), schema_properties.get(&name))
        else {
            return Ok(None);
        };
        path.push(name.clone());
        let Some((child_argument, child_input_schema)) =
            build_body_argument(value, child_schema, path, step_id, dependencies, bindings)?
        else {
            path.pop();
            return Ok(None);
        };
        path.pop();
        arguments.insert(name.clone(), child_argument);
        if let Some(child_input_schema) = child_input_schema {
            input_properties.insert(name.clone(), child_input_schema);
            if required.contains(name.as_str()) {
                input_required.push(Value::String(name));
            }
        }
    }
    let input_schema = (!input_properties.is_empty()).then(|| {
        json!({
            "type":"object",
            "properties":Value::Object(input_properties),
            "required":input_required,
            "additionalProperties":false,
        })
    });
    Ok(Some((Value::Object(arguments), input_schema)))
}

fn input_path(step_id: &str, parts: &[&str]) -> Result<JsonPath, ReifyError> {
    let mut path = format!("$.{}", step_id);
    for part in parts {
        path.push_str(&json_path_member(part));
    }
    JsonPath::parse(&path)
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

#[cfg(test)]
mod dependency_tests;
