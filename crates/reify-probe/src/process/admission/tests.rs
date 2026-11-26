use super::*;
use std::sync::{Barrier, mpsc};

#[test]
fn admission_and_cleanup_need_no_async_runtime() {
    assert!(tokio::runtime::Handle::try_current().is_err());
    let owners = Arc::new(Registry::new(1));
    owners.wait(Duration::MAX).unwrap();
    let lease = owners.reserve().unwrap();
    assert!(matches!(
        owners.reserve(),
        Err(ReifyError::CapacityExceeded(_))
    ));
    assert!(owners.wait(Duration::ZERO).is_err());
    drop(lease);
    owners.wait(Duration::MAX).unwrap();
}

#[test]
fn zero_capacity_rejects_without_counting_any_owner() {
    let owners = Arc::new(Registry::new(0));
    assert!(matches!(
        owners.reserve(),
        Err(ReifyError::CapacityExceeded(_))
    ));
    assert_eq!(owners.state.lock().unwrap().active, 0);
    owners.wait(Duration::ZERO).unwrap();
}

#[test]
fn reservations_share_capacity_across_clones_and_release_once() {
    let owners = Arc::new(Registry::new(2));
    let other = owners.clone();
    let first = owners.reserve().unwrap();
    let second = other.reserve().unwrap();
    assert!(owners.reserve().is_err());
    assert_eq!(owners.state.lock().unwrap().active, 2);
    drop(first);
    let replacement = other.reserve().unwrap();
    assert_eq!(owners.state.lock().unwrap().active, 2);
    drop(second);
    assert!(owners.wait(Duration::ZERO).is_err());
    drop(replacement);
    owners.wait(Duration::ZERO).unwrap();
    assert_eq!(Arc::strong_count(&owners), 2);
}

#[test]
fn concurrent_reservations_never_exceed_shared_capacity() {
    let owners = Arc::new(Registry::new(4));
    let release = Arc::new(Barrier::new(33));
    let (send, received) = mpsc::channel();
    let mut threads = Vec::new();
    for _ in 0..32 {
        let owners = owners.clone();
        let release = release.clone();
        let send = send.clone();
        threads.push(std::thread::spawn(move || {
            let lease = owners.reserve();
            send.send(lease.is_ok()).unwrap();
            release.wait();
            drop(lease);
        }));
    }
    let accepted = (0..32)
        .filter(|_| received.recv_timeout(Duration::from_secs(5)).unwrap())
        .count();
    assert_eq!(accepted, 4);
    assert_eq!(owners.state.lock().unwrap().active, 4);
    release.wait();
    for thread in threads {
        thread.join().unwrap();
    }
    owners.wait(Duration::ZERO).unwrap();
}

#[test]
fn waiters_observe_completion_without_an_async_runtime_or_lost_notification() {
    let owners = Arc::new(Registry::new(2));
    let first = owners.reserve().unwrap();
    let second = owners.reserve().unwrap();
    let ready = Arc::new(Barrier::new(9));
    let mut threads = Vec::new();
    for _ in 0..8 {
        let owners = owners.clone();
        let ready = ready.clone();
        threads.push(std::thread::spawn(move || {
            ready.wait();
            owners.wait(Duration::from_secs(5))
        }));
    }
    ready.wait();
    drop(first);
    owners.completed.notify_all();
    assert!(owners.wait(Duration::ZERO).is_err());
    drop(second);
    for thread in threads {
        thread.join().unwrap().unwrap();
    }
}

#[test]
fn zero_and_unrepresentable_waits_do_not_forget_live_reservations() {
    let owners = Arc::new(Registry::new(1));
    let lease = owners.reserve().unwrap();
    assert!(owners.wait(Duration::ZERO).is_err());
    assert!(
        owners
            .wait(Duration::MAX)
            .unwrap_err()
            .to_string()
            .contains("unsupported wait")
    );
    assert!(owners.reserve().is_err());
    drop(lease);
    owners.wait(Duration::MAX).unwrap();
}

#[test]
fn cleanup_failure_quarantines_capacity_and_wakes_waiters() {
    let owners = Arc::new(Registry::new(2));
    let mut failed = owners.reserve().unwrap();
    let active = owners.reserve().unwrap();
    failed.quarantine();
    failed.quarantine();
    let (started, ready) = mpsc::channel();
    let waiting = owners.clone();
    let waiter = std::thread::spawn(move || {
        started.send(()).unwrap();
        waiting.wait(Duration::from_secs(5))
    });
    ready.recv_timeout(Duration::from_secs(5)).unwrap();
    drop(failed);
    assert!(
        waiter
            .join()
            .unwrap()
            .unwrap_err()
            .to_string()
            .contains("quarantined")
    );
    assert!(
        owners
            .wait(Duration::MAX)
            .unwrap_err()
            .to_string()
            .contains("quarantined")
    );
    assert!(owners.reserve().is_err());
    drop(active);
    let state = owners.state.lock().unwrap();
    assert_eq!((state.active, state.quarantined), (0, 1));
    drop(state);
    // Exactly one slot remains quarantined; the other can be reused.
    let replacement = owners.reserve().unwrap();
    assert!(owners.reserve().is_err());
    drop(replacement);
    assert!(owners.wait(Duration::ZERO).is_err());
}

#[test]
fn poisoned_state_rejects_new_work_but_existing_lease_drop_does_not_panic() {
    let owners = Arc::new(Registry::new(1));
    let lease = owners.reserve().unwrap();
    let worker = owners.clone();
    assert!(
        std::thread::spawn(move || {
            let _guard = worker.state.lock().unwrap();
            panic!("fixture registry poison");
        })
        .join()
        .is_err()
    );
    assert!(matches!(
        owners.reserve(),
        Err(ReifyError::ExecutionError(_))
    ));
    assert!(matches!(
        owners.wait(Duration::ZERO),
        Err(ReifyError::ExecutionError(_))
    ));
    drop(lease);
    assert_eq!(owners.state.lock().err().unwrap().into_inner().active, 0);
    assert!(owners.state.is_poisoned());
}

#[test]
#[ignore = "opt-in release benchmark of process ownership reservation/release at capacity"]
fn benchmark_process_reservations() {
    const ITERATIONS: usize = 100_000;
    let owners = Arc::new(Registry::new(64));
    let mut retained = (0..64)
        .map(|_| owners.reserve().unwrap())
        .collect::<Vec<_>>();
    assert!(matches!(
        owners.reserve(),
        Err(ReifyError::CapacityExceeded(_))
    ));
    drop(retained.pop());
    let started = Instant::now();
    for _ in 0..ITERATIONS {
        let lease = owners.reserve().unwrap();
        drop(std::hint::black_box(lease));
    }
    let elapsed = started.elapsed();
    assert_eq!(owners.state.lock().unwrap().active, 63);
    drop(retained);
    owners.wait(Duration::ZERO).unwrap();
    println!(
        "process_reservation_ns_per_cycle={} iterations={ITERATIONS} capacity=64 retained=63 expected_rejections=1 errors=0",
        elapsed.as_nanos() / ITERATIONS as u128
    );
}
