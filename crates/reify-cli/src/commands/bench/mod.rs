//! A controlled public experiment over production MCP and real browser paths.
mod browser;
mod corpus;
mod fixture;
mod multi_app;
mod report;
use super::{CliBuilder, CompileMetrics};
use crate::{
    CliError,
    args::{BenchArgs, BenchFormat, BenchSuite},
    failure,
};
use browser::Browser;
use fixture::{Counts, Fixture};
use reify_core::mcp::{PROTOCOL_VERSION, encode_header_value};
use reify_probe::{
    ProbeEngine,
    process::{self, ChromiumLaunchOptions, ChromiumSandbox},
};
use reify_server::ReifyServer;
use reify_synth::SynthEngine;
use report::{Context, Environment, Measurement, Mount, Report, Sample, Summary, Trial, Work};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    future::Future,
    num::NonZeroUsize,
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tiktoken_rs::CoreBPE;
use tokio::{net::TcpListener, sync::watch, task::JoinHandle};
use url::Url;

#[derive(Serialize)]
struct Configuration {
    iterations: u16,
    warm_calls: u16,
    pace_ms: u16,
    operation_timeout_ms: u64,
    warm_browser_pool_reuse: bool,
    chromium_sandbox_requested: &'static str,
}
impl Configuration {
    fn new(
        args: &BenchArgs,
        timeout: Duration,
        sandbox: ChromiumSandbox,
    ) -> Result<Self, CliError> {
        if !(1..=100).contains(&args.iterations)
            || !(1..=1000).contains(&args.warm_calls)
            || u32::from(args.iterations) * u32::from(args.warm_calls) > 10_000
            || args.pace_ms > 10_000
            || timeout < Duration::from_secs(1)
            || timeout > Duration::from_secs(300)
        {
            return Err(failure(
                "benchmark bounds: iterations 1..100, warm-calls 1..1000, at most 10000 timed calls per side, pace-ms 0..10000, timeout 1..300 seconds",
            ));
        }
        Ok(Self {
            iterations: args.iterations,
            warm_calls: args.warm_calls,
            pace_ms: args.pace_ms,
            operation_timeout_ms: timeout.as_millis() as u64,
            warm_browser_pool_reuse: true,
            chromium_sandbox_requested: sandbox_label(sandbox),
        })
    }
    fn timeout(&self) -> Duration {
        Duration::from_millis(self.operation_timeout_ms)
    }
    async fn pace(&self) {
        tokio::time::sleep(Duration::from_millis(u64::from(self.pace_ms))).await;
    }
}
struct OwnedServer {
    url: Url,
    stop: Option<watch::Sender<bool>>,
    task: JoinHandle<Result<(), CliError>>,
}
impl OwnedServer {
    async fn start(router: axum::Router) -> Result<Self, CliError> {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
        let url = Url::parse(&format!("http://{}/", listener.local_addr()?))
            .map_err(|error| failure(error.to_string()))?;
        let (stop, stopped) = watch::channel(false);
        let requests = stopped.clone();
        let router = router.layer(axum::middleware::from_fn(move |request: axum::extract::Request, next: axum::middleware::Next| {
            let stopped = requests.clone();
            async move {
                tokio::select! {
                    biased;
                    _ = super::wait_for_shutdown(stopped) => axum::response::IntoResponse::into_response(axum::http::StatusCode::SERVICE_UNAVAILABLE),
                    response = next.run(request) => response,
                }
            }
        }));
        let task = tokio::spawn(async move {
            axum::serve(listener, router)
                .with_graceful_shutdown(super::wait_for_shutdown(stopped))
                .await
                .map_err(CliError::from)
        });
        Ok(Self {
            url,
            stop: Some(stop),
            task,
        })
    }
    async fn close(mut self) -> Result<(), CliError> {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(true);
        }
        tokio::time::timeout(Duration::from_secs(5), &mut self.task)
            .await
            .map_err(|_| failure("benchmark local server did not shut down within five seconds"))?
            .map_err(|_| failure("benchmark local server task failed"))?
    }
}
impl Drop for OwnedServer {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(true);
        }
        self.task.abort();
    }
}
async fn bounded<T>(
    config: &Configuration,
    scope: &str,
    work: impl Future<Output = Result<T, CliError>>,
) -> Result<T, CliError> {
    tokio::time::timeout(config.timeout(), work)
        .await
        .map_err(|_| failure(format!("benchmark {scope} exceeded its operation timeout")))?
}
async fn cleanup_browsers() -> Result<(), CliError> {
    tokio::task::spawn_blocking(|| process::wait_for_cleanup(Duration::from_secs(15)))
        .await
        .map_err(|_| failure("benchmark Chromium cleanup worker failed"))??;
    Ok(())
}
fn sandbox_label(sandbox: ChromiumSandbox) -> &'static str {
    match sandbox {
        ChromiumSandbox::Enabled => "enabled",
        ChromiumSandbox::Disabled => "disabled",
    }
}
fn resolve_options(options: &ChromiumLaunchOptions) -> Result<ChromiumLaunchOptions, CliError> {
    let executable = match options.executable.as_deref() {
        Some(binary) => process::discover_in(Some(binary), None, None)?,
        None => process::discover()?,
    };
    Ok(ChromiumLaunchOptions {
        executable: Some(executable),
        sandbox: options.sandbox,
    })
}
fn benchmark_probe(options: &ChromiumLaunchOptions) -> ProbeEngine {
    ProbeEngine::with_chromium_options(options.clone()).with_pool(
        NonZeroUsize::new(500).unwrap_or(NonZeroUsize::MIN),
        Duration::from_secs(3600),
    )
}
fn finish<T>(result: Result<T, CliError>, cleanup: Result<(), CliError>) -> Result<T, CliError> {
    match (result, cleanup) {
        (Ok(value), Ok(())) => Ok(value),
        (Err(primary), Err(cleanup)) => Err(failure(format!(
            "{primary}; cleanup also failed: {cleanup}"
        ))),
        (Err(error), _) | (_, Err(error)) => Err(error),
    }
}
fn elapsed_ns(started: Instant) -> Result<u64, CliError> {
    u64::try_from(started.elapsed().as_nanos())
        .map_err(|_| failure("benchmark duration exceeds report range"))
}
fn checked_value(actual: &Value, q: &str, category: Option<&str>) -> Result<(), CliError> {
    if *actual != fixture::expected_result(q, category) {
        return Err(failure(
            "benchmark returned an incorrect or stale catalog result",
        ));
    }
    Ok(())
}
fn checked_sample(
    started: Instant,
    query: String,
    value: Value,
    fixture: &Fixture,
    before: Counts,
) -> Result<Sample, CliError> {
    checked_value(&value, &query, Some("science"))?;
    let elapsed_ns = elapsed_ns(started)?;
    fixture.verify_calls(before, 1)?;
    let bytes = serde_json::to_vec(&value)?;
    Ok(Sample {
        query,
        elapsed_ns,
        response_blake3: blake3::hash(&bytes).to_hex().to_string(),
        response_bytes: bytes.len(),
        completed_upstream_calls: 1,
    })
}
struct Rpc {
    client: reqwest::Client,
    endpoint: Url,
}
impl Rpc {
    fn new(endpoint: Url, timeout: Duration) -> Result<Self, CliError> {
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(timeout)
            .build()
            .map_err(|error| failure(format!("benchmark HTTP client: {error}")))?;
        Ok(Self { client, endpoint })
    }
    async fn request(
        &self,
        id: u64,
        method: &str,
        mut params: Value,
        mount: Option<&str>,
    ) -> Result<Value, CliError> {
        let mut metadata = json!({"io.modelcontextprotocol/protocolVersion":PROTOCOL_VERSION,
            "io.modelcontextprotocol/clientInfo":{"name":"reify-bench","version":env!("CARGO_PKG_VERSION")},
            "io.modelcontextprotocol/clientCapabilities":{}});
        if let Some(mount) = mount {
            metadata["reify/mount"] = json!(mount);
        }
        params["_meta"] = metadata;
        let mut request = self
            .client
            .post(self.endpoint.clone())
            .header("Accept", "application/json")
            .header("MCP-Protocol-Version", PROTOCOL_VERSION)
            .header("Mcp-Method", method);
        if let Some(name) = params["name"].as_str() {
            request = request.header("Mcp-Name", encode_header_value(name)?);
        }
        let mut response = request
            .json(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
            .send()
            .await
            .map_err(|error| failure(format!("benchmark MCP request failed: {error}")))?;
        let status = response.status();
        let mut bytes = Vec::new();
        const MAX_RESPONSE: usize = 1024 * 1024;
        if response
            .content_length()
            .is_some_and(|length| length > MAX_RESPONSE as u64)
        {
            return Err(failure("benchmark MCP response exceeds 1 MiB"));
        }
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|error| failure(format!("benchmark MCP body failed: {error}")))?
        {
            if chunk.len() > MAX_RESPONSE.saturating_sub(bytes.len()) {
                return Err(failure("benchmark MCP response exceeds 1 MiB"));
            }
            bytes.extend_from_slice(&chunk);
        }
        rpc_result(status.is_success(), id, serde_json::from_slice(&bytes)?)
    }
    async fn call(&self, id: u64, name: &str, q: &str, mount: &str) -> Result<Value, CliError> {
        let result = self
            .request(
                id,
                "tools/call",
                json!({"name":name,"arguments":{"q":q,"category":"science"}}),
                Some(mount),
            )
            .await?;
        let content = result["content"]
            .as_array()
            .filter(|content| content.len() == 1)
            .and_then(|content| content.first())
            .ok_or_else(|| {
                failure("benchmark MCP result must contain exactly one content block")
            })?;
        let text = content["text"]
            .as_str()
            .filter(|_| content["type"] == "text")
            .ok_or_else(|| failure("benchmark MCP result contains no JSON text"))?;
        Ok(serde_json::from_str(text)?)
    }
}
fn rpc_result(success: bool, id: u64, mut value: Value) -> Result<Value, CliError> {
    if !success || value.get("error").is_some() || value["jsonrpc"] != "2.0" || value["id"] != id {
        return Err(failure(
            "benchmark received an HTTP failure or invalid JSON-RPC response",
        ));
    }
    let result = value
        .as_object_mut()
        .and_then(|value| value.remove("result"))
        .ok_or_else(|| failure("benchmark RPC response has no result"))?;
    if result["isError"] == true {
        return Err(failure("benchmark MCP tool returned an error"));
    }
    Ok(result)
}
async fn reify_trial(
    index: u16,
    probe: &ProbeEngine,
    config: &Configuration,
    tokenizer: &CoreBPE,
    cases: &[fixture::LabelledInput],
) -> Result<Measurement, CliError> {
    let fixture = Fixture::start().await?;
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
        let started = Instant::now();
        let mounted = bounded(config,"cold MCP mount",rpc.request(1,"tools/call",json!({
            "name":"reify","arguments":{"url":fixture.server.url,"goal":"search","fresh":true}
        }),None)).await?;
        let cold_ns = elapsed_ns(started)?;
        let mount = mounted["structuredContent"]["mount"]
            .as_str()
            .ok_or_else(|| failure("benchmark cold mount returned no token"))?;
        let compiled = metrics
            .lock()
            .map_err(|_| failure("benchmark compiler metrics unavailable"))?
            .clone()
            .ok_or_else(|| failure("benchmark did not run the production compiler"))?;
        if compiled.profile.is_some() || compiled.frames < 2 {
            return Err(failure(
                "benchmark cold mount did not capture two real API observations",
            ));
        }
        let probe_diagnostics = compiled.probe_diagnostics;
        let cold_counts = fixture.counts();
        // SSR admission precedes the browser observation of this search form.
        if cold_counts.pages != 2
            || cold_counts.api_successes < 2
            || cold_counts.api_errors != 0
            || cold_counts.api_requests != cold_counts.api_successes
        {
            return Err(failure(format!(
                "benchmark cold discovery did not complete the expected fixture work: {cold_counts:?}",
            )));
        }
        let listing = rpc.request(2, "tools/list", json!({}), Some(mount)).await?;
        let tools = listing["tools"]
            .as_array()
            .ok_or_else(|| failure("benchmark tools/list has no tools"))?;
        let expected_source = fixture
            .server
            .url
            .join("api/search")
            .map_err(|error| failure(error.to_string()))?;
        let compiled: Vec<_> = tools
            .iter()
            .filter(|tool| !matches!(tool["name"].as_str(), Some("reify" | "reify_call")))
            .collect();
        if compiled.len() != 1 {
            return Err(failure(format!(
                "benchmark expected exactly one observed API tool, found {}",
                compiled.len()
            )));
        }
        let tool = compiled
            .first()
            .ok_or_else(|| failure("benchmark API tool missing"))?;
        if tool["_meta"]["reify/provenance"]["sourceEndpoint"] != expected_source.as_str()
            || tool["annotations"]["readOnlyHint"] != true
        {
            return Err(failure(
                "benchmark selected a profile or document fallback instead of the fixture API",
            ));
        }
        let name = tool["name"]
            .as_str()
            .ok_or_else(|| failure("benchmark API tool has no name"))?;
        let schema = tool["inputSchema"].clone();
        let context = Context::new(
            "compact tools/list.result.tools JSON (includes reify and reify_call)",
            serde_json::to_string(&listing["tools"])?,
            tokenizer,
        );
        let before = fixture.counts();
        let warmup = bounded(config, "MCP warmup", rpc.call(3, name, "warmup", mount)).await?;
        checked_value(&warmup, "warmup", Some("science"))?;
        fixture.verify_calls(before, 1)?;
        let mut warm = Vec::with_capacity(usize::from(config.warm_calls));
        for call in 0..config.warm_calls {
            config.pace().await;
            let query = format!("trial-{index}-call-{call}");
            let before = fixture.counts();
            let started = Instant::now();
            let value = bounded(
                config,
                "warm MCP call",
                rpc.call(u64::from(call) + 4, name, &query, mount),
            )
            .await?;
            warm.push(checked_sample(started, query, value, &fixture, before)?);
        }
        fixture.verify_calls(cold_counts, u64::from(config.warm_calls) + 1)?;
        Measurement::new(
            Mount::new(cold_ns, probe_diagnostics),
            warm,
            context,
            schema,
            cases,
            Work {
                discovery_api_calls: cold_counts.api_successes,
                warmup_api_calls: 1,
                timed_api_calls: u64::from(config.warm_calls),
                final_counts: fixture.counts(),
            },
        )
    }
    .await;
    let result = finish(result, serving.close().await);
    finish(result, fixture.server.close().await)
}
async fn browser_trial(
    index: u16,
    options: &ChromiumLaunchOptions,
    config: &Configuration,
    tokenizer: &CoreBPE,
    cases: &[fixture::LabelledInput],
) -> Result<(Measurement, String), CliError> {
    let fixture = Fixture::start().await?;
    let result = async {
        let started = Instant::now();
        let browser = bounded(
            config,
            "cold browser readiness",
            Browser::open(options, &fixture.server.url),
        )
        .await?;
        let value = bounded(config, "browser cold result", browser.result()).await?;
        checked_value(&value, "initial-two", None)?;
        let cold_ns = elapsed_ns(started)?;
        fixture.verify_calls(Counts::default(), 2)?;
        let cold_counts = fixture.counts();
        if cold_counts.pages != 1 {
            return Err(failure(
                "benchmark browser did not load exactly one fixture page",
            ));
        }
        let version = browser.version().await?;
        let context = Context::new(
            "rendered document.body.outerHTML without script/style/noscript",
            browser.context().await?,
            tokenizer,
        );
        let schema = browser.form_schema().await?;
        let before = fixture.counts();
        let warmup = bounded(
            config,
            "browser warmup",
            browser.submit("warmup", "science"),
        )
        .await?;
        checked_value(&warmup, "warmup", Some("science"))?;
        fixture.verify_calls(before, 1)?;
        let mut warm = Vec::with_capacity(usize::from(config.warm_calls));
        for call in 0..config.warm_calls {
            config.pace().await;
            let query = format!("trial-{index}-call-{call}");
            let before = fixture.counts();
            let started = Instant::now();
            let value = bounded(
                config,
                "warm browser form call",
                browser.submit(&query, "science"),
            )
            .await?;
            warm.push(checked_sample(started, query, value, &fixture, before)?);
        }
        fixture.verify_calls(cold_counts, u64::from(config.warm_calls) + 1)?;
        Ok((
            Measurement::new(
                Mount::new(
                    cold_ns,
                    reify_probe::ProbeDiagnostics {
                        browser_launches: 1,
                        browser_reuses: 0,
                    },
                ),
                warm,
                context,
                schema,
                cases,
                Work {
                    discovery_api_calls: cold_counts.api_successes,
                    warmup_api_calls: 1,
                    timed_api_calls: u64::from(config.warm_calls),
                    final_counts: fixture.counts(),
                },
            )?,
            version,
        ))
    }
    .await;
    finish(result, fixture.server.close().await)
}
fn ensure_output_absent(path: Option<&Path>) -> Result<(), CliError> {
    if let Some(path) = path {
        match std::fs::symlink_metadata(path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
            Ok(_) => return Err(failure("benchmark --output-dir must name a new directory")),
        }
    }
    Ok(())
}
fn load_average() -> Option<String> {
    std::fs::read_to_string("/proc/loadavg")
        .ok()
        .map(|value| value.trim().to_owned())
}

pub(super) async fn run(
    args: &BenchArgs,
    options: &ChromiumLaunchOptions,
    timeout: Duration,
) -> Result<String, CliError> {
    if args.suite == BenchSuite::Corpus {
        return corpus::run(args, options, timeout).await;
    }
    if args.suite == BenchSuite::MultiApp {
        return multi_app::run(args, options, timeout).await;
    }
    let config = Configuration::new(args, timeout, options.sandbox)?;
    ensure_output_absent(args.output_dir.as_deref())?;
    let options = resolve_options(options)?;
    let started_at_utc = chrono::Utc::now().to_rfc3339();
    let load_at_start = load_average();
    let cases = fixture::labelled_inputs()?;
    let tokenizer = tiktoken_rs::cl100k_base().map_err(|error| {
        failure(format!(
            "benchmark tokenizer initialization failed: {error}"
        ))
    })?;
    let mut trials = Vec::with_capacity(usize::from(config.iterations));
    let mut chromium = None;
    let probe = benchmark_probe(&options);
    let trial_result: Result<Vec<_>, CliError> = async {
        for iteration in 1..=config.iterations {
            let (reify, (browser, version), order) = if iteration % 2 == 1 {
                let reify = reify_trial(iteration, &probe, &config, &tokenizer, &cases).await?;
                let browser =
                    browser_trial(iteration, &options, &config, &tokenizer, &cases).await?;
                (reify, browser, ["reify", "browser"])
            } else {
                let browser =
                    browser_trial(iteration, &options, &config, &tokenizer, &cases).await?;
                let reify = reify_trial(iteration, &probe, &config, &tokenizer, &cases).await?;
                (reify, browser, ["browser", "reify"])
            };
            if chromium
                .as_ref()
                .is_some_and(|previous| previous != &version)
            {
                return Err(failure("benchmark Chromium version changed between trials"));
            }
            chromium = Some(version);
            trials.push(Trial {
                iteration,
                order,
                reify,
                browser,
            });
        }
        Ok(trials)
    }
    .await;
    drop(probe);
    let trials = finish(trial_result, cleanup_browsers().await)?;
    let summary = Summary::from_trials(&trials)?;
    let fixture_blake3 = digest(&[fixture::HTML, fixture::CASES, include_str!("fixture.rs")]);
    let harness_blake3 = digest(&[
        include_str!("mod.rs"),
        include_str!("browser.rs"),
        include_str!("report.rs"),
    ]);
    let report = Report {
        format_version: 2,
        status: "complete",
        scenario: "catalog-v1",
        fixture_blake3,
        harness_blake3,
        cargo_lock_blake3: blake3::hash(include_bytes!("../../../../../Cargo.lock"))
            .to_hex()
            .to_string(),
        environment: Environment {
            reify_version: env!("CARGO_PKG_VERSION"),
            started_at_utc,
            os: std::env::consts::OS,
            architecture: std::env::consts::ARCH,
            logical_cpus: std::thread::available_parallelism()
                .ok()
                .map(|value| value.get()),
            debug_assertions: cfg!(debug_assertions),
            chromium: chromium.ok_or_else(|| failure("benchmark has no browser version"))?,
            load_average_at_start: load_at_start,
            load_average_at_end: load_average(),
        },
        configuration: config,
        scopes: vec![
            "Controlled catalog-v1 loopback fixture; one GET API, twelve records, two discovery examples. No external services or LLM calls. This is not a global ranking or general website benchmark.",
            "Reify mount: HTTP bootstrap through live Chromium probe, synthesis, preparation, mount and full JSON response. Empty store, profiles disabled. Each probe uses a fresh incognito context in the serialized shared pool. Actual per-call launch/reuse counts determine readiness: any launch, including CDP recovery, is startup-inclusive; reuse without a launch is pooled-browser fresh-context; zero browser work is separate. Browser readiness always launches fresh Chromium/profile and includes CDP setup, navigation, two fetches and verified rendered result. These scopes do different work; no startup speed ratio is implied. Separate harness invocations provide independent initial process-start observations. Later mounts request pool reuse; OS caches remain warm.",
            "Warm Reify: actual HTTP tools/call with schema validation, production resilience policy, upstream fetch and complete JSON content. Warm browser: CDP fills/submits the real form, awaits fetch/render and extracts the same full result from DOM. Both include request construction, JSON parsing and result equality check; neither includes LLM reasoning or screenshots.",
            "One untimed warmup per side. Both sides use identical unique queries and configured pacing outside timing. Default 100 ms pacing avoids deliberate 10/s origin throttling; --pace-ms 0 may include admission queueing. Fixture no-store and exact upstream deltas disallow cache/no-op successes.",
            "Context sizes use real cl100k_base ordinary tokens over the retained exact text: compact actual tools/list tools array versus script/style-stripped rendered body HTML. These representations convey different information and are not total agent token bills. Tokenization, listing, schema scoring, fixture/server setup and physical cleanup are excluded from latency.",
            "Schema accuracy is balanced held-out input classification, not response-schema inference or an LLM score. Reify uses the actual listed inputSchema. Browser baseline maps live text/search requiredness and select options to JSON Schema. Confusion counts and case outcomes expose missing inferred constraints. Repeating the corpus does not add independent schema coverage.",
            "Context size and imperfect input classification are measured quality outcomes on both sides, never execution failures. All successful warm samples require full expected values and exactly one successful upstream request; any mismatch/error/timeout/cleanup failure aborts. Quantiles use nearest rank. Small readiness groups cannot establish robust tail latency. Host load, browser version, CPU scheduling and shared OS caches affect results; no causal speedup claim is made without profiling.",
        ],
        schema_cases: cases,
        trials,
        summary,
    };
    let output = report.render(args.format)?;
    if let Some(path) = &args.output_dir {
        let json = report.render(BenchFormat::Json)?;
        let markdown = report.render(BenchFormat::Markdown)?;
        std::fs::create_dir(path)?;
        std::fs::write(path.join("report.json"), json)?;
        std::fs::write(path.join("report.md"), markdown)?;
    }
    Ok(output)
}
fn digest(parts: &[&str]) -> String {
    let mut hasher = blake3::Hasher::new();
    for part in parts {
        hasher.update(&(part.len() as u64).to_le_bytes());
        hasher.update(part.as_bytes());
    }
    hasher.finalize().to_hex().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[tokio::test]
    async fn benchmark_probe_and_both_baselines_preserve_launch_options() {
        for sandbox in [ChromiumSandbox::Enabled, ChromiumSandbox::Disabled] {
            let fixture = super::super::RecordedChromium::new();
            let options = resolve_options(&fixture.options(sandbox)).unwrap();
            assert_eq!(options.executable.as_ref(), Some(&fixture.executable));
            assert_eq!(options.sandbox, sandbox);
            let probe = benchmark_probe(&options);
            assert_eq!(probe.chromium_options().executable, options.executable);
            assert_eq!(probe.chromium_options().sandbox, sandbox);
            let url = Url::parse("http://127.0.0.1:9/").unwrap();
            assert!(Browser::open(&options, &url).await.is_err());
            fixture.assert_cleaned_policy(sandbox).await;
            std::fs::remove_file(fixture.root.join("arguments")).unwrap();
            assert!(Browser::open_app(&options, &url).await.is_err());
            fixture.assert_cleaned_policy(sandbox).await;
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn all_native_suites_launch_the_requested_executable_and_sandbox() {
        for suite in [
            BenchSuite::Catalog,
            BenchSuite::Corpus,
            BenchSuite::MultiApp,
        ] {
            for sandbox in [ChromiumSandbox::Enabled, ChromiumSandbox::Disabled] {
                let fixture = super::super::RecordedChromium::new();
                let args = BenchArgs {
                    suite,
                    iterations: 1,
                    warm_calls: 1,
                    pace_ms: 0,
                    format: BenchFormat::Json,
                    output_dir: None,
                };
                let result = run(&args, &fixture.options(sandbox), Duration::from_secs(5)).await;
                assert!(result.is_err(), "{suite:?} accepted a stopped browser");
                fixture.assert_cleaned_policy(sandbox).await;
            }
        }
    }

    #[test]
    fn benchmark_configuration_records_requested_sandbox_mode() {
        let args = BenchArgs {
            suite: BenchSuite::Catalog,
            iterations: 1,
            warm_calls: 1,
            pace_ms: 0,
            format: BenchFormat::Json,
            output_dir: None,
        };
        for (sandbox, label) in [
            (ChromiumSandbox::Enabled, "enabled"),
            (ChromiumSandbox::Disabled, "disabled"),
        ] {
            let config = Configuration::new(&args, Duration::from_secs(1), sandbox).unwrap();
            assert_eq!(
                serde_json::to_value(config).unwrap()["chromium_sandbox_requested"],
                label
            );
        }
    }
    #[test]
    fn rpc_failures_mismatches_and_tool_errors_cannot_be_timed_successes() {
        for (success, body) in [
            (false, json!({"jsonrpc":"2.0","id":1,"result":{}})),
            (true, json!({"jsonrpc":"2.0","id":2,"result":{}})),
            (true, json!({"jsonrpc":"1.0","id":1,"result":{}})),
            (true, json!({"jsonrpc":"2.0","id":1,"error":{"code":-1}})),
            (
                true,
                json!({"jsonrpc":"2.0","id":1,"result":{"isError":true}}),
            ),
            (true, json!({"jsonrpc":"2.0","id":1})),
        ] {
            assert!(rpc_result(success, 1, body).is_err());
        }
        assert_eq!(
            rpc_result(
                true,
                1,
                json!({"jsonrpc":"2.0","id":1,"result":{"ok":true}})
            )
            .unwrap(),
            json!({"ok":true})
        );
    }
    #[test]
    fn bounded_configuration_rejects_programmatic_overflow_and_empty_work() {
        let mut args = BenchArgs {
            suite: BenchSuite::Catalog,
            iterations: 1,
            warm_calls: 1,
            pace_ms: 0,
            format: BenchFormat::Json,
            output_dir: None,
        };
        assert!(
            Configuration::new(&args, Duration::from_secs(1), ChromiumSandbox::Enabled).is_ok()
        );
        args.iterations = 0;
        assert!(
            Configuration::new(&args, Duration::from_secs(1), ChromiumSandbox::Enabled).is_err()
        );
        args.iterations = 100;
        args.warm_calls = 1000;
        assert!(
            Configuration::new(&args, Duration::from_secs(1), ChromiumSandbox::Enabled).is_err()
        );
        args.iterations = 1;
        args.warm_calls = 1;
        assert!(Configuration::new(&args, Duration::ZERO, ChromiumSandbox::Enabled).is_err());
        assert!(Configuration::new(&args, Duration::MAX, ChromiumSandbox::Enabled).is_err());
    }
    #[test]
    fn stale_result_and_changed_rows_are_rejected() {
        let mut result = fixture::expected_result("current", Some("science"));
        assert!(checked_value(&result, "old", Some("science")).is_err());
        result["items"][0]["title"] = json!("incorrect");
        assert!(checked_value(&result, "current", Some("science")).is_err());
    }
    #[tokio::test]
    async fn owned_server_cancels_active_handlers_when_dropped() {
        use std::sync::atomic::{AtomicBool, Ordering};
        struct Active(Arc<AtomicBool>, Option<tokio::sync::oneshot::Sender<()>>);
        impl Drop for Active {
            fn drop(&mut self) {
                self.0.store(false, Ordering::SeqCst);
                if let Some(done) = self.1.take() {
                    let _ = done.send(());
                }
            }
        }
        let active = Arc::new(AtomicBool::new(false));
        let entered = Arc::new(tokio::sync::Notify::new());
        let (done, finished) = tokio::sync::oneshot::channel();
        let done = Arc::new(Mutex::new(Some(done)));
        let handler_active = active.clone();
        let handler_entered = entered.clone();
        let server = OwnedServer::start(axum::Router::new().route(
            "/",
            axum::routing::get(move || {
                let active = handler_active.clone();
                let entered = handler_entered.clone();
                let done = done.clone();
                async move {
                    let _owner = Active(active.clone(), done.lock().unwrap().take());
                    active.store(true, Ordering::SeqCst);
                    entered.notify_one();
                    std::future::pending::<()>().await;
                    axum::http::StatusCode::OK
                }
            }),
        ))
        .await
        .unwrap();
        let url = server.url.clone();
        let request = tokio::spawn(async move {
            reqwest::Client::builder()
                .no_proxy()
                .build()
                .unwrap()
                .get(url)
                .send()
                .await
        });
        tokio::time::timeout(Duration::from_secs(2), entered.notified())
            .await
            .unwrap();
        assert!(active.load(Ordering::SeqCst));
        drop(server);
        tokio::time::timeout(Duration::from_secs(2), finished)
            .await
            .unwrap()
            .unwrap();
        assert!(!active.load(Ordering::SeqCst));
        let _ = tokio::time::timeout(Duration::from_secs(2), request)
            .await
            .unwrap();
    }
    #[tokio::test]
    async fn real_http_rpc_rejects_oversized_invalid_and_failed_responses() {
        use axum::{Router, response::IntoResponse, routing::post};
        for (status, body) in [
            (axum::http::StatusCode::OK, "x".repeat(1024 * 1024 + 1)),
            (axum::http::StatusCode::OK, "not json".into()),
            (
                axum::http::StatusCode::BAD_GATEWAY,
                json!({"jsonrpc":"2.0","id":1,"result":{}}).to_string(),
            ),
            (
                axum::http::StatusCode::OK,
                json!({"jsonrpc":"2.0","id":99,"result":{}}).to_string(),
            ),
        ] {
            let server = OwnedServer::start(Router::new().route(
                "/mcp",
                post(move || {
                    let body = body.clone();
                    async move { (status, body).into_response() }
                }),
            ))
            .await
            .unwrap();
            let rpc = Rpc::new(server.url.join("mcp").unwrap(), Duration::from_secs(2)).unwrap();
            assert!(rpc.request(1, "tools/list", json!({}), None).await.is_err());
            server.close().await.unwrap();
        }
    }
    #[tokio::test]
    async fn owned_listener_stops_when_dropped() {
        let server = OwnedServer::start(axum::Router::new()).await.unwrap();
        let address = server.url.socket_addrs(|| None).unwrap()[0];
        drop(server);
        tokio::task::yield_now().await;
        assert!(tokio::net::TcpStream::connect(address).await.is_err());
    }
}
