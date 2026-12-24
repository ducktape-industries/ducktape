//! halo over QUIC. Each node presents a self-signed certificate made from its ed25519 node key and
//! offers `ducktape-halo/<chain id>`, then the bare `ducktape-halo` for one release; a coordinator,
//! which serves every network, and its dialers offer `ducktape-coordinator` alone. A server takes
//! any key's certificate; a dialer takes only the seated key it meant to reach.

use std::fmt;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use commonware_codec::{Copying, DecodeExt as _, Encode as _};
use commonware_cryptography::ed25519::{PrivateKey, PublicKey};
use connections::Held;
use futures::future::Either;
use quinn::crypto::rustls::{NoInitialCipherSuite, QuicClientConfig, QuicServerConfig};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, WebPkiSupportedAlgorithms};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{DigitallySignedStruct, DistinguishedName, SignatureScheme};

use crate::members::Members;

pub const ALPN: &[u8] = b"ducktape-halo";
pub const COORDINATING: &[u8] = b"ducktape-coordinator";

pub fn alpn(chain: &str) -> Vec<u8> {
    [ALPN, b"/", chain.as_bytes()].concat()
}

fn offered(chain: &str) -> Vec<Vec<u8>> {
    vec![alpn(chain), ALPN.to_vec()]
}
const NAME: &str = "ducktape-halo";
pub const IDLE: Duration = Duration::from_secs(30);
const KEEP_ALIVE: Duration = Duration::from_secs(10);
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
    #[error("halo bound no udp of the peer's family")]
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

impl Error {
    pub fn unreached(&self) -> bool {
        matches!(
            self,
            Error::Connection(quinn::ConnectionError::TimedOut | quinn::ConnectionError::Reset)
                | Error::Io(_)
                | Error::Relay(_)
        )
    }
}

pub enum Udp {
    Bound(std::net::UdpSocket),
    Abstract(Arc<dyn quinn::AsyncUdpSocket>),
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

struct Admit {
    members: Arc<Members>,
    expected: Option<PublicKey>,
    algorithms: WebPkiSupportedAlgorithms,
}

impl fmt::Debug for Admit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Admit")
            .field("expected", &self.expected)
            .finish()
    }
}

impl Admit {
    fn admitted(&self, cert: &CertificateDer<'_>) -> Result<(), rustls::Error> {
        let Some(key) = key_of(cert) else {
            return Err(rustls::Error::General(
                "the certificate holds no node key".into(),
            ));
        };
        let Some(expected) = &self.expected else {
            return Ok(());
        };
        let reached = *expected == key && self.members.dialable(&key);
        if !reached {
            return Err(rustls::Error::General(
                "the node key is not the seated member dialed".into(),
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
    server.transport_config(transport(idle, keep_alive));
    Ok(server)
}

fn transport(idle: Duration, keep_alive: Duration) -> Arc<quinn::TransportConfig> {
    let mut transport = quinn::TransportConfig::default();
    let idle = quinn::IdleTimeout::try_from(idle).expect("the idle limit fits quinn's");
    transport.max_idle_timeout(Some(idle));
    transport.keep_alive_interval(Some(keep_alive));
    transport.max_concurrent_bidi_streams(STREAMS_A_LINK_STARTS_WITH.into());
    transport.stream_receive_window(STREAM_WINDOW.into());
    transport.receive_window(STREAM_WINDOW.into());
    transport.send_window(STREAM_WINDOW.into());
    Arc::new(transport)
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
    connection.close(0u32.into(), b"no room");
}

fn server(
    certified: &Certified,
    members: &Arc<Members>,
    alpns: &[Vec<u8>],
) -> Result<quinn::ServerConfig, Error> {
    let admit = Admit {
        members: members.clone(),
        expected: None,
        algorithms: provider().signature_verification_algorithms,
    };
    let mut crypto = rustls::ServerConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_client_cert_verifier(Arc::new(admit))
        .with_single_cert(
            vec![certified.cert.clone()],
            PrivateKeyDer::Pkcs8(certified.key.clone_key()),
        )?;
    crypto.alpn_protocols = alpns.to_vec();
    let crypto = QuicServerConfig::try_from(crypto)?;
    let mut server = quinn::ServerConfig::with_crypto(Arc::new(crypto));
    server.transport_config(transport(IDLE, KEEP_ALIVE));
    Ok(server)
}

pub struct Quic {
    endpoint: quinn::Endpoint,
    certified: Arc<Certified>,
    members: Arc<Members>,
    alpns: Vec<Vec<u8>>,
}

impl Quic {
    pub fn bind(
        udp: impl Into<Udp>,
        identity: &PrivateKey,
        members: Arc<Members>,
        chain: &str,
    ) -> Result<Quic, Error> {
        let certified = Arc::new(certified(identity)?);
        let alpns = offered(chain);
        let server = server(&certified, &members, &alpns)?;
        Quic::on(udp.into(), certified, members, alpns, server)
    }

    pub fn coordinating(
        udp: impl Into<Udp>,
        identity: &PrivateKey,
        members: Arc<Members>,
    ) -> Result<Quic, Error> {
        let certified = Arc::new(certified(identity)?);
        let alpns = vec![COORDINATING.to_vec()];
        let mut server = server(&certified, &members, &alpns)?;
        server.migration(false);
        Quic::on(udp.into(), certified, members, alpns, server)
    }

    fn on(
        udp: Udp,
        certified: Arc<Certified>,
        members: Arc<Members>,
        alpns: Vec<Vec<u8>>,
        server: quinn::ServerConfig,
    ) -> Result<Quic, Error> {
        let runtime = quinn::default_runtime()
            .ok_or_else(|| std::io::Error::other("halo runs QUIC on no async runtime"))?;
        let socket = match udp {
            Udp::Bound(socket) => runtime.wrap_udp_socket(socket)?,
            Udp::Abstract(socket) => socket,
        };
        let endpoint = quinn::Endpoint::new_with_abstract_socket(
            quinn::EndpointConfig::default(),
            Some(server),
            socket,
            runtime,
        )?;
        Ok(Quic {
            endpoint,
            certified,
            members,
            alpns,
        })
    }

    pub(crate) fn beside(&self, socket: Arc<dyn quinn::AsyncUdpSocket>) -> Result<Quic, Error> {
        Quic::on(
            Udp::Abstract(socket),
            self.certified.clone(),
            self.members.clone(),
            self.alpns.clone(),
            server(&self.certified, &self.members, &self.alpns)?,
        )
    }

    pub fn endpoint(&self) -> &quinn::Endpoint {
        &self.endpoint
    }

    pub fn local(&self) -> std::io::Result<SocketAddr> {
        self.endpoint.local_addr()
    }

    pub fn inside(&self, toward: SocketAddr) -> Option<SocketAddr> {
        let local = self.local().ok()?;
        let routed = std::net::UdpSocket::bind(SocketAddr::new(local.ip(), 0))
            .and_then(|route| route.connect(toward).map(|()| route))
            .and_then(|route| route.local_addr())
            .ok()?;
        Some(SocketAddr::new(routed.ip().to_canonical(), local.port()))
    }

    pub fn reaches(&self, at: &SocketAddr) -> bool {
        self.local()
            .is_ok_and(|local| local.is_ipv4() == at.is_ipv4())
    }

    pub async fn dial(&self, peer: &PublicKey, at: SocketAddr) -> Result<quinn::Connection, Error> {
        self.connect(Some(peer.clone()), at).await
    }

    pub async fn introduce(&self, at: SocketAddr) -> Result<PublicKey, Error> {
        let connection = self.connect(None, at).await?;
        let key = peer_of(&connection);
        connection.close(0u32.into(), b"introduced");
        key.ok_or(Error::Unkeyed)
    }

    async fn connect(
        &self,
        expected: Option<PublicKey>,
        at: SocketAddr,
    ) -> Result<quinn::Connection, Error> {
        if !self.reaches(&at) {
            return Err(Error::OtherFamily);
        }
        let alpns = match &expected {
            Some(key) if self.members.coordinating(key) => vec![COORDINATING.to_vec()],
            _ => self.alpns.clone(),
        };
        let admit = Admit {
            members: self.members.clone(),
            expected,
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
        crypto.alpn_protocols = alpns;
        let crypto = QuicClientConfig::try_from(crypto)?;
        let mut client = quinn::ClientConfig::new(Arc::new(crypto));
        client.transport_config(transport(IDLE, KEEP_ALIVE));
        let connecting = self.endpoint.connect_with(client, at, NAME)?;
        Ok(connecting.await?)
    }
}

#[cfg(test)]
mod tests {
    use commonware_cryptography::Signer as _;
    use commonware_runtime::{Runner as _, tokio as runtime};

    use super::*;

    fn admit(members: &Arc<Members>, expected: Option<u64>) -> Admit {
        Admit {
            members: members.clone(),
            expected: expected.map(|seed| PrivateKey::from_seed(seed).public_key()),
            algorithms: provider().signature_verification_algorithms,
        }
    }

    fn cert(seed: u64) -> CertificateDer<'static> {
        certified(&PrivateKey::from_seed(seed)).unwrap().cert
    }

    #[test]
    fn a_dial_admits_only_the_seated_key_it_dialed_and_an_answer_any_node_key() {
        let members = Arc::new(Members::default());
        members.seat([crate::members::Seat {
            key: PrivateKey::from_seed(1).public_key(),
            halo: None,
            https: None,
            validator: true,
        }]);
        let dialing = admit(&members, Some(1));
        assert!(dialing.admitted(&cert(1)).is_ok());
        assert!(
            dialing.admitted(&cert(2)).is_err(),
            "another key than the one dialed"
        );
        let unseated = admit(&members, Some(3));
        assert!(
            unseated.admitted(&cert(3)).is_err(),
            "a key no member holds"
        );
        let answering = admit(&members, None);
        assert!(answering.admitted(&cert(4)).is_ok());
        let keyless = CertificateDer::from(vec![1, 2, 3]);
        assert!(answering.admitted(&keyless).is_err(), "no node key in it");
    }

    #[test]
    fn an_endpoint_bound_to_every_address_names_the_one_its_packets_leave_from() {
        runtime::Runner::default().start(|_| async move {
            let udp = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
            let identity = PrivateKey::from_seed(1);
            let quic = Quic::bind(udp, &identity, Arc::new(Members::default()), "test").unwrap();
            let port = quic.local().unwrap().port();
            let toward = SocketAddr::from(([127, 0, 0, 1], 9));
            let leaves = SocketAddr::from(([127, 0, 0, 1], port));
            assert_eq!(quic.inside(toward), Some(leaves));
        });
    }

    #[test]
    fn a_node_key_certificate_names_its_key() {
        let identity = PrivateKey::from_seed(7);
        let certified = certified(&identity).unwrap();
        assert_eq!(key_of(&certified.cert), Some(identity.public_key()));
    }

    #[test]
    fn a_dial_is_unreached_unless_the_member_itself_answered() {
        let gateway = Error::Io(std::io::Error::other("HTTP error: 502 Bad Gateway"));
        assert!(gateway.unreached(), "a gateway answering for the member");
        let ended = Error::Relay(crate::relay::Ended::Closed {
            code: Some(1006),
            reason: String::new(),
        });
        assert!(ended.unreached(), "a relay pipe that ended first");
        let silent = Error::Connection(quinn::ConnectionError::TimedOut);
        assert!(silent.unreached(), "no answer at all");
        let restarted = Error::Connection(quinn::ConnectionError::Reset);
        assert!(restarted.unreached(), "an address holding no connection");
        let closed = Error::Connection(quinn::ConnectionError::ApplicationClosed(
            quinn::ApplicationClose {
                error_code: 0u32.into(),
                reason: bytes::Bytes::new(),
            },
        ));
        assert!(!closed.unreached(), "the member closed the dial itself");
        assert!(!Error::Unkeyed.unreached(), "the member answered keyless");
        assert!(!Error::OtherFamily.unreached(), "a local fault");
    }

    #[test]
    fn a_node_offers_its_chain_first_and_the_bare_alpn_for_one_release() {
        let offered = offered("duckpond");
        assert_eq!(
            offered,
            vec![b"ducktape-halo/duckpond".to_vec(), ALPN.to_vec()]
        );
    }
}
