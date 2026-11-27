use super::*;
use reify_core::http_headers::{MAX_HEADER_BYTES, MAX_HEADER_FIELDS};

fn repeated(count: usize) -> HeaderMap {
    let mut headers = HeaderMap::new();
    for _ in 0..count {
        headers.append("x-repeat", HeaderValue::from_static("v"));
    }
    headers
}

#[test]
fn exact_field_budget_counts_every_duplicate_value() {
    assert!(within_limits(&HeaderMap::new()));
    let mut headers = repeated(MAX_HEADER_FIELDS);
    assert!(within_limits(&headers));
    assert_eq!(
        revalidated_headers(&HeaderMap::new(), &headers).unwrap(),
        headers
    );
    headers.append("x-repeat", HeaderValue::from_static("v"));
    assert!(!within_limits(&headers));
    assert!(revalidated_headers(&HeaderMap::new(), &headers).is_err());
}

#[test]
fn exact_byte_budget_includes_names_empty_values_and_binary_octets() {
    let mut headers = HeaderMap::new();
    let mut value = HeaderValue::from_bytes(&vec![0xff; MAX_HEADER_BYTES - 3]).unwrap();
    value.set_sensitive(true);
    headers.insert("x", value);
    headers.append("x", HeaderValue::from_static(""));
    headers.insert("y", HeaderValue::from_static(""));
    assert!(within_limits(&headers));
    let merged = revalidated_headers(&HeaderMap::new(), &headers).unwrap();
    assert_eq!(merged, headers);
    assert!(merged["x"].is_sensitive());
    headers.append("x", HeaderValue::from_static(""));
    assert!(!within_limits(&headers));
    assert!(revalidated_headers(&HeaderMap::new(), &headers).is_err());
}

#[test]
fn full_budget_replacements_count_only_new_values_and_preserve_sensitivity() {
    let previous = repeated(MAX_HEADER_FIELDS);
    let mut updates = HeaderMap::new();
    let mut secret = HeaderValue::from_static("new");
    secret.set_sensitive(true);
    updates.append("X-Repeat", secret);
    updates.append("x-repeat", HeaderValue::from_static("second"));
    let merged = revalidated_headers(&previous, &updates).unwrap();
    assert_eq!(merged, updates);
    assert!(merged["x-repeat"].is_sensitive());
    assert_eq!(previous.len(), MAX_HEADER_FIELDS);

    let mut previous = HeaderMap::new();
    previous.insert(
        "x",
        HeaderValue::from_bytes(&vec![b'a'; MAX_HEADER_BYTES - 1]).unwrap(),
    );
    let mut updates = HeaderMap::new();
    updates.insert("x", HeaderValue::from_static("shorter"));
    updates.insert("y", HeaderValue::from_static("new"));
    assert_eq!(revalidated_headers(&previous, &updates).unwrap(), updates);
}

#[test]
fn age_and_date_are_retired_before_admission_unless_the_peer_replaces_them() {
    let mut previous = repeated(MAX_HEADER_FIELDS - 1);
    previous.insert(header::AGE, HeaderValue::from_static("99999"));
    previous.insert(header::DATE, HeaderValue::from_static("old"));
    assert!(!within_limits(&previous));
    let mut updates = HeaderMap::new();
    updates.insert(header::AGE, HeaderValue::from_static("1"));
    let merged = revalidated_headers(&previous, &updates).unwrap();
    assert_eq!(merged.len(), MAX_HEADER_FIELDS);
    assert_eq!(merged[header::AGE], "1");
    assert!(!merged.contains_key(header::DATE));
    updates.insert(header::DATE, HeaderValue::from_static("new"));
    assert!(revalidated_headers(&previous, &updates).is_err());
}

#[test]
fn excess_count_and_bytes_fail_atomically_without_header_disclosure() {
    for (previous, updates) in [
        (
            repeated(MAX_HEADER_FIELDS),
            HeaderMap::from_iter([(
                HeaderName::from_static("private-upstream-name"),
                HeaderValue::from_static("secret"),
            )]),
        ),
        (
            HeaderMap::from_iter([(
                HeaderName::from_static("x"),
                HeaderValue::from_bytes(&vec![b'a'; 40_000]).unwrap(),
            )]),
            HeaderMap::from_iter([(
                HeaderName::from_static("private-upstream-name"),
                HeaderValue::from_bytes(&vec![b'b'; 30_000]).unwrap(),
            )]),
        ),
    ] {
        assert!(within_limits(&previous));
        assert!(within_limits(&updates));
        let before = (previous.clone(), updates.clone());
        let error = revalidated_headers(&previous, &updates).unwrap_err();
        assert!(matches!(error, ReifyError::ExecutionError(_)));
        assert!(!error.to_string().contains("private-upstream-name"));
        assert!(!error.to_string().contains("secret"));
        assert_eq!((previous, updates), before);
    }
}

#[test]
fn successive_revalidations_cannot_amplify_metadata_beyond_admission() {
    let mut headers = HeaderMap::new();
    for i in 0..MAX_HEADER_FIELDS {
        let updates = HeaderMap::from_iter([(
            HeaderName::from_bytes(format!("x-{i}").as_bytes()).unwrap(),
            HeaderValue::from_static("v"),
        )]);
        headers = revalidated_headers(&headers, &updates).unwrap();
        assert_eq!(headers.len(), i + 1);
    }
    for i in 0..512 {
        let updates = HeaderMap::from_iter([(
            HeaderName::from_bytes(format!("x-excess-{i}").as_bytes()).unwrap(),
            HeaderValue::from_static("v"),
        )]);
        assert!(revalidated_headers(&headers, &updates).is_err());
        assert_eq!(headers.len(), MAX_HEADER_FIELDS);
    }
}

// An independent, deliberately copying model of the previous merge semantics.
// Generated maps stay small enough that the model's append cannot hit capacity.
fn reference(previous: &HeaderMap, updates: &HeaderMap) -> HeaderMap {
    let mut headers = previous.clone();
    headers.remove(header::AGE);
    headers.remove(header::DATE);
    for name in updates.keys() {
        headers.remove(name);
        for value in updates.get_all(name) {
            headers.append(name.clone(), value.clone());
        }
    }
    headers
}

#[test]
fn generated_merges_match_an_independent_reference_and_leave_inputs_untouched() {
    let mut accepted = 0;
    let mut rejected = 0;
    for seed in 1..=256_u64 {
        let mut state = seed;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let mut maps = [HeaderMap::new(), HeaderMap::new()];
        for map in &mut maps {
            for _ in 0..next() % 161 {
                let id = next() % 64;
                let name = match id {
                    0 => header::AGE,
                    1 => header::DATE,
                    _ => HeaderName::from_bytes(format!("X-{id}").as_bytes()).unwrap(),
                };
                let len = [0, 1, 7, 97, 1024, 4096][(next() % 6) as usize];
                let mut value =
                    HeaderValue::from_bytes(&vec![b'a' + (next() % 26) as u8; len]).unwrap();
                value.set_sensitive(next() % 2 == 0);
                map.append(name, value);
            }
        }
        let [previous, updates] = &maps;
        let expected = reference(previous, updates);
        let bytes: usize = expected
            .iter()
            .map(|(n, v)| n.as_str().len() + v.len())
            .sum();
        let admitted = expected.len() <= MAX_HEADER_FIELDS && bytes <= MAX_HEADER_BYTES;
        let before = maps.clone();
        match revalidated_headers(previous, updates) {
            Ok(actual) => {
                accepted += 1;
                assert!(admitted, "seed {seed}");
                assert_eq!(actual, expected, "seed {seed}");
                for name in expected.keys() {
                    assert_eq!(
                        actual
                            .get_all(name)
                            .iter()
                            .map(HeaderValue::is_sensitive)
                            .collect::<Vec<_>>(),
                        expected
                            .get_all(name)
                            .iter()
                            .map(HeaderValue::is_sensitive)
                            .collect::<Vec<_>>(),
                        "seed {seed}, header {name}",
                    );
                }
            }
            Err(ReifyError::ExecutionError(_)) => {
                rejected += 1;
                assert!(!admitted, "seed {seed}");
            }
            Err(error) => panic!("unexpected error: {error}"),
        }
        assert_eq!(maps, before, "seed {seed}");
    }
    assert!(accepted > 0);
    assert!(rejected > 0);
}
