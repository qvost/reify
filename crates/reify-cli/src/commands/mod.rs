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
use reify_probe::ProbeEngine;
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
}
impl AppBuilder for CliBuilder {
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
            let permit =
                self.slots.clone().acquire_owned().await.map_err(|_| {
                    reify_core::ReifyError::ExecutionError("compiler stopped".into())
                })?;
            let started = Instant::now();
            let capture = self.probe.probe(&target, self.timeout).await;
            if let Some(telemetry) = &telemetry {
                telemetry.record_compile(CompileStage::Capture, started.elapsed(), capture.is_ok());
            }
            let captured = capture?;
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
                if let (Some(telemetry), Some(started)) = (&synthesis_telemetry, synthesis_started)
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
            });
            Ok(app)
        })
    }
}
/// Build a production probe respecting the explicit executable override.
pub fn configured_probe(cli: &Cli) -> ProbeEngine {
    let probe = cli
        .chromium
        .as_ref()
        .map_or_else(ProbeEngine::new, ProbeEngine::with_chromium);
    if matches!(
        &cli.command,
        Some(Command::Serve {
            warm_browser: true,
            ..
        })
    ) {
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
    cli: Cli,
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
    let timeout = Duration::from_secs(cli.timeout);
    let color = ui::use_color(cli.color);
    let metrics = Arc::new(Mutex::new(None));
    let server = ReifyServer::with_builder(Arc::new(CliBuilder {
        probe: probe.clone(),
        synth: Arc::new(SynthEngine::new()),
        timeout,
        metrics: metrics.clone(),
        slots: Arc::new(tokio::sync::Semaphore::new(2)),
        profiles_enabled: !cli.fresh,
        community_profiles: community_profiles.clone(),
    }));
    let server = match telemetry.clone() {
        Some(telemetry) => server.with_telemetry(telemetry)?,
        None => server,
    };
    let mut tenant_tokens = if matches!(
        &cli.command,
        Some(Command::Serve { .. } | Command::Bridge { .. })
    ) && let Some(path) = &cli.tenant_tokens
    {
        use tokio::io::AsyncReadExt;
        let file = tokio::fs::File::open(path).await?;
        let mut bytes = Vec::new();
        file.take(64 * 1024 + 1).read_to_end(&mut bytes).await?;
        Some(reify_core::tenant::TenantTokens::from_json(&bytes)?)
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
                report = bench::run(&options, cli.chromium.as_deref(), timeout) => report?,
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
            let target = Target::from_url(url, Some(goal.join(" ")))?;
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
            gateway,
        }) => {
            let result = tokio::select! {
                result=async {
                    if let Some(endpoint)=gateway {gateway::call_remote_with_fresh(&endpoint,&url,goal,&tool_name,json_arguments,cli.fresh).await}
                    else {let mounted=server.mount(Target::new(url.as_str(),goal)?).await?;
                        let tool=mounted.app.tools.iter().find(|tool|tool.definition.name==tool_name).ok_or_else(||failure(format!("tool '{tool_name}' was not synthesized; available: {}",mounted.app.tools.iter().map(|t|t.definition.name.as_str()).collect::<Vec<_>>().join(", "))))?;
                        let result=reify_server::proxy::UpstreamProxy::new()?.execute(tool,&json_arguments,&mounted.app.auth).await?;
                        Ok(result.result.into_mcp_value()?)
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
            let target = Target::new(
                cli.url
                    .as_ref()
                    .ok_or_else(|| failure("a URL is required"))?
                    .as_str(),
                if cli.goal.is_empty() {
                    None
                } else {
                    Some(cli.goal.join(" "))
                },
            )?;
            // Reserve the port first; a failed bind must not waste a browser capture.
            let listener=TcpListener::bind("127.0.0.1:8080").await.map_err(|e|failure(format!("cannot listen on 127.0.0.1:8080: {e}; stop the existing gateway or use 'reify serve --port <port>'")))?;
            let progress = ui::Progress::start("Discovering and compiling tools", color);
            let mounted = tokio::select! {mounted=server.mount(target)=>mounted?,_=wait_for_shutdown(stop.clone())=>return Err(CliError::Interrupted)};
            drop(progress);
            let metrics = metrics
                .lock()
                .map_err(|_| failure("compiler metrics unavailable"))?
                .clone();
            ui::write_stdout(&ui::mount_summary(
                &mounted,
                metrics.as_ref(),
                "http://127.0.0.1:8080/mcp",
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
