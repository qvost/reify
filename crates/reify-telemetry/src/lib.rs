//! Optional OpenTelemetry export and bounded-cardinality Reify measurements.
#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::todo,
        clippy::unimplemented,
        clippy::unreachable
    )
)]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

use opentelemetry::{KeyValue, metrics::MeterProvider, trace::TracerProvider};
use opentelemetry_otlp::{Protocol, WithExportConfig};
use opentelemetry_sdk::{
    Resource,
    metrics::{PeriodicReader, SdkMeterProvider},
    trace::SdkTracerProvider,
};
use prometheus::{Encoder, Registry, TextEncoder};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tracing_subscriber::registry::LookupSpan;
use url::Url;

/// Why a compiled mount was or was not taken from the server cache.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MountCacheOutcome {
    /// A previously compiled mount was reused.
    Hit,
    /// No compiled mount was available and compilation was requested.
    Miss,
    /// A fresh mount explicitly bypassed cached mounts.
    Bypass,
}

/// Result of selecting an upstream response-cache entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResponseCacheOutcome {
    /// A fresh cached response was reused.
    Hit,
    /// An upstream exchange was needed.
    Miss,
    /// A stale response was served while a background refresh ran.
    Stale,
    /// This request was not eligible for response caching.
    Bypass,
}

/// Result of one local upstream admission attempt, before transport execution.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdmissionOutcome {
    /// A token was granted and the FIFO turn ended.
    Admitted,
    /// Admission could not complete within its existing deadline.
    DeadlineExceeded,
    /// All waiter permits were occupied.
    QueueFull,
    /// The circuit was open or a recovery probe was already in progress.
    CircuitOpen,
    /// The caller dropped admission while waiting for a turn or token.
    Cancelled,
    /// The local origin registry had no available capacity.
    OriginCapacity,
    /// An admission state mutex was poisoned.
    StateUnavailable,
}

/// Compilation stage whose elapsed time is measured.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompileStage {
    /// Work from a cold mount request through compiled-app installation.
    ColdMount,
    /// Browser/network discovery performed by a live builder.
    Capture,
    /// Synthesis of typed tools from captured API traffic.
    Synthesis,
}

/// Negotiated upstream HTTP protocol.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HttpProtocol {
    /// HTTP/1.x.
    H1,
    /// HTTP/2.
    H2,
    /// HTTP/3.
    H3,
    /// No HTTP response was available to determine the protocol.
    Unknown,
}

/// Fixed set of spans emitted by Reify instrumentation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpanOperation {
    /// Cold application mount and compilation.
    ColdMount,
    /// Tool synthesis.
    Synthesis,
    /// Upstream response cache lookup and response selection.
    ResponseCache,
    /// Background stale-while-revalidate request.
    Revalidation,
    /// Upstream HTTP dispatch.
    Dispatch,
    /// Low-level HTTP transport dispatch.
    Transport,
}

impl SpanOperation {
    const fn as_str(self) -> &'static str {
        match self {
            Self::ColdMount => "cold_mount",
            Self::Synthesis => "synthesis",
            Self::ResponseCache => "response_cache",
            Self::Revalidation => "response_revalidation",
            Self::Dispatch => "dispatch",
            Self::Transport => "transport",
        }
    }
}

#[derive(Clone, Default)]
/// Cloneable handle for one isolated set of OpenTelemetry providers.
pub struct ReifyTelemetry(Option<Arc<Inner>>);

struct Inner {
    tracer_provider: SdkTracerProvider,
    meter_provider: SdkMeterProvider,
    registry: Registry,
    instruments: Instruments,
    shutdown: AtomicBool,
}

struct Instruments {
    mount_cache: opentelemetry::metrics::Counter<u64>,
    cold_mount: opentelemetry::metrics::Histogram<f64>,
    capture: opentelemetry::metrics::Histogram<f64>,
    synthesis: opentelemetry::metrics::Histogram<f64>,
    response_cache: opentelemetry::metrics::Counter<u64>,
    revalidation: opentelemetry::metrics::Counter<u64>,
    protocol: opentelemetry::metrics::Counter<u64>,
    dispatch: opentelemetry::metrics::Histogram<f64>,
    admission: opentelemetry::metrics::Counter<u64>,
    admission_wait: opentelemetry::metrics::Histogram<f64>,
}

impl ReifyTelemetry {
    /// Construct exporters for an OTLP/HTTP base endpoint. The endpoint is
    /// validated and `/v1/traces` and `/v1/metrics` are appended automatically.
    pub fn new(endpoint: &str) -> Result<Self, reify_core::ReifyError> {
        let endpoint = validate_endpoint(endpoint)?;
        let traces = signal_endpoint(&endpoint, "v1/traces");
        let metrics = signal_endpoint(&endpoint, "v1/metrics");
        let resource = Resource::builder_empty()
            .with_service_name("reify")
            .with_attributes([KeyValue::new("service.version", env!("CARGO_PKG_VERSION"))])
            .build();

        let trace_exporter = opentelemetry_otlp::SpanExporter::builder()
            .with_http()
            .with_protocol(Protocol::HttpBinary)
            .with_endpoint(traces)
            .with_timeout(Duration::from_secs(5))
            .build()
            .map_err(|_| failure("cannot configure OTLP trace exporter"))?;
        let tracer_provider = SdkTracerProvider::builder()
            .with_resource(resource.clone())
            .with_batch_exporter(trace_exporter)
            .build();

        let metric_exporter = opentelemetry_otlp::MetricExporter::builder()
            .with_http()
            .with_protocol(Protocol::HttpBinary)
            .with_endpoint(metrics)
            .with_timeout(Duration::from_secs(5))
            .build()
            .map_err(|_| failure("cannot configure OTLP metrics exporter"))?;
        let otlp_reader = PeriodicReader::builder(metric_exporter)
            .with_interval(Duration::from_secs(15))
            .build();
        let registry = Registry::new();
        let prometheus_reader = opentelemetry_prometheus::exporter()
            .with_registry(registry.clone())
            .build()
            .map_err(|_| failure("cannot configure Prometheus metrics exporter"))?;
        let meter_provider = SdkMeterProvider::builder()
            .with_resource(resource)
            .with_reader(otlp_reader)
            .with_reader(prometheus_reader)
            .build();
        let meter = meter_provider.meter("reify");
        let instruments = Instruments {
            mount_cache: meter
                .u64_counter("reify.mount.cache")
                .with_description("Mount cache outcomes")
                .build(),
            cold_mount: meter
                .f64_histogram("reify.mount.cold.duration")
                .with_unit("s")
                .with_description("Cold mount compilation and installation duration")
                .build(),
            capture: meter
                .f64_histogram("reify.capture.duration")
                .with_unit("s")
                .with_description("Live browser capture duration")
                .build(),
            synthesis: meter
                .f64_histogram("reify.synthesis.duration")
                .with_unit("s")
                .with_description("Typed tool synthesis duration")
                .build(),
            response_cache: meter
                .u64_counter("reify.response.cache")
                .with_description("Upstream response cache outcomes")
                .build(),
            revalidation: meter
                .u64_counter("reify.response.revalidation")
                .with_description("Background stale response revalidation outcomes")
                .build(),
            protocol: meter
                .u64_counter("reify.transport.protocol")
                .with_description("Negotiated upstream HTTP protocol outcomes")
                .build(),
            dispatch: meter
                .f64_histogram("reify.dispatch.duration")
                .with_unit("s")
                .with_description("Upstream HTTP dispatch duration through response headers")
                .build(),
            admission: meter
                .u64_counter("reify.upstream.admission")
                .with_description("Local upstream admission attempt outcomes")
                .build(),
            admission_wait: meter
                .f64_histogram("reify.upstream.admission.wait")
                .with_unit("s")
                .with_boundaries(vec![0.0, 0.01, 0.05, 0.1, 0.25, 0.5, 1.0, 2.0, 3.0])
                .with_description(
                    "Local admission elapsed wait before upstream transport execution",
                )
                .build(),
        };

        Ok(Self(Some(Arc::new(Inner {
            tracer_provider,
            meter_provider,
            registry,
            instruments,
            shutdown: AtomicBool::new(false),
        }))))
    }

    /// Return whether exporters and instruments are configured.
    pub fn is_enabled(&self) -> bool {
        self.0.is_some()
    }

    /// Build a tracing layer backed by this handle's provider without changing
    /// the process-global OpenTelemetry provider.
    pub fn tracing_layer<S>(
        &self,
    ) -> Option<impl tracing_subscriber::Layer<S> + Send + Sync + 'static>
    where
        S: tracing::Subscriber + for<'span> LookupSpan<'span> + Send + Sync,
    {
        self.0.as_ref().map(|inner| {
            tracing_opentelemetry::layer().with_tracer(inner.tracer_provider.tracer("reify"))
        })
    }

    /// Create a fixed-name span when enabled. The disabled handle allocates no
    /// span and does not consult a subscriber.
    pub fn span(&self, operation: SpanOperation) -> Option<tracing::Span> {
        self.0
            .as_ref()
            .map(|_| tracing::info_span!("reify.operation", operation = operation.as_str()))
    }

    /// Record one mount cache outcome.
    pub fn record_mount_cache(&self, outcome: MountCacheOutcome) {
        if let Some(inner) = &self.0 {
            inner
                .instruments
                .mount_cache
                .add(1, &[KeyValue::new("outcome", mount_outcome(outcome))]);
        }
    }

    /// Record one compilation-stage duration and its result.
    pub fn record_compile(&self, stage: CompileStage, elapsed: Duration, success: bool) {
        if let Some(inner) = &self.0 {
            let outcome = if success { "success" } else { "error" };
            let seconds = elapsed.as_secs_f64();
            let attributes = [KeyValue::new("outcome", outcome)];
            match stage {
                CompileStage::ColdMount => {
                    inner.instruments.cold_mount.record(seconds, &attributes)
                }
                CompileStage::Capture => inner.instruments.capture.record(seconds, &attributes),
                CompileStage::Synthesis => inner.instruments.synthesis.record(seconds, &attributes),
            }
        }
    }

    /// Record one upstream response cache decision.
    pub fn record_response_cache(&self, outcome: ResponseCacheOutcome) {
        if let Some(inner) = &self.0 {
            inner.instruments.response_cache.add(
                1,
                &[KeyValue::new("outcome", response_cache_outcome(outcome))],
            );
        }
    }

    /// Record a background stale-response refresh result.
    pub fn record_revalidation(&self, success: bool) {
        if let Some(inner) = &self.0 {
            inner.instruments.revalidation.add(
                1,
                &[KeyValue::new(
                    "outcome",
                    if success { "success" } else { "error" },
                )],
            );
        }
    }

    /// Record dispatch latency and the final negotiated HTTP protocol.
    pub fn record_dispatch(&self, protocol: HttpProtocol, elapsed: Duration, success: bool) {
        if let Some(inner) = &self.0 {
            let protocol = protocol.as_str();
            let outcome = if success { "success" } else { "error" };
            inner.instruments.protocol.add(
                1,
                &[
                    KeyValue::new("protocol", protocol),
                    KeyValue::new("outcome", outcome),
                ],
            );
            inner.instruments.dispatch.record(
                elapsed.as_secs_f64(),
                &[
                    KeyValue::new("protocol", protocol),
                    KeyValue::new("outcome", outcome),
                ],
            );
        }
    }

    /// Record one completed local admission attempt and its elapsed wait.
    /// Retries have separate attempts. Transport and response work are excluded.
    pub fn record_admission(&self, outcome: AdmissionOutcome, elapsed: Duration) {
        if let Some(inner) = &self.0 {
            let attributes = [KeyValue::new("outcome", outcome.as_str())];
            inner.instruments.admission.add(1, &attributes);
            inner
                .instruments
                .admission_wait
                .record(elapsed.as_secs_f64(), &attributes);
        }
    }

    /// Encode the shared OpenTelemetry instruments as Prometheus text format.
    pub fn prometheus_text(&self) -> Result<String, reify_core::ReifyError> {
        let inner = self
            .0
            .as_ref()
            .ok_or_else(|| failure("telemetry is disabled"))?;
        let families = inner.registry.gather();
        let mut bytes = Vec::new();
        TextEncoder::new()
            .encode(&families, &mut bytes)
            .map_err(|_| failure("cannot encode Prometheus metrics"))?;
        String::from_utf8(bytes).map_err(|_| failure("invalid Prometheus metrics encoding"))
    }

    /// Flush pending OTLP batches without shutting down the providers.
    pub fn force_flush(&self) -> Result<(), reify_core::ReifyError> {
        let Some(inner) = &self.0 else {
            return Ok(());
        };
        let traces = inner.tracer_provider.force_flush();
        let metrics = inner.meter_provider.force_flush();
        if traces.is_err() || metrics.is_err() {
            return Err(failure("telemetry export failed"));
        }
        Ok(())
    }

    /// Flush and stop exporters once. A disabled handle has no exporter work.
    pub fn shutdown(&self) -> Result<(), reify_core::ReifyError> {
        let Some(inner) = &self.0 else {
            return Ok(());
        };
        if inner.shutdown.swap(true, Ordering::SeqCst) {
            return Ok(());
        }
        let traces = inner.tracer_provider.shutdown();
        let metrics = inner.meter_provider.shutdown();
        if traces.is_err() || metrics.is_err() {
            return Err(failure("telemetry shutdown failed"));
        }
        Ok(())
    }
}

/// Validate and canonicalize an OTLP/HTTP base endpoint.
pub fn validate_endpoint(value: &str) -> Result<String, reify_core::ReifyError> {
    if value.len() > 4096 {
        return Err(failure("OTLP endpoint exceeds 4096 bytes"));
    }
    let mut endpoint = Url::parse(value).map_err(|_| failure("invalid OTLP endpoint"))?;
    if !matches!(endpoint.scheme(), "http" | "https")
        || endpoint.host_str().is_none()
        || !endpoint.username().is_empty()
        || endpoint.password().is_some()
        || endpoint.query().is_some()
        || endpoint.fragment().is_some()
    {
        return Err(failure(
            "OTLP endpoint must be an HTTP(S) base URL without credentials, query, or fragment",
        ));
    }
    let path = endpoint.path().trim_end_matches('/').to_owned();
    if path.ends_with("/v1/traces") || path.ends_with("/v1/metrics") {
        return Err(failure(
            "OTLP endpoint must be a base URL, without a signal path",
        ));
    }
    endpoint.set_path(&path);
    Ok(endpoint.to_string().trim_end_matches('/').to_owned())
}

fn signal_endpoint(base: &str, signal: &str) -> String {
    format!("{}/{signal}", base.trim_end_matches('/'))
}

fn mount_outcome(outcome: MountCacheOutcome) -> &'static str {
    match outcome {
        MountCacheOutcome::Hit => "hit",
        MountCacheOutcome::Miss => "miss",
        MountCacheOutcome::Bypass => "bypass",
    }
}

fn response_cache_outcome(outcome: ResponseCacheOutcome) -> &'static str {
    match outcome {
        ResponseCacheOutcome::Hit => "hit",
        ResponseCacheOutcome::Miss => "miss",
        ResponseCacheOutcome::Stale => "stale",
        ResponseCacheOutcome::Bypass => "bypass",
    }
}

impl HttpProtocol {
    const fn as_str(self) -> &'static str {
        match self {
            Self::H1 => "h1",
            Self::H2 => "h2",
            Self::H3 => "h3",
            Self::Unknown => "unknown",
        }
    }
}

impl AdmissionOutcome {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Admitted => "admitted",
            Self::DeadlineExceeded => "deadline_exceeded",
            Self::QueueFull => "queue_full",
            Self::CircuitOpen => "circuit_open",
            Self::Cancelled => "cancelled",
            Self::OriginCapacity => "origin_capacity",
            Self::StateUnavailable => "state_unavailable",
        }
    }
}

fn failure(message: impl Into<String>) -> reify_core::ReifyError {
    reify_core::ReifyError::ExecutionError(message.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Router,
        body::Bytes,
        extract::{Path, State},
        http::StatusCode,
        routing::post,
    };
    use std::sync::Mutex;
    use tokio::net::TcpListener;
    use tracing_subscriber::prelude::*;

    type Collected = Arc<Mutex<Vec<(String, Vec<u8>)>>>;

    async fn collect(
        Path(signal): Path<String>,
        State(collected): State<Collected>,
        body: Bytes,
    ) -> StatusCode {
        match collected.lock() {
            Ok(mut collected) => collected.push((signal, body.to_vec())),
            Err(_) => return StatusCode::INTERNAL_SERVER_ERROR,
        }
        StatusCode::OK
    }

    #[test]
    fn disabled_handle_does_not_construct_metrics_or_tracing_state() {
        let telemetry = ReifyTelemetry::default();
        assert!(!telemetry.is_enabled());
        telemetry.record_admission(AdmissionOutcome::Admitted, Duration::from_secs(1));
        telemetry.record_admission(AdmissionOutcome::Cancelled, Duration::from_secs(2));
        assert!(telemetry.span(SpanOperation::Dispatch).is_none());
        assert!(telemetry.prometheus_text().is_err());
        assert!(telemetry.force_flush().is_ok());
        assert!(telemetry.shutdown().is_ok());
    }

    #[test]
    fn endpoint_is_http_base_url_only() {
        assert_eq!(
            validate_endpoint("http://collector:4318/").unwrap(),
            "http://collector:4318"
        );
        assert_eq!(
            validate_endpoint("https://collector.test/otlp/").unwrap(),
            "https://collector.test/otlp"
        );
        for endpoint in [
            "ftp://collector.test",
            "http://user:secret@collector.test",
            "http://collector.test?token=secret",
            "http://collector.test/v1/traces",
            "http://collector.test/v1/metrics",
        ] {
            assert!(validate_endpoint(endpoint).is_err(), "{endpoint}");
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn metrics_scrape_and_otlp_export_share_instruments() {
        let collected = Collected::default();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let app = Router::new()
            .route("/v1/{signal}", post(collect))
            .with_state(collected.clone());
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let telemetry = ReifyTelemetry::new(&format!("http://{address}")).unwrap();
        telemetry.record_mount_cache(MountCacheOutcome::Hit);
        telemetry.record_mount_cache(MountCacheOutcome::Miss);
        telemetry.record_compile(CompileStage::ColdMount, Duration::from_millis(12), true);
        telemetry.record_compile(CompileStage::Synthesis, Duration::from_millis(3), true);
        telemetry.record_response_cache(ResponseCacheOutcome::Stale);
        telemetry.record_dispatch(HttpProtocol::H3, Duration::from_millis(4), true);
        for outcome in [
            AdmissionOutcome::Admitted,
            AdmissionOutcome::DeadlineExceeded,
            AdmissionOutcome::QueueFull,
            AdmissionOutcome::CircuitOpen,
            AdmissionOutcome::Cancelled,
            AdmissionOutcome::OriginCapacity,
            AdmissionOutcome::StateUnavailable,
        ] {
            telemetry.record_admission(outcome, Duration::from_millis(125));
        }
        let body = telemetry.prometheus_text().unwrap();
        assert!(body.contains("reify_mount_cache"));
        assert!(body.contains("reify_mount_cold_duration"));
        assert!(body.contains("reify_synthesis_duration"));
        assert!(body.contains("reify_response_cache"));
        assert!(body.contains("reify_transport_protocol"));
        assert!(body.contains("reify_dispatch_duration"));
        assert!(body.contains("protocol=\"h3\""));
        for outcome in [
            "admitted",
            "deadline_exceeded",
            "queue_full",
            "circuit_open",
            "cancelled",
            "origin_capacity",
            "state_unavailable",
        ] {
            for (metric, value) in [
                ("reify_upstream_admission_total", "1"),
                ("reify_upstream_admission_wait_seconds_count", "1"),
                ("reify_upstream_admission_wait_seconds_sum", "0.125"),
            ] {
                assert!(
                    body.lines().any(|line| {
                        line.starts_with(&format!("{metric}{{"))
                            && line.contains(&format!("outcome=\"{outcome}\""))
                            && line.ends_with(&format!(" {value}"))
                    }),
                    "missing {metric} {outcome}: {body}"
                );
            }
        }
        for line in body
            .lines()
            .filter(|line| line.starts_with("reify_upstream_admission_"))
        {
            let labels = line.split_once('{').unwrap().1.split_once('}').unwrap().0;
            for label in labels.split(',') {
                let (name, value) = label.split_once('=').unwrap();
                match name {
                    "outcome" => assert!(
                        [
                            "\"admitted\"",
                            "\"deadline_exceeded\"",
                            "\"queue_full\"",
                            "\"circuit_open\"",
                            "\"cancelled\"",
                            "\"origin_capacity\"",
                            "\"state_unavailable\"",
                        ]
                        .contains(&value)
                    ),
                    "otel_scope_name" => assert_eq!(value, "\"reify\""),
                    "le" => assert!(
                        [
                            "\"0\"", "\"0.01\"", "\"0.05\"", "\"0.1\"", "\"0.25\"", "\"0.5\"",
                            "\"1\"", "\"2\"", "\"3\"", "\"+Inf\"",
                        ]
                        .contains(&value)
                    ),
                    _ => panic!("unexpected admission label: {label}"),
                }
            }
        }
        let layer = telemetry
            .tracing_layer::<tracing_subscriber::Registry>()
            .unwrap();
        let subscriber = tracing_subscriber::registry().with(layer);
        tracing::subscriber::with_default(subscriber, || {
            tracing::info_span!("telemetry_integration_span").in_scope(|| {});
        });
        let flush_result = telemetry.force_flush();
        let shutdown_result = telemetry.shutdown();
        assert!(telemetry.shutdown().is_ok());
        server.abort();
        let collected = collected.lock().unwrap();
        for name in ["reify.upstream.admission", "reify.upstream.admission.wait"] {
            assert!(collected.iter().any(|(signal, body)| {
                signal == "metrics"
                    && body
                        .windows(name.len())
                        .any(|bytes| bytes == name.as_bytes())
            }));
        }
        assert!(
            collected
                .iter()
                .any(|(signal, body)| { signal == "traces" && !body.is_empty() }),
            "flush: {flush_result:?}; shutdown: {shutdown_result:?}; received: {collected:?}"
        );
        assert!(
            collected
                .iter()
                .any(|(signal, body)| { signal == "metrics" && !body.is_empty() }),
            "flush: {flush_result:?}; shutdown: {shutdown_result:?}; received: {collected:?}"
        );
    }
}
