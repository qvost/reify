//! Native access to the companion's live, revocable credentials on loopback.
use reify_core::{ReifyError, domain::AuthContext};
use serde::Deserialize;
use url::Url;

/// Pooled native client; credentials and bearer tokens never implement Debug.
#[derive(Clone)]
pub struct BridgeClient {
    client: reqwest::Client,
    token: String,
    tenant: reify_core::tenant::TenantId,
    endpoint: Url,
}
impl BridgeClient {
    /// Enable companion integration when REIFY_BRIDGE_TOKEN is configured.
    pub fn from_env() -> Result<Option<Self>, ReifyError> {
        Self::from_env_for_tenant(&reify_core::tenant::TenantContext::default())
    }
    /// Enable the companion using this tenant's provisioned token when bridge
    /// integration is enabled. Named tenants without their own token fail before
    /// connecting; the ambient default token is never sent on their behalf.
    pub fn from_env_for_tenant(
        context: &reify_core::tenant::TenantContext,
    ) -> Result<Option<Self>, ReifyError> {
        std::env::var("REIFY_BRIDGE_TOKEN")
            .ok()
            .map(|ambient| {
                let token = match context.bearer_token() {
                    Some(token) => token.to_owned(),
                    None if context.namespace() == &reify_core::tenant::TenantId::default() => {
                        ambient
                    }
                    None => return Err(ReifyError::TenantAccessDenied),
                };
                let client = match std::env::var("REIFY_BRIDGE_ENDPOINT") {
                    Ok(endpoint) => Self::with_endpoint(
                        token,
                        Url::parse(&endpoint).map_err(|_| {
                            ReifyError::ExecutionError("invalid companion endpoint".into())
                        })?,
                    ),
                    Err(std::env::VarError::NotPresent) => Self::new(token),
                    Err(_) => Err(ReifyError::ExecutionError(
                        "invalid companion endpoint".into(),
                    )),
                };
                client.map(|client| client.for_tenant(context.namespace().clone()))
            })
            .transpose()
    }
    /// Connect to the fixed IPv4 loopback companion service on port 9099.
    pub fn new(token: String) -> Result<Self, ReifyError> {
        Self::with_endpoint(
            token,
            Url::parse("http://127.0.0.1:9099/")
                .map_err(|_| ReifyError::ExecutionError("invalid companion endpoint".into()))?,
        )
    }
    /// Validate an HTTP literal loopback origin before any companion request.
    pub fn validate_endpoint(endpoint: &Url) -> Result<(), ReifyError> {
        if endpoint.scheme() != "http"
            || !endpoint
                .host_str()
                .and_then(|host| {
                    host.trim_matches(['[', ']'])
                        .parse::<std::net::IpAddr>()
                        .ok()
                })
                .is_some_and(|ip| ip.is_loopback())
            || !endpoint.username().is_empty()
            || endpoint.password().is_some()
            || endpoint.path() != "/"
            || endpoint.query().is_some()
            || endpoint.fragment().is_some()
        {
            return Err(ReifyError::ExecutionError(
                "companion endpoint must be an HTTP loopback origin".into(),
            ));
        }
        Ok(())
    }
    /// Connect to an explicit HTTP loopback endpoint, including an ephemeral
    /// test port. Remote hosts, URL secrets, paths, queries and fragments fail.
    pub fn with_endpoint(token: String, endpoint: Url) -> Result<Self, ReifyError> {
        Self::validate_endpoint(&endpoint)?;
        if !(16..=256).contains(&token.len())
            || !token
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-._~".contains(&byte))
        {
            return Err(ReifyError::ExecutionError(
                "bridge token requires 16–256 safe ASCII characters".into(),
            ));
        }
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(std::time::Duration::from_secs(3))
            .build()
            .map_err(|_| ReifyError::ExecutionError("cannot construct companion client".into()))?;
        Ok(Self {
            client,
            token,
            tenant: Default::default(),
            endpoint,
        })
    }
    /// Bind all lookups to this namespace; the bridge must authenticate the
    /// token as exactly that tenant. There is no fallback to a default session.
    pub fn for_tenant(mut self, tenant: reify_core::tenant::TenantId) -> Self {
        self.tenant = tenant;
        self
    }
    /// Read current credentials for an exact origin, legacy host key or explicit
    /// session scope. Revoked/expired sessions return None; unavailable or
    /// unauthorized bridges fail without stale fallback.
    pub async fn auth_for(&self, url: &Url) -> Result<Option<AuthContext>, ReifyError> {
        if !matches!(url.scheme(), "http" | "https")
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return Err(ReifyError::InvalidTargetUrl(
                "expected an HTTP(S) session origin".into(),
            ));
        }
        let failed = || {
            ReifyError::ExecutionError(
                "cannot read companion session; run reify bridge with the same REIFY_BRIDGE_TOKEN"
                    .into(),
            )
        };
        let mut response = self
            .client
            .get(self.endpoint.join("session/auth").map_err(|_| failed())?)
            .bearer_auth(&self.token)
            .header(reify_core::tenant::TENANT_HEADER, self.tenant.as_str())
            .query(&[("origin", url.origin().ascii_serialization())])
            .send()
            .await
            .map_err(|_| failed())?
            .error_for_status()
            .map_err(|_| failed())?;
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| failed())? {
            if bytes.len() + chunk.len() > 1024 * 1024 {
                return Err(failed());
            }
            bytes.extend_from_slice(&chunk);
        }
        #[derive(Deserialize)]
        struct Session {
            auth: Option<AuthContext>,
        }
        let session: Session = serde_json::from_slice(&bytes).map_err(|_| failed())?;
        Ok(session.auth)
    }
}
