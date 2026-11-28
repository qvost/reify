//! Deadline-bounded, same-origin static-document discovery with four workers.
use crate::{engine::ProbeOutput, ssr::SsrProbe};
use reify_core::{ReifyError, domain::Target, html::Document};
use std::{
    collections::{BTreeSet, VecDeque},
    time::Duration,
};
use tokio::{task::JoinSet, time::Instant};
use url::Url;
const MAX_PAGES: usize = 8;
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
    Ok(candidates(
        page,
        Document::parse(bytes, page)?
            .links()
            .into_iter()
            .map(|link| link.href),
    ))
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
pub(crate) async fn discover(probe: SsrProbe, root: &ProbeOutput, budget: Duration) -> Vec<Url> {
    let base = &root.final_url;
    let deadline = Instant::now() + budget.min(Duration::from_millis(1500));
    let mut queue: VecDeque<_> = candidates(base, root.document_links.clone())
        .into_iter()
        .map(|url| (url, 1u8))
        .collect();
    let mut visited = BTreeSet::from([canonical(base.clone()).to_string()]);
    let mut found = BTreeSet::new();
    let mut tasks = JoinSet::new();
    let mut scheduled = 0;
    loop {
        while tasks.len() < CONCURRENCY && scheduled < MAX_PAGES && Instant::now() < deadline {
            let Some((url, depth)) = queue.pop_front() else {
                break;
            };
            if !visited.insert(url.as_str().to_owned()) {
                continue;
            }
            scheduled += 1;
            let probe = probe.clone();
            tasks.spawn(async move {
                (
                    depth,
                    probe.probe_internal(&Target { url, goal: None }).await,
                )
            });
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
            || !output
                .auth
                .to_headers()
                .is_ok_and(|headers| headers.is_empty())
        {
            continue;
        }
        let final_url = canonical(output.final_url);
        if final_url != canonical(base.clone()) {
            found.insert(final_url.to_string());
        }
        if depth < 2 {
            queue.extend(
                candidates(base, output.document_links)
                    .into_iter()
                    .map(|url| (url, depth + 1)),
            );
        }
    }
    // Dropping JoinSet aborts every unfinished fetch on deadline or cancellation.
    found
        .into_iter()
        .filter_map(|url| Url::parse(&url).ok())
        .collect()
}
#[cfg(test)]
mod tests {
    use super::*;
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
        ];
        let result = candidates(&base, urls.iter().map(|s| base.join(s).unwrap()));
        assert_eq!(
            result.iter().map(Url::path).collect::<Vec<_>>(),
            vec!["/research/", "/docs/a", "/blog/a", "/pricing"]
        );
    }
}
