#!/usr/bin/env bash
# Build and exercise real native artifacts; all temporary packaging stays in /tmp.
set -euo pipefail
cd "$(dirname "$0")/.."
repo="$PWD"
profile=()
cargo_profile=dev
case "${1:-}" in
  '') ;;
  --release) profile=(--release); cargo_profile=release ;;
  *) echo 'usage: scripts/verify-bindings.sh [--release]' >&2; exit 2 ;;
esac
if [ "$#" -gt 1 ]; then
  echo 'usage: scripts/verify-bindings.sh [--release]' >&2
  exit 2
fi

node -e 'const [major, minor] = process.versions.node.split(".").map(Number); if (major < 24 || (major === 24 && minor < 12)) { process.stderr.write("Native binding build tooling requires Node 24.12+\n"); process.exit(1) }'
python3 -c 'import sys; assert sys.version_info >= (3, 10), "Python 3.10+ required"'
temporary="$(mktemp -d "${TMPDIR:-/tmp}/reify-bindings.XXXXXX")"
trap 'rm -rf "$temporary"' EXIT

cargo test --locked "${profile[@]}" -p reify-bindings
python3 -m venv "$temporary/venv"
export PATH="$temporary/venv/bin:$PATH"
python -m pip install --disable-pip-version-check maturin==1.16.0
maturin build --locked "${profile[@]}" --manifest-path bindings/python/Cargo.toml --out "$temporary/wheels"
python -m pip install --disable-pip-version-check --no-deps "$temporary"/wheels/*.whl
python -m unittest discover -s bindings/python/tests -v

# Maturin prunes unrelated workspace members in an sdist. Let Cargo prune the
# copied lockfile as well; offline mode prevents selecting uncached dependencies.
maturin sdist --manifest-path bindings/python/Cargo.toml --out "$temporary/sdist"
CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$repo/target}" CARGO_NET_OFFLINE=true \
  python -m pip wheel --disable-pip-version-check --no-build-isolation --no-deps \
  --config-settings "build-args=--profile=$cargo_profile" \
  --wheel-dir "$temporary/rebuilt" "$temporary"/sdist/*.tar.gz
python -m pip install --disable-pip-version-check --force-reinstall --no-deps "$temporary"/rebuilt/*.whl
python -m unittest discover -s bindings/python/tests -v

cd bindings/node
npm ci --ignore-scripts
cp index.d.ts "$temporary/expected.d.ts"
npm run build -- "${profile[@]}" -- --locked
cmp "$temporary/expected.d.ts" index.d.ts
npm run typecheck
mkdir -p "$temporary/npm"
npm pack --pack-destination "$temporary/npm"
npm install --prefix "$temporary/npm-install" --ignore-scripts --no-audit --no-fund "$temporary"/npm/*.tgz
REIFY_NODE_PACKAGE="$temporary/npm-install/node_modules/@shaligram/reify" npm test
