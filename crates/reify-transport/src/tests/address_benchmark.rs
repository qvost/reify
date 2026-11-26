//! Matched public-API fixture, copied unchanged to the pre-fix worktree.
use super::*;

#[tokio::test]
#[ignore = "manual dualstack benchmark; requires IPv6-first localhost and REIFY_BENCH_EXPECT_PROTOCOL=h2|h3"]
async fn benchmark_cold_address_selection() {
    let expected = match std::env::var("REIFY_BENCH_EXPECT_PROTOCOL").as_deref() {
        Ok("h2") => Version::HTTP_2,
        Ok("h3") => Version::HTTP_3,
        _ => panic!("set REIFY_BENCH_EXPECT_PROTOCOL=h2 for baseline or h3 for fixed code"),
    };
    let mut controls = 0;
    let mut h2 = 0;
    let mut h3 = 0;
    for (scope, trials) in [("healthy", 10), ("first_address_blackhole", 30)] {
        let mut latencies = Vec::new();
        let mut anonymous = 0;
        let mut protected = 0;
        for trial in 0..trials {
            let mut peer = Peer::new().await;
            let sink = if scope == "first_address_blackhole" {
                let resolved: Vec<_> =
                    tokio::net::lookup_host(("localhost", peer.url.port().unwrap()))
                        .await
                        .unwrap()
                        .collect();
                assert!(
                    resolved.first().unwrap().is_ipv6(),
                    "fixture requires IPv6-first localhost"
                );
                assert!(resolved.iter().any(std::net::SocketAddr::is_ipv4));
                let sink = UdpSocket::bind(resolved[0]).await.unwrap();
                peer.url.set_host(Some("localhost")).unwrap();
                Some(sink)
            } else {
                None
            };
            // Fresh peer/client and H2 advertisement control are outside timing.
            peer.seed().await;
            controls += 1;
            let policy = if trial % 2 == 0 {
                anonymous += 1;
                EarlyDataPolicy::Anonymous
            } else {
                protected += 1;
                EarlyDataPolicy::Disabled
            };
            let request = peer.client.get(peer.url.clone()).build().unwrap();
            let start = Instant::now();
            let response = peer
                .client
                .execute(request, Instant::now() + Duration::from_secs(3), policy)
                .await
                .unwrap();
            let protocol = response.version();
            assert_eq!(
                response.extensions().get::<Observation>().unwrap().early,
                EarlyData::NotAttempted
            );
            assert_eq!(response.status(), http::StatusCode::OK);
            assert_eq!(response.bytes().await.unwrap(), "ok");
            latencies.push(start.elapsed().as_micros());
            let selected = if scope == "healthy" {
                Version::HTTP_3
            } else {
                expected
            };
            assert_eq!(protocol, selected);
            if let Some(sink) = sink {
                assert!(
                    sink.try_recv_from(&mut [0; 2048]).is_ok(),
                    "first UDP route received actual traffic"
                );
            }
            let peer_h2 = peer.h2_calls.load(Ordering::Relaxed);
            let peer_h3 = peer.h3_calls.load(Ordering::Relaxed);
            assert_eq!(
                (peer_h2, peer_h3),
                if selected == Version::HTTP_3 {
                    (1, 1)
                } else {
                    (2, 0)
                }
            );
            h2 += peer_h2;
            h3 += peer_h3;
        }
        latencies.sort_unstable();
        println!(
            "scope={scope} timed_calls={trials} anonymous={anonymous} protected={protected} p50_us={} p95_us={} min_us={} max_us={} expected_blackhole_protocol={expected:?}",
            latencies[trials / 2],
            latencies[trials * 95 / 100],
            latencies[0],
            latencies[trials - 1]
        );
    }
    assert_eq!(controls, 40);
    assert_eq!(h2 + h3, 80);
    println!(
        "address_successes=80 timed_calls=40 control_calls=40 h2_calls={h2} h3_calls={h3} errors=0"
    );
}
