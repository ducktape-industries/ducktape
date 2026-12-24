//! The bytes of a connection as they move: each says it is alive, and once it is let go nothing more
//! moves on it.

use std::io;
use std::pin::Pin;
use std::task::{Context, Poll, ready};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio_util::sync::WaitForCancellationFutureOwned;

use crate::Held;

type Over = Pin<Box<WaitForCancellationFutureOwned>>;

/// What a connection is read from and written to. Its halves may be polled by tasks of their own, so
/// each hears for itself that it is over.
pub struct Moving<S> {
    stream: S,
    held: Held,
    reading: Over,
    writing: Over,
}

impl<S> Moving<S> {
    pub fn new(stream: S, held: Held) -> Moving<S> {
        Moving {
            stream,
            reading: Box::pin(held.over()),
            writing: Box::pin(held.over()),
            held,
        }
    }
}

fn let_go() -> io::Error {
    io::Error::new(
        io::ErrorKind::ConnectionAborted,
        "this computer had no more room for what its connections hold, and this one moved longest ago",
    )
}

impl<S: AsyncRead + Unpin> AsyncRead for Moving<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if this.held.is_over() {
            return Poll::Ready(Err(let_go()));
        }
        match Pin::new(&mut this.stream).poll_read(cx, buf) {
            Poll::Ready(read) => {
                this.held.moved();
                Poll::Ready(read)
            }
            Poll::Pending => {
                ready!(this.reading.as_mut().poll(cx));
                Poll::Ready(Err(let_go()))
            }
        }
    }
}

impl<S: AsyncWrite + Unpin> Moving<S> {
    fn poll_over<T>(
        &mut self,
        cx: &mut Context<'_>,
        poll: impl FnOnce(Pin<&mut S>, &mut Context<'_>) -> Poll<io::Result<T>>,
    ) -> Poll<io::Result<T>> {
        if self.held.is_over() {
            return Poll::Ready(Err(let_go()));
        }
        match poll(Pin::new(&mut self.stream), cx) {
            Poll::Ready(polled) => Poll::Ready(polled),
            Poll::Pending => {
                ready!(self.writing.as_mut().poll(cx));
                Poll::Ready(Err(let_go()))
            }
        }
    }

    fn poll_wrote(
        &mut self,
        cx: &mut Context<'_>,
        write: impl FnOnce(Pin<&mut S>, &mut Context<'_>) -> Poll<io::Result<usize>>,
    ) -> Poll<io::Result<usize>> {
        let wrote = ready!(self.poll_over(cx, write))?;
        self.held.moved();
        Poll::Ready(Ok(wrote))
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Moving<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.get_mut()
            .poll_wrote(cx, |stream, cx| stream.poll_write(cx, buf))
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.get_mut()
            .poll_over(cx, |stream, cx| stream.poll_flush(cx))
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.get_mut()
            .poll_over(cx, |stream, cx| stream.poll_shutdown(cx))
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        self.get_mut()
            .poll_wrote(cx, |stream, cx| stream.poll_write_vectored(cx, bufs))
    }

    /// Whatever the stream under it does: hyper then sends an answer from its own bytes, which are
    /// counted, and not from a copy, which is not.
    fn is_write_vectored(&self) -> bool {
        true
    }
}
