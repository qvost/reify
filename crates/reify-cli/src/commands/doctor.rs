//! Read-only diagnostics. Only the bounded Chromium version probe starts a process.
use crate::{Cli, CliError, failure, ui};
use serde::Serialize;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::io::AsyncReadExt;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
enum Status {
    Pass,
    Warn,
    Fail,
}
impl Status {
    fn label(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Warn => "warn",
            Self::Fail => "fail",
        }
    }
}

#[derive(Serialize)]
struct Check {
    name: &'static str,
    status: Status,
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<String>,
}
impl Check {
    fn new(name: &'static str, status: Status, message: impl Into<String>) -> Self {
        Self {
            name,
            status,
            message: message.into(),
            path: None,
        }
    }
    fn at(mut self, path: &Path) -> Self {
        self.path = Some(path.to_string_lossy().into_owned());
        self
    }
}

#[derive(Serialize)]
struct Report {
    status: Status,
    checks: Vec<Check>,
}

pub(super) async fn run(cli: &Cli, json: bool) -> Result<(), CliError> {
    let mut checks = vec![chromium(cli).await];
    checks.push(match local_cache_directory() {
        Some(path) => directory("local_profile_cache", &path),
        None => Check::new(
            "local_profile_cache",
            Status::Warn,
            "cannot locate cache directory; set an absolute XDG_CACHE_HOME or HOME",
        ),
    });
    match super::profiles::ProfilePaths::discover(
        cli.profile_dir.clone(),
        cli.profile_trust.clone(),
    ) {
        Ok(paths) => {
            checks.push(directory("community_profiles", &paths.directory));
            checks.push(trust_file(&paths.trust_file).await);
        }
        Err(error) => checks.push(Check::new(
            "community_profiles",
            Status::Warn,
            error.to_string(),
        )),
    }
    checks.push(match &cli.tenant_tokens {
        None => Check::new(
            "REIFY_TENANT_TOKENS",
            Status::Pass,
            "unset; scoped bearer authentication disabled",
        ),
        Some(path) => match super::load_tenant_tokens(path).await {
            Ok(_) => Check::new(
                "REIFY_TENANT_TOKENS",
                Status::Pass,
                "set; valid tenant identities",
            ),
            Err(_) => Check::new(
                "REIFY_TENANT_TOKENS",
                Status::Fail,
                "invalid or unreadable tenant token configuration",
            ),
        },
    });
    checks.push(
        match tokio::net::TcpListener::bind((cli.host.as_str(), cli.port)).await {
            Ok(_) => Check::new(
                "gateway_port",
                Status::Pass,
                format!("{}:{} is available", cli.host, cli.port),
            ),
            Err(_) => Check::new(
                "gateway_port",
                Status::Warn,
                format!(
                    "{}:{} is unavailable; choose --port or reuse the running gateway",
                    cli.host, cli.port
                ),
            ),
        },
    );
    if let Some(endpoint) = std::env::var_os("REIFY_BRIDGE_ENDPOINT") {
        checks.push(bridge_health(&endpoint.to_string_lossy()).await);
    }
    let bridge_set = std::env::var_os("REIFY_BRIDGE_TOKEN").is_some();
    checks.push(Check::new(
        "REIFY_BRIDGE_TOKEN",
        if bridge_set {
            Status::Pass
        } else {
            Status::Warn
        },
        if bridge_set {
            "set"
        } else {
            "unset; required only for reify bridge"
        },
    ));
    checks.push(match cli.otlp_endpoint.as_deref() {
        None => Check::new(
            "OTEL_EXPORTER_OTLP_ENDPOINT",
            Status::Pass,
            "unset; telemetry disabled",
        ),
        Some(endpoint) => match reify_server::validate_endpoint(endpoint) {
            Ok(_) => Check::new(
                "OTEL_EXPORTER_OTLP_ENDPOINT",
                Status::Pass,
                "set; valid OTLP/HTTP base URL",
            ),
            Err(error) => Check::new(
                "OTEL_EXPORTER_OTLP_ENDPOINT",
                Status::Warn,
                format!("set; {error}"),
            ),
        },
    });
    let report = Report {
        status: checks
            .iter()
            .map(|check| check.status)
            .max()
            .unwrap_or(Status::Pass),
        checks,
    };
    if json {
        ui::write_serializable(&report)?;
    } else {
        let mut text = String::new();
        for check in &report.checks {
            text.push_str(&format!(
                "{} {}: {}",
                check.status.label(),
                check.name,
                ui::safe_terminal(&check.message),
            ));
            if let Some(path) = &check.path {
                text.push_str(&format!(" [{}]", ui::safe_terminal(path)));
            }
            text.push('\n');
        }
        text.push_str(&format!("Doctor: {}\n", report.status.label()));
        ui::write_stdout(&text)?;
    }
    if report.status == Status::Fail {
        Err(failure("doctor found a failed required check"))
    } else {
        Ok(())
    }
}

async fn trust_file(path: &Path) -> Check {
    use reify_core::profiles::registry::TrustStore;
    let status = match tokio::fs::File::open(path).await {
        Ok(file) => {
            let mut bytes = Vec::new();
            match file.take(64 * 1024 + 1).read_to_end(&mut bytes).await {
                Ok(_) if TrustStore::from_json(&bytes).is_ok() => {
                    (Status::Pass, "valid local trust policy")
                }
                _ => (Status::Fail, "invalid or unreadable local trust policy"),
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => (
            Status::Pass,
            "not configured; community profiles remain disabled",
        ),
        Err(_) => (Status::Fail, "cannot read local trust policy"),
    };
    Check::new("profile_trust", status.0, status.1).at(path)
}

async fn bridge_health(endpoint: &str) -> Check {
    let healthy = async {
        let url = crate::args::parse_url(endpoint)
            .ok()?
            .join("/health")
            .ok()?;
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(2))
            .build()
            .ok()?;
        let mut request = client.get(url);
        if let Ok(token) = std::env::var("REIFY_BRIDGE_TOKEN") {
            request = request.bearer_auth(token);
        }
        Some(request.send().await.ok()?.status().is_success())
    }
    .await
        == Some(true);
    Check::new(
        "bridge_health",
        if healthy { Status::Pass } else { Status::Warn },
        if healthy {
            "configured bridge /health is reachable"
        } else {
            "configured bridge /health is unavailable"
        },
    )
}

async fn chromium(cli: &Cli) -> Check {
    let binary = match reify_probe::process::discover_in(
        cli.chromium.as_deref(),
        std::env::var_os("HOME").as_deref().map(Path::new),
        std::env::var_os("PATH").as_deref(),
    ) {
        Ok(binary) => binary,
        Err(error) => {
            let check = Check::new("chromium", Status::Fail, error.to_string());
            return match &cli.chromium {
                Some(path) => check.at(path),
                None => check,
            };
        }
    };
    match version(&binary, Duration::from_secs(cli.timeout.min(5))).await {
        Ok(version) => Check::new("chromium", Status::Pass, format!("executable; {version}")),
        Err(message) => Check::new("chromium", Status::Fail, message),
    }
    .at(&binary)
}

async fn version(binary: &Path, timeout: Duration) -> Result<String, String> {
    let mut child = tokio::process::Command::new(binary)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| format!("cannot run --version: {error}"))?;
    let stdout = child.stdout.take();
    let probe = async {
        let read = async {
            let mut bytes = Vec::new();
            if let Some(stdout) = stdout {
                stdout.take(4097).read_to_end(&mut bytes).await?;
            }
            if bytes.len() > 4096 {
                return Err(std::io::Error::other("version output exceeds 4096 bytes"));
            }
            Ok(bytes)
        };
        tokio::try_join!(child.wait(), read)
    };
    let result = match tokio::time::timeout(timeout, probe).await {
        Ok(result) => result.map_err(|error| format!("--version probe failed: {error}")),
        Err(_) => Err(format!("--version timed out after {}s", timeout.as_secs())),
    };
    let (status, bytes) = match result {
        Ok(output) => output,
        Err(message) => {
            // Explicitly kill and reap before returning, including on a read error.
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err(message);
        }
    };
    if !status.success() {
        return Err(format!("--version exited with {status}"));
    }
    let text = String::from_utf8(bytes).map_err(|_| "invalid UTF-8 in version output")?;
    let version = text.lines().next().unwrap_or_default().trim();
    let recognized = [
        "Chromium ",
        "Google Chrome for Testing ",
        "Google Chrome ",
        "Chrome for Testing ",
        "Chrome Headless Shell ",
        "HeadlessChrome ",
    ]
    .iter()
    .any(|prefix| {
        version
            .strip_prefix(prefix)
            .is_some_and(|number| number.starts_with(|c: char| c.is_ascii_digit()))
    });
    if !recognized {
        return Err("--version did not report a Chromium/Chrome version".into());
    }
    Ok(version.to_owned())
}

// Keep this resolution aligned with LocalProfileCache::user_cache in reify-core.
fn local_cache_directory() -> Option<PathBuf> {
    std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")))
        .filter(|path| path.is_absolute())
        .map(|root| root.join("reify/local-profiles"))
}

fn directory(name: &'static str, path: &Path) -> Check {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Check::new(name, Status::Warn, "not created yet; optional storage").at(path);
        }
        Err(error) => {
            return Check::new(
                name,
                Status::Warn,
                format!("cannot inspect directory: {error}"),
            )
            .at(path);
        }
    };
    if !metadata.is_dir() {
        return Check::new(
            name,
            Status::Warn,
            "expected a directory, not a file or symlink",
        )
        .at(path);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = metadata.permissions().mode() & 0o7777;
        if mode & 0o077 != 0 || mode & 0o700 != 0o700 {
            return Check::new(
                name,
                Status::Warn,
                format!("mode {mode:04o}; use mode 0700 for private, usable profile storage"),
            )
            .at(path);
        }
    }
    if let Err(error) = fs::read_dir(path) {
        return Check::new(
            name,
            Status::Warn,
            format!("cannot read directory: {error}"),
        )
        .at(path);
    }
    Check::new(name, Status::Pass, {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            format!(
                "directory exists; mode {:04o}",
                metadata.permissions().mode() & 0o7777
            )
        }
        #[cfg(not(unix))]
        {
            "directory exists; Unix mode checks unavailable".to_owned()
        }
    })
    .at(path)
}
