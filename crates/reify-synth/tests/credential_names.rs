use reify_core::domain::{AuthContext, CapturedFrame, ResourceType, Target};
use reify_synth::SynthEngine;
use serde_json::{Value, json};
use std::collections::HashMap;

fn captured(body: Value) -> CapturedFrame {
    CapturedFrame {
        id: uuid::Uuid::nil(),
        url: "https://example.test/graphql".parse().unwrap(),
        method: "POST".into(),
        request_headers: HashMap::new(),
        request_body: Some(body),
        status_code: 200,
        response_headers: HashMap::from([("content-type".into(), "application/json".into())]),
        response_body: Some(json!({"data":{"events":[{"id":"1"}]}})),
        timestamp: chrono::Utc::now(),
        resource_type: ResourceType::Fetch,
    }
}

fn compile(body: Value, cookie: &str) -> Result<usize, reify_core::ReifyError> {
    let auth = AuthContext {
        cookies: HashMap::from([("locale".into(), cookie.into())]),
        ..AuthContext::default()
    };
    SynthEngine
        .synthesize(
            &Target::new("https://example.test/", None).unwrap(),
            &[captured(body)],
            &auth,
        )
        .map(|output| output.tools.len())
}

#[test]
fn ordinary_cookie_substrings_do_not_reject_graphql_names() {
    for cookie in ["en", "a", "1"] {
        for body in [
            json!({"query":"query SearchEvents1 { events { id } }"}),
            json!({"operationName":"SearchEvents1","extensions":{"persistedQuery":{
                "version":1,"sha256Hash":"a".repeat(64)
            }},"variables":{}}),
        ] {
            assert_eq!(compile(body.clone(), "").unwrap(), 1);
            assert_eq!(compile(body, cookie).unwrap(), 1, "cookie={cookie}");
        }
    }
}

#[test]
fn token_matching_retains_comment_scalar_and_exact_name_protection() {
    for (cookie, query) in [
        ("en", "query Events { events { id } } # token=enclosed"),
        ("1", "query Events { events(page: 1) { id } }"),
        ("true", "query Events { events(enabled: true) { id } }"),
        ("en", "query Events { events(locale: en) { id } }"),
        (
            "private",
            "query Events { events(label: \"prefixprivate\") { id } }",
        ),
        (
            "private",
            "query Events { events(label: \"\"\"# prefixprivate\"\"\") { id } }",
        ),
        (
            "private",
            r#"query Events { events(label: "pr\u0069vate") { id } }"#,
        ),
        ("Events", "query Events { events { id } }"),
    ] {
        assert_eq!(compile(json!({"query":query}), "").unwrap(), 1);
        assert!(compile(json!({"query":query}), cookie).is_err(), "{query}");
    }
}
