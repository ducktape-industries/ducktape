// What only the relay's QUIC door does, over real QUIC: its handshake, datagrams as datagrams, why a
// connection is closed, and a stream for each group, whose FIN completes it and whose reset cuts it, so
// groups of one track arrive side by side, where a websocket is written only the newest.

use live_wire::ALPN;
use tokio::io::AsyncWriteExt as _;

use super::*;

fn node_with_a_door(context: Context, seed: u64, ledger: Arc<Ledger>) -> Node {
    let socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let door = crate::live::door(&PrivateKey::from_seed(seed), socket).unwrap();
    node_with(Some(door), turns(4), GENESIS, context, seed, ledger)
}

/// A client as the app is one: no certificate, the node key it means to reach pinned.
fn pinned(node: &PublicKey) -> quinn::ClientConfig {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut crypto = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Pinned {
            node: node.clone(),
            algorithms: provider.signature_verification_algorithms,
        }))
        .with_no_client_auth();
    crypto.alpn_protocols = vec![ALPN.to_vec()];
    let crypto = quinn::crypto::rustls::QuicClientConfig::try_from(crypto).unwrap();
    quinn::ClientConfig::new(Arc::new(crypto))
}

#[derive(Debug)]
struct Pinned {
    node: PublicKey,
    algorithms: rustls::crypto::WebPkiSupportedAlgorithms,
}

impl rustls::client::danger::ServerCertVerifier for Pinned {
    fn verify_server_cert(
        &self,
        cert: &rustls::pki_types::CertificateDer<'_>,
        _: &[rustls::pki_types::CertificateDer<'_>],
        _: &rustls::pki_types::ServerName<'_>,
        _: &[u8],
        _: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        let meant = halo::quic::key_of(cert).is_some_and(|key| key == self.node);
        if !meant {
            return Err(rustls::Error::General("not the node dialed".into()));
        }
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &rustls::pki_types::CertificateDer<'_>,
        _: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Err(rustls::Error::General("tls 1.3 only".into()))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        signed: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, signed, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        vec![rustls::SignatureScheme::ED25519]
    }
}

struct Dialed {
    connection: quinn::Connection,
    sends: quinn::SendStream,
    hears: quinn::RecvStream,
    _endpoint: quinn::Endpoint,
}

impl Dialed {
    async fn dial(node: &Node) -> Dialed {
        let port = node.relay.port().unwrap();
        let door = std::net::SocketAddr::from(([127, 0, 0, 1], port));
        let endpoint = quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
        let connecting = endpoint.connect_with(pinned(&node.key), door, "ducktape-live");
        let connection = connecting.unwrap().await.unwrap();
        let (sends, hears) = connection.open_bi().await.unwrap();
        Dialed {
            connection,
            sends,
            hears,
            _endpoint: endpoint,
        }
    }

    async fn open(node: &Node, key: &PrivateKey) -> (Dialed, Welcome) {
        let mut client = Dialed::dial(node).await;
        client.send(hello(key)).await;
        let Control::Challenge(Challenge { nonce }) = client.recv().await else {
            panic!("the node challenges the hello");
        };
        client
            .send(proof(GENESIS, &node.key, nonce, key, key))
            .await;
        let Control::Welcome(welcome) = client.recv().await else {
            panic!("a seated key is welcomed");
        };
        (client, welcome)
    }

    async fn send(&mut self, control: Control) {
        write_object(&mut self.sends, &abi::encode(&control)).await;
    }

    async fn recv(&mut self) -> Control {
        abi::decode(&read_object(&mut self.hears).await).unwrap()
    }

    async fn publish(&mut self, request: u64, track: Track, mode: Mode) -> u32 {
        let priority = 128;
        self.send(Control::Publish {
            request,
            track,
            mode,
            priority,
        })
        .await;
        match self.recv().await {
            Control::Published { alias, .. } => alias,
            other => panic!("published: {other:?}"),
        }
    }

    async fn subscribe(&mut self, request: u64, track: Track) {
        let from = Start::Next;
        self.send(Control::Subscribe {
            request,
            track,
            from,
        })
        .await;
        let answer = self.recv().await;
        assert!(matches!(answer, Control::Subscribed { .. }), "{answer:?}");
    }

    async fn group_open(&mut self, alias: u32, group: u64, objects: &[&[u8]]) -> quinn::SendStream {
        let mut stream = self.connection.open_uni().await.unwrap();
        let header = abi::encode(&GroupHeader { alias, group });
        stream.write_all(&header).await.unwrap();
        for object in objects {
            write_object(&mut stream, object).await;
        }
        stream
    }

    async fn arriving(&mut self) -> (GroupHeader, quinn::RecvStream) {
        let mut stream = self.connection.accept_uni().await.unwrap();
        let mut header = [0u8; GroupHeader::LEN];
        stream.read_exact(&mut header).await.unwrap();
        (abi::decode(&header).unwrap(), stream)
    }
}

async fn read_object(stream: &mut quinn::RecvStream) -> Vec<u8> {
    let len = stream.read_u32_le().await.unwrap();
    let mut object = vec![0u8; len as usize];
    stream.read_exact(&mut object).await.unwrap();
    object
}

async fn is_finished(stream: &mut quinn::RecvStream) -> bool {
    match stream.read_u32_le().await {
        Ok(len) => panic!("an end, not another object of {len} bytes"),
        Err(error) => error.kind() == std::io::ErrorKind::UnexpectedEof,
    }
}

async fn write_object(stream: &mut quinn::SendStream, object: &[u8]) {
    stream.write_u32_le(object.len() as u32).await.unwrap();
    stream.write_all(object).await.unwrap();
}

#[test]
fn a_post_quantum_key_is_welcomed_over_quic_and_over_the_websocket() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let signer = mldsa::SigningKey::from_seed(&[5; mldsa::SEED_LEN]);
        let key = signer.public_key();
        ledger.accounts.lock().unwrap().insert(key.clone(), 44);
        let node = node_with_a_door(context, 1, ledger);
        let hello = Control::Hello(Hello {
            chain: GENESIS,
            scheme: Scheme::MlDsa65,
            key: key.clone(),
        });
        let proof_of = |nonce: [u8; 32]| {
            let preimage = proof_preimage(&GENESIS, node.key.as_ref(), &nonce, &key);
            Control::Proof(Proof {
                signature: signer.sign(NAMESPACE, &preimage),
            })
        };

        let mut quic = Dialed::dial(&node).await;
        quic.send(hello.clone()).await;
        let Control::Challenge(Challenge { nonce }) = quic.recv().await else {
            panic!("the node challenges the hello");
        };
        quic.send(proof_of(nonce)).await;
        assert_eq!(
            quic.recv().await,
            Control::Welcome(Welcome {
                account: 44,
                datagrams: true
            })
        );

        let mut ws = Client::dial(&node).await;
        ws.send(hello).await;
        let Control::Challenge(Challenge { nonce }) = ws.recv().await else {
            panic!("the node challenges the hello");
        };
        ws.send(proof_of(nonce)).await;
        assert_eq!(
            ws.recv().await,
            Control::Welcome(Welcome {
                account: 44,
                datagrams: false
            })
        );
    });
}

#[test]
fn a_session_runs_over_the_quic_door_with_a_stream_for_each_group_and_datagrams() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let alice = seated(&ledger, 11, 42);
        let bob = seated(&ledger, 12, 43);
        ledger.grant("room", None, Grant::all());
        let node = node_with_a_door(context, 1, ledger);
        let (mut alice, welcome) = Dialed::open(&node, &alice).await;
        let (mut bob, _) = Dialed::open(&node, &bob).await;
        assert!(welcome.datagrams);
        let (doc, cursor) = (track("room", "doc"), track("room", "cursor"));
        let alias = alice.publish(1, doc.clone(), Mode::Stream).await;
        bob.subscribe(1, doc).await;
        alice.recv().await;

        let mut newer = alice.group_open(alias, 2, &[b"newer"]).await;
        let (header, mut cut) = bob.arriving().await;
        assert_eq!(header, GroupHeader { alias, group: 2 });
        assert_eq!(read_object(&mut cut).await, b"newer");

        let mut older = alice.group_open(alias, 1, &[b"older", b"whole"]).await;
        older.finish().unwrap();
        let (header, mut whole) = bob.arriving().await;
        assert_eq!(header, GroupHeader { alias, group: 1 });
        assert_eq!(read_object(&mut whole).await, b"older");
        assert_eq!(read_object(&mut whole).await, b"whole");
        assert!(is_finished(&mut whole).await);

        let mut newest = alice.group_open(alias, 3, &[b"newest"]).await;
        let (header, mut goes_on) = bob.arriving().await;
        assert_eq!(header, GroupHeader { alias, group: 3 });
        assert_eq!(read_object(&mut goes_on).await, b"newest");
        newer.reset(0u32.into()).unwrap();
        assert!(!is_finished(&mut cut).await);
        newest.finish().unwrap();
        assert!(is_finished(&mut goes_on).await);

        let alias = alice.publish(2, cursor.clone(), Mode::Datagram).await;
        bob.subscribe(2, cursor).await;
        alice.recv().await;
        let header = DatagramHeader {
            alias,
            group: 1,
            object: 1,
        };
        let sent = [abi::encode(&header), b"here".to_vec()].concat();
        alice.connection.send_datagram(sent.clone().into()).unwrap();
        assert_eq!(bob.connection.read_datagram().await.unwrap(), sent);

        node.shutdown.send_replace(true);
        assert_eq!(bob.recv().await, GOAWAY);
        assert_eq!(
            bob.connection.closed().await,
            quinn::ConnectionError::ApplicationClosed(quinn::ApplicationClose {
                error_code: 0u32.into(),
                reason: "node_closing".into(),
            })
        );
    });
}

#[test]
fn a_group_stream_is_cut_short_inside_a_length_prefix_and_stopped_at_an_object_over_its_cap() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let alice = seated(&ledger, 11, 42);
        let bob = seated(&ledger, 12, 43);
        ledger.grant("room", None, Grant::all());
        let node = node_with_a_door(context, 1, ledger);
        let (mut alice, _) = Dialed::open(&node, &alice).await;
        let (mut bob, _) = Dialed::open(&node, &bob).await;
        let doc = track("room", "doc");
        let alias = alice.publish(1, doc.clone(), Mode::Stream).await;
        bob.subscribe(1, doc).await;
        alice.recv().await;

        let mut open = alice.group_open(alias, 1, &[b"whole"]).await;
        let (_, mut stream) = bob.arriving().await;
        assert_eq!(read_object(&mut stream).await, b"whole");
        // Two of a prefix's four bytes, then FIN: the next object was cut, not the group done.
        open.write_all(&[9, 0]).await.unwrap();
        open.finish().unwrap();
        assert!(!is_finished(&mut stream).await);

        let mut over = alice.group_open(alias, 2, &[]).await;
        over.write_u32_le(MAX_STREAM_OBJECT as u32 + 1)
            .await
            .unwrap();
        assert_eq!(over.stopped().await.unwrap(), Some(0u32.into()));
        assert_eq!(
            alice.recv().await,
            Control::Refused {
                request: 1,
                code: Code::TooLarge
            }
        );
    });
}
