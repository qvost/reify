use super::*;
use std::{
    future::{Ready, ready},
    io,
    task::{Context, Poll},
};
use tower::{Layer, Service};

type Failure = Box<dyn std::error::Error + Send + Sync>;

#[derive(Clone, Copy)]
struct RejectLayer(fn() -> Failure);
#[derive(Clone)]
struct Reject<S> {
    _inner: S,
    reason: fn() -> Failure,
}
impl<S> Layer<S> for RejectLayer {
    type Service = Reject<S>;
    fn layer(&self, inner: S) -> Self::Service {
        Reject {
            _inner: inner,
            reason: self.0,
        }
    }
}
impl<S, T> Service<T> for Reject<S>
where
    S: Service<T>,
{
    type Response = S::Response;
    type Error = Failure;
    type Future = Ready<Result<Self::Response, Self::Error>>;
    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }
    fn call(&mut self, _: T) -> Self::Future {
        ready(Err((self.reason)()))
    }
}

async fn mapped_failure(reason: fn() -> Failure) -> ReifyError {
    let mut client = Client::builder().build().unwrap();
    Arc::get_mut(&mut client.0).unwrap().requests = reqwest::Client::builder()
        .no_proxy()
        .retry(reqwest::retry::never())
        .connector_layer(RejectLayer(reason))
        .build()
        .unwrap();
    client
        .execute(
            client
                .get("https://credential.invalid/private?token=SECRET")
                .build()
                .unwrap(),
            Instant::now() + Duration::from_secs(1),
            EarlyDataPolicy::Disabled,
        )
        .await
        .unwrap_err()
}

#[tokio::test]
async fn actual_reqwest_mapping_distinguishes_connection_failure_from_tls_and_permissions() {
    for reason in [
        (|| Box::new(io::Error::from(io::ErrorKind::ConnectionRefused)) as Failure)
            as fn() -> Failure,
        || Box::new(io::Error::from(io::ErrorKind::ConnectionReset)),
    ] {
        assert!(matches!(mapped_failure(reason).await,
            ReifyError::ExecutionError(message) if message == "HTTP connection failed"));
    }
    for reason in [
        (|| {
            Box::new(io::Error::new(
                io::ErrorKind::InvalidData,
                rustls::Error::InvalidCertificate(rustls::CertificateError::UnknownIssuer),
            )) as Failure
        }) as fn() -> Failure,
        || Box::new(io::Error::from(io::ErrorKind::PermissionDenied)),
        || Box::new(io::Error::other("private failure SECRET")),
    ] {
        assert!(matches!(mapped_failure(reason).await,
            ReifyError::ExecutionError(message) if message == "HTTP request failed"));
    }
    assert!(matches!(
        mapped_failure(|| Box::new(ReifyError::CapacityExceeded(tcp::CAPACITY))).await,
        ReifyError::CapacityExceeded(tcp::CAPACITY)
    ));
}
