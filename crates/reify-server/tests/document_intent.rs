#[path = "../../../test-support/profile_registry.rs"]
mod fixture;

use reify_core::{
    ReifyError,
    cache::CacheKey,
    domain::{AuthContext, CompiledTool, Target, ToolKind},
    mcp::ToolMetadata,
    profiles::{
        local::LocalProfileCache,
        registry::{ProfileCatalog, TrustStore},
    },
};
use reify_probe::ProbeEngine;
use reify_server::{
    AppBuilder, BrowserAppBuilder, ReifyServer, community_app, prewarmed_app, store::CachedApp,
};
use reify_synth::SynthEngine;
use serde_json::json;
use std::{
    future::Future,
    path::PathBuf,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

struct Directory(PathBuf);
impl Directory {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!("reify-document-intent-{}", uuid::Uuid::new_v4())))
    }

    fn cache(&self) -> LocalProfileCache {
        LocalProfileCache::new(self.0.join("profiles"))
    }
}
impl Drop for Directory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct RejectBuild {
    cache: Option<LocalProfileCache>,
    calls: AtomicUsize,
}
impl RejectBuild {
    fn new(cache: Option<LocalProfileCache>) -> Arc<Self> {
        Arc::new(Self {
            cache,
            calls: AtomicUsize::new(0),
        })
    }
}
impl AppBuilder for RejectBuild {
    fn local_profile_cache(&self) -> Option<LocalProfileCache> {
        self.cache.clone()
    }

    fn build(
        &self,
        _target: Target,
    ) -> Pin<Box<dyn Future<Output = Result<CachedApp, ReifyError>> + Send + '_>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Err(ReifyError::ExecutionError("fixture live discovery".into())) })
    }
}

fn target(goal: Option<&str>) -> Target {
    Target::new(
        "https://document-intent.example/guide",
        goal.map(str::to_owned),
    )
    .unwrap()
}

fn api_app(target: Target) -> CachedApp {
    let tool: CompiledTool = serde_json::from_value(json!({
        "is_mutation":false,
        "definition":{
            "name":"list_items", "description":"List public items.",
            "inputSchema":{"type":"object","properties":{},"additionalProperties":false},
            "metadata":{"tags":["observed","get"]}
        },
        "execution":{
            "upstream_url_template":target.url.join("/api/items").unwrap().as_str(),
            "http_method":"GET", "query_param_mappings":{},
            "body_template":null, "required_auth_keys":[]
        }
    }))
    .unwrap();
    CachedApp {
        target,
        tools: vec![tool],
        auth: AuthContext::default(),
        created_at: Instant::now(),
        ttl: Duration::from_secs(60),
        rendered_document: None,
    }
}

fn document_app(target: Target) -> CachedApp {
    let mut app = api_app(target);
    app.tools = SynthEngine::new()
        .synthesize(&app.target, &[], &app.auth)
        .unwrap()
        .tools;
    app
}

#[test]
fn explicit_document_goals_bypass_embedded_and_signed_profile_keywords() {
    let now = chrono::Utc::now();
    let domain = "document-intent.example";
    let origin = "https://api.document-intent.example";
    let mut payload = fixture::payload(domain, origin, now);
    payload["tools"][0]["keywords"] =
        json!(["search", "page", "read", "document", "webpage", "inspect"]);
    let trust = TrustStore::from_json(
        &serde_json::to_vec(&fixture::trust_json(&[domain], &[origin])).unwrap(),
    )
    .unwrap();
    let catalog =
        ProfileCatalog::new([trust.verify(&fixture::sign(&payload), domain, now).unwrap()])
            .unwrap();

    for goal in ["read page", "read document", "read webpage", "inspect page"] {
        let embedded =
            Target::new("https://en.wikipedia.org/wiki/Rust", Some(goal.into())).unwrap();
        assert!(prewarmed_app(embedded).unwrap().is_none(), "{goal}");
        assert!(
            community_app(target(Some(goal)), &catalog).is_none(),
            "{goal}"
        );
    }
    for goal in [None, Some("search page")] {
        let embedded = Target::new(
            "https://en.wikipedia.org/wiki/Rust",
            goal.map(str::to_owned),
        )
        .unwrap();
        assert!(prewarmed_app(embedded).unwrap().is_some());
        assert!(community_app(target(goal), &catalog).is_some());
    }
}

#[tokio::test]
async fn explicit_document_goal_ignores_cached_api_but_reuses_cached_document() {
    let target = target(Some("read page"));
    let builder = RejectBuild::new(None);
    let server = ReifyServer::with_builder(builder.clone());
    server
        .store()
        .insert(CacheKey::from_target(&target), api_app(target.clone()))
        .await
        .unwrap();
    assert!(server.mount(target.clone()).await.is_err());
    assert_eq!(builder.calls.load(Ordering::SeqCst), 1);

    let document = document_app(target.clone());
    server
        .store()
        .insert(CacheKey::from_document(&target), document.clone())
        .await
        .unwrap();
    let mounted = server.mount(target).await.unwrap();
    assert!(mounted.cache_hit);
    assert_eq!(mounted.app.tools, document.tools);
    assert_eq!(builder.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn explicit_document_goal_rejects_disk_api_before_publication() {
    let directory = Directory::new();
    let cache = directory.cache();
    let target = target(Some("read page"));
    let legacy = api_app(target.clone());
    cache.replace(
        CacheKey::from_target(&target),
        &target,
        &legacy.tools,
        legacy.ttl,
    );
    assert!(cache.load(&target).is_some());
    let builder = RejectBuild::new(Some(cache));
    let server = ReifyServer::with_builder(builder.clone());
    assert!(server.mount(target.clone()).await.is_err());
    assert_eq!(builder.calls.load(Ordering::SeqCst), 1);
    assert!(
        server
            .store()
            .current(&CacheKey::from_target(&target))
            .await
            .is_none()
    );
}

#[tokio::test]
async fn valid_document_disk_plan_still_loads_for_server_and_direct_builder() {
    let directory = Directory::new();
    let cache = directory.cache();
    let target = target(Some("read page"));
    let mut document = document_app(target.clone());
    document
        .tools
        .retain(|tool| tool.execution_mode == ToolKind::DocumentReader);
    document.tools[0].definition.metadata = Some(ToolMetadata {
        tags: vec!["observed".into(), "get".into()],
        source_endpoint: Some(target.url.as_str().into()),
    });
    cache.replace(
        CacheKey::from_target(&target),
        &target,
        &document.tools,
        document.ttl,
    );
    assert!(cache.load(&target).is_some());
    let direct = BrowserAppBuilder::new(
        Arc::new(ProbeEngine::with_chromium(
            "/missing/document-intent-test-chromium",
        )),
        Arc::new(SynthEngine::new()),
    )
    .with_local_profile_cache(Some(cache.clone()));
    assert_eq!(
        direct.build(target.clone()).await.unwrap().tools,
        document.tools
    );

    let builder = RejectBuild::new(Some(cache));
    let server = ReifyServer::with_builder(builder.clone());
    let mounted = server.mount(target).await.unwrap();
    assert!(mounted.cache_hit);
    assert_eq!(mounted.app.tools, document.tools);
    assert_eq!(builder.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn absent_and_search_goals_keep_api_disk_restoration() {
    let directory = Directory::new();
    let cache = directory.cache();
    for goal in [None, Some("search items")] {
        let target = target(goal);
        let api = api_app(target.clone());
        cache.replace(CacheKey::from_target(&target), &target, &api.tools, api.ttl);
        let builder = RejectBuild::new(Some(cache.clone()));
        let server = ReifyServer::with_builder(builder.clone());
        let mounted = server.mount(target).await.unwrap();
        assert!(mounted.cache_hit);
        assert_eq!(mounted.app.tools, api.tools);
        assert_eq!(builder.calls.load(Ordering::SeqCst), 0);
    }
}
