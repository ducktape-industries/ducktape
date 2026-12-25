use std::collections::BTreeMap;

use abi::prove::{CertificateKind, Header, StateProof};
use abi::version::Version;
use abi::{ProgramRoot, Root};
use commonware_codec::Encode as _;
use commonware_consensus::simplex::scheme::ed25519::Scheme as Simplex;
use commonware_consensus::simplex::types::{Finalization, Finalize, Proposal};
use commonware_consensus::types::{Epoch, Round, View};
use commonware_cryptography::certificate::Signers;
use commonware_cryptography::ed25519::certificate::Certificate;
use commonware_cryptography::{Digestible as _, Signer as _, ed25519};
use commonware_runtime::{Runner as _, Supervisor as _, deterministic};
use commonware_utils::ordered::Set;
use node::{Block, Settled as Sealed};
use state::{Commitment, RowAt, Rows, Slot, Storage};

use super::*;

const NAME: &str = "pond";
const EPOCH_LENGTH: u64 = 4;
const PROGRAM: &str = "egress";
const KEY: &[u8] = b"sender/1";
const VALUE: &[u8] = &[18, 0, 0, 0, 0, 0, 0, 0];
const HIDDEN: &str = "files";

fn key(seed: u64) -> ed25519::PrivateKey {
    ed25519::PrivateKey::from_seed(seed)
}

fn seat_keys(seeds: &[u64]) -> Vec<Vec<u8>> {
    seeds
        .iter()
        .map(|seed| key(*seed).public_key().encode().to_vec())
        .collect()
}

fn trusting(epoch: u64, seeds: &[u64]) -> Trust {
    Trust {
        network: NAME.into(),
        epoch_length: EPOCH_LENGTH,
        epoch,
        validators: seated(&seat_keys(seeds)).unwrap(),
    }
}

struct Signed<'a> {
    name: &'a str,
    epoch: u64,
    validators: &'a [u64],
    signers: &'a [u64],
}

impl Signed<'static> {
    fn by(epoch: u64, validators: &'static [u64]) -> Signed<'static> {
        Signed {
            name: NAME,
            epoch,
            validators,
            signers: validators,
        }
    }
}

fn certificate(signed: &Signed<'_>, block: &Block) -> Vec<u8> {
    let set = Set::try_from(
        signed
            .validators
            .iter()
            .map(|seed| key(*seed).public_key())
            .collect::<Vec<_>>(),
    )
    .unwrap();
    let proposal = Proposal::new(
        Round::new(Epoch::new(signed.epoch), View::new(signed.epoch * 8 + 1)),
        View::new(signed.epoch * 8),
        block.digest(),
    );
    let mut votes: Vec<Finalize<Simplex, node::Digest>> = signed
        .signers
        .iter()
        .map(|seed| {
            let roster =
                consensus::Roster::new(signed.name.as_bytes().to_vec(), Some(key(*seed)), |_| None);
            roster.seat(signed.epoch, set.clone());
            let scheme = roster.scheme(signed.epoch).expect("the signer is seated");
            Finalize::sign(&scheme, proposal.clone()).expect("a seated signer signs")
        })
        .collect();
    votes.sort_by_key(|vote| vote.attestation.signer);
    let seats = u32::try_from(set.len()).unwrap();
    let signers = Signers::new(seats, votes.iter().map(|vote| vote.attestation.signer)).unwrap();
    let signatures = votes
        .into_iter()
        .map(|vote| vote.attestation.signature)
        .collect();
    let finalization: chain_frame::finalized::Certificate = Finalization {
        proposal,
        certificate: Certificate {
            signers,
            signatures,
        },
    };
    finalization.encode().to_vec()
}

fn written(read: RowAt) -> Found {
    let RowAt::Written { value, proof } = read else {
        panic!("the row reads as {read:?}");
    };
    Found::Written {
        value,
        proof: StateProof {
            location: proof.location,
            proof: proof.proof,
        },
    }
}

fn proved(signed: Signed<'static>) -> Proved {
    let first = signed.epoch * EPOCH_LENGTH;
    stamped(signed, first, first - 1)
}

fn stamped(signed: Signed<'static>, height: u64, settles: u64) -> Proved {
    let seated = abi::encode(&seat_keys(signed.validators));
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(dir.path()).unwrap();
        let opened = async |context, name| {
            let opened = Commitment::reopen(context, name, Rows::of(&storage, name));
            opened.await.unwrap().0
        };
        let mut network = opened(context.child("network"), "network").await;
        let mut egress = opened(context.child("egress"), "egress").await;
        let validators_key = format!("validators/{}", signed.epoch).into_bytes();
        let seats: BTreeMap<Vec<u8>, Slot> =
            [(validators_key.clone(), Some(seated.clone()))].into();
        network.apply(settles, &seats).await.unwrap();
        let rows: BTreeMap<Vec<u8>, Slot> = [(KEY.to_vec(), Some(VALUE.to_vec()))].into();
        egress.apply(settles, &rows).await.unwrap();
        let programs = vec![
            ProgramRoot {
                program: NETWORK.into(),
                root: network.root().unwrap(),
                size: network.size().unwrap(),
            },
            ProgramRoot {
                program: PROGRAM.into(),
                root: egress.root().unwrap(),
                size: egress.size().unwrap(),
            },
            ProgramRoot {
                program: HIDDEN.into(),
                root: Root([9; 32]),
                size: 3,
            },
        ];
        let (roots, roots_proof) = roots::open(&programs, &[NETWORK, PROGRAM]).unwrap();
        let mut block = Block {
            height,
            parent: Sha256::hash(&[b"the block before".as_slice()]),
            time: 1_000 + height,
            frames: vec![b"a frame".to_vec().into()],
        };
        block.settle(Sealed {
            height: settles,
            root: roots::root(&programs).0,
        });
        let seated_log = network.log();
        let validators_read =
            seated_log.row_at(seated_log.size(), &validators_key, None, None, None);
        let Found::Written {
            proof: validators_proof,
            ..
        } = written(validators_read.await.unwrap())
        else {
            unreachable!()
        };
        let egress_log = egress.log();
        let read = egress_log
            .row_at(egress_log.size(), KEY, None, None, None)
            .await
            .unwrap();
        Proved {
            header: Header {
                kind: CertificateKind::Ed25519SimplexFinalize,
                block: block.encode().to_vec(),
                certificate: certificate(&signed, &block),
                roots,
                roots_proof,
                validators: seat_keys(signed.validators),
                validators_proof,
            },
            rows: vec![Proven {
                key: KEY.to_vec(),
                found: written(read),
            }],
        }
    })
}

fn forged_with(refused: Result<(Trust, Accepted), Refused>, sentence: &str) {
    match refused {
        Err(Refused::Forged(said)) => assert!(said.contains(sentence), "{said}"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_finalized_header_and_its_rows_move_the_trust_to_its_epoch() {
    let trust = trusting(0, &[1, 2, 3, 4]);
    let (moved, accepted) = trust
        .read(PROGRAM, &proved(Signed::by(1, &[1, 2, 3, 4])))
        .unwrap();
    assert_eq!(moved.epoch, 1);
    assert_eq!(accepted.epoch, 1);
    assert_eq!(accepted.height, EPOCH_LENGTH - 1);
    assert_eq!(moved.validators, trust.validators);
}

#[test]
fn a_forged_value_is_refused() {
    let mut proved = proved(Signed::by(1, &[1, 2, 3, 4]));
    let Found::Written { value, .. } = &mut proved.rows[0].found else {
        unreachable!()
    };
    value[0] = 99;
    forged_with(
        trusting(0, &[1, 2, 3, 4]).read(PROGRAM, &proved),
        "does not hold the row",
    );
}

#[test]
fn a_forged_root_is_refused() {
    let mut proved = proved(Signed::by(1, &[1, 2, 3, 4]));
    proved.header.roots[1].1.root = Root([7; 32]);
    forged_with(
        trusting(0, &[1, 2, 3, 4]).read(PROGRAM, &proved),
        "not the ones the block settles",
    );
}

#[test]
fn a_forged_log_size_is_refused() {
    let mut proved = proved(Signed::by(1, &[1, 2, 3, 4]));
    proved.header.roots[1].1.size += 1;
    forged_with(
        trusting(0, &[1, 2, 3, 4]).read(PROGRAM, &proved),
        "not the ones the block settles",
    );
}

#[test]
fn a_program_moved_to_another_position_is_refused() {
    let mut proved = proved(Signed::by(1, &[1, 2, 3, 4]));
    proved.header.roots[1].0 = 2;
    forged_with(
        trusting(0, &[1, 2, 3, 4]).read(PROGRAM, &proved),
        "not the ones the block settles",
    );
}

#[test]
fn a_header_shows_only_the_programs_it_opens() {
    let proved = proved(Signed::by(1, &[1, 2, 3, 4]));
    let carried = abi::encode(&proved.header);
    let named = |name: &str| {
        carried
            .windows(name.len())
            .any(|bytes| bytes == name.as_bytes())
    };
    assert!(named(PROGRAM));
    assert!(!named(HIDDEN));
    let (_, accepted) = trusting(0, &[1, 2, 3, 4]).read(PROGRAM, &proved).unwrap();
    let opened: Vec<&str> = accepted
        .roots
        .iter()
        .map(|program| program.program.as_str())
        .collect();
    assert_eq!(opened, [NETWORK, PROGRAM]);
    forged_with(
        trusting(0, &[1, 2, 3, 4]).read(HIDDEN, &proved),
        "the roots hold none for files",
    );
}

#[test]
fn a_forged_signature_is_refused() {
    let mut proved = proved(Signed::by(1, &[1, 2, 3, 4]));
    let last = proved.header.certificate.len() - 1;
    proved.header.certificate[last] ^= 1;
    forged_with(
        trusting(0, &[1, 2, 3, 4]).read(PROGRAM, &proved),
        "did not sign the certificate",
    );
}

#[test]
fn a_quorum_short_of_the_set_is_refused() {
    let signed = Signed {
        signers: &[1, 2],
        ..Signed::by(1, &[1, 2, 3, 4])
    };
    forged_with(
        trusting(0, &[1, 2, 3, 4]).read(PROGRAM, &proved(signed)),
        "short of a quorum",
    );
}

#[test]
fn validators_the_proof_does_not_hold_are_refused() {
    let mut proved = proved(Signed::by(1, &[1, 2, 3, 4]));
    proved.header.validators_proof.location += 1;
    forged_with(
        trusting(0, &[1, 2, 3, 4]).read(PROGRAM, &proved),
        "does not hold the validators",
    );
}

#[test]
fn a_certificate_under_another_network_name_is_refused() {
    let signed = Signed {
        name: "elsewhere",
        ..Signed::by(1, &[1, 2, 3, 4])
    };
    forged_with(
        trusting(0, &[1, 2, 3, 4]).read(PROGRAM, &proved(signed)),
        "did not sign the certificate",
    );
}

#[test]
fn a_set_the_trust_does_not_overlap_is_unlinked() {
    let refused = trusting(0, &[1, 2, 3, 4]).read(PROGRAM, &proved(Signed::by(1, &[5, 6, 7, 8])));
    assert!(
        matches!(refused, Err(Refused::Unlinked { overlap: 0, .. })),
        "{refused:?}"
    );
}

#[test]
fn links_reads_from_the_certificate_alone_whether_more_than_a_trusted_third_signed() {
    let trust = trusting(0, &[1, 2, 3, 4]);
    let one = proved(Signed {
        signers: &[2, 5, 6],
        ..Signed::by(1, &[1, 2, 5, 6])
    })
    .header;
    let linked = trust.links(one.kind, &one.certificate, &one.validators);
    assert_eq!(linked, Ok(false));
    let two = proved(Signed {
        signers: &[1, 2, 5],
        ..Signed::by(1, &[1, 2, 5, 6])
    })
    .header;
    let linked = trust.links(two.kind, &two.certificate, &two.validators);
    assert_eq!(linked, Ok(true));
    let carried = proved(Signed {
        signers: &[1, 2, 5],
        ..Signed::by(1, &[1, 2, 5, 6])
    });
    assert!(trust.read(PROGRAM, &carried).is_ok());
}

#[test]
fn a_header_before_the_trusted_epoch_is_refused() {
    let refused = trusting(2, &[1, 2, 3, 4]).read(PROGRAM, &proved(Signed::by(1, &[1, 2, 3, 4])));
    assert_eq!(
        refused,
        Err(Refused::Earlier {
            trusted: 2,
            header: 1
        })
    );
}

#[test]
fn a_block_inside_the_epoch_that_stamps_an_earlier_height_is_accepted() {
    let trust = trusting(0, &[1, 2, 3, 4]);
    let first = EPOCH_LENGTH;
    let signed = Signed::by(1, &[1, 2, 3, 4]);
    let (moved, accepted) = trust
        .read(PROGRAM, &stamped(signed, first + 2, first))
        .unwrap();
    assert_eq!(moved.epoch, 1);
    assert_eq!(accepted.height, first);
    assert_eq!(accepted.block, first + 2);
}

#[test]
fn a_block_that_stamps_its_own_height_is_refused() {
    let trust = trusting(0, &[1, 2, 3, 4]);
    let first = EPOCH_LENGTH;
    let signed = Signed::by(1, &[1, 2, 3, 4]);
    let refused = trust.read(PROGRAM, &stamped(signed, first + 2, first + 2));
    forged_with(refused, "settles height");
}

#[test]
fn a_stamp_before_the_close_of_the_epoch_before_is_refused() {
    let trust = trusting(0, &[1, 2, 3, 4]);
    let first = EPOCH_LENGTH;
    let signed = Signed::by(1, &[1, 2, 3, 4]);
    let refused = trust.read(PROGRAM, &stamped(signed, first + 2, first - 2));
    forged_with(refused, "settles height");
}

#[test]
fn a_block_past_its_epoch_is_refused() {
    let trust = trusting(0, &[1, 2, 3, 4]);
    let next = 2 * EPOCH_LENGTH;
    let signed = Signed::by(1, &[1, 2, 3, 4]);
    let refused = trust.read(PROGRAM, &stamped(signed, next, next - 1));
    forged_with(refused, "outside epoch 1");
}

fn beginning(version: Version, validators: &[u64]) -> Beginning {
    Beginning {
        version: version as u64,
        epoch_length: EPOCH_LENGTH,
        validators: seat_keys(validators),
    }
}

#[test]
fn a_network_id_made_from_its_facts_is_the_digest_of_the_block_its_node_founds() {
    let time = 1_790_000_000_000;
    let id = |beginning: Option<&Beginning>| genesis(&Local, NAME.as_bytes(), time, beginning);
    let block = Block::genesis(NAME.as_bytes(), time);
    assert_eq!(id(None), block.digest().0);
    for version in [Version::First, Version::Stowed, Version::Rooted] {
        let beginning = beginning(version, &[3, 1, 2]);
        let block = Block::founded(NAME.as_bytes(), time, &beginning);
        assert_eq!(id(Some(&beginning)), block.digest().0, "{version:?}");
    }
}

#[test]
fn a_network_id_names_the_validators_it_was_founded_with() {
    let id = |version, validators: &[u64]| {
        let beginning = beginning(version, validators);
        genesis(&Local, NAME.as_bytes(), 7, Some(&beginning))
    };
    assert_eq!(id(Version::Rooted, &[1, 2]), id(Version::Rooted, &[2, 1]));
    assert_ne!(id(Version::Rooted, &[1, 2]), id(Version::Rooted, &[1, 3]));
    assert_ne!(id(Version::Rooted, &[1, 2]), id(Version::Rooted, &[1]));
    assert_eq!(id(Version::Stowed, &[1, 2]), id(Version::Stowed, &[1, 3]));
}
