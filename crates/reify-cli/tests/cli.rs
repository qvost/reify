use reify_cli::{Cli, Command, args::parse_arguments, ui};
use serde_json::json;

#[test]
fn chromium_sandbox_environment_precedence_is_isolated() {
    use reify_cli::{args::ChromiumSandbox, commands::configured_probe};
    const CASE: &str = "REIFY_TEST_CHROMIUM_SANDBOX_CASE";
    if let Ok(case) = std::env::var(CASE) {
        let mut args = vec!["reify", "serve"];
        match case.as_str() {
            "override-enabled" | "override-invalid-env" => {
                args.extend(["--chromium-sandbox", "enabled"]);
            }
            "override-disabled" | "override-disabled-invalid-env" => {
                args.push("--chromium-sandbox=disabled");
            }
            "invalid-cli" => args.extend(["--chromium-sandbox", "automatic"]),
            _ => {}
        }
        let parsed = Cli::parse_checked_from(args);
        if matches!(case.as_str(), "invalid-env" | "invalid-cli") {
            assert_eq!(parsed.unwrap_err().exit_code(), 2);
            return;
        }
        let parsed = parsed.unwrap();
        let expected = if matches!(
            case.as_str(),
            "env-disabled" | "override-disabled" | "override-disabled-invalid-env"
        ) {
            ChromiumSandbox::Disabled
        } else {
            ChromiumSandbox::Enabled
        };
        assert_eq!(parsed.chromium_sandbox, expected);
        assert_eq!(
            configured_probe(&parsed).chromium_options().sandbox,
            expected.into()
        );
        return;
    }
    for (case, environment) in [
        ("default", None),
        ("env-enabled", Some("enabled")),
        ("env-disabled", Some("disabled")),
        ("override-enabled", Some("disabled")),
        ("override-disabled", Some("enabled")),
        ("override-invalid-env", Some("invalid")),
        ("override-disabled-invalid-env", Some("invalid")),
        ("invalid-env", Some("invalid")),
        ("invalid-cli", None),
    ] {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child
            .args([
                "--exact",
                "chromium_sandbox_environment_precedence_is_isolated",
            ])
            .env(CASE, case)
            .env_remove("REIFY_CHROMIUM_SANDBOX")
            .env_remove("OTEL_EXPORTER_OTLP_ENDPOINT");
        if let Some(value) = environment {
            child.env("REIFY_CHROMIUM_SANDBOX", value);
        }
        let output = child.output().unwrap();
        assert!(
            output.status.success(),
            "{case}: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn chromium_sandbox_options_relocate_around_root_urls() {
    use reify_cli::args::ChromiumSandbox;
    for args in [
        vec![
            "reify",
            "--chromium-sandbox",
            "disabled",
            "https://example.com",
            "serve",
        ],
        vec![
            "reify",
            "https://example.com",
            "serve",
            "--chromium-sandbox",
            "disabled",
        ],
        vec![
            "reify",
            "https://example.com",
            "--chromium-sandbox=disabled",
            "serve",
        ],
    ] {
        let cli = Cli::parse_checked_from(args).unwrap();
        assert_eq!(cli.chromium_sandbox, ChromiumSandbox::Disabled);
        assert_eq!(cli.goal, ["serve"]);
        assert!(cli.command.is_none());
    }
    let cli = Cli::parse_checked_from([
        "reify",
        "--chromium-sandbox",
        "enabled",
        "https://example.com",
        "--",
        "--chromium-sandbox",
        "disabled",
    ])
    .unwrap();
    assert_eq!(cli.chromium_sandbox, ChromiumSandbox::Enabled);
    assert_eq!(cli.goal, ["--chromium-sandbox", "disabled"]);
}

#[test]
fn diagnostic_report_includes_synthesized_query_schema_without_credential_bundle() {
    let target = reify_core::domain::Target::new("https://example.com", None).unwrap();
    let frame = serde_json::from_value(json!({
        "id":"00000000-0000-4000-8000-000000000001",
        "url":"https://example.com/api/search?q=test", "method":"GET",
        "request_headers":{}, "request_body":null, "status_code":200,
        "response_headers":{"content-type":"application/json"},
        "response_body":{"stories":[{"title":"Fixture"}]},
        "timestamp":"2026-01-01T00:00:00Z", "resource_type":"Fetch"
    }))
    .unwrap();
    let mut auth = reify_core::domain::AuthContext::default();
    auth.cookies
        .insert("session".into(), "private-cookie-value".into());
    let output = reify_probe::ProbeOutput {
        document_links: Vec::new(),
        documents: Vec::new(),
        frames: vec![frame],
        auth,
        final_url: target.url.clone(),
        page_title: Some("Fixture".into()),
        rendered_document: None,
        duration_ms: 1,
    };
    let compiled = reify_synth::SynthEngine::new()
        .synthesize(&target, &output.frames, &output.auth)
        .unwrap();
    let report = serde_json::to_value(reify_cli::commands::probe::report_with_tools(
        &output,
        &compiled.tools,
    ))
    .unwrap();
    assert_eq!(report["site_type"], "dynamic_application");
    assert_eq!(report["frames"].as_array().unwrap().len(), 1);
    assert_eq!(
        report["tools"][0]["inputSchema"]["properties"]["q"]["type"],
        "string"
    );
    assert!(report.get("auth").is_none());
    assert!(!report.to_string().contains("private-cookie-value"));
}

#[test]
fn test_cli_argument_parsing() {
    let parsed = Cli::parse_checked_from([
        "reify",
        "probe",
        "https://news.ycombinator.com",
        "search stories",
    ])
    .unwrap();
    assert!(
        matches!(parsed.command, Some(Command::Probe { goal, .. }) if goal == ["search stories"])
    );
    let parsed =
        Cli::parse_checked_from(["reify", "https://Example.com/", "search", "flights"]).unwrap();
    assert_eq!(parsed.url.unwrap().as_str(), "https://example.com/");
    assert_eq!(parsed.goal, vec!["search", "flights"]);
    let parsed = Cli::parse_checked_from(["reify", "serve"]).unwrap();
    assert!(
        matches!(parsed.command,Some(Command::Serve{host,port:8080,warm_browser:true,..}) if host=="127.0.0.1")
    );
    let parsed = Cli::parse_checked_from(["reify", "serve", "--warm-browser"]).unwrap();
    assert!(matches!(
        parsed.command,
        Some(Command::Serve {
            warm_browser: true,
            ..
        })
    ));
    let parsed = Cli::parse_checked_from([
        "reify",
        "serve",
        "--otlp-endpoint",
        "https://collector.example/otlp",
    ])
    .unwrap();
    assert_eq!(
        parsed.otlp_endpoint.as_deref(),
        Some("https://collector.example/otlp")
    );
    assert!(
        Cli::parse_checked_from([
            "reify",
            "serve",
            "--otlp-endpoint",
            "http://user:secret@collector.example",
        ])
        .is_err()
    );
    let parsed =
        Cli::parse_checked_from(["reify", "serve", "--host", "::1", "--port", "9000"]).unwrap();
    assert!(matches!(
        parsed.command,
        Some(Command::Serve { port: 9000, .. })
    ));
    assert!(matches!(
        Cli::parse_checked_from(["reify", "probe", "https://example.com"])
            .unwrap()
            .command,
        Some(Command::Probe { .. })
    ));
    let parsed = Cli::parse_checked_from([
        "reify",
        "call",
        "https://example.com",
        "search_flights",
        r#"{"body":{"active":true}}"#,
    ])
    .unwrap();
    assert!(
        matches!(parsed.command,Some(Command::Call{json_arguments,..}) if json_arguments==json!({"body":{"active":true}}))
    );
    assert!(matches!(
        Cli::parse_checked_from(["reify", "bridge", "--port", "9099"])
            .unwrap()
            .command,
        Some(Command::Bridge { port: 9099, .. })
    ));
    let parsed = Cli::parse_checked_from([
        "reify",
        "--timeout",
        "10",
        "--color",
        "never",
        "probe",
        "http://localhost",
    ])
    .unwrap();
    assert_eq!(parsed.timeout, 10);
    let parsed = Cli::parse_checked_from([
        "reify",
        "--fresh",
        "https://news.ycombinator.com",
        "search stories",
    ])
    .unwrap();
    assert!(parsed.fresh);
    let parsed = Cli::parse_checked_from([
        "reify",
        "https://news.ycombinator.com",
        "search stories",
        "--fresh",
    ])
    .unwrap();
    assert!(parsed.fresh);
    assert_eq!(parsed.goal, ["search stories"]);
    let parsed =
        Cli::parse_checked_from(["reify", "https://example.com", "--timeout", "60", "read"])
            .unwrap();
    assert_eq!(parsed.timeout, 60);
    assert_eq!(parsed.goal, ["read"]);
    let parsed = Cli::parse_checked_from([
        "reify",
        "https://example.com",
        "read",
        "--chromium",
        "/usr/bin/chromium",
        "--no-profile",
    ])
    .unwrap();
    assert_eq!(
        parsed.chromium,
        Some(std::path::PathBuf::from("/usr/bin/chromium"))
    );
    assert!(parsed.fresh);
    assert_eq!(parsed.goal, ["read"]);
    let parsed = Cli::parse_checked_from([
        "reify",
        "https://example.com",
        "--host",
        "0.0.0.0",
        "--port",
        "9090",
        "--warm-browser=false",
        "read",
    ])
    .unwrap();
    assert_eq!(parsed.host, "0.0.0.0");
    assert_eq!(parsed.port, 9090);
    assert!(!parsed.warm_browser);
    assert_eq!(parsed.goal, ["read"]);
    assert!(matches!(
        Cli::parse_checked_from(["reify", "profiles"])
            .unwrap()
            .command,
        Some(Command::Profiles)
    ));
    assert!(matches!(
        Cli::parse_checked_from([
            "reify",
            "watch",
            "https://example.com",
            "--goal",
            "search items",
            "--interval",
            "5",
            "--once",
            "--webhook",
            "https://hooks.example.com/alert",
        ])
        .unwrap()
        .command,
        Some(Command::Watch {
            interval: 5,
            once: true,
            goal: Some(goal),
            webhook: Some(_),
            ..
        }) if goal == "search items"
    ));
    assert_eq!(
        Cli::parse_checked_from(["reify", "watch", "https://example.com", "--interval", "4",])
            .unwrap_err()
            .exit_code(),
        2
    );
    assert!(
        Cli::parse_checked_from(["reify", "--no-profile", "https://github.com"])
            .unwrap()
            .fresh
    );
}
#[test]
fn test_cli_error_reporting() {
    for argv in [
        vec!["reify"],
        vec!["reify", "not-a-url"],
        vec!["reify", "ftp://example.com"],
        vec!["reify", "probe"],
        vec!["reify", "call", "https://example.com"],
        vec!["reify", "call", "https://example.com", "tool", "[]"],
        vec!["reify", "call", "https://example.com", "tool", "{"],
        vec!["reify", "serve", "--port", "99999"],
        vec!["reify", "--timeout", "0", "probe", "https://example.com"],
    ] {
        let error = Cli::parse_checked_from(argv).unwrap_err();
        let text = error.to_string();
        assert!(!text.contains("panicked"));
        assert!(!text.contains("stack backtrace"));
        assert_eq!(error.exit_code(), 2);
    }
    assert!(parse_arguments("false").is_err());
}
#[test]
fn binary_reports_invalid_url_without_panicking() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_reify"))
        .args(["probe", "ftp://example.com"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("HTTP"));
    assert!(!stderr.contains("panicked"));
}
#[test]
fn terminal_rendering_is_safe_and_configuration_is_current() {
    assert_eq!(
        ui::safe_terminal("hello\x1b[31m\nworld\u{202e}"),
        "hello [31m world "
    );
    let config = ui::configuration("http://127.0.0.1:8080/mcp");
    assert!(config.contains("mcpServers"));
    assert!(config.contains("servers"));
    assert!(config.contains("2026-07-28"));
    assert!(!config.contains('\x1b'));
    assert_eq!(
        ui::parameter_type(&json!({"anyOf":[{"type":"null"},{"type":"string"}]})),
        "null | string"
    );
}
#[tokio::test]
async fn shutdown_waiter_completes_for_signals_and_dropped_senders() {
    let (sender, receiver) = tokio::sync::watch::channel(false);
    sender.send(true).unwrap();
    reify_cli::commands::wait_for_shutdown(receiver).await;
    let (sender, receiver) = tokio::sync::watch::channel(false);
    drop(sender);
    reify_cli::commands::wait_for_shutdown(receiver).await;
}

#[test]
fn goals_can_contain_subcommand_words_and_scoped_configs_have_headers() {
    let parsed = Cli::parse_checked_from([
        "reify",
        "--color",
        "never",
        "https://example.com",
        "serve",
        "content",
    ])
    .unwrap();
    assert!(parsed.command.is_none());
    assert_eq!(parsed.goal, vec!["serve", "content"]);
    let config = ui::configuration_for_mount("http://127.0.0.1:8080/mcp", Some("mount-token"));
    assert_eq!(config.matches("Reify-Mount").count(), 4);
    let (_, snippet) = config.split_once("Codex · .codex/config.toml\n").unwrap();
    let codex = snippet.parse::<toml_edit::DocumentMut>().unwrap();
    assert_eq!(
        codex["mcp_servers"]["reify"]["http_headers"]["Reify-Mount"].as_str(),
        Some("mount-token")
    );
}

#[test]
fn explicit_goal_separator_and_new_call_and_serve_options_parse() {
    let cli = Cli::parse_checked_from([
        "reify",
        "https://example.com",
        "--timeout=60",
        "--",
        "--fresh",
        "read",
    ])
    .unwrap();
    assert_eq!(cli.timeout, 60);
    assert!(!cli.fresh);
    assert_eq!(cli.goal, ["--fresh", "read"]);
    let cli = Cli::parse_checked_from([
        "reify",
        "serve",
        "--allowed-origins",
        "https://app.example,https://other.example",
    ])
    .unwrap();
    assert!(
        matches!(cli.command, Some(Command::Serve { allowed_origins, .. }) if allowed_origins.len() == 2)
    );
    let cli = Cli::parse_checked_from([
        "reify",
        "call",
        "https://example.com",
        "--gateway",
        "http://127.0.0.1:8080/mcp",
        "--mount",
        "opaque-token",
        "--list",
    ])
    .unwrap();
    assert!(matches!(
        cli.command,
        Some(Command::Call {
            list: true,
            tool_name: None,
            mount: Some(_),
            ..
        })
    ));
    let cli = Cli::parse_checked_from([
        "reify",
        "call",
        "https://example.com",
        "read",
        "--select",
        "items.id,total",
    ])
    .unwrap();
    assert!(
        matches!(cli.command, Some(Command::Call { select, .. }) if select == ["items.id", "total"])
    );
    assert!(
        Cli::parse_checked_from([
            "reify",
            "call",
            "https://example.com",
            "read",
            "--mount",
            "token"
        ])
        .is_err()
    );
}

#[cfg(unix)]
#[test]
fn failing_diagnostic_probe_reaps_the_browser_before_binary_exit() {
    use std::os::unix::fs::PermissionsExt;
    let directory = std::env::temp_dir().join(format!(
        "reify-cli-cleanup-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir(&directory).unwrap();
    let binary = directory.join("chrome");
    let record = directory.join("record");
    std::fs::write(&binary,format!("#!/bin/sh\nfor arg in \"$@\"; do case \"$arg\" in --user-data-dir=*) printf '%s' \"${{arg#*=}}\" > '{}' ;; esac; done\necho 'mock browser intentionally exits before CDP discovery' >&2\nexit 1\n",record.display())).unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
    let result = std::process::Command::new(env!("CARGO_BIN_EXE_reify"))
        .args(["probe", "http://127.0.0.1:1", "--chromium"])
        .arg(&binary)
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1));
    assert!(result.stdout.is_empty());
    assert!(!String::from_utf8_lossy(&result.stderr).contains("panicked"));
    let profile = std::fs::read_to_string(record).unwrap();
    assert!(!std::path::Path::new(&profile).exists());
    std::fs::remove_dir_all(directory).unwrap();
}
