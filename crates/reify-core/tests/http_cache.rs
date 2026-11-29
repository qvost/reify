use http::{HeaderMap, HeaderValue, header};
use reify_core::cache::http::HttpCachePolicy;
use std::time::Duration;

fn headers() -> HeaderMap {
    HeaderMap::from_iter([(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=60"),
    )])
}

#[test]
fn fixed_transport_normalization_variants_can_be_cached() {
    for vary in [
        "Accept-Encoding",
        "Origin",
        "accept-encoding, ORIGIN",
        " Accept-Encoding , origin ",
        "origin, origin",
    ] {
        let mut headers = headers();
        headers.insert(header::VARY, vary.parse().unwrap());
        let policy = HttpCachePolicy::from_headers(&headers, Duration::ZERO).unwrap();
        assert_eq!(policy.max_age, Duration::from_secs(60));
    }
    let mut headers = headers();
    headers.append(header::VARY, HeaderValue::from_static("Accept-Encoding"));
    headers.append(header::VARY, HeaderValue::from_static("ORIGIN"));
    assert!(HttpCachePolicy::from_headers(&headers, Duration::ZERO).is_some());
    headers.append(
        header::SET_COOKIE,
        HeaderValue::from_static("session=private"),
    );
    assert!(HttpCachePolicy::from_headers(&headers, Duration::ZERO).is_none());
}

#[test]
fn every_unsafe_or_malformed_variant_fails_closed() {
    for vary in [
        "*",
        "Cookie",
        "Authorization",
        "Accept-Language",
        "User-Agent",
        "X-Custom",
        "Origin, Cookie",
        "",
        "Origin,",
        ",Origin",
        "Origin,,Accept-Encoding",
        "Origin;Accept-Encoding",
    ] {
        let mut headers = headers();
        headers.insert(header::VARY, vary.parse().unwrap());
        assert!(
            HttpCachePolicy::from_headers(&headers, Duration::ZERO).is_none(),
            "{vary:?}"
        );
    }
    let mut headers = headers();
    headers.append(header::VARY, HeaderValue::from_static("Origin"));
    headers.append(header::VARY, HeaderValue::from_static("Cookie"));
    assert!(HttpCachePolicy::from_headers(&headers, Duration::ZERO).is_none());
    headers.insert(header::VARY, HeaderValue::from_bytes(b"\xff").unwrap());
    assert!(HttpCachePolicy::from_headers(&headers, Duration::ZERO).is_none());
}
