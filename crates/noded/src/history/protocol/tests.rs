mod reader;

use super::*;
use abi::protocol::{Founding, Import};
use commonware_consensus::simplex::scheme::ed25519::Scheme;
use commonware_consensus::simplex::types::{Finalization, Finalize, Proposal};
use commonware_consensus::types::{Epoch, Round, View};
use commonware_cryptography::certificate::Signers;
use commonware_cryptography::{Signer as _, ed25519};
use commonware_runtime::{Runner as _, Supervisor as _, tokio as runtime};
use commonware_utils::ordered::Set;
use state::Commitment;

const NETWORK: &str = "sample";
const PLACE: &str = "original-validators-log";
const EPOCH: u64 = 4;

fn imported(at: u64) -> Start {
    Start::Imported {
        at,
        proposal: Box::new(Import {
            network: NETWORK.as_bytes().to_vec(),
            founding: Founding {
                genesis: Block::genesis(NETWORK.as_bytes(), 0).digest().0,
                epoch_length: EPOCH,
                version: 2,
            },
            history: Default::default(),
            requested: 100,
        }),
    }
}

#[test]
fn the_deciding_epoch_selects_one_pair_independent_of_activation() {
    let start = imported(1);
    let at = target(&start, EPOCH).unwrap();
    assert_eq!((at.close, at.opening), (3, 4));
    assert_eq!(target(&imported(3), EPOCH), Some(at));
    assert_eq!(target(&imported(4), EPOCH).unwrap().close, 7);
    assert_eq!(target(&imported(u64::MAX), EPOCH), None);
    assert_eq!(target(&start, EPOCH + 1), None);
    assert_eq!(
        target(&Start::Created(start.founding().clone()), EPOCH),
        None
    );
}

fn asked(at: &At) -> ProtocolAt {
    ProtocolAt {
        network: at.network.clone(),
        genesis: at.genesis,
        close: at.close,
        opening: at.opening,
    }
}

fn signed(key: ed25519::PrivateKey, block: &Block) -> Certificate {
    let seats = Set::try_from(vec![key.public_key()]).unwrap();
    let roster = consensus::Roster::new(NETWORK.as_bytes().to_vec(), Some(key), |_| None);
    roster.seat(1, seats);
    let scheme = roster.scheme(1).unwrap();
    let proposal = Proposal::new(
        Round::new(Epoch::new(1), View::new(1)),
        View::new(0),
        block.digest(),
    );
    let vote: Finalize<Scheme, node::Digest> = Finalize::sign(&scheme, proposal.clone()).unwrap();
    let signers = Signers::new(1, [vote.attestation.signer]).unwrap();
    Finalization {
        proposal,
        certificate: ed25519::certificate::Certificate {
            signers,
            signatures: vec![vote.attestation.signature],
        },
    }
}

#[test]
fn only_the_signed_child_releases_the_written_proof_and_pruning_cannot_replace_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().to_owned();
    let config = runtime::Config::new().with_storage_directory(path.join("runtime"));
    runtime::Runner::new(config).start(|context| async move {
        let context = node::Steady::new(context);
        let file = path.join("history");
        let key = ed25519::PrivateKey::from_seed(5);
        let validators = vec![key.public_key().encode().to_vec()];
        let trust = light::Trust {
            network: NETWORK.into(),
            epoch_length: EPOCH,
            epoch: 0,
            validators: validators.clone(),
        };
        let start = imported(2);
        let value = abi::encode(&start);
        let at = target(&start, EPOCH).unwrap();
        let mut network = Commitment::open(context.child("network"), "network")
            .await
            .unwrap();
        let mut log = Commitment::open(context.child("log"), "log").await.unwrap();
        network
            .apply(
                at.close,
                &[(host::epoch_validators(1), Some(abi::encode(&validators)))].into(),
            )
            .await
            .unwrap();
        log.apply(
            at.close,
            &[(START.as_bytes().to_vec(), Some(value.clone()))].into(),
        )
        .await
        .unwrap();
        let roots = [
            abi::ProgramRoot {
                program: host::NETWORK.into(),
                root: network.root().unwrap(),
                size: network.size().unwrap(),
            },
            abi::ProgramRoot {
                program: PLACE.into(),
                root: log.root().unwrap(),
                size: log.size().unwrap(),
            },
        ];
        let closed = Closed {
            height: at.close,
            epoch: 1,
            validators,
            roots: roots.iter().map(|r| (r.program.clone(), r.root)).collect(),
            sizes: roots.iter().map(|r| (r.program.clone(), r.size)).collect(),
        };
        let root = light::roots::root(&roots).0;
        let parent = host::Tip {
            height: at.close,
            id: [13; 32],
        };
        let capture = Capture {
            epoch_length: EPOCH,
            at: at.clone(),
            place: PLACE.into(),
            parent: parent.id,
            root,
            value: value.clone(),
            closed,
            network: network.log(),
            validators: log.log(),
        };
        let kept = History::open(&file).unwrap();
        let waiting = capture.prove().await.unwrap();
        let unstamped = path.join("unstamped");
        let other = History::open(&unstamped).unwrap();
        let same_close = abi::decode(&abi::encode(&waiting)).unwrap();
        other.prepare(same_close).await.unwrap();
        let empty = Block::next(parent, 1, Vec::new());
        let finalized = signed(key.clone(), &empty);
        other
            .protocol_opening(&empty, Some(&finalized))
            .await
            .unwrap();
        drop(other);
        let other = History::open(&unstamped).unwrap();
        assert!(other.waiting().unwrap().is_none());
        assert!(other.protocol_at(asked(&at)).await.unwrap().is_none());
        kept.prepare(waiting).await.unwrap();
        drop(kept);
        let kept = History::open(&file).unwrap();
        let mut block = Block::next(parent, 1, Vec::new());
        block.settle(node::Settled {
            height: at.close,
            root,
        });
        let certificate = signed(key, &block);
        kept.protocol_opening(&block, None).await.unwrap();
        let later = Block::next(block.tip(), 2, Vec::new());
        kept.protocol_opening(&later, Some(&certificate))
            .await
            .unwrap();
        assert!(kept.protocol_at(asked(&at)).await.unwrap().is_none());
        let mut wrong = block.clone();
        wrong.time += 1;
        assert!(
            kept.protocol_opening(&wrong, Some(&certificate))
                .await
                .is_err()
        );
        wrong.frames.clear();
        wrong.settle(node::Settled {
            height: at.close,
            root: [0; 32],
        });
        assert!(
            kept.protocol_opening(&wrong, Some(&certificate))
                .await
                .is_err()
        );
        kept.protocol_opening(&block, Some(&certificate))
            .await
            .unwrap();
        assert!(kept.waiting().unwrap().is_none());
        kept.forget_closes(&[at.close]).unwrap();
        drop(kept);
        let kept = History::open(&file).unwrap();
        let answer = kept.protocol_at(asked(&at)).await.unwrap().unwrap();
        assert_eq!(answer.place, PLACE);
        reader::check(&answer, &trust, &block);
        let (_, accepted) = trust.read(PLACE, &answer.proved).unwrap();
        assert_eq!((accepted.height, accepted.block), (at.close, at.opening));
        let [row] = answer.proved.rows.as_slice() else {
            panic!()
        };
        assert_eq!(row.key, START.as_bytes().to_vec());
        assert!(matches!(&row.found, light::Found::Written { value: held, .. } if held == &value));
        for other in [
            ProtocolAt {
                network: "other".into(),
                ..asked(&at)
            },
            ProtocolAt {
                genesis: [1; 32],
                ..asked(&at)
            },
            ProtocolAt {
                close: at.close + 1,
                ..asked(&at)
            },
            ProtocolAt {
                opening: at.opening + 1,
                ..asked(&at)
            },
        ] {
            assert!(kept.protocol_at(other).await.unwrap().is_none());
        }
        let descriptor = Descriptor {
            network: NETWORK.into(),
            time: 0,
            block_time_ms: 1,
        };
        let elsewhere = path.join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        let founded_later = Descriptor {
            time: 1,
            ..descriptor.clone()
        };
        assert!(kept.adopt_protocol(&founded_later, &elsewhere).is_err());
        let renamed = Descriptor {
            network: "other".into(),
            ..descriptor.clone()
        };
        assert!(kept.adopt_protocol(&renamed, &elsewhere).is_err());
        assert!(!Recovery::installed(&elsewhere));
        kept.adopt_protocol(&descriptor, &path).unwrap();
        let adopted = Recovery::read(&path).unwrap().verify().unwrap();
        assert_eq!(adopted.start(), &start);
        assert_eq!(adopted.settlement().unwrap().close, at.close);
        let unstamped_dir = path.join("no-proof");
        std::fs::create_dir(&unstamped_dir).unwrap();
        other.adopt_protocol(&descriptor, &unstamped_dir).unwrap();
        assert!(!Recovery::installed(&unstamped_dir));
    });
}

#[test]
fn an_old_waiting_close_and_an_old_sealed_decision_read() {
    use crate::history::layout_1::written_by_an_earlier_release;
    let start = imported(2);
    let at = target(&start, EPOCH).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let closed = dir.path().join("closed");
    let history = written_by_an_earlier_release(&closed, include_str!("../layout_1/waiting.rows"));
    let waiting = history.waiting().unwrap().unwrap();
    assert_eq!((waiting.at, waiting.place), (at, PLACE.to_owned()));
    let sealed = dir.path().join("sealed");
    let history = written_by_an_earlier_release(&sealed, include_str!("../layout_1/sealed.rows"));
    let descriptor = Descriptor {
        network: NETWORK.into(),
        time: 0,
        block_time_ms: 1,
    };
    history.adopt_protocol(&descriptor, dir.path()).unwrap();
    let adopted = Recovery::read(dir.path()).unwrap();
    assert_eq!(adopted.verify().unwrap().start(), &start);
    let record = hex::decode(include_str!("../layout_1/protocol.hex").trim()).unwrap();
    std::fs::write(dir.path().join("protocol"), record).unwrap();
    assert_eq!(Recovery::read(dir.path()).unwrap(), adopted);
}
