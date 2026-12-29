use abi::Root;
use abi::version::Version;
use commonware_cryptography::Digestible as _;
use header_fixture::{
    EPOCH_LENGTH, HIDDEN, NAME, PROGRAM, Signed, proved, seat_keys, stamped, stamped_by,
};
use node::{Block, Form};

use super::*;

fn trusting(epoch: u64, seeds: &[u64]) -> Trust {
    Trust {
        network: NAME.into(),
        epoch_length: EPOCH_LENGTH,
        epoch,
        validators: seated(&seat_keys(seeds)).unwrap(),
    }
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
fn a_headed_blocks_heading_is_read_as_a_whole_block_is_and_no_larger_for_a_larger_block() {
    let trust = trusting(0, &[1, 2, 3, 4]);
    let first = EPOCH_LENGTH;
    let of = |form, frame| {
        let signed = Signed::by(1, &[1, 2, 3, 4]);
        stamped_by(form, frame, signed, first + 2, first)
    };
    const SMALL: &[u8] = &[1];
    const LARGE: &[u8] = &[1; 1 << 20];
    let whole = trust.read(PROGRAM, &of(Form::Whole, SMALL)).unwrap();
    let headed = [SMALL, LARGE].map(|frame| of(Form::Headed, frame));
    for proved in &headed {
        assert_eq!(trust.read(PROGRAM, proved).unwrap(), whole);
    }
    let [small, large] = headed.map(|proved| proved.header.block);
    assert_eq!(small.len(), large.len());
    assert_ne!(small, large);
}

#[test]
fn a_heading_that_names_another_body_than_the_signed_one_is_refused() {
    let trust = trusting(0, &[1, 2, 3, 4]);
    let first = EPOCH_LENGTH;
    let of = |frame| {
        let signed = Signed::by(1, &[1, 2, 3, 4]);
        stamped_by(Form::Headed, frame, signed, first + 2, first)
    };
    let mut proved = of(b"signed");
    proved.header.block = of(b"another").header.block;
    forged_with(trust.read(PROGRAM, &proved), "finalizes another block");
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

#[test]
fn a_certificate_alone_shows_until_which_round_its_validators_stood() {
    let trust = trusting(2, &[1, 2, 3, 4]);
    let stood = |trust: &Trust, signed: Signed<'static>| {
        let header = proved(signed).header;
        trust.stood(&Local, header.kind, &header.certificate)
    };
    let by = |epoch| stood(&trust, Signed::by(epoch, &[1, 2, 3, 4]));
    let earlier = by(2).unwrap();
    assert_eq!(earlier.epoch, 2);
    assert!(by(3).unwrap() > earlier);
    assert_eq!(
        by(1),
        Err(Refused::Earlier {
            trusted: 2,
            header: 1
        })
    );
    let short = Signed {
        signers: &[1, 2],
        ..Signed::by(2, &[1, 2, 3, 4])
    };
    assert!(stood(&trust, short).is_err());
    let others = trusting(2, &[1, 2, 3, 5]);
    assert!(stood(&others, Signed::by(2, &[1, 2, 3, 4])).is_err());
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
    for version in [
        Version::First,
        Version::Stowed,
        Version::Rooted,
        Version::Headed,
    ] {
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
