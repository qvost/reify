#!/usr/bin/env bash
# Reproduce the production panic guard and adversarial compile/serve checks.
set -euo pipefail
cd "$(dirname "$0")/.."
cargo fmt --all -- --check
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
python3 scripts/test_panic_guards.py
cargo test --release -p reify-core --test hardening
cargo test --release -p reify-synth --test hardening
cargo test --release -p reify-probe --lib ssr::tests
cargo test --release -p reify-server --lib healing::tests::poison
cargo test --release -p reify-server --lib wire::tests
cargo test --release -p reify-transport --lib framing::tests
cargo run --release -p reify-synth --example schema_hardening -- 1000
