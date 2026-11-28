#![cfg(unix)]

use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf, process::Command};

struct BrowserFixture(PathBuf);

impl BrowserFixture {
    fn new() -> Self {
        let directory = std::env::temp_dir().join(format!("reify-watch-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&directory).unwrap();
        let executable = directory.join("blocked-browser");
        fs::write(&executable, "#!/bin/sh\nexec /bin/sleep 60\n").unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        Self(directory)
    }
}

impl Drop for BrowserFixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn watch_uses_the_configured_browser_capture_timeout() {
    let browser = BrowserFixture::new();
    let output = Command::new(env!("CARGO_BIN_EXE_reify"))
        .args([
            "--color",
            "never",
            "--fresh",
            "--timeout",
            "1",
            "--chromium",
        ])
        .arg(browser.0.join("blocked-browser"))
        .args([
            "watch",
            "https://example.test/",
            "--goal",
            "search",
            "--once",
        ])
        .env_remove("REIFY_BRIDGE_TOKEN")
        .env_remove("REIFY_TENANT_TOKENS")
        .env_remove("OTEL_EXPORTER_OTLP_ENDPOINT")
        .env_remove("RUST_LOG")
        .output()
        .expect("could not run reify binary");

    assert!(!output.status.success());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("probe: deadline exceeded"), "{stderr}");
}
