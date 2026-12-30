//! A browser that an introducer brings to a computer at home over plain WebRTC: through which routers, what
//! it opens there and what ends it, with QUIC going on beside it on the same socket. The introducer carries
//! nothing here. The browser is str0m alone, which knows nothing of halo.

use std::future::poll_fn;
use std::io::IoSliceMut;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Instant;

use abi::Scheme;
use abi::open::Open;
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::PrivateKey;
use commonware_runtime::{Runner as _, Supervisor as _, tokio as runtime};
use finding::testkit::{FIRST, founded_by, signed};
use finding::{Answer, Ask, MOST_OFFERED, Offer, Offered, Sought, Turned};
use halo::nat::{Host, Internet, Kind, Router};
use halo::{
    Asking, Browser, BrowserUnmet, Carries, Config, Coordinator, Halo, Introducer, Located,
    Offering, Queues, Routes as _, Seat, Unasked,
};
use quinn::AsyncUdpSocket as _;
use quinn::udp::{RecvMeta, Transmit};
use str0m::change::{SdpAnswer, SdpPendingOffer};
use str0m::channel::{ChannelConfig, ChannelId, Reliability};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, IceConnectionState, Input, Output, Rtc, RtcConfig};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::sync::mpsc::UnboundedReceiver;

type Context = runtime::Context;

const MEETING: Ipv4Addr = Ipv4Addr::new(203, 0, 113, 99);
const HOME: Ipv4Addr = Ipv4Addr::new(203, 0, 113, 1);
const ASKER: Ipv4Addr = Ipv4Addr::new(203, 0, 113, 2);
const AWAY: Ipv4Addr = Ipv4Addr::new(198, 51, 100, 7);
const HALO: u16 = 9100;
const PAGE: u16 = 5000;
const HTTP: &str = "http/1.1";
/// The seeds of keys: the home's is that of a computer in the fixture's network.
const OF_THE_HOME: u64 = 1;
const OF_THE_ASKER: u64 = 2;
const OF_THE_INTRODUCER: u64 = 99;

/// A browser on a computer behind a router.
struct Page {
    rtc: Rtc,
    host: Arc<Host>,
    base: SocketAddr,
}

fn spoken(protocol: &str) -> ChannelConfig {
    ChannelConfig {
        protocol: protocol.to_owned(),
        ..ChannelConfig::default()
    }
}

impl Page {
    fn behind(kind: Kind, internet: &Internet) -> Page {
        let host = Router::new(kind, AWAY, internet).behind(PAGE).unwrap();
        let [there, _] = routes::ELSEWHERE;
        let inside = host.leaves(Ipv4Addr::UNSPECIFIED.into(), there).unwrap();
        let crypto = Arc::new(str0m::crypto::from_feature_flags());
        let rtc = RtcConfig::new()
            .set_crypto_provider(crypto)
            .clear_codecs()
            .build(Instant::now());
        Page {
            rtc,
            host,
            base: SocketAddr::new(inside, PAGE),
        }
    }

    /// Its offer, before it looked for an address of its own.
    fn offers(&mut self) -> (String, SdpPendingOffer) {
        let mut offered = self.rtc.sdp_api();
        offered.add_channel_with_config(spoken(HTTP));
        let (offer, pending) = offered.apply().unwrap();
        (offer.to_sdp_string(), pending)
    }

    /// Goes toward each address in the answer and, after those, toward the introducer.
    fn answered(&mut self, pending: SdpPendingOffer, answer: &str) {
        let answer = SdpAnswer::from_sdp_string(answer).unwrap();
        self.rtc.sdp_api().accept_answer(pending, answer).unwrap();
        let last = format!("candidate:1 1 udp 1 {MEETING} {HALO} typ host");
        let introducer = Candidate::from_sdp_string(&last).unwrap();
        self.rtc.add_remote_candidate(introducer);
        let own = Candidate::host(self.base, Protocol::Udp).unwrap();
        self.rtc.add_local_candidate(own);
        self.rtc
            .handle_input(Input::Timeout(Instant::now()))
            .unwrap();
    }

    /// Joins `home`, and has the first of its streams open.
    async fn joins(&mut self, home: &mut Home) -> (ChannelId, Browser) {
        let (offer, pending) = self.offers();
        let (answer, browser) = home.meets(offer).await;
        self.answered(pending, &answer.unwrap());
        (self.opened().await, browser.unwrap())
    }

    async fn opened(&mut self) -> ChannelId {
        loop {
            if let Event::ChannelOpen(id, _) = self.next().await {
                return id;
            }
        }
    }

    /// What the stream brings until its end.
    async fn hears(&mut self, stream: ChannelId) -> Vec<u8> {
        let mut heard = Vec::new();
        loop {
            match self.next().await {
                Event::ChannelData(came) if came.id == stream => heard.extend(came.data),
                Event::ChannelClose(id) if id == stream => return heard,
                _ => {}
            }
        }
    }

    fn says(&mut self, stream: ChannelId, words: &[u8]) {
        let mut channel = self.rtc.channel(stream).unwrap();
        assert!(channel.write(true, words).unwrap());
    }

    /// Goes on until something happens. A page that found no way fails its test here, where it would wait.
    async fn next(&mut self) -> Event {
        loop {
            let due = match self.rtc.poll_output().unwrap() {
                Output::Event(Event::IceConnectionStateChange(state)) => {
                    let found_no_way = state == IceConnectionState::Disconnected;
                    assert!(!found_no_way, "the page found no way to the computer");
                    continue;
                }
                Output::Event(event) => return event,
                Output::Transmit(out) => {
                    let packet = Transmit {
                        destination: out.destination,
                        ecn: None,
                        contents: &out.contents,
                        segment_size: None,
                        src_ip: None,
                    };
                    self.host.try_send(&packet).unwrap();
                    continue;
                }
                Output::Timeout(due) => due,
            };
            let mut packet = vec![0; 2048];
            let mut meta = [RecvMeta::default()];
            let came = poll_fn(|cx| {
                let mut bufs = [IoSliceMut::new(&mut packet)];
                self.host.poll_recv(cx, &mut bufs, &mut meta)
            });
            let input = tokio::select! {
                came = came => {
                    came.unwrap();
                    let contents = packet.get(..meta[0].len).unwrap();
                    Input::Receive(Instant::now(), Receive {
                        proto: Protocol::Udp,
                        source: meta[0].addr,
                        destination: self.base,
                        contents: contents.try_into().unwrap(),
                    })
                }
                () = tokio::time::sleep_until(due.into()) => Input::Timeout(Instant::now()),
            };
            self.rtc.handle_input(input).unwrap();
        }
    }
}

fn halo(context: &Context, name: &'static str, seed: u64, udp: Arc<Host>) -> Halo {
    let config = Config {
        egress_bytes_per_sec: None,
        udp: udp.into(),
        door: None,
        queues: Queues::default(),
        reach: halo::Https::shared(),
        admission: None,
        connections: Arc::default(),
        lanes: Some(Vec::new()),
    };
    let halo = Halo::start(&context.child(name), PrivateKey::from_seed(seed), config).unwrap();
    halo.coordinate([Seat {
        key: PrivateKey::from_seed(OF_THE_INTRODUCER).public_key(),
        halo: Some(SocketAddr::new(MEETING.into(), HALO).to_string()),
        https: None,
        validator: false,
    }]);
    halo
}

/// A computer behind a router whose network an introducer knows, and a node elsewhere that looked it up
/// there.
struct Home {
    halo: Halo,
    router: Arc<Router>,
    offers: UnboundedReceiver<Offering>,
    asker: Halo,
    located: Located,
    /// The home's card stands for as long as this does.
    _card: Asking,
    _coordinator: Coordinator,
}

impl Home {
    async fn behind(kind: Kind, context: &Context, internet: &Internet) -> Home {
        let identity = PrivateKey::from_seed(OF_THE_INTRODUCER);
        let introducer = identity.public_key();
        let udp = Router::new(Kind::Open, MEETING, internet).behind(HALO);
        let nothing = Carries {
            at_once: 0,
            bytes_each: 0,
            bytes_a_day: 0,
        };
        let coordinator = Coordinator::start(
            &context.child("meeting"),
            identity,
            udp.unwrap().into(),
            Introducer::unkept(nothing),
        );

        let router = Router::new(kind, HOME, internet);
        let home = halo(context, "home", OF_THE_HOME, router.behind(HALO).unwrap());
        let mut outside = home.outside();
        outside.wait_for(|seen| !seen.is_empty()).await.unwrap();
        let founding = founded_by(FIRST);
        let register = Ask::Register {
            card: signed(&founding, 1, FIRST, OF_THE_HOME),
            steps: Vec::new(),
        };
        let mut card = home.asking(&introducer).await.unwrap();
        assert_eq!(card.ask(&register).await.unwrap(), Answer::Registered);

        let elsewhere = Router::new(Kind::Cone, ASKER, internet);
        let asker = halo(
            context,
            "asker",
            OF_THE_ASKER,
            elsewhere.behind(HALO).unwrap(),
        );
        asker.linked(&introducer).await;
        let sought = Sought::Id(founding.id().unwrap());
        let located = asker.look_up(&[introducer], &sought).await.unwrap();
        Home {
            offers: home.offers(),
            halo: home,
            router,
            asker,
            located,
            _card: card,
            _coordinator: coordinator.unwrap(),
        }
    }

    /// What the asker and the home have once the introducer brought this offer.
    async fn meets(
        &mut self,
        sdp: String,
    ) -> (Result<String, Unasked>, Result<Browser, BrowserUnmet>) {
        let Home {
            halo,
            offers,
            asker,
            located,
            ..
        } = self;
        let offered = offered(sdp);
        let brought = asker.brings(located, &offered);
        let met = async {
            let offering = offers.recv().await.unwrap();
            assert_eq!(offering.offered, offered);
            let own = PrivateKey::from_seed(OF_THE_HOME);
            halo.meets(offering, &own).await
        };
        futures::join!(brought, met)
    }
}

/// Halo leaves it to whoever takes an offer to see for whom it is and who signed it.
fn offered(sdp: String) -> Offered {
    let network = "home-1234abcd".to_owned();
    Offered {
        scheme: Scheme::Ed25519,
        key: Vec::new(),
        offer: Open::of(&Offer { network, sdp }),
        signature: Vec::new(),
    }
}

fn told(answer: &str) -> Vec<IpAddr> {
    let candidates = answer
        .lines()
        .filter_map(|line| line.strip_prefix("a=candidate:"));
    let at = |line: &str| line.split(' ').nth(4).unwrap().parse().unwrap();
    candidates.map(at).collect()
}

#[test]
fn a_browser_opens_streams_at_a_computer_behind_another_router_and_quic_goes_on_beside_it() {
    runtime::Runner::default().start(|context| async move {
        let internet = Internet::default();
        let mut home = Home::behind(Kind::Cone, &context, &internet).await;
        let mut page = Page::behind(Kind::Cone, &internet);
        let (first, mut browser) = page.joins(&mut home).await;
        let mut stream = browser.accept().await.unwrap();
        assert_eq!(stream.protocol, HTTP);
        page.says(first, b"how do you do");
        let served = tokio::spawn(async move {
            let mut asked = [0; 13];
            stream.read_exact(&mut asked).await.unwrap();
            let answer = vec![7; 3 << 20];
            stream.write_all(&answer).await.unwrap();
            stream.shutdown().await.unwrap();
            (asked, stream)
        });
        let heard = page.hears(first).await;
        assert_eq!(heard.len(), 3 << 20);
        assert!(heard.iter().all(|byte| *byte == 7));
        let (asked, _) = served.await.unwrap();
        assert_eq!(&asked, b"how do you do");
        let second = page.rtc.direct_api().create_data_channel(spoken("later"));
        assert_eq!(page.opened().await, second);
        assert_eq!(browser.accept().await.unwrap().protocol, "later");
        let standing = home.halo.connected();
        let introducer = &home.located.introducer;
        assert!(standing.iter().any(|linked| linked.key == *introducer));
    });
}

#[test]
fn a_phone_whose_carrier_loses_what_it_answers_a_stranger_joins_since_it_calls_first() {
    runtime::Runner::default().start(|context| async move {
        let internet = Internet::default();
        let mut home = Home::behind(Kind::Cone, &context, &internet).await;
        Page::behind(Kind::Carrier, &internet)
            .joins(&mut home)
            .await;
    });
}

#[test]
fn a_browser_the_router_hides_behind_other_ports_joins_a_home_whose_port_is_open() {
    runtime::Runner::default().start(|context| async move {
        let internet = Internet::default();
        let mut home = Home::behind(Kind::Cone, &context, &internet).await;
        home.router.opens(HALO);
        Page::behind(Kind::Symmetric, &internet)
            .joins(&mut home)
            .await;
    });
}

#[test]
fn an_answer_names_the_address_inside_too_for_a_browser_on_the_same_network() {
    runtime::Runner::default().start(|context| async move {
        let internet = Internet::default();
        let mut home = Home::behind(Kind::Cone, &context, &internet).await;
        let (offer, _) = Page::behind(Kind::Cone, &internet).offers();
        let (answer, _browser) = home.meets(offer).await;
        let told = told(&answer.unwrap());
        let [_, network, subnet, host] = HOME.octets();
        let inside = Ipv4Addr::new(10, network, subnet, host);
        assert_eq!(told.len(), 2);
        assert!(told.contains(&IpAddr::from(HOME)));
        assert!(told.contains(&IpAddr::from(inside)));
    });
}

/// Each was written by a real browser, whose own addresses are taken out.
#[test]
fn what_real_browsers_offer_is_answered() {
    let offers = [
        include_str!("offers/chrome-161.sdp"),
        include_str!("offers/firefox-162.sdp"),
        include_str!("offers/safari-26.6-mac.sdp"),
        include_str!("offers/safari-27.0-iphone.sdp"),
    ];
    runtime::Runner::default().start(|context| async move {
        let internet = Internet::default();
        let mut home = Home::behind(Kind::Cone, &context, &internet).await;
        for offer in offers {
            let (answer, browser) = home.meets(offer.to_owned()).await;
            assert!(answer.unwrap().contains("a=ice-ufrag:"));
            assert!(browser.is_ok());
        }
    });
}

#[test]
fn a_stream_that_may_lose_or_mix_what_is_sent_is_closed() {
    runtime::Runner::default().start(|context| async move {
        let internet = Internet::default();
        let mut home = Home::behind(Kind::Cone, &context, &internet).await;
        let mut page = Page::behind(Kind::Cone, &internet);
        let (_, mut browser) = page.joins(&mut home).await;
        browser.accept().await.unwrap();
        let loose = page.rtc.direct_api().create_data_channel(ChannelConfig {
            ordered: false,
            reliability: Reliability::MaxRetransmits { retransmits: 0 },
            ..spoken(HTTP)
        });
        assert!(page.hears(loose).await.is_empty());
    });
}

#[test]
fn a_browser_let_go_has_its_streams_end() {
    runtime::Runner::default().start(|context| async move {
        let internet = Internet::default();
        let mut home = Home::behind(Kind::Cone, &context, &internet).await;
        let mut page = Page::behind(Kind::Cone, &internet);
        let (_, mut browser) = page.joins(&mut home).await;
        let mut stream = browser.accept().await.unwrap();
        drop(browser);
        assert_eq!(stream.read(&mut [0; 1]).await.unwrap(), 0);
    });
}

#[test]
fn whoever_brings_an_offer_hears_why_it_is_not_met() {
    runtime::Runner::default().start(|context| async move {
        let internet = Internet::default();
        let mut home = Home::behind(Kind::Cone, &context, &internet).await;
        let (answer, browser) = home.meets("nothing".to_owned()).await;
        assert!(matches!(answer, Err(Unasked::Turned(Turned::Unmet(_)))));
        assert!(matches!(browser, Err(BrowserUnmet::Unread(_))));

        let long = offered("v".repeat(MOST_OFFERED));
        let answer = home.asker.brings(&home.located, &long).await;
        assert!(matches!(answer, Err(Unasked::Turned(Turned::Unmet(_)))));
        assert!(home.offers.try_recv().is_err());
    });
}

/// One ends the stream of an ask it does not know, as here one that takes no offers does.
#[test]
fn a_home_from_before_browsers_is_told_from_one_that_is_away() {
    runtime::Runner::default().start(|context| async move {
        let internet = Internet::default();
        let mut home = Home::behind(Kind::Cone, &context, &internet).await;
        home.offers.close();
        let (offer, _) = Page::behind(Kind::Cone, &internet).offers();
        let answer = home.asker.brings(&home.located, &offered(offer)).await;
        assert!(matches!(answer, Err(Unasked::Turned(Turned::Unheard))));
    });
}
