//! Fail-fast admission owned by Reqwest's pending connector, even in Hyper tasks.
use reify_core::ReifyError;
use std::{
    error::Error,
    future::Future,
    pin::Pin,
    sync::{Arc, LazyLock},
    task::{Context, Poll},
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tower::{Layer, Service};

pub(super) const CAPACITY: &str = "TCP connection establishment";
const MAX_CONNECTING: usize = 256;
static SLOTS: LazyLock<Arc<Semaphore>> = LazyLock::new(|| Arc::new(Semaphore::new(MAX_CONNECTING)));
type BoxError = Box<dyn Error + Send + Sync>;

#[cfg(test)]
mod tests;

pub(super) fn layer() -> ConnectLayer {
    ConnectLayer {
        slots: SLOTS.clone(),
    }
}

#[derive(Clone)]
pub(super) struct ConnectLayer {
    slots: Arc<Semaphore>,
}
#[derive(Clone)]
pub(super) struct Connect<S> {
    inner: S,
    slots: Arc<Semaphore>,
}
pub(super) enum Connecting<F> {
    Admitted {
        // Destroy socket/future captures before returning their admission.
        inner: F,
        _permit: OwnedSemaphorePermit,
    },
    Rejected,
    Done,
}
impl<S> Layer<S> for ConnectLayer {
    type Service = Connect<S>;
    fn layer(&self, inner: S) -> Self::Service {
        Connect {
            inner,
            slots: self.slots.clone(),
        }
    }
}
impl<S, Q> Service<Q> for Connect<S>
where
    S: Service<Q, Error = BoxError>,
    S::Future: Unpin,
{
    type Response = S::Response;
    type Error = BoxError;
    type Future = Connecting<S::Future>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), BoxError>> {
        self.inner.poll_ready(cx)
    }
    fn call(&mut self, request: Q) -> Self::Future {
        match self.slots.clone().try_acquire_owned() {
            Ok(permit) => Connecting::Admitted {
                inner: self.inner.call(request),
                _permit: permit,
            },
            Err(_) => Connecting::Rejected,
        }
    }
}
impl<F, T> Future for Connecting<F>
where
    F: Future<Output = Result<T, BoxError>> + Unpin,
{
    type Output = Result<T, BoxError>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        let outcome = match this {
            Self::Admitted { inner, .. } => match Pin::new(inner).poll(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(outcome) => outcome,
            },
            Self::Rejected => Err(Box::new(ReifyError::CapacityExceeded(CAPACITY)) as BoxError),
            Self::Done => return Poll::Pending,
        };
        // A completed but retained future must own neither residual captures nor
        // admission. Reqwest's boxed future is already Unpin; no new box needed.
        *this = Self::Done;
        Poll::Ready(outcome)
    }
}
