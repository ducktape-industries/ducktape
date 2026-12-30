//! halo over QUIC: an endpoint that offers `ducktape-halo`, or toward and as a coordinator
//! `ducktape-introducer`, else the `ducktape-coordinator` of a build that finds no networks, by a
//! certificate made from its ed25519 node key. The main socket takes any key, the door only one it is
//! to know; a dial takes only the key it meant to reach, IPv6's from the door.

use std::fmt;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::ops::Deref;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use commonware_codec::{Copying, DecodeExt as _, Encode as _};
use commonware_cryptography::ed25519::{PrivateKey, PublicKey};
use connections::Held;
use futures::future::Either;
use quinn::crypto::rustls::{
    HandshakeData, NoInitialCipherSuite, QuicClientConfig, QuicServerConfig,
};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, WebPkiSupportedAlgorithms};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{DigitallySignedStruct, DistinguishedName, SignatureScheme};
use tokio::runtime::Handle;
use tokio::sync::watch;

#[cfg(feature = "browsers")]
use crate::browsers::{Browsers, Front, Through};
use crate::members::Members;

pub const NO_ROOM: &[u8] = b"no room";
pub const COORDINATING: &[u8] = b"ducktape-coordinator";
/// A coordinator that reads streams too, and so is asked for networks and carries links.
pub const INTRODUCING: &[u8] = b"ducktape-introducer";
const TOWARD_A_COORDINATOR: &[&[u8]] = &[INTRODUCING, COORDINATING];
const HALO: &[&[u8]] = &[NAME.as_bytes()];
/// As many streams as somebody asking to be let in opens at an introducer: to look a network up, to be
/// carried to it, and as often again.
const STREAMS_AT_AN_INTRODUCER: u32 = 4;
/// How much of one stream an introducer holds unread.
const STREAM_WINDOW_AT_AN_INTRODUCER: u32 = 128 << 10;

const NAME: &str = "ducktape-halo";
pub const IDLE: Duration = Duration::from_secs(30);
const KEEP_ALIVE: Duration = Duration::from_secs(10);
/// How long QUIC lets an end sit on an answer (RFC 9000, 18.2).
const MAX_ACK_DELAY: Duration = Duration::from_millis(25);
pub(crate) const STREAMS_A_LINK_STARTS_WITH: u32 = 100;
pub(crate) const STREAM_WINDOW: u32 = 1_250_000;
pub(crate) const LINK_WINDOW: u32 = STREAMS_A_LINK_STARTS_WITH * STREAM_WINDOW;
/// QUIC's own for a link of any key, once it is known whose it is.
const SEND_WINDOW: u64 = 8 * STREAM_WINDOW as u64;
/// What a connection nobody has proved to be theirs may have this node hold, sent and unread or written
/// and untaken: one stream's window each way.
pub const UNPROVED: u64 = 2 * STREAM_WINDOW as u64;
const ED25519_PKCS8: [u8; 16] = [
    0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04, 0x20,
];

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("tls: {0}")]
    Tls(#[from] rustls::Error),
    #[error("certificate: {0}")]
    Certificate(#[from] rcgen::Error),
    #[error("quic: {0}")]
    CipherSuite(#[from] NoInitialCipherSuite),
    #[error("quic: {0}")]
    Connect(#[from] quinn::ConnectError),
    #[error("quic: {0}")]
    Connection(#[from] quinn::ConnectionError),
    #[error("this computer has no way to an address of the peer's family")]
    OtherFamily,
    #[error("the peer named no node key")]
    Unkeyed,
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("relay: {0}")]
    Relay(crate::relay::Ended),
    #[error("this computer has no more room for what its connections hold")]
    Crowded,
}

pub enum Udp {
    Bound(std::net::UdpSocket),
    Abstract(Arc<dyn quinn::AsyncUdpSocket>, Arc<dyn Routes>),
}

/// The routes a halo's packets take: the address they leave from, whether this computer still has one,
/// and each time those change.
pub trait Routes: Send + Sync {
    fn leaves(&self, bound: IpAddr, toward: SocketAddr) -> Option<IpAddr>;

    fn holds(&self, ip: IpAddr) -> bool;

    /// Every IPv4 address this computer holds, where its system says.
    fn held(&self) -> Vec<IpAddr>;

    fn moves(&self) -> routes::Moves;
}

struct System;

impl Routes for System {
    fn leaves(&self, bound: IpAddr, toward: SocketAddr) -> Option<IpAddr> {
        routes::leaves(bound, toward)
    }

    fn holds(&self, ip: IpAddr) -> bool {
        routes::holds(ip)
    }

    #[cfg(unix)]
    fn held(&self) -> Vec<IpAddr> {
        let held = routes::held().unwrap_or_else(|error| {
            tracing::info!(
                target: "ducktape::halo",
                event = "addresses_untold",
                %error,
                "this computer does not say which addresses it holds, so whoever is beside it is told \
                 only the one its packets leave from"
            );
            Vec::new()
        });
        held.into_iter().map(IpAddr::V4).collect()
    }

    #[cfg(not(unix))]
    fn held(&self) -> Vec<IpAddr> {
        Vec::new()
    }

    fn moves(&self) -> routes::Moves {
        routes::moves()
    }
}

/// Whether a link's far end is silent: it left three of QUIC's probes in a row unanswered, the first a round
/// trip after something was sent, and has answered nothing since. Told again at each further probe.
pub(crate) type Silence = watch::Receiver<bool>;

/// A connection a halo dialed or took, and whether its far end is silent.
#[derive(Clone, Debug)]
pub struct Wire {
    pub connection: quinn::Connection,
    pub(crate) silent: Silence,
}

impl Wire {
    pub(crate) fn is_silent(&self) -> bool {
        *self.silent.borrow()
    }

    /// How long after something is sent its answer may come: twice the usual round trip, and the time the far
    /// end may sit on it.
    pub(crate) fn answers_within(&self) -> Duration {
        2 * self.connection.rtt() + MAX_ACK_DELAY
    }
}

impl Deref for Wire {
    type Target = quinn::Connection;

    fn deref(&self) -> &quinn::Connection {
        &self.connection
    }
}

pub(crate) fn canonical(at: SocketAddr) -> SocketAddr {
    SocketAddr::new(at.ip().to_canonical(), at.port())
}

pub(crate) fn far(connection: &quinn::Connection) -> SocketAddr {
    canonical(connection.remote_address())
}

pub(crate) fn global(ip: IpAddr) -> bool {
    matches!(ip, IpAddr::V6(ip) if ip.segments()[0] & 0xe000 == 0x2000)
}

impl From<std::net::UdpSocket> for Udp {
    fn from(socket: std::net::UdpSocket) -> Udp {
        Udp::Bound(socket)
    }
}

fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

struct Certified {
    cert: CertificateDer<'static>,
    key: PrivatePkcs8KeyDer<'static>,
}

fn certified(identity: &PrivateKey) -> Result<Certified, Error> {
    let mut pkcs8 = ED25519_PKCS8.to_vec();
    pkcs8.extend_from_slice(identity.encode().as_ref());
    let key = PrivatePkcs8KeyDer::from(pkcs8);
    let signing = rcgen::KeyPair::from_pkcs8_der_and_sign_algo(&key, &rcgen::PKCS_ED25519)?;
    let cert = rcgen::CertificateParams::new(vec![NAME.to_string()])?.self_signed(&signing)?;
    Ok(Certified {
        cert: cert.der().clone(),
        key,
    })
}

pub fn key_of(cert: &CertificateDer<'_>) -> Option<PublicKey> {
    let (_, parsed) = x509_parser::parse_x509_certificate(cert.as_ref()).ok()?;
    let spki = parsed.public_key();
    let ed25519 = spki.algorithm.algorithm == x509_parser::oid_registry::OID_SIG_ED25519;
    if !ed25519 {
        return None;
    }
    PublicKey::decode(Copying(spki.subject_public_key.data.as_ref())).ok()
}

pub fn peer_of(connection: &quinn::Connection) -> Option<PublicKey> {
    let identity = connection.peer_identity()?;
    let certs = identity.downcast::<Vec<CertificateDer<'static>>>().ok()?;
    key_of(certs.first()?)
}

/// Whose certificate a handshake takes: any node key's, one this node may dial, or one alone.
#[derive(Clone, Debug)]
enum Takes {
    Any,
    Known,
    Only(PublicKey),
}

struct Admit {
    members: Arc<Members>,
    takes: Takes,
    algorithms: WebPkiSupportedAlgorithms,
}

impl fmt::Debug for Admit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Admit").field("takes", &self.takes).finish()
    }
}

impl Admit {
    fn admitted(&self, cert: &CertificateDer<'_>) -> Result<(), rustls::Error> {
        let Some(key) = key_of(cert) else {
            return Err(rustls::Error::General(
                "the certificate holds no node key".into(),
            ));
        };
        let taken = match &self.takes {
            Takes::Any => true,
            Takes::Known => self.members.dialable(&key),
            Takes::Only(dialed) => *dialed == key,
        };
        if !taken {
            return Err(rustls::Error::General(
                "the node key is not one taken here".into(),
            ));
        }
        Ok(())
    }

    fn signed(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signed: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, signed, &self.algorithms)
    }
}

impl ServerCertVerifier for Admit {
    fn verify_server_cert(
        &self,
        cert: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        self.admitted(cert)?;
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Err(rustls::Error::General("halo speaks only tls 1.3".into()))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signed: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.signed(message, cert, signed)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ED25519]
    }
}

impl ClientCertVerifier for Admit {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        cert: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: UnixTime,
    ) -> Result<ClientCertVerified, rustls::Error> {
        self.admitted(cert)?;
        Ok(ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Err(rustls::Error::General("halo speaks only tls 1.3".into()))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signed: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.signed(message, cert, signed)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ED25519]
    }
}

/// A server on this node key's certificate and one ALPN that asks no client for a certificate,
/// for a service beside halo on a socket of its own; its clients pin the node key. A connection to it
/// has what one of halo's has until somebody proves it is theirs, so [`counted`] goes beside it.
pub fn open_server(
    identity: &PrivateKey,
    alpn: &[u8],
    idle: Duration,
    keep_alive: Duration,
) -> Result<quinn::ServerConfig, Error> {
    let certified = certified(identity)?;
    let mut crypto = rustls::ServerConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_no_client_auth()
        .with_single_cert(vec![certified.cert], PrivateKeyDer::Pkcs8(certified.key))?;
    crypto.alpn_protocols = vec![alpn.to_vec()];
    let crypto = QuicServerConfig::try_from(crypto)?;
    let mut server = quinn::ServerConfig::with_crypto(Arc::new(crypto));
    server.transport_config(Arc::new(transport(idle, keep_alive, Room::OF_A_LINK)));
    Ok(server)
}

/// What the far end of a link may open and send before this one reads it.
#[derive(Clone, Copy)]
struct Room {
    /// As many of each kind at once.
    streams: u32,
    stream: u32,
    link: u32,
}

impl Room {
    const OF_A_LINK: Room = Room {
        streams: STREAMS_A_LINK_STARTS_WITH,
        stream: STREAM_WINDOW,
        link: STREAM_WINDOW,
    };

    /// Every stream of the link has room of its own, those the introducer opens to carry links among
    /// them: one that nobody reads keeps no other waiting.
    fn at_an_introducer(carries: usize) -> Room {
        let opened_here = u32::try_from(carries).unwrap_or(u32::MAX);
        let opened = opened_here.saturating_add(2 * STREAMS_AT_AN_INTRODUCER);
        Room {
            streams: STREAMS_AT_AN_INTRODUCER,
            stream: STREAM_WINDOW_AT_AN_INTRODUCER,
            link: opened.saturating_mul(STREAM_WINDOW_AT_AN_INTRODUCER),
        }
    }
}

fn transport(idle: Duration, keep_alive: Duration, room: Room) -> quinn::TransportConfig {
    let mut transport = quinn::TransportConfig::default();
    let idle = quinn::IdleTimeout::try_from(idle).expect("the idle limit fits quinn's");
    transport.max_idle_timeout(Some(idle));
    transport.keep_alive_interval(Some(keep_alive));
    transport.max_concurrent_bidi_streams(room.streams.into());
    transport.max_concurrent_uni_streams(room.streams.into());
    transport.stream_receive_window(room.stream.into());
    transport.receive_window(room.link.into());
    transport.send_window(STREAM_WINDOW.into());
    transport
}

/// The transport of one connection, which says whether its far end is silent.
fn heard(room: Room) -> (Arc<quinn::TransportConfig>, Silence) {
    let (told, silent) = watch::channel(false);
    let mut transport = transport(IDLE, KEEP_ALIVE, room);
    transport.silence(Arc::new(move |now| {
        told.send_replace(now);
    }));
    (Arc::new(transport), silent)
}

/// A connection as it comes up, given up once it is let go.
pub async fn coming_up<T, Failed>(
    held: &Held,
    coming: impl Future<Output = Result<T, Failed>>,
) -> Result<T, Error>
where
    Error: From<Failed>,
{
    let over = held.over();
    futures::pin_mut!(coming, over);
    match futures::future::select(coming, over).await {
        Either::Left((came, _)) => Ok(came?),
        Either::Right(((), _)) => Err(Error::Crowded),
    }
}

/// Goes beside whatever serves `connection`: until somebody proves it is theirs all it may have this node
/// hold is counted for it, and once it is let go it is closed here.
pub async fn counted(connection: quinn::Connection, held: Held) {
    held.promises(UNPROVED);
    let over = held.over();
    let proved = async {
        held.known().await;
        connection.set_receive_window(LINK_WINDOW.into());
        connection.set_send_window(SEND_WINDOW);
        held.promises(0);
        std::future::pending::<()>().await
    };
    futures::pin_mut!(over, proved);
    futures::future::select(over, proved).await;
    connection.close(0u32.into(), NO_ROOM);
}

fn server(
    certified: &Certified,
    members: &Arc<Members>,
    takes: Takes,
    alpn: &[&[u8]],
) -> Result<quinn::ServerConfig, Error> {
    let admit = Admit {
        members: members.clone(),
        takes,
        algorithms: provider().signature_verification_algorithms,
    };
    let mut crypto = rustls::ServerConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_client_cert_verifier(Arc::new(admit))
        .with_single_cert(
            vec![certified.cert.clone()],
            PrivateKeyDer::Pkcs8(certified.key.clone_key()),
        )?;
    crypto.alpn_protocols = alpn.iter().map(|name| name.to_vec()).collect();
    crypto.send_tls13_tickets = 0;
    let crypto = QuicServerConfig::try_from(crypto)?;
    let mut server = quinn::ServerConfig::with_crypto(Arc::new(crypto));
    server.transport_config(Arc::new(transport(IDLE, KEEP_ALIVE, Room::OF_A_LINK)));
    Ok(server)
}

fn give_room_for_one_links_window(socket: &std::net::UdpSocket) {
    socket2::SockRef::from(socket)
        .set_recv_buffer_size(SEND_WINDOW as usize)
        .ok();
}

/// The runtime a halo was made on, where all of its links run, whichever runtime asked for the dial:
/// quinn's connections and the halo's own tasks alike. A task on the runtime that dialed ends with that
/// runtime, and its link is then neither served nor closed.
#[derive(Clone, Debug)]
pub(crate) struct Home(Handle);

impl Home {
    pub(crate) fn here() -> Result<Home, Error> {
        let here = Handle::try_current().map_err(std::io::Error::other)?;
        Ok(Home(here))
    }

    pub(crate) fn runs(&self, work: impl Future<Output = ()> + Send + 'static) {
        self.0.spawn(work);
    }

    /// `work` with its timers and sockets on this runtime, whichever polls it: what several wait on
    /// together outlasts the runtime of the one that began it.
    pub(crate) fn holds<Work: Future + Send>(
        &self,
        work: Work,
    ) -> impl Future<Output = Work::Output> + Send + use<Work> {
        let home = self.0.clone();
        let mut work = Box::pin(work);
        std::future::poll_fn(move |context| {
            let _at_home = home.enter();
            work.as_mut().poll(context)
        })
    }
}

impl quinn::Runtime for Home {
    fn new_timer(&self, at: Instant) -> Pin<Box<dyn quinn::AsyncTimer>> {
        let _on = self.0.enter();
        quinn::TokioRuntime.new_timer(at)
    }

    fn spawn(&self, work: Pin<Box<dyn Future<Output = ()> + Send>>) {
        self.runs(work);
    }

    fn wrap_udp_socket(
        &self,
        socket: std::net::UdpSocket,
    ) -> std::io::Result<Arc<dyn quinn::AsyncUdpSocket>> {
        let _on = self.0.enter();
        quinn::TokioRuntime.wrap_udp_socket(socket)
    }

    fn now(&self) -> Instant {
        quinn::TokioRuntime.now()
    }
}

/// An endpoint and how it takes who dials it.
#[derive(Clone)]
pub(crate) struct Socket {
    endpoint: quinn::Endpoint,
    server: quinn::ServerConfig,
    room: Room,
}

impl Socket {
    pub(crate) async fn accept(&self) -> Option<Coming> {
        let incoming = self.endpoint.accept().await?;
        Some(Coming {
            incoming,
            server: self.server.clone(),
            room: self.room,
        })
    }
}

/// A connection somebody dials to a socket of this halo's.
pub(crate) struct Coming {
    incoming: quinn::Incoming,
    server: quinn::ServerConfig,
    room: Room,
}

impl Coming {
    pub(crate) fn came_to(&self) -> Option<IpAddr> {
        self.incoming.local_ip()
    }

    pub(crate) fn far(&self) -> SocketAddr {
        self.incoming.remote_address()
    }

    pub(crate) async fn taken(mut self) -> Result<Wire, quinn::ConnectionError> {
        let (transport, silent) = heard(self.room);
        self.server.transport_config(transport);
        let taken = self.incoming.accept_with(Arc::new(self.server))?;
        let connection = taken.await?;
        Ok(Wire { connection, silent })
    }
}

type Asynchronous = Arc<dyn quinn::AsyncUdpSocket>;

fn opened(udp: Udp, home: &Home) -> Result<(Asynchronous, Arc<dyn Routes>), Error> {
    match udp {
        Udp::Bound(socket) => {
            give_room_for_one_links_window(&socket);
            let socket = quinn::Runtime::wrap_udp_socket(home, socket)?;
            Ok((socket, Arc::new(System)))
        }
        Udp::Abstract(socket, routes) => Ok((socket, routes)),
    }
}

/// Every packet of QUIC's keeps its fixed bit set, which tells it from a browser's (RFC 9443).
fn listening(
    socket: Asynchronous,
    server: quinn::ServerConfig,
    room: Room,
    home: &Home,
) -> Result<Socket, Error> {
    let runtime: Arc<dyn quinn::Runtime> = Arc::new(home.clone());
    let mut config = quinn::EndpointConfig::default();
    config.grease_quic_bit(false);
    let endpoint =
        quinn::Endpoint::new_with_abstract_socket(config, Some(server.clone()), socket, runtime)?;
    Ok(Socket {
        endpoint,
        server,
        room,
    })
}

fn carries(endpoint: &quinn::Endpoint, at: &SocketAddr) -> bool {
    endpoint.local_addr().is_ok_and(|local| {
        let every = local.ip() == IpAddr::V6(Ipv6Addr::UNSPECIFIED);
        every || local.is_ipv4() == at.is_ipv4()
    })
}

pub struct Quic {
    main: Socket,
    door: Option<Socket>,
    routes: Arc<dyn Routes>,
    certified: Arc<Certified>,
    members: Arc<Members>,
    alpn: &'static [&'static [u8]],
    home: Home,
    #[cfg(feature = "browsers")]
    browsers: Arc<Browsers>,
}

/// Whether the far end of a link to a coordinator finds networks and carries links.
pub(crate) fn introduces(connection: &quinn::Connection) -> bool {
    let told = connection.handshake_data();
    let told = told.and_then(|told| told.downcast::<HandshakeData>().ok());
    told.is_some_and(|told| told.protocol.as_deref() == Some(INTRODUCING))
}

impl Quic {
    pub fn bind(
        udp: impl Into<Udp>,
        identity: &PrivateKey,
        members: Arc<Members>,
    ) -> Result<Quic, Error> {
        let certified = Arc::new(certified(identity)?);
        let server = server(&certified, &members, Takes::Any, HALO)?;
        let room = Room::OF_A_LINK;
        let home = Home::here()?;
        Quic::on(udp.into(), certified, members, HALO, server, room, home)
    }

    /// A coordinator's end, which carries as many links at once.
    pub fn coordinating(
        udp: impl Into<Udp>,
        identity: &PrivateKey,
        members: Arc<Members>,
        carries: usize,
    ) -> Result<Quic, Error> {
        let room = Room::at_an_introducer(carries);
        Quic::meeting(udp.into(), identity, members, TOWARD_A_COORDINATOR, room)
    }

    /// A coordinator, or a computer at one, of a build from before introducers.
    #[cfg(test)]
    pub(crate) fn before_introducers(
        udp: Udp,
        identity: &PrivateKey,
        members: Arc<Members>,
    ) -> Result<Quic, Error> {
        Quic::meeting(udp, identity, members, &[COORDINATING], Room::OF_A_LINK)
    }

    fn meeting(
        udp: Udp,
        identity: &PrivateKey,
        members: Arc<Members>,
        alpn: &'static [&'static [u8]],
        room: Room,
    ) -> Result<Quic, Error> {
        let certified = Arc::new(certified(identity)?);
        let mut server = server(&certified, &members, Takes::Any, alpn)?;
        server.migration(false);
        let home = Home::here()?;
        Quic::on(udp, certified, members, alpn, server, room, home)
    }

    fn on(
        udp: Udp,
        certified: Arc<Certified>,
        members: Arc<Members>,
        alpn: &'static [&'static [u8]],
        server: quinn::ServerConfig,
        room: Room,
        home: Home,
    ) -> Result<Quic, Error> {
        let (socket, routes) = opened(udp, &home)?;
        #[cfg(feature = "browsers")]
        let browsers = Arc::new(Browsers::default());
        #[cfg(feature = "browsers")]
        let socket = browsers.share(Through::Main, socket);
        Ok(Quic {
            main: listening(socket, server, room, &home)?,
            door: None,
            routes,
            certified,
            members,
            alpn,
            home,
            #[cfg(feature = "browsers")]
            browsers,
        })
    }

    pub(crate) fn with_door(mut self, udp: Udp) -> Result<Quic, Error> {
        let server = server(&self.certified, &self.members, Takes::Known, self.alpn)?;
        let (socket, _) = opened(udp, &self.home)?;
        #[cfg(feature = "browsers")]
        let socket = self.browsers.share(Through::Door, socket);
        self.door = Some(listening(socket, server, Room::OF_A_LINK, &self.home)?);
        Ok(self)
    }

    pub(crate) fn beside(&self, socket: Arc<dyn quinn::AsyncUdpSocket>) -> Result<Quic, Error> {
        Quic::on(
            Udp::Abstract(socket, Arc::new(System)),
            self.certified.clone(),
            self.members.clone(),
            self.alpn,
            server(&self.certified, &self.members, Takes::Any, self.alpn)?,
            Room::OF_A_LINK,
            self.home.clone(),
        )
    }

    pub fn endpoint(&self) -> &quinn::Endpoint {
        &self.main.endpoint
    }

    pub(crate) fn door(&self) -> Option<&quinn::Endpoint> {
        self.door.as_ref().map(|door| &door.endpoint)
    }

    pub(crate) fn main_socket(&self) -> &Socket {
        &self.main
    }

    pub(crate) fn doors_socket(&self) -> Option<&Socket> {
        self.door.as_ref()
    }

    pub(crate) fn home(&self) -> &Home {
        &self.home
    }

    pub(crate) fn endpoints(&self) -> Vec<quinn::Endpoint> {
        let main = Some(self.endpoint());
        main.into_iter().chain(self.door()).cloned().collect()
    }

    pub(crate) fn close(&self, reason: &[u8]) {
        #[cfg(feature = "browsers")]
        self.browsers.close();
        for endpoint in self.endpoints() {
            endpoint.close(0u32.into(), reason);
        }
    }

    pub fn local(&self) -> std::io::Result<SocketAddr> {
        self.endpoint().local_addr()
    }

    fn through(&self, at: &SocketAddr) -> Option<&quinn::Endpoint> {
        let main = Some(self.endpoint());
        let by_turn = match at {
            SocketAddr::V4(_) => [main, self.door()],
            SocketAddr::V6(_) => [self.door(), main],
        };
        let mut endpoints = by_turn.into_iter().flatten();
        endpoints.find(|endpoint| carries(endpoint, at))
    }

    pub(crate) fn by_door(&self, at: &SocketAddr) -> bool {
        let through = self.through(at).and_then(|by| by.local_addr().ok());
        let door = self.door().and_then(|door| door.local_addr().ok());
        door.is_some() && through == door
    }

    pub(crate) fn leaves(&self, toward: SocketAddr) -> Option<IpAddr> {
        let local = self.through(&toward)?.local_addr().ok()?;
        self.routes.leaves(local.ip(), toward)
    }

    pub(crate) fn near(&self, came_to: Option<IpAddr>, far: SocketAddr) -> Option<IpAddr> {
        let came_to = came_to.map(|ip| ip.to_canonical());
        came_to.or_else(|| self.leaves(canonical(far)))
    }

    pub(crate) fn holds(&self, ip: IpAddr) -> bool {
        self.routes.holds(ip)
    }

    pub(crate) fn moves(&self) -> routes::Moves {
        self.routes.moves()
    }

    pub(crate) fn from(&self) -> [Option<IpAddr>; 2] {
        routes::ELSEWHERE.map(|there| self.leaves(there))
    }

    pub(crate) fn own(&self) -> Option<SocketAddr> {
        let [_, there] = routes::ELSEWHERE;
        self.inside(there).filter(|at| global(at.ip()))
    }

    pub fn inside(&self, toward: SocketAddr) -> Option<SocketAddr> {
        let port = self.through(&toward)?.local_addr().ok()?.port();
        let from = self.leaves(toward)?;
        Some(SocketAddr::new(from.to_canonical(), port))
    }

    /// Where a device on a network of this computer's own finds its main socket: first at the address its
    /// packets leave from for elsewhere.
    pub(crate) fn on_its_networks(&self) -> Vec<SocketAddr> {
        let Ok(bound) = self.local() else {
            return Vec::new();
        };
        let [elsewhere, _] = routes::ELSEWHERE;
        let first = self.leaves(elsewhere).map(|ip| ip.to_canonical());
        let held = match bound.ip().is_unspecified() {
            true => self.routes.held(),
            false => Vec::new(),
        };
        let others = held.into_iter().filter(|ip| first != Some(*ip));
        let own = first.into_iter().chain(others);
        own.filter(|ip| routes::private(*ip))
            .map(|ip| SocketAddr::new(ip, bound.port()))
            .collect()
    }

    #[cfg(feature = "browsers")]
    pub(crate) fn browsers(&self) -> &Arc<Browsers> {
        &self.browsers
    }

    /// The address of this computer's that packets to `told` come to by one of its sockets.
    #[cfg(feature = "browsers")]
    pub(crate) fn front(&self, through: Through, told: SocketAddr) -> Option<Front> {
        let endpoint = match through {
            Through::Main => self.endpoint(),
            Through::Door => self.door()?,
        };
        let local = endpoint.local_addr().ok()?;
        let [four, six] = routes::ELSEWHERE;
        let there = if told.is_ipv4() { four } else { six };
        let from = self.routes.leaves(local.ip(), there)?.to_canonical();
        let base = SocketAddr::new(from, local.port());
        let reached = carries(endpoint, &told) && base.is_ipv4() == told.is_ipv4();
        reached.then_some(Front {
            told,
            base,
            through,
        })
    }

    pub fn reaches(&self, at: &SocketAddr) -> bool {
        match at {
            SocketAddr::V4(_) => self.through(at).is_some(),
            SocketAddr::V6(_) => self.leaves(*at).is_some(),
        }
    }

    pub async fn dial(&self, peer: &PublicKey, at: SocketAddr) -> Result<Wire, Error> {
        self.connect(Some(peer.clone()), at).await
    }

    pub async fn introduce(&self, at: SocketAddr) -> Result<PublicKey, Error> {
        let connection = self.connect(None, at).await?;
        let key = peer_of(&connection);
        connection.close(0u32.into(), b"introduced");
        key.ok_or(Error::Unkeyed)
    }

    async fn connect(&self, expected: Option<PublicKey>, at: SocketAddr) -> Result<Wire, Error> {
        let through = self.through(&at).filter(|_| self.reaches(&at));
        let Some(endpoint) = through else {
            return Err(Error::OtherFamily);
        };
        let alpn = match &expected {
            Some(key) if self.members.coordinating(key) => TOWARD_A_COORDINATOR,
            _ => self.alpn,
        };
        let admit = Admit {
            members: self.members.clone(),
            takes: expected.map_or(Takes::Any, Takes::Only),
            algorithms: provider().signature_verification_algorithms,
        };
        let mut crypto = rustls::ClientConfig::builder_with_provider(provider())
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(admit))
            .with_client_auth_cert(
                vec![self.certified.cert.clone()],
                PrivateKeyDer::Pkcs8(self.certified.key.clone_key()),
            )?;
        crypto.alpn_protocols = alpn.iter().map(|name| name.to_vec()).collect();
        let crypto = QuicClientConfig::try_from(crypto)?;
        let mut client = quinn::ClientConfig::new(Arc::new(crypto));
        let (transport, silent) = heard(Room::OF_A_LINK);
        client.transport_config(transport);
        let connection = endpoint.connect_with(client, at, NAME)?.await?;
        Ok(Wire { connection, silent })
    }
}

#[cfg(test)]
mod tests {
    use commonware_cryptography::Signer as _;
    use commonware_runtime::{Runner as _, tokio as runtime};
    use futures::FutureExt as _;

    use super::*;
    use crate::members::Seat;

    fn admit(members: &Arc<Members>, takes: Takes) -> Admit {
        Admit {
            members: members.clone(),
            takes,
            algorithms: provider().signature_verification_algorithms,
        }
    }

    fn cert(seed: u64) -> CertificateDer<'static> {
        certified(&PrivateKey::from_seed(seed)).unwrap().cert
    }

    #[tokio::test(start_paused = true)]
    async fn work_held_at_home_outlasts_the_runtime_that_began_it() {
        let home = Home::here().unwrap();
        let mut work = Box::pin(home.holds(async { tokio::time::sleep(IDLE).await }));
        let elsewhere = tokio::runtime::Runtime::new().unwrap();
        let begun = elsewhere.spawn(async move { (futures::poll!(work.as_mut()), work) });
        let (first, work) = begun.await.unwrap();
        assert!(first.is_pending());
        tokio::task::spawn_blocking(move || drop(elsewhere))
            .await
            .unwrap();
        work.await;
    }

    #[test]
    fn a_stream_nobody_reads_at_an_introducer_keeps_no_other_waiting() {
        const CARRIED: usize = 3;
        runtime::Runner::default().start(|_context| async move {
            let udp = || std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
            let identity = PrivateKey::from_seed(9);
            let introducer = Quic::coordinating(udp(), &identity, Arc::default(), CARRIED).unwrap();
            let at = introducer.local().unwrap();
            let key = identity.public_key();
            let members = Arc::new(Members::default());
            members.coordinate([Seat {
                key: key.clone(),
                halo: Some(at.to_string()),
                https: None,
                validator: false,
            }]);
            let home = Quic::bind(udp(), &PrivateKey::from_seed(1), members).unwrap();
            let accepted = async {
                let coming = introducer.main_socket().accept().await.unwrap();
                coming.taken().await
            };
            let (home, met) = futures::join!(home.dial(&key, at), accepted);
            let (home, met) = (home.unwrap(), met.unwrap());

            let all_it_may = vec![0; STREAM_WINDOW as usize];
            let mut unread = Vec::new();
            for carried in 0..CARRIED {
                let (mut asks, answers) = met.open_bi().await.unwrap();
                asks.write_all(b"asks").await.unwrap();
                let (mut fills, _asked) = home.accept_bi().await.unwrap();
                let took = fills.write(&all_it_may).now_or_never();
                assert!(
                    took.is_some(),
                    "stream {carried} waits for the ones before it"
                );
                fills.finish().unwrap();
                assert_eq!(fills.stopped().await.unwrap(), None);
                unread.push((asks, answers));
            }
            let (mut card, _answer) = home.open_bi().await.unwrap();
            card.write_all(b"card").await.unwrap();
            card.finish().unwrap();
            let (_answers, mut asked) = met.accept_bi().await.unwrap();
            assert_eq!(asked.read_to_end(4).await.unwrap(), b"card");
        });
    }

    #[test]
    fn a_dial_takes_only_the_key_it_dialed_the_door_any_known_and_the_main_socket_any() {
        let members = Arc::new(Members::default());
        members.seat([Seat {
            key: PrivateKey::from_seed(1).public_key(),
            halo: None,
            https: None,
            validator: true,
        }]);
        let only = |seed| Takes::Only(PrivateKey::from_seed(seed).public_key());
        let dialing = admit(&members, only(1));
        assert!(dialing.admitted(&cert(1)).is_ok());
        assert!(
            dialing.admitted(&cert(2)).is_err(),
            "another key than the one dialed"
        );
        let introduced = admit(&members, only(3));
        assert!(
            introduced.admitted(&cert(3)).is_ok(),
            "a key no member holds"
        );
        let door = admit(&members, Takes::Known);
        assert!(door.admitted(&cert(1)).is_ok());
        assert!(door.admitted(&cert(4)).is_err(), "a stranger at the door");
        let answering = admit(&members, Takes::Any);
        assert!(answering.admitted(&cert(4)).is_ok());
        let keyless = CertificateDer::from(vec![1, 2, 3]);
        assert!(answering.admitted(&keyless).is_err(), "no node key in it");
    }

    #[test]
    fn an_endpoint_bound_to_every_address_names_the_one_its_packets_leave_from() {
        runtime::Runner::default().start(|_| async move {
            let udp = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
            let identity = PrivateKey::from_seed(1);
            let quic = Quic::bind(udp, &identity, Arc::new(Members::default())).unwrap();
            let port = quic.local().unwrap().port();
            let toward = SocketAddr::from(([127, 0, 0, 1], 9));
            let leaves = SocketAddr::from(([127, 0, 0, 1], port));
            assert_eq!(quic.inside(toward), Some(leaves));
        });
    }

    /// A computer that holds these addresses, the first of which its packets leave from.
    struct Holding(Vec<IpAddr>);

    impl Routes for Holding {
        fn leaves(&self, _: IpAddr, toward: SocketAddr) -> Option<IpAddr> {
            self.0.first().copied().filter(|_| toward.is_ipv4())
        }

        fn holds(&self, ip: IpAddr) -> bool {
            self.0.contains(&ip)
        }

        fn held(&self) -> Vec<IpAddr> {
            self.0.clone()
        }

        fn moves(&self) -> routes::Moves {
            Box::pin(futures::stream::pending())
        }
    }

    #[test]
    fn a_device_beside_this_computer_finds_it_at_each_private_address_it_holds_and_at_no_other() {
        runtime::Runner::default().start(|_| async move {
            let on = |bound: &str, held: &[&str]| {
                let udp = std::net::UdpSocket::bind(bound).unwrap();
                let socket = quinn::default_runtime().unwrap().wrap_udp_socket(udp);
                let held = held.iter().map(|ip| ip.parse().unwrap()).collect();
                let udp = Udp::Abstract(socket.unwrap(), Arc::new(Holding(held)));
                let identity = PrivateKey::from_seed(1);
                let quic = Quic::bind(udp, &identity, Arc::new(Members::default())).unwrap();
                let port = quic.local().unwrap().port();
                let networks = quic.on_its_networks().into_iter();
                networks
                    .map(|at| {
                        assert_eq!(at.port(), port);
                        at.ip().to_string()
                    })
                    .collect::<Vec<_>>()
            };
            let at_home = [
                "192.168.75.90",
                "127.0.0.1",
                "169.254.3.4",
                "192.168.75.90",
                "100.92.85.92",
            ];
            assert_eq!(on("0.0.0.0:0", &at_home), ["192.168.75.90", "100.92.85.92"]);
            assert_eq!(on("127.0.0.1:0", &at_home), ["192.168.75.90"]);
            let rented = ["203.0.113.7", "10.0.0.5"];
            assert_eq!(on("0.0.0.0:0", &rented), ["10.0.0.5"]);
            assert!(on("0.0.0.0:0", &[]).is_empty());
        });
    }

    #[test]
    fn a_node_key_certificate_names_its_key() {
        let identity = PrivateKey::from_seed(7);
        let certified = certified(&identity).unwrap();
        assert_eq!(key_of(&certified.cert), Some(identity.public_key()));
    }
}
