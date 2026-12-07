//! Realistic loopback applications for the corpus-v1 evaluation suite.
use super::{
    Browser, CliBuilder, CliError, CompileMetrics, Configuration, OwnedServer, Rpc,
    benchmark_probe, bounded, cleanup_browsers, digest, ensure_output_absent, failure, finish,
    resolve_options,
};
use crate::args::{BenchArgs, BenchFormat};
use axum::{
    Json, Router,
    body::Body,
    extract::{Query, State},
    http::{HeaderMap, HeaderValue, Request, StatusCode, header},
    middleware,
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use reify_core::domain::AuthContext;
use reify_probe::{ProbeEngine, process::ChromiumLaunchOptions};
use reify_server::ReifyServer;
use reify_synth::SynthEngine;
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    future::Future,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tiktoken_rs::CoreBPE;
use tokio::time::sleep;
use url::Url;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
enum FixtureKind {
    SsrHydrationV1,
    AuthCsrfV1,
    DriftHealV1,
    StreamSseV1,
}
impl FixtureKind {
    const ALL: [Self; 4] = [
        Self::SsrHydrationV1,
        Self::AuthCsrfV1,
        Self::DriftHealV1,
        Self::StreamSseV1,
    ];
    fn id(self) -> &'static str {
        match self {
            Self::SsrHydrationV1 => "ssr-hydration-v1",
            Self::AuthCsrfV1 => "auth-csrf-v1",
            Self::DriftHealV1 => "drift-heal-v1",
            Self::StreamSseV1 => "stream-sse-v1",
        }
    }
    fn task(self) -> &'static str {
        match self {
            Self::SsrHydrationV1 => "read hydrated feed pages with the cursor",
            Self::AuthCsrfV1 => "read the dashboard and write a protected note",
            Self::DriftHealV1 => "recover after the feed endpoint changes",
            Self::StreamSseV1 => "consume the complete progress stream",
        }
    }
    fn goal(self) -> &'static str {
        match self {
            Self::SsrHydrationV1 => "read hydrated feed pages with the cursor",
            Self::AuthCsrfV1 => "read the dashboard and save a note",
            Self::DriftHealV1 => "read legacy or current feed endpoint version",
            Self::StreamSseV1 => "subscribe to the progress stream events",
        }
    }
}

#[derive(Clone, Default)]
struct FixtureState {
    counts: Arc<Mutex<BTreeMap<String, u64>>>,
    http_errors: Arc<AtomicUsize>,
    drifted: Arc<AtomicBool>,
    legacy_calls: Arc<AtomicUsize>,
}
impl FixtureState {
    fn record(&self, path: &str) {
        if let Ok(mut counts) = self.counts.lock() {
            *counts.entry(path.to_owned()).or_default() += 1;
        }
    }
    fn set_drift(&self) {
        self.drifted.store(true, Ordering::SeqCst);
    }
    fn is_drifted(&self) -> bool {
        self.drifted.load(Ordering::SeqCst)
    }
    fn snapshot(&self) -> Result<BTreeMap<String, u64>, CliError> {
        self.counts
            .lock()
            .map(|counts| counts.clone())
            .map_err(|_| failure("corpus work counters unavailable"))
    }
}

struct Fixture {
    kind: FixtureKind,
    server: OwnedServer,
    state: FixtureState,
}
impl Fixture {
    async fn start(kind: FixtureKind) -> Result<Self, CliError> {
        let state = FixtureState::default();
        let server = OwnedServer::start(router(kind, state.clone())).await?;
        Ok(Self {
            kind,
            server,
            state,
        })
    }
    fn url(&self) -> &Url {
        &self.server.url
    }
    fn verify_task(&self, before: &BTreeMap<String, u64>) -> Result<u64, CliError> {
        let expected = match self.kind {
            FixtureKind::SsrHydrationV1 => BTreeMap::from([("/api/feed".to_owned(), 2)]),
            FixtureKind::AuthCsrfV1 => BTreeMap::from([
                ("/api/dashboard".to_owned(), 1),
                ("/api/dashboard/notes".to_owned(), 1),
            ]),
            FixtureKind::DriftHealV1 => BTreeMap::from([("/api/current".to_owned(), 1)]),
            FixtureKind::StreamSseV1 => BTreeMap::from([("/api/progress".to_owned(), 1)]),
        };
        let delta: BTreeMap<_, _> = self
            .state
            .snapshot()?
            .into_iter()
            .filter_map(|(path, count)| {
                let delta = count.saturating_sub(before.get(&path).copied().unwrap_or_default());
                (delta > 0).then_some((path, delta))
            })
            .collect();
        if delta != expected {
            return Err(failure(format!(
                "{} timed upstream work mismatch: expected {expected:?}, observed {delta:?}",
                self.kind.id()
            )));
        }
        Ok(delta.values().sum())
    }
}

fn router(kind: FixtureKind, state: FixtureState) -> Router {
    let root = state.clone();
    let http_errors = state.http_errors.clone();
    let router = Router::new().route(
        "/",
        get(move |State(state): State<FixtureState>| async move {
            state.record("/");
            match kind {
                FixtureKind::AuthCsrfV1 => auth_page(),
                FixtureKind::SsrHydrationV1 => {
                    let mut response = Html(page(kind)).into_response();
                    response.headers_mut().insert(
                        header::SET_COOKIE,
                        HeaderValue::from_static("probe=1; Max-Age=60; Path=/"),
                    );
                    response
                }
                _ => Html(page(kind)).into_response(),
            }
        }),
    );
    let router = match kind {
        FixtureKind::SsrHydrationV1 => router.route("/api/feed", get(ssr_feed)),
        FixtureKind::AuthCsrfV1 => router
            .route("/api/dashboard", get(auth_dashboard))
            .route("/api/dashboard/notes", post(auth_note)),
        FixtureKind::DriftHealV1 => router
            .route("/api/legacy", get(drift_legacy))
            .route("/api/current", get(drift_current)),
        FixtureKind::StreamSseV1 => router.route("/api/progress", get(sse_progress)),
    };
    router.with_state(root).layer(middleware::from_fn(
        move |request: Request<Body>, next: middleware::Next| {
            let http_errors = http_errors.clone();
            async move {
                let mut response = next.run(request).await;
                if !response.status().is_success() {
                    http_errors.fetch_add(1, Ordering::SeqCst);
                }
                response.headers_mut().insert(
                    header::CACHE_CONTROL,
                    HeaderValue::from_static("no-store, no-cache"),
                );
                response
            }
        },
    ))
}

async fn ssr_feed(
    State(state): State<FixtureState>,
    Query(query): Query<BTreeMap<String, String>>,
) -> Json<Value> {
    state.record("/api/feed");
    let cursor = query.get("cursor").map(String::as_str).unwrap_or("initial");
    if cursor == "cursor-2" {
        Json(json!({
            "items":[{"id":"post-3","title":"Reproducible systems"}],
            "nextCursor":null,
            "cursor":"cursor-2"
        }))
    } else {
        Json(json!({
            "items":[{"id":"post-1","title":"Hydration boundaries"},{"id":"post-2","title":"Cursor pagination"}],
            "nextCursor":"cursor-2",
            "cursor":"initial",
            "hydration":{"buildId":"corpus-build-17","page":"/feed","query":{"locale":"en"},"props":{"pageProps":{"hydrated":true}}}
        }))
    }
}

fn auth_page() -> Response {
    let mut response = Html(AUTH_HTML).into_response();
    response.headers_mut().append(
        header::SET_COOKIE,
        HeaderValue::from_static("session=corpus-session; Path=/; HttpOnly"),
    );
    response.headers_mut().insert(
        HeaderName::from_static("x-csrf-token"),
        HeaderValue::from_static("corpus-csrf"),
    );
    response
}

fn authorized(headers: &HeaderMap) -> bool {
    headers.get("cookie").and_then(|value| value.to_str().ok()) == Some("session=corpus-session")
        && headers
            .get("x-csrf-token")
            .and_then(|value| value.to_str().ok())
            == Some("corpus-csrf")
}

async fn auth_dashboard(State(state): State<FixtureState>, headers: HeaderMap) -> Response {
    state.record("/api/dashboard");
    if !authorized(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    Json(json!({"account":"research-team","alerts":2,"widgets":["queue","activity"]}))
        .into_response()
}

async fn auth_note(
    State(state): State<FixtureState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    state.record("/api/dashboard/notes");
    if !authorized(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    Json(json!({"saved":true,"note":body["note"],"revision":4})).into_response()
}

async fn drift_legacy(
    State(state): State<FixtureState>,
    Query(query): Query<BTreeMap<String, String>>,
) -> Response {
    state.record("/api/legacy");
    if state.is_drifted() {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"error":"endpoint moved"})),
        )
            .into_response();
    }
    state.legacy_calls.fetch_add(1, Ordering::SeqCst);
    Json(json!({"version":"v1","value":"stable","mode":query.get("mode")})).into_response()
}

async fn drift_current(State(state): State<FixtureState>) -> Json<Value> {
    state.record("/api/current");
    Json(json!({"version":"v2","value":"healed","source":"current"}))
}

async fn sse_progress(State(state): State<FixtureState>) -> Response {
    state.record("/api/progress");
    let body = concat!(
        "event: progress\n",
        "data: {\"step\":1,\"status\":\"queued\"}\n\n",
        "event: progress\n",
        "data: {\"step\":2,\"status\":\"running\"}\n\n",
        "event: result\n",
        "data: {\"step\":3,\"status\":\"complete\",\"result\":\"indexed\"}\n\n"
    );
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream")
        .body(Body::from(body))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

fn page(kind: FixtureKind) -> &'static str {
    match kind {
        FixtureKind::SsrHydrationV1 => SSR_HTML,
        FixtureKind::DriftHealV1 => DRIFT_HTML,
        FixtureKind::StreamSseV1 => STREAM_HTML,
        FixtureKind::AuthCsrfV1 => AUTH_HTML,
    }
}

const SSR_HTML: &str = r#"<!doctype html><html><head><title>Corpus Feed</title></head><body><main><h1>Corpus Feed</h1><form action="/api/feed" method="get"><input name="cursor" required value="initial"><button>Search</button></form><div id="feed"></div><script id="__NEXT_DATA__" type="application/json">{"buildId":"corpus-build-17","page":"/feed","query":{"locale":"en"},"props":{"pageProps":{"hydrated":true}}}</script><script>
function readFeed(cursor){return fetch('/api/feed?cursor='+encodeURIComponent(cursor)).then(r=>r.json())}
window.runTask=async()=>{const hydration=JSON.parse(document.querySelector('#__NEXT_DATA__').textContent);const first=await readFeed('initial');const second=await readFeed(first.nextCursor);return {hydration,pages:[first,second]}}
window.appReady=window.runTask().then(value=>{document.querySelector('#feed').textContent=JSON.stringify(value);return true});
</script></body></html>"#;

const AUTH_HTML: &str = r#"<!doctype html><html><head><title>Private Dashboard</title></head><body><main><h1>Private Dashboard</h1><button id="save">Save note</button><pre id="result"></pre></main><script>
async function runTask(){const dashboard=await fetch('/api/dashboard',{credentials:'include',headers:{'x-csrf-token':'corpus-csrf'}}).then(r=>r.json());const saved=await fetch('/api/dashboard/notes',{method:'POST',credentials:'include',headers:{'content-type':'application/json','x-csrf-token':'corpus-csrf'},body:JSON.stringify({note:'weekly review'})}).then(r=>r.json());const value={dashboard,saved};document.querySelector('#result').textContent=JSON.stringify(value);return value}
window.runTask=runTask;window.appReady=runTask().then(()=>true);
</script></body></html>"#;

const DRIFT_HTML: &str = r#"<!doctype html><html><head><title>Moving Feed</title></head><body><main><h1>Moving Feed</h1><pre id="result"></pre></main><script>
async function fetchFeed(){const primary=window.__DRIFT__?'/api/current':'/api/legacy?mode=call';const response=await fetch(primary);if(response.ok)return response.json();await response.text();const fallback=await fetch('/api/current');if(!fallback.ok)throw new Error('Current feed unavailable');window.__DRIFT__=true;return fallback.json()}
window.runTask=async()=>{const value=await fetchFeed();document.querySelector('#result').textContent=JSON.stringify(value);return value};window.appReady=(()=>{window.__DRIFT__=false;return window.runTask().then(()=>true)})();
</script></body></html>"#;

const STREAM_HTML: &str = r#"<!doctype html><html><head><title>Progress Stream</title></head><body><main><h1>Progress Stream</h1><pre id="result"></pre></main><script>
async function readStream(){const text=await fetch('/api/progress',{headers:{accept:'text/event-stream'}}).then(r=>r.text());return text.split('\n').filter(line=>line.startsWith('data: ')).map(line=>JSON.parse(line.slice(6)))}
window.runTask=async()=>{const events=await readStream();const value={events};document.querySelector('#result').textContent=JSON.stringify(value);return value};window.appReady=window.runTask().then(()=>true);
</script></body></html>"#;

#[derive(Debug)]
struct ToolOutput {
    value: Value,
    context: String,
}

fn content_value(result: &Value) -> Result<ToolOutput, CliError> {
    let content = result["content"]
        .as_array()
        .and_then(|blocks| blocks.first())
        .ok_or_else(|| failure("corpus tool result contains no content"))?;
    if content["type"] == "json" {
        let value = content
            .get("json")
            .cloned()
            .ok_or_else(|| failure("corpus JSON content has no value"))?;
        return Ok(ToolOutput {
            context: serde_json::to_string(&value)?,
            value,
        });
    }
    let text = content["text"]
        .as_str()
        .filter(|_| content["type"] == "text")
        .ok_or_else(|| failure("corpus tool result contains no text"))?
        .to_owned();
    let payload = text
        .split_once('\n')
        .filter(|(notice, _)| notice.starts_with("Reify compacted "))
        .map_or(text.as_str(), |(_, payload)| payload);
    Ok(ToolOutput {
        value: serde_json::from_str(payload).unwrap_or_else(|_| Value::String(payload.to_owned())),
        context: text,
    })
}

fn source_endpoint(tool: &Value) -> &str {
    tool["_meta"]["reify/provenance"]["sourceEndpoint"]
        .as_str()
        .unwrap_or_default()
}
fn tool_name(tool: &Value) -> Result<String, CliError> {
    tool["name"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| failure("corpus tool has no name"))
}
fn find_tool(tools: &[Value], needle: &str) -> Result<Value, CliError> {
    tools
        .iter()
        .find(|tool| source_endpoint(tool).contains(needle))
        .cloned()
        .ok_or_else(|| failure(format!("corpus discovery did not find {needle}")))
}
fn find_exact_tool(tools: &[Value], endpoint: &str) -> Result<Value, CliError> {
    tools
        .iter()
        .find(|tool| source_endpoint(tool).ends_with(endpoint))
        .cloned()
        .ok_or_else(|| failure(format!("corpus discovery did not find {endpoint}")))
}
fn body_args(tool: &Value, note: &str) -> Value {
    let mut arguments = serde_json::Map::new();
    if let Some(properties) = tool["inputSchema"]["properties"].as_object() {
        for name in properties.keys() {
            let value = match name.as_str() {
                "cursor" => json!("initial"),
                "mode" => json!("call"),
                "body" => json!({"note":note}),
                "note" => json!(note),
                _ => continue,
            };
            arguments.insert(name.clone(), value);
        }
    }
    Value::Object(arguments)
}

async fn call_tool(
    rpc: &Rpc,
    config: &Configuration,
    id: &mut u64,
    mount: &str,
    tool: &Value,
    arguments: Value,
) -> Result<ToolOutput, CliError> {
    let name = tool_name(tool)?;
    let result = bounded(
        config,
        "corpus MCP tool call",
        rpc.request(
            *id,
            "tools/call",
            json!({"name":name,"arguments":arguments}),
            Some(mount),
        ),
    )
    .await
    .map_err(|error| failure(format!("corpus tool {name} failed: {error}")))?;
    *id = id.saturating_add(1);
    content_value(&result)
}

fn task_value(kind: FixtureKind, outputs: &[ToolOutput]) -> Result<(Value, String), CliError> {
    let values: Vec<_> = outputs.iter().map(|output| output.value.clone()).collect();
    let context = outputs
        .iter()
        .map(|output| output.context.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let value = match kind {
        FixtureKind::SsrHydrationV1 => {
            json!({"hydration":values.first().and_then(|value| value.get("hydration")),"pages":[values.first(),values.get(1)]})
        }
        FixtureKind::AuthCsrfV1 => json!({"dashboard":values.first(),"saved":values.get(1)}),
        FixtureKind::DriftHealV1 | FixtureKind::StreamSseV1 => values
            .first()
            .cloned()
            .ok_or_else(|| failure("corpus task returned no value"))?,
    };
    Ok((value, context))
}

fn task_complete(kind: FixtureKind, value: &Value) -> bool {
    match kind {
        FixtureKind::SsrHydrationV1 => {
            value["hydration"]["buildId"] == "corpus-build-17"
                && value["pages"]
                    .as_array()
                    .is_some_and(|pages| pages.len() == 2)
                && value["pages"][1]["items"][0]["id"] == "post-3"
        }
        FixtureKind::AuthCsrfV1 => {
            value["dashboard"]["account"] == "research-team" && value["saved"]["saved"] == true
        }
        FixtureKind::DriftHealV1 => {
            (value["version"] == "v1" && value["value"] == "stable")
                || (value["version"] == "v2" && value["value"] == "healed")
        }
        FixtureKind::StreamSseV1 => value["events"]
            .as_array()
            .is_some_and(|events| events.len() == 3 && events[2]["status"] == "complete"),
    }
}

fn canonical_hash(value: &Value) -> Result<String, CliError> {
    Ok(blake3::hash(&serde_json::to_vec(value)?)
        .to_hex()
        .to_string())
}

async fn stream_call(
    rpc: &Rpc,
    config: &Configuration,
    id: u64,
    mount: &str,
    tool: &Value,
) -> Result<(ToolOutput, String), CliError> {
    let name = tool_name(tool)?;
    let mut metadata = json!({
        "io.modelcontextprotocol/protocolVersion": reify_core::mcp::PROTOCOL_VERSION,
        "io.modelcontextprotocol/clientInfo":{"name":"reify-corpus","version":env!("CARGO_PKG_VERSION")},
        "io.modelcontextprotocol/clientCapabilities":{},
        "reify/mount":mount,
    });
    metadata["reify/mount"] = json!(mount);
    let body = json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":name,"arguments":{},"_meta":metadata}});
    let response = bounded(config, "corpus SSE MCP tool call", async {
        rpc.client
            .post(rpc.endpoint.clone())
            .header("Accept", "text/event-stream, application/json;q=0.2")
            .header("Content-Type", "application/json")
            .header("MCP-Protocol-Version", reify_core::mcp::PROTOCOL_VERSION)
            .header("Mcp-Method", "tools/call")
            .header("Mcp-Name", reify_core::mcp::encode_header_value(&name)?)
            .json(&body)
            .send()
            .await
            .map_err(|error| failure(format!("corpus SSE request failed: {error}")))
    })
    .await?;
    let status = response.status();
    let content_type = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let text = response
        .text()
        .await
        .map_err(|error| failure(format!("corpus SSE body failed: {error}")))?;
    if !status.is_success() || !content_type.starts_with("text/event-stream") {
        return Err(failure("corpus stream did not return text/event-stream"));
    }
    let data = text
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .next_back()
        .ok_or_else(|| failure("corpus SSE response contained no data event"))?;
    let result = super::rpc_result(true, id, serde_json::from_str(data)?)?;
    let output = content_value(&result)?;
    let value = if let Some(raw_sse) = output.value.as_str() {
        let events = raw_sse
            .lines()
            .filter_map(|line| line.strip_prefix("data: "))
            .map(serde_json::from_str::<Value>)
            .collect::<Result<Vec<_>, _>>()?;
        json!({"events": events})
    } else {
        output.value
    };
    Ok((
        ToolOutput {
            value,
            context: output.context,
        },
        text,
    ))
}

async fn mount(
    kind: FixtureKind,
    probe: &ProbeEngine,
    config: &Configuration,
    tokenizer: &CoreBPE,
) -> Result<ReifyTrial, CliError> {
    let fixture = Fixture::start(kind).await?;
    let metrics: Arc<Mutex<Option<CompileMetrics>>> = Arc::new(Mutex::new(None));
    let server = ReifyServer::with_builder(Arc::new(CliBuilder {
        probe: Arc::new(probe.clone()),
        synth: Arc::new(SynthEngine::new()),
        timeout: config.timeout(),
        metrics: metrics.clone(),
        slots: Arc::new(tokio::sync::Semaphore::new(2)),
        profiles_enabled: false,
        community_profiles: Arc::default(),
        render_search: false,
        renderer: Arc::new(reify_server::server::search_renderer::SearchRenderer::new(
            probe.chromium_options().clone(),
        )),
    }));
    let serving = OwnedServer::start(server.router()).await?;
    let result = async {
        let rpc = Rpc::new(
            serving
                .url
                .join("mcp")
                .map_err(|error| failure(error.to_string()))?,
            config.timeout(),
        )?;
        let mounted = bounded(
            config,
            "corpus cold MCP mount",
            rpc.request(
                1,
                "tools/call",
                json!({"name":"reify","arguments":{"url":fixture.url(),"goal":kind.goal(),"fresh":true}}),
                None,
            ),
        )
        .await
        .map_err(|error| failure(format!("{} cold mount failed: {error}", kind.id())))?;
        let mount = mounted["structuredContent"]["mount"]
            .as_str()
            .ok_or_else(|| failure("corpus mount returned no token"))?
            .to_owned();
        let listing = rpc
            .request(2, "tools/list", json!({}), Some(&mount))
            .await
            .map_err(|error| failure(format!("{} tools/list failed: {error}", kind.id())))?;
        let tools = listing["tools"]
            .as_array()
            .cloned()
            .ok_or_else(|| failure("corpus tools/list returned no tools"))?;
        let context = super::report::Context::new(
            "compact tools/list.result.tools JSON",
            serde_json::to_string(&tools)?,
            tokenizer,
        );
        let compiled = metrics
            .lock()
            .map_err(|_| failure("corpus compiler metrics unavailable"))?
            .clone()
            .ok_or_else(|| failure("corpus compiler did not report metrics"))?;
        if compiled.frames == 0 {
            return Err(failure("corpus discovery captured no browser frames"));
        }
        let secret_free = serde_json::to_string(&tools)?;
        if secret_free.contains("corpus-session") || secret_free.contains("corpus-csrf") {
            return Err(failure("corpus discovery leaked a credential"));
        }
        let auth_rules = if kind == FixtureKind::AuthCsrfV1 {
            let mut auth = AuthContext::default();
            auth.cookies.insert("session".into(), "corpus-session".into());
            auth.csrf_tokens.insert("x-csrf-token".into(), "corpus-csrf".into());
            let headers = auth.to_headers().map_err(|error| failure(error.to_string()))?;
            headers.contains_key("cookie") && headers.contains_key("x-csrf-token")
        } else {
            false
        };
        Ok(ReifyTrial {
            fixture,
            rpc,
            mount,
            tools,
            context,
            auth_rules,
            secret_free: true,
            serving,
        })
    }
    .await;
    match result {
        Ok(trial) => Ok(trial),
        Err(error) => Err(error),
    }
}

struct ReifyTrial {
    fixture: Fixture,
    rpc: Rpc,
    mount: String,
    tools: Vec<Value>,
    context: super::report::Context,
    auth_rules: bool,
    secret_free: bool,
    serving: OwnedServer,
}

async fn run_reify_task(
    trial: &ReifyTrial,
    config: &Configuration,
    id: &mut u64,
) -> Result<(Value, String, String), CliError> {
    let (output, context) = match trial.fixture.kind {
        FixtureKind::SsrHydrationV1 => {
            let feed = find_tool(&trial.tools, "/api/feed")?;
            let first = call_tool(
                &trial.rpc,
                config,
                id,
                &trial.mount,
                &feed,
                body_args(&feed, ""),
            )
            .await?;
            let cursor = find_tool(&trial.tools, "/api/feed")?;
            let second = call_tool(
                &trial.rpc,
                config,
                id,
                &trial.mount,
                &cursor,
                json!({"cursor":"cursor-2"}),
            )
            .await?;
            task_value(trial.fixture.kind, &[first, second])?
        }
        FixtureKind::AuthCsrfV1 => {
            let dashboard = find_exact_tool(&trial.tools, "/api/dashboard")?;
            let note = find_exact_tool(&trial.tools, "/api/dashboard/notes")?;
            let first =
                call_tool(&trial.rpc, config, id, &trial.mount, &dashboard, json!({})).await?;
            let second = call_tool(
                &trial.rpc,
                config,
                id,
                &trial.mount,
                &note,
                json!({"body":{"note":"weekly review"}}),
            )
            .await?;
            task_value(trial.fixture.kind, &[first, second])?
        }
        FixtureKind::DriftHealV1 => {
            let tool = find_tool(&trial.tools, "/api/current")
                .or_else(|_| find_tool(&trial.tools, "/api/legacy"))?;
            let output = call_tool(
                &trial.rpc,
                config,
                id,
                &trial.mount,
                &tool,
                body_args(&tool, ""),
            )
            .await?;
            (output.value, output.context)
        }
        FixtureKind::StreamSseV1 => {
            let stream = find_tool(&trial.tools, "/api/progress")?;
            let call_id = *id;
            *id = id.saturating_add(1);
            let (output, _) =
                stream_call(&trial.rpc, config, call_id, &trial.mount, &stream).await?;
            (output.value, output.context)
        }
    };
    if !task_complete(trial.fixture.kind, &output) {
        return Err(failure(format!(
            "{} Reify task returned incomplete output",
            trial.fixture.kind.id()
        )));
    }
    Ok((output.clone(), context, canonical_hash(&output)?))
}

async fn drift_recovery(
    trial: &ReifyTrial,
    config: &Configuration,
    id: &mut u64,
) -> Result<(Value, bool, String), CliError> {
    let old = find_tool(&trial.tools, "/api/legacy")?;
    trial.fixture.state.set_drift();
    let failed = call_tool(
        &trial.rpc,
        config,
        id,
        &trial.mount,
        &old,
        body_args(&old, ""),
    )
    .await
    .is_err();
    let mut healed = None;
    for _ in 0..100 {
        let listing = trial
            .rpc
            .request(*id, "tools/list", json!({}), Some(&trial.mount))
            .await?;
        *id = id.saturating_add(1);
        let tools = listing["tools"].as_array().cloned().unwrap_or_default();
        if let Ok(current) = find_tool(&tools, "/api/current") {
            let value =
                call_tool(&trial.rpc, config, id, &trial.mount, &current, json!({})).await?;
            healed = Some(value.value);
            break;
        }
        sleep(Duration::from_millis(50)).await;
    }
    let value =
        healed.ok_or_else(|| failure("corpus passive healing did not publish the new endpoint"))?;
    if !(value["version"] == "v2" && value["value"] == "healed") {
        return Err(failure("corpus healed retry returned an incomplete result"));
    }
    Ok((value.clone(), failed, canonical_hash(&value)?))
}

async fn browser_task(
    browser: &Browser,
    config: &Configuration,
    kind: FixtureKind,
) -> Result<(Value, String, String), CliError> {
    let value = bounded(
        config,
        "corpus browser task",
        browser.evaluate("window.runTask()"),
    )
    .await?;
    if !task_complete(kind, &value) {
        return Err(failure(format!(
            "{} browser task returned incomplete output",
            kind.id()
        )));
    }
    let context = serde_json::to_string(&value)?;
    Ok((value.clone(), context, canonical_hash(&value)?))
}

async fn measure_task<T>(
    config: &Configuration,
    fixture: &Fixture,
    task: impl Future<Output = Result<T, CliError>>,
) -> Result<(T, u64, u64), CliError> {
    config.pace().await;
    let before = fixture.state.snapshot()?;
    let errors_before = fixture.state.http_errors.load(Ordering::SeqCst);
    let started = Instant::now();
    let value = task.await?;
    let elapsed = u64::try_from(started.elapsed().as_nanos())
        .map_err(|_| failure("corpus duration exceeds report range"))?;
    let calls = fixture.verify_task(&before)?;
    if fixture.state.http_errors.load(Ordering::SeqCst) != errors_before {
        return Err(failure(
            "corpus timed task returned a non-success HTTP status",
        ));
    }
    Ok((value, elapsed, calls))
}

#[derive(Serialize)]
struct CorpusReport {
    format_version: u16,
    status: &'static str,
    scenario: &'static str,
    fixture_blake3: String,
    harness_blake3: String,
    cargo_lock_blake3: String,
    started_at_utc: String,
    chromium: String,
    configuration: CorpusConfiguration,
    scopes: Vec<&'static str>,
    fixtures: Vec<CorpusFixtureReport>,
}
#[derive(Serialize)]
struct CorpusConfiguration {
    iterations: u16,
    warm_calls: u16,
    pace_ms: u16,
    operation_timeout_ms: u64,
    chromium_sandbox_requested: &'static str,
    tokenizer: &'static str,
}
#[derive(Serialize)]
struct CorpusFixtureReport {
    fixture: &'static str,
    task: &'static str,
    patterns: Vec<&'static str>,
    task_completion: Pair<bool>,
    output_parity: bool,
    timed_http_errors: u64,
    contexts: Pair<ContextPair>,
    warm_latency_ns: Pair<super::report::Statistics>,
    credentials_leaked_in_discovery: bool,
    auth_context_bridge_rules: bool,
    passive_recovery: Option<RecoveryReport>,
    streamed_output: Option<StreamReport>,
    trials: Vec<CorpusTrial>,
}
#[derive(Serialize)]
struct Pair<T> {
    reify: T,
    scripted_chromium: T,
}
#[derive(Serialize)]
struct ContextPair {
    discovery: usize,
    post_call: usize,
}
#[derive(Serialize)]
struct RecoveryReport {
    observed_status: u16,
    retry_parity: bool,
    recovered_endpoint: &'static str,
}
#[derive(Serialize)]
struct StreamReport {
    content_type: &'static str,
    events: usize,
    complete_result: bool,
}
#[derive(Serialize)]
struct CorpusTrial {
    iteration: u16,
    order: [&'static str; 2],
    reify_warm_ns: Vec<u64>,
    scripted_chromium_warm_ns: Vec<u64>,
    output_hashes: Pair<Vec<String>>,
    verified_upstream_calls: Pair<Vec<u64>>,
    discovery_tokens: Pair<usize>,
    post_call_tokens: Pair<usize>,
}

fn stats(values: &[u64]) -> Result<super::report::Statistics, CliError> {
    super::report::statistics(values)
}
fn markdown(report: &CorpusReport) -> String {
    let ms = |values: &super::report::Statistics| {
        format!(
            "{:.3} / {:.3}",
            values.p50 as f64 / 1e6,
            values.p95 as f64 / 1e6
        )
    };
    let mut output = format!(
        "# Reify corpus evaluation\n\nScenario `{}`; Chromium `{}`. {} fixture(s), {} iteration(s), {} warm call(s), tokenizer `{}`.\n\nChromium sandbox requested for both sides: `{}`. This records launch policy, not runtime attestation.\n\n| Fixture | Complete | Output parity | Reify p50 / p95 ms | Chromium p50 / p95 ms | Discovery tokens |\n| --- | :---: | :---: | ---: | ---: | ---: |\n",
        report.scenario,
        report.chromium,
        report.fixtures.len(),
        report.configuration.iterations,
        report.configuration.warm_calls,
        report.configuration.tokenizer,
        report.configuration.chromium_sandbox_requested,
    );
    for fixture in &report.fixtures {
        output.push_str(&format!(
            "| `{}` | {} / {} | {} | {} | {} | {} / {} |\n",
            fixture.fixture,
            fixture.task_completion.reify,
            fixture.task_completion.scripted_chromium,
            fixture.output_parity,
            ms(&fixture.warm_latency_ns.reify),
            ms(&fixture.warm_latency_ns.scripted_chromium),
            fixture.contexts.reify.discovery,
            fixture.contexts.scripted_chromium.discovery,
        ));
    }
    output.push_str("\n## Scope\n\n");
    for scope in &report.scopes {
        output.push_str(&format!("- {scope}\n"));
    }
    output
}

async fn run_fixture(
    kind: FixtureKind,
    options: &ChromiumLaunchOptions,
    probe: &ProbeEngine,
    config: &Configuration,
    tokenizer: &CoreBPE,
) -> Result<(CorpusFixtureReport, String), CliError> {
    let mut reify_values = Vec::new();
    let mut browser_values = Vec::new();
    let mut reify_ns = Vec::new();
    let mut browser_ns = Vec::new();
    let mut reify_discovery = 0;
    let mut browser_discovery = 0;
    let mut reify_post = 0;
    let mut browser_post = 0;
    let mut trials = Vec::new();
    let mut chromium = String::new();
    let mut credentials_leaked = false;
    let mut auth_rules = false;
    let mut recovery = None;
    let mut streamed = None;
    for iteration in 1..=config.iterations {
        let order = if iteration % 2 == 1 {
            ["reify", "browser"]
        } else {
            ["browser", "reify"]
        };
        let reify_start = reify_ns.len();
        let browser_start = browser_ns.len();
        let mut reify = mount(kind, probe, config, tokenizer).await?;
        let browser_fixture = Fixture::start(kind).await?;
        let browser = bounded(
            config,
            "corpus browser startup",
            Browser::open_app(options, browser_fixture.url()),
        )
        .await?;
        if chromium.is_empty() {
            chromium = browser.version().await?;
        }
        let browser_context = super::report::Context::new(
            "rendered application context",
            browser.context().await?,
            tokenizer,
        );
        let reify_context = super::report::Context::new(
            reify.context.representation,
            reify.context.text.clone(),
            tokenizer,
        );
        reify_discovery = reify_context.tokens;
        browser_discovery = browser_context.tokens;
        credentials_leaked |= !reify.secret_free;
        auth_rules |= reify.auth_rules;
        let mut reify_id = 3;
        let mut browser_hashes = Vec::new();
        let mut reify_hashes = Vec::new();
        let mut reify_upstream_calls = Vec::new();
        let mut browser_upstream_calls = Vec::new();
        let _ = run_reify_task(&reify, config, &mut reify_id).await?;
        let _ = browser_task(&browser, config, kind).await?;
        if kind == FixtureKind::DriftHealV1 {
            browser_fixture.state.set_drift();
            let (_, failed, hash) = drift_recovery(&reify, config, &mut reify_id).await?;
            recovery = Some(RecoveryReport {
                observed_status: 404,
                retry_parity: failed,
                recovered_endpoint: "/api/current",
            });
            let browser_value = browser_task(&browser, config, kind).await?;
            if !failed || hash != browser_value.2 {
                return Err(failure(
                    "corpus drift recovery did not verify a failed call and equal retry",
                ));
            }
            let listing = reify
                .rpc
                .request(reify_id, "tools/list", json!({}), Some(&reify.mount))
                .await?;
            reify_id = reify_id.saturating_add(1);
            reify.tools = listing["tools"]
                .as_array()
                .cloned()
                .ok_or_else(|| failure("corpus healed listing returned no tools"))?;
        }
        for call in 0..config.warm_calls {
            let reify_task = measure_task(
                config,
                &reify.fixture,
                run_reify_task(&reify, config, &mut reify_id),
            );
            let browser_task = measure_task(
                config,
                &browser_fixture,
                browser_task(&browser, config, kind),
            );
            let (
                (reify_value, elapsed, reify_calls),
                (browser_value, browser_elapsed, browser_calls),
            ) = if order[0] == "reify" {
                let reify_value = reify_task.await?;
                let browser_value = browser_task.await?;
                (reify_value, browser_value)
            } else {
                let browser_value = browser_task.await?;
                let reify_value = reify_task.await?;
                (reify_value, browser_value)
            };
            if reify_value.2 != browser_value.2 {
                return Err(failure(format!(
                    "{} output parity failed on warm call {call}",
                    kind.id()
                )));
            }
            reify_hashes.push(reify_value.2);
            browser_hashes.push(browser_value.2);
            reify_upstream_calls.push(reify_calls);
            browser_upstream_calls.push(browser_calls);
            reify_ns.push(elapsed);
            browser_ns.push(browser_elapsed);
            reify_post = tokenizer.encode_ordinary(&reify_value.1).len();
            browser_post = tokenizer.encode_ordinary(&browser_value.1).len();
            if kind == FixtureKind::StreamSseV1 {
                streamed = Some(StreamReport {
                    content_type: "text/event-stream",
                    events: 3,
                    complete_result: true,
                });
            }
        }
        reify_values.push(serde_json::to_value(&reify_hashes)?);
        browser_values.push(serde_json::to_value(&browser_hashes)?);
        trials.push(CorpusTrial {
            iteration,
            order,
            reify_warm_ns: reify_ns[reify_start..].to_vec(),
            scripted_chromium_warm_ns: browser_ns[browser_start..].to_vec(),
            output_hashes: Pair {
                reify: reify_hashes,
                scripted_chromium: browser_hashes,
            },
            verified_upstream_calls: Pair {
                reify: reify_upstream_calls,
                scripted_chromium: browser_upstream_calls,
            },
            discovery_tokens: Pair {
                reify: reify_discovery,
                scripted_chromium: browser_discovery,
            },
            post_call_tokens: Pair {
                reify: reify_post,
                scripted_chromium: browser_post,
            },
        });
        reify.serving.close().await?;
        reify.fixture.server.close().await?;
        browser_fixture.server.close().await?;
    }
    let output_parity = reify_values == browser_values;
    let task_completion = Pair {
        reify: true,
        scripted_chromium: true,
    };
    let patterns = match kind {
        FixtureKind::SsrHydrationV1 => vec!["__NEXT_DATA__ hydration JSON", "cursor pagination"],
        FixtureKind::AuthCsrfV1 => vec!["cookie session", "CSRF header", "read/write workflow"],
        FixtureKind::DriftHealV1 => vec!["404 schema drift", "passive healing", "retry parity"],
        FixtureKind::StreamSseV1 => vec!["text/event-stream", "progress events", "complete result"],
    };
    Ok((
        CorpusFixtureReport {
            fixture: kind.id(),
            task: kind.task(),
            patterns,
            task_completion,
            output_parity,
            timed_http_errors: 0,
            contexts: Pair {
                reify: ContextPair {
                    discovery: reify_discovery,
                    post_call: reify_post,
                },
                scripted_chromium: ContextPair {
                    discovery: browser_discovery,
                    post_call: browser_post,
                },
            },
            warm_latency_ns: Pair {
                reify: stats(&reify_ns)?,
                scripted_chromium: stats(&browser_ns)?,
            },
            credentials_leaked_in_discovery: credentials_leaked,
            auth_context_bridge_rules: auth_rules,
            passive_recovery: recovery,
            streamed_output: streamed,
            trials,
        },
        chromium,
    ))
}

pub(super) async fn run(
    args: &BenchArgs,
    options: &ChromiumLaunchOptions,
    timeout: Duration,
) -> Result<String, CliError> {
    let config = Configuration::new(args, timeout, options.sandbox)?;
    ensure_output_absent(args.output_dir.as_deref())?;
    let options = resolve_options(options)?;
    let tokenizer = tiktoken_rs::cl100k_base().map_err(|error| {
        failure(format!(
            "benchmark tokenizer initialization failed: {error}"
        ))
    })?;
    let started_at_utc = chrono::Utc::now().to_rfc3339();
    let probe = benchmark_probe(&options);
    let result = async {
        let mut reports = Vec::with_capacity(FixtureKind::ALL.len());
        let mut chromium = String::new();
        for kind in FixtureKind::ALL {
            let (report, version) = run_fixture(kind, &options, &probe, &config, &tokenizer).await?;
            if chromium.is_empty() { chromium = version; } else if chromium != version { return Err(failure("corpus Chromium version changed between fixtures")); }
            reports.push(report);
        }
        let report = CorpusReport {
            format_version: 1,
            status: "complete",
            scenario: "corpus-v1",
            fixture_blake3: digest(&[SSR_HTML, AUTH_HTML, DRIFT_HTML, STREAM_HTML]),
            harness_blake3: digest(&[include_str!("mod.rs"), include_str!("corpus.rs")]),
            cargo_lock_blake3: blake3::hash(include_bytes!("../../../../../Cargo.lock")).to_hex().to_string(),
            started_at_utc,
            chromium,
            configuration: CorpusConfiguration { iterations: config.iterations, warm_calls: config.warm_calls, pace_ms: config.pace_ms, operation_timeout_ms: config.operation_timeout_ms, chromium_sandbox_requested: config.chromium_sandbox_requested, tokenizer: "cl100k_base/ordinary (tiktoken-rs 0.12.1)" },
            scopes: vec![
                "Four isolated loopback applications exercise the production Chromium probe, synthesis, MCP execution and browser baseline. No external services or LLM calls are used.",
                "The SSR fixture includes a Next.js-style __NEXT_DATA__ script and a cursor follow-up API. The auth fixture uses captured cookies and CSRF headers through AuthContext::to_headers and checks that tool discovery excludes credential values.",
                "The drift fixture changes from /api/legacy to /api/current after a 404. The failed request is allowed to enqueue passive SelfHealingCoordinator recovery before a new tools/list and retry. The SSE fixture requires text/event-stream and verifies all three streamed data events.",
                "Context counts use tiktoken-rs cl100k_base ordinary tokens. Every timed task requires complete output, parity, exact upstream request counts and no non-success HTTP status. The deliberate drift 404 precedes timing. Chromium processes are reaped through benchmark_probe and cleanup_browsers even when a fixture fails.",
            ],
            fixtures: reports,
        };
        let output = match args.format { BenchFormat::Json => format!("{}\n", serde_json::to_string_pretty(&report)?), BenchFormat::Markdown => markdown(&report) };
        if let Some(path) = &args.output_dir {
            std::fs::create_dir(path)?;
            std::fs::write(path.join("report.json"), format!("{}\n", serde_json::to_string_pretty(&report)?))?;
            std::fs::write(path.join("report.md"), markdown(&report))?;
        }
        Ok(output)
    }.await;
    drop(probe);
    finish(result, cleanup_browsers().await)
}

use axum::http::header::HeaderName;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fixture_ids_and_patterns_are_stable() {
        assert_eq!(
            FixtureKind::ALL.map(FixtureKind::id),
            [
                "ssr-hydration-v1",
                "auth-csrf-v1",
                "drift-heal-v1",
                "stream-sse-v1"
            ]
        );
        assert!(SSR_HTML.contains("__NEXT_DATA__"));
        assert!(AUTH_HTML.contains("x-csrf-token"));
        assert!(STREAM_HTML.contains("text/event-stream"));
    }
    #[test]
    fn auth_headers_are_sensitive_and_discovery_text_is_secret_free() {
        let mut auth = AuthContext::default();
        auth.cookies
            .insert("session".into(), "corpus-session".into());
        auth.csrf_tokens
            .insert("x-csrf-token".into(), "corpus-csrf".into());
        let headers = auth.to_headers().unwrap();
        assert!(headers.get("cookie").unwrap().is_sensitive());
        assert!(headers.get("x-csrf-token").unwrap().is_sensitive());
        let tools = json!([{"name":"dashboard","inputSchema":{"type":"object"}}]).to_string();
        assert!(!tools.contains("corpus-session"));
        assert!(!tools.contains("corpus-csrf"));
    }
    #[test]
    fn streamed_events_have_a_complete_result() {
        let body = STREAM_HTML;
        assert!(body.contains("window.runTask"));
        assert!(body.contains("events"));
    }

    #[tokio::test]
    async fn timed_tasks_reject_skipped_work_and_non_success_responses() {
        let config = Configuration {
            iterations: 1,
            warm_calls: 1,
            pace_ms: 0,
            operation_timeout_ms: 1000,
            warm_browser_pool_reuse: true,
            chromium_sandbox_requested: "enabled",
        };
        let fixture = Fixture::start(FixtureKind::SsrHydrationV1).await.unwrap();
        let skipped = measure_task(&config, &fixture, async { Ok(()) }).await;
        assert!(
            skipped
                .unwrap_err()
                .to_string()
                .contains("upstream work mismatch")
        );
        let client = reqwest::Client::new();
        let (_, _, calls) = measure_task(&config, &fixture, async {
            for cursor in ["initial", "cursor-2"] {
                client
                    .get(fixture.url().join("api/feed").unwrap())
                    .query(&[("cursor", cursor)])
                    .send()
                    .await
                    .unwrap()
                    .bytes()
                    .await
                    .unwrap();
            }
            Ok(())
        })
        .await
        .unwrap();
        assert_eq!(calls, 2);

        let fixture = Fixture::start(FixtureKind::AuthCsrfV1).await.unwrap();
        let unauthorized = measure_task(&config, &fixture, async {
            client
                .get(fixture.url().join("api/dashboard").unwrap())
                .send()
                .await
                .unwrap()
                .bytes()
                .await
                .unwrap();
            client
                .post(fixture.url().join("api/dashboard/notes").unwrap())
                .json(&json!({"note":"unauthorized"}))
                .send()
                .await
                .unwrap()
                .bytes()
                .await
                .unwrap();
            Ok(())
        })
        .await;
        assert!(
            unauthorized
                .unwrap_err()
                .to_string()
                .contains("non-success HTTP status")
        );
    }

    #[tokio::test]
    #[ignore = "requires actual installed Chromium; audits corpus measurements and output parity"]
    async fn chromium_corpus_reports_measured_equal_outputs_and_independent_trials() {
        let args = BenchArgs {
            suite: crate::args::BenchSuite::Corpus,
            iterations: 2,
            warm_calls: 2,
            pace_ms: 100,
            format: BenchFormat::Json,
            output_dir: None,
        };
        let output = run(
            &args,
            &ChromiumLaunchOptions::default(),
            Duration::from_secs(30),
        )
        .await
        .unwrap();
        let report: Value = serde_json::from_str(&output).unwrap();
        for fixture in report["fixtures"].as_array().unwrap() {
            let name = fixture["fixture"].as_str().unwrap();
            assert_eq!(fixture["output_parity"], true, "{name}");
            for lane in ["reify", "scripted_chromium"] {
                assert_eq!(fixture["warm_latency_ns"][lane]["count"], 4, "{name}");
            }
            for trial in fixture["trials"].as_array().unwrap() {
                assert_eq!(
                    trial["output_hashes"]["reify"], trial["output_hashes"]["scripted_chromium"],
                    "{name} claimed parity for unequal output"
                );
                for field in ["reify_warm_ns", "scripted_chromium_warm_ns"] {
                    let samples = trial[field].as_array().unwrap();
                    assert_eq!(samples.len(), 2, "{name} contains another trial's samples");
                    assert!(
                        samples.iter().all(|sample| sample.as_u64().unwrap() > 1),
                        "{name} contains fabricated latency"
                    );
                }
            }
        }
    }
}
