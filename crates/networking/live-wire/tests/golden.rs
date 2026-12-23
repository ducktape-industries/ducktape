// The wire, committed: one sample through every control message, every lane message, both
// data headers, a websocket frame of each kind and the proof preimage, as bytes. A sampled
// byte that moves fails; when the change is meant, regenerate with LIVE_GOLDEN_WRITE=1.

use std::collections::BTreeSet;
use std::path::PathBuf;

use live_wire::{
    Challenge, Code, Control, DatagramHeader, End, Ending, Forward, GroupHeader, Heard, Hello,
    LaneMeta, Mode, Proof, Scheme, Speaker, Start, TAKEN, Track, Welcome, WsFrame,
    carried_preimage, proof_preimage,
};

const MESSAGE: &str = "the live wire changed: if intended, regenerate with LIVE_GOLDEN_WRITE=1";

fn golden(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden")
        .join(name)
}

fn check(name: &str, actual: &[u8]) {
    let path = golden(&format!("{name}.bin"));
    if std::env::var_os("LIVE_GOLDEN_WRITE").is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, actual).unwrap();
        return;
    }
    let expected = std::fs::read(&path)
        .unwrap_or_else(|error| panic!("{}: {error}; {MESSAGE}", path.display()));
    if expected != actual {
        let first = expected
            .iter()
            .zip(actual)
            .position(|(a, b)| a != b)
            .unwrap_or(expected.len().min(actual.len()));
        panic!(
            "{MESSAGE} ({name}.bin: {} bytes expected, {} built, first difference at byte {first})",
            expected.len(),
            actual.len()
        );
    }
}

fn track() -> Track {
    Track {
        namespace: "net#0a1b2c3d/chat/general".into(),
        name: "presence/42".into(),
    }
}

fn controls() -> Vec<Control> {
    let track = track();
    vec![
        Control::Hello(Hello {
            chain: [1; 32],
            scheme: Scheme::Ed25519,
            key: vec![2; 32],
        }),
        Control::Challenge(Challenge { nonce: [3; 32] }),
        Control::Proof(Proof {
            signature: vec![4; 64],
        }),
        Control::Welcome(Welcome {
            account: 42,
            datagrams: true,
        }),
        Control::Publish {
            request: 1,
            track: track.clone(),
            mode: Mode::Stream,
            priority: 128,
        },
        Control::Unpublish { request: 1 },
        Control::Subscribe {
            request: 2,
            track: track.clone(),
            from: Start::Latest,
        },
        Control::Subscribe {
            request: 3,
            track: track.clone(),
            from: Start::Next,
        },
        Control::Unsubscribe { request: 2 },
        Control::Watch {
            request: 4,
            namespace: track.namespace.clone(),
        },
        Control::Unwatch { request: 4 },
        Control::Published {
            request: 1,
            alias: 7,
        },
        Control::Subscribed {
            request: 2,
            alias: 7,
            by: 42,
            mode: Mode::Datagram,
            latest: Some(9),
        },
        Control::Subscribed {
            request: 3,
            alias: 7,
            by: 42,
            mode: Mode::Stream,
            latest: None,
        },
        Control::Subscribers {
            request: 1,
            count: 3,
        },
        Control::Watching { request: 4 },
        Control::Announce {
            request: 4,
            track: track.clone(),
            by: 42,
            mode: Mode::Stream,
            up: true,
        },
        Control::Ended {
            request: 2,
            reason: End::TrackEnded,
        },
        Control::Ended {
            request: 2,
            reason: End::PublisherGone,
        },
        Control::Ended {
            request: 2,
            reason: End::GrantRevoked,
        },
        Control::Refused {
            request: 0,
            code: Code::BadProof,
        },
        Control::Refused {
            request: 1,
            code: Code::NotGranted,
        },
        Control::Refused {
            request: 2,
            code: Code::Unknown,
        },
        Control::Refused {
            request: 1,
            code: Code::Duplicate,
        },
        Control::Refused {
            request: 1,
            code: Code::TooLarge,
        },
        Control::Refused {
            request: 1,
            code: Code::Malformed,
        },
        Control::Waiting {
            request: 1,
            code: Code::NotGranted,
        },
        Control::GoAway { in_ms: 500 },
        Control::Refused {
            request: 1,
            code: Code::Unsupported,
        },
    ]
}

fn forwards() -> Vec<Forward> {
    let track = track();
    vec![
        Forward::Announce {
            track: track.clone(),
            by: 42,
            mode: Mode::Datagram,
            priority: 7,
            up: false,
        },
        Forward::Subscribe {
            request: 5,
            track: track.clone(),
        },
        Forward::Unsubscribe { request: 5 },
        Forward::Forwarded {
            request: 5,
            latest: Some(11),
        },
        Forward::Ended {
            request: 5,
            reason: End::PublisherGone,
        },
        Forward::Refused {
            request: 5,
            code: Code::NotGranted,
        },
        Forward::Count {
            request: 5,
            count: 2,
        },
        Forward::Resynced,
        Forward::AnnounceFor {
            track: track.clone(),
            mode: Mode::Stream,
            priority: 7,
            speaker: Speaker::Client {
                scheme: Scheme::Ed25519,
                key: vec![2; 32],
                nonce: [3; 32],
                signature: vec![4; 64],
            },
        },
        Forward::SubscribeFor {
            request: 5,
            track: track.clone(),
            listener: 12,
            speaker: Speaker::Guest {
                network: [1; 32],
                account: 42,
                carrier: vec![2; 32],
                signature: vec![4; 64],
            },
        },
        Forward::SubscribeFor {
            request: 6,
            track: track.clone(),
            listener: 13,
            speaker: Speaker::Leader,
        },
        Forward::UnsubscribeFor {
            track,
            listener: 12,
        },
        Forward::Unheard {
            request: 5,
            kind: 40,
        },
    ]
}

fn metas() -> Vec<LaneMeta> {
    vec![
        LaneMeta::Control,
        LaneMeta::Group,
        LaneMeta::Guest {
            network: [1; 32],
            account: 42,
        },
        LaneMeta::Carried {
            network: [1; 32],
            account: 42,
            signature: vec![4; 64],
        },
        LaneMeta::Proven,
    ]
}

#[test]
fn every_message_keeps_its_bytes() {
    let header = GroupHeader { alias: 7, group: 9 };
    let datagram = DatagramHeader {
        alias: 7,
        group: 9,
        object: 3,
    };
    check("control", &abi::encode(&controls()));
    check("forward", &abi::encode(&forwards()));
    check("lane_meta", &abi::encode(&metas()));
    check("group_header", &abi::encode(&header));
    check("datagram_header", &abi::encode(&datagram));
    check(
        "ws",
        &abi::encode(&vec![
            WsFrame::Control(Control::GoAway { in_ms: 500 }),
            WsFrame::Group {
                header,
                objects: vec![vec![1, 2, 3], vec![]],
                end: Ending::More,
            },
            WsFrame::Group {
                header,
                objects: vec![vec![6]],
                end: Ending::Complete,
            },
            WsFrame::Group {
                header,
                objects: vec![],
                end: Ending::Cut,
            },
            WsFrame::Datagram {
                header: datagram,
                payload: vec![4, 5],
            },
        ]),
    );
    check(
        "proof_preimage",
        &proof_preimage(&[1; 32], &[4; 32], &[3; 32], &[2; 32]),
    );
    check(
        "carried_preimage",
        &carried_preimage(&[1; 32], &[4; 32], &[3; 32], 42),
    );
}

#[test]
fn every_wire_variant_has_a_golden_sample() {
    // Each variant has a number, and the matches are exhaustive (no `_`): a new `Control` or
    // `Forward` variant fails to compile here until it is numbered, and the count fails until
    // its number is seen among the samples, so no variant goes without a golden sample.
    const CONTROLS: usize = 19;
    const FORWARDS: usize = 12;
    let control_index = |control: &Control| -> usize {
        match control {
            Control::Hello(_) => 0,
            Control::Challenge(_) => 1,
            Control::Proof(_) => 2,
            Control::Welcome(_) => 3,
            Control::Publish { .. } => 4,
            Control::Unpublish { .. } => 5,
            Control::Subscribe { .. } => 6,
            Control::Unsubscribe { .. } => 7,
            Control::Watch { .. } => 8,
            Control::Unwatch { .. } => 9,
            Control::Published { .. } => 10,
            Control::Subscribed { .. } => 11,
            Control::Subscribers { .. } => 12,
            Control::Watching { .. } => 13,
            Control::Announce { .. } => 14,
            Control::Ended { .. } => 15,
            Control::Refused { .. } => 16,
            Control::Waiting { .. } => 17,
            Control::GoAway { .. } => 18,
        }
    };
    let forward_index = |forward: &Forward| -> usize {
        match forward {
            Forward::Announce { .. } => 0,
            Forward::Subscribe { .. } => 1,
            Forward::Unsubscribe { .. } => 2,
            Forward::Forwarded { .. } => 3,
            Forward::Ended { .. } => 4,
            Forward::Refused { .. } => 5,
            Forward::Count { .. } => 6,
            Forward::Resynced => 7,
            Forward::AnnounceFor { .. } => 8,
            Forward::SubscribeFor { .. } => 9,
            Forward::UnsubscribeFor { .. } => 10,
            Forward::Unheard { .. } => 11,
        }
    };
    let seen: BTreeSet<usize> = controls()
        .iter()
        .map(control_index)
        .inspect(|index| assert!(*index < CONTROLS))
        .collect();
    assert_eq!(
        seen,
        (0..CONTROLS).collect(),
        "every control variant has a sample"
    );
    let seen: BTreeSet<usize> = forwards()
        .iter()
        .map(forward_index)
        .inspect(|index| assert!(*index < FORWARDS))
        .collect();
    assert_eq!(
        seen,
        (0..FORWARDS).collect(),
        "every forward variant has a sample"
    );
}

#[test]
fn a_message_with_a_later_builds_field_after_its_own_reads_as_it_was() {
    let later = |bytes: Vec<u8>| [bytes, vec![9; 5]].concat();
    for control in controls() {
        let bytes = later(abi::encode(&control));
        assert_eq!(Control::heard(&bytes), Some(Heard::Known(control.clone())));
        let frame = WsFrame::Control(control);
        let bytes = later(abi::encode(&frame));
        assert_eq!(WsFrame::heard(&bytes), Some(Heard::Known(frame)));
    }
    for forward in forwards() {
        let bytes = later(abi::encode(&forward));
        assert_eq!(Forward::heard(&bytes), Some(Heard::Known(forward)));
    }
    for meta in metas() {
        let bytes = later(abi::encode(&meta));
        assert_eq!(LaneMeta::heard(&bytes), Some(Heard::Known(meta)));
    }
}

#[test]
fn a_message_of_a_later_kind_names_its_request_and_ends_nothing() {
    let sent = |kind: u8| abi::encode(&(kind, 7u64, "more".to_owned()));
    let kinds = |tags: Vec<u8>| tags.into_iter().max().unwrap() + 1;
    let after = kinds(controls().iter().map(|one| abi::encode(one)[0]).collect());
    let later = Heard::Later {
        kind: after,
        request: 7,
    };
    assert_eq!(Control::heard(&sent(after)), Some(later));
    let framed = [vec![0], sent(after)].concat();
    assert!(matches!(
        WsFrame::heard(&framed),
        Some(Heard::Later { request: 7, .. })
    ));
    let after = kinds(forwards().iter().map(|one| abi::encode(one)[0]).collect());
    let later = Heard::Later {
        kind: after,
        request: 7,
    };
    assert_eq!(Forward::heard(&sent(after)), Some(later));
    let after = kinds(metas().iter().map(|one| abi::encode(one)[0]).collect());
    let later = Heard::Later {
        kind: after,
        request: 0,
    };
    assert_eq!(LaneMeta::heard(&[after]), Some(later));
}

#[test]
fn a_reader_that_has_no_name_for_a_stream_never_says_it_took_it() {
    for kind in 0..=u8::MAX {
        let word = abi::encode(&Forward::Unheard { request: 0, kind });
        assert_ne!((word.len() as u32).to_le_bytes()[0], TAKEN);
    }
}

#[test]
fn a_word_a_later_build_named_reads_as_one_this_build_has_no_name_for() {
    let refused = |code: Code| abi::encode(&Control::Refused { request: 1, code });
    let mut bytes = refused(Code::Malformed);
    *bytes.last_mut().unwrap() = 200;
    let other = Control::Refused {
        request: 1,
        code: Code::Other(200),
    };
    assert_eq!(Control::heard(&bytes), Some(Heard::Known(other)));
}

#[test]
fn bytes_that_are_not_the_wire_are_no_message() {
    assert_eq!(Control::heard(&[]), None);
    let mut cut = abi::encode(&Control::GoAway { in_ms: 500 });
    cut.pop();
    assert_eq!(Control::heard(&cut), None);
}

#[test]
fn every_message_round_trips() {
    for control in controls() {
        assert_eq!(
            abi::decode::<Control>(&abi::encode(&control)).unwrap(),
            control
        );
    }
    for forward in forwards() {
        assert_eq!(
            abi::decode::<Forward>(&abi::encode(&forward)).unwrap(),
            forward
        );
    }
}

#[test]
fn every_code_has_a_word_of_its_own() {
    let codes = [
        Code::BadProof,
        Code::NotGranted,
        Code::Unknown,
        Code::Duplicate,
        Code::TooLarge,
        Code::Malformed,
        Code::Unsupported,
        Code::Other(200),
    ];
    let mut words: Vec<&str> = codes.iter().map(|code| code.as_str()).collect();
    words.sort_unstable();
    words.dedup();
    assert_eq!(words.len(), codes.len());
}
