use std::sync::Arc;
use std::sync::Mutex as Told;

use abi::{BlobId, Refusal};
use axum::extract::ws::{Message, WebSocketUpgrade};
use axum::routing::get;
use chain_frame::finalized::{Anchor, validators_of};
use commonware_consensus::simplex::scheme::ed25519::Scheme;
use commonware_consensus::simplex::types::{Finalization, Finalize, Proposal};
use commonware_consensus::types::{Epoch, Round, View};
use commonware_cryptography::sha256;
use commonware_parallel::Sequential;
use commonware_runtime::{Runner as _, Supervisor as _, tokio as runtime};
use commonware_utils::iter::NonEmpty;
use fixture_valset::Op;
use futures::Stream;
use light::{Followed, Trust};
use node::{Node, Steady};
use node_client::BlobsHeld;
use statesync::{AnswerBounds, Held, Holds, Published, Unplaced};
use tokio::sync::{Mutex, Notify};

use super::*;
use crate::view::tests::{NETWORK, TIME, genesis, next_block};
use crate::wire::{PeerStatus, Status, route};

const EPOCH_LENGTH: u64 = 2;
const CLOSES_THE_FIRST_EPOCH: u64 = 1;

type Ctx = Steady<runtime::Context>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Asked {
    Head(u64),
    Codes,
    Seat,
    Hold,
}

struct Network {
    node: Mutex<Node<Ctx>>,
    holds: Holds<Ctx>,
    founder: PrivateKey,
    newcomer: PrivateKey,
    answers_its_own_alone: bool,
    asked: Told<Vec<Asked>>,
}

/// A network whose epoch closes as soon as a newcomer waits for its seat.
#[derive(Clone)]
struct Source(Arc<Network>);

fn unauthorized() -> Refusal {
    Refusal::new(reason::UNAUTHORIZED, "not one of this network's")
}

fn enrolling() -> Op {
    Op::Enroll {
        address: None,
        halo: "v1:2".to_owned(),
        invite: None,
    }
}

fn seated_in(node: &Node<Ctx>, key: &PrivateKey) -> Option<u64> {
    let height = node.tip().unwrap().height;
    let epoch = (height + 1) / EPOCH_LENGTH;
    let members = node.epoch_members(epoch).unwrap().unwrap();
    let key = key.public_key();
    let is_seated = members.iter().any(|member| member.key == key.as_ref());
    is_seated.then_some(height)
}

impl Source {
    async fn at(context: &Ctx, dir: &std::path::Path, closed: bool) -> Source {
        let [founder, newcomer] = [1, 3].map(PrivateKey::from_seed);
        let found = Node::found(context.child("node"), "source", dir, genesis(&founder));
        let (node, ..) = found.await.unwrap();
        Source(Arc::new(Network {
            node: Mutex::new(node),
            holds: Holds::default(),
            founder,
            newcomer,
            answers_its_own_alone: closed,
            asked: Told::default(),
        }))
    }

    async fn block(&self, sent: &[(&PrivateKey, Op)]) {
        next_block(&mut *self.0.node.lock().await, sent).await;
    }

    async fn enrolls_the_newcomer(&self) {
        self.block(&[(&self.0.newcomer, enrolling())]).await;
    }

    fn told(&self, asked: Asked) {
        self.0.asked.lock().unwrap().push(asked);
    }

    async fn published(&self) -> Arc<Published<Ctx>> {
        let node = self.0.node.lock().await;
        let tip = node.tip().unwrap();
        let validators = validators_of(&[self.0.founder.public_key().as_ref().to_vec()]).unwrap();
        let scheme = Scheme::signer(NETWORK, validators, self.0.founder.clone()).unwrap();
        let round = Round::new(Epoch::new(tip.height / EPOCH_LENGTH), View::new(tip.height));
        let parent = View::new(tip.height - 1);
        let proposal = Proposal::new(round, parent, sha256::Digest(tip.id));
        let vote = Finalize::sign(&scheme, proposal).unwrap();
        let votes = NonEmpty::try_new([vote].into_iter()).unwrap();
        let certificate = Finalization::from_owned_finalizes(&scheme, votes, &Sequential);
        let anchor = Anchor::Finalized(certificate.unwrap());
        Arc::new(Published::of(&node, Some(anchor)).unwrap())
    }

    async fn joined(&self, context: Ctx, home: &std::path::Path) -> Joined<Ctx> {
        let descriptor = Descriptor {
            network: String::from_utf8(NETWORK.to_vec()).unwrap(),
            time: TIME,
            block_time_ms: 1_000,
        };
        let (workspace, key) = (Workspace::at(home), self.0.newcomer.clone());
        let source = self.clone();
        let joining = joined(context, &workspace, &descriptor, &key, source, || Unplaced);
        joining.await.unwrap()
    }
}

impl Seats for Source {
    async fn seat(&self) -> Result<Option<u64>> {
        Ok(seated_in(&*self.0.node.lock().await, &self.0.newcomer))
    }

    async fn seated(&self) -> Result<u64> {
        self.told(Asked::Seat);
        loop {
            if let Some(height) = self.seat().await? {
                return Ok(height);
            }
            self.block(&[]).await;
        }
    }
}

impl Exchange for Source {
    type Error = Error;

    async fn exchange(&self, request: Request) -> Result<Response> {
        let is_kept_out = self.0.answers_its_own_alone && self.seat().await?.is_none();
        if is_kept_out {
            return Ok(Response::Refused(unauthorized()));
        }
        let published = self.published().await;
        let bounds = AnswerBounds::default();
        let served = statesync::serve(&published, &self.0.holds, request, bounds).await;
        Ok(statesync::anchored(served, &*published).await)
    }

    async fn hold(&self, past: Option<u64>) -> Result<Held> {
        let published = self.published().await;
        let height = published.tip().height;
        assert!(past.is_none_or(|past| height > past), "{height} is seated");
        self.told(Asked::Head(height));
        let (served, hold) = statesync::held(published.clone(), &self.0.holds);
        let number = Some(hold.number());
        let head = statesync::anchored(served, &*published).await;
        let ending: statesync::Ending = Box::pin(async move {
            let _hold = hold;
            futures::future::pending::<()>().await
        });
        Ok(Held {
            head,
            hold: number,
            ending,
        })
    }

    fn stream_blobs(&self, ids: Vec<BlobId>) -> impl Stream<Item = Result<Option<Vec<u8>>>> + Send {
        self.told(Asked::Codes);
        let source = self.clone();
        futures::stream::iter(ids).then(move |id| {
            let source = source.clone();
            async move {
                let node = source.0.node.lock().await;
                Ok(node.host().blob(&id, node.now()).await?)
            }
        })
    }

    async fn trusted(&self) -> Result<Followed> {
        let trust = Trust {
            network: String::from_utf8(NETWORK.to_vec()).unwrap(),
            epoch_length: EPOCH_LENGTH,
            epoch: 0,
            validators: vec![self.0.founder.public_key().as_ref().to_vec()],
        };
        Ok(Followed { trust, close: None })
    }
}

impl HoldSource for Source {
    async fn status(&self) -> node_client::Result<Status> {
        let tip = self.0.node.lock().await.tip().unwrap();
        Ok(Status {
            network: String::from_utf8(NETWORK.to_vec()).unwrap(),
            time: TIME,
            block_time_ms: 1_000,
            epoch_length: EPOCH_LENGTH,
            height: tip.height,
            tip: tip.id,
            root: abi::Root([0; 32]),
            epoch: 0,
            identity: Vec::new(),
            contract: 0,
            genesis: [0; 32],
            roles: abi::Roles::default(),
        })
    }

    async fn hold_blobs(&self, _: &node::Frame) -> node_client::Result<BlobsHeld> {
        self.told(Asked::Hold);
        let is_seated = seated_in(&*self.0.node.lock().await, &self.0.newcomer).is_some();
        if !is_seated {
            return Err(node_client::Error::Refused(unauthorized()));
        }
        Ok(BlobsHeld {
            reaches: None,
            heights: futures::stream::pending().boxed(),
        })
    }
}

fn running<F: Future<Output = ()>>(test: impl FnOnce(Ctx) -> F) {
    let kept = tempfile::tempdir().unwrap();
    let config = runtime::Config::new().with_storage_directory(kept.path().join("runtime"));
    runtime::Runner::new(config).start(|context| test(Steady::new(context)));
}

#[test]
fn a_newcomer_takes_the_state_ahead_of_its_seat_and_only_what_changed_after_it() {
    let homes = [fixture_wasm::home(), fixture_wasm::home()];
    running(|context| async move {
        let source = Source::at(&context, homes[0].path(), false).await;
        source.block(&[]).await;
        source.enrolls_the_newcomer().await;
        let joined = source.joined(context.child("newcomer"), homes[1].path());
        let joined = joined.await;
        assert_eq!(
            *source.0.asked.lock().unwrap(),
            [
                Asked::Head(2),
                Asked::Codes,
                Asked::Seat,
                Asked::Hold,
                Asked::Head(3)
            ]
        );
        assert_eq!(seated_in(&joined.node, &source.0.newcomer), Some(3));
        let theirs = source.0.node.lock().await.host().root().unwrap();
        assert_eq!(joined.node.host().root().unwrap(), theirs);
        assert_eq!(joined.node.host().unmade().unwrap(), None);
    });
}

#[test]
fn a_newcomer_takes_the_state_once_where_its_seat_came_first_or_nothing_is_given_before_it() {
    let its_seat_came = [Asked::Seat, Asked::Hold, Asked::Head(1), Asked::Codes];
    let kept_out_until_it = [Asked::Seat, Asked::Hold, Asked::Head(3), Asked::Codes];
    for (closed, before, asked) in [
        (false, 0, its_seat_came),
        (true, CLOSES_THE_FIRST_EPOCH, kept_out_until_it),
    ] {
        let homes = [fixture_wasm::home(), fixture_wasm::home()];
        running(|context| async move {
            let source = Source::at(&context, homes[0].path(), closed).await;
            for _ in 0..before {
                source.block(&[]).await;
            }
            source.enrolls_the_newcomer().await;
            let joined = source.joined(context.child("newcomer"), homes[1].path());
            let joined = joined.await;
            assert_eq!(*source.0.asked.lock().unwrap(), asked);
            assert!(seated_in(&joined.node, &source.0.newcomer).is_some());
        });
    }
}

async fn served(router: axum::Router) -> Client {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let source = Client::new(format!("http://{}", listener.local_addr().unwrap()));
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    source
}

fn members(keys: Vec<Vec<u8>>) -> Vec<u8> {
    let members = keys.into_iter();
    let members = members.map(|key| PeerStatus { key, signed: None });
    abi::encode(&crate::wire::Network {
        height: 1,
        members: members.collect(),
    })
}

#[tokio::test]
async fn seating_answers_its_heads_socket_while_it_asks_the_network() {
    let key = vec![7u8; 32];
    let ponged = Arc::new(Notify::new());
    let heads = {
        let ponged = ponged.clone();
        move |upgrade: WebSocketUpgrade| {
            let ponged = ponged.clone();
            async move {
                upgrade.on_upgrade(move |mut socket| async move {
                    let ping = Message::Ping(1u64.to_le_bytes().to_vec().into());
                    if socket.send(ping).await.is_err() {
                        return;
                    }
                    while let Some(Ok(message)) = socket.recv().await {
                        if let Message::Pong(_) = message {
                            ponged.notify_one();
                        }
                    }
                })
            }
        }
    };
    let network = {
        let key = key.clone();
        move || {
            let (ponged, key) = (ponged.clone(), key.clone());
            async move {
                ponged.notified().await;
                members(vec![key])
            }
        }
    };
    let router = axum::Router::new()
        .route(route::HEADS, get(heads))
        .route(route::NETWORK, get(network));
    let source = served(router).await;
    assert_eq!(seated(&source, &key).await.unwrap(), 1);
}

#[test]
fn a_source_that_goes_while_the_seat_is_awaited_is_asked_again() {
    running(|context| async move {
        let key = vec![7u8; 32];
        let gone = Arc::new(Told::new(false));
        let heads = {
            let gone = gone.clone();
            move |upgrade: WebSocketUpgrade| {
                let gone = gone.clone();
                async move {
                    upgrade.on_upgrade(move |socket| async move {
                        drop(socket);
                        *gone.lock().unwrap() = true;
                    })
                }
            }
        };
        let network = {
            let key = key.clone();
            move || {
                let seated = *gone.lock().unwrap();
                let keys = seated.then(|| key.clone()).into_iter().collect();
                async move { members(keys) }
            }
        };
        let router = axum::Router::new()
            .route(route::HEADS, get(heads))
            .route(route::NETWORK, get(network));
        let source = served(router).await;
        let ask = || seated(&source, &key);
        let seated = until_answered(&context, Duration::from_millis(1), ask);
        assert_eq!(seated.await.unwrap(), 1);
    });
}
