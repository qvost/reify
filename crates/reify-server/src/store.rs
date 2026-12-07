//! Immutable snapshots keep cache locks short and make conditional swaps atomic.
use reify_core::{
    ReifyError,
    cache::CacheKey,
    domain::{AuthContext, CompiledTool, Target},
    profiles::local::LocalProfileCache,
};
use std::{
    collections::HashMap,
    num::NonZeroUsize,
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, OwnedSemaphorePermit, RwLock, Semaphore};

mod local_profiles;

const DEFAULT_CAPACITY: usize = 1_024;
const DEFAULT_PREPARATIONS: usize = 4;

/// One immutable compiled application. Debug is omitted because auth contains secrets.
#[derive(Clone)]
pub struct CachedApp {
    /// Target that produced this application.
    pub target: Target,
    /// Compiled tool plans.
    pub tools: Vec<CompiledTool>,
    /// Per-application upstream credentials.
    pub auth: AuthContext,
    /// Monotonic compilation time.
    pub created_at: Instant,
    /// Maximum freshness duration.
    pub ttl: Duration,
    /// Post-render HTML captured by Chromium for CSR document fallback.
    pub rendered_document: Option<reify_probe::RenderedDocument>,
}
impl CachedApp {
    pub(crate) fn key(&self) -> CacheKey {
        if self
            .tools
            .iter()
            .all(|tool| tool.execution_mode.is_document())
        {
            CacheKey::from_document(&self.target)
        } else {
            CacheKey::from_target(&self.target)
        }
    }

    pub(crate) fn valid_for(&self, key: CacheKey) -> bool {
        let mut names = std::collections::HashSet::new();
        self.key() == key
            && !self.tools.is_empty()
            && self.tools.iter().all(|tool| {
                !crate::handler::is_builtin(&tool.definition.name)
                    && names.insert(tool.definition.name.clone())
                    && tool.definition.validate().is_ok()
                    && crate::parameter_headers::validate(
                        &tool.definition.input_schema,
                        &serde_json::json!({}),
                        &http::HeaderMap::new(),
                    )
                    .is_ok()
            })
    }
    /// Remaining cache freshness, also capped by credential expiry.
    pub fn remaining(&self) -> Duration {
        let ttl = self.ttl.saturating_sub(self.created_at.elapsed());
        self.auth.expires_at.map_or(ttl, |expiry| {
            ttl.min((expiry - chrono::Utc::now()).to_std().unwrap_or_default())
        })
    }

    fn ensure_fresh(&self) -> Result<(), ReifyError> {
        if self.remaining().is_zero() {
            return Err(crate::failure("compiled application is already expired"));
        }
        Ok(())
    }
}

// Runs only on an admitted blocking worker. The returned generation already
// owns all prepared validators/exports; restoration must not prepare it again.
pub(crate) fn load_local_profile(
    cache: &LocalProfileCache,
    target: Target,
) -> std::io::Result<Option<Arc<StoredApp>>> {
    let started = Instant::now();
    let Some(profile) = cache.load_checked(&target)? else {
        return Ok(None);
    };
    if target.is_document_goal()
        && profile
            .tools
            .iter()
            .any(|tool| !tool.execution_mode.is_document())
    {
        return Ok(None);
    }
    let app = CachedApp {
        target,
        tools: profile.tools,
        auth: AuthContext::default(),
        created_at: started,
        ttl: profile.ttl,
        rendered_document: None,
    };
    let key = app.key();
    if app.valid_for(key) {
        let entry = StoredApp::build(app);
        if !entry.app.remaining().is_zero()
            && entry.prepared.as_ref().is_ok_and(|prepared| {
                prepared.renderers.iter().all(Result::is_ok)
                    && prepared.mirrors.iter().all(Result::is_ok)
            })
        {
            return Ok(Some(entry));
        }
    }
    cache.invalidate_checked(key)?;
    Ok(None)
}

// Credentials can also occur in schema samples or endpoint paths. Reject the
// entire plan if any captured secret appears there, including URL/JSON encoding.
fn contains_credentials(app: &CachedApp) -> bool {
    fn contains_text(text: &str, secret: &str) -> bool {
        text.contains(secret)
            || url::form_urlencoded::parse(text.as_bytes())
                .any(|(key, value)| key.contains(secret) || value.contains(secret))
    }
    fn contains(value: &serde_json::Value, secret: &str) -> bool {
        match value {
            serde_json::Value::String(text) => contains_text(text, secret),
            serde_json::Value::Array(values) => values.iter().any(|value| contains(value, secret)),
            serde_json::Value::Object(values) => values
                .iter()
                .any(|(key, value)| contains_text(key, secret) || contains(value, secret)),
            serde_json::Value::Null => false,
            _ => value.to_string().contains(secret),
        }
    }
    let Ok(tools) = serde_json::to_value(&app.tools) else {
        return true;
    };
    app.auth
        .cookies
        .values()
        .chain(app.auth.csrf_tokens.values())
        .chain(app.auth.custom_headers.values())
        .chain(app.auth.authorization_header.iter())
        .flat_map(|value| {
            [
                value.as_str(),
                value
                    .split_once(' ')
                    .map_or(value.as_str(), |(_, token)| token),
            ]
        })
        .filter(|secret| !secret.is_empty())
        .any(|secret| contains(&tools, secret))
}
/// Generation-bound runtime data. Validators and wire definitions are prepared
/// once outside the map lock; no process-wide cache can retain old credentials.
pub struct PreparedApp {
    /// The exact immutable generation described by the prepared data.
    pub app: Arc<CachedApp>,
    tool_indices: HashMap<String, usize>,
    pub(crate) exports: crate::exports::ExportCatalog,
    pub(crate) definitions: Vec<Box<serde_json::value::RawValue>>,
    pub(crate) renderers: Vec<Result<reify_synth::compiler::PreparedTool, String>>,
    pub(crate) mirrors: Vec<Result<crate::parameter_headers::ParameterMirrors, ()>>,
    pub(crate) headers: Result<http::HeaderMap, String>,
}
#[derive(Clone)]
struct PrewarmedParts {
    tool: CompiledTool,
    definition: Box<serde_json::value::RawValue>,
    renderer: reify_synth::compiler::PreparedTool,
    mirrors: crate::parameter_headers::ParameterMirrors,
}
static PREWARMED_RENDERERS: OnceLock<HashMap<String, Result<PrewarmedParts, String>>> =
    OnceLock::new();

/// Compile and retain validators for the embedded catalogs during server startup.
pub fn warm_profiles() -> Result<(), reify_core::ReifyError> {
    reify_core::profiles::warm()?;
    let renderers = PREWARMED_RENDERERS.get_or_init(|| {
        let mut renderers = HashMap::new();
        for profile in reify_core::profiles::PROFILES {
            if let Ok(Some(tools)) = reify_core::profiles::compile_tools(profile, None) {
                for tool in tools {
                    let prepared = (|| {
                        Ok(PrewarmedParts {
                            tool: tool.clone(),
                            definition: tool
                                .definition
                                .to_mcp_json()
                                .map_err(|error| error.to_string())?,
                            renderer: reify_synth::compiler::PreparedTool::new(&tool)
                                .map_err(|error| error.to_string())?,
                            mirrors: crate::parameter_headers::ParameterMirrors::new(
                                &tool.definition.input_schema,
                            )
                            .map_err(|_| "invalid pre-warmed parameter schema".to_owned())?,
                        })
                    })();
                    renderers.insert(tool.definition.name.clone(), prepared);
                }
            }
        }
        renderers
    });
    if renderers.len()
        != reify_core::profiles::PROFILES
            .iter()
            .map(|profile| profile.tools.len())
            .sum::<usize>()
    {
        return Err(reify_core::ReifyError::SchemaValidationError(
            "cannot prepare embedded profile validators".into(),
        ));
    }
    if let Some(error) = renderers
        .values()
        .find_map(|renderer| renderer.as_ref().err())
    {
        return Err(reify_core::ReifyError::SchemaValidationError(error.clone()));
    }
    Ok(())
}
impl PreparedApp {
    fn new(app: Arc<CachedApp>) -> Result<Self, String> {
        let prewarmed = app.tools.iter().all(|tool| {
            tool.definition
                .metadata
                .as_ref()
                .is_some_and(|metadata| metadata.tags.iter().any(|tag| tag == "prewarmed"))
        });
        let (definitions, renderers, mirrors) = if prewarmed {
            let renderers = PREWARMED_RENDERERS
                .get()
                .ok_or_else(|| "pre-warmed profile validators were not initialized".to_owned())?;
            let parts = app
                .tools
                .iter()
                .map(|tool| {
                    renderers
                        .get(&tool.definition.name)
                        .filter(|part| part.as_ref().is_ok_and(|part| part.tool == *tool))
                        .cloned()
                        .ok_or_else(|| "missing pre-warmed renderer".to_owned())?
                })
                .collect::<Result<Vec<_>, String>>()?;
            (
                parts.iter().map(|part| part.definition.clone()).collect(),
                parts.iter().map(|part| Ok(part.renderer.clone())).collect(),
                parts.iter().map(|part| Ok(part.mirrors.clone())).collect(),
            )
        } else {
            let definitions = app
                .tools
                .iter()
                .map(|tool| tool.definition.to_mcp_json().map_err(|e| e.to_string()))
                .collect::<Result<_, _>>()?;
            let renderers = app
                .tools
                .iter()
                .map(|tool| {
                    reify_synth::compiler::PreparedTool::new(tool).map_err(|e| e.to_string())
                })
                .collect();
            let mirrors = app
                .tools
                .iter()
                .map(|tool| {
                    crate::parameter_headers::ParameterMirrors::new(&tool.definition.input_schema)
                })
                .collect();
            (definitions, renderers, mirrors)
        };
        let headers = app.auth.to_headers().map_err(|e| e.to_string());
        let exports = crate::exports::ExportCatalog::new(&app).map_err(|e| e.to_string())?;
        let tool_indices = app
            .tools
            .iter()
            .enumerate()
            .map(|(index, tool)| (tool.definition.name.clone(), index))
            .collect();
        Ok(Self {
            exports,
            tool_indices,
            app,
            definitions,
            renderers,
            mirrors,
            headers,
        })
    }
    /// Return a prepared renderer for one tool without rebuilding its schema.
    pub fn renderer(
        &self,
        index: usize,
    ) -> Result<&reify_synth::compiler::PreparedTool, reify_core::ReifyError> {
        self.renderers
            .get(index)
            .ok_or_else(|| {
                reify_core::ReifyError::ExecutionError("tool index is not in this mount".into())
            })?
            .as_ref()
            .map_err(|e| reify_core::ReifyError::SchemaValidationError(e.clone()))
    }

    /// Resolve one advertised tool name without scanning the generation.
    pub(crate) fn tool_index(&self, name: &str) -> Option<usize> {
        self.tool_indices.get(name).copied()
    }
}
pub(crate) struct StoredApp {
    app: Arc<CachedApp>,
    prepared: Result<Arc<PreparedApp>, String>,
    generation: uuid::Uuid,
}
impl StoredApp {
    fn build(app: CachedApp) -> Arc<Self> {
        let app = Arc::new(app);
        Arc::new(Self {
            prepared: PreparedApp::new(app.clone()).map(Arc::new),
            app,
            generation: uuid::Uuid::new_v4(),
        })
    }

    pub(crate) fn app(&self) -> &Arc<CachedApp> {
        &self.app
    }

    pub(crate) fn prepared(&self) -> Result<Option<Arc<PreparedApp>>, ReifyError> {
        if self.app.remaining().is_zero() {
            return Ok(None);
        }
        self.prepared
            .as_ref()
            .map(|prepared| Some(prepared.clone()))
            .map_err(|error| ReifyError::SchemaValidationError(error.clone()))
    }
}

// Keep completed candidates charged while they wait for publication too. A
// canceled blocking awaiter leaves this owner in the actual worker/result.
struct PreparedCandidate {
    entry: Arc<StoredApp>,
    _permit: OwnedSemaphorePermit,
}

// Trusted imports may intentionally be stale. Compiler output must still be
// fresh at commit; only compilation can retire a superseded document, and only
// recovery can condition its write on an expected generation.
#[derive(Clone, Copy)]
enum Publication<'a> {
    TrustedPreload,
    Restoration,
    LocalRestoration { fence: local_profiles::Fence },
    Compilation { superseded: Option<CacheKey> },
    Recovery { expected: &'a Arc<CachedApp> },
}

struct StoreInner {
    entries: RwLock<HashMap<CacheKey, Arc<StoredApp>>>,
    publication: Mutex<()>,
    local_profiles: Arc<local_profiles::LocalProfiles>,
    capacity: usize,
    preparation: Arc<Semaphore>,
}

/// Shared, count-bounded store. Readers clone immutable snapshots under a short
/// Tokio read lock; caller-held snapshots and arbitrary payload bytes are excluded.
#[derive(Clone)]
pub struct ServerStore {
    inner: Arc<StoreInner>,
}
impl Default for ServerStore {
    fn default() -> Self {
        Self::bounded(DEFAULT_CAPACITY, DEFAULT_PREPARATIONS)
    }
}
impl ServerStore {
    /// Construct an empty store with 1,024 generation slots and four preparation
    /// slots. These initial count policies do not bound payload/process bytes.
    pub fn new() -> Self {
        Self::default()
    }
    pub(crate) fn with_local_profile_cache(self, cache: Option<LocalProfileCache>) -> Self {
        self.inner.local_profiles.configure(cache);
        self
    }

    pub(crate) async fn restore_local(
        &self,
        target: &Target,
    ) -> Result<Option<Arc<StoredApp>>, ReifyError> {
        let request = {
            let _publication = self.inner.publication.lock().await;
            self.inner
                .local_profiles
                .restore(&self.inner, target.clone())
        };
        let Some((fence, receipt)) = request else {
            return Ok(None);
        };
        let Ok(Ok(Some(candidate))) =
            tokio::time::timeout(local_profiles::RECEIPT_BUDGET, receipt).await
        else {
            return Ok(None);
        };
        let key = candidate.entry.app.key();
        self.publish_owned(key, candidate, Publication::LocalRestoration { fence })
            .await
    }
    /// Separate generation ownership while sharing the gateway's finite physical
    /// preparation admission. No credential-bearing entries cross this boundary.
    pub(crate) fn partition(&self) -> Self {
        Self {
            inner: Arc::new(StoreInner {
                entries: RwLock::new(HashMap::new()),
                publication: Mutex::new(()),
                local_profiles: Arc::default(),
                capacity: self.inner.capacity,
                preparation: self.inner.preparation.clone(),
            }),
        }
    }
    /// Construct with positive generation and preparation limits. New keys at
    /// capacity fail instead of evicting live apps. Preparation includes queued
    /// blocking work and ready candidates awaiting publication; it never queues
    /// callers waiting for admission. Rejects preparation counts above Tokio's
    /// supported semaphore maximum. Construction needs no Tokio runtime.
    pub fn with_limits(
        capacity: NonZeroUsize,
        preparations: NonZeroUsize,
    ) -> Result<Self, ReifyError> {
        if preparations.get() > Semaphore::MAX_PERMITS {
            return Err(crate::failure(
                "preparation limit exceeds supported capacity",
            ));
        }
        Ok(Self::bounded(capacity.get(), preparations.get()))
    }
    fn bounded(capacity: usize, preparations: usize) -> Self {
        Self {
            inner: Arc::new(StoreInner {
                entries: RwLock::new(HashMap::new()),
                publication: Mutex::new(()),
                local_profiles: Arc::default(),
                capacity,
                preparation: Arc::new(Semaphore::new(preparations)),
            }),
        }
    }
    /// Read a fresh application as an owned copy. Hot paths use prepared snapshots.
    pub async fn get(&self, key: &CacheKey) -> Option<CachedApp> {
        self.snapshot(key).await.map(|app| (*app).clone())
    }
    /// Read a fresh app without copying schemas/credentials.
    pub async fn snapshot(&self, key: &CacheKey) -> Option<Arc<CachedApp>> {
        self.current(key)
            .await
            .filter(|app| !app.remaining().is_zero())
    }
    /// Read generation-bound validators, header plans, and serialized definitions.
    pub async fn prepared(
        &self,
        key: &CacheKey,
    ) -> Result<Option<Arc<PreparedApp>>, reify_core::ReifyError> {
        let entry = self.inner.entries.read().await.get(key).cloned();
        match entry {
            Some(entry) => entry.prepared(),
            None => Ok(None),
        }
    }
    /// Read the installed generation, including stale generations for recovery.
    pub async fn current(&self, key: &CacheKey) -> Option<Arc<CachedApp>> {
        self.inner
            .entries
            .read()
            .await
            .get(key)
            .map(|entry| entry.app.clone())
    }
    /// Prepare and install atomically. All writes, including trusted preloads,
    /// obey generation/preparation admission. Expired rows are reclaimed; live
    /// rows are not evicted. Capacity or worker failure preserves the incumbent.
    /// Ordinary definition-validation errors remain installed and are returned
    /// by `prepared`, as for earlier trusted preloads.
    pub async fn insert(&self, key: CacheKey, app: CachedApp) -> Result<(), ReifyError> {
        let candidate = self.prepare(app).await?;
        self.publish_owned(key, candidate, Publication::TrustedPreload)
            .await
            .map(|_| ())
    }

    pub(crate) async fn first_fresh(
        &self,
        keys: [CacheKey; 2],
    ) -> Option<(CacheKey, Arc<StoredApp>)> {
        let entries = self.inner.entries.read().await;
        keys.into_iter().find_map(|key| {
            entries
                .get(&key)
                .filter(|entry| !entry.app.remaining().is_zero())
                .map(|entry| (key, entry.clone()))
        })
    }

    // Returning the installed generation avoids a second lookup that could
    // observe a concurrent preload/heal. Retirement shares its atomic commit.
    pub(crate) async fn install(
        &self,
        key: CacheKey,
        app: CachedApp,
        superseded: Option<CacheKey>,
    ) -> Result<Arc<StoredApp>, ReifyError> {
        app.ensure_fresh()?;
        let candidate = self.prepare(app).await?;
        self.publish_owned(key, candidate, Publication::Compilation { superseded })
            .await?
            .ok_or_else(|| crate::failure("compiled mount lost publication"))
    }

    // Workflow synthesis and validator preparation share the same physical
    // worker admission as ordinary installs. Cancellation keeps its permit in
    // the worker; no unbounded task or schema compilation queue is introduced.
    #[cfg(test)]
    pub(crate) async fn install_workflow(
        &self,
        source: Arc<CachedApp>,
        recipe: reify_core::domain::workflow::WorkflowRecipe,
    ) -> Result<(CacheKey, Arc<StoredApp>), ReifyError> {
        let permit = self.admit_workflow(&source)?;
        let generation = self
            .inner
            .entries
            .read()
            .await
            .get(&source.key())
            .filter(|entry| Arc::ptr_eq(entry.app(), &source))
            .map(|entry| entry.generation)
            .unwrap_or_else(uuid::Uuid::new_v4);
        self.install_workflow_for_generation(source, generation, recipe, permit)
            .await
    }

    pub(crate) async fn install_workflow_for_entry(
        &self,
        source: Arc<StoredApp>,
        recipe: reify_core::domain::workflow::WorkflowRecipe,
    ) -> Result<(CacheKey, Arc<StoredApp>), ReifyError> {
        let permit = self.admit_workflow(source.app())?;
        self.install_workflow_for_generation(
            source.app().clone(),
            source.generation,
            recipe,
            permit,
        )
        .await
    }

    fn admit_workflow(&self, source: &CachedApp) -> Result<OwnedSemaphorePermit, ReifyError> {
        source.ensure_fresh()?;
        self.inner
            .preparation
            .clone()
            .try_acquire_owned()
            .map_err(|_| ReifyError::CapacityExceeded("application preparation admission"))
    }

    async fn install_workflow_for_generation(
        &self,
        source: Arc<CachedApp>,
        generation: uuid::Uuid,
        recipe: reify_core::domain::workflow::WorkflowRecipe,
        permit: OwnedSemaphorePermit,
    ) -> Result<(CacheKey, Arc<StoredApp>), ReifyError> {
        reify_core::domain::workflow::json_size(
            &recipe,
            reify_core::domain::workflow::WorkflowSpec::MAX_RECIPE_BYTES,
        )?;
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"reify:workflow:v1\0");
        hasher.update(generation.as_bytes());
        hasher.update(&serde_json::to_vec(&recipe)?);
        let key = CacheKey::from_bytes(*hasher.finalize().as_bytes());
        if let Some(entry) = self
            .inner
            .entries
            .read()
            .await
            .get(&key)
            .filter(|entry| !entry.app.remaining().is_zero())
            .cloned()
        {
            return Ok((key, entry));
        }
        let candidate = tokio::task::spawn_blocking(move || {
            let tool = reify_synth::workflow::compile(&recipe, &source.tools)?;
            crate::parameter_headers::ParameterMirrors::new(&tool.definition.input_schema)
                .map_err(|_| {
                    ReifyError::SchemaValidationError(
                        "invalid workflow parameter-header annotations".into(),
                    )
                })?;
            let app = CachedApp {
                target: source.target.clone(),
                tools: vec![tool],
                auth: source.auth.clone(),
                created_at: source.created_at,
                ttl: source.ttl,
                rendered_document: None,
            };
            let entry = StoredApp::build(app);
            entry
                .prepared()?
                .ok_or_else(|| crate::failure("workflow source expired during preparation"))?;
            Ok::<_, ReifyError>(PreparedCandidate {
                entry,
                _permit: permit,
            })
        })
        .await
        .map_err(|_| crate::failure("workflow compilation worker failed"))??;
        // Concurrent identical recipes share one row without extending the
        // source deadline or replacing domain/document plans.
        let entry = self
            .publish_owned(key, candidate, Publication::Restoration)
            .await?
            .ok_or_else(|| crate::failure("workflow mount expired during publication"))?;
        Ok((key, entry))
    }

    async fn prepare(&self, app: CachedApp) -> Result<PreparedCandidate, ReifyError> {
        let permit = self
            .inner
            .preparation
            .clone()
            .try_acquire_owned()
            .map_err(|_| ReifyError::CapacityExceeded("application preparation admission"))?;
        let prewarmed = app.tools.iter().all(|tool| {
            tool.definition
                .metadata
                .as_ref()
                .is_some_and(|metadata| metadata.tags.iter().any(|tag| tag == "prewarmed"))
        });
        if prewarmed {
            return Ok(PreparedCandidate {
                entry: StoredApp::build(app),
                _permit: permit,
            });
        }
        tokio::task::spawn_blocking(move || PreparedCandidate {
            entry: StoredApp::build(app),
            _permit: permit,
        })
        .await
        .map_err(|_| crate::failure("cache preparation worker failed"))
    }

    // Candidates stop consuming preparation admission before callers optionally
    // observe disk completion. Cancellation cannot discard a recorded intent.
    async fn publish_owned(
        &self,
        key: CacheKey,
        candidate: PreparedCandidate,
        publication: Publication<'_>,
    ) -> Result<Option<Arc<StoredApp>>, ReifyError> {
        let result = self.publish_selected(key, &candidate, publication).await;
        drop(candidate);
        let (selected, receipt) = result?;
        if let Some(receipt) = receipt {
            let _ = tokio::time::timeout(local_profiles::RECEIPT_BUDGET, receipt).await;
        }
        Ok(selected)
    }

    #[cfg(test)]
    async fn publish(
        &self,
        key: CacheKey,
        candidate: &PreparedCandidate,
        publication: Publication<'_>,
    ) -> Result<bool, ReifyError> {
        self.publish_selected(key, candidate, publication)
            .await
            .map(|(entry, _)| entry.is_some())
    }

    async fn publish_selected(
        &self,
        key: CacheKey,
        candidate: &PreparedCandidate,
        publication: Publication<'_>,
    ) -> Result<(Option<Arc<StoredApp>>, Option<local_profiles::Receipt>), ReifyError> {
        let (superseded, expected) = match publication {
            Publication::TrustedPreload
            | Publication::Restoration
            | Publication::LocalRestoration { .. } => (None, None),
            Publication::Compilation { superseded } => (superseded, None),
            Publication::Recovery { expected } => (None, Some(expected)),
        };
        // Keep a reference to retired generations until after unlocking: dropping
        // their validator/schema graphs can otherwise stall every cache reader.
        let mut retired = Vec::new();
        let publication_guard = self.inner.publication.lock().await;
        let mut entries = self.inner.entries.write().await;
        if matches!(
            publication,
            Publication::Restoration | Publication::LocalRestoration { .. }
        ) && entries
            .get(&key)
            .is_some_and(|entry| !entry.app.remaining().is_zero())
        {
            return Ok((entries.get(&key).cloned(), None));
        }
        let restoration = if let Publication::LocalRestoration { fence } = publication {
            let Some(guard) = self.inner.local_profiles.fence(fence) else {
                return Ok((None, None));
            };
            Some(guard)
        } else {
            None
        };
        if expected.is_some_and(|expected| {
            !entries
                .get(&key)
                .is_some_and(|entry| Arc::ptr_eq(&entry.app, expected))
        }) {
            drop(entries);
            return Ok((None, None));
        }
        entries.retain(|stored_key, entry| {
            if *stored_key != key && entry.app.remaining().is_zero() {
                retired.push(entry.clone());
                false
            } else {
                true
            }
        });
        let superseded = superseded.filter(|retired| *retired != key);
        let replaced = usize::from(entries.contains_key(&key));
        let removed = usize::from(superseded.is_some_and(|key| entries.contains_key(&key)));
        if entries.len() - replaced - removed >= self.inner.capacity {
            drop(entries);
            return Err(ReifyError::CapacityExceeded(
                "application generation residency",
            ));
        }
        // Preparation and writer contention may outlive a previously valid
        // result. Check immediately before retiring/replacing target rows; a
        // finite-lived app can naturally expire again after this commit.
        if !matches!(publication, Publication::TrustedPreload) {
            candidate.entry.app.ensure_fresh()?;
        }
        if let Some(key) = superseded
            && let Some(entry) = entries.remove(&key)
        {
            retired.push(entry);
        }
        if let Some(previous) = entries.insert(key, candidate.entry.clone()) {
            retired.push(previous);
        }
        let installed = entries.get(&key).cloned();
        drop(entries);
        let receipt = if let Some(restoration) = restoration {
            restoration.committed();
            None
        } else if matches!(publication, Publication::Restoration) {
            self.inner.local_profiles.changed();
            None
        } else {
            self.inner.local_profiles.record(
                &self.inner,
                key,
                (!matches!(publication, Publication::TrustedPreload)).then_some(&candidate.entry),
                superseded,
            )
        };
        drop(publication_guard);
        drop(retired);
        Ok((installed, receipt))
    }
    /// Remove a generation so in-flight healers cannot resurrect it.
    pub async fn invalidate(&self, key: &CacheKey) {
        let publication = self.inner.publication.lock().await;
        let previous = self.inner.entries.write().await.remove(key);
        let receipt = self
            .inner
            .local_profiles
            .record(&self.inner, *key, None, None);
        drop(publication);
        drop(previous);
        if let Some(receipt) = receipt {
            let _ = tokio::time::timeout(local_profiles::RECEIPT_BUDGET, receipt).await;
        }
    }
    /// Replace only the expected installed generation; newer writes win. Obsolete
    /// writes return `Ok(false)`; capacity/worker failure or an expired result
    /// returns `Err` without replacing the incumbent. The result must be fresh
    /// at publication; a stale expected generation remains recoverable.
    pub async fn replace_if_current(
        &self,
        key: CacheKey,
        expected: &Arc<CachedApp>,
        app: CachedApp,
    ) -> Result<bool, ReifyError> {
        if !self
            .current(&key)
            .await
            .is_some_and(|app| Arc::ptr_eq(&app, expected))
        {
            return Ok(false);
        }
        app.ensure_fresh()?;
        let candidate = self.prepare(app).await?;
        self.publish_owned(key, candidate, Publication::Recovery { expected })
            .await
            .map(|entry| entry.is_some())
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod recovery_order_tests {
    use super::*;
    use futures_util::FutureExt;

    #[tokio::test]
    async fn recovery_disk_invalidation_obeys_publication_ordering() {
        let directory =
            std::env::temp_dir().join(format!("reify-recovery-order-{}", uuid::Uuid::new_v4()));
        let cache = LocalProfileCache::new(directory.join("profiles"));
        let store = ServerStore::default().with_local_profile_cache(Some(cache.clone()));
        let target = Target::new("https://example.test/items", None).unwrap();
        let tool = serde_json::from_value(serde_json::json!({
            "is_mutation":false,
            "definition":{
                "name":"items", "description":"List items.",
                "inputSchema":{"type":"object","properties":{},"additionalProperties":false},
                "metadata":{"tags":["observed","get"]}
            },
            "execution":{
                "upstream_url_template":"https://example.test/items", "http_method":"GET",
                "query_param_mappings":{}, "body_template":null, "required_auth_keys":[]
            }
        }))
        .unwrap();
        let app = CachedApp {
            target: target.clone(),
            tools: vec![tool],
            auth: AuthContext::default(),
            created_at: Instant::now(),
            ttl: Duration::from_secs(60),
            rendered_document: None,
        };
        let key = app.key();
        store.insert(key, app.clone()).await.unwrap();
        cache.replace(key, &target, &app.tools, app.ttl);
        assert!(cache.load(&target).is_some());
        let expected = store.current(&key).await.unwrap();
        let candidate = store.prepare(app.clone()).await.unwrap();
        let publication = store.inner.publication.lock().await;
        // Poll through the generation check while another publisher owns its
        // commit. Cancellation must leave that publisher's disk snapshot intact.
        assert!(
            store
                .replace_if_current(key, &expected, app)
                .now_or_never()
                .is_none()
        );
        assert!(
            cache.load(&target).is_some(),
            "recovery invalidated disk outside publication ordering"
        );
        // Also exercise a completed candidate at the actual publication wait,
        // rather than relying only on cancellation of queued preparation.
        assert!(
            store
                .publish(
                    key,
                    &candidate,
                    Publication::Recovery {
                        expected: &expected
                    }
                )
                .now_or_never()
                .is_none()
        );
        assert!(cache.load(&target).is_some());
        drop(publication);
        drop(candidate);
        std::fs::remove_dir_all(directory).unwrap();
    }
}
