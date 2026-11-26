use super::*;
use crate::{EarlyData, EarlyDataPolicy, native, tests::Peer};
use http_body_util::BodyExt;
use std::sync::atomic::Ordering;
use tokio::{net::UdpSocket, sync::Barrier};

fn flight<'a>(
    peer: &'a Peer,
    endpoints: &'a Endpoints,
    vault: Arc<Vault>,
    addresses: impl IntoIterator<Item = SocketAddr>,
    deadline: Instant,
) -> Flight<'a> {
    Flight::resolved(
        endpoints,
        &peer.client.0.config.network.tls,
        vault,
        "127.0.0.1",
        Addresses::new(addresses, endpoints),
        deadline,
    )
    .unwrap()
}
fn address(peer: &Peer) -> SocketAddr {
    ([127, 0, 0, 1], peer.url.port().unwrap()).into()
}
async fn idle(endpoints: &Endpoints) {
    timeout_at(Instant::now() + Duration::from_secs(5), async {
        if let Some(endpoint) = &endpoints.v4 {
            endpoint.wait_idle().await;
        }
        if let Some(endpoint) = &endpoints.v6 {
            endpoint.wait_idle().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(endpoints.count(), 0);
}
async fn body(sent: native::Sent, request: &reqwest::Request) {
    let (response, _) = native::response(sent.body, request, sent.session, sent.early)
        .await
        .unwrap();
    assert_eq!(response.version(), http::Version::HTTP_3);
    assert_eq!(
        response.into_body().collect().await.unwrap().to_bytes(),
        "ok"
    );
}

#[tokio::test]
async fn cold_anonymous_without_a_ticket_and_protected_calls_race_real_addresses() {
    for policy in [EarlyDataPolicy::Anonymous, EarlyDataPolicy::Disabled] {
        let peer = Peer::new().await;
        let endpoints = Endpoints::new().unwrap();
        let sink = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let mut flight = flight(
            &peer,
            &endpoints,
            Arc::default(),
            [sink.local_addr().unwrap(), address(&peer)],
            Instant::now() + Duration::from_secs(2),
        );
        let request = peer.client.get(peer.url.clone()).build().unwrap();
        let sent = native::first_on(
            &mut flight,
            &request,
            Instant::now() + Duration::from_secs(3),
            policy,
        )
        .await
        .unwrap();
        assert_eq!(sent.early, EarlyData::NotAttempted);
        body(sent, &request).await;
        let starts = endpoints.started.lock().unwrap().clone();
        assert_eq!(starts.len(), 2);
        assert!(starts[1].1.duration_since(starts[0].1) >= STAGGER);
        assert!(
            sink.try_recv_from(&mut [0; 2048]).is_ok(),
            "first route was actually attempted"
        );
        assert_eq!(peer.h3_calls.load(Ordering::Relaxed), 1);
        assert_eq!(peer.h2_calls.load(Ordering::Relaxed), 0);
        drop(flight);
        idle(&endpoints).await;
    }
}

#[tokio::test]
async fn healthy_primary_starts_no_backup_and_dispatches_once() {
    let peer = Peer::new().await;
    let endpoints = Endpoints::new().unwrap();
    let sink = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let mut flight = flight(
        &peer,
        &endpoints,
        Arc::default(),
        [address(&peer), sink.local_addr().unwrap()],
        Instant::now() + Duration::from_secs(2),
    );
    let request = peer.client.get(peer.url.clone()).build().unwrap();
    body(
        native::first_on(
            &mut flight,
            &request,
            Instant::now() + Duration::from_secs(3),
            EarlyDataPolicy::Disabled,
        )
        .await
        .unwrap(),
        &request,
    )
    .await;
    assert_eq!(endpoints.started.lock().unwrap().len(), 1);
    assert_eq!(peer.h3_calls.load(Ordering::Relaxed), 1);
    assert!(matches!(sink.try_recv_from(&mut [0; 2048]), Err(error)
        if error.kind() == std::io::ErrorKind::WouldBlock));
}

#[tokio::test]
async fn address_plan_interleaves_deduplicates_and_bounds_each_family() {
    let mut endpoints = Endpoints::new().unwrap();
    // Ordering is pure: retain representative endpoint handles for both flags,
    // including on hosts that cannot bind IPv6. No connection uses the stand-in.
    endpoints.v6 = endpoints.v4.clone();
    let v4 = |n| SocketAddr::from(([127, 0, 0, n], 443));
    let v6 = |n| SocketAddr::from(([0, 0, 0, 0, 0, 0, 0, n], 443));
    let input = [
        v6(1),
        v6(1),
        v6(2),
        v4(1),
        v4(1),
        v4(2),
        v4(3),
        v4(4),
        v4(5),
        v6(3),
        v6(4),
        v6(5),
    ];
    let plan = Addresses::new(input, &endpoints);
    assert_eq!(
        plan.items.into_iter().flatten().collect::<Vec<_>>(),
        vec![v6(1), v4(1), v6(2), v4(2), v6(3), v4(3), v6(4), v4(4)]
    );
}

#[tokio::test]
async fn address_plan_skips_unsupported_families_and_caps_resolver_scanning() {
    let mut endpoints = Endpoints::new().unwrap();
    endpoints.v6 = None;
    let v6 = SocketAddr::from(([0, 0, 0, 0, 0, 0, 0, 1], 443));
    let v4 = SocketAddr::from(([127, 0, 0, 1], 443));
    assert_eq!(Addresses::new([v6, v4, v4], &endpoints).items[0], Some(v4));
    let input = std::iter::repeat_n(v6, MAX_RESOLVED).chain([v4]);
    assert!(
        Addresses::new(input, &endpoints)
            .items
            .iter()
            .all(Option::is_none)
    );
    endpoints.v4 = None;
    assert!(
        Addresses::new([v4, v6], &endpoints)
            .items
            .iter()
            .all(Option::is_none)
    );
}

#[tokio::test]
async fn empty_and_expired_plans_start_nothing() {
    let peer = Peer::new().await;
    let endpoints = Endpoints::new().unwrap();
    let mut empty = flight(
        &peer,
        &endpoints,
        Arc::default(),
        [],
        Instant::now() + STAGGER,
    );
    assert!(matches!(
        empty.connect(None).await,
        Err(DialError::Unavailable)
    ));
    let mut expired = flight(
        &peer,
        &endpoints,
        Arc::default(),
        [address(&peer)],
        Instant::now(),
    );
    assert!(matches!(
        expired.connect(None).await,
        Err(DialError::Unavailable)
    ));
    assert_eq!(endpoints.count(), 0);
    assert!(endpoints.started.lock().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn spacing_begins_at_actual_start_even_after_delayed_first_poll() {
    let peer = Peer::new().await;
    let endpoints = Endpoints::new().unwrap();
    let sinks = [
        UdpSocket::bind("127.0.0.1:0").await.unwrap(),
        UdpSocket::bind("127.0.0.1:0").await.unwrap(),
    ];
    let mut flight = flight(
        &peer,
        &endpoints,
        Arc::default(),
        sinks.iter().map(|sink| sink.local_addr().unwrap()),
        Instant::now() + Duration::from_secs(5),
    );
    let connect = flight.connect(None);
    tokio::pin!(connect);
    tokio::time::advance(Duration::from_secs(1)).await;
    assert!(connect.as_mut().now_or_never().is_none());
    assert_eq!(endpoints.started.lock().unwrap().len(), 1);
    tokio::time::advance(STAGGER - Duration::from_millis(1)).await;
    assert!(connect.as_mut().now_or_never().is_none());
    assert_eq!(endpoints.started.lock().unwrap().len(), 1);
    tokio::time::advance(Duration::from_millis(1)).await;
    assert!(connect.as_mut().now_or_never().is_none());
    let starts = endpoints.started.lock().unwrap();
    assert_eq!(starts.len(), 2);
    assert!(starts[1].1.duration_since(starts[0].1) >= STAGGER);
}

#[tokio::test]
async fn two_blackholes_share_one_deadline_and_do_not_start_unbounded_tail_work() {
    let peer = Peer::new().await;
    let endpoints = Endpoints::new().unwrap();
    let sinks = [
        UdpSocket::bind("127.0.0.1:0").await.unwrap(),
        UdpSocket::bind("127.0.0.1:0").await.unwrap(),
        UdpSocket::bind("127.0.0.1:0").await.unwrap(),
    ];
    let deadline = Instant::now() + Duration::from_millis(250);
    let mut flight = flight(
        &peer,
        &endpoints,
        Arc::default(),
        sinks.iter().map(|sink| sink.local_addr().unwrap()),
        deadline,
    );
    assert!(matches!(
        flight.connect(None).await,
        Err(DialError::Unavailable)
    ));
    assert_eq!(endpoints.started.lock().unwrap().len(), 2);
    assert!(Instant::now() >= deadline);
    idle(&endpoints).await;
}

#[tokio::test]
async fn budget_shorter_than_stagger_does_not_grant_another_attempt() {
    let peer = Peer::new().await;
    let endpoints = Endpoints::new().unwrap();
    let sink = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let mut flight = flight(
        &peer,
        &endpoints,
        Arc::default(),
        [sink.local_addr().unwrap(), address(&peer)],
        Instant::now() + Duration::from_millis(20),
    );
    assert!(matches!(
        flight.connect(None).await,
        Err(DialError::Unavailable)
    ));
    assert_eq!(endpoints.started.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_small_remembered_header_budget_uses_the_confirmed_race() {
    let peer = Peer::new().await;
    peer.header_limit.store(512, Ordering::SeqCst);
    peer.seed().await;
    peer.call("/").await.bytes().await.unwrap();
    peer.close_quic().await;
    let vault = peer.client.origin(&peer.url).unwrap().tickets.clone();
    let before = vault.takes.load(Ordering::Relaxed);
    let endpoints = Endpoints::new().unwrap();
    let sink = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let mut flight = flight(
        &peer,
        &endpoints,
        vault.clone(),
        [sink.local_addr().unwrap(), address(&peer)],
        Instant::now() + Duration::from_secs(2),
    );
    // This offer exceeds the remembered limit; it may not select early keys.
    let fresh = flight.connect(Some(1024)).await.unwrap();
    assert!(!fresh.early());
    assert!(
        fresh.sessions.resumed.get().is_none(),
        "backup never consumes an old ticket"
    );
    assert_eq!(vault.takes.load(Ordering::Relaxed), before + 1);
    let session = fresh.confirm().await.ok().unwrap();
    let request = peer.client.get(peer.url.clone()).build().unwrap();
    let body = session.request(&request).await.unwrap();
    self::body(
        native::Sent {
            session,
            body,
            early: EarlyData::NotAttempted,
        },
        &request,
    )
    .await;
    assert_eq!(peer.h3_calls.load(Ordering::Relaxed), 2);
    assert_eq!(peer.h2_calls.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn each_attempt_has_independent_settings_and_only_primary_takes_tickets() {
    let peer = Peer::new().await;
    let endpoints = Endpoints::new().unwrap();
    let flight = flight(
        &peer,
        &endpoints,
        Arc::default(),
        [],
        Instant::now() + STAGGER,
    );
    let primary = flight.prepare(true, true).unwrap();
    let backup = flight.prepare(false, true).unwrap();
    assert!(!Arc::ptr_eq(&primary.sessions, &backup.sessions));
    assert!(!Arc::ptr_eq(&primary.sessions.peer, &backup.sessions.peer));
    assert!(Arc::ptr_eq(&primary.sessions.vault, &backup.sessions.vault));
    assert!(primary.sessions.resumed.get().is_none());
    assert!(backup.sessions.resumed.get().is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_real_starts_count_pending_and_draining_entries_until_idle() {
    let peer = Peer::new().await;
    let endpoints = Arc::new(Endpoints::with_limit(4).unwrap());
    let sink = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let address = sink.local_addr().unwrap();
    let barrier = Arc::new(Barrier::new(16));
    let mut tasks = Vec::new();
    for _ in 0..16 {
        let endpoints = endpoints.clone();
        let tls = peer.client.0.config.network.tls.clone();
        let barrier = barrier.clone();
        tasks.push(tokio::spawn(async move {
            let flight = Flight::resolved(
                &endpoints,
                &tls,
                Arc::default(),
                "127.0.0.1",
                Addresses::new([address], &endpoints),
                Instant::now() + Duration::from_secs(3),
            )
            .unwrap();
            let prepared = flight.prepare(false, false).unwrap();
            barrier.wait().await;
            endpoints.start(prepared, address, "127.0.0.1", flight.deadline)
        }));
    }
    let mut owners = Vec::new();
    let mut refused = 0;
    for task in tasks {
        match task.await.unwrap() {
            Ok(owner) => owners.push(owner),
            Err(DialError::LocalCapacity) => refused += 1,
            Err(error) => panic!("unexpected start error: {error:?}"),
        }
    }
    assert_eq!(owners.len(), 4);
    assert_eq!(refused, 12);
    assert_eq!(endpoints.count(), 4);
    drop(owners);
    assert_eq!(
        endpoints.count(),
        4,
        "drop does not refund protocol draining entries"
    );
    idle(&endpoints).await;
    let flight = flight(
        &peer,
        &endpoints,
        Arc::default(),
        [address],
        Instant::now() + STAGGER,
    );
    let owner = endpoints
        .start(
            flight.prepare(false, false).unwrap(),
            address,
            "127.0.0.1",
            flight.deadline,
        )
        .unwrap();
    assert_eq!(endpoints.count(), 1);
    drop(owner);
    idle(&endpoints).await;
}

#[tokio::test]
async fn capacity_rejection_cannot_consume_a_ticket_or_suppress_the_origin() {
    let peer = Peer::new().await;
    peer.seed().await;
    peer.call("/").await.bytes().await.unwrap();
    peer.close_quic().await;
    let origin = peer.client.origin(&peer.url).unwrap();
    let vault = origin.tickets.clone();
    let takes = vault.takes.load(Ordering::Relaxed);
    let endpoints = Endpoints::with_limit(0).unwrap();
    let mut flight = flight(
        &peer,
        &endpoints,
        vault.clone(),
        [address(&peer)],
        Instant::now() + STAGGER,
    );
    assert!(matches!(
        flight.connect(Some(300)).await,
        Err(DialError::LocalCapacity)
    ));
    assert_eq!(takes, vault.takes.load(Ordering::Relaxed));
    assert_eq!(endpoints.count(), 0);
    // A refusal did not refund/duplicate or destroy the real unused ticket.
    let response = peer.call("/").await;
    assert_eq!(
        response
            .extensions()
            .get::<crate::Observation>()
            .unwrap()
            .early,
        EarlyData::Accepted
    );
    assert_eq!(response.bytes().await.unwrap(), "ok");
    assert!(origin.state.lock().await.suppressed.is_none());
}

#[tokio::test]
async fn native_pressure_falls_back_without_changing_remote_failure_history_then_recovers() {
    let peer = Peer::new().await;
    peer.seed().await;
    assert!(
        peer.client
            .0
            .config
            .network
            .endpoints
            .set(Endpoints::with_limit(1).unwrap())
            .is_ok()
    );
    let endpoints = peer.client.0.config.network.endpoints.get().unwrap();
    let sink = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let mut flight = flight(
        &peer,
        endpoints,
        Arc::default(),
        [sink.local_addr().unwrap()],
        Instant::now() + Duration::from_secs(3),
    );
    let mut pending = Box::pin(flight.connect(None));
    assert!(pending.as_mut().now_or_never().is_none());
    assert_eq!(endpoints.count(), 1);
    let origin = peer.client.origin(&peer.url).unwrap();
    let previous = Instant::now() - Duration::from_secs(1);
    origin.state.lock().await.suppressed = Some(previous);
    for _ in 0..2 {
        let response = peer.call("/").await;
        assert_eq!(response.version(), http::Version::HTTP_2);
        assert_eq!(response.bytes().await.unwrap(), "ok");
        assert_eq!(origin.state.lock().await.suppressed, Some(previous));
    }
    drop(pending);
    idle(endpoints).await;
    let response = peer.call("/").await;
    assert_eq!(response.version(), http::Version::HTTP_3);
    assert_eq!(response.bytes().await.unwrap(), "ok");
    assert_eq!(peer.h2_calls.load(Ordering::Relaxed), 3);
    assert_eq!(peer.h3_calls.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn a_full_native_gate_preserves_an_existing_reusable_session() {
    let peer = Peer::new().await;
    peer.seed().await;
    assert!(
        peer.client
            .0
            .config
            .network
            .endpoints
            .set(Endpoints::with_limit(1).unwrap())
            .is_ok()
    );
    let response = peer.call("/").await;
    let connection = response
        .extensions()
        .get::<crate::Observation>()
        .unwrap()
        .quic_connection;
    response.bytes().await.unwrap();
    let endpoints = peer.client.0.config.network.endpoints.get().unwrap();
    let mut extra = flight(
        &peer,
        endpoints,
        Arc::default(),
        [address(&peer)],
        Instant::now() + STAGGER,
    );
    assert!(matches!(
        extra.connect(None).await,
        Err(DialError::LocalCapacity)
    ));
    let response = peer.call("/").await;
    let observed = response.extensions().get::<crate::Observation>().unwrap();
    assert_eq!(observed.quic_connection, connection);
    assert!(observed.reused_quic);
    assert_eq!(response.bytes().await.unwrap(), "ok");
    assert_eq!(endpoints.count(), 1);
    assert_eq!(peer.h3_calls.load(Ordering::Relaxed), 2);
}

#[tokio::test]
async fn capacity_while_a_primary_is_live_does_not_preempt_its_success() {
    let peer = Peer::new().await;
    peer.hold.store(true, Ordering::SeqCst);
    let endpoints = Endpoints::with_limit(1).unwrap();
    let sink = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let mut flight = flight(
        &peer,
        &endpoints,
        Arc::default(),
        [address(&peer), sink.local_addr().unwrap()],
        Instant::now() + Duration::from_secs(2),
    );
    let mut pending = Box::pin(flight.connect(None));
    timeout_at(Instant::now() + Duration::from_secs(1), async {
        tokio::select! {
            result = &mut pending => panic!("primary completed before release: {}", result.is_ok()),
            _ = endpoints.refused.notified() => {}
        }
    })
    .await
    .unwrap();
    peer.hold.store(false, Ordering::SeqCst);
    peer.release.notify_one();
    let fresh = pending.await.unwrap();
    assert_eq!(endpoints.count(), 1);
    assert_eq!(endpoints.started.lock().unwrap().len(), 1);
    drop(fresh);
    idle(&endpoints).await;
}

#[tokio::test]
async fn canceled_initialized_fresh_closes_only_its_owned_connection() {
    let peer = Peer::new().await;
    peer.seed().await;
    peer.call("/").await.bytes().await.unwrap();
    let endpoints = peer.client.0.config.network.endpoints.get().unwrap();
    let mut flight = flight(
        &peer,
        endpoints,
        Arc::default(),
        [address(&peer)],
        Instant::now() + Duration::from_secs(2),
    );
    let fresh = flight.connect(None).await.unwrap();
    assert_eq!(endpoints.count(), 2);
    let raw = fresh.raw.clone();
    drop(fresh);
    assert!(raw.close_reason().is_some());
    let response = peer.call("/").await;
    assert!(
        response
            .extensions()
            .get::<crate::Observation>()
            .unwrap()
            .reused_quic
    );
    assert_eq!(response.bytes().await.unwrap(), "ok");
}

#[tokio::test]
async fn known_validation_failure_does_not_try_a_later_address_or_dispatch() {
    let peer = Peer::new().await;
    let endpoints = Endpoints::new().unwrap();
    let mut flight = Flight::resolved(
        &endpoints,
        &peer.client.0.config.network.tls,
        Arc::default(),
        "wrong-host.invalid",
        Addresses::new(
            [address(&peer), peer.endpoint.local_addr().unwrap()],
            &endpoints,
        ),
        Instant::now() + Duration::from_secs(2),
    )
    .unwrap();
    assert!(matches!(
        flight.connect(None).await,
        Err(DialError::Fatal(_))
    ));
    assert_eq!(endpoints.started.lock().unwrap().len(), 1);
    assert_eq!(peer.h3_calls.load(Ordering::Relaxed), 0);
    assert_eq!(peer.h2_calls.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn observed_fatal_beats_a_ready_success_and_drops_its_raw_guard() {
    let peer = Peer::new().await;
    let endpoints = Endpoints::new().unwrap();
    let mut flight = flight(
        &peer,
        &endpoints,
        Arc::default(),
        [address(&peer)],
        Instant::now() + Duration::from_secs(2),
    );
    let fresh = flight.connect(None).await.unwrap();
    let raw = fresh.raw.clone();
    let mut winner = None;
    observe(Ok((1, fresh)), &mut winner).unwrap();
    let error = observe(
        Err(DialError::Fatal(failure("known validation failure"))),
        &mut winner,
    );
    assert!(matches!(error, Err(DialError::Fatal(_))));
    drop(winner);
    assert!(raw.close_reason().is_some());
}

#[cfg(panic = "unwind")]
#[tokio::test]
async fn poisoned_start_gate_is_local_capacity_and_never_starts_a_connection() {
    let peer = Peer::new().await;
    let endpoints = Arc::new(Endpoints::new().unwrap());
    let poisoning = endpoints.clone();
    assert!(
        std::thread::spawn(move || {
            let _guard = poisoning.starts.lock().unwrap();
            panic!("inject poisoned start gate");
        })
        .join()
        .is_err()
    );
    let mut flight = flight(
        &peer,
        &endpoints,
        Arc::default(),
        [address(&peer)],
        Instant::now() + STAGGER,
    );
    assert!(matches!(
        flight.connect(None).await,
        Err(DialError::LocalCapacity)
    ));
    assert_eq!(endpoints.count(), 0);
}

#[tokio::test]
async fn blocked_backup_preserves_local_classification_when_the_primary_times_out() {
    let peer = Peer::new().await;
    let endpoints = Endpoints::with_limit(1).unwrap();
    let a = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let b = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let mut flight = flight(
        &peer,
        &endpoints,
        Arc::default(),
        [a.local_addr().unwrap(), b.local_addr().unwrap()],
        Instant::now() + Duration::from_millis(200),
    );
    assert!(matches!(
        flight.connect(None).await,
        Err(DialError::LocalCapacity)
    ));
    assert_eq!(endpoints.started.lock().unwrap().len(), 1);
    idle(&endpoints).await;
}

#[tokio::test]
async fn cancellation_during_critical_stream_initialization_closes_the_raw_transport() {
    let peer = Peer::new().await;
    let mut config = crate::tests::server_config(peer.tls.clone());
    let mut transport = quinn::TransportConfig::default();
    transport.max_concurrent_uni_streams(0u32.into());
    config.transport_config(Arc::new(transport));
    peer.endpoint.set_server_config(Some(config));
    let endpoints = Endpoints::new().unwrap();
    let mut flight = flight(
        &peer,
        &endpoints,
        Arc::default(),
        [address(&peer)],
        Instant::now() + Duration::from_secs(2),
    );
    let raw_fresh = flight.select(None).await.unwrap();
    assert!(raw_fresh.driver.is_none());
    let raw = raw_fresh.raw.clone();
    let mut initializing = Box::pin(raw_fresh.initialize());
    assert!(initializing.as_mut().now_or_never().is_none());
    assert!(raw.close_reason().is_none());
    drop(initializing);
    assert!(raw.close_reason().is_some());
    assert_eq!(peer.h3_calls.load(Ordering::Relaxed), 0);
    drop(raw);
    idle(&endpoints).await;
}

#[tokio::test]
async fn cancellation_while_early_confirmation_is_held_keeps_the_raw_guard() {
    let peer = Peer::new().await;
    peer.seed().await;
    peer.call("/").await.bytes().await.unwrap();
    peer.close_quic().await;
    let vault = peer.client.origin(&peer.url).unwrap().tickets.clone();
    peer.hold.store(true, Ordering::SeqCst);
    let endpoints = Endpoints::new().unwrap();
    let mut flight = flight(
        &peer,
        &endpoints,
        vault,
        [address(&peer)],
        Instant::now() + Duration::from_secs(2),
    );
    let fresh = flight.connect(Some(300)).await.unwrap();
    assert!(fresh.early());
    let raw = fresh.raw.clone();
    let mut confirmation = Box::pin(fresh.confirm());
    assert!(confirmation.as_mut().now_or_never().is_none());
    drop(confirmation);
    assert!(raw.close_reason().is_some());
    peer.hold.store(false, Ordering::SeqCst);
    peer.release.notify_one();
    assert_eq!(peer.h3_calls.load(Ordering::Relaxed), 1);
    drop(raw);
    idle(&endpoints).await;
}

#[tokio::test]
async fn ready_success_ties_select_the_first_address_and_close_the_other_guard() {
    let peer = Peer::new().await;
    let endpoints = Endpoints::new().unwrap();
    let mut flight = flight(
        &peer,
        &endpoints,
        Arc::default(),
        [address(&peer)],
        Instant::now() + Duration::from_secs(2),
    );
    let later = flight.connect(None).await.unwrap();
    let later_raw = later.raw.clone();
    let first = flight.connect(None).await.unwrap();
    let first_raw = first.raw.clone();
    let mut winner = None;
    observe(Ok((1, later)), &mut winner).unwrap();
    observe(Ok((0, first)), &mut winner).unwrap();
    assert_eq!(winner.as_ref().unwrap().0, 0);
    assert!(later_raw.close_reason().is_some());
    assert!(first_raw.close_reason().is_none());
    drop(winner);
    assert!(first_raw.close_reason().is_some());
}

#[tokio::test]
async fn one_gate_bounds_both_real_address_families_when_ipv6_is_available() {
    let peer = Peer::new().await;
    let endpoints = Endpoints::with_limit(2).unwrap();
    let v4 = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let Ok(v6) = UdpSocket::bind("[::1]:0").await else {
        return;
    };
    if endpoints.v6.is_none() {
        return;
    }
    let a = v4.local_addr().unwrap();
    let b = v6.local_addr().unwrap();
    let flight = flight(
        &peer,
        &endpoints,
        Arc::default(),
        [a, b],
        Instant::now() + Duration::from_secs(2),
    );
    let first = endpoints
        .start(
            flight.prepare(false, false).unwrap(),
            a,
            "127.0.0.1",
            flight.deadline,
        )
        .unwrap();
    let second = endpoints
        .start(
            flight.prepare(false, false).unwrap(),
            b,
            "127.0.0.1",
            flight.deadline,
        )
        .unwrap();
    assert_eq!(endpoints.v4.as_ref().unwrap().open_connections(), 1);
    assert_eq!(endpoints.v6.as_ref().unwrap().open_connections(), 1);
    assert!(matches!(
        endpoints.start(
            flight.prepare(false, false).unwrap(),
            b,
            "127.0.0.1",
            flight.deadline
        ),
        Err(DialError::LocalCapacity)
    ));
    drop((first, second));
    idle(&endpoints).await;
}

#[tokio::test]
async fn repeated_cancellation_cannot_reuse_entries_before_protocol_drain() {
    let peer = Peer::new().await;
    let endpoints = Endpoints::with_limit(2).unwrap();
    let sink = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let address = sink.local_addr().unwrap();
    for _ in 0..3 {
        let flight = flight(
            &peer,
            &endpoints,
            Arc::default(),
            [address],
            Instant::now() + Duration::from_secs(2),
        );
        let mut owners = Vec::new();
        for _ in 0..2 {
            owners.push(
                endpoints
                    .start(
                        flight.prepare(false, false).unwrap(),
                        address,
                        "127.0.0.1",
                        flight.deadline,
                    )
                    .unwrap(),
            );
        }
        drop(owners);
        assert_eq!(endpoints.count(), 2);
        assert!(matches!(
            endpoints.start(
                flight.prepare(false, false).unwrap(),
                address,
                "127.0.0.1",
                flight.deadline
            ),
            Err(DialError::LocalCapacity)
        ));
        idle(&endpoints).await;
    }
    assert_eq!(endpoints.started.lock().unwrap().len(), 6);
}

#[tokio::test]
async fn proven_early_rejection_keeps_one_deadline_and_actual_start_spacing() {
    let peer = Peer::new().await;
    peer.seed().await;
    peer.call("/").await.bytes().await.unwrap();
    peer.close_quic().await;
    let vault = peer.client.origin(&peer.url).unwrap().tickets.clone();
    let mut rejected = peer.tls.clone();
    rejected.max_early_data_size = 0;
    peer.endpoint
        .set_server_config(Some(crate::tests::server_config(rejected)));
    let endpoints = Endpoints::new().unwrap();
    let deadline = Instant::now() + Duration::from_millis(250);
    let mut flight = flight(&peer, &endpoints, vault, [address(&peer)], deadline);
    let request = peer.client.get(peer.url.clone()).build().unwrap();
    let sent = native::first_on(
        &mut flight,
        &request,
        Instant::now() + Duration::from_secs(2),
        EarlyDataPolicy::Anonymous,
    )
    .await
    .unwrap();
    assert_eq!(sent.early, EarlyData::RejectedRecovered);
    body(sent, &request).await;
    let starts = endpoints.started.lock().unwrap();
    assert_eq!(starts.len(), 2);
    assert!(starts[1].1.duration_since(starts[0].1) >= STAGGER);
    assert_eq!(flight.deadline, deadline);
    assert_eq!(peer.h3_calls.load(Ordering::Relaxed), 2);
    assert_eq!(peer.h2_calls.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn consumed_dial_deadline_cannot_be_renewed_for_a_replacement() {
    let peer = Peer::new().await;
    let endpoints = Endpoints::new().unwrap();
    let mut flight = flight(
        &peer,
        &endpoints,
        Arc::default(),
        [address(&peer)],
        Instant::now() + Duration::from_secs(1),
    );
    let fresh = flight.connect(None).await.unwrap();
    drop(fresh);
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(1)).await;
    assert!(matches!(
        flight.connect(None).await,
        Err(DialError::Unavailable)
    ));
    assert_eq!(endpoints.started.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn unselected_handshakes_cannot_evict_the_winners_usable_tickets() {
    let peer = Peer::new().await;
    let backup_peer = Peer::new().await;
    // Both routes represent the same trusted logical origin and share the TLS
    // server's resumption authority. Independent relays control completion order.
    backup_peer
        .endpoint
        .set_server_config(Some(crate::tests::server_config(peer.tls.clone())));
    peer.hold.store(true, Ordering::SeqCst);
    backup_peer.hold.store(true, Ordering::SeqCst);
    let endpoints = Endpoints::new().unwrap();
    let vault = Arc::<Vault>::default();
    let flight = flight(
        &peer,
        &endpoints,
        vault.clone(),
        [],
        Instant::now() + Duration::from_secs(2),
    );
    let primary = flight.prepare(true, false).unwrap();
    let primary_store = primary.sessions.clone();
    let backup = flight.prepare(false, false).unwrap();
    let backup_store = backup.sessions.clone();
    let first = endpoints
        .start(primary, address(&peer), "127.0.0.1", flight.deadline)
        .unwrap();
    let second = endpoints
        .start(backup, address(&backup_peer), "127.0.0.1", flight.deadline)
        .unwrap();
    peer.hold.store(false, Ordering::SeqCst);
    peer.release.notify_one();
    let first = first.ready(0, None).await.unwrap();
    timeout_at(
        Instant::now() + Duration::from_secs(2),
        primary_store.received_tickets(2),
    )
    .await
    .unwrap();
    backup_peer.hold.store(false, Ordering::SeqCst);
    backup_peer.release.notify_one();
    let second = second.ready(1, None).await.unwrap();
    timeout_at(
        Instant::now() + Duration::from_secs(2),
        backup_store.received_tickets(2),
    )
    .await
    .unwrap();
    assert!(primary_store.peer.settings.get().is_none());
    assert!(backup_store.peer.settings.get().is_none());
    // Both real handshakes issued their tickets before raw selection. Only the
    // chosen connection ever initializes H3 and receives peer SETTINGS.
    let mut winner = None;
    observe(Ok(second), &mut winner).unwrap();
    observe(Ok(first), &mut winner).unwrap();
    let selected = winner.take().unwrap().1.initialize().await.unwrap();
    let selected = selected.confirm().await.ok().unwrap();
    timeout_at(
        Instant::now() + Duration::from_secs(2),
        primary_store.peer.get(),
    )
    .await
    .unwrap();
    assert!(backup_store.peer.settings.get().is_none());
    drop(selected);
    let mut resumed = self::flight(
        &peer,
        &endpoints,
        vault,
        [address(&peer)],
        Instant::now() + Duration::from_secs(2),
    );
    let request = peer.client.get(peer.url.clone()).build().unwrap();
    let sent = native::first_on(
        &mut resumed,
        &request,
        Instant::now() + Duration::from_secs(3),
        EarlyDataPolicy::Anonymous,
    )
    .await
    .unwrap();
    assert_eq!(
        sent.early,
        EarlyData::Accepted,
        "loser tickets must not displace the usable winner"
    );
    body(sent, &request).await;
    assert_eq!(peer.h3_calls.load(Ordering::Relaxed), 1);
    assert_eq!(backup_peer.h3_calls.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn an_observed_real_tls_failure_cancels_the_other_live_candidate() {
    let good = Peer::new().await;
    let bad = Peer::new().await; // Different, untrusted root.
    good.hold.store(true, Ordering::SeqCst);
    bad.hold.store(true, Ordering::SeqCst);
    let endpoints = Endpoints::new().unwrap();
    let mut flight = flight(
        &good,
        &endpoints,
        Arc::default(),
        [address(&bad), address(&good)],
        Instant::now() + Duration::from_secs(2),
    );
    let request = good.client.get(good.url.clone()).build().unwrap();
    let mut pending = Box::pin(native::first_on(
        &mut flight,
        &request,
        Instant::now() + Duration::from_secs(3),
        EarlyDataPolicy::Disabled,
    ));
    timeout_at(Instant::now() + Duration::from_secs(1), async {
        tokio::select! {
            result = &mut pending => panic!("held candidates completed: {}", result.is_ok()),
            _ = endpoints.started_at_least(2) => {}
        }
    })
    .await
    .unwrap();
    bad.hold.store(false, Ordering::SeqCst);
    bad.release.notify_one();
    assert!(matches!(pending.await, Err(DialError::Fatal(_))));
    assert_eq!(endpoints.started.lock().unwrap().len(), 2);
    assert_eq!(good.h3_calls.load(Ordering::Relaxed), 0);
    assert_eq!(bad.h3_calls.load(Ordering::Relaxed), 0);
    assert_eq!(good.h2_calls.load(Ordering::Relaxed), 0);
    assert_eq!(bad.h2_calls.load(Ordering::Relaxed), 0);
    good.hold.store(false, Ordering::SeqCst);
    good.release.notify_one();
    idle(&endpoints).await;
}

#[tokio::test]
async fn canceling_after_confirmation_while_settings_are_withheld_drops_the_session() {
    let peer = Peer::new().await;
    peer.seed().await;
    peer.call("/").await.bytes().await.unwrap();
    peer.close_quic().await;
    let vault = peer.client.origin(&peer.url).unwrap().tickets.clone();
    let server = quinn::Endpoint::server(
        crate::tests::server_config(peer.tls.clone()),
        ([127, 0, 0, 1], 0).into(),
    )
    .unwrap();
    let server_address = server.local_addr().unwrap();
    let (confirmed, confirmation) = tokio::sync::oneshot::channel();
    let accepting = server.clone();
    let remote = tokio::spawn(async move {
        let incoming = accepting.accept().await.unwrap();
        let (raw, accepted) = incoming.accept().unwrap().into_0rtt().ok().unwrap();
        accepted.await;
        confirmed.send(()).unwrap();
        // TLS is accepted, but this peer never opens its SETTINGS/control stream.
        raw.closed().await
    });
    let endpoints = Endpoints::new().unwrap();
    let mut flight = flight(
        &peer,
        &endpoints,
        vault,
        [server_address],
        Instant::now() + Duration::from_secs(2),
    );
    let fresh = flight.connect(Some(300)).await.unwrap();
    assert!(fresh.early());
    let raw = fresh.raw.clone();
    let mut pending = Box::pin(fresh.confirm());
    timeout_at(Instant::now() + Duration::from_secs(2), async {
        tokio::select! {
            biased;
            result = &mut pending => panic!("confirmation must await SETTINGS: {}", result.is_ok()),
            _ = confirmation => {}
        }
    })
    .await
    .unwrap();
    assert!(pending.as_mut().now_or_never().is_none());
    assert!(raw.close_reason().is_none());
    drop(pending);
    assert!(raw.close_reason().is_some());
    let reason = timeout_at(Instant::now() + Duration::from_secs(2), remote)
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(reason, quinn::ConnectionError::ApplicationClosed(error)
        if error.error_code == quinn::VarInt::from_u32(0x100)),
        "wire close must come from Session::drop, after Fresh was disarmed"
    );
    drop(raw);
    idle(&endpoints).await;
}

#[test]
fn transport_host_borrows_typed_ip_identity_without_rewriting_url_authority() {
    for (source, expected, ip) in [
        ("https://[::1]:8443/a?b=c", "::1", true),
        ("https://[2001:db8::1]/", "2001:db8::1", true),
        ("https://[::ffff:127.0.0.1]/", "::ffff:7f00:1", true),
        ("https://127.0.0.1:8443/", "127.0.0.1", true),
        ("https://EXAMPLE.com:8443/", "example.com", false),
        ("https://bücher.example/", "xn--bcher-kva.example", false),
    ] {
        let url = url::Url::parse(source).unwrap();
        let original = url.as_str().to_owned();
        let origin = url.origin().ascii_serialization();
        let host = transport_host(&url).unwrap();
        assert_eq!(host, expected);
        assert_eq!(
            matches!(
                rustls::pki_types::ServerName::try_from(host).unwrap(),
                rustls::pki_types::ServerName::IpAddress(_)
            ),
            ip
        );
        assert_eq!(url.as_str(), original);
        assert_eq!(url.origin().ascii_serialization(), origin);
    }
    assert!(transport_host(&url::Url::parse("data:text/plain,test").unwrap()).is_err());
    assert!(url::Url::parse("https://[:::1]/").is_err());
}
