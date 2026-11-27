use super::*;
use http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use std::sync::atomic::{AtomicUsize, Ordering};

async fn upstream() -> (String, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let calls = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&calls);
    let task = tokio::spawn(async move {
        axum::serve(
            listener,
            axum::Router::new().route(
                "/",
                axum::routing::get(move |headers: HeaderMap| {
                    let count = Arc::clone(&count);
                    async move {
                        count.fetch_add(1, Ordering::SeqCst);
                        if headers.contains_key(header::IF_NONE_MATCH) {
                            (
                                StatusCode::NOT_MODIFIED,
                                [("x-added-by-revalidation", "private-upstream-value")],
                                "",
                            )
                        } else {
                            (StatusCode::OK, [("cache-control", "max-age=60")], "healthy")
                        }
                    }
                }),
            ),
        )
        .await
        .unwrap()
    });
    (url, calls, task)
}

fn entry(headers: HeaderMap) -> Arc<Entry> {
    Arc::new(Entry::new(
        Bytes::from_static(b"cached"),
        headers,
        HttpCachePolicy {
            max_age: Duration::ZERO,
            stale_while_revalidate: Duration::from_secs(60),
            initial_age: Duration::ZERO,
        },
    ))
}

fn full_entry() -> Arc<Entry> {
    let mut headers = HeaderMap::new();
    headers.insert(header::ETAG, HeaderValue::from_static("\"v1\""));
    for i in 0..127 {
        headers.append(
            HeaderName::from_bytes(format!("x-old-{i}").as_bytes()).unwrap(),
            HeaderValue::from_static("private-upstream-value"),
        );
    }
    entry(headers)
}

#[tokio::test]
async fn revalidation_at_dependency_capacity_returns_error_instead_of_panicking() {
    let mut headers = HeaderMap::new();
    headers.insert(header::ETAG, HeaderValue::from_static("\"v1\""));
    // Model an entry accumulated by many individually small 304 responses.
    // Fill using the dependency's fallible API, without guessing its threshold.
    for i in 0..40_000 {
        if headers
            .try_insert(
                HeaderName::from_bytes(format!("x-old-{i}").as_bytes()).unwrap(),
                HeaderValue::from_static("private-upstream-value"),
            )
            .is_err()
        {
            break;
        }
    }
    assert!(headers.len() > 16_000);
    let previous = entry(headers);
    let (url, calls, task) = upstream().await;
    let proxy = UpstreamProxy::new().unwrap();
    let key = proxy.cache.key(false, &url);
    let result = proxy
        .fetch(
            proxy.client.get(&url).build().unwrap(),
            Some(key.clone()),
            Some(previous),
        )
        .await;
    assert!(matches!(result, Err(ReifyError::ExecutionError(_))));
    assert!(proxy.cache.get(&key).is_none());
    let healthy = proxy
        .fetch(proxy.client.get(&url).build().unwrap(), Some(key), None)
        .await
        .unwrap();
    assert_eq!(healthy.status, 200);
    assert_eq!(healthy.bytes, "healthy");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    task.abort();
}

#[tokio::test]
async fn failed_metadata_refresh_evicts_entry_preserves_snapshot_and_releases_guard() {
    let previous = full_entry();
    let original = previous.headers.clone();
    let (url, calls, task) = upstream().await;
    let proxy = UpstreamProxy::new().unwrap();
    let key = proxy.cache.key(false, &url);
    proxy.cache.insert(key.clone(), Arc::clone(&previous));
    assert!(proxy.cache.get(&key).is_some());
    let guard = previous.begin_refresh().unwrap();
    let result = proxy
        .fetch(
            proxy.client.get(&url).build().unwrap(),
            Some(key.clone()),
            Some(Arc::clone(&previous)),
        )
        .await;
    assert!(matches!(result, Err(ReifyError::ExecutionError(_))));
    assert!(proxy.cache.get(&key).is_none());
    assert_eq!(previous.headers, original);
    assert_eq!(previous.bytes, "cached");
    drop(guard);
    assert!(previous.begin_refresh().is_some());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    task.abort();
}

#[tokio::test]
async fn metadata_failures_charge_upstream_health_and_open_the_circuit() {
    let previous = full_entry();
    let (url, calls, task) = upstream().await;
    let proxy = UpstreamProxy::new().unwrap();
    let key = proxy.cache.key(false, &url);
    for _ in 0..5 {
        let error = proxy
            .fetch(
                proxy.client.get(&url).build().unwrap(),
                Some(key.clone()),
                Some(Arc::clone(&previous)),
            )
            .await
            .err()
            .unwrap();
        assert!(matches!(error, ReifyError::ExecutionError(_)));
        assert!(error.to_string().contains("cache metadata"));
    }
    let error = proxy
        .fetch(proxy.client.get(&url).build().unwrap(), Some(key), None)
        .await
        .err()
        .unwrap();
    assert!(error.to_string().contains("circuit is open"));
    assert_eq!(calls.load(Ordering::SeqCst), 5);
    task.abort();
}
