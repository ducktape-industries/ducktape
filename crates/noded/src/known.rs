//! What a node last read of its network from its state, kept beside the state so that a node whose
//! state is gone still knows whom to ask for it, over which lanes, and which validators to believe.
use borsh::{BorshDeserialize, BorshSerialize};
use chain_frame::finalized::Anchor;
use commonware_codec::{Copying, DecodeExt as _};
use commonware_cryptography::ed25519::{PrivateKey, PublicKey};
use halo::{Lane, Seat};
use kept::KeptNetwork;
use light::{Followed, Trust};

use crate::{Client, Result, Workspace};

mod kept;

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
struct Member {
    key: Vec<u8>,
    halo: Option<String>,
    https: Option<String>,
    validator: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Network {
    pub(crate) trust: Trust,
    members: Vec<Member>,
    pub(crate) lanes: Vec<Lane>,
}

impl Network {
    pub(crate) fn of(trust: Trust, seats: &[Seat], lanes: Vec<Lane>) -> Network {
        Network {
            trust,
            members: members(seats),
            lanes,
        }
    }

    pub(crate) fn seats(&self) -> Vec<Seat> {
        self.members
            .iter()
            .filter_map(|member| {
                Some(Seat {
                    key: PublicKey::decode(Copying(member.key.as_slice())).ok()?,
                    halo: member.halo.clone(),
                    https: member.https.clone(),
                    validator: member.validator,
                })
            })
            .collect()
    }

    pub(crate) fn others(&self, me: &[u8]) -> usize {
        let others = self.members.iter().filter(|member| member.key != me);
        others.count()
    }

    fn unmoved(&self, before: &Network) -> bool {
        let at_the_same_epoch = Network {
            trust: Trust {
                epoch: before.trust.epoch,
                ..self.trust.clone()
            },
            ..self.clone()
        };
        at_the_same_epoch == *before
    }
}

fn members(seats: &[Seat]) -> Vec<Member> {
    let mut members: Vec<Member> = seats
        .iter()
        .map(|seat| Member {
            key: seat.key.as_ref().to_vec(),
            halo: seat.halo.clone(),
            https: seat.https.clone(),
            validator: seat.validator,
        })
        .collect();
    members.sort_by(|one, other| one.key.cmp(&other.key));
    members
}

pub(crate) struct Known {
    workspace: Workspace,
    network: Option<Network>,
}

impl Known {
    pub(crate) fn open(workspace: &Workspace) -> Known {
        Known {
            workspace: workspace.clone(),
            network: read(workspace),
        }
    }

    pub(crate) fn network(&self) -> Option<&Network> {
        self.network.as_ref()
    }

    pub(crate) fn keep(&mut self, network: Network) {
        let unmoved = (self.network.as_ref()).is_some_and(|before| network.unmoved(before));
        if unmoved {
            return;
        }
        if let Err(error) = self
            .workspace
            .write_known_network(&KeptNetwork::from(network.clone()))
        {
            tracing::warn!(
                target: "ducktape::node",
                event = "known_network_unsaved",
                %error,
                "the node could not keep what it knows of its network beside its state"
            );
            return;
        }
        self.network = Some(network);
    }

    pub(crate) fn seated(&mut self, trust: Trust, seats: &[Seat]) {
        let Some(network) = self.network.clone() else {
            return;
        };
        self.keep(Network {
            trust,
            members: members(seats),
            ..network
        });
    }

    pub(crate) fn tabled(&mut self, lanes: Vec<Lane>) {
        let Some(network) = self.network.clone() else {
            return;
        };
        self.keep(Network { lanes, ..network });
    }
}

pub(crate) async fn trusted(
    workspace: &Workspace,
    source: &Client,
    key: &PrivateKey,
) -> Result<Followed> {
    let seen = seen(workspace)?;
    let followed = match read(workspace) {
        Some(network) => node_client::followed(source, no_earlier(network.trust, seen)).await?,
        None => caught_up(node_client::named(source, key).await?, seen),
    };
    Ok(followed)
}

fn seen(workspace: &Workspace) -> Result<u64> {
    let last = workspace.last_anchor()?;
    Ok(last.as_ref().map_or(0, finalized_in))
}

fn finalized_in(anchor: &Anchor) -> u64 {
    match anchor {
        Anchor::Finalized(certificate) => certificate.round().epoch().get(),
        Anchor::Genesis(_) => 0,
    }
}

pub(crate) fn anchored(workspace: &Workspace, anchor: &Anchor) -> Result<()> {
    let goes_back = finalized_in(anchor) < seen(workspace)?;
    if goes_back {
        return Ok(());
    }
    Ok(workspace.write_anchor(anchor)?)
}

fn no_earlier(trust: Trust, seen: u64) -> Trust {
    Trust {
        epoch: trust.epoch.max(seen),
        ..trust
    }
}

fn caught_up(named: Followed, seen: u64) -> Followed {
    let behind = named.trust.epoch < seen;
    match behind {
        true => Followed {
            trust: no_earlier(named.trust, seen),
            close: None,
        },
        false => named,
    }
}

pub(crate) fn leads_back(workspace: &Workspace, me: &[u8]) -> Result<bool> {
    let joined_at = workspace.source()?.is_some();
    let known = Known::open(workspace);
    let others = known.network().map_or(0, |network| network.others(me));
    Ok(joined_at || others > 0)
}

fn read(workspace: &Workspace) -> Option<Network> {
    match workspace.known_network::<KeptNetwork>() {
        Ok(network) => network.map(Network::from),
        Err(error) => {
            tracing::warn!(
                target: "ducktape::node",
                event = "known_network_unread",
                %error,
                "what the node knew of its network does not read; it is kept again once the state opens"
            );
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use abi::{Refusal, Scan, reason};
    use axum::body::Bytes;
    use axum::extract::Request;
    use axum::http::StatusCode;
    use axum::routing::{get, post};
    use commonware_consensus::simplex::scheme::ed25519::Scheme;
    use commonware_consensus::simplex::types::{Finalization, Finalize, Proposal};
    use commonware_consensus::types::{Epoch, Round, View};
    use commonware_cryptography::{Digestible as _, Signer as _};
    use commonware_parallel::Sequential;
    use commonware_runtime::{Runner as _, tokio as runtime};
    use commonware_utils::iter::NonEmpty;
    use commonware_utils::ordered::Set;
    use fixture_valset::{Motion, Op};
    use light::Accepted;
    use node::Steady;
    use tokio::sync::mpsc;

    use super::*;
    use crate::server::Reply;
    use crate::view::tests::{NETWORK, found_at, next_block, viewed};
    use crate::wire::{Ask, Query, route};

    fn certified_in(epoch: u64) -> Anchor {
        let key = PrivateKey::from_seed(1);
        let validators = Set::try_from(vec![key.public_key()]).unwrap();
        let scheme = Scheme::signer(b"pond", validators, key).unwrap();
        let round = Round::new(Epoch::new(epoch), View::new(3));
        let block = node::Block::genesis(b"pond", 0);
        let proposal = Proposal::new(round, View::new(2), block.digest());
        let vote = Finalize::sign(&scheme, proposal).unwrap();
        let votes = NonEmpty::try_new([vote].into_iter()).unwrap();
        let certificate = Finalization::from_owned_finalizes(&scheme, votes, &Sequential);
        Anchor::Finalized(certificate.unwrap())
    }

    async fn served(router: axum::Router) -> Client {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let source = Client::new(format!("http://{}", listener.local_addr().unwrap()));
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        source
    }

    async fn proving_none(view: Arc<crate::view::View<Steady<runtime::Context>>>) -> Client {
        let status = view.status();
        let scanned = move |body: Bytes| async move {
            let Query { layer, ask } = abi::decode(&body).unwrap();
            let Ask::Signed(frame) = ask else {
                panic!("a newcomer signs what it asks");
            };
            let asked = node::verify_query(&frame, NETWORK).unwrap();
            let scan: Scan = abi::decode(&asked.payload).unwrap();
            let entries = view.source().scan(layer, &asked.target, &scan);
            Reply::Answered(entries.unwrap())
        };
        let unproven = Refusal::new(reason::NOT_YET, "no close is settled yet");
        let router = axum::Router::new()
            .route(route::STATUS, get(move || async move { status }))
            .route(
                route::PROVE,
                post(move || async move { Reply::<()>::Refused(unproven) }),
            )
            .route(route::SCAN, post(scanned));
        served(router).await
    }

    fn public(key: &PrivateKey) -> Vec<u8> {
        key.public_key().as_ref().to_vec()
    }

    fn enrolling() -> Op {
        Op::Enroll {
            address: None,
            halo: "v1:2".to_owned(),
            invite: None,
        }
    }

    fn promoting(key: &PrivateKey) -> Op {
        let key = public(key);
        Op::Vote(Motion::Promote { key })
    }

    #[test]
    fn a_newcomer_believes_the_validators_recorded_for_the_epoch_its_sources_tip_is_in() {
        let dir = fixture_wasm::home();
        let path = dir.path().to_owned();
        let config = runtime::Config::new().with_storage_directory(path.join("runtime"));
        runtime::Runner::new(config).start(|context| async move {
            let (mut node, _, founder) = found_at(&Steady::new(context), &path).await;
            let [second, third] = [2, 3].map(PrivateKey::from_seed);
            let home = tempfile::tempdir().unwrap();
            let newcomer = Workspace::at(home.path());

            let promoted = [(&second, enrolling()), (&founder, promoting(&second))];
            next_block(&mut node, &promoted).await;
            let source = proving_none(viewed(&node, &founder)).await;
            let status = source.status().await.unwrap();
            assert_eq!((status.height, status.epoch), (1, 1), "epoch 0 just closed");
            let believed = trusted(&newcomer, &source, &second).await.unwrap().trust;
            assert_eq!(
                (believed.epoch, believed.validators),
                (0, vec![public(&founder)]),
                "the one promoted in epoch 0 signs from epoch 1 on"
            );

            let promoted = [(&third, enrolling()), (&founder, promoting(&third))];
            next_block(&mut node, &promoted).await;
            let source = proving_none(viewed(&node, &founder)).await;
            let believed = trusted(&newcomer, &source, &third).await.unwrap().trust;
            let mut seated = vec![public(&founder), public(&second)];
            seated.sort();
            assert_eq!((believed.epoch, believed.validators), (1, seated));
        });
    }

    async fn first_asked(workspace: &Workspace) -> String {
        let (asks, mut asked) = mpsc::unbounded_channel();
        let router = axum::Router::new().fallback(move |request: Request| {
            let _ = asks.send(request.uri().path().to_owned());
            async { StatusCode::INTERNAL_SERVER_ERROR }
        });
        let source = served(router).await;
        let refused = trusted(workspace, &source, &PrivateKey::from_seed(1)).await;
        assert!(refused.is_err());
        asked.recv().await.unwrap()
    }

    #[tokio::test]
    async fn a_node_that_was_here_asks_for_proofs_and_only_a_new_one_for_whom_to_believe() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(dir.path());
        assert_eq!(first_asked(&workspace).await, "/v1/status");
        Known::open(&workspace).keep(network(3, &[1, 2]));
        assert_eq!(first_asked(&workspace).await, "/v1/prove");
    }

    #[test]
    fn a_node_trusts_from_no_epoch_before_the_last_it_kept_a_finalized_block_of() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(dir.path());
        assert_eq!(seen(&workspace).unwrap(), 0);
        for (finalized, trusted) in [(7, 7), (2, 3)] {
            workspace.write_anchor(&certified_in(finalized)).unwrap();
            let seen = seen(&workspace).unwrap();
            assert_eq!(seen, finalized);
            assert_eq!(no_earlier(trust(3, &[1, 2]), seen), trust(trusted, &[1, 2]));
        }
    }

    #[test]
    fn a_state_from_an_earlier_epoch_leaves_the_last_one_the_node_was_in_kept() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(dir.path());
        for (joined, kept) in [(7, 7), (5, 7), (8, 8)] {
            anchored(&workspace, &certified_in(joined)).unwrap();
            assert_eq!(seen(&workspace).unwrap(), kept);
        }
    }

    #[tokio::test]
    async fn a_node_whose_anchor_does_not_read_asks_nobody_whom_to_believe() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(dir.path());
        std::fs::write(dir.path().join("anchor"), b"\xff\xff").unwrap();
        let source = Client::new("http://127.0.0.1:1");
        let refused = trusted(&workspace, &source, &PrivateKey::from_seed(1)).await;
        assert!(matches!(
            refused,
            Err(crate::Error::Home(node_home::Error::Corrupt(_)))
        ));
    }

    #[test]
    fn a_source_behind_the_node_names_no_state_it_may_take() {
        let named = |epoch| Followed {
            trust: trust(epoch, &[1, 2]),
            close: Some(Accepted {
                epoch: epoch - 1,
                height: epoch * 64 - 1,
                block: epoch * 64 - 1,
                time: 0,
                settled: [7; 32],
                roots: Vec::new(),
            }),
        };
        assert_eq!(caught_up(named(7), 7), named(7));
        let behind = caught_up(named(5), 7);
        assert_eq!((behind.trust, behind.close), (trust(7, &[1, 2]), None));
    }

    fn seat(seed: u64) -> Seat {
        Seat {
            key: PrivateKey::from_seed(seed).public_key(),
            halo: Some(format!("198.51.100.{seed}:9100")),
            https: None,
            validator: true,
        }
    }

    fn trust(epoch: u64, seeds: &[u64]) -> Trust {
        let keys = seeds.iter().map(|seed| seat(*seed).key.as_ref().to_vec());
        Trust {
            network: "pond".into(),
            epoch_length: 64,
            epoch,
            validators: keys.collect(),
        }
    }

    fn network(epoch: u64, seeds: &[u64]) -> Network {
        let seats: Vec<Seat> = seeds.iter().map(|seed| seat(*seed)).collect();
        Network::of(trust(epoch, seeds), &seats, Vec::new())
    }

    fn sorted(mut seats: Vec<Seat>) -> Vec<Seat> {
        seats.sort_by(|one, other| one.key.cmp(&other.key));
        seats
    }

    #[test]
    fn what_a_node_knew_of_its_network_outlives_its_state() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(dir.path());
        let me = seat(1).key;
        assert!(!leads_back(&workspace, me.as_ref()).unwrap());
        let mut known = Known::open(&workspace);
        known.keep(network(3, &[1]));
        assert!(!leads_back(&workspace, me.as_ref()).unwrap(), "alone");
        known.seated(trust(4, &[1, 2]), &[seat(2), seat(1)]);
        std::fs::create_dir(dir.path().join(host::STATE_DIR)).unwrap();
        std::fs::remove_dir_all(dir.path().join(host::STATE_DIR)).unwrap();
        assert!(leads_back(&workspace, me.as_ref()).unwrap());
        let restarted = Known::open(&workspace);
        let kept = restarted.network().unwrap();
        assert_eq!(kept.trust, trust(4, &[1, 2]));
        assert_eq!(kept.seats(), sorted(vec![seat(1), seat(2)]));
    }

    #[test]
    fn an_epoch_that_moves_nobody_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(dir.path());
        let mut known = Known::open(&workspace);
        known.keep(network(3, &[1, 2]));
        known.keep(network(9, &[1, 2]));
        assert_eq!(Known::open(&workspace).network().unwrap().trust.epoch, 3);
        known.keep(network(9, &[1, 3]));
        assert_eq!(Known::open(&workspace).network().unwrap().trust.epoch, 9);
    }

    #[test]
    fn a_torn_record_reads_as_none_and_is_kept_again() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(dir.path());
        std::fs::write(dir.path().join("known-network"), [1, 2, 3]).unwrap();
        let mut known = Known::open(&workspace);
        assert!(known.network().is_none());
        known.keep(network(3, &[1, 2]));
        assert!(Known::open(&workspace).network().is_some());
    }
}
