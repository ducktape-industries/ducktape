use super::*;

const EVERY: [Capability; 15] = Capability::ALL;

fn voted(grants: &[Capability], optional: &[Capability], targets: &[&str]) -> Voted {
    Voted {
        grants: Grants {
            grants: grants.to_vec(),
            targets: targets.iter().map(|&target| target.to_owned()).collect(),
        },
        optional: optional.to_vec(),
    }
}

fn each(program: &str, slot: PlacementId, given: Given) -> Owners {
    let row = GivenTo {
        slot,
        given: Open::of(&given),
    };
    Owners::Each(BTreeMap::from([(program.to_owned(), row)]))
}

#[test]
fn a_program_has_what_its_own_row_gives_it_and_the_one_beside_it_none_of_that() {
    let given = Given {
        powers: vec![Capability::Http, Capability::Shell],
        targets: vec!["chat".to_owned()],
        ..Given::default()
    };
    let owners = each("workspace", 3, given.clone());
    let asks = || voted(&[Capability::Http], &[Capability::Shell], &["chat"]);
    let stands = owners.gave("workspace", 3, asks(), &EVERY);
    assert_eq!(stands.named, given.powers);
    assert_eq!(stands.given, given);
    let beside = owners.gave("compute", 4, asks(), &EVERY);
    assert_eq!(beside.given, Given::default());
    assert_eq!(beside.named, []);
}

#[test]
fn a_row_given_for_an_earlier_slot_says_nothing_of_the_one_that_stands_now() {
    let given = Given {
        powers: vec![Capability::Http],
        ..Given::default()
    };
    let owners = each("model", 3, given);
    let stands = owners.gave("model", 5, voted(&[Capability::Http], &[], &[]), &EVERY);
    assert_eq!(stands.given, Given::default());
}

#[test]
fn a_row_goes_no_further_than_the_vote_and_this_computer() {
    let given = Given {
        powers: vec![Capability::Shell, Capability::Submit, Capability::Secrets],
        targets: vec!["chat".to_owned(), "identity".to_owned()],
        ..Given::default()
    };
    let owners = each("workspace", 3, given);
    let asks = voted(&[Capability::Submit], &[Capability::Shell], &["chat"]);
    let stands = owners.gave("workspace", 3, asks, &[Capability::Submit]);
    assert_eq!(stands.given.powers, [Capability::Submit]);
    assert_eq!(stands.given.targets, ["chat"]);
}

#[test]
fn a_part_of_a_power_the_vote_names_whole_is_given_by_its_own_name() {
    let given = Given {
        powers: vec![Capability::Confined, Capability::Upload],
        ..Given::default()
    };
    let owners = each("workspace", 3, given.clone());
    let asks = voted(&[Capability::Submit], &[Capability::Shell], &[]);
    let stands = owners.gave("workspace", 3, asks, &EVERY);
    assert_eq!(stands.given.powers, given.powers);
}

#[test]
fn an_earlier_halo_program_gives_what_it_gave_all_of_them_and_as_far() {
    let owners = Owners::Together {
        takes: vec![Capability::Shell, Capability::Lane, Capability::Loopback],
        anyones: vec![Capability::Counts],
    };
    let asks = voted(
        &[Capability::Submit],
        &[Capability::Shell, Capability::Loopback, Capability::Http],
        &["chat"],
    );
    let Stands { named, given } = owners.gave("workspace", 3, asks, &EVERY);
    let told = [Capability::Submit, Capability::Shell, Capability::Loopback];
    assert_eq!(named, told);
    for held in [
        Capability::Confined,
        Capability::Upload,
        Capability::Counts,
        Capability::Shell,
    ] {
        assert!(given.has(held), "{held:?}");
    }
    for not in [Capability::Http, Capability::Lane, Capability::Abroad] {
        assert!(!given.has(not), "{not:?}");
    }
    assert!(given.reaches("workspace", "chat"));
    assert!(given.calls("127.0.0.1:26659".parse().unwrap()));
    let etc = |writable| Opened {
        path: "/etc".to_owned(),
        writable,
    };
    assert!(given.opens(&etc(false)));
    assert!(!given.opens(&etc(true)));
}

#[test]
fn rows_are_read_only_while_the_code_that_keeps_them_runs() {
    let programs = ["model".to_owned(), "compute".to_owned()];
    let (keeps, runs) = (BlobId::Sha256([1; 32]), BlobId::Sha256([2; 32]));
    let row = GivenTo {
        slot: 3,
        given: Open::of(&Given::default()),
    };
    let found = || {
        vec![
            Sought::Written(abi::encode(&keeps)),
            Sought::Written(abi::encode(&Open::of(&row))),
            Sought::Missing,
        ]
    };
    let read = rows(found(), &programs, keeps).unwrap();
    assert_eq!(
        read,
        Some(BTreeMap::from([("model".to_owned(), row.clone())]))
    );
    assert_eq!(rows(found(), &programs, runs), Ok(None));
    let unmarked = vec![Sought::Missing, Sought::Missing, Sought::Missing];
    assert_eq!(rows(unmarked, &programs, keeps), Ok(None));
}

#[test]
fn a_row_this_halo_can_not_read_gives_nothing_rather_than_what_all_of_them_had() {
    let code = BlobId::Sha256([1; 32]);
    let unread = abi::encode(&Open::<GivenTo>::carried(vec![7]));
    let found = vec![Sought::Written(abi::encode(&code)), Sought::Written(unread)];
    let read = rows(found, &["model".to_owned()], code).unwrap();
    assert_eq!(read, Some(BTreeMap::new()));
}

#[test]
fn a_row_stands_at_its_computer_and_its_program() {
    let keys: Vec<Vec<u8>> = sought(&[7, 0], &["o/model".to_owned()])
        .into_iter()
        .map(|seek| seek.key)
        .collect();
    let row = [
        b"given/".as_slice(),
        &[7, 0, 0xFF, 0, 0],
        b"o/model",
        &[0, 0],
    ]
    .concat();
    assert_eq!(keys, [b"given-by-name".to_vec(), row]);
}
