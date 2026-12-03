#!/usr/bin/env bash
set -euo pipefail
repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$repo"
command -v cargo >/dev/null
command -v python3 >/dev/null
command -v openssl >/dev/null

temporary="$(mktemp -d "${TMPDIR:-/tmp}/reify-community-profile.XXXXXXXX")"
trap 'rm -rf -- "$temporary"' EXIT
umask 077
mkdir -p "$temporary/registry"
openssl rand -out "$temporary/publisher.seed" 32

python3 - "$temporary" <<'PY'
import json
import pathlib
import sys
import time

directory = pathlib.Path(sys.argv[1])
now = int(time.time())
payload = {
    "version": 1,
    "domain": "demo.example",
    "revision": 1,
    "issued_at": now - 1,
    "expires_at": now + 3600,
    "name": "Local demo",
    "description": "A signed local registry example.",
    "tools": [{
        "name": "list_items",
        "description": "List public items.",
        "method": "GET",
        "endpoint": "https://api.demo.example/items",
        "keywords": ["list", "items"],
        "parameters": [],
    }],
}
(directory / "profile.json").write_text(json.dumps(payload), encoding="utf-8")
PY

cargo build --locked -p reify-cli
cargo run --locked --quiet -p reify-core --example sign_profile -- \
  "$temporary/publisher.seed" local-demo "$temporary/profile.json" \
  "$temporary/registry/demo.example.json" > "$temporary/public.json"
cargo metadata --locked --no-deps --format-version 1 > "$temporary/metadata.json"

python3 - "$temporary" <<'PY'
import functools
import base64
import json
import os
import pathlib
import subprocess
import sys
import threading
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer

directory = pathlib.Path(sys.argv[1])
public = json.loads((directory / "public.json").read_text(encoding="utf-8"))
public.update(domains=["demo.example"], origins=["https://api.demo.example"])
trust = directory / "trust.json"
trust.write_text(json.dumps({"version": 1, "keys": [public]}), encoding="utf-8")

class Registry(SimpleHTTPRequestHandler):
    def log_message(self, *_args):
        pass

server = ThreadingHTTPServer(
    ("127.0.0.1", 0),
    functools.partial(Registry, directory=str(directory / "registry")),
)
thread = threading.Thread(target=server.serve_forever, daemon=True)
thread.start()
try:
    metadata = json.loads((directory / "metadata.json").read_text(encoding="utf-8"))
    binary = pathlib.Path(metadata["target_directory"]) / "debug" / (
        "reify.exe" if os.name == "nt" else "reify"
    )
    command = [
        str(binary), "--color", "never",
        "--profile-dir", str(directory / "profiles"),
        "--profile-trust", str(trust),
    ]
    registry = f"http://127.0.0.1:{server.server_port}/"
    result = subprocess.run(
        command + ["pull", "demo.example", "--registry", registry],
        check=True, capture_output=True, text=True, timeout=40,
    )
    receipt = json.loads(result.stdout)
    assert receipt["domain"] == "demo.example" and receipt["changed"] is True
    catalog = subprocess.run(
        command + ["profiles"], check=True, capture_output=True, text=True, timeout=40,
    )
    assert "Local demo" in catalog.stdout and "community revision 1" in catalog.stdout
    installed = directory / "profiles" / "installed.json"
    snapshot = installed.read_bytes()
    envelope_path = directory / "registry" / "demo.example.json"
    envelope = json.loads(envelope_path.read_text(encoding="utf-8"))
    envelope["signature"] = base64.b64encode(bytes(64)).decode("ascii")
    envelope_path.write_text(json.dumps(envelope), encoding="utf-8")
    rejected = subprocess.run(
        command + ["pull", "demo.example", "--registry", registry],
        capture_output=True, text=True, timeout=40,
    )
    assert rejected.returncode != 0 and not rejected.stdout
    assert installed.read_bytes() == snapshot
finally:
    server.shutdown()
    server.server_close()
    thread.join()

print("Local signed profile registry: pass")
PY
