use std::os::unix::fs::PermissionsExt as _;

use axum::Router;
use axum::extract::ws::{Message, WebSocketUpgrade};
use axum::response::IntoResponse;
use axum::routing::get;
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::PrivateKey;
use futures::{FutureExt as _, StreamExt as _};
use halo::Path as LinkPath;
use std::sync::atomic::{AtomicU32, Ordering};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio_tungstenite::tungstenite;

use super::*;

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
    }
}

fn linked_since(key: &PublicKey, since_ms: u64) -> Linked {
    Linked {
        key: key.clone(),
        member: true,
        path: LinkPath::Relayed,
        since_ms,
    }
}

fn through_ways(linked: watch::Receiver<Vec<Way>>) -> (Ways, watch::Receiver<Option<PublicKey>>) {
    let (passing, through) = watch::channel(None);
    let ways = Ways {
        linked,
        passing: Arc::new(passing),
    };
    (ways, through)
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
async fn a_held_connection_goes_through_the_member_that_links_and_never_dials_one_that_holds_none()
{
    let (mut asker, local) = UnixStream::pair().unwrap();
    let [unlinked, relinked] = [1, 2].map(member);
    let (linking, linked) = watch::channel(Vec::new());
    let (ways_through, through) = through_ways(linked);
    let (mut near, far) = tokio::io::duplex(64);
    let far = Arc::new(std::sync::Mutex::new(Some(far)));
    let opened = Arc::new(std::sync::Mutex::new(Vec::new()));
    let open = {
        let (far, opened, unlinked) = (far.clone(), opened.clone(), unlinked.clone());
        move |to: PublicKey| {
            let (far, opened, unlinked) = (far.clone(), opened.clone(), unlinked.clone());
            async move {
                opened.lock().unwrap().push(to.clone());
                if to == unlinked {
                    std::future::pending::<()>().await;
                }
                Ok::<_, halo::transport::Error>(far.lock().unwrap().take().unwrap())
            }
        }
    };
    tokio::spawn(piped(local, open, ways_through));
    let dialing = [unlinked, relinked.clone()];
    linking.send_replace(ways(&dialing, &[linked_since(&relinked, 1)]));
    asker.write_all(b"heads").await.unwrap();
    let mut heard = [0u8; 5];
    near.read_exact(&mut heard).await.unwrap();
    assert_eq!(&heard, b"heads");
    assert_eq!(*opened.lock().unwrap(), vec![relinked.clone()]);
    assert_eq!(*through.borrow(), Some(relinked));
}

#[tokio::test]
async fn a_way_that_fails_is_tried_again_once_its_member_links_anew() {
    let (mut asker, local) = UnixStream::pair().unwrap();
    let member = member(1);
    let (linking, linked) = watch::channel(vec![way(&member, 1)]);
    let (ways_through, through) = through_ways(linked);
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
    tokio::spawn(piped(local, open, ways_through));
    first_tried.wait_for(|tried| *tried).await.unwrap();
    assert_eq!(*through.borrow(), None);
    linking.send_replace(vec![way(&member, 2)]);
    asker.write_all(b"ping").await.unwrap();
    let mut heard = [0u8; 4];
    near.read_exact(&mut heard).await.unwrap();
    assert_eq!(&heard, b"ping");
    assert_eq!(opens.load(Ordering::SeqCst), 2);
    assert_eq!(*through.borrow(), Some(member));
}

#[tokio::test]
async fn a_member_that_refuses_the_stream_answers_and_the_connection_closes() {
    let (mut asker, local) = UnixStream::pair().unwrap();
    let member = member(1);
    let (_linking, linked) = watch::channel(vec![way(&member, 1)]);
    let (ways_through, through) = through_ways(linked);
    let refused = member.clone();
    let open = move |_: PublicKey| {
        let member = refused.clone();
        async move {
            Err::<tokio::io::DuplexStream, _>(halo::transport::Error::Refused {
                member,
                reason: halo::Refusal::Unbound,
            })
        }
    };
    piped(local, open, ways_through).await;
    let mut heard = Vec::new();
    assert_eq!(asker.read_to_end(&mut heard).await.unwrap(), 0);
    assert_eq!(*through.borrow(), None);
}

#[tokio::test]
async fn a_second_connection_through_the_same_member_tells_no_new_way_through() {
    let member = member(1);
    let (_linking, linked) = watch::channel(vec![way(&member, 1)]);
    let (ways_through, mut through) = through_ways(linked);
    let (_first_near, first_far) = tokio::io::duplex(64);
    let (mut second_near, second_far) = tokio::io::duplex(64);
    let fars = Arc::new(std::sync::Mutex::new(vec![second_far, first_far]));
    let open = move |_: PublicKey| {
        let fars = fars.clone();
        async move { Ok::<_, halo::transport::Error>(fars.lock().unwrap().pop().unwrap()) }
    };
    let (_first_asker, first_local) = UnixStream::pair().unwrap();
    tokio::spawn(piped(first_local, open.clone(), ways_through.clone()));
    through.changed().await.unwrap();
    assert_eq!(*through.borrow_and_update(), Some(member.clone()));
    let (mut second_asker, second_local) = UnixStream::pair().unwrap();
    tokio::spawn(piped(second_local, open, ways_through));
    second_asker.write_all(b"asked").await.unwrap();
    let mut heard = [0u8; 5];
    second_near.read_exact(&mut heard).await.unwrap();
    assert_eq!(&heard, b"asked");
    assert!(
        !through.has_changed().unwrap(),
        "the way through is the same member, so nothing waiting on it wakes"
    );
}

#[tokio::test]
async fn a_member_whose_stream_fails_answers_and_the_connection_closes_while_its_link_stays() {
    let (mut asker, local) = UnixStream::pair().unwrap();
    let member = member(1);
    let (_linking, linked) = watch::channel(vec![way(&member, 1)]);
    let (ways_through, through) = through_ways(linked);
    let open = |_: PublicKey| async {
        Err::<tokio::io::DuplexStream, _>(halo::transport::Error::Io(
            std::io::ErrorKind::UnexpectedEof.into(),
        ))
    };
    let ended = piped(local, open, ways_through).now_or_never();
    assert!(
        ended.is_some(),
        "the member was reached and failed the stream, so the tunnel ends the connection rather than wait on a link that stays"
    );
    let mut heard = Vec::new();
    assert_eq!(asker.read_to_end(&mut heard).await.unwrap(), 0);
    assert_eq!(*through.borrow(), None);
}

#[tokio::test]
async fn a_node_client_call_through_a_member_that_fails_its_stream_ends_failed() {
    let path = socket_path("failed");
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).unwrap();
    let member = member(1);
    let (_linking, linked) = watch::channel(vec![way(&member, 1)]);
    let (ways_through, _through) = through_ways(linked);
    tokio::spawn(async move {
        while let Ok((local, _)) = listener.accept().await {
            let open = |_: PublicKey| async {
                Err::<tokio::io::DuplexStream, _>(halo::transport::Error::Io(
                    std::io::ErrorKind::ConnectionReset.into(),
                ))
            };
            tokio::spawn(piped(local, open, ways_through.clone()));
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
