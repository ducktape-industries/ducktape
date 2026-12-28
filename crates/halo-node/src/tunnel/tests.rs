use std::os::unix::fs::PermissionsExt as _;

use axum::Router;
use axum::extract::ws::{Message, WebSocketUpgrade};
use axum::response::IntoResponse;
use axum::routing::get;
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::PrivateKey;
use futures::StreamExt as _;
use halo::Path as LinkPath;
use std::sync::atomic::{AtomicU32, Ordering};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::tungstenite;

use super::*;
use crate::mesh::way_in::{Passing, WayIn, Why};

fn socket_path(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("halo-tunnel-{}-{name}.sock", std::process::id()))
}

async fn pushed(upgrade: WebSocketUpgrade) -> impl IntoResponse {
    upgrade.on_upgrade(|mut socket| async move {
        let _ = socket.send(Message::Binary(vec![7u8].into())).await;
    })
}

fn member(seed: u64) -> PublicKey {
    PrivateKey::from_seed(seed).public_key()
}

fn way(member: &PublicKey, since_ms: u64) -> Way {
    Way {
        member: member.clone(),
        since_ms,
        ended: 0,
    }
}

fn through(member: &PublicKey, since_ms: u64) -> WayIn {
    WayIn::Through(Box::new(way(member, since_ms)))
}

fn linked_since(key: &PublicKey, since_ms: u64) -> Linked {
    Linked {
        key: key.clone(),
        member: true,
        path: LinkPath::Relayed,
        since_ms,
        ended: 0,
    }
}

fn passing(way_in: watch::Receiver<WayIn>) -> (Passing, mpsc::UnboundedReceiver<WayIn>) {
    let (refused, refusals) = mpsc::unbounded_channel();
    (Passing::to(way_in, refused), refusals)
}

async fn found_the_same_each_time(
    mut refusals: mpsc::UnboundedReceiver<WayIn>,
    choosing: watch::Sender<WayIn>,
) -> Vec<WayIn> {
    let mut refused_at = Vec::new();
    while let Some(at) = refusals.recv().await {
        choosing.send_replace(WayIn::Asking);
        choosing.send_replace(at.clone());
        refused_at.push(at);
    }
    refused_at
}

#[test]
fn a_tunnel_socket_replaces_a_stale_one_and_only_its_owner_may_use_it() {
    let path = socket_path("bind");
    std::fs::write(&path, b"left by an earlier run").unwrap();
    let tunnel = Tunnel::bind(&path, Class::Member).unwrap();
    let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    drop(tunnel);
    let _ = std::fs::remove_file(&path);
}

#[tokio::test]
async fn a_socket_deeper_than_an_address_holds_is_bound_where_it_was_asked_and_dialed() {
    let root = tempfile::tempdir().unwrap();
    let deep = root.path().join("d".repeat(120));
    std::fs::create_dir(&deep).unwrap();
    for name in ["one.sock", "other.sock"] {
        let path = deep.join(name);
        std::fs::write(&path, b"left by an earlier run").unwrap();
        let tunnel = Tunnel::bind(&path, Class::Member).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let dialed = UnixStream::connect(tunnel.path());
        assert!(dialed.await.is_ok());
        let beside = tunnel.path().with_file_name("beside.sock");
        assert!(std::os::unix::net::SocketAddr::from_pathname(beside).is_ok());
    }
}

#[tokio::test]
async fn a_client_over_a_unix_socket_reaches_its_node_by_http_and_by_websocket() {
    let path = socket_path("client");
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).unwrap();
    let app = Router::new()
        .route("/v1/answer", get(|| async { "over unix" }))
        .route("/v1/pushed", get(pushed));
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let client = Client::over_unix(path.clone()).unwrap();
    let answer = client
        .http()
        .unwrap()
        .get(format!("{}/v1/answer", client.base()))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(answer, "over unix");
    let url = format!("{}/v1/pushed", client.base().replacen("http", "ws", 1));
    let mut socket = client.websocket(url, None, None).await.unwrap();
    let pushed = socket.next().await.unwrap().unwrap();
    assert_eq!(pushed, tungstenite::Message::Binary(vec![7u8]));
    let _ = std::fs::remove_file(&path);
}

#[test]
fn the_ways_are_the_dialed_members_that_hold_a_link_in_dial_order() {
    let [first, unlinked, last] = [1, 2, 3].map(member);
    let connected = [linked_since(&last, 7), linked_since(&first, 5)];
    let dialing = [first.clone(), unlinked, last.clone()];
    assert_eq!(
        ways(&dialing, &connected),
        vec![way(&first, 5), way(&last, 7)]
    );
    assert_eq!(ways(&dialing, &[]), Vec::new());
}

#[tokio::test]
async fn a_held_connection_dials_no_member_before_there_is_one_to_go_through() {
    let (mut asker, local) = UnixStream::pair().unwrap();
    let member = member(1);
    let (choosing, way_in) = watch::channel(WayIn::Away(Why::Unlinked));
    let (passing, mut refusals) = passing(way_in);
    let (mut near, far) = tokio::io::duplex(64);
    let far = Arc::new(std::sync::Mutex::new(Some(far)));
    let opened = Arc::new(std::sync::Mutex::new(Vec::new()));
    let open = {
        let opened = opened.clone();
        move |to: PublicKey| {
            let (far, opened) = (far.clone(), opened.clone());
            async move {
                opened.lock().unwrap().push(to);
                Ok::<_, halo::transport::Error>(far.lock().unwrap().take().unwrap())
            }
        }
    };
    let mut held = Box::pin(piped(local, open, passing));
    for no_way_in in [WayIn::Asking, WayIn::Away(Why::Behind)] {
        assert!(futures::poll!(&mut held).is_pending());
        choosing.send_replace(no_way_in);
    }
    assert!(futures::poll!(&mut held).is_pending());
    assert!(opened.lock().unwrap().is_empty());
    assert!(
        refusals.try_recv().is_err(),
        "a member behind refuses no connection"
    );
    choosing.send_replace(through(&member, 1));
    tokio::spawn(held);
    asker.write_all(b"heads").await.unwrap();
    let mut heard = [0u8; 5];
    near.read_exact(&mut heard).await.unwrap();
    assert_eq!(&heard, b"heads");
    assert_eq!(*opened.lock().unwrap(), vec![member]);
}

#[tokio::test]
async fn a_way_that_fails_is_tried_again_once_its_member_links_anew() {
    let (mut asker, local) = UnixStream::pair().unwrap();
    let member = member(1);
    let (choosing, way_in) = watch::channel(through(&member, 1));
    let (passing, _refusals) = passing(way_in);
    let (mut near, far) = tokio::io::duplex(64);
    let far = Arc::new(std::sync::Mutex::new(Some(far)));
    let opens = Arc::new(AtomicU32::new(0));
    let (tried, mut first_tried) = watch::channel(false);
    let open = {
        let (far, opens, tried) = (far.clone(), opens.clone(), Arc::new(tried));
        move |to: PublicKey| {
            let (far, opens, tried) = (far.clone(), opens.clone(), tried.clone());
            async move {
                let first = opens.fetch_add(1, Ordering::SeqCst) == 0;
                if first {
                    tried.send_replace(true);
                    return Err(halo::transport::Error::Unreachable(to));
                }
                Ok(far.lock().unwrap().take().unwrap())
            }
        }
    };
    tokio::spawn(piped(local, open, passing));
    first_tried.wait_for(|tried| *tried).await.unwrap();
    choosing.send_replace(through(&member, 2));
    asker.write_all(b"ping").await.unwrap();
    let mut heard = [0u8; 4];
    near.read_exact(&mut heard).await.unwrap();
    assert_eq!(&heard, b"ping");
    assert_eq!(opens.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_connection_refused_where_its_link_stays_has_the_members_asked_again_once_and_then_closes()
 {
    let refused: [fn(PublicKey) -> halo::transport::Error; 2] = [
        |member| halo::transport::Error::Refused {
            member,
            reason: halo::Refusal::Unbound,
        },
        |_| halo::transport::Error::Io(std::io::ErrorKind::UnexpectedEof.into()),
    ];
    for why in refused {
        let (mut asker, local) = UnixStream::pair().unwrap();
        let at = through(&member(1), 1);
        let (choosing, way_in) = watch::channel(at.clone());
        let (passing, refusals) = passing(way_in);
        let opens = AtomicU32::new(0);
        let open = |to: PublicKey| {
            opens.fetch_add(1, Ordering::SeqCst);
            async move { Err::<tokio::io::DuplexStream, _>(why(to)) }
        };
        let asked_again = found_the_same_each_time(refusals, choosing);
        let ((), refused_at) = futures::join!(piped(local, open, passing), asked_again);
        assert_eq!(refused_at, vec![at]);
        assert_eq!(opens.load(Ordering::SeqCst), 2);
        let mut heard = Vec::new();
        assert_eq!(asker.read_to_end(&mut heard).await.unwrap(), 0);
    }
}

#[tokio::test]
async fn a_connection_that_finds_no_member_telling_its_heads_goes_through_one_that_does_when_asked_again()
 {
    let (mut asker, local) = UnixStream::pair().unwrap();
    let (choosing, way_in) = watch::channel(WayIn::Away(Why::Untold));
    let (passing, mut refusals) = passing(way_in);
    let (mut near, far) = tokio::io::duplex(64);
    let far = Arc::new(std::sync::Mutex::new(Some(far)));
    let open = move |_: PublicKey| {
        let far = far.clone();
        async move { Ok::<_, halo::transport::Error>(far.lock().unwrap().take().unwrap()) }
    };
    tokio::spawn(piped(local, open, passing));
    assert_eq!(refusals.recv().await, Some(WayIn::Away(Why::Untold)));
    choosing.send_replace(through(&member(1), 1));
    asker.write_all(b"asked").await.unwrap();
    let mut heard = [0u8; 5];
    near.read_exact(&mut heard).await.unwrap();
    assert_eq!(&heard, b"asked");
}

#[tokio::test]
async fn a_node_client_call_through_a_member_that_fails_its_stream_ends_failed() {
    let path = socket_path("failed");
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).unwrap();
    let (choosing, way_in) = watch::channel(through(&member(1), 1));
    let (passing, refusals) = passing(way_in);
    tokio::spawn(found_the_same_each_time(refusals, choosing));
    tokio::spawn(async move {
        while let Ok((local, _)) = listener.accept().await {
            let open = |_: PublicKey| async {
                Err::<tokio::io::DuplexStream, _>(halo::transport::Error::Io(
                    std::io::ErrorKind::ConnectionReset.into(),
                ))
            };
            tokio::spawn(piped(local, open, passing.clone()));
        }
    });
    let client = Client::over_unix(path.clone()).unwrap();
    let asked = client.status().await;
    assert!(
        matches!(asked, Err(node_client::Error::Http(_))),
        "the call ends failed once the tunnel closes its connection"
    );
    let _ = std::fs::remove_file(&path);
}
