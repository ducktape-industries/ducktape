use std::sync::atomic::{AtomicUsize, Ordering};

use abi::chain::Preconfirm;
use abi::reason;
use axum::extract::ws::WebSocketUpgrade;
use axum::http::Request;
use axum::serve::ListenerExt as _;
use node_client::Error;
use node_client::wire::{
    SessionAsk, SessionAsked, SessionRoute, SessionTold, Submit, Submitted, Told,
};
use tower::ServiceExt as _;

use super::*;

const PUBLIC: &str = "https://pond.example:443";

#[test]
fn a_command_is_handed_this_api_over_a_direct_link_and_wherever_no_member_names_an_address() {
    let handed = |bound: &str, path: Option<Path>, public: Option<&str>| {
        OwnApi::new(bound.parse().unwrap(), move || path).node(public.map(str::to_owned))
    };
    let own = Some(Node::Own(SocketAddr::from((Ipv4Addr::LOCALHOST, 9180))));
    let public = Some(Node::Public(PUBLIC.to_owned()));
    let direct = Some(Path::Direct);
    for bound in ["127.0.0.1:9180", "0.0.0.0:9180"] {
        assert_eq!(handed(bound, direct, Some(PUBLIC)), own, "{bound}");
        assert_eq!(handed(bound, direct, None), own, "{bound}");
    }
    for path in [Some(Path::Relayed), None] {
        let bound = "127.0.0.1:9180";
        assert_eq!(handed(bound, path, Some(PUBLIC)), public, "{path:?}");
        assert_eq!(handed(bound, path, None), own, "{path:?}");
    }
    for elsewhere in ["192.168.75.48:9180", "127.0.0.2:9180", "[::1]:9180"] {
        assert_eq!(
            handed(elsewhere, direct, Some(PUBLIC)),
            public,
            "{elsewhere}"
        );
        assert_eq!(handed(elsewhere, direct, None), None, "{elsewhere}");
    }
}

#[test]
fn the_link_in_is_asked_each_time_so_a_command_follows_how_it_stands_now() {
    let direct = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let now = direct.clone();
    let own = OwnApi::new("127.0.0.1:9180".parse().unwrap(), move || {
        Some(match now.load(Ordering::Relaxed) {
            true => Path::Direct,
            false => Path::Relayed,
        })
    });
    let handed = || own.node(Some(PUBLIC.to_owned()));
    assert_eq!(handed(), Some(Node::Public(PUBLIC.to_owned())));
    direct.store(true, Ordering::Relaxed);
    assert!(matches!(handed(), Some(Node::Own(_))));
}

async fn served(routes: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, routes).await });
    format!("http://{at}")
}

async fn answered(path: &str) -> StatusCode {
    let source = Client::new("http://source.invalid".to_owned());
    let asked = Request::builder().uri(path).body(Body::empty()).unwrap();
    let Ok(answer) = routes(source).oneshot(asked).await;
    answer.status()
}

#[tokio::test]
async fn the_session_is_relayed_as_a_socket_like_the_heads_and_never_proxied_as_plain_http() {
    let heads = answered(route::HEADS).await;
    assert_ne!(heads, StatusCode::BAD_GATEWAY);
    assert_eq!(answered(route::SESSION).await, heads);
}

#[tokio::test]
async fn a_relayed_socket_reaches_the_source_with_the_pass_its_reader_carried() {
    let (heard, mut passes) = tokio::sync::mpsc::unbounded_channel();
    let watched = move |OriginalUri(uri): OriginalUri, headers: HeaderMap, up: WebSocketUpgrade| {
        let pass = headers.get(READ_HEADER).cloned();
        heard.send((uri.to_string(), pass)).unwrap();
        async move { up.on_upgrade(|_| async {}) }
    };
    let source = served(Router::new().route("/v1/watch/chat", get(watched))).await;
    let near = served(routes(Client::new(source))).await;
    let near = format!("{}/v1/watch/chat?keys", near.replacen("http", "ws", 1));
    let client = Client::new(String::new());
    let headed = client.websocket(near.clone(), Some("ab"), None).await;
    headed.unwrap();
    let mut request = tungstenite::client::IntoClientRequest::into_client_request(near).unwrap();
    let offered = node_client::wire::socket_protocols("cd").join(", ");
    request
        .headers_mut()
        .insert(SEC_WEBSOCKET_PROTOCOL.as_str(), offered.parse().unwrap());
    let (_browser, answer) = tokio_tungstenite::connect_async(request).await.unwrap();
    let taken = &answer.headers()[SEC_WEBSOCKET_PROTOCOL.as_str()];
    assert_eq!(taken, SOCKET_PROTOCOL);
    for pass in ["ab", "cd"] {
        let (uri, carried) = passes.recv().await.unwrap();
        assert_eq!(uri, "/v1/watch/chat?keys");
        assert_eq!(carried.unwrap(), pass);
    }
}

async fn listening(routes: Router) -> (String, Arc<AtomicUsize>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = listener.local_addr().unwrap();
    let connections = Arc::new(AtomicUsize::new(0));
    let opened = connections.clone();
    let listener = listener.tap_io(move |_| {
        opened.fetch_add(1, Ordering::SeqCst);
    });
    tokio::spawn(async move { axum::serve(listener, routes).await });
    (at.to_string(), connections)
}

async fn pools_an_ask_of_any_length(upgrade: WebSocketUpgrade) -> Response {
    let upgrade = upgrade
        .max_message_size(usize::MAX)
        .max_frame_size(usize::MAX);
    upgrade.on_upgrade(|mut socket| async move {
        while let Some(Ok(Message::Binary(ask))) = socket.recv().await {
            let ask: SessionAsk = abi::decode(&ask).unwrap();
            let pooled = abi::encode(&Submitted::Pooled);
            for told in [Told::Status(200), Told::Body(pooled), Told::Ended] {
                let told = abi::encode(&SessionTold { id: ask.id, told });
                let _ = socket.send(Message::Binary(told.into())).await;
            }
        }
    })
}

async fn door() -> (String, Arc<AtomicUsize>) {
    let node = Router::new().route(route::SESSION, get(pools_an_ask_of_any_length));
    let (node, _) = listening(node).await;
    listening(routes(Client::new(format!("http://{node}")))).await
}

fn submitting(frame: usize) -> Vec<u8> {
    let submit = Submit {
        frame: vec![0; frame],
        preconfirm: Preconfirm::Off,
    };
    abi::encode(&SessionAsk {
        id: 1,
        pass: None,
        asked: SessionAsked::Route {
            route: SessionRoute::Submit,
            body: abi::encode(&submit),
        },
    })
}

fn longest_frame() -> usize {
    SESSION_MESSAGE_BYTES - submitting(0).len()
}

#[tokio::test]
async fn the_door_carries_the_longest_ask_and_one_past_it_is_refused_alone() {
    let (door, sessions) = door().await;
    let client = Client::new(format!("http://{door}")).sessioned();
    let submit = |frame: usize| client.submit(vec![0; frame], Preconfirm::Off);
    assert!(submit(longest_frame()).await.is_ok());
    let Err(Error::Refused(refusal)) = submit(longest_frame() + 1).await else {
        panic!("an ask no session takes is refused");
    };
    assert_eq!(refusal.reason, reason::CAPACITY);
    assert!(submit(0).await.is_ok());
    assert_eq!(sessions.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_message_past_the_longest_ask_ends_its_session_at_the_door() {
    let (door, _) = door().await;
    let url = format!("ws://{door}{}", route::SESSION);
    let (mut socket, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    let message = tungstenite::Message::Binary(submitting(longest_frame() + 1));
    let _ = socket.send(message).await;
    while let Some(Ok(told)) = socket.next().await {
        assert!(!told.is_binary(), "the door carried a longer message");
    }
}
