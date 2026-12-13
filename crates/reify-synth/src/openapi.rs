//! Bounded, same-origin OpenAPI discovery. Observed REST operations take precedence.
use crate::{cluster, prune, words::snake};
use reify_core::{
    ReifyError,
    domain::{
        AuthContext, BodyEncoding, CapturedFrame, CompiledTool, ResourceType, is_mutating_method,
    },
};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use url::Url;

const MAX_SPEC_BYTES: usize = 1024 * 1024;
const MAX_SCHEMA_BYTES: usize = 64 * 1024;
const MAX_CANDIDATES: usize = 128;
const MAX_PARAMETERS: usize = 128;

#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct SchemaWork {
    expanded_nodes: usize,
    validations: usize,
    borrowed_nodes: usize,
}
#[cfg(test)]
thread_local! {
    static SCHEMA_WORK: std::cell::Cell<SchemaWork> = const {
        std::cell::Cell::new(SchemaWork { expanded_nodes: 0, validations: 0, borrowed_nodes: 0 })
    };
}
#[cfg(test)]
fn record_schema_work(record: impl FnOnce(&mut SchemaWork)) {
    SCHEMA_WORK.with(|cell| {
        let mut work = cell.get();
        record(&mut work);
        cell.set(work);
    });
}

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

fn schema_reference_target<'a>(
    document: &'a Value,
    reference: &str,
) -> Result<&'a Value, ReifyError> {
    if !(reference.starts_with("#/components/schemas/")
        || reference.starts_with("#/definitions/")
        || reference.starts_with("#/$defs/"))
    {
        return Err(invalid());
    }
    document.pointer(&reference[1..]).ok_or_else(invalid)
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
        #[cfg(test)]
        record_schema_work(|work| work.validations += 1);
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
        #[cfg(test)]
        record_schema_work(|work| work.expanded_nodes += 1);
        if value.is_boolean() {
            return Ok(value.clone());
        }
        let object = value.as_object().ok_or_else(invalid)?;
        let referenced = if let Some(reference) = object.get("$ref") {
            let reference = reference.as_str().ok_or_else(invalid)?;
            if references.len() >= 16 || references.iter().any(|seen| seen == reference) {
                return Err(invalid());
            }
            let target = schema_reference_target(self.document, reference)?;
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
                "examples" => Value::Array(safe_example_values(value)),
                "example" => continue,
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
        if let Some(example) = object.get("example") {
            let mut examples = schema["examples"].as_array().cloned().unwrap_or_default();
            examples.extend(safe_example_values(example));
            let examples: BTreeSet<_> = examples
                .into_iter()
                .filter_map(|example| example.as_str().map(str::to_owned))
                .collect();
            if !examples.is_empty() {
                schema["examples"] =
                    Value::Array(examples.into_iter().take(3).map(Value::String).collect());
            }
        }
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
                "#/components/responses/",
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
        if value.len() > 2048 || value.contains('\\') {
            continue;
        }
        let Some(value) = resolve_server_template(value, &server["variables"]) else {
            continue;
        };
        let url = source.join(&value).map_err(|_| invalid())?;
        if safe_url(&url) && url.origin() == source.origin() {
            return Ok(Some(url));
        }
    }
    Ok(None)
}

fn resolve_server_template(value: &str, variables: &Value) -> Option<String> {
    let mut result = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(start) = rest.find('{') {
        result.push_str(&rest[..start]);
        let after = rest.get(start + 1..)?;
        let end = after.find('}')?;
        let name = after.get(..end)?;
        if name.is_empty()
            || !name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        {
            return None;
        }
        let default = variables.get(name)?.get("default")?.as_str()?;
        if default.is_empty()
            || default.len() > 128
            || !default
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"._~-".contains(&byte))
        {
            return None;
        }
        result.push_str(default);
        rest = after.get(end + 1..)?;
    }
    result.push_str(rest);
    Some(result)
}

fn safe_example_values(value: &Value) -> Vec<Value> {
    let mut values = BTreeSet::new();
    let mut add = |value: &Value| {
        if let Some(value) = value
            .as_str()
            .filter(|value| reify_core::security::safe_example_string(value))
        {
            values.insert(value.to_owned());
        }
    };
    match value {
        Value::Array(items) => items.iter().for_each(&mut add),
        Value::Object(items) => items.values().for_each(|item| {
            if let Some(value) = item.get("value") {
                add(value);
            }
        }),
        _ => add(value),
    }
    values.into_iter().take(3).map(Value::String).collect()
}

fn media_encoding(media_type: &str) -> Option<BodyEncoding> {
    let media_type = media_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if media_type == "application/json"
        || media_type == "application/*+json"
        || media_type.starts_with("application/") && media_type.ends_with("+json")
    {
        Some(BodyEncoding::Json)
    } else if media_type == "application/x-www-form-urlencoded" {
        Some(BodyEncoding::FormUrlEncoded)
    } else {
        None
    }
}

fn json_content(value: &Value) -> Result<Option<(&Value, BodyEncoding)>, ReifyError> {
    let content = value.as_object().ok_or_else(invalid)?;
    let selected = content
        .iter()
        .filter_map(|(mime, media)| media_encoding(mime).map(|encoding| (media, encoding)))
        .min_by_key(|(_, encoding)| match encoding {
            BodyEncoding::Json => 0,
            BodyEncoding::FormUrlEncoded => 1,
            _ => 2,
        });
    Ok(selected)
}
fn primitive(schema: &Value, path: bool) -> bool {
    let allowed =
        |kind: &str| matches!(kind, "string" | "integer" | "number") || !path && kind == "boolean";
    match &schema["type"] {
        Value::String(kind) => allowed(kind),
        Value::Array(kinds) if !path => kinds.iter().all(|kind| kind.as_str().is_some_and(allowed)),
        _ => false,
    }
}

// Query strings have no JSON null representation. Omission is controlled by
// Parameter.required. Narrow only the supplied value, preserving sibling constraints.
fn query_value_schema(schema: &mut Value) -> Option<&mut Value> {
    if schema.get("type").is_none() {
        let keyword = ["anyOf", "oneOf"]
            .into_iter()
            .find(|key| schema.get(key).is_some())?;
        let alternatives = schema.get(keyword)?.as_array()?;
        if alternatives.len() != 2 {
            return None;
        }
        let null = alternatives
            .iter()
            .position(|branch| branch["type"] == "null")?;
        if schema.as_object()?.len() == 1 {
            *schema = schema
                .get_mut(keyword)?
                .as_array_mut()?
                .swap_remove(1 - null);
            return query_value_schema(schema);
        }
        let alternatives = schema.get_mut(keyword)?.as_array_mut()?;
        alternatives.swap_remove(null);
        return query_value_schema(alternatives.first_mut()?);
    }
    let kind = schema.get_mut("type")?;
    if let Some(kinds) = kind.as_array_mut()
        && kinds.iter().any(|kind| kind == "null")
    {
        kinds.retain(|kind| kind != "null");
        if kinds.is_empty() {
            return None;
        }
        if kinds.len() == 1 {
            *kind = kinds.pop()?;
        }
    }
    Some(schema)
}

fn parameter_examples(parameter: &Value, schema: &Value) -> Vec<Value> {
    let values = [
        parameter.get("example"),
        parameter.get("examples"),
        schema.get("example"),
        schema.get("examples"),
    ];
    let mut examples = BTreeSet::new();
    for value in values.into_iter().flatten() {
        examples.extend(
            safe_example_values(value)
                .into_iter()
                .filter_map(|value| value.as_str().map(str::to_owned)),
        );
    }
    examples.into_iter().take(3).map(Value::String).collect()
}

fn response_schema(
    document: &Value,
    operation: &Value,
    resolver: &mut Resolver<'_>,
) -> Result<Option<Value>, ReifyError> {
    response_schema_source(document, operation)?
        .map(|schema| resolver.schema(schema))
        .transpose()
}

fn response_schema_source<'a>(
    document: &'a Value,
    operation: &'a Value,
) -> Result<Option<&'a Value>, ReifyError> {
    let Some(response) = operation
        .get("responses")
        .and_then(Value::as_object)
        .and_then(|responses| responses.get("200"))
    else {
        return Ok(None);
    };
    let response = object_ref(document, response)?;
    if document.get("swagger").is_some() {
        if let Some(produces) = operation
            .get("produces")
            .or_else(|| document.get("produces"))
            && !produces
                .as_array()
                .ok_or_else(invalid)?
                .iter()
                .filter_map(Value::as_str)
                .any(|mime| media_encoding(mime) == Some(BodyEncoding::Json))
        {
            return Ok(None);
        }
        return Ok(response.get("schema"));
    }
    let Some(content) = response.get("content") else {
        return Ok(None);
    };
    let Some((media, encoding)) = json_content(content)? else {
        return Ok(None);
    };
    if encoding != BodyEncoding::Json
        || !media
            .get("schema")
            .is_some_and(|schema| schema.is_object() || schema.is_boolean())
    {
        return Ok(None);
    }
    Ok(Some(&media["schema"]))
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
fn synthetic_frame(
    source: &CapturedFrame,
    url: Url,
    method: &str,
    encoding: BodyEncoding,
) -> CapturedFrame {
    let content_type = match encoding {
        BodyEncoding::FormUrlEncoded => "application/x-www-form-urlencoded",
        BodyEncoding::Multipart => "multipart/form-data",
        _ => "application/json",
    };
    CapturedFrame {
        id: source.id,
        url,
        method: method.into(),
        request_headers: HashMap::from([("content-type".into(), content_type.into())]),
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
    output: Option<Value>,
    declared_fields: Vec<String>,
}

fn parameters<'a>(
    document: &'a Value,
    item: &'a Value,
    operation: &'a Value,
) -> Result<BTreeMap<(&'a str, &'a str), &'a Value>, ReifyError> {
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
    Ok(parameters)
}

// Ranking borrows schema positions and local reference targets. Keep work and
// vocabulary bounded separately; no expanded schemas or scalar values are copied.
struct DeclaredFields<'a> {
    document: &'a Value,
    names: BTreeSet<&'a str>,
    budget: Budget,
    vocabulary: Budget,
}
impl<'a> DeclaredFields<'a> {
    fn new(document: &'a Value) -> Self {
        Self {
            document,
            names: BTreeSet::new(),
            budget: Budget {
                bytes: MAX_SCHEMA_BYTES,
                nodes: 4096,
            },
            vocabulary: Budget {
                bytes: MAX_SCHEMA_BYTES,
                nodes: 4096,
            },
        }
    }
    fn insert(&mut self, name: &'a str) -> Result<(), ReifyError> {
        if !self.names.contains(name) {
            self.vocabulary.charge(name.len().saturating_mul(6))?;
            self.names.insert(name);
        }
        Ok(())
    }
    fn schema(&mut self, schema: &'a Value) -> Result<(), ReifyError> {
        self.walk(schema, 0, &mut Vec::new())
    }
    fn walk(
        &mut self,
        schema: &'a Value,
        depth: usize,
        references: &mut Vec<&'a str>,
    ) -> Result<(), ReifyError> {
        if depth > 32 {
            return Err(invalid());
        }
        self.budget.charge(16)?;
        #[cfg(test)]
        record_schema_work(|work| work.borrowed_nodes += 1);
        if schema.is_boolean() {
            return Ok(());
        }
        let object = schema.as_object().ok_or_else(invalid)?;
        if let Some(reference) = object.get("$ref") {
            let reference = reference.as_str().ok_or_else(invalid)?;
            if references.len() >= 16 || references.contains(&reference) {
                return Err(invalid());
            }
            let target = schema_reference_target(self.document, reference)?;
            references.push(reference);
            self.walk(target, depth + 1, references)?;
            references.pop();
        }
        for (keyword, value) in object {
            self.budget.charge(keyword.len().saturating_mul(6))?;
            match keyword.as_str() {
                "properties" | "patternProperties" | "dependentSchemas" => {
                    for (name, schema) in value.as_object().ok_or_else(invalid)? {
                        self.budget.charge(name.len().saturating_mul(6))?;
                        if keyword == "properties" {
                            self.insert(name)?;
                        }
                        self.walk(schema, depth + 1, references)?;
                    }
                }
                "items"
                | "additionalProperties"
                | "unevaluatedProperties"
                | "contains"
                | "propertyNames"
                | "not"
                | "if"
                | "then"
                | "else" => {
                    self.walk(value, depth + 1, references)?;
                }
                "allOf" | "anyOf" | "oneOf" | "prefixItems" => {
                    for schema in value.as_array().ok_or_else(invalid)? {
                        self.walk(schema, depth + 1, references)?;
                    }
                }
                "type" | "enum" | "const" | "required" | "minimum" | "maximum"
                | "exclusiveMinimum" | "exclusiveMaximum" | "multipleOf" | "minLength"
                | "maxLength" | "pattern" | "format" | "minItems" | "maxItems" | "uniqueItems"
                | "minProperties" | "maxProperties" | "dependentRequired" | "minContains"
                | "maxContains" => {
                    // Account for retained constraint data under the resolver's
                    // byte/node policy without using it as relevance evidence.
                    self.budget.value(value, 0)?;
                }
                "$dynamicRef" | "$recursiveRef" => return Err(invalid()),
                _ => {}
            }
        }
        Ok(())
    }
}

fn operation_fields<'a>(
    document: &'a Value,
    item: &'a Value,
    operation: &'a Value,
    swagger: bool,
) -> Result<BTreeSet<&'a str>, ReifyError> {
    let mut fields = DeclaredFields::new(document);
    for ((location, name), parameter) in parameters(document, item, operation)? {
        match location {
            "path" | "query" => fields.insert(name)?,
            "body" if swagger => {
                fields.schema(&parameter["schema"])?;
            }
            _ => {}
        }
    }
    if !swagger && let Some(body) = operation.get("requestBody") {
        let body = object_ref(document, body)?;
        if let Some((media, _)) = json_content(&body["content"])? {
            fields.schema(&media["schema"])?;
        }
    }
    if let Some(schema) = response_schema_source(document, operation)? {
        fields.schema(schema)?;
    }
    Ok(fields.names)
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
    let parameters = parameters(document, item, operation)?;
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
            let mut schema = parameter_schema(&mut resolver, parameter, swagger)?;
            let examples = parameter_examples(parameter, &parameter["schema"]);
            if !examples.is_empty() {
                schema["examples"] = Value::Array(examples);
            }
            schema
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
    let mut body_encoding = BodyEncoding::Json;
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
                let Some(value) = query_value_schema(&mut schema) else {
                    return Ok(None);
                };
                let array = value["type"] == "array"
                    && value
                        .get_mut("items")
                        .and_then(query_value_schema)
                        .is_some_and(|item| primitive(item, false));
                if !(primitive(value, false) || array)
                    || (!swagger
                        && (parameter.get("style").is_some_and(|s| s != "form")
                            || (array && parameter.get("explode") == Some(&Value::Bool(false)))))
                    || (swagger && array && parameter["collectionFormat"] != "multi")
                {
                    return Ok(None);
                }
                // Repeated-key serialization emits no query parameter for an empty array.
                if mandatory && array && value["minItems"].as_f64().is_none_or(|min| min < 1.0) {
                    value["minItems"] = json!(1);
                }
                let examples = parameter_examples(parameter, &parameter["schema"]);
                if !examples.is_empty() {
                    schema["examples"] = Value::Array(examples);
                }
                if let Some(description) = pagination_description(name) {
                    schema["description"] = json!(description);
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
            let Some(encoding) = consumes
                .iter()
                .filter_map(Value::as_str)
                .find_map(media_encoding)
            else {
                return Ok(None);
            };
            body_encoding = encoding;
        }
    } else if !swagger && let Some(value) = operation.get("requestBody") {
        let value = object_ref(document, value)?;
        let Some((media, encoding)) = json_content(&value["content"])? else {
            return Ok(None);
        };
        body_encoding = encoding;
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
    let output = response_schema(document, operation, &mut resolver)?;
    url.set_query(None);
    let mut frame = synthetic_frame(source, url, method, body_encoding);
    frame.request_body = has_body.then(|| json!({}));
    let input = json!({"$schema":"https://json-schema.org/draft/2020-12/schema", "type":"object",
        "properties":properties, "required":required, "additionalProperties":false});
    Budget {
        bytes: MAX_SCHEMA_BYTES,
        nodes: 4096,
    }
    .value(&input, 0)?;
    #[cfg(test)]
    record_schema_work(|work| work.validations += 1);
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
        output,
        // Only retained candidates own vocabulary. Rewalking borrowed positions
        // avoids keeping a vocabulary cache for every ranked operation.
        declared_fields: operation_fields(document, item, operation, swagger)?
            .into_iter()
            .map(str::to_owned)
            .collect(),
    }))
}

fn pagination_description(name: &str) -> Option<&'static str> {
    match name.to_ascii_lowercase().as_str() {
        "cursor" | "after" => Some("Pagination cursor."),
        "page" => Some("Page number."),
        "limit" => Some("Maximum results per page."),
        _ => None,
    }
}

struct CandidateOperation<'a> {
    source: &'a CapturedFrame,
    document: &'a Value,
    item: &'a Value,
    operation: &'a Value,
    url: Url,
    path: String,
    method: &'static str,
    swagger: bool,
    score: i64,
    relevant: bool,
}

/// Rank bounded same-origin operations using resolved structural field names.
pub(crate) fn discover(
    frames: &[CapturedFrame],
    scope: &Url,
    allowed_api_hosts: &[String],
    goal: Option<&str>,
) -> Result<Vec<Candidate>, ReifyError> {
    let mut sources: BTreeMap<&str, &CapturedFrame> = BTreeMap::new();
    for frame in frames {
        if frame.url.origin() != scope.origin()
            && !reify_core::security::is_allowed_api_origin(scope, &frame.url, allowed_api_hosts)
        {
            continue;
        }
        if !safe_url(&frame.url)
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

    let mut operations = Vec::new();
    let mut static_endpoints = BTreeSet::new();
    let mut invalid_operations = false;
    for source in sources.values().copied() {
        let document = source.response_body.as_ref().ok_or_else(invalid)?;
        let swagger = document.get("swagger").is_some();
        if (swagger && document["swagger"] != "2.0")
            || (!swagger
                && !document
                    .get("openapi")
                    .and_then(Value::as_str)
                    .is_some_and(|version| {
                        let parts: Vec<_> = version.split('.').collect();
                        parts.len() == 3
                            && parts[0] == "3"
                            && parts[1..].iter().all(|part| {
                                !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit())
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
        for (path, item) in paths {
            if path.starts_with("x-") {
                continue;
            }
            if path_names(path).is_err() {
                invalid_operations = true;
                continue;
            }
            let item_value = item;
            let Some(item) = item_value.as_object() else {
                invalid_operations = true;
                continue;
            };
            for method in ["GET", "POST", "PUT", "PATCH", "DELETE"] {
                let Some(operation) = item.get(&method.to_ascii_lowercase()) else {
                    continue;
                };
                if !operation.is_object() {
                    invalid_operations = true;
                    continue;
                }
                let mut url = match server(document, item_value, operation, &source.url, swagger) {
                    Ok(Some(url)) => url,
                    Ok(None) => continue,
                    Err(_) => {
                        invalid_operations = true;
                        continue;
                    }
                };
                let full_path = format!("{}{}", url.path().trim_end_matches('/'), path);
                if path_names(&full_path).is_err() {
                    invalid_operations = true;
                    continue;
                }
                url.set_path(&full_path);
                let full_path = url.path().replace("%7B", "{").replace("%7D", "}");
                if !path.contains('{') {
                    static_endpoints.insert((
                        url.origin().ascii_serialization(),
                        method.to_owned(),
                        full_path.clone(),
                    ));
                }
                operations.push((
                    source, document, item_value, operation, url, full_path, method, swagger,
                ));
            }
        }
    }

    let mut ranked = Vec::new();
    for (source, document, item, operation, url, path, method, swagger) in operations {
        if covered(frames, &url, method, &path, &static_endpoints) {
            continue;
        }
        let probe = synthetic_frame(source, url.clone(), method, BodyEncoding::Json);
        let clusters = cluster::cluster_frames(std::slice::from_ref(&probe));
        let Some(cluster) = clusters.first() else {
            continue;
        };
        if prune::score(cluster, goal)?.noise {
            continue;
        }
        let declared_fields = match operation_fields(document, item, operation, swagger) {
            Ok(fields) => fields,
            Err(_) => {
                invalid_operations = true;
                continue;
            }
        };
        let score = prune::score_with_fields(cluster, goal, declared_fields.iter().copied())?;
        ranked.push(CandidateOperation {
            source,
            document,
            item,
            operation,
            url,
            path,
            method,
            swagger,
            score: score.score,
            relevant: score.relevant,
        });
    }
    ranked.sort_by(|left, right| {
        right
            .relevant
            .cmp(&left.relevant)
            .then_with(|| right.score.cmp(&left.score))
            .then_with(|| left.url.as_str().cmp(right.url.as_str()))
            .then_with(|| left.method.cmp(right.method))
    });

    let mut result = Vec::new();
    let mut seen = BTreeSet::new();
    for operation in ranked {
        let key = (
            operation.url.origin().ascii_serialization(),
            operation.method,
            normalized(&operation.path),
        );
        if !seen.insert(key) {
            continue;
        }
        match candidate(
            operation.source,
            operation.document,
            operation.item,
            operation.operation,
            (operation.url, &operation.path),
            operation.method,
            operation.swagger,
        ) {
            Ok(Some(candidate)) => {
                result.push(candidate);
                if result.len() >= MAX_CANDIDATES {
                    break;
                }
            }
            Ok(None) => {}
            Err(_) => invalid_operations = true,
        }
    }
    if result.is_empty() && invalid_operations {
        return Err(invalid());
    }
    Ok(result)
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

pub(crate) fn declared_fields<'a>(
    group: &cluster::EndpointCluster<'_>,
    candidates: &'a [Candidate],
) -> &'a [String] {
    generated_candidate(group, candidates)
        .map(|candidate| candidate.declared_fields.as_slice())
        .unwrap_or_default()
}

/// Apply schemas only to frames created by this discovery invocation.
/// A captured response cannot impersonate a candidate by supplying a header.
pub(crate) fn enrich(
    tool: &mut CompiledTool,
    group: &cluster::EndpointCluster<'_>,
    candidates: &[Candidate],
    auth: &AuthContext,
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
    tool.definition.output_schema = candidate.output.clone();
    let credentials: Vec<_> = auth
        .cookies
        .values()
        .chain(auth.csrf_tokens.values())
        .chain(auth.custom_headers.values())
        .map(String::as_str)
        .chain(
            auth.authorization_header
                .iter()
                .flat_map(|header| header.split_whitespace()),
        )
        .filter(|credential| !credential.is_empty())
        .collect();
    redact_schema_examples(&mut tool.definition.input_schema, &credentials, false);
    if let Some(output) = &mut tool.definition.output_schema {
        redact_schema_examples(output, &credentials, false);
    }
    if let Some(metadata) = &mut tool.definition.metadata {
        metadata.tags.retain(|tag| tag != "observed");
        metadata.tags.push("openapi".into());
        metadata.source_endpoint = Some(candidate.template.clone());
    }
    tool.definition.validate()
}

fn redact_schema_examples(schema: &mut Value, credentials: &[&str], private: bool) {
    match schema {
        Value::Object(properties) => {
            if private {
                properties.remove("examples");
            } else if let Some(examples) =
                properties.get_mut("examples").and_then(Value::as_array_mut)
            {
                examples.retain(|example| {
                    example.as_str().is_some_and(|value| {
                        !credentials
                            .iter()
                            .any(|credential| value.contains(credential))
                    })
                });
                if examples.is_empty() {
                    properties.remove("examples");
                }
            }
            for (key, value) in properties {
                if key == "properties" || key == "patternProperties" {
                    if let Some(fields) = value.as_object_mut() {
                        for (name, field) in fields {
                            redact_schema_examples(
                                field,
                                credentials,
                                private || reify_core::security::hidden_name_is_private(name),
                            );
                        }
                    }
                } else if key != "examples" {
                    redact_schema_examples(value, credentials, private);
                }
            }
        }
        Value::Array(values) => {
            for value in values {
                redact_schema_examples(value, credentials, private);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn borrowed_field_walk_enforces_resolver_byte_node_and_reference_policies() {
        let document = json!({});
        let long_name = "x".repeat(MAX_SCHEMA_BYTES / 6);
        for schema in [
            json!({"allOf":vec![true; 4096]}),
            json!({"enum":["x".repeat(MAX_SCHEMA_BYTES / 6)]}),
            json!({"properties":{long_name:true}}),
            json!({"$ref":"https://invalid.test/external.json"}),
            json!({"$dynamicRef":"#/$defs/Node"}),
            json!({"$recursiveRef":"#"}),
        ] {
            assert!(DeclaredFields::new(&document).schema(&schema).is_err());
            assert!(Resolver::new(&document).schema(&schema).is_err());
        }
    }

    #[test]
    fn shared_reference_ranking_expands_and_validates_only_retained_candidates() {
        for operations in [129, 257] {
            let mut document = json!({"openapi":"3.1.0","paths":{},"components":{
                "schemas":{
                    "Leaf":{"type":"object","properties":{"isbn":{"type":"string"}}},
                    "Shared":{"type":"object","properties":{
                        "left":{"$ref":"#/components/schemas/Leaf"},
                        "right":{"$ref":"#/components/schemas/Leaf"}
                    }}
                },
                "requestBodies":{"Shared":{"required":true,"content":{
                    "application/json":{"schema":{"$ref":"#/components/schemas/Shared"}}
                }}},
                "responses":{"Shared":{"description":"ok","content":{
                    "application/json":{"schema":{"$ref":"#/components/schemas/Shared"}}
                }}}
            }});
            for i in 0..operations {
                document["paths"][format!("/lookup{i:03}")] = json!({"post":{
                    "requestBody":{"$ref":"#/components/requestBodies/Shared"},
                    "responses":{"200":{"$ref":"#/components/responses/Shared"}}
                }});
            }
            let frames = [CapturedFrame {
                id: uuid::Uuid::nil(),
                url: "https://example.com/openapi.json".parse().unwrap(),
                method: "GET".into(),
                request_headers: HashMap::new(),
                request_body: None,
                status_code: 200,
                response_headers: HashMap::from([(
                    "content-type".into(),
                    "application/json".into(),
                )]),
                response_body: Some(document),
                timestamp: chrono::Utc::now(),
                resource_type: ResourceType::Fetch,
            }];
            SCHEMA_WORK.with(|work| work.set(SchemaWork::default()));
            let candidates = discover(&frames, &frames[0].url, &[], Some("isbn")).unwrap();
            let work = SCHEMA_WORK.with(std::cell::Cell::get);
            println!(
                "shared-reference operations={operations}, retained={}, work={work:?}",
                candidates.len()
            );
            assert_eq!(candidates.len(), MAX_CANDIDATES);
            assert!(
                candidates
                    .iter()
                    .all(|candidate| candidate.declared_fields == ["isbn", "left", "right"])
            );
            // Each request/response expands eight schema nodes. Each retained
            // operation validates its request, response and combined input once.
            assert_eq!(work.expanded_nodes, MAX_CANDIDATES * 2 * 8);
            assert_eq!(work.validations, MAX_CANDIDATES * 3);
            assert_eq!(work.borrowed_nodes, (operations + MAX_CANDIDATES) * 2 * 8);
        }
    }
}
