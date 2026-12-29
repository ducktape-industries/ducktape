// What a member says for others over the live lane is taken with a proof of who it speaks for,
// and without one as far as the chain does not say otherwise: where a room's program names the
// nodes of its accounts, a changed computer that is a member speaks and hears as itself alone.

use abi::session::Session;
use live_wire::Speaker;

use super::*;
use crate::live::session::framed;

const CHANGED: u64 = 5;

/// A member running code of its own: it holds a control stream to `to` and says what it likes.
struct Changed {
    _halo: Arc<Halo>,
    _lane: halo::Streams<SimLink>,
    control: halo::Paced<SimStream>,
}

impl Changed {
    async fn member(to: &Node) -> Changed {
        let halo = stranger(CHANGED, to);
        to.halo.seat([
            to.seat(),
            Seat {
                key: PrivateKey::from_seed(CHANGED).public_key(),
                halo: None,
                https: None,
                validator: false,
            },
        ]);
        let lane = halo.plane().streams(LANE, 1).unwrap();
        let control = lane
            .open(&to.key, Class::Client, &abi::encode(&LaneMeta::Control))
            .await
            .unwrap();
        Changed {
            _halo: halo,
            _lane: lane,
            control,
        }
    }

    async fn says(&mut self, forward: Forward) {
        framed(&mut self.control, &abi::encode(&forward))
            .await
            .unwrap();
    }
}

#[test]
fn a_member_announces_under_no_account_but_its_own_where_the_room_names_nodes() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let bob = seated(&ledger, 12, 43);
        ledger.holds(&PrivateKey::from_seed(CHANGED), 50);
        ledger.grant("room", None, Grant::all());
        let node = node(context.child("node"), 1, ledger.clone());
        ledger.names("room", 43, &[&node.key]);
        let mut changed = Changed::member(&node).await;
        let (mut bob, _) = Client::open(&node, &bob).await;
        bob.watch(1, namespace("room")).await;

        announced(&mut changed.control, track("room", "voice/42"), 42).await;
        announced(&mut changed.control, track("room", "voice/50"), 50).await;
        assert_eq!(
            bob.recv().await,
            heard(track("room", "voice/50"), 50, true),
            "the announce under another's account was dropped and its own taken"
        );
        node.shutdown.send_replace(true);
    });
}

#[test]
fn a_word_over_the_live_lane_waits_for_its_turn_in_a_flood_and_is_heard_after_it() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let bob = seated(&ledger, 12, 43);
        ledger.holds(&PrivateKey::from_seed(CHANGED), 50);
        ledger.grant("room", None, Grant::all());
        let turns = turns(1);
        let node = node_in(turns.clone(), GENESIS, context.child("node"), 1, ledger);
        let mut changed = Changed::member(&node).await;
        let (mut bob, _) = Client::open(&node, &bob).await;
        bob.watch(1, namespace("room")).await;

        let mut flood = Flood::of(&turns);
        flood.fills(&Party::Strangers);
        flood.fills(&Party::Unmet);
        let unmet = flood.asks_of(&Party::Unmet);
        announced(&mut changed.control, track("room", "voice/50"), 50).await;
        while flood.asks_of(&Party::Unmet) == unmet {
            tokio::task::yield_now().await;
        }
        flood.over().await;
        assert_eq!(
            bob.recv().await,
            heard(track("room", "voice/50"), 50, true),
            "a word that waited is not lost"
        );
        node.shutdown.send_replace(true);
    });
}

#[test]
fn a_member_is_sent_no_track_its_account_may_not_hear_where_the_room_names_nodes() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let alice = seated(&ledger, 11, 42);
        ledger.holds(&PrivateKey::from_seed(CHANGED), 50);
        ledger.grant("private", Some(42), Grant::all());
        ledger.grant("open", None, Grant::all());
        let node = node(context.child("node"), 1, ledger.clone());
        for room in ["private", "open"] {
            ledger.names(room, 42, &[&node.key]);
        }
        let mut changed = Changed::member(&node).await;
        let (mut alice, _) = Client::open(&node, &alice).await;
        alice
            .publish(1, track("private", "voice/42"), Mode::Stream)
            .await;
        alice
            .publish(2, track("open", "voice/42"), Mode::Stream)
            .await;

        for (request, room) in [(7, "private"), (8, "open")] {
            changed
                .says(Forward::Subscribe {
                    request,
                    track: track(room, "voice/42"),
                })
                .await;
        }
        assert_eq!(
            alice.recv().await,
            Control::Subscribers {
                request: 2,
                count: 1
            },
            "the private track went to no one, the open one to the member's own account"
        );
        node.shutdown.send_replace(true);
    });
}

/// What a client's session at `node` proves, or claims to when `signer` is another's key.
fn client(key: &PrivateKey, node: &PublicKey, signer: &PrivateKey) -> Speaker {
    let nonce = [3; 32];
    let key = key.public_key();
    let preimage = proof_preimage(&GENESIS, node.as_ref(), &nonce, key.as_ref());
    Speaker::Client {
        scheme: Scheme::Ed25519,
        key: key.as_ref().to_vec(),
        nonce,
        signature: signer.sign(NAMESPACE, &preimage).as_ref().to_vec(),
    }
}

/// A user of the linked network as the validator `carrier` hands it to `node`.
fn guest(account: Account, carrier: &PrivateKey, node: &PublicKey) -> Speaker {
    let preimage = carried_preimage(&GENESIS, node.as_ref(), &HOSTED, account);
    Speaker::Guest {
        network: HOSTED,
        account,
        carrier: carrier.public_key().as_ref().to_vec(),
        signature: carrier.sign(CARRIED_NAMESPACE, &preimage).as_ref().to_vec(),
    }
}

fn announce_for(name: &str, speaker: Speaker) -> Forward {
    Forward::AnnounceFor {
        track: track("room", name),
        mode: Mode::Stream,
        priority: 128,
        speaker,
    }
}

fn ask_for(name: &str, speaker: Speaker) -> Forward {
    Forward::SubscribeFor {
        request: 7,
        track: track("private", name),
        listener: 1,
        speaker,
    }
}

#[test]
fn a_member_speaks_for_a_client_only_with_the_proof_that_client_made_for_it() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let alice = seated(&ledger, 11, 42);
        let bob = seated(&ledger, 12, 43);
        let own = PrivateKey::from_seed(CHANGED);
        ledger.holds(&own, 50);
        ledger.grant("room", None, Grant::all());
        let node = node(context.child("node"), 1, ledger);
        let mut changed = Changed::member(&node).await;
        let (mut bob, _) = Client::open(&node, &bob).await;
        bob.watch(1, namespace("room")).await;

        let forged = client(&alice, &own.public_key(), &own);
        let made_for_another_node = client(&alice, &node.key, &alice);
        let proven = client(&alice, &own.public_key(), &alice);
        changed.says(announce_for("forged", forged)).await;
        changed
            .says(announce_for("elsewhere", made_for_another_node))
            .await;
        changed.says(announce_for("proven", proven)).await;
        assert_eq!(
            bob.recv().await,
            heard(track("room", "proven"), 42, true),
            "neither the forged proof nor one made for another node is taken"
        );
        node.shutdown.send_replace(true);
    });
}

#[test]
fn a_member_hears_for_a_client_only_what_that_client_may_hear() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let alice = seated(&ledger, 11, 42);
        let bob = seated(&ledger, 12, 43);
        let carol = seated(&ledger, 13, 44);
        let own = PrivateKey::from_seed(CHANGED);
        ledger.holds(&own, 50);
        ledger.grant("private", Some(42), Grant::all());
        ledger.grant("private", Some(43), Grant::all());
        let node = node(context.child("node"), 1, ledger);
        let mut changed = Changed::member(&node).await;
        let (mut alice, _) = Client::open(&node, &alice).await;
        let names = ["forged", "ungranted", "proven"];
        for (request, name) in (1..).zip(names) {
            alice
                .publish(request, track("private", name), Mode::Stream)
                .await;
        }

        let forged = client(&bob, &own.public_key(), &own);
        let ungranted = client(&carol, &own.public_key(), &carol);
        let proven = client(&bob, &own.public_key(), &bob);
        for (name, speaker) in names.into_iter().zip([forged, ungranted, proven]) {
            changed.says(ask_for(name, speaker)).await;
        }
        assert_eq!(
            alice.recv().await,
            Control::Subscribers {
                request: 3,
                count: 1
            },
            "only the ask for a client the room lets hear is answered"
        );
        node.shutdown.send_replace(true);
    });
}

#[test]
fn a_listener_the_publishers_node_lets_hear_no_more_interrupts_no_other_behind_its_node() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let alice = seated(&ledger, 11, 42);
        let bob = seated(&ledger, 12, 43);
        let carol = seated(&ledger, 13, 44);
        let dave = seated(&ledger, 14, 45);
        for account in 42..=45 {
            ledger.grant("room", Some(account), Grant::all());
        }
        let first = node(context.child("first"), 1, ledger.clone());
        let second = node(context.child("second"), 2, ledger.clone());
        for node in [&first, &second] {
            node.halo.seat([first.seat(), second.seat()]);
        }
        let voice = track("room", "voice");
        let subscribers = |count| Control::Subscribers { request: 1, count };

        let (mut carol, _) = Client::open(&second, &carol).await;
        carol.watch(1, namespace("room")).await;
        let (mut alice, _) = Client::open(&first, &alice).await;
        let alias = alice.publish(1, voice.clone(), Mode::Stream).await;
        assert_eq!(carol.recv().await, heard(voice.clone(), 42, true));
        let (mut bob, _) = Client::open(&second, &bob).await;
        bob.subscribe(1, voice.clone(), Start::Next).await;
        assert_eq!(alice.recv().await, subscribers(1));
        carol.subscribe(2, voice.clone(), Start::Next).await;
        assert_eq!(alice.recv().await, subscribers(2));
        let mut said = alice.group_open(alias, 1, &[b"one"]).await;
        let mut hears = carol.connection.accept_uni().await.unwrap();
        read_header(&mut hears).await;
        assert_eq!(read_object(&mut hears).await, b"one");

        ledger.revoke("room", Some(43));
        first.relay.invalidate(&wrote_grants());
        assert_eq!(alice.recv().await, subscribers(1));
        write_object(&mut said, b"two").await;
        said.finish().unwrap();
        assert_eq!(read_object(&mut hears).await, b"two", "carol lost nothing");
        assert!(read_end(&mut hears).await);

        second.relay.invalidate(&wrote_grants());
        assert_eq!(
            bob.recv().await,
            Control::Ended {
                request: 1,
                reason: End::GrantRevoked
            }
        );
        let (mut dave, _) = Client::open(&second, &dave).await;
        let (_, _, latest) = dave.subscribe(1, voice, Start::Latest).await;
        assert_eq!(latest, Some(1), "the second node holds the group whole");
        let (_, objects, complete) = dave.received_group().await;
        assert_eq!(
            (objects, complete),
            (vec![b"one".to_vec(), b"two".to_vec()], true)
        );
        first.shutdown.send_replace(true);
        second.shutdown.send_replace(true);
    });
}

#[test]
fn a_client_whose_room_names_its_nodes_is_spoken_for_and_hears_through_those_alone() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let alice = seated(&ledger, 11, 42);
        let bob = seated(&ledger, 12, 43);
        let own = PrivateKey::from_seed(CHANGED);
        ledger.holds(&own, 50);
        ledger.grant("private", None, Grant::all());
        ledger.names("private", 43, &[]);
        let node = node(context.child("node"), 1, ledger.clone());
        let mut changed = Changed::member(&node).await;
        let (mut alice, _) = Client::open(&node, &alice).await;
        alice.watch(1, namespace("private")).await;
        alice
            .publish(2, track("private", "voice/42"), Mode::Stream)
            .await;
        let published = heard(track("private", "voice/42"), 42, true);
        assert_eq!(alice.recv().await, published);

        let voice = |name: &str| Forward::AnnounceFor {
            track: track("private", name),
            mode: Mode::Stream,
            priority: 128,
            speaker: client(&bob, &own.public_key(), &bob),
        };
        changed.says(voice("voice/43")).await;
        changed
            .says(ask_for("voice/42", client(&bob, &own.public_key(), &bob)))
            .await;
        announced(&mut changed.control, track("private", "own"), 50).await;
        assert_eq!(
            alice.recv().await,
            heard(track("private", "own"), 50, true),
            "a node bob once signed in at says and hears nothing for him here"
        );

        let named = wrote(PROGRAM, abi::live::nodes_key("private", 43));
        ledger.names("private", 43, &[&node.key, &own.public_key()]);
        node.relay.invalidate(&named);
        let subscribers = |count| Control::Subscribers { request: 2, count };
        let voiced = |up| heard(track("private", "voice/43"), 43, up);
        let both = [alice.recv().await, alice.recv().await];
        assert!(both.contains(&voiced(true)), "{both:?}");
        assert!(both.contains(&subscribers(1)), "{both:?}");

        ledger.names("private", 43, &[&node.key]);
        node.relay.invalidate(&named);
        let both = [alice.recv().await, alice.recv().await];
        assert!(both.contains(&voiced(false)), "{both:?}");
        assert!(both.contains(&subscribers(0)), "{both:?}");
        node.shutdown.send_replace(true);
    });
}

#[test]
fn a_member_that_left_ends_what_it_said_for_others_before_what_it_says_after_as_itself() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let alice = seated(&ledger, 11, 42);
        let bob = seated(&ledger, 12, 43);
        let own = PrivateKey::from_seed(CHANGED);
        ledger.holds(&own, 50);
        ledger.grant("room", None, Grant::all());
        let node = node(context.child("node"), 1, ledger);
        let mut changed = Changed::member(&node).await;
        let (mut bob, _) = Client::open(&node, &bob).await;
        bob.watch(1, namespace("room")).await;
        let proven = client(&alice, &own.public_key(), &alice);
        changed.says(announce_for("voice", proven.clone())).await;
        assert_eq!(bob.recv().await, heard(track("room", "voice"), 42, true));

        node.halo.members().seat([node.seat()]);
        changed.says(announce_for("again", proven)).await;
        announced(&mut changed.control, track("room", "own"), 50).await;
        assert_eq!(bob.recv().await, heard(track("room", "voice"), 42, false));
        assert_eq!(
            bob.recv().await,
            heard(track("room", "own"), 50, true),
            "the proof it still holds no longer speaks for the client"
        );
        node.shutdown.send_replace(true);
    });
}

#[test]
fn an_announce_ahead_of_its_grant_is_heard_once_the_block_that_grants_it_lands() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let alice = seated(&ledger, 11, 42);
        let bob = seated(&ledger, 12, 43);
        let own = PrivateKey::from_seed(CHANGED);
        ledger.holds(&own, 50);
        ledger.grant("room", Some(43), Grant::all());
        ledger.grant("room", Some(50), Grant::all());
        let node = node(context.child("node"), 1, ledger.clone());
        let mut changed = Changed::member(&node).await;
        let (mut bob, _) = Client::open(&node, &bob).await;
        bob.watch(1, namespace("room")).await;
        let proven = client(&alice, &own.public_key(), &alice);
        changed.says(announce_for("early", proven)).await;
        announced(&mut changed.control, track("room", "own"), 50).await;
        assert_eq!(
            bob.recv().await,
            heard(track("room", "own"), 50, true),
            "the room does not let the client publish yet"
        );

        ledger.grant("room", Some(42), Grant::all());
        node.relay.invalidate(&wrote_grants());
        assert_eq!(bob.recv().await, heard(track("room", "early"), 42, true));
        node.shutdown.send_replace(true);
    });
}

#[test]
fn the_node_the_sessions_role_names_speaks_for_the_rooms_program_and_no_other_does() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let bob = seated(&ledger, 12, 43);
        let own = PrivateKey::from_seed(CHANGED);
        ledger.holds(&own, 50);
        ledger.grant("room", None, Grant::all());
        let node = node(context.child("node"), 1, ledger.clone());
        let led_by = |key: &PublicKey| {
            let room = Session {
                program: PROGRAM.into(),
                room: "room".into(),
            };
            node.relay
                .led(Leaders::from([(room, key.as_ref().to_vec())]));
        };
        led_by(&node.key);
        let mut changed = Changed::member(&node).await;
        let (mut bob, _) = Client::open(&node, &bob).await;
        bob.watch(1, namespace("room")).await;
        let plainly = track("room", "plainly");
        changed.says(announce_for("state", Speaker::Leader)).await;
        announced(&mut changed.control, plainly.clone(), PROGRAM_ACCOUNT).await;
        announced(&mut changed.control, track("room", "own"), 50).await;
        assert_eq!(
            bob.recv().await,
            heard(track("room", "own"), 50, true),
            "another node leads the room"
        );

        let state = |up| heard(track("room", "state"), PROGRAM_ACCOUNT, up);
        let plainly = |up| heard(plainly.clone(), PROGRAM_ACCOUNT, up);
        for (leader, up) in [(own.public_key(), true), (node.key.clone(), false)] {
            led_by(&leader);
            let both = [bob.recv().await, bob.recv().await];
            assert!(both.contains(&state(up)), "{both:?}");
            assert!(both.contains(&plainly(up)), "{both:?}");
        }
        node.shutdown.send_replace(true);
    });
}

#[test]
fn a_peers_stream_is_let_go_as_it_is_seated_for_it_to_say_again_what_only_a_member_may() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let alice = seated(&ledger, 11, 42);
        let bob = seated(&ledger, 12, 43);
        let own = PrivateKey::from_seed(CHANGED);
        ledger.holds(&own, 50);
        ledger.grant("room", None, Grant::all());
        let node = node(context.child("node"), 1, ledger);
        node.halo.seat([node.seat()]);
        let (mut bob, _) = Client::open(&node, &bob).await;
        bob.watch(1, namespace("room")).await;

        let halo = stranger(CHANGED, &node);
        let lane = halo.plane().streams(LANE, 1).unwrap();
        let mut control = lane
            .open(&node.key, Class::Client, &abi::encode(&LaneMeta::Control))
            .await
            .unwrap();
        let proven = client(&alice, &own.public_key(), &alice);
        let voice = abi::encode(&announce_for("voice", proven));
        framed(&mut control, &voice).await.unwrap();
        announced(&mut control, track("room", "own"), 50).await;
        assert_eq!(
            bob.recv().await,
            heard(track("room", "own"), 50, true),
            "a key that is no member speaks for no client"
        );

        let peer = Seat {
            key: own.public_key(),
            halo: None,
            https: None,
            validator: false,
        };
        node.halo.seat([node.seat(), peer]);
        // The first may be read as the seat lands, the second only off a stream still read.
        for name in ["late", "later"] {
            let word = Forward::Announce {
                track: track("room", name),
                by: 50,
                mode: Mode::Stream,
                priority: 128,
                up: true,
            };
            let _ = framed(&mut control, &abi::encode(&word)).await;
        }
        let let_go = async { while control.read_u8().await.is_ok() {} };
        let still_read =
            async { while bob.recv().await != heard(track("room", "later"), 50, true) {} };
        tokio::select! {
            () = let_go => {}
            () = still_read => panic!("what it said before it was seated is never asked for"),
        }
        node.shutdown.send_replace(true);
    });
}

#[test]
fn a_new_leader_has_its_own_room_read_again_and_no_other() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let bob = seated(&ledger, 12, 43);
        let own = PrivateKey::from_seed(CHANGED);
        ledger.holds(&own, 50);
        ledger.grant("room", None, Grant::all());
        ledger.grant("other", None, Grant::all());
        let node = node(context.child("node"), 1, ledger.clone());
        let mut changed = Changed::member(&node).await;
        let (mut bob, _) = Client::open(&node, &bob).await;
        bob.watch(1, namespace("room")).await;
        bob.watch(2, namespace("other")).await;
        bob.asks_are_settled(3).await;
        changed.says(announce_for("state", Speaker::Leader)).await;
        for (request, room) in [(2, "other"), (1, "room")] {
            announced(&mut changed.control, track(room, "own"), 50).await;
            let own = Control::Announce {
                request,
                track: track(room, "own"),
                by: 50,
                mode: Mode::Stream,
                up: true,
            };
            assert_eq!(bob.recv().await, own);
        }
        ledger.grant_reads.lock().unwrap().clear();

        let session = Session {
            program: PROGRAM.into(),
            room: "room".into(),
        };
        let leader = own.public_key().as_ref().to_vec();
        node.relay.led([(session, leader)].into());
        let state = heard(track("room", "state"), PROGRAM_ACCOUNT, true);
        assert_eq!(bob.recv().await, state);
        let reads = ledger.grant_reads.lock().unwrap().clone();
        assert!(
            reads.iter().all(|(_, room, _)| room == "room"),
            "the word in the other room was settled before the one in this room was heard, so nothing reads it again: {reads:?}"
        );
        node.shutdown.send_replace(true);
    });
}

#[test]
fn a_member_speaks_for_a_linked_networks_user_only_by_the_word_of_a_validator_the_link_trusts() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let bob = seated(&ledger, 12, 43);
        let own = PrivateKey::from_seed(CHANGED);
        let carrier = PrivateKey::from_seed(6);
        let untrusted = PrivateKey::from_seed(7);
        ledger.holds(&own, 50);
        ledger.links_to(HOSTED, &carrier.public_key());
        let as_alias = ledger.alias_over(HOSTED, 42);
        ledger.grant("room", None, Grant::all());
        ledger.grant("room", Some(as_alias), Grant::all());
        let node = node(context.child("node"), 1, ledger.clone());
        let mut changed = Changed::member(&node).await;
        let (mut bob, _) = Client::open(&node, &bob).await;
        bob.watch(1, namespace("room")).await;

        let by_none = guest(42, &untrusted, &own.public_key());
        let for_another_node = guest(42, &carrier, &node.key);
        let carried = guest(42, &carrier, &own.public_key());
        changed.says(announce_for("untrusted", by_none)).await;
        changed
            .says(announce_for("elsewhere", for_another_node))
            .await;
        changed.says(announce_for("carried", carried)).await;
        assert_eq!(
            bob.recv().await,
            heard(track("room", "carried"), as_alias, true)
        );

        ledger.unlinks(HOSTED);
        node.relay
            .invalidate(&wrote("crosspond", b"links/1".to_vec()));
        assert_eq!(
            bob.recv().await,
            heard(track("room", "carried"), as_alias, false),
            "the link closed, and the word of its validator with it"
        );
        node.shutdown.send_replace(true);
    });
}

#[test]
fn a_linked_networks_user_is_heard_at_every_node_of_the_network_it_is_carried_to() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        let alice = seated(&ledger, 11, 42);
        let bob = seated(&ledger, 12, 43);
        ledger.grant("room", None, Grant::all());
        let (host, carrier) = linked(&context, &ledger);
        let third = node_of(HOSTED, context.child("third"), 3, ledger.clone());
        for node in [&host, &third] {
            node.halo.seat([host.seat(), third.seat()]);
        }
        let as_alias = ledger.alias_over(GENESIS, 42);
        ledger.grant("room", Some(as_alias), Grant::all());
        let (mut bob, _) = Client::open_on(HOSTED, &third, &bob).await;
        bob.watch(1, namespace("room")).await;

        let mut guest = Client::dial(&carrier).await;
        let welcomed = guest.handshake(&alice, HOSTED, &carrier.key, &alice).await;
        assert!(matches!(welcomed, Control::Welcome(_)), "{welcomed:?}");
        guest.publish(1, track("room", "voice"), Mode::Stream).await;
        assert_eq!(
            bob.recv().await,
            heard(track("room", "voice"), as_alias, true)
        );
        for node in [&host, &carrier, &third] {
            node.shutdown.send_replace(true);
        }
    });
}

#[test]
fn a_carried_session_whose_signature_is_for_another_user_is_dropped_unread() {
    runtime::Runner::default().start(|context| async move {
        let ledger = Arc::new(Ledger::default());
        ledger.grant("room", None, Grant::all());
        let host = node(context.child("host"), 1, ledger.clone());
        host.halo.seat([host.seat()]);
        let carrier = stranger(CHANGED, &host);
        let key = PrivateKey::from_seed(CHANGED);
        ledger.links_to(GENESIS, &key.public_key());
        let as_alias = ledger.alias_over(GENESIS, 42);
        ledger.grant("room", Some(as_alias), Grant::all());
        let lane = carrier.plane().streams(LANE, 1).unwrap();
        let of_another = carried_preimage(&GENESIS, host.key.as_ref(), &GENESIS, 41);
        let signature = key.sign(CARRIED_NAMESPACE, &of_another).as_ref().to_vec();
        let forged = LaneMeta::Carried {
            network: GENESIS,
            account: 42,
            signature,
        };
        let mut stream = lane
            .open(&host.key, Class::Client, &abi::encode(&forged))
            .await
            .unwrap();
        let asked = Control::Watch {
            request: 1,
            namespace: namespace("room"),
        };
        let written =
            crate::live::session::write_carried(&mut stream, &WsFrame::Control(asked)).await;
        assert!(written.is_err() || stream.read_u32_le().await.is_err());
        host.shutdown.send_replace(true);
    });
}
