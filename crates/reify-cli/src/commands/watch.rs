//! Autonomous upstream canary checks and schema generation recovery.
use crate::{Color, commands::shutdown_signal, ui};
use chrono::{SecondsFormat, Utc};
use reify_core::{
    ReifyError,
    domain::{CapturedFrame, CompiledTool, Target, ToolKind},
    profiles::registry::ProfileCatalog,
};
use reify_probe::ProbeEngine;
use reify_synth::SynthEngine;
use serde_json::{Value, json};
use std::{collections::BTreeSet, future::Future, sync::Arc, time::Duration};
use tokio::task::JoinSet;
use url::Url;

const PROBE_TIMEOUT: Duration = Duration::from_secs(30);
const HTTP_TIMEOUT: Duration = Duration::from_secs(2);

struct Generation {
    tools: Vec<CompiledTool>,
    frames: Vec<CapturedFrame>,
    fingerprint: String,
    endpoint_routes: Vec<String>,
    profile: Option<&'static str>,
}

#[derive(Default)]
struct Health {
    not_found: Vec<String>,
    unhealthy: Vec<String>,
    unavailable: Vec<String>,
    schema_mismatch: Vec<String>,
}

/// Monitor a target until Ctrl+C/SIGTERM, or perform one canary with once.
pub async fn run_watch(
    url: Url,
    goal: Option<String>,
    interval: u64,
    once: bool,
    webhook: Option<Url>,
    fresh: bool,
    color: Color,
) -> Result<(), ReifyError> {
    run_watch_with_shutdown(
        url,
        goal,
        interval,
        once,
        webhook,
        fresh,
        color,
        shutdown_signal(),
    )
    .await
}

/// Run the canary with an externally managed cancellation future.
#[allow(clippy::too_many_arguments)]
pub async fn run_watch_with_shutdown<F>(
    url: Url,
    goal: Option<String>,
    interval: u64,
    once: bool,
    webhook: Option<Url>,
    fresh: bool,
    color: Color,
    shutdown: F,
) -> Result<(), ReifyError>
where
    F: Future<Output = ()>,
{
    run_watch_with_probe(
        url,
        goal,
        interval,
        once,
        webhook,
        fresh,
        color,
        ProbeEngine::new(),
        shutdown,
    )
    .await
}

/// Run the canary with the CLI's configured probe and cancellation future.
#[allow(clippy::too_many_arguments)]
pub async fn run_watch_with_probe<F>(
    url: Url,
    goal: Option<String>,
    interval: u64,
    once: bool,
    webhook: Option<Url>,
    fresh: bool,
    color: Color,
    probe: ProbeEngine,
    shutdown: F,
) -> Result<(), ReifyError>
where
    F: Future<Output = ()>,
{
    run_watch_with_catalog(
        url,
        goal,
        interval,
        once,
        webhook,
        fresh,
        color,
        probe,
        Arc::default(),
        shutdown,
    )
    .await
}

/// Run a canary with an explicit immutable verified catalog. Expiry is rechecked
/// on every generation refresh; the fresh option bypasses both profile sources.
#[allow(clippy::too_many_arguments)]
pub async fn run_watch_with_catalog<F>(
    url: Url,
    goal: Option<String>,
    interval: u64,
    once: bool,
    webhook: Option<Url>,
    fresh: bool,
    color: Color,
    probe: ProbeEngine,
    community_profiles: Arc<ProfileCatalog>,
    shutdown: F,
) -> Result<(), ReifyError>
where
    F: Future<Output = ()>,
{
    run_watch_with_catalog_and_timeout(
        url,
        goal,
        interval,
        once,
        webhook,
        fresh,
        color,
        probe,
        community_profiles,
        PROBE_TIMEOUT,
        shutdown,
    )
    .await
}

/// Run a canary with a catalog and an explicit browser capture deadline.
#[allow(clippy::too_many_arguments)]
pub async fn run_watch_with_catalog_and_timeout<F>(
    url: Url,
    goal: Option<String>,
    interval: u64,
    once: bool,
    webhook: Option<Url>,
    fresh: bool,
    color: Color,
    probe: ProbeEngine,
    community_profiles: Arc<ProfileCatalog>,
    timeout: Duration,
    shutdown: F,
) -> Result<(), ReifyError>
where
    F: Future<Output = ()>,
{
    let color = ui::use_color(color);
    if !(5..=86_400).contains(&interval) {
        return Err(ReifyError::ExecutionError(
            "watch interval must be between 5 and 86400 seconds".into(),
        ));
    }
    let target = Target::from_url(url, goal)?;
    let probe = probe.with_pool(
        std::num::NonZeroUsize::new(100).unwrap_or(std::num::NonZeroUsize::MIN),
        Duration::from_secs(60),
    );
    let synth = SynthEngine::new();
    let client = http_client()?;
    tokio::pin!(shutdown);

    let initial = tokio::select! {
        result = compile_generation(&target, fresh, &probe, &synth, &community_profiles, timeout) => result?,
        _ = &mut shutdown => {
            ui::write_watch(&ui::watch_line("[STOPPED]", "Shutdown requested.", color))?;
            return Ok(());
        }
    };
    let mut active = initial;
    ui::write_watch(&ui::watch_baseline(
        &target.url,
        active.tools.len(),
        short_hash(&active.fingerprint),
        color,
    ))?;

    let mut timer = tokio::time::interval(Duration::from_secs(interval));
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _ = &mut shutdown => {
                ui::write_watch(&ui::watch_line("[STOPPED]", "Shutdown requested.", color))?;
                return Ok(());
            }
            _ = timer.tick() => {}
        }

        let refreshed = tokio::select! {
            result = compile_generation(&target, fresh, &probe, &synth, &community_profiles, timeout) => result,
            _ = &mut shutdown => {
                ui::write_watch(&ui::watch_line("[STOPPED]", "Shutdown requested.", color))?;
                return Ok(());
            }
        };
        let candidate = match refreshed {
            Ok(generation) => generation,
            Err(error) => {
                ui::write_watch(&ui::watch_line(
                    "[CANARY FAILED]",
                    &format!("Could not refresh the target: {error}"),
                    color,
                ))?;
                if once {
                    return Err(error);
                }
                continue;
            }
        };

        let health = tokio::select! {
            health = inspect_health(&target, &candidate, &client) => health,
            _ = &mut shutdown => {
                ui::write_watch(&ui::watch_line("[STOPPED]", "Shutdown requested.", color))?;
                return Ok(());
            }
        };
        let schema_changed = candidate.fingerprint != active.fingerprint;
        let drift = schema_changed || !health.not_found.is_empty();

        let verified = health.schema_mismatch.is_empty()
            && health.not_found.is_empty()
            && health.unhealthy.is_empty()
            && health.unavailable.is_empty();
        if drift && verified {
            ui::write_watch(&ui::watch_line(
                "[DRIFT DETECTED]",
                "Upstream signature changed! Re-synthesizing...",
                color,
            ))?;
            let old_hash = active.fingerprint.clone();
            let new_hash = candidate.fingerprint.clone();
            let tool_names = candidate
                .tools
                .iter()
                .map(|tool| tool.definition.name.clone())
                .collect::<Vec<_>>();
            let tool_count = candidate.tools.len();
            active = candidate;
            ui::write_watch(&ui::watch_line(
                "[SELF-HEALED]",
                &format!(
                    "Schema updated: {} -> {} ({tool_count} tools).",
                    short_hash(&old_hash),
                    short_hash(&new_hash),
                ),
                color,
            ))?;
            if let Some(webhook) = &webhook
                && let Err(error) = notify_webhook(
                    &client,
                    webhook,
                    &target.url,
                    &old_hash,
                    &new_hash,
                    &tool_names,
                )
                .await
            {
                ui::write_watch(&ui::watch_line(
                    "[WEBHOOK FAILED]",
                    &error.to_string(),
                    color,
                ))?;
            }
        } else if !health.schema_mismatch.is_empty() {
            ui::write_watch(&ui::watch_line(
                "[DRIFT DETECTED]",
                &format!(
                    "Response schema changed: {}",
                    health.schema_mismatch.join(", ")
                ),
                color,
            ))?;
        } else if !health.unhealthy.is_empty() {
            ui::write_watch(&ui::watch_line(
                "[UNHEALTHY]",
                &health.unhealthy.join(", "),
                color,
            ))?;
        } else if !health.unavailable.is_empty() {
            ui::write_watch(&ui::watch_line(
                "[UNAVAILABLE]",
                &format!("Could not verify: {}", health.unavailable.join(", ")),
                color,
            ))?;
        } else if !health.not_found.is_empty() {
            ui::write_watch(&ui::watch_line(
                "[DRIFT DETECTED]",
                &format!(
                    "Endpoints returned HTTP 404: {}",
                    health.not_found.join(", ")
                ),
                color,
            ))?;
        } else {
            ui::write_watch(&ui::watch_heartbeat(&timestamp(), color))?;
        }

        if once {
            if !verified {
                return Err(ReifyError::ExecutionError(
                    "watch canary health verification failed".into(),
                ));
            }
            return Ok(());
        }
    }
}

async fn compile_generation(
    target: &Target,
    fresh: bool,
    probe: &ProbeEngine,
    synth: &SynthEngine,
    community_profiles: &ProfileCatalog,
    timeout: Duration,
) -> Result<Generation, ReifyError> {
    if !fresh && let Some((profile, app)) = reify_server::prewarmed_app(target.clone())? {
        return generation(app.tools, Vec::new(), None, &target.url, Some(profile));
    }
    if !fresh
        && let Some((_, app)) = reify_server::community_app(target.clone(), community_profiles)
    {
        return generation(app.tools, Vec::new(), None, &target.url, Some("community"));
    }

    let output = probe.probe(target, timeout).await?;
    let final_url = output.final_url;
    let documents = output.documents;
    let synthesis_target = target.clone();
    let page_title = output.page_title;
    let frames = output.frames;
    let auth = output.auth;
    let synth = *synth;
    let synth_frames = frames.clone();
    let synth_auth = auth.clone();
    let tools = tokio::task::spawn_blocking(move || {
        synth.synthesize_with_documents(
            &synthesis_target,
            &synth_frames,
            &synth_auth,
            &final_url,
            &documents,
        )
    })
    .await
    .map_err(|_| ReifyError::ExecutionError("schema synthesis worker failed".into()))??
    .tools;
    generation(tools, frames, page_title, &target.url, None)
}

fn generation(
    tools: Vec<CompiledTool>,
    frames: Vec<CapturedFrame>,
    page_title: Option<String>,
    target_url: &Url,
    profile: Option<&'static str>,
) -> Result<Generation, ReifyError> {
    if tools.is_empty() {
        return Err(ReifyError::ExecutionError(
            "no tools were compiled for the watch target".into(),
        ));
    }
    let mut schemas = tools
        .iter()
        .map(|tool| {
            json!({
                "name": tool.definition.name,
                "method": tool.execution.http_method,
                "endpoint": tool.execution.upstream_url_template,
                "input_schema": tool.definition.input_schema,
                "output_schema": tool.definition.output_schema,
            })
        })
        .collect::<Vec<_>>();
    schemas.sort_by(|left, right| left["name"].as_str().cmp(&right["name"].as_str()));
    let endpoint_routes = endpoint_routes(&frames, target_url);
    let mut response_schemas = frames
        .iter()
        .filter_map(|frame| frame.response_body.as_ref().map(json_shape))
        .collect::<Vec<_>>();
    response_schemas.sort_by_key(Value::to_string);
    response_schemas.dedup();
    let representation = json!({
        "tools": schemas,
        "response_schemas": response_schemas,
        "endpoint_routes": endpoint_routes,
        "page_title": page_title,
    });
    let fingerprint = blake3::hash(&serde_json::to_vec(&representation)?)
        .to_hex()
        .to_string();
    Ok(Generation {
        tools,
        frames,
        fingerprint,
        endpoint_routes,
        profile,
    })
}

fn json_shape(value: &Value) -> Value {
    match value {
        Value::Null => json!({"type":"null"}),
        Value::Bool(_) => json!({"type":"boolean"}),
        Value::Number(number) => json!({
            "type": if number.is_i64() || number.is_u64() { "integer" } else { "number" }
        }),
        Value::String(_) => json!({"type":"string"}),
        Value::Array(values) => {
            let mut items = values.iter().map(json_shape).collect::<Vec<_>>();
            items.sort_by_key(Value::to_string);
            items.dedup();
            json!({"type":"array","items":items})
        }
        Value::Object(values) => {
            let properties = values
                .iter()
                .map(|(key, value)| (key.clone(), json_shape(value)))
                .collect::<serde_json::Map<_, _>>();
            json!({"type":"object","properties":properties})
        }
    }
}

async fn inspect_health(
    target: &Target,
    generation: &Generation,
    client: &reqwest::Client,
) -> Health {
    let mut checks = JoinSet::new();
    let mut schema_checks = JoinSet::new();
    let page = target.url.clone();
    let page_client = client.clone();
    checks.spawn(async move {
        (
            "target page".to_owned(),
            request_status(&page_client, &page).await,
        )
    });

    if generation.profile.is_some() {
        for tool in &generation.tools {
            let endpoint = &tool.execution.upstream_url_template;
            let has_required_inputs = tool.definition.input_schema["required"]
                .as_array()
                .is_some_and(|required| !required.is_empty());
            if endpoint.contains('{')
                || endpoint.contains('}')
                || has_required_inputs
                || !tool.execution.http_method.eq_ignore_ascii_case("GET")
                || tool.execution_mode != ToolKind::WireRpc
            {
                continue;
            }
            let Ok(endpoint) = Url::parse(endpoint) else {
                continue;
            };
            let label = tool.definition.name.clone();
            let endpoint_client = client.clone();
            if tool.definition.output_schema.is_none() {
                checks.spawn(
                    async move { (label, request_status(&endpoint_client, &endpoint).await) },
                );
                continue;
            }
            let tool = tool.clone();
            schema_checks.spawn(async move {
                let prepared = reify_synth::compiler::PreparedTool::new(&tool).ok();
                let expected = prepared.map(|prepared| {
                    Box::new(move |value: &Value| prepared.validate_output(Some(value)).is_ok())
                        as Box<dyn Fn(&Value) -> bool + Send>
                });
                inspect_response(&endpoint_client, &endpoint, label, expected).await
            });
        }
    } else {
        for frame in &generation.frames {
            record_status(
                &mut checks,
                frame.url.clone(),
                frame.status_code,
                frame.method.clone(),
            );
            if frame.method.eq_ignore_ascii_case("GET")
                && frame.url != target.url
                && frame.response_headers.iter().any(|(name, value)| {
                    name.eq_ignore_ascii_case("content-type") && value.contains("json")
                })
                && let Some(sample) = &frame.response_body
            {
                let endpoint = frame.url.clone();
                let client = client.clone();
                let label = format!("GET {}", endpoint.path());
                let validator = reify_synth::schema::induce(std::slice::from_ref(sample))
                    .ok()
                    .and_then(|schema| jsonschema::validator_for(&schema).ok());
                schema_checks.spawn(async move {
                    let expected = validator.map(|validator| {
                        Box::new(move |value: &Value| validator.is_valid(value))
                            as Box<dyn Fn(&Value) -> bool + Send>
                    });
                    inspect_response(&client, &endpoint, label, expected).await
                });
            }
        }
    }
    for route in generation
        .endpoint_routes
        .iter()
        .filter(|route| !route.contains(['{', '}']))
    {
        let Ok(endpoint) = target.url.join(route) else {
            continue;
        };
        if endpoint.origin() != target.url.origin() {
            continue;
        }
        let route_client = client.clone();
        let label = format!("GET {route}");
        checks.spawn(async move { (label, request_status(&route_client, &endpoint).await) });
    }

    let mut health = Health::default();
    while let Some(result) = checks.join_next().await {
        let Ok((label, status)) = result else {
            health.unavailable.push("health check task failed".into());
            continue;
        };
        classify_status(&mut health, label, status);
    }
    while let Some(result) = schema_checks.join_next().await {
        match result {
            Ok((label, status, valid)) => {
                if valid == Some(false) {
                    health.schema_mismatch.push(label.clone());
                }
                if status.is_some_and(|status| (200..300).contains(&status)) && valid.is_none() {
                    health.unavailable.push(format!("{label} response schema"));
                }
                classify_status(&mut health, label, status);
            }
            Err(_) => health
                .unavailable
                .push("response schema check task failed".into()),
        }
    }
    health
}

type ResponseValidator = Box<dyn Fn(&Value) -> bool + Send>;

async fn inspect_response(
    client: &reqwest::Client,
    endpoint: &Url,
    label: String,
    validate: Option<ResponseValidator>,
) -> (String, Option<u16>, Option<bool>) {
    let Ok(mut response) = client.get(endpoint.clone()).send().await else {
        return (label, None, None);
    };
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        return (label, Some(status), None);
    }
    let mut bytes = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) if chunk.len() <= (1024 * 1024_usize).saturating_sub(bytes.len()) => {
                bytes.extend_from_slice(&chunk)
            }
            Ok(None) => break,
            _ => return (label, Some(status), None),
        }
    }
    let valid = validate.map(|validate| {
        serde_json::from_slice::<Value>(&bytes).is_ok_and(|value| validate(&value))
    });
    (label, Some(status), valid)
}

fn endpoint_routes(frames: &[CapturedFrame], target_url: &Url) -> Vec<String> {
    fn visit(value: &serde_json::Value, target_url: &Url, routes: &mut BTreeSet<String>) {
        match value {
            serde_json::Value::String(value) => {
                let path = if value.starts_with('/') && !value.starts_with("//") {
                    target_url.join(value).ok().and_then(|url| {
                        (url.origin() == target_url.origin())
                            .then(|| value.split(['?', '#']).next().unwrap_or(value).to_owned())
                    })
                } else {
                    Url::parse(value).ok().and_then(|url| {
                        (url.origin() == target_url.origin()).then(|| url.path().to_owned())
                    })
                };
                if let Some(path) = path.filter(|path| !path.is_empty() && routes.len() < 128) {
                    routes.insert(path);
                }
            }
            serde_json::Value::Array(values) => {
                for value in values {
                    visit(value, target_url, routes);
                }
            }
            serde_json::Value::Object(values) => {
                for (key, value) in values {
                    if key.starts_with('/') {
                        visit(&Value::String(key.clone()), target_url, routes);
                    }
                    visit(value, target_url, routes);
                }
            }
            _ => {}
        }
    }

    let mut routes = BTreeSet::new();
    for frame in frames {
        if frame.url.origin() == target_url.origin()
            && frame.url.path() != "/"
            && routes.len() < 128
        {
            routes.insert(frame.url.path().to_owned());
        }
        if let Some(body) = &frame.response_body {
            visit(body, target_url, &mut routes);
        }
    }
    routes.into_iter().collect()
}

fn record_status(
    checks: &mut JoinSet<(String, Option<u16>)>,
    url: Url,
    status: u16,
    method: String,
) {
    let label = format!("{method} {}", ui::watch_display_url(&url));
    checks.spawn(async move { (label, Some(status)) });
}

async fn request_status(client: &reqwest::Client, url: &Url) -> Option<u16> {
    if url.as_str().contains('{') || url.as_str().contains('}') {
        return None;
    }
    match client.head(url.clone()).send().await {
        Ok(response) if matches!(response.status().as_u16(), 405 | 501) => client
            .get(url.clone())
            .header(reqwest::header::RANGE, "bytes=0-0")
            .send()
            .await
            .ok()
            .map(|response| response.status().as_u16()),
        Ok(response) => Some(response.status().as_u16()),
        Err(_) => None,
    }
}

fn classify_status(health: &mut Health, label: String, status: Option<u16>) {
    match status {
        Some(404) => health.not_found.push(label),
        Some(code) if !(200..400).contains(&code) => {
            health
                .unhealthy
                .push(format!("{label} returned HTTP {code}"));
        }
        None => health.unavailable.push(label),
        Some(_) => {}
    }
}

async fn notify_webhook(
    client: &reqwest::Client,
    webhook: &Url,
    target: &Url,
    old_hash: &str,
    new_hash: &str,
    tools: &[String],
) -> Result<(), ReifyError> {
    let payload = json!({
        "event": "schema_drift",
        "target": target.as_str(),
        "old_hash": old_hash,
        "new_hash": new_hash,
        "tools": tools,
        "timestamp": timestamp(),
    });
    let response = client
        .post(webhook.clone())
        .json(&payload)
        .send()
        .await
        .map_err(|_| ReifyError::ExecutionError("webhook request failed".into()))?;
    if !response.status().is_success() {
        return Err(ReifyError::ExecutionError(format!(
            "webhook returned HTTP {}",
            response.status()
        )));
    }
    Ok(())
}

fn http_client() -> Result<reqwest::Client, ReifyError> {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(HTTP_TIMEOUT)
        .timeout(HTTP_TIMEOUT)
        .user_agent(concat!("reify-watch/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|error| {
            ReifyError::ExecutionError(format!("cannot create canary client: {error}"))
        })
}

fn timestamp() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn short_hash(hash: &str) -> &str {
    hash.get(..12).unwrap_or(hash)
}

#[cfg(test)]
#[path = "../../../../test-support/profile_registry.rs"]
mod registry_fixture;

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use reify_core::domain::ResourceType;
    use serde_json::json;
    use std::collections::HashMap;
    use uuid::Uuid;

    #[tokio::test]
    async fn failed_webhook_requests_do_not_disclose_the_webhook_url() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let webhook = Url::parse(&format!(
            "http://{}/alert?token=audit-webhook-secret",
            listener.local_addr().unwrap()
        ))
        .unwrap();
        let peer = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            drop(stream);
        });
        let error = notify_webhook(
            &http_client().unwrap(),
            &webhook,
            &Url::parse("https://example.test/").unwrap(),
            "before",
            "after",
            &[],
        )
        .await
        .unwrap_err()
        .to_string();
        peer.await.unwrap();

        assert!(error.contains("webhook request failed"));
        assert!(!error.contains("audit-webhook-secret"), "{error}");
        assert!(!error.contains(webhook.as_str()), "{error}");
    }

    #[tokio::test]
    async fn community_generations_recheck_expiry_and_fresh_bypasses_the_catalog() {
        use reify_core::profiles::registry::TrustStore;
        let now = Utc::now();
        let domain = "catalog.example";
        let origin = "https://api.catalog.example";
        let payload = registry_fixture::payload(domain, origin, now);
        let trust = TrustStore::from_json(
            &serde_json::to_vec(&registry_fixture::trust_json(&[domain], &[origin])).unwrap(),
        )
        .unwrap();
        let profile = trust
            .verify(&registry_fixture::sign(&payload), domain, now)
            .unwrap();
        let catalog = ProfileCatalog::new([profile]).unwrap();
        let probe = ProbeEngine::with_chromium("/missing/community-watch-chromium");
        let target = Target::new("https://catalog.example", Some("search".into())).unwrap();
        let generation = compile_generation(
            &target,
            false,
            &probe,
            &SynthEngine::new(),
            &catalog,
            PROBE_TIMEOUT,
        )
        .await
        .unwrap();
        assert!(generation.profile.is_some());
        assert_eq!(generation.tools[0].definition.name, "search_items");
        assert!(
            compile_generation(
                &target,
                true,
                &probe,
                &SynthEngine::new(),
                &catalog,
                PROBE_TIMEOUT
            )
            .await
            .is_err()
        );
        let past = now - chrono::Duration::hours(2);
        let payload = registry_fixture::payload(domain, origin, past);
        let expired = trust
            .verify(&registry_fixture::sign(&payload), domain, past)
            .unwrap();
        let expired = ProfileCatalog::new([expired]).unwrap();
        assert!(
            compile_generation(
                &target,
                false,
                &probe,
                &SynthEngine::new(),
                &expired,
                PROBE_TIMEOUT
            )
            .await
            .is_err()
        );
    }

    #[tokio::test]
    async fn embedded_profile_watch_setup_does_not_require_network() {
        let target = Target::new("https://news.ycombinator.com", None).unwrap();
        let generation = compile_generation(
            &target,
            false,
            &ProbeEngine::new(),
            &SynthEngine::new(),
            &ProfileCatalog::default(),
            PROBE_TIMEOUT,
        )
        .await
        .unwrap();

        assert_eq!(generation.profile, Some("Hacker News"));
        assert_eq!(generation.tools.len(), 2);
        let baseline = ui::watch_baseline(
            &target.url,
            generation.tools.len(),
            short_hash(&generation.fingerprint),
            false,
        );
        assert!(baseline.contains("[BASELINE] 2 tools active."));
    }

    fn captured_state(target: &Url, endpoint: &str) -> CapturedFrame {
        CapturedFrame {
            id: Uuid::new_v4(),
            url: target.clone(),
            method: "GET".into(),
            request_headers: HashMap::new(),
            request_body: None,
            status_code: 200,
            response_headers: HashMap::from([("content-type".into(), "application/json".into())]),
            response_body: Some(json!({"props":{"endpoint":endpoint,"items":[{"id":1}]}})),
            timestamp: Utc::now(),
            resource_type: ResourceType::Other,
        }
    }

    #[test]
    fn endpoint_reference_changes_are_part_of_the_schema_fingerprint() {
        let target = Url::parse("https://example.com/").unwrap();
        let profile = reify_core::profiles::PROFILES
            .iter()
            .find(|profile| profile.name == "Hacker News")
            .unwrap();
        let tools = reify_core::profiles::compile_tools(profile, None)
            .unwrap()
            .unwrap();
        let before = generation(
            tools.clone(),
            vec![captured_state(&target, "https://example.com/api/v1")],
            None,
            &target,
            None,
        )
        .unwrap();
        let after = generation(
            tools,
            vec![captured_state(&target, "https://example.com/api/v2")],
            None,
            &target,
            None,
        )
        .unwrap();

        assert_eq!(before.endpoint_routes, ["/api/v1"]);
        assert_eq!(after.endpoint_routes, ["/api/v2"]);
        assert_ne!(before.fingerprint, after.fingerprint);
    }

    #[test]
    fn route_templates_include_non_api_paths_without_following_other_origins() {
        let target = Url::parse("https://example.com/").unwrap();
        let mut frame = captured_state(&target, "/graphql");
        frame.response_body = Some(json!({"routes":{
            "/v1/items/{item_id}":{}, "/graphql":{}, "/users/{id}":{},
            "external":"https://other.example/private", "same_origin":"https://example.com/search"
            , "escape":"/\\other.example/private", "/\\other.example/secret":{},
            "network_path":"//other.example/private"
        }}));
        assert_eq!(
            endpoint_routes(&[frame], &target),
            ["/graphql", "/search", "/users/{id}", "/v1/items/{item_id}"]
        );
    }

    #[tokio::test]
    async fn canary_checks_live_response_schemas_and_http_failures() {
        use axum::{Router, response::IntoResponse, routing::get};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let root = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        let router = Router::new()
            .route(
                "/changed",
                get(|| async { axum::Json(json!({"items":"wrong"})) }),
            )
            .route(
                "/failed",
                get(|| async { axum::http::StatusCode::SERVICE_UNAVAILABLE.into_response() }),
            );
        let server = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        let schema = jsonschema::validator_for(
            &json!({"type":"object","properties":{"items":{"type":"array"}},"required":["items"]}),
        )
        .unwrap();
        let checked = inspect_response(
            &http_client().unwrap(),
            &root.join("changed").unwrap(),
            "changed".into(),
            Some(Box::new(move |value| schema.is_valid(value))),
        )
        .await;
        assert_eq!(checked.1, Some(200));
        assert_eq!(checked.2, Some(false));
        let failed = inspect_response(
            &http_client().unwrap(),
            &root.join("failed").unwrap(),
            "failed".into(),
            None,
        )
        .await;
        assert_eq!(failed.1, Some(503));
        assert_eq!(failed.2, None);
        server.abort();
        let _ = server.await;
    }
}
