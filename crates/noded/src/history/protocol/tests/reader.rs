use super::*;
use abi::protocol::Beginning;
use abi::version::Version;
use host::protocol::{Origin, RulesBundle};

pub(super) fn check(proof: &Sealed, trust: &light::Trust, block: &Block) {
    let start = imported(2);
    let origin = Origin {
        trust: trust.clone(),
        time: 0,
        genesis: start.founding().genesis,
        place: PLACE.into(),
    };
    let bundle = |proved| RulesBundle::Imported {
        links: Vec::new(),
        proved: Box::new(proved),
    };
    let good = bundle(proof.proved.clone());
    let verified = origin.verify(&good).unwrap();
    assert_eq!(verified.start(), &start);
    assert_eq!(verified.settlement().unwrap().opening, block.digest().0);
    let mut later = origin.clone();
    later.trust.epoch = 2;
    let pin = verified
        .checkpoint(later.trust.clone(), b"checkpoint")
        .unwrap();
    assert!(later.verify(&good).is_err());
    let opened = later.resume(&good, b"checkpoint", &pin).unwrap();
    assert_eq!(opened.start(), &start);
    assert!(later.resume(&good, b"another", &pin).is_err());
    let mut wrong = origin.clone();
    wrong.trust.validators = vec![
        ed25519::PrivateKey::from_seed(8)
            .public_key()
            .encode()
            .to_vec(),
    ];
    assert!(wrong.verify(&good).is_err());
    wrong = origin.clone();
    wrong.place = host::NETWORK.into();
    assert!(wrong.verify(&good).is_err());
    wrong = origin.clone();
    wrong.trust.epoch_length += 1;
    assert!(wrong.verify(&good).is_err());
    wrong = origin.clone();
    wrong.genesis[0] ^= 1;
    assert!(wrong.verify(&good).is_err());
    let rejected = |proved| {
        let bundle = bundle(proved);
        assert!(origin.verify(&bundle).is_err());
        assert!(later.resume(&bundle, b"checkpoint", &pin).is_err());
    };
    let mut bad = proof.proved.clone();
    bad.rows.clear();
    rejected(bad);
    let mut bad = proof.proved.clone();
    bad.rows[0].found = light::Found::Absent;
    rejected(bad);
    let mut bad = proof.proved.clone();
    bad.rows[0].key.push(0);
    rejected(bad);
    let mut bad = proof.proved.clone();
    let light::Found::Written { value, .. } = &mut bad.rows[0].found else {
        panic!()
    };
    let Start::Imported { mut proposal, at } = start else {
        panic!()
    };
    proposal.requested += 1;
    *value = abi::encode(&Start::Imported { at, proposal });
    rejected(bad);
    let mut bad = proof.proved.clone();
    let mut other = block.clone();
    other.parent.0[0] ^= 1;
    bad.header.block = other.encode().to_vec();
    rejected(bad);
    let mut unsigned = proof.proved.clone();
    unsigned.header.certificate.clear();
    let unsigned = bundle(unsigned);
    assert!(origin.verify(&unsigned).is_err());
    assert!(later.resume(&unsigned, b"checkpoint", &pin).is_ok());
}

fn founded(version: u64, validators: &[Vec<u8>]) -> [u8; 32] {
    let beginning = Beginning {
        version,
        epoch_length: EPOCH,
        validators: validators.to_vec(),
    };
    Block::founded(NETWORK.as_bytes(), 0, &beginning).digest().0
}

#[test]
fn a_record_that_names_other_first_validators_is_not_that_networks() {
    let ours = vec![vec![1; 32], vec![2; 32]];
    let record = |version, validators: &[Vec<u8>]| {
        let genesis = founded(version, &ours);
        let origin = Origin {
            trust: light::Trust {
                network: NETWORK.into(),
                epoch: 0,
                epoch_length: EPOCH,
                validators: validators.to_vec(),
            },
            time: 0,
            genesis,
            place: PLACE.into(),
        };
        origin.verify(&RulesBundle::Created(Founding {
            genesis,
            epoch_length: EPOCH,
            version,
        }))
    };
    let theirs = [ours[0].clone(), vec![3; 32]];
    let rooted = Version::Rooted as u64;
    assert!(record(rooted, &ours).is_ok());
    assert!(record(rooted, &theirs).is_err());
    assert!(record(rooted, &ours[..1]).is_err());
    assert!(record(rooted - 1, &theirs).is_ok(), "its id names none");
}

#[test]
fn a_genesis_without_a_version_stands_for_the_first_one_alone() {
    let mut founding = imported(2).founding().clone();
    let mut origin = Origin {
        trust: light::Trust {
            network: NETWORK.into(),
            epoch: 0,
            epoch_length: EPOCH,
            validators: vec![],
        },
        time: 0,
        genesis: founding.genesis,
        place: PLACE.into(),
    };
    let unrecorded = |origin: &Origin, founding: &Founding| {
        let verified = origin.verify(&RulesBundle::Created(founding.clone()));
        verified.ok().map(|verified| verified.unrecorded())
    };
    assert_eq!(founding.version, host::protocol::OLDEST);
    assert_eq!(unrecorded(&origin, &founding), Some(true));
    founding.version = host::protocol::CURRENT;
    assert_eq!(unrecorded(&origin, &founding), None);
    founding.version = host::protocol::OLDEST;
    origin.genesis = founded(founding.version, &[]);
    founding.genesis = origin.genesis;
    assert_eq!(unrecorded(&origin, &founding), Some(false));
    founding.version = host::protocol::CURRENT + 1;
    assert!(
        origin
            .verify(&RulesBundle::Created(founding.clone()))
            .is_err()
    );
    origin.genesis = founded(founding.version, &[]);
    founding.genesis = origin.genesis;
    assert!(origin.verify(&RulesBundle::Created(founding)).is_err());
}
