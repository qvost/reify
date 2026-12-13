//! Clap parser and boundary validation, shared with integration tests.
use clap::{CommandFactory, FromArgMatches, Parser, Subcommand, ValueEnum, error::ErrorKind};
use reify_core::domain::Target;
use serde_json::Value;
use std::path::PathBuf;
use url::Url;
/// Explicit terminal color preference.
#[derive(Clone, Copy, Debug, ValueEnum, PartialEq, Eq)]
pub enum Color {
    /// Detect a terminal and honor NO_COLOR.
    Auto,
    /// Always emit ANSI styles.
    Always,
    /// Never emit ANSI styles.
    Never,
}
/// Requested Chromium platform sandbox policy.
#[derive(Clone, Copy, Debug, ValueEnum, PartialEq, Eq)]
pub enum ChromiumSandbox {
    /// Use Chromium's normal platform sandbox.
    Enabled,
    /// Disable the sandbox explicitly for a restricted deployment.
    Disabled,
}
impl From<ChromiumSandbox> for reify_probe::process::ChromiumSandbox {
    fn from(value: ChromiumSandbox) -> Self {
        match value {
            ChromiumSandbox::Enabled => Self::Enabled,
            ChromiumSandbox::Disabled => Self::Disabled,
        }
    }
}
/// Agent configuration layouts supported by the installer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum InstallAgent {
    /// Cursor editor.
    Cursor,
    /// Claude Code.
    Claude,
    /// OpenAI Codex. Project settings require a trusted project.
    Codex,
    /// Windsurf editor.
    Windsurf,
    /// OpenCode v2.
    Opencode,
    /// Claude Desktop application.
    ClaudeDesktop,
    /// Discover installed agents automatically.
    All,
}
/// Output representation for the reproducible local benchmark.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum BenchFormat {
    /// Human-readable tables and measurement scopes.
    Markdown,
    /// Versioned evidence, raw samples, and derived summaries.
    Json,
}
/// Local fixture set used by the benchmark command.
#[derive(Clone, Copy, Debug, ValueEnum, PartialEq, Eq)]
pub enum BenchSuite {
    /// The original bounded product catalog scenario.
    Catalog,
    /// Four local application workflows with production discovery and DOM baselines.
    MultiApp,
    /// Four realistic web application workflows covering hydration, auth, drift and SSE.
    Corpus,
}
/// Bounded repetitions for the embedded catalog benchmark.
#[derive(Debug, clap::Args)]
pub struct BenchArgs {
    /// Fixture suite to run; the catalog scenario remains the default.
    #[arg(long, value_enum, default_value_t = BenchSuite::Catalog)]
    pub suite: BenchSuite,
    /// Independent cold trials per side, alternating which side runs first.
    #[arg(long, default_value_t = 5, value_parser = clap::value_parser!(u16).range(1..=100))]
    pub iterations: u16,
    /// Checked warm calls per trial, following one untimed warmup.
    #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u16).range(1..=1000))]
    pub warm_calls: u16,
    /// Pause between calls outside timing; 100ms respects the default origin rate.
    #[arg(long, default_value_t = 100, value_parser = clap::value_parser!(u16).range(0..=10000))]
    pub pace_ms: u16,
    /// Report written to stdout after every check succeeds.
    #[arg(long, value_enum, default_value_t = BenchFormat::Markdown)]
    pub format: BenchFormat,
    /// Create a new directory containing report.json and report.md from this run.
    #[arg(long, value_name = "DIR")]
    pub output_dir: Option<PathBuf>,
}
/// Fetch and verify one explicitly trusted community profile.
#[derive(Debug, clap::Args)]
pub struct PullArgs {
    /// Exact DNS domain (not a URL, IP address or wildcard).
    #[arg(value_parser = parse_profile_domain)]
    pub domain: String,
    /// Registry directory URL; fetches <registry>/<domain>.json. No trust is downloaded.
    #[arg(long, env = "REIFY_PROFILE_REGISTRY", value_parser = parse_registry)]
    pub registry: Url,
}
fn parse_profile_domain(value: &str) -> Result<String, String> {
    reify_core::profiles::registry::normalize_domain(value).map_err(|error| error.to_string())
}
fn parse_registry(value: &str) -> Result<Url, String> {
    let mut url = Url::parse(value).map_err(|_| "expected an absolute registry URL".to_owned())?;
    reify_core::profiles::registry::validate_transport_url(&url)
        .map_err(|error| error.to_string())?;
    if value.len() > 4096 || url.query().is_some() {
        return Err("registry directory URLs cannot contain a query".into());
    }
    if !url.path().ends_with('/') {
        let path = format!("{}/", url.path());
        url.set_path(&path);
    }
    Ok(url)
}
fn parse_otlp_endpoint(value: &str) -> Result<String, String> {
    reify_server::validate_endpoint(value).map_err(|error| error.to_string())
}
/// Configure an agent to connect to the Reify gateway.
#[derive(Debug, clap::Args)]
pub struct InstallArgs {
    /// Agent to configure; all discovers installed environments.
    #[arg(long, value_enum, default_value = "all")]
    pub agent: InstallAgent,
    /// Gateway bind port.
    #[arg(long, default_value_t = 8080, value_parser = clap::value_parser!(u16).range(1..))]
    pub port: u16,
    /// Gateway bind host.
    #[arg(long, default_value = "127.0.0.1", value_parser = parse_bind_host)]
    pub host: String,
    /// Install in the user home directory; use --global=false for the workspace.
    #[arg(long, default_value_t = true, action = clap::ArgAction::Set,
        num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    pub global: bool,
    /// Install in the current workspace (alias for --global=false).
    #[arg(long, conflicts_with = "global")]
    pub local: bool,
    /// Display planned edits without writing files or creating directories.
    #[arg(long)]
    pub dry_run: bool,
    /// Remove only the reify server entry.
    #[arg(long)]
    pub uninstall: bool,
    /// Mount to attach to every gateway request.
    #[arg(long, hide_env_values = true)]
    pub mount_token: Option<String>,
    /// Gateway bearer identity. Codex reads REIFY_GATEWAY_TOKEN at runtime.
    #[arg(long, env = "REIFY_GATEWAY_TOKEN", hide_env_values = true)]
    pub bearer_token: Option<String>,
}

fn parse_bind_host(value: &str) -> Result<String, String> {
    if let Ok(ip) = value
        .trim_start_matches('[')
        .trim_end_matches(']')
        .parse::<std::net::IpAddr>()
    {
        return Ok(ip.to_string());
    }
    let host =
        url::Host::parse(value).map_err(|_| "expected a hostname or IP address".to_owned())?;
    let host = host.to_string();
    if host.is_empty()
        || !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b))
    {
        return Err("expected a hostname or IP address".into());
    }
    Ok(host)
}
fn parse_api_host(value: &str) -> Result<String, String> {
    reify_core::security::validate_api_host_rule(value).map_err(str::to_owned)
}
/// Parsed `reify` invocation. A URL without a subcommand selects compile/mount mode.
#[derive(Debug, Parser)]
#[command(
    name = "reify",
    version,
    about = "Turn live websites into typed MCP tools",
    arg_required_else_help = true
)]
pub struct Cli {
    /// Bind hostname or IP address in default URL mode.
    #[arg(long, default_value = "127.0.0.1", value_parser = parse_bind_host)]
    pub host: String,
    /// Bind port in default URL mode (0 selects an ephemeral port).
    #[arg(long, default_value_t = 8080)]
    pub port: u16,
    /// Reuse a bounded Chromium process in default URL mode.
    #[arg(long, default_value_t = true, action = clap::ArgAction::Set,
        num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    pub warm_browser: bool,
    /// Permit read-only discovery from these exact API hosts or `*.domain` subdomains.
    #[arg(long = "allow-api-host", global = true, value_name = "HOST", value_parser = parse_api_host)]
    pub allowed_api_hosts: Vec<String>,
    /// Discover up to three high-signal same-origin subpages at depth one.
    #[arg(long, global = true)]
    pub deep: bool,
    /// Render bounded public CSR search pages during execution.
    #[arg(long, global = true)]
    pub render_search: bool,
    /// Website to compile and mount on 127.0.0.1:8080.
    #[arg(value_name="URL",value_parser=parse_url)]
    pub url: Option<Url>,
    /// Task goal; shell-quoted text or multiple words are accepted.
    #[arg(value_name="GOAL",num_args=0..,trailing_var_arg=true,requires="url")]
    pub goal: Vec<String>,
    /// Explicit command instead of the default compile/mount mode.
    #[command(subcommand)]
    pub command: Option<Command>,
    /// Maximum browser capture duration in seconds.
    #[arg(long,global=true,default_value_t=30,value_parser=clap::value_parser!(u64).range(1..=300))]
    pub timeout: u64,
    /// Chromium executable override (also read by the probe).
    #[arg(long, global = true, env = "REIFY_CHROMIUM_PATH", value_name = "PATH")]
    pub chromium: Option<PathBuf>,
    /// Chromium platform sandbox policy; disabling reduces browser isolation.
    #[arg(long, global = true, env = "REIFY_CHROMIUM_SANDBOX", value_enum,
        default_value_t = ChromiumSandbox::Enabled)]
    pub chromium_sandbox: ChromiumSandbox,
    /// Terminal styling mode.
    #[arg(long,global=true,value_enum,default_value_t=Color::Auto)]
    pub color: Color,
    /// Bypass embedded and installed community profiles and perform live discovery.
    #[arg(long, alias = "no-profile", global = true)]
    pub fresh: bool,
    /// Community profile directory (default: the user's Reify data directory).
    #[arg(long, global = true, env = "REIFY_PROFILE_DIR", value_name = "DIR")]
    pub profile_dir: Option<PathBuf>,
    /// Local scoped public-key policy (default: <profile-dir>/trust.json).
    #[arg(long, global = true, env = "REIFY_PROFILE_TRUST", value_name = "PATH")]
    pub profile_trust: Option<PathBuf>,
    /// OTLP/HTTP base endpoint for traces and metrics.
    #[arg(
        long,
        global = true,
        env = "OTEL_EXPORTER_OTLP_ENDPOINT",
        hide_env_values = true,
        value_name = "URL"
    )]
    pub otlp_endpoint: Option<String>,
    /// Scoped bearer identities for serve/bridge: JSON [{"tenant":...,"token":...}].
    #[arg(
        long,
        global = true,
        env = "REIFY_TENANT_TOKENS",
        hide_env_values = true,
        value_name = "PATH"
    )]
    pub tenant_tokens: Option<PathBuf>,
}
/// Supported developer commands.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Check browser availability, profile directories and environment configuration.
    Doctor {
        /// Print a machine-readable diagnostic report.
        #[arg(long)]
        json: bool,
    },
    /// Compare production MCP execution with a real Chromium form baseline locally.
    Bench(BenchArgs),
    /// Download, verify and atomically install a signed community HTTP profile.
    Pull(PullArgs),
    /// Connect installed AI agents to the Reify MCP gateway.
    Install(InstallArgs),
    /// Start the long-running stateless MCP gateway.
    Serve {
        /// Bind hostname or IP address.
        #[arg(long, default_value = "127.0.0.1")]
        host: String,
        /// Bind port (0 selects an ephemeral port).
        #[arg(long, default_value_t = 8080)]
        port: u16,
        /// Keep one bounded headless Chromium process warm; use --warm-browser=false to disable.
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set,
            num_args = 0..=1, require_equals = true, default_missing_value = "true")]
        warm_browser: bool,
        /// Canonical browser origins permitted by the gateway, comma separated.
        #[arg(long, value_delimiter = ',')]
        allowed_origins: Vec<String>,
    },
    /// Print captured API traffic and synthesized tool schemas as JSON.
    Probe {
        /// Target HTTP(S) URL.
        #[arg(value_parser=parse_url)]
        url: Url,
        /// Task goal used to discover interactive search endpoints.
        #[arg(value_name = "GOAL", num_args = 0..)]
        goal: Vec<String>,
    },
    /// Monitor a target URL for upstream API drift and autonomously self-heal.
    Watch {
        /// Target website URL to monitor.
        #[arg(value_parser=parse_url)]
        url: Url,
        /// Task goal used for scoped tool compilation.
        #[arg(long)]
        goal: Option<String>,
        /// Poll interval in seconds between canary checks (min: 5s, max: 86400s).
        #[arg(long, default_value_t = 60, value_parser = clap::value_parser!(u64).range(5..=86400))]
        interval: u64,
        /// Execute a single canary check and exit immediately (useful for CI/testing).
        #[arg(long)]
        once: bool,
        /// Optional webhook URL to POST JSON alerts to when drift is detected.
        #[arg(long, value_parser=parse_url)]
        webhook: Option<Url>,
    },
    /// Resolve and execute a synthesized tool, printing its MCP result as JSON.
    Call {
        /// Target HTTP(S) URL.
        #[arg(value_parser=parse_url)]
        url: Url,
        /// Exact compiled tool name.
        #[arg(required_unless_present = "list")]
        tool_name: Option<String>,
        /// JSON object containing named arguments.
        #[arg(default_value="{}",value_parser=parse_arguments)]
        json_arguments: Value,
        /// Match a task-scoped compilation, rather than the domain-only scope.
        #[arg(long)]
        goal: Option<String>,
        /// Use an existing gateway cache instead of a fresh local process cache.
        #[arg(long,env="REIFY_GATEWAY",value_parser=parse_url)]
        gateway: Option<Url>,
        /// Reuse an existing gateway mount without recompiling the target.
        #[arg(long, requires = "gateway", conflicts_with = "fresh")]
        mount: Option<String>,
        /// List the tools available in the mount.
        #[arg(long)]
        list: bool,
        /// Response fields to retain, comma separated (for example items.id,total).
        #[arg(long, value_delimiter = ',', conflicts_with = "list")]
        select: Vec<String>,
    },
    /// Run the explicit-header local development proxy on loopback.
    Bridge {
        /// Loopback port (0 selects an ephemeral port).
        #[arg(long, default_value_t = 9099)]
        port: u16,
        /// Local authorization token; prefer the environment variable to shell history.
        #[arg(long, env = "REIFY_BRIDGE_TOKEN", hide_env_values = true)]
        token: Option<String>,
        /// JSON object mapping exact domain names to AuthContext values.
        #[arg(long, value_name = "PATH")]
        session_file: Option<PathBuf>,
    },
    /// List embedded and currently trusted installed profiles and tool signatures.
    Profiles,
}
/// Validate HTTP(S), canonicalize a target, and disallow embedded credentials.
pub fn parse_url(value: &str) -> Result<Url, String> {
    let target = Target::new(value, None)
        .map_err(|_| "expected an absolute HTTP or HTTPS URL".to_owned())?;
    if !target.url.username().is_empty() || target.url.password().is_some() {
        return Err("URL credentials are not supported; configure session headers instead".into());
    }
    Ok(target.url)
}
/// Parse arguments once at the CLI boundary, rejecting scalar/array JSON.
pub fn parse_arguments(value: &str) -> Result<Value, String> {
    let value: Value =
        serde_json::from_str(value).map_err(|e| format!("invalid JSON arguments: {e}"))?;
    if !value.is_object() {
        return Err("tool arguments must be a JSON object".into());
    }
    Ok(value)
}
impl Cli {
    /// Parse with the additional requirement that a root URL or command is present.
    pub fn parse_checked_from<I, T>(args: I) -> Result<Self, clap::Error>
    where
        I: IntoIterator<Item = T>,
        T: Into<std::ffi::OsString> + Clone,
    {
        let mut args: Vec<std::ffi::OsString> = args.into_iter().map(Into::into).collect();
        let takes_value = |name: &str| {
            matches!(
                name,
                "--timeout"
                    | "--allow-api-host"
                    | "--chromium"
                    | "--chromium-sandbox"
                    | "--color"
                    | "--profile-dir"
                    | "--profile-trust"
                    | "--otlp-endpoint"
                    | "--tenant-tokens"
                    | "--host"
                    | "--port"
            )
        };
        let mut index = 1;
        // Once a root URL starts, command-looking words belong to the goal.
        // Global options precede the URL; subcommand options retain normal Clap parsing.
        while index < args.len() {
            let argument = args[index].to_string_lossy();
            let name = argument.split('=').next().unwrap_or_default();
            if takes_value(name) && !argument.contains('=') {
                index += 2;
                continue;
            }
            if takes_value(name)
                || matches!(
                    name,
                    "--fresh" | "--no-profile" | "--warm-browser" | "--deep" | "--render-search"
                )
            {
                index += 1;
                continue;
            }
            if argument.starts_with('-')
                || matches!(
                    argument.as_ref(),
                    "serve"
                        | "doctor"
                        | "bench"
                        | "pull"
                        | "probe"
                        | "watch"
                        | "call"
                        | "bridge"
                        | "install"
                        | "profiles"
                        | "help"
                )
            {
                break;
            }
            // Extract known options anywhere after the URL. An explicit `--`
            // ends extraction, so literal option names can still be goal text.
            let mut tail = index + 1;
            let mut options = Vec::new();
            while tail < args.len() {
                if args[tail] == "--" {
                    args.remove(tail);
                    break;
                }
                let argument = args[tail].to_string_lossy();
                let name = argument.split('=').next().unwrap_or_default();
                let value = takes_value(name);
                if value
                    || matches!(
                        name,
                        "--fresh"
                            | "--no-profile"
                            | "--warm-browser"
                            | "--deep"
                            | "--render-search"
                    )
                {
                    let separate_value = value && !argument.contains('=');
                    options.push(args.remove(tail));
                    if separate_value && tail < args.len() {
                        options.push(args.remove(tail));
                    }
                } else {
                    tail += 1;
                }
            }
            let count = options.len();
            args.splice(index..index, options);
            args.insert(index + count, "--".into());
            break;
        }
        let explicit_sandbox = args
            .iter()
            .skip(1)
            .take_while(|arg| *arg != "--")
            .any(|arg| {
                arg == "--chromium-sandbox"
                    || arg.to_string_lossy().starts_with("--chromium-sandbox=")
            });
        let command = if explicit_sandbox {
            // Global environment defaults are validated before subcommand overrides.
            Self::command().mut_arg("chromium_sandbox", |arg| arg.env(None::<&str>))
        } else {
            Self::command()
        };
        let mut parsed = Self::from_arg_matches(&command.try_get_matches_from(args)?)?;
        // Doctor must diagnose an invalid endpoint instead of failing before dispatch.
        if !matches!(parsed.command, Some(Command::Doctor { .. })) {
            parsed.otlp_endpoint = parsed
                .otlp_endpoint
                .as_deref()
                .map(parse_otlp_endpoint)
                .transpose()
                .map_err(|message| Self::command().error(ErrorKind::ValueValidation, message))?;
        }
        if parsed.command.is_some() && parsed.url.is_some() {
            return Err(Self::command().error(
                ErrorKind::ArgumentConflict,
                "use either a URL or a subcommand",
            ));
        }
        if parsed.command.is_none() && parsed.url.is_none() {
            return Err(Self::command().error(
                ErrorKind::MissingRequiredArgument,
                "provide a URL or a subcommand",
            ));
        }
        Ok(parsed)
    }
}
