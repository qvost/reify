use reify_cli::{
    Cli, Command,
    args::{BenchArgs, BenchFormat, BenchSuite},
};
use serde_json::Value;
use std::{
    path::PathBuf,
    process::{Command as Process, Output},
};

fn binary() -> Process {
    let mut command = Process::new(env!("CARGO_BIN_EXE_reify"));
    command
        .env_remove("REIFY_BRIDGE_TOKEN")
        .env("NO_COLOR", "1");
    command
}
fn options(args: &[&str]) -> BenchArgs {
    match Cli::parse_checked_from(args.iter().copied())
        .unwrap()
        .command
        .unwrap()
    {
        Command::Bench(args) => args,
        other => panic!("unexpected command {other:?}"),
    }
}
#[test]
fn benchmark_command_has_bounded_reproducible_defaults() {
    let args = options(&["reify", "bench"]);
    assert_eq!(args.iterations, 5);
    assert_eq!(args.warm_calls, 20);
    assert_eq!(args.pace_ms, 100);
    assert_eq!(args.format, BenchFormat::Markdown);
    assert_eq!(args.suite, BenchSuite::Catalog);
    assert!(args.output_dir.is_none());
    let args = options(&[
        "reify",
        "bench",
        "--suite",
        "multi-app",
        "--iterations",
        "2",
        "--warm-calls",
        "3",
        "--pace-ms",
        "0",
        "--format",
        "json",
        "--output-dir",
        "evidence",
    ]);
    assert_eq!((args.iterations, args.warm_calls, args.pace_ms), (2, 3, 0));
    assert_eq!(args.output_dir, Some(PathBuf::from("evidence")));
    assert_eq!(args.format, BenchFormat::Json);
    assert_eq!(args.suite, BenchSuite::MultiApp);
    let root = Cli::parse_checked_from(["reify", "https://example.com", "bench"]).unwrap();
    assert_eq!(root.goal, ["bench"]);
}
#[test]
fn invalid_benchmark_arguments_fail_at_cli_boundary() {
    for args in [
        vec!["reify", "bench", "--iterations", "0"],
        vec!["reify", "bench", "--iterations", "101"],
        vec!["reify", "bench", "--iterations", "65536"],
        vec!["reify", "bench", "--warm-calls", "0"],
        vec!["reify", "bench", "--warm-calls", "1001"],
        vec!["reify", "bench", "--pace-ms", "10001"],
        vec!["reify", "bench", "--pace-ms", "-1"],
        vec!["reify", "bench", "--format", "csv"],
        vec!["reify", "bench", "--suite", "unknown"],
        vec!["reify", "bench", "https://example.com"],
    ] {
        assert_eq!(Cli::parse_checked_from(args).unwrap_err().exit_code(), 2);
    }
}
fn failed(output: Output) -> String {
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(!stderr.contains("panicked"), "{stderr}");
    stderr
}
#[test]
fn unavailable_browser_never_emits_a_successful_report() {
    let path = std::env::temp_dir().join(format!("reify-no-browser-{}", uuid::Uuid::new_v4()));
    let error = failed(
        binary()
            .arg("--chromium")
            .arg(&path)
            .args([
                "bench",
                "--iterations",
                "1",
                "--warm-calls",
                "1",
                "--format",
                "json",
            ])
            .output()
            .unwrap(),
    );
    assert!(error.contains("not executable"), "{error}");
    assert!(!path.exists());
}
#[test]
fn ambient_bridge_configuration_does_not_mask_browser_errors_or_expose_the_token() {
    let token = "private-benchmark-test-token";
    let error = failed(
        binary()
            .env("REIFY_BRIDGE_TOKEN", token)
            .args([
                "--chromium",
                "/missing/reify-benchmark-chromium",
                "bench",
                "--format",
                "json",
            ])
            .output()
            .unwrap(),
    );
    assert!(error.contains("not executable"), "{error}");
    assert!(!error.contains(token));
}
#[test]
fn combined_work_limit_is_checked_before_browser_startup() {
    let error = failed(
        binary()
            .args(["bench", "--iterations", "100", "--warm-calls", "1000"])
            .output()
            .unwrap(),
    );
    assert!(error.contains("at most 10000"), "{error}");
}
#[test]
fn evidence_output_never_overwrites_existing_paths() {
    let path = std::env::temp_dir().join(format!("reify-bench-existing-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&path).unwrap();
    std::fs::write(path.join("report.json"), "keep me").unwrap();
    let error = failed(
        binary()
            .args(["bench", "--output-dir"])
            .arg(&path)
            .output()
            .unwrap(),
    );
    assert!(error.contains("must name a new directory"), "{error}");
    assert_eq!(
        std::fs::read_to_string(path.join("report.json")).unwrap(),
        "keep me"
    );
    assert!(!path.join("report.md").exists());
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
#[ignore = "requires actual installed Chromium; performs full public-command benchmark"]
fn real_chromium_benchmark_checks_both_sides_and_same_run_reports() {
    let path = std::env::temp_dir().join(format!("reify-bench-e2e-{}", uuid::Uuid::new_v4()));
    let output = binary()
        .args([
            "--timeout",
            "20",
            "bench",
            "--iterations",
            "2",
            "--warm-calls",
            "2",
            "--pace-ms",
            "0",
            "--format",
            "json",
            "--output-dir",
        ])
        .arg(&path)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["format_version"], 2);
    assert_eq!(report["status"], "complete");
    assert_eq!(report["scenario"], "catalog-v1");
    assert_eq!(
        report["cargo_lock_blake3"],
        blake3::hash(include_bytes!("../../../Cargo.lock"))
            .to_hex()
            .to_string()
    );
    assert_eq!(report["trials"].as_array().unwrap().len(), 2);
    assert_eq!(report["trials"][0]["order"][0], "reify");
    assert_eq!(report["trials"][1]["order"][0], "browser");
    for lane in ["reify", "browser"] {
        let readiness = &report["summary"][lane]["mount_ns"];
        assert_eq!(
            readiness["startup_inclusive"]["count"],
            if lane == "reify" { 1 } else { 2 }
        );
        if lane == "reify" {
            assert_eq!(readiness["pooled_browser_fresh_context"]["count"], 1);
        } else {
            assert!(readiness["pooled_browser_fresh_context"].is_null());
        }
        assert!(readiness["no_browser"].is_null());
        assert!(report["summary"][lane].get("cold_ns").is_none());
        assert_eq!(report["summary"][lane]["warm_ns"]["count"], 4);
        assert_eq!(report["summary"][lane]["checked_timed_calls"], 4);
        assert_eq!(report["summary"][lane]["checked_warmup_calls"], 2);
        assert_eq!(report["summary"][lane]["errors"], 0);
        for (index, trial) in report["trials"].as_array().unwrap().iter().enumerate() {
            let measurement = &trial[lane];
            let launched = lane == "browser" || index == 0;
            assert_eq!(
                measurement["mount"]["readiness"],
                if launched {
                    "startup_inclusive"
                } else {
                    "pooled_browser_fresh_context"
                }
            );
            assert_eq!(
                measurement["mount"]["browser_work"]["browser_launches"],
                u64::from(launched)
            );
            assert_eq!(
                measurement["mount"]["browser_work"]["browser_reuses"],
                u64::from(!launched)
            );
            assert_eq!(
                measurement["work"]["final_counts"]["pages"],
                if lane == "reify" { 2 } else { 1 }
            );
            let context = &measurement["discovery_context"];
            let text = context["text"].as_str().unwrap();
            assert_eq!(context["bytes"].as_u64().unwrap() as usize, text.len());
            assert_eq!(
                context["blake3"],
                blake3::hash(text.as_bytes()).to_hex().to_string()
            );
            assert!(context["tokens"].as_u64().unwrap() > 0);
            assert!(measurement["mount"]["elapsed_ns"].as_u64().unwrap() > 0);
            assert_eq!(
                measurement["schema_score"]["cases"]
                    .as_array()
                    .unwrap()
                    .len(),
                20
            );
            for sample in measurement["warm"].as_array().unwrap() {
                assert_eq!(sample["completed_upstream_calls"], 1);
                assert!(sample["response_bytes"].as_u64().unwrap() > 0);
            }
        }
    }
    assert_eq!(report["summary"]["browser"]["schema_accuracy"], 1.0);
    for trial in report["trials"].as_array().unwrap() {
        let reify = trial["reify"]["warm"].as_array().unwrap();
        let browser = trial["browser"]["warm"].as_array().unwrap();
        for (r, b) in reify.iter().zip(browser) {
            assert_eq!(r["query"], b["query"]);
            assert_eq!(r["response_blake3"], b["response_blake3"]);
        }
    }
    assert_eq!(
        std::fs::read(path.join("report.json")).unwrap(),
        output.stdout
    );
    let markdown = std::fs::read_to_string(path.join("report.md")).unwrap();
    for part in [
        "| Startup-inclusive | 1 |",
        "| Pooled browser, fresh context | 1 |",
        "| Warm p95 (ms) |",
        "| Input schema classification accuracy |",
        "| Errors | 0 | 0 |",
        "DOM constraints",
        "| 2 | browser |",
    ] {
        assert!(markdown.contains(part), "missing {part}");
    }
    assert!(!markdown.contains("Cold"));
    assert!(!markdown.contains("Independent trials"));
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
#[ignore = "requires actual installed Chromium; performs all four application tasks"]
fn real_chromium_multi_app_checks_document_links_and_full_output_parity() {
    let output = binary()
        .args([
            "bench",
            "--suite",
            "multi-app",
            "--iterations",
            "1",
            "--warm-calls",
            "1",
            "--pace-ms",
            "0",
            "--format",
            "json",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["status"], "complete");
    let fixtures = report["fixtures"].as_array().unwrap();
    assert_eq!(fixtures.len(), 4);
    for fixture in fixtures {
        assert_eq!(fixture["task_completion"]["reify"], true);
        assert_eq!(fixture["task_completion"]["scripted_chromium"], true);
        assert_eq!(fixture["output_hash_equality"], true);
    }
}
