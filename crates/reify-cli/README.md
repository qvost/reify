# reify CLI

Build/install the developer binary:

```sh
cargo build --locked --release -p reify-cli
cargo install --locked --path crates/reify-cli
reify --help
```

The workspace pins Rust 1.99.1. See the [distribution guide](../../DISTRIBUTION.md)
for release archives, checksums, the Homebrew template, and the scratch container.

## Public reproducible benchmark

```sh
reify bench
reify bench --iterations 5 --warm-calls 20 --format json
reify --chromium /path/to/chromium bench --output-dir /tmp/reify-bench-run
```

`bench` measures a versioned local fixture using real production HTTP MCP mounts
and tool calls, compared with real Chromium form submission and DOM reads. It
reports cold/warm latency, exact tokenizer counts, balanced held-out input-schema
accuracy, raw samples, and checked upstream work. Default warm pacing is 100ms
outside timing; use `--pace-ms 0` to include production admission queueing.
`--timeout` bounds each operation. Profiles are bypassed and companion credentials
must be unset. Missing Chromium and failed samples exit nonzero without a
successful report. `--output-dir` creates a new directory with both `report.json`
and `report.md` from the same measurement; its parent must exist. Run release
builds for measurements. The [benchmark guide](../../BENCHMARKS.md) defines each
baseline, timing boundary, schema corpus, and scope limitation.

The separate [December 11 runtime measurement](../../docs/performance/measured-runtime-2026-12-11.md)
compares frozen current baseline and formatting builds, both v0.2.9. Five pairs
completed 32,000 useful calls with zero errors. On cached large documents,
median gateway CPU fell from 0.345 to 0.285 ms/call, 17.4% lower, and pooled
complete-call p50 fell from 0.625 to 0.550 ms, 12.0% lower. The report separates
12,000 mixed calls, 20,000 cached JSON/SSE calls and a further 2,000 paced
control calls. No general mixed-throughput or production speedup was demonstrated.

## Connect an AI agent

```sh
reify install --dry-run
reify install
reify serve --port 8080
```

`install` discovers Cursor, Claude Code, Claude Desktop, Codex, Windsurf, and OpenCode from existing
configuration files, agent directories, or executables on PATH. It configures
detected agents globally by default. Select `--agent cursor|claude|claude-desktop|codex|windsurf|opencode`
to create a configuration even when discovery finds no installation.

| Agent | Global configuration | Workspace configuration (`--local`) |
| --- | --- | --- |
| Cursor | `~/.cursor/mcp.json`, or an existing XDG `Cursor` configuration directory | `.cursor/mcp.json` |
| Claude Code | `~/.claude.json`, or existing `~/.claude/config.json` | `.mcp.json` |
| Codex | `$CODEX_HOME/config.toml`, defaulting to `~/.codex/config.toml` | `.codex/config.toml` in a trusted project |
| Claude Desktop | Existing platform configuration, or `~/Library/Application Support/Claude/claude_desktop_config.json` on macOS, `%APPDATA%/Claude/claude_desktop_config.json` on Windows, `$XDG_CONFIG_HOME/Claude/claude_desktop_config.json` on Linux | User scope only |
| Windsurf | `~/.codeium/windsurf/mcp_config.json` | User scope only |
| OpenCode v2 | `$XDG_CONFIG_HOME/opencode/opencode.json` (defaults to `~/.config/opencode/opencode.json`) | `opencode.json` |

```sh
reify install --agent claude --port 8081
reify install --agent cursor --local
reify install --agent codex --local --dry-run
reify install --agent codex --local
codex mcp get reify
reify install --agent opencode --global=false --dry-run
reify install --uninstall
```

The command updates only the `reify` server entry, preserves other servers and
settings, and writes changed JSON or TOML through a temporary sibling file followed by
an atomic rename. Existing permissions and config-file symlinks are preserved.
Reify parses all target configs before any edit. Invalid syntax or an incompatible
server-container type stops the operation. Repeated installs skip unchanged
files. Uninstall preserves empty server maps and creates no missing files.
`--dry-run` prints the planned Reify entry without writing files or directories.
The gateway runs separately with `reify serve`; installation prints its startup
command and endpoint.

`--mount-token <token>` adds the explicit `Reify-Mount` header for a compiled
target. Obtain the token from the running gateway's mount result or direct-mount
summary. Tokens route within that server instance and expire when it exits.
`--bearer-token <token>` supplies gateway authentication when tenant tokens are
configured. Dry runs redact both values. An ordinary unscoped configuration
lists `reify` and `reify_call`. Call `reify` with a URL, then call `reify_call`
with `{ "mount": "<returned token>", "tool": "<returned name>", "arguments": {} }`.
Populate nested arguments from that returned tool's `inputSchema`. No mount
header or post-bootstrap configuration change is needed. The generic dispatcher
validates the selected schema at runtime; it does not give the client a separate
statically typed definition for every compiled operation. `--mount-token` is an
advanced option for listing and calling those definitions directly.

For [Codex](https://developers.openai.com/codex/mcp/), Reify sets the URL under
`[mcp_servers.reify]` and leaves project trust and tool approvals unchanged.
Codex ignores project configuration until you trust the project. Use
`--global` to configure the gateway across projects. To change the endpoint,
uninstall with the original host, port and scope first. Reify stops if it finds
a different URL, a command-based server or custom authentication settings.

If you pass `--bearer-token` or set `REIFY_GATEWAY_TOKEN`, Reify writes only
`bearer_token_env_var = "REIFY_GATEWAY_TOKEN"` for Codex. Export the token in
the environment that starts Codex. The optional `--mount-token` value goes into
`http_headers` on disk. Keep mounted configurations out of version control.

The Windsurf entry uses `mcpServers.reify.serverUrl` in its legacy user
configuration. `--local` is rejected because that path is not a workspace
configuration. The installer does not configure renamed Devin installations.

## Compile and mount

```sh
reify https://example.com 'search flights'
reify --chromium /path/to/chromium --timeout 30 https://example.com search flights
```

The default mode reserves `127.0.0.1:8080`, resolves the canonical BLAKE3 domain/goal
key through the server's shared `ServerStore`. A cache miss first checks the
embedded profile catalog, then verified installed community profiles, then falls
back to live capture/synthesis. It stays in
the foreground serving `/mcp` until Ctrl+C or SIGTERM.
It does not fork an unmanaged server process or silently edit client config files.
Chromium is discovered through `REIFY_CHROMIUM_PATH`, Playwright's cache, or PATH.
Global options can precede the URL or follow its goal. Words such as `serve`
that also name subcommands remain goal words after a root URL. Use `--` to keep
following option names in the goal. `--fresh` (alias `--no-profile`) forces live
discovery.

Managed Chromium requests its normal platform sandbox by default. The same
policy applies to discovery, search rendering, and both sides of every native
benchmark suite. Use a supported Chromium executable as a non-root user, with
the runtime permissions its sandbox requires. A restricted container or host
can reject startup. Reify reports the failure and does not retry with sandboxing
disabled or select a different executable.

`--chromium-sandbox enabled|disabled` overrides
`REIFY_CHROMIUM_SANDBOX=enabled|disabled`. An explicit `enabled` option overrides
a disabling environment value. Disabling the sandbox reduces isolation when
processing website content. Use it only as a deliberate deployment exception:

```sh
reify --chromium /path/to/chromium --chromium-sandbox enabled probe https://example.com
reify --chromium-sandbox disabled serve
```

Sandbox configuration belongs to the local operator and is unavailable through
MCP tool arguments. Benchmark reports record the requested mode. That value and
`doctor`'s browser-version check do not attest which sandbox protections the
operating system actually applies.

```sh
reify profiles
reify https://news.ycombinator.com 'search stories'
reify --fresh https://news.ycombinator.com 'search stories'
reify serve --no-profile
```

The 25 embedded profiles provide 40 read operations, including Hacker News, GitHub,
Linear, DummyJSON, Wikipedia, Open-Meteo, Reddit, and Stripe. Matching goals select the
relevant tools. Profile mounts require no browser or network discovery; private
API calls still require credentials for the actual API origin. `reify probe`
always captures live traffic. Remote `reify call --fresh --gateway …` sends
`fresh: true` to the bootstrap tool, bypassing an existing cached generation.

The profile-match timing is measured separately from one-time process/catalog
initialization and socket binding. The [profile guide](../reify-core/src/profiles/README.md)
documents endpoint sources, matching, credentials, and a reproducible benchmark.

Install additional authenticated plans with `reify pull <domain> --registry
<HTTPS-directory-URL>`. Configure a local domain/origin-scoped Ed25519 trust file
through `--profile-trust` / `REIFY_PROFILE_TRUST`; `--profile-dir` /
`REIFY_PROFILE_DIR` selects persistent storage. Profiles are verified offline on
startup and listed with their revision, signing key and expiry. Restart a gateway
or watch process after an installation or policy change. See the
[community profile guide](../../COMMUNITY_PROFILES.md) for the complete trust,
publisher, rollback and refresh contract. No public registry or production key
is assumed. `--fresh` bypasses both profile sources and their local storage.

The summary displays measured profile-match or capture/synthesis times, retained API-frame counts,
tool names/descriptions and input types, the endpoint, cache key, and mount token.
No static-noise counts or sub-two-second guarantees are fabricated. Static-document
probes include a `site_type` and semantic read, link, and contact tools. Cold capture
latency depends on Chromium startup and the target page. The initial trusted mount
in URL mode and local `call` uses `--timeout`, including synthesis and publication.
It can exceed the HTTP bootstrap's separate 45-second cap. Remote calls use
`--timeout` for each HTTP exchange, so bootstrap and execution have separate budgets.

The printed Claude Code `.mcp.json`, Cursor `.cursor/mcp.json`, Codex
`.codex/config.toml` and OpenCode v2 `opencode.json` configurations carry
`Reify-Mount` in request headers so clients
immediately discover the warmed tools. Every HTTP request remains independently
scoped; no connection session is created. OpenCode's snippet explicitly selects
protocol `2026-07-28`. Both `reify` and `reify_call` remain listed before the
compiled tools.

Configuration shapes follow the primary [Claude Code](https://code.claude.com/docs/en/mcp),
[Cursor](https://cursor.com/docs/mcp), and [OpenCode](https://opencode.ai/docs/mcp-servers/)
documentation. The gateway accepts revisions `2026-07-28`, `2025-11-25`,
`2025-06-18`, and `2025-03-26`. Older revisions can omit the method, name, and
body-version mirrors required by `2026-07-28`. Mount
headers are private routing capabilities for one server instance, not a replacement
for host authentication or a persistent credential store.

After building, run the local protocol and installed-client checks from the
repository root:

```sh
python3 scripts/verify_clients.py --binary ./target/debug/reify
python3 scripts/verify_clients.py --binary ./target/debug/reify --installed-clients \
	--output /tmp/reify-client-check.json
python3 scripts/verify_clients.py --binary ./target/debug/reify --client claude \
	--output /tmp/reify-claude-check.json
```

The raw check uses a disposable gateway and document fixture. It preserves the
advanced header lifecycle and also makes a useful `reify_call` without routing
headers. `--installed-clients` exercises available Claude Code, OpenCode and Codex
with temporary configuration. `--client claude`, `--client opencode` and
`--client codex` select individual runtimes. Each client bootstraps through
`reify`, reads the returned token and schema, calls `reify_call`, and receives
a controlled error for a missing operation. The verifier requires the useful
document marker in the client result, caps tool-driving model requests at four,
bounds output, and retains a redacted transition trace.

Claude Code, OpenCode and Codex use installer-generated unmounted configuration.
OpenCode's verified native tool path requires `mcp.servers.reify.codemode = false`;
its default Code Mode remains unverified. The Codex check reads the gateway URL
from a temporary `$CODEX_HOME/config.toml` and approves only the two Reify tools
for the test session. The local model fixtures need no
provider account. Exit status 2 records an unavailable or unverified requested
client. The [versioned client matrix](../../docs/verification/release-0.2.10/clients.md)
records tested versions and limitations. Cursor, Windsurf and Claude Desktop
runtime compatibility remains unverified.

## Gateway, probe, and call

```sh
reify serve
reify serve --warm-browser=false
reify serve --host 127.0.0.1 --port 8081
reify --color never probe https://example.com > capture.json
reify call https://example.com search_flights '{"q":"KTM"}'
reify call https://example.com search_flights '{"q":"KTM"}' --goal 'search flights' \
  --gateway http://127.0.0.1:8080/mcp
```

`serve` binds the requested hostname/IP and port, prints the actual endpoint
(including ephemeral port 0), and exposes both stable built-ins. Browser pooling
is enabled by default. `--warm-browser=false` disables it. The pool keeps one
Chromium process available between probes, recycling it after 100
browser-backed probes or 60 seconds idle. Each probe still receives a fresh
incognito context. The pool runs browser-backed probes one at a time. `probe`
runs the real headless capture and writes one pretty JSON document containing frames,
final URL, title, and duration. The standalone `AuthContext` is omitted; raw frame
headers and bodies remain visible for diagnostics and may contain credentials.
No server starts for `probe`.

`call` validates a JSON **object** at the command boundary, resolves the target's
compiled tools, invokes the exact named plan, and prints its result as JSON. Tool
errors are still printed as structured JSON and return exit code 1. HTTP mutation
calls are never retried automatically. Missing tool names report the available
names instead of guessing an endpoint.

Caches live in a running process and are not serialized to disk with credentials.
An independent `call` without `--gateway` has a fresh local cache; it may need a
browser capture. Supply `--gateway` (or `REIFY_GATEWAY`) to reuse an existing
server's cache. Supply the same `--goal` as a prior task-scoped compilation to
resolve that cache key. Remote calls use proper MCP routing/version metadata,
bootstrap a mount through `reify`, then carry its opaque token on invocation.

## Watch and diagnose

```sh
reify watch https://example.com --goal 'read page' --once
reify watch https://example.com --interval 60
reify doctor --json
reify --chromium /path/to/chrome --port 8081 doctor
```

`watch` compiles a baseline, refreshes it, and checks target and endpoint health.
The interval defaults to 60 seconds and accepts 5 to 86,400 seconds. `--once`
performs the first refresh and health check, then exits. Refresh failures, schema
mismatches and failed health checks exit 1. Verified healthy or healed generations
exit 0. Continuous watch keeps running after failed checks. `--webhook URL` posts
a schema-drift alert after verified healing; webhook failures are reported without
ending continuous watch. The capture budget follows `--timeout`; health and
webhook HTTP requests have separate two-second budgets.

`doctor` checks Chromium availability/version, optional profile storage, trust and
tenant configuration, the selected gateway port, and configured bridge health.
It starts only a bounded browser `--version` probe and does not change storage or
start a gateway. Missing Chromium or invalid required configuration exits 1.
Warnings, including an occupied gateway port or absent optional storage, exit 0.
`--json` prints the report for automation. A successful version probe does not
verify Chromium sandbox startup or a usable live discovery target.

## Development bridge

```sh
export REIFY_BRIDGE_TOKEN='a-long-random-local-development-token'
reify bridge --port 9099 --session-file ./sessions.json
```

The bridge binds IPv4 loopback and forwards through the local Reqwest client.
The session file is optional, limited to 1 MiB, and maps exact domain names to
explicit `AuthContext` bundles. For example:

```json
{
  "api.example.com": {
    "cookies": {},
    "authorization_header": "Bearer developer-configured-token",
    "csrf_tokens": {},
    "custom_headers": {},
    "expires_at": null
  }
}
```

The token can also be supplied with `--token`; environment configuration avoids
shell-history exposure. Neither startup nor `/health` prints the token or session
credentials. The bridge binary never reads Chromium profiles, keychains, or
browser state; the optional Chrome companion shares cookies only after a click.
See the [bridge guide](../reify-bridge/README.md)
for the typed `/forward` API, header precedence, and response envelope.

For authenticated browser tabs, load the [Chrome companion](../../extension/README.md),
connect it with the bridge token, and click **Bridge Current Tab**. Start
`reify serve` in another terminal with the same `REIFY_BRIDGE_TOKEN`; the gateway
then uses live shared credentials for probing and tool calls. Both processes are
needed. The companion guide covers expiry and revocation.

## Terminal and lifecycle behavior

`--color auto|always|never` honors TTY detection and `NO_COLOR` in auto mode.
The `colored` crate handles styles. Progress appears on **stderr**, only on a real
terminal and outside CI; it is cleared on success, failure, and cancellation.
`probe` and `call` stdout contain only JSON, suitable for piping. Broken stdout
pipes exit successfully. Untrusted tool text has terminal control characters and
bidirectional overrides removed before human-facing rendering.

`tracing-subscriber` sends logs to stderr with `RUST_LOG` filtering (default warn).
Argument errors use Clap's usage/error rendering and exit 2; runtime/tool errors
exit 1; interrupted short operations exit 130. Server shutdown handles Ctrl+C and
Unix SIGTERM, starts graceful draining, and caps drain time at five seconds. The
binary then shuts down remaining runtime tasks and waits up to two seconds for
independent Chromium reapers, so cancellation cannot simply abandon their
SIGTERM/SIGKILL/profile-cleanup work at process exit.

## Verification

Tests cover subcommands/defaults/options, URL and JSON-object validation, goal words
that match command names, clean subprocess errors, configuration/header output,
terminal sanitization, cancellation signaling, and browser profile cleanup before
binary exit. The bridge has separate in-process HTTP tests requiring no TCP socket.

```sh
cargo test -p reify-cli -p reify-bridge
cargo test --workspace
```

For nine exact local Chromium scenarios and opt-in CI instructions, see
[browser correctness checks](../../docs/verification/browser-contracts.md).

The complete suite also requires permission to bind loopback sockets and fetch
new Cargo dependencies. See [workspace verification notes](../../VALIDATION.md)
for the current environment's results and limitations.
