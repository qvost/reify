//! Bounded, same-origin OpenAPI discovery. Observed REST operations take precedence.
use crate::{cluster, prune, words::snake};
use reify_core::{
    ReifyError,
    domain::{BodyEncoding, CapturedFrame, CompiledTool, ResourceType, is_mutating_method},
};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use url::Url;

const MAX_SPEC_BYTES: usize = 1024 * 1024;
const MAX_SCHEMA_BYTES: usize = 64 * 1024;
const MAX_CANDIDATES: usize = 128;
const MAX_PARAMETERS: usize = 128;

fn invalid() -> ReifyError {
    ReifyError::SchemaValidationError("invalid, cyclic or oversized OpenAPI document/schema".into())
}

// Count tree allocations and conservatively account for JSON string escaping.
// Check before cloning or serializing any untrusted document or expanded schema.
struct Budget {
    bytes: usize,
    nodes: usize,
}
impl Budget {
    fn charge(&mut self, bytes: usize) -> Result<(), ReifyError> {
        self.bytes = self.bytes.checked_sub(bytes).ok_or_else(invalid)?;
        self.nodes = self.nodes.checked_sub(1).ok_or_else(invalid)?;
        Ok(())
    }
    fn value(&mut self, value: &Value, depth: usize) -> Result<(), ReifyError> {
        if depth > 64 {
            return Err(invalid());
        }
        self.charge(32)?;
        match value {
            Value::String(s) => self.charge(s.len().saturating_mul(6))?,
            Value::Array(values) => {
                for value in values {
                    self.value(value, depth + 1)?;
                }
            }
            Value::Object(values) => {
                for (key, value) in values {
                    self.charge(key.len().saturating_mul(6))?;
                    self.value(value, depth + 1)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
}

pub(crate) fn is_document(frame: &CapturedFrame) -> bool {
    frame.response_body.as_ref().is_some_and(|body| {
        body.is_object() && (body.get("openapi").is_some() || body.get("swagger").is_some())
    })
}
fn safe_url(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https")
        && url.username().is_empty()
        && url.password().is_none()
        // Spec URLs with query strings may contain credentials or signatures.
        && url.query().is_none()
        && url.fragment().is_none()
}

struct Resolver<'a> {
    document: &'a Value,
    budget: Budget,
}
impl<'a> Resolver<'a> {
    fn new(document: &'a Value) -> Self {
        Self {
            document,
            budget: Budget {
                bytes: MAX_SCHEMA_BYTES,
                nodes: 4096,
            },
        }
    }
    fn schema(&mut self, value: &Value) -> Result<Value, ReifyError> {
        let schema = self.inline(value, 0, &mut Vec::new())?;
        jsonschema::meta::validate(&schema).map_err(|_| invalid())?;
        Ok(schema)
    }
    fn inline(
        &mut self,
        value: &Value,
        depth: usize,
        references: &mut Vec<String>,
    ) -> Result<Value, ReifyError> {
        if depth > 32 {
            return Err(invalid());
        }
        self.budget.charge(16)?;
        if value.is_boolean() {
            return Ok(value.clone());
        }
        let object = value.as_object().ok_or_else(invalid)?;
        let referenced = if let Some(reference) = object.get("$ref") {
            let reference = reference.as_str().ok_or_else(invalid)?;
            if !(reference.starts_with("#/components/schemas/")
                || reference.starts_with("#/definitions/"))
                || references.len() >= 16
                || references.iter().any(|seen| seen == reference)
            {
                return Err(invalid());
            }
            let target = self.document.pointer(&reference[1..]).ok_or_else(invalid)?;
            references.push(reference.to_owned());
            let resolved = self.inline(target, depth + 1, references)?;
            references.pop();
            Some(resolved)
        } else {
            None
        };
        let mut result = Map::new();
        for (key, value) in object {
            self.budget.charge(key.len().saturating_mul(6))?;
            let resolved = match key.as_str() {
                "properties" | "patternProperties" | "dependentSchemas" => {
                    let mut properties = Map::new();
                    for (name, schema) in value.as_object().ok_or_else(invalid)? {
                        self.budget.charge(name.len().saturating_mul(6))?;
                        properties
                            .insert(name.clone(), self.inline(schema, depth + 1, references)?);
                    }
                    Value::Object(properties)
                }
                "items"
                | "additionalProperties"
                | "unevaluatedProperties"
                | "contains"
                | "propertyNames"
                | "not"
                | "if"
                | "then"
                | "else" => self.inline(value, depth + 1, references)?,
                "allOf" | "anyOf" | "oneOf" | "prefixItems" => Value::Array(
                    value
                        .as_array()
                        .ok_or_else(invalid)?
                        .iter()
                        .map(|schema| self.inline(schema, depth + 1, references))
                        .collect::<Result<_, _>>()?,
                ),
                "type" | "enum" | "const" | "required" | "minimum" | "maximum"
                | "exclusiveMinimum" | "exclusiveMaximum" | "multipleOf" | "minLength"
                | "maxLength" | "pattern" | "format" | "minItems" | "maxItems" | "uniqueItems"
                | "minProperties" | "maxProperties" | "dependentRequired" | "minContains"
                | "maxContains" => {
                    self.budget.value(value, 0)?;
                    value.clone()
                }
                "$dynamicRef" | "$recursiveRef" => return Err(invalid()),
                // Defaults, examples, identifiers and annotations are not execution data.
                _ => continue,
            };
            result.insert(key.clone(), resolved);
        }
        // Swagger/OpenAPI 3.0 use boolean exclusivity rather than numeric bounds.
        for (exclusive, bound) in [
            ("exclusiveMinimum", "minimum"),
            ("exclusiveMaximum", "maximum"),
        ] {
            if let Some(flag) = result.get(exclusive).and_then(Value::as_bool) {
                result.remove(exclusive);
                if flag {
                    let value = result.remove(bound).ok_or_else(invalid)?;
                    result.insert(exclusive.into(), value);
                }
            }
        }
        let mut schema = Value::Object(result);
        if let Some(referenced) = referenced {
            schema = if schema.as_object().is_some_and(Map::is_empty) {
                referenced
            } else {
                json!({"allOf":[referenced, schema]})
            };
        }
        if object.get("nullable") == Some(&Value::Bool(true)) {
            schema = json!({"anyOf":[schema,{"type":"null"}]});
        }
        Ok(schema)
    }
}

// Parameter and request-body references are separate from JSON Schema references.
fn object_ref<'a>(document: &'a Value, mut value: &'a Value) -> Result<&'a Value, ReifyError> {
    let mut seen = BTreeSet::new();
    while let Some(reference) = value.get("$ref") {
        let reference = reference.as_str().ok_or_else(invalid)?;
        if seen.len() >= 16
            || ![
                "#/components/parameters/",
                "#/components/requestBodies/",
                "#/parameters/",
            ]
            .iter()
            .any(|prefix| reference.starts_with(prefix))
            || !seen.insert(reference)
        {
            return Err(invalid());
        }
        value = document.pointer(&reference[1..]).ok_or_else(invalid)?;
    }
    value.as_object().ok_or_else(invalid)?;
    Ok(value)
}

fn path_names(path: &str) -> Result<Vec<&str>, ReifyError> {
    if path.len() > 2048
        || !path.starts_with('/')
        || path.starts_with("//")
        || path
            .bytes()
            .any(|b| b.is_ascii_control() || b"?#\\".contains(&b))
    {
        return Err(invalid());
    }
    let mut names = Vec::new();
    for segment in path.split('/') {
        let decoded = percent_encoding::percent_decode_str(segment)
            .decode_utf8()
            .map_err(|_| invalid())?;
        if decoded == "." || decoded == ".." || decoded.bytes().any(|b| b.is_ascii_control()) {
            return Err(invalid());
        }
        if let Some(name) = segment.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
            if name.is_empty()
                || name.len() > 128
                || !name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
                || names.contains(&name)
            {
                return Err(invalid());
            }
            names.push(name);
            if names.len() > MAX_PARAMETERS {
                return Err(invalid());
            }
        } else if decoded.contains(['{', '}']) {
            return Err(invalid());
        }
    }
    Ok(names)
}
fn normalized(path: &str) -> String {
    path.split('/')
        .map(|segment| {
            if segment.starts_with('{') && segment.ends_with('}') {
                "{}"
            } else {
                segment
            }
        })
        .collect::<Vec<_>>()
        .join("/")
}
fn covered(
    frames: &[CapturedFrame],
    url: &Url,
    method: &str,
    path: &str,
    static_endpoints: &BTreeSet<(String, String, String)>,
) -> bool {
    frames.iter().any(|frame| {
        frame.url.origin() == url.origin()
            && frame.method.eq_ignore_ascii_case(method)
            && !frame.is_ssr_projection()
            && !frame.is_websocket()
            && !frame.is_graphql()
            && !is_document(frame)
            && frame.url.username().is_empty()
            && frame.url.password().is_none()
            && (frame.is_json_response()
                || frame
                    .response_headers
                    .get("x-reify-stream")
                    .is_some_and(|kind| kind == "sse")
                || (is_mutating_method(&frame.method)
                    && frame.request_body.is_some()
                    && BodyEncoding::from_headers(&frame.request_headers).is_some()))
            && (frame.url.path() == path
                || (!static_endpoints.contains(&(
                    frame.url.origin().ascii_serialization(),
                    method.to_owned(),
                    frame.url.path().to_owned(),
                )) && matches_path(path, frame.url.path())))
    })
}

fn matches_path(template: &str, observed: &str) -> bool {
    let mut observed = observed.split('/');
    for expected in template.split('/') {
        let Some(actual) = observed.next() else {
            return false;
        };
        if expected.starts_with('{') && expected.ends_with('}') {
            if actual.is_empty() {
                return false;
            }
        } else if expected != actual {
            return false;
        }
    }
    observed.next().is_none()
}

fn server(
    document: &Value,
    item: &Value,
    operation: &Value,
    source: &Url,
    swagger: bool,
) -> Result<Option<Url>, ReifyError> {
    if swagger {
        let base = document
            .get("basePath")
            .map(|v| v.as_str().ok_or_else(invalid))
            .transpose()?
            .unwrap_or("/");
        path_names(base)?;
        if base.contains(['{', '}']) {
            return Err(invalid());
        }
        let host = document
            .get("host")
            .map(|v| v.as_str().ok_or_else(invalid))
            .transpose()?;
        let schemes = document
            .get("schemes")
            .map(|v| v.as_array().ok_or_else(invalid))
            .transpose()?;
        if schemes
            .is_some_and(|schemes| !schemes.iter().any(|s| s.as_str() == Some(source.scheme())))
        {
            return Ok(None);
        }
        let mut url = if let Some(host) = host {
            Url::parse(&format!("{}://{host}/", source.scheme())).map_err(|_| invalid())?
        } else {
            source.join("/").map_err(|_| invalid())?
        };
        url.set_path(base);
        return Ok((safe_url(&url) && url.origin() == source.origin()).then_some(url));
    }
    let servers = operation
        .get("servers")
        .or_else(|| item.get("servers"))
        .or_else(|| document.get("servers"));
    let Some(servers) = servers else {
        return Ok(Some(source.join("/").map_err(|_| invalid())?));
    };
    let servers = servers
        .as_array()
        .filter(|s| s.len() <= 32)
        .ok_or_else(invalid)?;
    if servers.is_empty() {
        return Ok(Some(source.join("/").map_err(|_| invalid())?));
    }
    for server in servers {
        let value = server["url"].as_str().ok_or_else(invalid)?;
        if value.len() > 2048 || value.contains(['{', '}', '\\']) {
            continue;
        }
        let url = source.join(value).map_err(|_| invalid())?;
        if safe_url(&url) && url.origin() == source.origin() {
            return Ok(Some(url));
        }
    }
    Ok(None)
}

fn json_content(value: &Value) -> Result<Option<&Value>, ReifyError> {
    let content = value.as_object().ok_or_else(invalid)?;
    Ok(content
        .iter()
        .find(|(mime, _)| *mime == "application/json")
        .map(|(_, media)| media))
}
fn primitive(schema: &Value, path: bool) -> bool {
    matches!(
        schema["type"].as_str(),
        Some("string" | "integer" | "number")
    ) || (!path && schema["type"] == "boolean")
}

fn parameter_schema(
    resolver: &mut Resolver<'_>,
    parameter: &Value,
    swagger: bool,
) -> Result<Value, ReifyError> {
    if !swagger {
        return resolver.schema(&parameter["schema"]);
    }
    // Swagger places scalar schema keywords next to Parameter.required, a boolean.
    let schema = Value::Object(
        parameter
            .as_object()
            .ok_or_else(invalid)?
            .iter()
            .filter(|(key, _)| key.as_str() != "required")
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect(),
    );
    resolver.schema(&schema)
}
fn synthetic_frame(source: &CapturedFrame, url: Url, method: &str) -> CapturedFrame {
    CapturedFrame {
        id: source.id,
        url,
        method: method.into(),
        request_headers: HashMap::from([("content-type".into(), "application/json".into())]),
        request_body: None,
        status_code: 200,
        response_headers: HashMap::from([("content-type".into(), "application/json".into())]),
        response_body: None,
        timestamp: source.timestamp,
        resource_type: ResourceType::Fetch,
    }
}

/// A generated frame and the declared schemas that cannot be induced from samples.
pub(crate) struct Candidate {
    pub frame: CapturedFrame,
    input: Value,
    template: String,
    queries: HashMap<String, String>,
}
fn candidate(
    source: &CapturedFrame,
    document: &Value,
    item: &Value,
    operation: &Value,
    endpoint: (Url, &str),
    method: &str,
    swagger: bool,
) -> Result<Option<Candidate>, ReifyError> {
    let (mut url, path) = endpoint;
    let mut parameters = BTreeMap::new();
    for owner in [item, operation] {
        if let Some(values) = owner.get("parameters") {
            let values = values
                .as_array()
                .filter(|v| v.len() <= MAX_PARAMETERS)
                .ok_or_else(invalid)?;
            let mut seen = BTreeSet::new();
            for value in values {
                let value = object_ref(document, value)?;
                let name = value["name"]
                    .as_str()
                    .filter(|name| !name.is_empty() && name.len() <= 128)
                    .ok_or_else(invalid)?;
                let location = value["in"].as_str().ok_or_else(invalid)?;
                if !seen.insert((location, name)) {
                    return Err(invalid());
                }
                parameters.insert((location, name), value);
            }
        }
    }
    if parameters.len() > MAX_PARAMETERS {
        return Err(invalid());
    }
    let mut resolver = Resolver::new(document);
    let mut properties = Map::new();
    let mut required = BTreeSet::new();
    let mut used = BTreeSet::from(["body".to_owned()]);
    let mut template_path = path.to_owned();
    for name in path_names(path)? {
        let argument = snake(name);
        if !used.insert(argument.clone()) {
            return Err(invalid());
        }
        let schema = if let Some(parameter) = parameters.get(&("path", name)) {
            if parameter
                .get("style")
                .is_some_and(|style| style != "simple")
            {
                return Ok(None);
            }
            if parameter.get("required") != Some(&Value::Bool(true)) {
                return Err(invalid());
            }
            parameter_schema(&mut resolver, parameter, swagger)?
        } else {
            json!({"type":"string"})
        };
        if !primitive(&schema, true) {
            return Ok(None);
        }
        properties.insert(argument.clone(), schema);
        required.insert(argument.clone());
        template_path = template_path.replace(&format!("{{{name}}}"), &format!("{{{argument}}}"));
    }
    let mut queries = HashMap::new();
    let mut body = None;
    for ((location, name), parameter) in parameters {
        let mandatory = parameter
            .get("required")
            .map(|v| v.as_bool().ok_or_else(invalid))
            .transpose()?
            .unwrap_or(false);
        match location {
            "path" => {
                if !path_names(path)?.contains(&name) {
                    return Err(invalid());
                }
            }
            "query" => {
                let mut schema = parameter_schema(&mut resolver, parameter, swagger)?;
                let array = schema["type"] == "array" && primitive(&schema["items"], false);
                if !(primitive(&schema, false) || array)
                    || (!swagger
                        && (parameter.get("style").is_some_and(|s| s != "form")
                            || (array && parameter.get("explode") == Some(&Value::Bool(false)))))
                    || (swagger && array && parameter["collectionFormat"] != "multi")
                {
                    return Ok(None);
                }
                // Repeated-key serialization emits no query parameter for an empty array.
                if mandatory && array && schema["minItems"].as_f64().is_none_or(|min| min < 1.0) {
                    schema["minItems"] = json!(1);
                }
                let base = snake(name);
                let mut argument = base.clone();
                let mut suffix = 2;
                if used.contains(&argument) {
                    argument = format!("query_{base}");
                }
                while used.contains(&argument) {
                    argument = format!("query_{base}_{suffix}");
                    suffix += 1;
                }
                used.insert(argument.clone());
                if mandatory {
                    required.insert(argument.clone());
                }
                properties.insert(argument.clone(), schema);
                queries.insert(argument, name.into());
            }
            "body" if swagger => {
                if body.is_some() {
                    return Err(invalid());
                }
                body = Some((resolver.schema(&parameter["schema"])?, mandatory));
            }
            "header" | "cookie" if !mandatory => {}
            _ => return Ok(None),
        }
    }
    if swagger && body.is_some() {
        if let Some(consumes) = operation
            .get("consumes")
            .or_else(|| document.get("consumes"))
        {
            let consumes = consumes.as_array().ok_or_else(invalid)?;
            if !consumes.iter().any(|v| v == "application/json") {
                return Ok(None);
            }
        }
    } else if !swagger && let Some(value) = operation.get("requestBody") {
        let value = object_ref(document, value)?;
        let Some(media) = json_content(&value["content"])? else {
            return Ok(None);
        };
        body = Some((
            resolver.schema(&media["schema"])?,
            value
                .get("required")
                .map(|v| v.as_bool().ok_or_else(invalid))
                .transpose()?
                .unwrap_or(false),
        ));
    }
    let has_body = body.is_some();
    if let Some((schema, mandatory)) = body {
        properties.insert("body".into(), schema);
        if mandatory {
            required.insert("body".to_owned());
        }
    }
    url.set_query(None);
    let mut frame = synthetic_frame(source, url, method);
    frame.request_body = has_body.then(|| json!({}));
    let input = json!({"$schema":"https://json-schema.org/draft/2020-12/schema", "type":"object",
        "properties":properties, "required":required, "additionalProperties":false});
    Budget {
        bytes: MAX_SCHEMA_BYTES,
        nodes: 4096,
    }
    .value(&input, 0)?;
    jsonschema::meta::validate(&input).map_err(|_| invalid())?;
    Ok(Some(Candidate {
        template: format!(
            "{}{}",
            frame.url.origin().ascii_serialization(),
            template_path
        ),
        frame,
        input,
        queries,
    }))
}

/// Discover at most 128 uncovered operations, ordered independently of capture order.
pub(crate) fn discover(
    frames: &[CapturedFrame],
    scope: &Url,
) -> Result<Vec<Candidate>, ReifyError> {
    let mut sources: BTreeMap<&str, &CapturedFrame> = BTreeMap::new();
    for frame in frames {
        if frame.url.origin() != scope.origin()
            || !safe_url(&frame.url)
            || !(200..300).contains(&frame.status_code)
            || frame.is_ssr_projection()
            || frame.is_websocket()
            || !frame.is_json_response()
            || !is_document(frame)
        {
            continue;
        }
        Budget {
            bytes: MAX_SPEC_BYTES,
            nodes: 32768,
        }
        .value(frame.response_body.as_ref().ok_or_else(invalid)?, 0)?;
        if let Some(previous) = sources.insert(frame.url.as_str(), frame)
            && previous.response_body != frame.response_body
        {
            return Err(invalid());
        }
        if sources.len() > 16 {
            return Err(invalid());
        }
    }
    let mut result = BTreeMap::new();
    for source in sources.into_values() {
        let document = source.response_body.as_ref().ok_or_else(invalid)?;
        let swagger = document.get("swagger").is_some();
        if (swagger && document["swagger"] != "2.0")
            || (!swagger
                && !document["openapi"].as_str().is_some_and(|v| {
                    let parts: Vec<_> = v.split('.').collect();
                    parts.len() == 3
                        && parts[0] == "3"
                        && parts[1..].iter().all(|part| {
                            !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit())
                        })
                }))
            || (swagger && document.get("openapi").is_some())
        {
            return Err(invalid());
        }
        let paths = document["paths"]
            .as_object()
            .filter(|paths| paths.len() <= 1024)
            .ok_or_else(invalid)?;
        let mut static_endpoints = BTreeSet::new();
        for (path, item) in paths {
            if path.starts_with("x-") || path.contains('{') {
                continue;
            }
            path_names(path)?;
            for method in ["GET", "POST", "PUT", "PATCH", "DELETE"] {
                if let Some(operation) = item.get(method.to_ascii_lowercase())
                    && let Some(mut url) = server(document, item, operation, &source.url, swagger)?
                {
                    url.set_path(&format!("{}{}", url.path().trim_end_matches('/'), path));
                    static_endpoints.insert((
                        url.origin().ascii_serialization(),
                        method.to_owned(),
                        url.path().to_owned(),
                    ));
                }
            }
        }
        for (path, item) in paths {
            if path.starts_with("x-") {
                continue;
            }
            path_names(path)?;
            item.as_object().ok_or_else(invalid)?;
            for method in ["GET", "POST", "PUT", "PATCH", "DELETE"] {
                let Some(operation) = item.get(method.to_ascii_lowercase()) else {
                    continue;
                };
                operation.as_object().ok_or_else(invalid)?;
                let Some(mut url) = server(document, item, operation, &source.url, swagger)? else {
                    continue;
                };
                let full_path = format!("{}{}", url.path().trim_end_matches('/'), path);
                path_names(&full_path)?;
                url.set_path(&full_path);
                // Canonicalize static segments just as captured URLs do, while
                // retaining the schema's path parameter placeholders.
                let full_path = url.path().replace("%7B", "{").replace("%7D", "}");
                let key = (
                    url.origin().ascii_serialization(),
                    method.to_owned(),
                    normalized(&full_path),
                );
                if result.contains_key(&key)
                    || covered(frames, &url, method, &full_path, &static_endpoints)
                {
                    continue;
                }
                // Use prune's actual exclusions before expanding schemas or consuming the cap.
                let probe = synthetic_frame(source, url.clone(), method);
                let clusters = cluster::cluster_frames(std::slice::from_ref(&probe));
                if prune::score(&clusters[0], None)?.noise {
                    continue;
                }
                if let Some(candidate) = candidate(
                    source,
                    document,
                    item,
                    operation,
                    (url, &full_path),
                    method,
                    swagger,
                )? {
                    result.insert(key, candidate);
                    if result.len() >= MAX_CANDIDATES {
                        return Ok(result.into_values().collect());
                    }
                }
            }
        }
    }
    Ok(result.into_values().collect())
}

// Url percent-encodes braces. Restore the schema template before ranking/naming;
// execution interpolation continues to use the ordinary REST compiler.
pub(crate) fn prepare_clusters<'a>(
    groups: &mut Vec<cluster::EndpointCluster<'a>>,
    candidates: &'a [Candidate],
) {
    // Declared static numeric/date paths must not merge through REST's inferred
    // ID heuristic, either with one another or with observed endpoint families.
    for candidate in candidates {
        for mut group in cluster::cluster_frames(std::slice::from_ref(&candidate.frame)) {
            if let Some(path) = candidate.template.strip_prefix(&group.origin) {
                group.path_template = path.to_owned();
            }
            groups.push(group);
        }
    }
}
fn generated_candidate<'a>(
    group: &cluster::EndpointCluster<'_>,
    candidates: &'a [Candidate],
) -> Option<&'a Candidate> {
    candidates.iter().find(|candidate| {
        group
            .frames
            .iter()
            .any(|frame| std::ptr::eq(*frame, &candidate.frame))
    })
}

/// Apply schemas only to frames created by this discovery invocation.
/// A captured response cannot impersonate a candidate by supplying a header.
pub(crate) fn enrich(
    tool: &mut CompiledTool,
    group: &cluster::EndpointCluster<'_>,
    candidates: &[Candidate],
) -> Result<(), ReifyError> {
    let Some(candidate) = generated_candidate(group, candidates) else {
        return Ok(());
    };
    tool.definition.input_schema = candidate.input.clone();
    tool.execution.upstream_url_template = candidate.template.clone();
    tool.execution.query_param_mappings = candidate.queries.clone();
    tool.execution.path_parameter_defaults.clear();
    tool.execution.body_template = candidate
        .frame
        .request_body
        .as_ref()
        .map(|_| json!("{body}"));
    if let Some(metadata) = &mut tool.definition.metadata {
        metadata.tags.retain(|tag| tag != "observed");
        metadata.tags.push("openapi".into());
        metadata.source_endpoint = Some(candidate.template.clone());
    }
    tool.definition.validate()
}
