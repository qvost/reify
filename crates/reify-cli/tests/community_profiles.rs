#[path = "../../../test-support/profile_registry.rs"]
mod fixture;
use axum::http;
use axum::{
    Router,
    body::{Body, Bytes},
    extract::State,
    response::{IntoResponse, Response},
    routing::any,
};
use chrono::{Duration as ChronoDuration, Utc};
use reify_cli::{
    Cli, Command,
    commands::profiles::{self, ProfilePaths},
};
use reify_core::profiles::registry::{MAX_ENVELOPE_BYTES, MAX_PROFILES};
use serde_json::{Value, json};
use std::{
    fs,
    path::PathBuf,
    process::{Command as ProcessCommand, Output},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

const DOMAIN: &str = "catalog.example";
const ORIGIN: &str = "https://api.catalog.example";
struct Fixture {
    root: PathBuf,
    paths: ProfilePaths,
}
impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("reify-community-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        let paths =
            ProfilePaths::discover(Some(root.join("profiles")), Some(root.join("trust.json")))
                .unwrap();
        let fixture = Self { root, paths };
        fixture.trust(&[DOMAIN], ORIGIN);
        fixture
    }
    fn trust(&self, domains: &[&str], origin: &str) {
        fs::write(
            &self.paths.trust_file,
            serde_json::to_vec(&fixture::trust_json(domains, &[origin])).unwrap(),
        )
        .unwrap();
    }
    fn state(&self) -> Vec<u8> {
        fs::read(self.paths.directory.join("installed.json")).unwrap()
    }
    fn command(&self) -> ProcessCommand {
        let mut command = ProcessCommand::new(env!("CARGO_BIN_EXE_reify"));
        command
            .args([
                "--color",
                "never",
                "--chromium",
                "/missing/community-profile-test-chromium",
                "--profile-dir",
            ])
            .arg(&self.paths.directory)
            .arg("--profile-trust")
            .arg(&self.paths.trust_file)
            .env("NO_COLOR", "1")
            .env("RUST_LOG", "warn")
            .env_remove("REIFY_PROFILE_REGISTRY")
            .env_remove("REIFY_PROFILE_DIR")
            .env_remove("REIFY_PROFILE_TRUST")
            .env_remove("REIFY_BRIDGE_TOKEN")
            .env_remove("REIFY_GATEWAY");
        command
    }
    async fn run(&self, args: &[&str]) -> Output {
        tokio::process::Command::from(self.command())
            .args(args)
            .output()
            .await
            .unwrap()
    }
    fn install(
        &self,
        payload: &Value,
        now: chrono::DateTime<Utc>,
    ) -> Result<profiles::InstallOutcome, reify_cli::CliError> {
        profiles::install(&self.paths, DOMAIN, &fixture::sign(payload), now)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}
fn success(output: Output) -> Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn offline_empty_storage_needs_no_trust_file_or_home_and_creates_nothing() {
    let fixture = Fixture::new();
    fs::remove_file(&fixture.paths.trust_file).unwrap();
    let loaded = profiles::load(&fixture.paths, fixture::clock()).unwrap();
    assert_eq!(loaded.catalog.profiles().count(), 0);
    assert!(!fixture.paths.directory.exists());
    let mut command = ProcessCommand::new(env!("CARGO_BIN_EXE_reify"));
    command.args(["--color", "never", "profiles"]);
    for variable in [
        "HOME",
        "XDG_DATA_HOME",
        "LOCALAPPDATA",
        "USERPROFILE",
        "REIFY_PROFILE_DIR",
        "REIFY_PROFILE_TRUST",
        "REIFY_PROFILE_REGISTRY",
    ] {
        command.env_remove(variable);
    }
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8(output.stdout)
            .unwrap()
            .contains("Hacker News")
    );
}

#[test]
fn concurrent_snapshot_readers_always_observe_one_complete_authenticated_generation() {
    let fixture = Fixture::new();
    let now = fixture::clock();
    let mut payload = fixture::payload(DOMAIN, ORIGIN, now);
    fixture.install(&payload, now).unwrap();
    let barrier = Arc::new(std::sync::Barrier::new(2));
    let reader_barrier = barrier.clone();
    let paths = fixture.paths.clone();
    let reader = std::thread::spawn(move || {
        reader_barrier.wait();
        for _ in 0..80 {
            let loaded = profiles::load(&paths, now).unwrap();
            assert!(loaded.disabled.is_empty());
            let profiles: Vec<_> = loaded.catalog.profiles().collect();
            assert_eq!(profiles.len(), 1);
            assert!((1..=16).contains(&profiles[0].revision()));
            std::thread::yield_now();
        }
    });
    barrier.wait();
    for revision in 2..=16 {
        payload["revision"] = json!(revision);
        fixture.install(&payload, now).unwrap();
    }
    reader.join().unwrap();
    assert_eq!(
        profiles::load(&fixture.paths, now)
            .unwrap()
            .catalog
            .profiles()
            .next()
            .unwrap()
            .revision(),
        16
    );
}

#[test]
fn pull_arguments_and_global_profile_paths_preserve_root_goal_parsing() {
    let cli = Cli::parse_checked_from([
        "reify",
        "--profile-dir",
        "/tmp/isolated",
        "--profile-trust=/tmp/policy.json",
        "pull",
        "Catalog.Example.",
        "--registry",
        "https://registry.example/profiles/v1",
    ])
    .unwrap();
    assert_eq!(cli.profile_dir, Some(PathBuf::from("/tmp/isolated")));
    let Some(Command::Pull(options)) = cli.command else {
        panic!("expected pull")
    };
    assert_eq!(options.domain, DOMAIN);
    assert_eq!(
        options.registry.as_str(),
        "https://registry.example/profiles/v1/"
    );
    let cli = Cli::parse_checked_from([
        "reify",
        "--profile-dir=/tmp/isolated",
        "https://catalog.example",
        "pull",
        "items",
    ])
    .unwrap();
    assert_eq!(cli.goal, ["pull", "items"]);
    for domain in [
        "../../profile.json",
        "https://catalog.example",
        "*.example",
        "127.0.0.1",
    ] {
        assert!(
            Cli::parse_checked_from([
                "reify",
                "pull",
                domain,
                "--registry",
                "https://registry.example/"
            ])
            .is_err()
        );
    }
    for registry in [
        "http://registry.example/",
        "https://user:secret@registry.example/",
        "https://registry.example/?q=x",
        "https://registry.example/#fragment",
    ] {
        assert!(
            Cli::parse_checked_from(["reify", "pull", DOMAIN, "--registry", registry]).is_err()
        );
    }
}

#[test]
fn installation_is_idempotent_atomic_private_and_refuses_rollback_or_equivocation() {
    let fixture = Fixture::new();
    let now = fixture::clock();
    let mut payload = fixture::payload(DOMAIN, ORIGIN, now);
    let first = fixture.install(&payload, now).unwrap();
    assert!(first.changed);
    let original = fixture.state();
    let policy = fs::read(&fixture.paths.trust_file).unwrap();
    assert!(!fixture.install(&payload, now).unwrap().changed);
    assert_eq!(fixture.state(), original);
    let envelope: Value = serde_json::from_slice(&fixture::sign(&payload)).unwrap();
    let pretty = serde_json::to_vec_pretty(&envelope).unwrap();
    assert!(
        !profiles::install(&fixture.paths, DOMAIN, &pretty, now)
            .unwrap()
            .changed
    );
    assert_eq!(fixture.state(), original);
    payload["name"] = json!("Different same-revision payload");
    assert!(fixture.install(&payload, now).is_err());
    assert_eq!(fixture.state(), original);
    payload["revision"] = json!(2);
    fixture.install(&payload, now).unwrap();
    let newer = fixture.state();
    payload["revision"] = json!(1);
    assert!(fixture.install(&payload, now).is_err());
    assert_eq!(fixture.state(), newer);
    assert_eq!(fs::read(&fixture.paths.trust_file).unwrap(), policy);
    let files: Vec<_> = fs::read_dir(&fixture.paths.directory)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(files.len(), 2);
    assert!(
        files
            .iter()
            .all(|name| name == "installed.json" || name == ".install.lock")
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(fixture.paths.directory.join("installed.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(&fixture.paths.directory)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
    }
}

#[test]
fn invalid_downloads_and_missing_policy_cannot_create_or_replace_installed_state() {
    let fixture = Fixture::new();
    let now = fixture::clock();
    assert!(profiles::install(&fixture.paths, DOMAIN, b"not JSON", now).is_err());
    assert!(!fixture.paths.directory.exists());
    let payload = fixture::payload(DOMAIN, ORIGIN, now);
    fixture.install(&payload, now).unwrap();
    let original = fixture.state();
    let mut envelope: Value = serde_json::from_slice(&fixture::sign(&payload)).unwrap();
    envelope["payload"] = json!("forged");
    assert!(
        profiles::install(
            &fixture.paths,
            DOMAIN,
            &serde_json::to_vec(&envelope).unwrap(),
            now
        )
        .is_err()
    );
    assert_eq!(fixture.state(), original);
    fs::remove_file(&fixture.paths.trust_file).unwrap();
    assert!(fixture.install(&payload, now).is_err());
    assert_eq!(fixture.state(), original);
}

#[test]
fn expiry_revocation_and_tampering_disable_execution_but_keep_rollback_receipts() {
    let fixture = Fixture::new();
    let now = fixture::clock();
    let mut payload = fixture::payload(DOMAIN, ORIGIN, now);
    payload["revision"] = json!(5);
    fixture.install(&payload, now).unwrap();
    let original = fixture.state();
    assert_eq!(
        profiles::load(&fixture.paths, now)
            .unwrap()
            .catalog
            .profiles()
            .count(),
        1
    );
    let future = now + ChronoDuration::hours(2);
    let expired = profiles::load(&fixture.paths, future).unwrap();
    assert_eq!(expired.catalog.profiles().count(), 0);
    assert_eq!(expired.disabled.len(), 1);
    let mut downgrade = fixture::payload(DOMAIN, ORIGIN, future);
    downgrade["revision"] = json!(4);
    assert!(fixture.install(&downgrade, future).is_err());
    assert_eq!(fixture.state(), original);
    fs::write(&fixture.paths.trust_file, br#"{"version":1,"keys":[]}"#).unwrap();
    let revoked = profiles::load(&fixture.paths, now).unwrap();
    assert_eq!(revoked.catalog.profiles().count(), 0);
    assert_eq!(revoked.disabled.len(), 1);
    fixture.trust(&[DOMAIN], ORIGIN);
    let mut state: Value = serde_json::from_slice(&original).unwrap();
    state["profiles"][0]["envelope"]["signature"] = json!("invalid");
    fs::write(
        fixture.paths.directory.join("installed.json"),
        serde_json::to_vec(&state).unwrap(),
    )
    .unwrap();
    let tampered = profiles::load(&fixture.paths, now).unwrap();
    assert_eq!(tampered.catalog.profiles().count(), 0);
    assert_eq!(tampered.disabled.len(), 1);
    assert!(fixture.install(&downgrade, future).is_err());
}

#[test]
fn key_rotation_can_refresh_an_identical_payload_without_resetting_the_domain_revision() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let fixture = Fixture::new();
    let now = fixture::clock();
    let payload = fixture::payload(DOMAIN, ORIGIN, now);
    fixture.install(&payload, now).unwrap();
    let key = ed25519_dalek::SigningKey::from_bytes(&[93; 32]);
    let mut policy = fixture::trust_json(&[DOMAIN], &[ORIGIN]);
    policy["keys"][0]["key_id"] = json!("rotated");
    policy["keys"][0]["public_key"] = json!(STANDARD.encode(key.verifying_key().to_bytes()));
    fs::write(
        &fixture.paths.trust_file,
        serde_json::to_vec(&policy).unwrap(),
    )
    .unwrap();
    let envelope = fixture::sign_bytes(&serde_json::to_vec(&payload).unwrap(), "rotated", &key);
    assert!(
        profiles::install(&fixture.paths, DOMAIN, &envelope, now)
            .unwrap()
            .changed
    );
    assert!(
        !profiles::install(&fixture.paths, DOMAIN, &envelope, now)
            .unwrap()
            .changed
    );
    let loaded = profiles::load(&fixture.paths, now).unwrap();
    assert_eq!(
        loaded.catalog.profiles().next().unwrap().key_id(),
        "rotated"
    );
}

#[test]
fn lock_contention_and_malformed_state_never_overwrite_an_incumbent() {
    let fixture = Fixture::new();
    let now = fixture::clock();
    let mut payload = fixture::payload(DOMAIN, ORIGIN, now);
    fixture.install(&payload, now).unwrap();
    let original = fixture.state();
    payload["revision"] = json!(2);
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(fixture.paths.directory.join(".install.lock"))
        .unwrap();
    lock.try_lock().unwrap();
    assert!(matches!(
        fixture.install(&payload, now),
        Err(reify_cli::CliError::Core(
            reify_core::ReifyError::CapacityExceeded(_)
        ))
    ));
    assert_eq!(fixture.state(), original);
    lock.unlock().unwrap();
    drop(lock);
    fixture.install(&payload, now).unwrap();
    fs::write(
        fixture.paths.directory.join("installed.json"),
        b"{broken state",
    )
    .unwrap();
    payload["revision"] = json!(3);
    assert!(fixture.install(&payload, now).is_err());
    assert_eq!(fixture.state(), b"{broken state");
    assert!(profiles::load(&fixture.paths, now).is_err());
}

#[test]
fn full_catalog_refuses_new_domains_but_accepts_an_existing_domain_upgrade() {
    let fixture = Fixture::new();
    let now = fixture::clock();
    let domains: Vec<_> = (0..=MAX_PROFILES)
        .map(|n| format!("domain{n}.example"))
        .collect();
    fixture.trust(
        &domains.iter().map(String::as_str).collect::<Vec<_>>(),
        ORIGIN,
    );
    for domain in &domains[..MAX_PROFILES] {
        let payload = fixture::payload(domain, ORIGIN, now);
        profiles::install(&fixture.paths, domain, &fixture::sign(&payload), now).unwrap();
    }
    let original = fixture.state();
    let domain = &domains[MAX_PROFILES];
    let payload = fixture::payload(domain, ORIGIN, now);
    assert!(profiles::install(&fixture.paths, domain, &fixture::sign(&payload), now).is_err());
    assert_eq!(fixture.state(), original);
    let mut payload = fixture::payload(&domains[0], ORIGIN, now);
    payload["revision"] = json!(2);
    profiles::install(&fixture.paths, &domains[0], &fixture::sign(&payload), now).unwrap();
    assert_eq!(
        profiles::load(&fixture.paths, now)
            .unwrap()
            .catalog
            .profiles()
            .count(),
        MAX_PROFILES
    );
}

struct Registry {
    envelope: Mutex<Vec<u8>>,
    pulls: AtomicUsize,
    api: AtomicUsize,
}
async fn endpoint(
    State(state): State<Arc<Registry>>,
    uri: http::Uri,
    headers: http::HeaderMap,
) -> Response {
    assert!(headers.get("authorization").is_none());
    assert!(headers.get("cookie").is_none());
    if uri.path() == "/v1/catalog.example.json" {
        state.pulls.fetch_add(1, Ordering::SeqCst);
        return (
            [("content-type", "application/json")],
            state.envelope.lock().unwrap().clone(),
        )
            .into_response();
    }
    assert_eq!(uri.path(), "/v1/search");
    state.api.fetch_add(1, Ordering::SeqCst);
    axum::Json(json!({"items":[{"title":"Rust"}]})).into_response()
}

#[tokio::test]
async fn cli_pulls_then_lists_offline_and_executes_the_signed_tool_without_chromium() {
    let fixture = Fixture::new();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    fixture.trust(&[DOMAIN], &origin);
    let now = Utc::now();
    let envelope = fixture::sign(&fixture::payload(DOMAIN, &origin, now));
    let state = Arc::new(Registry {
        envelope: Mutex::new(envelope),
        pulls: AtomicUsize::new(0),
        api: AtomicUsize::new(0),
    });
    let router = Router::new()
        .fallback(any(endpoint))
        .with_state(state.clone());
    let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let registry = format!("{origin}/v1/");
    let first = success(
        fixture
            .run(&["pull", DOMAIN, "--registry", &registry])
            .await,
    );
    assert_eq!(first["changed"], true);
    assert_eq!(first["tools"], 3);
    let bytes = fixture.state();
    let second = success(
        fixture
            .run(&["pull", DOMAIN, "--registry", &registry])
            .await,
    );
    assert_eq!(second["changed"], false);
    assert_eq!(fixture.state(), bytes);
    let result = success(
        fixture
            .run(&[
                "call",
                "https://catalog.example",
                "search_items",
                r#"{"q":"rust"}"#,
            ])
            .await,
    );
    assert_eq!(result["isError"], false, "{result}");
    assert!(
        result["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Rust")
    );
    assert_eq!(state.pulls.load(Ordering::SeqCst), 2);
    assert_eq!(state.api.load(Ordering::SeqCst), 1);
    task.abort();
    let _ = task.await;
    let listing = fixture.run(&["profiles"]).await;
    assert!(
        listing.status.success(),
        "{}",
        String::from_utf8_lossy(&listing.stderr)
    );
    let listing = String::from_utf8(listing.stdout).unwrap();
    assert!(listing.contains("Fixture Catalog"));
    assert!(listing.contains("community revision 1"));
    assert!(listing.contains("Hacker News"));
}

#[tokio::test]
async fn registry_fetches_do_not_follow_redirects_and_bound_streamed_bodies_and_deadlines() {
    use futures_util::stream;
    let calls = Arc::new(AtomicUsize::new(0));
    let recorded = calls.clone();
    let router = Router::new().fallback(any(move |uri: http::Uri| {
        let calls = recorded.clone();
        async move {
            calls.fetch_add(1, Ordering::SeqCst);
            match uri.path() {
                "/redirect/catalog.example.json" => (
                    http::StatusCode::FOUND,
                    [("location", "/secret")],
                    "sensitive-registry-body",
                )
                    .into_response(),
                "/huge/catalog.example.json" => (
                    [("content-length", (MAX_ENVELOPE_BYTES + 1).to_string())],
                    vec![0; MAX_ENVELOPE_BYTES + 1],
                )
                    .into_response(),
                "/chunked/catalog.example.json" => Body::from_stream(stream::iter(
                    (0..=4).map(|_| Ok::<_, std::io::Error>(Bytes::from(vec![0; 65536]))),
                ))
                .into_response(),
                "/stalled/catalog.example.json" => {
                    Body::from_stream(stream::once(std::future::pending::<
                        Result<Bytes, std::io::Error>,
                    >()))
                    .into_response()
                }
                _ => panic!("unexpected registry dispatch {uri}"),
            }
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    for path in ["redirect", "huge", "chunked", "stalled"] {
        let error = profiles::download(
            &format!("{base}/{path}/").parse().unwrap(),
            DOMAIN,
            Duration::from_millis(150),
        )
        .await
        .unwrap_err();
        assert!(!error.to_string().contains("sensitive-registry-body"));
    }
    assert_eq!(calls.load(Ordering::SeqCst), 4);
    task.abort();
    let _ = task.await;
}

#[tokio::test]
async fn untrusted_cli_pull_fails_without_publishing_or_exposing_the_payload() {
    let fixture = Fixture::new();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let registry = format!("http://{}/", listener.local_addr().unwrap());
    let mut payload = fixture::payload(DOMAIN, ORIGIN, Utc::now());
    payload["description"] = json!("private-payload-marker");
    let envelope = fixture::sign(&payload);
    let mut envelope: Value = serde_json::from_slice(&envelope).unwrap();
    envelope["signature"] = json!("invalid");
    let router = Router::new().fallback(any(move || {
        let bytes = serde_json::to_vec(&envelope).unwrap();
        async move { bytes }
    }));
    let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let output = fixture
        .run(&["pull", DOMAIN, "--registry", &registry])
        .await;
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(!String::from_utf8_lossy(&output.stderr).contains("private-payload-marker"));
    assert!(!fixture.paths.directory.exists());
    task.abort();
    let _ = task.await;
}

#[tokio::test]
async fn canceling_a_pending_download_does_not_start_an_installation() {
    let fixture = Fixture::new();
    let requested = Arc::new(tokio::sync::Notify::new());
    let arrived = requested.clone();
    let router = Router::new().fallback(any(move || {
        let arrived = arrived.clone();
        async move {
            arrived.notify_one();
            Body::from_stream(futures_util::stream::once(std::future::pending::<
                Result<Bytes, std::io::Error>,
            >()))
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let registry = format!("http://{}/", listener.local_addr().unwrap());
    let serving = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let cli = Cli::parse_checked_from([
        "reify",
        "--profile-dir",
        fixture.paths.directory.to_str().unwrap(),
        "--profile-trust",
        fixture.paths.trust_file.to_str().unwrap(),
        "pull",
        DOMAIN,
        "--registry",
        &registry,
    ])
    .unwrap();
    let (stop, shutdown) = tokio::sync::oneshot::channel::<()>();
    let pulling = tokio::spawn(reify_cli::commands::run_with_shutdown(cli, async move {
        let _ = shutdown.await;
    }));
    tokio::time::timeout(Duration::from_secs(5), requested.notified())
        .await
        .unwrap();
    stop.send(()).unwrap();
    let result = tokio::time::timeout(Duration::from_secs(2), pulling)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(result, Err(reify_cli::CliError::Interrupted)));
    assert!(!fixture.paths.directory.exists());
    serving.abort();
    let _ = serving.await;
}
