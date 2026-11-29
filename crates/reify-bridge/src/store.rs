//! Tenant-scoped credentials with exact hosts and explicitly authorized origins.
use reify_core::tenant::TenantId;
use reify_core::{ReifyError, domain::AuthContext};
use std::{collections::HashMap, sync::Arc};
use tokio::sync::RwLock;
use url::Host;
/// Public session metadata; credential values are never serialized here.
#[derive(serde::Serialize)]
pub struct SessionInfo {
    /// Exact browser origin authorized by the user.
    pub origin: String,
    /// Time at which the shared session expires.
    pub expires_at: Option<chrono::DateTime<chrono::Utc>>,
    /// Additional exact origins explicitly authorized with this session.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub allowed_origins: Vec<String>,
}
/// Normalize a bare hostname/IPv4/bracketed IPv6 key, including IDNA.
pub fn normalize_domain(domain: &str) -> Result<String, ReifyError> {
    if domain.is_empty()
        || domain.trim() != domain
        || domain.contains(['/', '@', '?', '#'])
        || (domain.contains(':') && !domain.starts_with('['))
    {
        return Err(ReifyError::InvalidTargetUrl(
            "session keys must be bare domain names".into(),
        ));
    }
    Host::parse(domain.trim_end_matches('.'))
        .map(|host| host.to_string().to_ascii_lowercase())
        .map_err(|_| ReifyError::InvalidTargetUrl("invalid session domain".into()))
}
struct Session {
    auth: AuthContext,
    headers: Arc<HashMap<String, String>>,
    allowed_origins: Vec<String>,
}
type SessionEntries = HashMap<(TenantId, String), Arc<Session>>;
/// Thread-safe session-header bundles. No Debug implementation exposes secrets.
#[derive(Clone, Default)]
pub struct SessionStore {
    entries: Arc<RwLock<SessionEntries>>,
    tenant: TenantId,
}
impl SessionStore {
    /// Construct an empty store.
    pub fn new() -> Self {
        Self::default()
    }
    /// A view of the same vault confined to one exact namespace. All reads,
    /// writes, listing, expiry cleanup and revocations use this tenant only.
    pub fn for_tenant(&self, tenant: TenantId) -> Self {
        Self {
            entries: self.entries.clone(),
            tenant,
        }
    }
    /// Validate and install a bundle. Host aliases/subdomains do not inherit it.
    pub async fn insert(&self, domain: &str, auth: AuthContext) -> Result<(), ReifyError> {
        let domain = normalize_domain(domain)?;
        self.insert_key(domain, Vec::new(), auth).await
    }
    async fn insert_key(
        &self,
        key: String,
        allowed_origins: Vec<String>,
        auth: AuthContext,
    ) -> Result<(), ReifyError> {
        let headers = auth
            .to_headers()?
            .iter()
            .map(|(name, value)| {
                Ok((
                    name.to_string(),
                    std::str::from_utf8(value.as_bytes())
                        .map_err(|_| {
                            ReifyError::HeaderParseError(
                                "configured credential is not UTF-8".into(),
                            )
                        })?
                        .to_owned(),
                ))
            })
            .collect::<Result<_, ReifyError>>()?;
        let previous = self.entries.write().await.insert(
            (self.tenant.clone(), key),
            Arc::new(Session {
                auth,
                headers: Arc::new(headers),
                allowed_origins,
            }),
        );
        drop(previous);
        Ok(())
    }
    /// Store credentials for one exact HTTP(S) origin, including scheme and port.
    pub async fn insert_origin(
        &self,
        origin: &url::Url,
        auth: AuthContext,
    ) -> Result<(), ReifyError> {
        self.insert_origin_scoped(origin, &[], auth).await
    }
    /// Authorize additional exact HTTP(S) origins for this bundle. There is no
    /// inferred suffix or registrable-domain trust. Revoking/replacing the source
    /// session revokes/replaces its scope too. At most 32 extra origins are accepted.
    pub async fn insert_origin_scoped(
        &self,
        origin: &url::Url,
        allowed_origins: &[url::Url],
        auth: AuthContext,
    ) -> Result<(), ReifyError> {
        let key = http_origin(origin)?;
        if allowed_origins.len() > 32 {
            return Err(ReifyError::CapacityExceeded("session origin scope"));
        }
        let mut allowed_origins = allowed_origins
            .iter()
            .map(http_origin)
            .collect::<Result<Vec<_>, _>>()?;
        allowed_origins.retain(|origin| origin != &key);
        allowed_origins.sort();
        allowed_origins.dedup();
        self.insert_key(key, allowed_origins, auth).await
    }
    /// Read a live exact-origin bundle, then an exact bare-host bundle, then a
    /// uniquely authorized scoped bundle, always within this tenant. Present
    /// exact entries take precedence, including when expired.
    pub async fn auth_for_origin(&self, origin: &url::Url) -> Option<AuthContext> {
        let entries = self.entries.read().await;
        let entry = self.entry_for(&entries, origin)?;
        entry
            .auth
            .expires_at
            .is_none_or(|expiry| expiry > chrono::Utc::now())
            .then(|| entry.auth.clone())
    }
    /// List live browser sessions, removing expired credentials from memory.
    pub async fn origins(&self) -> Vec<SessionInfo> {
        let mut entries = self.entries.write().await;
        entries.retain(|(tenant, _), session| {
            tenant != &self.tenant
                || session
                    .auth
                    .expires_at
                    .is_none_or(|expiry| expiry > chrono::Utc::now())
        });
        let mut origins: Vec<_> = entries
            .iter()
            .filter(|((tenant, key), _)| tenant == &self.tenant && key.contains("://"))
            .map(|((_, origin), session)| SessionInfo {
                origin: origin.clone(),
                expires_at: session.auth.expires_at,
                allowed_origins: session.allowed_origins.clone(),
            })
            .collect();
        origins.sort_by(|a, b| a.origin.cmp(&b.origin));
        origins
    }
    /// Revoke only the explicitly shared browser origin.
    pub async fn remove_origin(&self, origin: &url::Url) {
        self.entries
            .write()
            .await
            .remove(&(self.tenant.clone(), origin.origin().ascii_serialization()));
    }
    /// Read a nonexpired bundle. Invalid names and expired bundles return None.
    pub async fn get(&self, domain: &str) -> Option<AuthContext> {
        let domain = normalize_domain(domain).ok()?;
        let entry = self
            .entries
            .read()
            .await
            .get(&(self.tenant.clone(), domain))
            .cloned()?;
        entry
            .auth
            .expires_at
            .is_none_or(|expiry| expiry > chrono::Utc::now())
            .then(|| entry.auth.clone())
    }
    /// Prepared headers for a validated URL: borrow its canonical host for lookup
    /// and avoid cloning/re-encoding the original credential maps on each forward.
    pub(crate) async fn headers_for(&self, url: &url::Url) -> Option<Arc<HashMap<String, String>>> {
        let entries = self.entries.read().await;
        let entry = self.entry_for(&entries, url)?;
        entry
            .auth
            .expires_at
            .is_none_or(|expiry| expiry > chrono::Utc::now())
            .then(|| entry.headers.clone())
    }
    fn entry_for<'a>(
        &self,
        entries: &'a SessionEntries,
        url: &url::Url,
    ) -> Option<&'a Arc<Session>> {
        let key = http_origin(url).ok()?;
        let host = url.host_str()?.trim_end_matches('.');
        if let Some(entry) = entries
            .get(&(self.tenant.clone(), key.clone()))
            .or_else(|| entries.get(&(self.tenant.clone(), host.to_owned())))
        {
            return Some(entry);
        }
        let now = chrono::Utc::now();
        let mut scoped = entries.iter().filter_map(|((tenant, _), entry)| {
            (tenant == &self.tenant
                && entry.allowed_origins.contains(&key)
                && entry.auth.expires_at.is_none_or(|expiry| expiry > now))
            .then_some(entry)
        });
        let entry = scoped.next()?;
        // Overlapping scopes must not choose credentials by HashMap iteration order.
        scoped.next().is_none().then_some(entry)
    }
    /// Remove a configured bundle.
    pub async fn remove(&self, domain: &str) -> Result<(), ReifyError> {
        let domain = normalize_domain(domain)?;
        let previous = self
            .entries
            .write()
            .await
            .remove(&(self.tenant.clone(), domain));
        drop(previous);
        Ok(())
    }
}

fn http_origin(url: &url::Url) -> Result<String, ReifyError> {
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(ReifyError::InvalidTargetUrl(
            "expected an HTTP(S) session origin".into(),
        ));
    }
    Ok(url.origin().ascii_serialization())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn prepared_headers_keep_exact_host_scope_and_replacement_semantics() {
        let store = SessionStore::new();
        let context = AuthContext {
            authorization_header: Some("Bearer first".into()),
            ..Default::default()
        };
        store.insert("EXAMPLE.com.", context).await.unwrap();
        let first = store
            .headers_for(&url::Url::parse("https://example.com./api").unwrap())
            .await
            .unwrap();
        let second = store
            .headers_for(&url::Url::parse("https://example.com").unwrap())
            .await
            .unwrap();
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(first["authorization"], "Bearer first");
        assert!(
            store
                .headers_for(&url::Url::parse("https://api.example.com").unwrap())
                .await
                .is_none()
        );
        store
            .insert(
                "example.com",
                AuthContext {
                    authorization_header: Some("Bearer second".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let updated = store
            .headers_for(&url::Url::parse("https://example.com").unwrap())
            .await
            .unwrap();
        assert_eq!(updated["authorization"], "Bearer second");
        assert_eq!(first["authorization"], "Bearer first");
        store.insert("[::1]", AuthContext::default()).await.unwrap();
        assert!(
            store
                .headers_for(&url::Url::parse("http://[::1]:9090").unwrap())
                .await
                .is_some()
        );
    }
}
