use reify_core::security::{
    hidden_name_is_private, is_first_party_host, safe_example_string, safe_hidden_control,
    secret_like_value, unsafe_form_text,
};

#[test]
fn private_fields_cover_the_union_of_discovery_policies() {
    for field in [
        "PASSWORD",
        "passwd",
        "signature",
        "email",
        "tel",
        "phone",
        "address",
        "account",
        "userId",
        "customer",
        "token",
        "secret",
        "csrf",
        "xsrf",
        "session",
        "credential",
        "cookie",
        "payment",
        "card",
        "delete",
        "checkout",
        "api-key",
        "API_KEY",
        "apiKey",
        "auth",
        "authorization",
        "keys",
        "sid",
        "jwt",
        "nonce",
        "otp",
        "pwd",
    ] {
        assert!(hidden_name_is_private(field), "{field}");
        assert!(!safe_hidden_control(field, "public"), "{field}");
    }
    for field in ["q", "category", "sort", "page", "format", "language"] {
        assert!(!hidden_name_is_private(field), "{field}");
    }
}

#[test]
fn unsafe_actions_are_detected_across_word_and_case_boundaries() {
    for action in [
        "deleteItem",
        "remove-item",
        "create_item",
        "update",
        "send",
        "checkout",
        "pay",
        "buy",
        "logout",
        "signOut",
        "purchase",
        "reset",
        "destroy",
        "unsubscribe",
        "log out",
        "sign-out",
    ] {
        assert!(unsafe_form_text(action), "{action}");
        assert!(!safe_hidden_control("action", action), "{action}");
    }
    for action in ["search", "display", "repayment", "list", "get", "format"] {
        assert!(!unsafe_form_text(action), "{action}");
    }
}

#[test]
fn secrets_hashes_and_uuid_forms_are_excluded_before_publication() {
    for value in [
        "Bearer abc",
        "Basic YWJj",
        "token-public",
        "secret",
        "csrf",
        "xsrf",
        "session",
        "auth",
        "sk-test",
        "SK_live_test",
        "ghp_example",
        "github_pat_example",
        "glpat-example",
        "xoxb-example",
        "AKIA12345678",
        "eyJhbGci",
        "deadbeefdeadbeef",
        "abc.def.ghi",
        "prefix-0123456789abcdef",
        "abcdefghijklmnopqrstuvwx",
        "password-foo",
        "123e4567-e89b-12d3-a456-426614174000",
        "123e4567e89b12d3a456426614174000",
        "{123e4567-e89b-12d3-a456-426614174000}",
        "urn:uuid:123e4567-e89b-12d3-a456-426614174000",
    ] {
        assert!(secret_like_value(value), "{value}");
        assert!(!safe_example_string(value), "{value}");
        assert!(!safe_hidden_control("format", value), "{value}");
    }
}

#[test]
fn public_scalar_charsets_and_bounds_remain_explicit() {
    for value in [
        "json",
        "en-US",
        "relevance",
        "2026-11-29",
        "1",
        "v1:public",
        "a,b",
    ] {
        assert!(safe_example_string(value), "{value}");
    }
    for (name, value) in [("sort", "relevance"), ("format", "json"), ("page", "2")] {
        assert!(safe_hidden_control(name, value));
    }
    for value in [
        "",
        " ",
        "hello world",
        "café",
        "<script>",
        "a/b",
        "{argument}",
        "a\n",
    ] {
        assert!(!safe_example_string(value), "{value:?}");
    }
    let boundary = format!("{}a", "abc-".repeat(15));
    assert!(safe_example_string(&boundary));
    assert!(safe_example_string(&format!("{boundary}abc")));
    assert!(!safe_example_string(&format!("{boundary}abcd")));
    assert!(safe_hidden_control(&"q".repeat(128), "json"));
    assert!(!safe_hidden_control(&"q".repeat(129), "json"));
    for (name, value) in [
        ("", "json"),
        ("bad name", "json"),
        ("q", "-x"),
        ("q", "a,b"),
    ] {
        assert!(!safe_hidden_control(name, value));
    }
}

#[test]
fn first_party_hosts_use_dns_labels_and_exact_ip_identity() {
    for (target, host) in [
        ("Example.COM", "example.com"),
        ("example.com.", "api.example.com"),
        ("example.com", "v1.api.example.com."),
        ("bücher.example", "api.xn--bcher-kva.example"),
        ("127.0.0.1", "127.0.0.1"),
        ("[::1]", "[0:0:0:0:0:0:0:1]"),
    ] {
        assert!(is_first_party_host(target, host), "{target} / {host}");
    }
    for (target, host) in [
        ("example.com", "notexample.com"),
        ("example.com", "example.com.evil.test"),
        ("www.example.com", "api.example.com"),
        ("api.example.com", "example.com"),
        ("127.0.0.1", "api.127.0.0.1"),
        ("", ""),
        ("example.com", ""),
        ("example.com", ".example.com"),
        ("example.com", "api..example.com"),
        ("https://example.com", "example.com"),
        ("example.com:443", "example.com"),
    ] {
        assert!(!is_first_party_host(target, host), "{target} / {host}");
    }
}
