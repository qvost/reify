#!/usr/bin/env bash
# Signed publisher -> real registry pull -> offline mount; no public service needed.
set -euo pipefail
cd "$(dirname "$0")/.."
profile=()
directory=debug
case "${1:-}" in
  '') ;;
  --release) profile=(--release); directory=release ;;
  *) echo 'usage: scripts/verify-profiles.sh [--release]' >&2; exit 2 ;;
esac
command -v python3 >/dev/null
command -v openssl >/dev/null
cargo test --locked "${profile[@]}" -p reify-core --test profile_registry
cargo test --locked "${profile[@]}" -p reify-server --test community_profiles
cargo test --locked "${profile[@]}" -p reify-cli --test community_profiles
cargo test --locked "${profile[@]}" -p reify-cli --lib community_generations
cargo build --locked "${profile[@]}" -p reify-cli

temporary=$(mktemp -d "${TMPDIR:-/tmp}/reify-profile-publisher.XXXXXXXX")
trap 'rm -rf -- "$temporary"' EXIT
python3 - "$temporary" <<'PY'
import json, os, pathlib, sys, time
root = pathlib.Path(sys.argv[1])
(root / "seed").write_bytes(os.urandom(32))
os.chmod(root / "seed", 0o600)
now = int(time.time())
payload = {"version": 1, "domain": "demo.example", "revision": 1,
           "issued_at": now - 1, "expires_at": now + 3600,
           "name": "Publisher verification", "description": "Independent signature conformance.",
           "tools": [{"name": "list_items", "description": "List public items.",
                      "method": "GET", "endpoint": "https://api.demo.example/items",
                      "keywords": ["list"], "parameters": []}]}
(root / "payload.json").write_text(json.dumps(payload), encoding="utf-8")
PY
cargo run --locked --quiet "${profile[@]}" -p reify-core --example sign_profile -- \
  "$temporary/seed" publisher-check "$temporary/payload.json" "$temporary/demo.example.json" \
  > "$temporary/public.json"
cargo metadata --locked --no-deps --format-version 1 > "$temporary/metadata.json"
python3 - "$temporary" "$directory" <<'PY'
import base64, functools, http.server, json, os, pathlib, subprocess, sys, threading
root = pathlib.Path(sys.argv[1])
envelope_path = root / "demo.example.json"
envelope = json.loads(envelope_path.read_text())
public = json.loads((root / "public.json").read_text())
payload = base64.b64decode(envelope["payload"], validate=True)
message = b"reify:profile:v1\0" + public["key_id"].encode("ascii") + b"\0" + payload
(root / "message").write_bytes(message)
(root / "signature").write_bytes(base64.b64decode(envelope["signature"], validate=True))
# RFC 8410 SubjectPublicKeyInfo for id-Ed25519 followed by the raw public key.
(root / "public.der").write_bytes(bytes.fromhex("302a300506032b6570032100") + base64.b64decode(public["public_key"], validate=True))
subprocess.run(["openssl", "pkeyutl", "-verify", "-pubin", "-keyform", "DER", "-inkey", str(root / "public.der"),
                "-rawin", "-in", str(root / "message"), "-sigfile", str(root / "signature")], check=True)
public.update(domains=["demo.example"], origins=["https://api.demo.example"])
(root / "trust.json").write_text(json.dumps({"version": 1, "keys": [public]}))
class Registry(http.server.SimpleHTTPRequestHandler):
    def log_message(self, *_args):
        pass
server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), functools.partial(Registry, directory=str(root)))
thread = threading.Thread(target=server.serve_forever, daemon=True)
thread.start()
target = pathlib.Path(json.loads((root / "metadata.json").read_text())["target_directory"])
binary = target / sys.argv[2] / ("reify.exe" if os.name == "nt" else "reify")
command = [str(binary), "--color", "never", "--profile-dir", str(root / "store"), "--profile-trust", str(root / "trust.json")]
pull = ["pull", "demo.example", "--registry", f"http://127.0.0.1:{server.server_port}/"]
environment = os.environ.copy()
for name in ["REIFY_PROFILE_REGISTRY", "REIFY_PROFILE_DIR", "REIFY_PROFILE_TRUST", "REIFY_GATEWAY", "REIFY_BRIDGE_TOKEN"]:
    environment.pop(name, None)
try:
    result = subprocess.run(command + pull, env=environment, capture_output=True, text=True, timeout=40, check=True)
    assert json.loads(result.stdout)["changed"] is True
    state = root / "store" / "installed.json"
    installed = state.read_bytes()
    result = subprocess.run(command + pull, env=environment, capture_output=True, text=True, timeout=40, check=True)
    assert json.loads(result.stdout)["changed"] is False
    assert state.read_bytes() == installed
    envelope["signature"] = base64.b64encode(bytes(64)).decode("ascii")
    envelope_path.write_text(json.dumps(envelope))
    result = subprocess.run(command + pull, env=environment, capture_output=True, text=True, timeout=40)
    assert result.returncode != 0 and not result.stdout
    assert state.read_bytes() == installed
finally:
    server.shutdown()
    server.server_close()
    thread.join()
result = subprocess.run(command + ["profiles"], env=environment, capture_output=True, text=True, timeout=40, check=True)
assert "Publisher verification" in result.stdout and "community revision 1" in result.stdout
print("Publisher example, independent OpenSSL signature, real CLI pull, idempotence, tamper refusal and offline catalog: pass")
PY
