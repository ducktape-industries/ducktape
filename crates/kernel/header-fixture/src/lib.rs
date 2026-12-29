//! Headers a network's validators signed, for the tests of whoever reads one: a block that settles a
//! close, its finalization by the keys named and the proof of the validators it records.
use std::collections::BTreeMap;

use abi::prove::{CertificateKind, Found, Header, NETWORK, Proved, Proven, StateProof};
use abi::{ProgramRoot, Root};
use chain_frame::block::{Block, Digest, Form, Settled as Sealed};
use commonware_codec::Encode as _;
use commonware_consensus::simplex::scheme::ed25519::Scheme as Simplex;
use commonware_consensus::simplex::types::{Finalization, Finalize, Proposal};
use commonware_consensus::types::{Epoch, Round, View};
use commonware_cryptography::certificate::Signers;
use commonware_cryptography::ed25519::certificate::Certificate;
use commonware_cryptography::{Digestible as _, Hasher as _, Sha256, Signer as _, ed25519};
use commonware_runtime::{Runner as _, Supervisor as _, deterministic};
use commonware_utils::ordered::Set;
use state::{Commitment, RowAt, Rows, Slot, Storage};
use state_proof::roots;

pub const NAME: &str = "pond";
pub const EPOCH_LENGTH: u64 = 4;
pub const PROGRAM: &str = "egress";
pub const KEY: &[u8] = b"sender/1";
pub const VALUE: &[u8] = &[18, 0, 0, 0, 0, 0, 0, 0];
pub const HIDDEN: &str = "files";

pub fn key(seed: u64) -> ed25519::PrivateKey {
    ed25519::PrivateKey::from_seed(seed)
}

pub fn seat_keys(seeds: &[u64]) -> Vec<Vec<u8>> {
    seeds
        .iter()
        .map(|seed| key(*seed).public_key().encode().to_vec())
        .collect()
}

pub struct Signed<'a> {
    pub name: &'a str,
    pub epoch: u64,
    pub validators: &'a [u64],
    pub signers: &'a [u64],
}

impl Signed<'static> {
    pub fn by(epoch: u64, validators: &'static [u64]) -> Signed<'static> {
        Signed {
            name: NAME,
            epoch,
            validators,
            signers: validators,
        }
    }
}

pub fn certificate(signed: &Signed<'_>, block: &Block) -> Vec<u8> {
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
    let mut votes: Vec<Finalize<Simplex, Digest>> = signed
        .signers
        .iter()
        .map(|seed| {
            let scheme = Simplex::signer(signed.name.as_bytes(), set.clone(), key(*seed))
                .expect("the signer is seated");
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

pub fn proved(signed: Signed<'static>) -> Proved {
    let first = signed.epoch * EPOCH_LENGTH;
    stamped(signed, first, first - 1)
}

pub fn stamped(signed: Signed<'static>, height: u64, settles: u64) -> Proved {
    stamped_by(Form::Whole, b"a frame", signed, height, settles)
}

/// Made on a thread of its own: tokio gives a poll so many turns at its locks, a runtime run within one
/// shares them, and waits forever for a lock once they are used up.
pub fn stamped_by(
    form: Form,
    frame: &'static [u8],
    signed: Signed<'static>,
    height: u64,
    settles: u64,
) -> Proved {
    let making = std::thread::spawn(move || made(form, frame, signed, height, settles));
    making
        .join()
        .unwrap_or_else(|panicked| std::panic::resume_unwind(panicked))
}

fn made(
    form: Form,
    frame: &'static [u8],
    signed: Signed<'static>,
    height: u64,
    settles: u64,
) -> Proved {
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
            form,
            height,
            parent: Sha256::hash(&[b"the block before".as_slice()]),
            time: 1_000 + height,
            frames: vec![frame.into()],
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
                block: block.heading().to_vec(),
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

#[cfg(test)]
mod tests;
