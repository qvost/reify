//! Conservative shared HTTP freshness rules (RFC 9111 and RFC 5861).
use http::{HeaderMap, header};
use std::time::{Duration, SystemTime};

/// Result of a response-cache lookup, also published as `X-Reify-Cache`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum CacheStatus {
    /// Upstream execution was required, or caching was bypassed.
    #[default]
    Miss,
    /// A fresh stored representation was used.
    Hit,
    /// A stale representation was served inside its permitted SWR window.
    Stale,
}
impl CacheStatus {
    /// Stable HTTP header and MCP metadata spelling.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Miss => "MISS",
            Self::Hit => "HIT",
            Self::Stale => "STALE",
        }
    }
}

/// Explicit shared-cache lifetime, after correcting for upstream response age.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HttpCachePolicy {
    /// Origin freshness lifetime.
    pub max_age: Duration,
    /// Permitted time stale while refreshing; zero requires synchronous validation.
    pub stale_while_revalidate: Duration,
    /// Age at receipt, including request delay and apparent age from Date.
    pub initial_age: Duration,
}
impl HttpCachePolicy {
    /// Parse a conservative subset of Cache-Control. Responses without explicit
    /// freshness or validators, private data, cookies, unsafe Vary fields, malformed directives,
    /// and unsupported shared-cache extensions are never admitted.
    pub fn from_headers(headers: &HeaderMap, delay: Duration) -> Option<Self> {
        if headers.contains_key(header::SET_COOKIE) {
            return None;
        }
        // The transport fixes these request headers for every execution. Other
        // variants require a cache key that includes the actual request values.
        for vary in headers.get_all(header::VARY) {
            if !vary.to_str().ok()?.split(',').all(|name| {
                ["accept-encoding", "origin"]
                    .iter()
                    .any(|safe| name.trim().eq_ignore_ascii_case(safe))
            }) {
                return None;
            }
        }
        let mut max_age = None;
        let mut shared_age = None;
        let mut swr = None;
        let mut validate = false;
        let mut must_revalidate = false;
        for value in headers.get_all(header::CACHE_CONTROL) {
            for part in value.to_str().ok()?.split(',') {
                let (name, value) = part
                    .trim()
                    .split_once('=')
                    .map_or((part.trim(), None), |(k, v)| (k.trim(), Some(v.trim())));
                let slot = if name.eq_ignore_ascii_case("max-age") {
                    &mut max_age
                } else if name.eq_ignore_ascii_case("s-maxage") {
                    must_revalidate = true;
                    &mut shared_age
                } else if name.eq_ignore_ascii_case("stale-while-revalidate") {
                    &mut swr
                } else {
                    if ["no-store", "private"]
                        .iter()
                        .any(|s| name.eq_ignore_ascii_case(s))
                    {
                        return None;
                    }
                    validate |= name.eq_ignore_ascii_case("no-cache");
                    must_revalidate |= ["must-revalidate", "proxy-revalidate"]
                        .iter()
                        .any(|s| name.eq_ignore_ascii_case(s));
                    if ![
                        "public",
                        "no-cache",
                        "must-revalidate",
                        "proxy-revalidate",
                        "immutable",
                        "no-transform",
                        "stale-if-error",
                    ]
                    .iter()
                    .any(|s| name.eq_ignore_ascii_case(s))
                    {
                        return None;
                    }
                    continue;
                };
                if slot.is_some() {
                    return None;
                }
                let value = value?;
                let value = if value.starts_with('"') {
                    value.strip_prefix('"')?.strip_suffix('"')?
                } else {
                    value
                };
                if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                *slot = Some(Duration::from_secs(value.parse::<u64>().ok()?.min(86_400)));
            }
        }
        let validator = headers
            .get(header::ETAG)
            .and_then(|s| s.to_str().ok())
            .is_some_and(valid_etag);
        let max_age = if validate {
            Duration::ZERO
        } else {
            shared_age
                .or(max_age)
                .or(validator.then_some(Duration::ZERO))?
        };
        let mut ages = headers.get_all(header::AGE).iter();
        let age = match ages.next() {
            Some(value) => value.to_str().ok()?.parse::<u64>().ok()?,
            None => 0,
        };
        if ages.next().is_some() {
            return None;
        }
        let apparent = headers
            .get(header::DATE)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| httpdate::parse_http_date(v).ok())
            .and_then(|date| SystemTime::now().duration_since(date).ok())
            .unwrap_or_default();
        Some(Self {
            max_age,
            stale_while_revalidate: if validate || must_revalidate {
                Duration::ZERO
            } else {
                swr.unwrap_or_default()
            },
            initial_age: apparent.max(Duration::from_secs(age).saturating_add(delay)),
        })
    }
    /// Remaining freshness, excluding time already spent in upstream caches.
    pub fn remaining(self, resident: Duration) -> Duration {
        self.max_age
            .saturating_sub(self.initial_age.saturating_add(resident))
    }
    /// Whether a resident response may be returned while refreshing it.
    pub fn allows_stale(self, resident: Duration) -> bool {
        self.initial_age.saturating_add(resident)
            < self.max_age.saturating_add(self.stale_while_revalidate)
    }
}
/// Accept only entity tags that can be replayed as If-None-Match.
pub fn valid_etag(value: &str) -> bool {
    let value = value.strip_prefix("W/").unwrap_or(value).as_bytes();
    value.len() >= 2
        && value[0] == b'"'
        && value[value.len() - 1] == b'"'
        && value[1..value.len() - 1]
            .iter()
            .all(|b| *b == 0x21 || (0x23..=0x7e).contains(b) || *b >= 0x80)
}
#[cfg(test)]
mod tests {
    use super::*;
    fn policy(value: &str) -> Option<HttpCachePolicy> {
        let mut headers = HeaderMap::new();
        headers.insert(header::CACHE_CONTROL, value.parse().unwrap());
        HttpCachePolicy::from_headers(&headers, Duration::ZERO)
    }
    #[test]
    fn freshness_and_stale_boundaries_are_strict() {
        let p = policy("public, max-age=10, stale-while-revalidate=5").unwrap();
        assert_eq!(p.remaining(Duration::from_secs(9)), Duration::from_secs(1));
        assert_eq!(p.remaining(Duration::from_secs(10)), Duration::ZERO);
        assert!(p.allows_stale(Duration::from_secs(14)));
        assert!(!p.allows_stale(Duration::from_secs(15)));
    }
    #[test]
    fn restrictive_and_malformed_policies_fail_closed() {
        for value in [
            "",
            "private, max-age=10",
            "no-store, max-age=10",
            "max-age=x",
            "max-age=-1",
            "max-age=1, max-age=2",
            "max-age=1, stale-while-revalidate=x",
            "max-age=18446744073709551616",
            "max-age=20, future-extension",
        ] {
            assert!(policy(value).is_none(), "{value}");
        }
        for value in [
            "max-age=10, must-revalidate, stale-while-revalidate=20",
            "max-age=10, no-cache, stale-while-revalidate=20",
            "s-maxage=1, max-age=9, stale-while-revalidate=20",
        ] {
            assert_eq!(
                policy(value).unwrap().stale_while_revalidate,
                Duration::ZERO
            );
        }
        assert_eq!(
            policy("max-age=\"10\"").unwrap().max_age,
            Duration::from_secs(10)
        );
    }
    #[test]
    fn validators_age_and_variant_guards() {
        let mut h = HeaderMap::new();
        h.insert(header::ETAG, "W/\"v1\"".parse().unwrap());
        assert_eq!(
            HttpCachePolicy::from_headers(&h, Duration::ZERO)
                .unwrap()
                .max_age,
            Duration::ZERO
        );
        h.insert(
            header::CACHE_CONTROL,
            "max-age=10, stale-while-revalidate=5".parse().unwrap(),
        );
        h.insert(header::AGE, "9".parse().unwrap());
        let p = HttpCachePolicy::from_headers(&h, Duration::from_secs(1)).unwrap();
        assert_eq!(p.remaining(Duration::ZERO), Duration::ZERO);
        assert!(p.allows_stale(Duration::from_secs(4)));
        h.insert(header::AGE, "invalid".parse().unwrap());
        assert!(HttpCachePolicy::from_headers(&h, Duration::ZERO).is_none());
        h.remove(header::AGE);
        for name in [header::VARY, header::SET_COOKIE] {
            h.insert(name.clone(), "anything".parse().unwrap());
            assert!(HttpCachePolicy::from_headers(&h, Duration::ZERO).is_none());
            h.remove(name);
        }
        for tag in ["x", "\"x\",\"y\"", "w/\"x\"", "\"a b\""] {
            assert!(!valid_etag(tag));
        }
    }
}
