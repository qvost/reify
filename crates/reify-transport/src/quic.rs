//! Cancellation-safe h3 backend. Raw receive ownership never leaves its wrapper.
use crate::settings::{Observer, Peer};
use bytes::{Buf, Bytes};
use h3::{
    error::Code,
    quic::{
        self, ConnectionErrorIncoming as ConnError, StreamErrorIncoming as StreamError, StreamId,
        WriteBuf,
    },
};
use std::{
    future::Future,
    pin::{Pin, pin},
    sync::Arc,
    task::{Context, Poll, ready},
};

type Pending<T> = Option<
    Pin<Box<dyn Future<Output = Result<T, quinn::ConnectionError>> + std::marker::Send + Sync>>,
>;

pub(crate) struct Connection {
    open: Open,
    bidi: Pending<(quinn::SendStream, quinn::RecvStream)>,
    uni: Pending<quinn::RecvStream>,
}
impl Connection {
    pub(crate) fn new(raw: quinn::Connection, peer: Option<Arc<Peer>>) -> Self {
        Self {
            open: Open {
                raw,
                peer,
                bidi: None,
                uni: None,
            },
            bidi: None,
            uni: None,
        }
    }
}
pub(crate) struct Open {
    raw: quinn::Connection,
    peer: Option<Arc<Peer>>,
    bidi: Pending<(quinn::SendStream, quinn::RecvStream)>,
    uni: Pending<quinn::SendStream>,
}
impl Clone for Open {
    fn clone(&self) -> Self {
        Self {
            raw: self.raw.clone(),
            peer: self.peer.clone(),
            bidi: None,
            uni: None,
        }
    }
}
impl quic::Connection<Bytes> for Connection {
    type RecvStream = Recv;
    type OpenStreams = Open;
    fn poll_accept_bidi(&mut self, cx: &mut Context<'_>) -> Poll<Result<Bidi, ConnError>> {
        let pending = self.bidi.get_or_insert_with(|| {
            let raw = self.open.raw.clone();
            Box::pin(async move { raw.accept_bi().await })
        });
        let (send, recv) = ready!(pending.as_mut().poll(cx)).map_err(connection_error)?;
        self.bidi = None;
        Poll::Ready(
            Bidi::new(send, recv)
                .map_err(|_| ConnError::InternalError("invalid QUIC stream ID".into())),
        )
    }
    fn poll_accept_recv(&mut self, cx: &mut Context<'_>) -> Poll<Result<Recv, ConnError>> {
        let pending = self.uni.get_or_insert_with(|| {
            let raw = self.open.raw.clone();
            Box::pin(async move { raw.accept_uni().await })
        });
        let recv = ready!(pending.as_mut().poll(cx)).map_err(connection_error)?;
        self.uni = None;
        Poll::Ready(
            Recv::new(recv, self.open.peer.clone(), true)
                .map_err(|_| ConnError::InternalError("invalid QUIC stream ID".into())),
        )
    }
    fn opener(&self) -> Open {
        self.open.clone()
    }
}
impl quic::OpenStreams<Bytes> for Open {
    type SendStream = Send;
    type BidiStream = Bidi;
    fn poll_open_bidi(&mut self, cx: &mut Context<'_>) -> Poll<Result<Bidi, StreamError>> {
        let pending = self.bidi.get_or_insert_with(|| {
            let raw = self.raw.clone();
            Box::pin(async move { raw.open_bi().await })
        });
        let (send, recv) = ready!(pending.as_mut().poll(cx)).map_err(stream_connection_error)?;
        self.bidi = None;
        Poll::Ready(Bidi::new(send, recv))
    }
    fn poll_open_send(&mut self, cx: &mut Context<'_>) -> Poll<Result<Send, StreamError>> {
        let pending = self.uni.get_or_insert_with(|| {
            let raw = self.raw.clone();
            Box::pin(async move { raw.open_uni().await })
        });
        let send = ready!(pending.as_mut().poll(cx)).map_err(stream_connection_error)?;
        self.uni = None;
        Poll::Ready(Send::new(send))
    }
    fn close(&mut self, code: Code, reason: &[u8]) {
        self.raw.close(
            quinn::VarInt::from_u64(code.value()).unwrap_or(quinn::VarInt::MAX),
            reason,
        );
    }
}
impl quic::OpenStreams<Bytes> for Connection {
    type SendStream = Send;
    type BidiStream = Bidi;
    fn poll_open_bidi(&mut self, cx: &mut Context<'_>) -> Poll<Result<Bidi, StreamError>> {
        self.open.poll_open_bidi(cx)
    }
    fn poll_open_send(&mut self, cx: &mut Context<'_>) -> Poll<Result<Send, StreamError>> {
        self.open.poll_open_send(cx)
    }
    fn close(&mut self, code: Code, reason: &[u8]) {
        self.open.close(code, reason);
    }
}

pub(crate) struct Bidi {
    send: Send,
    recv: Recv,
}
impl Bidi {
    fn new(send: quinn::SendStream, recv: quinn::RecvStream) -> Result<Self, StreamError> {
        Ok(Self {
            send: Send::new(send)?,
            recv: Recv::new(recv, None, false)?,
        })
    }
}
impl quic::BidiStream<Bytes> for Bidi {
    type SendStream = Send;
    type RecvStream = Recv;
    fn split(self) -> (Send, Recv) {
        (self.send, self.recv)
    }
}
impl quic::SendStream<Bytes> for Bidi {
    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), StreamError>> {
        self.send.poll_ready(cx)
    }
    fn poll_finish(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), StreamError>> {
        self.send.poll_finish(cx)
    }
    fn reset(&mut self, code: u64) {
        self.send.reset(code);
    }
    fn send_data<D: Into<WriteBuf<Bytes>>>(&mut self, data: D) -> Result<(), StreamError> {
        self.send.send_data(data)
    }
    fn send_id(&self) -> StreamId {
        self.send.send_id()
    }
}
impl quic::RecvStream for Bidi {
    type Buf = Bytes;
    fn poll_data(&mut self, cx: &mut Context<'_>) -> Poll<Result<Option<Bytes>, StreamError>> {
        self.recv.poll_data(cx)
    }
    fn stop_sending(&mut self, code: u64) {
        self.recv.stop_sending(code);
    }
    fn recv_id(&self) -> StreamId {
        self.recv.recv_id()
    }
}

pub(crate) struct Send {
    raw: quinn::SendStream,
    id: StreamId,
    writing: Option<WriteBuf<Bytes>>,
    finished: bool,
}
impl Send {
    fn new(raw: quinn::SendStream) -> Result<Self, StreamError> {
        let id = StreamId::try_from(u64::from(raw.id()))
            .map_err(|_| internal("invalid QUIC stream ID"))?;
        Ok(Self {
            raw,
            id,
            writing: None,
            finished: false,
        })
    }
}
impl quic::SendStream<Bytes> for Send {
    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), StreamError>> {
        if let Some(data) = &mut self.writing {
            while data.has_remaining() {
                let count = ready!(Pin::new(&mut self.raw).poll_write(cx, data.chunk()))
                    .map_err(write_error)?;
                if count == 0 {
                    return Poll::Ready(Err(StreamError::Unknown(Box::new(std::io::Error::from(
                        std::io::ErrorKind::WriteZero,
                    )))));
                }
                data.advance(count);
            }
        }
        self.writing = None;
        Poll::Ready(Ok(()))
    }
    fn poll_finish(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), StreamError>> {
        ready!(self.poll_ready(cx))?;
        self.raw
            .finish()
            .map_err(|e| StreamError::Unknown(Box::new(e)))?;
        self.finished = true;
        Poll::Ready(Ok(()))
    }
    fn reset(&mut self, code: u64) {
        let _ = self
            .raw
            .reset(quinn::VarInt::from_u64(code).unwrap_or(quinn::VarInt::MAX));
        self.finished = true;
    }
    fn send_data<D: Into<WriteBuf<Bytes>>>(&mut self, data: D) -> Result<(), StreamError> {
        if self.writing.is_some() {
            return Err(internal("HTTP/3 write while not ready"));
        }
        self.writing = Some(data.into());
        Ok(())
    }
    fn send_id(&self) -> StreamId {
        self.id
    }
}
impl Drop for Send {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.raw.reset(quinn::VarInt::from_u32(0x10c));
        }
    }
}

pub(crate) struct Recv {
    raw: quinn::RecvStream,
    id: StreamId,
    eof: bool,
    observer: Option<(Observer, Arc<Peer>)>,
    framing: crate::framing::Framing,
}
impl Recv {
    fn new(
        raw: quinn::RecvStream,
        peer: Option<Arc<Peer>>,
        unidirectional: bool,
    ) -> Result<Self, StreamError> {
        let id = StreamId::try_from(u64::from(raw.id()))
            .map_err(|_| internal("invalid QUIC stream ID"))?;
        Ok(Self {
            raw,
            id,
            eof: false,
            observer: peer.map(|peer| (Observer::default(), peer)),
            framing: crate::framing::Framing::new(unidirectional),
        })
    }
}
impl quic::RecvStream for Recv {
    type Buf = Bytes;
    fn poll_data(&mut self, cx: &mut Context<'_>) -> Poll<Result<Option<Bytes>, StreamError>> {
        // read_chunk's pending borrow can be dropped without unregistering the
        // stream's read waker. No boxed future and no moved-out raw stream.
        let chunk =
            ready!(pin!(self.raw.read_chunk(usize::MAX, true)).poll(cx)).map_err(|e| match e {
                quinn::ReadError::ConnectionLost(e) => stream_connection_error(e),
                quinn::ReadError::Reset(code) => StreamError::StreamTerminated {
                    error_code: code.into_inner(),
                },
                e => StreamError::Unknown(Box::new(e)),
            })?;
        if let Some(chunk) = chunk {
            self.framing
                .data(&chunk.bytes)
                .map_err(|_| internal("HTTP/3 encoded metadata limit exceeded"))?;
            if let Some((observer, peer)) = &mut self.observer {
                observer
                    .data(&chunk.bytes, peer)
                    .map_err(|_| internal("invalid or oversized HTTP/3 SETTINGS"))?;
            }
            Poll::Ready(Ok(Some(chunk.bytes)))
        } else {
            self.eof = true;
            Poll::Ready(Ok(None))
        }
    }
    fn stop_sending(&mut self, code: u64) {
        let _ = self
            .raw
            .stop(quinn::VarInt::from_u64(code).unwrap_or(quinn::VarInt::MAX));
        self.eof = true;
    }
    fn recv_id(&self) -> StreamId {
        self.id
    }
}
impl Drop for Recv {
    fn drop(&mut self) {
        if !self.eof {
            let _ = self.raw.stop(quinn::VarInt::from_u32(0x10c));
        }
    }
}
fn connection_error(error: quinn::ConnectionError) -> ConnError {
    match error {
        quinn::ConnectionError::TimedOut => ConnError::Timeout,
        quinn::ConnectionError::ApplicationClosed(error) => ConnError::ApplicationClose {
            error_code: error.error_code.into_inner(),
        },
        error => ConnError::Undefined(Arc::new(error)),
    }
}
fn stream_connection_error(error: quinn::ConnectionError) -> StreamError {
    StreamError::ConnectionErrorIncoming {
        connection_error: connection_error(error),
    }
}
fn write_error(error: quinn::WriteError) -> StreamError {
    match error {
        quinn::WriteError::ConnectionLost(error) => stream_connection_error(error),
        quinn::WriteError::Stopped(code) => StreamError::StreamTerminated {
            error_code: code.into_inner(),
        },
        error => StreamError::Unknown(Box::new(error)),
    }
}
fn internal(message: &str) -> StreamError {
    StreamError::ConnectionErrorIncoming {
        connection_error: ConnError::InternalError(message.into()),
    }
}
