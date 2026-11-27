## What changes?

Describe the problem, the resulting behavior, and any related issue.

## How did you verify it?

List exact commands and results. For a skipped check, explain why. Include the
local fixture or reproduction. Keep credentials and private diagnostics out.

```text
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all -- --check
```

## Review checklist

- [ ] The change has a focused scope and the relevant documentation is current.
- [ ] I ran the required checks in CONTRIBUTING.md and recorded their results.
- [ ] New behavior has a deterministic local test, or this change is documentation only.
- [ ] Production library failures use ReifyError without new unwrap, expect, or panic paths.
- [ ] Fixtures, logs, profiles, and examples contain no secrets or private data.

For profiles, record `scripts/verify-profiles.sh`, exact domain and API-origin
scopes, required header names, and the upstream documentation you checked.
For bindings, record `scripts/verify-bindings.sh`. For framework examples, record
the pinned versions and the example's local test command.
