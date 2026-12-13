//! Deadline-bounded, same-origin static-document discovery with four workers.
use crate::{engine::ProbeOutput, ssr::SsrProbe};
use reify_core::{
    ReifyError,
    domain::{CapturedFrame, SiteType, Target},
    html::Document,
};
use std::{
    collections::{BTreeSet, VecDeque},
    time::Duration,
};
use tokio::{task::JoinSet, time::Instant};
use url::Url;
const MAX_PAGES: usize = 8;
const DEEP_MAX_PAGES: usize = 3;
const CONCURRENCY: usize = 4;

fn canonical(mut url: Url) -> Url {
    url.set_fragment(None);
    if url.query() == Some("") {
        url.set_query(None);
    }
    url
}

// Decode before checking path words so percent-encoded mutation routes cannot
// bypass the same safety policy as ordinary history-router links.
fn decoded_path(url: &Url) -> Option<String> {
    let mut bytes = url.path().bytes();
    let mut decoded = Vec::new();
    while let Some(byte) = bytes.next() {
        decoded.push(if byte == b'%' {
            let high = char::from(bytes.next()?).to_digit(16)?;
            let low = char::from(bytes.next()?).to_digit(16)?;
            u8::try_from(high * 16 + low).ok()?
        } else {
            byte
        });
    }
    let path = String::from_utf8(decoded).ok()?;
    (!path.contains(['%', '\\']) && !path.chars().any(char::is_control)).then_some(path)
}

pub(crate) fn links(bytes: &[u8], page: &Url) -> Result<Vec<Url>, ReifyError> {
    Ok(landing_candidates(
        page,
        Document::parse(bytes, page)?
            .links()
            .into_iter()
            .map(|link| link.href),
    ))
}

pub(crate) fn landing_candidates(base: &Url, urls: impl IntoIterator<Item = Url>) -> Vec<Url> {
    let urls: Vec<_> = urls.into_iter().collect();
    let mut selected = deep_candidates(base, urls.iter().cloned(), true);
    for url in candidates(base, urls) {
        if selected.len() == 32 {
            break;
        }
        if !selected.contains(&url) {
            selected.push(url);
        }
    }
    selected
}
pub(crate) fn candidates(base: &Url, urls: impl IntoIterator<Item = Url>) -> Vec<Url> {
    let base = canonical(base.clone());
    let mut urls: Vec<_> = urls
        .into_iter()
        .map(canonical)
        .filter_map(|url| {
            if url.origin() != base.origin()
                || !url.username().is_empty()
                || url.password().is_some()
                || url.query().is_some()
            {
                return None;
            }
            let path = decoded_path(&url)?;
            let segments: Vec<_> = path.split('/').filter(|s| !s.is_empty()).collect();
            let first = *segments.first()?;
            let rank = [
                "research",
                "docs",
                "blog",
                "pricing",
                "about",
                "papers",
                "publications",
            ]
            .iter()
            .position(|s| first.eq_ignore_ascii_case(s))
            .unwrap_or(7);
            if path.split(|c: char| !c.is_alphanumeric()).any(|s| {
                [
                    "logout",
                    "login",
                    "signout",
                    "delete",
                    "remove",
                    "checkout",
                    "cart",
                    "account",
                    "admin",
                    "pay",
                    "buy",
                    "purchase",
                    "submit",
                    "update",
                    "create",
                    "destroy",
                    "unsubscribe",
                    "auth",
                    "api",
                    "signin",
                    "signup",
                ]
                .iter()
                .any(|verb| s.eq_ignore_ascii_case(verb))
            }) {
                return None;
            }
            let last = segments.last()?;
            if last.contains('.') && !last.ends_with(".html") && !last.ends_with(".htm") {
                return None;
            }
            (url != base).then_some((rank, url))
        })
        .collect();
    urls.sort_by(|(a_rank, a), (b_rank, b)| {
        a_rank.cmp(b_rank).then_with(|| a.as_str().cmp(b.as_str()))
    });
    urls.dedup_by(|(_, a), (_, b)| a == b);
    urls.into_iter().take(32).map(|(_, url)| url).collect()
}

pub(crate) fn is_spec_path(path: &str) -> bool {
    path.rsplit('/').next().is_some_and(|name| {
        name.eq_ignore_ascii_case("openapi.json") || name.eq_ignore_ascii_case("swagger.json")
    })
}

fn deep_candidates(
    base: &Url,
    urls: impl IntoIterator<Item = Url>,
    include_specs: bool,
) -> Vec<Url> {
    let base = canonical(base.clone());
    let mut urls: Vec<_> = urls
        .into_iter()
        .map(canonical)
        .filter_map(|url| {
            if url.origin() != base.origin()
                || !url.username().is_empty()
                || url.password().is_some()
                || url.query().is_some()
                || url == base
            {
                return None;
            }
            let path = decoded_path(&url)?;
            if path.split(|c: char| !c.is_alphanumeric()).any(|segment| {
                [
                    "logout",
                    "login",
                    "signout",
                    "delete",
                    "remove",
                    "checkout",
                    "cart",
                    "account",
                    "admin",
                    "pay",
                    "buy",
                    "purchase",
                    "submit",
                    "update",
                    "create",
                    "destroy",
                    "unsubscribe",
                    "auth",
                    "signin",
                    "signup",
                ]
                .iter()
                .any(|word| segment.eq_ignore_ascii_case(word))
            }) {
                return None;
            }
            let segments = path
                .split(|c: char| !c.is_alphanumeric())
                .filter(|segment| !segment.is_empty());
            let rank = segments
                .filter_map(|segment| {
                    ["openapi", "swagger", "docs", "api", "dashboard", "search"]
                        .iter()
                        .position(|term| segment.eq_ignore_ascii_case(term))
                })
                .min()?;
            let last = path.rsplit('/').find(|segment| !segment.is_empty())?;
            if last.contains('.')
                && !last.ends_with(".html")
                && !last.ends_with(".htm")
                && !(include_specs && is_spec_path(url.path()))
            {
                return None;
            }
            Some((rank, url))
        })
        .collect();
    urls.sort_by(|(a_rank, a), (b_rank, b)| {
        a_rank.cmp(b_rank).then_with(|| a.as_str().cmp(b.as_str()))
    });
    urls.dedup_by(|(_, a), (_, b)| a == b);
    urls.into_iter()
        .take(DEEP_MAX_PAGES)
        .map(|(_, url)| url)
        .collect()
}
// The crawl API has no natural-language goal. Use the landing route as context
// and prioritize documentation wherever it appears in a discovered path.
fn documentation_relevance(base: &Url, url: &Url) -> usize {
    let Some(path) = decoded_path(url) else {
        return 0;
    };
    let context = decoded_path(base).unwrap_or_default();
    path.split(|ch: char| !ch.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(|word| {
            let documentation = if [
                "docs",
                "documentation",
                "guide",
                "guides",
                "reference",
                "tutorial",
                "tutorials",
                "manual",
                "sdk",
            ]
            .iter()
            .any(|term| word.eq_ignore_ascii_case(term))
            {
                8
            } else if ["research", "papers", "publications"]
                .iter()
                .any(|term| word.eq_ignore_ascii_case(term))
            {
                4
            } else {
                0
            };
            let related = word.len() >= 3
                && context
                    .split(|ch: char| !ch.is_alphanumeric())
                    .any(|term| word.eq_ignore_ascii_case(term));
            documentation + usize::from(related) * 16
        })
        .sum()
}

fn rank_pending(queue: &mut VecDeque<(Url, u8)>, base: &Url) {
    queue.make_contiguous().sort_by_cached_key(|(url, depth)| {
        (
            *depth,
            std::cmp::Reverse(documentation_relevance(base, url)),
            url.as_str().to_owned(),
        )
    });
}

pub(crate) async fn discover_with_hosts(
    probe: SsrProbe,
    root: &ProbeOutput,
    budget: Duration,
    allowed_api_hosts: &[String],
) -> Vec<Url> {
    let allowed_api_hosts = allowed_api_hosts.to_vec();
    discover_with(root, budget, move |url| {
        let probe = probe.clone();
        let allowed_api_hosts = allowed_api_hosts.clone();
        async move {
            probe
                .probe_internal(&Target {
                    url,
                    goal: None,
                    allowed_api_hosts,
                })
                .await
        }
    })
    .await
}

pub(crate) struct Discovery {
    pub(crate) documents: Vec<Url>,
    pub(crate) specs: Vec<CapturedFrame>,
}

pub(crate) async fn discover_deep_with_hosts(
    probe: SsrProbe,
    root: &ProbeOutput,
    budget: Duration,
    target: &Target,
) -> Discovery {
    let allowed_api_hosts = target.allowed_api_hosts.clone();
    discover_with_limits(
        root,
        budget,
        deep_candidates(
            &root.final_url,
            root.document_links.clone(),
            !target.is_document_goal(),
        ),
        DEEP_MAX_PAGES,
        1,
        move |url| {
            let probe = probe.clone();
            let allowed_api_hosts = allowed_api_hosts.clone();
            async move {
                probe
                    .probe_internal(&Target {
                        url,
                        goal: None,
                        allowed_api_hosts,
                    })
                    .await
            }
        },
    )
    .await
}

async fn discover_with<F, Fut>(root: &ProbeOutput, budget: Duration, fetch: F) -> Vec<Url>
where
    F: FnMut(Url) -> Fut,
    Fut: std::future::Future<Output = Option<ProbeOutput>> + Send + 'static,
{
    let base = &root.final_url;
    discover_with_limits(
        root,
        budget,
        candidates(base, root.document_links.clone()),
        MAX_PAGES,
        2,
        fetch,
    )
    .await
    .documents
}

async fn discover_with_limits<F, Fut>(
    root: &ProbeOutput,
    budget: Duration,
    initial: Vec<Url>,
    max_pages: usize,
    max_depth: u8,
    mut fetch: F,
) -> Discovery
where
    F: FnMut(Url) -> Fut,
    Fut: std::future::Future<Output = Option<ProbeOutput>> + Send + 'static,
{
    let base = &root.final_url;
    let deadline = Instant::now() + budget.min(Duration::from_millis(1500));
    let mut queue: VecDeque<_> = initial.into_iter().map(|url| (url, 1u8)).collect();
    rank_pending(&mut queue, base);
    let mut visited = BTreeSet::from([canonical(base.clone()).to_string()]);
    let mut found = BTreeSet::new();
    let mut specs = Vec::new();
    let mut tasks = JoinSet::new();
    let mut scheduled = 0;
    loop {
        while tasks.len() < CONCURRENCY && scheduled < max_pages && Instant::now() < deadline {
            let Some((url, depth)) = queue.pop_front() else {
                break;
            };
            if !visited.insert(url.as_str().to_owned()) {
                continue;
            }
            scheduled += 1;
            let output = fetch(url);
            tasks.spawn(async move { (depth, output.await) });
        }
        if tasks.is_empty() {
            break;
        }
        let Ok(Some(Ok((depth, Some(output))))) =
            tokio::time::timeout_at(deadline, tasks.join_next()).await
        else {
            if Instant::now() >= deadline {
                break;
            }
            continue;
        };
        if output.final_url.origin() != base.origin()
            || !output.final_url.username().is_empty()
            || output.final_url.password().is_some()
            || !output
                .auth
                .to_headers()
                .is_ok_and(|headers| headers.is_empty())
        {
            continue;
        }
        // The HTTP probe returns real exchanges only for JSON specifications.
        // HTML hydration projections belong to their own page, never the root.
        if output.site_type() == SiteType::DynamicApplication {
            specs.extend(output.frames);
            continue;
        }
        let final_url = canonical(output.final_url);
        if final_url != canonical(base.clone()) {
            found.insert(final_url.to_string());
        }
        if depth < max_depth {
            queue.extend(
                candidates(base, output.document_links)
                    .into_iter()
                    .map(|url| (url, depth + 1)),
            );
            rank_pending(&mut queue, base);
        }
    }
    // Dropping JoinSet aborts every unfinished fetch on deadline or cancellation.
    let documents = found
        .into_iter()
        .filter_map(|url| Url::parse(&url).ok())
        .collect();
    specs.sort_by(|a, b| a.url.as_str().cmp(b.url.as_str()));
    Discovery { documents, specs }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn output(url: Url, paths: &[&str]) -> ProbeOutput {
        ProbeOutput {
            document_links: paths.iter().map(|path| url.join(path).unwrap()).collect(),
            documents: Vec::new(),
            frames: Vec::new(),
            auth: Default::default(),
            final_url: url,
            page_title: None,
            rendered_document: None,
            duration_ms: 0,
        }
    }

    #[tokio::test(start_paused = true)]
    async fn depth_two_documentation_outranks_earlier_blog_links() {
        use std::sync::{Arc, Mutex};
        use tokio::sync::{Notify, Semaphore};

        let low_started = Arc::new(Notify::new());
        let release_low = Arc::new(Semaphore::new(0));
        let requested = Arc::new(Mutex::new(Vec::new()));
        let base = Url::parse("https://example.com/").unwrap();
        let root = output(base, &["/docs/a", "/docs/b"]);
        let recorded = requested.clone();
        let found = discover_with(&root, Duration::from_millis(1500), move |url| {
            let notify = low_started.clone();
            let release = release_low.clone();
            recorded.lock().unwrap().push(url.path().to_owned());
            async move {
                match url.path() {
                    "/docs/a" => {
                        let paths: Vec<_> = (0..16).map(|i| format!("/blog/{i:02}")).collect();
                        Some(output(
                            url,
                            &paths.iter().map(String::as_str).collect::<Vec<_>>(),
                        ))
                    }
                    "/docs/b" => {
                        notify.notified().await;
                        Some(output(url, &["/docs/reference"]))
                    }
                    "/docs/reference" => {
                        release.add_permits(MAX_PAGES);
                        Some(output(url, &[]))
                    }
                    _ => {
                        notify.notify_one();
                        let future = async {
                            let _permit = release.acquire().await.unwrap();
                            output(url, &[])
                        };
                        tokio::time::timeout(Duration::from_millis(500), future)
                            .await
                            .ok()
                    }
                }
            }
        })
        .await;
        let requested = requested.lock().unwrap();
        assert!(
            found.iter().any(|url| url.path() == "/docs/reference"),
            "{requested:?}"
        );
        assert!(found.len() <= MAX_PAGES);
        assert!(requested.len() <= MAX_PAGES);
        assert!(
            requested
                .iter()
                .position(|path| path == "/docs/reference")
                .unwrap()
                <= 5
        );
    }

    #[test]
    fn queue_ranking_preserves_depth_and_matches_documentation_to_the_landing_route() {
        let base = Url::parse("https://example.com/rust").unwrap();
        let mut queue = VecDeque::from([
            (base.join("/news").unwrap(), 1),
            (base.join("/python/reference").unwrap(), 2),
            (base.join("/rust/guides").unwrap(), 2),
            (base.join("/blog/first").unwrap(), 2),
            (base.join("/learn/documentation").unwrap(), 2),
        ]);
        rank_pending(&mut queue, &base);
        assert_eq!(
            queue.iter().map(|(url, _)| url.path()).collect::<Vec<_>>(),
            [
                "/news",
                "/rust/guides",
                "/learn/documentation",
                "/python/reference",
                "/blog/first"
            ]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn crawl_enforces_four_workers_eight_pages_and_depth_two() {
        use std::sync::{
            Arc, Mutex,
            atomic::{AtomicUsize, Ordering},
        };
        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let requested = Arc::new(Mutex::new(Vec::new()));
        let recorded = requested.clone();
        let seen_peak = peak.clone();
        let root = output(
            Url::parse("https://example.com/").unwrap(),
            &["/docs/a", "/docs/b", "/docs/c", "/docs/d"],
        );
        let found = discover_with(&root, Duration::from_secs(10), move |url| {
            let active = active.clone();
            let peak = seen_peak.clone();
            recorded.lock().unwrap().push(url.path().to_owned());
            async move {
                let workers = active.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(workers, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(10)).await;
                active.fetch_sub(1, Ordering::SeqCst);
                if url.path().len() == 7 {
                    Some(output(url.clone(), &[&format!("{}/deeper", url.path())]))
                } else {
                    Some(output(
                        url.clone(),
                        &[&format!("{}/forbidden-depth-three", url.path())],
                    ))
                }
            }
        })
        .await;
        assert_eq!(peak.load(Ordering::SeqCst), CONCURRENCY);
        assert_eq!(found.len(), MAX_PAGES);
        assert_eq!(requested.lock().unwrap().len(), MAX_PAGES);
        assert!(
            requested
                .lock()
                .unwrap()
                .iter()
                .all(|path| !path.contains("depth-three"))
        );
    }

    #[tokio::test]
    async fn crawl_stops_at_depth_two_before_reaching_the_page_cap() {
        let root = output(Url::parse("https://example.com/").unwrap(), &["/docs"]);
        let found = discover_with(&root, Duration::from_secs(1), |url| async move {
            match url.path() {
                "/docs" => Some(output(url, &["/docs/child"])),
                "/docs/child" => Some(output(url, &["/docs/child/grandchild"])),
                _ => panic!("depth-three fetch {url}"),
            }
        })
        .await;
        assert_eq!(
            found.iter().map(Url::path).collect::<Vec<_>>(),
            ["/docs", "/docs/child"]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn crawl_deadline_cancels_unfinished_workers_at_1500_ms() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        struct Active(Arc<AtomicUsize>);
        impl Drop for Active {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::SeqCst);
            }
        }
        let active = Arc::new(AtomicUsize::new(0));
        let running = active.clone();
        let root = output(
            Url::parse("https://example.com/").unwrap(),
            &["/docs/a", "/docs/b", "/docs/c", "/docs/d", "/docs/e"],
        );
        let started = Instant::now();
        let found = discover_with(&root, Duration::from_secs(30), move |_| {
            let running = running.clone();
            async move {
                running.fetch_add(1, Ordering::SeqCst);
                let _active = Active(running);
                std::future::pending().await
            }
        })
        .await;
        assert!(found.is_empty());
        assert_eq!(started.elapsed(), Duration::from_millis(1500));
        tokio::task::yield_now().await;
        assert_eq!(active.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn child_auth_and_redirect_origin_or_credentials_cannot_expand_the_crawl() {
        let base = Url::parse("https://example.com/").unwrap();
        let root = output(base, &["/docs/auth", "/docs/escape", "/docs/credentials"]);
        let found = discover_with(&root, Duration::from_secs(1), |url| async move {
            match url.path() {
                "/docs/auth" => {
                    let mut result = output(url, &["/docs/private"]);
                    result
                        .auth
                        .cookies
                        .insert("session".into(), "private".into());
                    Some(result)
                }
                "/docs/escape" => Some(output(
                    Url::parse("https://evil.test/docs").unwrap(),
                    &["/docs/secret"],
                )),
                "/docs/credentials" => Some(output(
                    Url::parse("https://user:secret@example.com/docs").unwrap(),
                    &["/docs/secret"],
                )),
                _ => panic!("unexpected fetch {url}"),
            }
        })
        .await;
        assert!(found.is_empty());
    }

    #[test]
    fn candidates_are_same_origin_bounded_deduplicated_and_ranked() {
        let base = Url::parse("https://example.com/").unwrap();
        let urls = [
            "/blog/a#one",
            "/blog/a#two",
            "/research/",
            "/docs/a",
            "/pricing",
            "/blog/logout",
            "/blog/paper.pdf",
            "/blog/a?delete=1",
            "https://evil.test/docs/",
            "https://u@example.com/docs/",
            "https://:secret@example.com/docs/",
            "https://example.com:444/docs/",
            "/docs/%64elete",
            "/docs/%252flogout",
            "/docs/%5csecret",
        ];
        let result = candidates(&base, urls.iter().map(|s| base.join(s).unwrap()));
        assert_eq!(
            result.iter().map(Url::path).collect::<Vec<_>>(),
            vec!["/research/", "/docs/a", "/blog/a", "/pricing"]
        );
    }
}
