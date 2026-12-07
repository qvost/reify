//! Command dispatch, cancellation, and cache-aware compilation.
mod bench;
mod doctor;
pub mod gateway;
pub mod install;
pub mod probe;
pub mod profiles;
pub mod watch;
use crate::{Cli, CliError, Command, failure, ui};
use reify_core::domain::Target;
use reify_core::profiles::registry::ProfileCatalog;
use reify_probe::{ProbeDiagnostics, ProbeEngine};
use reify_server::{AppBuilder, ReifyServer, ReifyTelemetry, store::CachedApp};
use reify_synth::SynthEngine;
use reify_telemetry::{CompileStage, SpanOperation};
use std::{
    collections::HashMap,
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{net::TcpListener, sync::watch as shutdown_watch};

/// Real measured phase metrics, never inferred or hardcoded.
#[derive(Clone, Debug)]
pub struct CompileMetrics {
    /// API exchanges retained by the probe.
    pub frames: usize,
    /// Elapsed discovery time, including browser startup when used.
    pub capture_ms: u64,
    /// Elapsed schema compilation time.
    pub synthesis_ms: u64,
    /// Name of the matching in-process catalog entry, if used.
    pub profile: Option<String>,
    /// Time spent resolving and preparing the profile.
    pub profile_match_ms: f64,
    /// Browser acquisitions observed by this compilation's probe, zero for profiles.
    pub probe_diagnostics: ProbeDiagnostics,
}
fn profile_listing(catalog: &ProfileCatalog) -> String {
    let mut output = String::new();
    for profile in reify_core::profiles::PROFILES {
        output.push_str(&format!("{} — {}", profile.name, profile.domain));
        for alias in profile.aliases {
            output.push_str(&format!(", {alias}"));
        }
        output.push('\n');
        for tool in profile.tools {
            output.push_str(&format!("  {}\n", reify_core::profiles::signature(tool)));
        }
    }
    let mut installed: Vec<_> = catalog.profiles().collect();
    installed.sort_by(|left, right| left.domain().cmp(right.domain()));
    for profile in installed {
        output.push_str(&format!(
            "{} — {} [community revision {}, key {}, expires {}]\n",
            ui::safe_terminal(profile.name()),
            profile.domain(),
            profile.revision(),
            profile.key_id(),
            profile.expires_at()
        ));
        for tool in profile.tools() {
            let schema = &tool.definition.input_schema;
            let parameters = schema["properties"]
                .as_object()
                .into_iter()
                .flatten()
                .map(|(name, parameter)| {
                    let required = schema["required"]
                        .as_array()
                        .is_some_and(|items| items.iter().any(|item| item.as_str() == Some(name)));
                    format!(
                        "{name}{}: {}",
                        if required { "" } else { "?" },
                        ui::parameter_type(parameter)
                    )
                })
                .collect::<Vec<_>>()
                .join(", ");
            output.push_str(&format!("  {}({parameters})\n", tool.definition.name));
        }
    }
    output
}
struct CliBuilder {
    probe: Arc<ProbeEngine>,
    synth: Arc<SynthEngine>,
    timeout: Duration,
    metrics: Arc<Mutex<Option<CompileMetrics>>>,
    slots: Arc<tokio::sync::Semaphore>,
    profiles_enabled: bool,
    community_profiles: Arc<ProfileCatalog>,
    render_search: bool,
    renderer: Arc<reify_server::server::search_renderer::SearchRenderer>,
}
impl AppBuilder for CliBuilder {
    fn render_document(
        &self,
        tenant: reify_core::tenant::TenantContext,
        url: url::Url,
        html: Arc<str>,
        budget: Duration,
    ) -> Pin<
        Box<
            dyn Future<
                    Output = Result<Option<reify_probe::RenderedDocument>, reify_core::ReifyError>,
                > + Send
                + '_,
        >,
    > {
        Box::pin(
            self.renderer
                .render(tenant, url, html, budget, self.render_search),
        )
    }
    fn build_for_tenant(
        &self,
        tenant: reify_core::tenant::TenantContext,
        target: Target,
        fresh: bool,
        telemetry: Option<ReifyTelemetry>,
    ) -> Pin<Box<dyn Future<Output = Result<CachedApp, reify_core::ReifyError>> + Send + '_>> {
        Box::pin(async move {
            let scoped = Self {
                probe: Arc::new(self.probe.for_tenant(tenant)),
                synth: self.synth.clone(),
                timeout: self.timeout,
                metrics: self.metrics.clone(),
                slots: self.slots.clone(),
                profiles_enabled: self.profiles_enabled,
                community_profiles: self.community_profiles.clone(),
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
    ) -> Pin<Box<dyn Future<Output = Result<CachedApp, reify_core::ReifyError>> + Send + '_>> {
        self.build_with_telemetry(target, None)
    }
    fn build_with_telemetry(
        &self,
        target: Target,
        telemetry: Option<ReifyTelemetry>,
    ) -> Pin<Box<dyn Future<Output = Result<CachedApp, reify_core::ReifyError>> + Send + '_>> {
        Box::pin(async move {
            if self.profiles_enabled {
                let started = Instant::now();
                let matched = reify_server::prewarmed_app(target.clone())?.or_else(|| {
                    reify_server::community_app(target.clone(), &self.community_profiles)
                });
                if let Some((profile, app)) = matched {
                    *self.metrics.lock().map_err(|_| {
                        reify_core::ReifyError::ExecutionError(
                            "compiler metrics unavailable".into(),
                        )
                    })? = Some(CompileMetrics {
                        frames: 0,
                        capture_ms: 0,
                        synthesis_ms: 0,
                        profile: Some(profile.into()),
                        profile_match_ms: started.elapsed().as_secs_f64() * 1000.0,
                        probe_diagnostics: ProbeDiagnostics::default(),
                    });
                    return Ok(app);
                }
            }
            self.build_live_with_telemetry(target, telemetry).await
        })
    }
    fn build_live(
        &self,
        target: Target,
    ) -> Pin<Box<dyn Future<Output = Result<CachedApp, reify_core::ReifyError>> + Send + '_>> {
        self.build_live_with_telemetry(target, None)
    }
    fn build_live_with_telemetry(
        &self,
        target: Target,
        telemetry: Option<ReifyTelemetry>,
    ) -> Pin<Box<dyn Future<Output = Result<CachedApp, reify_core::ReifyError>> + Send + '_>> {
        Box::pin(async move {
            tokio::time::timeout(self.timeout, async {
                let permit = self.slots.clone().acquire_owned().await.map_err(|_| {
                    reify_core::ReifyError::ExecutionError("compiler stopped".into())
                })?;
                let started = Instant::now();
                let capture = self
                    .probe
                    .probe_with_diagnostics(&target, self.timeout)
                    .await;
                if let Some(telemetry) = &telemetry {
                    telemetry.record_compile(
                        CompileStage::Capture,
                        started.elapsed(),
                        capture.is_ok(),
                    );
                }
                let (captured, probe_diagnostics) = capture?;
                let capture_ms = started.elapsed().as_millis().min(u64::MAX as u128) as u64;
                let frames = captured.frames.len();
                let synth = self.synth.clone();
                let synthesis_telemetry = telemetry.clone();
                let (app, synthesis_ms) = tokio::task::spawn_blocking(move || {
                    // A started blocking job outlives a canceled awaiter. Keep the
                    // builder slot in the job until synthesis has actually stopped.
                    let _permit = permit;
                    let synthesis_started = synthesis_telemetry.as_ref().map(|_| Instant::now());
                    let synthesize = || {
                        synth.synthesize_with_documents(
                            &target,
                            &captured.frames,
                            &captured.auth,
                            &captured.final_url,
                            &captured.documents,
                        )
                    };
                    let output = match synthesis_telemetry
                        .as_ref()
                        .and_then(|telemetry| telemetry.span(SpanOperation::Synthesis))
                    {
                        Some(span) => span.in_scope(synthesize),
                        None => synthesize(),
                    };
                    if let (Some(telemetry), Some(started)) =
                        (&synthesis_telemetry, synthesis_started)
                    {
                        telemetry.record_compile(
                            CompileStage::Synthesis,
                            started.elapsed(),
                            output.is_ok(),
                        );
                    }
                    let output = output?;
                    Ok::<_, reify_core::ReifyError>((
                        CachedApp {
                            target,
                            tools: output.tools,
                            auth: captured.auth,
                            created_at: Instant::now(),
                            ttl: Duration::from_secs(300),
                            rendered_document: captured.rendered_document,
                        },
                        output.synthesis_duration_ms,
                    ))
                })
                .await
                .map_err(|_| {
                    reify_core::ReifyError::ExecutionError("synthesis worker failed".into())
                })??;
                *self.metrics.lock().map_err(|_| {
                    reify_core::ReifyError::ExecutionError("compiler metrics unavailable".into())
                })? = Some(CompileMetrics {
                    frames,
                    capture_ms,
                    synthesis_ms,
                    profile: None,
                    profile_match_ms: 0.0,
                    probe_diagnostics,
                });
                Ok(app)
            })
            .await
            .map_err(|_| {
                reify_core::ReifyError::ExecutionError("website compilation timed out".into())
            })?
        })
    }
}
/// Build a production probe retaining the selected executable and sandbox policy.
pub fn configured_probe(cli: &Cli) -> ProbeEngine {
    let probe = ProbeEngine::with_chromium_options(reify_probe::process::ChromiumLaunchOptions {
        executable: cli.chromium.clone(),
        sandbox: cli.chromium_sandbox.into(),
    })
    .with_deep(cli.deep);
    if (cli.command.is_none() && cli.warm_browser)
        || matches!(
            &cli.command,
            Some(
                Command::Serve {
                    warm_browser: true,
                    ..
                } | Command::Watch { .. }
            )
        )
    {
        probe.with_pool(
            std::num::NonZeroUsize::new(100).unwrap_or(std::num::NonZeroUsize::MIN),
            Duration::from_secs(60),
        )
    } else {
        probe
    }
}
/// Wait until a shared shutdown signal is set or its sender exits.
pub async fn wait_for_shutdown(mut stop: shutdown_watch::Receiver<bool>) {
    while !*stop.borrow_and_update() {
        if stop.changed().await.is_err() {
            break;
        }
    }
}
struct Watcher(tokio::task::JoinHandle<()>);
impl Drop for Watcher {
    fn drop(&mut self) {
        self.0.abort();
    }
}
/// Run a checked invocation until completion or a caller-provided shutdown signal.
/// Servers drain for up to five seconds. Short commands and active capture are
/// canceled promptly; the probe's browser owner handles process reaping.
pub async fn run_with_shutdown<F>(cli: Cli, shutdown: F) -> Result<(), CliError>
where
    F: Future<Output = ()> + Send + 'static,
{
    let telemetry = configured_telemetry(&cli)?;
    run_with_shutdown_and_telemetry(cli, shutdown, telemetry).await
}

/// Configure OTLP only for commands that start a Reify HTTP gateway.
pub fn configured_telemetry(cli: &Cli) -> Result<Option<ReifyTelemetry>, CliError> {
    if !matches!(&cli.command, None | Some(Command::Serve { .. })) {
        return Ok(None);
    }
    cli.otlp_endpoint
        .as_deref()
        .map(ReifyTelemetry::new)
        .transpose()
        .map_err(Into::into)
}

/// Run a checked invocation with an explicitly configured telemetry owner.
pub async fn run_with_shutdown_and_telemetry<F>(
    mut cli: Cli,
    shutdown: F,
    telemetry: Option<ReifyTelemetry>,
) -> Result<(), CliError>
where
    F: Future<Output = ()> + Send + 'static,
{
    if let Some(Command::Doctor { json }) = &cli.command {
        return doctor::run(&cli, *json).await;
    }
    let (signal, stop) = shutdown_watch::channel(false);
    let _watcher = Watcher(tokio::spawn(async move {
        shutdown.await;
        let _ = signal.send(true);
    }));
    let timeout = Duration::from_secs(cli.timeout);
    let color = ui::use_color(cli.color);
    // Remote calls use the gateway's compiler and server, not local discovery state.
    if let Some(Command::Call {
        url,
        tool_name,
        json_arguments,
        goal,
        gateway: Some(endpoint),
        mount,
        list,
        select,
    }) = &mut cli.command
    {
        let mut arguments = json_arguments.take();
        if !select.is_empty() {
            arguments["_select"] = serde_json::json!(select);
        }
        let bearer = std::env::var("REIFY_GATEWAY_TOKEN").ok();
        let result = tokio::select! {
            result = gateway::invoke(endpoint, url, goal.take(), tool_name.as_deref(), arguments,
                gateway::RemoteOptions {
                    fresh: cli.fresh,
                    mount: mount.as_deref(),
                    list: *list,
                    timeout,
                    bearer: bearer.as_deref(),
                    allowed_api_hosts: &cli.allowed_api_hosts,
                }) => result?,
            _ = wait_for_shutdown(stop) => return Err(CliError::Interrupted),
        };
        ui::write_json(&result)?;
        return if result["isError"].as_bool() == Some(true) {
            Err(CliError::ToolFailed)
        } else {
            Ok(())
        };
    }
    let probe = Arc::new(configured_probe(&cli));
    let profiles_used = !cli.fresh
        && matches!(
            &cli.command,
            None | Some(
                Command::Serve { .. }
                    | Command::Call { gateway: None, .. }
                    | Command::Watch { .. }
                    | Command::Profiles
            )
        );
    let paths = if profiles_used || matches!(&cli.command, Some(Command::Pull(_))) {
        match profiles::ProfilePaths::discover(cli.profile_dir.clone(), cli.profile_trust.clone()) {
            Ok(paths) => Some(paths),
            Err(_)
                if cli.profile_dir.is_none()
                    && cli.profile_trust.is_none()
                    && !matches!(&cli.command, Some(Command::Pull(_))) =>
            {
                None
            }
            Err(error) => return Err(error),
        }
    } else {
        None
    };
    let community_profiles = if profiles_used && let Some(paths) = paths.clone() {
        let loaded =
            tokio::task::spawn_blocking(move || profiles::load(&paths, chrono::Utc::now()))
                .await
                .map_err(|_| failure("profile loading worker failed"))??;
        for (domain, reason) in loaded.disabled {
            tracing::warn!(domain, reason, "installed community profile disabled");
        }
        Arc::new(loaded.catalog)
    } else {
        Arc::default()
    };
    if !cli.fresh
        && matches!(
            &cli.command,
            None | Some(Command::Serve { .. } | Command::Call { .. })
        )
    {
        reify_server::warm_profiles()?;
    }
    let metrics = Arc::new(Mutex::new(None));
    let builder = Arc::new(CliBuilder {
        probe: probe.clone(),
        synth: Arc::new(SynthEngine::new()),
        timeout,
        metrics: metrics.clone(),
        slots: Arc::new(tokio::sync::Semaphore::new(2)),
        profiles_enabled: !cli.fresh,
        community_profiles: community_profiles.clone(),
        render_search: cli.render_search,
        renderer: Arc::new(reify_server::server::search_renderer::SearchRenderer::new(
            probe.chromium_options().clone(),
        )),
    });
    let server = ReifyServer::with_builder(builder.clone());
    let server = if let Some(Command::Serve {
        allowed_origins, ..
    }) = &cli.command
    {
        server.with_allowed_origins(allowed_origins.clone())?
    } else {
        server
    };
    let server = match telemetry.clone() {
        Some(telemetry) => server.with_telemetry(telemetry)?,
        None => server,
    };
    let mut tenant_tokens = if matches!(
        &cli.command,
        Some(Command::Serve { .. } | Command::Bridge { .. })
    ) && let Some(path) = &cli.tenant_tokens
    {
        Some(load_tenant_tokens(path).await?)
    } else {
        None
    };
    let server = if matches!(&cli.command, Some(Command::Serve { .. }))
        && let Some(tokens) = tenant_tokens.take()
    {
        server.with_tenant_tokens(tokens)?
    } else {
        server
    };
    match cli.command {
        Some(Command::Doctor { json }) => doctor::run(&cli, json).await,
        Some(Command::Bench(options)) => {
            let report = tokio::select! {
                report = bench::run(&options, probe.chromium_options(), timeout) => report?,
                _ = wait_for_shutdown(stop) => return Err(CliError::Interrupted),
            };
            ui::write_stdout(&report)
        }
        Some(Command::Install(options)) => install::run(&options, color),
        Some(Command::Pull(options)) => {
            let paths = paths.ok_or_else(|| failure("profile paths were not resolved"))?;
            let outcome = profiles::pull(options, paths, timeout, stop).await?;
            ui::write_serializable(&outcome)
        }
        Some(Command::Profiles) => ui::write_stdout(&profile_listing(&community_profiles)),
        Some(Command::Serve { host, port, .. }) => {
            let listener = TcpListener::bind((host.as_str(), port))
                .await
                .map_err(|e| failure(format!("cannot listen on {host}:{port}: {e}")))?;
            let endpoint = gateway::endpoint(listener.local_addr()?);
            ui::write_stdout(&ui::gateway_banner(&endpoint, color))?;
            drain(
                server.serve_listener(listener, wait_for_shutdown(stop.clone())),
                stop,
            )
            .await
        }
        Some(Command::Probe { url, goal }) => {
            let _progress = ui::Progress::start("Inspecting website", color);
            let target = Target::from_url_with_allowed_api_hosts(
                url,
                Some(goal.join(" ")),
                cli.allowed_api_hosts.clone(),
            )?;
            let output = tokio::select! {output=probe.probe(&target,timeout)=>output?,_=wait_for_shutdown(stop)=>return Err(CliError::Interrupted)};
            drop(_progress);
            let compiled = SynthEngine::new().synthesize_with_documents(
                &target,
                &output.frames,
                &output.auth,
                &output.final_url,
                &output.documents,
            )?;
            ui::write_serializable(&probe::report_with_tools(&output, &compiled.tools))?;
            Ok(())
        }
        Some(Command::Watch {
            url,
            goal,
            interval,
            once,
            webhook,
        }) => {
            watch::run_watch_with_catalog_and_timeout(
                url,
                goal,
                interval,
                once,
                webhook,
                cli.fresh,
                cli.color,
                (*probe).clone(),
                community_profiles,
                timeout,
                wait_for_shutdown(stop),
            )
            .await?;
            Ok(())
        }
        Some(Command::Call {
            url,
            tool_name,
            json_arguments,
            goal,
            gateway: _,
            mount,
            list,
            select,
        }) => {
            let mut arguments = json_arguments;
            if !select.is_empty() {
                arguments["_select"] = serde_json::json!(select);
            }
            let result = tokio::select! {
                result=async {
                    let options = gateway::RemoteOptions { fresh: cli.fresh, mount: mount.as_deref(), list, timeout, bearer: None, allowed_api_hosts: &cli.allowed_api_hosts };
                    {
                        // Mount through the trusted API so local compilation
                        // errors retain their actionable browser diagnostics.
                        let target = Target::from_url_with_allowed_api_hosts(
                            url.clone(),
                            goal.clone(),
                            cli.allowed_api_hosts.clone(),
                        )?;
                        let mounted = mount_with_policy(&server, builder.as_ref(), target, cli.fresh, timeout, telemetry.clone()).await?;
                        // The handler owns prepared execution, rendered-document
                        // fallback, response projection and mount routing.
                        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
                        let endpoint = url::Url::parse(&gateway::endpoint(listener.local_addr()?))
                            .map_err(|_| failure("invalid local gateway endpoint"))?;
                        let mut owner = Watcher(tokio::spawn(async move { let _ = server.serve_listener(listener, std::future::pending()).await; }));
                        let result = gateway::invoke(&endpoint,&url,goal,tool_name.as_deref(),arguments,gateway::RemoteOptions { mount: Some(&mounted.token), ..options }).await;
                        owner.0.abort();
                        let _ = (&mut owner.0).await;
                        result
                    }
                }=>result?,_=wait_for_shutdown(stop)=>return Err(CliError::Interrupted)
            };
            ui::write_json(&result)?;
            if result["isError"].as_bool() == Some(true) {
                Err(CliError::ToolFailed)
            } else {
                Ok(())
            }
        }
        Some(Command::Bridge {
            port,
            token,
            session_file,
        }) => {
            let token=token.ok_or_else(||failure("set REIFY_BRIDGE_TOKEN (at least 16 safe ASCII characters) before starting the bridge"))?;
            let bridge = reify_bridge::BridgeServer::with_transport(
                Arc::new(reify_bridge::HttpTransport::new()?),
                token,
            )?;
            let bridge = match tenant_tokens {
                Some(tokens) => bridge.with_tenant_tokens(tokens)?,
                None => bridge,
            };
            if let Some(path) = session_file {
                use tokio::io::AsyncReadExt;
                let file = tokio::fs::File::open(&path).await?;
                let mut bytes = Vec::new();
                file.take(1024 * 1024 + 1).read_to_end(&mut bytes).await?;
                if bytes.len() > 1024 * 1024 {
                    return Err(failure("session file exceeds 1 MiB"));
                }
                let sessions: HashMap<String, reify_core::domain::AuthContext> =
                    serde_json::from_slice(&bytes)
                        .map_err(|_| failure("invalid bridge session file"))?;
                for (domain, auth) in sessions {
                    bridge.store().insert(&domain, auth).await?;
                }
            }
            let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port)).await?;
            ui::write_stdout(&format!(
                "Reify bridge · http://{}\nForwarding requires the configured bearer token.\nCtrl+C to stop\n",
                listener.local_addr()?
            ))?;
            drain(
                bridge.serve_listener(listener, wait_for_shutdown(stop.clone())),
                stop,
            )
            .await
        }
        None => {
            let target = Target::new_with_allowed_api_hosts(
                cli.url
                    .as_ref()
                    .ok_or_else(|| failure("a URL is required"))?
                    .as_str(),
                if cli.goal.is_empty() {
                    None
                } else {
                    Some(cli.goal.join(" "))
                },
                cli.allowed_api_hosts.clone(),
            )?;
            // Reserve the port first; a failed bind must not waste a browser capture.
            let listener=TcpListener::bind((cli.host.as_str(), cli.port)).await.map_err(|e|failure(format!("cannot listen on {}:{}: {e}; stop the existing gateway or use --port <port>", cli.host, cli.port)))?;
            let endpoint = gateway::endpoint(listener.local_addr()?);
            let progress = ui::Progress::start("Discovering and compiling tools", color);
            let mounted = tokio::select! {mounted=mount_with_policy(&server,builder.as_ref(),target,cli.fresh,timeout,telemetry.clone())=>mounted?,_=wait_for_shutdown(stop.clone())=>return Err(CliError::Interrupted)};
            drop(progress);
            let metrics = metrics
                .lock()
                .map_err(|_| failure("compiler metrics unavailable"))?
                .clone();
            ui::write_stdout(&ui::mount_summary(
                &mounted,
                metrics.as_ref(),
                &endpoint,
                color,
            ))?;
            drain(
                server.serve_listener(listener, wait_for_shutdown(stop.clone())),
                stop,
            )
            .await
        }
    }
}

async fn load_tenant_tokens(
    path: &std::path::Path,
) -> Result<reify_core::tenant::TenantTokens, CliError> {
    use tokio::io::AsyncReadExt;
    let bytes = if let Some(json) = path
        .to_str()
        .filter(|value| value.trim_start().starts_with(['[', '{']))
    {
        json.as_bytes().to_vec()
    } else {
        let file = tokio::fs::File::open(path)
            .await
            .map_err(|_| failure("cannot read tenant token configuration"))?;
        let mut bytes = Vec::new();
        file.take(64 * 1024 + 1)
            .read_to_end(&mut bytes)
            .await
            .map_err(|_| failure("cannot read tenant token configuration"))?;
        bytes
    };
    Ok(reify_core::tenant::TenantTokens::from_json(&bytes)?)
}

async fn mount_with_policy(
    server: &ReifyServer,
    builder: &dyn AppBuilder,
    target: Target,
    fresh: bool,
    timeout: Duration,
    telemetry: Option<ReifyTelemetry>,
) -> Result<reify_server::MountedApp, CliError> {
    tokio::time::timeout(timeout, async {
        use reify_core::cache::CacheKey;
        let store = server.store();
        let document_key = CacheKey::from_document(&target);
        let domain_key = CacheKey::from_target(&target);
        if !fresh
            && (store.snapshot(&document_key).await.is_some()
                || store.snapshot(&domain_key).await.is_some())
        {
            return server.mount(target).await;
        }
        // This initial trusted mount runs before serving requests. Compile under
        // the CLI budget, outside the HTTP server's fixed 45-second bootstrap cap.
        // CliBuilder retains its bounded compiler admission through synthesis.
        let app = builder
            .build_for_tenant(Default::default(), target.clone(), fresh, telemetry)
            .await?;
        let key = if app
            .tools
            .iter()
            .all(|tool| tool.execution_mode.is_document())
        {
            document_key
        } else {
            domain_key
        };
        store.insert(key, app).await?;
        if fresh && key == domain_key && document_key != domain_key {
            store.invalidate(&document_key).await;
        }
        let mut mounted = server.mount(target).await?;
        mounted.cache_hit = false;
        Ok(mounted)
    })
    .await
    .map_err(|_| failure("website compilation timed out"))?
    .map_err(Into::into)
}
async fn drain<F>(serving: F, stop: shutdown_watch::Receiver<bool>) -> Result<(), CliError>
where
    F: Future<Output = Result<(), reify_core::ReifyError>>,
{
    tokio::pin!(serving);
    tokio::select! {result=&mut serving=>result.map_err(Into::into),_=wait_for_shutdown(stop)=>{
        match tokio::time::timeout(Duration::from_secs(5),&mut serving).await {Ok(result)=>result.map_err(Into::into),Err(_)=>Ok(())}
    }}
}
/// Wait for Ctrl+C, and on Unix also SIGTERM, without blocking the runtime.
pub async fn shutdown_signal() {
    #[cfg(unix)]
    {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut terminate) => {
                tokio::select! {_=tokio::signal::ctrl_c()=>{},_=terminate.recv()=>{}}
            }
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

#[cfg(all(test, unix))]
struct RecordedChromium {
    root: std::path::PathBuf,
    executable: std::path::PathBuf,
}
#[cfg(all(test, unix))]
impl RecordedChromium {
    fn new() -> Self {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("reify-cli-launch-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        let executable = root.join("chrome");
        let arguments = root
            .join("arguments")
            .to_string_lossy()
            .replace('\'', "'\"'\"'");
        std::fs::write(
            &executable,
            format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > '{arguments}'\nexit 1\n"),
        )
        .unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
        Self { root, executable }
    }
    fn options(
        &self,
        sandbox: reify_probe::process::ChromiumSandbox,
    ) -> reify_probe::process::ChromiumLaunchOptions {
        reify_probe::process::ChromiumLaunchOptions {
            executable: Some(self.executable.clone()),
            sandbox,
        }
    }
    async fn assert_cleaned_policy(&self, sandbox: reify_probe::process::ChromiumSandbox) {
        tokio::task::spawn_blocking(|| {
            reify_probe::process::wait_for_cleanup(Duration::from_secs(5))
        })
        .await
        .unwrap()
        .unwrap();
        let arguments = std::fs::read_to_string(self.root.join("arguments")).unwrap();
        assert_eq!(
            arguments
                .lines()
                .filter(|arg| *arg == "--no-sandbox")
                .count(),
            usize::from(sandbox == reify_probe::process::ChromiumSandbox::Disabled)
        );
        let profile = arguments
            .lines()
            .find_map(|arg| arg.strip_prefix("--user-data-dir="))
            .unwrap();
        assert!(!std::path::Path::new(profile).exists());
    }
}
#[cfg(all(test, unix))]
impl Drop for RecordedChromium {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[tokio::test]
    async fn cli_renderer_preserves_complete_chromium_options() {
        use reify_probe::process::ChromiumSandbox;
        for sandbox in [ChromiumSandbox::Enabled, ChromiumSandbox::Disabled] {
            let fixture = RecordedChromium::new();
            let mut builder = CliBuilder {
                probe: Arc::new(ProbeEngine::with_chromium_options(fixture.options(sandbox))),
                synth: Arc::new(SynthEngine::new()),
                timeout: Duration::from_secs(5),
                metrics: Arc::default(),
                slots: Arc::new(tokio::sync::Semaphore::new(1)),
                profiles_enabled: false,
                community_profiles: Arc::default(),
                render_search: false,
                renderer: Arc::new(reify_server::server::search_renderer::SearchRenderer::new(
                    fixture.options(sandbox),
                )),
            };
            let url = url::Url::parse("http://127.0.0.1:9/search?q=sandbox").unwrap();
            let html: Arc<str> = "<html><main>Search results</main></html>".into();
            assert!(
                builder
                    .render_document(
                        Default::default(),
                        url.clone(),
                        html.clone(),
                        Duration::from_secs(5)
                    )
                    .await
                    .unwrap()
                    .is_none()
            );
            assert!(!fixture.root.join("arguments").exists());
            builder.render_search = true;
            assert!(
                builder
                    .render_document(Default::default(), url, html, Duration::from_secs(5))
                    .await
                    .is_err()
            );
            fixture.assert_cleaned_policy(sandbox).await;
        }
    }
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn profile_compilation_reports_no_browser_work() {
        let metrics = Arc::new(Mutex::new(None));
        let builder = CliBuilder {
            probe: Arc::new(ProbeEngine::with_chromium("/missing/chromium")),
            synth: Arc::new(SynthEngine::new()),
            timeout: Duration::from_secs(1),
            metrics: metrics.clone(),
            slots: Arc::new(tokio::sync::Semaphore::new(2)),
            profiles_enabled: true,
            community_profiles: Arc::default(),
            render_search: false,
            renderer: Arc::new(reify_server::server::search_renderer::SearchRenderer::new(
                Default::default(),
            )),
        };
        builder
            .build(Target::new("https://news.ycombinator.com", None).unwrap())
            .await
            .unwrap();
        let metrics = metrics.lock().unwrap().clone().unwrap();
        assert!(metrics.profile.is_some());
        assert_eq!(metrics.probe_diagnostics, ProbeDiagnostics::default());
    }

    struct DelayedBuilder {
        delay: Duration,
        calls: AtomicUsize,
    }

    impl AppBuilder for DelayedBuilder {
        fn build(
            &self,
            target: Target,
        ) -> Pin<Box<dyn Future<Output = Result<CachedApp, reify_core::ReifyError>> + Send + '_>>
        {
            Box::pin(async move {
                self.calls.fetch_add(1, Ordering::Relaxed);
                tokio::time::sleep(self.delay).await;
                Ok(reify_server::prewarmed_app(target)?.unwrap().1)
            })
        }
    }

    #[tokio::test(start_paused = true)]
    async fn initial_mount_honors_a_budget_longer_than_the_http_bootstrap_cap() {
        let builder = Arc::new(DelayedBuilder {
            delay: Duration::from_secs(46),
            calls: AtomicUsize::new(0),
        });
        let server = ReifyServer::with_builder(builder.clone());
        let task_builder = builder.clone();
        let target = Target::new("https://news.ycombinator.com", None).unwrap();
        let task = tokio::spawn(async move {
            mount_with_policy(
                &server,
                task_builder.as_ref(),
                target,
                false,
                Duration::from_secs(60),
                None,
            )
            .await
        });
        tokio::task::yield_now().await;
        assert_eq!(builder.calls.load(Ordering::Relaxed), 1);
        tokio::time::advance(Duration::from_secs(46)).await;
        tokio::time::resume();
        let mounted = task.await.unwrap().unwrap();
        assert!(!mounted.cache_hit);
        assert!(!mounted.app.tools.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn initial_mount_expires_at_the_configured_budget() {
        let builder = Arc::new(DelayedBuilder {
            delay: Duration::from_secs(2),
            calls: AtomicUsize::new(0),
        });
        let server = ReifyServer::with_builder(builder.clone());
        let error = mount_with_policy(
            &server,
            builder.as_ref(),
            Target::new("https://news.ycombinator.com", None).unwrap(),
            true,
            Duration::from_secs(1),
            None,
        )
        .await
        .err()
        .unwrap();
        assert!(error.to_string().contains("website compilation timed out"));
        assert_eq!(builder.calls.load(Ordering::Relaxed), 1);
    }
}
