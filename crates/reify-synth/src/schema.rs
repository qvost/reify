//! Order-independent structural joins. Every observed instance satisfies its schema.
use chrono::{DateTime, NaiveDate};
use reify_core::ReifyError;
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::LazyLock};
use url::Url;
use uuid::Uuid;

/// Infer a Draft 2020-12-compatible schema. No observations yield an unconstrained
/// object schema `{}`. Recursion beyond 64 levels also widens to `{}`.
/// Built-in format-validator initialization errors use `ReifyError`.
pub fn induce(samples: &[Value]) -> Result<Value, ReifyError> {
    induce_refs(&samples.iter().collect::<Vec<_>>())
}
/// Infer without cloning captured payloads. Format annotations require unanimity.
pub fn induce_refs(samples: &[&Value]) -> Result<Value, ReifyError> {
    infer(samples, 0)
}
fn infer(samples: &[&Value], depth: usize) -> Result<Value, ReifyError> {
    if samples.is_empty() || depth >= 64 {
        return Ok(json!({}));
    }
    // Keep typed references rather than asserting the types of string-keyed
    // partitions later. Their visitation order preserves canonical anyOf order.
    let (mut null, mut boolean) = (false, false);
    let (mut numbers, mut strings, mut arrays, mut objects) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for &value in samples {
        match value {
            Value::Null => null = true,
            Value::Bool(_) => boolean = true,
            Value::Number(number) => numbers.push(number),
            Value::String(string) => strings.push(string.as_str()),
            Value::Array(array) => arrays.push(array),
            Value::Object(object) => objects.push(object),
        }
    }
    let mut alternatives = Vec::new();
    if !arrays.is_empty() {
        let items: Vec<_> = arrays.into_iter().flatten().collect();
        let mut result = json!({"type":"array"});
        result["items"] = infer(&items, depth + 1)?;
        alternatives.push(result);
    }
    if boolean {
        alternatives.push(json!({"type":"boolean"}));
    }
    if null {
        alternatives.push(json!({"type":"null"}));
    }
    if !numbers.is_empty() {
        let integral = numbers
            .iter()
            .all(|v| v.is_i64() || v.is_u64() || v.as_f64().is_some_and(|n| n.fract() == 0.0));
        alternatives.push(json!({"type":if integral { "integer" } else { "number" }}));
    }
    if !objects.is_empty() {
        let mut fields: BTreeMap<&str, Vec<&Value>> = BTreeMap::new();
        for object in &objects {
            for (key, value) in *object {
                fields.entry(key).or_default().push(value);
            }
        }
        let mut properties = serde_json::Map::new();
        let mut required = Vec::new();
        for (key, present) in fields {
            if present.len() == objects.len() {
                required.push(Value::String(key.to_owned()));
            }
            properties.insert(key.to_owned(), infer(&present, depth + 1)?);
        }
        // Move owned subtrees into the result. Serializing them through json!
        // would copy every descendant again at each level of the schema.
        let mut result = json!({"type":"object","additionalProperties":false});
        result["properties"] = Value::Object(properties);
        result["required"] = Value::Array(required);
        alternatives.push(result);
    }
    if let Some((first, rest)) = strings.split_first() {
        let mut annotation = format(first)?;
        for value in rest {
            if annotation.is_none() {
                break;
            }
            if format(value)? != annotation {
                annotation = None;
            }
        }
        alternatives.push(match annotation {
            Some(format) => json!({"type":"string","format":format}),
            None => json!({"type":"string"}),
        });
    }
    Ok(match alternatives.pop() {
        None => json!({}),
        Some(single) if alternatives.is_empty() => single,
        Some(last) => {
            alternatives.push(last);
            let mut result = serde_json::Map::new();
            result.insert("anyOf".into(), Value::Array(alternatives));
            Value::Object(result)
        }
    })
}
fn format(value: &str) -> Result<Option<&'static str>, ReifyError> {
    let candidate = if value.len() == 36 && Uuid::parse_str(value).is_ok() {
        Some("uuid")
    } else if value.len() == 10 && NaiveDate::parse_from_str(value, "%Y-%m-%d").is_ok() {
        Some("date")
    } else if value.contains('T') && DateTime::parse_from_rfc3339(value).is_ok() {
        Some("date-time")
    } else if email(value) {
        Some("email")
    } else if Url::parse(value).is_ok() && !value.chars().any(char::is_whitespace) {
        Some("uri")
    } else {
        None
    };
    let Some(candidate) = candidate else {
        return Ok(None);
    };
    // URL/chrono parsers accept some inputs outside JSON Schema format syntax.
    // Check the proposed annotation with the same standard's format validator.
    static FORMATS: LazyLock<Result<Vec<(&str, jsonschema::Validator)>, String>> =
        LazyLock::new(|| {
            ["uuid", "date", "date-time", "uri", "email"]
                .into_iter()
                .map(|name| {
                    let validator = jsonschema::options()
                        .should_validate_formats(true)
                        .build(&json!({"type":"string","format":name}))
                        .map_err(|error| format!("built-in {name} format schema: {error}"))?;
                    Ok((name, validator))
                })
                .collect()
        });
    let validators = FORMATS
        .as_ref()
        .map_err(|message| ReifyError::SchemaValidationError(message.clone()))?;
    Ok(validators
        .iter()
        .find(|(name, _)| *name == candidate)
        .filter(|(_, validator)| validator.is_valid(&Value::String(value.to_owned())))
        .map(|(name, _)| *name))
}
fn email(s: &str) -> bool {
    let Some((local, host)) = s.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && !local.starts_with('.')
        && !local.ends_with('.')
        && !local.contains("..")
        && local
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b".!#$%&'*+-/=?^_`{|}~".contains(&c))
        && host.contains('.')
        && host.split('.').all(|label| {
            !label.is_empty()
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'-')
        })
}

#[cfg(test)]
mod tests {
    use super::induce;
    use serde_json::json;

    #[test]
    fn object_fields_are_optional_only_when_missing_from_an_observation() {
        let schema = induce(&[json!({"id":1,"name":"item"}), json!({"id":2,"active":true})])
            .expect("inferred schema");

        assert_eq!(schema["required"], json!(["id"]));
        assert_eq!(schema["properties"]["id"]["type"], "integer");
        assert_eq!(schema["properties"]["name"]["type"], "string");
        assert_eq!(schema["properties"]["active"]["type"], "boolean");
    }

    #[test]
    fn arrays_join_all_observed_item_shapes() {
        let schema =
            induce(&[json!([{"id":1}, {"name":"x"}]), json!([])]).expect("inferred array schema");

        assert_eq!(schema["type"], "array");
        assert_eq!(schema["items"]["type"], "object");
        assert_eq!(schema["items"]["required"], json!([]));
    }
}
