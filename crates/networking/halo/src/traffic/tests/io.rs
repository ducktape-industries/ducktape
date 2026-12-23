use super::*;
use commonware_cryptography::{Signer as _, ed25519::PrivateKey};
use std::collections::VecDeque;
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll, Waker};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

struct Scripted {
    reads: VecDeque<Poll<io::Result<Vec<u8>>>>,
    writes: VecDeque<Poll<io::Result<usize>>>,
}

impl AsyncRead for Scripted {
    fn poll_read(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut().reads.pop_front().unwrap() {
            Poll::Ready(Ok(bytes)) => {
                buf.put_slice(&bytes);
                Poll::Ready(Ok(()))
            }
            Poll::Ready(Err(error)) => Poll::Ready(Err(error)),
            Poll::Pending => Poll::Pending,
        }
    }
}

impl AsyncWrite for Scripted {
    fn poll_write(self: Pin<&mut Self>, _: &mut Context<'_>, _: &[u8]) -> Poll<io::Result<usize>> {
        self.get_mut().writes.pop_front().unwrap()
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

#[test]
fn pending_partial_error_and_eof_polls_charge_only_their_actual_payload() {
    let log = TrafficLog::default();
    let peer = PrivateKey::from_seed(3).public_key();
    let stream = Scripted {
        reads: VecDeque::from([
            Poll::Pending,
            Poll::Ready(Ok(vec![1, 2])),
            Poll::Ready(Err(io::ErrorKind::BrokenPipe.into())),
            Poll::Ready(Ok(Vec::new())),
        ]),
        writes: VecDeque::from([
            Poll::Pending,
            Poll::Ready(Ok(3)),
            Poll::Ready(Err(io::ErrorKind::BrokenPipe.into())),
        ]),
    };
    let mut stream = crate::Pacer::unlimited()
        .pace(stream, crate::Class::Member)
        .measured(log.at("blob", &peer, || true));
    let mut cx = Context::from_waker(Waker::noop());
    let mut buffer = [0; 8];
    let mut buf = ReadBuf::new(&mut buffer);
    assert!(
        Pin::new(&mut stream)
            .poll_read(&mut cx, &mut buf)
            .is_pending()
    );
    assert_eq!(log.page(None, 1).total.bytes_received, 0);
    assert!(matches!(
        Pin::new(&mut stream).poll_read(&mut cx, &mut buf),
        Poll::Ready(Ok(()))
    ));
    assert!(matches!(
        Pin::new(&mut stream).poll_read(&mut cx, &mut buf),
        Poll::Ready(Err(_))
    ));
    assert!(matches!(
        Pin::new(&mut stream).poll_read(&mut cx, &mut buf),
        Poll::Ready(Ok(()))
    ));
    assert!(
        Pin::new(&mut stream)
            .poll_write(&mut cx, b"abcdefgh")
            .is_pending()
    );
    assert_eq!(log.page(None, 1).total.bytes_sent, 0);
    assert!(matches!(
        Pin::new(&mut stream).poll_write(&mut cx, b"abcdefgh"),
        Poll::Ready(Ok(3))
    ));
    assert!(matches!(
        Pin::new(&mut stream).poll_write(&mut cx, b"defgh"),
        Poll::Ready(Err(_))
    ));
    drop(stream);
    let page = log.page(None, 1);
    assert_eq!(page.total.bytes_received, 2);
    assert_eq!(page.total.bytes_sent, 3);
    assert_eq!(page.total.read_failures, 1);
    assert_eq!(page.total.write_failures, 1);
    assert_eq!(page.total.streams_active, 0);
    assert_eq!(page.rows[0].traffic, page.total);
}
