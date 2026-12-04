//! Typed argument layout and a reference renderer for execution-plan interpolation.
use crate::{cluster::EndpointCluster, prune, schema, words::snake};
use reify_core::{
    ReifyError,
    domain::{AuthContext, CompiledTool, ExecutionSpec, ToolKind, WebSocketSpec},
    mcp::{ToolDefinition, ToolMetadata},
};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use url::Url;

fn invalid(message: impl Into<String>) -> ReifyError {
    ReifyError::SchemaValidationError(message.into())
}
fn auth_keys(auth: &AuthContext) -> Vec<String> {
    let mut keys = BTreeSet::new();
    if !auth.cookies.is_empty() {
        keys.insert("cookie".to_owned());
    }
    if auth.authorization_header.is_some() {
        keys.insert("authorization".to_owned());
    }
    keys.extend(
        auth.csrf_tokens
            .keys()
            .chain(auth.custom_headers.keys())
            .map(|s| s.to_ascii_lowercase()),
    );
    keys.into_iter().collect()
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FormControlHint {
    name: String,
    kind: String,
    required: bool,
    min_length: Option<u64>,
    max_length: Option<u64>,
    values: Option<Vec<String>>,
}

fn html_response(frame: &reify_core::domain::CapturedFrame) -> bool {
    if frame.response_body.is_some() {
        return false;
    }
    let mut content_types = frame
        .response_headers
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("content-type"));
    let Some((_, value)) = content_types.next() else {
        return false;
    };
    content_types.next().is_none()
        && matches!(
            value
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase()
                .as_str(),
            "text/html" | "application/xhtml+xml"
        )
}

fn submitted_value_is_unique(url: &Url, name: &str, value: &str) -> bool {
    let mut pairs = url.query_pairs().filter(|(key, _)| key.as_ref() == name);
    pairs
        .next()
        .is_some_and(|(_, observed)| observed.as_ref() == value)
        && pairs.next().is_none()
}

fn frame_form_hints(
    frame: &reify_core::domain::CapturedFrame,
) -> Option<BTreeMap<String, FormControlHint>> {
    if frame.method != "GET"
        || !(200..300).contains(&frame.status_code)
        || !matches!(frame.url.scheme(), "http" | "https")
        || !frame.url.username().is_empty()
        || frame.url.password().is_some()
    {
        return None;
    }
    let serialized = frame.response_headers.get("x-reify-form-controls")?;
    if serialized.len() > 16 * 1024 {
        return None;
    }
    let controls: Vec<FormControlHint> = serde_json::from_str(serialized).ok()?;
    if controls.is_empty() || controls.len() > 64 {
        return None;
    }
    let mut current = BTreeMap::new();
    for control in controls {
        if control.name.is_empty()
            || control.name.len() > 128
            || !control
                .name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_.:[]-".contains(&c))
            || control.max_length.is_some_and(|max| max > 1_000_000)
            || control.min_length.is_some_and(|min| min > 1_000_000)
            || control
                .min_length
                .zip(control.max_length)
                .is_some_and(|(min, max)| min > max)
        {
            return None;
        }
        match control.kind.as_str() {
            "string" if control.values.is_none() => {}
            "enum"
                if control.values.as_ref().is_some_and(|values| {
                    !values.is_empty()
                        && values.len() <= 64
                        && values.iter().all(|value| value.len() <= 256)
                        && values.iter().collect::<BTreeSet<_>>().len() == values.len()
                }) => {}
            "hidden"
                if !control.required
                    && control.min_length.is_none()
                    && control.max_length.is_none()
                    && html_response(frame)
                    && control.values.as_ref().is_some_and(|values| {
                        values.len() == 1
                            && reify_core::security::safe_hidden_control(&control.name, &values[0])
                            && submitted_value_is_unique(&frame.url, &control.name, &values[0])
                    }) => {}
            _ => return None,
        }
        if current.insert(control.name.clone(), control).is_some() {
            return None;
        }
    }
    Some(current)
}

/// The marker is internal probe provenance. Upstream response headers are
/// stripped by the probe; malformed lookalikes never authorize HTML execution.
pub(crate) fn is_verified_form(frame: &reify_core::domain::CapturedFrame) -> bool {
    frame_form_hints(frame).is_some()
}

pub(crate) fn is_verified_search(frame: &reify_core::domain::CapturedFrame) -> bool {
    if frame
        .response_headers
        .get("x-reify-read-only-search-post")
        .is_some_and(|value| value == "true")
        && reify_core::security::is_algolia_search_url(&frame.url)
        && frame
            .request_body
            .as_ref()
            .is_some_and(reify_core::security::public_search_body)
    {
        return true;
    }
    let Some(controls) = frame_form_hints(frame) else {
        return false;
    };
    let search_path = frame.url.path().split('/').any(|part| {
        matches!(
            part.split('.').next().unwrap_or(""),
            "search" | "query" | "find"
        )
    });
    search_path
        && controls.values().any(|control| {
            control.kind == "string"
                && matches!(
                    control.name.to_ascii_lowercase().as_str(),
                    "q" | "query" | "search" | "term" | "keyword" | "keywords"
                )
                && frame
                    .url
                    .query_pairs()
                    .any(|(name, _)| name == control.name)
        })
}

fn form_control_hints(cluster: &EndpointCluster<'_>) -> Option<BTreeMap<String, FormControlHint>> {
    let mut selected = None;
    for frame in &cluster.frames {
        if !frame.response_headers.contains_key("x-reify-form-controls") {
            continue;
        }
        let current = frame_form_hints(frame)?;
        if selected
            .as_ref()
            .is_some_and(|existing| existing != &current)
        {
            return None;
        }
        selected = Some(current);
    }
    selected
}

fn form_url_template(
    cluster: &EndpointCluster<'_>,
    controls: &BTreeMap<String, FormControlHint>,
    apply_hidden_defaults: bool,
) -> String {
    let base = format!("{}{}", cluster.origin, cluster.path_template);
    if !apply_hidden_defaults {
        return base;
    }
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    for (name, control) in controls
        .iter()
        .filter(|(_, control)| control.kind == "hidden")
    {
        let Some(value) = control.values.as_ref().and_then(|values| values.first()) else {
            return base;
        };
        query.append_pair(name, value);
    }
    let query = query.finish();
    if query.is_empty() {
        base
    } else {
        format!(
            "{base}{}{query}",
            if base.contains('?') { "&" } else { "?" }
        )
    }
}

fn algolia_search_query(cluster: &EndpointCluster<'_>) -> Option<String> {
    const STATIC_PARAMETERS: [&str; 2] = ["x-algolia-api-key", "x-algolia-application-id"];
    let mut expected = None;
    for frame in &cluster.frames {
        let mut parameters = Vec::new();
        for (name, value) in frame.url.query_pairs() {
            if STATIC_PARAMETERS.iter().any(|parameter| name == *parameter) {
                parameters.push((name.into_owned(), value.into_owned()));
            }
        }
        parameters.sort();
        if expected
            .as_ref()
            .is_some_and(|previous| previous != &parameters)
        {
            return None;
        }
        expected = Some(parameters);
    }
    let parameters = expected?;
    parameters
        .iter()
        .any(|(name, _)| name == "x-algolia-api-key")
        .then(|| {
            url::form_urlencoded::Serializer::new(String::new())
                .extend_pairs(parameters)
                .finish()
        })
}

fn is_read_only_search_post(cluster: &EndpointCluster<'_>) -> bool {
    cluster.method.eq_ignore_ascii_case("POST")
        && cluster.frames.iter().all(|frame| {
            frame
                .response_headers
                .get("x-reify-read-only-search-post")
                .is_some_and(|value| value == "true")
                && reify_core::security::is_algolia_search_url(&frame.url)
                && frame
                    .request_body
                    .as_ref()
                    .is_some_and(reify_core::security::public_search_body)
        })
        && algolia_search_query(cluster).is_some()
}

fn ensure_nonempty_required_array(schema: &mut Value) {
    if schema["type"] == "array" && schema["minItems"].as_f64().is_none_or(|min| min < 1.0) {
        schema["minItems"] = json!(1);
    }
    if let Some(branches) = schema.get_mut("anyOf").and_then(Value::as_array_mut) {
        for branch in branches {
            ensure_nonempty_required_array(branch);
        }
    }
}

fn schema_matches_form(schema: &Value, hint: &FormControlHint, samples: &[Value]) -> bool {
    if samples.iter().any(|sample| {
        let Some(value) = sample.as_str() else {
            return true;
        };
        let length = value.chars().count() as u64;
        hint.required && value.is_empty()
            || hint.min_length.is_some_and(|min| length < min)
            || hint.max_length.is_some_and(|max| length > max)
            || hint
                .values
                .as_ref()
                .is_some_and(|values| !values.iter().any(|option| option == value))
    }) {
        return false;
    }
    samples.iter().all(Value::is_string)
        && (schema.is_object()
            && (schema
                .as_object()
                .is_some_and(|properties| properties.is_empty())
                || schema.get("type").and_then(Value::as_str) == Some("string")))
}

fn observed_query_hint(name: &str, samples: &[Value], auth: &AuthContext) -> Option<String> {
    if reify_core::security::hidden_name_is_private(name) {
        return None;
    }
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
        .filter(|value| !value.is_empty())
        .collect();
    let examples: BTreeSet<_> = samples
        .iter()
        .flat_map(|sample| {
            sample
                .as_array()
                .map_or(std::slice::from_ref(sample), Vec::as_slice)
        })
        .filter_map(Value::as_str)
        .filter(|value| {
            !credentials
                .iter()
                .any(|credential| value.contains(credential))
                && reify_core::security::safe_example_string(value)
        })
        .collect();
    if examples.is_empty() {
        return None;
    }
    let examples: Vec<_> = examples.into_iter().take(3).collect();
    Some(format!(
        "Observed examples: {}. Other values may be valid.",
        serde_json::to_string(&examples).ok()?
    ))
}

fn add_safe_schema_examples(
    schema: &mut Value,
    samples: &[&Value],
    auth: &AuthContext,
    remaining_properties: &mut usize,
) {
    if *remaining_properties == 0 {
        return;
    }
    if schema["type"] == "string"
        || schema["type"]
            .as_array()
            .is_some_and(|types| types.iter().any(|kind| kind == "string"))
    {
        let credentials = auth
            .cookies
            .values()
            .chain(auth.csrf_tokens.values())
            .chain(auth.custom_headers.values())
            .map(String::as_str)
            .chain(
                auth.authorization_header
                    .iter()
                    .flat_map(|header| header.split_whitespace()),
            );
        let examples: BTreeSet<_> = samples
            .iter()
            .filter_map(|sample| sample.as_str())
            .filter(|value| {
                reify_core::security::safe_example_string(value)
                    && !credentials
                        .clone()
                        .any(|credential| value.contains(credential))
            })
            .map(str::to_owned)
            .collect();
        if !examples.is_empty() {
            schema["examples"] = json!(examples.into_iter().take(3).collect::<Vec<_>>());
            *remaining_properties -= 1;
        }
        return;
    }
    if let Some(properties) = schema.get_mut("properties").and_then(Value::as_object_mut) {
        for (name, property_schema) in properties {
            if reify_core::security::hidden_name_is_private(name) {
                continue;
            }
            let property_samples: Vec<_> = samples
                .iter()
                .filter_map(|sample| sample.get(name))
                .collect();
            add_safe_schema_examples(
                property_schema,
                &property_samples,
                auth,
                remaining_properties,
            );
        }
    }
    if let Some(items) = schema.get_mut("items") {
        let item_samples: Vec<_> = samples
            .iter()
            .flat_map(|sample| sample.as_array().into_iter().flatten())
            .collect();
        add_safe_schema_examples(items, &item_samples, auth, remaining_properties);
    }
    if let Some(branches) = schema.get_mut("anyOf").and_then(Value::as_array_mut) {
        for branch in branches {
            add_safe_schema_examples(branch, samples, auth, remaining_properties);
        }
    }
}

/// Compile one cluster. Path/query inputs are flat; the optional `body` input is
/// the complete typed JSON document. A whole-string `{body}` preserves JSON types.
pub fn compile(
    cluster: &EndpointCluster<'_>,
    auth: &AuthContext,
    name: String,
) -> Result<CompiledTool, ReifyError> {
    compile_with_graphql_schema(cluster, auth, name, None, None)
}
pub(crate) fn compile_with_graphql_schema(
    cluster: &EndpointCluster<'_>,
    auth: &AuthContext,
    name: String,
    graphql_schema: Option<&Value>,
    goal: Option<&str>,
) -> Result<CompiledTool, ReifyError> {
    if cluster.frames.is_empty() {
        return Err(invalid("cannot compile an empty endpoint cluster"));
    }
    let websocket = cluster
        .frames
        .first()
        .filter(|frame| frame.is_websocket())
        .map(|frame| {
            let spec = WebSocketSpec {
                origin: frame
                    .response_headers
                    .get("x-reify-websocket-origin")
                    .ok_or_else(|| invalid("missing WebSocket page origin"))?
                    .clone(),
                subprotocol: frame
                    .response_headers
                    .get("sec-websocket-protocol")
                    .cloned(),
            };
            spec.validate()?;
            if cluster.method != "GET" || cluster.frames.iter().any(|frame| !frame.is_websocket()) {
                return Err(invalid("invalid WebSocket cluster"));
            }
            Ok(spec)
        })
        .transpose()?;
    if !cluster
        .method
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
        || cluster.method.is_empty()
    {
        return Err(invalid("invalid HTTP method"));
    }
    if cluster.frames.iter().any(|f| {
        reify_core::domain::is_mutating_method(&f.method)
            && reify_core::domain::BodyEncoding::from_headers(&f.request_headers).is_none()
    }) {
        return Err(invalid("unsupported mutation body encoding"));
    }
    let mut encodings = cluster
        .frames
        .iter()
        .filter(|f| f.request_body.is_some())
        .map(|f| {
            reify_core::domain::BodyEncoding::from_headers(&f.request_headers)
                .ok_or_else(|| invalid("unsupported request body encoding"))
        });
    let encoding = encodings.next().transpose()?.unwrap_or_default();
    for current in encodings {
        if current? != encoding {
            return Err(invalid("mixed request body encodings"));
        }
    }
    if encoding == reify_core::domain::BodyEncoding::FormUrlEncoded {
        for body in cluster
            .frames
            .iter()
            .filter_map(|f| f.request_body.as_ref())
        {
            reify_core::domain::encode_form(body)?;
        }
    }
    let mut properties = Map::new();
    let mut required = BTreeSet::new();
    let mut used: BTreeSet<String> = cluster.path_parameters.keys().cloned().collect();
    used.insert("body".into());
    if cluster
        .frames
        .first()
        .is_some_and(|frame| crate::graphql::request(frame).is_some())
    {
        used.insert("variables".into());
        used.insert("connection".into());
    }
    for (key, values) in &cluster.path_parameters {
        let mut path_schema = schema::induce(values)?;
        if !reify_core::security::hidden_name_is_private(key) {
            let mut example_budget = 1;
            add_safe_schema_examples(
                &mut path_schema,
                &values.iter().collect::<Vec<_>>(),
                auth,
                &mut example_budget,
            );
        }
        properties.insert(key.clone(), path_schema);
        required.insert(key.clone());
    }
    let form_hints = form_control_hints(cluster).unwrap_or_default();
    let verified_search_form = cluster.method.eq_ignore_ascii_case("GET")
        && cluster
            .frames
            .iter()
            .all(|frame| !frame.is_json_response() && is_verified_search(frame));
    let read_only_search_post = is_read_only_search_post(cluster);
    let repeated_observations = cluster
        .frames
        .iter()
        .skip(1)
        .any(|frame| frame.id != cluster.frames[0].id);
    let mut upstream_names: BTreeSet<_> = cluster.query_parameters.keys().cloned().collect();
    upstream_names.extend(form_hints.keys().cloned());
    if read_only_search_post {
        upstream_names.retain(|name| {
            !["x-algolia-api-key", "x-algolia-application-id"]
                .iter()
                .any(|parameter| name.eq_ignore_ascii_case(parameter))
        });
    }
    let mut query_param_mappings = HashMap::new();
    for upstream in upstream_names {
        let parameter = cluster.query_parameters.get(&upstream);
        let samples = parameter.map_or(&[][..], |parameter| parameter.samples.as_slice());
        let base = snake(&upstream);
        let mut argument = base.clone();
        let mut index = 2;
        if used.contains(&argument) {
            argument = format!("query_{base}");
        }
        while used.contains(&argument) {
            argument = format!("query_{base}_{index}");
            index += 1;
        }
        used.insert(argument.clone());
        let inferred = schema::induce(samples)?;
        let hint = form_hints
            .get(&upstream)
            .filter(|hint| schema_matches_form(&inferred, hint, samples));
        let parameter_required = hint.map_or_else(
            || repeated_observations && parameter.is_some_and(|parameter| parameter.required),
            |hint| hint.required,
        );
        if let Some(parameter) = parameter
            && !prune::keep_parameter(
                goal,
                &upstream,
                parameter,
                parameter_required,
                hint.is_some(),
            )
        {
            continue;
        }
        let mut argument_schema = if let Some(hint) = hint {
            let mut schema = json!({"type":"string"});
            if hint.kind == "hidden" {
                schema["maxLength"] = json!(64);
                schema["pattern"] = json!("^[A-Za-z0-9][A-Za-z0-9_.:-]*$");
                if verified_search_form
                    && let Some(value) = hint.values.as_ref().and_then(|values| values.first())
                {
                    schema["default"] = json!(value);
                }
                schema
            } else {
                if let Some(minimum) = hint.min_length.filter(|minimum| *minimum > 0) {
                    schema["minLength"] = json!(minimum.max(u64::from(hint.required)));
                } else if hint.required {
                    schema["minLength"] = json!(1);
                }
                if let Some(maximum) = hint.max_length {
                    schema["maxLength"] = json!(maximum);
                }
                if let Some(values) = &hint.values {
                    let values: Vec<_> = values
                        .iter()
                        .filter(|value| !hint.required || !value.is_empty())
                        .collect();
                    if values.is_empty() {
                        inferred
                    } else {
                        schema["enum"] = json!(values);
                        schema
                    }
                } else {
                    schema
                }
            }
        } else {
            let mut schema = inferred;
            if parameter_required {
                ensure_nonempty_required_array(&mut schema);
            }
            schema
        };
        if !parameter_required
            && hint.is_none()
            && argument_schema.get("enum").is_none()
            && let Some(description) = observed_query_hint(&upstream, samples, auth)
        {
            argument_schema["description"] = json!(description);
        }
        properties.insert(argument.clone(), argument_schema);
        if parameter_required {
            required.insert(argument.clone());
        }
        query_param_mappings.insert(argument, upstream);
    }
    let bodies: Vec<_> = cluster
        .frames
        .iter()
        .filter_map(|f| f.request_body.as_ref())
        .collect();
    let body_template = if bodies.is_empty() {
        None
    } else {
        let body_schema = if websocket.is_some() {
            let sequences = bodies
                .iter()
                .map(|body| {
                    body.as_array()
                        .filter(|messages| messages.len() <= WebSocketSpec::MAX_INITIAL_MESSAGES)
                        .ok_or_else(|| invalid("invalid WebSocket initialization sequence"))
                })
                .collect::<Result<Vec<_>, _>>()?;
            let max = sequences
                .iter()
                .map(|messages| messages.len())
                .max()
                .unwrap_or(0);
            let min = sequences
                .iter()
                .map(|messages| messages.len())
                .min()
                .unwrap_or(0);
            let prefix: Vec<_> = (0..max)
                .map(|index| {
                    let messages: Vec<_> = sequences
                        .iter()
                        .filter_map(|sequence| sequence.get(index))
                        .collect();
                    schema::induce_refs(&messages)
                })
                .collect::<Result<_, _>>()?;
            let mut schema = json!({"type":"array","minItems":min,"maxItems":max,
                "items":false,"description":"Ordered JSON initialization messages, sent once immediately after the handshake. Supply values explicitly; observed payloads are never replayed automatically."});
            if !prefix.is_empty() {
                schema["prefixItems"] = json!(prefix);
            }
            schema
        } else if let Some(format) = encoding.grpc_web() {
            for body in &bodies {
                format.encode_request(body)?;
            }
            if format.json {
                schema::induce_refs(&bodies)?
            } else {
                protobuf_schema()
            }
        } else {
            let mut schema = schema::induce_refs(&bodies)?;
            if encoding == reify_core::domain::BodyEncoding::Json {
                let mut example_budget = 32;
                add_safe_schema_examples(&mut schema, &bodies, auth, &mut example_budget);
            }
            schema
        };
        properties.insert("body".into(), body_schema);
        if bodies.len() == cluster.frames.len() {
            required.insert("body".into());
        }
        Some(json!("{body}"))
    };
    let mut input_schema = json!({"$schema":"https://json-schema.org/draft/2020-12/schema","type":"object","additionalProperties":false});
    input_schema["properties"] = Value::Object(properties);
    input_schema["required"] = Value::Array(required.into_iter().map(Value::String).collect());
    let stream = cluster.frames.iter().any(|frame| {
        frame
            .response_headers
            .get("x-reify-stream")
            .is_some_and(|kind| kind == "sse")
    });
    let execution_mode = if websocket.is_some() {
        ToolKind::WebSocketSubscription
    } else if stream {
        ToolKind::StreamSubscription
    } else if cluster.method.eq_ignore_ascii_case("GET")
        && cluster.frames.iter().all(|frame| !frame.is_json_response())
        && cluster.frames.iter().all(|frame| is_verified_form(frame))
    {
        ToolKind::DocumentReader
    } else {
        ToolKind::WireRpc
    };
    let grpc = encoding.grpc_web();
    if grpc.is_some() && (cluster.method != "POST" || bodies.len() != cluster.frames.len()) {
        return Err(invalid("gRPC-Web requires an observed POST message"));
    }
    let definition = ToolDefinition {
        name,
        output_schema: if let Some(format) = grpc {
            let messages: Vec<_> = cluster
                .frames
                .iter()
                .filter_map(|frame| frame.response_body.as_ref())
                .filter_map(|body| body.get("messages").and_then(Value::as_array))
                .flatten()
                .collect();
            Some(
                json!({"type":"object","properties":{"messages":{"type":"array","items":if format.json { schema::induce_refs(&messages)? } else { protobuf_schema() },"maxItems":256},"trailers":{"type":"object","properties":{"grpc-status":{"type":"string","pattern":"^(0|[1-9]|1[0-6])$"}},"required":["grpc-status"],"additionalProperties":{"type":"string"}}},"required":["messages","trailers"],"additionalProperties":false}),
            )
        } else {
            websocket.as_ref().map(|_| -> Result<Value, ReifyError> {
            let messages: Vec<_> = cluster.frames.iter().filter_map(|frame| frame.response_body.as_ref()).collect();
            Ok(json!({"type":"object","properties":{"messages":{"type":"array","items":schema::induce_refs(&messages)?,"maxItems":WebSocketSpec::MAX_MESSAGES}},"required":["messages"],"additionalProperties":false}))
        }).transpose()?
        },
        description: {
            let mut description = prune::description(cluster);
            if execution_mode == ToolKind::DocumentReader {
                description.push_str(" Extracts HTML search results as Markdown.");
            }
            if execution_mode.is_mutating(&cluster.method) && !read_only_search_post {
                description.push_str(" Mutates upstream state.");
            }
            if cluster.frames.iter().any(|frame| {
                frame
                    .response_headers
                    .contains_key("x-reify-speculative-form")
            }) {
                description.push_str(" Speculative HTML form: structure inspected without submission; upstream behavior is unverified.");
            }
            if stream {
                description.push_str(" Subscribes to the observed Server-Sent Events stream and emits bounded MCP stream notifications.");
            }
            if grpc.is_some() {
                description.push_str(" Uses bounded gRPC-Web framing with explicit typed messages. Protobuf fields retain numeric tags and wire types; decimal strings preserve 64-bit integers and base64 preserves opaque bytes. Finite server streams are returned as messages plus validated trailers.");
            }
            if websocket.is_some() {
                description.push_str(" Opens the observed JSON WebSocket subscription. Sends the explicit body array in order, then emits bounded MCP message notifications. Does not coordinate acknowledgement-dependent protocols; requires SSE Accept for incremental delivery.");
            }
            description
        },
        input_schema,
        metadata: Some(ToolMetadata {
            tags: {
                let mut tags = vec!["observed".into(), cluster.method.to_ascii_lowercase()];
                if execution_mode.is_mutating(&cluster.method) && !read_only_search_post {
                    tags.push("mutation".into());
                }
                if read_only_search_post {
                    tags.push("read_only".into());
                }
                if cluster.frames.iter().any(|frame| {
                    frame
                        .response_headers
                        .contains_key("x-reify-speculative-form")
                }) {
                    tags.push("speculative_form".into());
                }
                if stream {
                    tags.push("sse".into());
                }
                if websocket.is_some() {
                    tags.push("websocket".into());
                }
                if grpc.is_some() {
                    tags.push("grpc_web".into());
                }
                tags
            },
            source_endpoint: Some(format!("{}{}", cluster.origin, cluster.path_template)),
        }),
    };
    definition.validate()?;
    let mut tool = CompiledTool {
        is_mutation: execution_mode.is_mutating(&cluster.method) && !read_only_search_post,
        execution_mode,
        definition,
        execution: ExecutionSpec {
            pipeline: None,
            websocket,
            body_encoding: encoding,
            upstream_url_template: {
                let mut template = form_url_template(cluster, &form_hints, verified_search_form);
                if read_only_search_post
                    && let Some(query) = algolia_search_query(cluster)
                    && !query.is_empty()
                {
                    template.push('?');
                    template.push_str(&query);
                }
                template
            },
            http_method: cluster.method.clone(),
            read_only_post: read_only_search_post,
            query_param_mappings,
            path_parameter_defaults: HashMap::new(),
            body_template,
            required_auth_keys: auth_keys(auth),
        },
    };
    crate::graphql::enrich(&mut tool, cluster, graphql_schema, auth)?;
    Ok(tool)
}
fn protobuf_schema() -> Value {
    let variants: Vec<_> = [0,1,2,5].into_iter().map(|wire| {
        let value = if wire == 2 { json!({"type":"string","contentEncoding":"base64","pattern":"^(?:[A-Za-z0-9+/]{4})*(?:[A-Za-z0-9+/]{2}==|[A-Za-z0-9+/]{3}=)?$","maxLength":4*1024*1024}) }
            else { json!({"type":"string","pattern":"^(0|[1-9][0-9]{0,19})$","maxLength":20}) };
        json!({"type":"object","properties":{"number":{"type":"integer","minimum":1,"maximum":536870911},"wireType":{"const":wire},"value":value},"required":["number","wireType","value"],"additionalProperties":false})
    }).collect();
    json!({"type":"object","properties":{"fields":{"type":"array","items":{"oneOf":variants},"maxItems":4096}},"required":["fields"],"additionalProperties":false})
}
/// Rendered request data, with no network operation or credential material attached.
#[derive(Debug, PartialEq)]
pub struct RenderedRequest {
    /// Encoded URL, including query arguments.
    pub url: Url,
    /// Observed HTTP method.
    pub method: String,
    /// Typed JSON request body, if supplied.
    pub body: Option<Value>,
}
/// Render a compiled plan. Requires named JSON arguments, preserves repeated query
/// values and JSON body types, and percent-encodes path values as single segments.
/// Arguments are validated against the generated schema before interpolation.
/// Prepared immutable validation and query ordering for repeated invocations.
/// Rebuild this object when the tool definition changes; it never caches arguments.
#[derive(Clone)]
pub struct PreparedTool {
    pipeline: Option<crate::workflow::PreparedWorkflow>,
    validator: jsonschema::Validator,
    output_validator: Option<jsonschema::Validator>,
    message_validator: Option<jsonschema::Validator>,
    properties: BTreeSet<String>,
    required: Vec<String>,
    template: String,
    execution_mode: ToolKind,
    method: String,
    queries: Vec<(String, String)>,
    path_defaults: HashMap<String, String>,
    body: BodyTemplate,
}
#[derive(Clone)]
enum BodyTemplate {
    None,
    Argument,
    Template(Value),
}
/// Borrowed JSON body/method with an owned URL, ready for request serialization.
pub struct RenderedRequestRef<'a> {
    /// Percent-encoded destination and ordered query arguments.
    pub url: Url,
    /// Original HTTP method.
    pub method: &'a str,
    /// Complete typed body, borrowing the invocation's arguments.
    pub body: Option<std::borrow::Cow<'a, Value>>,
}
impl PreparedTool {
    /// Compile schema validation once, retaining only execution configuration.
    pub fn new(tool: &CompiledTool) -> Result<Self, ReifyError> {
        tool.execution.validate_pipeline(tool.execution_mode)?;
        if tool.is_mutation != tool.execution.is_mutation(tool.execution_mode) {
            return Err(invalid("mutation flag conflicts with execution method"));
        }
        match (&tool.execution.websocket, tool.execution_mode) {
            (Some(spec), ToolKind::WebSocketSubscription) => {
                spec.validate()?;
                if tool.execution.http_method != "GET"
                    || tool.execution.body_encoding != reify_core::domain::BodyEncoding::Json
                {
                    return Err(invalid("invalid WebSocket execution method or encoding"));
                }
            }
            (None, ToolKind::WebSocketSubscription) | (Some(_), _) => {
                return Err(invalid("WebSocket execution kind/context mismatch"));
            }
            (None, _) => {}
        }
        tool.definition.validate()?;
        if ["CONNECT", "TRACE"]
            .iter()
            .any(|m| tool.execution.http_method.eq_ignore_ascii_case(m))
        {
            return Err(invalid("unsafe transport HTTP method"));
        }
        let validator = jsonschema::validator_for(&tool.definition.input_schema)
            .map_err(|e| invalid(format!("invalid input schema: {e}")))?;
        let output_validator = tool
            .definition
            .output_schema
            .as_ref()
            .map(jsonschema::validator_for)
            .transpose()
            .map_err(|_| invalid("invalid output schema"))?;
        let message_validator = if tool.execution_mode == ToolKind::WebSocketSubscription {
            let schema = tool
                .definition
                .output_schema
                .as_ref()
                .and_then(|schema| schema.pointer("/properties/messages/items"))
                .ok_or_else(|| invalid("missing WebSocket message output schema"))?;
            Some(
                jsonschema::validator_for(schema)
                    .map_err(|_| invalid("invalid WebSocket message schema"))?,
            )
        } else {
            None
        };
        let properties = tool.definition.input_schema["properties"]
            .as_object()
            .ok_or_else(|| invalid("missing input properties"))?
            .keys()
            .cloned()
            .collect();
        let required = tool.definition.input_schema["required"]
            .as_array()
            .map(|keys| {
                keys.iter()
                    .map(|key| {
                        key.as_str()
                            .map(str::to_owned)
                            .ok_or_else(|| invalid("invalid required argument name"))
                    })
                    .collect::<Result<Vec<_>, _>>()
            })
            .transpose()?
            .unwrap_or_default();
        let mut queries: Vec<_> = tool
            .execution
            .query_param_mappings
            .iter()
            .map(|(a, b)| (a.clone(), b.clone()))
            .collect();
        queries.sort();
        let body = match &tool.execution.body_template {
            None => BodyTemplate::None,
            Some(Value::String(s)) if s == "{body}" => BodyTemplate::Argument,
            Some(template) => BodyTemplate::Template(template.clone()),
        };
        Ok(Self {
            pipeline: if tool.execution_mode == ToolKind::Workflow {
                Some(crate::workflow::PreparedWorkflow::new(tool)?)
            } else {
                None
            },
            validator,
            output_validator,
            message_validator,
            properties,
            required,
            template: tool.execution.upstream_url_template.clone(),
            execution_mode: tool.execution_mode,
            method: tool.execution.http_method.clone(),
            queries,
            path_defaults: tool.execution.path_parameter_defaults.clone(),
            body,
        })
    }
    /// Access a bounded sequential workflow, when this is a workflow tool.
    pub fn pipeline(&self) -> Option<&crate::workflow::PreparedWorkflow> {
        self.pipeline.as_ref()
    }
    /// Enforce declared JSON output. None represents a non-JSON response.
    pub fn validate_output(&self, output: Option<&Value>) -> Result<(), ReifyError> {
        if let Some(validator) = &self.output_validator
            && !output.is_some_and(|output| validator.is_valid(output))
        {
            return Err(invalid("upstream output differs from declared schema"));
        }
        Ok(())
    }
    /// Check one received JSON message against the observed output shape.
    pub fn validate_websocket_message(&self, message: &Value) -> Result<(), ReifyError> {
        if let Some(validator) = &self.message_validator {
            validator
                .validate(message)
                .map_err(|_| invalid("WebSocket message differs from observed schema"))?;
        }
        Ok(())
    }
    /// Validate a named invocation without attempting single-request rendering.
    pub fn validate_arguments(&self, arguments: &Value) -> Result<(), ReifyError> {
        self.validator
            .validate(arguments)
            .map_err(|e| invalid(format!("invalid tool arguments: {e}")))?;
        let args = arguments
            .as_object()
            .ok_or_else(|| invalid("tool arguments must be an object"))?;
        for key in args.keys() {
            if !self.properties.contains(key) {
                return Err(invalid(format!("unknown argument: {key}")));
            }
        }
        for key in &self.required {
            if !args.contains_key(key) {
                return Err(invalid(format!("missing required argument: {key}")));
            }
        }
        Ok(())
    }
    /// Describe the first argument error without returning submitted values.
    /// The path and expected constraint are bounded and derived from the schema.
    pub fn validation_issue(&self, arguments: &Value) -> Option<(String, String)> {
        self.validation_issues(arguments).into_iter().next()
    }
    /// Describe at most four argument errors using the prepared validator.
    /// Each path and expected constraint is sanitized and limited to 128 characters.
    /// Submitted values are never included.
    pub fn validation_issues(&self, arguments: &Value) -> Vec<(String, String)> {
        const LIMIT: usize = 4;
        let mut issues: Vec<_> = self
            .validator
            .iter_errors(arguments)
            .take(LIMIT)
            .map(|error| {
                let mut path = error.instance_path().as_str().to_owned();
                let property = match error.kind() {
                    jsonschema::error::ValidationErrorKind::Required {
                        property: Value::String(property),
                    } => Some(property.as_str()),
                    jsonschema::error::ValidationErrorKind::AdditionalProperties { unexpected } => {
                        unexpected.first().map(String::as_str)
                    }
                    _ => None,
                };
                if let Some(property) = property {
                    path.push_str(&pointer_property(property));
                }
                let expected = match error.kind() {
                    jsonschema::error::ValidationErrorKind::Required { .. } => {
                        "property is required".into()
                    }
                    jsonschema::error::ValidationErrorKind::MinLength { limit } => {
                        format!("minLength >= {limit}")
                    }
                    jsonschema::error::ValidationErrorKind::MaxLength { limit } => {
                        format!("maxLength <= {limit}")
                    }
                    jsonschema::error::ValidationErrorKind::MinItems { limit } => {
                        format!("minItems >= {limit}")
                    }
                    jsonschema::error::ValidationErrorKind::MaxItems { limit } => {
                        format!("maxItems <= {limit}")
                    }
                    jsonschema::error::ValidationErrorKind::Minimum { limit } => {
                        format!("minimum >= {}", bounded_schema_scalar(limit))
                    }
                    jsonschema::error::ValidationErrorKind::Maximum { limit } => {
                        format!("maximum <= {}", bounded_schema_scalar(limit))
                    }
                    jsonschema::error::ValidationErrorKind::ExclusiveMinimum { limit } => {
                        format!("exclusiveMinimum > {}", bounded_schema_scalar(limit))
                    }
                    jsonschema::error::ValidationErrorKind::ExclusiveMaximum { limit } => {
                        format!("exclusiveMaximum < {}", bounded_schema_scalar(limit))
                    }
                    jsonschema::error::ValidationErrorKind::Enum { options } => {
                        safe_enum_hint(options)
                            .unwrap_or_else(|| "one of the values in the tool schema".into())
                    }
                    jsonschema::error::ValidationErrorKind::Format { format } => {
                        format!("format {format}")
                    }
                    jsonschema::error::ValidationErrorKind::Pattern { .. }
                    | jsonschema::error::ValidationErrorKind::BacktrackLimitExceeded { .. }
                    | jsonschema::error::ValidationErrorKind::RegexEngineFailure { .. } => {
                        "the declared pattern".into()
                    }
                    jsonschema::error::ValidationErrorKind::Type { kind } => {
                        let types = match kind {
                            jsonschema::error::TypeKind::Single(kind) => kind.to_string(),
                            jsonschema::error::TypeKind::Multiple(kinds) => kinds
                                .iter()
                                .map(|kind| kind.to_string())
                                .collect::<Vec<_>>()
                                .join(" or "),
                        };
                        format!("type {types}")
                    }
                    jsonschema::error::ValidationErrorKind::AdditionalProperties { .. }
                    | jsonschema::error::ValidationErrorKind::UnevaluatedProperties { .. } => {
                        "additionalProperties: false".into()
                    }
                    _ => format!("the declared {} constraint", error.kind().keyword()),
                };
                bounded_validation_issue(path, expected)
            })
            .collect();
        if let Some(args) = arguments.as_object() {
            // Prepared tools also reject unknown root arguments when an imported
            // schema does not declare additionalProperties: false.
            let unexpected = args
                .keys()
                .filter(|key| !self.properties.contains(*key))
                .map(|key| (key, "additionalProperties: false"));
            let missing = self
                .required
                .iter()
                .filter(|key| !args.contains_key(*key))
                .map(|key| (key, "property is required"));
            for (key, expected) in unexpected.chain(missing) {
                if issues.len() == LIMIT {
                    break;
                }
                let issue = bounded_validation_issue(pointer_property(key), expected.into());
                if !issues.contains(&issue) {
                    issues.push(issue);
                }
            }
        }
        issues
    }
    /// Validate and render without cloning the request body's JSON tree.
    pub fn render<'a>(
        &'a self,
        arguments: &'a Value,
    ) -> Result<RenderedRequestRef<'a>, ReifyError> {
        if self.pipeline.is_some() {
            return Err(invalid("workflow requires the sequential executor"));
        }
        self.validate_arguments(arguments)?;
        let args = arguments
            .as_object()
            .ok_or_else(|| invalid("tool arguments must be an object"))?;
        let mut template = self.template.clone();
        let mut encoder = None;
        while (matches!(
            self.execution_mode,
            ToolKind::WireRpc | ToolKind::StreamSubscription | ToolKind::WebSocketSubscription
        ) || self.execution_mode == ToolKind::DocumentReader && !self.required.is_empty())
            && let Some(start) = template.find('{')
        {
            let end = template[start..]
                .find('}')
                .map(|n| n + start)
                .ok_or_else(|| invalid("unclosed path argument"))?;
            let key = &template[start + 1..end];
            // Static document URLs may contain literal braces. Only compiled
            // path inputs, which are required, participate in interpolation.
            if self.execution_mode == ToolKind::DocumentReader
                && !self.required.iter().any(|argument| argument == key)
            {
                break;
            }
            let value = match args.get(key) {
                Some(Value::String(value)) => value.clone(),
                Some(Value::Number(value)) => value.to_string(),
                Some(_) => {
                    return Err(invalid(format!(
                        "path argument {key} must be a string or number"
                    )));
                }
                None => self
                    .path_defaults
                    .get(key)
                    .cloned()
                    .ok_or_else(|| invalid(format!("missing path argument {key}")))?,
            };
            if value.is_empty() || matches!(value.as_str(), "." | "..") {
                return Err(invalid("path argument cannot be empty or a dot segment"));
            }
            if encoder.is_none() {
                encoder = Some(
                    Url::parse("https://encode.invalid/")
                        .map_err(|_| invalid("cannot create path encoder"))?,
                );
            }
            let encoder = encoder
                .as_mut()
                .ok_or_else(|| invalid("missing path encoder"))?;
            encoder.set_path("/");
            encoder
                .path_segments_mut()
                .map_err(|_| invalid("path encoder must be hierarchical"))?
                .push(&value);
            template.replace_range(start..=end, encoder.path().trim_start_matches('/'));
        }
        let mut url =
            Url::parse(&template).map_err(|e| invalid(format!("invalid rendered URL: {e}")))?;
        let allowed = if self.execution_mode == ToolKind::WebSocketSubscription {
            matches!(url.scheme(), "ws" | "wss")
                && url.username().is_empty()
                && url.password().is_none()
                && url.fragment().is_none()
        } else {
            matches!(url.scheme(), "http" | "https")
        };
        if !allowed || url.host_str().is_none() {
            return Err(invalid("rendered URL scheme or authority is invalid"));
        }
        let mut pairs: Vec<_> = self
            .queries
            .iter()
            .filter_map(|(input, upstream)| args.get(input).map(|value| (input, upstream, value)))
            .flat_map(|(input, upstream, value)| {
                value
                    .as_array()
                    .map(Vec::as_slice)
                    .unwrap_or_else(|| std::slice::from_ref(value))
                    .iter()
                    .map(move |value| (input, upstream, value))
            })
            .collect();
        if self.execution_mode == ToolKind::DocumentReader {
            pairs.sort_by(|left, right| left.1.cmp(right.1));
        }
        let mut rendered_pairs = Vec::with_capacity(pairs.len());
        for (input, upstream, value) in pairs {
            let value = match value {
                Value::String(value) => value.clone(),
                Value::Number(value) => value.to_string(),
                Value::Bool(value) => value.to_string(),
                _ => {
                    return Err(invalid(format!(
                        "query argument {input} must contain primitive values"
                    )));
                }
            };
            rendered_pairs.push((upstream.clone(), value));
        }
        if !rendered_pairs.is_empty() {
            let replaced: BTreeSet<_> = rendered_pairs
                .iter()
                .map(|(upstream, _)| upstream.as_str())
                .collect();
            let retained: Vec<_> = url
                .query_pairs()
                .filter(|(name, _)| !replaced.contains(name.as_ref()))
                .map(|(name, value)| (name.into_owned(), value.into_owned()))
                .collect();
            url.set_query(None);
            let mut query = url.query_pairs_mut();
            for (upstream, value) in &rendered_pairs {
                query.append_pair(upstream, value);
            }
            for (name, value) in retained {
                query.append_pair(&name, &value);
            }
        }
        let body = match &self.body {
            BodyTemplate::None => None,
            BodyTemplate::Argument => args.get("body").map(std::borrow::Cow::Borrowed),
            BodyTemplate::Template(template) => Some(std::borrow::Cow::Owned(
                render_body_template(template, args),
            )),
        };
        Ok(RenderedRequestRef {
            url,
            method: &self.method,
            body,
        })
    }
}

pub(crate) fn pointer_escape(property: &str) -> String {
    property.replace('~', "~0").replace('/', "~1")
}

fn pointer_property(property: &str) -> String {
    format!("/{}", pointer_escape(property))
}

fn bounded_validation_issue(path: String, expected: String) -> (String, String) {
    let bounded = |text: String| {
        reify_core::mcp::sanitize_untrusted_text(&text)
            .replace('\n', " ")
            .chars()
            .take(128)
            .collect()
    };
    (bounded(path), bounded(expected))
}

fn bounded_schema_scalar(value: &Value) -> String {
    if value.is_number() {
        serde_json::to_string(value)
            .unwrap_or_else(|_| "declared bound".into())
            .chars()
            .take(32)
            .collect()
    } else {
        "declared bound".into()
    }
}

fn safe_enum_hint(options: &Value) -> Option<String> {
    let values = options.as_array()?;
    if values.is_empty() {
        return None;
    }
    let values = values
        .iter()
        .take(8)
        .map(Value::as_str)
        .collect::<Option<Vec<_>>>()?;
    if values.iter().any(|value| {
        value.is_empty()
            || value.len() > 32
            || !value.is_ascii()
            || !value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"_.:-".contains(&byte))
    }) {
        return None;
    }
    let rendered = serde_json::to_string(&values).ok()?;
    Some(format!("allowed values: {rendered}"))
}
fn render_body_template(template: &Value, arguments: &Map<String, Value>) -> Value {
    match template {
        Value::String(value) if value.starts_with('{') && value.ends_with('}') => arguments
            .get(&value[1..value.len() - 1])
            .cloned()
            .unwrap_or_else(|| template.clone()),
        Value::Array(values) => Value::Array(
            values
                .iter()
                .map(|value| render_body_template(value, arguments))
                .collect(),
        ),
        Value::Object(values) => Value::Object(
            values
                .iter()
                .map(|(key, value)| (key.clone(), render_body_template(value, arguments)))
                .collect(),
        ),
        _ => template.clone(),
    }
}
/// One-shot compatibility renderer. Repeated executors should retain PreparedTool.
pub fn render(tool: &CompiledTool, arguments: &Value) -> Result<RenderedRequest, ReifyError> {
    let prepared = PreparedTool::new(tool)?;
    let result = prepared.render(arguments)?;
    Ok(RenderedRequest {
        url: result.url,
        method: result.method.to_owned(),
        body: result.body.map(std::borrow::Cow::into_owned),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cluster::{EndpointCluster, QueryParameter};
    use chrono::Utc;
    use reify_core::domain::{CapturedFrame, ResourceType};
    use std::collections::BTreeMap;
    use uuid::Uuid;

    fn captured_frame(form_controls: &str) -> CapturedFrame {
        CapturedFrame {
            id: Uuid::nil(),
            url: Url::parse("https://example.test/api/search?q=initial&category=all")
                .expect("fixture URL"),
            method: "GET".into(),
            request_headers: Default::default(),
            request_body: None,
            status_code: 200,
            response_headers: HashMap::from([
                ("content-type".into(), "text/html; charset=utf-8".into()),
                ("x-reify-form-controls".into(), form_controls.into()),
            ]),
            response_body: Some(json!({"items":[]})),
            timestamp: Utc::now(),
            resource_type: ResourceType::Fetch,
        }
    }

    fn search_cluster<'a>(frame: &'a CapturedFrame) -> EndpointCluster<'a> {
        EndpointCluster {
            origin: "https://example.test".into(),
            method: "GET".into(),
            path_template: "/api/search".into(),
            operation: String::new(),
            frames: vec![frame],
            path_parameters: BTreeMap::new(),
            query_parameters: BTreeMap::from([
                (
                    "q".into(),
                    QueryParameter {
                        required: true,
                        samples: vec![json!("initial")],
                    },
                ),
                (
                    "category".into(),
                    QueryParameter {
                        required: true,
                        samples: vec![json!("all")],
                    },
                ),
            ]),
        }
    }

    const CONTROLS: &str = r#"[
        {"name":"q","kind":"string","required":true,"minLength":1,"maxLength":4096},
        {"name":"category","kind":"enum","required":false,"values":["all","science","arts"]}
    ]"#;

    #[test]
    fn argument_issues_bound_paths_count_and_schema_hints_without_submitted_values() {
        let frame = captured_frame(CONTROLS);
        let tool = compile(
            &search_cluster(&frame),
            &AuthContext::default(),
            "search".into(),
        )
        .unwrap();
        let prepared = PreparedTool::new(&tool).unwrap();
        let mut arguments = json!({"q":42,"category":"submitted-enum-secret"});
        for index in 0..16 {
            arguments[format!("field_{index}_\n{}", "x".repeat(256))] =
                json!("submitted-additional-secret");
        }
        let issues = prepared.validation_issues(&arguments);
        assert_eq!(issues.len(), 4);
        for (path, expected) in &issues {
            assert!(path.chars().count() <= 128);
            assert!(expected.chars().count() <= 128);
            assert!(!path.chars().any(char::is_control));
            assert!(!expected.chars().any(char::is_control));
        }
        let encoded = serde_json::to_string(&issues).unwrap();
        assert!(!encoded.contains("submitted-enum-secret"));
        assert!(!encoded.contains("submitted-additional-secret"));
        assert_eq!(
            prepared.validation_issue(&arguments),
            issues.into_iter().next()
        );
    }

    #[test]
    fn credential_examples_exclude_private_body_fields_and_ancestors() {
        let mut frame = captured_frame("[]");
        frame.method = "POST".into();
        frame.request_headers = HashMap::from([("content-type".into(), "application/json".into())]);
        frame.request_body = Some(json!({
            "password":"violet",
            "api_key":"orchard",
            "credentials":{"label":"cedar"},
            "entries":[{"session":"maple","label":"public"}],
            "label":"public",
            "alias":"river"
        }));
        let mut cluster = search_cluster(&frame);
        cluster.method = "POST".into();
        cluster.query_parameters.clear();
        let auth = AuthContext {
            cookies: HashMap::from([("session".into(), "river".into())]),
            ..AuthContext::default()
        };
        let tool = compile(&cluster, &auth, "create".into()).unwrap();
        let body = &tool.definition.input_schema["properties"]["body"];
        for pointer in [
            "/properties/password",
            "/properties/api_key",
            "/properties/credentials/properties/label",
            "/properties/entries/items/properties/session",
            "/properties/alias",
        ] {
            let property = body.pointer(pointer).unwrap();
            assert_eq!(property["type"], "string", "{pointer}");
            assert!(property.get("examples").is_none(), "{pointer}: {property}");
        }
        assert_eq!(body["properties"]["label"]["examples"], json!(["public"]));
        assert_eq!(
            body["properties"]["entries"]["items"]["properties"]["label"]["examples"],
            json!(["public"])
        );
    }

    #[test]
    fn credential_examples_exclude_private_path_parameter_names() {
        let frame = captured_frame("[]");
        let mut cluster = search_cluster(&frame);
        cluster.path_template = "/items/{api_key}/{category}".into();
        cluster.path_parameters = BTreeMap::from([
            ("api_key".into(), vec![json!("orchard")]),
            ("category".into(), vec![json!("public")]),
        ]);
        cluster.query_parameters.clear();
        let tool = compile(&cluster, &AuthContext::default(), "read_item".into()).unwrap();
        let properties = &tool.definition.input_schema["properties"];
        assert_eq!(properties["api_key"]["type"], "string");
        assert!(properties["api_key"].get("examples").is_none());
        assert_eq!(properties["category"]["examples"], json!(["public"]));
        assert_eq!(
            tool.definition.input_schema["required"],
            json!(["api_key", "category"])
        );
    }

    #[test]
    fn exact_get_form_refines_requiredness_bounds_and_public_enums() {
        let frame = captured_frame(CONTROLS);
        let tool = compile(
            &search_cluster(&frame),
            &AuthContext::default(),
            "search".into(),
        )
        .expect("compiled search tool");
        let schema = &tool.definition.input_schema;
        assert_eq!(schema["required"], json!(["q"]));
        assert_eq!(schema["properties"]["q"]["minLength"], 1);
        assert_eq!(schema["properties"]["q"]["maxLength"], 4096);
        assert_eq!(
            schema["properties"]["category"]["enum"],
            json!(["all", "science", "arts"])
        );

        let prepared = PreparedTool::new(&tool).expect("prepared validator");
        assert_eq!(
            prepared.validation_issue(&json!({"q":"","category":"all"})),
            Some(("/q".into(), "minLength >= 1".into()))
        );
        assert_eq!(
            prepared.validation_issue(&json!({"q":"paper","category":"sports"})),
            Some((
                "/category".into(),
                "allowed values: [\"all\",\"science\",\"arts\"]".into()
            ))
        );
        let unknown = prepared
            .validation_issue(&json!({"q":"paper","category":"all","secret":"never echo"}))
            .expect("unknown field rejected");
        assert_eq!(
            unknown,
            ("/secret".into(), "additionalProperties: false".into())
        );
        assert!(!format!("{unknown:?}").contains("never echo"));
    }

    #[test]
    fn conflicting_form_options_are_discarded_for_that_parameter() {
        let frame = captured_frame(CONTROLS);
        let mut cluster = search_cluster(&frame);
        cluster
            .query_parameters
            .get_mut("category")
            .expect("category sample")
            .samples = vec![json!("sports")];
        let tool = compile(&cluster, &AuthContext::default(), "search".into())
            .expect("compiled search tool");
        assert_eq!(
            tool.definition.input_schema["properties"]["category"]["type"],
            "string"
        );
        assert!(
            tool.definition.input_schema["properties"]["category"]
                .get("enum")
                .is_none()
        );
    }

    #[test]
    fn hidden_form_hints_require_safe_values_and_one_matching_submitted_pair() {
        let hidden_controls = r#"[
            {"name":"query","kind":"string","required":false},
            {"name":"searchtype","kind":"hidden","required":false,"values":["all"]}
        ]"#;
        let mut valid = captured_frame(hidden_controls);
        valid.url = Url::parse("https://example.test/search?query=initial&searchtype=all").unwrap();
        valid.response_body = None;
        assert!(frame_form_hints(&valid).is_some());

        for (url, marker, mime) in [
            (
                "https://example.test/search?query=initial",
                hidden_controls,
                "text/html",
            ),
            (
                "https://example.test/search?query=initial&searchtype=all&searchtype=all",
                hidden_controls,
                "text/html",
            ),
            (
                "https://example.test/search?query=initial&searchtype=Bearer+secret",
                r#"[{"name":"query","kind":"string","required":false},{"name":"searchtype","kind":"hidden","required":false,"values":["Bearer secret"]}]"#,
                "text/html",
            ),
            (
                "https://example.test/search?query=initial&searchtype=all",
                hidden_controls,
                "application/json",
            ),
        ] {
            let mut forged = captured_frame(marker);
            forged.url = Url::parse(url).unwrap();
            if mime == "text/html" {
                forged.response_body = None;
            }
            forged
                .response_headers
                .insert("content-type".into(), mime.into());
            assert!(frame_form_hints(&forged).is_none(), "{url} {mime}");
        }

        let mut mislabeled_json = captured_frame(hidden_controls);
        mislabeled_json.url =
            Url::parse("https://example.test/search?query=initial&searchtype=all").unwrap();
        assert!(frame_form_hints(&mislabeled_json).is_none());
    }
}
