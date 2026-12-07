//! Server construction, production application builder, and per-target compilation gates.
use crate::{
    admission::{self, CompilationAdmission},
    failure, handler,
    healing::SelfHealingCoordinator,
    mount_token::MountTokens,
    proxy::UpstreamProxy,
    store::{CachedApp, PreparedApp, ServerStore, StoredApp},
};
use reify_core::profiles::local::LocalProfileCache;
use reify_core::profiles::registry::ProfileCatalog;
use reify_core::tenant::{MAX_TENANTS, TenantContext, TenantId, TenantTokens};
use reify_core::{ReifyError, cache::CacheKey, domain::Target};
use reify_probe::{ChromiumLaunchOptions, ProbeEngine};
use reify_synth::SynthEngine;
use reify_telemetry::{CompileStage, MountCacheOutcome, ReifyTelemetry, SpanOperation};
use std::{
    collections::HashMap,
    future::Future,
    net::SocketAddr,
    path::PathBuf,
    pin::Pin,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::Semaphore;

pub mod search_renderer;

pub(crate) const SEARCH_RENDER_BUDGET: Duration = Duration::from_secs(12);
static SEARCH_RENDER_SLOTS: std::sync::LazyLock<Semaphore> =
    std::sync::LazyLock::new(|| Semaphore::new(2));

// These unit fixtures exercise the same process-wide admission and retention pools.
#[cfg(test)]
static SEARCH_RENDER_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Injectable asynchronous compiler boundary; production and fixture builders use
/// the same mount and healing paths. No external mocking runtime is required.
pub trait AppBuilder: Send + Sync + 'static {
    /// Opt in to credential-free rendering of an observed, same-origin search GET.
    /// The proxy supplies already-fetched HTML and enforces a twelve-second deadline.
    /// Implementations must reject cross-origin traffic and all mutation methods.
    fn render_document(
        &self,
        _tenant: TenantContext,
        _url: url::Url,
        _html: Arc<str>,
        _budget: Duration,
    ) -> Pin<
        Box<
            dyn Future<Output = Result<Option<reify_probe::RenderedDocument>, ReifyError>>
                + Send
                + '_,
        >,
    > {
        Box::pin(async { Ok(None) })
    }
    /// Optional public-plan persistence. Disabled builders perform no disk I/O.
    fn local_profile_cache(&self) -> Option<LocalProfileCache> {
        None
    }
    /// Compile within a tenant boundary. The default accepts only the default
    /// namespace. Override for named tenants and bind all private state and
    /// companion/browser access to `tenant`, including forced live rebuilds.
    fn build_for_tenant(
        &self,
        tenant: TenantContext,
        target: Target,
        fresh: bool,
        telemetry: Option<ReifyTelemetry>,
    ) -> Pin<Box<dyn Future<Output = Result<CachedApp, ReifyError>> + Send + '_>> {
        if tenant.namespace() != &TenantId::default() {
            return Box::pin(async { Err(ReifyError::TenantAccessDenied) });
        }
        if fresh {
            self.build_live_with_telemetry(target, telemetry)
        } else {
            self.build_with_telemetry(target, telemetry)
        }
    }
    /// Probe and synthesize an isolated application, returning no partial writes.
    fn build(
        &self,
        target: Target,
    ) -> Pin<Box<dyn Future<Output = Result<CachedApp, ReifyError>> + Send + '_>>;
    /// Build with optional telemetry supplied by the owning server.
    fn build_with_telemetry(
        &self,
        target: Target,
        _telemetry: Option<ReifyTelemetry>,
    ) -> Pin<Box<dyn Future<Output = Result<CachedApp, ReifyError>> + Send + '_>> {
        self.build(target)
    }
    /// Force discovery for a fresh request or recovery after upstream drift.
    fn build_live(
        &self,
        target: Target,
    ) -> Pin<Box<dyn Future<Output = Result<CachedApp, ReifyError>> + Send + '_>> {
        self.build(target)
    }
    /// Force a live build with optional telemetry supplied by the owning server.
    fn build_live_with_telemetry(
        &self,
        target: Target,
        _telemetry: Option<ReifyTelemetry>,
    ) -> Pin<Box<dyn Future<Output = Result<CachedApp, ReifyError>> + Send + '_>> {
        self.build_live(target)
    }
}
/// Production Chromium probe plus deterministic synth compiler.
pub struct BrowserAppBuilder {
    probe: Arc<ProbeEngine>,
    synth: Arc<SynthEngine>,
    slots: Arc<Semaphore>,
    profiles_enabled: bool,
    community_profiles: Arc<ProfileCatalog>,
    local_profiles: Option<LocalProfileCache>,
    render_search: bool,
    renderer: Arc<search_renderer::SearchRenderer>,
}
impl BrowserAppBuilder {
    /// Limit live build pipelines to two across bootstrap and recovery.
    /// Blocking synthesis retains its slot through worker completion; physical
    /// browser reaping can lag cancellation of the owning probe future.
    pub fn new(probe: Arc<ProbeEngine>, synth: Arc<SynthEngine>) -> Self {
        Self {
            renderer: Arc::new(search_renderer::SearchRenderer::new(
                probe.chromium_options().clone(),
            )),
            probe,
            synth,
            slots: Arc::new(Semaphore::new(2)),
            profiles_enabled: true,
            community_profiles: Arc::default(),
            local_profiles: LocalProfileCache::user_cache(),
            render_search: false,
        }
    }
    /// Enable the bounded credential-free CSR search renderer.
    pub fn with_render_search(mut self, enabled: bool) -> Self {
        self.render_search = enabled;
        self
    }
    /// Enable or bypass all profile catalogs for every cache miss.
    pub fn with_profiles(mut self, enabled: bool) -> Self {
        self.profiles_enabled = enabled;
        self
    }
    /// Override the dedicated cache directory/policy, or disable disk persistence.
    pub fn with_local_profile_cache(mut self, cache: Option<LocalProfileCache>) -> Self {
        self.local_profiles = cache;
        self
    }
    /// Supply an explicitly verified offline community catalog. Embedded plans
    /// retain precedence; fresh mounts and live recovery bypass both catalogs.
    pub fn with_community_profiles(mut self, catalog: Arc<ProfileCatalog>) -> Self {
        self.community_profiles = catalog;
        self
    }
}
impl AppBuilder for BrowserAppBuilder {
    fn render_document(
        &self,
        tenant: TenantContext,
        url: url::Url,
        html: Arc<str>,
        budget: Duration,
    ) -> Pin<
        Box<
            dyn Future<Output = Result<Option<reify_probe::RenderedDocument>, ReifyError>>
                + Send
                + '_,
        >,
    > {
        Box::pin(
            self.renderer
                .render(tenant, url, html, budget, self.render_search),
        )
    }
    fn local_profile_cache(&self) -> Option<LocalProfileCache> {
        self.profiles_enabled
            .then(|| self.local_profiles.clone())
            .flatten()
    }
    fn build_for_tenant(
        &self,
        tenant: TenantContext,
        target: Target,
        fresh: bool,
        telemetry: Option<ReifyTelemetry>,
    ) -> Pin<Box<dyn Future<Output = Result<CachedApp, ReifyError>> + Send + '_>> {
        Box::pin(async move {
            let scoped = Self {
                probe: Arc::new(self.probe.for_tenant(tenant)),
                synth: self.synth.clone(),
                slots: self.slots.clone(),
                profiles_enabled: self.profiles_enabled,
                community_profiles: self.community_profiles.clone(),
                // ServerStore already decided restoration in publication order.
                local_profiles: None,
                render_search: self.render_search,
                renderer: self.renderer.clone(),
            };
            if fresh {
                scoped.build_live_with_telemetry(target, telemetry).await
            } else {
                scoped.build_with_telemetry(target, telemetry).await
            }
        })
    }
    fn build(
        &self,
        target: Target,
    ) -> Pin<Box<dyn Future<Output = Result<CachedApp, ReifyError>> + Send + '_>> {
        self.build_with_telemetry(target, None)
    }
    fn build_with_telemetry(
        &self,
        target: Target,
        telemetry: Option<ReifyTelemetry>,
    ) -> Pin<Box<dyn Future<Output = Result<CachedApp, ReifyError>> + Send + '_>> {
        Box::pin(async move {
            if self.profiles_enabled {
                if let Some(cache) = self.local_profile_cache()
                    && let Ok(permit) = self.slots.clone().try_acquire_owned()
                {
                    let requested = target.clone();
                    let loaded = admission::blocking(permit, move || {
                        crate::store::load_local_profile(&cache, requested)
                            .map(|entry| entry.map(|entry| entry.app().as_ref().clone()))
                    })
                    .await;
                    if let Ok(Ok(Some(app))) = loaded {
                        return Ok(app);
                    }
                }
                if let Some((_, app)) = prewarmed_app(target.clone())? {
                    return Ok(app);
                }
                if let Some((_, app)) = community_app(target.clone(), &self.community_profiles) {
                    return Ok(app);
                }
            }
            self.build_live_with_telemetry(target, telemetry).await
        })
    }
    fn build_live(
        &self,
        target: Target,
    ) -> Pin<Box<dyn Future<Output = Result<CachedApp, ReifyError>> + Send + '_>> {
        self.build_live_with_telemetry(target, None)
    }
    fn build_live_with_telemetry(
        &self,
        target: Target,
        telemetry: Option<ReifyTelemetry>,
    ) -> Pin<Box<dyn Future<Output = Result<CachedApp, ReifyError>> + Send + '_>> {
        Box::pin(async move {
            let permit = self
                .slots
                .clone()
                .acquire_owned()
                .await
                .map_err(|_| failure("compiler closed"))?;
            let capture_started = telemetry.as_ref().map(|_| Instant::now());
            let capture = self.probe.probe(&target, Duration::from_secs(30)).await;
            if let (Some(telemetry), Some(started)) = (&telemetry, capture_started) {
                telemetry.record_compile(CompileStage::Capture, started.elapsed(), capture.is_ok());
            }
            let output = capture?;
            let synth = self.synth.clone();
            let synthesis_telemetry = telemetry.clone();
            admission::blocking(permit, move || {
                let started = synthesis_telemetry.as_ref().map(|_| Instant::now());
                let synthesize = || {
                    synth.synthesize_with_documents(
                        &target,
                        &output.frames,
                        &output.auth,
                        &output.final_url,
                        &output.documents,
                    )
                };
                let compiled = match synthesis_telemetry
                    .as_ref()
                    .and_then(|telemetry| telemetry.span(SpanOperation::Synthesis))
                {
                    Some(span) => span.in_scope(synthesize),
                    None => synthesize(),
                };
                if let (Some(telemetry), Some(started)) = (&synthesis_telemetry, started) {
                    telemetry.record_compile(
                        CompileStage::Synthesis,
                        started.elapsed(),
                        compiled.is_ok(),
                    );
                }
                let compiled = compiled?;
                Ok(CachedApp {
                    target,
                    tools: compiled.tools,
                    auth: output.auth,
                    created_at: Instant::now(),
                    ttl: Duration::from_secs(300),
                    rendered_document: output.rendered_document,
                })
            })
            .await
            .map_err(|_| failure("synthesis worker failed"))?
        })
    }
}
/// Render an already-fetched public search shell only when `REIFY_RENDER_SEARCH=1`.
/// A fresh browser has no bridge credentials; intercepted traffic is GET-only,
/// exact-origin, and stripped of cookies and authorization. The entire operation
/// has a twelve-second cap and two shared admission slots, with no waiting queue.
pub async fn render_search_document(
    url: url::Url,
    html: Arc<str>,
    budget: Duration,
) -> Result<Option<reify_probe::RenderedDocument>, ReifyError> {
    render_search_document_with_policy(
        url,
        html,
        budget,
        std::env::var("REIFY_RENDER_SEARCH").ok().as_deref() == Some("1"),
    )
    .await
}

/// Render a public search shell only when the owning builder explicitly enables it.
pub async fn render_search_document_with_policy(
    url: url::Url,
    html: Arc<str>,
    budget: Duration,
    enabled: bool,
) -> Result<Option<reify_probe::RenderedDocument>, ReifyError> {
    render_search_document_with_chromium(url, html, budget, enabled, None).await
}

/// Render with an explicit executable override, falling back to discovery only when absent.
/// Chromium's platform sandbox remains enabled.
pub async fn render_search_document_with_chromium(
    url: url::Url,
    html: Arc<str>,
    budget: Duration,
    enabled: bool,
    chromium: Option<PathBuf>,
) -> Result<Option<reify_probe::RenderedDocument>, ReifyError> {
    render_search_document_with_options(
        url,
        html,
        budget,
        enabled,
        ChromiumLaunchOptions {
            executable: chromium,
            ..ChromiumLaunchOptions::default()
        },
    )
    .await
}

/// Render with the owning probe's complete executable and sandbox configuration.
pub async fn render_search_document_with_options(
    url: url::Url,
    html: Arc<str>,
    budget: Duration,
    enabled: bool,
    chromium: ChromiumLaunchOptions,
) -> Result<Option<reify_probe::RenderedDocument>, ReifyError> {
    render_search_document_inner(url, html, budget, enabled, chromium, None).await
}

async fn render_search_document_inner(
    url: url::Url,
    html: Arc<str>,
    budget: Duration,
    enabled: bool,
    chromium: ChromiumLaunchOptions,
    pool: Option<&reify_probe::process::BrowserPool>,
) -> Result<Option<reify_probe::RenderedDocument>, ReifyError> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use reify_probe::{cdp::CdpClient, process::ChromiumProcess};
    use serde_json::json;
    if !enabled {
        return Ok(None);
    }
    let Ok(_permit) = SEARCH_RENDER_SLOTS.try_acquire() else {
        return Ok(None);
    };
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || html.len() > 4 * 1024 * 1024
        || reify_core::html::is_challenge_html(200, &html)
    {
        return Ok(None);
    }
    let budget = budget.min(SEARCH_RENDER_BUDGET);
    tokio::time::timeout(budget, async {
        let mut lease = match pool {
            Some(pool) => Some(pool.acquire().await?),
            None => None,
        };
        // Any cancellation or error after acquisition retires this process.
        if let Some(lease) = &mut lease { lease.context_opening(); }
        let browser = if lease.is_none() { Some(ChromiumProcess::launch_with_options(chromium).await?) } else { None };
        let endpoint = match (&lease, &browser) {
            (Some(lease), _) => lease.endpoint()?,
            (_, Some(browser)) => browser.endpoint(),
            _ => return Err(failure("renderer browser unavailable")),
        };
        let client = reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none()).timeout(budget).build().map_err(|_| failure("renderer HTTP client unavailable"))?;
        let mut cdp = CdpClient::connect(endpoint.as_str()).await?;
        let mut events = cdp.take_events().ok_or_else(|| failure("renderer events unavailable"))?;
        let created = cdp.command("Target.createBrowserContext", json!({}), None).await?;
        let context = created["browserContextId"].as_str().ok_or_else(|| failure("renderer context unavailable"))?;
        let result = async {
        let created = cdp.command("Target.createTarget", json!({"url":"about:blank", "browserContextId":context}), None).await?;
        let target = created["targetId"].as_str().ok_or_else(|| failure("renderer target unavailable"))?;
        let attached = cdp.command("Target.attachToTarget", json!({"targetId":target, "flatten":true}), None).await?;
        let session = attached["sessionId"].as_str().ok_or_else(|| failure("renderer session unavailable"))?;
        cdp.command("Page.enable", json!({}), Some(session)).await?;
        cdp.command("Network.enable", json!({}), Some(session)).await?;
        cdp.command("Network.setBypassServiceWorker", json!({"bypass":true}), Some(session)).await?;
        cdp.command("Network.setCacheDisabled", json!({"cacheDisabled":true}), Some(session)).await?;
        // Block popups, workers, frames and all connections not mediated by Fetch.
        cdp.command("Page.addScriptToEvaluateOnNewDocument", json!({"source":
            "window.open=()=>null;for(const k of ['Worker','SharedWorker','WebSocket','EventSource','RTCPeerConnection'])Object.defineProperty(window,k,{value:undefined});navigator.serviceWorker?.register&&(navigator.serviceWorker.register=()=>Promise.reject());"
        }), Some(session)).await?;
        cdp.command("Fetch.enable", json!({"patterns":[{"urlPattern":"*","requestStage":"Request"}],"handleAuthRequests":true}), Some(session)).await?;
        let navigation = cdp.command("Page.navigate", json!({"url":url.as_str()}), Some(session));
        tokio::pin!(navigation);
        let mut navigated = false;
        let mut supplied = false;
        let mut requests = 0usize;
        let mut resource_bytes = 0usize;
        let mut loaded = false;
        let mut ticks = tokio::time::interval(Duration::from_millis(100));
        let mut previous = String::new();
        let mut stable_since = Instant::now();
        loop {
            tokio::select! {
                result = &mut navigation, if !navigated => { result?; navigated = true; }
                event = events.recv() => {
                    let Some(event) = event else { return Err(failure("renderer disconnected")); };
                    if event.session_id.as_deref() != Some(session) { continue; }
                    if event.method == "Fetch.authRequired" {
                        cdp.command("Fetch.continueWithAuth", json!({"requestId":event.params["requestId"],"authChallengeResponse":{"response":"CancelAuth"}}), Some(session)).await?;
                    } else if event.method == "Fetch.requestPaused" {
                        requests += 1;
                        if requests > 128 { return Ok(None); }
                        let request = &event.params["request"];
                        let destination = request["url"].as_str().and_then(|s| url::Url::parse(s).ok());
                        let allowed = destination.as_ref().is_some_and(|next| next.origin() == url.origin() && next.username().is_empty() && next.password().is_none()) && request["method"] == "GET";
                        let document = event.params["resourceType"] == "Document";
                        let id = &event.params["requestId"];
                        if !supplied && document && destination.as_ref() == Some(&url) && allowed {
                            supplied = true;
                            cdp.command("Fetch.fulfillRequest", json!({"requestId":id,"responseCode":200,"responseHeaders":[{"name":"Content-Type","value":"text/html; charset=utf-8"},{"name":"Content-Security-Policy","value":"default-src 'self'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; connect-src 'self'; frame-src 'none'; worker-src 'none'; object-src 'none'; form-action 'none'; base-uri 'self'"}],"body":STANDARD.encode(html.as_bytes())}), Some(session)).await?;
                        } else if allowed && !document {
                            // Chromium ignores Cookie overrides in continueRequest.
                            // Fetch resources natively so no browser credentials can leave.
                            let destination = destination.ok_or_else(|| failure("renderer resource URL unavailable"))?;
                            let mut response = client.get(destination).send().await.map_err(|_| failure("renderer resource request failed"))?;
                            let status = response.status().as_u16();
                            if (300..400).contains(&status) || response.content_length().is_some_and(|size| size > 4 * 1024 * 1024) { return Ok(None); }
                            let mime = response.headers().get(http::header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("application/octet-stream").to_owned();
                            let mut bytes = Vec::new();
                            while let Some(chunk) = response.chunk().await.map_err(|_| failure("renderer resource read failed"))? {
                                resource_bytes = resource_bytes.saturating_add(chunk.len());
                                if bytes.len().saturating_add(chunk.len()) > 4 * 1024 * 1024 || resource_bytes > 16 * 1024 * 1024 { return Ok(None); }
                                bytes.extend_from_slice(&chunk);
                            }
                            if mime.starts_with("text/html") && reify_core::html::is_challenge_html(status, &String::from_utf8_lossy(&bytes)) { return Ok(None); }
                            cdp.command("Fetch.fulfillRequest", json!({"requestId":id,"responseCode":status,"responseHeaders":[{"name":"Content-Type","value":mime}],"body":STANDARD.encode(bytes)}), Some(session)).await?;
                        } else {
                            cdp.command("Fetch.failRequest", json!({"requestId":id,"errorReason":"BlockedByClient"}), Some(session)).await?;
                        }
                    } else if event.method == "Page.loadEventFired" { loaded = true; }
                }
                _ = ticks.tick(), if loaded => {
                    let snapshot = cdp.command("Runtime.evaluate", json!({"returnByValue":true,"expression":r#"(()=>{const root=document.querySelector('main,[role=main],article')||document.body;let remaining=524000,nodes=0;const esc=s=>s.replace(/&/g,'&amp;').replace(/</g,'&lt;').replace(/>/g,'&gt;').replace(/"/g,'&quot;');const walk=(n,depth=0)=>{if(depth>48||++nodes>16384||remaining<=0)return '';if(n.nodeType===3){const t=esc(n.textContent.slice(0,remaining/4));remaining-=new TextEncoder().encode(t).length;return t;}if(n.nodeType!==1||['SCRIPT','STYLE','NOSCRIPT','IFRAME','INPUT','TEXTAREA'].includes(n.tagName)||n.hidden||getComputedStyle(n).display==='none'||getComputedStyle(n).visibility==='hidden')return '';const tag=n.tagName.toLowerCase();const href=n.tagName==='A'?` href="${esc((n.getAttribute('href')||'').slice(0,2048))}"`:'';const search=n.id==='search-results'?` id="search-results"${(n.getAttribute('aria-busy')||'').trim().toLowerCase()==='true'?' aria-busy="true"':''}`:'';const summary=n.classList.contains('search-summary')?' class="search-summary"':'';const open=`<${tag}${href}${search}${summary}>`,close=`</${tag}>`;remaining-=new TextEncoder().encode(open+close).length;if(remaining<0)return '';let text='';for(const child of n.childNodes)text+=walk(child,depth+1);return open+text+close;};return {url:location.href,html:walk(root)};})()"#}), Some(session)).await?;
                    let value = &snapshot["result"]["value"];
                    let final_url = value["url"].as_str().and_then(|url| url::Url::parse(url).ok());
                    let rendered = value["html"].as_str().unwrap_or_default();
                    if final_url.as_ref() != Some(&url) || rendered.len() > 512 * 1024 { return Ok(None); }
                    let document = reify_core::html::Document::parse(rendered.as_bytes(), &url)?;
                    let ready = crate::proxy::search_content_complete(&document, &url);
                    if rendered != previous {
                        previous = rendered.to_owned();
                        stable_since = Instant::now();
                    } else if ready && stable_since.elapsed() >= Duration::from_millis(300) {
                        return Ok(Some(reify_probe::RenderedDocument { url, html: Arc::from(rendered) }));
                    }
                }
            }
        }
        }.await;
        if result.is_ok() {
            cdp.command("Target.disposeBrowserContext", json!({"browserContextId":context}), None).await?;
            if let Some(lease) = &mut lease { lease.context_disposed(); }
        }
        result
    }).await.map_err(|_| failure("search rendering deadline exceeded"))?
}

/// Build an embedded service plan without starting Chromium or accessing a network.
pub fn prewarmed_app(target: Target) -> Result<Option<(&'static str, CachedApp)>, ReifyError> {
    if target.is_document_goal() {
        return Ok(None);
    }
    crate::store::warm_profiles()?;
    let Some((profile, tools)) = reify_core::profiles::for_target(&target)? else {
        return Ok(None);
    };
    Ok(Some((
        profile.name,
        CachedApp {
            target,
            tools,
            auth: Default::default(),
            created_at: Instant::now(),
            ttl: Duration::from_secs(300),
            rendered_document: None,
        },
    )))
}
/// Resolve an authenticated community plan without network or filesystem work.
/// Exact-domain selection rechecks expiry and caps the ordinary mount TTL.
pub fn community_app(target: Target, catalog: &ProfileCatalog) -> Option<(&str, CachedApp)> {
    if target.is_document_goal() {
        return None;
    }
    let started = Instant::now();
    let now = chrono::Utc::now();
    let (profile, tools) = catalog.for_target(&target, now)?;
    let ttl = profile
        .expires_at()
        .signed_duration_since(now)
        .to_std()
        .ok()?
        .min(Duration::from_secs(300));
    Some((
        profile.name(),
        CachedApp {
            target,
            tools,
            auth: Default::default(),
            created_at: started,
            ttl,
            rendered_document: None,
        },
    ))
}
pub(crate) struct State {
    pub tenant: TenantContext,
    pub store: ServerStore,
    pub builder: Arc<dyn AppBuilder>,
    pub healing: SelfHealingCoordinator,
    pub proxy: std::sync::OnceLock<UpstreamProxy>,
    admission: CompilationAdmission,
    tokens: MountTokens,
    pub origins: Vec<String>,
    pub telemetry: Option<ReifyTelemetry>,
}
impl State {
    pub async fn mount(&self, target: Target) -> Result<MountedGeneration, ReifyError> {
        self.mount_with_policy(target, false).await
    }
    pub async fn mount_with_policy(
        &self,
        target: Target,
        fresh: bool,
    ) -> Result<MountedGeneration, ReifyError> {
        tokio::time::timeout(Duration::from_secs(45), self.mount_inner(target, fresh))
            .await
            .map_err(|_| failure("website compilation timed out"))?
    }
    async fn mount_inner(
        &self,
        target: Target,
        fresh: bool,
    ) -> Result<MountedGeneration, ReifyError> {
        let target = Target::from_url_with_allowed_api_hosts(
            target.url,
            target.goal,
            target.allowed_api_hosts,
        )?;
        if !target.url.username().is_empty() || target.url.password().is_some() {
            return Err(failure("URL credentials are not supported"));
        }
        let domain_key = CacheKey::from_target(&target);
        let document_key = CacheKey::from_document(&target);
        if !fresh && let Some(mount) = self.cached_mount(&target, document_key, domain_key).await {
            if let Some(telemetry) = &self.telemetry {
                telemetry.record_mount_cache(MountCacheOutcome::Hit);
            }
            return Ok(mount);
        }
        let _compilation = self.admission.enter(domain_key).await?;
        if !fresh && let Some(mount) = self.cached_mount(&target, document_key, domain_key).await {
            if let Some(telemetry) = &self.telemetry {
                telemetry.record_mount_cache(MountCacheOutcome::Hit);
            }
            return Ok(mount);
        }
        if let Some(telemetry) = &self.telemetry {
            telemetry.record_mount_cache(if fresh {
                MountCacheOutcome::Bypass
            } else {
                MountCacheOutcome::Miss
            });
        }
        let started = self.telemetry.as_ref().map(|_| Instant::now());
        let build = self.build_mount(target, fresh, document_key, domain_key);
        let result = match self
            .telemetry
            .as_ref()
            .and_then(|telemetry| telemetry.span(SpanOperation::ColdMount))
        {
            Some(span) => {
                use tracing::Instrument;
                build.instrument(span).await
            }
            None => build.await,
        };
        if let (Some(telemetry), Some(started)) = (&self.telemetry, started) {
            telemetry.record_compile(CompileStage::ColdMount, started.elapsed(), result.is_ok());
        }
        result
    }
    async fn build_mount(
        &self,
        target: Target,
        fresh: bool,
        document_key: CacheKey,
        domain_key: CacheKey,
    ) -> Result<MountedGeneration, ReifyError> {
        if !fresh && let Some(entry) = self.store.restore_local(&target).await? {
            let key = entry.app().key();
            return Ok(MountedGeneration {
                key,
                token: self.tokens.issue(key),
                entry,
                cache_hit: true,
            });
        }
        let requested = target.clone();
        let telemetry = self.telemetry.clone();
        let built = self
            .builder
            .build_for_tenant(self.tenant.clone(), target, fresh, telemetry)
            .await?;
        let key = built.key();
        if built.target != requested || !built.valid_for(key) {
            return Err(failure("compiler returned an invalid tool mount"));
        }
        let entry = self
            .store
            .install(
                key,
                built,
                (fresh && key == domain_key).then_some(document_key),
            )
            .await?;
        Ok(MountedGeneration {
            key,
            token: self.tokens.issue(key),
            entry,
            cache_hit: false,
        })
    }
    async fn cached_mount(
        &self,
        target: &Target,
        document_key: CacheKey,
        domain_key: CacheKey,
    ) -> Option<MountedGeneration> {
        let (key, entry) = self.store.first_fresh([document_key, domain_key]).await?;
        if target.is_document_goal()
            && entry
                .app()
                .tools
                .iter()
                .any(|tool| !tool.execution_mode.is_document())
        {
            return None;
        }
        Some(MountedGeneration {
            key,
            token: self.tokens.issue(key),
            entry,
            cache_hit: true,
        })
    }
    pub fn resolve(&self, token: &str) -> Option<CacheKey> {
        self.tokens.resolve(token)
    }
    pub async fn compose_workflow(
        &self,
        source: MountedGeneration,
        recipe: reify_core::domain::workflow::WorkflowRecipe,
    ) -> Result<MountedGeneration, ReifyError> {
        let (key, entry) = self
            .store
            .install_workflow_for_entry(source.entry.clone(), recipe)
            .await?;
        Ok(MountedGeneration {
            key,
            token: self.tokens.issue(key),
            entry,
            cache_hit: false,
        })
    }
}

/// Internal receipt pins definitions and metadata to the selected generation,
/// even when a concurrent trusted preload or healer replaces the installed row.
pub(crate) struct MountedGeneration {
    key: CacheKey,
    pub token: String,
    entry: Arc<StoredApp>,
    cache_hit: bool,
}
impl MountedGeneration {
    pub(crate) fn prepared(&self) -> Result<Option<Arc<PreparedApp>>, ReifyError> {
        self.entry.prepared()
    }

    fn into_public(self) -> MountedApp {
        MountedApp {
            key: self.key,
            token: self.token,
            app: self.entry.app().clone(),
            cache_hit: self.cache_hit,
        }
    }
}
/// Immutable result of resolving or compiling a mounted application.
#[derive(Clone)]
pub struct MountedApp {
    /// Domain or document compilation identity, scoped to the goal.
    pub key: CacheKey,
    /// Opaque per-server routing token for MCP request metadata.
    pub token: String,
    /// Shared application snapshot.
    pub app: Arc<CachedApp>,
    /// True when this request reused a previously compiled mount.
    pub cache_hit: bool,
}
/// Clonable gateway with isolated tenant state and explicit request identities.
#[derive(Clone)]
pub struct ReifyServer {
    pub(crate) state: Arc<State>,
    tenants: Arc<Mutex<HashMap<TenantId, Arc<State>>>>,
    tenant_tokens: Option<Arc<TenantTokens>>,
}
// Recovery must use the same namespace as foreground compilation. The wrapper
// also keeps third-party builders' tenant-aware hooks intact on live rebuilds.
struct TenantBuilder {
    tenant: TenantContext,
    inner: Arc<dyn AppBuilder>,
}
impl AppBuilder for TenantBuilder {
    fn build(
        &self,
        target: Target,
    ) -> Pin<Box<dyn Future<Output = Result<CachedApp, ReifyError>> + Send + '_>> {
        self.inner
            .build_for_tenant(self.tenant.clone(), target, false, None)
    }
    fn build_live(
        &self,
        target: Target,
    ) -> Pin<Box<dyn Future<Output = Result<CachedApp, ReifyError>> + Send + '_>> {
        self.inner
            .build_for_tenant(self.tenant.clone(), target, true, None)
    }
}
fn tenant_healing(
    store: &ServerStore,
    builder: &Arc<dyn AppBuilder>,
    tenant: TenantContext,
) -> SelfHealingCoordinator {
    SelfHealingCoordinator::new(
        store.clone(),
        Arc::new(TenantBuilder {
            tenant,
            inner: builder.clone(),
        }),
        Duration::from_secs(30),
    )
}
impl ReifyServer {
    /// Construct the production server without starting any background tasks.
    pub fn new(probe: Arc<ProbeEngine>, synth: Arc<SynthEngine>) -> Self {
        let _ = crate::store::warm_profiles();
        Self::with_builder(Arc::new(BrowserAppBuilder::new(probe, synth)))
    }
    /// Construct with an alternate real/fixture application builder.
    pub fn with_builder(builder: Arc<dyn AppBuilder>) -> Self {
        Self::with_builder_and_store(builder, ServerStore::new())
    }
    /// Construct with a trusted shared store and its explicit positive limits.
    /// The supplied store belongs to the default tenant. Tenant-aware builders
    /// must keep any private state isolated via `AppBuilder::build_for_tenant`.
    pub fn with_builder_and_store(builder: Arc<dyn AppBuilder>, store: ServerStore) -> Self {
        let store = store.with_local_profile_cache(builder.local_profile_cache());
        let healing = tenant_healing(&store, &builder, TenantContext::default());
        Self {
            state: Arc::new(State {
                tenant: TenantContext::default(),
                store,
                builder,
                healing,
                proxy: std::sync::OnceLock::new(),
                admission: CompilationAdmission::default(),
                tokens: MountTokens::new(),
                origins: vec![],
                telemetry: None,
            }),
            tenants: Arc::new(Mutex::new(HashMap::new())),
            tenant_tokens: None,
        }
    }
    fn ensure_unpartitioned(&self) -> Result<(), ReifyError> {
        if !self
            .tenants
            .lock()
            .map_err(|_| failure("tenant registry unavailable"))?
            .is_empty()
        {
            return Err(failure(
                "configure the gateway before creating tenant partitions",
            ));
        }
        Ok(())
    }
    /// Require an explicitly provisioned bearer identity on every HTTP request.
    /// An optional X-Reify-Tenant must match that token's fixed namespace.
    /// Configure before cloning, mounting or constructing a router.
    pub fn with_tenant_tokens(mut self, tokens: TenantTokens) -> Result<Self, ReifyError> {
        self.ensure_unpartitioned()?;
        let state = Arc::get_mut(&mut self.state)
            .ok_or_else(|| failure("configure tenant tokens before sharing the server"))?;
        state.tenant = tokens.context_for(&TenantId::default());
        state.store = state.store.clone().with_local_profile_cache(None);
        state.healing = tenant_healing(&state.store, &state.builder, state.tenant.clone());
        self.tenant_tokens = Some(Arc::new(tokens));
        Ok(self)
    }
    pub(crate) fn request_tenant(&self, headers: &http::HeaderMap) -> Result<TenantId, ReifyError> {
        match &self.tenant_tokens {
            Some(tokens) => tokens.authenticate(headers),
            None => {
                if headers.contains_key("authorization") {
                    return Err(ReifyError::TenantAccessDenied);
                }
                TenantId::from_headers(headers)
            }
        }
    }
    pub(crate) fn tenant_state(&self, tenant: &TenantId) -> Result<Arc<State>, ReifyError> {
        if tenant == self.state.tenant.namespace() {
            return Ok(self.state.clone());
        }
        let mut tenants = self
            .tenants
            .lock()
            .map_err(|_| failure("tenant registry unavailable"))?;
        if let Some(state) = tenants.get(tenant) {
            return Ok(state.clone());
        }
        if tenants.len() >= MAX_TENANTS - 1 {
            return Err(ReifyError::CapacityExceeded("tenant partitions"));
        }
        let store = self.state.store.partition();
        let context = self.tenant_tokens.as_ref().map_or_else(
            || TenantContext::new(tenant.clone()),
            |tokens| tokens.context_for(tenant),
        );
        let healing = tenant_healing(&store, &self.state.builder, context.clone());
        let state = Arc::new(State {
            tenant: context,
            store,
            builder: self.state.builder.clone(),
            healing,
            proxy: std::sync::OnceLock::new(),
            admission: self.state.admission.partition(),
            tokens: MountTokens::new(),
            origins: self.state.origins.clone(),
            telemetry: self.state.telemetry.clone(),
        });
        tenants.insert(tenant.clone(), state.clone());
        Ok(state)
    }
    /// Permit browser Origin values. Default rejects every present Origin.
    /// Configure before cloning/constructing a router; shared state is immutable.
    pub fn with_allowed_origins(mut self, origins: Vec<String>) -> Result<Self, ReifyError> {
        self.ensure_unpartitioned()?;
        let state = Arc::get_mut(&mut self.state)
            .ok_or_else(|| failure("configure origins before sharing the server"))?;
        for origin in &origins {
            let url = url::Url::parse(origin).map_err(|_| failure("invalid allowed origin"))?;
            if url.origin().ascii_serialization() != *origin
                || !matches!(url.scheme(), "http" | "https")
            {
                return Err(failure("allowed origins must be canonical HTTP origins"));
            }
        }
        state.origins = origins;
        Ok(self)
    }
    /// Enable OTLP export, Prometheus scraping, and request instrumentation.
    /// Configure before cloning the server or constructing a router.
    pub fn with_telemetry(mut self, telemetry: ReifyTelemetry) -> Result<Self, ReifyError> {
        self.ensure_unpartitioned()?;
        let state = Arc::get_mut(&mut self.state)
            .ok_or_else(|| failure("configure telemetry before sharing the server"))?;
        state.telemetry = telemetry.is_enabled().then_some(telemetry);
        Ok(self)
    }
    /// Resolve a BLAKE3 cache entry or compile it once, sharing the HTTP handler path.
    pub async fn mount(&self, target: Target) -> Result<MountedApp, ReifyError> {
        self.state
            .mount(target)
            .await
            .map(MountedGeneration::into_public)
    }
    /// Bypass cached/profile plans and capture a fresh application generation.
    pub async fn mount_fresh(&self, target: Target) -> Result<MountedApp, ReifyError> {
        self.state
            .mount_with_policy(target, true)
            .await
            .map(MountedGeneration::into_public)
    }
    /// Trusted embedding API: mount only within this namespace, with optional
    /// live recompilation. HTTP callers must pass the configured identity checks.
    pub async fn mount_for_tenant(
        &self,
        tenant: &TenantId,
        target: Target,
        fresh: bool,
    ) -> Result<MountedApp, ReifyError> {
        self.tenant_state(tenant)?
            .mount_with_policy(target, fresh)
            .await
            .map(MountedGeneration::into_public)
    }
    /// Trusted embedding API: preload or inspect this tenant's isolated store.
    /// No lookup falls back to the default or any other tenant's applications.
    pub fn store_for_tenant(&self, tenant: &TenantId) -> Result<ServerStore, ReifyError> {
        Ok(self.tenant_state(tenant)?.store.clone())
    }
    /// Serve a pre-bound listener and drain requests after an explicit shutdown.
    pub async fn serve_listener<F>(
        &self,
        listener: tokio::net::TcpListener,
        shutdown: F,
    ) -> Result<(), ReifyError>
    where
        F: Future<Output = ()> + Send + 'static,
    {
        crate::listener::serve(listener, self.router(), shutdown).await
    }
    /// Store handle for preloading compiled applications and inspecting generations.
    pub fn store(&self) -> ServerStore {
        self.state.store.clone()
    }
    /// Construct an in-process router; it can be nested behind host authentication.
    pub fn router(&self) -> axum::Router {
        axum::Router::new()
            .route("/mcp", axum::routing::post(handler::handle))
            .route("/metrics", axum::routing::get(crate::metrics::handle))
            .layer(axum::extract::DefaultBodyLimit::max(1024 * 1024))
            .with_state(self.clone())
    }
    /// Bind and serve until task cancellation or listener failure.
    pub async fn serve(&self, addr: SocketAddr) -> Result<(), ReifyError> {
        let listener = tokio::net::TcpListener::bind(addr)
            .await
            .map_err(|_| failure("cannot bind MCP listener"))?;
        crate::listener::serve(listener, self.router(), std::future::pending()).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[tokio::test]
    async fn search_renderer_preserves_builder_policy_and_enabled_default_wrapper() {
        let _guard = SEARCH_RENDER_TEST_LOCK.lock().await;
        use reify_probe::ChromiumSandbox;
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};

        struct Fixture(PathBuf);
        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let fixture = Fixture(
            std::env::temp_dir().join(format!("reify-server-sandbox-{}", uuid::Uuid::new_v4())),
        );
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&fixture.0)
            .unwrap();
        let executable = fixture.0.join("chromium");
        let recorded = fixture.0.join("arguments");
        let record_path = recorded.to_string_lossy().replace('\'', "'\"'\"'");
        std::fs::write(&executable, format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{record_path}'\necho 'No usable sandbox!' >&2\nexit 1\n"
        )).unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
        let url = url::Url::parse("http://127.0.0.1:9/search?q=sandbox").unwrap();
        let html: Arc<str> = "<html><main>Search results</main></html>".into();
        let budget = Duration::from_secs(5);

        for sandbox in [ChromiumSandbox::Enabled, ChromiumSandbox::Disabled] {
            let probe = ProbeEngine::with_chromium_options(ChromiumLaunchOptions {
                executable: Some(executable.clone()),
                sandbox,
            });
            let builder = BrowserAppBuilder::new(Arc::new(probe), Arc::new(SynthEngine::new()));
            assert!(
                builder
                    .render_document(Default::default(), url.clone(), html.clone(), budget)
                    .await
                    .unwrap()
                    .is_none()
            );
            assert!(!recorded.exists());
            let error = builder
                .with_render_search(true)
                .render_document(Default::default(), url.clone(), html.clone(), budget)
                .await
                .unwrap_err();
            assert!(error.to_string().contains("No usable sandbox!"));
            tokio::task::spawn_blocking(|| {
                reify_probe::process::wait_for_cleanup(Duration::from_secs(5))
            })
            .await
            .unwrap()
            .unwrap();
            let arguments = std::fs::read_to_string(&recorded).unwrap();
            assert_eq!(
                arguments
                    .lines()
                    .filter(|argument| *argument == "--no-sandbox")
                    .count(),
                usize::from(sandbox == ChromiumSandbox::Disabled)
            );
            let profile = arguments
                .lines()
                .find_map(|argument| argument.strip_prefix("--user-data-dir="))
                .unwrap();
            assert!(!std::path::Path::new(profile).exists());
            std::fs::remove_file(&recorded).unwrap();
        }

        let error = render_search_document_with_chromium(url, html, budget, true, Some(executable))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("No usable sandbox!"));
        tokio::task::spawn_blocking(|| {
            reify_probe::process::wait_for_cleanup(Duration::from_secs(5))
        })
        .await
        .unwrap()
        .unwrap();
        let arguments = std::fs::read_to_string(recorded).unwrap();
        assert!(!arguments.lines().any(|argument| argument == "--no-sandbox"));
        let profile = arguments
            .lines()
            .find_map(|argument| argument.strip_prefix("--user-data-dir="))
            .unwrap();
        assert!(!std::path::Path::new(profile).exists());
    }

    struct NoBuild;
    impl AppBuilder for NoBuild {
        fn build(
            &self,
            _target: Target,
        ) -> Pin<Box<dyn Future<Output = Result<CachedApp, ReifyError>> + Send + '_>> {
            Box::pin(async { Err(failure("fixture must use an installed generation")) })
        }
    }

    fn fixture() -> CachedApp {
        let target = Target::new(
            "https://news.ycombinator.com/",
            Some("search stories".into()),
        )
        .unwrap();
        prewarmed_app(target).unwrap().unwrap().1
    }

    #[tokio::test]
    async fn mount_receipt_pins_metadata_and_definitions_across_replacement_and_invalidation() {
        let server = ReifyServer::with_builder(Arc::new(NoBuild));
        let app = fixture();
        let target = app.target.clone();
        let key = app.key();
        server.store().insert(key, app).await.unwrap();
        let receipt = server.state.mount(target.clone()).await.unwrap();
        let selected = receipt.prepared().unwrap().unwrap();
        let mut replacement = (*selected.app).clone();
        replacement.tools[0].definition.name = "replacement_search".into();
        replacement.tools[0]
            .definition
            .metadata
            .as_mut()
            .unwrap()
            .tags
            .clear();
        server.store().insert(key, replacement).await.unwrap();
        let newer = server.state.mount(target).await.unwrap();
        let fresh = newer.prepared().unwrap().unwrap();
        assert!(!Arc::ptr_eq(&selected, &fresh));
        assert_eq!(fresh.app.tools[0].definition.name, "replacement_search");
        assert_eq!(receipt.token, newer.token);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(fresh.definitions[0].get()).unwrap()["name"],
            "replacement_search"
        );
        server.store().invalidate(&key).await;
        assert!(server.store().prepared(&key).await.unwrap().is_none());
        let pinned = receipt.prepared().unwrap().unwrap();
        assert!(Arc::ptr_eq(&selected, &pinned));
        assert_eq!(pinned.app.tools[0].definition.name, "search_stories");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(pinned.definitions[0].get()).unwrap()["name"],
            "search_stories"
        );
        let public = receipt.into_public();
        assert_eq!(public.key, key);
        assert!(public.cache_hit);
        assert!(Arc::ptr_eq(&public.app, &selected.app));
    }

    #[tokio::test]
    async fn mount_receipt_preserves_trusted_preload_preparation_errors() {
        let server = ReifyServer::with_builder(Arc::new(NoBuild));
        let mut app = fixture();
        let target = app.target.clone();
        let key = app.key();
        app.tools[0].definition.name = "unknown_prewarmed_definition".into();
        server.store().insert(key, app).await.unwrap();
        let receipt = server.state.mount(target).await.unwrap();
        assert!(matches!(
            receipt.prepared(),
            Err(ReifyError::SchemaValidationError(_))
        ));
        let public = receipt.into_public();
        assert!(public.cache_hit);
        assert_eq!(
            public.app.tools[0].definition.name,
            "unknown_prewarmed_definition"
        );
    }
}
