use std::os::unix::fs::PermissionsExt as _;

use axum::Router;
use axum::extract::ws::{Message, WebSocketUpgrade};
use axum::response::IntoResponse;
use axum::routing::get;
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::PrivateKey;
use futures::StreamExt as _;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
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
    let mut socket = client.websocket(url, None).await.unwrap();
    let pushed = socket.next().await.unwrap().unwrap();
    assert_eq!(pushed, tungstenite::Message::Binary(vec![7u8]));
    let _ = std::fs::remove_file(&path);
}

#[tokio::test(start_paused = true)]
async fn a_connection_no_member_takes_is_held_until_a_way_back_opens_and_then_piped() {
    let (mut asker, local) = UnixStream::pair().unwrap();
    let member = PrivateKey::from_seed(1).public_key();
    let (_order, dialing) = watch::channel(vec![member.clone()]);
    let (way, back) = watch::channel(0u64);
    let (passing, through) = watch::channel(None);
    let (mut near, far) = tokio::io::duplex(64);
    let far = Arc::new(std::sync::Mutex::new(Some(far)));
    let linked = Arc::new(AtomicBool::new(false));
    let opens = Arc::new(AtomicU32::new(0));
    let open = {
        let (far, linked, opens) = (far.clone(), linked.clone(), opens.clone());
        move |_: PublicKey| {
            let (far, linked, opens) = (far.clone(), linked.clone(), opens.clone());
            async move {
                opens.fetch_add(1, Ordering::SeqCst);
                match linked.load(Ordering::SeqCst) {
                    true => Ok(far.lock().unwrap().take().unwrap()),
                    false => Err(halo::transport::Error::Unreachable(
                        PrivateKey::from_seed(1).public_key(),
                    )),
                }
            }
        }
    };
    let ways = Ways {
        dialing,
        back,
        passing: Arc::new(passing),
    };
    tokio::spawn(piped(local, open, ways));
    tokio::time::sleep(halo::quic::IDLE * 10).await;
    assert_eq!(
        opens.load(Ordering::SeqCst),
        1,
        "no way back, no second try"
    );
    assert_eq!(*through.borrow(), None);
    linked.store(true, Ordering::SeqCst);
    way.send_modify(|way| *way += 1);
    asker.write_all(b"ping").await.unwrap();
    let mut heard = [0u8; 4];
    near.read_exact(&mut heard).await.unwrap();
    assert_eq!(&heard, b"ping");
    assert_eq!(opens.load(Ordering::SeqCst), 2);
    assert_eq!(*through.borrow(), Some(member));
}

#[tokio::test(start_paused = true)]
async fn a_member_that_refuses_the_stream_answers_and_the_connection_closes() {
    let (mut asker, local) = UnixStream::pair().unwrap();
    let member = PrivateKey::from_seed(1).public_key();
    let (_order, dialing) = watch::channel(vec![member.clone()]);
    let (_way, back) = watch::channel(0u64);
    let (passing, through) = watch::channel(None);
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
    let ways = Ways {
        dialing,
        back,
        passing: Arc::new(passing),
    };
    piped(local, open, ways).await;
    let mut heard = Vec::new();
    assert_eq!(asker.read_to_end(&mut heard).await.unwrap(), 0);
    assert_eq!(*through.borrow(), None);
}

#[tokio::test]
async fn a_second_connection_through_the_same_member_tells_no_new_way_through() {
    let member = PrivateKey::from_seed(1).public_key();
    let (_order, dialing) = watch::channel(vec![member.clone()]);
    let (_way, back) = watch::channel(0u64);
    let (passing, mut through) = watch::channel(None);
    let ways = Ways {
        dialing,
        back,
        passing: Arc::new(passing),
    };
    let (_first_near, first_far) = tokio::io::duplex(64);
    let (mut second_near, second_far) = tokio::io::duplex(64);
    let fars = Arc::new(std::sync::Mutex::new(vec![second_far, first_far]));
    let open = move |_: PublicKey| {
        let fars = fars.clone();
        async move { Ok::<_, halo::transport::Error>(fars.lock().unwrap().pop().unwrap()) }
    };
    let (_first_asker, first_local) = UnixStream::pair().unwrap();
    tokio::spawn(piped(first_local, open.clone(), ways.clone()));
    through.changed().await.unwrap();
    assert_eq!(*through.borrow_and_update(), Some(member.clone()));
    let (mut second_asker, second_local) = UnixStream::pair().unwrap();
    tokio::spawn(piped(second_local, open, ways));
    second_asker.write_all(b"asked").await.unwrap();
    let mut heard = [0u8; 5];
    second_near.read_exact(&mut heard).await.unwrap();
    assert_eq!(&heard, b"asked");
    assert!(
        !through.has_changed().unwrap(),
        "the way through is the same member, so nothing waiting on it wakes"
    );
}
