use super::*;
use serde_json::json;

fn cookie() -> Value {
    json!({"name":"session","value":"private-value","domain":".example.com","expires":-1})
}

fn rejected(original: Value, capacity: bool) {
    let mut reply = original.clone();
    let error = match browser_cookies(&mut reply) {
        Ok(_) => panic!("invalid bundle accepted"),
        Err(error) => error,
    };
    assert_eq!(matches!(error, ReifyError::CapacityExceeded(_)), capacity);
    assert!(matches!(
        error,
        ReifyError::CapacityExceeded(_) | ReifyError::ProtocolViolation(_)
    ));
    for message in [error.to_string(), format!("{error:?}")] {
        assert!(!message.contains("private-value"));
        assert!(!message.contains("session"));
        assert!(!message.contains("example.com"));
    }
    assert_eq!(reply, original, "rejection consumed unadmitted input");
}

#[test]
fn cookie_admission_accepts_empty_and_exact_count_before_name_collapse() {
    let mut reply = json!({"cookies":[]});
    assert!(browser_cookies(&mut reply).unwrap().is_empty());
    assert!(reply["cookies"].is_null());
    let mut reply = json!({"cookies":vec![cookie(); MAX_BROWSER_COOKIES]});
    let cookies = browser_cookies(&mut reply).unwrap();
    assert_eq!(cookies.len(), MAX_BROWSER_COOKIES);
    let mut auth = AuthExtractor::default();
    auth.cookies(&Url::parse("https://example.com").unwrap(), cookies);
    assert_eq!(auth.finish().cookies.len(), 1);
    rejected(
        json!({"cookies":vec![cookie(); MAX_BROWSER_COOKIES + 1]}),
        true,
    );
}

#[test]
fn cookie_admission_charges_each_field_in_utf8_and_moves_accepted_strings() {
    for field in ["name", "value", "domain"] {
        for unicode in [false, true] {
            let mut value = cookie();
            let other_bytes: usize = ["name", "value", "domain"]
                .into_iter()
                .filter(|key| *key != field)
                .map(|key| value[key].as_str().unwrap().len())
                .sum();
            let budget = MAX_BROWSER_COOKIE_BYTES - other_bytes;
            value[field] = json!(if unicode {
                "é".repeat(budget / 2) + &"s".repeat(budget % 2)
            } else {
                "s".repeat(budget)
            });
            let mut reply = json!({"cookies":[value]});
            let original = reply["cookies"][0][field].as_str().unwrap().as_ptr();
            let mut excessive = reply.clone();
            let text = excessive["cookies"][0][field].as_str().unwrap().to_owned() + "s";
            excessive["cookies"][0][field] = json!(text);
            rejected(excessive, true);
            let cookies = browser_cookies(&mut reply).unwrap();
            let accepted = match field {
                "name" => &cookies[0].name,
                "value" => &cookies[0].value,
                _ => &cookies[0].domain,
            };
            assert_eq!(accepted.as_ptr(), original);
            assert_eq!(accepted.len(), budget);
        }
    }
}

#[test]
fn cookie_admission_uses_one_cumulative_budget_for_the_bundle() {
    let mut cookies = vec![cookie(); MAX_BROWSER_COOKIES];
    let used: usize = cookies
        .iter()
        .flat_map(|cookie| {
            ["name", "value", "domain"].map(|key| cookie[key].as_str().unwrap().len())
        })
        .sum();
    let old = cookies[0]["value"].as_str().unwrap().len();
    cookies[0]["value"] = json!("s".repeat(MAX_BROWSER_COOKIE_BYTES - used + old));
    let mut reply = json!({"cookies":cookies});
    let mut excessive = reply.clone();
    excessive["cookies"][MAX_BROWSER_COOKIES - 1]["value"] = json!("private-value!");
    rejected(excessive, true);
    assert_eq!(
        browser_cookies(&mut reply).unwrap().len(),
        MAX_BROWSER_COOKIES
    );
}

#[test]
fn cookie_admission_cannot_be_bypassed_by_scope_expiry_or_duplicate_names() {
    for domain in [".example.com", "foreign.invalid", ""] {
        for expires in [-1, 1] {
            let cookie =
                json!({"name":"session","value":"private-value","domain":domain,"expires":expires});
            rejected(
                json!({"cookies":vec![cookie; MAX_BROWSER_COOKIES + 1]}),
                true,
            );
        }
    }
}

#[test]
fn cookie_admission_rejects_malformed_shapes_and_late_fields_without_consuming_input() {
    for value in [
        Value::Null,
        json!(true),
        json!(7),
        json!("private-value"),
        json!({}),
    ] {
        rejected(value.clone(), false);
        rejected(json!({"cookies":value}), false);
        rejected(json!({"cookies":[cookie(), value.clone()]}), false);
        for field in ["name", "value", "domain", "expires"] {
            if (field == "expires" && value.is_number())
                || (field != "expires" && value.is_string())
            {
                continue;
            }
            let mut malformed = cookie();
            malformed[field] = value.clone();
            rejected(json!({"cookies":[cookie(), malformed]}), false);
        }
    }
    for value in [
        json!([]),
        json!(["private-value"]),
        json!({"private-value":true}),
    ] {
        for field in ["name", "value", "domain", "expires"] {
            let mut malformed = cookie();
            malformed[field] = value.clone();
            rejected(json!({"cookies":[cookie(), malformed]}), false);
        }
    }
    for field in ["name", "value", "domain"] {
        let mut malformed = cookie();
        malformed.as_object_mut().unwrap().remove(field);
        rejected(json!({"cookies":[cookie(), malformed]}), false);
    }
}

#[test]
fn cookie_admission_preserves_optional_numeric_expiry_and_ignores_extra_fields() {
    for expiry in [
        json!(-1),
        json!(0),
        json!(0.25),
        json!(4_102_444_800_u64),
        json!(u64::MAX),
        json!(1e300),
    ] {
        let mut value = cookie();
        value["expires"] = expiry.clone();
        value["partitionKey"] =
            json!({"topLevelSite":"https://example.com","hasCrossSiteAncestor":false});
        let mut reply = json!({"cookies":[value], "unused":"private-value"});
        let cookies = browser_cookies(&mut reply).unwrap();
        assert_eq!(cookies[0].expires, expiry.as_f64().unwrap());
        assert_eq!(reply["unused"], "private-value");
    }
    let mut value = cookie();
    value.as_object_mut().unwrap().remove("expires");
    let mut reply = json!({"cookies":[value]});
    assert_eq!(browser_cookies(&mut reply).unwrap()[0].expires, 0.0);
}

#[test]
fn cookie_admission_preserves_scoping_csrf_expiry_and_last_observed_values() {
    let mut reply = json!({"cookies":[
        {"name":"session","value":"first","domain":".example.com"},
        {"name":"session","value":"last","domain":"api.example.com","expires":4102444800.0},
        {"name":"csrftoken","value":"csrf-value","domain":".EXAMPLE.COM","expires":4000000000.0},
        {"name":"expired","value":"private-value","domain":".example.com","expires":1},
        {"name":"foreign","value":"private-value","domain":"badexample.com"}
    ]});
    let mut auth = AuthExtractor::default();
    auth.cookies(
        &Url::parse("https://example.com").unwrap(),
        browser_cookies(&mut reply).unwrap(),
    );
    let auth = auth.finish();
    assert_eq!(auth.cookies.len(), 2);
    assert_eq!(auth.cookies["session"], "last");
    assert_eq!(auth.csrf_tokens["csrftoken"], "csrf-value");
    assert_eq!(auth.expires_at.unwrap().timestamp(), 4_000_000_000);
}

#[test]
fn cookie_admission_matches_independent_generated_wire_model() {
    // Exercise source escapes and UTF-8, aggregate bytes, count edges and late
    // type errors. The model computes totals without the production subtraction.
    for index in 0..512 {
        let count = [0, 1, 2, 127, 128, 129][index % 6];
        let mut cookies = vec![cookie(); count];
        if let Some(first) = cookies.first_mut() {
            first["value"] = json!("é".repeat([0, 10, 32_750, 32_768][index / 6 % 4]));
        }
        if index % 7 == 0
            && let Some(last) = cookies.last_mut()
        {
            last["expires"] = json!("private-value");
        }
        let types_valid = cookies.iter().all(|cookie| cookie["expires"].is_number());
        let total: usize = cookies
            .iter()
            .flat_map(|cookie| {
                ["name", "value", "domain"].map(|key| cookie[key].as_str().unwrap().len())
            })
            .sum();
        let expected = count <= 128 && total <= 65_536 && types_valid;
        let wire = json!({"cookies":cookies})
            .to_string()
            .replace('é', "\\u00e9");
        let mut reply: Value = serde_json::from_str(&wire).unwrap();
        let original = reply.clone();
        let result = browser_cookies(&mut reply);
        assert_eq!(result.is_ok(), expected, "generated case {index}");
        if let Ok(cookies) = result {
            assert_eq!(cookies.len(), count);
        } else {
            assert_eq!(reply, original);
        }
    }
}
