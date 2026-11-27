use http::{HeaderMap, HeaderValue};
use reify_core::{
    ReifyError,
    domain::AuthContext,
    tenant::{MAX_TENANTS, TENANT_HEADER, TenantId, TenantTokens},
};

const A: &str = "agent-a-secret-123456789";
const B: &str = "agent-b-secret-123456789";

fn identities() -> TenantTokens {
    let mut tokens = TenantTokens::default();
    tokens
        .insert(TenantId::new("agent-a").unwrap(), A.into())
        .unwrap();
    tokens
        .insert(TenantId::new("agent-b").unwrap(), B.into())
        .unwrap();
    tokens
}
fn bearer(token: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert("authorization", format!("Bearer {token}").parse().unwrap());
    headers
}

#[test]
fn namespaces_are_exact_bounded_and_never_normalized() {
    assert_eq!(
        TenantId::from_headers(&HeaderMap::new()).unwrap(),
        TenantId::default()
    );
    for valid in [
        "a",
        "A",
        "agent-a",
        "agent_a",
        "agent.a",
        "default",
        &"x".repeat(64),
    ] {
        assert_eq!(TenantId::new(valid).unwrap().as_str(), valid);
    }
    assert_ne!(TenantId::new("A").unwrap(), TenantId::new("a").unwrap());
    for invalid in [
        "",
        " agent-a",
        "agent-a ",
        "a,b",
        "a, b",
        "a/b",
        "../a",
        "a%2fb",
        "a\tb",
        "ä",
        "*",
        &"x".repeat(65),
    ] {
        assert!(TenantId::new(invalid).is_err());
        let mut headers = HeaderMap::new();
        headers.insert(
            TENANT_HEADER,
            HeaderValue::from_bytes(invalid.as_bytes()).unwrap(),
        );
        let error = TenantId::from_headers(&headers).unwrap_err().to_string();
        assert_eq!(error, "header parse failed: invalid tenant selector");
    }
    let mut headers = HeaderMap::new();
    headers.append(TENANT_HEADER, "agent-a".parse().unwrap());
    headers.append(TENANT_HEADER, "agent-a".parse().unwrap());
    assert!(TenantId::from_headers(&headers).is_err());
}

#[test]
fn bearer_identity_cannot_be_switched_by_a_selector() {
    let tokens = identities();
    let context = tokens.context_for(&TenantId::new("agent-a").unwrap());
    assert_eq!(context.namespace().as_str(), "agent-a");
    assert_eq!(context.bearer_token(), Some(A));
    assert!(
        tokens
            .context_for(&TenantId::default())
            .bearer_token()
            .is_none()
    );
    for (token, tenant) in [(A, "agent-a"), (B, "agent-b")] {
        let mut headers = bearer(token);
        assert_eq!(tokens.authenticate(&headers).unwrap().as_str(), tenant);
        headers.insert(TENANT_HEADER, tenant.parse().unwrap());
        assert_eq!(tokens.authenticate(&headers).unwrap().as_str(), tenant);
        for foreign in [
            "default",
            "agent-c",
            if tenant == "agent-a" {
                "agent-b"
            } else {
                "agent-a"
            },
        ] {
            headers.insert(TENANT_HEADER, foreign.parse().unwrap());
            assert!(matches!(
                tokens.authenticate(&headers),
                Err(ReifyError::TenantAccessDenied)
            ));
        }
        headers.insert(TENANT_HEADER, tenant.parse().unwrap());
        headers.append(TENANT_HEADER, tenant.parse().unwrap());
        assert!(tokens.authenticate(&headers).is_err());
    }
}

#[test]
fn malformed_and_ambiguous_authorization_never_select_an_identity() {
    let tokens = identities();
    assert!(tokens.authenticate(&HeaderMap::new()).is_err());
    for bad in [
        format!("Basic {A}"),
        format!("Bearer  {A}"),
        format!("Bearer {A} "),
        format!("Bearer {A}, Bearer {B}"),
        format!("Bearer {A}x"),
        "Bearer ".into(),
        "Bearer unknown-secret-123456789".into(),
        format!("Bearer {}", "x".repeat(100_000)),
    ] {
        let mut headers = HeaderMap::new();
        headers.insert("authorization", bad.parse().unwrap());
        let error = tokens.authenticate(&headers).unwrap_err();
        assert_eq!(error.to_string(), "tenant access denied");
    }
    let mut headers = bearer(A);
    headers.append("authorization", format!("Bearer {B}").parse().unwrap());
    assert!(tokens.authenticate(&headers).is_err());
}

#[test]
fn configuration_rejects_duplicate_or_unsafe_identities_and_redacts_source() {
    for bytes in [
        format!(r#"[{{"tenant":"a","token":"{A}"}},{{"tenant":"b","token":"{A}"}}]"#),
        format!(r#"[{{"tenant":"a","token":"{A}"}},{{"tenant":"a","token":"{B}"}}]"#),
        format!(r#"[{{"tenant":"../escape","token":"{A}"}}]"#),
        format!(r#"[{{"tenant":"a","token":"{A}","extra":true}}]"#),
        format!(r#"[{{"tenant":"a","token":"{A}","token":"{B}"}}]"#),
        format!(r#"[{{"tenant":"a","token":"{A}""#),
        r#"[]"#.into(),
        r#"[{"tenant":"a","token":"short"}]"#.into(),
        r#"[{"tenant":"a","token":"contains a space secret"}]"#.into(),
    ] {
        let error = match TenantTokens::from_json(bytes.as_bytes()) {
            Err(error) => error.to_string(),
            Ok(_) => panic!("invalid tenant configuration accepted"),
        };
        assert!(!error.contains(A));
        assert!(!error.contains(B));
    }
    let mut tokens = identities();
    assert!(
        tokens
            .insert(
                TenantId::new("agent-a").unwrap(),
                "replacement-secret-1234".into()
            )
            .is_err()
    );
    assert_eq!(
        tokens.token_for(&TenantId::new("agent-a").unwrap()),
        Some(A)
    );
    assert!(tokens.token_for(&TenantId::default()).is_none());
    assert!(TenantTokens::from_json(&vec![b' '; 64 * 1024 + 1]).is_err());
}

#[test]
fn tenant_count_and_token_size_have_exact_limits() {
    let mut tokens = TenantTokens::default();
    for index in 0..MAX_TENANTS - 1 {
        tokens
            .insert(
                TenantId::new(format!("t{index}")).unwrap(),
                format!("secret-{index:020}"),
            )
            .unwrap();
    }
    assert!(matches!(
        tokens.insert(
            TenantId::new("overflow").unwrap(),
            "another-secret-12345".into()
        ),
        Err(ReifyError::CapacityExceeded(_))
    ));
    tokens
        .insert(TenantId::default(), "default-secret-123456789".into())
        .unwrap();
    let mut tokens = TenantTokens::default();
    tokens.insert(TenantId::default(), "x".repeat(256)).unwrap();
    assert!(
        tokens
            .insert(TenantId::new("a").unwrap(), "x".repeat(257))
            .is_err()
    );
}

#[test]
fn tenant_and_mount_routing_cannot_be_smuggled_as_upstream_credentials() {
    for name in ["X-Reify-Tenant", "Reify-Mount"] {
        let mut auth = AuthContext::default();
        auth.custom_headers.insert(name.into(), "secret".into());
        assert!(auth.to_headers().is_err());
        auth.custom_headers.clear();
        auth.csrf_tokens.insert(name.into(), "secret".into());
        assert!(auth.to_headers().is_err());
    }
}
