//! Bounded HTTP discovery of static pages, embedded state, and API specifications.
//!
//! Hydration frames are JSON projections of the fetched HTML, identified by
//! `x-reify-ssr-state`; their URL is the real page URL, not an invented API route.
//! Supported Nuxt references are decoded with a bounded wire-format fallback.
use crate::{
    auth::{AuthExtractor, BrowserCookie},
    engine::ProbeOutput,
    filter,
};
use chrono::{DateTime, Utc};
use futures_util::future::try_join_all;
use memchr::memchr;
use reify_core::domain::{CapturedFrame, ResourceType, Target};
use reify_transport::{Client, EarlyDataPolicy};
use reqwest::{Response, header};
use serde_json::Value;
use std::{
    borrow::Cow,
    collections::HashMap,
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};
use url::Url;

const MAX_HTML: usize = 8 * 1024 * 1024;
const MAX_STATE: usize = 1024 * 1024;
const MAX_SCRIPT: usize = 128 * 1024;
const MAX_SCRIPTS: usize = 8;
const MARKERS: [&str; 8] = [
    "__NEXT_DATA__",
    "__NUXT_DATA__",
    "__remixContext",
    "__INITIAL_STATE__",
    "__reactRouterContext",
    "__next_f",
    "__remixContext.stream",
    "__reactRouterContext.stream",
];
const ACCEPT: &str = "text/html";
const ACCEPT_SPEC: &str = "application/json, application/vnd.oai.openapi+json";

/// One complete JSON state value, in document order (at most one per marker).
#[derive(Debug)]
pub struct EmbeddedState {
    /// Framework script ID, global variable, or deterministic context stream.
    pub marker: &'static str,
    /// JSON state, with supported Nuxt references and Next flight chunks decoded.
    pub value: Value,
}
/// Reusable HTTP pool with no shared cookie jar or browser state.
#[derive(Clone, Default)]
pub struct SsrProbe {
    client: Arc<OnceLock<Option<Client>>>,
}
impl SsrProbe {
    /// Attempt a single page fetch with up to three first-party redirects.
    /// Any network/decoding/limit failure is a miss. The engine applies a shorter
    /// budget within the overall deadline; direct callers have a 500ms deadline.
    pub async fn probe(&self, target: &Target) -> Option<ProbeOutput> {
        self.probe_page(target, false).await
    }
    pub(crate) async fn probe_internal(&self, target: &Target) -> Option<ProbeOutput> {
        self.probe_page(target, true).await
    }
    async fn probe_page(&self, target: &Target, same_origin: bool) -> Option<ProbeOutput> {
        let started = Instant::now();
        let deadline = tokio::time::Instant::now() + Duration::from_millis(500);
        let mut output =
            tokio::time::timeout_at(deadline, self.fetch(target, same_origin, deadline))
                .await
                .ok()??;
        output.duration_ms = started.elapsed().as_millis().min(u64::MAX as u128) as u64;
        Some(output)
    }
    async fn fetch(
        &self,
        target: &Target,
        same_origin: bool,
        deadline: tokio::time::Instant,
    ) -> Option<ProbeOutput> {
        if !matches!(target.url.scheme(), "http" | "https")
            || target.url.host_str().is_none()
            || !target.url.username().is_empty()
            || target.url.password().is_some()
        {
            return None;
        }
        let client = self
            .client
            .get_or_init(|| {
                Client::builder()
                    .connect_timeout(Duration::from_millis(500))
                    .timeout(Duration::from_millis(500))
                    .build()
                    .ok()
            })
            .as_ref()?;
        fetch_page(client, target, same_origin, deadline, |request| {
            client.execute(request, deadline, EarlyDataPolicy::Anonymous)
        })
        .await
    }
}
async fn fetch_page<F>(
    client: &Client,
    target: &Target,
    same_origin: bool,
    deadline: tokio::time::Instant,
    mut send: impl FnMut(reqwest::Request) -> F,
) -> Option<ProbeOutput>
where
    F: std::future::Future<Output = Result<Response, reify_core::ReifyError>>,
{
    let mut url = target.url.clone();
    // Only a direct target or an explicitly linked specification can yield
    // a schema. Ordinary document crawls never promote incidental JSON.
    let eligible = !target.is_document_goal() && url.query().is_none() && url.fragment().is_none();
    let spec_file = eligible && crate::crawl::is_spec_path(url.path());
    let accept = if spec_file { ACCEPT_SPEC } else { ACCEPT };
    let mut allow_spec = eligible && (!same_origin || spec_file);
    for redirects in 0..=3 {
        let request = client
            .get(url.clone())
            .header(header::ACCEPT, accept)
            // Avoid a decompressor/decompression-bomb path. Unsupported
            // servers that ignore identity fall back to the browser.
            .header(header::ACCEPT_ENCODING, "identity")
            .build()
            .ok()?;
        let response = send(request).await.ok()?;
        if matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
            // A redirect that establishes credentials needs a real browser
            // cookie jar. Never silently discard that authentication step.
            if redirects == 3 || response.headers().contains_key(header::SET_COOKIE) {
                return None;
            }
            let next = url
                .join(response.headers().get(header::LOCATION)?.to_str().ok()?)
                .ok()?;
            let same_scope = next.origin() == target.url.origin()
                && next.query().is_none()
                && next.fragment().is_none();
            if !redirect_allowed(&target.url, &url, &next)
                || (same_origin && next.origin() != target.url.origin())
                || (spec_file && !same_scope)
            {
                return None;
            }
            allow_spec &= same_scope;
            url = next;
            continue;
        }
        return from_response(response, Some((client, deadline)), accept, allow_spec).await;
    }
    None
}
fn redirect_allowed(target: &Url, previous: &Url, next: &Url) -> bool {
    filter::is_first_party(target, next)
        && !(previous.scheme() == "https" && next.scheme() != "https")
        && next.username().is_empty()
        && next.password().is_none()
}

// Match only the document envelope. Synthesis checks individual operations,
// references, schemas, and the origin of every declared server.
fn api_spec(bytes: &[u8]) -> Option<Value> {
    let body = serde_json::from_slice::<Value>(bytes).ok()?;
    body.get("paths")?.as_object()?;
    let supported = match (body.get("openapi"), body.get("swagger")) {
        (Some(Value::String(version)), None) => version
            .strip_prefix("3.")
            .and_then(|v| v.split_once('.'))
            .is_some_and(|(minor, patch)| {
                [minor, patch]
                    .iter()
                    .all(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
            }),
        (None, Some(version)) => version == "2.0",
        _ => false,
    };
    supported.then_some(body)
}

async fn from_response(
    mut response: Response,
    client: Option<(&Client, tokio::time::Instant)>,
    accept: &str,
    allow_spec: bool,
) -> Option<ProbeOutput> {
    let content_type = response
        .headers()
        .get(header::CONTENT_TYPE)?
        .to_str()
        .ok()?;
    let mime = content_type.split(';').next()?.trim();
    let html = mime.eq_ignore_ascii_case("text/html");
    let limit = if html {
        MAX_HTML
    } else if allow_spec
        && (mime.eq_ignore_ascii_case("application/json")
            || mime.eq_ignore_ascii_case("application/vnd.oai.openapi+json"))
        && !response.headers().contains_key(header::SET_COOKIE)
    {
        MAX_STATE
    } else {
        return None;
    };
    if !response.status().is_success()
        || response.content_length().is_some_and(|n| n > limit as u64)
        || response
            .headers()
            .get(header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<u64>().ok())
            .is_some_and(|n| n > limit as u64)
        || response
            .headers()
            .get(header::CONTENT_ENCODING)
            .is_some_and(|v| !v.as_bytes().eq_ignore_ascii_case(b"identity"))
    {
        return None;
    }
    // Only UTF-8/ASCII are parsed: replacing invalid bytes could silently change
    // identifiers, tokens, or script boundaries.
    for parameter in content_type.split(';').skip(1) {
        if let Some((name, value)) = parameter.trim().split_once('=')
            && name.trim().eq_ignore_ascii_case("charset")
            && !["utf-8", "utf8", "us-ascii"].iter().any(|v| {
                value
                    .trim()
                    .trim_matches(['\'', '"'])
                    .eq_ignore_ascii_case(v)
            })
        {
            return None;
        }
    }
    let mut bytes =
        Vec::with_capacity(response.content_length().unwrap_or(0).min(limit as u64) as usize);
    while let Some(chunk) = response.chunk().await.ok()? {
        if chunk.len() > limit - bytes.len() {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    let url = response.url().clone();
    let mut response_headers: HashMap<String, String> = response
        .headers()
        .iter()
        .filter_map(|(key, value)| {
            value
                .to_str()
                .ok()
                .map(|value| (key.to_string(), value.to_owned()))
        })
        .collect();
    let mut auth = AuthExtractor::default();
    auth.observe_headers(&response_headers, false);
    auth.cookies(&url, response_cookies(&response, &url));
    let auth = auth.finish();
    let anonymous = auth.to_headers().ok()?.is_empty();
    let timestamp = Utc::now();
    let capture = |headers, body| CapturedFrame {
        id: uuid::Uuid::new_v4(),
        url: url.clone(),
        method: "GET".into(),
        request_headers: HashMap::from([
            ("accept".into(), accept.into()),
            ("accept-encoding".into(), "identity".into()),
        ]),
        request_body: None,
        status_code: response.status().as_u16(),
        response_headers: headers,
        response_body: Some(body),
        timestamp,
        resource_type: ResourceType::Other,
    };
    if !html {
        if !anonymous {
            return None;
        }
        // No server-supplied projection or transport markers belong to a spec.
        response_headers.retain(|name, _| name == "content-type");
        let frame = capture(response_headers, api_spec(&bytes)?);
        if frame.is_ssr_projection() {
            return None;
        }
        return Some(ProbeOutput {
            document_links: Vec::new(),
            documents: Vec::new(),
            frames: vec![frame],
            auth,
            final_url: url,
            page_title: None,
            rendered_document: None,
            duration_ms: 0,
        });
    }
    let html = std::str::from_utf8(&bytes).ok()?;
    let PageScan {
        states,
        title,
        scripts,
        base,
        needs_browser,
    } = parse_html(html);
    if needs_browser || !presentation_scripts(client, &url, base, scripts).await {
        return None;
    }
    // Make the projection explicit while retaining the original HTTP metadata.
    // Synth's existing JSON admission check can consume these derived frames.
    if let Some(original) =
        response_headers.insert("content-type".into(), "application/json".into())
    {
        response_headers.insert("x-reify-source-content-type".into(), original);
    }
    let count = states.len();
    let frames = states
        .into_iter()
        .enumerate()
        .map(|(index, state)| {
            let mut headers = if index + 1 == count {
                std::mem::take(&mut response_headers)
            } else {
                response_headers.clone()
            };
            headers.insert("x-reify-ssr-state".into(), state.marker.into());
            capture(headers, state.value)
        })
        .collect();
    let document_links = if anonymous {
        let page = url.clone();
        tokio::task::spawn_blocking(move || crate::crawl::links(&bytes, &page))
            .await
            .ok()?
            .ok()?
    } else {
        Vec::new()
    };
    Some(ProbeOutput {
        document_links,
        documents: Vec::new(),
        frames,
        auth,
        final_url: url,
        page_title: title,
        rendered_document: None,
        duration_ms: 0,
    })
}

async fn presentation_scripts(
    client: Option<(&Client, tokio::time::Instant)>,
    page: &Url,
    base: Option<&str>,
    scripts: Vec<&str>,
) -> bool {
    if scripts.is_empty() {
        return true;
    }
    let resolved_base = match base {
        Some(href) => match page.join(&entities(href)) {
            Ok(url) => url,
            Err(_) => return false,
        },
        None => page.clone(),
    };
    let mut sources = Vec::new();
    for source in scripts {
        let Ok(url) = resolved_base.join(&entities(source)) else {
            return false;
        };
        // These known utilities decode links or send analytics that the capture
        // pipeline cannot use as application endpoints.
        if url.origin() == page.origin()
            && url.path().starts_with("/cdn-cgi/scripts/")
            && url
                .path()
                .ends_with("/cloudflare-static/email-decode.min.js")
            || url.scheme() == "https"
                && url.host_str() == Some("static.cloudflareinsights.com")
                && url.path() == "/beacon.min.js"
        {
            continue;
        }
        if url.origin() != page.origin() || !url.username().is_empty() || url.password().is_some() {
            return false;
        }
        if !sources.contains(&url) {
            sources.push(url);
        }
    }
    if sources.is_empty() {
        return true;
    }
    let Some((client, deadline)) = client else {
        return false;
    };
    all_presentation_scripts(
        sources
            .into_iter()
            .map(|url| presentation_script(client, url, deadline)),
    )
    .await
}

async fn all_presentation_scripts(
    checks: impl IntoIterator<Item = impl std::future::Future<Output = bool>>,
) -> bool {
    try_join_all(
        checks
            .into_iter()
            .map(|check| async move { check.await.then_some(()).ok_or(()) }),
    )
    .await
    .is_ok()
}

async fn presentation_script(client: &Client, url: Url, deadline: tokio::time::Instant) -> bool {
    let result = async {
        let request = client
            .get(url)
            .header(header::ACCEPT_ENCODING, "identity")
            .build()
            .ok()?;
        let response = client
            .execute(request, deadline, EarlyDataPolicy::Anonymous)
            .await
            .ok()?;
        presentation_response(response).await
    };
    result.await.unwrap_or(false)
}

async fn presentation_response(mut response: Response) -> Option<bool> {
    if !response.status().is_success()
        || response
            .content_length()
            .is_some_and(|size| size > MAX_SCRIPT as u64)
        || response
            .headers()
            .get(header::CONTENT_LENGTH)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse::<u64>().ok())
            .is_some_and(|size| size > MAX_SCRIPT as u64)
        || response
            .headers()
            .get(header::CONTENT_ENCODING)
            .is_some_and(|value| !value.as_bytes().eq_ignore_ascii_case(b"identity"))
    {
        return None;
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if chunk.len() > MAX_SCRIPT - bytes.len() {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    // A missing asset can be rewritten to the site HTML by an SPA router.
    let script = std::str::from_utf8(&bytes).ok()?.trim_start();
    Some(!script.starts_with('<') && !uses_network_or_hydration(script))
}

fn uses_network_or_hydration(script: &str) -> bool {
    // This is deliberately a conservative sniff. Ambiguous bundles go through
    // the existing browser path, which can observe requests indirectly.
    const SIGNALS: &[&str] = &[
        "fetch",
        "XMLHttpRequest",
        "WebSocket",
        "EventSource",
        "serviceWorker",
        "Worker",
        "import",
        "importScripts",
        "export",
        "axios",
        "ajax",
        "graphql",
        "/api/",
        "createElement('script",
        "createElement(\"script",
        "document.write",
        "innerHTML",
        "appendChild",
        "replaceChildren",
        "createRoot",
        "eval(",
        "new Function",
        "__next_f",
        "__APOLLO_STATE__",
        "__NUXT__",
        "__sveltekit",
        "hydrateRoot",
        "hydrate",
        "createSSRApp",
    ];
    MARKERS.iter().chain(SIGNALS).any(|marker| {
        memchr::memmem::find_iter(script.as_bytes(), marker.as_bytes()).any(|at| {
            // Only these common words need token precision. Framework prefixes
            // and loader aliases retain their conservative substring behavior.
            if !matches!(*marker, "fetch" | "import" | "export") {
                return true;
            }
            let identifier = |ch: char| {
                ch.is_alphanumeric() || matches!(ch, '_' | '$' | '\u{200c}' | '\u{200d}')
            };
            let start = at + marker.len();
            if script[..at].chars().next_back().is_some_and(identifier)
                || script[start..].chars().next().is_some_and(identifier)
            {
                return false;
            }
            if *marker == "fetch" {
                return true;
            }
            // Comment skipping must not repeatedly search an unbounded suffix.
            let mut end = (start + 128).min(script.len());
            while !script.is_char_boundary(end) {
                end -= 1;
            }
            let tail = &script[start..end];
            if *marker == "import" {
                return tokens(tail, &[".", "meta"]).is_none();
            }
            whitespace_comments(tail).is_none_or(|tail| {
                tail.starts_with(['*', '{']) || tail.is_empty() && end < script.len()
            })
        })
    })
}
fn response_cookies(response: &Response, url: &Url) -> Vec<BrowserCookie> {
    let mut cookies = Vec::new();
    for header in response.headers().get_all(header::SET_COOKIE) {
        let Ok(header) = header.to_str() else {
            continue;
        };
        let mut parts = header.split(';');
        let Some((name, value)) = parts.next().and_then(|p| p.split_once('=')) else {
            continue;
        };
        let mut domain = url.host_str().unwrap_or("");
        let mut path = url
            .path()
            .rsplit_once('/')
            .map_or("/", |(p, _)| if p.is_empty() { "/" } else { p });
        let mut secure = false;
        let mut max_age = None;
        let mut expiry = None;
        for part in parts {
            let (key, value) = part.trim().split_once('=').unwrap_or((part.trim(), ""));
            if key.eq_ignore_ascii_case("domain") {
                domain = value.trim().trim_start_matches('.');
            } else if key.eq_ignore_ascii_case("path") && value.starts_with('/') {
                path = value;
            } else if key.eq_ignore_ascii_case("secure") {
                secure = true;
            } else if key.eq_ignore_ascii_case("max-age") {
                max_age = value.parse::<i64>().ok();
            } else if key.eq_ignore_ascii_case("expires") {
                expiry = DateTime::parse_from_rfc2822(value)
                    .ok()
                    .map(|d| d.timestamp());
            }
        }
        let host = url.host_str().unwrap_or("");
        let applicable_domain = host.eq_ignore_ascii_case(domain)
            || (url.domain().is_some()
                && host.len() > domain.len()
                && host[host.len() - domain.len()..].eq_ignore_ascii_case(domain)
                && host.as_bytes()[host.len() - domain.len() - 1] == b'.');
        let applicable_path = url.path() == path
            || url
                .path()
                .strip_prefix(path)
                .is_some_and(|tail| path.ends_with('/') || tail.starts_with('/'));
        if domain.is_empty()
            || !applicable_domain
            || !applicable_path
            || (secure && url.scheme() != "https")
        {
            continue;
        }
        if let Some(age) = max_age {
            if age <= 0 {
                cookies.retain(|c: &BrowserCookie| c.name != name.trim());
                continue;
            }
            expiry = Some(
                Utc::now()
                    .timestamp()
                    .saturating_add(age)
                    .min(DateTime::<Utc>::MAX_UTC.timestamp()),
            );
        }
        if expiry.is_some_and(|at| at <= Utc::now().timestamp()) {
            cookies.retain(|c: &BrowserCookie| c.name != name.trim());
            continue;
        }
        cookies.push(BrowserCookie {
            name: name.trim().into(),
            value: value.trim().into(),
            domain: host.into(),
            expires: expiry.map_or(-1.0, |e| e as f64),
        });
    }
    cookies
}

/// Extract supported nonempty JSON objects/arrays from inline scripts, without
/// executing code or interpreting JavaScript object literals. HTML/state sizes
/// are bounded to 8 MiB/1 MiB. Strings, comments, templates, and external scripts
/// do not count as state. One value per marker is returned in document order.
pub fn extract_states(html: &str) -> Vec<EmbeddedState> {
    parse_html(html).states
}

struct Tag<'a> {
    name: &'a str,
    attrs: &'a str,
    closing: bool,
    end: usize,
}
fn space(b: u8) -> bool {
    matches!(b, b' ' | b'\n' | b'\r' | b'\t' | 0x0c)
}
fn tag(html: &str, start: usize) -> Option<Tag<'_>> {
    let bytes = html.as_bytes();
    let mut i = start + 1;
    let closing = bytes.get(i) == Some(&b'/');
    i += usize::from(closing);
    let name_start = i;
    if !bytes.get(i)?.is_ascii_alphabetic() {
        return None;
    }
    while bytes
        .get(i)
        .is_some_and(|b| !space(*b) && !matches!(b, b'>' | b'/'))
    {
        i += 1;
    }
    let name = &html[name_start..i];
    let attrs_start = i;
    let mut quote = 0;
    while let Some(&b) = bytes.get(i) {
        if quote != 0 {
            if b == quote {
                quote = 0;
            }
        } else if matches!(b, b'\'' | b'"') {
            quote = b;
        } else if b == b'>' {
            return Some(Tag {
                name,
                attrs: &html[attrs_start..i],
                closing,
                end: i + 1,
            });
        }
        i += 1;
    }
    None
}
fn attributes(mut attrs: &str) -> impl Iterator<Item = (&str, &str)> {
    std::iter::from_fn(move || {
        attrs = attrs.trim_start_matches(|c: char| c.is_ascii_whitespace() || c == '/');
        let end = attrs
            .find(|c: char| c.is_ascii_whitespace() || c == '=')
            .unwrap_or(attrs.len());
        if end == 0 {
            return None;
        }
        let name = &attrs[..end];
        attrs = attrs[end..].trim_start_matches(|c: char| c.is_ascii_whitespace());
        let mut value = "";
        if let Some(rest) = attrs.strip_prefix('=') {
            attrs = rest.trim_start_matches(|c: char| c.is_ascii_whitespace());
            if let Some(quote @ (b'\'' | b'"')) = attrs.as_bytes().first() {
                let end = memchr(*quote, &attrs.as_bytes()[1..])? + 1;
                value = &attrs[1..end];
                attrs = &attrs[end + 1..];
            } else {
                let end = attrs
                    .find(|c: char| c.is_ascii_whitespace())
                    .unwrap_or(attrs.len());
                value = &attrs[..end];
                attrs = &attrs[end..];
            }
        }
        Some((name, value))
    })
}
fn attribute<'a>(attrs: &'a str, wanted: &str) -> Option<&'a str> {
    attributes(attrs).find_map(|(name, value)| name.eq_ignore_ascii_case(wanted).then_some(value))
}
fn raw_end(html: &str, mut from: usize, name: &str) -> Option<usize> {
    while let Some(offset) = memchr(b'<', &html.as_bytes()[from..]) {
        let at = from + offset;
        let rest = &html.as_bytes()[at + 1..];
        if rest.first() == Some(&b'/')
            && rest
                .get(1..1 + name.len())
                .is_some_and(|s| s.eq_ignore_ascii_case(name.as_bytes()))
            && rest
                .get(1 + name.len())
                .is_some_and(|b| space(*b) || matches!(b, b'>' | b'/'))
        {
            return Some(at);
        }
        from = at + 1;
    }
    None
}
#[derive(Default)]
struct PageScan<'a> {
    states: Vec<EmbeddedState>,
    title: Option<String>,
    scripts: Vec<&'a str>,
    base: Option<&'a str>,
    needs_browser: bool,
}

fn parse_html(html: &str) -> PageScan<'_> {
    let mut page = PageScan::default();
    if html.len() > MAX_HTML {
        page.needs_browser = true;
        return page;
    }
    let mut cursor = 0;
    let mut templates = 0usize;
    let mut hydration = Hydration::new();
    while let Some(offset) = memchr(b'<', &html.as_bytes()[cursor..]) {
        let at = cursor + offset;
        if html[at..].starts_with("<!--") {
            let Some(end) = html[at + 4..].find("-->") else {
                break;
            };
            cursor = at + 4 + end + 3;
            continue;
        }
        let Some(tag) = tag(html, at) else {
            // An unterminated real tag consumes the remaining input. Rescanning
            // each '<' in it could otherwise make malformed HTML quadratic.
            let first = html.as_bytes().get(at + 1).copied();
            if first.is_some_and(|b| b.is_ascii_alphabetic() || b == b'/') {
                break;
            }
            if first == Some(b'!') || first == Some(b'?') {
                let Some(end) = memchr(b'>', &html.as_bytes()[at + 1..]) else {
                    break;
                };
                cursor = at + 1 + end + 1;
                continue;
            }
            cursor = at + 1;
            continue;
        };
        cursor = tag.end;
        if tag.name.eq_ignore_ascii_case("template") {
            if tag.closing {
                templates = templates.saturating_sub(1);
            } else {
                templates += 1;
            }
        }
        if tag.closing {
            continue;
        }
        if templates == 0 {
            if tag.name.eq_ignore_ascii_case("base") && page.base.is_none() {
                page.base = attribute(tag.attrs, "href");
            }
            // Search forms need live observation before synthesis can compile
            // their executable query parameters.
            page.needs_browser |= tag.name.eq_ignore_ascii_case("iframe")
                || (tag.name.eq_ignore_ascii_case("form")
                    && attribute(tag.attrs, "action")
                        .is_some_and(|action| !action.trim().is_empty())
                    && attribute(tag.attrs, "method")
                        .is_none_or(|method| method.eq_ignore_ascii_case("get")))
                || (tag.name.eq_ignore_ascii_case("input")
                    && attribute(tag.attrs, "type")
                        .is_some_and(|kind| kind.eq_ignore_ascii_case("search")))
                || attributes(tag.attrs).any(|(name, value)| {
                    ["data-reactroot", "data-server-rendered", "ng-version"]
                        .iter()
                        .any(|attr| name.eq_ignore_ascii_case(attr))
                        || name
                            .as_bytes()
                            .get(..2)
                            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"on"))
                            && name.len() > 2
                            && !value.trim().is_empty()
                        || (tag.name.eq_ignore_ascii_case("meta")
                            && name.eq_ignore_ascii_case("http-equiv")
                            && value.eq_ignore_ascii_case("refresh"))
                });
        }
        if tag.name.eq_ignore_ascii_case("plaintext") {
            break;
        }
        let raw = [
            "script", "style", "textarea", "title", "xmp", "iframe", "noembed", "noframes",
            "noscript",
        ]
        .iter()
        .any(|name| tag.name.eq_ignore_ascii_case(name));
        if !raw {
            continue;
        }
        let Some(end) = raw_end(html, cursor, tag.name) else {
            page.needs_browser |= tag.name.eq_ignore_ascii_case("script");
            break;
        };
        let text = &html[cursor..end];
        cursor = end;
        if templates > 0 {
            continue;
        }
        if tag.name.eq_ignore_ascii_case("title") && page.title.is_none() {
            let value = entities(text.trim());
            if !value.is_empty() {
                page.title = Some(value.into_owned());
            }
        }
        if !tag.name.eq_ignore_ascii_case("script") {
            continue;
        }
        let source = attribute(tag.attrs, "src");
        let kind = attribute(tag.attrs, "type").unwrap_or("").trim();
        let classic = [
            "",
            "text/javascript",
            "application/javascript",
            "text/ecmascript",
            "application/ecmascript",
        ]
        .iter()
        .any(|s| s.eq_ignore_ascii_case(kind.split(';').next().unwrap_or("")));
        let module = kind.eq_ignore_ascii_case("module");
        if let Some(marker) =
            attribute(tag.attrs, "id").and_then(|id| MARKERS.iter().find(|m| **m == id))
        {
            let accepted = source.is_none()
                && text.len() <= MAX_STATE
                && serde_json::from_str(text.trim_start_matches('\u{feff}'))
                    .is_ok_and(|value| hydration.record(marker, &[], value, text.len()));
            page.needs_browser |= !accepted;
        } else if let Some(source) = source {
            if (classic || module) && !page.needs_browser {
                if page.scripts.len() == MAX_SCRIPTS || source.trim().is_empty() {
                    page.needs_browser = true;
                } else {
                    page.scripts.push(source);
                }
            }
        } else if classic || module {
            page.needs_browser |= assignments(text, &mut hydration);
        }
    }
    page.needs_browser |= hydration.states.iter().any(|state| !nonempty(&state.value))
        || hydration.next_seen
            && !hydration
                .states
                .iter()
                .any(|state| state.marker == "__next_f");
    page.states = hydration
        .states
        .into_iter()
        .filter(|state| nonempty(&state.value))
        .collect();
    page
}

fn nonempty(value: &Value) -> bool {
    matches!(value, Value::Object(v) if !v.is_empty())
        || matches!(value, Value::Array(v) if !v.is_empty())
}

struct Hydration {
    states: Vec<EmbeddedState>,
    remaining: [usize; MARKERS.len()],
    updates: usize,
    next_seen: bool,
    initialized: [bool; MARKERS.len()],
}
impl Hydration {
    fn new() -> Self {
        Self {
            states: Vec::new(),
            remaining: [MAX_STATE; MARKERS.len()],
            updates: 0,
            next_seen: false,
            initialized: [false; MARKERS.len()],
        }
    }
    fn apply(&mut self, update: Assignment<'_>, bytes: usize) -> bool {
        let root = update.global
            && update.path.is_empty()
            && matches!(update.marker, "__remixContext" | "__reactRouterContext");
        let accepted = self.record(update.marker, &update.path, update.value, bytes);
        if accepted
            && root
            && let Some(index) = MARKERS.iter().position(|marker| *marker == update.marker)
        {
            self.initialized[index] = true;
        }
        accepted
    }
    fn record(&mut self, marker: &'static str, path: &[&str], value: Value, bytes: usize) -> bool {
        let Some(index) = MARKERS.iter().position(|name| *name == marker) else {
            return false;
        };
        if let Some(root) = marker.strip_suffix(".stream")
            && !MARKERS
                .iter()
                .position(|name| *name == root)
                .is_some_and(|root| self.initialized[root])
        {
            return false;
        }
        if !path.is_empty() && !self.initialized[index] {
            return false;
        }
        let Some(remaining) = self.remaining[index].checked_sub(bytes) else {
            return false;
        };
        if self.updates >= 256 {
            return false;
        }
        self.updates += 1;
        self.remaining[index] = remaining;
        if marker == "__next_f" || marker.ends_with(".stream") {
            self.next_seen |= marker == "__next_f";
            let Value::Array(mut payloads) = value else {
                return false;
            };
            if payloads.is_empty() {
                return true;
            }
            if let Some(chunks) = self
                .states
                .iter_mut()
                .find(|state| state.marker == marker)
                .and_then(|state| state.value.as_array_mut())
            {
                chunks.append(&mut payloads);
            } else {
                self.states.push(EmbeddedState {
                    marker,
                    value: Value::Array(payloads),
                });
            }
            return true;
        }
        if path.is_empty() {
            if !nonempty(&value)
                && !(matches!(marker, "__remixContext" | "__reactRouterContext")
                    && value.is_object())
            {
                return false;
            }
            if self.states.iter().any(|state| state.marker == marker) {
                return false;
            }
            let value = if marker == "__NUXT_DATA__" {
                nuxt_payload(&value).unwrap_or(value)
            } else {
                value
            };
            self.states.push(EmbeddedState { marker, value });
            return true;
        }
        let Some(position) = self.states.iter().position(|state| state.marker == marker) else {
            return false;
        };
        let mut target = &mut self.states[position].value;
        for key in &path[..path.len() - 1] {
            let Some(object) = target.as_object_mut() else {
                return false;
            };
            let Some(parent) = object.get_mut(*key) else {
                return false;
            };
            target = parent;
        }
        let Some(object) = target.as_object_mut() else {
            return false;
        };
        object.insert(path[path.len() - 1].to_string(), value);
        true
    }
}

fn nuxt_payload(value: &Value) -> Option<Value> {
    fn string_bytes(text: &str) -> usize {
        text.chars()
            .map(|ch| match ch {
                '"' | '\\' => 2,
                ch if ch.is_control() => 6,
                ch => ch.len_utf8(),
            })
            .sum::<usize>()
            + 2
    }
    fn resolve(
        table: &[Value],
        index: usize,
        path: &mut Vec<usize>,
        budget: &mut usize,
    ) -> Option<Value> {
        if path.len() >= 32 || path.contains(&index) {
            return None;
        }
        *budget = budget.checked_sub(8)?;
        let value = table.get(index)?;
        path.push(index);
        let mut reference = |value: &Value, budget: &mut usize| {
            resolve(table, usize::try_from(value.as_u64()?).ok()?, path, budget)
        };
        let decoded = match value {
            Value::Object(object) => {
                let mut result = serde_json::Map::new();
                for (key, value) in object {
                    *budget = budget.checked_sub(string_bytes(key) + 2)?;
                    result.insert(key.clone(), reference(value, budget)?);
                }
                Value::Object(result)
            }
            Value::Array(values) => {
                if values.len() == 2
                    && values[0].as_str().is_some_and(|tag| {
                        matches!(tag, "Reactive" | "ShallowReactive" | "Ref" | "ShallowRef")
                    })
                {
                    reference(&values[1], budget)?
                } else {
                    Value::Array(
                        values
                            .iter()
                            .map(|value| reference(value, budget))
                            .collect::<Option<_>>()?,
                    )
                }
            }
            Value::String(text) => {
                *budget = budget.checked_sub(string_bytes(text))?;
                value.clone()
            }
            _ => {
                *budget = budget.checked_sub(value.to_string().len())?;
                value.clone()
            }
        };
        path.pop();
        Some(decoded)
    }
    let table = value.as_array()?;
    if !matches!(table.first()?, Value::Object(_) | Value::Array(_)) {
        return None;
    }
    let mut budget = MAX_STATE;
    resolve(table, 0, &mut Vec::new(), &mut budget)
}

fn entities(text: &str) -> Cow<'_, str> {
    if !text.contains('&') {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let decoded = rest.as_bytes()[..rest.len().min(13)]
            .iter()
            .position(|b| *b == b';')
            .and_then(|end| {
                let name = &rest[1..end];
                let c = match name {
                    "amp" => '&',
                    "lt" => '<',
                    "gt" => '>',
                    "quot" => '"',
                    "apos" | "#39" => '\'',
                    "nbsp" => '\u{a0}',
                    _ => {
                        let digits = name.strip_prefix("#x").or_else(|| name.strip_prefix("#X"));
                        let n = if let Some(digits) = digits {
                            u32::from_str_radix(digits, 16).ok()?
                        } else {
                            name.strip_prefix('#')?.parse().ok()?
                        };
                        char::from_u32(n)?
                    }
                };
                Some((end + 1, c))
            });
        if let Some((len, c)) = decoded {
            out.push(c);
            rest = &rest[len..];
        } else {
            out.push('&');
            rest = &rest[1..];
        }
    }
    out.push_str(rest);
    Cow::Owned(out)
}
fn whitespace_comments(mut s: &str) -> Option<&str> {
    loop {
        // ECMAScript WhiteSpace + LineTerminator (ECMA-262 12.2/12.3).
        // Rust's Unicode White_Space excludes BOM and includes NEL, so its
        // trim_start is not the JavaScript lexical contract.
        s = s.trim_start_matches(|ch| {
            matches!(
                ch,
                '\t' | '\u{000b}' | '\u{000c}' | ' ' | '\u{00a0}' | '\u{1680}' | '\u{2000}'
                    ..='\u{200a}'
                        | '\u{202f}'
                        | '\u{205f}'
                        | '\u{3000}'
                        | '\u{feff}'
                        | '\n'
                        | '\r'
                        | '\u{2028}'
                        | '\u{2029}'
            )
        });
        if let Some(rest) = s
            .strip_prefix("//")
            .or_else(|| s.strip_prefix("<!--"))
            .or_else(|| s.strip_prefix("-->"))
        {
            s = rest
                .split_once(['\n', '\r', '\u{2028}', '\u{2029}'])
                .map_or("", |(_, rest)| rest);
        } else if let Some(rest) = s.strip_prefix("/*") {
            s = rest.split_once("*/")?.1;
        } else {
            return Some(s);
        }
    }
}
fn identifier(s: &str) -> (&str, &str) {
    let end = s
        .find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$'))
        .unwrap_or(s.len());
    (&s[..end], &s[end..])
}
struct Assignment<'a> {
    marker: &'static str,
    global: bool,
    path: Vec<&'a str>,
    value: Value,
    rest: &'a str,
}
fn json_prefix(input: &str) -> Option<(Value, &str)> {
    let bytes = input.as_bytes();
    let mut stream = serde_json::Deserializer::from_slice(&bytes[..bytes.len().min(MAX_STATE)])
        .into_iter::<Value>();
    let value = stream.next()?.ok()?;
    Some((value, &input[stream.byte_offset()..]))
}
fn assignment(s: &str) -> Option<Assignment<'_>> {
    let (mut name, mut rest) = identifier(s);
    let declaration = matches!(name, "var" | "let" | "const");
    if declaration {
        (name, rest) = identifier(whitespace_comments(rest)?);
    }
    let global = matches!(name, "window" | "self" | "globalThis");
    if global {
        if declaration {
            return None;
        }
        rest = whitespace_comments(rest)?.strip_prefix('.')?;
        (name, rest) = identifier(whitespace_comments(rest)?);
    }
    let marker = *MARKERS.iter().find(|m| **m == name && **m != "__next_f")?;
    let mut path = Vec::new();
    rest = whitespace_comments(rest)?;
    while let Some(tail) = rest.strip_prefix('.') {
        if !global
            || !matches!(marker, "__remixContext" | "__reactRouterContext")
            || path.len() >= 8
        {
            return None;
        }
        let (key, tail) = identifier(whitespace_comments(tail)?);
        if key.is_empty() || matches!(key, "__proto__" | "constructor" | "prototype") {
            return None;
        }
        path.push(key);
        rest = whitespace_comments(tail)?;
    }
    rest = whitespace_comments(rest.strip_prefix('=')?)?;
    let encoded = rest.strip_prefix("JSON.parse");
    let input = if let Some(encoded) = encoded {
        whitespace_comments(whitespace_comments(encoded)?.strip_prefix('(')?)?
    } else {
        rest
    };
    let (value, tail) = json_prefix(input)?;
    rest = whitespace_comments(tail)?;
    let value = if encoded.is_some() {
        rest = whitespace_comments(rest.strip_prefix(')')?)?;
        serde_json::from_str(value.as_str()?).ok()?
    } else {
        value
    };
    if !rest.is_empty() && !rest.starts_with(';') {
        return None;
    }
    Some(Assignment {
        marker,
        global,
        path,
        value,
        rest,
    })
}
fn tokens<'a>(mut script: &'a str, tokens: &[&str]) -> Option<&'a str> {
    for token in tokens {
        script = whitespace_comments(script)?.strip_prefix(token)?;
    }
    whitespace_comments(script)
}
fn next_push(script: &str) -> Option<Assignment<'_>> {
    let mut input = None;
    for global in ["self", "window", "globalThis"] {
        input = tokens(script, &[global, ".", "__next_f", ".", "push", "("]).or_else(|| {
            tokens(
                script,
                &[
                    "(", global, ".", "__next_f", "=", global, ".", "__next_f", "||", "[", "]",
                    ")", ".", "push", "(",
                ],
            )
        });
        if input.is_some() {
            break;
        }
    }
    let (chunk, rest) = json_prefix(input?)?;
    let rest = whitespace_comments(whitespace_comments(rest)?.strip_prefix(')')?)?;
    if !rest.is_empty() && !rest.starts_with(';') {
        return None;
    }
    let values = chunk.as_array()?;
    let value = match (values.first()?.as_u64()?, values.len()) {
        (0, 1) => Value::Array(Vec::new()),
        (1, 2) => {
            let text = values[1].as_str()?;
            if text.trim().is_empty() {
                return None;
            }
            // Preserve non-JSON flight records verbatim, including chunk boundaries.
            Value::Array(vec![
                serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.to_owned())),
            ])
        }
        _ => return None,
    };
    Some(Assignment {
        marker: "__next_f",
        global: false,
        path: Vec::new(),
        value,
        rest,
    })
}
fn router_stream(script: &str) -> Option<Assignment<'_>> {
    for (root, marker) in [
        ("__remixContext", "__remixContext.stream"),
        ("__reactRouterContext", "__reactRouterContext.stream"),
    ] {
        for global in ["window", "self", "globalThis"] {
            let Some(input) = tokens(
                script,
                &[
                    global,
                    ".",
                    root,
                    ".",
                    "streamController",
                    ".",
                    "enqueue",
                    "(",
                ],
            ) else {
                continue;
            };
            let (value, rest) = json_prefix(input)?;
            let rest = whitespace_comments(whitespace_comments(rest)?.strip_prefix(')')?)?;
            if !rest.is_empty() && !rest.starts_with(';') {
                return None;
            }
            let text = value.as_str()?;
            if text.trim().is_empty() {
                return None;
            }
            let value =
                serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.to_owned()));
            return Some(Assignment {
                marker,
                global: false,
                path: Vec::new(),
                value: Value::Array(vec![value]),
                rest,
            });
        }
    }
    None
}
fn state_statement(script: &str) -> Option<Assignment<'_>> {
    assignment(script)
        .or_else(|| next_push(script))
        .or_else(|| router_stream(script))
}
fn quoted_len(script: &str) -> Option<usize> {
    let quote = *script.as_bytes().first()?;
    let mut end = 1;
    while let Some(&byte) = script.as_bytes().get(end) {
        match byte {
            b'\\' => end += 2,
            byte if byte == quote => return Some(end + 1),
            b'\n' | b'\r' => return None,
            _ => end += 1,
        }
    }
    None
}
// Validate delimiters before extracting anything, including from an IIFE. Never
// reinterpret strings, regular expressions, templates, or incomplete wrappers.
fn balanced_js(script: &str, prefix: bool) -> Option<usize> {
    let mut stack = Vec::new();
    let mut cursor = 0;
    while cursor < script.len() {
        let rest = whitespace_comments(&script[cursor..])?;
        cursor = script.len() - rest.len();
        let Some(&byte) = rest.as_bytes().first() else {
            break;
        };
        match byte {
            b'\'' | b'"' => {
                cursor += quoted_len(rest)?;
                continue;
            }
            b'`' | b'/' => return None,
            b'{' | b'(' | b'[' => {
                if stack.len() == 128 {
                    return None;
                }
                stack.push(byte);
            }
            b'}' | b')' | b']' => {
                if stack.pop()?
                    != match byte {
                        b'}' => b'{',
                        b')' => b'(',
                        _ => b'[',
                    }
                {
                    return None;
                }
                if prefix && stack.is_empty() {
                    return Some(cursor + 1);
                }
            }
            _ => {}
        }
        cursor += rest.chars().next()?.len_utf8();
    }
    stack.is_empty().then_some(cursor)
}
fn iife(script: &str) -> Option<(&str, &str)> {
    let start = tokens(script, &["("])?;
    let body = if let Some(rest) = tokens(start, &["function", "(", ")"]) {
        rest
    } else {
        tokens(start, &["(", ")", "=>"])?
    };
    if !body.starts_with('{') {
        return None;
    }
    let end = balanced_js(body, true)?;
    let rest = tokens(&body[end..], &[")", "(", ")"])
        .or_else(|| tokens(&body[end..], &["(", ")", ")"]))?;
    if !rest.is_empty() && !rest.starts_with(';') {
        return None;
    }
    Some((&body[1..end - 1], rest))
}
fn pure_assignments(mut body: &str) -> Option<Vec<(Assignment<'_>, usize)>> {
    let mut updates = Vec::new();
    loop {
        body = whitespace_comments(body)?.trim_start_matches(';');
        body = whitespace_comments(body)?;
        if body.is_empty() {
            return Some(updates);
        }
        if updates.len() == 256 {
            return None;
        }
        let update = state_statement(body)?;
        let cost = body.len() - update.rest.len();
        body = update.rest;
        updates.push((update, cost));
    }
}
fn assignments(mut script: &str, hydration: &mut Hydration) -> bool {
    if !MARKERS
        .iter()
        .any(|marker| memchr::memmem::find(script.as_bytes(), marker.as_bytes()).is_some())
    {
        return uses_network_or_hydration(script);
    }
    if balanced_js(script, false).is_none() {
        return true;
    }
    let mut unchecked = script;
    let mut needs_browser = false;
    let mut depth = 0usize;
    let mut statement_start = true;
    while let Some(s) = whitespace_comments(script).filter(|s| !s.is_empty()) {
        script = s;
        if statement_start && depth == 0 {
            let updates = state_statement(script)
                .map(|update| {
                    let rest = update.rest;
                    let cost = script.len() - rest.len();
                    (vec![(update, cost)], rest)
                })
                .or_else(|| {
                    let (body, rest) = iife(script)?;
                    Some((pure_assignments(body)?, rest))
                });
            if let Some((updates, rest)) = updates {
                needs_browser |=
                    uses_network_or_hydration(&unchecked[..unchecked.len() - script.len()]);
                for (update, cost) in updates {
                    needs_browser |= !hydration.apply(update, cost);
                }
                script = rest;
                unchecked = rest;
                continue;
            }
        }
        statement_start = false;
        let byte = script.as_bytes()[0];
        if matches!(byte, b'\'' | b'"') {
            let Some(end) = quoted_len(script) else {
                return true;
            };
            script = &script[end..];
            continue;
        }
        if matches!(byte, b'`' | b'/') {
            break;
        }
        match byte {
            b'{' | b'(' | b'[' => depth += 1,
            b'}' | b')' | b']' => depth = depth.saturating_sub(1),
            b';' if depth == 0 => statement_start = true,
            _ => {}
        }
        let mut chars = script.chars();
        chars.next();
        script = chars.as_str();
    }
    needs_browser || uses_network_or_hydration(unchecked)
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::ResponseBuilderExt;
    use serde_json::json;

    #[tokio::test]
    async fn shared_workers_and_generated_framework_globals_still_require_chromium() {
        for script in [
            "new SharedWorker('/worker.js');",
            "window.__sveltekit_abc123={base:''};",
            "importScripts('/worker.js');",
        ] {
            assert!(uses_network_or_hydration(script), "{script}");
            assert!(
                from_response(response(format!("<script type='module'>{script}</script>")))
                    .await
                    .is_none(),
                "{script}"
            );
        }
    }

    #[tokio::test]
    async fn long_export_prefixes_cannot_hide_module_dependencies() {
        for padding in [" ".repeat(256), "\n".repeat(256), "\u{2000}".repeat(256)] {
            for exported in ["*", "{ boot }"] {
                let script = format!("export{padding}{exported} from '/application.js';");
                assert!(uses_network_or_hydration(&script), "{script}");
                assert!(
                    from_response(response(format!("<script type='module'>{script}</script>")))
                        .await
                        .is_none()
                );
            }
        }
    }

    #[test]
    fn signal_lookahead_never_scans_an_unbounded_comment_suffix() {
        let script = format!("/*{}*/", "export /*".repeat(4096));
        assert!(
            uses_network_or_hydration(&script),
            "ambiguous lookahead must fail closed within a bounded window"
        );
    }

    #[tokio::test]
    async fn nested_context_writes_require_initialized_global_objects() {
        for script in [
            r#"window.__remixContext.state={"forged":true};"#,
            r#"window.__remixContext={};window.__remixContext.state.loaderData={"forged":true};"#,
            r#"const __remixContext={};window.__remixContext.state={"forged":true};"#,
        ] {
            let html = format!("<script>{script}</script>");
            assert!(from_response(response(html)).await.is_none(), "{script}");
        }
        let html = r#"<script id='__reactRouterContext'>{"data":1}</script><script>window.__reactRouterContext.state={"forged":true};</script>"#;
        assert!(from_response(response(html)).await.is_none());
        assert!(
            extract_states(r#"<script>window.__remixContext.state={"forged":true};</script>"#)
                .is_empty()
        );
    }

    #[test]
    fn router_streams_collect_only_literal_chunks_after_global_initialization() {
        for marker in ["__remixContext", "__reactRouterContext"] {
            let html = format!(
                r#"<script>window.{marker}={{"state":{{}}}};</script>
                <script>window.{marker}.streamController.enqueue("{{\"items\":[1,2]}}");</script>
                <script>window.{marker}.streamController.enqueue("tail");</script>"#
            );
            let states = extract_states(&html);
            assert_eq!(states.len(), 2, "{marker}");
            assert_eq!(states[0].value, json!({"state":{}}));
            assert_eq!(states[1].marker, format!("{marker}.stream"));
            assert_eq!(states[1].value, json!([{"items":[1,2]}, "tail"]));
            for fragment in [
                format!(r#"window.{marker}.streamController.enqueue("forged");"#),
                format!(
                    r#"window.{marker}={{}};/* window.{marker}.streamController.enqueue("forged"); */"#
                ),
                format!(
                    r#"window.{marker}={{}};function unused(){{window.{marker}.streamController.enqueue("forged");}}"#
                ),
                format!(
                    r#"window.{marker}={{}};window.{marker}.streamController.enqueue(fetch('/data'));"#
                ),
                format!(
                    r#"window.{marker}={{}};window.{marker}.streamController.enqueue("forged") || fallback;"#
                ),
            ] {
                let states = extract_states(&format!("<script>{fragment}</script>"));
                assert!(
                    states
                        .iter()
                        .all(|state| !state.marker.ends_with(".stream")),
                    "{fragment}"
                );
            }
        }
    }

    #[tokio::test]
    async fn module_assets_are_inspected_with_the_same_security_limits_as_classic_scripts() {
        let html = r#"<script type="module" src="/enhance.js"></script><h1>Docs</h1>"#;
        let page = parse_html(html);
        assert!(!page.needs_browser);
        assert_eq!(page.scripts, ["/enhance.js"]);
        for script in [
            "document.body.classList.add('ready');",
            "export const imported = true;",
            "const url = import.meta.url;",
            "const prefetch = false;",
            "navigator.sendBeacon('/analytics', 'visit');",
        ] {
            assert_eq!(
                presentation_response(response(script)).await,
                Some(true),
                "{script}"
            );
        }
        for script in [
            "fetch('/data')",
            "new XMLHttpRequest()",
            "new WebSocket('/live')",
            "import '/app.js';",
            "import('/app.js');",
            "export * from '/app.js';",
            "export { start } from '/app.js';",
            "ReactDOM.hydrate(app, root);",
            "window.__reactRouterContext = {};",
            "<html>SPA fallback</html>",
        ] {
            assert_eq!(
                presentation_response(response(script)).await,
                Some(false),
                "{script}"
            );
        }
        for encoding in ["gzip", "br", "zstd"] {
            let mut reply = response("document.body.classList.add('ready');");
            reply
                .headers_mut()
                .insert(header::CONTENT_ENCODING, encoding.parse().unwrap());
            assert_eq!(presentation_response(reply).await, None);
        }
        assert_eq!(
            presentation_response(response("x".repeat(MAX_SCRIPT + 1))).await,
            None
        );
        let mut oversized = response("ready=true;");
        oversized.headers_mut().insert(
            header::CONTENT_LENGTH,
            (MAX_SCRIPT + 1).to_string().parse().unwrap(),
        );
        assert_eq!(presentation_response(oversized).await, None);
        for kind in ["", " type='module'"] {
            let scripts = (0..MAX_SCRIPTS)
                .map(|i| format!("<script{kind} src='/{i}.js'></script>"))
                .collect::<String>();
            assert!(!parse_html(&scripts).needs_browser);
            assert_eq!(parse_html(&scripts).scripts.len(), MAX_SCRIPTS);
            assert!(
                parse_html(&format!(
                    "{scripts}<script{kind} src='/overflow.js'></script>"
                ))
                .needs_browser
            );
        }
    }

    #[test]
    fn inactive_router_and_next_scripts_never_produce_state_or_fetches() {
        for script in [
            r#"<script>window.__reactRouterContext={"bad":true};</script>"#,
            r#"<script>(()=>{window.__remixContext.state={"bad":true};})();</script>"#,
            r#"<script>self.__next_f.push([1,"forged"]);</script>"#,
            r#"<script type="module" src="/application.js"></script>"#,
        ] {
            for html in [
                format!("<!-- {script} -->"),
                format!("<template><template>{script}</template></template>"),
                format!("<textarea>{script}</textarea>"),
            ] {
                let page = parse_html(&html);
                assert!(page.states.is_empty(), "{html}");
                assert!(page.scripts.is_empty(), "{html}");
                assert!(!page.needs_browser, "{html}");
            }
        }
    }

    #[test]
    fn nuxt_reference_expansion_is_bounded_by_depth_and_output_bytes() {
        let mut chain = (0..40).map(|i| json!({"next": i + 1})).collect::<Vec<_>>();
        chain.push(json!("end"));
        let mut expanding = (0..16)
            .map(|i| json!({"a":i+1,"b":i+1,"c":i+1,"d":i+1}))
            .collect::<Vec<_>>();
        expanding.push(json!("value"));
        for table in [Value::Array(chain), Value::Array(expanding)] {
            assert!(nuxt_payload(&table).is_none());
            let states = extract_states(&format!("<script id='__NUXT_DATA__'>{table}</script>"));
            assert_eq!(states[0].value, table);
        }
    }

    #[test]
    fn streamed_payloads_and_nested_updates_share_finite_state_budgets() {
        let mut hydration = Hydration::new();
        assert!(hydration.record("__next_f", &[], json!(["first"]), MAX_STATE));
        assert!(!hydration.record("__next_f", &[], json!(["overflow"]), 1));
        assert_eq!(hydration.states[0].value, json!(["first"]));
        let mut hydration = Hydration::new();
        assert!(!assignments("window.__remixContext={};", &mut hydration));
        for _ in 0..255 {
            assert!(hydration.record("__remixContext", &["state"], json!({"ok":true}), 1));
        }
        assert!(!hydration.record("__remixContext", &["state"], json!({"overflow":true}), 1));
        let large = serde_json::to_string(&"x".repeat(MAX_STATE)).unwrap();
        assert!(
            extract_states(&format!(
                "<script>self.__next_f.push([1,{large}]);</script>"
            ))
            .is_empty()
        );
        assert!(
            extract_states(&format!(
                "<script>(()=>{{window.__remixContext.state={{\"large\":{large}}};}})();</script>"
            ))
            .is_empty()
        );
    }

    #[tokio::test]
    async fn complete_hydration_projections_do_not_require_script_execution() {
        for html in [
            r#"<script>(()=>{window.__reactRouterContext={"state":{"loaderData":{"items":[1]}}};})();</script>"#,
            r#"<script>(function(){window.__remixContext={};window.__remixContext.state={"loaderData":{"items":[1]}};})();</script>"#,
            r#"<script>(self.__next_f=self.__next_f||[]).push([0]);</script><script>self.__next_f.push([1,"{\"items\":[1]}"]);</script>"#,
        ] {
            let output = from_response(response(html)).await.unwrap();
            assert_eq!(output.frames.len(), 1, "{html}");
            assert!(output.frames[0].is_ssr_projection());
        }
        for html in [
            r#"<script>(self.__next_f=self.__next_f||[]).push([0]);</script>"#,
            r#"<script>window.__remixContext={};</script>"#,
            r#"<script>window.__remixContext.state={"items":[1]};fetch('/extra');</script>"#,
        ] {
            assert!(from_response(response(html)).await.is_none(), "{html}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_asset_cancels_other_checks_without_spending_the_deadline() {
        let started = tokio::time::Instant::now();
        let checks = [false, true].into_iter().map(|slow| async move {
            if slow {
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            slow
        });
        assert!(!all_presentation_scripts(checks).await);
        assert!(
            started.elapsed() < Duration::from_millis(100),
            "asset miss took {:?}",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn inline_modules_use_ssr_but_native_search_forms_require_observation() {
        for html in [
            r#"<script type="module">document.body.classList.add('ready');</script>"#,
            r#"<script type="module">const imported = true; const prefetch = false;</script>"#,
            r#"<link rel="modulepreload" href="/ui.js"><script type="module">export const ready = true;</script>"#,
        ] {
            assert!(from_response(response(html)).await.is_some(), "{html}");
        }
        for html in [
            r#"<h1>Docs</h1><form action="/search"><input type="search" name="q"></form>"#,
            r#"<form action="/search" onsubmit="loadResults()"><input type="search"></form>"#,
            r#"<script type="module">fetch('/results')</script>"#,
            r#"<script type="module">import '/application.js';</script>"#,
            r#"<main data-reactroot></main>"#,
            r#"<script>hydrateRoot(document.body, app)</script>"#,
        ] {
            assert!(from_response(response(html)).await.is_none(), "{html}");
        }
    }

    #[test]
    fn router_iifes_and_nested_context_assignments_are_extracted() {
        for (marker, script) in [
            (
                "__reactRouterContext",
                r#"window.__reactRouterContext={"state":{"loaderData":{"items":[1,2]}}};"#,
            ),
            (
                "__reactRouterContext",
                r#"(()=>{window.__reactRouterContext={"state":{"loaderData":{"items":[1,2]}}};})();"#,
            ),
            (
                "__remixContext",
                r#"(function(){window.__remixContext={};window.__remixContext.state={"loaderData":{"items":[1,2]}};})();"#,
            ),
            (
                "__remixContext",
                r#"window.__remixContext={"url":"/docs","state":{}};window.__remixContext.state.loaderData={"items":[1,2]};"#,
            ),
        ] {
            let states = extract_states(&format!("<script>{script}</script>"));
            assert_eq!(states.len(), 1, "{script}");
            assert_eq!(states[0].marker, marker);
            assert_eq!(
                states[0].value["state"]["loaderData"]["items"],
                json!([1, 2])
            );
        }
    }

    #[test]
    fn wrapped_router_assignments_cannot_forge_active_state() {
        for script in [
            r#"function unused(){window.__reactRouterContext={"bad":true};}"#,
            r#"(()=>{return;window.__remixContext={"bad":true};})();"#,
            r#"(()=>{window.__remixContext={"bad":true};})"#,
            r#"(()=>{window.__remixContext={"bad":true};})();broken("#,
            r#"(()=>{window.__remixContext={"bad":true};])();"#,
            r#"/* (()=>{window.__remixContext={"bad":true};})(); */"#,
            r#"const text="(()=>{window.__reactRouterContext={\"bad\":true};})();";"#,
            r#"window.\u005f_remixContext={"bad":true};"#,
            r#"window.__remixContext.state={"bad":true} || fallback;"#,
            r#"window.__remixContext.__proto__.bad={"bad":true};"#,
        ] {
            assert!(
                extract_states(&format!("<script>{script}</script>")).is_empty(),
                "{script}"
            );
        }
    }

    #[test]
    fn next_f_preserves_flight_record_boundaries_and_json_null() {
        let html = r#"<script>self.__next_f.push([1,"0:{\"items\":["]);</script>
            <script>self.__next_f.push([1,"1,2]}\n"]);</script>
            <script>self.__next_f.push([1,"null"]);</script>"#;
        let states = extract_states(html);
        assert_eq!(states.len(), 1);
        assert_eq!(states[0].value, json!(["0:{\"items\":[", "1,2]}\n", null]));
    }

    #[tokio::test]
    async fn script_sources_cannot_cross_origins_or_introduce_credentials() {
        let page = Url::parse("https://example.com/docs").unwrap();
        for (base, source) in [
            (None, "https://evil.test/ui.js"),
            (None, "https://user:secret@example.com/ui.js"),
            (None, "data:text/javascript,ready=true"),
            (Some("https://evil.test/"), "/ui.js"),
        ] {
            assert!(
                !presentation_scripts(None, &page, base, vec![source]).await,
                "{source}"
            );
        }
        assert!(
            presentation_scripts(
                None,
                &page,
                None,
                vec!["https://static.cloudflareinsights.com/beacon.min.js"]
            )
            .await
        );
    }

    #[test]
    fn next_f_collects_deterministic_payload_chunks_in_order() {
        let html = r#"<script>(self.__next_f=self.__next_f||[]).push([0]);</script>
            <script>self.__next_f.push([1,"{\"items\":[1,2]}"]);</script>
            <script>self.__next_f.push([1,"Hello from the server"]);</script>"#;
        let states = extract_states(html);
        assert_eq!(states.len(), 1);
        assert_eq!(states[0].marker, "__next_f");
        assert_eq!(
            states[0].value,
            json!([{"items":[1,2]}, "Hello from the server"])
        );
        for script in [
            r#"const x="self.__next_f.push([1,\"forged\"])";"#,
            r#"// self.__next_f.push([1,"forged"]);"#,
            r#"function unused(){self.__next_f.push([1,"forged"]);}"#,
            r#"self.__next_f.push([1,"incomplete"]"#,
            r#"self.__next_f.push([1,"forged"]) || fallback;"#,
        ] {
            assert!(
                extract_states(&format!("<script>{script}</script>")).is_empty(),
                "{script}"
            );
        }
    }

    #[test]
    fn nuxt_shallow_reference_tables_resolve_without_changing_scalar_values() {
        for table in [
            json!([{"data":1},{"items":2},[3],{"id":4,"count":5},42,0]),
            json!([["ShallowReactive",1],{"data":2},["Reactive",3],{"items":4},[5],{"id":6,"count":7},42,0]),
        ] {
            let states = extract_states(&format!(
                "<script type='application/json' id='__NUXT_DATA__'>{table}</script>"
            ));
            assert_eq!(states.len(), 1);
            assert_eq!(
                states[0].value,
                json!({"data":{"items":[{"id":42,"count":0}]}})
            );
        }
        for table in [
            json!([{"self":0}]),
            json!([{"missing":42}]),
            json!([{"fraction":1.5}]),
            json!([{"unsupported":-4}]),
        ] {
            let states = extract_states(&format!("<script id='__NUXT_DATA__'>{table}</script>"));
            assert_eq!(states.len(), 1);
            assert_eq!(
                states[0].value, table,
                "unsupported tables retain their bounded wire representation"
            );
        }
    }

    #[tokio::test]
    async fn compressed_html_is_rejected_before_reading_the_body() {
        for encoding in ["gzip", "br", "zstd", "deflate", "identity, gzip"] {
            let mut reply = response(reqwest::Body::wrap(http_body_util::StreamBody::new(
                futures_util::stream::pending::<
                    Result<http_body::Frame<bytes::Bytes>, std::io::Error>,
                >(),
            )));
            reply
                .headers_mut()
                .insert(header::CONTENT_ENCODING, encoding.parse().unwrap());
            assert!(
                tokio::time::timeout(Duration::from_millis(50), from_response(reply))
                    .await
                    .unwrap()
                    .is_none(),
                "{encoding}"
            );
        }
    }

    #[test]
    fn unicode_and_truncated_assignment_tokens_keep_json_state_intact() {
        for prefix in [
            "🦀世界;",
            "let é='🦀';",
            "'\\🦀';",
            "/* 世界 */",
            "// 🦀\n",
            "\u{feff}",
        ] {
            let html = format!(
                "<script>{prefix}window.__INITIAL_STATE__={{\"text\":\"🦀世界\"}};</script>"
            );
            let states = extract_states(&html);
            assert_eq!(states.len(), 1, "prefix {prefix:?}");
            assert_eq!(states[0].value, json!({"text":"🦀世界"}));
        }
        for script in [
            "'\\🦀",
            "\"\\é",
            "/*🦀",
            "window.__INITIAL_STATE__=",
            "__INITIAL_STATE__=🦀",
            "'__INITIAL_STATE__={}'",
            "`__INITIAL_STATE__={}`",
        ] {
            assert!(
                extract_states(&format!("<script>{script}</script>")).is_empty(),
                "{script:?}"
            );
        }
    }

    #[test]
    fn assignment_lexing_recognizes_javascript_whitespace() {
        for whitespace in [
            '\t', '\u{000b}', '\u{000c}', ' ', '\u{00a0}', '\u{1680}', '\u{2000}', '\u{200a}',
            '\u{202f}', '\u{205f}', '\u{3000}', '\u{feff}', '\n', '\r', '\u{2028}', '\u{2029}',
        ] {
            let html = format!(
                "<script>{whitespace}const{whitespace}__INITIAL_STATE__{whitespace}={whitespace}{{\"ok\":true}};</script>"
            );
            let states = extract_states(&html);
            assert_eq!(states.len(), 1, "whitespace {whitespace:?}");
            assert_eq!(states[0].value, json!({"ok":true}));
        }
    }

    #[test]
    fn javascript_line_comments_end_at_all_four_line_terminators() {
        for terminator in ["\n", "\r", "\r\n", "\u{2028}", "\u{2029}"] {
            let html = format!(
                "<script>// 世界{terminator}window.__INITIAL_STATE__={{\"ok\":true}};</script>"
            );
            assert_eq!(extract_states(&html).len(), 1, "terminator {terminator:?}");
        }
    }

    #[test]
    fn javascript_nel_is_not_lexical_whitespace() {
        assert!(
            extract_states(
                "<script>\u{0085}window.__INITIAL_STATE__={\"invalid_js\":true};</script>"
            )
            .is_empty()
        );
        assert!(
            extract_states(
                "<script>//\u{0085}window.__INITIAL_STATE__={\"comment\":true};</script>"
            )
            .is_empty()
        );
    }

    async fn from_response(response: Response) -> Option<ProbeOutput> {
        super::from_response(response, None, ACCEPT, true).await
    }

    #[tokio::test]
    async fn returns_static_pages_and_rejects_dynamic_script_signals() {
        use reify_core::domain::SiteType;

        let static_page = response(
            r#"<title>Notes &amp; Papers</title><script type="application/ld+json">{"name":"Notes"}</script>
               <form method="post"><input type="email"></form>
               <script>document.body.classList.add("ready");</script><h1>Research notes</h1>"#,
        );
        let output = from_response(static_page).await.unwrap();
        assert_eq!(output.site_type(), SiteType::StaticDocument);
        assert_eq!(output.page_title.as_deref(), Some("Notes & Papers"));
        assert!(output.frames.is_empty());

        for script in [
            "<script>fetch('/data')</script>",
            "<script src='/app.js' type='module'></script>",
            "<script>self.__next_f.push([])</script>",
            "<script id='__NEXT_DATA__'>{}</script>",
        ] {
            assert!(from_response(response(script)).await.is_none(), "{script}");
        }
        assert!(
            from_response(response(
                r#"<form action="/search"><input name="q"></form>"#
            ))
            .await
            .is_none()
        );
    }

    pub(super) fn response(body: impl Into<reqwest::Body>) -> Response {
        http::Response::builder()
            .url(Url::parse("https://example.com/catalog/items").unwrap())
            .header("content-type", "text/html; charset=utf-8")
            .body(body.into())
            .unwrap()
            .into()
    }
    #[test]
    fn extracts_all_formats_in_document_order_without_changing_json_text() {
        let html = r#"<!doctype html><title>Products &amp; &#x4E16;&#30028;</title>
            <SCRIPT data-x='>' TYPE="application/json" ID='__NEXT_DATA__'>
              {"props":{"pageProps":{"items":[{"id":1,"text":"&amp; { } \\\""}]}}}
            </SCRIPT >
            <script type="application/json" id=__NUXT_DATA__>[{"data":1}, {"items":2}, [3], {"id":4}, 1]</script>
            <script>window.__remixContext = {"state":{"loaderData":{"items":[1,2]}}}; window.other = 1;</script>
            <script>/* state follows */ const __INITIAL_STATE__ = {"items":[null,true,3.5], "unicode":"世界"};</script>"#;
        let PageScan { states, title, .. } = parse_html(html);
        assert_eq!(
            states.iter().map(|s| s.marker).collect::<Vec<_>>(),
            &MARKERS[..4]
        );
        assert_eq!(
            states[0].value["props"]["pageProps"]["items"][0]["text"],
            "&amp; { } \\\""
        );
        assert_eq!(states[1].value, json!({"data":{"items":[{"id":1}]}}));
        assert_eq!(
            states[2].value["state"]["loaderData"]["items"],
            json!([1, 2])
        );
        assert_eq!(
            states[3].value,
            json!({"items":[null,true,3.5],"unicode":"世界"})
        );
        assert_eq!(title.as_deref(), Some("Products & 世界"));
    }
    #[test]
    fn assignment_lexer_handles_comments_strings_and_json_parse() {
        let encoded = serde_json::to_string(
            &json!({"items":["</scriptx>", "雪", "{\"quoted\"}"]}).to_string(),
        )
        .unwrap();
        let html = format!(
            r#"<script>const ignored = "__INITIAL_STATE__ = {{\"bad\":true}}";
            // __NEXT_DATA__ = {{"bad":true}};
            /* __NUXT_DATA__ = ["bad"]; */
            self . __INITIAL_STATE__ /* ok */ = JSON.parse({encoded});</script>"#
        );
        let states = extract_states(&html);
        assert_eq!(states.len(), 1);
        assert_eq!(states[0].marker, "__INITIAL_STATE__");
        assert_eq!(states[0].value["items"][1], "雪");
        assert_eq!(
            extract_states(
                r#"<script>globalThis.__NEXT_DATA__={"props":1};window.__NUXT_DATA__=[1];</script>"#
            )
            .len(),
            2
        );
        assert!(
            extract_states(r#"<script>window.__INITIAL_STATE__={"bad":1} || fallback;</script>"#)
                .is_empty()
        );
    }
    #[test]
    fn ignores_inactive_external_incomplete_and_non_json_state() {
        for html in [
            r#"<!-- <script id="__NEXT_DATA__">{"bad":1}</script> -->"#,
            r#"<div title='<script id="__NEXT_DATA__">{"bad":1}</script>'></div>"#,
            r#"<template><template><script id="__NEXT_DATA__">{"bad":1}</script></template></template>"#,
            r#"<textarea><script id="__NEXT_DATA__">{"bad":1}</script></textarea>"#,
            r#"<style><script id="__NEXT_DATA__">{"bad":1}</script></style>"#,
            r#"<noscript><script id="__NEXT_DATA__">{"bad":1}</script></noscript>"#,
            r#"<script src="/state.js" id="__NEXT_DATA__">{"bad":1}</script>"#,
            r#"<script type="text/plain">window.__INITIAL_STATE__={"bad":1};</script>"#,
            r#"<script>function unused(){window.__INITIAL_STATE__={"bad":1};}</script>"#,
            r#"<script>const literal = `;window.__INITIAL_STATE__={"bad":1};`;</script>"#,
            r#"<script>const regex = /;window.__INITIAL_STATE__={"bad":1};/;</script>"#,
            r#"<script><!-- ignored; window.__INITIAL_STATE__={"bad":1}; --></script>"#,
            r#"<script id="__NEXT_DATA__">{"bad":1}</scriptx>"#,
            r#"<script id="__NEXT_DATA__">{"bad":1}"#,
            r#"<script>window.__INITIAL_STATE__ = {unquoted:1};</script>"#,
            r#"<script>window.__INITIAL_STATE__ = JSON.parse('{"bad":1}');</script>"#,
            r#"<script>window.__INITIAL_STATE__ = fetch('/data');</script>"#,
        ] {
            assert!(
                extract_states(html).is_empty(),
                "unexpected state from {html}"
            );
        }
        for value in [
            "null",
            "true",
            "42",
            "\"text\"",
            "{}",
            "[]",
            "{",
            "{\"x\":1,}",
        ] {
            assert!(
                extract_states(&format!("<script id=__NEXT_DATA__>{value}</script>")).is_empty()
            );
        }
        let states =
            extract_states(r#"<template></template><script id=__NEXT_DATA__>{"good":1}</script>"#);
        assert_eq!(states.len(), 1);
    }
    #[test]
    fn limits_payloads_nesting_and_duplicates() {
        let state = json!({"large":"x".repeat(MAX_STATE)}).to_string();
        assert!(extract_states(&format!("<script id=__NEXT_DATA__>{state}</script>")).is_empty());
        assert!(
            extract_states(&format!(
                "<script>window.__INITIAL_STATE__={state};</script>"
            ))
            .is_empty()
        );
        assert!(extract_states(&"x".repeat(MAX_HTML + 1)).is_empty());
        let deep = format!("{}0{}", "[".repeat(130), "]".repeat(130));
        assert!(extract_states(&format!("<script id=__NUXT_DATA__>{deep}</script>")).is_empty());
        let states = extract_states(
            r#"<script id=__NEXT_DATA__>{"first":1}</script><script id=__NEXT_DATA__>{"second":2}</script>"#,
        );
        assert_eq!(states.len(), 1);
        assert_eq!(states[0].value, json!({"first":1}));
        // Long malformed tags and entity-heavy titles must not trigger rescans.
        assert!(extract_states(&format!("<div title='{}", "<".repeat(10000))).is_empty());
        let title = parse_html(&format!("<title>{}</title>", "&".repeat(10000))).title;
        assert_eq!(title.unwrap().len(), 10000);
    }
    #[tokio::test]
    async fn response_projects_state_with_real_url_metadata_and_auth() {
        let mut response =
            response(r#"<title>Items</title><script id="__NEXT_DATA__">{"items":[1,2]}</script>"#);
        response.headers_mut().append(
            header::SET_COOKIE,
            "session=abc; Path=/; Secure; HttpOnly".parse().unwrap(),
        );
        response.headers_mut().append(
            header::SET_COOKIE,
            "csrftoken=csrf; Max-Age=60; Path=/".parse().unwrap(),
        );
        response.headers_mut().append(
            header::SET_COOKIE,
            "wrong=bad; Domain=evil.com".parse().unwrap(),
        );
        response
            .headers_mut()
            .append(header::SET_COOKIE, "path=bad; Path=/other".parse().unwrap());
        response.headers_mut().append(
            header::SET_COOKIE,
            "old=bad; Expires=Thu, 01 Jan 1970 00:00:01 GMT"
                .parse()
                .unwrap(),
        );
        response
            .headers_mut()
            .insert("x-csrf-token", "header-csrf".parse().unwrap());
        let output = from_response(response).await.unwrap();
        assert_eq!(
            output.site_type(),
            reify_core::domain::SiteType::StaticDocument
        );
        assert_eq!(output.page_title.as_deref(), Some("Items"));
        assert_eq!(
            output.final_url.as_str(),
            "https://example.com/catalog/items"
        );
        assert_eq!(output.frames.len(), 1);
        let frame = &output.frames[0];
        assert_eq!(frame.url, output.final_url);
        assert_eq!(frame.method, "GET");
        assert_eq!(frame.resource_type, ResourceType::Other);
        assert!(frame.is_json_response());
        assert_eq!(frame.response_body, Some(json!({"items":[1,2]})));
        assert_eq!(frame.response_headers["x-reify-ssr-state"], "__NEXT_DATA__");
        assert_eq!(
            frame.response_headers["x-reify-source-content-type"],
            "text/html; charset=utf-8"
        );
        assert_eq!(
            output.auth.cookies,
            HashMap::from([
                ("session".into(), "abc".into()),
                ("csrftoken".into(), "csrf".into())
            ])
        );
        assert_eq!(output.auth.csrf_tokens["x-csrf-token"], "header-csrf");
        assert_eq!(output.auth.csrf_tokens["csrftoken"], "csrf");
        assert!(output.auth.expires_at.is_some());
    }
    #[tokio::test]
    async fn invalid_http_responses_are_misses_and_cookies_obey_scope_and_deletion() {
        let body = r#"<script id=__NEXT_DATA__>{"data":1}</script>"#;
        for (name, value) in [
            ("content-type", "application/json"),
            ("content-type", "text/html; charset=iso-8859-1"),
            ("content-encoding", "gzip"),
            ("content-length", "9000000"),
        ] {
            let mut response = response(body);
            response.headers_mut().insert(
                header::HeaderName::from_bytes(name.as_bytes()).unwrap(),
                value.parse().unwrap(),
            );
            assert!(
                from_response(response).await.is_none(),
                "accepted {name}: {value}"
            );
        }
        let forbidden: Response = http::Response::builder()
            .status(403)
            .header("content-type", "text/html")
            .body(body)
            .unwrap()
            .into();
        assert!(from_response(forbidden).await.is_none());
        assert!(from_response(response(vec![0xff])).await.is_none());
        assert!(
            from_response(response(vec![b'x'; MAX_HTML + 1]))
                .await
                .is_none()
        );
        assert!(
            from_response(response(
                "<html><script type=module src=/app.js></script></html>"
            ))
            .await
            .is_none()
        );
        let mut response = self::response(body);
        for cookie in [
            "dead=one; Path=/",
            "dead=two; Max-Age=0; Path=/",
            "insecure=ok; Secure; Path=/",
            "wrong=bad; Path=/catalogue",
            "ancestor=ok; Domain=.EXAMPLE.COM; Path=/catalog",
            "hostile=bad; Domain=notexample.com",
        ] {
            response
                .headers_mut()
                .append(header::SET_COOKIE, cookie.parse().unwrap());
        }
        let output = from_response(response).await.unwrap();
        assert!(!output.auth.cookies.contains_key("dead"));
        assert!(!output.auth.cookies.contains_key("wrong"));
        assert!(!output.auth.cookies.contains_key("hostile"));
        assert_eq!(output.auth.cookies["ancestor"], "ok");
    }
    #[test]
    fn redirects_preserve_first_party_and_transport_boundaries() {
        let target = Url::parse("https://example.com").unwrap();
        for next in ["https://example.com/page", "https://www.example.com/page"] {
            assert!(redirect_allowed(
                &target,
                &target,
                &Url::parse(next).unwrap()
            ));
        }
        for next in [
            "https://example.com.evil.org",
            "https://other.com",
            "http://example.com",
            "https://user:secret@example.com",
            "ftp://example.com",
        ] {
            assert!(!redirect_allowed(
                &target,
                &target,
                &Url::parse(next).unwrap()
            ));
        }
    }
    fn streamed(chunks: Vec<Result<bytes::Bytes, std::io::Error>>) -> Response {
        let frames = chunks
            .into_iter()
            .map(|chunk| chunk.map(http_body::Frame::data));
        response(reqwest::Body::wrap(http_body_util::StreamBody::new(
            futures_util::stream::iter(frames),
        )))
    }
    #[tokio::test]
    async fn json_discovery_requires_an_anonymous_bounded_specification() {
        const SPEC: &str = r#"{"swagger":"2.0","paths":{"/items":{"get":{}}}}"#;
        let json = |mut reply: Response| {
            reply
                .headers_mut()
                .insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
            reply
        };
        for extra in [0, 1] {
            let reply = json(streamed(vec![
                Ok(bytes::Bytes::from_static(SPEC.as_bytes())),
                Ok(vec![b' '; MAX_STATE - SPEC.len() + extra].into()),
            ]));
            assert_eq!(from_response(reply).await.is_some(), extra == 0);
        }
        for (name, value) in [
            ("set-cookie", "guest=1"),
            ("x-csrf-token", "guest"),
            ("content-length", "1048577"),
            ("content-encoding", "gzip"),
            ("content-type", "application/json; charset=iso-8859-1"),
        ] {
            let mut reply = json(response(SPEC));
            reply.headers_mut().insert(name, value.parse().unwrap());
            assert!(from_response(reply).await.is_none(), "{name}");
        }
        for value in [
            r#"{"items":[1]}"#,
            r#"{"openapi":"3.0.3","paths":[]}"#,
            r#"{"openapi":"3.x.y","paths":{}}"#,
            r#"{"openapi":"3.0.3","swagger":"2.0","paths":{}}"#,
            r#"{"swagger":"2.0","paths":{}} trailing"#,
        ] {
            assert!(
                from_response(json(response(value))).await.is_none(),
                "{value}"
            );
        }
    }

    #[tokio::test]
    async fn reads_split_state_and_rejects_oversized_or_failed_streams() {
        let output = from_response(streamed(vec![
            Ok(bytes::Bytes::from_static(b"<script id=__NEXT_")),
            Ok(bytes::Bytes::from_static(
                b"DATA__>{\"items\":[1]}</script>",
            )),
        ]))
        .await
        .unwrap();
        assert_eq!(output.frames[0].response_body, Some(json!({"items":[1]})));
        assert!(
            from_response(streamed(vec![
                Ok(bytes::Bytes::from(vec![b'x'; MAX_HTML])),
                Ok(bytes::Bytes::from_static(b"x")),
            ]))
            .await
            .is_none()
        );
        assert!(
            from_response(streamed(vec![Err(std::io::Error::other(
                "upstream disconnected"
            ))]))
            .await
            .is_none()
        );
    }
    #[tokio::test]
    async fn http_dispatch_builds_real_get_requests_and_follows_only_safe_redirects() {
        let client = Client::builder().build().unwrap();
        let target = Target::new("https://example.com/start", None).unwrap();
        let mut requests = Vec::new();
        let mut step = 0;
        let deadline = tokio::time::Instant::now() + Duration::from_millis(500);
        let output = fetch_page(&client, &target, false, deadline, |request| {
            assert_eq!(request.method(), reqwest::Method::GET);
            assert_eq!(request.headers()[header::ACCEPT], ACCEPT);
            assert_eq!(request.headers()[header::ACCEPT_ENCODING], "identity");
            assert!(!request.headers().contains_key(header::COOKIE));
            assert!(request.body().is_none());
            requests.push(request.url().clone());
            let response = if step == 0 {
                http::Response::builder()
                    .url(request.url().clone())
                    .status(302)
                    .header("location", "/catalog/items")
                    .body("")
                    .unwrap()
                    .into()
            } else {
                response(r#"<script id=__NEXT_DATA__>{"items":[1]}</script>"#)
            };
            step += 1;
            std::future::ready(Ok(response))
        })
        .await
        .unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[1].as_str(), "https://example.com/catalog/items");
        assert_eq!(output.final_url, requests[1]);
        assert_eq!(output.frames[0].response_body, Some(json!({"items":[1]})));
        for (location, cookie, expected_calls) in [
            ("https://other.com/", false, 1),
            ("http://example.com/", false, 1),
            ("/login", true, 1),
            ("/loop", false, 4),
        ] {
            let mut calls = 0;
            let miss = fetch_page(&client, &target, false, deadline, |request| {
                calls += 1;
                let mut response = http::Response::builder()
                    .url(request.url().clone())
                    .status(302)
                    .header("location", location);
                if cookie {
                    response = response.header("set-cookie", "session=secret");
                }
                std::future::ready(Ok(response.body("").unwrap().into()))
            })
            .await;
            assert!(miss.is_none());
            assert_eq!(calls, expected_calls);
        }
    }
}
