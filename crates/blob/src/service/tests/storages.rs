// The bodies no block reads: what a storage gives, what this node lets go of once a storage said it
// has it, what it brings back, and the page of older blobs a validator says next.

use abi::open::Open;
use abi::stowed::{HeldAs, Stowed, Unstowed};
use tokio::io::AsyncReadExt as _;

use super::*;
use crate::contract::storage::{
    Answer as Given, Ask as Asked, Kept as Held, Label, Page, Storage, Storages, Stowing as Pass,
};
use crate::service::stowing::{BROUGHT_AT_ONCE, Ended, Job, Jobs};
use crate::service::{Kinded, Local, Places, Says, Walked};

const BODIES: &str = "folder/bodies";
const NAS: Label = [1; 32];
/// The block every row in these tests is of.
const NOW: u64 = 4;
/// How a job ends that a storage did not answer.
const RESTS: Ended = Ended::Rests { after: None };

#[derive(Clone)]
struct State {
    storages: Storages,
    stowed: BTreeMap<abi::BlobId, Stowed>,
    unstowed: Vec<abi::BlobId>,
}

impl State {
    fn new(node: &Seat, copies: u32, unread: &[(abi::BlobId, u64)]) -> State {
        let nas = Storage {
            name: "nas".into(),
            label: NAS,
            program: "folder".into(),
            node: node.key.as_ref().to_vec(),
            lane: BODIES.into(),
        };
        let stowed = unread.iter().map(|(id, len)| (*id, unread_of(*len)));
        State {
            storages: Storages {
                copies,
                stowing: Some(Open::of(&Pass::Done { kinds: 1 })),
                storages: vec![(Open::of(&nas), None)],
            },
            stowed: stowed.collect(),
            unstowed: Vec::new(),
        }
    }
}

fn unread_of(len: u64) -> Stowed {
    Stowed {
        kind: "chunk".into(),
        len,
        since: NOW,
        holding: HeldAs::Unread,
    }
}

impl Places for State {
    fn storages(&self) -> Result<Storages, String> {
        Ok(self.storages.clone())
    }

    fn stowed(&self, id: &abi::BlobId) -> Result<(u64, Option<Stowed>), String> {
        Ok((NOW, self.stowed.get(id).cloned()))
    }

    fn walked(&self, after: Option<abi::BlobId>) -> Result<Walked, String> {
        let rows = self.stowed.iter().filter(|(id, _)| Some(**id) > after);
        Ok(Walked {
            height: NOW,
            stowed: rows.map(|(id, stowed)| (*id, stowed.clone())).collect(),
            last: None,
        })
    }

    fn unstowed(&self, _: Option<abi::BlobId>) -> Result<Kinded, String> {
        let kinds = || vec!["chunk".to_owned()];
        Ok((
            self.unstowed.iter().map(|id| (*id, kinds())).collect(),
            None,
        ))
    }

    fn kinds_unread(&self) -> Result<u64, String> {
        Ok(2)
    }
}

fn lanes() -> Vec<Lane> {
    let lane = |name: &str, id, cap| Lane {
        name: name.into(),
        id,
        cap,
        enabled: true,
        pinned: false,
        since: 0,
    };
    vec![
        lane(LANE, 0, Class::Critical),
        lane(BODIES, 1, Class::Client),
    ]
}

/// A storage's node, which answers every ask on its lane as `given` does.
fn storage(
    context: &runtime::Context,
    given: impl Fn(Asked) -> Given + Send + 'static,
) -> (Arc<Halo>, Seat) {
    let (halo, seat) = member(context, 1);
    halo.plane().lanes(lanes());
    let lane = halo.plane().streams_taking_relayed(BODIES, 8).unwrap();
    tokio::spawn(async move {
        while let Some(inbound) = lane.accept().await {
            let mut stream = inbound.stream;
            let mut ask = Vec::new();
            stream.read_to_end(&mut ask).await.unwrap();
            let ask = abi::decode::<Asked>(&ask).expect("a node asks in the storage's words");
            stream.write_all(&abi::encode(&given(ask))).await.unwrap();
            stream.shutdown().await.unwrap();
        }
    });
    (halo, seat)
}

struct World {
    service: Service,
    at: Seat,
    _storage: Arc<Halo>,
    _store: tempfile::TempDir,
}

/// A member beside a storage's node, before it is told what the network's state says.
fn world(context: &runtime::Context, given: impl Fn(Asked) -> Given + Send + 'static) -> World {
    let (storage, at) = storage(&context.child("storage"), given);
    let (asker, asker_seat) = member(&context.child("asker"), 2);
    asker.plane().lanes(lanes());
    for halo in [&storage, &asker] {
        halo.seat(vec![at.clone(), asker_seat.clone()]);
    }
    let dir = tempfile::tempdir().unwrap();
    let store = Blobs::open(dir.path()).unwrap();
    World {
        service: Service::start(asker, store, Vec::new(), Config::default()).unwrap(),
        at,
        _storage: storage,
        _store: dir,
    }
}

fn chunk(body: &[u8]) -> (abi::BlobId, Vec<u8>) {
    let framed = frame("chunk", body).unwrap();
    (id_of(abi::HashKind::Sha256, &framed).unwrap(), framed)
}

#[test]
fn a_body_this_node_has_not_is_read_from_a_storage_and_written_nowhere_here() {
    runtime::Runner::default().start(|context| async move {
        let (id, framed) = chunk(b"kept elsewhere");
        let body = framed.clone();
        let world = world(&context, move |ask| {
            assert_eq!(ask, Asked::Get(Held { id, since: NOW }));
            Given::Body(body.clone())
        });
        let state = State::new(&world.at, 1, &[(id, 14)]);
        let service = &world.service;
        service.place(Arc::new(state));
        assert_eq!(service.stored(id).await, Ok(Some(framed.clone())));
        assert!(!service.store().has(&id).unwrap());
        let entry = Entry::of(&framed).unwrap();
        assert_eq!(service.inner.local(&entry), Local::Matches, "held as such");
        let kept_by_members = Entry::of(&chunk(b"here").1).unwrap();
        assert_eq!(service.stored(kept_by_members.id).await, Ok(None));
        assert_eq!(service.inner.local(&kept_by_members), Local::Absent);
    });
}

#[test]
fn a_storage_that_gives_no_body_is_named_with_its_reason() {
    runtime::Runner::default().start(|context| async move {
        let (id, _) = chunk(b"kept elsewhere");
        let world = world(&context, |_| Given::Stopped("no key".into()));
        let state = State::new(&world.at, 1, &[(id, 14)]);
        world.service.place(Arc::new(state));
        let refused = world.service.stored(id).await.unwrap_err();
        assert_eq!(refused.reason, abi::reason::WRONG_STATE);
        assert!(
            refused
                .sentence
                .contains("the storage nas, which did not give it: stopped: no key"),
            "{refused:?}"
        );
    });
}

#[test]
fn a_body_is_let_go_of_once_the_storage_has_it_and_one_it_did_not_take_stays() {
    runtime::Runner::default().start(|context| async move {
        let (taken, taken_framed) = chunk(b"taken");
        let (refused, refused_framed) = chunk(b"refused");
        let world = world(&context, move |ask| {
            let Asked::Have { seen, blobs } = ask else {
                panic!("nothing is over and nobody reads: {ask:?}")
            };
            assert_eq!(seen, NOW);
            let took = |held: &Held| (held.id != taken).then(|| "too long".to_owned());
            Given::Each(blobs.iter().map(took).collect())
        });
        let service = &world.service;
        let store = service.store();
        store.write(&taken, &taken_framed).unwrap();
        store.write(&refused, &refused_framed).unwrap();
        let told = [taken, refused].map(|id| (id, Some(unread_of(7))));
        store.stows().wrote(NOW, &told).unwrap();
        let state = State::new(&world.at, 1, &[(taken, 7), (refused, 7)]);
        let network = state.storages.clone();
        let nas = network.storages[0].0.read().unwrap();
        // No bell is rung, so the service's own worker rests and this test is the one that works.
        assert!(service.inner.places.set(Arc::new(state)).is_ok());
        service.inner.weigh(&network).await.unwrap();
        assert!(!store.stows().let_go(&taken, NOW).unwrap());
        service.inner.fill(&nas).await;
        service.inner.weigh(&network).await.unwrap();
        assert!(store.stows().let_go(&taken, NOW).unwrap());
        assert!(store.retention().kept(&taken).unwrap());
        assert!(!store.stows().let_go(&refused, NOW).unwrap());
        assert!(!store.retention().kept(&refused).unwrap());
        let stowage = store.stows().stowage().unwrap();
        assert_eq!((stowage.here.blobs, stowage.gone.blobs), (1, 1));
        assert_eq!(stowage.storages[0].read().unwrap().unanswered, None);
    });
}

#[test]
fn a_custody_that_is_over_is_told_to_the_storage_until_it_answers() {
    runtime::Runner::default().start(|context| async move {
        let (id, _) = chunk(b"over");
        let works = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let answers = works.clone();
        let world = world(&context, move |ask| match ask {
            _ if !answers.load(std::sync::atomic::Ordering::Acquire) => {
                Given::Stopped("no key".into())
            }
            Asked::Drop { blobs, .. } => Given::Each(vec![None; blobs.len()]),
            other => panic!("the one body it had is over: {other:?}"),
        });
        let service = &world.service;
        let stows = service.store().stows();
        stows.wrote(NOW, &[(id, Some(unread_of(4)))]).unwrap();
        let state = State::new(&world.at, 1, &[(id, 4)]);
        let network = state.storages.clone();
        let nas = network.storages[0].0.read().unwrap();
        assert!(service.inner.places.set(Arc::new(state)).is_ok());
        service.inner.weigh(&network).await.unwrap();
        stows.wrote(NOW + 1, &[(id, None)]).unwrap();
        assert_eq!(service.inner.fill(&nas).await, RESTS);
        let over = vec![Held { id, since: NOW }];
        assert_eq!(stows.over(&NAS, None, 64).unwrap(), over);
        let unanswered = stows.stowage().unwrap().storages[0]
            .read()
            .unwrap()
            .unanswered;
        assert_eq!(unanswered, Some("stopped: no key".to_owned()));
        works.store(true, std::sync::atomic::Ordering::Release);
        assert_eq!(service.inner.fill(&nas).await, Ended::Done);
        assert_eq!(stows.over(&NAS, None, 64).unwrap(), Vec::new());
    });
}

/// Ends every job that runs, as the worker does.
async fn ended(jobs: &mut Jobs, service: &Service, network: &Storages) {
    while let Some(ended) = jobs.tasks.join_next().await {
        jobs.ended(&service.inner, network, ended);
    }
}

#[test]
fn a_storage_that_came_back_takes_what_waited_as_the_network_goes_on_and_nothing_new_came() {
    runtime::Runner::default().start(|context| async move {
        let (id, framed) = chunk(b"waits");
        let works = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let answers = works.clone();
        let world = world(&context, move |ask| match ask {
            _ if !answers.load(std::sync::atomic::Ordering::Acquire) => {
                Given::Stopped("no disk".into())
            }
            Asked::Have { blobs, .. } => Given::Each(vec![None; blobs.len()]),
            other => panic!("nothing is over and nobody reads: {other:?}"),
        });
        let service = &world.service;
        let store = service.store();
        store.write(&id, &framed).unwrap();
        let told = [(id, Some(unread_of(5)))];
        store.stows().wrote(NOW, &told).unwrap();
        let state = State::new(&world.at, 1, &[(id, 5)]);
        let network = state.storages.clone();
        assert!(service.inner.places.set(Arc::new(state)).is_ok());
        service.inner.weigh(&network).await.unwrap();
        let mut jobs = Jobs::default();
        jobs.anew(&service.inner, &network);
        ended(&mut jobs, service, &network).await;
        assert_eq!(jobs.resting, BTreeSet::from([Job::Ask(NAS)]));
        works.store(true, std::sync::atomic::Ordering::Release);
        jobs.go_on(&service.inner, &network);
        ended(&mut jobs, service, &network).await;
        assert_eq!(jobs.resting, BTreeSet::new());
        service.inner.weigh(&network).await.unwrap();
        assert!(store.stows().let_go(&id, NOW).unwrap());
    });
}

#[test]
fn a_storage_that_is_away_is_asked_for_a_page_of_bodies_at_a_time_and_for_each_in_its_turn() {
    runtime::Runner::default().start(|context| async move {
        let bodies: BTreeMap<abi::BlobId, Vec<u8>> = (0..2 * BROUGHT_AT_ONCE as u8 + 1)
            .map(|n| chunk(&[n]))
            .collect();
        let ids: Vec<abi::BlobId> = bodies.keys().copied().collect();
        let works = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let asked = Arc::new(std::sync::Mutex::new(BTreeSet::new()));
        let (answers, asks) = (works.clone(), asked.clone());
        let world = world(&context, move |ask| {
            let Asked::Get(held) = ask else {
                panic!("nothing else is due: {ask:?}")
            };
            asks.lock().unwrap().insert(held.id);
            match answers.load(std::sync::atomic::Ordering::Acquire) {
                true => Given::Body(bodies[&held.id].clone()),
                false => Given::Stopped("no disk".into()),
            }
        });
        let service = &world.service;
        let stows = service.store().stows();
        let told: Vec<_> = ids.iter().map(|id| (*id, Some(unread_of(1)))).collect();
        stows.wrote(NOW, &told).unwrap();
        let unread: Vec<_> = ids.iter().map(|id| (*id, 1)).collect();
        let state = State::new(&world.at, 0, &unread);
        let network = state.storages.clone();
        assert!(service.inner.places.set(Arc::new(state)).is_ok());
        service.inner.weigh(&network).await.unwrap();
        let mut from = None;
        for page in ids.chunks(BROUGHT_AT_ONCE) {
            let after = page.last().copied();
            let ended = service.inner.bring_back(from).await;
            assert_eq!(ended, Ended::Rests { after });
            let asked = std::mem::take(&mut *asked.lock().unwrap());
            assert_eq!(asked, page.iter().copied().collect());
            from = after;
        }
        assert_eq!(service.inner.bring_back(from).await, RESTS);
        assert_eq!(*asked.lock().unwrap(), BTreeSet::new());
        works.store(true, std::sync::atomic::Ordering::Release);
        assert_eq!(service.inner.bring_back(None).await, Ended::Done);
        assert_eq!(*asked.lock().unwrap(), ids.iter().copied().collect());
        assert_eq!(stows.missing(None, 1).unwrap(), Vec::new());
    });
}

#[test]
fn a_body_this_node_is_to_have_again_lands_from_the_storage() {
    runtime::Runner::default().start(|context| async move {
        let (id, framed) = chunk(b"back");
        let body = framed.clone();
        let works = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let answers = works.clone();
        let world = world(&context, move |ask| match ask {
            _ if !answers.load(std::sync::atomic::Ordering::Acquire) => {
                Given::Stopped("no disk".into())
            }
            Asked::Get(_) => Given::Body(body.clone()),
            other => panic!("nothing else is due: {other:?}"),
        });
        let service = &world.service;
        let stows = service.store().stows();
        stows.wrote(NOW, &[(id, Some(unread_of(4)))]).unwrap();
        let state = State::new(&world.at, 0, &[(id, 4)]);
        let network = state.storages.clone();
        assert!(service.inner.places.set(Arc::new(state)).is_ok());
        service.inner.weigh(&network).await.unwrap();
        assert_eq!(stows.missing(None, 8).unwrap(), vec![id]);
        let rests = Ended::Rests { after: Some(id) };
        assert_eq!(service.inner.bring_back(None).await, rests);
        assert_eq!(stows.missing(None, 8).unwrap(), vec![id]);
        works.store(true, std::sync::atomic::Ordering::Release);
        assert_eq!(service.inner.bring_back(None).await, Ended::Done);
        assert_eq!(service.store().framed(&id).unwrap(), Some(framed));
        assert_eq!(stows.missing(None, 8).unwrap(), Vec::new());
    });
}

#[test]
fn a_validator_says_the_next_page_as_it_found_it_and_looks_anew_where_another_found_it_otherwise() {
    runtime::Runner::default().start(|context| async move {
        let (halo, seat) = member(&context, 2);
        halo.seat(vec![seat.clone()]);
        let dir = tempfile::tempdir().unwrap();
        let store = Blobs::open(dir.path()).unwrap();
        let service = Service::start(halo, store, Vec::new(), Config::default()).unwrap();
        let (here, framed) = chunk(b"here");
        let (nowhere, _) = chunk(b"nowhere");
        let note = frame("note", b"here").unwrap();
        let of_another_kind = id_of(abi::HashKind::Sha256, &note).unwrap();
        service.store().write(&here, &framed).unwrap();
        service.store().write(&of_another_kind, &note).unwrap();
        let state = State {
            unstowed: vec![here, nowhere, of_another_kind],
            ..State::new(&seat, 1, &[])
        };
        assert!(service.inner.places.set(Arc::new(state)).is_ok());
        let stowing = &service.inner.stowing;
        let validators = [b"this".to_vec(), b"another".to_vec()];
        let due_now = || stowing.due(&validators);
        assert_eq!(due_now(), None, "not looked at yet");
        service.inner.get_ready(Some(Pass::Done { kinds: 2 })).await;
        assert_eq!(due_now(), None, "the last pass covered both kinds");
        let first = Pass::Past {
            after: None,
            kinds: 0,
        };
        service.inner.get_ready(Some(first)).await;
        let page = Page {
            after: None,
            last: None,
            kinds: 2,
            blobs: vec![Unstowed {
                id: here,
                kind: "chunk".into(),
                len: 4,
            }],
        };
        let says = Says::Stow(page.clone());
        let due = |posted| {
            Some(Due {
                says: says.clone(),
                posted,
            })
        };
        assert_eq!(due_now(), due(None));
        service.posted(&says, b"frame".to_vec());
        assert_eq!(due_now(), due(Some(b"frame".to_vec())));
        assert!(!stowing.heard(false, page.id()));
        assert!(
            !stowing.heard(true, here),
            "a page it found before this one"
        );
        assert!(due_now().is_some());
        assert!(
            stowing.heard(false, here),
            "another validator found another page"
        );
        assert_eq!(due_now(), None);
        service.inner.get_ready(Some(first)).await;
        assert_eq!(due_now(), due(None));
        assert!(!stowing.heard(true, page.id()));
        assert_eq!(due_now(), None, "a block has it said");
        assert!(stowing.heard(false, here));
        service.inner.get_ready(Some(first)).await;
        assert_eq!(due_now(), None, "this node found it so again");
        let left = &validators[..1];
        assert_eq!(stowing.due(left), due(None), "it may be enough by now");
        assert!(!stowing.heard(true, page.id()));
        assert_eq!(stowing.due(left), None);
        stowing.moved();
        assert_eq!(due_now(), None);
        service.inner.get_ready(Some(Pass::Done { kinds: 1 })).await;
        assert_eq!(due_now(), due(None), "a kind said since");
    });
}

#[test]
fn a_member_gives_one_whose_state_is_older_what_it_let_go_of_from_the_storage() {
    runtime::Runner::default().start(|context| async move {
        let (id, framed) = chunk(b"let go of");
        let body = framed.clone();
        let (storage, at) = storage(&context.child("storage"), move |_| {
            Given::Body(body.clone())
        });
        let (knows, knows_seat) = member(&context.child("knows"), 2);
        let (behind, behind_seat) = member(&context.child("behind"), 3);
        for halo in [&knows, &behind] {
            halo.plane().lanes(lanes());
        }
        for halo in [&storage, &knows, &behind] {
            halo.seat(vec![at.clone(), knows_seat.clone(), behind_seat.clone()]);
        }
        let dirs = [(); 3].map(|()| tempfile::tempdir().unwrap());
        let started = |halo: &Arc<Halo>, dir: &tempfile::TempDir, places: State| {
            let store = Blobs::open(dir.path()).unwrap();
            let service = Service::start(halo.clone(), store, Vec::new(), Config::default());
            let service = service.unwrap();
            assert!(service.inner.places.set(Arc::new(places)).is_ok());
            service
        };
        let older = || State::new(&at, 1, &[]);
        let _beside = started(&storage, &dirs[0], older());
        let _knows = started(&knows, &dirs[1], State::new(&at, 1, &[(id, 9)]));
        let behind = started(&behind, &dirs[2], older());
        let round = behind.inner.round(&id, None, Class::Critical).await;
        assert!(round.is_ok());
        assert_eq!(behind.store().framed(&id).unwrap(), Some(framed));
    });
}
