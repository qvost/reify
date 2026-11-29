//! Conservative first-party scoping without unsafe registrable-domain guessing.
use reify_core::{
    domain::{CapturedFrame, ResourceType},
    security::is_first_party_host,
};
use url::Url;

const TRACKERS: &[&str] = &[
    "google-analytics",
    "doubleclick",
    "segment.io",
    "sentry",
    "datadog",
    "clarity.ms",
    "mixpanel",
    "intercom",
    "hotjar",
    "facebook.net",
    "launchdarkly",
    "telemetry",
];

pub(crate) fn blocked_urls(discovery: bool) -> Vec<String> {
    TRACKERS
        .iter()
        .map(|tracker| format!("*{tracker}*"))
        .chain(
            discovery
                .then_some(["ws://*", "wss://*"])
                .into_iter()
                .flatten()
                .map(str::to_owned),
        )
        .collect()
}

pub(crate) fn nonessential_type(resource_type: &str) -> bool {
    matches!(resource_type, "Image" | "Media" | "Font")
}

pub(crate) fn is_tracker(url: &Url) -> bool {
    let lower = if url.as_str().bytes().any(|b| b.is_ascii_uppercase()) {
        std::borrow::Cow::Owned(url.as_str().to_ascii_lowercase())
    } else {
        std::borrow::Cow::Borrowed(url.as_str())
    };
    TRACKERS.iter().any(|tracker| lower.contains(tracker))
}
/// Host and its subdomains are first party. Sibling hosts are deliberately excluded.
pub fn is_first_party(target: &Url, candidate: &Url) -> bool {
    let (Some(a), Some(b)) = (target.host_str(), candidate.host_str()) else {
        return false;
    };
    matches!(candidate.scheme(), "http" | "https") && is_first_party_host(a, b)
}
/// Discard static resources and known tracker URL substrings before retaining state.
pub fn is_noise(url: &Url, resource_type: &str) -> bool {
    if is_static_type(resource_type) {
        return true;
    }
    if is_tracker(url) {
        return true;
    }
    let path = url.path();
    if path.starts_with("/_next/data/")
        || path.starts_with("/_next/static/")
        || path == "/_next/image"
    {
        return true;
    }
    [
        ".png", ".jpg", ".jpeg", ".gif", ".svg", ".webp", ".ico", ".avif", ".css", ".woff",
        ".woff2", ".ttf", ".otf", ".mp4", ".webm", ".mp3", ".wav", ".ogg", ".m4a",
    ]
    .iter()
    .any(|s| {
        path.get(path.len().saturating_sub(s.len())..)
            .is_some_and(|end| end.eq_ignore_ascii_case(s))
    })
}
/// Whether a successful GET carries controls from the form selected for discovery.
fn is_discovered_get_form(frame: &CapturedFrame) -> bool {
    frame.method.eq_ignore_ascii_case("GET")
        && (200..300).contains(&frame.status_code)
        && frame
            .response_headers
            .get("x-reify-form-controls")
            .is_some_and(|controls| !controls.is_empty())
}

/// HTML search responses carry form constraints but no retained response body.
pub fn is_html_form(frame: &CapturedFrame) -> bool {
    is_discovered_get_form(frame)
        && frame
            .response_headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("content-type"))
            .is_some_and(|(_, mime)| {
                let mime = mime.split(';').next().unwrap_or("").trim();
                mime.eq_ignore_ascii_case("text/html")
                    || mime.eq_ignore_ascii_case("application/xhtml+xml")
            })
}

/// Retain API traffic by initiator, JSON/GraphQL MIME, captured GET forms, or
/// GraphQL query heuristics.
pub fn is_api(frame: &CapturedFrame, mime: &str) -> bool {
    if reify_core::domain::is_mutating_method(&frame.method)
        && frame.request_body.is_some()
        && reify_core::domain::BodyEncoding::from_headers(&frame.request_headers).is_some()
    {
        return true;
    }
    if reify_core::domain::grpc_web::Format::from_mime(mime).is_some() {
        return true;
    }
    if matches!(frame.resource_type, ResourceType::Xhr | ResourceType::Fetch) {
        return true;
    }
    let mime = mime.split(';').next().unwrap_or("").trim();
    ["application/json", "text/json", "application/graphql"]
        .iter()
        .any(|m| mime.eq_ignore_ascii_case(m))
        || mime
            .get(mime.len().saturating_sub(5)..)
            .is_some_and(|s| s.eq_ignore_ascii_case("+json"))
        || frame.is_graphql()
        || mime.eq_ignore_ascii_case("text/event-stream")
        || is_discovered_get_form(frame)
}
/// Classify static initiators before URL parsing or frame allocation.
pub fn is_static_type(resource_type: &str) -> bool {
    matches!(
        resource_type,
        "Image" | "Stylesheet" | "Font" | "Media" | "Script" | "Manifest" | "TextTrack"
    )
}
