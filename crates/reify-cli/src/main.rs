use reify_cli::{Cli, CliError, commands};
use std::{io::IsTerminal, process::ExitCode, time::Duration};
use tracing_subscriber::prelude::*;
fn main() -> ExitCode {
    let cli = match Cli::parse_checked_from(std::env::args_os()) {
        Ok(cli) => cli,
        Err(error) => error.exit(),
    };
    // Isolate benchmark configuration before starting any runtime threads.
    // The child inherits every other setting, including tenant provisioning.
    if matches!(&cli.command, Some(reify_cli::Command::Bench(_)))
        && std::env::var_os("REIFY_BRIDGE_TOKEN").is_some()
    {
        let result = std::env::current_exe().and_then(|executable| {
            std::process::Command::new(executable)
                .args(std::env::args_os().skip(1))
                .env_remove("REIFY_BRIDGE_TOKEN")
                .status()
        });
        return match result {
            Ok(status) => ExitCode::from(
                status
                    .code()
                    .and_then(|code| u8::try_from(code).ok())
                    .unwrap_or(1),
            ),
            Err(error) => {
                eprintln!("reify: cannot isolate benchmark: {error}");
                ExitCode::FAILURE
            }
        };
    }
    let color = reify_cli::ui::use_color(cli.color);
    colored::control::set_override(color);
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        // Live capture has nested async poll frames that exceed Windows' default
        // process-entry stack. Command tasks run on workers with explicit headroom.
        .thread_stack_size(4 * 1024 * 1024)
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("reify: cannot start async runtime: {error}");
            return ExitCode::FAILURE;
        }
    };
    let telemetry = match commands::configured_telemetry(&cli) {
        Ok(telemetry) => telemetry,
        Err(error) => {
            eprintln!("reify: cannot initialize OTLP telemetry: {error}");
            return ExitCode::FAILURE;
        }
    };
    let with_ansi =
        cli.color == reify_cli::Color::Always || (color && std::io::stderr().is_terminal());
    let default_filter = if telemetry.is_some() { "info" } else { "warn" };
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(default_filter));
    let tracing_result = if let Some(telemetry) = &telemetry {
        if let Some(otel_layer) = telemetry.tracing_layer::<tracing_subscriber::Registry>() {
            tracing_subscriber::registry()
                .with(otel_layer)
                .with(filter)
                .with(
                    tracing_subscriber::fmt::layer()
                        .with_ansi(with_ansi)
                        .with_writer(std::io::stderr),
                )
                .try_init()
        } else {
            tracing_subscriber::registry()
                .with(filter)
                .with(
                    tracing_subscriber::fmt::layer()
                        .with_ansi(with_ansi)
                        .with_writer(std::io::stderr),
                )
                .try_init()
        }
    } else {
        tracing_subscriber::registry()
            .with(filter)
            .with(
                tracing_subscriber::fmt::layer()
                    .with_ansi(with_ansi)
                    .with_writer(std::io::stderr),
            )
            .try_init()
    };
    if let Err(error) = tracing_result {
        eprintln!("reify: cannot initialize logging: {error}");
        if let Some(telemetry) = &telemetry {
            let _ = telemetry.shutdown();
        }
        return ExitCode::FAILURE;
    }
    let result = runtime.block_on(async {
        tokio::spawn(commands::run_with_shutdown_and_telemetry(
            cli,
            commands::shutdown_signal(),
            telemetry.clone(),
        ))
        .await
        .map_err(|error| {
            CliError::Core(reify_core::ReifyError::ExecutionError(format!(
                "command task failed: {error}"
            )))
        })?
    });
    if let Some(telemetry) = &telemetry
        && telemetry.shutdown().is_err()
    {
        tracing::warn!("OTLP telemetry shutdown failed");
    }
    // Cancel remaining HTTP tasks before waiting for independent browser reapers.
    runtime.shutdown_timeout(Duration::from_secs(5));
    let cleanup = reify_probe::process::wait_for_cleanup(Duration::from_secs(2));
    let result = match (result, cleanup) {
        (Ok(()), Err(error)) => Err(CliError::Core(error)),
        (result, _) => result,
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(CliError::Interrupted) => {
            eprintln!("reify: interrupted");
            ExitCode::from(130)
        }
        Err(CliError::Io(error)) if error.kind() == std::io::ErrorKind::BrokenPipe => {
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("reify: {error}");
            ExitCode::FAILURE
        }
    }
}
