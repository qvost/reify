//! Bounded, credential-free HTTP probing for language bindings.
use crate::{bounded, encode, target};
use reify_core::{
    ReifyError,
    domain::{AuthContext, CapturedFrame, ResourceType, Target},
    security,
};
use reify_probe::ssr::extract_states;
use serde::Serialize;
use serde_json::Value;
use std::{
    net::{IpAddr, SocketAddr},
    time::{Duration, Instant as StdInstant},
};
use tokio::time::{Instant, timeout_at};
use url::Url;

const MAX_PROBE_TIMEOUT_MS: u32 = 20_000;
const DEFAULT_PROBE_TIMEOUT_MS: u32 = 5_000;
const MAX_PROBE_RESPONSE_BYTES: usize = 8 * 1024 * 1024;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ProbeSummary {
    status: u16,
    response_bytes: usize,
    duration_ms: u64,
    extracted_frames: usize,
}

struct BoundProbeOutput {
    frames: Vec<CapturedFrame>,
    status: u16,
    response_bytes: usize,
    duration_ms: u64,
}

async fn probe(
    url: &str,
    goal: Option<String>,
    timeout_ms: u32,
) -> Result<BoundProbeOutput, ReifyError> {
    bounded(url)?;
    if !(1..=MAX_PROBE_TIMEOUT_MS).contains(&timeout_ms) {
        return Err(ReifyError::ProtocolViolation(
            "invalid probe timeout".into(),
        ));
    }
    let target = target(url, goal)?;
    validate_query(&target.url)?;
    let deadline = Instant::now() + Duration::from_millis(u64::from(timeout_ms));
    let addresses = resolve_destination(&target.url, deadline).await?;
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(probe_unavailable());
    }
    let host = target.url.host_str().ok_or_else(invalid_destination)?;
    let builder = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(remaining)
        .timeout(remaining);
    let builder = if matches!(
        target.url.host(),
        Some(url::Host::Ipv4(_) | url::Host::Ipv6(_))
    ) {
        builder
    } else {
        builder.resolve_to_addrs(host, &addresses)
    };
    let client = builder.build().map_err(|_| probe_unavailable())?;
    let started = StdInstant::now();
    let mut response = timeout_at(
        deadline,
        client
            .get(target.url.clone())
            .header(reqwest::header::ACCEPT, "text/html")
            .header(reqwest::header::ACCEPT_ENCODING, "identity")
            .send(),
    )
    .await
    .map_err(|_| probe_unavailable())?
    .map_err(|_| probe_unavailable())?;
    if !response.status().is_success()
        || response
            .content_length()
            .is_some_and(|length| length > MAX_PROBE_RESPONSE_BYTES as u64)
        || response
            .headers()
            .get(reqwest::header::CONTENT_ENCODING)
            .is_some_and(|value| !value.as_bytes().eq_ignore_ascii_case(b"identity"))
        || !response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("text/html"))
    {
        return Err(probe_unavailable());
    }
    let status = response.status().as_u16();
    let mut bytes = Vec::with_capacity(
        response
            .content_length()
            .unwrap_or_default()
            .min(MAX_PROBE_RESPONSE_BYTES as u64) as usize,
    );
    while let Some(chunk) = timeout_at(deadline, response.chunk())
        .await
        .map_err(|_| probe_unavailable())?
        .map_err(|_| probe_unavailable())?
    {
        if chunk.len() > MAX_PROBE_RESPONSE_BYTES.saturating_sub(bytes.len()) {
            return Err(ReifyError::CapacityExceeded("probe response bytes"));
        }
        bytes.extend_from_slice(&chunk);
    }

    let html = std::str::from_utf8(&bytes).map_err(|_| probe_unavailable())?;
    let frames = extract_states(html)
        .into_iter()
        .filter_map(|state| {
            let mut body = state.value;
            redact_private_values(&mut body);
            (body != Value::Null).then(|| CapturedFrame {
                id: uuid::Uuid::new_v4(),
                url: target.url.clone(),
                method: "GET".into(),
                request_headers: std::collections::HashMap::from([
                    ("accept".into(), "text/html".into()),
                    ("accept-encoding".into(), "identity".into()),
                ]),
                request_body: None,
                status_code: response.status().as_u16(),
                response_headers: std::collections::HashMap::from([
                    ("content-type".into(), "application/json".into()),
                    ("x-reify-ssr-state".into(), state.marker.into()),
                ]),
                response_body: Some(body),
                timestamp: chrono::Utc::now(),
                resource_type: ResourceType::Other,
            })
        })
        .collect();
    let elapsed_ms = started.elapsed().as_millis().min(u64::MAX as u128) as u64;
    Ok(BoundProbeOutput {
        frames,
        status,
        response_bytes: bytes.len(),
        duration_ms: elapsed_ms,
    })
}

fn validate_query(url: &Url) -> Result<(), ReifyError> {
    if url.path_segments().is_some_and(|mut segments| {
        segments.any(|segment| {
            security::hidden_name_is_private(segment) || security::secret_like_value(segment)
        })
    }) || url.query_pairs().any(|(name, value)| {
        security::hidden_name_is_private(&name) || security::secret_like_value(&value)
    }) {
        return Err(ReifyError::InvalidTargetUrl(
            "query may contain credential material".into(),
        ));
    }
    Ok(())
}

fn redact_private_values(value: &mut Value) {
    match value {
        Value::Object(object) => {
            object.retain(|name, child| {
                !security::hidden_name_is_private(name)
                    && !child.as_str().is_some_and(security::secret_like_value)
            });
            object.values_mut().for_each(redact_private_values);
        }
        Value::Array(values) => {
            values.retain(|child| !child.as_str().is_some_and(security::secret_like_value));
            values.iter_mut().for_each(redact_private_values);
        }
        Value::String(text) if security::secret_like_value(text) => *value = Value::Null,
        _ => {}
    }
}

async fn resolve_destination(url: &Url, deadline: Instant) -> Result<Vec<SocketAddr>, ReifyError> {
    let host = url.host_str().ok_or_else(invalid_destination)?;
    let port = url
        .port_or_known_default()
        .ok_or_else(invalid_destination)?;
    let literal = match url.host() {
        Some(url::Host::Ipv4(address)) => Some(IpAddr::V4(address)),
        Some(url::Host::Ipv6(address)) => Some(IpAddr::V6(address)),
        Some(url::Host::Domain(_)) => None,
        None => return Err(invalid_destination()),
    };
    if let Some(address) = literal {
        return if public_ip(address) {
            Ok(vec![SocketAddr::new(address, port)])
        } else {
            Err(invalid_destination())
        };
    }
    let normalized = host.trim_end_matches('.').to_ascii_lowercase();
    if !normalized.contains('.')
        || [
            "localhost",
            "local",
            "internal",
            "test",
            "invalid",
            "example",
        ]
        .iter()
        .any(|suffix| normalized == *suffix || normalized.ends_with(&format!(".{suffix}")))
    {
        return Err(invalid_destination());
    }
    let resolved = timeout_at(deadline, tokio::net::lookup_host((host, port)))
        .await
        .map_err(|_| probe_unavailable())?
        .map_err(|_| invalid_destination())?;
    let mut addresses = Vec::new();
    for address in resolved {
        if !public_ip(address.ip()) {
            return Err(invalid_destination());
        }
        if !addresses.contains(&address) {
            addresses.push(address);
        }
    }
    if addresses.is_empty() {
        Err(invalid_destination())
    } else {
        Ok(addresses)
    }
}

fn public_ip(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => {
            let [a, b, c, _] = address.octets();
            !(a == 0
                || a == 10
                || a == 127
                || a >= 224
                || a == 169 && b == 254
                || a == 172 && (16..=31).contains(&b)
                || a == 192 && b == 0 && c == 0
                || a == 192 && b == 0 && c == 2
                || a == 192 && b == 88 && c == 99
                || a == 192 && b == 168
                || a == 198 && matches!(b, 18 | 19 | 51) && (b != 51 || c == 100)
                || a == 192 && b == 31 && c == 196
                || a == 203 && b == 0 && c == 113
                || a == 100 && (64..=127).contains(&b))
        }
        IpAddr::V6(address) => {
            if let Some(mapped) = address.to_ipv4_mapped() {
                return public_ip(IpAddr::V4(mapped));
            }
            let segments = address.segments();
            segments[0] & 0xe000 == 0x2000
                && !address.is_loopback()
                && !address.is_unspecified()
                && !address.is_unique_local()
                && !address.is_unicast_link_local()
                && !address.is_multicast()
                && segments[0] != 0x2002
                && !(segments[0] == 0x2001 && segments[1] <= 0x01ff)
                && !(segments[0] == 0x2001 && segments[1] == 0x0db8)
                && !(segments[0] == 0x0064 && segments[1] == 0xff9b)
        }
    }
}

/// Probe a public HTTP(S) document and return only non-sensitive metadata.
///
/// The binding path performs one direct HTML request. It does not follow
/// redirects, launch Chromium, consult the credential bridge, or return page
/// content, URL values, headers, cookies, or captured response data.
pub async fn probe_url_json(
    url: &str,
    goal: Option<String>,
    timeout_ms: u32,
) -> Result<String, ReifyError> {
    let output = probe(url, goal, timeout_ms).await?;
    encode(&ProbeSummary {
        status: output.status,
        response_bytes: output.response_bytes,
        duration_ms: output.duration_ms,
        extracted_frames: output.frames.len(),
    })
}

/// Probe a public HTML target and synthesize its standard document tools.
///
/// Only generated tools and the redacted probe summary cross the binding. Raw
/// HTML, response headers, cookies, and capture bodies remain in Rust.
pub async fn probe_and_synthesize_json(
    url: &str,
    goal: Option<String>,
    timeout_ms: u32,
) -> Result<String, ReifyError> {
    let normalized = target(url, goal.clone())?;
    let output = probe(url, goal, timeout_ms).await?;
    synthesize_probe(&normalized, output)
}

fn synthesize_probe(target: &Target, output: BoundProbeOutput) -> Result<String, ReifyError> {
    let synthesized = reify_synth::SynthEngine::new().synthesize(
        target,
        &output.frames,
        &AuthContext::default(),
    )?;
    #[derive(Serialize)]
    #[serde(rename_all = "snake_case")]
    struct Output {
        tools: Vec<reify_core::domain::CompiledTool>,
        primary_tool_name: String,
        synthesis_duration_ms: u64,
        probe: ProbeSummary,
    }
    encode(&Output {
        tools: synthesized.tools,
        primary_tool_name: synthesized.primary_tool_name,
        synthesis_duration_ms: synthesized.synthesis_duration_ms,
        probe: ProbeSummary {
            status: output.status,
            response_bytes: output.response_bytes,
            duration_ms: output.duration_ms,
            extracted_frames: output.frames.len(),
        },
    })
}

/// Default timeout used by the language adapters for one probe.
pub const fn default_probe_timeout_ms() -> u32 {
    DEFAULT_PROBE_TIMEOUT_MS
}

fn invalid_destination() -> ReifyError {
    ReifyError::InvalidTargetUrl(
        "probe destination must resolve only to public unicast addresses".into(),
    )
}

fn probe_unavailable() -> ReifyError {
    ReifyError::ExecutionError("probe unavailable or deadline exceeded".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn public_ip_literals_resolve_without_dns() -> Result<(), Box<dyn std::error::Error>> {
        for url in ["https://8.8.8.8/", "https://[2606:4700:4700::1111]/"] {
            let url = Url::parse(url)?;
            let expected = match url.host().ok_or("missing host")? {
                url::Host::Ipv4(address) => IpAddr::V4(address),
                url::Host::Ipv6(address) => IpAddr::V6(address),
                url::Host::Domain(_) => return Err("expected an IP literal".into()),
            };
            let addresses = resolve_destination(&url, Instant::now()).await?;
            assert_eq!(addresses, [SocketAddr::new(expected, 443)]);
        }
        Ok(())
    }

    #[test]
    fn synthesized_probe_tools_preserve_the_compiled_protocol()
    -> Result<(), Box<dyn std::error::Error>> {
        let target = target("https://example.com/", None)?;
        let synthesized =
            reify_synth::SynthEngine::new().synthesize(&target, &[], &AuthContext::default())?;
        let output: Value = serde_json::from_str(&synthesize_probe(
            &target,
            BoundProbeOutput {
                frames: Vec::new(),
                status: 200,
                response_bytes: 512,
                duration_ms: 7,
            },
        )?)?;
        let decoded: Vec<reify_core::domain::CompiledTool> =
            serde_json::from_value(output["tools"].clone())?;
        assert_eq!(decoded, synthesized.tools);
        assert_eq!(
            output["probe"],
            serde_json::json!({
                "status":200,"responseBytes":512,"durationMs":7,"extractedFrames":0
            })
        );
        Ok(())
    }

    #[test]
    fn public_address_filter_rejects_reserved_networks() -> Result<(), std::net::AddrParseError> {
        for address in [
            "0.0.0.0",
            "10.0.0.1",
            "100.64.0.1",
            "127.0.0.1",
            "169.254.1.1",
            "172.16.0.1",
            "192.168.1.1",
            "198.18.0.1",
            "224.0.0.1",
            "::1",
            "fc00::1",
            "fe80::1",
            "2001:db8::1",
            "::ffff:127.0.0.1",
        ] {
            assert!(!public_ip(address.parse()?), "{address}");
        }
        for address in ["8.8.8.8", "1.1.1.1", "2606:4700:4700::1111"] {
            assert!(public_ip(address.parse()?), "{address}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn probe_rejects_private_targets_and_secret_queries_before_network()
    -> Result<(), Box<dyn std::error::Error>> {
        for url in [
            "http://127.0.0.1/",
            "http://localhost/",
            "https://example.com/?access_token=secret-value",
        ] {
            let error = probe_url_json(url, None, DEFAULT_PROBE_TIMEOUT_MS)
                .await
                .err()
                .ok_or("target must be rejected")?;
            let (_, message) = crate::public_error(&error);
            assert!(!message.contains("secret-value"));
        }
        Ok(())
    }
}
