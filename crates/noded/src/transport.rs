//! How mesh connections reach other nodes. The mesh dials each member at a loopback bridge
//! that carries the bytes to the member's tcp, tls, ws or wss endpoint, or over halo to one no
//! address reaches; tls and websocket connections that arrive at this node, over halo included,
//! are handed to the mesh as its own port hands it those that arrive there.

use std::collections::{HashMap, HashSet};
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use commonware_cryptography::ed25519::PublicKey;
use connections::http::Socket;
use connections::{Connections, Held, Moving};
use futures::future::BoxFuture;
use futures::{FutureExt as _, Sink, SinkExt as _, Stream, StreamExt as _};
use halo::{Class, Halo};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, WebPkiSupportedAlgorithms};
use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, ServerConfig, SignatureScheme};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::AbortHandle;
use tokio_rustls::{TlsAcceptor, TlsConnector};
use tokio_tungstenite::tungstenite;
use tokio_tungstenite::{Connector, MaybeTlsStream, WebSocketStream};

use crate::link::{Arrived, Carrying, Wire};
use crate::wire::route;
use crate::{Endpoint, Scheme};
use crate::{Error, Result};

const CHUNK: usize = 64 << 10;
const OPEN: Duration = Duration::from_secs(5);
/// What a websocket's bytes lie in on their way to the mesh and back: a piece read, and one each way.
const PASSING: u64 = 3 * CHUNK as u64;
const ACCEPT_BACKOFF: Duration = Duration::from_secs(1);
/// The bytes a socket of the mesh's takes that its line has not carried yet. Left to itself a system
/// takes megabytes, and a vote written behind them waits until the line has carried them all. This
/// much takes 10 ms at 100 Mbit/s, and a computer busy with much else still filled 3 Gbit/s with it.
#[cfg(target_os = "linux")]
const UNSENT: u32 = 128 << 10;
/// What the bridge's end of a link inside this computer holds unread. Nothing is unsent there, since
/// one end's bytes are at the other at once, so they wait here instead.
const UNREAD: usize = 64 << 10;

pub fn loopback(listen: SocketAddr) -> SocketAddr {
    let ip = match listen.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(ip) if ip.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
        ip => ip,
    };
    SocketAddr::new(ip, listen.port())
}

fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

fn tls_error(error: impl std::fmt::Display) -> Error {
    Error::Tls(error.to_string())
}

#[derive(Debug)]
struct Carrier(WebPkiSupportedAlgorithms);

impl ServerCertVerifier for Carrier {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signed: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, signed, &self.0)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signed: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, signed, &self.0)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.supported_schemes()
    }
}

/// A bound listener as tokio's, which accepts on it.
pub fn served(listener: std::net::TcpListener) -> io::Result<TcpListener> {
    listener.set_nonblocking(true)?;
    TcpListener::from_std(listener)
}

/// Has `stream` carry each write at once, with little of it waiting ahead of the next. Elsewhere than
/// on Linux the system keeps its own measure.
pub fn prompt(stream: &TcpStream) -> io::Result<()> {
    stream.set_nodelay(true)?;
    #[cfg(target_os = "linux")]
    socket2::SockRef::from(stream).set_tcp_notsent_lowat(UNSENT)?;
    Ok(())
}

pub fn dialer() -> Result<Arc<ClientConfig>> {
    let provider = provider();
    let carrier = Carrier(provider.signature_verification_algorithms);
    let client = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(tls_error)?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(carrier))
        .with_no_client_auth();
    Ok(Arc::new(client))
}

pub fn acceptor() -> Result<TlsAcceptor> {
    let certified =
        rcgen::generate_simple_self_signed(vec!["ducktape".to_string()]).map_err(tls_error)?;
    let key = PrivatePkcs8KeyDer::from(certified.signing_key.serialize_der());
    let server = ServerConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .map_err(tls_error)?
        .with_no_client_auth()
        .with_single_cert(vec![certified.cert.der().clone()], key.into())
        .map_err(tls_error)?;
    Ok(TlsAcceptor::from(Arc::new(server)))
}

/// Where the mesh meets a member: at the endpoint it names, or by its key over halo.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Meeting {
    At(Endpoint),
    OverHalo(PublicKey),
}

impl std::fmt::Display for Meeting {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Meeting::At(endpoint) => write!(f, "{endpoint}"),
            Meeting::OverHalo(member) => write!(f, "halo:{member}"),
        }
    }
}

pub trait Duplex: AsyncRead + AsyncWrite + Send {}

impl<S: AsyncRead + AsyncWrite + Send> Duplex for S {}

pub type Carried = std::pin::Pin<Box<dyn Duplex>>;

pub type OverHalo = Arc<dyn Fn(PublicKey) -> BoxFuture<'static, io::Result<Carried>> + Send + Sync>;

pub fn over_halo(halo: Arc<Halo>) -> OverHalo {
    Arc::new(move |member| {
        let halo = halo.clone();
        async move {
            let plane = halo.plane();
            let opened = plane.open(halo_lane::LANE, &member, Class::Member, &[]);
            let stream = opened.await.map_err(io::Error::other)?;
            Ok(Box::pin(stream) as Carried)
        }
        .boxed()
    })
}

#[derive(Clone)]
struct Dialer {
    client: Arc<ClientConfig>,
    halo: OverHalo,
}

pub struct Bridges {
    dialer: Dialer,
    open: HashMap<Meeting, Bridge>,
}

struct Bridge {
    local: SocketAddr,
    accepting: AbortHandle,
}

impl Bridges {
    pub fn new(client: Arc<ClientConfig>, halo: OverHalo) -> Bridges {
        Bridges {
            dialer: Dialer { client, halo },
            open: HashMap::new(),
        }
    }

    pub fn keep(&mut self, meetings: &HashSet<Meeting>) {
        self.open.retain(|meeting, bridge| {
            let kept = meetings.contains(meeting);
            if !kept {
                bridge.accepting.abort();
            }
            kept
        });
    }

    #[cfg(test)]
    pub fn holds(&self, meeting: &Meeting) -> bool {
        self.open.contains_key(meeting)
    }

    pub fn local(&mut self, meeting: &Meeting) -> io::Result<SocketAddr> {
        if let Some(bridge) = self.open.get(meeting) {
            return Ok(bridge.local);
        }
        let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        socket2::SockRef::from(&listener).set_recv_buffer_size(UNREAD)?;
        let local = listener.local_addr()?;
        let listener = served(listener)?;
        let accepting =
            tokio::spawn(outbound(listener, meeting.clone(), self.dialer.clone())).abort_handle();
        self.open
            .insert(meeting.clone(), Bridge { local, accepting });
        Ok(local)
    }
}

impl Drop for Bridges {
    fn drop(&mut self) {
        for bridge in self.open.values() {
            bridge.accepting.abort();
        }
    }
}

async fn accepted(listener: &TcpListener) -> (TcpStream, SocketAddr) {
    loop {
        match listener.accept().await {
            Ok(accepted) => return accepted,
            Err(_) => tokio::time::sleep(ACCEPT_BACKOFF).await,
        }
    }
}

async fn outbound(listener: TcpListener, meeting: Meeting, dialer: Dialer) {
    loop {
        let (mesh, _) = accepted(&listener).await;
        let meeting = meeting.clone();
        let dialer = dialer.clone();
        tokio::spawn(async move {
            if let Err(error) = carry(mesh, &meeting, dialer).await {
                tracing::debug!(
                    target: "ducktape::mesh",
                    endpoint = %meeting,
                    %error,
                    "a bridged connection ended"
                );
            }
        });
    }
}

enum Remote {
    Tcp(TcpStream),
    Tls(Box<tokio_rustls::client::TlsStream<TcpStream>>),
    WebSocket(Box<WebSocketStream<MaybeTlsStream<TcpStream>>>),
    Halo(Box<WebSocketStream<Carried>>),
}

async fn carry(mut mesh: TcpStream, meeting: &Meeting, dialer: Dialer) -> io::Result<()> {
    prompt(&mesh)?;
    let (remote, early) = opened(&mut mesh, meeting, dialer).await?;
    match remote {
        Remote::Tcp(mut stream) => {
            stream.write_all(&early).await?;
            pipe(mesh, stream).await
        }
        Remote::Tls(mut stream) => {
            stream.write_all(&early).await?;
            pipe(mesh, stream).await
        }
        Remote::WebSocket(socket) => framed(mesh, *socket, early).await,
        Remote::Halo(socket) => framed(mesh, *socket, early).await,
    }
}

async fn framed<S: AsyncRead + AsyncWrite + Unpin>(
    mesh: TcpStream,
    mut socket: WebSocketStream<S>,
    early: Vec<u8>,
) -> io::Result<()> {
    let any_early = !early.is_empty();
    if any_early {
        socket
            .send(tungstenite::Message::Binary(early))
            .await
            .map_err(io::Error::other)?;
    }
    splice(
        socket,
        mesh,
        tungstenite::Message::Binary,
        tungstenite_frame,
    )
    .await
}

async fn opened(
    mesh: &mut TcpStream,
    meeting: &Meeting,
    dialer: Dialer,
) -> io::Result<(Remote, Vec<u8>)> {
    let mut early = Vec::new();
    let open = open(meeting, dialer);
    futures::pin_mut!(open);
    loop {
        tokio::select! {
            remote = &mut open => return Ok((remote?, early)),
            read = mesh.read_buf(&mut early) => {
                let gone = read? == 0;
                if gone {
                    return Err(io::Error::from(io::ErrorKind::ConnectionAborted));
                }
            }
        }
    }
}

async fn open(meeting: &Meeting, dialer: Dialer) -> io::Result<Remote> {
    let endpoint = match meeting {
        Meeting::At(endpoint) => endpoint,
        Meeting::OverHalo(member) => {
            let stream = (dialer.halo)(member.clone()).await?;
            let url = format!("ws://{member}{}", route::P2P);
            let (socket, _) = tokio_tungstenite::client_async(url, stream)
                .await
                .map_err(io::Error::other)?;
            return Ok(Remote::Halo(Box::new(socket)));
        }
    };
    let client = dialer.client;
    match endpoint.scheme {
        Scheme::Tcp => dial(endpoint).await.map(Remote::Tcp),
        Scheme::Tls => tls(endpoint, client)
            .await
            .map(|stream| Remote::Tls(Box::new(stream))),
        Scheme::Ws | Scheme::Wss => websocket(endpoint, client)
            .await
            .map(|socket| Remote::WebSocket(Box::new(socket))),
    }
}

async fn dial(endpoint: &Endpoint) -> io::Result<TcpStream> {
    let stream = TcpStream::connect((endpoint.host.as_str(), endpoint.port)).await?;
    prompt(&stream)?;
    Ok(stream)
}

async fn tls(
    endpoint: &Endpoint,
    client: Arc<ClientConfig>,
) -> io::Result<tokio_rustls::client::TlsStream<TcpStream>> {
    let name = ServerName::try_from(endpoint.host.clone()).map_err(io::Error::other)?;
    let stream = dial(endpoint).await?;
    TlsConnector::from(client).connect(name, stream).await
}

async fn websocket(
    endpoint: &Endpoint,
    client: Arc<ClientConfig>,
) -> io::Result<WebSocketStream<MaybeTlsStream<TcpStream>>> {
    let url = format!(
        "{}://{}{}",
        endpoint.scheme.name(),
        endpoint.authority(),
        route::P2P
    );
    let stream = dial(endpoint).await?;
    let connector = Some(Connector::Rustls(client));
    let (socket, _) = tokio_tungstenite::client_async_tls_with_config(url, stream, None, connector)
        .await
        .map_err(io::Error::other)?;
    Ok(socket)
}

async fn pipe(
    mut mesh: TcpStream,
    mut remote: impl AsyncRead + AsyncWrite + Unpin,
) -> io::Result<()> {
    tokio::io::copy_bidirectional(&mut mesh, &mut remote).await?;
    Ok(())
}

/// Lets those the one before made room for close first, so no burst opens files past the room.
pub async fn inbound_tls(
    connections: Arc<Connections>,
    listener: TcpListener,
    acceptor: TlsAcceptor,
    mesh: Carrying,
) {
    loop {
        tokio::task::yield_now().await;
        let (remote, address) = accepted(&listener).await;
        let held = connections.open(1);
        let (acceptor, mesh) = (acceptor.clone(), mesh.clone());
        tokio::spawn(async move {
            match taken(remote, held.clone(), acceptor).await {
                Ok(stream) => mesh.carry(Arrived {
                    address,
                    stream,
                    held: Some(held),
                }),
                Err(error) => {
                    tracing::debug!(target: "ducktape::mesh", %error, "a tls connection ended");
                }
            }
        });
    }
}

async fn taken(remote: TcpStream, held: Held, acceptor: TlsAcceptor) -> io::Result<Wire> {
    prompt(&remote)?;
    let accepting = acceptor.accept(Moving::new(remote, held));
    let stream = tokio::time::timeout(OPEN, accepting)
        .await
        .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))??;
    Ok(Box::pin(stream))
}

/// One inside a halo link comes from this computer, as far as the mesh sees, and the link stays its own.
pub async fn inbound_websocket(socket: Socket, mesh: Carrying) {
    let (held, peer) = (socket.caller().held().clone(), socket.caller().peer());
    let _passing = held.keeps(PASSING);
    let (near, far) = tokio::io::duplex(CHUNK);
    mesh.carry(Arrived {
        address: peer.unwrap_or(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))),
        stream: Box::pin(far),
        held: peer.is_some().then_some(held),
    });
    if let Err(error) = splice(socket, near, axum_binary, axum_frame).await {
        tracing::debug!(target: "ducktape::mesh", %error, "a websocket connection ended");
    }
}

enum Frame {
    Data(Vec<u8>),
    Control,
    Closed,
}

fn tungstenite_frame(message: tungstenite::Message) -> Frame {
    use tungstenite::Message;
    match message {
        Message::Binary(bytes) => Frame::Data(bytes),
        Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => Frame::Control,
        Message::Text(_) | Message::Close(_) => Frame::Closed,
    }
}

fn axum_binary(bytes: Vec<u8>) -> axum::extract::ws::Message {
    axum::extract::ws::Message::Binary(bytes.into())
}

fn axum_frame(message: axum::extract::ws::Message) -> Frame {
    use axum::extract::ws::Message;
    match message {
        Message::Binary(bytes) => Frame::Data(bytes.to_vec()),
        Message::Ping(_) | Message::Pong(_) => Frame::Control,
        Message::Text(_) | Message::Close(_) => Frame::Closed,
    }
}

async fn splice<S, M, E>(
    socket: S,
    mesh: impl AsyncRead + AsyncWrite,
    wrap: fn(Vec<u8>) -> M,
    frame: fn(M) -> Frame,
) -> io::Result<()>
where
    S: Sink<M, Error = E> + Stream<Item = std::result::Result<M, E>>,
    E: std::error::Error + Send + Sync + 'static,
{
    let (mut to_peer, mut from_peer) = socket.split();
    let (mut from_mesh, mut to_mesh) = tokio::io::split(mesh);
    let sending = async {
        let mut buffer = vec![0; CHUNK];
        loop {
            let read = from_mesh.read(&mut buffer).await?;
            if read == 0 {
                return to_peer.close().await.map_err(io::Error::other);
            }
            to_peer
                .send(wrap(buffer[..read].to_vec()))
                .await
                .map_err(io::Error::other)?;
        }
    };
    let receiving = async {
        while let Some(message) = from_peer.next().await {
            match frame(message.map_err(io::Error::other)?) {
                Frame::Data(bytes) => to_mesh.write_all(&bytes).await?,
                Frame::Control => {}
                Frame::Closed => break,
            }
        }
        to_mesh.shutdown().await
    };
    futures::pin_mut!(sending, receiving);
    futures::future::select(sending, receiving)
        .await
        .factor_first()
        .0
}

#[cfg(test)]
mod tests;
