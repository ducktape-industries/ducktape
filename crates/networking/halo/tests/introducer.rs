//! A network looked up at an introducer by a device no computer of it knows, the link the introducer
//! carries to one, what that link opens there, and what ends it.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::{PrivateKey, PublicKey};
use commonware_runtime::{Runner as _, Supervisor as _, tokio as runtime};
use finding::testkit::{FIRST, founded_by, signed};
use finding::{Answer, Ask, Named, Sought, Turned};
use futures::future::BoxFuture;
use halo::introducer::today;
use halo::nat::{Internet, Kind, Router};
use halo::{
    Admission, Asking, Carries, Class, Config, Coordinator, Halo, Introducer, Lane, Links, Path,
    Queues, Seat, Spent, Streams, Unasked, Unfound, Unmet, Verdict,
};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

type Context = runtime::Context;

const API: &str = "api";
const WORK: &str = "work";
const HOME: u64 = 1;
const PHONE: u64 = 21;
const OTHER_PHONE: u64 = 22;
const PLENTY: Carries = Carries {
    at_once: 8,
    bytes_each: 8 << 20,
    bytes_a_day: u64::MAX,
};

/// Lets a key in once the computer has met it.
#[derive(Default)]
struct Met(AtomicBool);

impl Admission for Met {
    fn admits(&self, _: PublicKey, _: Option<Vec<u8>>) -> BoxFuture<'static, Verdict> {
        let verdict = match self.0.load(Ordering::Acquire) {
            true => Verdict::Admitted,
            false => Verdict::Refused,
        };
        Box::pin(futures::future::ready(verdict))
    }

    fn strangers(&self) -> bool {
        true
    }
}

struct Device {
    key: PublicKey,
    halo: Arc<Halo>,
}

struct Meeting {
    key: PublicKey,
    internet: Internet,
    _coordinator: Coordinator,
}

fn public(last: u8) -> Ipv4Addr {
    Ipv4Addr::new(203, 0, 113, last)
}

fn meeting(context: &Context, carries: Carries) -> Meeting {
    meeting_at(context, "meeting", Introducer::unkept(carries))
}

fn meeting_at(context: &Context, name: &'static str, introducer: Introducer) -> Meeting {
    let internet = Internet::default();
    let identity = PrivateKey::from_seed(99);
    let udp = Router::new(Kind::Open, public(99), &internet).behind(9100);
    let started = Coordinator::start(
        &context.child(name),
        identity.clone(),
        udp.unwrap().into(),
        introducer,
    );
    Meeting {
        key: identity.public_key(),
        internet,
        _coordinator: started.unwrap(),
    }
}

fn lane(name: &str, id: u8) -> Lane {
    Lane {
        name: name.into(),
        id,
        cap: Class::Member,
        enabled: true,
        pinned: false,
        since: 0,
    }
}

/// A computer this one keeps by its key alone.
fn unaddressed(key: &PublicKey) -> Seat {
    Seat {
        key: key.clone(),
        halo: None,
        https: None,
        validator: false,
    }
}

impl Meeting {
    async fn device(
        &self,
        context: &Context,
        name: &'static str,
        seed: u64,
        admission: Option<Arc<dyn Admission>>,
    ) -> Device {
        let identity = PrivateKey::from_seed(seed);
        let last = u8::try_from(seed).unwrap();
        let router = Router::new(Kind::Cone, public(last), &self.internet);
        let config = Config {
            egress_bytes_per_sec: None,
            udp: router.behind(9100).unwrap().into(),
            door: None,
            queues: Queues::default(),
            reach: halo::reach::Https::shared(),
            admission,
            connections: Arc::default(),
            lanes: Some(vec![lane(API, 0), lane(WORK, 1)]),
        };
        let key = identity.public_key();
        let halo = Arc::new(Halo::start(&context.child(name), identity, config).unwrap());
        halo.coordinate([Seat {
            key: self.key.clone(),
            halo: Some(SocketAddr::new(public(99).into(), 9100).to_string()),
            https: None,
            validator: false,
        }]);
        halo.linked(&self.key).await;
        Device { key, halo }
    }

    /// The home of the fixture's network, whose card stands for as long as the stream does.
    async fn home(&self, context: &Context, admission: Arc<Met>) -> (Device, Asking) {
        let home = self.device(context, "home", HOME, Some(admission)).await;
        let mut asking = home.halo.asking(&self.key).await.unwrap();
        let card = signed(&founded_by(FIRST), 1, FIRST, HOME);
        let steps = Vec::new();
        let registered = asking.ask(&Ask::Register { card, steps }).await.unwrap();
        assert_eq!(registered, Answer::Registered);
        (home, asking)
    }
}

/// Answers each stream with as many bytes as it asked for.
fn serves(streams: Streams<Arc<Links>>) {
    tokio::spawn(async move {
        while let Some(inbound) = streams.accept().await {
            assert!(inbound.introduced);
            let asked = u64::from_le_bytes(inbound.meta.try_into().unwrap());
            let mut stream = inbound.stream;
            tokio::spawn(async move {
                let said = vec![7; usize::try_from(asked).unwrap()];
                let _ = stream.write_all(&said).await;
                let _ = stream.shutdown().await;
            });
        }
    });
}

async fn pulled(from: &Device, at: &Device, bytes: u64) -> std::io::Result<usize> {
    let plane = from.halo.plane();
    let asked = bytes.to_le_bytes();
    let opened = plane.open(API, &at.key, Class::Member, &asked);
    let mut said = Vec::new();
    opened
        .await
        .map_err(std::io::Error::other)?
        .read_to_end(&mut said)
        .await
}

async fn turned(asking: &mut Asking, ask: Ask) -> Turned {
    match asking.ask(&ask).await.unwrap() {
        Answer::Not(turned) => turned,
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_device_looks_a_network_up_by_its_id_and_reaches_its_home_which_tells_it_no_address() {
    runtime::Runner::default().start(|context| async move {
        let meeting = meeting(&context, PLENTY);
        let founding = founded_by(FIRST);
        let sought = Sought::Id(founding.id().unwrap());
        let phone = meeting.device(&context, "phone", PHONE, None).await;
        let introducers = [meeting.key.clone()];
        let unfound = phone.halo.look_up(&introducers, &sought).await.unwrap_err();
        assert!(
            matches!(
                unfound.as_slice(),
                [(_, Unfound::Unasked(Unasked::Turned(Turned::Unknown)))]
            ),
            "{unfound:?}"
        );
        let met = Arc::new(Met::default());
        let (home, card) = meeting.home(&context, met.clone()).await;
        serves(home.halo.plane().streams_taking_introduced(API).unwrap());
        let _work = home.halo.plane().streams(WORK, 8).unwrap();
        let located = phone.halo.look_up(&introducers, &sought).await.unwrap();
        assert_eq!(located.computer, home.key);
        assert_eq!(located.introducer, meeting.key);
        let genesis = founding.genesis();
        let carried = phone.halo.introduced_by(&meeting.key, genesis, &home.key);
        carried.await.unwrap();
        assert_eq!(phone.halo.path(&home.key), Some(Path::Introduced));
        assert_eq!(pulled(&phone, &home, 100_000).await.unwrap(), 100_000);
        let plane = phone.halo.plane();
        let work = plane.open(WORK, &home.key, Class::Member, &[]).await;
        assert!(
            work.is_err(),
            "nothing but the api serves a device nobody knows"
        );
        assert_eq!(phone.halo.standing(&home.key), None);
        met.0.store(true, Ordering::Release);
        phone.halo.names_itself();
        phone.halo.peer([unaddressed(&home.key)]);
        phone.halo.sought_directly(&home.key).await.unwrap();
        home.halo.direct(&phone.key).await;
        assert_eq!(phone.halo.path(&home.key), Some(Path::Direct));
        drop(card);
        let mut asking = phone.halo.asking(&meeting.key).await.unwrap();
        let whole = Ask::Find {
            network: Named::Whole(genesis),
            since: None,
        };
        while asking.ask(&whole).await.unwrap() != Answer::Not(Turned::Away) {}
    });
}

#[test]
fn a_home_that_turned_a_device_down_links_with_it_once_it_knows_its_key() {
    runtime::Runner::default().start(|context| async move {
        let meeting = meeting(&context, PLENTY);
        let met = Arc::new(Met::default());
        let (home, _card) = meeting.home(&context, met.clone()).await;
        let phone = meeting.device(&context, "phone", PHONE, None).await;
        phone.halo.peer([unaddressed(&home.key)]);
        let unmet = phone.halo.sought_directly(&home.key).await.unwrap_err();
        assert_eq!(unmet, [(meeting.key.clone(), Unmet::Declined)]);
        let genesis = founded_by(FIRST).genesis();
        let carried = phone.halo.introduced_by(&meeting.key, genesis, &home.key);
        carried.await.unwrap();
        met.0.store(true, Ordering::Release);
        phone.halo.names_itself();
        phone.halo.sought_directly(&home.key).await.unwrap();
        home.halo.direct(&phone.key).await;
    });
}

#[test]
fn a_home_that_lets_a_device_in_before_it_asks_again_learns_where_it_is() {
    runtime::Runner::default().start(|context| async move {
        let meeting = meeting(&context, PLENTY);
        let met = Arc::new(Met::default());
        let (home, _card) = meeting.home(&context, met.clone()).await;
        let phone = meeting.device(&context, "phone", PHONE, None).await;
        phone.halo.peer([unaddressed(&home.key)]);
        let declined = [(meeting.key.clone(), Unmet::Declined)];
        let unmet = phone.halo.sought_directly(&home.key).await.unwrap_err();
        assert_eq!(unmet, declined);
        met.0.store(true, Ordering::Release);
        let genesis = founded_by(FIRST).genesis();
        let mut changed = phone.halo.link_changes(&home.key);
        let carried = phone.halo.introduced_by(&meeting.key, genesis, &home.key);
        carried.await.unwrap();
        while let Err(unmet) = phone.halo.sought_directly(&home.key).await {
            assert_eq!(unmet, declined, "the home that let it in dials it too");
            changed.changed().await.unwrap();
        }
        home.halo.direct(&phone.key).await;
    });
}

#[test]
fn a_carried_link_ends_once_it_took_its_bytes_and_as_the_home_goes() {
    runtime::Runner::default().start(|context| async move {
        let meeting = meeting(
            &context,
            Carries {
                bytes_each: 1 << 20,
                ..PLENTY
            },
        );
        let (home, _card) = meeting.home(&context, Arc::default()).await;
        serves(home.halo.plane().streams_taking_introduced(API).unwrap());
        let genesis = founded_by(FIRST).genesis();
        let phone = meeting.device(&context, "phone", PHONE, None).await;
        let carried = phone.halo.introduced_by(&meeting.key, genesis, &home.key);
        carried.await.unwrap();
        assert!(pulled(&phone, &home, 4 << 20).await.is_err());
        phone.halo.unlinked(&home.key).await;
        let again = phone.halo.introduced_by(&meeting.key, genesis, &home.key);
        again.await.unwrap();
        assert_eq!(pulled(&phone, &home, 1_000).await.unwrap(), 1_000);
        home.halo.hang_up().await;
        phone.halo.unlinked(&home.key).await;
    });
}

#[test]
fn the_link_carried_longest_gives_way_to_a_later_one_past_as_many_as_the_operator_says() {
    runtime::Runner::default().start(|context| async move {
        let one = Carries {
            at_once: 1,
            ..PLENTY
        };
        let meeting = meeting(&context, one);
        let (home, _card) = meeting.home(&context, Arc::default()).await;
        let genesis = founded_by(FIRST).genesis();
        let phone = meeting.device(&context, "phone", PHONE, None).await;
        let other = meeting.device(&context, "other", OTHER_PHONE, None).await;
        let carried = phone.halo.introduced_by(&meeting.key, genesis, &home.key);
        carried.await.unwrap();
        let carried = other.halo.introduced_by(&meeting.key, genesis, &home.key);
        carried.await.unwrap();
        phone.halo.unlinked(&home.key).await;
        assert_eq!(other.halo.path(&home.key), Some(Path::Introduced));
    });
}

#[test]
fn once_carried_links_took_a_days_bytes_no_other_begins_and_everything_else_goes_on() {
    runtime::Runner::default().start(|context| async move {
        let a_day = Carries {
            bytes_a_day: 1 << 20,
            ..PLENTY
        };
        let meeting = meeting(&context, a_day);
        let met = Arc::new(Met::default());
        let (home, _card) = meeting.home(&context, met.clone()).await;
        serves(home.halo.plane().streams_taking_introduced(API).unwrap());
        let founding = founded_by(FIRST);
        let genesis = founding.genesis();
        let phone = meeting.device(&context, "phone", PHONE, None).await;
        let carried = phone.halo.introduced_by(&meeting.key, genesis, &home.key);
        carried.await.unwrap();
        let under_way = pulled(&phone, &home, 2 << 20).await.unwrap();
        assert_eq!(under_way, 2 << 20, "a link under way ends at its own bytes");

        let other = meeting.device(&context, "other", OTHER_PHONE, None).await;
        let carried = other.halo.introduced_by(&meeting.key, genesis, &home.key);
        assert!(matches!(
            carried.await,
            Err(Unasked::Turned(Turned::Uncarried))
        ));
        let sought = Sought::Id(founding.id().unwrap());
        let introducers = [meeting.key.clone()];
        let located = other.halo.look_up(&introducers, &sought).await.unwrap();
        assert_eq!(located.computer, home.key);
        met.0.store(true, Ordering::Release);
        other.halo.names_itself();
        other.halo.peer([unaddressed(&home.key)]);
        other.halo.sought_directly(&home.key).await.unwrap();
        home.halo.direct(&other.key).await;
        assert_eq!(other.halo.path(&home.key), Some(Path::Direct));
    });
}

#[test]
fn an_introducer_that_starts_again_counts_what_it_carried_that_day_and_of_no_other() {
    runtime::Runner::default().start(|context| async move {
        let (day, _) = today();
        let yesterday = Spent {
            day: day - 1,
            bytes: 1 << 20,
        };
        let on_the_disk = Arc::new(Mutex::new(yesterday));
        let started = |name| {
            let disk = on_the_disk.clone();
            let introducer = Introducer {
                spent: *on_the_disk.lock().unwrap(),
                keep_spent: Box::new(move |spent| {
                    *disk.lock().unwrap() = spent;
                    Ok(())
                }),
                ..Introducer::unkept(Carries {
                    bytes_a_day: 1 << 20,
                    ..PLENTY
                })
            };
            meeting_at(&context, name, introducer)
        };
        let genesis = founded_by(FIRST).genesis();
        let first = started("first");
        let (home, _card) = first.home(&context, Arc::default()).await;
        serves(home.halo.plane().streams_taking_introduced(API).unwrap());
        let phone = first.device(&context, "phone", PHONE, None).await;
        let carried = phone.halo.introduced_by(&first.key, genesis, &home.key);
        carried.await.unwrap();
        assert_eq!(pulled(&phone, &home, 2 << 20).await.unwrap(), 2 << 20);
        let spent = *on_the_disk.lock().unwrap();
        assert_eq!(spent.day, day);
        assert!(spent.bytes >= 2 << 20, "{spent:?}");

        let again = started("again");
        let (home, _card) = again.home(&context, Arc::default()).await;
        let phone = again.device(&context, "phone", PHONE, None).await;
        let carried = phone.halo.introduced_by(&again.key, genesis, &home.key);
        assert!(matches!(
            carried.await,
            Err(Unasked::Turned(Turned::Uncarried))
        ));
    });
}

#[test]
fn an_introducer_whose_operator_carries_nothing_says_so() {
    runtime::Runner::default().start(|context| async move {
        let none = Carries {
            at_once: 0,
            ..PLENTY
        };
        let meeting = meeting(&context, none);
        let (home, _card) = meeting.home(&context, Arc::default()).await;
        let phone = meeting.device(&context, "phone", PHONE, None).await;
        let genesis = founded_by(FIRST).genesis();
        let carried = phone.halo.introduced_by(&meeting.key, genesis, &home.key);
        assert!(matches!(
            carried.await,
            Err(Unasked::Turned(Turned::Uncarried))
        ));
    });
}

#[test]
fn nobody_is_carried_to_a_computer_that_handed_in_no_card_of_that_network() {
    runtime::Runner::default().start(|context| async move {
        let meeting = meeting(&context, PLENTY);
        let (_home, _card) = meeting.home(&context, Arc::default()).await;
        let phone = meeting.device(&context, "phone", PHONE, None).await;
        let other = meeting.device(&context, "other", OTHER_PHONE, None).await;
        let genesis = founded_by(FIRST).genesis();
        let carried = phone.halo.introduced_by(&meeting.key, genesis, &other.key);
        assert!(matches!(carried.await, Err(Unasked::Turned(Turned::Away))));
        let mut asking = other.halo.asking(&meeting.key).await.unwrap();
        let card = signed(&founded_by(FIRST), 1, FIRST, HOME);
        let not_its_own = Ask::Register {
            card,
            steps: Vec::new(),
        };
        let unfit = turned(&mut asking, not_its_own).await;
        assert!(matches!(unfit, Turned::Unfit(_)), "{unfit:?}");
    });
}
