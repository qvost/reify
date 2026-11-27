#!/usr/bin/env bash
# Exercise the documented recipe against its real compiler, HTTP and MCP paths.
set -euo pipefail
cd "$(dirname "$0")/.."
profile=()
case "${1:-}" in
  '') ;;
  --release) profile=(--release) ;;
  *) echo 'usage: scripts/verify-workflows.sh [--release]' >&2; exit 2 ;;
esac
cargo test "${profile[@]}" -p reify-core -p reify-synth --test workflow
cargo test "${profile[@]}" -p reify-server --lib proxy::workflow::
cargo test "${profile[@]}" -p reify-server --lib store::tests::workflow::
cargo test "${profile[@]}" -p reify-server --test workflow
