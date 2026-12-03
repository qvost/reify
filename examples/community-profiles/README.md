# Local community profile registry

This example creates a short-lived Ed25519 signing key, signs a valid profile,
serves it from a loopback HTTP registry, and installs it with the real Reify CLI.
The trust file grants the key access only to `demo.example` and
`https://api.demo.example`.

## Install

No package or service installation is required. The script uses the repository's
pinned Rust toolchain, Cargo, Python 3, and OpenSSL already available on the
machine. It sets no environment variables.

## Run and test

From the repository root, run the deterministic local test:

```sh
examples/community-profiles/run.sh
```

The script needs the pinned Rust toolchain, Cargo, Python 3, and OpenSSL with
Ed25519 support. It uses no environment variables, hosted service, or external
API. The final line is:

```text
Local signed profile registry: pass
```

The signing seed, registry, trust file, and installed profile live in a temporary
directory. The script removes that directory on exit. It does not write keys or
generated profile files into the repository. See
[`COMMUNITY_PROFILES.md`](../../COMMUNITY_PROFILES.md) for the profile schema,
trust rules, expiry, and rollback behavior.
