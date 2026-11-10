use abi::Refusal;
use abi::role::crosspond::{
    Acked, CertificateKind, Door, Header, Holder, LinkId, Op, Opened, Packet, Proven, ProvenAck,
    ProvenLow, Query, Relay, Reply, Settled, StateProof, Status, commitment_key, halos_key,
    low_key, opened_key, relays_key, settled_key,
};

fn tag(value: &impl borsh::BorshSerialize) -> u8 {
    abi::encode(value)[0]
}

fn packet() -> Packet {
    Packet {
        source: 1,
        destination: 2,
        seq: 1,
        from: 18,
        name: "chief".into(),
        via: None,
        port: "chat".into(),
        op: vec![7],
        sent: 9,
        deadline: None,
    }
}

fn proof() -> StateProof {
    StateProof {
        location: 3,
        proof: vec![4],
    }
}

fn header() -> Header {
    Header {
        kind: CertificateKind::Ed25519SimplexFinalize,
        block: vec![1],
        certificate: vec![2],
        roots: vec![(
            0,
            abi::ProgramRoot {
                program: "crosspond".into(),
                root: abi::Root([3; 32]),
                size: 5,
            },
        )],
        roots_proof: vec![6],
        validators: vec![vec![4; 32]],
        validators_proof: proof(),
    }
}

#[test]
fn a_network_without_crosspond_still_fills_every_role_it_must() {
    assert_eq!(abi::role::CROSSPOND, "crosspond");
    assert!(!abi::role::REQUIRED.contains(&abi::role::CROSSPOND));
}

#[test]
fn commitment_keys_name_the_writers_link_and_order_by_sequence_number() {
    let link: LinkId = 2;
    let key = commitment_key(link, 1);
    assert_eq!(
        key,
        [b"out/".as_slice(), &2u64.to_be_bytes(), &1u64.to_be_bytes()].concat()
    );
    let sequence = [1u64, 2, 255, 256, 65_536, u64::from(u32::MAX) + 1, u64::MAX];
    let keys: Vec<Vec<u8>> = sequence
        .iter()
        .map(|seq| commitment_key(link, *seq))
        .collect();
    let mut sorted = keys.clone();
    sorted.sort();
    assert_eq!(sorted, keys);
    assert_ne!(commitment_key(3, 1), key);
}

#[test]
fn settled_and_low_keys_name_their_link_and_order_by_sequence_number() {
    let link: LinkId = 2;
    assert_eq!(
        settled_key(link, 1),
        [
            b"settled/".as_slice(),
            &2u64.to_be_bytes(),
            &1u64.to_be_bytes()
        ]
        .concat()
    );
    assert_eq!(
        low_key(link, 1),
        [b"low/".as_slice(), &2u64.to_be_bytes(), &1u64.to_be_bytes()].concat()
    );
    for key in [settled_key, low_key] {
        let keys: Vec<Vec<u8>> = [1u64, 255, 256, u64::MAX]
            .iter()
            .map(|seq| key(link, *seq))
            .collect();
        let mut sorted = keys.clone();
        sorted.sort();
        assert_eq!(sorted, keys);
        assert_ne!(key(3, 1), key(link, 1));
    }
    assert_ne!(settled_key(link, 1), commitment_key(link, 1));
}

#[test]
fn the_opened_and_relays_rows_sit_under_the_writers_link_and_the_halos_row_beside_them() {
    assert_eq!(
        opened_key(5),
        [b"opened/".as_slice(), &5u64.to_be_bytes()].concat()
    );
    assert_eq!(
        relays_key(5),
        [b"relays/".as_slice(), &5u64.to_be_bytes()].concat()
    );
    assert_eq!(halos_key(), b"halos".to_vec());
    let opened = Opened {
        network: [1; 32],
        peer: Some(7),
        validators: [2; 32],
    };
    let fields = [[1u8; 32].as_slice(), &[1], &7u64.to_le_bytes(), &[2; 32]].concat();
    assert_eq!(abi::encode(&opened), fields);
}

#[test]
fn a_settled_row_binds_its_packet_and_reads_back_in_an_answer() {
    let settled = Settled {
        source: 1,
        destination: 2,
        seq: 3,
        packet: [4; 32],
        result: Err(Refusal::new("stale", "the deadline passed")),
    };
    let result: Result<Vec<u8>, Refusal> = Err(Refusal::new("stale", "the deadline passed"));
    let fields = [
        1u64.to_le_bytes().as_slice(),
        &2u64.to_le_bytes(),
        &3u64.to_le_bytes(),
        &[4; 32],
        &abi::encode(&result),
    ]
    .concat();
    assert_eq!(abi::encode(&settled), fields);
    let answer = Acked {
        height: 5,
        header: None,
        acks: vec![ProvenAck {
            settled,
            proof: proof(),
        }],
    };
    assert_eq!(abi::decode::<Acked>(&abi::encode(&answer)).unwrap(), answer);
}

#[test]
fn a_proven_delivery_with_no_header_no_low_water_and_no_packets_is_exactly_the_deliver_head() {
    use abi::role::crosspond::DELIVER_HEAD;
    let bare = Op::DeliverProven {
        link: u64::MAX,
        height: u64::MAX,
        header: None,
        low: None,
        packets: Vec::new(),
    };
    assert_eq!(abi::encode(&bare).len(), DELIVER_HEAD);
}

#[test]
fn tags_6_and_8_are_retired_and_no_op_decodes_from_them() {
    for tag in [6u8, 8] {
        let mut retired = vec![tag];
        retired.extend_from_slice(&[1; 32]);
        retired.extend_from_slice(&1u64.to_le_bytes());
        retired.extend_from_slice(&0u32.to_le_bytes());
        assert!(abi::decode::<Op>(&retired).is_err(), "tag {tag}");
    }
}

#[test]
fn a_certificate_kind_the_abi_does_not_name_fails_at_its_own_byte() {
    assert_eq!(abi::encode(&CertificateKind::Ed25519SimplexFinalize), [0]);
    let unknown = borsh::from_slice::<CertificateKind>(&[1]).unwrap_err();
    assert_eq!(unknown.kind(), std::io::ErrorKind::InvalidData);
    let header = Header {
        kind: CertificateKind::Ed25519SimplexFinalize,
        block: vec![1],
        certificate: vec![2],
        roots: Vec::new(),
        roots_proof: Vec::new(),
        validators: Vec::new(),
        validators_proof: proof(),
    };
    let mut bytes = abi::encode(&header);
    assert_eq!(bytes[0], 0);
    bytes[0] = 1;
    let refused = borsh::from_slice::<Header>(&bytes).unwrap_err();
    assert_eq!(refused.to_string(), unknown.to_string());
    let alone = borsh::from_slice::<Header>(&[1]).unwrap_err();
    assert_eq!(alone.kind(), std::io::ErrorKind::InvalidData);
    assert_eq!(alone.to_string(), unknown.to_string());
    assert!(abi::decode::<Header>(&bytes).is_err());
}

#[test]
fn the_crosspond_role_takes_its_ops_at_their_tags() {
    let network = [1; 32];
    let link: LinkId = 4;
    let kind = CertificateKind::Ed25519SimplexFinalize;
    let ops = [
        (
            0,
            Op::Open {
                network,
                name: "sealpond".into(),
                epoch_length: 64,
                epoch: 0,
                kind,
                validators: Vec::new(),
                peer: Some(9),
            },
        ),
        (
            1,
            Op::Repin {
                link,
                epoch: 1,
                kind,
                validators: Vec::new(),
            },
        ),
        (2, Op::Close { link }),
        (
            3,
            Op::Port {
                role: "chat".into(),
                from: vec![link],
            },
        ),
        (
            4,
            Op::Send {
                to: link,
                port: "chat".into(),
                op: vec![7],
                deadline: None,
            },
        ),
        (
            5,
            Op::SendFor {
                to: link,
                port: "chat".into(),
                op: vec![7],
                deadline: Some(5),
                account: 18,
                told: Some(vec![9]),
            },
        ),
        (
            7,
            Op::Header {
                link,
                header: header(),
            },
        ),
        (
            9,
            Op::DeliverProven {
                link,
                height: 1,
                header: None,
                low: Some(ProvenLow {
                    n: 2,
                    proof: proof(),
                }),
                packets: vec![Proven {
                    packet: packet(),
                    proof: proof(),
                }],
            },
        ),
        (
            10,
            Op::Hold {
                holder: Holder::Account(17),
            },
        ),
        (
            11,
            Op::Acked {
                link,
                acked: Acked {
                    height: 3,
                    header: None,
                    acks: Vec::new(),
                },
            },
        ),
        (
            12,
            Op::Relays {
                link,
                relays: Vec::new(),
            },
        ),
        (
            13,
            Op::Join {
                network,
                name: "testpond".into(),
                genesis: 1,
                epoch_length: 64,
                header: header(),
                peer: 9,
                opened: proof(),
                halos: Vec::new(),
                halos_proof: proof(),
            },
        ),
        (
            14,
            Op::Door {
                door: Some(Door {
                    roles: vec!["chat".into()],
                    welcome: None,
                }),
            },
        ),
        (
            15,
            Op::Confirm {
                link,
                peer: 9,
                header: header(),
                opened: proof(),
            },
        ),
        (
            16,
            Op::Halos {
                halos: vec![Relay {
                    key: vec![3; 32],
                    at: "halo.example:9100".into(),
                }],
            },
        ),
    ];
    for (expected, op) in ops {
        assert_eq!(tag(&op), expected, "{op:?}");
        assert_eq!(abi::decode::<Op>(&abi::encode(&op)).unwrap(), op);
    }
    assert_eq!(
        abi::encode(&Op::Close { link }),
        [&[2u8][..], &4u64.to_le_bytes()].concat()
    );
}

#[test]
fn the_crosspond_role_asks_and_answers_at_its_tags() {
    let network = [1; 32];
    let link: LinkId = 4;
    let queries = [
        (0, Query::Link { link }),
        (1, Query::Outbound { to: link, after: 0 }),
        (
            2,
            Query::Receipts {
                from: link,
                after: 0,
            },
        ),
        (3, Query::Status { to: link, seq: 1 }),
        (4, Query::Ports),
        (7, Query::Home),
        (
            8,
            Query::Linked {
                name: "sealpond".into(),
                after: None,
                limit: Some(2),
            },
        ),
        (9, Query::Holder),
        (
            11,
            Query::Relays {
                after: Some(link),
                limit: None,
            },
        ),
        (12, Query::Low { to: link }),
        (13, Query::Door),
        (
            14,
            Query::To {
                network,
                after: None,
                limit: None,
            },
        ),
        (15, Query::Halos),
    ];
    for (expected, query) in queries {
        assert_eq!(tag(&query), expected, "{query:?}");
        assert_eq!(abi::decode::<Query>(&abi::encode(&query)).unwrap(), query);
    }
    for retired in [5u8, 6, 10] {
        assert!(abi::decode::<Query>(&[retired]).is_err(), "tag {retired}");
    }
    let refused = Refusal::new("invalid_input", "chat: Op did not decode");
    let replies = [
        (0, Reply::Link(None)),
        (1, Reply::Outbound(vec![packet()])),
        (2, Reply::Receipts(Vec::new())),
        (3, Reply::Status(Some(Status::Done(Err(refused))))),
        (4, Reply::Ports(Default::default())),
        (7, Reply::Home(network)),
        (
            8,
            Reply::Linked {
                links: vec![link],
                next: Some(link),
            },
        ),
        (9, Reply::Holder(Holder::Accounts(vec![17, 21]))),
        (
            11,
            Reply::Relays {
                relays: vec![(link, Vec::new())],
                next: None,
            },
        ),
        (12, Reply::Low(Some(2))),
        (13, Reply::Door(None)),
        (15, Reply::Halos(Vec::new())),
    ];
    let holders = [
        Holder::Vote,
        Holder::Account(17),
        Holder::Accounts(vec![17]),
    ];
    for (expected, holder) in holders.into_iter().enumerate() {
        assert_eq!(usize::from(tag(&holder)), expected, "{holder:?}");
    }
    assert!(Holder::Accounts(vec![17, 22]).lists(22));
    assert!(!Holder::Vote.lists(17));
    for (expected, reply) in replies {
        assert_eq!(tag(&reply), expected, "{reply:?}");
        assert_eq!(abi::decode::<Reply>(&abi::encode(&reply)).unwrap(), reply);
    }
    let statuses = [
        Status::Pending,
        Status::Refused {
            reason: "crosspond: Op did not decode".into(),
        },
        Status::Done(Ok(Vec::new())),
    ];
    for (expected, status) in statuses.into_iter().enumerate() {
        assert_eq!(usize::from(tag(&status)), expected, "{status:?}");
    }
}

#[test]
fn a_varint_counts_seven_bits_a_byte() {
    let widths = [0, 1, 127, 128, 16_383, 16_384, 1 << 24, 1 << 62, u64::MAX]
        .map(abi::role::crosspond::varint_len);
    assert_eq!(widths, [1, 1, 1, 2, 2, 3, 4, 9, 10]);
}

#[test]
fn a_packet_to_a_longer_named_network_has_that_much_less_room() {
    use abi::BLOCK_BYTES;
    use abi::role::crosspond::{RELAY_FRAME_ROOM, max_packet};
    assert_eq!(max_packet(""), BLOCK_BYTES - RELAY_FRAME_ROOM);
    assert_eq!(max_packet("sealpond"), max_packet("") - "sealpond".len());
    assert_eq!(max_packet(&"n".repeat(BLOCK_BYTES)), 0);
}

#[test]
fn a_relay_frame_makes_room_for_its_envelopes_target_deliver_fields_and_longest_proof() {
    use abi::role::crosspond::{
        BLOCK_ENVELOPE, DELIVER_FIELDS, FRAME_ENVELOPE, LONGEST_OP_PROOF, RELAY_FRAME_ROOM,
    };
    let terms = [
        BLOCK_ENVELOPE,
        FRAME_ENVELOPE,
        DELIVER_FIELDS,
        LONGEST_OP_PROOF,
        RELAY_FRAME_ROOM,
    ];
    assert_eq!(terms, [115, 159, 35, 3924, 4297]);
}

#[test]
fn a_linked_networks_user_is_a_foreign_identity_account_named_by_its_link() {
    use abi::role::identity::{FOREIGN, Kind, Op as Identity, Query as Ask};
    assert_eq!(FOREIGN, 1 << 63);
    let kind = Kind::Foreign {
        link: 4,
        account: 18,
    };
    assert_eq!(
        abi::encode(&kind),
        [&[3u8][..], &4u64.to_le_bytes(), &18u64.to_le_bytes()].concat()
    );
    let issue = Identity::Foreign {
        link: 4,
        account: 18,
        name: "chief".into(),
    };
    assert_eq!(tag(&issue), 19);
    assert_eq!(
        abi::decode::<Identity>(&abi::encode(&issue)).unwrap(),
        issue
    );
    let ask = Ask::OfForeign {
        link: 4,
        account: 18,
    };
    assert_eq!(tag(&ask), 17);
    assert_eq!(abi::decode::<Ask>(&abi::encode(&ask)).unwrap(), ask);
}
