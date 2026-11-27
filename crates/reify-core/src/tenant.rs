//! Validated tenant namespaces and explicitly provisioned bearer identities.
//! Namespace headers are selectors, not authentication. Use scoped tokens when
//! callers do not already pass through a trusted authenticating intermediary.
use crate::ReifyError;
use http::HeaderMap;
use serde::Deserialize;

/// Per-request tenant namespace selector. Never forward this to an upstream.
pub const TENANT_HEADER: &str = "x-reify-tenant";
/// Maximum tenant partitions, including a reserved default namespace. At most
/// 63 named identities and one default identity can be provisioned.
pub const MAX_TENANTS: usize = 64;

/// Exact, case-sensitive namespace. No trimming, decoding, or aliasing is applied.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Deserialize)]
#[serde(try_from = "String")]
pub struct TenantId(String);
impl TenantId {
    /// Validate 1–64 ASCII characters: an alphanumeric first character, followed
    /// by alphanumerics, dots, underscores or hyphens. Values never enter errors.
    pub fn new(value: impl Into<String>) -> Result<Self, ReifyError> {
        let value = value.into();
        if value.is_empty()
            || value.len() > 64
            || !value.as_bytes()[0].is_ascii_alphanumeric()
            || !value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
        {
            return Err(invalid());
        }
        Ok(Self(value))
    }
    /// Borrow the validated namespace.
    pub fn as_str(&self) -> &str {
        &self.0
    }
    /// Select a namespace in deployments with authentication outside Reify.
    /// Duplicate, combined, padded, non-ASCII and malformed selectors fail closed.
    pub fn from_headers(headers: &HeaderMap) -> Result<Self, ReifyError> {
        selector(headers).map(|tenant| tenant.unwrap_or_default())
    }
}
impl Default for TenantId {
    fn default() -> Self {
        Self("default".into())
    }
}
impl TryFrom<String> for TenantId {
    type Error = ReifyError;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}
/// Trusted execution identity carried through compilation and companion lookup.
/// It holds only this tenant's optional bearer secret and deliberately omits
/// Debug and Serialize. A namespace alone never supplies another tenant's token.
#[derive(Clone, Default)]
pub struct TenantContext {
    namespace: TenantId,
    token: Option<String>,
}
impl TenantContext {
    /// Construct a namespace without an authenticated companion credential.
    pub fn new(namespace: TenantId) -> Self {
        Self {
            namespace,
            token: None,
        }
    }
    /// Exact namespace this execution belongs to.
    pub fn namespace(&self) -> &TenantId {
        &self.namespace
    }
    /// Secret provisioned only for this identity. Never log this value or send
    /// it to a target; it authenticates the same tenant at the local companion.
    pub fn bearer_token(&self) -> Option<&str> {
        self.token.as_deref()
    }
}
fn invalid() -> ReifyError {
    ReifyError::HeaderParseError("invalid tenant selector".into())
}
fn selector(headers: &HeaderMap) -> Result<Option<TenantId>, ReifyError> {
    let mut values = headers.get_all(TENANT_HEADER).iter();
    let value = values.next();
    if values.next().is_some() {
        return Err(invalid());
    }
    value
        .map(|value| TenantId::new(value.to_str().map_err(|_| invalid())?))
        .transpose()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Identity {
    tenant: TenantId,
    token: String,
}
struct Credential {
    identity: Identity,
    digest: blake3::Hash,
}
/// Bounded credentials keyed by tenant. Secrets deliberately implement neither
/// Debug nor Serialize. A token authorizes exactly one tenant, including default.
#[derive(Default)]
pub struct TenantTokens {
    entries: Vec<Credential>,
}
impl TenantTokens {
    /// Parse at most 64 KiB of JSON records `[{"tenant":"agent-a","token":"…"}]`.
    /// Unknown fields, duplicate tenants/tokens and invalid secrets are rejected.
    /// Parsing diagnostics never contain the source text or secret values.
    pub fn from_json(bytes: &[u8]) -> Result<Self, ReifyError> {
        if bytes.len() > 64 * 1024 {
            return Err(ReifyError::CapacityExceeded("tenant token configuration"));
        }
        let identities: Vec<Identity> = serde_json::from_slice(bytes).map_err(|_| {
            ReifyError::ProtocolViolation("invalid tenant token configuration".into())
        })?;
        if identities.is_empty() {
            return Err(ReifyError::ProtocolViolation(
                "empty tenant token configuration".into(),
            ));
        }
        let mut tokens = Self::default();
        for identity in identities {
            tokens.insert(identity.tenant, identity.token)?;
        }
        Ok(tokens)
    }
    /// Provision a unique tenant and a unique 16–256 character safe ASCII token.
    /// Rejection leaves the existing configuration intact.
    pub fn insert(&mut self, tenant: TenantId, token: String) -> Result<(), ReifyError> {
        if !(16..=256).contains(&token.len())
            || !token
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-._~".contains(&byte))
        {
            return Err(ReifyError::ProtocolViolation(
                "invalid tenant bearer token".into(),
            ));
        }
        let digest = blake3::hash(token.as_bytes());
        if self
            .entries
            .iter()
            .any(|entry| entry.identity.tenant == tenant || entry.digest == digest)
        {
            return Err(ReifyError::ProtocolViolation(
                "duplicate tenant identity".into(),
            ));
        }
        let reserved_default = usize::from(
            tenant != TenantId::default() && self.token_for(&TenantId::default()).is_none(),
        );
        if self.entries.len() + reserved_default >= MAX_TENANTS {
            return Err(ReifyError::CapacityExceeded("tenant identities"));
        }
        self.entries.push(Credential {
            identity: Identity { tenant, token },
            digest,
        });
        Ok(())
    }
    /// Consume this configuration into its explicitly provisioned records.
    /// This is a trusted configuration API; do not log the returned secrets.
    pub fn into_entries(self) -> impl Iterator<Item = (TenantId, String)> {
        self.entries
            .into_iter()
            .map(|entry| (entry.identity.tenant, entry.identity.token))
    }
    /// Borrow the secret belonging to this exact tenant, with no default fallback.
    /// Used only for the same tenant's authenticated companion connection.
    pub fn token_for(&self, tenant: &TenantId) -> Option<&str> {
        self.entries
            .iter()
            .find(|entry| &entry.identity.tenant == tenant)
            .map(|entry| entry.identity.token.as_str())
    }
    /// Create an execution context with only this tenant's exact credential.
    /// Unknown namespaces receive no secret; there is no default fallback.
    pub fn context_for(&self, tenant: &TenantId) -> TenantContext {
        TenantContext {
            namespace: tenant.clone(),
            token: self.token_for(tenant).map(str::to_owned),
        }
    }
    /// Verify a single bearer header and bind an optional selector to its identity.
    /// Unknown tokens and attempts to select another namespace return the same error.
    pub fn authenticate(&self, headers: &HeaderMap) -> Result<TenantId, ReifyError> {
        let selected = selector(headers)?;
        let mut values = headers.get_all("authorization").iter();
        let token = values
            .next()
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split_once(' '))
            .filter(|(scheme, token)| {
                scheme.eq_ignore_ascii_case("Bearer") && (16..=256).contains(&token.len())
            })
            .map(|(_, token)| token)
            .ok_or(ReifyError::TenantAccessDenied)?;
        if values.next().is_some() {
            return Err(ReifyError::TenantAccessDenied);
        }
        let digest = blake3::hash(token.as_bytes());
        // Compare hashes with BLAKE3's constant-time equality, without retaining
        // attacker-provided tokens or revealing a matching token prefix.
        let mut identity = None;
        for entry in &self.entries {
            if entry.digest == digest {
                identity = Some(&entry.identity.tenant);
            }
        }
        let tenant = identity.ok_or(ReifyError::TenantAccessDenied)?;
        if selected.as_ref().is_some_and(|selected| selected != tenant) {
            return Err(ReifyError::TenantAccessDenied);
        }
        Ok(tenant.clone())
    }
}
