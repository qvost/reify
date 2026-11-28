//! Request policy and per-request provenance for bounded, read-only discovery.
use crate::action::{
    ActionResult, FormConstraints, FormControl, safe_hidden_control, secret_like_value,
};
use std::collections::{HashMap, HashSet};
use url::Url;

/// This state exists only after the passive navigation has settled. The browser
/// pauses every subsequent request before dispatch, including handler side effects.
pub(crate) struct Discovery {
    pub(crate) page: Url,
    term: String,
    selected: Option<Option<FormConstraints>>,
    requests: HashMap<String, (Url, FormConstraints)>,
}

fn unsafe_text(text: &str) -> bool {
    // Decode once and reject residual encoding. Match word boundaries and camel
    // case, rather than substrings such as "author" or "credit" in public queries.
    let decoded = url::form_urlencoded::parse(text.as_bytes())
        .flat_map(|(key, value)| [key.into_owned(), value.into_owned()])
        .collect::<Vec<_>>()
        .join(" ");
    if decoded.contains(['%', '\u{fffd}']) {
        return true;
    }
    let mut separated = String::with_capacity(decoded.len());
    let mut previous_lower = false;
    for c in decoded.chars() {
        if previous_lower && c.is_ascii_uppercase() {
            separated.push(' ');
        }
        previous_lower = c.is_ascii_lowercase();
        separated.push(c.to_ascii_lowercase());
    }
    let words: Vec<_> = separated.split(|c: char| !c.is_alphanumeric()).collect();
    words.iter().any(|word| {
        [
            "delete",
            "remove",
            "create",
            "update",
            "send",
            "checkout",
            "pay",
            "buy",
            "logout",
            "signout",
            "purchase",
            "reset",
            "destroy",
            "unsubscribe",
        ]
        .contains(word)
    }) || words
        .windows(2)
        .any(|pair| pair == ["log", "out"] || pair == ["sign", "out"])
}

fn private_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    [
        "password",
        "passwd",
        "signature",
        "email",
        "phone",
        "address",
        "account",
        "user",
        "customer",
        "token",
        "secret",
        "csrf",
        "xsrf",
        "session",
        "credential",
        "cookie",
        "payment",
        "card",
    ]
    .iter()
    .any(|word| name.contains(word))
        || name.replace(['_', '-'], "").contains("apikey")
        || name
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|word| {
                matches!(
                    word,
                    "auth"
                        | "authorization"
                        | "key"
                        | "keys"
                        | "sid"
                        | "jwt"
                        | "nonce"
                        | "otp"
                        | "pwd"
                )
            })
}

fn safe_url(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https")
        && url.username().is_empty()
        && url.password().is_none()
        && url.as_str().len() <= 8192
        && !unsafe_text(&format!(
            "{} {}",
            url.path(),
            url.query().unwrap_or_default()
        ))
        && !url
            .query_pairs()
            .any(|(name, value)| private_name(&name) || secret_like_value(&value))
}

fn submitted_hidden_defaults(url: &Url, form: &FormConstraints) -> bool {
    let mut names = HashSet::new();
    form.controls.iter().all(|control| {
        if !names.insert(control.name.as_str()) {
            return false;
        }
        if control.kind != "hidden" {
            return true;
        }
        let Some(value) = control
            .values
            .as_deref()
            .filter(|values| values.len() == 1)
            .and_then(|values| values.first())
        else {
            return false;
        };
        if !safe_hidden_control(&control.name, value) {
            return false;
        }
        let mut pairs = url
            .query_pairs()
            .filter(|(name, _)| name.as_ref() == control.name);
        pairs
            .next()
            .is_some_and(|(_, observed)| observed.as_ref() == value.as_str())
            && pairs.next().is_none()
    })
}

fn search_path(url: &Url) -> bool {
    url.path().split('/').any(|part| {
        matches!(
            part.split('.').next().unwrap_or(""),
            "search" | "query" | "find"
        )
    })
}

fn search_key(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "q" | "query" | "search" | "term" | "keyword" | "keywords"
    )
}

pub(crate) fn search_response(url: &Url) -> bool {
    search_path(url) && url.query_pairs().any(|(name, _)| search_key(&name))
}

impl Discovery {
    pub(crate) fn new(page: Url, term: String) -> Self {
        Self {
            page,
            term,
            selected: None,
            requests: HashMap::new(),
        }
    }

    pub(crate) fn select(&mut self, action: &ActionResult) {
        self.selected = (action.search_input && action.page.origin() == self.page.origin())
            .then(|| action.form.clone());
    }

    /// Exact origin is mandatory. A verified native form may cross HTTP only
    /// on its same-host canonical trailing-slash redirect chain; it never widens
    /// the capture scope or qualifies an HTTP response as a trusted search tool.
    pub(crate) fn allows(&self, url: &Url, method: &str, request_id: Option<&str>) -> bool {
        method == "GET"
            && safe_url(url)
            && (url.origin() == self.page.origin()
                || request_id
                    .and_then(|id| self.requests.get(id))
                    .is_some_and(|(previous, form)| canonical(previous, url, form)))
    }

    pub(crate) fn request(&mut self, id: &str, url: &Url, method: &str, redirected: bool) {
        let previous = self.requests.remove(id);
        if method != "GET" || !safe_url(url) {
            return;
        }
        if redirected {
            if let Some((previous, form)) = previous
                && canonical(&previous, url, &form)
            {
                self.requests.insert(id.into(), (url.clone(), form));
            }
            return;
        }
        if url.origin() != self.page.origin() || self.requests.len() >= 512 {
            return;
        }
        let Some(selected) = &self.selected else {
            return;
        };
        let form = if let Some(form) = selected {
            if form.method != "GET"
                || form.destination.origin() != url.origin()
                || form.destination.path() != url.path()
                || !url.query_pairs().any(|(name, value)| {
                    value == self.term
                        && form
                            .controls
                            .iter()
                            .any(|control| control.kind == "string" && control.name == name)
                })
                || !submitted_hidden_defaults(url, form)
            {
                return;
            }
            form.clone()
        } else {
            // Form-less inputs supply no HTML constraints. Infer only the query
            // key whose value is the exact probe term on a semantic search path.
            if !search_path(url) {
                return;
            }
            let mut keys = url
                .query_pairs()
                .filter(|(name, value)| search_key(name) && value.as_ref() == self.term);
            let Some((name, _)) = keys.next() else { return };
            if keys.next().is_some() {
                return;
            }
            FormConstraints {
                destination: url.clone(),
                method: "GET".into(),
                controls: vec![FormControl {
                    name: name.into_owned(),
                    kind: "string".into(),
                    required: false,
                    min_length: None,
                    max_length: None,
                    values: None,
                }],
            }
        };
        self.requests.insert(id.into(), (url.clone(), form));
    }

    pub(crate) fn controls(&self, id: &str, url: &Url) -> Option<&FormConstraints> {
        self.requests
            .get(id)
            .filter(|(verified, _)| verified == url && url.origin() == self.page.origin())
            .map(|(_, form)| form)
    }

    pub(crate) fn finish(&mut self, id: &str) {
        self.requests.remove(id);
    }
}

fn canonical(previous: &Url, next: &Url, form: &FormConstraints) -> bool {
    let destination = &form.destination;
    let same_origin = destination.origin() == next.origin();
    let effective_https = destination.scheme() == "https"
        && next.host_str() == destination.host_str()
        && matches!(next.scheme(), "http" | "https")
        && next.port().is_none()
        && destination.port().is_none();
    safe_url(next)
        && (same_origin || effective_https)
        && previous.path().trim_end_matches('/') == next.path().trim_end_matches('/')
        && destination.path().trim_end_matches('/') == next.path().trim_end_matches('/')
        && previous.query() == next.query()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn selected() -> Discovery {
        let page: Url = "https://arxiv.org/".parse().unwrap();
        let destination: Url = "https://arxiv.org/search".parse().unwrap();
        let mut discovery = Discovery::new(page.clone(), "papers".into());
        discovery.select(&ActionResult {
            destination: Some(destination.clone()),
            page,
            revealed: false,
            search_input: true,
            form: Some(FormConstraints {
                destination,
                method: "GET".into(),
                controls: vec![FormControl {
                    name: "query".into(),
                    kind: "string".into(),
                    required: true,
                    min_length: None,
                    max_length: None,
                    values: None,
                }],
            }),
        });
        discovery
    }

    fn selected_with_hidden_defaults() -> Discovery {
        let page: Url = "https://arxiv.org/".parse().unwrap();
        let destination: Url = "https://arxiv.org/search".parse().unwrap();
        let mut discovery = Discovery::new(page.clone(), "papers".into());
        discovery.select(&ActionResult {
            destination: Some(destination.clone()),
            page,
            revealed: false,
            search_input: true,
            form: Some(FormConstraints {
                destination,
                method: "GET".into(),
                controls: vec![
                    FormControl {
                        name: "query".into(),
                        kind: "string".into(),
                        required: true,
                        min_length: None,
                        max_length: None,
                        values: None,
                    },
                    FormControl {
                        name: "searchtype".into(),
                        kind: "hidden".into(),
                        required: false,
                        min_length: None,
                        max_length: None,
                        values: Some(vec!["all".into()]),
                    },
                    FormControl {
                        name: "source".into(),
                        kind: "hidden".into(),
                        required: false,
                        min_length: None,
                        max_length: None,
                        values: Some(vec!["header".into()]),
                    },
                ],
            }),
        });
        discovery
    }

    #[test]
    fn canonical_redirects_retain_only_correlated_get_search_provenance() {
        let mut discovery = selected();
        for (index, url) in [
            "https://arxiv.org/search?query=papers",
            "http://arxiv.org/search/?query=papers",
            "https://arxiv.org/search/?query=papers",
        ]
        .iter()
        .enumerate()
        {
            let url = url.parse().unwrap();
            discovery.request("search", &url, "GET", index > 0);
            assert!(discovery.allows(&url, "GET", Some("search")));
            assert_eq!(discovery.controls("search", &url).is_some(), index != 1);
        }
        assert!(!discovery.allows(
            &"http://arxiv.org/search/?query=papers".parse().unwrap(),
            "GET",
            Some("unrelated")
        ));
        discovery.finish("search");
        assert!(
            discovery
                .controls(
                    "search",
                    &"https://arxiv.org/search/?query=papers".parse().unwrap()
                )
                .is_none()
        );
    }

    #[test]
    fn unsafe_redirect_hops_permanently_invalidate_the_request_chain() {
        for (method, url) in [
            ("POST", "https://arxiv.org/search/?query=papers"),
            ("GET", "https://other.test/search/?query=papers"),
            ("GET", "https://arxiv.org.evil.test/search/?query=papers"),
            ("GET", "https://arxiv.org:8443/search/?query=papers"),
            ("GET", "https://name:private@arxiv.org/search/?query=papers"),
            ("GET", "https://arxiv.org/delete/?query=papers"),
            ("GET", "https://arxiv.org/%2564elete/?query=papers"),
            ("GET", "https://arxiv.org/search/?query=papers&csrf=fixture"),
            ("GET", "https://arxiv.org/search/?query=other"),
        ] {
            let mut discovery = selected();
            discovery.request(
                "search",
                &"https://arxiv.org/search?query=papers".parse().unwrap(),
                "GET",
                false,
            );
            discovery.request("search", &url.parse().unwrap(), method, true);
            let final_url = "https://arxiv.org/search/?query=papers".parse().unwrap();
            discovery.request("search", &final_url, "GET", true);
            assert!(
                discovery.controls("search", &final_url).is_none(),
                "{method} {url}"
            );
        }
    }

    #[test]
    fn unrelated_or_private_requests_do_not_gain_search_provenance() {
        let mut discovery = selected();
        for url in [
            "https://arxiv.org/search?unrelated=1",
            "https://arxiv.org/search?query=other",
            "https://arxiv.org/search?query=papers&token=private",
            "https://arxiv.org/search?query=delete+account",
        ] {
            let url = url.parse().unwrap();
            discovery.request("other", &url, "GET", false);
            assert!(discovery.controls("other", &url).is_none());
        }
        for (method, url) in [
            ("POST", "https://arxiv.org/search"),
            ("GET", "https://evil.test/search"),
            ("GET", "https://arxiv.org/logOut"),
            ("GET", "https://arxiv.org/%64elete"),
            ("GET", "https://arxiv.org/search?session=private"),
        ] {
            assert!(
                !discovery.allows(&url.parse().unwrap(), method, None),
                "{method} {url}"
            );
        }
    }

    #[test]
    fn hidden_defaults_are_bound_to_exactly_one_submitted_query_pair() {
        let valid: Url = "https://arxiv.org/search?query=papers&searchtype=all&source=header"
            .parse()
            .unwrap();
        let mut discovery = selected_with_hidden_defaults();
        discovery.request("search", &valid, "GET", false);
        let controls = discovery.controls("search", &valid).unwrap();
        assert_eq!(
            controls
                .controls
                .iter()
                .filter(|control| control.kind == "hidden")
                .count(),
            2
        );

        for query in [
            "query=papers&source=header",
            "query=papers&searchtype=title&source=header",
            "query=papers&searchtype=all&searchtype=all&source=header",
            "query=papers&searchtype=all&source=header&source=header",
        ] {
            let url: Url = format!("https://arxiv.org/search?{query}").parse().unwrap();
            let mut discovery = selected_with_hidden_defaults();
            discovery.request("search", &url, "GET", false);
            assert!(discovery.controls("search", &url).is_none(), "{query}");
        }
    }

    #[test]
    fn query_values_that_look_like_credentials_are_not_captured() {
        for value in [
            "Bearer+secret",
            "a1b2c3d4e5f6a1b2c3d4e5f6",
            "550e8400-e29b-41d4-a716-446655440000",
            "eyJhbGci.eyJzdWI.signature",
        ] {
            let url: Url = format!("https://arxiv.org/search?query=papers&source={value}")
                .parse()
                .unwrap();
            assert!(!safe_url(&url), "{value}");
        }
    }
}

#[cfg(test)]
mod credential_name_tests {
    use super::*;
    #[test]
    fn conventional_credentials_are_private_but_keywords_remain_public() {
        for name in [
            "api_key",
            "api-key",
            "apiKey",
            "cookie",
            "auth",
            "key",
            "sid",
            "jwt",
            "nonce",
            "otp",
            "pwd",
            "passwd",
            "signature",
        ] {
            assert!(private_name(name), "{name}");
        }
        for name in ["keyword", "keywords", "query", "author", "searchtype"] {
            assert!(!private_name(name), "{name}");
        }
    }
}
