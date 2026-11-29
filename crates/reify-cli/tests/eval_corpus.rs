use reify_cli::{
    Cli, Command,
    args::{BenchArgs, BenchFormat, BenchSuite},
};
use std::process::{Command as Process, Output};

fn binary() -> Process {
    let mut command = Process::new(env!("CARGO_BIN_EXE_reify"));
    command
        .env_remove("REIFY_BRIDGE_TOKEN")
        .env_remove("RUST_LOG")
        .env_remove("OTEL_EXPORTER_OTLP_ENDPOINT")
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

fn failed(output: Output) -> String {
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(!stderr.contains("panicked"), "{stderr}");
    stderr
}

#[test]
fn corpus_suite_cli_parsing_matches_bench_bounds() {
    let args = options(&[
        "reify",
        "bench",
        "--suite",
        "corpus",
        "--iterations",
        "2",
        "--warm-calls",
        "4",
        "--pace-ms",
        "0",
        "--format",
        "json",
        "--output-dir",
        "corpus-out",
    ]);
    assert_eq!(args.suite, BenchSuite::Corpus);
    assert_eq!(args.format, BenchFormat::Json);
    assert_eq!((args.iterations, args.warm_calls, args.pace_ms), (2, 4, 0));
    assert_eq!(
        args.output_dir.as_deref(),
        Some(std::path::Path::new("corpus-out"))
    );
}

#[test]
fn corpus_suite_preserves_browser_errors_when_isolating_ambient_bridge_tokens() {
    let missing_browser =
        std::env::temp_dir().join(format!("reify-corpus-no-browser-{}", uuid::Uuid::new_v4()));
    let error = failed(
        binary()
            .arg("--chromium")
            .arg(&missing_browser)
            .args([
                "bench",
                "--suite",
                "corpus",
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

    let token = "corpus-secret-bridge-token";
    let error = failed(
        binary()
            .env("REIFY_BRIDGE_TOKEN", token)
            .arg("--chromium")
            .arg(&missing_browser)
            .args(["bench", "--suite", "corpus", "--format", "json"])
            .output()
            .unwrap(),
    );
    assert!(error.contains("not executable"), "{error}");
    assert!(!error.contains(token));
}
