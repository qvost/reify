use axum::{Router, http::StatusCode, routing::post};
use reify_core::{ReifyError, domain::Target};
use reify_server::{AppBuilder, ReifyServer, ReifyTelemetry, store::CachedApp};
use std::{future::Future, pin::Pin, time::Duration};
use tokio::net::TcpListener;
use tower::ServiceExt;

struct ProfileBuilder;

impl AppBuilder for ProfileBuilder {
    fn build(
        &self,
        target: Target,
    ) -> Pin<Box<dyn Future<Output = Result<CachedApp, ReifyError>> + Send + '_>> {
        Box::pin(async move {
            reify_server::prewarmed_app(target)
                .map_err(|_| ReifyError::ExecutionError("fixture profile failed".into()))?
                .map(|(_, app)| app)
                .ok_or_else(|| ReifyError::ExecutionError("fixture profile unavailable".into()))
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn metrics_route_exposes_mount_cache_and_cold_build_measurements() {
    let disabled = ReifyServer::with_builder(std::sync::Arc::new(ProfileBuilder));
    let disabled_response = disabled
        .router()
        .oneshot(
            http::Request::get("/metrics")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(disabled_response.status(), StatusCode::NOT_FOUND);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let exporter = tokio::spawn(async move {
        let app = Router::new().route("/v1/{signal}", post(|| async { StatusCode::OK }));
        let _ = axum::serve(listener, app).await;
    });
    let telemetry = ReifyTelemetry::new(&endpoint).unwrap();
    let server = ReifyServer::with_builder(std::sync::Arc::new(ProfileBuilder))
        .with_telemetry(telemetry.clone())
        .unwrap();
    let target = Target::new("https://news.ycombinator.com/", None).unwrap();
    let cold = server.mount(target.clone()).await.unwrap();
    assert!(!cold.cache_hit);
    let warm = server.mount(target).await.unwrap();
    assert!(warm.cache_hit);

    let response = server
        .router()
        .oneshot(
            http::Request::get("/metrics")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[http::header::CONTENT_TYPE],
        "text/plain; version=0.0.4; charset=utf-8"
    );
    assert_eq!(response.headers()[http::header::CACHE_CONTROL], "no-store");
    let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let body = String::from_utf8(body.to_vec()).unwrap();
    for outcome in ["hit", "miss"] {
        assert!(
            body.lines().any(|line| {
                line.starts_with("reify_mount_cache_total{")
                    && line.contains(&format!("outcome=\"{outcome}\""))
                    && line.ends_with(" 1")
            }),
            "missing {outcome} cache count: {body}"
        );
    }
    assert!(
        body.contains("reify_mount_cold_duration_seconds_count{outcome=\"success\""),
        "{body}"
    );

    telemetry.shutdown().unwrap();
    exporter.abort();
    tokio::time::sleep(Duration::from_millis(1)).await;
}
