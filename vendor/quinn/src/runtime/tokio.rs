use std::{
    future::Future,
    io,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll, ready},
    time::Instant,
};

use tokio::{
    io::Interest,
    time::{Sleep, sleep_until},
};

use super::{AsyncTimer, AsyncUdpSocket, Runtime, UdpPollHelper};

/// A Quinn runtime for Tokio
#[derive(Debug)]
pub struct TokioRuntime;

impl Runtime for TokioRuntime {
    fn new_timer(&self, t: Instant) -> Pin<Box<dyn AsyncTimer>> {
        Box::pin(sleep_until(t.into()))
    }

    fn spawn(&self, future: Pin<Box<dyn Future<Output = ()> + Send>>) {
        tokio::spawn(future);
    }

    fn wrap_udp_socket(&self, sock: std::net::UdpSocket) -> io::Result<Arc<dyn AsyncUdpSocket>> {
        Ok(Arc::new(UdpSocket {
            inner: udp::UdpSocketState::new((&sock).into())?,
            io: tokio::net::UdpSocket::from_std(sock)?,
        }))
    }

    fn now(&self) -> Instant {
        tokio::time::Instant::now().into_std()
    }
}

impl AsyncTimer for Sleep {
    fn reset(self: Pin<&mut Self>, t: Instant) {
        Self::reset(self, t.into())
    }
    fn poll(self: Pin<&mut Self>, cx: &mut Context) -> Poll<()> {
        Future::poll(self, cx)
    }
}

#[derive(Debug)]
struct UdpSocket {
    io: tokio::net::UdpSocket,
    inner: udp::UdpSocketState,
}

impl AsyncUdpSocket for UdpSocket {
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn super::UdpPoller>> {
        Box::pin(UdpPollHelper::new(move || {
            let socket = self.clone();
            async move { socket.io.writable().await }
        }))
    }

    fn try_send(&self, transmit: &udp::Transmit) -> io::Result<()> {
        self.io.try_io(Interest::WRITABLE, || {
            self.inner.send((&self.io).into(), transmit)
        })
    }

    fn poll_recv(
        &self,
        cx: &mut Context,
        bufs: &mut [std::io::IoSliceMut<'_>],
        meta: &mut [udp::RecvMeta],
    ) -> Poll<io::Result<usize>> {
        // What the read before this one failed with. An error left on a socket is told to one read and the next answers
        // as ever, but a socket its system took away, as iOS does to those of an app it puts to sleep, fails each one.
        let mut failed = None;
        loop {
            ready!(self.io.poll_recv_ready(cx))?;
            let read = self.io.try_io(Interest::READABLE, || {
                self.inner.recv((&self.io).into(), bufs, meta)
            });
            match read {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => failed = None,
                Err(e) if failed != e.raw_os_error() => failed = e.raw_os_error(),
                read => return Poll::Ready(read),
            }
        }
    }

    fn local_addr(&self) -> io::Result<std::net::SocketAddr> {
        self.io.local_addr()
    }

    fn may_fragment(&self) -> bool {
        self.inner.may_fragment()
    }

    fn max_transmit_segments(&self) -> usize {
        self.inner.max_gso_segments()
    }

    fn max_receive_segments(&self) -> usize {
        self.inner.gro_segments()
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::{future::poll_fn, io::IoSliceMut, net::Ipv4Addr, os::fd::AsRawFd, time::Duration};

    use tokio::time::timeout;

    use super::*;

    fn on(sock: std::net::UdpSocket) -> Arc<UdpSocket> {
        Arc::new(UdpSocket {
            inner: udp::UdpSocketState::new((&sock).into()).unwrap(),
            io: tokio::net::UdpSocket::from_std(sock).unwrap(),
        })
    }

    fn bound() -> std::net::UdpSocket {
        std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap()
    }

    #[tokio::test]
    async fn an_endpoint_whose_socket_its_system_took_away_ends() {
        let sock = bound();
        bound().send_to(b"one", sock.local_addr().unwrap()).unwrap();
        let socket = on(sock);
        socket.io.readable().await.unwrap();
        let held = socket.io.as_raw_fd();
        let endpoint = crate::Endpoint::new_with_abstract_socket(
            crate::EndpointConfig::default(),
            None,
            socket,
            Arc::new(TokioRuntime),
        )
        .unwrap();
        // Gone as the system takes it, with its descriptor still held: whatever reads there from here on gets an
        // error. The endpoint's driver has yet to run, since nothing was waited for since it was made.
        let none = std::fs::File::open("/dev/null").unwrap();
        assert_eq!(unsafe { libc::dup2(none.as_raw_fd(), held) }, held);

        let next = timeout(Duration::from_secs(10), endpoint.accept()).await;
        assert!(next.expect("the endpoint reads on and on").is_none());
    }

    #[tokio::test]
    async fn a_read_goes_past_an_error_that_is_told_once() {
        let sock = bound();
        bound().send_to(b"one", sock.local_addr().unwrap()).unwrap();
        // Nobody holds that port, so the socket is told that its datagram was refused while the other one waits.
        sock.connect((Ipv4Addr::LOCALHOST, 1)).unwrap();
        sock.send(b"to nobody").unwrap();
        let socket = on(sock);

        let (mut buf, mut meta) = ([0; 64], [udp::RecvMeta::default()]);
        let read = poll_fn(|cx| socket.poll_recv(cx, &mut [IoSliceMut::new(&mut buf)], &mut meta));
        assert_eq!(read.await.unwrap(), 1);
        assert_eq!(&buf[..meta[0].len], b"one");
    }
}
