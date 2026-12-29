use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use abi::role::halo::Coordinator as Listed;
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::PrivateKey;
use commonware_runtime::{Runner as _, Supervisor as _, tokio as runtime};
use finding::testkit::{FIRST, SECOND, THIRD, card, founded_by, step};
use finding::{Found, Named};
use halo::nat::{Internet, Kind, Router};
use halo::{Carries, Config, Coordinator, Introducer, Queues, Seat};

use super::*;

const HOME: u64 = 1;
const PHONE: u64 = 21;
const PUBLIC: SocketAddr = SocketAddr::new(std::net::IpAddr::V4(public(99)), 9100);

const fn public(last: u8) -> Ipv4Addr {
    Ipv4Addr::new(203, 0, 113, last)
}

struct Home {
    card: Mutex<Card>,
    steps: Vec<Header>,
    found: watch::Sender<Option<bool>>,
    signed: AtomicU64,
    waits: watch::Sender<u64>,
    told: watch::Sender<Coordinators>,
}

impl Home {
    fn new(card: Card, steps: Vec<Header>) -> Home {
        Home {
            card: Mutex::new(card),
            steps,
            found: watch::Sender::new(None),
            signed: AtomicU64::new(0),
            waits: watch::Sender::new(0),
            told: watch::Sender::default(),
        }
    }

    /// The network goes on by a block, and this computer hears a quorum sign it.
    fn goes_on(&self, tips: &watch::Sender<u64>) {
        let next = *tips.borrow() + 1;
        self.signed.store(next, Ordering::Release);
        tips.send_replace(next);
    }
}

impl Tells for Home {
    fn genesis(&self) -> Option<Genesis> {
        Some(founded_by(FIRST).genesis())
    }

    fn card(&self) -> Option<Card> {
        Some(self.card.lock().unwrap().clone())
    }

    fn sign(&self, card: &Card) -> Signed {
        card.sign(&PrivateKey::from_seed(HOME))
    }

    fn found(&self, by_its_link: bool) {
        self.found.send_replace(Some(by_its_link));
    }

    async fn steps_since(&self, _: SetDigest) -> Vec<Header> {
        self.steps.clone()
    }

    fn went_on(&self, past: u64) -> bool {
        self.waits.send_modify(|waits| *waits += 1);
        self.signed.load(Ordering::Acquire) > past
    }

    fn told(&self) -> Coordinators {
        self.told.borrow().clone()
    }

    fn tells(&self, _: &PublicKey) -> bool {
        self.told.send_replace(listed());
        true
    }

    fn forgotten_by(&self, _: &PublicKey) {
        self.told.send_replace(Coordinators::default());
    }
}

fn listed() -> Coordinators {
    Coordinators {
        sequence: 1,
        list: vec![Listed {
            key: introducer().public_key().as_ref().to_vec(),
            at: PUBLIC.to_string(),
        }],
    }
}

fn introduces(context: &runtime::Context, internet: &Internet) -> Coordinator {
    let udp = Router::new(Kind::Open, public(99), internet).behind(9100);
    let carries = Carries {
        at_once: 1,
        bytes_each: 1 << 20,
        bytes_a_day: 1 << 20,
    };
    Coordinator::start(
        &context.child("introducer"),
        introducer(),
        udp.unwrap().into(),
        Introducer::unkept(carries),
    )
    .unwrap()
}

fn started(context: &runtime::Context, internet: &Internet, name: &'static str, seed: u64) -> Halo {
    let last = u8::try_from(seed).unwrap();
    let router = Router::new(Kind::Cone, public(last), internet);
    let config = Config {
        egress_bytes_per_sec: None,
        udp: router.behind(9100).unwrap().into(),
        door: None,
        queues: Queues::default(),
        reach: halo::reach::Https::shared(),
        admission: None,
        connections: Arc::default(),
        lanes: None,
    };
    let halo = Halo::start(&context.child(name), PrivateKey::from_seed(seed), config).unwrap();
    halo.coordinate([Seat {
        key: introducer().public_key(),
        halo: Some(PUBLIC.to_string()),
        https: None,
        validator: false,
    }]);
    halo
}

fn introducer() -> PrivateKey {
    PrivateKey::from_seed(99)
}

/// Looks the network up until the answer is the one waited for.
async fn found(
    asking: &mut Asking,
    since: Option<SetDigest>,
    awaited: impl Fn(&Answer) -> bool,
) -> Answer {
    let find = Ask::Find {
        network: Named::Whole(founded_by(FIRST).genesis()),
        since,
    };
    loop {
        let answer = asking.ask(&find).await.unwrap();
        if awaited(&answer) {
            return answer;
        }
        tokio::task::yield_now().await;
    }
}

fn says(answer: &Answer, card: &Card) -> bool {
    matches!(answer, Answer::Found(Found { card: told, .. }) if told.read().as_ref() == Ok(card))
}

#[test]
fn an_introducer_holds_the_card_a_computer_has_now_for_as_long_as_the_network_chose_it() {
    runtime::Runner::default().start(|context| async move {
        let internet = Internet::default();
        let _introducer = introduces(&context, &internet);
        let halo = started(&context, &internet, "home", HOME);
        let phone = started(&context, &internet, "phone", PHONE);
        let founding = founded_by(FIRST);
        let first = card(&founding, 1, FIRST, HOME);
        let steps = vec![step(2, SECOND), step(3, THIRD)];
        let home = Arc::new(Home::new(first.clone(), steps));
        let (finds, chosen) = watch::channel(Some(listed()));
        let (tips, blocks) = watch::channel(1);
        let told = home.clone();
        tokio::spawn(async move { registering(&*told, &halo, chosen, blocks).await });

        phone.linked(&introducer().public_key()).await;
        let mut asking = phone.asking(&introducer().public_key()).await.unwrap();
        let mut waits = home.waits.subscribe();
        waits.wait_for(|waits| *waits > 0).await.unwrap();
        let unknown = Answer::Not(Turned::Unknown);
        found(&mut asking, None, |answer| *answer == unknown).await;
        assert_eq!(home.told(), Coordinators::default());
        home.goes_on(&tips);
        found(&mut asking, None, |answer| says(answer, &first)).await;
        assert_eq!(home.told(), listed());
        let mut is_found = home.found.subscribe();
        is_found
            .wait_for(|found| *found == Some(true))
            .await
            .unwrap();

        let third = Card {
            anyone_joins: true,
            ..card(&founding, 3, THIRD, HOME)
        };
        *home.card.lock().unwrap() = third.clone();
        home.goes_on(&tips);
        let since = Some(first.seated.set());
        let answer = found(&mut asking, since, |answer| says(answer, &third)).await;
        let Answer::Found(Found { steps, .. }) = answer else {
            unreachable!()
        };
        assert_eq!(steps, [step(2, SECOND), step(3, THIRD)]);

        let before = *waits.borrow_and_update();
        finds.send_replace(Some(Coordinators::default()));
        waits.wait_for(|waits| *waits > before).await.unwrap();
        let away = Answer::Not(Turned::Away);
        found(&mut asking, None, |answer| *answer == away).await;
        home.goes_on(&tips);
        found(&mut asking, None, |answer| *answer == unknown).await;
        let mut told = home.told.subscribe();
        told.wait_for(|told| told.list.is_empty()).await.unwrap();
        is_found
            .wait_for(|found| *found == Some(false))
            .await
            .unwrap();
    });
}

#[test]
fn a_computer_that_starts_after_its_network_withdrew_has_the_introducer_it_told_forget_it() {
    runtime::Runner::default().start(|context| async move {
        let internet = Internet::default();
        let _introducer = introduces(&context, &internet);
        let halo = started(&context, &internet, "home", HOME);
        let phone = started(&context, &internet, "phone", PHONE);
        let first = card(&founded_by(FIRST), 1, FIRST, HOME);
        let home = Arc::new(Home::new(first.clone(), Vec::new()));
        phone.linked(&introducer().public_key()).await;
        let mut asking = phone.asking(&introducer().public_key()).await.unwrap();
        halo.linked(&introducer().public_key()).await;
        let mut before = halo.asking(&introducer().public_key()).await.unwrap();
        registered(&*home, &mut before, &first)
            .await
            .unwrap()
            .unwrap();
        found(&mut asking, None, |answer| says(answer, &first)).await;
        home.tells(&introducer().public_key());
        drop(before);

        let (finds, chosen) = watch::channel(None);
        let (tips, blocks) = watch::channel(7);
        let told = home.clone();
        tokio::spawn(async move { registering(&*told, &halo, chosen, blocks).await });
        finds.send_replace(Some(Coordinators::default()));
        let mut waits = home.waits.subscribe();
        waits.wait_for(|waits| *waits > 0).await.unwrap();
        home.goes_on(&tips);
        let unknown = Answer::Not(Turned::Unknown);
        found(&mut asking, None, |answer| *answer == unknown).await;
        let mut told = home.told.subscribe();
        told.wait_for(|told| told.list.is_empty()).await.unwrap();
    });
}

#[test]
fn a_link_leads_nowhere_only_once_each_coordinator_has_said_that_it_took_no_card() {
    for (took, leads) in [
        (vec![], Some(false)),
        (vec![None], None),
        (vec![Some(false), None], None),
        (vec![Some(false), Some(false)], Some(false)),
        (vec![Some(true), None], Some(true)),
        (vec![Some(false), Some(true)], Some(true)),
    ] {
        assert_eq!(leads_here(&took), leads, "{took:?}");
    }
}
