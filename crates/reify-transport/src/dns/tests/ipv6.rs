use super::*;

#[tokio::test]
async fn ipv6_url_selects_and_reuses_h3_with_no_dns_capacity() {
    let Some(mut peer) = Peer::ipv6(vec!["::1".into()]).await else {
        return;
    };
    peer.client = client_with(&peer.client, Arc::new(Resolver::new(0)));
    let expected = format!("[::1]:{}", peer.url.port().unwrap());
    let response = peer.call("/authority").await;
    assert_eq!(response.version(), http::Version::HTTP_2);
    assert_eq!(response.headers()["x-fixture-authority"], expected);
    assert_eq!(response.bytes().await.unwrap(), "ok");
    let response = peer.call("/authority").await;
    assert_eq!(response.version(), http::Version::HTTP_3);
    assert_eq!(response.headers()["x-fixture-authority"], expected);
    let identity = response
        .extensions()
        .get::<crate::Observation>()
        .unwrap()
        .quic_connection;
    assert!(identity.is_some());
    assert_eq!(response.bytes().await.unwrap(), "ok");
    let response = peer.call("/authority").await;
    assert_eq!(response.version(), http::Version::HTTP_3);
    assert_eq!(response.headers()["x-fixture-authority"], expected);
    let observed = response.extensions().get::<crate::Observation>().unwrap();
    assert_eq!(observed.quic_connection, identity);
    assert!(observed.reused_quic);
    assert_eq!(response.bytes().await.unwrap(), "ok");
    assert_eq!(peer.h2_calls.load(Ordering::SeqCst), 1);
    assert_eq!(peer.h3_calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn ipv6_wrong_ip_san_fails_closed_without_tcp_replay() {
    let Some(mut peer) = Peer::ipv6(vec!["::2".into()]).await else {
        return;
    };
    peer.client = client_with(&peer.client, Arc::new(Resolver::new(0)));
    let origin = peer.client.origin(&peer.url).unwrap();
    for native in [false, true] {
        if native {
            origin.state.lock().await.hint = Some(Instant::now() + Duration::from_secs(10));
        }
        let request = peer.client.get(peer.url.clone()).build().unwrap();
        assert!(matches!(
            peer.client
                .execute(
                    request,
                    Instant::now() + Duration::from_secs(2),
                    EarlyDataPolicy::Disabled
                )
                .await,
            Err(ReifyError::ExecutionError(_))
        ));
    }
    assert_eq!(
        peer.h2_connections.load(Ordering::SeqCst),
        1,
        "failed native TLS never falls back to another TCP connection"
    );
    assert!(
        peer.h3_connections.load(Ordering::SeqCst) > 0,
        "the IPv6 QUIC handshake actually reached the peer"
    );
    assert_eq!(peer.h2_calls.load(Ordering::SeqCst), 0);
    assert_eq!(peer.h3_calls.load(Ordering::SeqCst), 0);
    assert!(origin.state.lock().await.suppressed.is_none());
}

#[tokio::test]
async fn ipv6_origin_tickets_resume_with_accepted_anonymous_early_data() {
    let Some(mut peer) = Peer::ipv6(vec!["::1".into()]).await else {
        return;
    };
    peer.client = client_with(&peer.client, Arc::new(Resolver::new(0)));
    peer.seed().await;
    let response = peer.call("/").await;
    assert_eq!(response.version(), http::Version::HTTP_3);
    assert_eq!(response.bytes().await.unwrap(), "ok");
    peer.close_quic().await;
    let response = peer.call("/").await;
    let observation = response.extensions().get::<crate::Observation>().unwrap();
    assert_eq!(observation.early, crate::EarlyData::Accepted);
    assert!(!observation.reused_quic);
    assert_eq!(response.bytes().await.unwrap(), "ok");
    assert_eq!(peer.h2_calls.load(Ordering::SeqCst), 1);
    assert_eq!(peer.h3_calls.load(Ordering::SeqCst), 2);
    assert_eq!(peer.h3_connections.load(Ordering::SeqCst), 2);
}

#[tokio::test]
#[ignore = "manual current-only IPv6 identity benchmark; requires IPv6 loopback"]
async fn benchmark_ipv6_identity_paths() {
    let mut cold = Vec::new();
    let mut warm = Vec::new();
    let mut early = Vec::new();
    let mut h2_calls = 0;
    let mut h3_calls = 0;
    let mut accepted = 0;
    for _ in 0..10 {
        let mut peer = Peer::ipv6(vec!["::1".into()])
            .await
            .expect("IPv6 benchmark requires a working ::1 bind");
        peer.client = client_with(&peer.client, Arc::new(Resolver::new(0)));
        peer.seed().await;
        let expected = format!("[::1]:{}", peer.url.port().unwrap());
        let mut original = None;
        for stage in 0..3 {
            if stage == 2 {
                peer.close_quic().await;
            }
            let start = Instant::now();
            let response = peer.call("/authority").await;
            assert_eq!(response.version(), http::Version::HTTP_3);
            assert_eq!(response.status(), http::StatusCode::OK);
            assert_eq!(response.headers()["x-fixture-authority"], expected);
            let observation = *response.extensions().get::<crate::Observation>().unwrap();
            assert!(observation.quic_connection.is_some());
            match stage {
                0 => {
                    assert!(!observation.reused_quic);
                    original = observation.quic_connection;
                }
                1 => {
                    assert!(observation.reused_quic);
                    assert_eq!(observation.quic_connection, original);
                }
                2 => {
                    assert!(!observation.reused_quic);
                    assert_ne!(observation.quic_connection, original);
                }
                _ => unreachable!(),
            }
            assert_eq!(
                observation.early,
                if stage == 2 {
                    crate::EarlyData::Accepted
                } else {
                    crate::EarlyData::NotAttempted
                }
            );
            assert_eq!(response.bytes().await.unwrap(), "ok");
            let elapsed = start.elapsed().as_nanos();
            match stage {
                0 => cold.push(elapsed),
                1 => warm.push(elapsed),
                _ => {
                    early.push(elapsed);
                    accepted += 1;
                }
            }
        }
        assert_eq!(peer.h2_calls.load(Ordering::SeqCst), 1);
        assert_eq!(peer.h3_calls.load(Ordering::SeqCst), 3);
        assert_eq!(peer.h3_connections.load(Ordering::SeqCst), 2);
        h2_calls += peer.h2_calls.load(Ordering::SeqCst);
        h3_calls += peer.h3_calls.load(Ordering::SeqCst);
    }
    for (scope, mut values) in [
        ("ipv6_cold_h3", cold),
        ("ipv6_warm_h3", warm),
        ("ipv6_early_redial", early),
    ] {
        values.sort_unstable();
        assert_eq!(values.len(), 10);
        println!(
            "scope={scope} calls=10 p50_ns={} p95_ns={} min_ns={} max_ns={}",
            values[5], values[9], values[0], values[9]
        );
    }
    assert_eq!((h2_calls, h3_calls, accepted), (10, 30, 10));
    println!(
        "ipv6_successes=40 timed_calls=30 controls=10 h2_calls={h2_calls} h3_calls={h3_calls} early_accepted={accepted} dns_capacity=0 errors=0"
    );
}
