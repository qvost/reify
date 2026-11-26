//! Mount/invalidate churn with finite retained caller state; no network or browser.
//! Each successful iteration prepares and publishes one real profile generation.
use reify_core::{ReifyError, domain::Target};
use reify_server::{AppBuilder, ReifyServer, prewarmed_app, store::CachedApp, warm_profiles};
use std::{future::Future, hint::black_box, pin::Pin, sync::Arc, time::Instant};

struct Profiles;
impl AppBuilder for Profiles {
    fn build(
        &self,
        target: Target,
    ) -> Pin<Box<dyn Future<Output = Result<CachedApp, ReifyError>> + Send + '_>> {
        Box::pin(async move {
            prewarmed_app(target)?
                .map(|(_, app)| app)
                .ok_or_else(|| ReifyError::ExecutionError("benchmark profile missing".into()))
        })
    }
}

fn resident_kib() -> Option<usize> {
    std::fs::read_to_string("/proc/self/status")
        .ok()?
        .lines()
        .find_map(|line| {
            line.strip_prefix("VmRSS:")?
                .split_whitespace()
                .next()?
                .parse()
                .ok()
        })
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let iterations: usize = std::env::args()
        .nth(1)
        .map_or(Ok(50_000), |value| value.parse())?;
    assert!(iterations > 0);
    warm_profiles()?;
    let server = ReifyServer::with_builder(Arc::new(Profiles));
    let first = Target::new(
        "https://news.ycombinator.com",
        Some("search stories 0".into()),
    )?;
    let mounted = server.mount(first.clone()).await?;
    let first_token = mounted.token.clone();
    server.store().invalidate(&mounted.key).await;
    drop(mounted);
    let rss_before = resident_kib();
    let start = Instant::now();
    for index in 0..iterations {
        let target = Target::new(
            "https://news.ycombinator.com",
            Some(format!("search stories {index}")),
        )?;
        let mounted = server.mount(target).await?;
        assert!(!mounted.cache_hit);
        assert_eq!(mounted.app.tools.len(), 1);
        assert_eq!(mounted.app.tools[0].definition.name, "search_stories");
        let prepared = server.store().prepared(&mounted.key).await?;
        assert!(prepared.is_some());
        assert_eq!(
            prepared
                .as_ref()
                .map(|value| value.app.tools[0].definition.name.as_str()),
            Some("search_stories")
        );
        black_box(&mounted.token);
        server.store().invalidate(&mounted.key).await;
    }
    let elapsed = start.elapsed();
    let rss_after = resident_kib();
    let remounted = server.mount(first).await?;
    assert_eq!(remounted.token, first_token);
    assert!(!remounted.cache_hit);
    println!(
        "mount_invalidate_ns_per_iteration={} iterations={iterations} published={iterations} errors=0 rss_before_kib={rss_before:?} rss_after_kib={rss_after:?} token_bytes={}",
        elapsed.as_nanos() / iterations as u128,
        remounted.token.len()
    );
    Ok(())
}
