use reify_core::{
    cache::CacheKey,
    domain::Target,
    security::{api_host_rule_matches, is_allowed_api_origin, validate_api_host_rule},
};

#[test]
fn api_host_rules_are_explicit_and_match_dns_boundaries() {
    for (rule, expected) in [
        ("API.Example.NET.", "api.example.net"),
        ("*.Example.NET", "*.example.net"),
        ("bücher.example", "xn--bcher-kva.example"),
    ] {
        assert_eq!(validate_api_host_rule(rule), Ok(expected.into()));
    }
    for rule in [
        "",
        "*",
        "*.com",
        "*example.net",
        "api.*.net",
        "localhost",
        "127.0.0.1",
        "[::1]",
        "https://api.example.net",
        "api.example.net:443",
        "api.example.net/path",
        "u@api.example.net",
        "api.example.net?x=1",
        "api..example.net",
    ] {
        assert!(validate_api_host_rule(rule).is_err(), "accepted {rule}");
    }
    assert!(api_host_rule_matches("api.example.net", "API.EXAMPLE.NET."));
    assert!(api_host_rule_matches(
        "*.example.net",
        "nested.API.EXAMPLE.NET."
    ));
    for candidate in ["example.net", "notexample.net", "api.example.net.evil.test"] {
        assert!(!api_host_rule_matches("*.example.net", candidate));
    }
    assert!(!api_host_rule_matches(
        "api.example.net",
        "nested.api.example.net"
    ));
}

#[test]
fn api_host_rules_do_not_authorize_scheme_port_or_url_credentials() {
    let page = "https://example.com/".parse().unwrap();
    let rules = vec!["api.example.net".into()];
    assert!(is_allowed_api_origin(
        &page,
        &"https://api.example.net/items".parse().unwrap(),
        &rules
    ));
    for candidate in [
        "http://api.example.net/items",
        "https://api.example.net:444/items",
        "https://u@api.example.net/items",
        "https://:secret@api.example.net/items",
        "https://api.example.net.evil.test/items",
    ] {
        assert!(
            !is_allowed_api_origin(&page, &candidate.parse().unwrap(), &rules),
            "accepted {candidate}"
        );
    }
}

#[test]
fn canonical_api_host_policy_roundtrips_and_partitions_compilation_caches() {
    let plain = Target::new("https://example.com/docs", None).unwrap();
    let target = Target::new_with_allowed_api_hosts(
        plain.url.as_str(),
        None,
        vec![
            "API.Example.NET.".into(),
            "*.example.org".into(),
            "api.example.net".into(),
        ],
    )
    .unwrap();
    assert_eq!(
        target.allowed_api_hosts,
        ["*.example.org", "api.example.net"]
    );
    let reordered = Target::new_with_allowed_api_hosts(
        plain.url.as_str(),
        None,
        vec!["api.example.net".into(), "*.example.org".into()],
    )
    .unwrap();
    assert_eq!(
        CacheKey::from_target(&target),
        CacheKey::from_target(&reordered)
    );
    assert_ne!(
        CacheKey::from_target(&plain),
        CacheKey::from_target(&target)
    );
    assert_ne!(
        CacheKey::from_document(&plain),
        CacheKey::from_document(&target)
    );
    let restored: Target = serde_json::from_value(serde_json::to_value(&target).unwrap()).unwrap();
    assert_eq!(restored, target);
    assert!(
        serde_json::from_str::<Target>(
            r#"{"url":"https://example.com","allowed_api_hosts":["*"]}"#
        )
        .is_err()
    );
    assert_eq!(
        serde_json::to_value(&plain).unwrap(),
        serde_json::json!({"url":"https://example.com/docs","goal":null})
    );
}
