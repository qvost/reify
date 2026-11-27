#!/usr/bin/env bash
# Reproduce the production panic guard and adversarial compile/serve checks.
set -euo pipefail
cd "$(dirname "$0")/.."
cargo fmt --all -- --check
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
python3 scripts/test_panic_guards.py
cargo test --release -p reify-core --lib http_headers
cargo test --release -p reify-core --test credential_headers
cargo test --release -p reify-bridge --test header_limits
cargo test --release -p reify-transport --lib tests::header_limits
cargo test --release -p reify-server --test resilience oversized_credentials
cargo test --release -p reify-server --lib response_cache
cargo test --release -p reify-server --lib proxy::cache_metadata_tests
cargo test --release -p reify-server --test cache_metadata
cargo test --release -p reify-bindings --test transport header_budget
cargo test --release -p reify-core --test hardening
cargo test --release -p reify-synth --test hardening
cargo test --release -p reify-probe --lib ssr::tests
cargo test --release -p reify-probe --lib cdp::backlog_tests
cargo test --release -p reify-probe --lib cdp::discovery_tests
cargo test --release -p reify-probe --lib auth::cookie_tests
cargo test --release -p reify-probe --lib metadata
cargo test --release -p reify-probe --lib websocket::tests
cargo test --release -p reify-server --lib healing::tests::poison
cargo test --release -p reify-server --lib wire::tests
cargo test --release -p reify-transport --lib framing::tests
cargo run --release -p reify-synth --example schema_hardening -- 1000
