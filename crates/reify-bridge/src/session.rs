//! Authenticated browser-session API and narrowly scoped extension CORS.
use crate::server::{BridgeState, api_error, authorized_store};
use axum::{
    Json, Router,
    extract::{Query, Request, State},
    middleware::Next,
    response::{IntoResponse, Response},
    routing::get,
};
use http::{HeaderMap, HeaderValue, Method, StatusCode};
use reify_core::domain::AuthContext;
use reify_core::http_headers::check_header_limits;
use serde::Deserialize;
use serde_json::json;
use std::{collections::HashMap, sync::Arc};
use url::Url;

#[derive(Deserialize)]
#[serde(try_from = "String")]
struct BrowserOrigin(Url);
impl TryFrom<String> for BrowserOrigin {
    type Error = &'static str;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        let url = Url::parse(&value).map_err(|_| "invalid browser origin")?;
        if !matches!(url.scheme(), "http" | "https")
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.path() != "/"
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err("expected an HTTP(S) origin without a path or credentials");
        }
        Ok(Self(url))
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionRequest {
    origin: BrowserOrigin,
    #[serde(default)]
    allowed_origins: Vec<BrowserOrigin>,
    headers: HashMap<String, String>,
    ttl_seconds: u32,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OriginRequest {
    origin: BrowserOrigin,
}

pub(super) fn routes() -> Router<Arc<BridgeState>> {
    Router::new()
        .route("/session", axum::routing::post(share).delete(revoke))
        .route("/sessions", get(list))
        .route("/session/auth", get(credentials))
}

pub(super) fn extension_origin(headers: &HeaderMap) -> Option<&HeaderValue> {
    if headers.get_all("origin").iter().count() != 1 {
        return None;
    }
    let origin = headers.get("origin")?;
    let id = origin.to_str().ok()?.strip_prefix("chrome-extension://")?;
    (id.len() == 32 && id.bytes().all(|byte| (b'a'..=b'p').contains(&byte))).then_some(origin)
}

pub(super) async fn cors(request: Request, next: Next) -> Response {
    let origin = if request.headers().contains_key("origin") {
        let Some(origin) = extension_origin(request.headers()) else {
            return api_error(StatusCode::FORBIDDEN, "browser origins are not allowed");
        };
        if !matches!(request.uri().path(), "/health" | "/session" | "/sessions") {
            return api_error(
                StatusCode::FORBIDDEN,
                "extension access is limited to session management",
            );
        }
        Some(origin.clone())
    } else {
        None
    };
    let private_network = request
        .headers()
        .get("access-control-request-private-network")
        .is_some_and(|value| value == "true");
    let mut response = if request.method() == Method::OPTIONS && origin.is_some() {
        StatusCode::NO_CONTENT.into_response()
    } else {
        next.run(request).await
    };
    response
        .headers_mut()
        .insert("cache-control", HeaderValue::from_static("no-store"));
    if let Some(origin) = origin {
        let headers = response.headers_mut();
        headers.insert("access-control-allow-origin", origin);
        headers.insert("vary", HeaderValue::from_static("Origin"));
        headers.insert(
            "access-control-allow-methods",
            HeaderValue::from_static("GET, POST, DELETE, OPTIONS"),
        );
        headers.insert(
            "access-control-allow-headers",
            HeaderValue::from_static("Authorization, Content-Type, X-Reify-Tenant"),
        );
        if private_network {
            headers.insert(
                "access-control-allow-private-network",
                HeaderValue::from_static("true"),
            );
        }
    }
    response
}

fn session_auth(headers: HashMap<String, String>, ttl: u32) -> Option<AuthContext> {
    if !(1..=3600).contains(&ttl) {
        return None;
    }
    check_header_limits(
        headers
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_bytes())),
    )
    .ok()?;
    let mut normalized = HashMap::new();
    for (name, value) in headers {
        let name = http::HeaderName::from_bytes(name.as_bytes())
            .ok()?
            .to_string();
        if normalized.insert(name, value).is_some() {
            return None;
        }
    }
    if normalized.get("cookie").is_some_and(String::is_empty) {
        normalized.remove("cookie");
    }
    if !normalized
        .iter()
        .any(|(name, value)| name != "user-agent" && !value.trim().is_empty())
    {
        return None;
    }
    for pair in normalized
        .get("cookie")
        .into_iter()
        .flat_map(|cookie| cookie.split(';'))
    {
        let (name, value) = pair.trim().split_once('=')?;
        let value = value
            .strip_prefix('"')
            .and_then(|value| value.strip_suffix('"'))
            .unwrap_or(value);
        if name.is_empty()
            || !name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte))
            || !value.bytes().all(|byte| {
                byte == 0x21
                    || (0x23..=0x2b).contains(&byte)
                    || (0x2d..=0x3a).contains(&byte)
                    || (0x3c..=0x5b).contains(&byte)
                    || (0x5d..=0x7e).contains(&byte)
            })
        {
            return None;
        }
    }
    let authorization_header = normalized.remove("authorization");
    let csrf_tokens = ["x-csrf-token", "x-xsrf-token"]
        .into_iter()
        .filter_map(|name| {
            normalized
                .remove(name)
                .map(|value| (name.to_owned(), value))
        })
        .collect();
    Some(AuthContext {
        authorization_header,
        csrf_tokens,
        custom_headers: normalized,
        expires_at: Some(chrono::Utc::now() + chrono::Duration::seconds(ttl.into())),
        ..Default::default()
    })
}

async fn share(
    State(state): State<Arc<BridgeState>>,
    headers: HeaderMap,
    Json(request): Json<SessionRequest>,
) -> Response {
    let Some(store) = authorized_store(&state, &headers) else {
        return api_error(StatusCode::UNAUTHORIZED, "bridge tenant access denied");
    };
    let Some(auth) = session_auth(request.headers, request.ttl_seconds) else {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid session headers or TTL (1–3600 seconds)",
        );
    };
    let expires_at = auth.expires_at;
    let allowed_origins: Vec<_> = request
        .allowed_origins
        .into_iter()
        .map(|origin| origin.0)
        .collect();
    if store
        .insert_origin_scoped(&request.origin.0, &allowed_origins, auth)
        .await
        .is_err()
    {
        return api_error(StatusCode::BAD_REQUEST, "invalid session credentials");
    }
    Json(json!({"origin":request.origin.0.origin().ascii_serialization(), "expires_at":expires_at}))
        .into_response()
}
async fn list(State(state): State<Arc<BridgeState>>, headers: HeaderMap) -> Response {
    let Some(store) = authorized_store(&state, &headers) else {
        return api_error(StatusCode::UNAUTHORIZED, "bridge tenant access denied");
    };
    Json(json!({"sessions":store.origins().await})).into_response()
}
async fn revoke(
    State(state): State<Arc<BridgeState>>,
    headers: HeaderMap,
    Json(request): Json<OriginRequest>,
) -> Response {
    let Some(store) = authorized_store(&state, &headers) else {
        return api_error(StatusCode::UNAUTHORIZED, "bridge tenant access denied");
    };
    store.remove_origin(&request.origin.0).await;
    StatusCode::NO_CONTENT.into_response()
}
async fn credentials(
    State(state): State<Arc<BridgeState>>,
    headers: HeaderMap,
    Query(request): Query<OriginRequest>,
) -> Response {
    let Some(store) = authorized_store(&state, &headers) else {
        return api_error(StatusCode::UNAUTHORIZED, "bridge tenant access denied");
    };
    Json(json!({"auth":store.auth_for_origin(&request.origin.0).await})).into_response()
}
