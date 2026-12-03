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
