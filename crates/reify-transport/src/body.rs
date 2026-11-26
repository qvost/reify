use crate::{Lease, native::Session, quic};
use bytes::{Buf, Bytes};
use h3::error::Code;
use http_body::{Body, Frame, SizeHint};
use std::{
    future::Future,
    io,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll, ready},
};
use tokio::time::{Instant, Sleep};

pub(crate) type Stream = h3::client::RequestStream<quic::Bidi, Bytes>;

pub(crate) struct NativeBody {
    pub(crate) stream: Stream,
    pub(crate) session: Option<Arc<Session>>,
    remaining: Option<u64>,
    done: bool,
    trailers: bool,
}
impl NativeBody {
    pub(crate) fn new(stream: Stream) -> Self {
        Self {
            stream,
            session: None,
            remaining: None,
            done: false,
            trailers: false,
        }
    }
    pub(crate) fn length(&mut self, length: Option<u64>) {
        self.remaining = length;
    }
}
impl Drop for NativeBody {
    fn drop(&mut self) {
        if !self.done {
            self.stream.stop_sending(Code::H3_REQUEST_CANCELLED);
            self.stream.stop_stream(Code::H3_REQUEST_CANCELLED);
        }
    }
}
impl Body for NativeBody {
    type Data = Bytes;
    type Error = io::Error;
    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, io::Error>>> {
        let this = self.get_mut();
        if this.done {
            return Poll::Ready(None);
        }
        if !this.trailers {
            match ready!(this.stream.poll_recv_data(cx)) {
                Ok(Some(mut buf)) => {
                    let count = buf.remaining();
                    if let Some(remaining) = &mut this.remaining {
                        if count as u64 > *remaining {
                            return Poll::Ready(Some(Err(io::Error::other(
                                "HTTP/3 body exceeds Content-Length",
                            ))));
                        }
                        *remaining -= count as u64;
                    }
                    return Poll::Ready(Some(Ok(Frame::data(buf.copy_to_bytes(count)))));
                }
                Ok(None) => this.trailers = true,
                Err(_) => {
                    return Poll::Ready(Some(Err(io::Error::other("HTTP/3 body read failed"))));
                }
            }
        }
        let trailers = match ready!(this.stream.poll_recv_trailers(cx)) {
            Ok(trailers) => trailers,
            Err(_) => return Poll::Ready(Some(Err(io::Error::other("HTTP/3 trailers failed")))),
        };
        if this.remaining.is_some_and(|remaining| remaining != 0) {
            return Poll::Ready(Some(Err(io::Error::other("truncated HTTP/3 body"))));
        }
        this.done = true;
        Poll::Ready(trailers.map(|fields| Ok(Frame::trailers(fields))))
    }
    // Exact remaining length supports existing admission checks. EOF is still
    // polled and validated: is_end_stream stays false until DATA and trailers end.
    fn size_hint(&self) -> SizeHint {
        let mut hint = SizeHint::default();
        if let Some(remaining) = self.remaining {
            hint.set_exact(remaining);
        }
        hint
    }
    fn is_end_stream(&self) -> bool {
        self.done
    }
}

/// One deadline and admission lease survive response-head return on both paths.
pub(crate) struct Leased<B> {
    inner: Option<B>,
    deadline: Pin<Box<Sleep>>,
    lease: Option<Lease>,
    done: bool,
}
impl<B> Leased<B> {
    pub(crate) fn new(inner: B, deadline: Instant, lease: Lease) -> Self {
        Self {
            inner: Some(inner),
            deadline: Box::pin(tokio::time::sleep_until(deadline)),
            lease: Some(lease),
            done: false,
        }
    }
}
impl<B> Body for Leased<B>
where
    B: Body<Data = Bytes> + Unpin,
    B::Error: std::error::Error + Send + Sync + 'static,
{
    type Data = Bytes;
    type Error = Box<dyn std::error::Error + Send + Sync>;
    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        let this = self.get_mut();
        if this.done {
            return Poll::Ready(None);
        }
        if this.deadline.as_mut().poll(cx).is_ready() {
            this.done = true;
            this.inner.take();
            this.lease.take();
            return Poll::Ready(Some(Err(Box::new(io::Error::new(
                io::ErrorKind::TimedOut,
                "HTTP transport deadline exceeded",
            )))));
        }
        let Some(inner) = &mut this.inner else {
            return Poll::Ready(None);
        };
        match ready!(Pin::new(inner).poll_frame(cx)) {
            Some(Ok(frame)) => Poll::Ready(Some(Ok(frame))),
            Some(Err(error)) => {
                this.done = true;
                this.inner.take();
                this.lease.take();
                Poll::Ready(Some(Err(Box::new(error))))
            }
            None => {
                this.done = true;
                this.inner.take();
                this.lease.take();
                Poll::Ready(None)
            }
        }
    }
    fn size_hint(&self) -> SizeHint {
        self.inner
            .as_ref()
            .map_or_else(|| SizeHint::with_exact(0), Body::size_hint)
    }
    fn is_end_stream(&self) -> bool {
        self.done
    }
}
