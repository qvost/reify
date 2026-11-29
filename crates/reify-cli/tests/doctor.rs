use reify_cli::{Cli, Command as CliCommand};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

#[test]
fn doctor_parses_json_and_global_chromium_options() {
    for arguments in [
        vec!["reify", "doctor"],
        vec!["reify", "doctor", "--json", "--chromium", "/missing/chrome"],
        vec!["reify", "--chromium", "/missing/chrome", "doctor", "--json"],
    ] {
        let cli = Cli::parse_checked_from(arguments.clone()).unwrap();
        assert!(
            matches!(cli.command, Some(CliCommand::Doctor { json }) if json == arguments.contains(&"--json"))
        );
        if arguments.contains(&"--chromium") {
            assert_eq!(cli.chromium, Some(PathBuf::from("/missing/chrome")));
        }
    }
    let cli = Cli::parse_checked_from(["reify", "https://example.com", "doctor"]).unwrap();
    assert!(cli.command.is_none());
    assert_eq!(cli.goal, ["doctor"]);
    assert!(Cli::parse_checked_from(["reify", "doctor", "--unknown"]).is_err());
}

#[test]
fn serve_warms_browser_by_default_with_an_explicit_opt_out() {
    for (arguments, expected) in [
        (vec!["reify", "serve"], true),
        (vec!["reify", "serve", "--warm-browser"], true),
        (vec!["reify", "serve", "--warm-browser=true"], true),
        (vec!["reify", "serve", "--warm-browser=false"], false),
    ] {
        let cli = Cli::parse_checked_from(arguments).unwrap();
        assert!(
            matches!(cli.command, Some(CliCommand::Serve { warm_browser, .. }) if warm_browser == expected)
        );
    }
    assert!(Cli::parse_checked_from(["reify", "serve", "--warm-browser=invalid"]).is_err());
}

struct Fixture {
    root: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("reify-doctor-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(root.join("home")).unwrap();
        fs::create_dir(root.join("bin")).unwrap();
        Self { root }
    }

    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_reify"));
        command
            .env_clear()
            .current_dir(&self.root)
            .env("HOME", self.root.join("home"))
            .env("XDG_CACHE_HOME", self.root.join("cache"))
            .env("XDG_DATA_HOME", self.root.join("data"))
            .env("LOCALAPPDATA", self.root.join("data"))
            .env("PATH", self.root.join("bin"))
            .args(["--port", "0", "--color", "never", "doctor"]);
        command
    }

    fn json(&self) -> Command {
        let mut command = self.command();
        command.arg("--json");
        command
    }

    #[cfg(unix)]
    fn browser(&self, relative: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = self.root.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        path
    }

    #[cfg(unix)]
    fn healthy(&self) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        for relative in ["cache/reify/local-profiles", "data/reify/profiles"] {
            let path = self.root.join(relative);
            fs::create_dir_all(&path).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
            fs::write(path.join("existing.json"), b"leave existing data alone").unwrap();
        }
        self.browser(
            "bin/chromium",
            "[ \"$#\" -eq 1 ] && [ \"$1\" = --version ] || exit 99\nprintf 'Chromium 130.0.0.0\\n'",
        )
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn snapshot(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    let mut entries = BTreeMap::new();
    for entry in fs::read_dir(root).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            entries.insert(path.clone(), None);
            entries.extend(snapshot(&path));
        } else {
            entries.insert(path.clone(), Some(fs::read(&path).unwrap()));
        }
    }
    entries
}

fn report(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "invalid JSON: {error}; stdout: {}; stderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

fn check<'a>(report: &'a Value, name: &str) -> &'a Value {
    report["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|check| check["name"] == name)
        .unwrap()
}

#[test]
fn missing_explicit_chromium_reports_json_and_exit_one_without_writes() {
    let fixture = Fixture::new();
    let before = snapshot(&fixture.root);
    let missing = fixture.root.join("missing-chromium");
    let output = fixture
        .json()
        .arg("--chromium")
        .arg(&missing)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let report = report(&output);
    assert_eq!(report["status"], "fail");
    assert_eq!(report["checks"].as_array().unwrap().len(), 8);
    assert_eq!(check(&report, "chromium")["status"], "fail");
    assert_eq!(
        check(&report, "chromium")["path"],
        missing.to_str().unwrap()
    );
    assert_eq!(check(&report, "REIFY_BRIDGE_TOKEN")["status"], "warn");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("doctor found a failed required check")
    );
    assert!(!String::from_utf8_lossy(&output.stderr).contains("panicked"));
    assert_eq!(snapshot(&fixture.root), before);
}

#[test]
fn missing_discovered_chromium_has_actionable_text_and_exit_one() {
    let fixture = Fixture::new();
    let output = fixture.command().output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("fail chromium"));
    assert!(stdout.contains("REIFY_CHROMIUM_PATH"));
    assert!(stdout.contains("Doctor: fail"));
}

#[cfg(unix)]
#[test]
fn tenant_and_trust_configuration_are_validated_without_disclosing_values() {
    let fixture = Fixture::new();
    fixture.healthy();
    let trust = fixture.root.join("trust.json");
    fs::write(&trust, r#"{"SECRET":"invalid"}"#).unwrap();
    let output = fixture
        .json()
        .arg("--profile-trust")
        .arg(&trust)
        .env(
            "REIFY_TENANT_TOKENS",
            r#"[{"tenant":"team","token":"SECRET"}]"#,
        )
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let value = report(&output);
    assert_eq!(check(&value, "REIFY_TENANT_TOKENS")["status"], "fail");
    assert_eq!(check(&value, "profile_trust")["status"], "fail");
    assert!(!String::from_utf8_lossy(&output.stdout).contains("SECRET"));
    let output = fixture
        .json()
        .env(
            "REIFY_TENANT_TOKENS",
            r#"[{"tenant":"team","token":"valid-test-tenant-token-12345"}]"#,
        )
        .output()
        .unwrap();
    assert_eq!(
        check(&report(&output), "REIFY_TENANT_TOKENS")["status"],
        "pass"
    );
}

#[cfg(unix)]
#[test]
fn occupied_gateway_port_is_reported_without_starting_a_gateway() {
    let fixture = Fixture::new();
    fixture.healthy();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_reify"))
        .env_clear()
        .env("HOME", fixture.root.join("home"))
        .env("PATH", fixture.root.join("bin"))
        .args([
            "--port",
            &listener.local_addr().unwrap().port().to_string(),
            "doctor",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(check(&report(&output), "gateway_port")["status"], "warn");
}

#[cfg(unix)]
#[test]
fn healthy_json_discovers_chromium_redacts_secrets_and_preserves_storage() {
    let fixture = Fixture::new();
    fixture.healthy();
    let before = snapshot(&fixture.root);
    let output = fixture
        .json()
        .env("REIFY_BRIDGE_TOKEN", "doctor-test-token-not-a-real-secret")
        .env(
            "OTEL_EXPORTER_OTLP_ENDPOINT",
            "https://collector.example/otlp",
        )
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    let report = report(&output);
    assert_eq!(report["status"], "pass", "{report}");
    assert_eq!(check(&report, "chromium")["status"], "pass");
    assert!(
        check(&report, "chromium")["message"]
            .as_str()
            .unwrap()
            .contains("130.0.0.0")
    );
    for name in ["local_profile_cache", "community_profiles"] {
        assert_eq!(check(&report, name)["status"], "pass");
        assert!(
            check(&report, name)["message"]
                .as_str()
                .unwrap()
                .contains("0700")
        );
    }
    assert_eq!(check(&report, "REIFY_BRIDGE_TOKEN")["message"], "set");
    assert_eq!(
        check(&report, "OTEL_EXPORTER_OTLP_ENDPOINT")["status"],
        "pass"
    );
    assert!(!String::from_utf8_lossy(&output.stdout).contains("doctor-test-token"));
    assert_eq!(snapshot(&fixture.root), before);
}

#[cfg(unix)]
#[test]
fn missing_optional_directories_and_invalid_otlp_warn_but_remain_usable() {
    let fixture = Fixture::new();
    fixture.browser("bin/chromium", "printf 'Chromium 130.0.0.0\\n'");
    let before = snapshot(&fixture.root);
    for endpoint in [
        "not a URL",
        "ftp://collector.example",
        "http://user:doctor-test-password@collector.example",
        "https://collector.example/v1/traces",
    ] {
        let output = fixture
            .json()
            .env("OTEL_EXPORTER_OTLP_ENDPOINT", endpoint)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(0));
        assert!(output.stderr.is_empty());
        let report = report(&output);
        assert_eq!(report["status"], "warn");
        for name in [
            "local_profile_cache",
            "community_profiles",
            "OTEL_EXPORTER_OTLP_ENDPOINT",
        ] {
            assert_eq!(check(&report, name)["status"], "warn");
        }
        assert!(!String::from_utf8_lossy(&output.stdout).contains("doctor-test-password"));
        assert_eq!(snapshot(&fixture.root), before);
    }
    assert!(Cli::parse_checked_from(["reify", "serve", "--otlp-endpoint", "not a URL"]).is_err());
}

#[cfg(unix)]
#[test]
fn chromium_overrides_fail_closed_and_cli_takes_precedence_over_environment() {
    let fixture = Fixture::new();
    let browser = fixture.healthy();
    let missing = fixture.root.join("missing");
    let output = fixture
        .json()
        .env("REIFY_CHROMIUM_PATH", &missing)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let output = fixture
        .json()
        .env("REIFY_CHROMIUM_PATH", &missing)
        .arg("--chromium")
        .arg(&browser)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(check(&report(&output), "chromium")["status"], "pass");
    let output = fixture
        .json()
        .env("REIFY_CHROMIUM_PATH", &browser)
        .arg("--chromium")
        .arg(&missing)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(check(&report(&output), "chromium")["status"], "fail");
}

#[cfg(unix)]
#[test]
fn unsafe_directory_modes_and_profile_override_are_reported_without_chmod() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::new();
    fixture.healthy();
    let cache = fixture.root.join("cache/reify/local-profiles");
    fs::set_permissions(&cache, fs::Permissions::from_mode(0o755)).unwrap();
    let community = fixture.root.join("custom-profiles");
    fs::create_dir(&community).unwrap();
    fs::set_permissions(&community, fs::Permissions::from_mode(0o777)).unwrap();
    let output = fixture
        .json()
        .arg("--profile-dir")
        .arg(&community)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
    let report = report(&output);
    for (name, path, mode) in [
        ("local_profile_cache", cache, 0o755),
        ("community_profiles", community, 0o777),
    ] {
        assert_eq!(check(&report, name)["status"], "warn");
        assert_eq!(check(&report, name)["path"], path.to_str().unwrap());
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            mode
        );
    }
}

#[cfg(unix)]
#[test]
fn invalid_executables_and_failed_or_invalid_version_probes_fail_cleanly() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::new();
    let browser = fixture.browser("chrome", "printf 'Chromium 130.0.0.0\\n'");
    fs::set_permissions(&browser, fs::Permissions::from_mode(0o600)).unwrap();
    let output = fixture
        .json()
        .arg("--chromium")
        .arg(&browser)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(
        check(&report(&output), "chromium")["message"]
            .as_str()
            .unwrap()
            .contains("not executable")
    );
    for body in [
        "exit 7",
        "printf 'not Chromium\\n'",
        "printf 'Chromium 130.0.0.0\\n'; while :; do printf 'too much output'; done",
    ] {
        let browser = fixture.browser("chrome", body);
        let output = fixture
            .json()
            .arg("--chromium")
            .arg(&browser)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(check(&report(&output), "chromium")["status"], "fail");
    }
}

#[cfg(unix)]
#[test]
fn timed_out_version_probe_is_killed_and_reaped_before_exit() {
    let fixture = Fixture::new();
    let browser = fixture.browser(
        "chrome",
        "printf '%s' \"$$\" > \"$DOCTOR_TEST_PID\"\nexec /bin/sleep 30",
    );
    let pid_file = fixture.root.join("pid");
    let started = std::time::Instant::now();
    let output = fixture
        .json()
        .args(["--timeout", "1", "--chromium"])
        .arg(&browser)
        .env("DOCTOR_TEST_PID", &pid_file)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(started.elapsed() < std::time::Duration::from_secs(10));
    assert!(
        check(&report(&output), "chromium")["message"]
            .as_str()
            .unwrap()
            .contains("timed out")
    );
    let pid = fs::read_to_string(pid_file).unwrap();
    assert!(
        !Command::new("/bin/kill")
            .args(["-0", &pid])
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap()
            .success()
    );
}

#[cfg(unix)]
#[test]
fn bridge_health_uses_only_loopback_origins_and_sends_no_credentials() {
    use std::io::{Read, Write};
    let fixture = Fixture::new();
    fixture.healthy();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(3)))
            .unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            let mut byte = [0];
            stream.read_exact(&mut byte).unwrap();
            request.push(byte[0]);
        }
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .unwrap();
        String::from_utf8(request).unwrap()
    });
    let output = fixture
        .json()
        .env("REIFY_BRIDGE_ENDPOINT", format!("http://{address}/"))
        .env("REIFY_BRIDGE_TOKEN", "doctor-health-test-token-12345")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(check(&report(&output), "bridge_health")["status"], "pass");
    let request = server.join().unwrap().to_ascii_lowercase();
    assert!(request.starts_with("get /health http/1.1\r\n"));
    assert!(!request.contains("authorization:"), "{request}");
    assert!(!request.contains("cookie:"), "{request}");

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    for endpoint in [
        format!("http://{address}/private"),
        format!("http://{address}/?token=private"),
        format!("http://{address}/#fragment"),
        format!("http://user:private@{address}/"),
        format!("http://localhost:{}/", address.port()),
        format!("https://{address}/"),
        format!("http://0.0.0.0:{}/", address.port()),
    ] {
        let output = fixture
            .json()
            .env("REIFY_BRIDGE_ENDPOINT", &endpoint)
            .env("REIFY_BRIDGE_TOKEN", "doctor-health-test-token-12345")
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(0));
        assert_eq!(
            check(&report(&output), "bridge_health")["status"],
            "warn",
            "{endpoint}"
        );
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        assert!(!String::from_utf8_lossy(&output.stdout).contains("private"));
    }
}
