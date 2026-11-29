use reify_core::domain::CapturedFrame;
use serde_json::json;

fn frame(url: &str, method: &str) -> CapturedFrame {
    serde_json::from_value(json!({
        "id":"123e4567-e89b-12d3-a456-426614174000", "url":url, "method":method,
        "request_headers":{}, "request_body":null, "status_code":200,
        "response_headers":{}, "response_body":null,
        "timestamp":"2026-11-29T00:00:00Z", "resource_type":"Fetch"
    }))
    .unwrap()
}

#[test]
fn route_data_is_not_an_application_api() {
    for url in [
        "https://example.test/_next/data/build/page.json",
        "https://example.test/products?_rsc=abc",
        "https://example.test/products?_rsc",
        "https://example.test/products?%5Frsc=abc",
        "https://example.test/products?_data=routes%2Fproducts",
        "https://example.test/?x=1&_data=route",
    ] {
        assert!(frame(url, "get").is_ssr_projection(), "{url}");
        assert!(!frame(url, "POST").is_ssr_projection(), "{url}");
    }
    for url in [
        "https://example.test/api",
        "https://example.test/?rsc=1",
        "https://example.test/?_database=1",
        "https://example.test/?q=_data",
    ] {
        assert!(!frame(url, "GET").is_ssr_projection(), "{url}");
    }
}

#[test]
fn rsc_mime_and_legacy_projection_signals_are_case_insensitive_and_exact() {
    let mut captured = frame("https://example.test/products", "GET");
    captured.response_headers.insert(
        "Content-Type".into(),
        "Text/X-Component; charset=utf-8".into(),
    );
    assert!(captured.is_ssr_projection());
    captured.method = "POST".into();
    assert!(!captured.is_ssr_projection());
    captured.method = "GET".into();
    captured
        .response_headers
        .insert("Content-Type".into(), "text/x-component-extra".into());
    assert!(!captured.is_ssr_projection());
    captured.response_body = Some(json!({"__N_SSG":true}));
    assert!(captured.is_ssr_projection());
    captured.response_body = Some(json!({"__N_SSP":true}));
    assert!(captured.is_ssr_projection());
    captured.response_body = Some(json!({"__N_SSG":false}));
    assert!(!captured.is_ssr_projection());
    captured
        .response_headers
        .insert("X-Reify-SSR-State".into(), "hydration".into());
    assert!(captured.is_ssr_projection());
}
