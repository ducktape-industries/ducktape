use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex};

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream, UdpSocket};

use super::*;

const PORT: u16 = 9101;
const NONCE: Nonce = [7; 12];
const OUTSIDE: Ipv4Addr = Ipv4Addr::new(203, 0, 113, 7);
const ANOTHER: Ipv4Addr = Ipv4Addr::new(198, 51, 100, 4);

/// A port as a router made up for a test has it open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Opened {
    inside: u16,
    outside: u16,
    lease: u32,
}

type Opening = watch::Sender<Option<Opened>>;

struct Router {
    here: Here,
    outside: watch::Sender<Ipv4Addr>,
    opened: watch::Receiver<Option<Opened>>,
}

fn whole(lease: Duration) -> u32 {
    lease.as_secs().try_into().unwrap()
}

async fn answered(standing: &mut watch::Receiver<Standing>) -> Standing {
    let answered = standing.wait_for(|standing| *standing != Standing::Asking);
    answered.await.unwrap().clone()
}

async fn open_at(standing: &mut watch::Receiver<Standing>) -> SocketAddr {
    match answered(standing).await {
        Standing::Open { at } => at,
        shut => panic!("{shut:?}"),
    }
}

async fn open_again_at(standing: &mut watch::Receiver<Standing>) -> SocketAddr {
    standing.changed().await.unwrap();
    open_at(standing).await
}

#[derive(Clone, Copy)]
enum Speaks {
    Pcp,
    NatPmp,
}

async fn answering(speaks: Speaks) -> Router {
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let silent = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let here = Here {
        own: Ipv4Addr::LOCALHOST,
        upnp: silent.local_addr().unwrap(),
        pcp: Some(socket.local_addr().unwrap()),
    };
    let (opening, opened) = watch::channel(None);
    let (outside, its) = watch::channel(OUTSIDE);
    tokio::spawn(async move {
        let _silent = silent;
        let mut asked = [0u8; 1100];
        let mut holder = None;
        loop {
            let (len, from) = socket.recv_from(&mut asked).await.unwrap();
            let answer = answer(speaks, &asked[..len], *its.borrow(), &opening, &mut holder);
            socket.send_to(&answer, from).await.unwrap();
        }
    });
    Router {
        here,
        outside,
        opened,
    }
}

fn answer(
    speaks: Speaks,
    asked: &[u8],
    outside: Ipv4Addr,
    opening: &Opening,
    holder: &mut Option<Vec<u8>>,
) -> Vec<u8> {
    let port = |at: usize| u16::from_be_bytes([asked[at], asked[at + 1]]);
    let opens = |inside: u16, outside: u16, lease: &[u8]| {
        let lease = u32::from_be_bytes(lease.try_into().unwrap());
        let opened = Opened {
            inside,
            outside,
            lease,
        };
        opening.send_replace((lease > 0).then_some(opened));
    };
    let mut said = asked.to_vec();
    match (speaks, asked[0], asked[1]) {
        (Speaks::Pcp, 2, 1) => {
            let nonce = asked[24..36].to_vec();
            let anothers = holder.as_ref().is_some_and(|held| *held != nonce);
            if anothers {
                said[1] = 0x81;
                said[3] = 2;
                return said;
            }
            let kept = asked[4..8] != [0; 4];
            *holder = kept.then_some(nonce);
            opens(port(40), 40_000, &asked[4..8]);
            said[42..44].copy_from_slice(&40_000u16.to_be_bytes());
            said[44..60].copy_from_slice(&outside.to_ipv6_mapped().octets());
            said[1] = 0x81;
            said
        }
        (Speaks::NatPmp, 0, 0) => [&[0u8, 128, 0, 0, 0, 0, 0, 1][..], &outside.octets()].concat(),
        (Speaks::NatPmp, 0, 1) => {
            opens(port(4), port(6).max(port(4)), &asked[8..12]);
            [&[0u8, 129, 0, 0, 0, 0, 0, 1][..], &asked[4..12]].concat()
        }
        (Speaks::NatPmp, ..) => vec![0, 128, 0, 1, 0, 0, 0, 1],
        (Speaks::Pcp, ..) => {
            said[1] |= 0x80;
            said
        }
    }
}

const SERVICE: &str = "urn:schemas-upnp-org:service:WANIPConnection:1";

async fn upnp(outside: Ipv4Addr, leases: bool) -> Router {
    let search = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let web = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let here = Here {
        own: Ipv4Addr::LOCALHOST,
        upnp: search.local_addr().unwrap(),
        pcp: None,
    };
    let root = format!(
        "HTTP/1.1 200 OK\r\nLOCATION: http://{}/root.xml\r\n\r\n",
        web.local_addr().unwrap()
    );
    tokio::spawn(async move {
        let mut asked = [0u8; 1500];
        loop {
            let (_, from) = search.recv_from(&mut asked).await.unwrap();
            search.send_to(root.as_bytes(), from).await.unwrap();
        }
    });
    let (opening, opened) = watch::channel(None);
    let (outside, its) = watch::channel(outside);
    tokio::spawn(async move {
        loop {
            let (stream, _) = web.accept().await.unwrap();
            let outside = *its.borrow();
            serve(stream, outside, leases, &opening).await;
        }
    });
    Router {
        here,
        outside,
        opened,
    }
}

async fn serve(mut stream: TcpStream, outside: Ipv4Addr, leases: bool, opening: &Opening) {
    let mut asked = String::new();
    let mut read = [0u8; 4096];
    while !whole_request(&asked) {
        let len = stream.read(&mut read).await.unwrap();
        if len == 0 {
            return;
        }
        asked.push_str(std::str::from_utf8(&read[..len]).unwrap());
    }
    let body = said_by_upnp(&asked, outside, leases, opening);
    let answer = format!(
        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(answer.as_bytes()).await.unwrap();
}

fn whole_request(asked: &str) -> bool {
    let Some((head, body)) = asked.split_once("\r\n\r\n") else {
        return false;
    };
    let head = head.to_lowercase();
    let length = |line: &str| line.strip_prefix("content-length:")?.trim().parse().ok();
    body.len() >= head.lines().find_map(length).unwrap_or(0)
}

fn said_by_upnp(asked: &str, outside: Ipv4Addr, leases: bool, opening: &Opening) -> String {
    let number = |name: &str| -> u32 {
        let (_, rest) = asked.split_once(&format!("<{name}>")).unwrap();
        rest.split('<').next().unwrap().parse().unwrap()
    };
    if asked.starts_with("GET /root.xml") {
        return format!(
            "<root><device><serviceList><service><serviceType>{SERVICE}</serviceType>\
             <SCPDURL>/scpd.xml</SCPDURL><controlURL>/control</controlURL></service></serviceList>\
             </device></root>"
        );
    }
    if asked.starts_with("GET /scpd.xml") {
        return described();
    }
    if asked.contains("#GetExternalIPAddress\"") {
        let ip = format!("<NewExternalIPAddress>{outside}</NewExternalIPAddress>");
        return enveloped("GetExternalIPAddress", &ip);
    }
    if asked.contains("#DeletePortMapping\"") {
        opening.send_replace(None);
        return enveloped("DeletePortMapping", "");
    }
    let lease = number("NewLeaseDuration");
    let unknown = lease > 0 && !leases;
    if unknown {
        return "<Envelope><Body><Fault><detail><UPnPError><errorCode>725</errorCode>\
                <errorDescription>OnlyPermanentLeasesSupported</errorDescription></UPnPError>\
                </detail></Fault></Body></Envelope>"
            .to_owned();
    }
    opening.send_replace(Some(Opened {
        inside: number("NewInternalPort").try_into().unwrap(),
        outside: number("NewExternalPort").try_into().unwrap(),
        lease,
    }));
    enveloped("AddPortMapping", "")
}

fn enveloped(action: &str, said: &str) -> String {
    format!("<Envelope><Body><{action}Response>{said}</{action}Response></Body></Envelope>")
}

fn described() -> String {
    let actions: [(&str, &[&str]); 3] = [
        ("GetExternalIPAddress", &[]),
        (
            "AddPortMapping",
            &[
                "NewRemoteHost",
                "NewExternalPort",
                "NewProtocol",
                "NewInternalPort",
                "NewInternalClient",
                "NewEnabled",
                "NewPortMappingDescription",
                "NewLeaseDuration",
            ],
        ),
        (
            "DeletePortMapping",
            &["NewRemoteHost", "NewExternalPort", "NewProtocol"],
        ),
    ];
    let argument =
        |name: &&str| format!("<argument><name>{name}</name><direction>in</direction></argument>");
    let action = |(name, takes): &(&str, &[&str])| {
        let takes: String = takes.iter().map(argument).collect();
        format!("<action><name>{name}</name><argumentList>{takes}</argumentList></action>")
    };
    let actions: String = actions.iter().map(action).collect();
    format!("<scpd><actionList>{actions}</actionList></scpd>")
}

/// A port asked for where the test puts this computer, and told of each move there and of each address
/// it is seen at from outside.
struct Asked {
    port: RouterPort,
    opened: watch::Receiver<Option<SocketAddr>>,
    at: Arc<Mutex<Option<Here>>>,
    moved: futures::channel::mpsc::UnboundedSender<()>,
    seen: watch::Sender<Vec<IpAddr>>,
}

fn asked(here: Option<Here>) -> Asked {
    let at = Arc::new(Mutex::new(here));
    let (moved, moves) = futures::channel::mpsc::unbounded();
    let now = at.clone();
    let here = move || {
        let here = now.lock().unwrap().clone();
        std::future::ready(here).boxed()
    };
    let (opening, opened) = watch::channel(None);
    let (seen, outside) = watch::channel(Vec::new());
    let around = Around {
        moves: Box::pin(moves),
        here,
        outside,
    };
    Asked {
        port: RouterPort::keeping(PORT, NONCE, opening, around),
        opened,
        at,
        moved,
        seen,
    }
}

#[tokio::test]
async fn a_upnp_router_opens_the_same_port_for_a_lease_and_takes_it_back_at_the_end() {
    let router = upnp(OUTSIDE, true).await;
    let asked = asked(Some(router.here));
    let at = open_at(&mut asked.port.standing()).await;
    assert_eq!(at, SocketAddr::from((OUTSIDE, PORT)));
    assert_eq!(*asked.opened.borrow(), Some(at));
    let leased = Opened {
        inside: PORT,
        outside: PORT,
        lease: whole(LEASE),
    };
    assert_eq!(*router.opened.borrow(), Some(leased));
    asked.port.given_back().await;
    assert_eq!(*router.opened.borrow(), None);
}

#[tokio::test]
async fn a_router_that_opens_ports_for_good_alone_opens_one_and_takes_it_back_too() {
    let router = upnp(OUTSIDE, false).await;
    let asked = asked(Some(router.here));
    open_at(&mut asked.port.standing()).await;
    assert_eq!(router.opened.borrow().unwrap().lease, 0);
    asked.port.given_back().await;
    assert_eq!(*router.opened.borrow(), None);
}

#[tokio::test]
async fn a_port_of_a_router_behind_another_is_given_back_and_named_no_way_in() {
    let router = upnp(Ipv4Addr::new(100, 64, 0, 9), true).await;
    let asked = asked(Some(router.here));
    let outside = Ipv4Addr::new(100, 64, 0, 9).into();
    let standing = answered(&mut asked.port.standing()).await;
    assert_eq!(standing, Standing::Behind { outside });
    assert_eq!(*asked.opened.borrow(), None);
    assert_eq!(*router.opened.borrow(), None);
}

#[tokio::test]
async fn a_computer_on_the_internet_itself_asks_no_router() {
    let here = Here {
        own: OUTSIDE,
        ..upnp(OUTSIDE, true).await.here
    };
    let asked = asked(Some(here));
    let standing = answered(&mut asked.port.standing()).await;
    assert_eq!(standing, Standing::Unneeded);
}

#[tokio::test]
async fn on_another_network_the_router_there_is_asked_and_on_the_same_one_none_again() {
    let (first, second) = (upnp(OUTSIDE, true).await, upnp(ANOTHER, true).await);
    let asked = asked(Some(first.here));
    let mut standing = asked.port.standing();
    open_at(&mut standing).await;
    let mut again = first.opened.clone();
    again.borrow_and_update();
    asked.moved.unbounded_send(()).unwrap();
    *asked.at.lock().unwrap() = Some(second.here);
    asked.moved.unbounded_send(()).unwrap();
    let at = open_again_at(&mut standing).await;
    assert_eq!(at, SocketAddr::from((ANOTHER, PORT)));
    assert!(!again.has_changed().unwrap(), "nothing moved at the first");
}

#[tokio::test]
async fn a_router_given_another_address_outside_is_asked_again_once_the_computer_is_seen_there() {
    let router = upnp(OUTSIDE, true).await;
    let asked = asked(Some(router.here));
    let mut standing = asked.port.standing();
    open_at(&mut standing).await;
    asked.seen.send_replace(vec![OUTSIDE.into()]);
    asked.seen.send_replace(Vec::new());
    router.outside.send_replace(ANOTHER);
    asked.seen.send_replace(vec![ANOTHER.into()]);
    let at = open_again_at(&mut standing).await;
    assert_eq!(at, SocketAddr::from((ANOTHER, PORT)));
    assert_eq!(*asked.opened.borrow(), Some(at));
}

#[tokio::test]
async fn a_router_not_yet_on_the_internet_is_asked_again_once_it_is() {
    let router = upnp(Ipv4Addr::UNSPECIFIED, true).await;
    let asked = asked(Some(router.here));
    let mut standing = asked.port.standing();
    let why = "the router has no address outside yet".to_owned();
    assert_eq!(answered(&mut standing).await, Standing::Refused { why });
    assert_eq!(*router.opened.borrow(), None);
    router.outside.send_replace(OUTSIDE);
    asked.seen.send_replace(vec![OUTSIDE.into()]);
    let at = open_again_at(&mut standing).await;
    assert_eq!(at, SocketAddr::from((OUTSIDE, PORT)));
}

#[test]
fn a_port_is_asked_for_again_where_the_computer_is_seen_at_an_address_it_does_not_name() {
    let seen: [&[IpAddr]; 3] = [&[], &[IpAddr::V4(OUTSIDE)], &[IpAddr::V4(ANOTHER)]];
    let [unseen, there, elsewhere] = seen;
    let said: Result<Held, Shut> = Err(Shut::said("not now"));
    let unheard: Result<Held, Shut> = Err(Shut::unheard("no router answers"));
    assert!(outdated(&said, unseen, there));
    assert!(outdated(&said, there, elsewhere));
    assert!(
        !outdated(&said, there, there),
        "it was asked while seen there"
    );
    assert!(!outdated(&said, there, unseen), "nothing sees it");
    assert!(
        !outdated(&unheard, unseen, there),
        "no router is there to ask"
    );
}

#[tokio::test]
async fn a_router_is_asked_in_what_it_speaks_renews_and_takes_back() {
    for (speaks, outside) in [(Speaks::Pcp, 40_000), (Speaks::NatPmp, PORT)] {
        let router = answering(speaks).await;
        let held = pcp::opened(&router.here, PORT, NONCE).await.unwrap();
        let at = SocketAddr::from((OUTSIDE, outside));
        assert_eq!((held.at, held.lease), (at, LEASE));
        let leased = Opened {
            inside: PORT,
            outside,
            lease: whole(LEASE),
        };
        assert_eq!(*router.opened.borrow(), Some(leased));
        router.outside.send_replace(ANOTHER);
        let held = held.renewed().await.unwrap();
        assert_eq!(held.at, SocketAddr::from((ANOTHER, outside)));
        held.given_back().await;
        assert_eq!(*router.opened.borrow(), None);
    }
}

#[tokio::test]
async fn a_port_left_by_a_node_that_was_killed_is_its_own_again_and_no_one_elses() {
    let router = answering(Speaks::Pcp).await;
    drop(pcp::opened(&router.here, PORT, NONCE).await.unwrap());
    let again = pcp::opened(&router.here, PORT, NONCE).await.unwrap();
    assert_eq!(again.at, SocketAddr::from((OUTSIDE, 40_000)));
    let anothers = pcp::opened(&router.here, PORT, [8; 12]).await;
    let refused = anothers.err().unwrap().standing;
    let why = "PCP: refused with code 2".to_owned();
    assert_eq!(refused, Standing::Refused { why });
}

#[tokio::test(start_paused = true)]
async fn a_router_that_answers_no_upnp_search_is_asked_by_pcp() {
    let router = answering(Speaks::Pcp).await;
    let asked = asked(Some(router.here));
    let at = open_at(&mut asked.port.standing()).await;
    assert_eq!(at, SocketAddr::from((OUTSIDE, 40_000)));
}
