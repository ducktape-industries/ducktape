use std::collections::HashSet;

use str0m::net::Receive;
use str0m::{Input, Output, Rtc};

use super::*;

const HOME: &str = "203.0.113.1:9100";
const INSIDE: &str = "10.0.0.2:9100";
const PAGE: &str = "198.51.100.8:5000";
const PAGE_INSIDE: &str = "10.0.0.9:5000";

/// A socket that keeps what goes out of it.
#[derive(Debug, Default)]
struct Kept(Mutex<Vec<(SocketAddr, Vec<u8>)>>);

impl AsyncUdpSocket for Kept {
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn UdpPoller>> {
        unreachable!("it takes everything at once")
    }

    fn try_send(&self, packet: &Transmit<'_>) -> io::Result<()> {
        let sent = (packet.destination, packet.contents.to_vec());
        self.0.lock().unwrap().push(sent);
        Ok(())
    }

    fn poll_recv(
        &self,
        _: &mut Context<'_>,
        _: &mut [IoSliceMut<'_>],
        _: &mut [RecvMeta],
    ) -> Poll<io::Result<usize>> {
        Poll::Pending
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        Ok(INSIDE.parse().unwrap())
    }
}

#[test]
fn a_browsers_packet_is_told_from_quics_by_its_first_byte() {
    let quic = (64..=127).chain(192..=255);
    assert!(!quic.into_iter().any(|first: u8| of_a_browser(&first)));
    let stun_and_dtls = [0, 1, 20, 22, 23, 32, 63];
    assert!(stun_and_dtls.iter().all(of_a_browser));
}

#[test]
fn an_offer_leads_to_no_address_it_names() {
    let offer = "v=0\r\n\
        a=candidate:1 1 udp 2113937151 192.168.0.7 54321 typ host\r\n\
        a=candidate:2 1 udp 1677729535 203.0.113.7 54321 typ srflx\r\n\
        a=mid:0\r\n";
    assert_eq!(unaddressed(offer), "v=0\r\na=mid:0\r\n");
}

#[test]
fn an_address_is_whose_answered_a_check_there() {
    let place = (Through::Main, "203.0.113.7:5000".parse().unwrap());
    let mut known = Known::default();
    let (mina, _hers) = known.called("mina".into()).unwrap();
    let (other, _theirs) = known.called("other".into()).unwrap();
    let (answer, dtls) = ([1, 1, 0, 0], [22, 254, 253]);
    known.asks(place, mina);
    assert_eq!(known.whose(&place, &answer), [mina]);
    assert!(known.whose(&place, &dtls).is_empty());
    known.answered(place, mina);
    known.asks(place, other);
    assert_eq!(known.whose(&place, &answer), [mina, other]);
    assert_eq!(known.whose(&place, &dtls), [mina]);
    known.forget(other);
    assert_eq!(known.whose(&place, &answer), [mina]);
    known.forget(mina);
    assert!(known.whose(&place, &answer).is_empty());
    assert!(known.whose(&place, &dtls).is_empty());
}

#[test]
fn a_name_is_one_browsers_until_it_is_let_go() {
    let browsers = Arc::new(Browsers::default());
    let calls = browsers.called("mina").unwrap();
    assert!(matches!(browsers.called("mina"), Err(Unmet::Taken)));
    drop(calls);
    assert!(browsers.called("mina").is_ok());
}

#[tokio::test]
async fn whoever_waits_for_calls_hears_of_the_close() {
    let browsers = Arc::new(Browsers::default());
    let mut calls = browsers.called("mina").unwrap();
    browsers.close();
    assert_eq!(calls.seen().await, None);
}

/// A page that calls this computer, and this computer's end of their link.
struct Pair {
    page: Rtc,
    end: End,
    browsers: Arc<Browsers>,
    socket: Arc<Kept>,
    _browser: Browser,
}

impl Pair {
    fn new() -> Pair {
        let base: SocketAddr = PAGE_INSIDE.parse().unwrap();
        let crypto = Arc::new(str0m::crypto::from_feature_flags());
        let build = RtcConfig::new().set_crypto_provider(crypto).clear_codecs();
        let mut page = build.build(Instant::now());
        let seen = Candidate::server_reflexive(PAGE.parse().unwrap(), base, Protocol::Udp);
        page.add_local_candidate(seen.unwrap());
        let mut offers = page.sdp_api();
        offers.add_channel(String::new());
        let (offer, pending) = offers.apply().unwrap();

        let (browsers, socket) = (Arc::new(Browsers::default()), Arc::new(Kept::default()));
        browsers.share(Through::Main, socket.clone());
        let front = Front {
            told: HOME.parse().unwrap(),
            base: INSIDE.parse().unwrap(),
            through: Through::Main,
        };
        let held = Arc::new(connections::Connections::default()).open(0);
        let answered = browsers.answers(&offer.to_sdp_string(), vec![front], held);
        let (answer, end, browser) = answered.unwrap();
        let answer = str0m::change::SdpAnswer::from_sdp_string(&answer).unwrap();
        page.sdp_api().accept_answer(pending, answer).unwrap();
        page.add_local_candidate(Candidate::host(base, Protocol::Udp).unwrap());
        Pair {
            page,
            end,
            browsers,
            socket,
            _browser: browser,
        }
    }

    /// Where the computer sends anything the next so many times that it is due.
    async fn sends(&mut self, times: usize) -> HashSet<SocketAddr> {
        let mut now = Instant::now();
        for _ in 0..times {
            self.end.rtc.handle_input(Input::Timeout(now)).unwrap();
            now = self.end.settle().await.unwrap();
        }
        let sent = std::mem::take(&mut *self.socket.0.lock().unwrap());
        sent.into_iter().map(|(to, _)| to).collect()
    }
}

/// What a page sends first of this kind, however soon.
fn first(page: &mut Rtc, kind: Stun) -> Bytes {
    for _ in 0..100 {
        match page.poll_output().unwrap() {
            Output::Transmit(out) if Stun::of(&out.contents) == Some(kind) => {
                return Bytes::copy_from_slice(&out.contents);
            }
            Output::Timeout(due) => page.handle_input(Input::Timeout(due)).unwrap(),
            _ => {}
        }
    }
    panic!("the page sends no {kind:?}")
}

fn from(source: SocketAddr, bytes: &Bytes) -> Packet {
    Packet {
        place: (Through::Main, source),
        to: None,
        bytes: bytes.clone(),
    }
}

#[tokio::test]
async fn an_answer_counts_only_from_where_its_check_went() {
    let own: SocketAddr = PAGE.parse().unwrap();
    let anothers: SocketAddr = "198.51.100.7:5000".parse().unwrap();
    let Pair {
        mut page,
        mut end,
        browsers,
        socket,
        _browser,
    } = Pair::new();

    let mut now = Instant::now();
    end.rtc.handle_input(Input::Timeout(now)).unwrap();
    now = end.settle().await.unwrap();
    assert!(socket.0.lock().unwrap().is_empty());
    end.goes_to(anothers);
    end.goes_to(own);
    let check = loop {
        end.rtc.handle_input(Input::Timeout(now)).unwrap();
        now = end.settle().await.unwrap();
        let sent = std::mem::take(&mut *socket.0.lock().unwrap());
        if let Some((_, check)) = sent.into_iter().find(|(to, _)| *to == own) {
            break check;
        }
    };
    let came = Receive {
        proto: Protocol::Udp,
        source: HOME.parse().unwrap(),
        destination: PAGE_INSIDE.parse().unwrap(),
        contents: check.as_slice().try_into().unwrap(),
    };
    page.handle_input(Input::Receive(now, came)).unwrap();
    let answered = first(&mut page, Stun::Answer);
    end.take(now, from(anothers, &answered)).unwrap();
    assert!(browsers.known().places.is_empty());
    end.take(now, from(own, &answered)).unwrap();
    let whose: Vec<_> = browsers.known().places.keys().copied().collect();
    assert_eq!(whose, [(Through::Main, own)]);
}

#[tokio::test]
async fn a_page_that_calls_from_ever_more_addresses_is_answered_and_called_at_a_few() {
    let mut pair = Pair::new();
    let call = first(&mut pair.page, Stun::Request);
    let mut spoilt = call.to_vec();
    spoilt[8] ^= 1;
    let spoilt = Bytes::from(spoilt);
    let at = |port: u16| SocketAddr::from(([198, 51, 100, 7], port));
    let now = Instant::now();
    for port in 1000..1100 {
        pair.end.take(now, from(at(port), &spoilt)).unwrap();
    }
    assert!(pair.sends(1).await.is_empty());

    let seen = SocketAddr::from(([203, 0, 113, 7], 5000));
    pair.end.goes_to(seen);
    for port in 1..100 {
        pair.end.take(now, from(at(port), &call)).unwrap();
    }
    pair.end.goes_to(SocketAddr::from(([203, 0, 113, 8], 5000)));
    let called: HashSet<_> = (1..).take(ADDRESSES - 1).map(at).chain([seen]).collect();
    assert_eq!(pair.sends(100).await, called);
}
