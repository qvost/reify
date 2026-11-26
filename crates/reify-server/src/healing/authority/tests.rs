use super::*;

#[test]
fn default_capacity_counts_active_and_cooling_reservations_together() {
    let mut registry = AuthorityRegistry::new(Duration::from_secs(30));
    let now = Instant::now();
    assert_eq!(registry.capacity, 256);
    for index in 0..256 {
        let name = format!("host-{index}.test:None");
        assert!(registry.reserve(&name, now));
        if index % 2 == 0 {
            registry.complete(&name, now);
        }
    }
    assert_eq!(registry.entries.len(), 256);
    assert!(!registry.reserve("overflow.test:None", now));
    assert!(registry.reserve("new.test:None", now + Duration::from_secs(30)));
    assert_eq!(registry.entries.len(), 129);
    assert!(!registry.reserve("host-1.test:None", now + Duration::from_secs(60)));
}

#[test]
fn active_authorities_are_never_pruned_to_admit_a_new_authority() {
    let mut registry = AuthorityRegistry::bounded(1, Duration::from_secs(1));
    let now = Instant::now();
    assert!(registry.reserve("active", now));
    assert!(!registry.reserve("active", now));
    assert!(!registry.reserve("other", now + Duration::from_secs(86_400)));
    assert_eq!(registry.entries.len(), 1);
    assert!(matches!(
        registry.entries.get("active"),
        Some(Phase::Active)
    ));
}

#[test]
fn cooldown_begins_at_completion_and_reopens_at_its_exact_boundary() {
    let mut registry = AuthorityRegistry::bounded(1, Duration::from_secs(5));
    let now = Instant::now();
    assert!(registry.reserve("host", now));
    registry.complete("host", now + Duration::from_secs(100));
    assert!(!registry.reserve(
        "host",
        now + Duration::from_secs(105) - Duration::from_nanos(1)
    ));
    assert!(registry.reserve("host", now + Duration::from_secs(105)));
    assert_eq!(registry.entries.len(), 1);
}

#[test]
fn unknown_and_duplicate_completions_neither_insert_nor_extend_cooldown() {
    let mut registry = AuthorityRegistry::bounded(1, Duration::from_secs(5));
    let now = Instant::now();
    registry.complete("unknown", now);
    assert!(registry.entries.is_empty());
    assert!(registry.reserve("host", now));
    registry.complete("host", now);
    registry.complete("host", now + Duration::from_secs(4));
    assert!(registry.reserve("host", now + Duration::from_secs(5)));
}

#[test]
fn new_admission_prunes_only_expired_cooldowns() {
    let mut registry = AuthorityRegistry::bounded(3, Duration::from_secs(5));
    let now = Instant::now();
    assert!(registry.reserve("active", now));
    assert!(registry.reserve("expired", now));
    registry.complete("expired", now);
    assert!(registry.reserve("cooling", now));
    registry.complete("cooling", now + Duration::from_secs(2));
    assert!(registry.reserve("new", now + Duration::from_secs(5)));
    assert_eq!(registry.entries.len(), 3);
    assert!(!registry.entries.contains_key("expired"));
    assert!(matches!(
        registry.entries.get("active"),
        Some(Phase::Active)
    ));
    assert!(matches!(
        registry.entries.get("cooling"),
        Some(Phase::Cooling(_))
    ));
    assert!(!registry.reserve("cooling", now + Duration::from_secs(5)));
}

#[test]
fn full_registry_does_not_evict_an_unexpired_authority() {
    let mut registry = AuthorityRegistry::bounded(2, Duration::from_secs(10));
    let now = Instant::now();
    assert!(registry.reserve("first", now));
    assert!(registry.reserve("second", now));
    registry.complete("second", now);
    assert!(!registry.reserve("extra", now + Duration::from_secs(1)));
    registry.complete("first", now + Duration::from_secs(1));
    assert!(!registry.reserve("extra", now + Duration::from_secs(9)));
    assert!(registry.reserve("extra", now + Duration::from_secs(10)));
    assert!(registry.entries.contains_key("first"));
    assert!(!registry.entries.contains_key("second"));
    assert_eq!(registry.entries.len(), 2);
}

#[test]
fn expired_authority_can_reuse_its_slot_in_a_full_registry() {
    let mut registry = AuthorityRegistry::bounded(1, Duration::from_secs(10));
    let now = Instant::now();
    assert!(registry.reserve("host", now));
    registry.complete("host", now);
    assert!(registry.reserve("host", now + Duration::from_secs(10)));
    assert_eq!(registry.entries.len(), 1);
    assert!(!registry.reserve("other", now + Duration::from_secs(100)));
}

#[test]
fn zero_cooldown_still_excludes_active_jobs() {
    let mut registry = AuthorityRegistry::bounded(1, Duration::ZERO);
    let now = Instant::now();
    assert!(registry.reserve("host", now));
    assert!(!registry.reserve("host", now));
    assert!(!registry.reserve("other", now));
    registry.complete("host", now);
    assert!(registry.reserve("other", now));
    registry.complete("other", now);
    assert!(registry.reserve("other", now));
}

#[test]
fn backward_clock_inputs_and_extreme_cooldowns_fail_closed_without_overflow() {
    let now = Instant::now();
    let mut registry = AuthorityRegistry::bounded(1, Duration::from_secs(5));
    assert!(registry.reserve("host", now));
    registry.complete("host", now + Duration::from_secs(5));
    assert!(!registry.reserve("host", now));
    assert!(!registry.reserve("other", now));
    assert!(registry.reserve("host", now + Duration::from_secs(10)));
    let mut registry = AuthorityRegistry::bounded(1, Duration::MAX);
    assert!(registry.reserve("host", now));
    registry.complete("host", now);
    assert!(!registry.reserve("other", now + Duration::from_secs(86_400)));
}

#[test]
fn distinct_authority_churn_retains_only_the_finite_window() {
    let mut registry = AuthorityRegistry::bounded(4, Duration::from_secs(4));
    let start = Instant::now();
    for index in 0..10_000 {
        let name = format!("host-{index}");
        let now = start + Duration::from_secs(index);
        assert!(registry.reserve(&name, now));
        registry.complete(&name, now);
        assert!(registry.entries.len() <= 4);
    }
    assert_eq!(registry.entries.len(), 4);
}

#[test]
#[ignore = "opt-in release benchmark of bounded authority bookkeeping, model clock"]
fn benchmark_authority_churn_at_capacity() {
    const ITERATIONS: usize = 100_000;
    let mut registry = AuthorityRegistry::new(Duration::from_nanos(256));
    let start = Instant::now();
    for index in 0..256 {
        let name = format!("host-{index}.test:None");
        let now = start + Duration::from_nanos(index);
        assert!(registry.reserve(&name, now));
        registry.complete(&name, now);
    }
    assert!(!registry.reserve("extra.test:None", start + Duration::from_nanos(255)));
    let timer = std::time::Instant::now();
    for index in 256..ITERATIONS + 256 {
        let name = format!("host-{index}.test:None");
        let now = start + Duration::from_nanos(index as u64);
        assert!(registry.reserve(&name, now));
        registry.complete(&name, now);
        assert_eq!(registry.entries.len(), 256);
    }
    println!(
        "authority_churn_ns_per_iteration={} iterations={ITERATIONS} entries=256 expected_rejections=1 errors=0",
        timer.elapsed().as_nanos() / ITERATIONS as u128
    );
}
