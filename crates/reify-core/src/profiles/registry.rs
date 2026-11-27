//! Signed community HTTP plans. Trust is supplied locally, never by a registry.
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod json;
mod plan;

use crate::{
    ReifyError,
    domain::{CompiledTool, Target},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::{DateTime, Utc};
use ed25519_dalek::{Signature, VerifyingKey};
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use url::{Host, Url};

/// Maximum encoded signed envelope, including base64 payload and signature.
pub const MAX_ENVELOPE_BYTES: usize = 256 * 1024;
/// Maximum decoded JSON payload.
pub const MAX_PAYLOAD_BYTES: usize = 128 * 1024;
/// Maximum locally configured trust JSON.
pub const MAX_TRUST_BYTES: usize = 64 * 1024;
/// Maximum installed or in-memory community profiles.
pub const MAX_PROFILES: usize = 64;
/// Maximum validity period of a published profile, in seconds (90 days).
pub const MAX_VALIDITY_SECONDS: i64 = 90 * 24 * 60 * 60;
/// Signature format identifier; changing the protocol requires a new identifier.
pub const FORMAT: &str = "reify-profile-v1";

fn invalid(message: &str) -> ReifyError {
    ReifyError::ProtocolViolation(format!("community profile: {message}"))
}

/// Canonicalize a DNS name for exact profile/key matching and safe filenames.
/// URLs, ports, wildcards, IP literals and single-label names are rejected.
pub fn normalize_domain(domain: &str) -> Result<String, ReifyError> {
    if domain.len() > 1024 || domain.trim() != domain {
        return Err(invalid("invalid domain"));
    }
    let Host::Domain(domain) = Host::parse(domain).map_err(|_| invalid("invalid domain"))? else {
        return Err(invalid("domain must be a DNS name"));
    };
    let domain = domain.strip_suffix('.').unwrap_or(&domain);
    if domain.len() > 253
        || !domain.contains('.')
        || domain.split('.').any(|label| {
            label.is_empty()
                || label.len() > 63
                || label.starts_with('-')
                || label.ends_with('-')
                || !label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
    {
        return Err(invalid("invalid domain"));
    }
    Ok(domain.to_owned())
}

fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
}

/// Check a transport URL: HTTPS, or HTTP to a literal loopback IP for fixtures.
/// Credentials and fragments are never accepted. Callers decide path/query policy.
pub fn validate_transport_url(url: &Url) -> Result<(), ReifyError> {
    let local_http = url.scheme() == "http"
        && match url.host() {
            Some(Host::Ipv4(ip)) => ip.is_loopback(),
            Some(Host::Ipv6(ip)) => ip.is_loopback(),
            _ => false,
        };
    if (url.scheme() != "https" && !local_http)
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(invalid(
            "use HTTPS (HTTP is allowed only for literal loopback IPs), without credentials or fragments",
        ));
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TrustWire {
    version: u32,
    keys: Vec<KeyWire>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct KeyWire {
    key_id: String,
    public_key: String,
    domains: Vec<String>,
    origins: Vec<String>,
}
#[derive(Clone, Debug)]
struct TrustedKey {
    key: VerifyingKey,
    domains: HashSet<String>,
    origins: HashSet<String>,
}

/// Immutable domain/origin-scoped Ed25519 keys, read from local operator policy.
#[derive(Clone, Debug, Default)]
pub struct TrustStore {
    keys: HashMap<String, TrustedKey>,
}
impl TrustStore {
    /// Load strict version-1 trust JSON. An empty key list explicitly revokes all keys.
    pub fn from_json(bytes: &[u8]) -> Result<Self, ReifyError> {
        let wire: TrustWire = json::parse(bytes, MAX_TRUST_BYTES)?;
        if wire.version != 1 || wire.keys.len() > 64 {
            return Err(invalid("unsupported or oversized trust store"));
        }
        let mut keys = HashMap::new();
        for wire in wire.keys {
            if !identifier(&wire.key_id)
                || wire.domains.is_empty()
                || wire.domains.len() > 128
                || wire.origins.is_empty()
                || wire.origins.len() > 128
            {
                return Err(invalid("invalid trust key scope"));
            }
            let bytes = decode::<32>(&wire.public_key)?;
            let key =
                VerifyingKey::from_bytes(&bytes).map_err(|_| invalid("invalid public key"))?;
            if key.is_weak() {
                return Err(invalid("weak public key"));
            }
            let mut domains = HashSet::new();
            for domain in wire.domains {
                if !domains.insert(normalize_domain(&domain)?) {
                    return Err(invalid("duplicate trusted domain"));
                }
            }
            let mut origins = HashSet::new();
            for origin in wire.origins {
                let url = Url::parse(&origin).map_err(|_| invalid("invalid trusted origin"))?;
                validate_transport_url(&url)?;
                if url.origin().ascii_serialization() != origin || !origins.insert(origin) {
                    return Err(invalid("origins must be unique canonical HTTP origins"));
                }
            }
            if keys
                .insert(
                    wire.key_id,
                    TrustedKey {
                        key,
                        domains,
                        origins,
                    },
                )
                .is_some()
            {
                return Err(invalid("duplicate key identifier"));
            }
        }
        Ok(Self { keys })
    }

    /// Verify exact signed payload bytes, key scope, validity and every HTTP plan.
    /// The caller supplies its clock and the exact domain it intended to fetch.
    pub fn verify(
        &self,
        envelope: &[u8],
        expected_domain: &str,
        now: DateTime<Utc>,
    ) -> Result<VerifiedProfile, ReifyError> {
        let envelope: Envelope = json::parse(envelope, MAX_ENVELOPE_BYTES)?;
        if envelope.format != FORMAT || !identifier(&envelope.key_id) {
            return Err(invalid("unsupported envelope format or key identifier"));
        }
        let key = self
            .keys
            .get(&envelope.key_id)
            .ok_or_else(|| invalid("untrusted signing key"))?;
        // Authenticate before parsing the profile or invoking schema construction.
        let payload = STANDARD
            .decode(&envelope.payload)
            .map_err(|_| invalid("invalid base64 payload"))?;
        let message = signing_message(&envelope.key_id, &payload)?;
        let signature = Signature::from_bytes(&decode::<64>(&envelope.signature)?);
        key.key
            .verify_strict(&message, &signature)
            .map_err(|_| invalid("signature verification failed"))?;
        let wire: plan::ProfileWire = json::parse(&payload, MAX_PAYLOAD_BYTES)?;
        let domain = normalize_domain(&wire.domain)?;
        if wire.domain != domain
            || domain != normalize_domain(expected_domain)?
            || !key.domains.contains(&domain)
        {
            return Err(invalid(
                "signing key or payload does not authorize the requested domain",
            ));
        }
        if wire.version != 1 || wire.revision == 0 {
            return Err(invalid("unsupported payload version or zero revision"));
        }
        let issued_at = DateTime::from_timestamp(wire.issued_at, 0)
            .ok_or_else(|| invalid("invalid issue time"))?;
        let expires_at = DateTime::from_timestamp(wire.expires_at, 0)
            .ok_or_else(|| invalid("invalid expiry time"))?;
        if issued_at.timestamp() < 0
            || issued_at > now
            || expires_at <= now
            || expires_at <= issued_at
            || expires_at.signed_duration_since(issued_at).num_seconds() > MAX_VALIDITY_SECONDS
        {
            return Err(invalid(
                "profile is expired, not yet valid or has an excessive validity period",
            ));
        }
        let (tools, keywords) = plan::compile(&wire, &key.origins, &envelope.key_id)?;
        Ok(VerifiedProfile {
            domain,
            key_id: envelope.key_id,
            revision: wire.revision,
            payload_digest: blake3::hash(&payload).to_hex().to_string(),
            name: wire.name,
            description: wire.description,
            issued_at,
            expires_at,
            tools,
            keywords,
        })
    }
}

fn decode<const N: usize>(value: &str) -> Result<[u8; N], ReifyError> {
    if value.len() != N.div_ceil(3) * 4 {
        return Err(invalid("invalid base64 key or signature length"));
    }
    STANDARD
        .decode(value)
        .map_err(|_| invalid("invalid base64 key or signature"))?
        .try_into()
        .map_err(|_| invalid("invalid key or signature length"))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    format: String,
    key_id: String,
    payload: String,
    signature: String,
}

/// Bytes to sign using ordinary Ed25519: a fixed context, key identifier, NUL,
/// and the exact UTF-8 JSON payload. Neither JSON reformatting nor key relabeling
/// preserves a signature. The same function is used by the publisher example.
pub fn signing_message(key_id: &str, payload: &[u8]) -> Result<Vec<u8>, ReifyError> {
    if !identifier(key_id) || payload.is_empty() || payload.len() > MAX_PAYLOAD_BYTES {
        return Err(invalid("invalid signing identifier or payload size"));
    }
    let mut message = Vec::with_capacity(18 + key_id.len() + payload.len());
    message.extend_from_slice(b"reify:profile:v1\0");
    message.extend_from_slice(key_id.as_bytes());
    message.push(0);
    message.extend_from_slice(payload);
    Ok(message)
}

/// One immutable authenticated profile. Only successful verification constructs it.
#[derive(Clone, Debug)]
pub struct VerifiedProfile {
    domain: String,
    key_id: String,
    revision: u64,
    payload_digest: String,
    name: String,
    description: String,
    issued_at: DateTime<Utc>,
    expires_at: DateTime<Utc>,
    tools: Vec<CompiledTool>,
    keywords: Vec<Vec<String>>,
}
impl VerifiedProfile {
    /// Exact canonical DNS domain authorized by the signing key.
    pub fn domain(&self) -> &str {
        &self.domain
    }
    /// Locally configured key identifier that verified this profile.
    pub fn key_id(&self) -> &str {
        &self.key_id
    }
    /// Monotonically increasing domain revision, independent of key rotation.
    pub fn revision(&self) -> u64 {
        self.revision
    }
    /// BLAKE3 of the exact authenticated payload, for equivocation checks.
    pub fn payload_digest(&self) -> &str {
        &self.payload_digest
    }
    /// Human-facing profile name.
    pub fn name(&self) -> &str {
        &self.name
    }
    /// Human-facing profile description.
    pub fn description(&self) -> &str {
        &self.description
    }
    /// Absolute expiry; consumers must not cache tools beyond this time.
    pub fn expires_at(&self) -> DateTime<Utc> {
        self.expires_at
    }
    /// Validated declarative plans, without credentials or executable code.
    pub fn tools(&self) -> &[CompiledTool] {
        &self.tools
    }

    /// Check an upgrade against locally retained revision/digest evidence.
    /// Returns false for an identical payload, including one re-signed on rotation.
    pub fn check_upgrade(&self, revision: u64, digest: &str) -> Result<bool, ReifyError> {
        if self.revision < revision {
            return Err(invalid("revision rollback refused"));
        }
        if self.revision == revision {
            if self.payload_digest != digest {
                return Err(invalid(
                    "different payload at the installed revision refused",
                ));
            }
            return Ok(false);
        }
        Ok(true)
    }

    fn select(&self, goal: Option<&str>) -> Option<Vec<CompiledTool>> {
        let Some(goal) = goal.filter(|goal| !goal.trim().is_empty()) else {
            return Some(self.tools.clone());
        };
        let goal = crate::domain::normalize_goal(goal);
        let tokens: Vec<_> = goal
            .split(|c: char| !c.is_alphanumeric())
            .filter(|token| token.len() > 1)
            .collect();
        if tokens.is_empty() {
            return Some(self.tools.clone());
        }
        let scores: Vec<_> = self
            .keywords
            .iter()
            .map(|keywords| {
                keywords
                    .iter()
                    .filter(|keyword| {
                        tokens.iter().any(|token| {
                            keyword.as_str() == *token
                                || keyword.strip_suffix('s') == Some(*token)
                                || token.strip_suffix('s') == Some(keyword.as_str())
                        })
                    })
                    .count()
            })
            .collect();
        let best = scores.iter().copied().max().unwrap_or(0);
        (best > 0).then(|| {
            self.tools
                .iter()
                .zip(scores)
                .filter(|(_, score)| *score == best)
                .map(|(tool, _)| tool.clone())
                .collect()
        })
    }
}

/// Bounded, immutable exact-domain lookup; no network or filesystem work on mounts.
#[derive(Clone, Debug, Default)]
pub struct ProfileCatalog {
    profiles: HashMap<String, VerifiedProfile>,
}
impl ProfileCatalog {
    /// Construct from verified profiles; duplicates and excess entries fail closed.
    pub fn new(profiles: impl IntoIterator<Item = VerifiedProfile>) -> Result<Self, ReifyError> {
        let mut catalog = Self::default();
        for profile in profiles {
            if catalog.profiles.len() >= MAX_PROFILES {
                return Err(invalid("too many installed profiles"));
            }
            if catalog
                .profiles
                .insert(profile.domain.clone(), profile)
                .is_some()
            {
                return Err(invalid("duplicate installed domain"));
            }
        }
        Ok(catalog)
    }
    /// Iterate installed verified profiles; ordering is unspecified.
    pub fn profiles(&self) -> impl Iterator<Item = &VerifiedProfile> {
        self.profiles.values()
    }
    /// Exact-host match only, requiring a default HTTP(S) port and no credentials.
    /// An expired profile or unrelated goal falls through to live discovery.
    pub fn for_target(
        &self,
        target: &Target,
        now: DateTime<Utc>,
    ) -> Option<(&VerifiedProfile, Vec<CompiledTool>)> {
        let url = &target.url;
        if !matches!(url.scheme(), "http" | "https")
            || !url.username().is_empty()
            || url.password().is_some()
            || url.port().is_some()
        {
            return None;
        }
        let host = normalize_domain(url.host_str()?).ok()?;
        let profile = self.profiles.get(&host)?;
        (profile.issued_at <= now && profile.expires_at > now)
            .then(|| profile.select(target.goal.as_deref()))?
            .map(|tools| (profile, tools))
    }
}
