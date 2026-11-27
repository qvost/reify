use axum::{
    body::Body,
    extract::State as ExtractState,
    http::{HeaderMap, HeaderValue, StatusCode},
    response::Response,
};
pub(crate) async fn handle(
    ExtractState(server): ExtractState<crate::ReifyServer>,
    headers: HeaderMap,
) -> Response {
    if server.request_tenant(&headers).is_err() {
        return response(StatusCode::UNAUTHORIZED, None, "tenant access denied");
    }
    let state = &server.state;
    let Some(telemetry) = &state.telemetry else {
        return response(StatusCode::NOT_FOUND, None, "metrics are disabled");
    };
    match telemetry.prometheus_text() {
        Ok(body) => response(
            StatusCode::OK,
            Some("text/plain; version=0.0.4; charset=utf-8"),
            body,
        ),
        Err(_) => response(
            StatusCode::INTERNAL_SERVER_ERROR,
            None,
            "metrics are unavailable",
        ),
    }
}

fn response(
    status: StatusCode,
    content_type: Option<&'static str>,
    body: impl Into<Body>,
) -> Response {
    let mut response = Response::new(body.into());
    *response.status_mut() = status;
    response
        .headers_mut()
        .insert("cache-control", HeaderValue::from_static("no-store"));
    if let Some(content_type) = content_type {
        response
            .headers_mut()
            .insert("content-type", HeaderValue::from_static(content_type));
    }
    response
}
