use std::collections::HashMap;
use std::future::pending;

use abi::kernel::validators::Member;
use abi::role::halo::Class;
use commonware_cryptography::Signer as _;
use commonware_runtime::{Runner as _, Supervisor as _, tokio as runtime};
use halo::Udp;
use halo::nat::Internet;
use node_home::{LightSettings, Workspace};
use tokio_tungstenite::tungstenite::Message;

use super::*;
use crate::reach::tests::{HOME, MEETING, OTHER_HOME, open};

fn lane(name: &str, id: halo::LaneId, cap: Class, enabled: bool) -> halo::Lane {
    halo::Lane {
        name: name.into(),
        id,
        cap,
        enabled,
        pinned: false,
        since: 1,
    }
}

fn told(lanes: &[(&str, halo::LaneId)]) -> HashMap<String, halo::LaneId> {
    lanes
        .iter()
        .map(|(name, id)| ((*name).to_owned(), *id))
        .collect()
}

#[test]
fn the_chains_rows_are_served_while_the_relay_tells_the_same_enabled_lanes() {
    let chain = vec![
        lane("ducktape/blobs", 1, Class::Critical, true),
        lane("ducktape/halo", 2, Class::Member, true),
        lane("paused", 3, Class::Member, false),
    ];
    let relay = told(&[("ducktape/blobs", 1), ("ducktape/halo", 2)]);
    assert_eq!(serving(&relay, Some(chain.as_slice())), chain);
}

#[test]
fn a_chain_table_the_relay_disagrees_with_gives_way_to_the_relays_every_time() {
    let chain = vec![
        lane("ducktape/blobs", 1, Class::Critical, true),
        lane("ducktape/halo", 2, Class::Member, true),
    ];
    let relay = told(&[("ducktape/blobs", 1), ("ducktape/halo", 5)]);
    let first = serving(&relay, Some(chain.as_slice()));
    assert_eq!(first, lanes_of(&relay));
    assert_eq!(serving(&relay, Some(chain.as_slice())), first);
    assert_eq!(serving(&relay, Some(first.as_slice())), first);
}

#[test]
fn with_no_chain_table_the_relays_is_served() {
    let relay = told(&[("ducktape/halo", 2)]);
    assert_eq!(serving(&relay, None), lanes_of(&relay));
}

#[test]
fn a_relay_tells_one_lane_that_goes_by_name_and_the_chains_others_stay_served() {
    let by_name = halo::UNNUMBERED;
    let chain = vec![
        lane("ducktape/blobs", 1, Class::Critical, true),
        lane("late/a", by_name, Class::Member, true),
        lane("late/b", by_name, Class::Client, true),
    ];
    let relay = told(&[("ducktape/blobs", 1), ("late/a", by_name)]);
    assert_eq!(serving(&relay, Some(chain.as_slice())), chain);

    let renumbered = told(&[("ducktape/blobs", 2), ("late/a", by_name)]);
    let mut kept = lanes_of(&renumbered);
    kept.push(chain[2].clone());
    assert_eq!(serving(&renumbered, Some(chain.as_slice())), kept);
    assert_eq!(serving(&renumbered, Some(kept.as_slice())), kept);

    let none_by_name = told(&[("ducktape/blobs", 1)]);
    let served = serving(&none_by_name, Some(chain.as_slice()));
    assert_eq!(served, lanes_of(&none_by_name));
}

fn key(seed: u64) -> PublicKey {
    PrivateKey::from_seed(seed).public_key()
}

fn seat(seed: u64, halo: Option<&str>, https: Option<&str>) -> Seat {
    Seat {
        key: key(seed),
        halo: halo.map(str::to_owned),
        https: https.map(str::to_owned),
        validator: true,
    }
}

fn named(seats: &[Seat]) -> Seated {
    Seated {
        seats: seats.to_vec(),
        keys_alone: false,
    }
}

fn registered(seed: u64, halo: &str) -> Member {
    Member {
        key: key(seed).as_ref().to_vec(),
        address: None,
        halo: halo.to_owned(),
    }
}

#[test]
fn a_member_on_this_host_is_dialed_at_the_loopback_peer_that_answered_for_it() {
    let on_this_host = HashMap::from([(key(1), "127.0.0.1:50206".to_owned())]);
    let seats = vec![
        seat(1, Some("192.168.0.7:50206"), Some("wss://mac.example.org")),
        seat(2, Some("198.51.100.7:9100"), None),
    ];
    let dialed = seats_dialed_from_this_host(seats, &on_this_host);
    assert_eq!(dialed[0].halo.as_deref(), Some("127.0.0.1:50206"));
    assert_eq!(dialed[0].https.as_deref(), Some("wss://mac.example.org"));
    assert_eq!(dialed[1].halo.as_deref(), Some("198.51.100.7:9100"));
}

#[test]
fn once_the_chain_is_read_only_its_members_are_dialed_at_the_addresses_it_names() {
    let dir = tempfile::tempdir().unwrap();
    let mut book = Book::open(dir.path());
    book.add([
        seat(
            1,
            Some("relay.example.org:9100"),
            Some("wss://relay.example.org"),
        ),
        seat(2, Some("198.51.100.7:9100"), None),
    ]);
    let read = vec![seat(1, None, Some("wss://relay.example.org"))];
    book.add(read.clone());
    assert_eq!(seats_dialed(Some(&named(&read)), &book, None), read);
    let unread = seats_dialed(None, &book, None);
    assert_eq!(unread.len(), 2);
    assert_eq!(unread[0].halo.as_deref(), Some("relay.example.org:9100"));
}

#[test]
fn a_halo_told_the_keys_alone_dials_the_members_where_it_knows_them() {
    let dir = tempfile::tempdir().unwrap();
    let mut book = Book::open(dir.path());
    book.add([
        seat_answered_at(key(1), "wss://joined.example.org"),
        seat(2, Some("198.51.100.7:9100"), None),
    ]);
    let seated = Seated::of(&[registered(1, ""), registered(3, "")], &[], &[]);
    book.add(seated.seats.clone());
    let dialed = seats_dialed(Some(&seated), &book, None);
    let joined = Seat {
        validator: false,
        ..seat(1, None, Some("wss://joined.example.org"))
    };
    let new = Seat {
        validator: false,
        ..seat(3, None, None)
    };
    assert_eq!(dialed, [joined, new]);
}

#[test]
fn a_lone_member_that_took_its_address_back_is_not_dialed_there() {
    const AT: &str = "203.0.113.7:9100";
    let dir = tempfile::tempdir().unwrap();
    let mut book = Book::open(dir.path());
    book.add([seat(1, Some(AT), None)]);
    let lone = registered(1, AT);
    let cleared = [lone.key.clone()];
    let seated = Seated::of(&[lone], &[], &cleared);
    book.add(seated.seats.clone());
    assert_eq!(book.seats()[0].halo.as_deref(), Some(AT));
    let dialed = seats_dialed(Some(&seated), &book, None);
    assert_eq!(dialed.len(), 1);
    assert_eq!((&dialed[0].halo, &dialed[0].https), (&None, &None));
}

#[test]
fn a_member_the_chain_names_is_still_dialed_at_the_loopback_peer_that_answered_for_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut book = Book::open(dir.path());
    let read = vec![seat(1, Some("192.168.0.7:50206"), None)];
    book.add(read.clone());
    book.answered_on_this_host(&key(1), "127.0.0.1:50206");
    let dialed = seats_dialed(Some(&named(&read)), &book, None);
    assert_eq!(dialed[0].halo.as_deref(), Some("127.0.0.1:50206"));
}

#[test]
fn a_loopback_peer_names_its_key_and_leaves_the_chains_address_in_the_book() {
    let dir = tempfile::tempdir().unwrap();
    let mut book = Book::open(dir.path());
    book.add([seat(1, Some("192.168.0.7:50206"), None)]);
    book.add([seat_answered_at(key(1), "127.0.0.1:50206")]);
    book.add([seat_answered_at(key(2), "198.51.100.7:9100")]);
    book.add([seat_answered_at(key(3), "wss://a.example.org")]);
    let seats = book.seats();
    let of = |seed: u64| seats.iter().find(|seat| seat.key == key(seed)).cloned();
    let halo_of = |seed: u64| of(seed).and_then(|seat| seat.halo);
    assert_eq!(halo_of(1).as_deref(), Some("192.168.0.7:50206"));
    assert_eq!(halo_of(2).as_deref(), Some("198.51.100.7:9100"));
    assert_eq!(halo_of(3), None);
    let https_of_3 = of(3).and_then(|seat| seat.https);
    assert_eq!(https_of_3.as_deref(), Some("wss://a.example.org"));
    assert!(is_loopback("127.0.0.1:50206"));
    assert!(is_loopback("[::1]:50206"));
    assert!(!is_loopback("192.168.0.7:50206"));
    assert!(!is_loopback("ws://127.0.0.1:9000"));
}

#[test]
fn a_linked_peer_at_a_web_address_is_relayed_and_at_any_other_is_dialed() {
    let web = seat_at(key(1), "wss://linked.example.org", false);
    assert_eq!(web.halo, None);
    assert_eq!(web.https.as_deref(), Some("wss://linked.example.org"));
    assert!(!web.validator);
    let plain = seat_at(key(2), "ws://127.0.0.1:9000", false);
    assert_eq!(plain.halo, None);
    assert_eq!(plain.https.as_deref(), Some("ws://127.0.0.1:9000"));
    let udp = seat_at(key(3), "198.51.100.7:9002", false);
    assert_eq!(udp.halo.as_deref(), Some("198.51.100.7:9002"));
    assert_eq!(udp.https, None);
}

#[test]
fn a_member_that_answered_at_loopback_is_awaited_there_after_the_halo_restarts() {
    let dir = tempfile::tempdir().unwrap();
    let mut book = Book::open(dir.path());
    book.add([seat_answered_at(key(1), "127.0.0.1:50206")]);
    book.answered_on_this_host(&key(1), "127.0.0.1:50206");
    book.add([seat(1, Some("192.168.0.7:50206"), None)]);
    book.add([seat(2, Some("198.51.100.7:9100"), None)]);
    let restarted = Book::open(dir.path());
    let dialed = seats_dialed_from_this_host(restarted.seats(), &restarted.on_this_host());
    let at = |seed: u64| {
        let seat = dialed.iter().find(|seat| seat.key == key(seed));
        seat.and_then(|seat| seat.halo.clone())
    };
    assert_eq!(at(1).as_deref(), Some("127.0.0.1:50206"));
    assert_eq!(at(2).as_deref(), Some("198.51.100.7:9100"));
}

#[test]
fn a_member_that_answered_at_loopback_and_then_moved_is_dialed_at_its_new_address() {
    let dir = tempfile::tempdir().unwrap();
    let mut book = Book::open(dir.path());
    book.add([seat(1, Some("192.168.0.7:50206"), None)]);
    book.add([seat_answered_at(key(1), "127.0.0.1:50206")]);
    book.answered_on_this_host(&key(1), "127.0.0.1:50206");
    book.add([seat(1, Some("192.168.0.7:50206"), None)]);
    assert_eq!(
        book.on_this_host().get(&key(1)).map(String::as_str),
        Some("127.0.0.1:50206")
    );
    book.add([seat(1, Some("203.0.113.9:9100"), None)]);
    let restarted = Book::open(dir.path());
    let dialed = seats_dialed_from_this_host(restarted.seats(), &restarted.on_this_host());
    assert_eq!(dialed[0].halo.as_deref(), Some("203.0.113.9:9100"));
    assert!(restarted.on_this_host().is_empty());
}

async fn a_settled_round_woken_by_a_block_that_writes(program_written: &'static str) -> Following {
    use axum::extract::ws::{Message, WebSocketUpgrade};
    use axum::routing::get;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let node = format!("http://{}", listener.local_addr().unwrap());
    let (write, wrote) = tokio::sync::oneshot::channel::<()>();
    let wrote = Arc::new(std::sync::Mutex::new(Some(wrote)));
    let mut app = axum::Router::new();
    for program in ["programs", "valset", "halo"] {
        let wrote = wrote.clone();
        let follow = get(move |upgrade: WebSocketUpgrade| {
            let wrote = (program == program_written)
                .then(|| wrote.lock().unwrap().take())
                .flatten();
            async move {
                upgrade.on_upgrade(move |mut socket| async move {
                    if let Some(wrote) = wrote {
                        let _ = wrote.await;
                        let change = Pushed::Block {
                            height: 7,
                            root: abi::Root([0; 32]),
                            writes: vec![(b"m/".to_vec(), None)],
                            answers: Vec::new(),
                        };
                        let _ = socket
                            .send(Message::Binary(abi::encode(&change).into()))
                            .await;
                    }
                    std::future::pending::<()>().await;
                })
            }
        });
        app = app.route(&format!("/v1/watch/{program}"), follow);
    }
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let client = Client::new(node);
    let bound = [
        (abi::role::PROGRAMS, "programs"),
        (abi::role::VALIDATORS, "valset"),
        (abi::role::HALO, "halo"),
    ];
    let roles = Roles::declared(bound).unwrap();
    let mut following = Following::nothing();
    following.follow(&client, &roles).await.unwrap();
    following.took(Part::Members);
    following.took(Part::Lanes);
    assert!(!following.has_unread());
    let (_moving, mut ways) = watch::channel(Vec::new());
    {
        let mut next = std::pin::pin!(next_round(&mut following, pending(), None, &mut ways));
        assert!(
            futures::poll!(next.as_mut()).is_pending(),
            "no block wrote what the seating reads, so no round comes"
        );
        write.send(()).unwrap();
        next.await;
    }
    following
}

#[tokio::test]
async fn a_write_of_the_halo_program_has_the_lanes_read_again_and_no_member() {
    let following = a_settled_round_woken_by_a_block_that_writes("halo").await;
    assert_eq!(following.unread(), [Part::Lanes]);
    assert!(!following.unread_roles);
}

#[tokio::test]
async fn a_write_of_the_validators_program_has_the_members_read_again_and_no_lane() {
    let following = a_settled_round_woken_by_a_block_that_writes("valset").await;
    assert_eq!(following.unread(), [Part::Members]);
    assert!(!following.unread_roles);
}

#[tokio::test]
async fn a_write_of_the_programs_program_has_the_roles_read_again_alone() {
    let following = a_settled_round_woken_by_a_block_that_writes("programs").await;
    assert!(following.unread().is_empty());
    assert!(following.unread_roles);
}

#[tokio::test]
async fn a_followed_program_whose_stream_ends_has_everything_read_again() {
    let mut following = a_settled_round_woken_by_a_block_that_writes("halo").await;
    following.took(Part::Lanes);
    following.heard(Wrote::Part(Part::Lanes), None);
    assert_eq!(following.unread(), [Part::Members, Part::Lanes]);
    assert!(following.unread_roles);
    assert!(following.written.is_empty());
}

#[tokio::test]
async fn a_network_that_binds_no_program_the_seating_reads_fails_the_round() {
    let path = std::env::temp_dir().join(format!("halo-mesh-{}-unbound.sock", std::process::id()));
    let client = Client::over_unix(path).unwrap();
    let unbound = Following::nothing()
        .follow(&client, &Roles::default())
        .await;
    assert!(matches!(unbound, Err(Error::Unrelayed(_))));
}

#[tokio::test]
async fn a_relay_that_told_its_lanes_is_joined_on_them() {
    let lanes = told(&[("bulk", 3)]);
    let (_telling, heard) = watch::channel(Some(lanes.clone()));
    assert_eq!(joined_lanes(heard, None).await.unwrap(), lanes_of(&lanes));
}

#[tokio::test]
async fn a_halo_with_kept_lanes_joins_on_them_before_its_relay_tells() {
    let kept = lanes_of(&told(&[("bulk", 3)]));
    let (_telling, heard) = watch::channel(None);
    assert_eq!(joined_lanes(heard, Some(kept.clone())).await.unwrap(), kept);
}

#[tokio::test]
async fn a_halo_with_no_kept_lanes_joins_once_its_relay_tells_them() {
    let lanes = told(&[("bulk", 3)]);
    let (telling, heard) = watch::channel(None);
    let joining = joined_lanes(heard, None);
    futures::pin_mut!(joining);
    assert!(futures::poll!(joining.as_mut()).is_pending());
    telling.send_replace(Some(lanes.clone()));
    let std::task::Poll::Ready(joined) = futures::poll!(joining.as_mut()) else {
        panic!("the told lanes were not taken");
    };
    assert_eq!(joined.unwrap(), lanes_of(&lanes));
}

#[tokio::test]
async fn a_relay_let_go_before_it_told_its_lanes_ends_the_join() {
    let (telling, heard) = watch::channel(None);
    drop(telling);
    assert!(joined_lanes(heard, None).await.is_err());
}

#[test]
fn a_kept_table_gives_way_to_the_lanes_the_linked_member_tells_before_any_request_passes() {
    let kept = vec![lane("ducktape/blobs", 0, Class::Critical, true)];
    let heard = told(&[("ducktape/blobs", 0), ("ducktape/halo", 6)]);
    let ways = vec![
        Way {
            member: key(1),
            since_ms: 1,
            ended: 0,
        },
        Way {
            member: key(2),
            since_ms: 2,
            ended: 0,
        },
    ];
    let told_by = |member: &PublicKey| (*member == key(1)).then(|| heard.clone());
    assert_eq!(
        lanes_to_serve(&ways, told_by, Some(kept.clone())),
        Some(lanes_of(&heard))
    );
    assert_eq!(
        lanes_to_serve(&[], told_by, Some(kept.clone())),
        Some(kept),
        "with no member linked the halo serves the table it kept"
    );
    assert_eq!(
        lanes_to_serve(&ways[1..], told_by, None),
        None,
        "a way that told nothing leaves the table as it is"
    );
}

#[tokio::test]
async fn a_round_that_read_nothing_waits_for_its_way_to_move_or_its_lanes_to_be_told() {
    let (moving, mut ways) = watch::channel(Vec::new());
    let (telling, mut heard) = watch::channel(None);
    let mut written = Following::nothing();
    {
        let mut next = std::pin::pin!(next_round(
            &mut written,
            pending(),
            Some(&mut heard),
            &mut ways
        ));
        assert!(
            futures::poll!(next.as_mut()).is_pending(),
            "nothing moved, so no round comes"
        );
        telling.send_replace(Some(told(&[("ducktape/halo", 6)])));
        next.await;
    }
    {
        let mut next = std::pin::pin!(next_round(
            &mut written,
            pending(),
            Some(&mut heard),
            &mut ways
        ));
        assert!(
            futures::poll!(next.as_mut()).is_pending(),
            "the lanes told were taken, so only a new move brings a round"
        );
        moving.send_replace(vec![Way {
            member: key(1),
            since_ms: 1,
            ended: 0,
        }]);
        next.await;
    }
}

#[tokio::test]
async fn a_way_nothing_moves_any_more_brings_no_round() {
    let (moving, mut ways) = watch::channel(Vec::<Way>::new());
    drop(moving);
    let mut written = Following::nothing();
    let mut next = std::pin::pin!(next_round(&mut written, pending(), None, &mut ways));
    assert!(futures::poll!(next.as_mut()).is_pending());
}

#[tokio::test]
async fn a_failed_round_that_read_nothing_tries_again_on_the_next_head() {
    let (_moving, mut ways) = watch::channel(Vec::new());
    let (heading, mut heads) = watch::channel(None);
    let (_claiming, mut registration) = watch::channel(Registration::Asked);
    let mut written = Following::nothing();
    let failed = Error::Client(node_client::Error::Closed);
    let retry = Retry::after(&failed, *registration.borrow());
    let retried = retried(Some(retry), Some(&mut heads), &mut registration);
    let mut next = std::pin::pin!(next_round(&mut written, retried, None, &mut ways));
    assert!(
        futures::poll!(next.as_mut()).is_pending(),
        "no head came, so no round comes"
    );
    heading.send_replace(Some(Head {
        height: 8,
        id: [0; 32],
        time: 0,
    }));
    next.await;
}

#[tokio::test]
async fn a_round_the_network_refused_an_unclaimed_computer_is_tried_again_once_it_is_claimed() {
    let (heading, mut heads) = watch::channel(None);
    let (claiming, mut registration) = watch::channel(Registration::Asked);
    let refusal = abi::Refusal::new(abi::reason::UNAUTHORIZED, "none of theirs");
    let refused = Error::Client(node_client::Error::Refused(refusal));
    assert_eq!(
        Retry::after(&refused, Registration::Held),
        Retry::NextHead,
        "a claimed computer is refused only by a node behind the claim"
    );
    let retry = Retry::after(&refused, *registration.borrow());
    let mut retried = std::pin::pin!(retried(Some(retry), Some(&mut heads), &mut registration));
    heading.send_replace(Some(Head {
        height: 8,
        id: [0; 32],
        time: 0,
    }));
    assert!(futures::poll!(retried.as_mut()).is_pending());
    claiming.send_replace(Registration::Held);
    retried.await;
}

struct Asked(mpsc::UnboundedSender<Option<Vec<u8>>>);

impl halo::Admission for Asked {
    fn admits(&self, _: PublicKey, proof: Option<Vec<u8>>) -> BoxFuture<'static, halo::Verdict> {
        let _ = self.0.send(proof);
        futures::future::ready(halo::Verdict::Refused).boxed()
    }

    fn strangers(&self) -> bool {
        true
    }
}

#[test]
fn a_halo_claimed_while_it_is_linked_is_asked_about_again() {
    runtime::Runner::default().start(|context| async move {
        let (asked, mut asks) = mpsc::unbounded_channel();
        let internet = Internet::default();
        let (udp, at) = open(HOME, &internet);
        let admission = Some(Arc::new(Asked(asked)) as Arc<dyn halo::Admission>);
        let _member = admitting(&context.child("member"), 1, udp, admission);
        let halo = Arc::new(node(
            &context.child("halo"),
            2,
            open(OTHER_HOME, &internet).0,
        ));
        halo.peer([seat(1, Some(&at), None)]);
        assert_eq!(asks.recv().await, Some(None));
        let (claiming, registration) = watch::channel(Registration::Asked);
        let mut naming = std::pin::pin!(named_once_claimed(halo.clone(), registration));
        assert!(futures::poll!(naming.as_mut()).is_pending());
        claiming.send_replace(Registration::Held);
        assert!(futures::poll!(naming.as_mut()).is_pending());
        assert_eq!(asks.recv().await, Some(Some(Vec::new())));
    });
}

#[test]
fn a_halo_that_entered_by_an_access_text_finds_its_network_again_after_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let entry = book::Entry {
        key: key(1),
        proof: Some(b"signed".to_vec()),
    };
    let coordinator = |seed, at| Seat {
        validator: false,
        ..seat(seed, Some(at), None)
    };
    let met_at = coordinator(7, "198.51.100.7:9100");
    let mut book = Book::open(dir.path());
    book.entered(&entry, std::slice::from_ref(&met_at));
    let mut restarted = Book::open(dir.path());
    let kept = restarted.entry().unwrap();
    assert_eq!((kept.key, kept.proof), (entry.key, entry.proof));
    assert_eq!(restarted.coordinators(), vec![met_at]);
    let unaddressed = restarted
        .seats()
        .into_iter()
        .find(|seat| seat.key == key(1));
    assert_eq!(unaddressed.unwrap().halo, None);
    let moved = coordinator(8, "198.51.100.8:9100");
    restarted.keep_coordinators(std::slice::from_ref(&moved));
    assert_eq!(Book::open(dir.path()).coordinators(), vec![moved]);
}

#[tokio::test]
async fn a_halo_says_why_it_is_away_when_it_has_no_way_in_and_reached_when_it_has_one() {
    let told = Arc::new(std::sync::Mutex::new(Vec::new()));
    let reach: crate::Reaching = {
        let told = told.clone();
        Arc::new(move |reach| told.lock().unwrap().push(reach))
    };
    let heard = || std::mem::take(&mut *told.lock().unwrap());
    let through = |n| {
        WayIn::Through(Box::new(Way {
            member: key(n),
            since_ms: 1,
            ended: 0,
        }))
    };
    let reached = || vec![crate::Reach::Reached];
    let away = |why: Why| vec![crate::Reach::Away(why.to_string())];
    let (choosing, way_in) = watch::channel(WayIn::Asking);
    let telling = reach_told(way_in, reach);
    tokio::pin!(telling);
    assert!(futures::poll!(&mut telling).is_pending());
    let told_at_each = [
        (WayIn::Away(Why::Unlinked), Vec::new()),
        (through(1), reached()),
        (through(2), Vec::new()),
        (WayIn::Asking, Vec::new()),
        (WayIn::Away(Why::Behind), away(Why::Behind)),
        (WayIn::Asking, Vec::new()),
        (WayIn::Away(Why::Behind), Vec::new()),
        (through(1), reached()),
        (WayIn::Away(Why::Unlinked), away(Why::Unlinked)),
    ];
    for (now, told) in told_at_each {
        choosing.send_replace(now.clone());
        assert!(futures::poll!(&mut telling).is_pending());
        assert_eq!(heard(), told, "at {now:?}");
    }
}

#[test]
fn a_halo_dials_the_relay_that_answered_first_and_every_other_member_it_trusts_beside_it() {
    assert_eq!(
        relay_first(key(2), vec![key(1), key(2), key(3)]),
        vec![key(2), key(1), key(3)]
    );
    assert_eq!(relay_first(key(4), vec![key(1)]), vec![key(4), key(1)]);
}

#[tokio::test]
async fn a_round_comes_once_the_halo_goes_through_another_member_and_not_while_it_has_none() {
    let through = |n| Way {
        member: key(n),
        since_ms: 1,
        ended: 0,
    };
    let from = through(1);
    let (choosing, mut way_in) = watch::channel(WayIn::Through(Box::new(from.clone())));
    let mut moved = std::pin::pin!(way_moved(&mut way_in, Some(&from)));
    for same in [
        WayIn::Asking,
        WayIn::Away(Why::Untold),
        WayIn::Through(Box::new(from.clone())),
    ] {
        choosing.send_replace(same);
        assert!(futures::poll!(moved.as_mut()).is_pending());
    }
    choosing.send_replace(WayIn::Through(Box::new(through(2))));
    moved.await;
}

const CHAIN: &str = "home-1";
const EPOCH_LENGTH: u64 = 64;
const TRUSTED_EPOCH: u64 = 5;

fn node(context: &runtime::Context, seed: u64, udp: Udp) -> Halo {
    admitting(context, seed, udp, None)
}

fn admitting(
    context: &runtime::Context,
    seed: u64,
    udp: Udp,
    admission: Option<Arc<dyn halo::Admission>>,
) -> Halo {
    let config = halo::Config {
        egress_bytes_per_sec: None,
        udp,
        door: None,
        queues: halo::Queues::default(),
        reach: halo::Https::shared(),
        admission,
        connections: Arc::default(),
        lanes: None,
    };
    Halo::start(context, PrivateKey::from_seed(seed), config).unwrap()
}

fn tells_its_lanes_and_head(node: &Halo, height: u64) -> mpsc::UnboundedReceiver<()> {
    let served = lane(halo_lane::LANE, 2, Class::Member, true);
    node.plane().lanes(vec![served]);
    let Ok(streams) = node.plane().streams(halo_lane::LANE, 8) else {
        panic!("the lane is bound once");
    };
    let head = Head {
        height,
        id: [0; 32],
        time: 0,
    };
    let (asked, asks) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let mut hearing = Vec::new();
        while let Some(inbound) = streams.accept().await {
            let _ = asked.send(());
            let stream = Box::pin(inbound.stream);
            let Ok(mut heard) = tokio_tungstenite::accept_async(stream).await else {
                continue;
            };
            let told = Message::Binary(abi::encode(&head));
            let _ = futures::SinkExt::send(&mut heard, told).await;
            hearing.push(heard);
        }
    });
    asks
}

fn light(dir: &std::path::Path, client: &Client, validators: [u64; 2]) -> LightNode {
    let settings = LightSettings {
        network: CHAIN.to_owned(),
        epoch_length: EPOCH_LENGTH,
        epoch: TRUSTED_EPOCH,
        validators: validators
            .map(|seed| hex::encode(key(seed).as_ref()))
            .to_vec(),
        verify: false,
    };
    LightNode::open(&Workspace::at(dir), &settings, client).unwrap()
}

async fn goes_past_the_peer_that_answers_first(
    context: runtime::Context,
    first_is_at: Option<u64>,
) {
    let internet = Internet::default();
    let [(first_at, first_is), (late_at, late_is)] = [MEETING, HOME].map(|at| open(at, &internet));
    let first = node(&context.child("first"), 1, first_at);
    if let Some(height) = first_is_at {
        tells_its_lanes_and_head(&first, height);
    }
    let dir = tempfile::tempdir().unwrap();
    let tunnels = tunnels(dir.path()).unwrap();
    let client = tunnels[0].client().unwrap();
    let halo = context.child("halo");
    let reach: Reaching = Arc::new(|_| {});
    let joined = Mesh::join(
        &halo,
        PrivateKey::from_seed(3),
        client.clone(),
        Book::open(dir.path()),
        open(OTHER_HOME, &internet).0,
        None,
        vec![first_is, late_is],
        None,
        Some(Arc::new(light(dir.path(), &client, [1, 2]))),
        tunnels,
        watch::channel(0).0,
        &reach,
        Arc::default(),
    );
    let answers_late = async {
        first.linked(&key(3)).await;
        let late = node(&context.child("late"), 2, late_at);
        tells_its_lanes_and_head(&late, TRUSTED_EPOCH * EPOCH_LENGTH);
        late
    };
    let (mesh, _late) = futures::join!(joined, answers_late);
    let mesh = mesh.unwrap();
    let mut way_in = mesh.way_in();
    let claiming = watch::Sender::new(Registration::Unasked);
    let is_late = |now: &WayIn| now.through().is_some_and(|way| way.member == key(2));
    tokio::select! {
        _ = mesh.keep(client, None, claiming.subscribe()) => panic!("a mesh is kept for as long as its halo runs"),
        through = way_in.wait_for(is_late) => assert!(through.is_ok()),
    }
}

#[test]
fn a_first_start_goes_past_a_first_peer_that_is_behind_to_one_that_answers_later() {
    let behind = Some(TRUSTED_EPOCH * EPOCH_LENGTH - 1);
    let runner = runtime::Runner::default();
    runner.start(|context| goes_past_the_peer_that_answers_first(context, behind));
}

#[test]
fn a_first_start_goes_past_a_first_peer_that_tells_no_lanes_to_one_that_answers_later() {
    let runner = runtime::Runner::default();
    runner.start(|context| goes_past_the_peer_that_answers_first(context, None));
}

#[test]
fn a_halo_no_validator_answered_is_not_held_by_a_member_that_is_behind() {
    let runner = runtime::Runner::default();
    runner.start(|context| async move {
        let internet = Internet::default();
        let [(behind_at, behind_is), (halo_at, halo_is)] =
            [MEETING, OTHER_HOME].map(|at| open(at, &internet));
        let halo_seat = seat(3, Some(&halo_is), None);
        let behind = node(&context.child("behind"), 4, behind_at);
        let mut asks = tells_its_lanes_and_head(&behind, TRUSTED_EPOCH * EPOCH_LENGTH - 1);
        let dir = tempfile::tempdir().unwrap();
        let tunnels = tunnels(dir.path()).unwrap();
        let client = tunnels[0].client().unwrap();
        let mut book = Book::open(dir.path());
        book.add([seat(1, None, None)]);
        let halo = context.child("halo");
        let reach: Reaching = Arc::new(|_| {});
        let joined = Mesh::join(
            &halo,
            PrivateKey::from_seed(3),
            client.clone(),
            book,
            halo_at,
            None,
            vec![behind_is],
            None,
            Some(Arc::new(light(dir.path(), &client, [1, 2]))),
            tunnels,
            watch::channel(0).0,
            &reach,
            Arc::default(),
        );
        let links_late = async {
            asks.recv().await.unwrap();
            let validator = node(&context.child("validator"), 1, open(HOME, &internet).0);
            tells_its_lanes_and_head(&validator, TRUSTED_EPOCH * EPOCH_LENGTH);
            validator.seat(vec![halo_seat]);
            validator
        };
        let (mesh, _validator) = futures::join!(joined, links_late);
        assert_eq!(mesh.unwrap().dialing.borrow().first(), Some(&key(1)));
    });
}

#[test]
fn a_halo_nobody_introduces_goes_on_through_a_member_at_the_address_it_kept_of_it() {
    let runner = runtime::Runner::default();
    runner.start(|context| async move {
        let internet = Internet::default();
        let (at, address) = open(HOME, &internet);
        let validator = node(&context.child("validator"), 1, at);
        tells_its_lanes_and_head(&validator, TRUSTED_EPOCH * EPOCH_LENGTH);
        let dir = tempfile::tempdir().unwrap();
        let tunnels = tunnels(dir.path()).unwrap();
        let client = tunnels[0].client().unwrap();
        let mut book = Book::open(dir.path());
        book.keep_at(&key(1), vec![address]);
        let halo = context.child("halo");
        let reach: Reaching = Arc::new(|_| {});
        let joined = Mesh::join(
            &halo,
            PrivateKey::from_seed(3),
            client.clone(),
            book,
            open(OTHER_HOME, &internet).0,
            None,
            Vec::new(),
            None,
            Some(Arc::new(light(dir.path(), &client, [1, 2]))),
            tunnels,
            watch::channel(0).0,
            &reach,
            Arc::default(),
        );
        let mesh = joined.await.unwrap();
        assert_eq!(mesh.dialing.borrow().first(), Some(&key(1)));
    });
}

#[test]
fn a_member_says_where_it_is_on_its_own_networks_before_where_it_is_from_outside() {
    let told = |computer: Vec<u8>| Whereabouts {
        computer,
        inside: vec!["192.168.0.7:9100".to_owned()],
        outside: vec!["203.0.113.7:4000".to_owned()],
    };
    let at = ["192.168.0.7:9100", "203.0.113.7:4000"].map(str::to_owned);
    let named = whereabouts(told(key(1).as_ref().to_vec()));
    assert_eq!(named, Some((key(1), at.to_vec())));
    assert_eq!(whereabouts(told(vec![1])), None);
}
