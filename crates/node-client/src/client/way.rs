//! The way a client's asks and its sockets take to whoever answers them: what this computer dials, and,
//! for a test, a router in its own process (`sim`).
use std::fmt::Debug;
use std::future::Future;
use std::pin::Pin;

use tokio::io::{AsyncRead, AsyncWrite};
use tokio_tungstenite::tungstenite::Error;
use tokio_tungstenite::tungstenite::error::UrlError;
use tokio_tungstenite::tungstenite::http::Uri;

use super::Keepalive;

/// Bytes to the far end and back.
pub trait Duplex: AsyncRead + AsyncWrite + Send + Unpin {}

impl<T: AsyncRead + AsyncWrite + Send + Unpin> Duplex for T {}

pub type Answering = Pin<Box<dyn Future<Output = reqwest::Result<reqwest::Response>> + Send>>;
pub type Opening<'a> = Pin<Box<dyn Future<Output = Result<Box<dyn Duplex>, Error>> + Send + 'a>>;

pub trait Way: Debug + Send + Sync {
    fn ask(&self, pool: &reqwest::Client, asked: reqwest::Request) -> Answering {
        Box::pin(pool.execute(asked))
    }

    fn open<'a>(&'a self, at: &'a Uri) -> Opening<'a>;
}

/// Over TCP, to the host and port each address names.
#[derive(Clone, Copy, Debug, Default)]
pub struct Tcp {
    pub keepalive: Option<Keepalive>,
}

impl Tcp {
    async fn dialed(self, at: &Uri) -> Result<tokio::net::TcpStream, Error> {
        let host = at.host().ok_or(Error::Url(UrlError::NoHostName))?;
        let host = host.trim_start_matches('[').trim_end_matches(']');
        let port = match (at.port_u16(), at.scheme_str()) {
            (Some(port), _) => port,
            (None, Some("wss")) => 443,
            (None, Some("ws")) => 80,
            (None, _) => return Err(Error::Url(UrlError::UnsupportedUrlScheme)),
        };
        let stream = tokio::net::TcpStream::connect((host, port)).await?;
        stream.set_nodelay(true)?;
        if let Some(keepalive) = self.keepalive {
            socket2::SockRef::from(&stream).set_tcp_keepalive(&keepalive.tcp())?;
        }
        Ok(stream)
    }
}

impl Way for Tcp {
    fn open<'a>(&'a self, at: &'a Uri) -> Opening<'a> {
        Box::pin(async move { Ok(Box::new(self.dialed(at).await?) as Box<dyn Duplex>) })
    }
}

/// Over the Unix socket at a path, whatever address is asked for.
#[cfg(unix)]
#[derive(Debug)]
pub(super) struct Unix(pub(super) std::path::PathBuf);

#[cfg(unix)]
impl Way for Unix {
    fn open<'a>(&'a self, _: &'a Uri) -> Opening<'a> {
        Box::pin(async move {
            let local = tokio::net::UnixStream::connect(&self.0).await?;
            Ok(Box::new(local) as Box<dyn Duplex>)
        })
    }
}
