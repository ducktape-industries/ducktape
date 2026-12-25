use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use super::*;

async fn bridged(scheme: &str) -> (Bridges, TcpListener, SocketAddr) {
    let member = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let port = member.local_addr().unwrap().port();
    let endpoint: Endpoint = format!("{scheme}://127.0.0.1:{port}").parse().unwrap();
    let unlinked: OverHalo = Arc::new(|_| futures::future::pending().boxed());
    let mut bridges = Bridges::new(dialer().unwrap(), unlinked);
    let local = bridges.local(&Meeting::At(endpoint)).unwrap();
    (bridges, member, local)
}

#[tokio::test(start_paused = true)]
async fn a_dial_the_member_never_answers_ends_when_the_mesh_closes_its_side() {
    let (_bridges, member, local) = bridged("tls").await;
    let started = tokio::time::Instant::now();
    let mesh = TcpStream::connect(local).await.unwrap();
    let (mut dialed, _) = member.accept().await.unwrap();
    drop(mesh);
    let mut hello = Vec::new();
    let _ = dialed.read_to_end(&mut hello).await;
    assert_eq!(started.elapsed(), Duration::ZERO);
}

#[tokio::test]
async fn what_the_mesh_sends_while_the_dial_opens_reaches_the_member() {
    let (_bridges, member, local) = bridged("tls").await;
    let mut mesh = TcpStream::connect(local).await.unwrap();
    mesh.write_all(b"hello").await.unwrap();
    let (dialed, _) = member.accept().await.unwrap();
    let mut opened = acceptor().unwrap().accept(dialed).await.unwrap();
    let mut early = [0u8; 5];
    opened.read_exact(&mut early).await.unwrap();
    assert_eq!(&early, b"hello");
}

#[tokio::test]
#[allow(clippy::result_large_err)]
async fn a_member_that_names_no_address_is_met_over_halo_at_its_mesh_route() {
    use commonware_cryptography::Signer as _;
    let member = commonware_cryptography::ed25519::PrivateKey::from_seed(1).public_key();
    let (opened, mut opening) = tokio::sync::mpsc::unbounded_channel();
    let halo: OverHalo = Arc::new(move |to| {
        let (near, far) = tokio::io::duplex(CHUNK);
        opened.send((to, far)).unwrap();
        futures::future::ready(Ok(Box::pin(near) as Carried)).boxed()
    });
    let mut bridges = Bridges::new(dialer().unwrap(), halo);
    let local = bridges.local(&Meeting::OverHalo(member.clone())).unwrap();
    let mut mesh = TcpStream::connect(local).await.unwrap();
    mesh.write_all(b"hello").await.unwrap();
    let (to, far) = opening.recv().await.unwrap();
    assert_eq!(to, member);
    let mut asked = None;
    let mut socket = tokio_tungstenite::accept_hdr_async(
        far,
        |request: &tungstenite::handshake::server::Request, response| {
            asked = Some(request.uri().path().to_owned());
            Ok(response)
        },
    )
    .await
    .unwrap();
    assert_eq!(asked.as_deref(), Some(route::P2P));
    let heard = socket.next().await.unwrap().unwrap();
    assert_eq!(heard, tungstenite::Message::Binary(b"hello".to_vec()));
    let back = tungstenite::Message::Binary(b"there".to_vec());
    socket.send(back).await.unwrap();
    let mut answer = [0; 5];
    mesh.read_exact(&mut answer).await.unwrap();
    assert_eq!(&answer, b"there");
}
