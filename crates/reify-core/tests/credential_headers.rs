use reify_core::{ReifyError, domain::AuthContext};
use std::collections::HashMap;

fn capacity(auth: &AuthContext) {
    match auth.to_headers() {
        Err(ReifyError::CapacityExceeded(_)) => (),
        Err(error) => panic!("expected capacity rejection, got {error}"),
        Ok(_) => panic!("oversized credentials were accepted"),
    }
}

#[test]
fn credential_field_limits_apply_before_header_map_capacity() {
    let mut auth = AuthContext {
        custom_headers: (0..128).map(|n| (format!("x-{n}"), "v".into())).collect(),
        ..Default::default()
    };
    assert_eq!(auth.to_headers().unwrap().len(), 128);
    auth.custom_headers.insert("x-extra".into(), "v".into());
    capacity(&auth);
}

#[test]
fn credential_maps_larger_than_http_capacity_return_errors() {
    let auth = AuthContext {
        custom_headers: (0..40_000)
            .map(|n| (format!("x-{n}"), "v".into()))
            .collect(),
        ..Default::default()
    };
    capacity(&auth);
}

#[test]
fn credential_limit_counts_all_source_entries_even_when_they_collapse() {
    for kind in 0..3 {
        let entries = (0..129).map(|n| (format!("c{n}"), "v".into())).collect();
        let mut auth = AuthContext::default();
        match kind {
            0 => auth.cookies = entries,
            1 => auth.csrf_tokens = entries,
            _ => {
                auth.custom_headers = (0..129)
                    .map(|bits| {
                        let name = (0..8)
                            .map(|bit| if bits & (1 << bit) == 0 { 'x' } else { 'X' })
                            .collect();
                        (name, "v".into())
                    })
                    .collect();
            }
        }
        capacity(&auth);
    }
    let auth = AuthContext {
        cookies: (0..64).map(|n| (format!("c{n}"), "v".into())).collect(),
        csrf_tokens: (0..64).map(|n| (format!("x-{n}"), "v".into())).collect(),
        authorization_header: Some("Bearer secret".into()),
        ..Default::default()
    };
    capacity(&auth);
}

#[test]
fn credential_byte_limits_are_exact_for_names_and_values() {
    let mut auth = AuthContext {
        custom_headers: HashMap::from([("x".into(), "v".repeat(65_535))]),
        ..Default::default()
    };
    assert_eq!(auth.to_headers().unwrap()["x"].len(), 65_535);
    auth.custom_headers.get_mut("x").unwrap().push('v');
    capacity(&auth);
    auth.custom_headers.clear();
    auth.authorization_header = Some("v".repeat(65_536 - "authorization".len()));
    assert!(auth.to_headers().is_ok());
    auth.authorization_header.as_mut().unwrap().push('v');
    capacity(&auth);
}

#[test]
fn cookie_serialization_overhead_is_included_in_the_wire_budget() {
    let mut auth = AuthContext {
        cookies: HashMap::from([("c".into(), "v".repeat(65_528))]),
        ..Default::default()
    };
    assert_eq!(auth.to_headers().unwrap()["cookie"].len(), 65_530);
    auth.cookies.get_mut("c").unwrap().push('v');
    capacity(&auth);
    auth.cookies = HashMap::from([
        ("a".into(), "v".repeat(65_524)),
        ("b".into(), String::new()),
    ]);
    assert_eq!(auth.to_headers().unwrap()["cookie"].len(), 65_530);
    auth.cookies.get_mut("a").unwrap().push('v');
    capacity(&auth);
}

#[test]
fn csrf_alias_expansion_is_included_in_the_wire_budget() {
    let mut auth = AuthContext {
        csrf_tokens: HashMap::from([("_csrf".into(), "v".repeat(65_524))]),
        ..Default::default()
    };
    assert_eq!(auth.to_headers().unwrap()["x-csrf-token"].len(), 65_524);
    auth.csrf_tokens.get_mut("_csrf").unwrap().push('v');
    capacity(&auth);
}

#[test]
fn maximum_cookie_source_count_remains_a_single_sorted_sensitive_field() {
    let auth = AuthContext {
        cookies: (0..128).map(|n| (format!("c{n:03}"), "v".into())).collect(),
        ..Default::default()
    };
    let headers = auth.to_headers().unwrap();
    assert_eq!(headers.len(), 1);
    assert!(headers["cookie"].is_sensitive());
    assert_eq!(
        headers["cookie"].to_str().unwrap(),
        (0..128)
            .map(|n| format!("c{n:03}=v"))
            .collect::<Vec<_>>()
            .join("; ")
    );
}

#[test]
fn admitted_credentials_preserve_precedence_order_and_sensitivity() {
    let auth = AuthContext {
        custom_headers: HashMap::from([
            ("Authorization".into(), "Bearer old".into()),
            ("Cookie".into(), "old=1".into()),
            ("X-CSRF-Token".into(), "old".into()),
        ]),
        csrf_tokens: HashMap::from([("csrftoken".into(), "fresh".into())]),
        authorization_header: Some("Bearer current".into()),
        cookies: HashMap::from([("z".into(), "2".into()), ("a".into(), "1".into())]),
        ..Default::default()
    };
    let headers = auth.to_headers().unwrap();
    assert_eq!(headers.len(), 3);
    assert_eq!(headers["authorization"], "Bearer current");
    assert_eq!(headers["cookie"], "a=1; z=2");
    assert_eq!(headers["x-csrf-token"], "fresh");
    assert!(headers.values().all(http::HeaderValue::is_sensitive));
}

#[test]
fn capacity_errors_never_include_credential_names_or_values() {
    let auth = AuthContext {
        custom_headers: HashMap::from([("x-private-name".into(), "private-secret".repeat(6000))]),
        ..Default::default()
    };
    let error = auth.to_headers().unwrap_err().to_string();
    assert!(!error.contains("x-private-name"));
    assert!(!error.contains("private-secret"));
    capacity(&auth);
}
