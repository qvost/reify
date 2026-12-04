//! Small declarative wire format; arbitrary schemas/validators are not admitted.
use super::{ReifyError, invalid, validate_transport_url};
use crate::{
    domain::{CompiledTool, ExecutionSpec, is_mutating_method},
    mcp::{ToolDefinition, ToolMetadata},
};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use url::Url;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ProfileWire {
    pub version: u32,
    pub domain: String,
    pub revision: u64,
    pub issued_at: i64,
    pub expires_at: i64,
    pub name: String,
    pub description: String,
    tools: Vec<ToolWire>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ToolWire {
    name: String,
    description: String,
    method: String,
    endpoint: String,
    keywords: Vec<String>,
    parameters: Vec<Parameter>,
    body_template: Option<Value>,
    #[serde(default)]
    required_auth_keys: Vec<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Parameter {
    name: String,
    #[serde(rename = "type")]
    kind: Primitive,
    description: String,
    required: bool,
    binding: Binding,
}
#[derive(Clone, Copy, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Primitive {
    String,
    Integer,
    Number,
    Boolean,
}
impl Primitive {
    fn name(self) -> &'static str {
        match self {
            Self::String => "string",
            Self::Integer => "integer",
            Self::Number => "number",
            Self::Boolean => "boolean",
        }
    }
}
#[derive(Deserialize)]
#[serde(tag = "in", rename_all = "lowercase", deny_unknown_fields)]
enum Binding {
    Path,
    Query { name: String },
    Body,
}

fn text(value: &str, max: usize) -> bool {
    !value.trim().is_empty()
        && value.len() <= max
        && !value.chars().any(|c| {
            c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
}
fn argument(value: &str) -> bool {
    value.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
}

pub(super) fn compile(
    profile: &ProfileWire,
    origins: &HashSet<String>,
    key_id: &str,
) -> Result<(Vec<CompiledTool>, Vec<Vec<String>>), ReifyError> {
    if !text(&profile.name, 128)
        || !text(&profile.description, 2048)
        || profile.tools.is_empty()
        || profile.tools.len() > 32
    {
        return Err(invalid("invalid profile name, description or tool count"));
    }
    let mut names = HashSet::new();
    let mut tools = Vec::new();
    let mut keywords = Vec::new();
    for tool in &profile.tools {
        if !argument(&tool.name)
            || tool.name == "reify"
            || !names.insert(&tool.name)
            || !text(&tool.description, 2048)
            || tool.parameters.len() > 32
            || tool.keywords.is_empty()
            || tool.keywords.len() > 32
            || tool
                .keywords
                .iter()
                .any(|word| !text(word, 64) || !word.chars().all(char::is_alphanumeric))
            || !["GET", "HEAD", "OPTIONS", "POST", "PUT", "PATCH", "DELETE"]
                .contains(&tool.method.as_str())
        {
            return Err(invalid(
                "invalid or duplicate tool, method, parameter count or keywords",
            ));
        }
        let (url, path_parameters) = endpoint(&tool.endpoint)?;
        if !origins.contains(&url.origin().ascii_serialization()) {
            return Err(invalid(
                "API origin is outside the signing key's local scope",
            ));
        }
        let mut body_parameters = HashSet::new();
        if let Some(body) = &tool.body_template {
            if matches!(tool.method.as_str(), "GET" | "HEAD" | "OPTIONS") {
                return Err(invalid("read methods cannot contain a body template"));
            }
            let mut nodes = 0;
            body_bindings(body, 0, &mut nodes, &mut body_parameters)?;
        }
        let mut properties = Map::new();
        let mut required = Vec::new();
        let mut query_parameters = HashMap::new();
        let mut query_names: HashSet<String> =
            url.query_pairs().map(|(key, _)| key.into_owned()).collect();
        let mut used_paths = HashSet::new();
        let mut used_body = HashSet::new();
        for parameter in &tool.parameters {
            if !argument(&parameter.name)
                || properties.contains_key(&parameter.name)
                || !text(&parameter.description, 1024)
            {
                return Err(invalid("invalid or duplicate parameter"));
            }
            match &parameter.binding {
                Binding::Path => {
                    if !path_parameters.contains(&parameter.name)
                        || !parameter.required
                        || parameter.kind == Primitive::Boolean
                    {
                        return Err(invalid(
                            "path parameters must be required strings or numbers with a matching placeholder",
                        ));
                    }
                    used_paths.insert(parameter.name.clone());
                }
                Binding::Query { name } => {
                    if !text(name, 128) || !query_names.insert(name.clone()) {
                        return Err(invalid("invalid, duplicate or shadowed query parameter"));
                    }
                    query_parameters.insert(parameter.name.clone(), name.clone());
                }
                Binding::Body => {
                    if !body_parameters.contains(&parameter.name) || !parameter.required {
                        return Err(invalid(
                            "body parameters must be required and have matching template references",
                        ));
                    }
                    used_body.insert(parameter.name.clone());
                }
            }
            properties.insert(
                parameter.name.clone(),
                json!({"type": parameter.kind.name(), "description": parameter.description}),
            );
            if parameter.required {
                required.push(Value::String(parameter.name.clone()));
            }
        }
        if used_paths != path_parameters || used_body != body_parameters {
            return Err(invalid(
                "template placeholder has no matching parameter binding",
            ));
        }
        if tool.required_auth_keys.len() > 16 {
            return Err(invalid("too many required credential keys"));
        }
        let mut required_auth_keys = Vec::new();
        for name in &tool.required_auth_keys {
            if name.len() > 128
                || name != &name.to_ascii_lowercase()
                || http::header::HeaderName::from_bytes(name.as_bytes()).is_err()
                || required_auth_keys.contains(name)
            {
                return Err(invalid("invalid or duplicate credential key"));
            }
            required_auth_keys.push(name.clone());
        }
        let is_mutation = is_mutating_method(&tool.method);
        let mut tags = vec![
            "community".into(),
            "signed-profile".into(),
            tool.method.to_ascii_lowercase(),
            format!("profile:{}", profile.domain),
            format!("revision:{}", profile.revision),
            format!("key:{key_id}"),
        ];
        if is_mutation {
            tags.push("mutation".into());
        }
        let compiled = CompiledTool {
            is_mutation,
            execution_mode: Default::default(),
            definition: ToolDefinition {
                name: tool.name.clone(),
                description: tool.description.clone(),
                input_schema: json!({"$schema":"https://json-schema.org/draft/2020-12/schema", "type":"object",
                    "properties":properties, "required":required, "additionalProperties":false}),
                output_schema: None,
                metadata: Some(ToolMetadata {
                    tags,
                    source_endpoint: Some(tool.endpoint.clone()),
                }),
            },
            execution: ExecutionSpec {
                pipeline: None,
                websocket: None,
                body_encoding: Default::default(),
                upstream_url_template: tool.endpoint.clone(),
                http_method: tool.method.clone(),
                read_only_post: false,
                query_param_mappings: query_parameters,
                path_parameter_defaults: HashMap::new(),
                body_template: tool.body_template.clone(),
                required_auth_keys,
            },
        };
        compiled.definition.validate()?;
        tools.push(compiled);
        keywords.push(
            tool.keywords
                .iter()
                .map(|keyword| keyword.to_lowercase())
                .collect(),
        );
    }
    Ok((tools, keywords))
}

fn endpoint(value: &str) -> Result<(Url, HashSet<String>), ReifyError> {
    if value.len() > 4096 || value.chars().any(char::is_whitespace) || value.contains('\\') {
        return Err(invalid("invalid endpoint template"));
    }
    let path_end = value.find('?').unwrap_or(value.len());
    let (scheme, authority_path) = value[..path_end]
        .split_once("://")
        .ok_or_else(|| invalid("invalid endpoint template"))?;
    if !matches!(scheme, "http" | "https") {
        return Err(invalid("invalid endpoint scheme"));
    }
    let (authority, path) = authority_path
        .split_once('/')
        .ok_or_else(|| invalid("endpoint must include a path"))?;
    if authority.contains(['{', '}']) || value[path_end..].contains(['{', '}']) {
        return Err(invalid(
            "endpoint placeholders are allowed only in path segments",
        ));
    }
    let mut parameters = HashSet::new();
    let mut sample = value.to_owned();
    for segment in path.split('/') {
        if segment.contains(['{', '}']) {
            let name = segment
                .strip_prefix('{')
                .and_then(|segment| segment.strip_suffix('}'))
                .filter(|name| argument(name))
                .ok_or_else(|| invalid("invalid path placeholder"))?;
            parameters.insert(name.to_owned());
            sample = sample.replace(segment, "reify-parameter");
        }
    }
    let url = Url::parse(&sample).map_err(|_| invalid("invalid endpoint URL"))?;
    validate_transport_url(&url)?;
    if url.as_str() != sample {
        return Err(invalid("endpoint must be a canonical URL"));
    }
    Ok((url, parameters))
}

fn body_bindings(
    value: &Value,
    depth: usize,
    nodes: &mut usize,
    names: &mut HashSet<String>,
) -> Result<(), ReifyError> {
    *nodes += 1;
    if depth > 16 || *nodes > 4096 {
        return Err(invalid("body template exceeds nesting or node limits"));
    }
    match value {
        Value::String(value) if value.starts_with('{') && value.ends_with('}') => {
            let name = &value[1..value.len() - 1];
            if !argument(name) {
                return Err(invalid("invalid body placeholder"));
            }
            names.insert(name.to_owned());
        }
        Value::Array(values) => {
            for value in values {
                body_bindings(value, depth + 1, nodes, names)?;
            }
        }
        Value::Object(values) => {
            for value in values.values() {
                body_bindings(value, depth + 1, nodes, names)?;
            }
        }
        _ => (),
    }
    Ok(())
}
