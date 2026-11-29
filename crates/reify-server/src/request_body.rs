//! Bound input collection independently from compilation and upstream execution.
use axum::{
    body::Bytes,
    extract::{FromRequest, Request},
    response::{IntoResponse, Response},
};
use http::{StatusCode, Version, header};
use std::time::Duration;

const BODY_BUDGET: Duration = Duration::from_secs(5);

pub(crate) struct RequestBody(pub(crate) Bytes);

impl<S: Send + Sync> FromRequest<S> for RequestBody {
    type Rejection = Response;

    async fn from_request(request: Request, state: &S) -> Result<Self, Self::Rejection> {
        let http1 = matches!(request.version(), Version::HTTP_10 | Version::HTTP_11);
        // Bytes retains the router's existing DefaultBodyLimit. One deadline
        // covers the whole input, including repeated partial chunks.
        match tokio::time::timeout(BODY_BUDGET, Bytes::from_request(request, state)).await {
            Ok(Ok(bytes)) => Ok(Self(bytes)),
            Ok(Err(rejection)) => Err(body_error(rejection.status(), "Cannot read request body")),
            Err(_) => {
                let mut response =
                    body_error(StatusCode::REQUEST_TIMEOUT, "Request body timed out");
                if http1 {
                    response
                        .headers_mut()
                        .insert(header::CONNECTION, http::HeaderValue::from_static("close"));
                }
                Err(response)
            }
        }
    }
}

fn body_error(status: StatusCode, message: &'static str) -> Response {
    let mut response = (status, message).into_response();
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        http::HeaderValue::from_static("no-store"),
    );
    response
}
