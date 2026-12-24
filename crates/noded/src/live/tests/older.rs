// A node of the wire before proofs, beside one of today's: each hears the other's clients in a
// room as it did, whichever is updated first, and where a room's program names the nodes of its
// accounts, as in a call, the old one is taken for those alone. And a node of a later build, whose
// words this one has no name for.

use super::*;
use crate::live::Inbound;
use crate::live::session::{Read, framed, read_carried, write_carried};
use abi::session::Session;
use borsh::{BorshDeserialize, BorshSerialize};
use live_wire::TAKEN;

const OLD: u64 = 5;

#[derive(Debug, BorshDeserialize)]
enum OldMeta {
    Control,
    Group,
    Guest { network: [u8; 32], account: Account },
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
enum OldForward {
    Announce {
        track: Track,
        by: Account,
        mode: Mode,
        priority: u8,
        up: bool,
    },
    Subscribe {
        request: u64,
        track: Track,
    },
    Unsubscribe {
        request: u64,
    },
    Forwarded {
        request: u64,
        latest: Option<u64>,
    },
    Ended {
        request: u64,
        reason: End,
    },
    Refused {
        request: u64,
        code: Code,
    },
    Count {
        request: u64,
        count: u32,
    },
    Resynced,
}

type Stream = halo::Paced<halo::Carried>;
type Lane = halo::Streams<Arc<halo::Links>>;

/// A member of the build before: it lets go of a stream it does not know, and of a control
/// stream at the first message it cannot read.
struct Old {
    _halo: Arc<Halo>,
    lane: Lane,
    says: Stream,
    hears: Stream,
    known_up: Vec<Track>,
}

/// The next stream the lane takes that an old node knows, and what opened it.
async fn known(lane: &Lane) -> (OldMeta, Stream) {
    loop {
        let inbound = lane.accept().await.unwrap();
        if let Ok(meta) = abi::decode::<OldMeta>(&inbound.meta) {
            return (meta, inbound.stream);
        }
    }
}

fn seat(key: PublicKey) -> Seat {
    Seat {
        key,
        halo: None,
        https: None,
        validator: true,
    }
}

/// Another build's node, seated beside `to`: its halo, its lane, and its control stream to `to`.
async fn another(context: &Context, to: &Node) -> (Arc<Halo>, Lane, Stream) {
    let halo = stranger(context, OLD, to);
    let lane = halo.plane().streams(LANE, 8).unwrap();
    to.halo
        .seat([to.seat(), seat(PrivateKey::from_seed(OLD).public_key())]);
    let mut says = lane
        .open(&to.key, Class::Client, &borsh::to_vec(&0u8).unwrap())
        .await
        .unwrap();
    framed(&mut says, &abi::encode(&OldForward::Resynced))
        .await
        .unwrap();
    (halo, lane, says)
}

async fn frame(stream: &mut Stream) -> Vec<u8> {
    let len = stream.read_u32_le().await.unwrap();
    let mut bytes = vec![0u8; len as usize];
    stream.read_exact(&mut bytes).await.unwrap();
    bytes
}

impl Old {
    async fn member(context: &Context, to: &Node) -> Old {
        let (halo, lane, says) = another(context, to).await;
        let (meta, hears) = known(&lane).await;
        assert!(matches!(meta, OldMeta::Control), "{meta:?}");
        Old {
            _halo: halo,
            lane,
            says,
            hears,
            known_up: Vec::new(),
        }
    }

    async fn says(&mut self, forward: OldForward) {
        framed(&mut self.says, &abi::encode(&forward))
            .await
            .unwrap();
    }

    async fn hears(&mut self) -> OldForward {
        let bytes = frame(&mut self.hears).await;
        abi::decode(&bytes).expect("an old node reads every message it is sent")
    }

    async fn told(&mut self) -> OldForward {
        loop {
            let heard = self.hears().await;
            let news = match &heard {
                OldForward::Resynced => false,
                OldForward::Announce { track, up, .. } => self.learns(track, *up),
                _ => true,
            };
            if news {
                return heard;
            }
        }
    }

    fn learns(&mut self, track: &Track, up: bool) -> bool {
        let known = self.known_up.contains(track);
        self.known_up.retain(|known| known != track);
        if up {
            self.known_up.push(track.clone());
        }
        known != up
    }
}

fn up(track: Track, by: Account) -> OldForward {
    OldForward::Announce {
        track,
        by,
        mode: Mode::Stream,
        priority: 128,
        up: true,
    }
}

#[test]
fn an_old_node_and_a_new_one_hear_each_others_clients_in_a_room() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let alice = seated(&ledger, 11, 42);
        let carol = seated(&ledger, 13, 44);
        ledger.grant("room", None, Grant::all());
        let node = node(context.child("node"), 1, ledger);
        let mut old = Old::member(&context, &node).await;

        let (mut alice, _) = Client::open(&node, &alice).await;
        let mine = track("room", "voice/42");
        alice.publish(1, mine.clone(), Mode::Stream).await;
        assert_eq!(old.told().await, up(mine.clone(), 42));
        let (request, count) = (7, 2);
        old.says(OldForward::Subscribe {
            request,
            track: mine,
        })
        .await;
        old.says(OldForward::Count { request, count }).await;
        let latest = None;
        assert_eq!(old.told().await, OldForward::Forwarded { request, latest });
        let subscribers = |count| Control::Subscribers { request: 1, count };
        assert_eq!(alice.recv().await, subscribers(1));
        assert_eq!(alice.recv().await, subscribers(2));

        let theirs = track("room", "voice/43");
        let (mut carol, _) = Client::open(&node, &carol).await;
        carol.watch(1, namespace("room")).await;
        carol.recv().await;
        old.says(up(theirs.clone(), 43)).await;
        assert_eq!(carol.recv().await, heard(theirs.clone(), 43, true));
        carol
            .send(Control::Subscribe {
                request: 2,
                track: theirs.clone(),
                from: Start::Next,
            })
            .await;
        let OldForward::Subscribe { request, track } = old.told().await else {
            panic!("the publisher's node is asked for its track");
        };
        assert_eq!(track, theirs);
        assert_eq!(old.told().await, OldForward::Count { request, count: 1 });
        old.says(OldForward::Forwarded { request, latest }).await;
        assert!(matches!(
            carol.recv().await,
            Control::Subscribed { by: 43, .. }
        ));
        carol.send(Control::Unsubscribe { request: 2 }).await;
        assert_eq!(old.told().await, OldForward::Unsubscribe { request });
        node.shutdown.send_replace(true);
    });
}

#[test]
fn in_a_call_an_old_node_speaks_and_hears_for_the_accounts_the_call_names_it_for_alone() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let alice = seated(&ledger, 11, 42);
        ledger.grant("call", None, Grant::all());
        let node = node(context.child("node"), 1, ledger.clone());
        ledger.names("call", 42, &[&node.key]);
        ledger.names("call", 43, &[]);
        let mut old = Old::member(&context, &node).await;
        let (mut alice, _) = Client::open(&node, &alice).await;
        alice.watch(1, namespace("call")).await;
        let mine = track("call", "voice/42");
        alice.publish(2, mine.clone(), Mode::Stream).await;
        assert_eq!(alice.recv().await, heard(mine.clone(), 42, true));
        assert_eq!(old.told().await, up(mine.clone(), 42));

        let theirs = track("call", "voice/43");
        let request = 7;
        old.says(up(theirs.clone(), 43)).await;
        old.says(OldForward::Subscribe {
            request,
            track: mine,
        })
        .await;
        old.says(OldForward::Subscribe {
            request: 8,
            track: track("call", "none"),
        })
        .await;
        let code = Code::Unknown;
        assert_eq!(
            old.told().await,
            OldForward::Refused { request: 8, code },
            "nothing of the call was sent before the answer to what was asked after it"
        );

        let named = wrote(PROGRAM, abi::live::nodes_key("call", 43));
        let subscribers = |count| Control::Subscribers { request: 2, count };
        let theirs = |up| heard(theirs.clone(), 43, up);
        let own = PrivateKey::from_seed(OLD).public_key();
        for (nodes, up) in [(vec![&own], true), (Vec::new(), false)] {
            ledger.names("call", 43, &nodes);
            node.relay.invalidate(&named);
            let both = [alice.recv().await, alice.recv().await];
            assert!(both.contains(&theirs(up)), "{both:?}");
            assert!(both.contains(&subscribers(u32::from(up))), "{both:?}");
        }
        node.shutdown.send_replace(true);
    });
}

#[test]
fn a_room_led_by_an_old_node_is_heard_at_a_new_one_and_one_led_by_a_new_node_at_an_old_one() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let bob = seated(&ledger, 12, 43);
        ledger.grant("room", None, Grant::all());
        let node = node(context.child("node"), 1, ledger);
        let led_by = |key: &PublicKey| {
            let room = Session {
                program: PROGRAM.into(),
                room: "room".into(),
            };
            let leaders = [(room, key.as_ref().to_vec())];
            node.relay.led(leaders.into());
        };
        led_by(&PrivateKey::from_seed(OLD).public_key());
        let mut old = Old::member(&context, &node).await;
        let (mut bob, _) = Client::open(&node, &bob).await;
        bob.watch(1, namespace("room")).await;
        let state = track("room", "state");
        old.says(up(state.clone(), PROGRAM_ACCOUNT)).await;
        assert_eq!(
            bob.recv().await,
            heard(state.clone(), PROGRAM_ACCOUNT, true)
        );

        led_by(&node.key);
        let down = heard(state.clone(), PROGRAM_ACCOUNT, false);
        assert_eq!(bob.recv().await, down, "the lead passed on");
        let leader = node.relay.open_local(PROGRAM_ACCOUNT);
        let publish = Control::Publish {
            request: 1,
            track: state.clone(),
            mode: Mode::Stream,
            priority: 128,
        };
        let sent = leader.inbound.send(Inbound::Control(publish)).await;
        assert!(sent.is_ok());
        assert_eq!(old.told().await, up(state.clone(), PROGRAM_ACCOUNT));
        assert_eq!(
            bob.recv().await,
            heard(state.clone(), PROGRAM_ACCOUNT, true)
        );
        let request = 7;
        old.says(OldForward::Subscribe {
            request,
            track: state,
        })
        .await;
        let latest = None;
        assert_eq!(old.told().await, OldForward::Forwarded { request, latest });
        node.shutdown.send_replace(true);
    });
}

#[test]
fn a_node_that_was_updated_is_told_everything_again_with_its_proofs() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let alice = seated(&ledger, 11, 42);
        ledger.grant("room", None, Grant::all());
        let node = node(context.child("node"), 1, ledger);
        let mut old = Old::member(&context, &node).await;
        let (mut alice, _) = Client::open(&node, &alice).await;
        let mine = track("room", "voice/42");
        alice.publish(1, mine.clone(), Mode::Stream).await;
        assert_eq!(old.told().await, up(mine.clone(), 42));

        let meta = abi::encode(&LaneMeta::Proven);
        let mut updated = old
            .lane
            .open(&node.key, Class::Client, &meta)
            .await
            .unwrap();
        assert_eq!(updated.read_u8().await.unwrap(), TAKEN);
        let mut proven = old.lane.accept().await.unwrap();
        assert_eq!(proven.meta, meta);
        let told: Forward = abi::decode(&frame(&mut proven.stream).await).unwrap();
        assert!(matches!(told, Forward::AnnounceFor { track, .. } if track == mine));
        node.shutdown.send_replace(true);
    });
}

#[test]
fn a_node_that_answers_it_has_no_name_for_a_stream_of_proofs_is_told_in_the_plain_words() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let alice = seated(&ledger, 11, 42);
        ledger.grant("room", None, Grant::all());
        let node = node(context.child("node"), 1, ledger);
        let (_halo, lane, _says) = another(&context, &node).await;
        let (mut alice, _) = Client::open(&node, &alice).await;
        let mine = track("room", "voice/42");
        alice.publish(1, mine.clone(), Mode::Stream).await;

        let mut offered = lane.accept().await.unwrap();
        assert_eq!(offered.meta, abi::encode(&LaneMeta::Proven));
        let kind = offered.meta[0];
        let unheard = Forward::Unheard { request: 0, kind };
        let _ = framed(&mut offered.stream, &abi::encode(&unheard)).await;
        let mut plain = lane.accept().await.unwrap();
        assert_eq!(plain.meta, abi::encode(&LaneMeta::Control));
        let told: OldForward = loop {
            let told = abi::decode(&frame(&mut plain.stream).await).unwrap();
            if told != OldForward::Resynced {
                break told;
            }
        };
        assert_eq!(told, up(mine, 42));
        node.shutdown.send_replace(true);
    });
}

#[test]
fn a_message_a_later_build_added_is_answered_unheard_and_the_ones_after_it_are_heard() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let bob = seated(&ledger, 12, 43);
        ledger.holds(&PrivateKey::from_seed(OLD), 50);
        ledger.grant("room", None, Grant::all());
        let node = node(context.child("node"), 1, ledger);
        let mut old = Old::member(&context, &node).await;
        let (mut bob, _) = Client::open(&node, &bob).await;
        bob.watch(1, namespace("room")).await;
        let kind = u8::MAX;
        let short = abi::encode(&(kind, 7u64));
        let rest = vec![0u8; live_wire::FORWARD_BYTES as usize];
        let long = [abi::encode(&(kind, 8u64)), rest].concat();
        for (request, later) in [(7, short), (8, long)] {
            framed(&mut old.says, &later).await.unwrap();
            let unheard = abi::encode(&Forward::Unheard { request, kind });
            while frame(&mut old.hears).await != unheard {}
        }
        old.says(up(track("room", "after"), 50)).await;
        assert_eq!(bob.recv().await, heard(track("room", "after"), 50, true));
        node.shutdown.send_replace(true);
    });
}

#[test]
fn a_session_carried_by_an_old_node_of_a_linked_network_is_heard_at_every_node() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let bob = seated(&ledger, 12, 43);
        ledger.grant("room", None, Grant::all());
        let host = node(context.child("host"), 1, ledger.clone());
        let third = node(context.child("third"), 3, ledger.clone());
        for node in [&host, &third] {
            node.halo.seat([host.seat(), third.seat()]);
        }
        let carrier = stranger(&context, OLD, &host);
        ledger.links_to(GENESIS, &PrivateKey::from_seed(OLD).public_key());
        let as_alias = ledger.alias_over(GENESIS, 42);
        ledger.grant("room", Some(as_alias), Grant::all());
        let (mut bob, _) = Client::open(&third, &bob).await;
        bob.watch(1, namespace("room")).await;

        let lane = carrier.plane().streams(LANE, 1).unwrap();
        let guest = LaneMeta::Guest {
            network: GENESIS,
            account: 42,
        };
        let mut carried = lane
            .open(&host.key, Class::Client, &abi::encode(&guest))
            .await
            .unwrap();
        let publish = Control::Publish {
            request: 1,
            track: track("room", "voice"),
            mode: Mode::Stream,
            priority: 128,
        };
        write_carried(&mut carried, &WsFrame::Control(publish))
            .await
            .unwrap();
        assert_eq!(
            bob.recv().await,
            heard(track("room", "voice"), as_alias, true)
        );
        for node in [&host, &third] {
            node.shutdown.send_replace(true);
        }
    });
}

#[test]
fn a_session_is_carried_to_an_old_node_of_a_linked_network_as_it_reads_one() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let alice = seated(&ledger, 11, 42);
        let carrier = node(context.child("carrier"), 2, ledger.clone());
        carrier.halo.seat([carrier.seat()]);
        let host = stranger(&context, OLD, &carrier);
        let key = PrivateKey::from_seed(OLD).public_key();
        carrier.halo.peer(vec![seat(key.clone())]);
        ledger.links_to(HOSTED, &key);
        let lane = host.plane().streams(LANE, 8).unwrap();
        host.linked(&carrier.key).await;
        carrier.halo.linked(&key).await;

        let mut guest = Client::dial(&carrier).await;
        let hosting = async {
            let (meta, mut carried) = known(&lane).await;
            let OldMeta::Guest { network, account } = meta else {
                panic!("the session is carried as an old node reads one: {meta:?}");
            };
            assert_eq!((network, account), (GENESIS, 42));
            let welcome = Control::Welcome(Welcome {
                account: 9,
                datagrams: false,
            });
            write_carried(&mut carried, &WsFrame::Control(welcome))
                .await
                .unwrap();
            carried
        };
        let (welcomed, mut carried) = tokio::join!(
            guest.handshake(&alice, HOSTED, &carrier.key, &alice),
            hosting
        );
        assert!(
            matches!(welcomed, Control::Welcome(Welcome { account: 9, .. })),
            "{welcomed:?}"
        );
        let watch = Control::Watch {
            request: 1,
            namespace: namespace("room"),
        };
        guest.send(watch.clone()).await;
        let Read::Frame(bytes) = read_carried(&mut carried).await else {
            panic!("what the client says reaches the host");
        };
        let frame: WsFrame = abi::decode(&bytes).unwrap();
        assert_eq!(frame, WsFrame::Control(watch));
        carrier.shutdown.send_replace(true);
    });
}
