#!/usr/bin/env bash
# Opt-in local Chromium correctness checks. No timing benchmarks or public sites.
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ $# != 1 ]]; then
  echo 'Usage: REIFY_CHROMIUM_PATH=/absolute/chrome bash scripts/verify-browser-contracts.sh NEW_OUTPUT_DIR' >&2
  exit 2
fi
mkdir -- "$1"
output=$(realpath -- "$1")
exec > >(tee "$output/runner.log") 2>&1
temporary=
finish() {
  local status=$?
  trap - EXIT
  if [[ -f "$output/source.sha256" && -f "$output/inputs.sha256" ]]; then
    sha256sum --check "$output/source.sha256" "$output/inputs.sha256" > "$output/final-hashes.txt" || status=1
    python3 - "$output" > "$output/final-artifacts.txt" <<'PY' || status=1
import hashlib
import json
from pathlib import Path
import sys

output = Path(sys.argv[1])
for receipt in sorted(output.glob('*.artifacts.json')):
    for item in json.loads(receipt.read_text()):
        if hashlib.sha256(Path(item['path']).read_bytes()).hexdigest() != item['sha256']:
            raise SystemExit(f"Artifact changed after verification: {item['path']}")
print('Verified final artifact hashes')
PY
  fi
  if [[ -n "$temporary" ]]; then
    python3 - "$temporary" "$output/cleanup.json" <<'PY' || status=1
import json
import os
from pathlib import Path
import selectors
import shutil
import sys
import time

root, receipt = map(Path, sys.argv[1:])
prefix = str(root) + '/'

def owned_processes():
    found = []
    for entry in Path('/proc').iterdir():
        if not entry.name.isdigit():
            continue
        try:
            arguments = (entry / 'cmdline').read_bytes().split(b'\0')
            if any(arg.decode(errors='replace').removeprefix('--user-data-dir=').startswith(prefix)
                   for arg in arguments):
                found.append(int(entry.name))
        except (FileNotFoundError, ProcessLookupError, PermissionError):
            pass
    return found

before = owned_processes()
deadline = time.monotonic() + 5
with selectors.DefaultSelector() as pending:
    for pid in before:
        try:
            descriptor = os.pidfd_open(pid)
        except ProcessLookupError:
            continue
        pending.register(descriptor, selectors.EVENT_READ)
    try:
        while pending.get_map() and time.monotonic() < deadline:
            for event, _ in pending.select(max(0, deadline - time.monotonic())):
                pending.unregister(event.fd)
                os.close(event.fd)
    finally:
        for descriptor in list(pending.get_map()):
            os.close(descriptor)
remaining = owned_processes()
profiles = sorted(str(path.relative_to(root)) for path in root.rglob('reify-chromium-*') if path.is_dir())
if not remaining:
    shutil.rmtree(root)
Path(receipt).write_text(json.dumps({
    'temporary_root': str(root), 'owned_pids_before_wait': before,
    'owned_pids_remaining': remaining, 'profiles_before_runner_cleanup': profiles,
    'temporary_root_removed': not root.exists(),
}, indent=2) + '\n')
if remaining:
    raise SystemExit('Owned browser processes remain; temporary root retained. See cleanup.json')
print('Removed the runner temporary root; no live browser processes reference it')
PY
  fi
  printf 'exit=%s\n' "$status" | tee "$output/exit.txt"
  exit "$status"
}
trap finish EXIT
[[ $(uname -s) == Linux ]] || { echo 'This opt-in lane requires Linux.'; exit 2; }
# Chromium binds a Unix socket below TMPDIR, whose path has a small OS limit.
temporary=$(mktemp -d /tmp/rbc.XXXXXXXX)
export TMPDIR="$temporary"
browser=$(realpath -e -- "${REIFY_CHROMIUM_PATH:?set REIFY_CHROMIUM_PATH to the installed Chromium executable}")
[[ -f "$browser" && -x "$browser" ]] || { echo 'Chromium must be an executable regular file.'; exit 2; }
export REIFY_CHROMIUM_PATH="$browser" REIFY_RENDER_SEARCH=1 REIFY_CHROMIUM_SANDBOX=enabled
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}" CARGO_TERM_COLOR=never
unset REIFY_BRIDGE_TOKEN REIFY_BRIDGE_ENDPOINT REIFY_GATEWAY REIFY_GATEWAY_TOKEN
unset REIFY_TENANT_TOKENS OTEL_EXPORTER_OTLP_ENDPOINT
printf 'browser=%s\n' "$browser"
timeout --kill-after=2s 5s "$browser" --version | tee "$output/chromium-version.txt"
python3 - "$output/chromium-version.txt" <<'PY'
from pathlib import Path
import re
import sys

if not re.match(r'^(Chromium|Google Chrome( for Testing)?|Chrome for Testing|Chrome Headless Shell|HeadlessChrome) [0-9]', Path(sys.argv[1]).read_text()):
    raise SystemExit('Expected a Chromium/Chrome version')
PY
sha256sum -- "$browser" scripts/verify-browser-contracts.sh > "$output/inputs.sha256"
git rev-parse HEAD > "$output/revision.txt"
git diff --binary > "$output/source.patch"
git ls-files -z crates Cargo.toml Cargo.lock rust-toolchain.toml test-support | xargs -0 sha256sum > "$output/source.sha256"
rustc -vV > "$output/rustc.txt"
printf 'case\tselected\tpassed\tfailed\tignored\texit\n' > "$output/results.tsv"
failed=0

run_case() {
  local number=$1 package=$2 kind=$3 target=$4 name=$5 executable status=0 case_temporary="$temporary"
  local stem="$output/$number-$target" args=(--lib)
  [[ "$kind" == lib ]] || args=(--test "$target")
  local build=(cargo test --offline --locked --color never -p "$package" "${args[@]}" --no-run --message-format=json)
  printf '%q ' "${build[@]}" > "$stem.command.txt"
  printf '\n' >> "$stem.command.txt"
  echo "[$number/9] $name"
  "${build[@]}" > "$stem.build.jsonl" 2> "$stem.build.stderr" || status=$?
  printf '%s\n' "$status" > "$stem.build-exit.txt"
  if [[ "$status" != 0 ]]; then
    echo 'Build failed. See retained build output.'
    printf '%s\t0\t0\t0\t0\t%s\n' "$name" "$status" >> "$output/results.tsv"
    failed=1
    return
  fi
  executable=$(python3 - "$stem" "$target" "$package" <<'PY'
import hashlib
import json
from pathlib import Path
import sys

stem, target, package = sys.argv[1:]
checkout = Path.cwd().resolve()
manifest = checkout / 'crates' / package / 'Cargo.toml'
artifacts = [json.loads(line) for line in Path(stem + '.build.jsonl').read_text().splitlines()]
executables = [item for item in artifacts if item.get('executable')]
selected = [item for item in executables if item['profile']['test'] and item['target']['name'] == target]
if len(selected) != 1:
    raise SystemExit('Expected exactly one Cargo test executable')
for item in executables:
    if Path(item['manifest_path']).resolve() != manifest or not Path(item['target']['src_path']).resolve().is_relative_to(manifest.parent):
        raise SystemExit('Cargo executable source belongs to another checkout')
Path(stem + '.artifacts.json').write_text(json.dumps([
    {'path': item['executable'], 'sha256': hashlib.sha256(Path(item['executable']).read_bytes()).hexdigest(),
     'manifest_path': item['manifest_path'], 'target': item['target'], 'fresh': item['fresh']} for item in executables
], indent=2) + '\n')
print(selected[0]['executable'])
PY
  ) || {
    status=$?
    printf '%s\t0\t0\t0\t0\t%s\n' "$name" "$status" >> "$output/results.tsv"
    failed=1
    return
  }
  local command=(timeout --kill-after=10s 180s "$executable" --ignored --exact "$name" --test-threads=1 --nocapture)
  # These parents create and check their own private TMPDIR beneath this base.
  # The CLI parent's resulting Chromium socket path already reaches 107 bytes.
  if [[ "$name" == renderer_configuration::browser_builder_preserves_explicit_renderer_configuration ||
        "$name" == search_renderer_configuration::explicit_chromium_completes_search_with_an_isolated_environment ]]; then
    case_temporary=/tmp
  fi
  printf 'TMPDIR=%q ' "$case_temporary" >> "$stem.command.txt"
  printf '%q ' "${command[@]}" >> "$stem.command.txt"
  printf '\n' >> "$stem.command.txt"
  TMPDIR="$case_temporary" "${command[@]}" > "$stem.test.log" 2>&1 || status=$?
  if ! python3 - "$stem.test.log" "$name" "$status" >> "$output/results.tsv" <<'PY'
from pathlib import Path
import re
import sys

path, name, status = sys.argv[1:]
text = Path(path).read_text(errors='replace')
summaries = re.findall(r'^test result: \w+\. (\d+) passed; (\d+) failed; (\d+) ignored;', text, re.M)
counts = tuple(map(int, summaries[-1])) if summaries else (0, 0, 0)
passed, failed, ignored = counts
print(f'{name}\t{sum(counts)}\t{passed}\t{failed}\t{ignored}\t{status}')
if status != '0' or counts != (1, 0, 0) or f'test {name} ...' not in text:
    raise SystemExit('Expected the exact selected test to pass once without skips')
PY
  then
    failed=1
    echo 'FAIL. Test output and exit status retained.'
  else
    echo 'PASS. One exact test executed.'
  fi
}

run_case 01 reify-server lib reify_server server::search_renderer::tests::real_mcp_queries_reuse_process_isolate_storage_and_cancel_retires
run_case 02 reify-server test document_execution chromium_search_renderer_hydrates_and_blocks_cross_origin_credentials_and_mutations
run_case 03 reify-server test document_execution chromium_search_renderer_waits_for_delayed_index_and_sphinx_completion
run_case 04 reify-server test document_execution chromium_search_renderer_accepts_completed_compact_results_and_zero_matches
run_case 05 reify-server test document_execution chromium_search_renderer_waits_for_pending_incremental_results_to_finish
run_case 06 reify-server test document_execution chromium_search_resource_limit_returns_an_incomplete_tool_error
run_case 07 reify-server test document_execution renderer_configuration::browser_builder_preserves_explicit_renderer_configuration
run_case 08 reify-cli test call search_renderer_configuration::explicit_chromium_completes_search_with_an_isolated_environment
run_case 09 reify-probe test discovery_controls chromium_api_discovery_handles_preflight_and_keeps_page_credentials_private
cat "$output/results.tsv"
exit "$failed"
