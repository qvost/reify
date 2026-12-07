mod ipv6;
use super::*;
use crate::local_capacity as capacity;
use crate::{Client, Config, EarlyDataPolicy, Network, tests::Peer};
use futures_util::FutureExt;
use std::sync::{
    Condvar, Mutex,
    atomic::{AtomicUsize, Ordering},
    mpsc,
};
use std::time::Duration;
use tokio::{
    sync::Notify,
    time::{Instant, timeout},
};

fn resolver(
    limit: usize,
    backend: impl Fn(&str) -> io::Result<std::vec::IntoIter<SocketAddr>> + Send + Sync + 'static,
) -> Arc<Resolver> {
    Arc::new(Resolver {
        slots: Arc::new(Semaphore::new(limit)),
        backend: Some(Arc::new(backend)),
    })
}
fn addresses() -> std::vec::IntoIter<SocketAddr> {
    vec!["127.0.0.1:0".parse().unwrap()].into_iter()
}
fn client_with(client: &Client, dns: Arc<Resolver>) -> Client {
    Client::from_config(Config {
        network: Network {
            tls: client.0.config.network.tls.clone(),
            dns,
            endpoints: tokio::sync::OnceCell::new(),
        },
        timeout: client.0.config.timeout,
        connect_timeout: client.0.config.connect_timeout,
        agent: client.0.config.agent.clone(),
    })
    .unwrap()
}
async fn available(resolver: &Resolver, count: u32) {
    let permit = timeout(
        Duration::from_secs(3),
        resolver.slots.clone().acquire_many_owned(count),
    )
    .await
    .unwrap()
    .unwrap();
    drop(permit);
}
struct Hold {
    open: Mutex<bool>,
    changed: Condvar,
    entered: Notify,
    calls: AtomicUsize,
}
impl Hold {
    fn new() -> (Arc<Self>, Release) {
        let hold = Arc::new(Self {
            open: Mutex::new(false),
            changed: Condvar::new(),
            entered: Notify::new(),
            calls: AtomicUsize::new(0),
        });
        (hold.clone(), Release(hold))
    }
    fn lookup(&self, _: &str) -> io::Result<std::vec::IntoIter<SocketAddr>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.entered.notify_one();
        let mut open = self.open.lock().unwrap();
        while !*open {
            open = self.changed.wait(open).unwrap();
        }
        Ok(addresses())
    }
    fn release(&self) {
        *self.open.lock().unwrap() = true;
        self.changed.notify_all();
    }
}
struct Release(Arc<Hold>);
impl Drop for Release {
    fn drop(&mut self) {
        self.0.release();
    }
}

#[test]
fn default_clients_share_only_the_process_dns_authority_without_a_runtime() {
    let a = Client::builder().build().unwrap();
    let b = Client::builder().build().unwrap();
    assert!(Arc::ptr_eq(
        &a.0.config.network.dns,
        &b.0.config.network.dns
    ));
    assert!(!std::ptr::eq(&a.0.config.network, &b.0.config.network));
    assert!(a.0.config.network.endpoints.get().is_none());
    assert!(Arc::ptr_eq(
        &a.0.config.network.dns.slots,
        &b.0.config.network.dns.slots
    ));
}
#[test]
fn literals_bypass_full_admission_and_do_not_need_a_runtime() {
    let resolver = Resolver::new(0);
    for host in ["127.0.0.1", "::1", "2001:db8::1"] {
        let mut answer = resolver.lookup(host).now_or_never().unwrap().unwrap();
        assert_eq!(
            answer.next(),
            Some(SocketAddr::new(host.parse().unwrap(), 0))
        );
        assert_eq!(answer.next(), None);
    }
    assert!(matches!(
        resolver.lookup("localhost").now_or_never(),
        Some(Err(Error::Capacity))
    ));
}
#[tokio::test]
async fn system_resolution_preserves_owned_order_duplicates_and_zero_ports() {
    let resolver = Resolver::new(1);
    let expected: Vec<_> = ("localhost", 0).to_socket_addrs().unwrap().collect();
    let answer = resolver.lookup("localhost").await.unwrap();
    assert_eq!(resolver.slots.available_permits(), 0);
    assert_eq!(answer.collect::<Vec<_>>(), expected);
    assert_eq!(resolver.slots.available_permits(), 1);
}
#[test]
fn dropped_queued_jobs_keep_capacity_until_the_blocking_queue_destroys_inputs() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    let (started_tx, started_rx) = mpsc::sync_channel(0);
    let (release_tx, release_rx) = mpsc::channel();
    struct Unblock(Option<mpsc::Sender<()>>);
    impl Drop for Unblock {
        fn drop(&mut self) {
            if let Some(tx) = self.0.take() {
                let _ = tx.send(());
            }
        }
    }
    let release = Unblock(Some(release_tx));
    let blocker = runtime.spawn_blocking(move || {
        started_tx.send(()).unwrap();
        release_rx.recv().unwrap();
    });
    started_rx.recv_timeout(Duration::from_secs(3)).unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = calls.clone();
    let resolver = resolver(2, move |_| {
        counted.fetch_add(1, Ordering::SeqCst);
        Ok(addresses())
    });
    runtime.block_on(async {
        let mut pending = Vec::new();
        for _ in 0..2 {
            let mut lookup = Box::pin(resolver.lookup("queued.test"));
            assert!(lookup.as_mut().now_or_never().is_none());
            pending.push(lookup);
        }
        assert_eq!(resolver.slots.available_permits(), 0);
        drop(pending);
        assert_eq!(resolver.slots.available_permits(), 0);
        assert!(matches!(
            resolver.lookup("rejected.test").await,
            Err(Error::Capacity)
        ));
        drop(release);
        blocker.await.unwrap();
        available(&resolver, 2).await;
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "queued abort skips the OS backend"
        );
        drop(resolver.lookup("recovered.test").await.unwrap());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    });
}
#[tokio::test]
async fn canceled_running_work_keeps_its_slot_through_actual_completion() {
    let (hold, release) = Hold::new();
    let backend = hold.clone();
    let resolver = resolver(1, move |host| backend.lookup(host));
    let mut lookup = Box::pin(resolver.lookup("held.test"));
    assert!(lookup.as_mut().now_or_never().is_none());
    timeout(Duration::from_secs(3), hold.entered.notified())
        .await
        .unwrap();
    drop(lookup);
    assert!(matches!(
        resolver.lookup("again.test").await,
        Err(Error::Capacity)
    ));
    assert_eq!(hold.calls.load(Ordering::SeqCst), 1);
    drop(release);
    available(&resolver, 1).await;
}
#[tokio::test]
async fn completed_unpolled_join_result_keeps_capacity_until_actual_destruction() {
    let resolver = Resolver::new(1);
    let input = Input {
        host: "localhost".to_owned(),
        backend: None,
        permit: resolver.slots.clone().try_acquire_owned().unwrap(),
    };
    let (done_tx, done_rx) = tokio::sync::oneshot::channel();
    let job = Job {
        join: tokio::task::spawn_blocking(move || {
            let result = input.run();
            done_tx.send(()).unwrap();
            result
        }),
    };
    done_rx.await.unwrap();
    // Result exists but nobody has polled this JoinHandle. Whether Tokio has
    // stored it yet or is just returning it, its ownership must remain admitted.
    assert_eq!(resolver.slots.available_permits(), 0);
    assert!(matches!(
        resolver.lookup("still-full.test").await,
        Err(Error::Capacity)
    ));
    drop(job);
    available(&resolver, 1).await;
}
#[tokio::test]
async fn consumed_answer_retains_admission_even_after_iterator_exhaustion() {
    let resolver = Resolver::new(1);
    let permit = resolver.slots.clone().try_acquire_owned().unwrap();
    let input = Input {
        host: "localhost".to_owned(),
        backend: None,
        permit,
    };
    let job = Job {
        join: tokio::task::spawn_blocking(move || input.run()),
    };
    let (done_tx, done_rx) = tokio::sync::oneshot::channel();
    let waiter = tokio::spawn(async move {
        let answer = job.finish().await.unwrap();
        done_tx.send(answer).ok();
    });
    waiter.await.unwrap();
    assert_eq!(
        resolver.slots.available_permits(),
        0,
        "completed output owns admission in the reply"
    );
    let mut answer = done_rx.await.unwrap();
    while answer.next().is_some() {}
    assert_eq!(
        resolver.slots.available_permits(),
        0,
        "exhaustion alone does not split result ownership"
    );
    drop(answer);
    assert_eq!(resolver.slots.available_permits(), 1);
}
#[tokio::test]
async fn concurrent_clients_cannot_multiply_an_isolated_shared_limit() {
    let base = Client::builder().build().unwrap();
    let (hold, release) = Hold::new();
    let backend = hold.clone();
    let resolver = resolver(2, move |host| {
        let _ = backend.lookup(host)?;
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            "held fixture completes without connecting",
        ))
    });
    let clients: Vec<_> = (0..16)
        .map(|_| client_with(&base, resolver.clone()))
        .collect();
    let barrier = Arc::new(tokio::sync::Barrier::new(clients.len()));
    let mut jobs = Vec::new();
    for client in clients {
        let barrier = barrier.clone();
        jobs.push(tokio::spawn(async move {
            barrier.wait().await;
            client
                .execute(
                    client.get("http://held.test:12345/").build().unwrap(),
                    Instant::now() + Duration::from_secs(3),
                    EarlyDataPolicy::Disabled,
                )
                .await
        }));
    }
    // Two backend entries consume both slots. Every other execution must finish
    // with typed rejection without waiting for those OS jobs.
    for _ in 0..2 {
        if hold.calls.load(Ordering::SeqCst) < 2 {
            timeout(Duration::from_secs(3), hold.entered.notified())
                .await
                .unwrap();
        }
    }
    // Observe rejected tasks by completion order rather than waiting on an
    // arbitrary admitted task first.
    let aborts: Vec<_> = jobs
        .iter()
        .map(tokio::task::JoinHandle::abort_handle)
        .collect();
    let mut pending: futures_util::stream::FuturesUnordered<_> = jobs.into_iter().collect();
    use futures_util::StreamExt;
    for _ in 0..14 {
        let result = timeout(Duration::from_secs(3), pending.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(matches!(
            result,
            Err(ReifyError::CapacityExceeded(CAPACITY))
        ));
    }
    assert_eq!(hold.calls.load(Ordering::SeqCst), 2);
    assert_eq!(resolver.slots.available_permits(), 0);
    for abort in aborts {
        abort.abort();
    }
    while let Some(result) = pending.next().await {
        assert!(result.unwrap_err().is_cancelled());
    }
    assert_eq!(
        resolver.slots.available_permits(),
        0,
        "caller cancellation does not release running jobs"
    );
    drop(release);
    available(&resolver, 2).await;
}
#[tokio::test]
async fn io_failure_and_backend_unwind_release_admission() {
    let failing = resolver(1, |_| {
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            "fixture DNS failure",
        ))
    });
    assert!(
        matches!(failing.lookup("bad.test").await, Err(Error::Io(error)) if error.kind() == io::ErrorKind::NotFound)
    );
    assert_eq!(failing.slots.available_permits(), 1);
    let panicking = resolver(1, |_| panic!("fixture backend unwind"));
    assert!(matches!(
        panicking.lookup("panic.test").await,
        Err(Error::Io(_))
    ));
    assert_eq!(panicking.slots.available_permits(), 1);
}
#[test]
fn runtime_shutdown_does_not_mint_capacity_for_another_runtime() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (hold, release) = Hold::new();
    let backend = hold.clone();
    let resolver = resolver(1, move |host| backend.lookup(host));
    runtime.block_on(async {
        let mut lookup = Box::pin(resolver.lookup("survives.test"));
        assert!(lookup.as_mut().now_or_never().is_none());
        timeout(Duration::from_secs(3), hold.entered.notified())
            .await
            .unwrap();
    });
    runtime.shutdown_timeout(Duration::ZERO);
    let next = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    next.block_on(async {
        assert!(matches!(
            resolver.lookup("new-runtime.test").await,
            Err(Error::Capacity)
        ));
        drop(release);
        available(&resolver, 1).await;
        drop(resolver.lookup("after-drain.test").await.unwrap());
    });
    assert_eq!(hold.calls.load(Ordering::SeqCst), 2);
}
#[test]
fn error_classification_is_typed_and_terminates_on_cycles() {
    #[derive(Debug)]
    struct Cycle;
    impl std::fmt::Display for Cycle {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("cycle")
        }
    }
    impl StdError for Cycle {
        fn source(&self) -> Option<&(dyn StdError + 'static)> {
            Some(self)
        }
    }
    assert!(capacity(&Cycle).is_none());
    assert!(capacity(&io::Error::other(CAPACITY)).is_none());
    assert!(capacity(&ReifyError::CapacityExceeded("another limit")).is_none());
    assert!(capacity(&ReifyError::CapacityExceeded(CAPACITY)).is_some());
}
#[tokio::test]
async fn every_tcp_builder_preserves_capacity_in_the_actual_reqwest_cause_chain() {
    let base = Client::builder().build().unwrap();
    let resolver = Arc::new(Resolver::new(0));
    let client = client_with(&base, resolver);
    let url = "http://reify-dns-capacity.invalid:12345/";
    for method in [http::Method::GET, http::Method::POST] {
        let error = client.request(method, url).send().await.unwrap_err();
        assert!(error.is_connect());
        assert!(matches!(
            capacity(&error),
            Some(ReifyError::CapacityExceeded(CAPACITY))
        ));
    }
    let error = client
        .execute(
            client.get(url).build().unwrap(),
            Instant::now() + Duration::from_secs(2),
            EarlyDataPolicy::Disabled,
        )
        .await
        .unwrap_err();
    assert!(matches!(error, ReifyError::CapacityExceeded(CAPACITY)));
}
#[tokio::test]
async fn hostname_tcp_native_and_raw_builders_share_one_authority_and_preserve_ports() {
    let mut peer = Peer::new().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = calls.clone();
    let resolver = resolver(1, move |host| {
        assert_eq!(host, "localhost");
        counted.fetch_add(1, Ordering::SeqCst);
        Ok(addresses())
    });
    peer.client = client_with(&peer.client, resolver.clone());
    peer.url.set_host(Some("localhost")).unwrap();
    peer.seed().await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let response = peer.call("/").await;
    assert_eq!(response.version(), http::Version::HTTP_3);
    assert_eq!(response.bytes().await.unwrap(), "ok");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    let response = peer.client.get(peer.url.clone()).send().await.unwrap();
    assert_eq!(response.version(), http::Version::HTTP_2);
    assert_eq!(response.bytes().await.unwrap(), "ok");
    // Raw requests reuse the TCP connection established by the seed request.
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(peer.h2_connections.load(Ordering::SeqCst), 1);
    assert_eq!(peer.h2_calls.load(Ordering::SeqCst), 2);
    assert_eq!(peer.h3_calls.load(Ordering::SeqCst), 1);
    available(&resolver, 1).await;
}
#[tokio::test]
async fn full_dns_admission_keeps_warm_h2_usable_and_does_not_suppress_h3_recovery() {
    let mut peer = Peer::new().await;
    let resolver = resolver(1, |_| Ok(addresses()));
    peer.client = client_with(&peer.client, resolver.clone());
    peer.url.set_host(Some("localhost")).unwrap();
    peer.seed().await;
    let origin = peer.client.origin(&peer.url).unwrap();
    let previous = Instant::now() - Duration::from_secs(1);
    origin.state.lock().await.suppressed = Some(previous);
    let occupied = resolver.slots.clone().acquire_owned().await.unwrap();
    let response = peer.call("/").await;
    assert_eq!(response.version(), http::Version::HTTP_2);
    assert_eq!(response.bytes().await.unwrap(), "ok");
    assert_eq!(origin.state.lock().await.suppressed, Some(previous));
    let cold = client_with(&peer.client, resolver.clone());
    let error = cold
        .execute(
            cold.get(peer.url.clone()).build().unwrap(),
            Instant::now() + Duration::from_secs(2),
            EarlyDataPolicy::Anonymous,
        )
        .await
        .unwrap_err();
    assert!(matches!(error, ReifyError::CapacityExceeded(CAPACITY)));
    drop(occupied);
    let response = peer.call("/").await;
    assert_eq!(response.version(), http::Version::HTTP_3);
    assert_eq!(response.bytes().await.unwrap(), "ok");
    assert_eq!(peer.h2_calls.load(Ordering::SeqCst), 2);
    assert_eq!(peer.h3_calls.load(Ordering::SeqCst), 1);
}
#[tokio::test(flavor = "current_thread")]
async fn a_native_resolution_timeout_does_not_release_a_running_dns_job() {
    let peer = Peer::new().await;
    let (hold, release) = Hold::new();
    let (entered_tx, entered_rx) = mpsc::sync_channel(1);
    let backend = hold.clone();
    let resolver = resolver(1, move |_| {
        backend.calls.fetch_add(1, Ordering::SeqCst);
        entered_tx.send(()).unwrap();
        let mut open = backend.open.lock().unwrap();
        while !*open {
            open = backend.changed.wait(open).unwrap();
        }
        Ok(addresses())
    });
    let client = client_with(&peer.client, resolver.clone());
    let mut url = peer.url.clone();
    url.set_host(Some("held.test")).unwrap();
    let origin = client.origin(&url).unwrap();
    tokio::time::pause();
    origin.state.lock().await.hint = Some(Instant::now() + Duration::from_secs(60));
    let request = client.get(url).build().unwrap();
    let started = Instant::now();
    let deadline = started + Duration::from_millis(80);
    let mut execution = Box::pin(client.execute(request, deadline, EarlyDataPolicy::Disabled));
    assert!(execution.as_mut().now_or_never().is_none());
    // Block this runtime thread so virtual time cannot auto-advance while the
    // real blocking pool starts the admitted native lookup.
    entered_rx.recv_timeout(Duration::from_secs(3)).unwrap();
    assert_eq!(Instant::now(), started);
    assert_eq!(resolver.slots.available_permits(), 0);
    assert_eq!(hold.calls.load(Ordering::SeqCst), 1);
    // Expire the 40 ms native opportunity, leaving the caller's 80 ms budget.
    tokio::time::advance(Duration::from_millis(41)).await;
    let result = execution.await;
    // The native opportunity expires while physical work is held. Cold fallback
    // cannot admit another hostname job and retains its typed local rejection.
    assert!(
        matches!(result, Err(ReifyError::CapacityExceeded(CAPACITY))),
        "expected DNS capacity rejection after native timeout, got {result:?}"
    );
    assert!(Instant::now() < deadline);
    assert_eq!(resolver.slots.available_permits(), 0);
    assert_eq!(hold.calls.load(Ordering::SeqCst), 1);
    assert!(origin.state.lock().await.suppressed.is_some());
    tokio::time::resume();
    drop(release);
    available(&resolver, 1).await;
    assert_eq!(resolver.slots.available_permits(), 1);
    assert_eq!(peer.h2_calls.load(Ordering::SeqCst), 0);
    assert_eq!(peer.h3_calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn genuine_system_failure_retains_old_suppression_and_generic_error_behavior() {
    let peer = Peer::new().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = calls.clone();
    let resolver = resolver(1, move |_| {
        counted.fetch_add(1, Ordering::SeqCst);
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            "fixture resolution failure",
        ))
    });
    let client = client_with(&peer.client, resolver.clone());
    let mut url = peer.url.clone();
    url.set_host(Some("missing.test")).unwrap();
    let origin = client.origin(&url).unwrap();
    origin.state.lock().await.hint = Some(Instant::now() + Duration::from_secs(60));
    let error = client
        .execute(
            client.get(url).build().unwrap(),
            Instant::now() + Duration::from_secs(2),
            EarlyDataPolicy::Disabled,
        )
        .await
        .unwrap_err();
    assert!(matches!(error, ReifyError::ExecutionError(_)));
    assert!(origin.state.lock().await.suppressed.is_some());
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    available(&resolver, 1).await;
    assert_eq!(peer.h2_calls.load(Ordering::SeqCst), 0);
    assert_eq!(peer.h3_calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn resolved_address_does_not_replace_hostname_certificate_validation() {
    let peer = Peer::new().await;
    let client = client_with(&peer.client, resolver(1, |_| Ok(addresses())));
    let mut url = peer.url.clone();
    url.set_host(Some("wrong-name.test")).unwrap();
    let origin = client.origin(&url).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    let request = client.get(url.clone()).build().unwrap();
    let tcp = client
        .execute(request, deadline, EarlyDataPolicy::Disabled)
        .await;
    assert!(matches!(tcp, Err(ReifyError::ExecutionError(_))));
    origin.state.lock().await.hint = Some(deadline);
    let native = client
        .execute(
            client.get(url).build().unwrap(),
            deadline,
            EarlyDataPolicy::Disabled,
        )
        .await;
    assert!(matches!(native, Err(ReifyError::ExecutionError(_))));
    assert!(
        origin.state.lock().await.suppressed.is_none(),
        "observed TLS failure is fatal rather than a DNS/fallback opportunity"
    );
    assert_eq!(peer.h2_calls.load(Ordering::SeqCst), 0);
    assert_eq!(peer.h3_calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
#[ignore = "manual system-DNS and held-backend admission benchmark"]
async fn benchmark_physical_dns_admission() {
    let (hold, release) = Hold::new();
    let backend = hold.clone();
    let resolver = resolver(8, move |host| backend.lookup(host));
    let mut pending = Vec::new();
    for _ in 0..8 {
        let mut lookup = Box::pin(resolver.lookup("held-benchmark.test"));
        assert!(lookup.as_mut().now_or_never().is_none());
        pending.push(lookup);
    }
    timeout(Duration::from_secs(3), async {
        loop {
            let entered = hold.entered.notified();
            if hold.calls.load(Ordering::SeqCst) == 8 {
                break;
            }
            entered.await;
        }
    })
    .await
    .unwrap();
    drop(pending);
    assert_eq!(resolver.slots.available_permits(), 0);
    let mut means = Vec::new();
    for _ in 0..25 {
        let start = Instant::now();
        for _ in 0..4000 {
            assert!(matches!(
                std::hint::black_box(
                    resolver
                        .lookup(std::hint::black_box("rejected-benchmark.test"))
                        .await
                ),
                Err(Error::Capacity)
            ));
        }
        means.push(start.elapsed().as_nanos() / 4000);
    }
    means.sort_unstable();
    assert_eq!(resolver.slots.available_permits(), 0);
    assert_eq!(hold.calls.load(Ordering::SeqCst), 8);
    drop(release);
    available(&resolver, 8).await;
    assert_eq!(resolver.slots.available_permits(), 8);
    println!(
        "scope=held_admission offered=100008 accepted=8 canceled_callers=8 rejected=100000 backend_calls=8 drained=8 errors=0 median_batch_mean_ns={} max_batch_mean_ns={}",
        means[12], means[24]
    );
    let system = Resolver::new(1);
    let mut times = Vec::new();
    let mut answers = 0;
    for _ in 0..500 {
        let start = Instant::now();
        let result = system.lookup("localhost").await.unwrap();
        let mut count = 0;
        for address in result {
            assert_eq!(address.port(), 0);
            assert!(address.ip().is_loopback());
            count += 1;
        }
        assert!(count > 0);
        answers += count;
        times.push(start.elapsed().as_nanos());
    }
    times.sort_unstable();
    assert_eq!(system.slots.available_permits(), 1);
    println!(
        "scope=system_lookup calls=500 consumed_addresses={answers} p50_ns={} p95_ns={} min_ns={} max_ns={} errors=0",
        times[250], times[475], times[0], times[499]
    );
}

#[test]
fn an_unpolled_lookup_does_not_allocate_admission_or_require_a_runtime() {
    let resolver = Resolver::new(1);
    let lookup = resolver.lookup("not-submitted.test");
    assert_eq!(resolver.slots.available_permits(), 1);
    drop(lookup);
    assert_eq!(resolver.slots.available_permits(), 1);
}

#[tokio::test]
async fn invalid_system_hostname_returns_an_io_error_and_releases_admission() {
    let resolver = Resolver::new(1);
    assert!(matches!(
        resolver.lookup("invalid\0hostname").await,
        Err(Error::Io(_))
    ));
    available(&resolver, 1).await;
}
