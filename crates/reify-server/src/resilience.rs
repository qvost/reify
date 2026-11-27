//! Bounded origin admission, conservative status retries, and circuit recovery.
use crate::failure;
use http::{HeaderMap, Method, StatusCode};
use reify_core::ReifyError;
use std::{
    collections::{HashMap, hash_map::RandomState},
    hash::BuildHasher,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime},
};
use tokio::{sync::Semaphore, time::Instant};

const SHARDS: usize = 32;
const ORIGINS_PER_SHARD: usize = 128;
const IDLE_TTL: Duration = Duration::from_secs(600);
const REQUEST_BUDGET: Duration = Duration::from_secs(20);
const QUEUE_BUDGET: Duration = Duration::from_secs(3);
const CIRCUIT_COOLDOWN: Duration = Duration::from_secs(5);
const FAILURE_THRESHOLD: u32 = 5;
const MAX_RATE: f64 = 10.0;
const MIN_RATE: f64 = 0.5;
const BURST: f64 = 10.0;

#[derive(Clone)]
pub(crate) struct Resilience(Arc<Inner>);
struct Inner {
    shards: [Mutex<HashMap<String, Arc<Origin>>>; SHARDS],
    hash_builder: RandomState,
    random: AtomicU64,
}
struct Origin {
    state: Mutex<State>,
    waiters: Semaphore,
}
struct State {
    tokens: f64,
    rate: f64,
    updated: Instant,
    last_activity: Instant,
    not_before: Instant,
    deferred_forever: bool,
    failures: u32,
    epoch: u64,
    circuit: Circuit,
}
#[derive(Clone, Copy)]
enum Circuit {
    Closed,
    Open(Instant),
    HalfOpen,
}
enum Admission {
    Granted { epoch: u64, probe: bool },
    Wait(Duration),
    Rejected,
}
enum Outcome {
    Healthy,
    Failed { overloaded: bool, defer: Duration },
}
struct Attempt {
    origin: Arc<Origin>,
    epoch: u64,
    probe: bool,
    settled: bool,
}
/// A successful head is not a successful request until its bounded body completes.
pub(crate) struct Completion {
    attempt: Option<Attempt>,
    deadline: Instant,
}
impl Completion {
    pub(crate) async fn chunk(
        &self,
        response: &mut reqwest::Response,
    ) -> Result<Option<bytes::Bytes>, ()> {
        tokio::time::timeout_at(self.deadline, response.chunk())
            .await
            .map_err(|_| ())?
            .map_err(|_| ())
    }
    pub(crate) fn success(mut self) {
        if let Some(attempt) = self.attempt.take() {
            attempt.finish(Outcome::Healthy);
        }
    }
    pub(crate) fn failure(mut self) {
        if let Some(attempt) = self.attempt.take() {
            attempt.finish(Outcome::Failed {
                overloaded: false,
                defer: Duration::ZERO,
            });
        }
    }
}
impl State {
    fn new(now: Instant) -> Self {
        Self {
            tokens: BURST,
            rate: MAX_RATE,
            updated: now,
            last_activity: now,
            not_before: now,
            deferred_forever: false,
            failures: 0,
            epoch: 0,
            circuit: Circuit::Closed,
        }
    }
    fn admit(&mut self, now: Instant) -> Admission {
        self.last_activity = now;
        self.tokens =
            (self.tokens + now.duration_since(self.updated).as_secs_f64() * self.rate).min(BURST);
        self.updated = now;
        if self.deferred_forever
            || matches!(self.circuit, Circuit::HalfOpen)
            || matches!(self.circuit, Circuit::Open(until) if until > now)
        {
            return Admission::Rejected;
        }
        if self.not_before > now {
            return Admission::Wait(self.not_before - now);
        }
        if self.tokens < 1.0 {
            return Admission::Wait(
                Duration::from_secs_f64((1.0 - self.tokens) / self.rate)
                    .max(Duration::from_nanos(1)),
            );
        }
        let probe = matches!(self.circuit, Circuit::Open(_));
        if probe {
            self.epoch = self.epoch.wrapping_add(1);
            self.circuit = Circuit::HalfOpen;
        }
        self.tokens -= 1.0;
        Admission::Granted {
            epoch: self.epoch,
            probe,
        }
    }
    fn observe(&mut self, epoch: u64, outcome: Outcome, now: Instant) {
        self.last_activity = now;
        // Refill using the OLD rate, not a rate learned from this response.
        self.tokens =
            (self.tokens + now.duration_since(self.updated).as_secs_f64() * self.rate).min(BURST);
        self.updated = now;
        // Even a late overload response must extend a server's Retry-After.
        if let Outcome::Failed {
            overloaded: true,
            defer,
        } = outcome
        {
            self.rate = (self.rate * 0.5).max(MIN_RATE);
            self.tokens = self.tokens.min(1.0);
            if let Some(until) = now.checked_add(defer) {
                self.not_before = self.not_before.max(until);
            } else {
                self.deferred_forever = true;
            }
        }
        // Concurrent successes from before the breaker opened cannot close it.
        if epoch != self.epoch {
            return;
        }
        match outcome {
            Outcome::Healthy => {
                self.failures = 0;
                self.rate = (self.rate + 0.25).min(MAX_RATE);
                self.circuit = Circuit::Closed;
            }
            Outcome::Failed { .. } => {
                self.failures = self.failures.saturating_add(1);
                if self.failures >= FAILURE_THRESHOLD || matches!(self.circuit, Circuit::HalfOpen) {
                    self.epoch = self.epoch.wrapping_add(1);
                    self.circuit = Circuit::Open(now + CIRCUIT_COOLDOWN);
                }
            }
        }
    }
    fn idle(&self, now: Instant) -> bool {
        now.duration_since(self.last_activity) >= IDLE_TTL
            && !self.deferred_forever
            && self.not_before <= now
            && !matches!(self.circuit, Circuit::HalfOpen)
    }
}
impl Attempt {
    fn finish(mut self, outcome: Outcome) {
        if let Ok(mut state) = self.origin.state.lock() {
            state.observe(self.epoch, outcome, Instant::now());
        }
        self.settled = true;
    }
}
impl Drop for Attempt {
    fn drop(&mut self) {
        // Cancellation of a recovery probe must not strand HalfOpen forever.
        if self.probe
            && !self.settled
            && let Ok(mut state) = self.origin.state.lock()
        {
            state.observe(
                self.epoch,
                Outcome::Failed {
                    overloaded: false,
                    defer: Duration::ZERO,
                },
                Instant::now(),
            );
        }
    }
}
impl Resilience {
    pub(crate) fn new() -> Self {
        Self(Arc::new(Inner {
            shards: std::array::from_fn(|_| Mutex::new(HashMap::new())),
            hash_builder: RandomState::new(),
            random: AtomicU64::new(uuid::Uuid::new_v4().as_u128() as u64),
        }))
    }
    fn origin(&self, url: &url::Url) -> Result<Arc<Origin>, ReifyError> {
        let key = url.origin().ascii_serialization();
        let index = self.0.hash_builder.hash_one(&key) as usize % SHARDS;
        let mut shard = self.0.shards[index]
            .lock()
            .map_err(|_| failure("upstream admission state unavailable"))?;
        if let Some(origin) = shard.get(&key) {
            return Ok(Arc::clone(origin));
        }
        if shard.len() >= ORIGINS_PER_SHARD {
            let now = Instant::now();
            shard.retain(|_, origin| {
                Arc::strong_count(origin) != 1
                    || !origin.state.lock().is_ok_and(|state| state.idle(now))
            });
            if shard.len() >= ORIGINS_PER_SHARD {
                return Err(failure("upstream origin admission capacity exceeded"));
            }
        }
        let origin = Arc::new(Origin {
            state: Mutex::new(State::new(Instant::now())),
            waiters: Semaphore::new(64),
        });
        shard.insert(key, Arc::clone(&origin));
        Ok(origin)
    }
    async fn admit(origin: &Arc<Origin>, deadline: Instant) -> Result<Attempt, ReifyError> {
        let _waiting = origin
            .waiters
            .try_acquire()
            .map_err(|_| failure("upstream admission queue is full"))?;
        let queue_deadline = deadline.min(Instant::now() + QUEUE_BUDGET);
        loop {
            let now = Instant::now();
            if now >= queue_deadline {
                return Err(failure("upstream admission deadline exceeded"));
            }
            let decision = origin
                .state
                .lock()
                .map_err(|_| failure("upstream admission state unavailable"))?
                .admit(now);
            match decision {
                Admission::Granted { epoch, probe } => {
                    return Ok(Attempt {
                        origin: Arc::clone(origin),
                        epoch,
                        probe,
                        settled: false,
                    });
                }
                Admission::Rejected => return Err(failure("upstream circuit is open")),
                Admission::Wait(delay) => {
                    let Some(wake) = now.checked_add(delay).filter(|wake| *wake < queue_deadline)
                    else {
                        return Err(failure("upstream admission deadline exceeded"));
                    };
                    tokio::time::sleep_until(wake).await;
                }
            }
        }
    }
    fn backoff(&self, retry: u32) -> Duration {
        // Equal jitter: 50–100 ms, then 100–200 ms. No shared RNG lock.
        let mut value = self
            .0
            .random
            .fetch_add(0x9e3779b97f4a7c15, Ordering::Relaxed);
        value = (value ^ (value >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94d049bb133111eb);
        value ^= value >> 31;
        let half = 50_000_000u64 << retry.min(1);
        Duration::from_nanos(half + value % (half + 1))
    }
    pub(crate) async fn execute(
        &self,
        client: &reify_transport::Client,
        request: reqwest::Request,
        early: reify_transport::EarlyDataPolicy,
    ) -> Result<(reqwest::Response, Completion), ReifyError> {
        self.execute_with_retries(client, request, early, true)
            .await
    }
    pub(crate) async fn execute_once(
        &self,
        client: &reify_transport::Client,
        request: reqwest::Request,
    ) -> Result<(reqwest::Response, Completion), ReifyError> {
        self.execute_with_retries(
            client,
            request,
            reify_transport::EarlyDataPolicy::Disabled,
            false,
        )
        .await
    }
    async fn execute_with_retries(
        &self,
        client: &reify_transport::Client,
        request: reqwest::Request,
        early: reify_transport::EarlyDataPolicy,
        allow_retry: bool,
    ) -> Result<(reqwest::Response, Completion), ReifyError> {
        let origin = self.origin(request.url())?;
        let deadline = Instant::now()
            + request
                .timeout()
                .copied()
                .unwrap_or(REQUEST_BUDGET)
                .min(REQUEST_BUDGET);
        // Only GET/HEAD/OPTIONS with no body are replayed. All synthesized
        // mutations, including idempotent PUT/DELETE, are sent once.
        let retryable = allow_retry
            && matches!(
                *request.method(),
                Method::GET | Method::HEAD | Method::OPTIONS
            )
            && request.body().is_none()
            && !request.headers().contains_key(http::header::UPGRADE);
        let mut pending = request;
        for retry in 0..=2 {
            let attempt = Self::admit(&origin, deadline).await?;
            let backup = if retryable && retry < 2 {
                pending.try_clone()
            } else {
                None
            };
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(failure("upstream execution deadline exceeded"));
            }
            let response =
                match tokio::time::timeout_at(deadline, client.execute(pending, deadline, early))
                    .await
                {
                    Ok(Ok(response)) => response,
                    Ok(Err(error @ ReifyError::CapacityExceeded(_))) => {
                        // Local rejection says nothing about upstream health.
                        // Drop still releases an abandoned recovery probe.
                        drop(attempt);
                        return Err(error);
                    }
                    _ => {
                        attempt.finish(Outcome::Failed {
                            overloaded: false,
                            defer: Duration::ZERO,
                        });
                        return Err(failure("upstream request failed or timed out"));
                    }
                };
            let status = response.status();
            let overloaded = matches!(
                status,
                StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE
            );
            if overloaded || status.is_server_error() {
                let delay = if overloaded {
                    self.backoff(retry)
                        .max(retry_after(response.headers(), SystemTime::now()).unwrap_or_default())
                } else {
                    Duration::ZERO
                };
                attempt.finish(Outcome::Failed {
                    overloaded,
                    defer: delay,
                });
                let circuit_open = origin
                    .state
                    .lock()
                    .map_err(|_| failure("upstream admission state unavailable"))?
                    .circuit_is_open();
                if overloaded
                    && let Some(backup) = backup
                    && let Some(wake) = Instant::now()
                        .checked_add(delay)
                        .filter(|wake| *wake < deadline && delay < QUEUE_BUDGET)
                    && !circuit_open
                {
                    // Discard the bounded-error response without draining an
                    // arbitrary body. Cancellation drops the timer and backup.
                    drop(response);
                    tokio::time::sleep_until(wake).await;
                    pending = backup;
                    continue;
                }
                return Ok((
                    response,
                    Completion {
                        attempt: None,
                        deadline,
                    },
                ));
            }
            return Ok((
                response,
                Completion {
                    attempt: Some(attempt),
                    deadline,
                },
            ));
        }
        Err(failure("upstream retry budget exhausted"))
    }
}
impl State {
    fn circuit_is_open(&self) -> bool {
        !matches!(self.circuit, Circuit::Closed)
    }
}
fn retry_after(headers: &HeaderMap, now: SystemTime) -> Option<Duration> {
    let mut values = headers.get_all(http::header::RETRY_AFTER).iter();
    let value = values.next()?.to_str().ok()?.trim();
    if values.next().is_some() {
        return None;
    }
    if !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()) {
        return value.parse::<u64>().ok().map(Duration::from_secs);
    }
    httpdate::parse_http_date(value)
        .ok()
        .map(|date| date.duration_since(now).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn failure() -> Outcome {
        Outcome::Failed {
            overloaded: false,
            defer: Duration::ZERO,
        }
    }
    fn grant(state: &mut State, now: Instant) -> (u64, bool) {
        match state.admit(now) {
            Admission::Granted { epoch, probe } => (epoch, probe),
            _ => panic!("expected admission"),
        }
    }
    #[test]
    fn bucket_has_a_bounded_burst_and_refills_at_the_previous_rate() {
        let now = Instant::now();
        let mut state = State::new(now);
        for _ in 0..10 {
            assert_eq!(grant(&mut state, now), (0, false));
        }
        assert!(
            matches!(state.admit(now), Admission::Wait(delay) if delay == Duration::from_millis(100))
        );
        assert_eq!(
            grant(&mut state, now + Duration::from_millis(100)),
            (0, false)
        );
        state.observe(
            0,
            Outcome::Failed {
                overloaded: true,
                defer: Duration::ZERO,
            },
            now + Duration::from_millis(200),
        );
        assert_eq!(state.rate, 5.0);
        assert_eq!(state.tokens, 1.0);
        grant(&mut state, now + Duration::from_millis(200));
        assert!(
            matches!(state.admit(now + Duration::from_millis(200)), Admission::Wait(delay) if delay == Duration::from_millis(200))
        );
    }
    #[test]
    fn overload_decreases_rate_with_a_floor_and_health_recovers_it_gradually() {
        let now = Instant::now();
        let mut state = State::new(now);
        for _ in 0..100 {
            state.observe(
                state.epoch,
                Outcome::Failed {
                    overloaded: true,
                    defer: Duration::ZERO,
                },
                now,
            );
        }
        assert_eq!(state.rate, MIN_RATE);
        state.observe(state.epoch, Outcome::Healthy, now);
        assert_eq!(state.rate, MIN_RATE + 0.25);
        for _ in 0..100 {
            state.observe(state.epoch, Outcome::Healthy, now);
        }
        assert_eq!(state.rate, MAX_RATE);
        assert!(state.tokens <= BURST);
    }
    #[test]
    fn breaker_fences_old_successes_and_allows_one_recovery_probe() {
        let now = Instant::now();
        let mut state = State::new(now);
        for _ in 0..FAILURE_THRESHOLD {
            state.observe(0, failure(), now);
        }
        assert!(state.circuit_is_open());
        state.observe(0, Outcome::Healthy, now);
        assert!(state.circuit_is_open());
        assert!(matches!(state.admit(now), Admission::Rejected));
        let then = now + CIRCUIT_COOLDOWN;
        let (epoch, probe) = grant(&mut state, then);
        assert!(probe);
        assert!(matches!(state.admit(then), Admission::Rejected));
        state.observe(epoch, Outcome::Healthy, then);
        assert!(!state.circuit_is_open());
        assert!(!grant(&mut state, then).1);
    }
    #[test]
    fn late_overloads_extend_deferral_without_old_success_reopening_the_breaker() {
        let now = Instant::now();
        let mut state = State::new(now);
        for _ in 0..FAILURE_THRESHOLD {
            state.observe(0, failure(), now);
        }
        state.observe(
            0,
            Outcome::Failed {
                overloaded: true,
                defer: Duration::from_secs(3600),
            },
            now,
        );
        state.observe(0, Outcome::Healthy, now);
        assert!(
            matches!(state.admit(now + Duration::from_secs(30)), Admission::Wait(delay) if delay == Duration::from_secs(3570))
        );
        assert!(!state.idle(now + IDLE_TTL));
    }
    #[tokio::test(start_paused = true)]
    async fn cancelled_recovery_probes_reopen_and_remain_recoverable() {
        let resilience = Resilience::new();
        let origin = resilience
            .origin(&"https://example.test/".parse().unwrap())
            .unwrap();
        origin.state.lock().unwrap().circuit = Circuit::Open(Instant::now());
        let attempt = Resilience::admit(&origin, Instant::now() + REQUEST_BUDGET)
            .await
            .unwrap();
        assert!(attempt.probe);
        drop(attempt);
        assert!(
            Resilience::admit(&origin, Instant::now() + REQUEST_BUDGET)
                .await
                .is_err()
        );
        tokio::time::advance(CIRCUIT_COOLDOWN).await;
        let attempt = Resilience::admit(&origin, Instant::now() + REQUEST_BUDGET)
            .await
            .unwrap();
        Completion {
            attempt: Some(attempt),
            deadline: Instant::now() + REQUEST_BUDGET,
        }
        .success();
        assert!(!origin.state.lock().unwrap().circuit_is_open());
    }
    #[tokio::test(start_paused = true)]
    async fn queue_capacity_deadlines_and_cancellation_are_bounded() {
        let resilience = Resilience::new();
        let origin = resilience
            .origin(&"https://example.test/".parse().unwrap())
            .unwrap();
        let permit = origin.waiters.try_acquire_many(64).unwrap();
        assert!(
            Resilience::admit(&origin, Instant::now() + REQUEST_BUDGET)
                .await
                .is_err()
        );
        drop(permit);
        origin.state.lock().unwrap().tokens = 0.0;
        let copy = Arc::clone(&origin);
        let task =
            tokio::spawn(
                async move { Resilience::admit(&copy, Instant::now() + REQUEST_BUDGET).await },
            );
        tokio::task::yield_now().await;
        assert_eq!(origin.waiters.available_permits(), 63);
        task.abort();
        match task.await {
            Err(error) => assert!(error.is_cancelled()),
            Ok(_) => panic!("admission should have been cancelled"),
        }
        assert_eq!(origin.waiters.available_permits(), 64);
        let before = Instant::now();
        assert!(
            Resilience::admit(&origin, before + Duration::from_millis(50))
                .await
                .is_err()
        );
        assert_eq!(Instant::now(), before);
        tokio::time::advance(Duration::from_millis(100)).await;
        assert!(
            Resilience::admit(&origin, Instant::now() + REQUEST_BUDGET)
                .await
                .is_ok()
        );
    }
    #[test]
    fn retry_after_parses_dates_seconds_and_rejects_ambiguous_malformed_values() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        let mut headers = HeaderMap::new();
        for bad in ["", "-1", "+1", "0.5", "soon", "18446744073709551616"] {
            headers.insert(http::header::RETRY_AFTER, bad.parse().unwrap());
            assert_eq!(retry_after(&headers, now), None, "{bad}");
        }
        headers.insert(http::header::RETRY_AFTER, "17".parse().unwrap());
        assert_eq!(retry_after(&headers, now), Some(Duration::from_secs(17)));
        headers.insert(
            http::header::RETRY_AFTER,
            httpdate::fmt_http_date(now + Duration::from_secs(20))
                .parse()
                .unwrap(),
        );
        assert_eq!(retry_after(&headers, now), Some(Duration::from_secs(20)));
        assert_eq!(
            retry_after(&headers, now + Duration::from_secs(30)),
            Some(Duration::ZERO)
        );
        headers.append(http::header::RETRY_AFTER, "3".parse().unwrap());
        assert_eq!(retry_after(&headers, now), None);
    }
    #[test]
    fn equal_jitter_stays_in_each_exponential_window_and_varies() {
        let resilience = Resilience::new();
        let mut values = std::collections::HashSet::new();
        for retry in 0..2 {
            let low = Duration::from_millis(50 << retry);
            let high = Duration::from_millis(100 << retry);
            for _ in 0..100 {
                let delay = resilience.backoff(retry);
                assert!((low..=high).contains(&delay));
                values.insert(delay);
            }
        }
        assert!(values.len() > 100);
    }
    #[tokio::test]
    async fn local_stream_saturation_does_not_open_a_healthy_upstream_circuit() {
        use axum::response::IntoResponse;
        use futures_util::StreamExt;
        use std::sync::atomic::AtomicUsize;

        let calls = Arc::new(AtomicUsize::new(0));
        let held_calls = Arc::clone(&calls);
        let healthy_calls = Arc::clone(&calls);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            axum::serve(
                listener,
                axum::Router::new()
                    .route(
                        "/hold",
                        axum::routing::get(move || {
                            held_calls.fetch_add(1, Ordering::SeqCst);
                            async {
                                let chunks = futures_util::stream::once(async {
                                    Ok::<_, std::io::Error>(bytes::Bytes::from_static(b"partial"))
                                })
                                .chain(futures_util::stream::pending());
                                axum::body::Body::from_stream(chunks).into_response()
                            }
                        }),
                    )
                    .route(
                        "/",
                        axum::routing::get(move || {
                            healthy_calls.fetch_add(1, Ordering::SeqCst);
                            async { "ok" }
                        }),
                    ),
            )
            .await
            .unwrap();
        });
        let client = reify_transport::Client::builder().build().unwrap();
        let mut held = Vec::new();
        // Real pending response bodies retain all 32 per-origin stream leases.
        for _ in 0..32 {
            held.push(
                client
                    .execute(
                        client.get(format!("{url}hold")).build().unwrap(),
                        Instant::now() + REQUEST_BUDGET,
                        reify_transport::EarlyDataPolicy::Disabled,
                    )
                    .await
                    .unwrap(),
            );
        }
        assert_eq!(calls.load(Ordering::SeqCst), 32);
        let resilience = Resilience::new();
        let origin = resilience.origin(&url.parse().unwrap()).unwrap();
        for _ in 0..FAILURE_THRESHOLD {
            let result = resilience
                .execute(
                    &client,
                    client.get(&url).build().unwrap(),
                    reify_transport::EarlyDataPolicy::Disabled,
                )
                .await;
            assert!(matches!(result, Err(ReifyError::CapacityExceeded(_))));
        }
        assert_eq!(calls.load(Ordering::SeqCst), 32);
        {
            let state = origin.state.lock().unwrap();
            assert_eq!(
                state.failures, 0,
                "local rejection is not upstream evidence"
            );
            assert!(!state.circuit_is_open());
        }
        // Rejection must not erase genuine earlier failures either.
        origin.state.lock().unwrap().failures = FAILURE_THRESHOLD - 1;
        assert!(matches!(
            resilience
                .execute(
                    &client,
                    client.get(&url).build().unwrap(),
                    reify_transport::EarlyDataPolicy::Disabled,
                )
                .await,
            Err(ReifyError::CapacityExceeded(_))
        ));
        assert_eq!(origin.state.lock().unwrap().failures, FAILURE_THRESHOLD - 1);
        drop(held.pop());
        let (response, completion) = resilience
            .execute(
                &client,
                client.get(&url).build().unwrap(),
                reify_transport::EarlyDataPolicy::Disabled,
            )
            .await
            .unwrap();
        assert_eq!(response.text().await.unwrap(), "ok");
        completion.success();
        assert_eq!(calls.load(Ordering::SeqCst), 33);
        {
            let state = origin.state.lock().unwrap();
            assert_eq!(state.failures, 0);
            assert!(!state.circuit_is_open());
        }
        drop(held);
        task.abort();
    }
    #[tokio::test]
    async fn response_body_uses_the_original_deadline_after_retry_backoff() {
        use axum::response::IntoResponse;
        use futures_util::StreamExt;
        use std::sync::atomic::AtomicUsize;
        let calls = Arc::new(AtomicUsize::new(0));
        let copy = Arc::clone(&calls);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            axum::serve(
                listener,
                axum::Router::new().route(
                    "/",
                    axum::routing::get(move || {
                        let calls = Arc::clone(&copy);
                        async move {
                            if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                                (StatusCode::SERVICE_UNAVAILABLE, "busy").into_response()
                            } else {
                                let chunks = futures_util::stream::once(async {
                                    Ok::<_, std::io::Error>(bytes::Bytes::from_static(b"partial"))
                                })
                                .chain(futures_util::stream::pending());
                                axum::body::Body::from_stream(chunks).into_response()
                            }
                        }
                    }),
                ),
            )
            .await
            .unwrap();
        });
        let client = reify_transport::Client::builder().build().unwrap();
        let request = client
            .get(&url)
            .timeout(Duration::from_secs(2))
            .build()
            .unwrap();
        let (mut response, completion) = Resilience::new()
            .execute(&client, request, reify_transport::EarlyDataPolicy::Disabled)
            .await
            .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(
            completion.chunk(&mut response).await.unwrap().unwrap(),
            "partial"
        );
        tokio::time::pause();
        tokio::time::advance(
            completion
                .deadline
                .saturating_duration_since(Instant::now())
                + Duration::from_millis(2),
        )
        .await;
        let now = Instant::now();
        assert!(completion.chunk(&mut response).await.is_err());
        assert_eq!(
            Instant::now(),
            now,
            "the second request's fresh timeout must not extend the first deadline"
        );
        completion.failure();
        task.abort();
    }
    #[tokio::test(start_paused = true)]
    async fn origin_registry_has_strict_capacity_scope_and_idle_reclamation() {
        let resilience = Resilience::new();
        let url: url::Url = "https://example.test/path".parse().unwrap();
        let origin = resilience.origin(&url).unwrap();
        assert!(Arc::ptr_eq(
            &origin,
            &resilience.origin(&url.join("/other").unwrap()).unwrap()
        ));
        assert!(!Arc::ptr_eq(
            &origin,
            &resilience
                .origin(&"https://example.test:444/".parse().unwrap())
                .unwrap()
        ));
        assert!(!Arc::ptr_eq(
            &origin,
            &resilience
                .origin(&"http://example.test/".parse().unwrap())
                .unwrap()
        ));
        let mut rejected = 0;
        for i in 0..10_000 {
            if resilience
                .origin(&format!("https://h{i}.test/").parse().unwrap())
                .is_err()
            {
                rejected += 1;
            }
        }
        let retained: usize = resilience
            .0
            .shards
            .iter()
            .map(|s| s.lock().unwrap().len())
            .sum();
        assert_eq!(retained, SHARDS * ORIGINS_PER_SHARD);
        assert!(rejected > 0);
        tokio::time::advance(IDLE_TTL).await;
        for i in 0..100 {
            assert!(
                resilience
                    .origin(&format!("https://new{i}.test/").parse().unwrap())
                    .is_ok()
            );
        }
        assert!(Arc::ptr_eq(&origin, &resilience.origin(&url).unwrap()));
        let retained: usize = resilience
            .0
            .shards
            .iter()
            .map(|s| s.lock().unwrap().len())
            .sum();
        assert!(retained <= SHARDS * ORIGINS_PER_SHARD);
    }
    #[test]
    #[ignore = "release-only origin admission benchmark"]
    fn benchmark_origin_admission() {
        let resilience = Resilience::new();
        let url: url::Url = "https://example.test/".parse().unwrap();
        drop(resilience.origin(&url).unwrap());
        let clock = Instant::now();
        let iterations = 100_000u32;
        let start = std::time::Instant::now();
        for i in 0..iterations {
            let origin = resilience.origin(&url).unwrap();
            let mut state = origin.state.lock().unwrap();
            let now = clock + Duration::from_millis(u64::from(i) * 100);
            let (epoch, probe) = grant(&mut state, now);
            assert!(!probe);
            state.observe(epoch, Outcome::Healthy, now);
            std::hint::black_box(&*state);
        }
        println!(
            "origin_admission mean_ns={} iterations={iterations} errors=0 scope=origin_lookup_hash_mutex_bucket_circuit excludes=network_timers_queue synthetic_clock_step_ms=100",
            start.elapsed().as_nanos() / u128::from(iterations)
        );
    }
}
