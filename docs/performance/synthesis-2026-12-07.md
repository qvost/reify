# Workflow synthesis leaf reuse

Retain the lazy per-response leaf cache inside one dependency calculation. It avoids walking, cloning and parsing each prior response again for every next-request field. Origin/body checks, first error position, matcher order and binding order stay intact. The cache ends with the dependency calculation.

Five alternating AB/BA pairs passed all output oracles. Each process collected 30 samples for six cases in each scope, totaling 3,600 rows. The clean release executables used the same Rust 1.99.1 toolchain and profile. Only the dependency implementation differed.

| Case | Synthesis baseline/candidate median, ms | Local first-use baseline/candidate median, ms |
| --- | ---: | ---: |
| two-small | 0.188 / 0.176 | 0.282 / 0.271 |
| two-wide | 1.570 / 0.701 | 1.819 / 0.934 |
| three-medium | 6.565 / 2.601 | 7.010 / 3.011 |
| five-large | 492.122 / 142.745 | 495.292 / 146.435 |
| no-fields | 0.242 / 0.232 | 0.593 / 0.581 |
| unrelated-origin | 0.166 / 0.167 | 0.542 / 0.541 |

These are medians of five process medians. All five candidate pairs were lower for two-wide, three-medium and five-large in both scopes, with nonoverlapping process-median ranges. Small and control cases had mixed directions. The companion JSON retains every paired median and delta.

The independent oracle checks ordered tools, schemas, provenance and compiled plans, then fresh prepared request/body/response/final output. First use includes synchronous synthesis, preparation and local fixture-provider validation and serialization. It excludes HTTP, MCP, browser work and gateway admission.

The allocation diagnostic is separate from timing. For five-large synthesis, cumulative requested bytes fell from 1,103,670,596 to 415,118,196, while peak incremental live requested bytes increased from 1,431,282 to 4,860,524. Retaining leaf vectors longer is an accepted temporary-memory tradeoff for the measured latency reduction. The enclosing local-first-use peak increase was 5,623,261 bytes for both arms. All product-drop live deltas were zero. These are allocator requested sizes, not RSS.

Five differential unit tests cover traversal counts, ambiguous matches, numeric/string values, bounds, escaped names and exact compiled schema/provenance. Root integration passed all five new differential tests, 25 realworld tests and eight workflow tests. Root Clippy with warnings denied, scoped rustfmt and diff whitespace checks passed. The first root compile failed because the new test directory had not copied; that integration setup error was corrected before the passing run.

The initial build process exited before recording its fourth Cargo result. That exit remains unknown. A separate recovery command exited zero and preserved all four executable hashes. Acceptance, diagnosis and timing bind those published artifacts; the failure was not rewritten.

Evidence: `/home/qvost/.cache/reify-builds/synth-leafreuse-20261207-timing01`, accepted manifest `4752bab1c86c9613c3b5b36f1c61c48121a052e2f94328ee49fc09808cade9f9`, timing contract `704dfa040ee458b2aaf6876347c1311e5bdb1839c89ea75a8099f2a3b7c03a76`. Full paired results and identities are in [the companion JSON](synthesis-2026-12-07.json).
