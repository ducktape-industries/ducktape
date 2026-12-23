// The versions of every tag a block brings the kernel. A list is closed once its change is on
// main: a new tag goes under its own change's version, here and in `LATER`.
use std::collections::BTreeSet;

use super::*;
use crate::kernel::validators::Member;
use crate::role::halo::Capability;
use crate::session::{Event, Input, Log, Replay, Sent, Session, Tick};
use crate::{BlobId, CryptoOp, encode};

const TAGS: [(Version, &[&str]); 3] = [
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
    (Version::Bulk, &["Scheme 6 SlhDsaSha2_192s"]),
    (Version::OpenWords, &["Capability 255 Other"]),
];

const OLD: u64 = Version::First as u64;
const NEW: u64 = Version::Bulk as u64;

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
    ];
    let act_tags = acts
        .iter()
        .map(|(tag, name, _)| (ACT.to_owned(), *tag, (*name).to_owned()));
    [&HOST_OP, &READS_OP, &HALO_ACT, &VALSET_ACT, &SESSIONS_ACT]
        .into_iter()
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
        assert_eq!(began_named(later.kind, later.name), later.version as u64);
        assert!(later.version > Version::First);
    }
    assert_eq!(began_named("HostOp", "Get"), FIRST);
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
    ];
    for act in acts {
        let name = match &act {
            carrier::Act::Halo(_) => "halo::Act",
            carrier::Act::Valset(_) => "valset::Act",
            carrier::Act::Sessions(_) => "sessions::Act",
        };
        assert_eq!(act_root(encode(&act)[0]).unwrap().name, name);
    }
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
    let listed = |byte| encode(&vec![Capability::Http, Capability::of_byte(byte)]);
    assert_eq!(words.unread_from(&listed(9), opened - 1), None);
    assert_eq!(words.unread_from(&listed(200), opened - 1), Some(5));
    assert_eq!(words.unread_from(&listed(200), opened), None);
    let read: Vec<Capability> = crate::decode(&listed(200)).unwrap();
    assert_eq!(read, [Capability::Http, Capability::Other(200)]);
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
        assert_eq!(decode_at::<HostOp>(&older, OLD), crate::decode(&older));
        let newer = encode(&asked(Scheme::SlhDsaSha2_192s));
        let refused = decode_at::<HostOp>(&newer, OLD).unwrap_err();
        assert_eq!(refused, unknown(6));
        assert_eq!(decode_at::<HostOp>(&newer, NEW), crate::decode(&newer));
    }
}

#[test]
fn a_carried_act_is_refused_for_a_later_tag_anywhere_inside_it() {
    let commit = |scheme| {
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
        encode(&carrier::Act::Sessions(carrier::sessions::Act::Commit(log)))
    };
    let older = commit(Scheme::Ed25519);
    assert_eq!(
        decode_at::<carrier::Act>(&older, OLD),
        crate::decode(&older)
    );
    let newer = commit(Scheme::SlhDsaSha2_192s);
    assert_eq!(
        decode_at::<carrier::Act>(&newer, OLD).unwrap_err(),
        unknown(6)
    );
    assert_eq!(
        decode_at::<carrier::Act>(&newer, NEW),
        crate::decode(&newer)
    );
}

#[test]
fn a_later_tag_refuses_as_one_no_version_has_and_a_broken_request_as_it_always_did() {
    let mut newer = encode(&verify(Scheme::SlhDsaSha2_192s));
    let later = decode_at::<HostOp>(&newer, OLD).unwrap_err();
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
        let refused = decode_at::<HostOp>(&broken, OLD).unwrap_err();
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
        assert_eq!(decode_at::<HostOp>(&encode(&op), OLD), Ok(op));
    }
    let read = reads::Op::Answer {
        id: 1,
        at: 2,
        outcome: Err(reads::unserved()),
    };
    assert_eq!(decode_at::<reads::Op>(&encode(&read), OLD), Ok(read));
}
