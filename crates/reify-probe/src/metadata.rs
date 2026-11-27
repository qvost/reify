//! Admission of browser-supplied metadata before moving it into retained frames.
use reify_core::{ReifyError, http_headers::check_header_limits};
use serde_json::Value;
use std::collections::HashMap;

pub(crate) fn invalid() -> ReifyError {
    ReifyError::ProtocolViolation("invalid browser capture metadata".into())
}

pub(crate) fn headers(value: &mut Value) -> Result<HashMap<String, String>, ReifyError> {
    let map = value.as_object().ok_or_else(invalid)?;
    // Inspect the original names before normalization can collapse entries. Check
    // capacity first, so even malformed maps need at most 129 entries inspected.
    check_header_limits(
        map.iter()
            .map(|(name, value)| (name.as_str(), value.as_str().unwrap_or_default().as_bytes())),
    )
    .map_err(|_| ReifyError::CapacityExceeded("browser capture header metadata"))?;
    if !map.values().all(Value::is_string) {
        return Err(invalid());
    }
    let Value::Object(map) = value.take() else {
        return Err(invalid());
    };
    let mut result = HashMap::with_capacity(map.len());
    for (mut name, value) in map {
        let Value::String(value) = value else {
            return Err(invalid());
        };
        name.make_ascii_lowercase();
        result.insert(name, value);
    }
    Ok(result)
}

pub(crate) fn status(value: &Value) -> Result<u16, ReifyError> {
    let status = value.as_f64().ok_or_else(invalid)?;
    if !(100.0..=599.0).contains(&status) || status.fract() != 0.0 {
        return Err(invalid());
    }
    Ok(status as u16)
}

#[cfg(test)]
mod tests {
    use super::*;
    use reify_core::http_headers::{MAX_HEADER_BYTES, MAX_HEADER_FIELDS};
    use serde_json::json;

    #[test]
    fn exact_header_limits_move_values_and_preserve_normalization_precedence() {
        let mut fields: serde_json::Map<String, Value> = (0..MAX_HEADER_FIELDS - 1)
            .map(|i| (format!("x-{i}"), json!("")))
            .collect();
        let used: usize = fields.keys().map(String::len).sum();
        fields.insert(
            "X-Value".into(),
            json!("s".repeat(MAX_HEADER_BYTES - used - 7)),
        );
        let mut value = Value::Object(fields);
        let original = value["X-Value"].as_str().unwrap().as_ptr();
        let result = headers(&mut value).unwrap();
        assert_eq!(result.len(), MAX_HEADER_FIELDS);
        assert_eq!(result["x-value"].as_ptr(), original);
        assert_eq!(
            result.iter().map(|(k, v)| k.len() + v.len()).sum::<usize>(),
            MAX_HEADER_BYTES
        );
        assert!(value.is_null());

        let mut value = json!({"X-Key":"first","x-key":"last","x-empty":"","x-unicode":"é🦀"});
        let result = headers(&mut value).unwrap();
        assert_eq!(result["x-key"], "last");
        assert_eq!(result["x-empty"], "");
        assert_eq!(result["x-unicode"], "é🦀");
    }

    #[test]
    fn header_rejections_are_redacted_and_leave_the_input_untouched() {
        let fields = (0..MAX_HEADER_FIELDS + 1)
            .map(|i| (format!("x-private-{i}"), json!("private-value")))
            .collect();
        for original in [
            Value::Object(fields),
            json!({"x-private":"s".repeat(MAX_HEADER_BYTES)}),
            json!({"x-private":"é".repeat(MAX_HEADER_BYTES / 2)}),
            json!({"x-private":null}),
            json!({"x-private":["private-value"]}),
            json!({"x-private":{"private-value":true}}),
            json!(["private-value"]),
            json!("private-value"),
            json!(false),
            Value::Null,
        ] {
            let mut value = original.clone();
            let error = headers(&mut value).unwrap_err();
            for text in [error.to_string(), format!("{error:?}")] {
                assert!(!text.contains("x-private"));
                assert!(!text.contains("private-value"));
            }
            assert_eq!(value, original);
        }
    }

    #[test]
    fn case_aliases_count_before_normalization_can_collapse_them() {
        let fields = (0..MAX_HEADER_FIELDS + 1)
            .map(|i| {
                let name: String = (0..8)
                    .map(|bit| if i & (1 << bit) == 0 { 'a' } else { 'A' })
                    .collect();
                (name, json!("private-value"))
            })
            .collect();
        let mut value = Value::Object(fields);
        assert!(matches!(
            headers(&mut value),
            Err(ReifyError::CapacityExceeded(_))
        ));
        assert_eq!(value.as_object().unwrap().len(), MAX_HEADER_FIELDS + 1);
    }

    #[test]
    fn statuses_require_exact_integral_http_codes() {
        for code in 100..=599 {
            assert_eq!(status(&json!(code)).unwrap(), code);
            assert_eq!(status(&json!(f64::from(code))).unwrap(), code);
            assert!(status(&json!(f64::from(code) + 0.25)).is_err());
        }
        for value in [
            json!(0),
            json!(99),
            json!(600),
            json!(-1),
            json!(1e300),
            json!("200"),
            json!(null),
            json!({}),
            json!([]),
            json!(true),
        ] {
            assert!(matches!(
                status(&value),
                Err(ReifyError::ProtocolViolation(_))
            ));
        }
    }
}
