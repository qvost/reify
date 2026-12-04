//! Request policy and per-request provenance for bounded, read-only discovery.
use crate::action::{ActionResult, FormConstraints, FormControl};
use reify_core::security::{
    hidden_name_is_private as private_name, is_first_party_host, safe_hidden_control,
    secret_like_value, unsafe_form_text,
};
use serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fmt;
use url::Url;

/// This state exists only after the passive navigation has settled. The browser
/// pauses every subsequent request before dispatch, including handler side effects.
pub(crate) struct Discovery {
    pub(crate) page: Url,
    term: String,
    allowed_api_hosts: Vec<String>,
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
    unsafe_form_text(&decoded)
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
            "search" | "query" | "find" | "browse" | "catalog" | "s" | "results"
        )
    })
}

fn search_key(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "q" | "query"
            | "search"
            | "term"
            | "keyword"
            | "keywords"
            | "s"
            | "k"
            | "text"
            | "search_query"
    )
}

pub(crate) fn search_response(url: &Url) -> bool {
    search_path(url) && url.query_pairs().any(|(name, _)| search_key(&name))
}

fn next_query_byte(bytes: &mut std::iter::Peekable<std::str::Bytes<'_>>) -> Option<u8> {
    loop {
        match bytes.next()? {
            b'#' => {
                for byte in bytes.by_ref() {
                    if matches!(byte, b'\r' | b'\n') {
                        break;
                    }
                }
            }
            b' ' | b'\r' | b'\n' | b'\t' | b',' => {}
            byte => return Some(byte),
        }
    }
}

fn public_string(value: &str) -> bool {
    value.len() <= 256 && !value.chars().any(char::is_control) && !secret_like_value(value)
}

/// Admit one query operation and its fragments. Inspect the complete document,
/// including decoded inline inputs, before dispatching any request bytes.
fn read_only_query(query: &str) -> bool {
    if query.len() > 64 * 1024 || query.contains("\"\"\"") {
        return false;
    }
    let mut bytes = query.bytes().peekable();
    let mut delimiters = Vec::new();
    let mut root_selection = false;
    let mut complete = true;
    let mut operation = false;
    while let Some(byte) = next_query_byte(&mut bytes) {
        match byte {
            b'"' => {
                if complete || !delimiters.contains(&b'(') {
                    return false;
                }
                let start = query.len() - bytes.len() - 1;
                let mut closed = false;
                while let Some(byte) = bytes.next() {
                    match byte {
                        b'\\' => {
                            if bytes.next().is_none() {
                                return false;
                            }
                        }
                        b'"' => {
                            closed = true;
                            break;
                        }
                        0..=31 => return false,
                        _ => {}
                    }
                }
                if !closed
                    || !serde_json::from_str::<String>(&query[start..query.len() - bytes.len()])
                        .is_ok_and(|value| public_string(&value))
                {
                    return false;
                }
            }
            b'a'..=b'z' | b'A'..=b'Z' | b'_' => {
                let mut name = String::from(char::from(byte));
                while bytes
                    .peek()
                    .is_some_and(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
                {
                    if let Some(byte) = bytes.next() {
                        name.push(char::from(byte));
                    }
                }
                if matches!(name.as_str(), "mutation" | "subscription") {
                    return false;
                }
                if complete {
                    match name.as_str() {
                        "query" if !operation => operation = true,
                        "fragment" => {}
                        _ => return false,
                    }
                    complete = false;
                    root_selection = false;
                }
                if delimiters.contains(&b'(')
                    && next_query_byte(&mut bytes.clone()) == Some(b':')
                    && (private_name(&name) || unsafe_form_text(&name))
                {
                    return false;
                }
            }
            b'{' | b'(' | b'[' => {
                if delimiters.len() >= 64 {
                    return false;
                }
                if complete {
                    if byte != b'{' || operation {
                        return false;
                    }
                    operation = true;
                    complete = false;
                    root_selection = false;
                }
                root_selection |= byte == b'{' && delimiters.is_empty();
                delimiters.push(byte);
            }
            b'}' | b')' | b']' => {
                let expected = match byte {
                    b'}' => b'{',
                    b')' => b'(',
                    _ => b'[',
                };
                if delimiters.pop() != Some(expected) {
                    return false;
                }
                complete = root_selection && delimiters.is_empty();
            }
            b'0'..=b'9' | b'-' | b'.' | b':' | b'$' | b'!' | b'=' | b'@' if !complete => {}
            _ => return false,
        }
    }
    complete && operation && delimiters.is_empty()
}

fn public_variables(value: &Value, depth: usize) -> bool {
    if depth >= 16 {
        return false;
    }
    match value {
        Value::Object(fields) => {
            fields.len() <= 64
                && fields.iter().all(|(name, value)| {
                    !private_name(name)
                        && !unsafe_form_text(name)
                        && public_variables(value, depth + 1)
                })
        }
        Value::Array(values) => {
            values.len() <= 64
                && values
                    .iter()
                    .all(|value| public_variables(value, depth + 1))
        }
        Value::String(value) => public_string(value),
        _ => true,
    }
}

struct UniqueJson(Value);

impl<'de> Deserialize<'de> for UniqueJson {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct JsonVisitor;

        impl<'de> Visitor<'de> for JsonVisitor {
            type Value = UniqueJson;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a JSON value without duplicate object keys")
            }

            fn visit_bool<E>(self, value: bool) -> Result<Self::Value, E> {
                Ok(UniqueJson(Value::Bool(value)))
            }

            fn visit_i64<E>(self, value: i64) -> Result<Self::Value, E> {
                Ok(UniqueJson(Value::Number(value.into())))
            }

            fn visit_u64<E>(self, value: u64) -> Result<Self::Value, E> {
                Ok(UniqueJson(Value::Number(value.into())))
            }

            fn visit_f64<E>(self, value: f64) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                serde_json::Number::from_f64(value)
                    .map(|number| UniqueJson(Value::Number(number)))
                    .ok_or_else(|| E::custom("invalid JSON number"))
            }

            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E> {
                Ok(UniqueJson(Value::String(value.to_owned())))
            }

            fn visit_string<E>(self, value: String) -> Result<Self::Value, E> {
                Ok(UniqueJson(Value::String(value)))
            }

            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(UniqueJson(Value::Null))
            }

            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(UniqueJson(Value::Null))
            }

            fn visit_seq<A>(self, mut sequence: A) -> Result<Self::Value, A::Error>
            where
                A: SeqAccess<'de>,
            {
                let mut values = Vec::new();
                while let Some(UniqueJson(value)) = sequence.next_element()? {
                    values.push(value);
                    if values.len() > 4096 {
                        return Err(de::Error::custom("JSON array is too large"));
                    }
                }
                Ok(UniqueJson(Value::Array(values)))
            }

            fn visit_map<A>(self, mut object: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut fields = serde_json::Map::new();
                while let Some(name) = object.next_key::<String>()? {
                    if fields.contains_key(&name) || fields.len() >= 4096 {
                        return Err(de::Error::custom("invalid or oversized JSON object"));
                    }
                    let UniqueJson(value) = object.next_value()?;
                    fields.insert(name, value);
                }
                Ok(UniqueJson(Value::Object(fields)))
            }
        }

        deserializer.deserialize_any(JsonVisitor)
    }
}

fn safe_algolia_query_url(url: &Url) -> bool {
    if !reify_core::security::is_algolia_search_url(url) {
        return false;
    }
    let mut other_pairs = Vec::new();
    for (name, value) in url.query_pairs() {
        if !name.eq_ignore_ascii_case("x-algolia-api-key") {
            other_pairs.push((name.into_owned(), value.into_owned()));
        }
    }
    let mut checked = url.clone();
    if other_pairs.is_empty() {
        checked.set_query(None);
    } else {
        checked.set_query(Some(
            &url::form_urlencoded::Serializer::new(String::new())
                .extend_pairs(other_pairs)
                .finish(),
        ));
    }
    safe_url(&checked)
}

pub(crate) fn json_request_body(request: &serde_json::Map<String, Value>) -> Option<Value> {
    let body = request
        .get("postData")?
        .as_str()
        .filter(|body| body.len() <= 64 * 1024)?;
    let headers = request.get("headers")?.as_object()?;
    let mime = headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("content-type"))?
        .1
        .as_str()?;
    let mime = mime.split(';').next()?.trim();
    // Algolia's browser client sends JSON under a CORS-safelisted form MIME.
    let algolia_form_json = mime.eq_ignore_ascii_case("application/x-www-form-urlencoded")
        && request
            .get("url")?
            .as_str()
            .is_some_and(|url| Url::parse(url).is_ok_and(|url| safe_algolia_query_url(&url)));
    if !mime.eq_ignore_ascii_case("application/json") && !algolia_form_json {
        return None;
    }
    serde_json::from_str::<UniqueJson>(body)
        .ok()
        .map(|UniqueJson(value)| value)
}

fn read_only_graphql(body: &Value) -> bool {
    body.as_object().is_some_and(|fields| {
        fields
            .keys()
            .all(|name| matches!(name.as_str(), "query" | "variables" | "operationName"))
            && body["query"].as_str().is_some_and(read_only_query)
            && fields.get("operationName").is_none_or(|name| {
                name.is_null()
                    || name.as_str().is_some_and(|name| {
                        name.len() <= 128
                            && name
                                .bytes()
                                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
                    })
            })
            && fields
                .get("variables")
                .is_none_or(|value| public_variables(value, 0))
    })
}

impl Discovery {
    #[allow(dead_code)]
    pub(crate) fn new(page: Url, term: String) -> Self {
        Self::new_with_allowed_api_hosts(page, term, Vec::new())
    }

    pub(crate) fn new_with_allowed_api_hosts(
        page: Url,
        term: String,
        allowed_api_hosts: Vec<String>,
    ) -> Self {
        Self {
            page,
            term,
            allowed_api_hosts,
            selected: None,
            requests: HashMap::new(),
        }
    }

    pub(crate) fn allows_api_origin(&self, url: &Url) -> bool {
        url.origin() != self.page.origin()
            && reify_core::security::is_allowed_api_origin(&self.page, url, &self.allowed_api_hosts)
    }

    pub(crate) fn is_read_only_search_post(
        &self,
        url: &Url,
        method: &str,
        body: Option<&Value>,
    ) -> bool {
        method == "POST"
            && self.allows_api_origin(url)
            && safe_algolia_query_url(url)
            && body.is_some_and(reify_core::security::public_search_body)
    }

    pub(crate) fn select(&mut self, action: &ActionResult) {
        self.selected = (action.search_input && action.page.origin() == self.page.origin())
            .then(|| action.form.clone());
    }

    /// Subdomains share the page's scheme and port. A verified native form may cross HTTP only
    /// on its same-host canonical trailing-slash redirect chain; it never widens
    /// the capture scope or qualifies an HTTP response as a trusted search tool.
    pub(crate) fn allows(
        &self,
        url: &Url,
        method: &str,
        request_id: Option<&str>,
        body: Option<&Value>,
    ) -> bool {
        let first_party = url.origin() == self.page.origin()
            || url.scheme() == self.page.scheme()
                && url.port_or_known_default() == self.page.port_or_known_default()
                && url.host_str() != self.page.host_str()
                && self
                    .page
                    .host_str()
                    .zip(url.host_str())
                    .is_some_and(|(page, host)| is_first_party_host(page, host));
        let allowlisted =
            reify_core::security::is_allowed_api_origin(&self.page, url, &self.allowed_api_hosts);
        let scope = first_party || allowlisted;
        (safe_url(url) || allowlisted && safe_algolia_query_url(url))
            && match method {
                "GET" => {
                    scope
                        || request_id
                            .and_then(|id| self.requests.get(id))
                            .is_some_and(|(previous, form)| canonical(previous, url, form))
                }
                "POST" => {
                    scope
                        && body.is_some_and(|body| {
                            read_only_graphql(body)
                                || self.is_read_only_search_post(url, method, Some(body))
                        })
                }
                _ => false,
            }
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
            assert!(discovery.allows(&url, "GET", Some("search"), None));
            assert_eq!(discovery.controls("search", &url).is_some(), index != 1);
        }
        assert!(!discovery.allows(
            &"http://arxiv.org/search/?query=papers".parse().unwrap(),
            "GET",
            Some("unrelated"),
            None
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
                !discovery.allows(&url.parse().unwrap(), method, None, None),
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

    #[test]
    fn first_party_subdomains_keep_scheme_port_and_hostname_boundaries() {
        let discovery = Discovery::new("https://example.com/".parse().unwrap(), "books".into());
        for allowed in [
            "https://example.com/api/search",
            "https://api.example.com/catalog",
            "https://nested.api.example.com/results",
        ] {
            assert!(
                discovery.allows(&allowed.parse().unwrap(), "GET", None, None),
                "{allowed}"
            );
        }
        for denied in [
            "https://example.com.evil.test/search",
            "https://notexample.com/search",
            "https://other.test/search",
            "http://api.example.com/search",
            "https://api.example.com:8443/search",
            "https://api.example.com/search?token=private",
            "https://private@api.example.com/search",
        ] {
            assert!(
                !discovery.allows(&denied.parse().unwrap(), "GET", None, None),
                "{denied}"
            );
        }
        let discovery = Discovery::new("https://www.example.com/".parse().unwrap(), "books".into());
        assert!(!discovery.allows(
            &"https://api.example.com/search".parse().unwrap(),
            "GET",
            None,
            None
        ));
    }

    #[test]
    fn allowlisted_algolia_search_post_with_public_key_is_admitted_without_cookies() {
        let page = Url::parse("https://hn.algolia.com/").unwrap();
        let discovery = Discovery::new_with_allowed_api_hosts(
            page.clone(),
            "stories".into(),
            vec!["*.algolia.net".into()],
        );
        let endpoint: Url = "https://uj5wyc0l7x-dsn.algolia.net/1/indexes/Item_dev/query?x-algolia-api-key=0123456789abcdef0123456789abcdef&x-algolia-application-id=UJ5WYC0L7X"
            .parse()
            .unwrap();
        let body = serde_json::json!({"query":"stories","page":0,"hitsPerPage":20});
        assert!(discovery.allows(&endpoint, "POST", None, Some(&body)));
        let other_api = Discovery::new_with_allowed_api_hosts(
            page.clone(),
            "stories".into(),
            vec!["api.example.net".into()],
        );
        assert!(!other_api.allows(
            &"https://api.example.net/search".parse().unwrap(),
            "POST",
            None,
            Some(&serde_json::json!({"query":"stories","action":"delete"}))
        ));
        assert!(!safe_algolia_query_url(
            &endpoint
                .as_str()
                .replace("https:", "http:")
                .parse()
                .unwrap()
        ));
        assert!(!discovery.allows(
            &"https://uj5wyc0l7x-dsn.algolia.net/1/indexes/Item_dev/query?x-algolia-api-key=0123456789abcdef0123456789abcdef"
                .parse()
                .unwrap(),
            "POST",
            None,
            Some(&serde_json::json!({"query":"stories","token":"private"}))
        ));
        assert!(!discovery.allows(
            &"https://uj5wyc0l7x-dsn.algolia.net/1/indexes/Item_dev/query?x-algolia-api-key=short"
                .parse()
                .unwrap(),
            "POST",
            None,
            Some(&body)
        ));
        assert!(!discovery.allows(
            &endpoint,
            "POST",
            None,
            Some(&serde_json::json!({"query":"stories","delete":true}))
        ));
        let not_allowlisted = Discovery::new(page, "stories".into());
        assert!(!not_allowlisted.allows(&endpoint, "POST", None, Some(&body)));
    }

    #[test]
    fn algolia_browser_json_with_form_content_type_is_parsed_only_at_its_endpoint() {
        let request = |url| {
            serde_json::json!({
                "url":url,
                "headers":{"Content-Type":"application/x-www-form-urlencoded"},
                "postData":"{\"query\":\"stories\"}"
            })
        };
        let endpoint = "https://search.algolia.net/1/indexes/Item_dev/query?x-algolia-api-key=0123456789abcdef0123456789abcdef";
        assert_eq!(
            json_request_body(request(endpoint).as_object().unwrap()),
            Some(serde_json::json!({"query":"stories"}))
        );
        assert!(
            json_request_body(request("https://example.com/search").as_object().unwrap()).is_none()
        );
    }

    #[test]
    fn graphql_post_requires_a_complete_bounded_read_only_json_envelope() {
        let discovery = Discovery::new("https://example.com/".parse().unwrap(), "books".into());
        let endpoint = "https://api.example.com/graphql".parse().unwrap();
        for query in [
            "{ books { title } }",
            "query Books($q: String) { books(q: $q) { id } }",
            "# comment\nquery { books { id } }",
            "query { books(text: \"mutation\") { id } }",
        ] {
            let body = serde_json::json!({"query":query,"variables":{"q":"books"}});
            assert!(
                discovery.allows(&endpoint, "POST", None, Some(&body)),
                "{query}"
            );
        }
        for body in [
            serde_json::json!({"query":"mutation { publish { id } }"}),
            serde_json::json!({"query":"query { books { id } } mutation { touch }"}),
            serde_json::json!({"query":"# query\nmutation { touch }"}),
            serde_json::json!({"query":"subscription { books { id } }"}),
            serde_json::json!({"query":"query { books { id }"}),
            serde_json::json!({"query":"query { books }", "extensions":{"operation":"private"}}),
            serde_json::json!({"query":"query { books }", "variables":{"token":"private"}}),
            serde_json::json!({"query":"query { books }", "variables":{"q":"Bearer private"}}),
            serde_json::json!({"query":"{".repeat(65) + &"}".repeat(65)}),
            serde_json::json!({"query":" ".repeat(65537)}),
            serde_json::json!([{"query":"query { books }"}]),
        ] {
            assert!(
                !discovery.allows(&endpoint, "POST", None, Some(&body)),
                "{body}"
            );
        }
        let body = serde_json::json!({"query":"{ books { id } }"});
        assert!(!discovery.allows(
            &"https://evil.test/graphql".parse().unwrap(),
            "POST",
            None,
            Some(&body)
        ));
        assert!(!discovery.allows(&endpoint, "POST", None, None));
        assert!(!discovery.allows(&endpoint, "PUT", None, Some(&body)));
        let request =
            |data, mime| serde_json::json!({"headers":{"Content-Type":mime},"postData":data});
        for (data, mime) in [
            (
                r#"{"query":"mutation { touch }","query":"{ books }"}"#,
                "application/json",
            ),
            (
                r#"{"query":"{ books }"}"#,
                "application/x-www-form-urlencoded",
            ),
        ] {
            assert!(json_request_body(request(data, mime).as_object().unwrap()).is_none());
        }
    }

    #[test]
    fn graphql_comments_end_at_carriage_return_or_line_feed() {
        let discovery = Discovery::new("https://example.com/".parse().unwrap(), "books".into());
        let endpoint = "https://example.com/graphql".parse().unwrap();
        for ending in ["\r", "\r\n", "\n"] {
            let body = serde_json::json!({"query":format!("query Books {{ books {{ id }} }} # comment{ending}mutation Touch {{ touch }}"),"operationName":"Touch"});
            assert!(
                !discovery.allows(&endpoint, "POST", None, Some(&body)),
                "{ending:?}"
            );
            let body = serde_json::json!({"query":format!("# comment{ending}query Books {{ books {{ id }} }}"),"operationName":"Books"});
            assert!(
                discovery.allows(&endpoint, "POST", None, Some(&body)),
                "{ending:?}"
            );
        }
    }

    #[test]
    fn graphql_inline_inputs_use_the_public_variable_policy() {
        for query in [
            r#"{ books(q: "Bearer private") { id } }"#,
            r#"{ books(q: "\u0042earer private") { id } }"#,
            r#"{ books(q: "line\nbreak") { id } }"#,
            r#"{ books(apiKey: "fixture") { id } }"#,
            "{ books(token # comment\r: \"fixture\") { id } }",
            r#"{ books(input: {credentials: "fixture"}) { id } }"#,
        ] {
            assert!(!read_only_query(query), "{query}");
        }
        assert!(!read_only_query(&format!(
            "{{ books(q: \"{}\") {{ id }} }}",
            "a".repeat(257)
        )));
        assert!(read_only_query(r#"{ books(q: "public books") { id } }"#));
    }

    #[test]
    fn graphql_fragments_are_read_only_without_admitting_another_operation() {
        for query in [
            "query Books { books { ...Book } } fragment Book on Book { id }",
            "fragment Book on Book { id } query Books { books { ...Book } }",
            "query Books($filter: Filter = {category: \"public\"}) { books(filter: $filter) { ...Book } } fragment Book on Book { id }",
        ] {
            assert!(read_only_query(query), "{query}");
        }
        for query in [
            "query Books { books { ...Book } } fragment Book on Book { id } mutation Touch { touch }",
            "fragment Book on Book { id } mutation Touch { touch }",
            "fragment Book on Book { id }",
        ] {
            assert!(!read_only_query(query), "{query}");
        }
    }

    #[test]
    fn public_search_routes_and_query_aliases_keep_exact_term_provenance() {
        for path in ["browse", "catalog", "s", "results"] {
            for key in ["s", "k", "text", "search_query"] {
                let page: Url = "https://example.com/".parse().unwrap();
                let mut discovery = Discovery::new(page.clone(), "books".into());
                discovery.select(&ActionResult {
                    destination: None,
                    form: None,
                    page,
                    revealed: false,
                    search_input: true,
                });
                let url = format!("https://example.com/{path}?{key}=books")
                    .parse()
                    .unwrap();
                assert!(search_response(&url));
                discovery.request("search", &url, "GET", false);
                assert_eq!(
                    discovery.controls("search", &url).unwrap().controls[0].name,
                    key
                );
                let unrelated = format!("https://example.com/{path}?{key}=other")
                    .parse()
                    .unwrap();
                discovery.request("search", &unrelated, "GET", false);
                assert!(discovery.controls("search", &unrelated).is_none());
            }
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
