use serde_json::json;
use std::{fs, process::Command};

#[test]
fn malformed_bridge_session_errors_do_not_disclose_credential_values() {
    let directory =
        std::env::temp_dir().join(format!("reify-session-audit-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&directory).unwrap();
    let session = directory.join("session.json");
    let secret = "synthetic-private-cookie-value";
    fs::write(
        &session,
        json!({"example.test":{"cookies":secret}}).to_string(),
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_reify"))
        .args([
            "--color",
            "never",
            "bridge",
            "--token",
            "synthetic-bridge-token-123456",
            "--session-file",
        ])
        .arg(&session)
        .env_remove("REIFY_BRIDGE_TOKEN")
        .env_remove("REIFY_TENANT_TOKENS")
        .env_remove("OTEL_EXPORTER_OTLP_ENDPOINT")
        .env_remove("RUST_LOG")
        .output()
        .unwrap();
    fs::remove_dir_all(directory).unwrap();
    assert!(!output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stdout.contains(secret) && !stderr.contains(secret),
        "{stdout}\n{stderr}"
    );
    assert!(stderr.contains("invalid bridge session file"), "{stderr}");
}
