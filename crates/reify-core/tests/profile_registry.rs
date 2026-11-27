#[path = "../../../test-support/profile_registry.rs"]
mod fixture;
use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::Duration;
use reify_core::{
    domain::Target,
    profiles::registry::{self, ProfileCatalog, TrustStore},
};
use serde_json::{Value, json};

const DOMAIN: &str = "catalog.example";
const ORIGIN: &str = "https://api.catalog.example";
fn policy() -> TrustStore {
    TrustStore::from_json(&serde_json::to_vec(&fixture::trust_json(&[DOMAIN], &[ORIGIN])).unwrap())
        .unwrap()
}
fn payload() -> Value {
    fixture::payload(DOMAIN, ORIGIN, fixture::clock())
}
fn verify(value: &Value) -> Result<registry::VerifiedProfile, reify_core::ReifyError> {
    policy().verify(&fixture::sign(value), DOMAIN, fixture::clock())
}

#[test]
fn verified_profiles_compile_typed_tools_and_truthful_provenance() {
    let profile = verify(&payload()).unwrap();
    assert_eq!(profile.domain(), DOMAIN);
    assert_eq!(profile.name(), "Fixture Catalog");
    assert_eq!(profile.key_id(), fixture::KEY_ID);
    assert_eq!(profile.revision(), 1);
    assert_eq!(profile.tools().len(), 3);
    assert_eq!(
        profile.tools()[0].definition.input_schema["additionalProperties"],
        false
    );
    assert_eq!(
        profile.tools()[0].execution.query_param_mappings["q"],
        "query"
    );
    assert!(!profile.tools()[0].is_mutation);
    assert!(profile.tools()[2].is_mutation);
    let wire = profile.tools()[2].definition.to_mcp_value().unwrap();
    assert_eq!(wire["annotations"]["readOnlyHint"], false);
    assert_eq!(wire["annotations"]["destructiveHint"], true);
    assert!(
        profile.tools()[0]
            .definition
            .metadata
            .as_ref()
            .unwrap()
            .tags
            .iter()
            .any(|tag| tag == "signed-profile")
    );
    assert!(
        !profile.tools()[0]
            .definition
            .metadata
            .as_ref()
            .unwrap()
            .tags
            .iter()
            .any(|tag| tag == "prewarmed")
    );
}

#[test]
fn domains_are_canonical_dns_names_and_never_urls_or_paths() {
    assert_eq!(
        registry::normalize_domain("Catalog.Example.").unwrap(),
        DOMAIN
    );
    assert_eq!(
        registry::normalize_domain("bücher.example").unwrap(),
        "xn--bcher-kva.example"
    );
    for domain in [
        "",
        "localhost",
        "127.0.0.1",
        "[::1]",
        "1.2.3",
        "https://catalog.example",
        "*.example",
        " catalog.example",
        "catalog.example ",
        "catalog.example..",
        "catalog..example",
        "-a.example",
        "a-.example",
        "a_b.example",
        "../../evil.example",
        "a.example:443",
        "a.example/path",
        "a.example\n",
    ] {
        assert!(
            registry::normalize_domain(domain).is_err(),
            "accepted {domain:?}"
        );
    }
    assert!(registry::normalize_domain(&format!("{}.example", "x".repeat(64))).is_err());
}

#[test]
fn signatures_bind_exact_payload_bytes_format_and_key_identifier() {
    let signed = fixture::sign(&payload());
    let original: Value = serde_json::from_slice(&signed).unwrap();
    let mut bad = original.clone();
    let mut changed = payload();
    changed["name"] = json!("Forged Catalog");
    bad["payload"] = json!(STANDARD.encode(serde_json::to_vec(&changed).unwrap()));
    assert!(
        policy()
            .verify(&serde_json::to_vec(&bad).unwrap(), DOMAIN, fixture::clock())
            .is_err()
    );
    bad = original.clone();
    bad["payload"] = json!(STANDARD.encode(serde_json::to_vec_pretty(&payload()).unwrap()));
    assert!(
        policy()
            .verify(&serde_json::to_vec(&bad).unwrap(), DOMAIN, fixture::clock())
            .is_err()
    );
    bad = original.clone();
    bad["format"] = json!("reify-profile-v2");
    assert!(
        policy()
            .verify(&serde_json::to_vec(&bad).unwrap(), DOMAIN, fixture::clock())
            .is_err()
    );
    let mut trust = fixture::trust_json(&[DOMAIN], &[ORIGIN]);
    let second = trust["keys"][0].clone();
    trust["keys"].as_array_mut().unwrap().push(second);
    trust["keys"][1]["key_id"] = json!("other-id");
    let trust = TrustStore::from_json(&serde_json::to_vec(&trust).unwrap()).unwrap();
    bad = original.clone();
    bad["key_id"] = json!("other-id");
    assert!(
        trust
            .verify(&serde_json::to_vec(&bad).unwrap(), DOMAIN, fixture::clock())
            .is_err()
    );
    bad = original;
    bad["signature"] = json!(STANDARD.encode([0u8; 64]));
    assert!(
        policy()
            .verify(&serde_json::to_vec(&bad).unwrap(), DOMAIN, fixture::clock())
            .is_err()
    );
}

#[test]
fn signed_domain_and_api_origin_must_both_be_locally_authorized() {
    let mut value = payload();
    value["domain"] = json!("other.example");
    assert!(verify(&value).is_err());
    assert!(
        policy()
            .verify(&fixture::sign(&value), "other.example", fixture::clock())
            .is_err()
    );
    assert!(
        policy()
            .verify(
                &fixture::sign(&payload()),
                "other.example",
                fixture::clock()
            )
            .is_err()
    );
    value = payload();
    value["tools"][0]["endpoint"] = json!("https://attacker.example/steal");
    assert!(verify(&value).is_err());
    assert!(
        TrustStore::default()
            .verify(&fixture::sign(&payload()), DOMAIN, fixture::clock())
            .is_err()
    );
    value = payload();
    value["domain"] = json!("Catalog.Example");
    assert!(verify(&value).is_err());
}

#[test]
fn strict_trust_policy_rejects_ambiguous_duplicate_or_weak_authority() {
    let mut cases = Vec::new();
    for (pointer, value) in [
        ("/version", json!(2)),
        ("/keys/0/key_id", json!("unsafe\nkey")),
        ("/keys/0/public_key", json!(STANDARD.encode([0u8; 32]))),
        ("/keys/0/public_key", json!("invalid")),
        ("/keys/0/domains", json!([])),
        ("/keys/0/domains", json!([DOMAIN, DOMAIN])),
        ("/keys/0/domains", json!(["*.example"])),
        ("/keys/0/origins", json!([])),
        ("/keys/0/origins", json!([ORIGIN, ORIGIN])),
        ("/keys/0/origins", json!(["https://api.catalog.example/"])),
        ("/keys/0/origins", json!(["http://api.catalog.example"])),
        (
            "/keys/0/origins",
            json!(["https://user:secret@api.catalog.example"]),
        ),
        (
            "/keys/0/origins",
            json!(["https://api.catalog.example/path"]),
        ),
    ] {
        let mut trust = fixture::trust_json(&[DOMAIN], &[ORIGIN]);
        *trust.pointer_mut(pointer).unwrap() = value;
        cases.push(trust);
    }
    let mut duplicate = fixture::trust_json(&[DOMAIN], &[ORIGIN]);
    let key = duplicate["keys"][0].clone();
    duplicate["keys"].as_array_mut().unwrap().push(key);
    cases.push(duplicate);
    for trust in cases {
        assert!(
            TrustStore::from_json(&serde_json::to_vec(&trust).unwrap()).is_err(),
            "accepted {trust}"
        );
    }
    assert!(TrustStore::from_json(br#"{"version":1,"version":1,"keys":[]}"#).is_err());
    assert!(TrustStore::from_json(br#"{"version":1,"keys":[],"trust_all":true}"#).is_err());
    assert!(TrustStore::from_json(&vec![b' '; registry::MAX_TRUST_BYTES + 1]).is_err());
    assert!(TrustStore::from_json(br#"{"version":1,"keys":[]}"#).is_ok());
}

#[test]
fn validity_is_bounded_and_checked_at_the_exact_expiry_boundary() {
    let now = fixture::clock();
    for (issued, expires) in [
        (now.timestamp() + 1, now.timestamp() + 3600),
        (now.timestamp() - 3600, now.timestamp()),
        (now.timestamp() - 3600, now.timestamp() - 1),
        (0, i64::MAX),
        (-1, now.timestamp() + 1),
        (
            now.timestamp(),
            now.timestamp() + registry::MAX_VALIDITY_SECONDS + 1,
        ),
    ] {
        let mut value = payload();
        value["issued_at"] = json!(issued);
        value["expires_at"] = json!(expires);
        assert!(verify(&value).is_err(), "accepted {issued}..{expires}");
    }
    let mut valid = payload();
    valid["issued_at"] = json!(now.timestamp());
    valid["expires_at"] = json!(now.timestamp() + registry::MAX_VALIDITY_SECONDS);
    assert!(verify(&valid).is_ok());
    for (field, value) in [
        ("revision", json!(0)),
        ("revision", json!(-1)),
        ("version", json!(2)),
    ] {
        let mut invalid = payload();
        invalid[field] = value;
        assert!(verify(&invalid).is_err());
    }
}

#[test]
fn ambiguous_unknown_and_excessively_nested_json_fail_closed() {
    let raw = serde_json::to_string(&payload()).unwrap();
    let duplicate = raw.replacen("\"version\":1", "\"version\":1,\"version\":1", 1);
    assert!(
        policy()
            .verify(
                &fixture::sign_bytes(duplicate.as_bytes(), fixture::KEY_ID, &fixture::key()),
                DOMAIN,
                fixture::clock()
            )
            .is_err()
    );
    let duplicate_body = raw.replace(
        "\"enabled\":\"{enabled}\"",
        "\"enabled\":\"{enabled}\",\"enabled\":false",
    );
    assert!(
        policy()
            .verify(
                &fixture::sign_bytes(duplicate_body.as_bytes(), fixture::KEY_ID, &fixture::key()),
                DOMAIN,
                fixture::clock()
            )
            .is_err()
    );
    for (pointer, name) in [
        ("", "executable"),
        ("/tools/0", "input_schema"),
        ("/tools/0/parameters/0", "script"),
        ("/tools/0/parameters/0/binding", "default"),
    ] {
        let mut value = payload();
        value.pointer_mut(pointer).unwrap()[name] = json!("unsafe");
        assert!(verify(&value).is_err());
    }
    for bytes in [
        Vec::new(),
        vec![b'x'; registry::MAX_ENVELOPE_BYTES + 1],
        b"null".to_vec(),
        b"{} trailing".to_vec(),
    ] {
        assert!(policy().verify(&bytes, DOMAIN, fixture::clock()).is_err());
    }
    let mut value = payload();
    let mut nested = json!(1);
    for _ in 0..18 {
        nested = json!([nested]);
    }
    value["tools"][2]["body_template"] = nested;
    assert!(verify(&value).is_err());
    value["tools"][2]["body_template"] = json!(vec![0; 4097]);
    assert!(verify(&value).is_err());
    assert!(
        registry::signing_message(fixture::KEY_ID, &vec![0; registry::MAX_PAYLOAD_BYTES + 1])
            .is_err()
    );
    assert_eq!(
        registry::signing_message("key", b"{}").unwrap(),
        b"reify:profile:v1\0key\0{}"
    );
}

#[test]
fn endpoint_templates_cannot_redirect_the_authority_or_expand_query_text() {
    for endpoint in [
        "file:///etc/passwd",
        "https://{host}/v1/items/{id}",
        "https://api.catalog.example/v1?x={id}",
        "https://api.catalog.example/v1/items/prefix{id}",
        "https://api.catalog.example/v1/items/{id",
        "https://api.catalog.example/v1/items/{{id}}",
        "https://user:secret@api.catalog.example/v1/items/{id}",
        "https://api.catalog.example/v1/items/{id}#fragment",
        "http://api.catalog.example/v1/items/{id}",
        "https://api.catalog.example/a/../v1/items/{id}",
        "https://API.catalog.example/v1/items/{id}",
        "https://api.catalog.example\\v1\\items\\{id}",
        "https://api.catalog.example/v1/items/{id}?next={host}",
        "https://api.catalog.example/v1/items/{id}\n",
    ] {
        let mut value = payload();
        value["tools"][1]["endpoint"] = json!(endpoint);
        assert!(verify(&value).is_err(), "accepted {endpoint:?}");
    }
}

#[test]
fn parameter_and_method_validation_rejects_broken_or_ambiguous_plans() {
    for (pointer, change) in [
        ("/tools/0/name", json!("reify")),
        ("/tools/0/name", json!("bad/name")),
        ("/tools/0/description", json!("escape\u{1b}[31m")),
        ("/tools/0/keywords", json!([])),
        ("/tools/0/method", json!("CONNECT")),
        ("/tools/0/method", json!("get")),
        ("/tools/0/parameters/0/type", json!("object")),
        ("/tools/0/parameters/1/name", json!("q")),
        ("/tools/0/parameters/1/binding/name", json!("query")),
        ("/tools/0/parameters/1/binding/name", json!("format")),
        ("/tools/1/parameters/0/required", json!(false)),
        ("/tools/1/parameters/0/type", json!("boolean")),
        ("/tools/1/parameters/0/name", json!("other")),
        ("/tools/2/parameters/0/required", json!(false)),
        ("/tools/2/body_template/name", json!("{undefined}")),
        ("/tools/2/body_template/name", json!("{q}")),
        ("/tools/2/parameters/0/binding/in", json!("query")),
        ("/tools/2/body_template", json!(null)),
    ] {
        let mut value = payload();
        *value.pointer_mut(pointer).unwrap() = change;
        assert!(
            verify(&value).is_err(),
            "accepted change at {pointer}: {value}"
        );
    }
    let mut value = payload();
    value["tools"][0]["body_template"] = json!({"hidden":true});
    assert!(verify(&value).is_err());
    value = payload();
    value["tools"][0]["required_auth_keys"] = json!(["authorization", "authorization"]);
    assert!(verify(&value).is_err());
    value = payload();
    value["tools"][0]["required_auth_keys"] = json!(["bad\nheader"]);
    assert!(verify(&value).is_err());
    value = payload();
    value["tools"][0]["required_auth_keys"] = json!(["authorization"]);
    assert!(verify(&value).is_ok());
    value = payload();
    value["tools"][0]["parameters"] = json!([]);
    assert!(verify(&value).is_ok());
    value = payload();
    let tool = value["tools"][0].clone();
    value["tools"].as_array_mut().unwrap().push(tool);
    assert!(verify(&value).is_err());
}

#[test]
fn catalog_selection_is_exact_goal_scoped_and_expiry_aware() {
    let profile = verify(&payload()).unwrap();
    let expiry = profile.expires_at();
    let catalog = ProfileCatalog::new([profile]).unwrap();
    for url in [
        "https://sub.catalog.example/",
        "https://catalog.example.evil/",
        "https://user@catalog.example/",
        "https://catalog.example:8443/",
    ] {
        assert!(
            catalog
                .for_target(&Target::new(url, None).unwrap(), fixture::clock())
                .is_none()
        );
    }
    let target = Target::new("https://CATALOG.example./", Some("search items".into())).unwrap();
    let (_, tools) = catalog.for_target(&target, fixture::clock()).unwrap();
    assert_eq!(tools[0].definition.name, "search_items");
    assert!(catalog.for_target(&target, expiry).is_none());
    assert!(
        catalog
            .for_target(&target, fixture::clock() - Duration::days(1))
            .is_none()
    );
    assert!(
        catalog
            .for_target(&target, expiry + Duration::days(1))
            .is_none()
    );
    let target = Target::new("https://catalog.example", Some("create items".into())).unwrap();
    let (_, tools) = catalog.for_target(&target, fixture::clock()).unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].definition.name, "create_item");
    let target = Target::new("https://catalog.example", Some("unrelated weather".into())).unwrap();
    assert!(catalog.for_target(&target, fixture::clock()).is_none());
    let target = Target::new("https://catalog.example", None).unwrap();
    assert_eq!(
        catalog
            .for_target(&target, fixture::clock())
            .unwrap()
            .1
            .len(),
        3
    );
}

#[test]
fn explicit_size_and_collection_limits_reject_even_authentic_publisher_input() {
    let mut envelope: Value = serde_json::from_slice(&fixture::sign(&payload())).unwrap();
    envelope["payload"] = json!(STANDARD.encode(vec![b' '; registry::MAX_PAYLOAD_BYTES + 1]));
    assert!(
        policy()
            .verify(
                &serde_json::to_vec(&envelope).unwrap(),
                DOMAIN,
                fixture::clock()
            )
            .is_err()
    );
    let mut value = payload();
    value["tools"] = json!([]);
    assert!(verify(&value).is_err());
    value = payload();
    value["tools"] = json!(vec![value["tools"][0].clone(); 33]);
    assert!(verify(&value).is_err());
    value = payload();
    value["tools"][0]["parameters"] = json!(vec![value["tools"][0]["parameters"][0].clone(); 33]);
    assert!(verify(&value).is_err());
    value = payload();
    value["name"] = json!("x".repeat(129));
    assert!(verify(&value).is_err());
    value = payload();
    value["tools"][0]["keywords"] = json!(vec!["search"; 33]);
    assert!(verify(&value).is_err());
    let mut trust = fixture::trust_json(&[DOMAIN], &[ORIGIN]);
    trust["keys"] = json!(vec![trust["keys"][0].clone(); 65]);
    assert!(TrustStore::from_json(&serde_json::to_vec(&trust).unwrap()).is_err());
}

#[test]
fn deterministic_malformed_envelopes_and_authenticated_json_corpus_return_errors() {
    let policy = policy();
    let mut state = 0x12345678_u64;
    for length in 0..128 {
        let bytes: Vec<_> = (0..length)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state as u8
            })
            .collect();
        assert!(policy.verify(&bytes, DOMAIN, fixture::clock()).is_err());
    }
    for bytes in [
        b"null".as_slice(),
        b"42",
        b"[]",
        b"{}",
        b"{\"version\":1,",
        b"\"text\"",
        b"{\"x\":NaN}",
        b"{\"x\":1e9999}",
    ] {
        let envelope = fixture::sign_bytes(bytes, fixture::KEY_ID, &fixture::key());
        assert!(policy.verify(&envelope, DOMAIN, fixture::clock()).is_err());
    }
    let nested = format!("{}0{}", "[".repeat(150), "]".repeat(150));
    assert!(
        policy
            .verify(
                &fixture::sign_bytes(nested.as_bytes(), fixture::KEY_ID, &fixture::key()),
                DOMAIN,
                fixture::clock()
            )
            .is_err()
    );
}

#[test]
fn retained_receipts_reject_downgrades_and_same_revision_equivocation() {
    let first = verify(&payload()).unwrap();
    assert!(!first.check_upgrade(1, first.payload_digest()).unwrap());
    assert!(first.check_upgrade(2, first.payload_digest()).is_err());
    assert!(first.check_upgrade(1, &"0".repeat(64)).is_err());
    let mut value = payload();
    value["revision"] = json!(2);
    let second = verify(&value).unwrap();
    assert!(second.check_upgrade(1, first.payload_digest()).unwrap());
    assert!(ProfileCatalog::new([first.clone(), first]).is_err());
}

#[test]
fn loopback_http_is_explicit_and_remote_cleartext_is_refused() {
    for url in [
        "http://127.0.0.1:8123/",
        "http://[::1]:8123/",
        "https://registry.example/v1/",
    ] {
        registry::validate_transport_url(&url.parse().unwrap()).unwrap();
    }
    for url in [
        "http://localhost/",
        "http://registry.example/",
        "http://192.168.1.1/",
        "https://user:pass@registry.example/",
        "https://registry.example/#x",
        "file:///tmp/registry",
    ] {
        assert!(registry::validate_transport_url(&url.parse().unwrap()).is_err());
    }
    let origin = "http://127.0.0.1:8123";
    let policy = TrustStore::from_json(
        &serde_json::to_vec(&fixture::trust_json(&[DOMAIN], &[origin])).unwrap(),
    )
    .unwrap();
    policy
        .verify(
            &fixture::sign(&fixture::payload(DOMAIN, origin, fixture::clock())),
            DOMAIN,
            fixture::clock(),
        )
        .unwrap();
}
