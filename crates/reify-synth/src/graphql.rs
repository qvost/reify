//! GraphQL operation selection, introspection type translation and discovery.
//! Documents are fixed execution data; captured variable values are never defaults.
use graphql_parser::{
    parse_query,
    query::{
        Definition, Directive, Document, OperationDefinition, Selection, SelectionSet, Type,
        Value as QueryValue,
    },
};
use reify_core::{
    ReifyError,
    domain::{AuthContext, BodyEncoding, CapturedFrame, CompiledTool, ToolKind},
};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};

type Index<'a> = BTreeMap<&'a str, &'a Value>;
fn invalid() -> ReifyError {
    ReifyError::SchemaValidationError(
        "invalid, ambiguous or oversized GraphQL operation/schema".into(),
    )
}
fn name(value: &str) -> bool {
    value.len() <= 128
        && value
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
}
/// Extract one HTTP or graphql-transport-ws operation envelope.
pub(crate) fn request(frame: &CapturedFrame) -> Option<Value> {
    if frame.is_websocket() {
        if frame
            .response_headers
            .get("sec-websocket-protocol")
            .map(String::as_str)
            != Some("graphql-transport-ws")
        {
            return None;
        }
        return frame
            .request_body
            .as_ref()?
            .as_array()?
            .iter()
            .find(|v| v["type"] == "subscribe")?
            .get("payload")
            .cloned();
    }
    if let Some(body) = frame.request_body.as_ref().filter(|body| {
        body.get("query").is_some_and(Value::is_string) || persisted_query(body).is_some()
    }) {
        return qualified_request(frame, body.clone());
    }
    let mut body = Map::new();
    for (key, value) in frame.url.query_pairs() {
        match key.as_ref() {
            "query" | "operationName" => {
                body.insert(key.into_owned(), json!(value));
            }
            "variables" => {
                body.insert(key.into_owned(), serde_json::from_str(&value).ok()?);
            }
            "extensions" => {
                body.insert(key.into_owned(), serde_json::from_str(&value).ok()?);
            }
            _ => {}
        }
    }
    qualified_request(frame, Value::Object(body))
}

fn qualified_request(frame: &CapturedFrame, envelope: Value) -> Option<Value> {
    let query = envelope.get("query").and_then(Value::as_str);
    // A plain REST search parameter named `query` is not GraphQL evidence.
    // Explicit endpoints/envelopes remain strict, including malformed documents.
    let explicit = frame.url.path_segments().is_some_and(|segments| {
        segments
            .into_iter()
            .any(|segment| segment.eq_ignore_ascii_case("graphql"))
    }) || envelope.get("operationName").is_some()
        || envelope.get("variables").is_some();
    let valid_query =
        query.is_some_and(|query| bounded(query).is_ok() && parse_query::<String>(query).is_ok());
    (valid_query || explicit && (query.is_some() || persisted_query(&envelope).is_some()))
        .then_some(envelope)
}

fn persisted_query(envelope: &Value) -> Option<&Value> {
    let persisted = envelope.pointer("/extensions/persistedQuery")?;
    let hash = persisted.get("sha256Hash")?.as_str()?;
    (persisted.get("version")?.as_u64() == Some(1)
        && hash.len() == 64
        && hash.bytes().all(|byte| byte.is_ascii_hexdigit()))
    .then_some(persisted)
}
fn bounded(query: &str) -> Result<(), ReifyError> {
    if query.len() > 64 * 1024 {
        return Err(invalid());
    }
    // The parser itself enforces its recursion limit. The byte limit bounds
    // token/AST allocation even for shallow documents with many definitions.
    Ok(())
}

fn credential_source(query: &str, credentials: &[&str]) -> bool {
    // Identifier substrings are ordinary syntax, including short locale values
    // such as `en` in `events`. Keep comments and literal source unmasked.
    let bytes = query.as_bytes();
    let mut names = Vec::new();
    let mut cursor = 0;
    while cursor < bytes.len() {
        if bytes[cursor] == b'#' {
            while cursor < bytes.len() && !matches!(bytes[cursor], b'\r' | b'\n') {
                cursor += 1;
            }
        } else if bytes[cursor] == b'"' {
            let block = bytes.get(cursor..cursor + 3) == Some(b"\"\"\"".as_slice());
            cursor += if block { 3 } else { 1 };
            while cursor < bytes.len() {
                if bytes[cursor] == b'\\' {
                    cursor = (cursor + 2).min(bytes.len());
                } else if block && bytes.get(cursor..cursor + 3) == Some(b"\"\"\"".as_slice()) {
                    cursor += 3;
                    break;
                } else if !block && bytes[cursor] == b'"' {
                    cursor += 1;
                    break;
                } else {
                    cursor += 1;
                }
            }
        } else if bytes[cursor].is_ascii_alphabetic() || bytes[cursor] == b'_' {
            let start = cursor;
            while cursor < bytes.len()
                && (bytes[cursor].is_ascii_alphanumeric() || bytes[cursor] == b'_')
            {
                cursor += 1;
            }
            names.push((start, cursor));
        } else {
            cursor += 1;
        }
    }
    credentials.iter().any(|secret| {
        query.match_indices(secret).any(|(start, _)| {
            let end = start + secret.len();
            names
                .partition_point(|(name_start, _)| *name_start <= start)
                .checked_sub(1)
                .and_then(|index| names.get(index))
                .filter(|(_, name_end)| end <= *name_end)
                .is_none_or(|(name_start, name_end)| start == *name_start && end == *name_end)
        })
    })
}

fn credential_literal(value: &QueryValue<'_, String>, credentials: &[&str]) -> bool {
    match value {
        QueryValue::String(value) | QueryValue::Enum(value) => credentials
            .iter()
            .any(|credential| value.contains(credential)),
        QueryValue::List(values) => values
            .iter()
            .any(|value| credential_literal(value, credentials)),
        QueryValue::Object(values) => values
            .values()
            .any(|value| credential_literal(value, credentials)),
        _ => false,
    }
}

fn credential_directive(directives: &[Directive<'_, String>], credentials: &[&str]) -> bool {
    directives.iter().any(|directive| {
        directive
            .arguments
            .iter()
            .any(|(_, value)| credential_literal(value, credentials))
    })
}

fn credential_selection(set: &SelectionSet<'_, String>, credentials: &[&str]) -> bool {
    set.items.iter().any(|selection| match selection {
        Selection::Field(field) => {
            field
                .arguments
                .iter()
                .any(|(_, value)| credential_literal(value, credentials))
                || credential_directive(&field.directives, credentials)
                || credential_selection(&field.selection_set, credentials)
        }
        Selection::InlineFragment(fragment) => {
            credential_directive(&fragment.directives, credentials)
                || credential_selection(&fragment.selection_set, credentials)
        }
        Selection::FragmentSpread(spread) => credential_directive(&spread.directives, credentials),
    })
}

fn known_credentials(auth: &AuthContext) -> Vec<&str> {
    auth.cookies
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
        .collect()
}

fn reject_fixed_credentials(
    query: &str,
    document: &Document<'_, String>,
    auth: &AuthContext,
) -> Result<(), ReifyError> {
    let credentials = known_credentials(auth);
    if credentials.is_empty() {
        return Ok(());
    }
    // Inspect decoded literals too, so GraphQL escapes cannot hide a secret.
    // Reject the fixed document rather than rewriting its operation or defaults.
    let contains = credential_source(query, &credentials)
        || document.definitions.iter().any(|definition| {
            let (variables, directives, selections) = match definition {
                Definition::Fragment(fragment) => {
                    return credential_directive(&fragment.directives, &credentials)
                        || credential_selection(&fragment.selection_set, &credentials);
                }
                Definition::Operation(operation) => match operation {
                    OperationDefinition::Query(op) => (
                        op.variable_definitions.as_slice(),
                        op.directives.as_slice(),
                        &op.selection_set,
                    ),
                    OperationDefinition::Mutation(op) => (
                        op.variable_definitions.as_slice(),
                        op.directives.as_slice(),
                        &op.selection_set,
                    ),
                    OperationDefinition::Subscription(op) => (
                        op.variable_definitions.as_slice(),
                        op.directives.as_slice(),
                        &op.selection_set,
                    ),
                    OperationDefinition::SelectionSet(set) => (&[][..], &[][..], set),
                },
            };
            variables.iter().any(|variable| {
                variable
                    .default_value
                    .as_ref()
                    .is_some_and(|value| credential_literal(value, &credentials))
            }) || credential_directive(directives, &credentials)
                || credential_selection(selections, &credentials)
        });
    if contains { Err(invalid()) } else { Ok(()) }
}
fn index(schema: &Value) -> Result<Index<'_>, ReifyError> {
    let types = schema
        .get("types")
        .and_then(Value::as_array)
        .filter(|types| types.len() <= 1024)
        .ok_or_else(invalid)?;
    let mut result = BTreeMap::new();
    let mut count = 0;
    for ty in types {
        let key = ty["name"]
            .as_str()
            .filter(|key| name(key))
            .ok_or_else(invalid)?;
        if result.insert(key, ty).is_some() {
            return Err(invalid());
        }
        for property in ["fields", "inputFields", "enumValues"] {
            if let Some(fields) = ty[property].as_array() {
                count += fields.len();
                if count > 8192 {
                    return Err(invalid());
                }
            }
        }
    }
    Ok(result)
}
fn endpoint(frame: &CapturedFrame) -> (String, String) {
    let mut url = frame.url.clone();
    if url.scheme() == "ws" {
        let _ = url.set_scheme("http");
    } else if url.scheme() == "wss" {
        let _ = url.set_scheme("https");
    }
    (url.origin().ascii_serialization(), url.path().into())
}
pub(crate) fn schema_for<'a>(
    frames: &'a [CapturedFrame],
    frame: &CapturedFrame,
) -> Option<&'a Value> {
    let key = endpoint(frame);
    frames
        .iter()
        .filter(|f| {
            f.is_graphql() && !f.is_ssr_projection() && !f.is_websocket() && endpoint(f) == key
        })
        .find_map(|f| f.response_body.as_ref()?.pointer("/data/__schema"))
}
fn nullable(schema: Value) -> Value {
    json!({"anyOf":[schema,{"type":"null"}]})
}
fn type_schema(
    ty: &Value,
    types: &Index<'_>,
    nonnull: bool,
    depth: usize,
) -> Result<Value, ReifyError> {
    if depth >= 32 {
        return Err(invalid());
    }
    let kind = ty["kind"].as_str().ok_or_else(invalid)?;
    if kind == "NON_NULL" {
        return type_schema(&ty["ofType"], types, true, depth + 1);
    }
    let result = if kind == "LIST" {
        json!({"type":"array","items":type_schema(&ty["ofType"],types,false,depth+1)?,"maxItems":4096})
    } else {
        let key = ty["name"]
            .as_str()
            .filter(|key| name(key))
            .ok_or_else(invalid)?;
        match key {
            "Int" => json!({"type":"integer","minimum":-2147483648i64,"maximum":2147483647}),
            "Float" => json!({"type":"number"}),
            "Boolean" => json!({"type":"boolean"}),
            "String" => json!({"type":"string"}),
            "ID" => json!({"type":["string","integer"]}),
            _ => match types.get(key).map(|ty| ty["kind"].as_str()) {
                Some(Some("ENUM")) => {
                    let values = types[key]["enumValues"].as_array().ok_or_else(invalid)?;
                    let values: Vec<_> = values
                        .iter()
                        .map(|v| v["name"].as_str().filter(|s| name(s)).ok_or_else(invalid))
                        .collect::<Result<_, _>>()?;
                    if values.is_empty() {
                        return Err(invalid());
                    }
                    json!({"type":"string","enum":values})
                }
                Some(Some("INPUT_OBJECT")) => json!({"$ref":format!("#/$defs/{key}")}),
                _ => json!({}), // A custom scalar's JSON representation is not specified.
            },
        }
    };
    Ok(if nonnull { result } else { nullable(result) })
}
fn required(ty: &Value) -> bool {
    ty["type"]["kind"] == "NON_NULL" && ty.get("defaultValue").is_none_or(Value::is_null)
}
fn input_fields(fields: &[Value], types: &Index<'_>) -> Result<Value, ReifyError> {
    if fields.len() > 128 {
        return Err(invalid());
    }
    let mut properties = Map::new();
    let mut needed = Vec::new();
    for field in fields {
        let key = field["name"]
            .as_str()
            .filter(|key| name(key))
            .ok_or_else(invalid)?;
        if properties
            .insert(key.into(), type_schema(&field["type"], types, false, 0)?)
            .is_some()
        {
            return Err(invalid());
        }
        if required(field) {
            needed.push(key);
        }
    }
    Ok(
        json!({"type":"object","properties":properties,"required":needed,"additionalProperties":false}),
    )
}

fn collect_definition_refs(value: &Value, output: &mut BTreeSet<String>, depth: usize) {
    if depth >= 64 {
        return;
    }
    match value {
        Value::Object(properties) => {
            if let Some(reference) = properties.get("$ref").and_then(Value::as_str)
                && let Some(name) = reference.strip_prefix("#/$defs/")
            {
                output.insert(name.to_owned());
            }
            for value in properties.values() {
                collect_definition_refs(value, output, depth + 1);
            }
        }
        Value::Array(values) => {
            for value in values {
                collect_definition_refs(value, output, depth + 1);
            }
        }
        _ => {}
    }
}

fn prune_unreachable_definitions(schema: &mut Value) {
    let mut reachable = BTreeSet::new();
    if let Some(properties) = schema.get("properties") {
        collect_definition_refs(properties, &mut reachable, 0);
    }
    let Some(definitions) = schema.get_mut("$defs").and_then(Value::as_object_mut) else {
        return;
    };
    let mut pending: Vec<_> = reachable.iter().cloned().collect();
    while let Some(name) = pending.pop() {
        if let Some(definition) = definitions.get(&name) {
            let previous = reachable.len();
            collect_definition_refs(definition, &mut reachable, 0);
            if reachable.len() > previous {
                pending.extend(reachable.iter().cloned());
            }
        }
    }
    definitions.retain(|name, _| reachable.contains(name));
}
fn ast_type(ty: &Type<'_, String>) -> Value {
    match ty {
        Type::NamedType(key) => json!({"kind":"SCALAR","name":key}),
        Type::NonNullType(inner) => json!({"kind":"NON_NULL","ofType":ast_type(inner)}),
        Type::ListType(inner) => json!({"kind":"LIST","ofType":ast_type(inner)}),
    }
}
fn underlying(ty: &Value, depth: usize) -> Result<&str, ReifyError> {
    if depth >= 32 {
        return Err(invalid());
    }
    if matches!(ty["kind"].as_str(), Some("LIST" | "NON_NULL")) {
        underlying(&ty["ofType"], depth + 1)
    } else {
        ty["name"]
            .as_str()
            .filter(|key| name(key))
            .ok_or_else(invalid)
    }
}
fn type_string(ty: &Value, depth: usize) -> Result<String, ReifyError> {
    if depth >= 32 {
        return Err(invalid());
    }
    Ok(match ty["kind"].as_str() {
        Some("NON_NULL") => format!("{}!", type_string(&ty["ofType"], depth + 1)?),
        Some("LIST") => format!("[{}]", type_string(&ty["ofType"], depth + 1)?),
        _ => underlying(ty, 0)?.into(),
    })
}
fn selection(
    types: &Index<'_>,
    ty: &Value,
    depth: usize,
    budget: &mut usize,
) -> Result<String, ReifyError> {
    let key = underlying(ty, 0)?;
    let Some(ty) = types.get(key) else {
        return Ok(String::new());
    };
    if !matches!(ty["kind"].as_str(), Some("OBJECT" | "INTERFACE" | "UNION")) {
        return Ok(String::new());
    }
    if depth >= 5 || *budget == 0 {
        return Ok(" { __typename }".into());
    }
    let mut names = Vec::new();
    if let Some(fields) = ty["fields"].as_array() {
        for field in fields.iter().take(16) {
            if *budget == 0 {
                break;
            }
            if field["args"]
                .as_array()
                .is_some_and(|args| args.iter().any(required))
            {
                continue;
            }
            let field_name = field["name"]
                .as_str()
                .filter(|key| name(key))
                .ok_or_else(invalid)?;
            *budget -= 1;
            names.push(format!(
                "{field_name}{}",
                selection(types, &field["type"], depth + 1, budget)?
            ));
        }
    }
    if names.is_empty() {
        names.push("__typename".into());
    }
    Ok(format!(" {{ {} }}", names.join(" ")))
}
fn operation_name<'a>(op: &'a OperationDefinition<'_, String>) -> Option<&'a str> {
    match op {
        OperationDefinition::Query(op) => op.name.as_deref(),
        OperationDefinition::Mutation(op) => op.name.as_deref(),
        OperationDefinition::Subscription(op) => op.name.as_deref(),
        OperationDefinition::SelectionSet(_) => None,
    }
}
fn selected_operation<'a, 'q>(
    document: &'a Document<'q, String>,
    envelope: &Value,
) -> Result<&'a OperationDefinition<'q, String>, ReifyError> {
    let operations: Vec<_> = document
        .definitions
        .iter()
        .filter_map(|d| match d {
            Definition::Operation(op) => Some(op),
            _ => None,
        })
        .collect();
    let selected = if let Some(key) = envelope.get("operationName").filter(|v| !v.is_null()) {
        let key = key.as_str().ok_or_else(invalid)?;
        let found: Vec<_> = operations
            .iter()
            .copied()
            .filter(|op| operation_name(op) == Some(key))
            .collect();
        if found.len() != 1 {
            return Err(invalid());
        }
        found[0]
    } else {
        if operations.len() != 1 {
            return Err(invalid());
        }
        operations[0]
    };
    Ok(selected)
}

fn root_fields(
    document: &Document<'_, String>,
    set: &SelectionSet<'_, String>,
    visited: &mut BTreeSet<String>,
    fields: &mut BTreeSet<String>,
) {
    for selection in &set.items {
        match selection {
            Selection::Field(field) if field.directives.is_empty() => {
                fields.insert(field.name.clone());
            }
            Selection::InlineFragment(fragment) if fragment.directives.is_empty() => {
                root_fields(document, &fragment.selection_set, visited, fields);
            }
            Selection::FragmentSpread(spread)
                if spread.directives.is_empty() && visited.insert(spread.fragment_name.clone()) =>
            {
                if let Some(fragment) =
                    document
                        .definitions
                        .iter()
                        .find_map(|definition| match definition {
                            Definition::Fragment(fragment)
                                if fragment.name == spread.fragment_name =>
                            {
                                Some(fragment)
                            }
                            _ => None,
                        })
                {
                    root_fields(document, &fragment.selection_set, visited, fields);
                }
            }
            _ => {}
        }
    }
}
fn observed_fields(
    frames: &[CapturedFrame],
    scope: &url::Url,
    allowed_api_hosts: &[String],
) -> Result<BTreeSet<(String, String, String, String)>, ReifyError> {
    let mut covered = BTreeSet::new();
    for frame in frames {
        let in_scope = frame.url.origin() == scope.origin()
            || reify_core::security::is_allowed_api_origin(scope, &frame.url, allowed_api_hosts);
        if !in_scope
            || frame.is_ssr_projection()
            || !((200..300).contains(&frame.status_code) || frame.is_websocket())
        {
            continue;
        }
        let Some(envelope) = request(frame) else {
            continue;
        };
        let Some(query) = envelope["query"].as_str() else {
            continue;
        };
        bounded(query)?;
        let document = parse_query::<String>(query).map_err(|_| invalid())?;
        let selected = selected_operation(&document, &envelope)?;
        let (kind, selections) = match selected {
            OperationDefinition::Query(op) => ("query", &op.selection_set),
            OperationDefinition::Mutation(op) => ("mutation", &op.selection_set),
            OperationDefinition::Subscription(op) => ("subscription", &op.selection_set),
            OperationDefinition::SelectionSet(set) => ("query", set),
        };
        let mut fields = BTreeSet::new();
        root_fields(&document, selections, &mut BTreeSet::new(), &mut fields);
        let (origin, path) = endpoint(frame);
        covered.extend(
            fields
                .into_iter()
                .map(|field| (origin.clone(), path.clone(), kind.into(), field)),
        );
    }
    Ok(covered)
}

/// Generate bounded operation observations from an actual same-endpoint schema.
pub(crate) fn discover(
    frames: &[CapturedFrame],
    scope: &url::Url,
    allowed_api_hosts: &[String],
) -> Result<Vec<CapturedFrame>, ReifyError> {
    let mut result = Vec::new();
    let mut sources: BTreeMap<_, &CapturedFrame> = BTreeMap::new();
    for frame in frames {
        if frame.url.origin() != scope.origin()
            && !reify_core::security::is_allowed_api_origin(scope, &frame.url, allowed_api_hosts)
        {
            continue;
        }
        if !frame.is_graphql()
            || frame.is_ssr_projection()
            || frame.is_websocket()
            || !frame.url.username().is_empty()
            || frame.url.password().is_some()
        {
            continue;
        }
        let Some(schema) = frame
            .response_body
            .as_ref()
            .and_then(|v| v.pointer("/data/__schema"))
        else {
            continue;
        };
        let key = endpoint(frame);
        if let Some(source) = sources.get(&key) {
            if source
                .response_body
                .as_ref()
                .and_then(|v| v.pointer("/data/__schema"))
                != Some(schema)
            {
                return Err(invalid());
            }
        } else {
            sources.insert(key, frame);
        }
    }
    let covered = observed_fields(frames, scope, allowed_api_hosts)?;
    // Ordered endpoints keep the candidate cap independent of capture ordering.
    for frame in sources.into_values() {
        let schema = frame
            .response_body
            .as_ref()
            .and_then(|v| v.pointer("/data/__schema"))
            .ok_or_else(invalid)?;
        let types = index(schema)?;
        for (root, kind) in [
            ("queryType", "query"),
            ("mutationType", "mutation"),
            ("subscriptionType", "subscription"),
        ] {
            // Introspection establishes types, not a subscription transport.
            let websocket = (kind == "subscription")
                .then(|| {
                    frames
                        .iter()
                        .filter(|f| {
                            f.is_websocket()
                                && endpoint(f) == endpoint(frame)
                                && f.response_headers
                                    .get("sec-websocket-protocol")
                                    .map(String::as_str)
                                    == Some("graphql-transport-ws")
                        })
                        .min_by_key(|f| f.url.as_str())
                })
                .flatten();
            if kind == "subscription"
                && websocket.is_none()
                && !frames.iter().any(|f| {
                    endpoint(f) == endpoint(frame)
                        && f.response_headers.get("x-reify-stream").map(String::as_str)
                            == Some("sse")
                })
            {
                continue;
            }
            let Some(root_type) = schema[root]["name"].as_str().and_then(|key| types.get(key))
            else {
                continue;
            };
            let fields = root_type["fields"].as_array().ok_or_else(invalid)?;
            for field in fields {
                if result.len() >= 128 {
                    return Ok(result);
                }
                let key = field["name"]
                    .as_str()
                    .filter(|key| name(key))
                    .ok_or_else(invalid)?;
                let (origin, path) = endpoint(frame);
                if key.starts_with("__")
                    || covered.contains(&(origin, path, kind.into(), key.into()))
                {
                    continue;
                }
                let args = field["args"].as_array().ok_or_else(invalid)?;
                if args.len() > 128 {
                    return Err(invalid());
                }
                let mut variables = Vec::new();
                let mut bindings = Vec::new();
                for arg in args {
                    let key = arg["name"]
                        .as_str()
                        .filter(|key| name(key))
                        .ok_or_else(invalid)?;
                    // A server argument default must survive omission, so optional
                    // variables intentionally drop its outer non-null wrapper.
                    let ty = if !required(arg) && arg["type"]["kind"] == "NON_NULL" {
                        &arg["type"]["ofType"]
                    } else {
                        &arg["type"]
                    };
                    variables.push(format!("${key}: {}", type_string(ty, 0)?));
                    bindings.push(format!("{key}: ${key}"));
                }
                let variables = if variables.is_empty() {
                    String::new()
                } else {
                    format!("({})", variables.join(", "))
                };
                let bindings = if bindings.is_empty() {
                    String::new()
                } else {
                    format!("({})", bindings.join(", "))
                };
                let op = format!("Reify_{kind}_{key}");
                let query = format!(
                    "{kind} {op}{variables} {{ {key}{bindings}{} }}",
                    selection(&types, &field["type"], 0, &mut 64)?
                );
                let mut url = frame.url.clone();
                url.set_query(None);
                let mut generated = CapturedFrame {
                    id: frame.id,
                    url,
                    method: "POST".into(),
                    request_headers: std::collections::HashMap::from([(
                        "content-type".into(),
                        "application/json".into(),
                    )]),
                    request_body: Some(json!({"operationName":op,"query":query})),
                    status_code: 200,
                    response_headers: std::collections::HashMap::from([(
                        "content-type".into(),
                        if kind == "subscription" {
                            "text/event-stream"
                        } else {
                            "application/json"
                        }
                        .into(),
                    )]),
                    response_body: None,
                    timestamp: frame.timestamp,
                    resource_type: frame.resource_type,
                };
                if let Some(websocket) = websocket {
                    generated.url = websocket.url.clone();
                    generated.method = "GET".into();
                    generated.status_code = 101;
                    generated.resource_type = websocket.resource_type;
                    generated.response_headers = websocket.response_headers.clone();
                    generated.request_body = Some(
                        json!([{"type":"connection_init"},{"type":"subscribe","id":"reify","payload":generated.request_body.take()}]),
                    );
                } else if kind == "subscription" {
                    generated
                        .response_headers
                        .insert("x-reify-stream".into(), "sse".into());
                }
                result.push(generated);
            }
        }
    }
    Ok(result)
}

pub(crate) fn enrich(
    tool: &mut CompiledTool,
    cluster: &crate::cluster::EndpointCluster<'_>,
    schema: Option<&Value>,
    auth: &AuthContext,
) -> Result<(), ReifyError> {
    let frame = cluster.frames.first().copied().ok_or_else(invalid)?;
    let original_method = tool.execution.http_method.clone();
    let original_mutation = tool.is_mutation;
    let Some(envelope) = request(frame) else {
        return Ok(());
    };
    let Some(query) = envelope["query"].as_str() else {
        return enrich_persisted_query(tool, frame, &envelope, auth);
    };
    bounded(query)?;
    let document = parse_query::<String>(query).map_err(|_| invalid())?;
    if document.definitions.len() > 128 {
        return Err(invalid());
    }
    reject_fixed_credentials(query, &document, auth)?;
    let selected = selected_operation(&document, &envelope)?;
    let (kind, vars, selections) = match selected {
        OperationDefinition::Query(op) => (
            "query",
            op.variable_definitions.as_slice(),
            &op.selection_set,
        ),
        OperationDefinition::Mutation(op) => (
            "mutation",
            op.variable_definitions.as_slice(),
            &op.selection_set,
        ),
        OperationDefinition::Subscription(op) => (
            "subscription",
            op.variable_definitions.as_slice(),
            &op.selection_set,
        ),
        OperationDefinition::SelectionSet(set) => ("query", &[][..], set),
    };
    if vars.len() > 128 {
        return Err(invalid());
    }
    let types = match schema {
        Some(schema) => index(schema)?,
        None => Index::new(),
    };
    let mut definitions = Map::new();
    for (key, ty) in &types {
        if ty["kind"] == "INPUT_OBJECT" {
            definitions.insert(
                (*key).into(),
                input_fields(ty["inputFields"].as_array().ok_or_else(invalid)?, &types)?,
            );
        }
    }
    let mut properties = Map::new();
    let mut required_vars = Vec::new();
    for var in vars {
        if !name(&var.name)
            || properties
                .insert(
                    var.name.clone(),
                    type_schema(&ast_type(&var.var_type), &types, false, 0)?,
                )
                .is_some()
        {
            return Err(invalid());
        }
        if matches!(var.var_type, Type::NonNullType(_)) && var.default_value.is_none() {
            required_vars.push(var.name.clone());
        }
    }
    tool.definition.input_schema["properties"]
        .as_object_mut()
        .ok_or_else(invalid)?
        .remove("body");
    let required_inputs = tool.definition.input_schema["required"]
        .as_array_mut()
        .ok_or_else(invalid)?;
    required_inputs.retain(|v| v != "body");
    required_inputs.push(json!("variables"));
    tool.definition.input_schema["properties"]["variables"] = json!({"type":"object","properties":properties,"required":required_vars,"additionalProperties":false});
    if !definitions.is_empty() {
        tool.definition.input_schema["$defs"] = Value::Object(definitions);
        prune_unreachable_definitions(&mut tool.definition.input_schema);
    }
    // This fixed envelope cannot be changed into a different operation at call time.
    let mut body = json!({"query":query,"variables":"{variables}"});
    if let Some(key) = operation_name(selected) {
        body["operationName"] = json!(key);
    }
    if frame.is_websocket() {
        tool.definition.input_schema["properties"]["connection"] = json!({"type":"object","description":"Explicit connection_init payload. Supply {} when handshake headers provide authentication. Observed secrets are never replayed."});
        tool.definition.input_schema["required"]
            .as_array_mut()
            .ok_or_else(invalid)?
            .push(json!("connection"));
        tool.execution.body_template = Some(
            json!([{"type":"connection_init","payload":"{connection}"},{"id":"reify","type":"subscribe","payload":body}]),
        );
    } else {
        // GET captures become POST requests so fixed operation text and JSON variables
        // cannot collide with URL interpolation or leak into a query string.
        for key in ["query", "operationName", "variables", "extensions"] {
            let arguments: Vec<_> = tool
                .execution
                .query_param_mappings
                .iter()
                .filter(|(_, v)| v.as_str() == key)
                .map(|(k, _)| k.clone())
                .collect();
            for arg in arguments {
                tool.execution.query_param_mappings.remove(&arg);
                tool.definition.input_schema["properties"]
                    .as_object_mut()
                    .ok_or_else(invalid)?
                    .remove(&arg);
                tool.definition.input_schema["required"]
                    .as_array_mut()
                    .ok_or_else(invalid)?
                    .retain(|v| v != &arg);
            }
        }
        tool.execution.http_method = "POST".into();
        tool.execution.body_template = Some(body);
        tool.execution.body_encoding = BodyEncoding::Json;
    }
    if kind == "subscription" && tool.execution_mode != ToolKind::WebSocketSubscription {
        tool.execution_mode = ToolKind::StreamSubscription;
    }
    tool.is_mutation = tool.execution.is_mutation(tool.execution_mode);
    let tags = &mut tool.definition.metadata.as_mut().ok_or_else(invalid)?.tags;
    tags.retain(|tag| {
        ![
            "get", "head", "options", "post", "put", "patch", "delete", "mutation",
        ]
        .contains(&tag.as_str())
    });
    tags.push(tool.execution.http_method.to_ascii_lowercase());
    if tool.is_mutation {
        tags.push("mutation".into());
    }
    tags.push("graphql".into());
    tags.push(format!("graphql_{kind}"));
    if selections
        .items
        .iter()
        .any(|s| matches!(s,Selection::Field(f) if f.name=="__schema" || f.name=="__type"))
    {
        tags.push("graphql_introspection".into());
    }
    if let Some(schema) = schema {
        let root = format!("{kind}Type");
        if let Some(key) = schema[&root]["name"].as_str() {
            let output = selection_schema(
                &types,
                &document,
                key,
                selections,
                0,
                &mut SelectionWork::new(),
            )?;
            let output = json!({"type":"object","properties":{"data":nullable(output),"errors":{"type":"array","items":{"type":"object"}},"extensions":{"type":"object"}},"anyOf":[{"required":["data"]},{"required":["errors"]}],"additionalProperties":false});
            tool.definition.output_schema = Some(
                if frame.is_websocket() || tool.execution_mode == ToolKind::StreamSubscription {
                    json!({"type":"object","properties":{"messages":{"type":"array","items":output,"maxItems":256}},"required":["messages"],"additionalProperties":false})
                } else {
                    output
                },
            );
        }
    }
    if schema.is_none() && tool.execution_mode == ToolKind::StreamSubscription {
        let samples: Vec<_> = cluster
            .frames
            .iter()
            .filter_map(|frame| frame.response_body.as_ref())
            .flat_map(|body| {
                body.get("messages")
                    .and_then(Value::as_array)
                    .map(Vec::as_slice)
                    .unwrap_or_else(|| std::slice::from_ref(body))
            })
            .collect();
        tool.definition.output_schema = Some(
            json!({"type":"object","properties":{"messages":{"type":"array","items":crate::schema::induce_refs(&samples)?,"maxItems":256}},"required":["messages"],"additionalProperties":false}),
        );
    }
    if tool.definition.output_schema.is_none()
        && let Some(response) = &frame.response_body
    {
        tool.definition.output_schema =
            Some(crate::schema::induce(std::slice::from_ref(response))?);
    }
    if frame.is_websocket() {
        tool.definition.description = tool.definition.description.replace("Does not coordinate acknowledgement-dependent protocols; requires SSE Accept for incremental delivery.", "Waits for connection_ack before subscribing, answers protocol pings, and returns only this operation's execution results; requires SSE Accept for incremental delivery.");
    }
    tool.definition.description = tool.definition.description.replace(
        &format!("using {original_method} "),
        &format!("using {} ", tool.execution.http_method),
    );
    if tool.is_mutation && !original_mutation {
        tool.definition
            .description
            .push_str(" Mutates upstream state.");
    }
    tool.definition
        .description
        .push_str(" Fixed GraphQL query; pass variables only.");
    tool.definition.validate()
}

fn enrich_persisted_query(
    tool: &mut CompiledTool,
    frame: &CapturedFrame,
    envelope: &Value,
    auth: &AuthContext,
) -> Result<(), ReifyError> {
    let persisted = persisted_query(envelope).ok_or_else(invalid)?;
    let original_method = tool.execution.http_method.clone();
    let original_mutation = tool.is_mutation;
    let properties = tool.definition.input_schema["properties"]
        .as_object_mut()
        .ok_or_else(invalid)?;
    properties.remove("body");
    properties.insert(
        "variables".into(),
        json!({"type":"object","additionalProperties":true}),
    );
    let required = tool.definition.input_schema["required"]
        .as_array_mut()
        .ok_or_else(invalid)?;
    required.retain(|value| value != "body");
    required.push(json!("variables"));

    let fixed = ["query", "operationName", "variables", "extensions"];
    let mapped: Vec<_> = tool
        .execution
        .query_param_mappings
        .iter()
        .filter(|(_, upstream)| fixed.contains(&upstream.as_str()))
        .map(|(argument, _)| argument.clone())
        .collect();
    for argument in mapped {
        tool.execution.query_param_mappings.remove(&argument);
        tool.definition.input_schema["properties"]
            .as_object_mut()
            .ok_or_else(invalid)?
            .remove(&argument);
        tool.definition.input_schema["required"]
            .as_array_mut()
            .ok_or_else(invalid)?
            .retain(|value| value != &argument);
    }

    let mut body = json!({"extensions":{"persistedQuery":{
        "version":1,"sha256Hash":persisted["sha256Hash"]
    }},"variables":"{variables}"});
    if let Some(operation_name) = envelope.get("operationName").and_then(Value::as_str) {
        if !name(operation_name) || known_credentials(auth).contains(&operation_name) {
            return Err(invalid());
        }
        body["operationName"] = json!(operation_name);
    }
    tool.execution.body_encoding = BodyEncoding::Json;
    if frame.is_websocket() {
        tool.definition.input_schema["properties"]["connection"] = json!({"type":"object","description":"Explicit connection_init payload. Supply {} when handshake headers provide authentication. Observed secrets are never replayed."});
        tool.definition.input_schema["required"]
            .as_array_mut()
            .ok_or_else(invalid)?
            .push(json!("connection"));
        tool.execution.body_template = Some(
            json!([{"type":"connection_init","payload":"{connection}"},{"id":"reify","type":"subscribe","payload":body}]),
        );
        tool.definition.description = tool.definition.description.replace("Does not coordinate acknowledgement-dependent protocols; requires SSE Accept for incremental delivery.", "Waits for connection_ack before subscribing, answers protocol pings, and returns only this operation's execution results; requires SSE Accept for incremental delivery.");
    } else {
        tool.execution.http_method = "POST".into();
        tool.execution.body_template = Some(body);
    }
    tool.is_mutation = tool.execution.is_mutation(tool.execution_mode);
    if let Some(metadata) = &mut tool.definition.metadata {
        metadata.tags.retain(|tag| {
            ![
                "get", "head", "options", "post", "put", "patch", "delete", "mutation",
            ]
            .contains(&tag.as_str())
        });
        metadata
            .tags
            .push(tool.execution.http_method.to_ascii_lowercase());
        if tool.is_mutation {
            metadata.tags.push("mutation".into());
        }
        if !metadata.tags.iter().any(|tag| tag == "graphql") {
            metadata.tags.push("graphql".into());
        }
    }
    if tool.definition.output_schema.is_none()
        && let Some(response) = frame.response_body.as_ref()
    {
        tool.definition.output_schema =
            Some(crate::schema::induce(std::slice::from_ref(response))?);
    }
    tool.definition.description = tool.definition.description.replace(
        &format!("using {original_method} "),
        &format!("using {} ", tool.execution.http_method),
    );
    if tool.is_mutation && !original_mutation {
        tool.definition
            .description
            .push_str(" Mutates upstream state.");
    }
    tool.definition
        .description
        .push_str(" Fixed persisted GraphQL operation; pass variables only.");
    tool.definition.validate()
}
fn type_condition_key<'a>(
    condition: Option<&'a graphql_parser::query::TypeCondition<'_, String>>,
    fallback: &'a str,
) -> &'a str {
    match condition {
        Some(graphql_parser::query::TypeCondition::On(key)) => key,
        None => fallback,
    }
}

fn merge_selection_properties(target: &mut Map<String, Value>, selection: Value) {
    if let Some(properties) = selection.get("properties").and_then(Value::as_object) {
        for (name, schema) in properties {
            target.entry(name.clone()).or_insert_with(|| schema.clone());
        }
    }
}

// Every branch shares one operation budget. Cycle detection alone does not
// bound the work of repeated sibling fragment spreads.
struct SelectionWork {
    fragments: BTreeSet<String>,
    remaining: usize,
}

impl SelectionWork {
    fn new() -> Self {
        Self {
            fragments: BTreeSet::new(),
            remaining: 4096,
        }
    }
}

fn selection_schema(
    types: &Index<'_>,
    document: &Document<'_, String>,
    key: &str,
    set: &SelectionSet<'_, String>,
    depth: usize,
    work: &mut SelectionWork,
) -> Result<Value, ReifyError> {
    if depth >= 16 {
        return Err(invalid());
    }
    let mut properties = Map::new();
    for selection in &set.items {
        work.remaining = work.remaining.checked_sub(1).ok_or_else(invalid)?;
        match selection {
            Selection::Field(field) => {
                let ty = types
                    .get(key)
                    .and_then(|ty| ty["fields"].as_array())
                    .and_then(|fields| fields.iter().find(|f| f["name"] == field.name));
                let schema = if field.name == "__typename" {
                    json!({"type":"string"})
                } else if let Some(ty) = ty {
                    output_type(
                        types,
                        document,
                        &ty["type"],
                        &field.selection_set,
                        depth + 1,
                        false,
                        work,
                    )?
                } else {
                    json!({})
                };
                properties.insert(field.alias.as_ref().unwrap_or(&field.name).clone(), schema);
            }
            Selection::InlineFragment(fragment) if fragment.directives.is_empty() => {
                let fragment_key = type_condition_key(fragment.type_condition.as_ref(), key);
                let selected = selection_schema(
                    types,
                    document,
                    fragment_key,
                    &fragment.selection_set,
                    depth + 1,
                    work,
                )?;
                merge_selection_properties(&mut properties, selected);
            }
            Selection::FragmentSpread(spread)
                if spread.directives.is_empty()
                    && work.fragments.insert(spread.fragment_name.clone()) =>
            {
                if let Some(fragment) =
                    document
                        .definitions
                        .iter()
                        .find_map(|definition| match definition {
                            Definition::Fragment(fragment)
                                if fragment.name == spread.fragment_name
                                    && fragment.directives.is_empty() =>
                            {
                                Some(fragment)
                            }
                            _ => None,
                        })
                {
                    let fragment_key = type_condition_key(Some(&fragment.type_condition), key);
                    let selected = selection_schema(
                        types,
                        document,
                        fragment_key,
                        &fragment.selection_set,
                        depth + 1,
                        work,
                    )?;
                    merge_selection_properties(&mut properties, selected);
                }
                work.fragments.remove(&spread.fragment_name);
            }
            _ => {}
        }
    }
    Ok(json!({"type":"object","properties":properties}))
}

fn output_type(
    types: &Index<'_>,
    document: &Document<'_, String>,
    ty: &Value,
    set: &SelectionSet<'_, String>,
    depth: usize,
    nonnull: bool,
    work: &mut SelectionWork,
) -> Result<Value, ReifyError> {
    if depth >= 32 {
        return Err(invalid());
    }
    if ty["kind"] == "NON_NULL" {
        return output_type(types, document, &ty["ofType"], set, depth + 1, true, work);
    }
    let result = if ty["kind"] == "LIST" {
        json!({"type":"array","items":output_type(types,document,&ty["ofType"],set,depth+1,false,work)?})
    } else if !set.items.is_empty() {
        selection_schema(types, document, underlying(ty, 0)?, set, depth + 1, work)?
    } else {
        type_schema(ty, types, true, 0)?
    };
    Ok(if nonnull { result } else { nullable(result) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use reify_core::domain::ResourceType;
    use uuid::Uuid;

    fn frame(body: Value) -> CapturedFrame {
        CapturedFrame {
            id: Uuid::nil(),
            url: "https://example.test/graphql".parse().expect("test URL"),
            method: "POST".into(),
            request_headers: std::collections::HashMap::new(),
            request_body: Some(body),
            status_code: 200,
            response_headers: std::collections::HashMap::from([(
                "content-type".into(),
                "application/json".into(),
            )]),
            response_body: None,
            timestamp: Utc::now(),
            resource_type: ResourceType::Fetch,
        }
    }

    #[test]
    fn accepts_apollo_persisted_queries_without_inline_query_text() {
        let captured = frame(
            json!({"operationName":"Search","extensions":{"persistedQuery":{
            "version":1,"sha256Hash":"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
        }},"variables":{"term":"captured"}}),
        );
        let envelope = request(&captured).expect("persisted query request");
        assert!(envelope.get("query").is_none());
        assert!(persisted_query(&envelope).is_some());
    }

    #[test]
    fn selection_schema_expands_inline_and_named_fragments() {
        let document = parse_query::<String>(
            "{ user { ...UserFields ... on User { name } } } fragment UserFields on User { id }",
        )
        .expect("valid GraphQL document");
        let schema = json!({"types":[
            {"name":"Query","kind":"OBJECT","fields":[
                {"name":"user","type":{"kind":"OBJECT","name":"User"}}
            ]},
            {"name":"User","kind":"OBJECT","fields":[
                {"name":"id","type":{"kind":"SCALAR","name":"String"}},
                {"name":"name","type":{"kind":"SCALAR","name":"String"}}
            ]}
        ]});
        let types = index(&schema).expect("introspection type index");
        let OperationDefinition::SelectionSet(selections) =
            selected_operation(&document, &json!({})).expect("operation")
        else {
            return;
        };
        let output = selection_schema(
            &types,
            &document,
            "Query",
            selections,
            0,
            &mut SelectionWork::new(),
        )
        .expect("expanded output schema");
        let output = output.to_string();
        assert!(output.contains("\"id\""));
        assert!(output.contains("\"name\""));
    }

    #[test]
    fn relayed_connection_selection_reaches_nodes_and_expands_to_bounded_depth() {
        let schema = json!({"types":[
            {"name":"Query","kind":"OBJECT","fields":[{"name":"movies","args":[],"type":{"kind":"OBJECT","name":"MovieConnection"}}]},
            {"name":"MovieConnection","kind":"OBJECT","fields":[{"name":"edges","args":[],"type":{"kind":"LIST","ofType":{"kind":"OBJECT","name":"MovieEdge"}}}]},
            {"name":"MovieEdge","kind":"OBJECT","fields":[{"name":"node","args":[],"type":{"kind":"OBJECT","name":"Movie"}}]},
            {"name":"Movie","kind":"OBJECT","fields":[
                {"name":"id","args":[],"type":{"kind":"SCALAR","name":"ID"}},
                {"name":"title","args":[],"type":{"kind":"SCALAR","name":"String"}}
            ]}
        ]});
        let types = index(&schema).expect("Relay type index");
        let query = types.get("Query").expect("query type");
        let movie_field = &query["fields"][0];
        let selection =
            selection(&types, &movie_field["type"], 0, &mut 64).expect("bounded Relay selection");

        assert!(selection.contains("edges { node { id title } }"));
    }

    #[test]
    fn removes_input_definitions_not_reachable_from_variables() {
        let mut schema = json!({
            "type":"object",
            "properties":{"variables":{"properties":{"filter":{"$ref":"#/$defs/SearchFilter"}}}},
            "$defs":{
                "SearchFilter":{"type":"object","properties":{"term":{"type":"string"}}},
                "UnusedInput":{"type":"object","properties":{"large":{"type":"string"}}}
            }
        });
        prune_unreachable_definitions(&mut schema);

        assert!(schema["$defs"].get("SearchFilter").is_some());
        assert!(schema["$defs"].get("UnusedInput").is_none());
    }
}
