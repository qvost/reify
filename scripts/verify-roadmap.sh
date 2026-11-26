#!/usr/bin/env bash
# Reproduce the required correctness gate and the isolated cache lookup benchmark.
set -euo pipefail
cd "$(dirname "$0")/.."
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo test -p reify-server --lib --release response_cache::tests::benchmark_warm_lookup -- --ignored --nocapture
