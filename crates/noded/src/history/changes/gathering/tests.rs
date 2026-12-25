use std::sync::Arc;

use abi::ProgramRoot;
use axum::Router;
use axum::http::StatusCode;
use axum::routing::{get, post};
use commonware_codec::Encode as _;
use commonware_consensus::simplex::scheme::ed25519::Scheme;
use commonware_consensus::simplex::types::{Finalization, Finalize, Proposal};
use commonware_consensus::types::{Epoch, Round, View};
use commonware_cryptography::certificate::Signers;
use commonware_cryptography::{Digestible as _, Signer as _, ed25519};
use commonware_runtime::{Runner as _, Supervisor as _, tokio as runtime};
use commonware_utils::ordered::Set;
use node::Block;
use state::{Commitment, Rows, Storage};
use tokio::sync::Notify;

use super::*;
use crate::Workspace;
use crate::crosspond::{self, Closed};
use crate::source::tests::{member, status};
use crate::wire::route;

const NETWORK: &str = "sample";
const LENGTH: u64 = 4;

fn seats(seeds: &[u64]) -> Vec<Vec<u8>> {
    let keys = seeds.iter().map(|seed| {
        let key = ed25519::PrivateKey::from_seed(*seed).public_key();
        key.encode().to_vec()
    });
    let mut seats: Vec<Vec<u8>> = keys.collect();
    seats.sort();
    seats
}

fn trusting(epoch: u64, seeds: &[u64]) -> Trust {
    Trust {
        network: NETWORK.into(),
        epoch_length: LENGTH,
        epoch,
        validators: seats(seeds),
    }
}

fn certificate(epoch: u64, seeds: &[u64], signing: &[u64], block: &Block) -> Vec<u8> {
    let key = |seed: &u64| ed25519::PrivateKey::from_seed(*seed);
    let set: Vec<ed25519::PublicKey> = seeds.iter().map(|seed| key(seed).public_key()).collect();
    let set = Set::try_from(set).unwrap();
    let proposal = Proposal::new(
        Round::new(Epoch::new(epoch), View::new(1)),
        View::new(0),
        block.digest(),
    );
    let mut votes: Vec<Finalize<Scheme, node::Digest>> = (signing.iter())
        .map(|seed| {
            let key = Some(key(seed));
            let roster = consensus::Roster::new(NETWORK.as_bytes().to_vec(), key, |_| None);
            roster.seat(epoch, set.clone());
            let scheme = roster.scheme(epoch).unwrap();
            Finalize::sign(&scheme, proposal.clone()).unwrap()
        })
        .collect();
    votes.sort_by_key(|vote| vote.attestation.signer);
    let seated = u32::try_from(seeds.len()).unwrap();
    let signers = votes.iter().map(|vote| vote.attestation.signer);
    let signers = Signers::new(seated, signers).unwrap();
    let signatures = votes.into_iter().map(|vote| vote.attestation.signature);
    let finalization: chain_frame::finalized::Certificate = Finalization {
        proposal,
        certificate: ed25519::certificate::Certificate {
            signers,
            signatures: signatures.collect(),
        },
    };
    finalization.encode().to_vec()
}

struct Chain<E: crate::Context> {
    network: Commitment<E>,
}

impl<E: crate::Context> Chain<E> {
    async fn change(&mut self, epoch: u64, seeds: &[u64]) -> Kept {
        self.signed(epoch, seeds, seeds).await
    }

    async fn signed(&mut self, epoch: u64, seeds: &[u64], signing: &[u64]) -> Kept {
        let close = epoch * LENGTH - 1;
        let validators = seats(seeds);
        let written = (
            host::epoch_validators(epoch),
            Some(abi::encode(&validators)),
        );
        self.network.apply(close, &[written].into()).await.unwrap();
        let root = ProgramRoot {
            program: host::NETWORK.into(),
            root: self.network.root().unwrap(),
            size: self.network.size().unwrap(),
        };
        let closed = Closed {
            epoch,
            height: close,
            roots: vec![(root.program.clone(), root.root)],
            sizes: [(root.program.clone(), root.size)].into(),
            validators,
        };
        let log = |program: &str| (program == host::NETWORK).then(|| self.network.log());
        let validators_proof = crosspond::seated(&log, &closed).await.unwrap();
        let parent = host::Tip {
            height: close,
            id: [13; 32],
        };
        let mut block = Block::next(parent, 1, Vec::new());
        block.settle(node::Settled {
            height: close,
            root: light::roots::root(&[root]).0,
        });
        Kept {
            linked: Linked::Bridged,
            closed,
            validators_proof,
            certificate: certificate(epoch, seeds, signing, &block),
            block: block.encode().to_vec(),
        }
    }
}

fn keeping(dir: &std::path::Path, kept: &[Kept]) -> History {
    let history = History::open(dir).unwrap();
    for kept in kept {
        let key = change_key(kept.closed.epoch);
        history.db.put(key, stored::encode(kept)).unwrap();
    }
    history
}

fn epochs(history: &History) -> Vec<u64> {
    let told = history.told(None, MOST_LISTED).unwrap();
    told.changes.iter().map(|change| change.epoch).collect()
}

type Steady = node::Steady<runtime::Context>;

fn on_a_chain<F: Future<Output = ()>>(
    test: impl FnOnce(Chain<Steady>, runtime::Context, std::path::PathBuf) -> F,
) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().to_owned();
    let config = runtime::Config::new().with_storage_directory(path.join("runtime"));
    runtime::Runner::new(config).start(|context| async move {
        let storage = Storage::open(&path.join("rows")).unwrap();
        let log = node::Steady::new(context.child("network"));
        let network = Commitment::reopen(log, "network", Rows::of(&storage, "network"));
        let network = network.await.unwrap().0;
        test(Chain { network }, context, path).await;
    });
}

#[test]
fn a_node_that_joined_later_takes_what_leads_from_the_first_validators_to_its_own() {
    on_a_chain(|mut chain, _, path| async move {
        let first = trusting(0, &[1, 2, 3]);
        let seen = [
            chain.change(1, &[1, 2, 3]).await,
            chain.change(3, &[2, 3, 4]).await,
            chain.change(6, &[3, 4, 5]).await,
        ];
        let own = Kept {
            linked: Linked::Base,
            ..chain.change(8, &[3, 4, 5]).await
        };
        let member = keeping(&path.join("member"), &seen);
        let joiner = keeping(&path.join("joiner"), &[own]);
        assert_eq!(member.parts_at(&first).unwrap(), None);
        assert_eq!(joiner.parts_at(&first).unwrap(), Some(first.clone()));
        let told = member.told(Some(first.epoch), 2).unwrap();
        let reached = joiner.take(first.clone(), told.changes).unwrap();
        assert_eq!(reached.trust, trusting(3, &[2, 3, 4]));
        assert!(!reached.parted);
        let told = member.told(told.next, 2).unwrap();
        assert_eq!(told.next, None);
        joiner.take(reached.trust, told.changes).unwrap();
        assert_eq!(epochs(&joiner), [1, 3, 6, 8]);
        assert_eq!(joiner.parts_at(&first).unwrap(), None);
    });
}

#[test]
fn a_change_taken_stands_in_place_of_a_kept_one_that_does_not_lead_to_it() {
    on_a_chain(|mut chain, _, path| async move {
        let first = trusting(0, &[1, 2, 3, 4]);
        let began = chain.change(1, &[1, 2, 3, 4]).await;
        let own = [
            chain.signed(5, &[3, 4, 5, 6], &[4, 5, 6]).await,
            chain.signed(7, &[2, 3, 4, 5], &[2, 3, 4]).await,
        ];
        let linking = chain.signed(9, &[3, 4, 5, 6], &[3, 4, 5]).await;
        let later = chain.change(12, &[4, 5, 6, 7]).await;
        let member = keeping(&path.join("member"), &[began, linking]);
        let joiner = keeping(&path.join("joiner"), &own);
        let key = change_key(later.closed.epoch);
        joiner.db.put(key, stored::encode(&later)).unwrap();
        assert_eq!(joiner.parts_at(&first).unwrap(), Some(first.clone()));
        let told = member.told(Some(first.epoch), MOST_LISTED).unwrap();
        joiner.take(first.clone(), told.changes).unwrap();
        assert_eq!(epochs(&joiner), [1, 7, 9, 12]);
        assert_eq!(joiner.parts_at(&first).unwrap(), None);
    });
}

#[test]
fn a_change_that_does_not_follow_is_not_taken_nor_any_after_it() {
    on_a_chain(|mut chain, _, path| async move {
        let first = trusting(0, &[1, 2, 3]);
        let told = [
            chain.change(1, &[1, 2, 3]).await,
            chain.change(3, &[7, 8, 9]).await,
            chain.change(6, &[2, 3, 8]).await,
        ];
        let told = keeping(&path.join("member"), &told).told(None, MOST_LISTED);
        let told = told.unwrap().changes;
        let joiner = keeping(&path.join("joiner"), &[]);
        let reached = joiner.take(first.clone(), told.clone()).unwrap();
        assert_eq!(reached.trust, trusting(1, &[1, 2, 3]));
        assert!(reached.parted);
        assert_eq!(epochs(&joiner), [1]);
        let mut misnamed = told[0].clone();
        misnamed.height -= 1;
        let other = keeping(&path.join("other"), &[]);
        assert!(other.take(first.clone(), vec![misnamed]).unwrap().parted);
        assert_eq!(epochs(&other), [0; 0]);
    });
}

fn gathered_beside_a_member_that_gives_nothing(answers: bool) {
    on_a_chain(move |mut chain, context, path| async move {
        let first = trusting(0, &[1, 2, 3]);
        let seen = [
            chain.change(1, &[1, 2, 3]).await,
            chain.change(3, &[2, 3, 4]).await,
        ];
        let own = chain.change(6, &[3, 4, 5]).await;
        let history = keeping(&path.join("joiner"), &[own]);
        let kept = keeping(&path.join("member"), &seen);
        let heard = Arc::new(Notify::new());
        let hearing = heard.clone();
        let nothing = post(move || async move {
            hearing.notify_one();
            if !answers {
                std::future::pending::<()>().await;
            }
            StatusCode::NOT_FOUND
        });
        let told = post(move |asked: bytes::Bytes| async move {
            let KeptAfter { after, limit } = abi::decode(&asked).unwrap();
            abi::encode(&kept.told(after, limit).unwrap())
        });
        let (joiner, own) = member(&context.child("joiner"), 1);
        let (bare, second) = member(&context.child("bare"), 2);
        let (holder, third) = member(&context.child("holder"), 3);
        for (halo, answer) in [(&bare, nothing), (&holder, told)] {
            let lane = crate::halo::bind(halo, std::num::NonZeroUsize::MIN).unwrap();
            let router = Router::new()
                .route(route::STATUS, get(|| async { status() }))
                .route(route::KEPT_CHANGES, answer);
            tokio::spawn(crate::halo::served(lane, router));
        }
        let two = vec![own, second];
        for halo in [&joiner, &bare] {
            halo.seat(two.clone());
        }
        let workspace = Workspace::at(&path);
        let key = ed25519::PrivateKey::from_seed(1);
        let source = Source::of(&joiner, &workspace, key).unwrap();
        let mut gathering = std::pin::pin!(gathered(&history, &first, &source));
        tokio::select! {
            () = heard.notified() => {}
            ended = &mut gathering => panic!("the gathering ended before it asked: {ended:?}"),
        }
        let all = [two, vec![third]].concat();
        for halo in [&joiner, &bare, &holder] {
            halo.seat(all.clone());
        }
        gathering.await.unwrap();
        assert_eq!(epochs(&history), [1, 3, 6]);
        assert_eq!(history.parts_at(&first).unwrap(), None);
    });
}

#[test]
fn a_member_on_an_older_build_is_passed_by_and_the_next_gives_what_is_lacked() {
    gathered_beside_a_member_that_gives_nothing(true);
}

#[test]
fn a_member_that_never_answers_holds_up_no_other() {
    gathered_beside_a_member_that_gives_nothing(false);
}
