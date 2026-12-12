# Reify documentation

Start with the [project README](../README.md) to build Reify, run a gateway,
mount a profile, and discover a live site. This index groups the detailed guides
by task. Existing guides keep their paths so published links remain usable.

## Install and use Reify

| Guide | Contents |
| --- | --- |
| [CLI](../crates/reify-cli/README.md) | Commands, configuration, agent installation, and troubleshooting |
| [Distribution](../DISTRIBUTION.md) | Release archives, containers, checksums, and platform requirements |
| [Native bindings](../bindings/README.md) | Build and use the Python and Node packages |
| [Python](../bindings/python/README.md) and [Node](../bindings/node/README.md) | Language-specific package instructions |
| [Examples](../examples/README.md) | Example conventions and available integrations |
| [Embedded profiles](../crates/reify-core/src/profiles/README.md) | Built-in service plans |
| [Community profiles](../COMMUNITY_PROFILES.md) | Signed profile publishing, trust, installation, and offline loading |
| [Chrome companion](../extension/README.md) and [credential bridge](../crates/reify-bridge/README.md) | Explicitly share browser credentials with a local gateway |
| [Glossary](../GLOSSARY.md) | Project terminology |

## API contracts and operating limits

| Guide | Contents |
| --- | --- |
| [MCP server](../crates/reify-server/README.md) | Initialization, routing, mounts, tool calls, and server configuration |
| [Tenant isolation](../TENANCY.md) | Scoped identities, credentials, caches, and multi-agent gateways |
| [Streaming](../STREAMING.md) | SSE and WebSocket discovery, subscriptions, cancellation, and protocol limits |
| [Workflows](../WORKFLOWS.md) | Typed dependencies, sequential execution, deadlines, and partial progress |
| [Hardening](../HARDENING.md) | Library error handling, bounded inputs, compatibility, and verification history |

## Architecture

Read the crate guides for implementation details and the design notes for
ownership, policy, and capacity decisions.

- [Core types and plans](../crates/reify-core/README.md)
- [Discovery and browser capture](../crates/reify-probe/README.md)
- [Tool and workflow synthesis](../crates/reify-synth/README.md)
- [Transport API](../crates/reify-transport/README.md) and [transport design](../TRANSPORT_DESIGN.md)
- [Server state and ownership](../STATE_DESIGN.md)

## Verify and measure

| Guide | Contents |
| --- | --- |
| [Contributing](../CONTRIBUTING.md) | Checkout setup, focused contributions, and required checks |
| [0.2.10 release verification](verification/release-0.2.10/README.md) | Integrated checks, installed clients, browser correctness, packaging and support limits |
| [Public benchmark](../BENCHMARKS.md) | Reproduction commands, fixture contracts, timing boundaries, and recorded runs |
| [Runtime measurement, December 11, 2026](performance/measured-runtime-2026-12-11.md) | 32,000 scored useful calls, zero errors; cached large-document gateway CPU 17.4% lower and pooled complete-call p50 12.0% lower |
| [December 2026 performance campaign](performance/README.md) | Integrated changes, rejected candidates, evidence, and unmeasured capabilities |
| [Performance evidence archive](performance/evidence/README.md) | Paired samples, frozen identities, verification receipts, and execution records |
| [Public-site evaluation](../SITE_EVALUATION.md) | Opt-in read-only task checks against live services |
| [Performance audit](../PERFORMANCE.md) | Earlier measurements and their scope and limitations |
| [Validation record](../VALIDATION.md) | Current release checks and dated workspace verification history |
| [Opt-in Chromium contracts](verification/browser-contracts.md) | Nine local browser correctness scenarios, exact test counts, evidence and cleanup limits |

Measurement reports describe specific revisions, binaries, fixtures, and hosts.
Read each report's scope and controls before comparing results. Historical test
counts and timings do not describe every later revision.

## Planning and research records

- [Starter issues](../GOOD_FIRST_ISSUES.md) contains proposed contributor tasks.
- [Evolution progress](../ROADMAP_PROGRESS.md) records an earlier implementation sequence.
- [Improvement brief](../RESEARCH_REIFY_IMPROVEMENTS.md) records earlier research and measurement context.

These records provide context. Use the API guides and source for current
behavior, and the performance campaign decisions for the latest campaign's
accepted and rejected candidates.

## Repository map

| Path | Purpose |
| --- | --- |
| [`crates/`](../crates/) | Rust engine, gateway, CLI, credential bridge, and telemetry |
| [`bindings/`](../bindings/) | Shared native adapter and Python and Node packages |
| [`extension/`](../extension/) | Chrome companion source and verification instructions |
| [`examples/`](../examples/) | Integration examples and local profile demonstrations |
| [`scripts/`](../scripts/) | Build, distribution, evaluation, and verification tools |
| [`tests/`](../tests/) and [`test-support/`](../test-support/) | Shared fixtures and repository-level verification support |
| [`packaging/`](../packaging/) | Release target definitions and package templates |
| [`.github/`](../.github/) | CI, release workflows, and contribution templates |
| [`docs/performance/`](performance/) | Published campaign decisions and machine-readable summaries |

Cargo writes generated build outputs to `target/`. Keep local captures,
credentials, and private experiment artifacts out of contributions.
