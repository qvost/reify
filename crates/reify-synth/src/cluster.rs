//! Borrowed endpoint groups keyed by origin, method, path template, and GraphQL identity.
use crate::words::{singular, snake};
use chrono::NaiveDate;
use reify_core::domain::{BodyEncoding, CapturedFrame};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

/// An observed query argument; repeated keys are arrays, singleton keys strings.
#[derive(Debug, Clone, PartialEq)]
pub struct QueryParameter {
    /// Present in every exchange in this group.
    pub required: bool,
    /// Values from exchanges where the key was present, in canonical order.
    pub samples: Vec<Value>,
}
/// One method/endpoint family. Captured frames are borrowed, not copied.
#[derive(Debug)]
pub struct EndpointCluster<'a> {
    /// Credential-free origin, including a nondefault port.
    pub origin: String,
    /// Case-sensitive observed HTTP method.
    pub method: String,
    /// URL path with named dynamic segments.
    pub path_template: String,
    /// GraphQL operation/query identity, empty for ordinary REST.
    pub operation: String,
    /// Canonically ordered exchanges.
    pub frames: Vec<&'a CapturedFrame>,
    /// Named path variables and their observed string values.
    pub path_parameters: BTreeMap<String, Vec<Value>>,
    /// Unified decoded query arguments with presence statistics.
    pub query_parameters: BTreeMap<String, QueryParameter>,
}
/// Generate a stable key suitable for score tie breaking and deterministic naming.
pub fn cluster_key(cluster: &EndpointCluster<'_>) -> String {
    format!(
        "{} {}{} {}",
        cluster.method, cluster.origin, cluster.path_template, cluster.operation
    )
}
fn dynamic(segment: &str, resource: &str) -> Option<&'static str> {
    if segment.len() == 10 && NaiveDate::parse_from_str(segment, "%Y-%m-%d").is_ok() {
        Some("date")
    } else if (!segment.is_empty()
        && segment
            .strip_prefix('-')
            .unwrap_or(segment)
            .bytes()
            .all(|c| c.is_ascii_digit())
        && segment != "-"
        // Keep short leading version prefixes such as `/3/search.html` static when
        // no preceding resource segment exists.
        && !(resource.is_empty() && segment.len() <= 3 && !segment.starts_with('-')))
        || Uuid::parse_str(segment).is_ok()
        || (segment.len() >= 16 && segment.bytes().all(|c| c.is_ascii_hexdigit()))
    {
        Some("id")
    } else {
        None
    }
}
fn version_segment(segment: &str) -> bool {
    segment
        .strip_prefix('v')
        .is_some_and(|version| !version.is_empty() && version.bytes().all(|b| b.is_ascii_digit()))
}

fn plural_resource(segment: &str) -> bool {
    let Some(word) = segment.rsplit(['-', '_']).next() else {
        return false;
    };
    word.len() > 3 && singular(word) != word
}

fn slug_segment(segment: &str) -> bool {
    const STATIC_ROUTE_WORDS: &[&str] = &[
        "about",
        "add",
        "activity",
        "analytics",
        "availability",
        "book",
        "bookings",
        "cancel",
        "categories",
        "comments",
        "config",
        "configuration",
        "contact",
        "content",
        "create",
        "current",
        "dashboard",
        "delete",
        "docs",
        "edit",
        "events",
        "export",
        "faq",
        "fares",
        "get",
        "health",
        "help",
        "history",
        "home",
        "import",
        "index",
        "info",
        "legal",
        "list",
        "login",
        "logout",
        "me",
        "metadata",
        "new",
        "options",
        "orders",
        "privacy",
        "profile",
        "remove",
        "reports",
        "reset",
        "reviews",
        "rules",
        "search",
        "seats",
        "settings",
        "status",
        "terms",
        "update",
        "validate",
        "version",
        "webhooks",
    ];
    segment.len() <= 48
        && !segment.is_empty()
        && !segment.contains('.')
        && !version_segment(segment)
        && !STATIC_ROUTE_WORDS
            .iter()
            .any(|word| segment.eq_ignore_ascii_case(word))
        && segment
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        && segment.bytes().any(|byte| byte.is_ascii_alphabetic())
}

fn inferred_slug_shapes<'a>(
    frames: impl IntoIterator<Item = &'a CapturedFrame>,
) -> BTreeSet<(String, Vec<String>, usize)> {
    let mut variants: BTreeMap<(String, Vec<String>, usize), BTreeSet<String>> = BTreeMap::new();
    for frame in frames {
        let segments: Vec<_> = frame.url.path().split('/').map(str::to_owned).collect();
        for index in 1..segments.len() {
            let value = &segments[index];
            let resource = &segments[index - 1];
            if !plural_resource(resource)
                || !slug_segment(value)
                || dynamic(value, resource).is_some()
                || version_segment(resource)
            {
                continue;
            }
            let mut shape = segments.clone();
            shape[index] = "{slug}".into();
            variants
                .entry((frame.url.origin().ascii_serialization(), shape, index))
                .or_default()
                .insert(value.clone());
        }
    }
    variants
        .into_iter()
        .filter(|(_, values)| values.len() > 1)
        .map(|(shape, _)| shape)
        .collect()
}

fn inferred_slug_positions(
    path: &str,
    origin: &str,
    slug_shapes: &BTreeSet<(String, Vec<String>, usize)>,
) -> BTreeSet<usize> {
    let segments: Vec<_> = path.split('/').collect();
    (1..segments.len())
        .filter(|index| {
            let mut shape: Vec<_> = segments
                .iter()
                .map(|segment| (*segment).to_owned())
                .collect();
            shape[*index] = "{slug}".into();
            slug_shapes.contains(&(origin.to_owned(), shape, *index))
                && plural_resource(segments[*index - 1])
                && slug_segment(segments[*index])
        })
        .collect()
}

fn parameterize_path_with_slugs(
    path: &str,
    slug_positions: &BTreeSet<usize>,
) -> (String, BTreeMap<String, Value>) {
    let mut params = BTreeMap::new();
    let mut segments = Vec::new();
    let mut resource = String::new();
    for (index, segment) in path.split('/').enumerate() {
        let kind = dynamic(segment, &resource)
            .or_else(|| slug_positions.contains(&index).then_some("slug"));
        if let Some(kind) = kind {
            let base = if resource.is_empty() {
                kind.to_owned()
            } else {
                format!("{}_{}", singular(&snake(&resource)), kind)
            };
            let mut name = base.clone();
            let mut suffix = 2;
            while params.contains_key(&name) {
                name = format!("{base}_{suffix}");
                suffix += 1;
            }
            params.insert(name.clone(), Value::String(segment.to_owned()));
            segments.push(format!("{{{name}}}"));
        } else {
            segments.push(segment.to_owned());
            if !segment.is_empty() {
                resource = segment.to_owned();
            }
        }
    }
    (segments.join("/"), params)
}
/// Replace ID/date segments, deriving names from the preceding static resource.
/// Version labels like `v1` and percent-encoded static segments remain unchanged.
pub fn parameterize_path(path: &str) -> (String, BTreeMap<String, Value>) {
    parameterize_path_with_slugs(path, &BTreeSet::new())
}
fn operation(frame: &CapturedFrame) -> String {
    if frame.is_websocket()
        && let Some(request) = crate::graphql::request(frame)
    {
        return serde_json::json!({"origin":frame.response_headers.get("x-reify-websocket-origin"),"subprotocol":frame.response_headers.get("sec-websocket-protocol"),"operationName":request.get("operationName"),"query":request.get("query"),"persistedQuery":request.pointer("/extensions/persistedQuery")}).to_string();
    }
    if frame.is_websocket() {
        return serde_json::json!({
            "origin": frame.response_headers.get("x-reify-websocket-origin"),
            "subprotocol": frame.response_headers.get("sec-websocket-protocol"),
        })
        .to_string();
    }
    let request = crate::graphql::request(frame);
    let body = request.as_ref().or(frame.request_body.as_ref());
    if request.is_none()
        && body
            .and_then(|body| body.pointer("/extensions/persistedQuery"))
            .is_none()
    {
        return String::new();
    }
    let query: BTreeMap<_, _> = frame
        .url
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    // Keep different query documents separate even when their operationName matches.
    serde_json::json!({"operationName":body.and_then(|b| b.get("operationName")).cloned().or_else(|| query.get("operationName").map(|v| Value::String(v.clone()))),"query":body.and_then(|b| b.get("query")).cloned().or_else(|| query.get("query").map(|v| Value::String(v.clone()))),"persistedQuery":body.and_then(|b| b.pointer("/extensions/persistedQuery")).cloned()}).to_string()
}
// Refine only equal prefixes of the canonical tuple. Drop each level's cached
// strings before serializing the next level, so body keys do not coexist.
fn sort_frame_ties(frames: &mut [&CapturedFrame], level: u8) {
    if frames.len() < 2 {
        return;
    }
    if level == 3 {
        frames.sort_by_cached_key(|frame| {
            frame
                .response_body
                .as_ref()
                .map(Value::to_string)
                .unwrap_or_default()
        });
        return;
    }
    let mut keyed: Vec<_> = frames
        .iter()
        .map(|frame| {
            let key = if level == 1 {
                frame
                    .request_body
                    .as_ref()
                    .map(Value::to_string)
                    .unwrap_or_default()
            } else {
                frame.status_code.to_string()
            };
            (key, *frame)
        })
        .collect();
    keyed.sort_by(|a, b| a.0.cmp(&b.0));
    let mut ties = Vec::new();
    let mut start = 0;
    for end in 1..=keyed.len() {
        if end == keyed.len() || keyed[start].0 != keyed[end].0 {
            if end - start > 1 {
                ties.push(start..end);
            }
            start = end;
        }
    }
    for (slot, (_, frame)) in frames.iter_mut().zip(&keyed) {
        *slot = *frame;
    }
    drop(keyed);
    for range in ties {
        sort_frame_ties(&mut frames[range], level + 1);
    }
}

fn sort_frames(frames: &mut [&CapturedFrame]) {
    frames.sort_by(|a, b| a.url.as_str().cmp(b.url.as_str()));
    for tied in frames.chunk_by_mut(|a, b| a.url.as_str() == b.url.as_str()) {
        sort_frame_ties(tied, 1);
    }
}

/// Group HTTP(S) exchanges. Ports/methods/origins and trailing slash semantics stay
/// separate. Frame ordering and resulting schemas are independent of input order.
pub fn cluster_frames(frames: &[CapturedFrame]) -> Vec<EndpointCluster<'_>> {
    cluster_refs(frames.iter())
}
/// Group a filtered iterator without copying captured payloads.
pub fn cluster_refs<'a>(
    frames: impl IntoIterator<Item = &'a CapturedFrame>,
) -> Vec<EndpointCluster<'a>> {
    type ClusterKey = (
        String,
        String,
        String,
        String,
        Option<BodyEncoding>,
        Option<String>,
    );
    let frames: Vec<_> = frames.into_iter().collect();
    let slug_shapes = inferred_slug_shapes(frames.iter().copied());
    let mut groups: BTreeMap<ClusterKey, Vec<&CapturedFrame>> = BTreeMap::new();
    for frame in frames {
        if (!matches!(frame.url.scheme(), "http" | "https") && !frame.is_websocket())
            || frame.url.host_str().is_none()
        {
            continue;
        }
        let origin = frame.url.origin().ascii_serialization();
        let slug_positions = inferred_slug_positions(frame.url.path(), &origin, &slug_shapes);
        let (path, _) = parameterize_path_with_slugs(frame.url.path(), &slug_positions);
        groups
            .entry((
                frame.url.origin().ascii_serialization(),
                frame.method.clone(),
                path,
                operation(frame),
                BodyEncoding::from_headers(&frame.request_headers),
                frame.response_headers.get("x-reify-stream").cloned(),
            ))
            .or_default()
            .push(frame);
    }
    groups
        .into_iter()
        .map(
            |((origin, method, path_template, operation, _, _), mut frames)| {
                sort_frames(&mut frames);
                let mut path_parameters: BTreeMap<String, Vec<Value>> = BTreeMap::new();
                let mut queries: BTreeMap<String, Vec<Value>> = BTreeMap::new();
                for frame in &frames {
                    let slug_positions =
                        inferred_slug_positions(frame.url.path(), &origin, &slug_shapes);
                    for (name, value) in
                        parameterize_path_with_slugs(frame.url.path(), &slug_positions).1
                    {
                        path_parameters.entry(name).or_default().push(value);
                    }
                    let mut values: BTreeMap<String, Vec<String>> = BTreeMap::new();
                    for (k, v) in frame.url.query_pairs() {
                        values
                            .entry(k.into_owned())
                            .or_default()
                            .push(v.into_owned());
                    }
                    for (key, mut values) in values {
                        let value = if values.len() == 1 {
                            Value::String(values.remove(0))
                        } else {
                            Value::Array(values.into_iter().map(Value::String).collect())
                        };
                        queries.entry(key).or_default().push(value);
                    }
                }
                let query_parameters = queries
                    .into_iter()
                    .map(|(key, samples)| {
                        (
                            key,
                            QueryParameter {
                                required: samples.len() == frames.len(),
                                samples,
                            },
                        )
                    })
                    .collect();
                EndpointCluster {
                    origin,
                    method,
                    path_template,
                    operation,
                    frames,
                    path_parameters,
                    query_parameters,
                }
            },
        )
        .collect()
}

#[cfg(test)]
mod tests {
    use super::cluster_frames;
    use chrono::Utc;
    use reify_core::domain::{CapturedFrame, ResourceType};
    use std::collections::HashMap;
    use uuid::Uuid;

    fn frame(path: &str) -> CapturedFrame {
        CapturedFrame {
            id: Uuid::nil(),
            url: format!("https://example.test{path}")
                .parse()
                .expect("fixture URL"),
            method: "GET".into(),
            request_headers: HashMap::new(),
            request_body: None,
            status_code: 200,
            response_headers: HashMap::from([("content-type".into(), "application/json".into())]),
            response_body: Some(serde_json::json!({"ok":true})),
            timestamp: Utc::now(),
            resource_type: ResourceType::Fetch,
        }
    }

    // Frozen pre-candidate algorithm is the differential ordering oracle.
    fn original_sort(frames: &mut [&CapturedFrame]) {
        frames.sort_by_cached_key(|f| {
            (
                f.url.as_str(),
                f.request_body
                    .as_ref()
                    .map(serde_json::Value::to_string)
                    .unwrap_or_default(),
                f.status_code.to_string(),
                f.response_body
                    .as_ref()
                    .map(serde_json::Value::to_string)
                    .unwrap_or_default(),
            )
        });
    }

    #[test]
    fn staged_sort_matches_original_canonical_order_and_duplicate_identity() {
        let bodies = [
            None,
            Some(serde_json::json!(null)),
            Some(serde_json::json!(2)),
            Some(serde_json::json!(10)),
            Some(serde_json::json!({"z": [false, "\\\""], "a": 1})),
            Some(serde_json::json!("")),
        ];
        let mut frames = Vec::new();
        for path in ["/items/2?q=b", "/items/10?q=a", "/items/2?q=a"] {
            for request in &bodies {
                for status in [200, 99, 1000] {
                    for response in &bodies {
                        for _ in 0..2 {
                            let mut f = frame(path);
                            f.request_body = request.clone();
                            f.response_body = response.clone();
                            f.status_code = status;
                            frames.push(f);
                        }
                    }
                }
            }
        }
        // Several deterministic permutations include reversed duplicate arrival order.
        for shift in [0, 1, 73, 510] {
            frames.rotate_left(shift);
            frames.reverse();
            let mut expected: Vec<_> = frames.iter().collect();
            original_sort(&mut expected);
            let mut actual: Vec<_> = frames.iter().collect();
            super::sort_frames(&mut actual);
            assert!(
                actual
                    .iter()
                    .zip(&expected)
                    .all(|(a, b)| std::ptr::eq(*a, *b))
            );
        }
        super::sort_frames(&mut []);
        super::sort_frames(&mut [&frames[0]]);
    }

    #[test]
    fn parameterizes_distinct_resource_slugs_but_preserves_versions_and_static_pages() {
        let frames = [
            frame("/v1/movies/arrival"),
            frame("/v1/movies/dune"),
            frame("/v1/movies/about"),
            frame("/v1/movies/contact"),
            frame("/3/search.html"),
            frame("/v1/search.html"),
        ];
        let clusters = cluster_frames(&frames);
        let slug = clusters
            .iter()
            .find(|cluster| cluster.path_template == "/v1/movies/{movie_slug}")
            .expect("two distinct slugs should share a template");
        assert_eq!(slug.frames.len(), 2);
        assert_eq!(
            slug.path_parameters["movie_slug"],
            vec![serde_json::json!("arrival"), serde_json::json!("dune")]
        );
        for path in [
            "/v1/movies/about",
            "/v1/movies/contact",
            "/3/search.html",
            "/v1/search.html",
        ] {
            assert!(clusters.iter().any(|cluster| cluster.path_template == path));
        }
    }

    #[test]
    fn preserves_static_subroutes_under_plural_resources() {
        let paths = [
            "/v1/movies/arrival",
            "/v1/movies/dune",
            "/v1/movies/search",
            "/v1/movies/book",
            "/v1/movies/list",
            "/v1/movies/create",
            "/v1/movies/update",
            "/v1/movies/delete",
            "/v1/movies/cancel",
            "/v1/movies/status",
            "/v1/movies/reviews",
            "/v1/movies/fares",
            "/v1/movies/seats",
            "/v1/movies/availability",
            "/v1/movies/rules",
        ];
        let frames: Vec<_> = paths.iter().map(|path| frame(path)).collect();
        let clusters = cluster_frames(&frames);

        assert!(clusters.iter().any(|cluster| {
            cluster.path_template == "/v1/movies/{movie_slug}" && cluster.frames.len() == 2
        }));
        for path in &paths[2..] {
            assert!(
                clusters
                    .iter()
                    .any(|cluster| cluster.path_template == *path)
            );
        }
    }
}
