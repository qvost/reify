//! Matched public-client fixture; the baseline receives this file unchanged.
use super::*;

fn report(scope: &str, mut values: Vec<u128>) {
    values.sort_unstable();
    assert_eq!(values.len(), 20);
    println!(
        "scope={scope} calls=20 p50_ns={} p95_ns={} min_ns={} max_ns={}",
        values[10], values[18], values[0], values[19]
    );
}
#[tokio::test]
#[ignore = "manual matched DNS-path benchmark; localhost must resolve on this host"]
async fn benchmark_hostname_resolution_paths() {
    let mut h2_calls = 0;
    let mut h3_calls = 0;
    for scope in ["tcp_hostname", "tcp_literal", "quic_hostname"] {
        let mut cold = Vec::new();
        let mut warm = Vec::new();
        for _ in 0..20 {
            let mut peer = Peer::new().await;
            if scope != "tcp_literal" {
                peer.url.set_host(Some("localhost")).unwrap();
            }
            if scope == "quic_hostname" {
                peer.seed().await;
            } else {
                peer.advertise.store(false, Ordering::SeqCst);
            }
            let repetitions = if scope == "quic_hostname" { 1 } else { 2 };
            for index in 0..repetitions {
                let request = peer.client.get(peer.url.clone()).build().unwrap();
                let start = Instant::now();
                let response = peer
                    .client
                    .execute(
                        request,
                        Instant::now() + Duration::from_secs(3),
                        EarlyDataPolicy::Disabled,
                    )
                    .await
                    .unwrap();
                let expected = if scope == "quic_hostname" {
                    Version::HTTP_3
                } else {
                    Version::HTTP_2
                };
                assert_eq!(response.version(), expected);
                assert_eq!(response.status(), http::StatusCode::OK);
                assert_eq!(
                    response.extensions().get::<Observation>().unwrap().early,
                    EarlyData::NotAttempted
                );
                assert_eq!(response.bytes().await.unwrap(), "ok");
                let elapsed = start.elapsed().as_nanos();
                if index == 0 {
                    cold.push(elapsed);
                } else {
                    warm.push(elapsed);
                }
            }
            let h2 = peer.h2_calls.load(Ordering::SeqCst);
            let h3 = peer.h3_calls.load(Ordering::SeqCst);
            assert_eq!(
                (h2, h3),
                if scope == "quic_hostname" {
                    (1, 1)
                } else {
                    (2, 0)
                }
            );
            h2_calls += h2;
            h3_calls += h3;
        }
        report(&format!("{scope}_cold"), cold);
        if !warm.is_empty() {
            report(&format!("{scope}_warm"), warm);
        }
    }
    assert_eq!((h2_calls, h3_calls), (100, 20));
    println!(
        "dns_path_successes=120 timed_calls=100 controls=20 h2_calls={h2_calls} h3_calls={h3_calls} errors=0"
    );
}
