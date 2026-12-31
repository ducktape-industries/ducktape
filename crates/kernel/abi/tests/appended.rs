use abi::kernel::access::Party;
use abi::open::{Later, Open};
use abi::role::halo::{HaloCounted, PlacedAsk, PlacedRuns};
use abi::{BlobId, CryptoOp, HashKind, HostOp, Message, Principal, Scan};

fn framed(bytes: &[u8]) -> Vec<u8> {
    let len = u32::try_from(bytes.len()).unwrap();
    [len.to_le_bytes().as_slice(), bytes].concat()
}

fn number(value: u64) -> [u8; 8] {
    value.to_le_bytes()
}

fn tagged(tag: u8, fields: &[&[u8]]) -> Vec<u8> {
    [&[tag][..], &fields.concat()].concat()
}

#[test]
fn every_existing_principal_keeps_its_bytes() {
    assert_eq!(
        abi::encode(&Principal::Account(7)),
        tagged(0, &[&number(7)])
    );
    assert_eq!(abi::encode(&Principal::System), [1]);
}

#[test]
fn every_existing_party_keeps_its_bytes() {
    assert_eq!(abi::encode(&Party::Account(7)), tagged(0, &[&number(7)]));
    assert_eq!(
        abi::encode(&Party::Program("p".into())),
        tagged(1, &[&framed(b"p")])
    );
}

#[test]
fn every_existing_host_op_keeps_its_tag_and_bytes() {
    let key = || vec![7u8];
    let sha1 = BlobId::Sha1([9; 20]);
    let sha256 = BlobId::Sha256([9; 32]);
    let sha1_bytes = [&[1u8][..], &[9; 20]].concat();
    let sha256_bytes = [&[0u8][..], &[9; 32]].concat();
    let message = Message {
        target: "p".into(),
        payload: key(),
        reply: true,
        acting: Some(3),
    };
    let message_bytes = [&framed(b"p")[..], &framed(&[7]), &[1, 1], &number(3)].concat();
    let cases: Vec<(HostOp, Vec<u8>)> = vec![
        (HostOp::Get(key()), tagged(0, &[&framed(&[7])])),
        (
            HostOp::Set {
                key: key(),
                value: vec![8],
            },
            tagged(1, &[&framed(&[7]), &framed(&[8])]),
        ),
        (HostOp::Delete(key()), tagged(2, &[&framed(&[7])])),
        (
            HostOp::Scan(Scan::range(b"k".to_vec(), Some(b"l".to_vec()))),
            tagged(3, &[&framed(b"k"), &[1], &framed(b"l"), &[0, 0]]),
        ),
        (HostOp::CommittedGet(key()), tagged(4, &[&framed(&[7])])),
        (
            HostOp::CommittedScan(Scan::range(Vec::new(), None).reverse().limit(2)),
            tagged(5, &[&framed(&[]), &[0, 1, 1], &number(2)]),
        ),
        (
            HostOp::BlobPutAlone {
                hash: HashKind::Sha256,
                kind: "k".into(),
                body: key(),
            },
            tagged(6, &[&[0], &framed(b"k"), &framed(&[7])]),
        ),
        (HostOp::BlobGet(sha1), tagged(7, &[&sha1_bytes])),
        (HostOp::BlobStat(sha256), tagged(8, &[&sha256_bytes])),
        (
            HostOp::BlobRead {
                id: sha1,
                offset: 1,
                len: 2,
            },
            tagged(9, &[&sha1_bytes, &number(1), &number(2)]),
        ),
        (HostOp::Root("p".into()), tagged(10, &[&framed(b"p")])),
        (
            HostOp::Query {
                program: "p".into(),
                request: key(),
            },
            tagged(11, &[&framed(b"p"), &framed(&[7])]),
        ),
        (HostOp::Emit(message), tagged(12, &[&message_bytes])),
        (HostOp::Event(key()), tagged(13, &[&framed(&[7])])),
        (HostOp::Output(key()), tagged(14, &[&framed(&[7])])),
        (HostOp::Respond(key()), tagged(15, &[&framed(&[7])])),
        (
            HostOp::Crypto(CryptoOp::Sha256(key())),
            tagged(16, &[&[0], &framed(&[7])]),
        ),
        (
            HostOp::Await {
                target: "p".into(),
                payload: key(),
                acting: None,
            },
            tagged(17, &[&framed(b"p"), &framed(&[7]), &[0]]),
        ),
        (HostOp::Defer, vec![18]),
        (
            HostOp::Resume {
                frame: 1,
                ticket: 2,
                answer: Ok(key()),
            },
            tagged(19, &[&number(1), &number(2), &[1], &framed(&[7])]),
        ),
        (
            HostOp::Resource {
                program: "p".into(),
                key: "k".into(),
            },
            tagged(20, &[&framed(b"p"), &framed(b"k")]),
        ),
        (
            HostOp::SetOwned {
                key: key(),
                value: vec![8],
                kind: "k".into(),
            },
            tagged(21, &[&framed(&[7]), &framed(&[8]), &framed(b"k")]),
        ),
        (HostOp::BlobRelease(sha256), tagged(22, &[&sha256_bytes])),
        (
            HostOp::BlobPut {
                hash: HashKind::Sha1,
                kind: "k".into(),
                body: key(),
                line: vec![8],
            },
            tagged(23, &[&[1], &framed(b"k"), &framed(&[7]), &framed(&[8])]),
        ),
        (
            HostOp::BlobReleaseLines { prefix: key() },
            tagged(24, &[&framed(&[7])]),
        ),
        (HostOp::Client, vec![25]),
    ];
    for (op, bytes) in cases {
        assert_eq!(abi::encode(&op), bytes, "{op:?}");
        assert_eq!(abi::decode::<HostOp>(&bytes).unwrap(), op);
    }
}

#[test]
fn each_appended_variant_encodes_at_the_tag_after_the_last_existing_one() {
    assert!(abi::decode::<Principal>(&[2]).is_err());
    assert!(abi::decode::<Party>(&[2]).is_err());
    assert!(abi::decode::<HostOp>(&[26]).is_err());
    let carry = HostOp::Carry {
        target: "p".into(),
        payload: vec![7],
        account: 3,
    };
    assert_eq!(
        abi::encode(&carry),
        tagged(29, &[&framed(b"p"), &framed(&[7]), &number(3)])
    );
    assert_eq!(abi::decode::<HostOp>(&abi::encode(&carry)).unwrap(), carry);
    assert_eq!(carry.as_put(), None);
}

#[test]
fn the_halo_carrier_keeps_its_tags_and_still_answers_placements_at_tag_two() {
    use abi::carrier::halo::{Act, Answer, Read};
    assert_eq!(abi::encode(&Read::Lanes), [0]);
    assert_eq!(
        abi::encode(&Read::Node { key: vec![9] }),
        tagged(0x01, &[&framed(&[9])])
    );
    assert!(abi::decode::<Read>(&tagged(3, &[&framed(&[9]), &[0], &[0]])).is_err());
    let placements = Read::Placements {
        node: vec![9],
        after: None,
        limit: None,
    };
    assert_eq!(
        abi::encode(&placements),
        tagged(2, &[&framed(&[9]), &[0], &[0]])
    );
    assert_eq!(
        abi::decode::<Read>(&abi::encode(&placements)).unwrap(),
        placements
    );
    let none = Answer::Placements {
        placements: Vec::new(),
        next: None,
    };
    assert_eq!(abi::encode(&none), tagged(2, &[&number(0)[..4], &[0]]));
    assert_eq!(abi::decode::<Answer>(&abi::encode(&none)).unwrap(), none);
    let describe = Act::Describe {
        accepts: vec![abi::role::halo::Capability::Http],
    };
    assert_eq!(
        abi::encode(&describe),
        tagged(2, &[&1u32.to_le_bytes(), &[0]])
    );
}

#[test]
fn the_halo_carrier_answers_slots_with_their_grants_at_tag_four() {
    use abi::carrier::halo::{Answer, Granted, Read};
    use abi::role::halo::{Capability, Grants, Slot};
    let slots = Read::Slots {
        node: vec![9],
        after: None,
        limit: None,
    };
    assert_eq!(abi::encode(&slots), tagged(4, &[&framed(&[9]), &[0], &[0]]));
    assert_eq!(abi::decode::<Read>(&abi::encode(&slots)).unwrap(), slots);
    let none = Answer::Slots {
        slots: Vec::new(),
        next: None,
    };
    assert_eq!(abi::encode(&none), tagged(4, &[&number(0)[..4], &[0]]));
    let granted = Answer::Slots {
        slots: vec![Granted {
            slot: Slot {
                id: 1,
                node: vec![9],
                program: "compute".into(),
                folder: None,
                by: 2,
                since: 3,
            },
            grants: Grants {
                grants: vec![Capability::Http],
                targets: vec!["blobs".into()],
            },
        }],
        next: Some(1),
    };
    assert_eq!(
        abi::decode::<Answer>(&abi::encode(&granted)).unwrap(),
        granted
    );
}

#[test]
fn the_halo_carrier_holds_rows_a_later_build_grew_at_tag_six() {
    use abi::carrier::halo::{Answer, Held, Read};
    use abi::open::Open;
    use abi::role::halo::{Capability, Grants, Slot};
    let read = Read::Held {
        node: vec![9],
        after: None,
        limit: None,
    };
    assert_eq!(abi::encode(&read), tagged(6, &[&framed(&[9]), &[0], &[0]]));
    let slot = Slot {
        id: 1,
        node: vec![9],
        program: "compute".into(),
        folder: None,
        by: 2,
        since: 3,
    };
    let grants = Grants {
        grants: vec![Capability::Http, Capability::Other(40)],
        targets: Vec::new(),
    };
    let later = [abi::encode(&slot), abi::encode(&"a later field")].concat();
    let answer = Answer::Held {
        slots: vec![Held {
            id: 1,
            slot: Open::carried(later.clone()),
            grants: Open::of(&grants),
        }],
        next: None,
    };
    let sent = abi::encode(&answer);
    let Answer::Held { slots, .. } = abi::decode(&sent).unwrap() else {
        panic!("tag six answers Held");
    };
    assert_eq!(slots[0].slot.bytes(), later);
    assert_eq!(slots[0].slot.read(), Some(slot));
    assert_eq!(slots[0].grants.read(), Some(grants));
}

#[test]
fn what_a_process_runs_is_carried_whole_when_a_later_build_grew_it() {
    use abi::carrier::{Runs, WentBack, halo, valset};
    use abi::open::{Later, Open};

    let runs = |leaves, went_back, starts_again, caught_up| Runs {
        commit: Some(BlobId::Sha1([2; 20])),
        core: None,
        protocol: 5,
        leaves: Later(leaves),
        went_back: Later(went_back),
        starts_again: Later(starts_again),
        caught_up: Later(caught_up),
        keeps_logs: Later(false),
        in_app: Later(false),
        reads_given: Later(false),
    };
    let back = WentBack {
        core: BlobId::Sha1([3; 20]),
        decision: Some(4),
        why: "no".to_owned(),
    };
    let earlier = [&[1, 1][..], &[2; 20], &[0], &number(5)].concat();
    let leaving = [&earlier[..], &[1], &number(4)].concat();
    let returned = [
        &earlier[..],
        &[0, 1, 1],
        &[3; 20],
        &[1],
        &number(4),
        &framed(b"no"),
    ]
    .concat();
    let hears = [&returned[..], &[1]].concat();
    let caught_up = [&earlier[..], &[0, 0, 0, 1], &number(6)].concat();
    let in_an_app = [&caught_up[..], &[1, 1]].concat();
    let holds_to_rows = [&caught_up[..], &[1, 0, 1]].concat();
    let grown = [&caught_up[..], &[0, 0, 0, 1]].concat();
    let told = [
        (earlier, runs(None, None, false, None)),
        (leaving, runs(Some(4), None, false, None)),
        (returned, runs(None, Some(back.clone()), false, None)),
        (hears, runs(None, Some(back), true, None)),
        (caught_up, runs(None, None, false, Some(6))),
        (
            in_an_app,
            Runs {
                keeps_logs: Later(true),
                in_app: Later(true),
                ..runs(None, None, false, Some(6))
            },
        ),
        (
            holds_to_rows,
            Runs {
                keeps_logs: Later(true),
                reads_given: Later(true),
                ..runs(None, None, false, Some(6))
            },
        ),
        (grown, runs(None, None, false, Some(6))),
    ];
    for (bytes, read) in told {
        let told = Open::carried(bytes.clone());
        assert_eq!(told.read(), Some(read));
        let sent = framed(&bytes);
        let answered = [&[1][..], &sent].concat();
        assert_eq!(
            abi::encode(&halo::Act::Runs(told.clone())),
            tagged(4, &[&sent])
        );
        assert_eq!(
            abi::encode(&valset::Act::Runs(told.clone())),
            tagged(2, &[&sent])
        );
        assert_eq!(
            abi::encode(&halo::Answer::Runs(Some(told.clone()))),
            tagged(7, &[&answered])
        );
        assert_eq!(
            abi::encode(&valset::Answer::Runs(Some(told))),
            tagged(5, &[&answered])
        );
    }
}

#[test]
fn the_halo_carrier_reads_the_coordinators_at_tag_five() {
    use abi::carrier::halo::{Answer, Read};
    use abi::role::halo::{Coordinator, Coordinators};
    assert_eq!(abi::encode(&Read::Coordinators), vec![5]);
    assert_eq!(
        abi::decode::<Read>(&abi::encode(&Read::Coordinators)).unwrap(),
        Read::Coordinators
    );
    let none = Answer::Coordinators(Coordinators::default());
    assert_eq!(
        abi::encode(&none),
        tagged(5, &[&number(0), &number(0)[..4]])
    );
    let listed = Answer::Coordinators(Coordinators {
        sequence: 3,
        list: vec![Coordinator {
            key: vec![9],
            at: "coordinator.example:9100".into(),
        }],
    });
    assert_eq!(
        abi::decode::<Answer>(&abi::encode(&listed)).unwrap(),
        listed
    );
}

#[test]
fn a_grants_row_reaches_its_own_program_and_the_targets_it_names() {
    let row = abi::role::halo::Grants {
        grants: Vec::new(),
        targets: vec!["blobs".into()],
    };
    assert!(row.reaches("compute", "compute"));
    assert!(row.reaches("compute", "blobs"));
    assert!(!row.reaches("compute", "model"));
}

#[test]
fn a_halo_from_before_its_asks_were_counted_is_read_with_none_told() {
    let earlier = (
        Vec::<PlacedRuns>::new(),
        7u64,
        70u64,
        3u64,
        1u64,
        2u64,
        Some(5u64),
        9u64,
    );
    let told = HaloCounted {
        landed: 7,
        landing_us: 70,
        links: 3,
        links_relayed: 1,
        links_ended: 2,
        disk_free: Some(5),
        began_ms: 9,
        ..HaloCounted::default()
    };
    let read = |bytes: Vec<u8>| Open::<HaloCounted>::carried(bytes).read();
    assert_eq!(read(abi::encode(&earlier)), Some(told.clone()));
    let counted = HaloCounted {
        asks: Later(Some(vec![Open::of(&PlacedAsk::default())])),
        heads_begun: Later(Some(4)),
        ..told
    };
    let bytes = abi::encode(&counted);
    assert!(bytes.starts_with(&abi::encode(&earlier)));
    assert_eq!(read(bytes.clone()), Some(counted.clone()));
    let memory = abi::encode(&(None::<u64>, None::<u64>));
    let before_its_memory = bytes[..bytes.len() - memory.len()].to_vec();
    assert_eq!(read(before_its_memory), Some(counted));
    let earlier = ("model", "http", 3u64, 1u64, 90u64, 2u64, 40u64);
    let told = PlacedAsk {
        program: "model".to_owned(),
        ask: "http".to_owned(),
        answered: 3,
        refused: 1,
        took_us: 90,
        waiting: 2,
        longest_us: 40,
        ..PlacedAsk::default()
    };
    let read = Open::<PlacedAsk>::carried(abi::encode(&earlier)).read();
    assert_eq!(read, Some(told));
}
