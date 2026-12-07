# Contribute to Reify

Start with a [starter issue](GOOD_FIRST_ISSUES.md), or open a focused bug report
or profile request. Small pull requests with a local reproduction are welcome.
Comment on an issue before starting so contributors can avoid duplicate work.

The [documentation index](docs/README.md) links the API contracts, design notes,
verification guides, and a [repository map](docs/README.md#repository-map).

## Prepare your checkout

Run commands from the repository root. Install Rust through rustup, a C compiler,
and a linker. `rust-toolchain.toml` selects Rust 1.99.1, Clippy, and rustfmt.
The profile demonstration also needs Python 3 and OpenSSL with Ed25519 support.

```sh
cargo fetch --locked
cargo build --locked -p reify-cli
./target/debug/reify --version
git switch -c feat/your-contribution
```

The build produces the `reify` executable. On Windows, use `reify.exe`.
Allow extra time for the first toolchain and dependency downloads.

## Try the signed-profile workflow in 10 minutes

With dependencies built, use this walkthrough to prepare a profile contribution.
Build and test durations depend on your machine.

1. Run the local publisher demonstration:

	```sh
	scripts/verify-profiles.sh
	```

	Use Bash, including Git Bash on Windows. The script creates a temporary seed,
	signs a profile, and checks the signature independently with OpenSSL. It runs
	a loopback registry, pulls through the real CLI, rejects a tampered signature,
	and lists the installed profile offline. The final line ends with `pass`.
	The script removes its temporary files and needs no service account or browser.

2. Pick one service and one read operation. Check its official API documentation.
	Record the exact website domain, API origin, required header names, and typed
	inputs. Start with primitive arguments supported by the
	[version-1 profile format](COMMUNITY_PROFILES.md#publisher-format).
	Subscription plans and arbitrary nested input schemas need a separate proposal.

3. Add your example under `examples/profiles/<service>/`. Include the unsigned
	payload or a generator, a redacted request/response fixture, and a README with
	the source API documentation and verification command. Generate current
	`issued_at` and `expires_at` values before signing. Validity is at most 90 days,
	and revisions increase for each domain. The
	[shared profile fixture](test-support/profile_registry.rs) shows test signing.

4. Add a case to the [registry tests](crates/reify-core/tests/profile_registry.rs)
	that loads your payload, signs it with a test key, and verifies its typed tools.
	Add a [server fixture](crates/reify-server/tests/community_profiles.rs) that
	executes the plan against a loopback mock. Cover parameter encoding, missing
	credentials, and a rejected origin. Use the existing signature, expiry, and
	rollback tests rather than duplicating them.

	```sh
	cargo test --locked -p reify-core --test profile_registry
	cargo test --locked -p reify-server --test community_profiles
	scripts/verify-profiles.sh
	```

5. For a publisher trial, follow the
	[signing commands](COMMUNITY_PROFILES.md#publisher-format) with a private seed
	outside the repository. Configure a local trust file for exact domains and API
	origins, then pull from your own registry. Restart the gateway after installation.
	There is no default hosted registry or production signing key.

Keep seed files, tokens, cookies, and credential values out of contributions.
Use `required_auth_keys` for header names. Profile v1 has no configurable header
values. Resolve required headers through the existing execution credential path,
or propose a format change separately. A signature authenticates the publisher;
the consumer still approves the domain and API origins.

Examples are reviewable source material. Adding a directory does not install a
profile, change the embedded catalog, or authorize a signing key.

## Add a framework example

Use `examples/langgraph/<task>/`, `examples/crewai/<task>/`, or
`examples/vercel-ai-sdk/<task>/`. The [example conventions](examples/README.md)
define the contents. Keep each example focused on one completed task.

1. Pin the framework and client dependencies in a manifest and lockfile.
	Use local build instructions when you use the
	[Python or Node bindings](bindings/README.md). Those packages are not published.
2. Choose either the gateway or the native bindings. For gateway clients, follow
	the [MCP routing contract](crates/reify-server/README.md#stateless-routing).
	Send revision `2026-07-28` and method metadata on each request. Include the
	tool-name header on calls. Carry the bootstrap mount into subsequent requests.
	Check SDK compatibility explicitly and document any adapter the example needs.
3. Add a deterministic test with a loopback fixture and a fake model when needed.
	Assert a typed tool call, its result, and an error case. Keep live model calls
	optional. No model API key, paid account, or public API is needed for the test.
4. Document setup, the exact run and test commands, expected output, and cleanup.
	Read credentials from environment variables. Use server-side credentials for
	web examples and preserve [tenant boundaries](TENANCY.md) in shared gateways.
5. Link the new example from the [examples index](examples/README.md).

## Run the checks before opening a pull request

Run these workspace checks for every contribution, including documentation:

```sh
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all -- --check
python3 scripts/test_panic_guards.py
python3 scripts/test_dist.py
python3 scripts/test_eval_sites.py
git diff --check
```

Tests use loopback HTTP, TLS, and QUIC fixtures. Browser and performance tests
marked ignored require separate opt-in runs. Never claim those tests ran as part
of the default suite. For profile changes, also run `scripts/verify-profiles.sh`.
For binding changes, run `scripts/verify-bindings.sh`; Cargo alone does not test
the installed language packages. Run each changed example's documented test too.
For extension changes, run the mocked and real Chrome checks in the
[extension guide](extension/README.md#verify). The
[public-site evaluator](SITE_EVALUATION.md) is a separate opt-in diagnostic;
its offline fixture tests do not make public requests.

Use `ReifyError` for library failures. Do not add `unwrap`, `expect`, or panic
paths to production library code. Preserve credential redaction, tenant isolation,
bounded input handling, and the existing no-replay policy for mutations.

## Submit a focused pull request

Explain the behavior you changed and the local evidence. Include the commands
you ran and their results in the pull request template. Use a Conventional Commit
subject, such as `feat(profiles): add a service read plan` or
`docs(examples): explain local setup`. Keep generated binaries and private captures
out of Git. Submit your work under the repository's existing MIT or Apache-2.0
license.
