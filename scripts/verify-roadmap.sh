#!/usr/bin/env bash
# Reproduce correctness gates and the separately scoped roadmap benchmarks.
set -euo pipefail
cd "$(dirname "$0")/.."
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo test -p reify-transport --lib --release
cargo test -p reify-server --lib --release mount_token::tests
cargo test -p reify-server --lib --release admission::tests
cargo test -p reify-server --lib --release store::tests
cargo test -p reify-server --lib --release server::tests
cargo test -p reify-server --lib --release healing::
cargo test -p reify-server --lib --release healing::authority::tests::benchmark_authority_churn_at_capacity -- --ignored --exact --nocapture
cargo test -p reify-server --lib --release healing::tests::observations::benchmark_observation_queue_rotation -- --ignored --exact --nocapture
cargo test -p reify-server --release --test mount_identity
cargo test -p reify-server --release --test compilation_admission
cargo test -p reify-server --release --test store_capacity
cargo test -p reify-server --release --test publication_freshness
cargo test --release -p reify-probe --lib --test probe --test process_admission --test action --test deep_crawl
cargo test -p reify-server --release --test publication_freshness benchmark_expired_mount_rejection -- --ignored --exact --nocapture
cargo test -p reify-server --release --test store_capacity benchmark_full_store_replacement -- --ignored --exact --nocapture
cargo test -p reify-server --release --test compilation_admission benchmark_warm_bootstrap_under_cold_saturation -- --ignored --exact --nocapture
cargo run --release -p reify-server --example mount_churn -- 100000
cargo test -p reify-transport --lib --release tests::benchmark_transport_pool_and_resumption -- --ignored --exact --nocapture
cargo test -p reify-transport --lib --release tests::dns_benchmark::benchmark_hostname_resolution_paths -- --ignored --exact --nocapture
cargo test -p reify-transport --lib --release dns::tests::benchmark_physical_dns_admission -- --ignored --exact --nocapture
cargo run --release -p reify-transport --example tcp_establishment
# Requires a working IPv6 loopback interface.
cargo test -p reify-transport --lib --release dns::tests::ipv6::benchmark_ipv6_identity_paths -- --ignored --exact --nocapture
# Requires IPv6-first localhost and an IPv6 loopback interface.
REIFY_BENCH_EXPECT_PROTOCOL=h3 cargo test -p reify-transport --lib --release tests::address_benchmark::benchmark_cold_address_selection -- --ignored --exact --nocapture
cargo test -p reify-server --lib --release response_cache::tests::benchmark_warm_lookup -- --ignored --nocapture
cargo test -p reify-core --lib --release domain::body::tests::benchmark_form_encoding -- --ignored --nocapture
cargo test -p reify-probe --release --test deep_crawl crawls_four_sections_in_parallel_and_follows_one_more_level -- --exact --nocapture
cargo test -p reify-probe --lib --release process::admission::tests::benchmark_process_reservations -- --ignored --exact --nocapture
# Requires installed Chromium; set REIFY_CHROMIUM_PATH to select an executable.
cargo test -p reify-probe --lib --release process::tests::unix::benchmark_real_chromium_cleanup -- --ignored --exact --nocapture
cargo test -p reify-server --release --test exports benchmark_prepared_export_lists -- --ignored --exact --nocapture
cargo test -p reify-server --release --lib resilience::tests::benchmark_origin_admission -- --ignored --exact --nocapture
cargo test -p reify-server --release --test resilience benchmark_rate_enforcement -- --ignored --exact --nocapture
