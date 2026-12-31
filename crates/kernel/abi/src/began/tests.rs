// The versions of every tag a block brings the kernel. A list is closed once its change is on
// main: a new tag goes under its own change's version, here and in `LATER`. `First` holds every tag
// the stable release a7d171dd reads, since that build reads them at version 2.
use std::collections::BTreeSet;

use super::*;
use crate::kernel::validators::Member;
use crate::role::halo::Capability;
use crate::session::{Event, Input, Log, Replay, Sent, Session, Tick};
use crate::{BlobId, CryptoOp, encode};

const TAGS: [(Version, &[&str]); 12] = [
    (
        Version::First,
        &[
            "BlobId 0 Sha256",
            "BlobId 1 Sha1",
            "Capability 0 Http",
            "Capability 1 Secrets",
            "Capability 2 Process",
            "Capability 3 Workdir",
            "Capability 4 Submit",
            "Capability 5 Lane",
            "Capability 6 Shell",
            "Capability 8 Screen",
            "Capability 9 Input",
            "CryptoOp 0 Sha256",
            "CryptoOp 1 Verify",
            "Event 0 Joined",
            "Event 1 Sent",
            "Event 2 Left",
            "HashKind 0 Sha256",
            "HashKind 1 Sha1",
            "HostOp 0 Get",
            "HostOp 1 Set",
            "HostOp 2 Delete",
            "HostOp 3 Scan",
            "HostOp 4 CommittedGet",
            "HostOp 5 CommittedScan",
            "HostOp 6 BlobPutAlone",
            "HostOp 7 BlobGet",
            "HostOp 8 BlobStat",
            "HostOp 9 BlobRead",
            "HostOp 10 Root",
            "HostOp 11 Query",
            "HostOp 12 Emit",
            "HostOp 13 Event",
            "HostOp 14 Output",
            "HostOp 15 Respond",
            "HostOp 16 Crypto",
            "HostOp 17 Await",
            "HostOp 18 Defer",
            "HostOp 19 Resume",
            "HostOp 20 Resource",
            "HostOp 21 SetOwned",
            "HostOp 22 BlobRelease",
            "HostOp 23 BlobPut",
            "HostOp 24 BlobReleaseLines",
            "HostOp 25 Client",
            "HostOp 27 BlobHold",
            "HostOp 28 Replay",
            "HostOp 29 Carry",
            "Scheme 0 Ed25519",
            "Scheme 1 Secp256k1",
            "Scheme 2 Secp256r1",
            "Scheme 3 Bls12381",
            "Scheme 5 MlDsa65",
            "Scheme 6 SlhDsaSha2_192s",
            "carrier::Act 0 Halo",
            "carrier::Act 1 Valset",
            "carrier::Act 2 Sessions",
            "halo::Act 0 Register",
            "halo::Act 1 Unplace",
            "halo::Act 2 Describe",
            "reads::Op 0 Read",
            "reads::Op 1 Answer",
            "reads::Op 2 Ready",
            "reads::Op 3 Prepare",
            "reads::Op 4 PreparedAnswer",
            "sessions::Act 0 Claim",
            "sessions::Act 1 Commit",
            "sessions::Act 2 Release",
            "sessions::Act 3 Settle",
            "valset::Act 0 Enroll",
            "valset::Act 1 Declare",
        ],
    ),
    (Version::Bulk, &[]),
    (
        Version::OpenWords,
        &[
            "Capability 10 Loopback",
            "Capability 11 Command",
            "Capability 12 Counts",
            "Capability 13 Confined",
            "Capability 14 Abroad",
            "Capability 15 Upload",
            "Capability 255 Other",
        ],
    ),
    (Version::Unrunnable, &["halo::Act 3 Unrunnable"]),
    (Version::Trial, &[]),
    (Version::Settled, &[]),
    (
        Version::Running,
        &["halo::Act 4 Runs", "valset::Act 2 Runs"],
    ),
    (
        Version::RoomFaults,
        &["sessions::Act 4 Unsigned", "sessions::Act 5 Fail"],
    ),
    (Version::Growth, &["sessions::Act 6 Checked"]),
    (Version::Replied, &["reads::Op 5 Reply"]),
    (
        Version::Prepared,
        &["carrier::Act 3 Programs", "programs::Act 0 Prepared"],
    ),
    (
        Version::Stowed,
        &[
            "HostOp 30 BlobUnread",
            "HostOp 31 BlobStowed",
            "HostOp 32 BlobStow",
            "HostOp 33 BlobStowage",
            "HostOp 34 BlobReaders",
        ],
    ),
];

const OLD: u64 = Version::First as u64;
const NEW: u64 = Version::Bulk as u64;

const ONE_LATER: &[Later] = &[Later {
    kind: SCHEME,
    tag: Scheme::SlhDsaSha2_192s as u8,
    name: "SlhDsaSha2_192s",
    version: Version::Bulk,
}];

fn read_with_one_later<T: Asked>(bytes: &[u8], version: u64) -> Result<T, Refusal> {
    let reads = Reads {
        later: ONE_LATER,
        version,
    };
    reads.decode(bytes)
}

fn tags_of(root: &Root) -> impl Iterator<Item = (String, u8, String)> + '_ {
    root.schema
        .definitions()
        .flat_map(|(declared, definition)| {
            let variants = match definition {
                Definition::Enum { variants, .. } => variants.as_slice(),
                _ => &[],
            };
            let is_std = declared.contains('<');
            let kind = root.kind(declared).to_owned();
            variants
                .iter()
                .filter(move |_| !is_std)
                .map(move |(tag, name, _)| {
                    (kind.clone(), u8::try_from(*tag).unwrap(), name.clone())
                })
        })
}

fn reached() -> BTreeSet<(u64, String)> {
    let acts = [
        (0, "Halo", &HALO_ACT),
        (1, "Valset", &VALSET_ACT),
        (2, "Sessions", &SESSIONS_ACT),
        (3, "Programs", &PROGRAMS_ACT),
    ];
    let act_tags = acts
        .iter()
        .map(|(tag, name, _)| (ACT.to_owned(), *tag, (*name).to_owned()));
    [&HOST_OP, &READS_OP]
        .into_iter()
        .chain(acts.map(|(_, _, root)| root))
        .flat_map(|root| tags_of(root))
        .chain(act_tags)
        .map(|(kind, tag, name)| (began(&kind, tag), format!("{kind} {tag} {name}")))
        .collect()
}

#[test]
fn every_tag_that_reaches_the_kernel_names_the_version_it_began_at() {
    let listed: BTreeSet<(u64, String)> = TAGS
        .iter()
        .flat_map(|(version, tags)| tags.iter().map(|tag| (*version as u64, (*tag).to_owned())))
        .collect();
    let reached = reached();
    let unlisted: Vec<_> = reached.difference(&listed).collect();
    let gone: Vec<_> = listed.difference(&reached).collect();
    assert_eq!((unlisted, gone), (Vec::new(), Vec::new()));
}

#[test]
fn a_later_tag_reads_the_same_by_its_number_and_by_its_name() {
    let reached = reached();
    for later in LATER {
        let row = format!("{} {} {}", later.kind, later.tag, later.name);
        assert!(reached.contains(&(later.version as u64, row)), "{later:?}");
        assert!(later.version > Version::First);
    }
    for table in [LATER, ONE_LATER] {
        for later in table {
            let version = later.version as u64;
            assert_eq!(began_in(table, later.kind, later.tag), version);
            assert_eq!(named_in(table, later.kind, later.name), version);
        }
        assert_eq!(began_in(table, "HostOp", 0), FIRST);
        assert_eq!(named_in(table, "HostOp", "Get"), FIRST);
    }
}

#[test]
fn a_block_of_the_oldest_version_reads_each_scheme_as_the_last_stable_release_does() {
    for scheme in [
        Scheme::Ed25519,
        Scheme::Secp256k1,
        Scheme::Secp256r1,
        Scheme::Bls12381,
        Scheme::MlDsa65,
        Scheme::SlhDsaSha2_192s,
    ] {
        for asked in [verify, replay] {
            let bytes = encode(&asked(scheme));
            let stable = crate::decode::<HostOp>(&bytes);
            assert!(stable.is_ok(), "{scheme:?}");
            assert_eq!(decode_at::<HostOp>(&bytes, OLD), stable);
        }
        let bytes = encode(&commit(scheme));
        let stable = crate::decode::<carrier::Act>(&bytes);
        assert!(stable.is_ok(), "{scheme:?}");
        assert_eq!(decode_at::<carrier::Act>(&bytes, OLD), stable);
    }
}

#[test]
fn the_oldest_version_refuses_an_unnamed_word_as_the_last_stable_release_does() {
    let named = encode(&describe(&[0, 9]));
    assert_eq!(
        decode_at::<carrier::Act>(&named, OLD),
        crate::decode(&named)
    );
    for bytes in [[0, 200], [200, 201], [7, 0]] {
        let first = bytes.into_iter().find(|byte| ![0, 9].contains(byte));
        let refused = decode_at::<carrier::Act>(&encode(&describe(&bytes)), OLD);
        assert_eq!(refused, Err(unknown(first.unwrap())));
    }
}

#[test]
fn a_request_is_walked_only_where_it_can_hold_a_tag_its_version_leaves_out() {
    let at = |later, version| Reads { later, version };
    assert!(!at(LATER, OLD).whole(&HOST_OP));
    assert!(at(LATER, Version::NEWEST as u64).whole(&HOST_OP));
    assert!(!at(LATER, OLD).whole(&SESSIONS_ACT));
    assert!(!at(LATER, OLD).whole(&HALO_ACT));
    assert!(!at(LATER, Version::OpenWords as u64).whole(&HALO_ACT));
    assert!(at(LATER, Version::NEWEST as u64).whole(&HALO_ACT));
    assert!(at(LATER, Version::NEWEST as u64).whole(&SESSIONS_ACT));
    for root in [&HOST_OP, &SESSIONS_ACT] {
        assert!(!at(ONE_LATER, OLD).whole(root));
        assert!(at(ONE_LATER, NEW).whole(root));
    }
    let root = &[Later {
        kind: "halo::Act",
        tag: 2,
        name: "Describe",
        version: Version::Bulk,
    }];
    assert!(!at(root, OLD).whole(&HALO_ACT));
}

#[test]
fn an_acts_root_is_the_one_its_own_tag_carries() {
    let session = Session {
        program: "town".into(),
        room: "plaza".into(),
    };
    let acts = [
        carrier::Act::Halo(carrier::halo::Act::Register { owner: 1 }),
        carrier::Act::Valset(carrier::valset::Act::Declare { speaks: Vec::new() }),
        carrier::Act::Sessions(carrier::sessions::Act::Claim(session)),
        carrier::Act::Programs(carrier::programs::Act::Prepared {
            code: BlobId::Sha256([9; 32]),
        }),
    ];
    for act in acts {
        let name = match &act {
            carrier::Act::Halo(_) => "halo::Act",
            carrier::Act::Valset(_) => "valset::Act",
            carrier::Act::Sessions(_) => "sessions::Act",
            carrier::Act::Programs(_) => "programs::Act",
        };
        assert_eq!(act_root(encode(&act)[0]).unwrap().name, name);
    }
}

#[test]
fn what_a_process_runs_is_told_and_read_from_the_version_its_act_began_at() {
    let key = vec![1; 32];
    let runs = || {
        crate::open::Open::of(&carrier::Runs {
            commit: Some(BlobId::Sha1([2; 20])),
            core: None,
            protocol: 5,
            leaves: crate::open::Later(None),
            went_back: crate::open::Later(None),
            starts_again: crate::open::Later(false),
            caught_up: crate::open::Later(None),
            keeps_logs: crate::open::Later(false),
            in_app: crate::open::Later(false),
            reads_given: crate::open::Later(false),
        })
    };
    let told = [
        (
            carrier::Act::Halo(carrier::halo::Act::Runs(runs())),
            carrier::Read::Halo(carrier::halo::Read::Runs { key: key.clone() }),
            4,
        ),
        (
            carrier::Act::Valset(carrier::valset::Act::Runs(runs())),
            carrier::Read::Valset(carrier::valset::Read::Runs { key: key.clone() }),
            2,
        ),
    ];
    let began = Version::Running as u64;
    for (act, read, tag) in told {
        let sent = encode(&act);
        let refused = decode_at::<carrier::Act>(&sent, began - 1).unwrap_err();
        assert_eq!(refused, unknown(tag));
        assert_eq!(decode_at::<carrier::Act>(&sent, began), Ok(act));
        assert_eq!(read.began(), began);
    }
    let listed = carrier::Read::Halo(carrier::halo::Read::Node { key });
    assert_eq!(listed.began(), FIRST);
}

#[test]
fn a_word_begins_where_the_byte_of_any_word_of_its_enum_does() {
    for other in LATER.iter().filter(|later| later.name == OTHER) {
        let words = LATER.iter().filter(|later| later.kind == other.kind);
        for word in words {
            assert_eq!(word.version, other.version, "{word:?}");
        }
    }
}

#[test]
fn a_word_with_no_name_here_reads_from_the_version_words_opened() {
    let opened = Version::OpenWords as u64;
    let words = Root::of::<Vec<Capability>>("accepts");
    let unread_from = |byte, version| {
        let listed = encode(&vec![Capability::Http, Capability::of_byte(byte)]);
        let reads = Reads {
            later: LATER,
            version,
        };
        words.unread_from(&listed, reads)
    };
    assert_eq!(unread_from(9, opened - 1), None);
    for byte in [10, 11, 12, 13, 14, 15, 200] {
        assert_eq!(unread_from(byte, opened - 1), Some(5));
        assert_eq!(unread_from(byte, opened), None);
        assert_eq!(Capability::of_byte(byte).began(), opened);
    }
    assert_eq!(Capability::Input.began(), OLD);
    let act = describe(&[0, 200]);
    assert_eq!(decode_at::<carrier::Act>(&encode(&act), opened), Ok(act));
}

fn describe(accepts: &[u8]) -> carrier::Act {
    let accepts = accepts.iter().map(|byte| Capability::of_byte(*byte));
    carrier::Act::Halo(carrier::halo::Act::Describe {
        accepts: accepts.collect(),
    })
}

fn verify(scheme: Scheme) -> HostOp {
    HostOp::Crypto(CryptoOp::Verify {
        scheme,
        key: vec![1; 48],
        namespace: Vec::new(),
        message: vec![2; 3],
        signature: vec![3; 5],
    })
}

fn sent(scheme: Scheme) -> Input {
    Input {
        account: 7,
        event: Event::Sent(Sent {
            seq: 1,
            body: vec![4; 9],
            scheme,
            key: vec![1; 48],
            proof: vec![3; 5],
        }),
    }
}

fn joined() -> Input {
    Input {
        account: 7,
        event: Event::Joined,
    }
}

fn replay(scheme: Scheme) -> HostOp {
    HostOp::Replay(Replay {
        program: "town".into(),
        code: BlobId::Sha256([5; 32]),
        state: vec![(vec![1], vec![2; 40])],
        prev_root: crate::Root([6; 32]),
        tick: 3,
        inputs: vec![joined(), sent(scheme)],
    })
}

#[test]
fn a_request_reads_from_the_version_its_newest_tag_began_at() {
    for asked in [verify, replay] {
        let older = encode(&asked(Scheme::MlDsa65));
        assert_eq!(
            read_with_one_later::<HostOp>(&older, OLD),
            crate::decode(&older)
        );
        let newer = encode(&asked(Scheme::SlhDsaSha2_192s));
        let refused = read_with_one_later::<HostOp>(&newer, OLD).unwrap_err();
        assert_eq!(refused, unknown(6));
        assert_eq!(
            read_with_one_later::<HostOp>(&newer, NEW),
            crate::decode(&newer)
        );
    }
}

fn commit(scheme: Scheme) -> carrier::Act {
    let log = Log {
        session: Session {
            program: "town".into(),
            room: "plaza".into(),
        },
        code: BlobId::Sha256([5; 32]),
        from: 1,
        to: 2,
        snapshot: vec![(vec![1], vec![2; 40])],
        present: vec![7],
        ticks: vec![
            Tick {
                tick: 1,
                inputs: vec![joined()],
                root: crate::Root([6; 32]),
            },
            Tick {
                tick: 2,
                inputs: vec![joined(), sent(scheme)],
                root: crate::Root([7; 32]),
            },
        ],
    };
    carrier::Act::Sessions(carrier::sessions::Act::Commit(log))
}

#[test]
fn a_carried_act_is_refused_for_a_later_tag_anywhere_inside_it() {
    let older = encode(&commit(Scheme::Ed25519));
    assert_eq!(
        read_with_one_later::<carrier::Act>(&older, OLD),
        crate::decode(&older)
    );
    let newer = encode(&commit(Scheme::SlhDsaSha2_192s));
    assert_eq!(
        read_with_one_later::<carrier::Act>(&newer, OLD).unwrap_err(),
        unknown(6)
    );
    assert_eq!(
        read_with_one_later::<carrier::Act>(&newer, NEW),
        crate::decode(&newer)
    );
}

#[test]
fn a_later_tag_refuses_as_one_no_version_has_and_a_broken_request_as_it_always_did() {
    let mut newer = encode(&verify(Scheme::SlhDsaSha2_192s));
    let later = read_with_one_later::<HostOp>(&newer, OLD).unwrap_err();
    newer[2] = 200;
    let never = crate::decode::<HostOp>(&newer).unwrap_err();
    assert_eq!(never, unknown(200));
    assert_eq!(later.reason, never.reason);
    for broken in [
        Vec::new(),
        vec![200],
        vec![16, 9],
        encode(&verify(Scheme::Ed25519))[..20].to_vec(),
        [encode(&HostOp::Defer), vec![0]].concat(),
        vec![1, 255, 255, 255, 255],
    ] {
        let refused = read_with_one_later::<HostOp>(&broken, OLD).unwrap_err();
        assert_eq!(refused, crate::decode::<HostOp>(&broken).unwrap_err());
    }
}

#[test]
fn an_older_version_reads_each_shape_whole() {
    let member = Member {
        key: vec![1; 32],
        address: None,
        halo: "h:1".into(),
    };
    let ops = [
        HostOp::Set {
            key: vec![1],
            value: vec![6; 300],
        },
        HostOp::Scan(crate::Scan::prefix([255])),
        HostOp::Resume {
            frame: 1,
            ticket: 2,
            answer: Err(Refusal::new("r", "s")),
        },
        HostOp::Query {
            program: "p".into(),
            request: encode(&member),
        },
        HostOp::Defer,
    ];
    for op in ops {
        assert_eq!(read_with_one_later::<HostOp>(&encode(&op), OLD), Ok(op));
    }
    let read = reads::Op::Answer {
        id: 1,
        at: 2,
        outcome: Err(reads::unserved()),
    };
    assert_eq!(
        read_with_one_later::<reads::Op>(&encode(&read), OLD),
        Ok(read)
    );
}
