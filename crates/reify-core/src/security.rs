//! Shared conservative admission rules for untrusted discovery and public plans.

/// Whether a form field name may identify private data or a dangerous action.
pub fn hidden_name_is_private(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    [
        "password",
        "passwd",
        "signature",
        "email",
        "tel",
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
        "delete",
        "checkout",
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

/// Whether separated words or camelCase text describe a potentially mutating action.
pub fn unsafe_form_text(value: &str) -> bool {
    let mut separated = String::with_capacity(value.len());
    let mut previous_lower = false;
    for character in value.chars() {
        if previous_lower && character.is_ascii_uppercase() {
            separated.push(' ');
        }
        previous_lower = character.is_ascii_lowercase();
        separated.push(character.to_ascii_lowercase());
    }
    let words: Vec<_> = separated
        .split(|c: char| !c.is_ascii_alphanumeric())
        .collect();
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

/// Conservatively identify credential prefixes, opaque tokens, hashes, UUIDs and JWTs.
/// This is context-free screening, not a substitute for excluding known credentials.
pub fn secret_like_value(value: &str) -> bool {
    let lowercase = value.to_ascii_lowercase();
    let parts: Vec<_> = lowercase
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|part| !part.is_empty())
        .collect();
    let uuid_like = uuid::Uuid::parse_str(value).is_ok();
    let jwt_like = {
        let segments: Vec<_> = value.split('.').collect();
        segments.len() == 3
            && segments.iter().all(|segment| {
                !segment.is_empty()
                    && segment
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
            })
    };
    let credential_prefix = [
        "bearer",
        "basic",
        "token",
        "secret",
        "csrf",
        "xsrf",
        "session",
        "auth",
        "sk-",
        "sk_",
        "ghp_",
        "github_pat_",
        "glpat-",
        "xox",
        "akia",
        "eyj",
    ]
    .iter()
    .any(|prefix| lowercase.starts_with(prefix));

    uuid_like
        || jwt_like
        || credential_prefix
        || value.len() >= 16 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
        || parts.iter().any(|part| {
            matches!(
                *part,
                "secret" | "token" | "password" | "passwd" | "credential"
            ) || part.len() >= 24
                || part.len() >= 16 && part.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
}

/// Admit a bounded JSON search body whose fields and values do not carry
/// credential markers or private identifiers.
pub fn public_search_body(body: &serde_json::Value) -> bool {
    fn public_values(value: &serde_json::Value, depth: usize) -> bool {
        if depth >= 16 {
            return false;
        }
        match value {
            serde_json::Value::Object(fields) => {
                fields.len() <= 64
                    && fields.iter().all(|(name, value)| {
                        !hidden_name_is_private(name)
                            && !unsafe_form_text(name)
                            && public_values(value, depth + 1)
                    })
            }
            serde_json::Value::Array(values) => {
                values.len() <= 64 && values.iter().all(|value| public_values(value, depth + 1))
            }
            serde_json::Value::String(value) => {
                value.len() <= 4096
                    && !value.chars().any(char::is_control)
                    // A public index attribute may be named "author".
                    && (value == "author" || !secret_like_value(value))
            }
            _ => true,
        }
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

    let Some(fields) = body.as_object() else {
        return false;
    };
    if !public_values(body, 0)
        || fields.get("params").is_some_and(|params| {
            !params.as_str().is_some_and(|params| {
                url::form_urlencoded::parse(params.as_bytes())
                    .enumerate()
                    .all(|(index, (name, value))| {
                        index < 64
                            && !name.contains(['%', '\u{fffd}'])
                            && !value.contains(['%', '\u{fffd}'])
                            && !hidden_name_is_private(&name)
                            && !unsafe_form_text(&name)
                            && public_values(&serde_json::Value::String(value.into_owned()), 1)
                    })
            })
        })
    {
        return false;
    }
    fields
        .get("query")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|query| query.len() <= 256)
        || fields
            .get("params")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|params| {
                params.len() <= 4096
                    && url::form_urlencoded::parse(params.as_bytes())
                        .any(|(name, value)| search_key(&name) && value.len() <= 256)
            })
}

/// Match Algolia's HTTPS search endpoint with exactly one public browser API key.
pub fn is_algolia_search_url(url: &url::Url) -> bool {
    if url.scheme() != "https"
        || url.port_or_known_default() != Some(443)
        || !url.username().is_empty()
        || url.password().is_some()
        || !url
            .host_str()
            .is_some_and(|host| host.ends_with(".algolia.net"))
    {
        return false;
    }
    let Some(segments) = url.path_segments() else {
        return false;
    };
    let segments: Vec<_> = segments.collect();
    if segments.len() != 4
        || segments[0] != "1"
        || segments[1] != "indexes"
        || segments[2].is_empty()
        || !segments[2]
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
        || segments[3] != "query"
    {
        return false;
    }
    let mut api_keys = 0;
    for (name, value) in url.query_pairs() {
        if name.eq_ignore_ascii_case("x-algolia-api-key") {
            api_keys += 1;
            if value.len() != 32 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return false;
            }
        }
    }
    api_keys == 1
}

/// Admit only short, public scalar defaults from an inspected hidden form control.
pub fn safe_hidden_control(name: &str, value: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_.:[]-".contains(&byte))
        && !hidden_name_is_private(name)
        && !unsafe_form_text(name)
        && !value.trim().is_empty()
        && value.len() <= 64
        && value.bytes().enumerate().all(|(index, byte)| {
            byte.is_ascii_alphanumeric() || index > 0 && b"_.:-".contains(&byte)
        })
        && !hidden_name_is_private(value)
        && !unsafe_form_text(value)
        && !secret_like_value(value)
}

/// Admit a bounded public example without truncating or publishing credential prefixes.
/// Callers must separately reject values containing credentials known to their session.
pub fn safe_example_string(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_.:,-".contains(&byte))
        && !secret_like_value(value)
}

/// Match an exact host or its DNS subdomains at complete label boundaries.
/// IP literals match only themselves. Case, IDNA and a final DNS dot normalize.
/// This does not authorize credentials, schemes, ports or an origin change.
pub fn is_first_party_host(target: &str, candidate: &str) -> bool {
    let parse = |host: &str| {
        let host = host.strip_suffix('.').unwrap_or(host);
        if host.is_empty() || host.split('.').any(str::is_empty) {
            return None;
        }
        url::Host::parse(host).ok()
    };
    match (parse(target), parse(candidate)) {
        (Some(url::Host::Domain(target)), Some(url::Host::Domain(candidate))) => {
            candidate == target
                || candidate
                    .strip_suffix(&target)
                    .is_some_and(|prefix| prefix.ends_with('.'))
        }
        (Some(target), Some(candidate)) => target == candidate,
        _ => false,
    }
}

/// Validate one explicit cross-origin API host rule.
///
/// Rules are exact DNS names or `*.domain` subdomain suffixes. Wildcards,
/// schemes, ports, paths, IP literals, and single-label public suffixes are
/// rejected at the configuration boundary.
pub fn validate_api_host_rule(rule: &str) -> Result<String, &'static str> {
    let rule = rule.strip_suffix('.').unwrap_or(rule);
    if rule.is_empty()
        || rule.contains(['/', ':', '@', '?', '#'])
        || rule.chars().any(char::is_whitespace)
        || rule == "*"
    {
        return Err("API host rules must be hostnames, not URLs or wildcards");
    }
    let (wildcard, host) = rule
        .strip_prefix("*.")
        .map_or((false, rule), |host| (true, host));
    if host.is_empty() || host.contains('*') {
        return Err("API host rules allow only an explicit *.domain suffix");
    }
    let parsed = url::Host::parse(host).map_err(|_| "invalid API host rule")?;
    let url::Host::Domain(host) = parsed else {
        return Err("API host rules cannot target IP literals");
    };
    let labels = host.split('.').collect::<Vec<_>>();
    if labels.len() < 2
        || labels.iter().any(|label| {
            label.is_empty()
                || !label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
        })
    {
        return Err("API host rules must name a DNS host");
    }
    Ok(if wildcard {
        format!("*.{}", host.to_ascii_lowercase())
    } else {
        host.to_ascii_lowercase()
    })
}

/// Match an API host rule against a candidate host at complete DNS labels.
pub fn api_host_rule_matches(rule: &str, candidate: &str) -> bool {
    let candidate = candidate
        .strip_suffix('.')
        .unwrap_or(candidate)
        .to_ascii_lowercase();
    let rule = rule.strip_suffix('.').unwrap_or(rule).to_ascii_lowercase();
    if let Some(suffix) = rule.strip_prefix("*.") {
        candidate != suffix
            && candidate
                .strip_suffix(suffix)
                .is_some_and(|prefix| prefix.ends_with('.'))
    } else {
        candidate == rule
    }
}

/// Whether a candidate URL is an explicitly allowlisted API origin.
pub fn is_allowed_api_origin(page: &url::Url, candidate: &url::Url, rules: &[String]) -> bool {
    page.scheme() == candidate.scheme()
        && page.port_or_known_default() == candidate.port_or_known_default()
        && candidate.username().is_empty()
        && candidate.password().is_none()
        && candidate
            .host_str()
            .is_some_and(|host| rules.iter().any(|rule| api_host_rule_matches(rule, host)))
}

#[cfg(test)]
mod tests {
    use super::public_search_body;
    use serde_json::json;

    #[test]
    fn search_params_screen_every_decoded_field_even_with_a_direct_query() {
        assert!(public_search_body(
            &json!({"params":"query=stories&page=0"})
        ));
        for params in [
            "query=stories&csrf=fixture",
            "query=stories&userToken=alice",
            "query=stories&source=Bearer%20private",
            "query=stories&source=%00private",
            "query=stories&%2574oken=private",
        ] {
            assert!(!public_search_body(&json!({"params":params})), "{params}");
            assert!(
                !public_search_body(&json!({"query":"stories","params":params})),
                "{params}"
            );
        }
    }

    #[test]
    fn public_index_attributes_do_not_become_credentials() {
        assert!(public_search_body(&json!({"query":"","page":0})));
        assert!(public_search_body(&json!({
            "query":"stories",
            "restrictSearchableAttributes":["title","comment_text","url","story_text","author"]
        })));
        assert!(!public_search_body(
            &json!({"query":"stories","authorization":"author"})
        ));
    }
}
