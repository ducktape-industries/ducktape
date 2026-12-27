// A blob a client is pulling when a block needs it: the block's fetch takes the pull over on its
// own task, at its own class, even when the client's task never runs again.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::future::Future as _;
use std::path::PathBuf;
use std::pin::pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context as Task, Waker};

use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::PrivateKey;
use commonware_runtime::{Runner as _, Supervisor as _, tokio as runtime};
use halo::{Class, Halo, Lane, Queues, Seat};

use tokio::io::AsyncWriteExt as _;
use tokio::sync::watch;

use super::{
    Answer, Ask, Config, Due, Kept, Parted, Says, Service, Source, TransferFailure, Turn,
    generation_path, read_answer, seed, write_answer,
};
use crate::contract::{Bundle, Custody, Entry, LANE, bundle_key};
use crate::{Blobs, Named, PIECE_BYTES, Tidier, frame, id_of};

mod fetching;
mod recovery;
mod storages;
mod transfers;

/// Answers from the store alone, as a node of a network that lists no storage.
async fn answer<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
    store: &Blobs,
    inbound: halo::Inbound<S>,
) -> Result<(), TransferFailure> {
    super::answer(store, inbound, |_| std::future::ready(None)).await
}

fn blobs_lane() -> Lane {
    Lane {
        name: LANE.into(),
        id: 0,
        cap: Class::Critical,
        enabled: true,
        pinned: false,
        since: 0,
    }
}

fn member(context: &runtime::Context, seed: u64) -> (Arc<Halo>, Seat) {
    let identity = PrivateKey::from_seed(seed);
    let key = identity.public_key();
    let config = halo::Config {
        egress_bytes_per_sec: None,
        udp: std::net::UdpSocket::bind("127.0.0.1:0").unwrap().into(),
        door: None,
        reach: halo::Https::shared(),
        queues: Queues::default(),
        admission: None,
        connections: Arc::default(),
        lanes: Some(vec![blobs_lane()]),
    };
    let halo = Arc::new(Halo::start(context, identity, config).unwrap());
    let seat = Seat {
        key,
        halo: Some(format!("localhost:{}", halo.udp().unwrap().port())),
        https: None,
        validator: true,
    };
    (halo, seat)
}

#[test]
fn a_critical_fetch_takes_over_a_client_pull_whose_task_never_runs_again() {
    let stalled = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let parked_on = stalled.handle().clone();
    runtime::Runner::default().start(|context| async move {
        let (holder, holder_seat) = member(&context.child("holder"), 1);
        let (asker, asker_seat) = member(&context.child("asker"), 2);
        for halo in [&holder, &asker] {
            halo.seat(vec![holder_seat.clone(), asker_seat.clone()]);
        }
        let held = tempfile::tempdir().unwrap();
        let store = Blobs::open(held.path()).unwrap();
        let framed = frame("code", b"taken over").unwrap();
        let id = id_of(abi::HashKind::Sha256, &framed).unwrap();
        store.write(&id, &framed).unwrap();
        let lane = holder
            .plane()
            .streams(LANE, Config::default().backlog.get())
            .unwrap();
        let fetched = tempfile::tempdir().unwrap();
        let service = Service::start(
            asker,
            Blobs::open(fetched.path()).unwrap(),
            Vec::new(),
            Config::default(),
        )
        .unwrap();
        let mut client = pin!(service.fetch(id, Class::Client).landed());
        let parked = {
            let _stalled = parked_on.enter();
            client.as_mut().poll(&mut Task::from_waker(Waker::noop()))
        };
        assert!(parked.is_pending(), "the client's pull is under way");
        let critical = service.fetch(id, Class::Critical).landed();
        let served = async {
            let mut asks = Vec::new();
            loop {
                let inbound = lane.accept().await.unwrap();
                if inbound.class == Class::Critical {
                    answer(&store, inbound).await.unwrap();
                    return asks.len();
                }
                asks.push(inbound);
            }
        };
        tokio::join!(critical, served);
        assert_eq!(service.store().framed(&id).unwrap(), Some(framed));
    });
    drop(stalled);
}

#[test]
fn a_client_pull_whose_request_is_dropped_mid_answer_runs_to_its_end_and_lands() {
    runtime::Runner::default().start(|context| async move {
        let (holder, holder_seat) = member(&context.child("holder"), 1);
        let (asker, asker_seat) = member(&context.child("asker"), 2);
        for halo in [&holder, &asker] {
            halo.seat(vec![holder_seat.clone(), asker_seat.clone()]);
        }
        let held = tempfile::tempdir().unwrap();
        let store = Blobs::open(held.path()).unwrap();
        let framed = frame("code", &vec![7u8; 3 << 20]).unwrap();
        let id = id_of(abi::HashKind::Sha256, &framed).unwrap();
        store.write(&id, &framed).unwrap();
        let lane = holder
            .plane()
            .streams(LANE, Config::default().backlog.get())
            .unwrap();
        let fetched = tempfile::tempdir().unwrap();
        let service = Service::start(
            asker,
            Blobs::open(fetched.path()).unwrap(),
            Vec::new(),
            Config::default(),
        )
        .unwrap();
        let mut landed = service.landed();
        let inbound = {
            let client = service.fetch(id, Class::Client).landed();
            tokio::select! {
                () = client => panic!("the client's fetch ends before any member answers"),
                inbound = lane.accept() => inbound.unwrap(),
            }
        };
        answer(&store, inbound).await.unwrap();
        landed.wait_for(|landed| *landed == 1).await.unwrap();
        service.inner.transfers.fetching_idle().await;
        assert_eq!(service.store().framed(&id).unwrap(), Some(framed));
        let counted = service.transfers().fetching;
        assert_eq!(counted.started, 1);
        assert_eq!(counted.completed, 1);
        assert_eq!(counted.cancelled, 0);
        assert_eq!(counted.in_flight, 0);
        service.fetch(id, Class::Critical).landed().await;
        assert_eq!(service.transfers().fetching, counted);
    });
}

#[test]
fn a_partial_file_an_earlier_process_left_is_resumed_and_leaves_nothing_behind() {
    runtime::Runner::default().start(|context| async move {
        let (holder, holder_seat) = member(&context.child("holder"), 1);
        let (asker, asker_seat) = member(&context.child("asker"), 2);
        for halo in [&holder, &asker] {
            halo.seat(vec![holder_seat.clone(), asker_seat.clone()]);
        }
        let held = tempfile::tempdir().unwrap();
        let store = Blobs::open(held.path()).unwrap();
        let framed = frame("code", b"resumed across a restart").unwrap();
        let id = id_of(abi::HashKind::Sha256, &framed).unwrap();
        store.write(&id, &framed).unwrap();
        let lane = holder
            .plane()
            .streams(LANE, Config::default().backlog.get())
            .unwrap();
        let fetched = tempfile::tempdir().unwrap();
        let earlier = Blobs::open(fetched.path()).unwrap();
        let partial = earlier.partial(&id).unwrap();
        let prefix = framed.len() / 2;
        std::fs::write(generation_path(&partial, 5), &framed[..prefix]).unwrap();
        let service = Service::start(asker, earlier, Vec::new(), Config::default()).unwrap();
        let critical = service.fetch(id, Class::Critical).landed();
        let served = async {
            let inbound = lane.accept().await.unwrap();
            answer(&store, inbound).await.unwrap();
        };
        tokio::join!(critical, served);
        assert_eq!(service.store().framed(&id).unwrap(), Some(framed));
        let partials = service.store().partials().unwrap();
        let left: Vec<_> = std::fs::read_dir(partials).unwrap().collect();
        assert!(left.is_empty(), "{left:?}");
    });
}

#[test]
fn a_start_removes_what_an_earlier_process_left_for_a_blob_the_store_holds() {
    runtime::Runner::default().start(|context| async move {
        let (asker, _) = member(&context.child("asker"), 2);
        let fetched = tempfile::tempdir().unwrap();
        let earlier = Blobs::open(fetched.path()).unwrap();
        let framed = frame("code", b"held before the restart").unwrap();
        let id = id_of(abi::HashKind::Sha256, &framed).unwrap();
        earlier.write(&id, &framed).unwrap();
        let partial = earlier.partial(&id).unwrap();
        std::fs::write(generation_path(&partial, 5), &framed[..4]).unwrap();
        std::fs::write(&partial, &framed[..2]).unwrap();
        let service = Service::start(asker, earlier, Vec::new(), Config::default()).unwrap();
        let partials = service.store().partials().unwrap();
        let left: Vec<_> = std::fs::read_dir(partials).unwrap().collect();
        assert!(left.is_empty(), "{left:?}");
        assert_eq!(service.store().framed(&id).unwrap(), Some(framed));
    });
}

#[test]
fn a_late_seed_takes_only_older_files_and_never_one_a_newer_owner_writes() {
    let dir = tempfile::tempdir().unwrap();
    let partial = dir.path().join("blob");
    let at = |generation| generation_path(&partial, generation);
    std::fs::write(at(2), b"ab").unwrap();
    std::fs::write(at(3), b"abcd").unwrap();
    let client = seed(&partial, 1, &HashSet::from([1])).unwrap();
    assert_eq!(client, at(1));
    assert!(
        !client.exists(),
        "nothing older than the client to seed from"
    );
    assert_eq!(std::fs::read(at(2)).unwrap(), b"ab");
    assert_eq!(std::fs::read(at(3)).unwrap(), b"abcd");
    let critical = seed(&partial, 4, &HashSet::from([3])).unwrap();
    assert_eq!(std::fs::read(&critical).unwrap(), b"abcd");
    assert_eq!(
        std::fs::read(at(3)).unwrap(),
        b"abcd",
        "a live owner's file is copied"
    );
    assert!(!at(2).exists(), "a gone owner's file is removed");
}

#[test]
fn a_seek_every_member_lacks_rests_until_a_member_relays_its_put_then_gathers_it() {
    runtime::Runner::default().start(|context| async move {
        let (holder, holder_seat) = member(&context.child("holder"), 1);
        let (asker, asker_seat) = member(&context.child("asker"), 2);
        for halo in [&holder, &asker] {
            halo.seat(vec![holder_seat.clone(), asker_seat.clone()]);
        }
        let held = tempfile::tempdir().unwrap();
        let store = Blobs::open(held.path()).unwrap();
        let framed = frame("part", b"sought").unwrap();
        let id = id_of(abi::HashKind::Sha256, &framed).unwrap();
        let lane = holder
            .plane()
            .streams(LANE, Config::default().backlog.get())
            .unwrap();
        let fetched = tempfile::tempdir().unwrap();
        let service = Service::start(
            asker,
            Blobs::open(fetched.path()).unwrap(),
            Vec::new(),
            Config::default(),
        )
        .unwrap();
        let mut landed = service.landed();
        let lacked = async {
            let inbound = lane.accept().await.unwrap();
            assert_eq!(inbound.class, Class::Client);
            assert_eq!(
                answer(&store, inbound).await,
                Err(TransferFailure::Unserved)
            );
        };
        let (sought, ()) = tokio::join!(service.seek(id), lacked);
        assert!(
            !sought,
            "no member gave the blob in the one round a seek asks"
        );
        assert!(!service.store().has(&id).unwrap());
        assert!(
            service.inner.state().wanted.next().is_none(),
            "every member lacks the blob: its want rests and no gatherer asks for it"
        );
        assert!(
            !service.seek(id).await,
            "a blob the node already wants is answered at once"
        );
        store.write(&id, &framed).unwrap();
        service.sent([id], &holder_seat.key, u64::MAX);
        let inbound = lane.accept().await.unwrap();
        assert_eq!(inbound.class, Class::Member);
        answer(&store, inbound).await.unwrap();
        landed.wait_for(|landed| *landed == 1).await.unwrap();
        assert_eq!(service.store().framed(&id).unwrap(), Some(framed));
        assert!(service.seek(id).await);
    });
}

#[test]
fn a_seek_a_member_answers_within_its_round_lands_the_blob() {
    runtime::Runner::default().start(|context| async move {
        let (holder, holder_seat) = member(&context.child("holder"), 1);
        let (asker, asker_seat) = member(&context.child("asker"), 2);
        for halo in [&holder, &asker] {
            halo.seat(vec![holder_seat.clone(), asker_seat.clone()]);
        }
        let held = tempfile::tempdir().unwrap();
        let store = Blobs::open(held.path()).unwrap();
        let framed = frame("part", b"given").unwrap();
        let id = id_of(abi::HashKind::Sha256, &framed).unwrap();
        store.write(&id, &framed).unwrap();
        let lane = holder
            .plane()
            .streams(LANE, Config::default().backlog.get())
            .unwrap();
        let fetched = tempfile::tempdir().unwrap();
        let service = Service::start(
            asker,
            Blobs::open(fetched.path()).unwrap(),
            Vec::new(),
            Config::default(),
        )
        .unwrap();
        let given = async {
            let inbound = lane.accept().await.unwrap();
            assert_eq!(inbound.class, Class::Client);
            answer(&store, inbound).await.unwrap();
        };
        let (sought, ()) = tokio::join!(service.seek(id), given);
        assert!(sought, "a member gave the blob within the seek's round");
        assert_eq!(service.store().framed(&id).unwrap(), Some(framed));
    });
}

fn quiet(context: &runtime::Context) -> (Service, tempfile::TempDir) {
    let (asker, _) = member(&context.child("asker"), 2);
    let fetched = tempfile::tempdir().unwrap();
    let store = Blobs::open(fetched.path()).unwrap();
    let service = Service::start(asker, store, Vec::new(), Config::default()).unwrap();
    (service, fetched)
}

fn partials_left(service: &Service) -> usize {
    let partials = service.store().partials().unwrap();
    std::fs::read_dir(partials).unwrap().count()
}

async fn made_whole(service: &Service, put: [u8; 32], framed: &[u8]) -> Parted {
    let entry = crate::contract::Entry::of(framed).unwrap();
    let entries = vec![entry];
    let half = framed.len() / 2;
    let mut first = &framed[..half];
    let held = service
        .stage_part(put, &entries, 0, &mut first, u64::MAX)
        .await
        .unwrap();
    assert!(matches!(held, Parted::Held(at) if at == half as u64));
    let mut rest = &framed[half..];
    service
        .stage_part(put, &entries, half as u64, &mut rest, u64::MAX)
        .await
        .unwrap()
}

async fn resumed(service: &Service, put: [u8; 32], framed: &[u8]) -> Parted {
    let entries = vec![crate::contract::Entry::of(framed).unwrap()];
    let mut nothing: &[u8] = &[];
    service
        .stage_part(put, &entries, 0, &mut nothing, u64::MAX)
        .await
        .unwrap()
}

#[test]
fn a_part_after_a_put_was_made_whole_answers_how_its_submit_ended() {
    runtime::Runner::default().start(|context| async move {
        let (service, _dir) = quiet(&context);
        let refusal = abi::Refusal::new("stale", "the pool refused it");
        let cases = [
            ([1; 32], b"taken".as_slice(), Some(Ok(()))),
            ([2; 32], b"refused".as_slice(), Some(Err(refusal.clone()))),
            ([3; 32], b"dropped".as_slice(), None),
        ];
        for (put, body, submitted) in cases {
            let framed = frame("output", body).unwrap();
            let Parted::Whole { settling, .. } = made_whole(&service, put, &framed).await else {
                panic!("the second part makes the put whole");
            };
            let dropped_unsettled = submitted.is_none();
            match submitted {
                Some(submitted) => settling.settle(submitted),
                None => drop(settling),
            }
            let Parted::Taken(settled) = resumed(&service, put, &framed).await else {
                panic!("a part for a whole put answers it taken");
            };
            match (put[0], settled) {
                (1, Ok(())) => {}
                (2, Err(answered)) => assert_eq!(answered, refusal),
                (3, Err(answered)) => assert!(dropped_unsettled, "{answered:?}"),
                (_, other) => panic!("put {put:?} answered {other:?}"),
            }
        }
    });
}

#[test]
fn a_part_from_an_offset_the_node_does_not_hold_answers_what_it_holds_and_writes_nothing() {
    runtime::Runner::default().start(|context| async move {
        let (service, _dir) = quiet(&context);
        let framed = frame("output", b"held up to its middle").unwrap();
        let entries = vec![crate::contract::Entry::of(&framed).unwrap()];
        let half = framed.len() / 2;
        let put = [4; 32];
        let mut first = &framed[..half];
        let held = service
            .stage_part(put, &entries, 0, &mut first, u64::MAX)
            .await
            .unwrap();
        assert!(matches!(held, Parted::Held(at) if at == half as u64));
        let garbage = vec![0xa5; framed.len() - 1];
        let mut stale = garbage.as_slice();
        let answered = service
            .stage_part(put, &entries, 1, &mut stale, u64::MAX)
            .await
            .unwrap();
        assert!(
            matches!(answered, Parted::Held(at) if at == half as u64),
            "a part from an offset the node does not hold answers what it holds"
        );
        let mut rest = &framed[half..];
        let whole = service
            .stage_part(put, &entries, half as u64, &mut rest, u64::MAX)
            .await
            .unwrap();
        assert!(
            matches!(whole, Parted::Whole { .. }),
            "the stale part wrote nothing, so the put is whole under its id"
        );
    });
}

#[test]
fn a_cut_after_every_named_byte_still_stages_and_submits_the_put_on_resume() {
    struct CutAfterTheBytes(std::io::Cursor<Vec<u8>>);

    impl tokio::io::AsyncRead for CutAfterTheBytes {
        fn poll_read(
            mut self: std::pin::Pin<&mut Self>,
            task: &mut Task<'_>,
            buf: &mut tokio::io::ReadBuf<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            let every_byte_read = self.0.position() == self.0.get_ref().len() as u64;
            if every_byte_read {
                let cut = std::io::Error::new(
                    std::io::ErrorKind::ConnectionReset,
                    "cut after the final byte",
                );
                return std::task::Poll::Ready(Err(cut));
            }
            std::pin::Pin::new(&mut self.0).poll_read(task, buf)
        }
    }

    runtime::Runner::default().start(|context| async move {
        let (service, _dir) = quiet(&context);
        let framed = frame("output", b"every byte arrived before the request was cut").unwrap();
        let entries = vec![crate::contract::Entry::of(&framed).unwrap()];
        let put = [5; 32];
        let mut cut = CutAfterTheBytes(std::io::Cursor::new(framed));
        let first = service
            .stage_part(put, &entries, 0, &mut cut, u64::MAX)
            .await;
        assert!(first.is_err(), "the upload's request was cut");
        let mut nothing: &[u8] = &[];
        let resumed = service
            .stage_part(put, &entries, 0, &mut nothing, u64::MAX)
            .await
            .unwrap();
        assert!(
            matches!(resumed, Parted::Whole { .. }),
            "a resume stages and submits a put whose every byte arrived"
        );
    });
}

#[test]
fn a_blob_names_what_the_node_lacks_of_its_open_bundle_in_the_order_it_was_put() {
    runtime::Runner::default().start(|context| async move {
        let (asker, _) = member(&context.child("asker"), 2);
        let dir = tempfile::tempdir().unwrap();
        let store = Blobs::open(dir.path()).unwrap();
        let framed: Vec<Vec<u8>> = (0..9u8).map(|n| frame("chunk", &[n]).unwrap()).collect();
        let entries: Vec<Entry> = framed
            .iter()
            .map(|framed| Entry::of(framed).unwrap())
            .collect();
        let bundle = Bundle {
            putter: 63,
            height: 1,
            blobs: entries.clone(),
            custody: Custody::Held { since: 1 },
        };
        let service = Service::start(asker, store, vec![(7, bundle)], Config::default()).unwrap();
        let page = vec![(entries[2].id, framed[2].clone())];
        assert_eq!(service.land(page, Named::Next, || {}).await.unwrap(), 1);
        let mut absent: Vec<_> = entries.iter().map(|entry| entry.id).collect();
        absent.remove(2);
        assert!(!absent.is_sorted(), "the ids' own order is another");
        assert_eq!(service.bundled(&entries[1].id).unwrap(), absent);
        let alone = id_of(abi::HashKind::Sha256, &frame("chunk", b"alone").unwrap()).unwrap();
        assert!(service.bundled(&alone).unwrap().is_empty());
        assert!(service.opened(&entries[0].id));
        assert!(!service.opened(&alone));
    });
}

#[test]
fn a_kept_blob_lands_under_its_id_and_leaves_no_partial() {
    runtime::Runner::default().start(|context| async move {
        let (service, _dir) = quiet(&context);
        let framed = frame("part", b"kept").unwrap();
        let id = id_of(abi::HashKind::Sha256, &framed).unwrap();
        let kept = service.inner.keep(id, framed.clone(), Class::Client).await;
        assert_eq!(kept, Ok(Kept::Landed));
        assert_eq!(service.store().framed(&id).unwrap(), Some(framed));
        assert_eq!(partials_left(&service), 0);
    });
}

#[test]
fn bytes_a_keep_offers_that_do_not_hash_to_the_id_are_refused_and_leave_nothing() {
    runtime::Runner::default().start(|context| async move {
        let (service, _dir) = quiet(&context);
        let id = id_of(abi::HashKind::Sha256, &frame("part", b"named").unwrap()).unwrap();
        let offered = frame("part", b"offered").unwrap();
        let kept = service.inner.keep(id, offered, Class::Client).await;
        assert_eq!(kept, Err("misnamed"));
        assert!(!service.store().has(&id).unwrap());
        assert_eq!(partials_left(&service), 0);
    });
}

#[test]
fn a_keep_leaves_a_blob_another_pull_owns_to_that_pull() {
    runtime::Runner::default().start(|context| async move {
        let (service, _dir) = quiet(&context);
        let framed = frame("part", b"pulled").unwrap();
        let id = id_of(abi::HashKind::Sha256, &framed).unwrap();
        let pulling = service.inner.turn(&id, Class::Client);
        assert!(matches!(pulling, Turn::Mine(_)));
        let kept = service.inner.keep(id, framed, Class::Client).await;
        assert_eq!(kept, Ok(Kept::Elsewhere));
        assert!(!service.store().has(&id).unwrap());
        assert_eq!(partials_left(&service), 0);
        drop(pulling);
    });
}

#[test]
fn a_page_lands_whoever_else_pulls_one_of_its_blobs_and_counts_what_this_node_lacked() {
    runtime::Runner::default().start(|context| async move {
        let (service, _dir) = quiet(&context);
        let page: Vec<(abi::BlobId, Vec<u8>)> = (0..3u8)
            .map(|n| frame("part", &[n]).unwrap())
            .map(|framed| (id_of(abi::HashKind::Sha256, &framed).unwrap(), framed))
            .collect();
        service.store().write(&page[0].0, &page[0].1).unwrap();
        let pulling = service.inner.turn(&page[1].0, Class::Client);
        let landings = service.landed();
        let landed = service
            .land(page.clone(), Named::Next, || {})
            .await
            .unwrap();
        assert_eq!((landed, *landings.borrow()), (2, 2));
        for (id, framed) in page {
            assert_eq!(service.store().framed(&id).unwrap(), Some(framed));
        }
        drop(pulling);
    });
}

#[test]
fn a_blob_that_lands_before_its_bundle_says_it_awaits_it_is_looked_at_all_the_same() {
    runtime::Runner::default().start(|context| async move {
        let (service, _dir) = quiet(&context);
        let framed = frame("part", b"between").unwrap();
        let entry = Entry::of(&framed).unwrap();
        let page = vec![(entry.id, framed)];
        service.land(page, Named::Next, || {}).await.unwrap();
        let bundle = Bundle {
            putter: 63,
            height: 1,
            blobs: vec![entry.clone()],
            custody: Custody::Receipted(Vec::new()),
        };
        let missed = BTreeSet::from([entry.id]);
        service.inner.state().track(7, bundle, missed);
        assert!(service.inner.state().landed().is_empty());
        service.inner.look_again(std::slice::from_ref(&entry));
        assert_eq!(service.inner.state().landed(), vec![(7, entry)]);
    });
}

struct Offered {
    moves: watch::Sender<u64>,
    framed: Vec<u8>,
    asked: std::sync::Mutex<Vec<abi::BlobId>>,
}

impl Source for Offered {
    async fn blob(&self, id: abi::BlobId) -> Result<Option<Vec<u8>>, &'static str> {
        self.asked.lock().unwrap().push(id);
        Ok(Some(self.framed.clone()))
    }

    fn moves(&self) -> watch::Receiver<u64> {
        self.moves.subscribe()
    }
}

#[test]
fn a_fetch_no_member_gives_takes_the_blob_from_its_source_after_one_round() {
    runtime::Runner::default().start(|context| async move {
        let (holder, holder_seat) = member(&context.child("holder"), 1);
        let (asker, asker_seat) = member(&context.child("asker"), 2);
        for halo in [&holder, &asker] {
            halo.seat(vec![holder_seat.clone(), asker_seat.clone()]);
        }
        let held = tempfile::tempdir().unwrap();
        let store = Blobs::open(held.path()).unwrap();
        let framed = frame("part", b"sourced").unwrap();
        let id = id_of(abi::HashKind::Sha256, &framed).unwrap();
        let lane = holder
            .plane()
            .streams(LANE, Config::default().backlog.get())
            .unwrap();
        let fetched = tempfile::tempdir().unwrap();
        let service = Service::start(
            asker,
            Blobs::open(fetched.path()).unwrap(),
            Vec::new(),
            Config::default(),
        )
        .unwrap();
        let source = Offered {
            moves: watch::Sender::default(),
            framed: framed.clone(),
            asked: std::sync::Mutex::default(),
        };
        let lacked = async {
            let inbound = lane.accept().await.unwrap();
            assert_eq!(inbound.class, Class::Critical);
            assert_eq!(
                answer(&store, inbound).await,
                Err(TransferFailure::Unserved)
            );
        };
        tokio::join!(
            service
                .fetch_or(id, Class::Critical, Some(&source))
                .landed(),
            lacked
        );
        assert_eq!(*source.asked.lock().unwrap(), vec![id]);
        assert_eq!(service.store().framed(&id).unwrap(), Some(framed));
        assert_eq!(partials_left(&service), 0);
    });
}

fn alone(context: &runtime::Context) -> (Service, tempfile::TempDir) {
    let (asker, asker_seat) = member(&context.child("asker"), 1);
    asker.seat(vec![asker_seat]);
    let dir = tempfile::tempdir().unwrap();
    let store = Blobs::open(dir.path()).unwrap();
    let service = Service::start(asker, store, Vec::new(), Config::default()).unwrap();
    (service, dir)
}

#[test]
fn a_fetch_from_its_source_ends_only_once_its_own_landing_has() {
    runtime::Runner::default().start(|context| async move {
        let (service, _dir) = alone(&context);
        let framed = frame("part", b"landing").unwrap();
        let id = id_of(abi::HashKind::Sha256, &framed).unwrap();
        let source = Offered {
            moves: watch::Sender::default(),
            framed: framed.clone(),
            asked: std::sync::Mutex::default(),
        };
        let landings = service.landed();
        let before = *landings.borrow();
        let gate = service.store().gate_copies();
        let copied = tokio::task::spawn_blocking(move || {
            gate.reached();
            gate
        });
        let mut fetching = pin!(
            service
                .fetch_or(id, Class::Critical, Some(&source))
                .landed()
        );
        let gate = tokio::select! {
            () = &mut fetching => panic!("the fetch ended while its landing was under way"),
            gate = copied => gate.unwrap(),
        };
        assert!(service.store().has(&id).unwrap());
        let polled = fetching.as_mut().poll(&mut Task::from_waker(Waker::noop()));
        assert!(
            polled.is_pending(),
            "the store holds the blob, though its landing is under way"
        );
        drop(gate);
        fetching.await;
        assert_eq!(service.store().framed(&id).unwrap(), Some(framed));
        assert_eq!(partials_left(&service), 0);
        assert_eq!(*landings.borrow(), before + 1);
    });
}

struct Silent {
    moves: watch::Sender<u64>,
    asked: tokio::sync::Notify,
}

impl Source for Silent {
    async fn blob(&self, _: abi::BlobId) -> Result<Option<Vec<u8>>, &'static str> {
        self.asked.notify_one();
        std::future::pending().await
    }

    fn moves(&self) -> watch::Receiver<u64> {
        self.moves.subscribe()
    }
}

#[test]
fn a_fetch_ends_once_another_brings_the_blob_its_source_never_answers_for() {
    runtime::Runner::default().start(|context| async move {
        let (service, _dir) = alone(&context);
        let framed = frame("part", b"brought").unwrap();
        let id = id_of(abi::HashKind::Sha256, &framed).unwrap();
        let source = Silent {
            moves: watch::Sender::default(),
            asked: tokio::sync::Notify::new(),
        };
        let brought = async {
            source.asked.notified().await;
            let page = vec![(id, framed.clone())];
            assert_eq!(service.land(page, Named::Next, || {}).await.unwrap(), 1);
        };
        tokio::join!(
            service
                .fetch_or(id, Class::Critical, Some(&source))
                .landed(),
            brought
        );
        assert_eq!(partials_left(&service), 0);
    });
}

struct Overtaken<'a> {
    service: &'a Service,
    framed: Vec<u8>,
    owning: std::sync::Mutex<Option<Turn>>,
    moves: watch::Sender<u64>,
}

impl Source for Overtaken<'_> {
    async fn blob(&self, id: abi::BlobId) -> Result<Option<Vec<u8>>, &'static str> {
        let owning = self.service.inner.turn(&id, Class::Critical);
        assert!(matches!(owning, Turn::Mine(_)));
        *self.owning.lock().unwrap() = Some(owning);
        Ok(Some(self.framed.clone()))
    }

    fn moves(&self) -> watch::Receiver<u64> {
        self.moves.subscribe()
    }
}

#[test]
fn a_fetch_ends_once_another_brings_the_blob_a_pull_that_goes_on_owns() {
    runtime::Runner::default().start(|context| async move {
        let (service, dir) = alone(&context);
        let framed = frame("part", b"owned").unwrap();
        let id = id_of(abi::HashKind::Sha256, &framed).unwrap();
        let source = Overtaken {
            service: &service,
            framed: framed.clone(),
            owning: std::sync::Mutex::default(),
            moves: watch::Sender::default(),
        };
        let mut fetching = pin!(
            service
                .fetch_or(id, Class::Critical, Some(&source))
                .landed()
        );
        let owned = async {
            while source.owning.lock().unwrap().is_none() {
                tokio::task::yield_now().await;
            }
        };
        tokio::select! {
            () = &mut fetching => panic!("nothing brought the blob yet"),
            () = owned => {}
        }
        let brought = dir.path().join("brought");
        std::fs::write(&brought, &framed).unwrap();
        service.store().adopt(&id, &brought).unwrap();
        fetching.await;
        assert_eq!(service.store().framed(&id).unwrap(), Some(framed));
    });
}

#[test]
fn bytes_a_source_offers_that_do_not_hash_to_the_id_are_refused_and_the_fetch_asks_again_once_the_source_moves()
 {
    runtime::Runner::default().start(|context| async move {
        let (holder, holder_seat) = member(&context.child("holder"), 1);
        let (asker, asker_seat) = member(&context.child("asker"), 2);
        for halo in [&holder, &asker] {
            halo.seat(vec![holder_seat.clone(), asker_seat.clone()]);
        }
        let held = tempfile::tempdir().unwrap();
        let store = Blobs::open(held.path()).unwrap();
        let framed = frame("part", b"named").unwrap();
        let id = id_of(abi::HashKind::Sha256, &framed).unwrap();
        let lane = holder
            .plane()
            .streams(LANE, Config::default().backlog.get())
            .unwrap();
        let fetched = tempfile::tempdir().unwrap();
        let service = Service::start(
            asker,
            Blobs::open(fetched.path()).unwrap(),
            Vec::new(),
            Config::default(),
        )
        .unwrap();
        let source = Offered {
            moves: watch::Sender::default(),
            framed: frame("part", b"offered").unwrap(),
            asked: std::sync::Mutex::default(),
        };
        let given_on_the_second_round = async {
            let inbound = lane.accept().await.unwrap();
            assert_eq!(
                answer(&store, inbound).await,
                Err(TransferFailure::Unserved)
            );
            store.write(&id, &framed).unwrap();
            source.moves.send_modify(|moves| *moves += 1);
            let inbound = lane.accept().await.unwrap();
            answer(&store, inbound).await.unwrap();
        };
        tokio::join!(
            service
                .fetch_or(id, Class::Critical, Some(&source))
                .landed(),
            given_on_the_second_round
        );
        assert_eq!(*source.asked.lock().unwrap(), vec![id]);
        assert_eq!(service.store().framed(&id).unwrap(), Some(framed));
        assert_eq!(partials_left(&service), 0);
    });
}

struct Unserving {
    moves: watch::Sender<u64>,
    asked: std::sync::Mutex<Vec<abi::BlobId>>,
}

impl Source for Unserving {
    async fn blob(&self, id: abi::BlobId) -> Result<Option<Vec<u8>>, &'static str> {
        self.asked.lock().unwrap().push(id);
        Ok(None)
    }

    fn moves(&self) -> watch::Receiver<u64> {
        self.moves.subscribe()
    }
}

#[test]
fn a_fetch_no_member_gives_and_its_source_does_not_serve_is_unheld_after_one_round() {
    runtime::Runner::default().start(|context| async move {
        let (holder, holder_seat) = member(&context.child("holder"), 1);
        let (asker, asker_seat) = member(&context.child("asker"), 2);
        for halo in [&holder, &asker] {
            halo.seat(vec![holder_seat.clone(), asker_seat.clone()]);
        }
        let held = tempfile::tempdir().unwrap();
        let store = Blobs::open(held.path()).unwrap();
        let framed = frame("part", b"released").unwrap();
        let id = id_of(abi::HashKind::Sha256, &framed).unwrap();
        let lane = holder
            .plane()
            .streams(LANE, Config::default().backlog.get())
            .unwrap();
        let fetching = tempfile::tempdir().unwrap();
        let service = Service::start(
            asker,
            Blobs::open(fetching.path()).unwrap(),
            Vec::new(),
            Config::default(),
        )
        .unwrap();
        let source = Unserving {
            moves: watch::Sender::default(),
            asked: std::sync::Mutex::default(),
        };
        let lacked = async {
            let inbound = lane.accept().await.unwrap();
            assert_eq!(
                answer(&store, inbound).await,
                Err(TransferFailure::Unserved)
            );
        };
        let mut fetching = service.fetch_or(id, Class::Critical, Some(&source));
        let (fetched, ()) = tokio::join!(fetching.next(), lacked);
        assert_eq!(fetched, super::Fetched::Unheld);
        assert_eq!(*source.asked.lock().unwrap(), vec![id]);
        assert!(!service.store().has(&id).unwrap());
        assert_eq!(partials_left(&service), 0);
    });
}

/// A source that drops its first request, and nothing about it changes after.
struct Dropping {
    moves: watch::Sender<u64>,
    framed: Vec<u8>,
    dropped: std::sync::atomic::AtomicBool,
}

impl Source for Dropping {
    async fn blob(&self, _: abi::BlobId) -> Result<Option<Vec<u8>>, &'static str> {
        match self.dropped.swap(true, std::sync::atomic::Ordering::SeqCst) {
            true => Ok(Some(self.framed.clone())),
            false => Err("source_dropped"),
        }
    }

    fn moves(&self) -> watch::Receiver<u64> {
        self.moves.subscribe()
    }
}

#[test]
fn a_fetch_whose_only_source_dropped_it_once_asks_again_as_the_network_goes_on() {
    runtime::Runner::default().start(|context| async move {
        let (asker, asker_seat) = member(&context.child("asker"), 1);
        asker.seat(vec![asker_seat]);
        let framed = frame("part", b"dropped once").unwrap();
        let id = id_of(abi::HashKind::Sha256, &framed).unwrap();
        let fetched = tempfile::tempdir().unwrap();
        let store = Blobs::open(fetched.path()).unwrap();
        let service = Service::start(asker, store, Vec::new(), Config::default()).unwrap();
        let source = Dropping {
            moves: watch::Sender::default(),
            framed: framed.clone(),
            dropped: std::sync::atomic::AtomicBool::default(),
        };
        let heard = service.heard();
        let blocks = async {
            loop {
                heard.went_on();
                tokio::task::yield_now().await;
            }
        };
        tokio::select! {
            () = service.fetch_or(id, Class::Critical, Some(&source)).landed() => {}
            () = blocks => {}
        }
        assert_eq!(service.store().framed(&id).unwrap(), Some(framed));
    });
}

struct CutAtTheEnd(std::io::Cursor<Vec<u8>>);

impl tokio::io::AsyncRead for CutAtTheEnd {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        task: &mut Task<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let every_byte_read = self.0.position() == self.0.get_ref().len() as u64;
        if every_byte_read {
            let cut = std::io::Error::new(std::io::ErrorKind::ConnectionReset, "cut");
            return std::task::Poll::Ready(Err(cut));
        }
        std::pin::Pin::new(&mut self.0).poll_read(task, buf)
    }
}

struct StallsAtTheEnd {
    bytes: std::io::Cursor<Vec<u8>>,
    stalled: Option<tokio::sync::oneshot::Sender<()>>,
}

impl tokio::io::AsyncRead for StallsAtTheEnd {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        task: &mut Task<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let every_byte_read = self.bytes.position() == self.bytes.get_ref().len() as u64;
        if every_byte_read {
            if let Some(stalled) = self.stalled.take() {
                let _ = stalled.send(());
            }
            return std::task::Poll::Pending;
        }
        std::pin::Pin::new(&mut self.bytes).poll_read(task, buf)
    }
}

/// Gives its bytes a few KiB at a time, as a line does.
struct Trickles<'a>(&'a [u8]);

impl tokio::io::AsyncRead for Trickles<'_> {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        _: &mut Task<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let few = self.0.len().min(4 << 10).min(buf.remaining());
        let (now, later) = self.0.split_at(few);
        buf.put_slice(now);
        self.0 = later;
        std::task::Poll::Ready(Ok(()))
    }
}

struct Wakes {
    count: AtomicUsize,
    waiting: Mutex<Waker>,
}

impl std::task::Wake for Wakes {
    fn wake(self: Arc<Self>) {
        self.count.fetch_add(1, Ordering::Relaxed);
        self.waiting.lock().unwrap().wake_by_ref();
    }
}

async fn counting_waits<T>(work: impl Future<Output = T>) -> (T, usize) {
    let wakes = Arc::new(Wakes {
        count: AtomicUsize::new(0),
        waiting: Mutex::new(Waker::noop().clone()),
    });
    let waker = Waker::from(wakes.clone());
    let mut work = pin!(work);
    let answered = std::future::poll_fn(|task| {
        *wakes.waiting.lock().unwrap() = task.waker().clone();
        work.as_mut().poll(&mut Task::from_waker(&waker))
    });
    let answered = answered.await;
    (answered, wakes.count.load(Ordering::Relaxed))
}

fn put_of(bodies: &[&str]) -> (Vec<Vec<u8>>, Vec<Entry>, Vec<u8>) {
    let framed: Vec<Vec<u8>> = bodies
        .iter()
        .map(|body| frame("output", body.as_bytes()).unwrap())
        .collect();
    let entries = framed
        .iter()
        .map(|framed| Entry::of(framed).unwrap())
        .collect();
    let body = framed.concat();
    (framed, entries, body)
}

fn staged_as_framed(service: &Service, framed: &[Vec<u8>]) -> bool {
    framed.iter().all(|framed| {
        let id = Entry::of(framed).unwrap().id;
        let uploads = service.inner.staged_uploads();
        let staged = uploads.get(&id).and_then(BTreeMap::last_key_value);
        staged.is_some_and(|(_, upload)| {
            std::fs::read(&upload.file.path).ok().as_ref() == Some(framed)
        })
    })
}

fn staging(service: &Service) -> PathBuf {
    let any = Entry::of(&frame("output", b"any").unwrap()).unwrap().id;
    let staged = service.store().staging(&any, 0).unwrap();
    staged.parent().unwrap().canonicalize().unwrap()
}

fn staged_files(service: &Service) -> usize {
    std::fs::read_dir(staging(service)).unwrap().count()
}

#[test]
fn a_part_cut_inside_an_entry_holds_every_byte_it_received_and_the_next_part_goes_on_from_there() {
    runtime::Runner::default().start(|context| async move {
        let (service, _dir) = quiet(&context);
        let (framed, entries, body) = put_of(&[
            "the first entry, whole in the first part",
            "the second entry, cut in its middle",
        ]);
        let cut_at = framed[0].len() + framed[1].len() / 2;
        let put = [6; 32];
        let mut cut = CutAtTheEnd(std::io::Cursor::new(body[..cut_at].to_vec()));
        let held = service
            .stage_part(put, &entries, 0, &mut cut, u64::MAX)
            .await
            .unwrap();
        assert!(
            matches!(held, Parted::Held(at) if at == cut_at as u64),
            "a cut part holds every byte it received"
        );
        let mut rest = &body[cut_at..];
        let whole = service
            .stage_part(put, &entries, cut_at as u64, &mut rest, u64::MAX)
            .await
            .unwrap();
        assert!(
            matches!(whole, Parted::Whole { .. }),
            "the rest makes the put whole"
        );
        assert!(
            staged_as_framed(&service, &framed),
            "each entry is staged as the bytes that arrived"
        );
    });
}

#[test]
fn an_upload_waits_for_its_disk_once_a_piece_however_few_bytes_its_line_brings_at_a_time() {
    runtime::Runner::default().start(|context| async move {
        let (service, _dir) = quiet(&context);
        let framed = frame("output", &vec![7; 2 * PIECE_BYTES as usize]).unwrap();
        let entries = [Entry::of(&framed).unwrap()];
        let pieces = framed.len().div_ceil(PIECE_BYTES as usize);
        let mut line = Trickles(&framed);
        let staging = service.stage(&entries, &mut line, u64::MAX);
        let (staged, waits) = counting_waits(staging).await;
        assert!(staged.is_ok());
        assert!(waits <= pieces, "{waits} waits for {pieces} pieces");
        let mut line = Trickles(&framed);
        let staging = service.stage_part([1; 32], &entries, 0, &mut line, u64::MAX);
        let (staged, waits) = counting_waits(staging).await;
        assert!(matches!(staged, Ok(Parted::Whole { .. })));
        assert!(waits <= pieces, "{waits} waits for {pieces} pieces");
    });
}

#[test]
fn a_part_another_request_takes_over_holds_every_byte_it_received() {
    runtime::Runner::default().start(|context| async move {
        let (service, _dir) = quiet(&context);
        let (framed, entries, body) = put_of(&["taken over in its middle"]);
        let half = body.len() / 2;
        let put = [10; 32];
        let (stalled, at_the_stall) = tokio::sync::oneshot::channel();
        let mut stalling = StallsAtTheEnd {
            bytes: std::io::Cursor::new(body[..half].to_vec()),
            stalled: Some(stalled),
        };
        let taken_over = service.stage_part(put, &entries, 0, &mut stalling, u64::MAX);
        let takes_over = async {
            at_the_stall.await.unwrap();
            let mut rest = &body[half..];
            let rest = service.stage_part(put, &entries, half as u64, &mut rest, u64::MAX);
            rest.await
        };
        let (held, whole) = tokio::join!(taken_over, takes_over);
        assert!(matches!(held, Ok(Parted::Held(at)) if at == half as u64));
        assert!(matches!(whole, Ok(Parted::Whole { .. })));
        assert!(staged_as_framed(&service, &framed));
    });
}

/// The staging files this process has open.
#[cfg(target_os = "linux")]
fn staging_open(service: &Service) -> usize {
    let folder = staging(service);
    std::fs::read_dir("/proc/self/fd")
        .unwrap()
        .filter_map(|open| std::fs::read_link(open.ok()?.path()).ok())
        .filter(|file| file.starts_with(&folder))
        .count()
}

#[cfg(target_os = "linux")]
#[test]
fn a_put_that_waits_for_its_next_part_keeps_no_file_open() {
    runtime::Runner::default().start(|context| async move {
        let (service, _dir) = quiet(&context);
        let (_, entries, body) = put_of(&["sent in parts by whoever holds a key"]);
        let mut first = &body[..body.len() / 2];
        let held = service
            .stage_part([5; 32], &entries, 0, &mut first, u64::MAX)
            .await
            .unwrap();
        assert!(matches!(held, Parted::Held(_)));
        assert_eq!(staging_open(&service), 0);
    });
}

#[test]
fn a_part_dropped_inside_an_entry_holds_the_put_to_its_last_whole_entry() {
    runtime::Runner::default().start(|context| async move {
        let (service, _dir) = quiet(&context);
        let (framed, entries, body) = put_of(&[
            "the first entry, staged whole",
            "the second entry, dropped in its middle",
        ]);
        let first_end = framed[0].len();
        let dropped_at = first_end + framed[1].len() / 2;
        let put = [7; 32];
        let (stalled, at_the_stall) = tokio::sync::oneshot::channel();
        let mut stalling = StallsAtTheEnd {
            bytes: std::io::Cursor::new(body[..dropped_at].to_vec()),
            stalled: Some(stalled),
        };
        tokio::select! {
            _ = service.stage_part(put, &entries, 0, &mut stalling, u64::MAX) => {
                panic!("a part whose body stalls does not end");
            }
            _ = at_the_stall => {}
        }
        let mut nothing: &[u8] = &[];
        let held = service
            .stage_part(put, &entries, 0, &mut nothing, u64::MAX)
            .await
            .unwrap();
        assert!(
            matches!(held, Parted::Held(at) if at == first_end as u64),
            "a dropped part loses the entry it ended inside"
        );
        let mut rest = &body[first_end..];
        let whole = service
            .stage_part(put, &entries, first_end as u64, &mut rest, u64::MAX)
            .await
            .unwrap();
        assert!(
            matches!(whole, Parted::Whole { .. }),
            "the resent entry makes the put whole"
        );
        assert!(
            staged_as_framed(&service, &framed),
            "both entries are staged as sent"
        );
    });
}

#[test]
fn parts_cut_anywhere_across_entries_stage_each_entry_as_it_completes() {
    runtime::Runner::default().start(|context| async move {
        let (service, _dir) = quiet(&context);
        let (framed, entries, body) =
            put_of(&["one", "two, whose header and body two parts split", "three"]);
        let total = body.len();
        let cuts = [0, 5, framed[0].len() + 3, total - 2, total];
        let put = [8; 32];
        for pair in cuts.windows(2) {
            let (from, to) = (pair[0], pair[1]);
            let mut part = &body[from..to];
            let answered = service
                .stage_part(put, &entries, from as u64, &mut part, u64::MAX)
                .await
                .unwrap();
            let last_part = to == total;
            match last_part {
                false => assert!(
                    matches!(answered, Parted::Held(at) if at == to as u64),
                    "the part {from}..{to} is held to its end"
                ),
                true => assert!(
                    matches!(answered, Parted::Whole { .. }),
                    "the last part makes the put whole"
                ),
            }
        }
        assert!(
            staged_as_framed(&service, &framed),
            "every entry is staged as sent"
        );
    });
}

#[test]
fn an_entry_whose_bytes_are_not_its_blob_refuses_the_put_and_unstages_what_it_held() {
    runtime::Runner::default().start(|context| async move {
        let (service, _dir) = quiet(&context);
        let (framed, entries, mut body) =
            put_of(&["named and staged", "named, but other bytes arrive"]);
        let last = body.len() - 1;
        body[last] ^= 0xff;
        let half = framed[0].len() + framed[1].len() / 2;
        let put = [9; 32];
        let mut first = &body[..half];
        let held = service
            .stage_part(put, &entries, 0, &mut first, u64::MAX)
            .await
            .unwrap();
        assert!(matches!(held, Parted::Held(at) if at == half as u64));
        assert!(
            staged_as_framed(&service, &framed[..1]),
            "the first entry is staged"
        );
        let mut rest = &body[half..];
        let refused = service
            .stage_part(put, &entries, half as u64, &mut rest, u64::MAX)
            .await;
        assert!(
            refused.is_err(),
            "bytes that are not the named blob are refused"
        );
        assert_eq!(
            staged_files(&service),
            0,
            "the refused put's staged entry goes"
        );
        let mut nothing: &[u8] = &[];
        let held = service
            .stage_part(put, &entries, half as u64, &mut nothing, u64::MAX)
            .await
            .unwrap();
        assert!(
            matches!(held, Parted::Held(0)),
            "a refused put starts again from its first byte"
        );
    });
}

#[test]
fn a_bundle_left_unsettled_and_how_far_the_walk_looked_are_kept_for_the_next_start() {
    runtime::Runner::default().start(|context| async move {
        let (asker, asker_seat) = member(&context.child("asker"), 2);
        asker.seat(vec![asker_seat]);
        let fetched = tempfile::tempdir().unwrap();
        let store = Blobs::open(fetched.path()).unwrap();
        let service = Service::start(asker, store.clone(), Vec::new(), Config::default()).unwrap();
        let (_, put, _) = put_of(&["lacked here"]);
        let held = Bundle {
            custody: Custody::Held { since: 1 },
            ..recorded(4, Vec::new())
        };
        let mut written = bundle_written(3, put);
        written.insert(bundle_key(4), Some(abi::encode(&held)));
        service.applied(1, &written).unwrap();
        let listed = store.unsettled().listed();
        assert_eq!(
            listed.numbers.into_iter().collect::<Vec<_>>(),
            vec![3],
            "the bundle the network holds and this node lacks nothing of is settled"
        );
        assert_eq!(listed.looked, None, "a bundle a block put moves no walk");
        assert_eq!(
            service.unlooked(),
            0,
            "a first start walks from the first bundle"
        );
        for n in 0..=4 {
            service.look(n, None);
        }
        assert_eq!(service.unlooked(), 5);
        service
            .applied(2, &BTreeMap::from([(bundle_key(3), None)]))
            .unwrap();
        let listed = store.unsettled().listed();
        assert!(listed.numbers.is_empty(), "a closed bundle leaves the list");
        assert_eq!(
            listed.looked,
            Some(4),
            "a block keeps how far the walk looked"
        );
        let (_, lacked, _) = put_of(&["looked at here"]);
        service.look(5, Some(recorded(5, lacked)));
        service.applied(3, &BTreeMap::new()).unwrap();
        let listed = store.unsettled().listed();
        assert_eq!(
            listed.numbers.into_iter().collect::<Vec<_>>(),
            vec![5],
            "a bundle the walk looks at and this node lacks a blob of is unsettled"
        );
        assert_eq!(listed.looked, Some(5));
    });
}

#[test]
fn a_listed_bundle_a_start_no_longer_finds_leaves_the_list_at_the_first_block() {
    runtime::Runner::default().start(|context| async move {
        let (asker, asker_seat) = member(&context.child("asker"), 2);
        asker.seat(vec![asker_seat]);
        let fetched = tempfile::tempdir().unwrap();
        let store = Blobs::open(fetched.path()).unwrap();
        store
            .unsettled()
            .settle(&BTreeMap::from([(7, true)]), Some(7))
            .unwrap();
        let service = Service::start(asker, store.clone(), Vec::new(), Config::default()).unwrap();
        service.applied(1, &BTreeMap::new()).unwrap();
        let listed = store.unsettled().listed();
        assert!(listed.numbers.is_empty());
        assert_eq!(listed.looked, Some(7));
        assert_eq!(
            service.unlooked(),
            8,
            "a start walks on past the last bundle it looked at"
        );
    });
}

fn recorded(n: u64, blobs: Vec<Entry>) -> Bundle {
    Bundle {
        putter: 14,
        height: n,
        blobs,
        custody: Custody::Receipted(Vec::new()),
    }
}

fn bundle_written(n: u64, blobs: Vec<Entry>) -> BTreeMap<Vec<u8>, Option<Vec<u8>>> {
    let bundle = recorded(n, blobs);
    BTreeMap::from([(bundle_key(n), Some(abi::encode(&bundle)))])
}

#[test]
fn a_staged_upload_its_bundle_names_lands_and_is_owed_while_every_gatherer_is_held() {
    runtime::Runner::default().start(|context| async move {
        let (holder, holder_seat) = member(&context.child("holder"), 1);
        let (asker, asker_seat) = member(&context.child("asker"), 2);
        for halo in [&holder, &asker] {
            halo.seat(vec![holder_seat.clone(), asker_seat.clone()]);
        }
        let lane = holder
            .plane()
            .streams(LANE, Config::default().backlog.get())
            .unwrap();
        let fetched = tempfile::tempdir().unwrap();
        let one_gatherer = Config {
            gatherers: std::num::NonZeroUsize::MIN,
            ..Config::default()
        };
        let service = Service::start(
            asker,
            Blobs::open(fetched.path()).unwrap(),
            Vec::new(),
            one_gatherer,
        )
        .unwrap();
        let mut landed = service.landed();
        let (_, held_back, _) = put_of(&["no member gives this"]);
        service.applied(1, &bundle_written(1, held_back)).unwrap();
        let unanswered = lane.accept().await.unwrap();
        let (_, staged, body) = put_of(&["a read's answer"]);
        service
            .stage(&staged, &mut body.as_slice(), u64::MAX)
            .await
            .unwrap();
        service
            .applied(2, &bundle_written(2, staged.clone()))
            .unwrap();
        landed.wait_for(|landed| *landed == 1).await.unwrap();
        assert!(service.store().has(&staged[0].id).unwrap());
        let owed = service.applied(3, &BTreeMap::new()).unwrap();
        let receipt = Due {
            says: Says::Receipt(2),
            posted: None,
        };
        assert_eq!(owed, vec![receipt]);
        drop(unanswered);
    });
}

/// Every gatherer is held by a blob no member gives, so what is counted is the block's adopter alone.
#[test]
fn the_uploads_a_block_names_are_adopted_by_one_thread_and_synced_once() {
    runtime::Runner::default().start(|context| async move {
        let (holder, holder_seat) = member(&context.child("holder"), 1);
        let (asker, asker_seat) = member(&context.child("asker"), 2);
        for halo in [&holder, &asker] {
            halo.seat(vec![holder_seat.clone(), asker_seat.clone()]);
        }
        let lane = holder
            .plane()
            .streams(LANE, Config::default().backlog.get())
            .unwrap();
        let fetched = tempfile::tempdir().unwrap();
        let one_gatherer = Config {
            gatherers: std::num::NonZeroUsize::MIN,
            ..Config::default()
        };
        let store = Blobs::open(fetched.path()).unwrap();
        let service = Service::start(asker, store, Vec::new(), one_gatherer).unwrap();
        let (_, held_back, _) = put_of(&["no member gives this"]);
        service.applied(1, &bundle_written(1, held_back)).unwrap();
        let unanswered = lane.accept().await.unwrap();
        let bodies: Vec<String> = (0..64).map(|n| format!("file chunk {n}")).collect();
        let bodies: Vec<&str> = bodies.iter().map(String::as_str).collect();
        let (_, staged, body) = put_of(&bodies);
        service
            .stage(&staged, &mut body.as_slice(), u64::MAX)
            .await
            .unwrap();
        let mut landed = service.landed();
        let before = service.store().syncs();
        let mut bundles = bundle_written(2, staged[..40].to_vec());
        bundles.extend(bundle_written(3, staged[24..].to_vec()));
        service.applied(2, &bundles).unwrap();
        landed.wait_for(|landed| *landed == 64).await.unwrap();
        assert_eq!(service.store().syncs() - before, 1);
        for entry in &staged {
            assert!(service.store().has(&entry.id).unwrap());
        }
        drop(unanswered);
    });
}

/// A block committed a state that names none of the released blobs, and the sweep ended.
fn swept_of(service: &Service, tidier: &Tidier, height: u64) {
    let retention = service.store().retention();
    retention.committed(height, Arc::new(|_: &[abi::BlobId]| Ok(BTreeSet::new())));
    tidier.wake();
    retention.swept();
}

/// The put's bundle lands at a height and the store has its one blob again, as it was uploaded.
async fn lands(service: &Service, height: u64, entry: &Entry, framed: &[u8]) {
    assert!(
        !service.store().has(&entry.id).unwrap(),
        "the sweep took the blob before its put landed"
    );
    assert!(
        staged_as_framed(service, &[framed.to_vec()]),
        "the upload is still there for the put"
    );
    let mut landed = service.landed();
    landed.mark_unchanged();
    let bundle = bundle_written(height, vec![entry.clone()]);
    service.applied(height, &bundle).unwrap();
    landed.changed().await.unwrap();
    let held = service.store().get(&entry.id).unwrap();
    assert!(held.is_some(), "the put's blob is in the store");
}

#[test]
fn a_blob_uploaded_again_before_the_sweep_takes_its_old_copy_lands_with_its_put() {
    runtime::Runner::default().start(|context| async move {
        let (service, _dir) = quiet(&context);
        let tidier = Tidier::spawn(service.store().clone(), |_, _| {}).unwrap();
        let (framed, entries, body) = put_of(&["let go of, then put again"]);
        let id = entries[0].id;
        service.store().write(&id, &framed[0]).unwrap();
        service.store().retention().keep(&[id], 1).unwrap();
        service
            .stage(&entries, &mut body.as_slice(), 100)
            .await
            .unwrap();
        swept_of(&service, &tidier, 1);
        lands(&service, 2, &entries[0], &framed[0]).await;
    });
}

#[test]
fn a_blob_uploaded_again_while_the_sweep_has_its_old_copy_in_hand_lands_with_its_put() {
    runtime::Runner::default().start(|context| async move {
        let (service, _dir) = quiet(&context);
        let tidier = Tidier::spawn(service.store().clone(), |_, _| {}).unwrap();
        let (framed, entries, body) = put_of(&["put again as it leaves"]);
        let id = entries[0].id;
        service.store().write(&id, &framed[0]).unwrap();
        service.store().retention().keep(&[id], 1).unwrap();
        let retention = service.store().retention();
        retention.committed(1, Arc::new(|_: &[abi::BlobId]| Ok(BTreeSet::new())));
        let gate = service.store().gate_sweeps();
        tidier.wake();
        gate.reached();
        service
            .stage(&entries, &mut body.as_slice(), 100)
            .await
            .unwrap();
        drop(gate);
        retention.swept();
        lands(&service, 2, &entries[0], &framed[0]).await;
    });
}

#[test]
fn an_upload_outlives_the_landing_and_the_release_of_an_earlier_put_of_the_same_blob() {
    runtime::Runner::default().start(|context| async move {
        let (service, _dir) = quiet(&context);
        let tidier = Tidier::spawn(service.store().clone(), |_, _| {}).unwrap();
        let (framed, entries, body) = put_of(&["named by two puts"]);
        for _ in 0..2 {
            service
                .stage(&entries, &mut body.as_slice(), 100)
                .await
                .unwrap();
        }
        lands(&service, 2, &entries[0], &framed[0]).await;
        service
            .applied(3, &BTreeMap::from([(bundle_key(2), None)]))
            .unwrap();
        let retention = service.store().retention();
        retention.keep(&[entries[0].id], 3).unwrap();
        swept_of(&service, &tidier, 3);
        lands(&service, 4, &entries[0], &framed[0]).await;
    });
}

#[test]
fn a_block_removes_no_upload_and_the_service_removes_the_spent_ones_by_itself() {
    runtime::Runner::default().start(|context| async move {
        let (service, _dir) = quiet(&context);
        let (_, whole, body) = put_of(&["staged whole and never put"]);
        service
            .stage(&whole, &mut body.as_slice(), 5)
            .await
            .unwrap();
        let (_, parted, body) = put_of(&["cut in its middle and never resumed"]);
        let half = body.len() / 2;
        let held = service
            .stage_part([1; 32], &parted, 0, &mut &body[..half], 5)
            .await
            .unwrap();
        assert!(matches!(held, Parted::Held(at) if at == half as u64));
        let mut unstaged = service.inner.unstaged.at.subscribe();
        {
            let _gate = service.inner.unstaged.gate.lock().unwrap();
            service.applied(5, &BTreeMap::new()).unwrap();
            assert_eq!(staged_files(&service), 2, "the block removed none");
        }
        unstaged.wait_for(|height| *height == 5).await.unwrap();
        assert_eq!(staged_files(&service), 0);
    });
}

#[test]
fn an_upload_that_arrives_while_a_gatherer_pulls_its_want_lands_and_is_owed() {
    runtime::Runner::default().start(|context| async move {
        let (holder, holder_seat) = member(&context.child("holder"), 1);
        let (asker, asker_seat) = member(&context.child("asker"), 2);
        for halo in [&holder, &asker] {
            halo.seat(vec![holder_seat.clone(), asker_seat.clone()]);
        }
        let lane = holder
            .plane()
            .streams(LANE, Config::default().backlog.get())
            .unwrap();
        let fetched = tempfile::tempdir().unwrap();
        let one_gatherer = Config {
            gatherers: std::num::NonZeroUsize::MIN,
            ..Config::default()
        };
        let service = Service::start(
            asker,
            Blobs::open(fetched.path()).unwrap(),
            Vec::new(),
            one_gatherer,
        )
        .unwrap();
        let mut landed = service.landed();
        let (_, late, body) = put_of(&["an upload after its bundle"]);
        service
            .applied(1, &bundle_written(1, late.clone()))
            .unwrap();
        let unanswered = lane.accept().await.unwrap();
        service
            .stage(&late, &mut body.as_slice(), u64::MAX)
            .await
            .unwrap();
        landed.wait_for(|landed| *landed == 1).await.unwrap();
        assert!(service.store().has(&late[0].id).unwrap());
        service.arrivals().notified().await;
        let receipt = Due {
            says: Says::Receipt(1),
            posted: None,
        };
        assert_eq!(service.owed(), vec![receipt.clone()], "with no block since");
        assert_eq!(service.owed(), Vec::new(), "said as it lands, once");
        let owed = service.applied(2, &BTreeMap::new()).unwrap();
        assert_eq!(owed, vec![receipt], "until a block has it");
        drop(unanswered);
    });
}

#[test]
fn a_bundle_rewritten_without_a_blob_or_deleted_ends_the_want_it_held_open() {
    runtime::Runner::default().start(|context| async move {
        let (asker, asker_seat) = member(&context.child("asker"), 2);
        asker.seat(vec![asker_seat]);
        let fetched = tempfile::tempdir().unwrap();
        let service = Service::start(
            asker,
            Blobs::open(fetched.path()).unwrap(),
            Vec::new(),
            Config::default(),
        )
        .unwrap();
        let (_, put, _) = put_of(&["released", "kept"]);
        let wanted = || {
            service
                .wanted()
                .unwrap()
                .into_iter()
                .collect::<BTreeSet<_>>()
        };
        service.applied(1, &bundle_written(1, put.clone())).unwrap();
        assert_eq!(wanted(), BTreeSet::from([put[0].id, put[1].id]));
        service
            .applied(2, &bundle_written(1, put[1..].to_vec()))
            .unwrap();
        assert_eq!(wanted(), BTreeSet::from([put[1].id]));
        service
            .applied(3, &BTreeMap::from([(bundle_key(1), None)]))
            .unwrap();
        assert!(wanted().is_empty());
    });
}

#[test]
fn a_readopted_state_without_a_bundle_ends_the_wants_it_held_open() {
    runtime::Runner::default().start(|context| async move {
        let (asker, asker_seat) = member(&context.child("asker"), 2);
        asker.seat(vec![asker_seat]);
        let fetched = tempfile::tempdir().unwrap();
        let service = Service::start(
            asker,
            Blobs::open(fetched.path()).unwrap(),
            Vec::new(),
            Config::default(),
        )
        .unwrap();
        let (_, put, _) = put_of(&["deleted with its bundle", "kept"]);
        let wanted = || {
            service
                .wanted()
                .unwrap()
                .into_iter()
                .collect::<BTreeSet<_>>()
        };
        service
            .applied(1, &bundle_written(1, put[..1].to_vec()))
            .unwrap();
        service
            .applied(1, &bundle_written(2, put[1..].to_vec()))
            .unwrap();
        assert_eq!(wanted(), BTreeSet::from([put[0].id, put[1].id]));
        service
            .readopted(5, vec![(2, recorded(2, put[1..].to_vec()))])
            .unwrap();
        assert_eq!(wanted(), BTreeSet::from([put[1].id]));
    });
}

#[test]
fn a_stream_cut_after_some_bytes_resumes_from_them_in_the_same_round_and_lands() {
    runtime::Runner::default().start(|context| async move {
        let (holder, holder_seat) = member(&context.child("holder"), 1);
        let (asker, asker_seat) = member(&context.child("asker"), 2);
        for halo in [&holder, &asker] {
            halo.seat(vec![holder_seat.clone(), asker_seat.clone()]);
        }
        let held = tempfile::tempdir().unwrap();
        let store = Blobs::open(held.path()).unwrap();
        let framed = frame("part", &[7u8; 4096]).unwrap();
        let id = id_of(abi::HashKind::Sha256, &framed).unwrap();
        store.write(&id, &framed).unwrap();
        let lane = holder
            .plane()
            .streams(LANE, Config::default().backlog.get())
            .unwrap();
        let fetched = tempfile::tempdir().unwrap();
        let service = Service::start(
            asker,
            Blobs::open(fetched.path()).unwrap(),
            Vec::new(),
            Config::default(),
        )
        .unwrap();
        let half = framed.len() / 2;
        let served = async {
            let mut stream = lane.accept().await.unwrap().stream;
            let len = framed.len() as u64;
            write_answer(&mut stream, &Answer::Have { len })
                .await
                .unwrap();
            stream.write_all(&framed[..half]).await.unwrap();
            stream.shutdown().await.unwrap();
            let resumed = lane.accept().await.unwrap();
            let ask: Ask = abi::decode(&resumed.meta).unwrap();
            assert_eq!(
                ask.offset, half as u64,
                "the second ask resumes from the bytes the first gave"
            );
            answer(&store, resumed).await.unwrap();
        };
        let (sought, ()) = tokio::join!(service.seek(id), served);
        assert!(
            sought,
            "a member that answered Have and was cut is asked again within the round"
        );
        assert_eq!(service.store().framed(&id).unwrap(), Some(framed));
    });
}

#[tokio::test]
async fn an_answer_reads_back_and_a_longer_one_is_refused_on_its_length_alone() {
    let longest = Answer::Have { len: u64::MAX };
    let mut wire = Vec::new();
    write_answer(&mut wire, &longest).await.unwrap();
    assert_eq!(wire.len(), size_of::<u32>() + super::ANSWER_BYTES);
    assert_eq!(read_answer(&mut wire.as_slice()).await, Ok(longest));
    let claimed = u32::MAX.to_le_bytes();
    assert_eq!(read_answer(&mut claimed.as_slice()).await, Err("malformed"));
}

#[test]
fn a_member_whose_stream_broke_before_a_byte_is_not_one_that_lacks_the_blob() {
    runtime::Runner::default().start(|context| async move {
        let (holder, holder_seat) = member(&context.child("holder"), 1);
        let (asker, asker_seat) = member(&context.child("asker"), 2);
        for halo in [&holder, &asker] {
            halo.seat(vec![holder_seat.clone(), asker_seat.clone()]);
        }
        let framed = frame("part", b"held, and cut before its first byte").unwrap();
        let id = id_of(abi::HashKind::Sha256, &framed).unwrap();
        let lane = holder
            .plane()
            .streams(LANE, Config::default().backlog.get())
            .unwrap();
        let fetched = tempfile::tempdir().unwrap();
        let service = Service::start(
            asker,
            Blobs::open(fetched.path()).unwrap(),
            Vec::new(),
            Config::default(),
        )
        .unwrap();
        let cut = async {
            let mut inbound = lane.accept().await.unwrap();
            let len = framed.len() as u64;
            write_answer(&mut inbound.stream, &Answer::Have { len })
                .await
                .unwrap();
            inbound.stream.shutdown().await.unwrap();
        };
        let (sought, ()) = tokio::join!(service.seek(id), cut);
        assert!(!sought);
        service.inner.wake(&super::Wake::Member(&holder_seat.key));
        let again = lane.accept().await.unwrap();
        let ask: Ask = abi::decode(&again.meta).unwrap();
        assert_eq!(
            ask.id, id,
            "a change of that member's link asks for the blob again"
        );
    });
}

#[test]
fn a_blob_found_damaged_is_fetched_again_from_a_member_that_holds_it() {
    runtime::Runner::default().start(|context| async move {
        let (holder, holder_seat) = member(&context.child("holder"), 1);
        let (asker, asker_seat) = member(&context.child("asker"), 2);
        for halo in [&holder, &asker] {
            halo.seat(vec![holder_seat.clone(), asker_seat.clone()]);
        }
        let framed = frame("part", b"flipped on one disk, whole on another").unwrap();
        let id = id_of(abi::HashKind::Sha256, &framed).unwrap();
        let held = tempfile::tempdir().unwrap();
        let store = Blobs::open(held.path()).unwrap();
        store.write(&id, &framed).unwrap();
        let _holding = Service::start(holder, store, Vec::new(), Config::default()).unwrap();
        let damaged = tempfile::tempdir().unwrap();
        let store = Blobs::open(damaged.path()).unwrap();
        store.write(&id, &framed).unwrap();
        let service = Service::start(asker, store, Vec::new(), Config::default()).unwrap();
        let mut landed = service.landed();
        service.store().damage(&id);
        let read = service.store().framed(&id).unwrap();
        assert!(
            read.is_none_or(|read| read == framed),
            "a read that found the damage answers nothing false"
        );
        landed.wait_for(|landed| *landed == 1).await.unwrap();
        assert_eq!(service.store().framed(&id).unwrap(), Some(framed));
    });
}
