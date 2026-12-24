use std::net::SocketAddr;

use abi::Scheme;
use connections::{Left, Sizes};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};

use super::*;
use crate::turns::tests::knowing;
use crate::wire::{REQUEST_HEAD_BYTES, SESSION_MESSAGE_BYTES};

const SIZES: Sizes = Sizes {
    idle: REQUEST_HEAD_BYTES as u64,
    largest: SESSION_MESSAGE_BYTES as u64,
};
/// What the computer has left before anyone connects.
const LEFT: u64 = 4 * SIZES.largest;
const STRANGERS: u64 = 100;
const KEY: &[u8] = b"the key of an account";

fn asking(path: &str, bytes: usize) -> Vec<u8> {
    format!("POST {path} HTTP/1.1\r\nhost: node\r\ncontent-length: {bytes}\r\n\r\n").into_bytes()
}

async fn answered(asker: &mut TcpStream, path: &str, body: &[u8]) -> bool {
    let ask = [asking(path, body.len()), body.to_vec()].concat();
    asker.write_all(&ask).await.unwrap();
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        head.push(asker.read_u8().await.unwrap());
    }
    head.starts_with(b"HTTP/1.1 200")
}

/// A node's routes at a door of its own: `/proves` proves that whoever asks holds [`KEY`], and `/reads`
/// takes a body whole.
async fn opened(connections: &Arc<Connections>) -> SocketAddr {
    let turns = knowing(KEY, 7);
    let proves = move |caller: Caller| {
        let asker = turns.asked(0).over(caller.held());
        async move {
            let check = || Ok::<_, ()>(());
            let proven = asker.proving(Scheme::Ed25519, KEY.to_vec(), check).await;
            let Ok(Ok(((), asker))) = proven else {
                panic!("the node knows whose key it is");
            };
            asker.recognised();
            StatusCode::OK
        }
    };
    let reads = |Capped(_): Capped| async { StatusCode::OK };
    let routes = Router::new()
        .route("/proves", post(proves))
        .route("/reads", post(reads));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = listener.local_addr().unwrap();
    let port = Port {
        listener,
        connections: connections.clone(),
    };
    let app = called(routes).into_make_service_with_connect_info::<Caller>();
    tokio::spawn(async move { axum::serve(Listening(port), app).await });
    at
}

#[tokio::test]
async fn bodies_that_stop_halfway_hold_no_more_than_their_room_and_an_account_is_answered() {
    let used = Arc::new(AtomicU64::new(0));
    let in_use = used.clone();
    let left = move || Left {
        bytes: Some(LEFT.saturating_sub(in_use.load(Ordering::Relaxed))),
        files: None,
    };
    let connections = Connections::measured(SIZES, left);
    let at = opened(&connections).await;
    let mut member = TcpStream::connect(at).await.unwrap();
    assert!(answered(&mut member, "/proves", b"").await);

    let mut stopped = Vec::new();
    for _ in 0..STRANGERS {
        let mut stranger = TcpStream::connect(at).await.unwrap();
        let ask = asking("/reads", SUBMIT_BODY_BYTES);
        stranger.write_all(&ask).await.unwrap();
        stranger.write_all(&vec![7; 1 << 20]).await.unwrap();
        stopped.push(stranger);
        let (bytes, _) = connections.held();
        assert!(bytes <= LEFT / 2 + SIZES.largest, "{bytes} held");
        used.store(bytes, Ordering::Relaxed);
    }
    while connections.held().1 > STRANGERS / 2 {
        tokio::task::yield_now().await;
    }

    assert!(answered(&mut member, "/reads", b"still here").await);
    let mut newcomer = TcpStream::connect(at).await.unwrap();
    assert!(answered(&mut newcomer, "/reads", b"just came").await);
}

#[tokio::test]
async fn a_body_that_states_no_length_is_counted_once_for_as_long_as_anybody_holds_it() {
    let connections: Arc<Connections> = Arc::default();
    let caller = Caller::of(connections.open(1), None);
    let arriving = [vec![0; 60], vec![0; 40]].map(Ok::<Vec<u8>, std::io::Error>);
    let mut request = Request::new(Body::from_stream(futures::stream::iter(arriving)));
    *request.method_mut() = Method::POST;
    caller.asks(request.extensions_mut());
    let counted = || connections.held().0;

    let Ok(request) = measured(request).await else {
        panic!("a body within the cap is read");
    };
    assert_eq!(counted(), 100);
    let read = Capped::<SUBMIT_BODY_BYTES>::from_request(request, &()).await;
    let Ok(Capped(body)) = read else {
        panic!("it is read again");
    };
    assert_eq!((body.len(), counted()), (100, 100));
    drop(body);
    assert_eq!(counted(), 0);
}
